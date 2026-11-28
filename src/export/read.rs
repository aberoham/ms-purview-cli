//! `purview export read <items.zip>...` (`docs/SPEC.md` sections 3.5 and
//! 4.11): local, no sign-in, one record per `.msg` in each items zip,
//! read in memory in central-directory order and never extracted.
//! Records are JSON Lines on stdout, or one JSON document with `--json`; a
//! terminal stdout is refused, because bodies are colleagues' and outside
//! senders' mail.
//!
//! The pipeline of section 4.11: one reader thread walks the zips and
//! reads each `.msg` into memory once it holds one of `2 × jobs` permits;
//! `jobs` worker threads parse the items; the calling thread puts the
//! records back in zip order, writes them and returns each permit once its
//! item is written. At most `2 × jobs` items are therefore read and not
//! yet written, however slow one of them is, and the output is the same
//! for every `--jobs`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use serde_json::{json, Map, Value};

use crate::commands::Produced;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::msg::{parse_msg, Mailbox, MsgItem};
use crate::output::OutputOptions;
use crate::redact::Redactor;
use crate::zipread::{read_error, ZipLimits, ZipReader, EXPORT_ZIP_ENTRIES, MAX_RATIO};

/// `--max-entry-bytes` by default: 64 MiB per `.msg`.
pub const DEFAULT_MAX_ENTRY_BYTES: u64 = 64 << 20;
/// `--max-body-chars` by default.
pub const DEFAULT_MAX_BODY_CHARS: usize = 200_000;
/// `--json` buffers every record; above this many it is refused.
pub const JSON_MAX_ITEMS: usize = 10_000;
/// `--jobs` by default.
pub const DEFAULT_JOBS: usize = 4;
/// The most `--jobs` allows: the window is twice this many items, each up
/// to `--max-entry-bytes`.
pub const MAX_JOBS: usize = 16;

/// The checked arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRequest {
    pub zips: Vec<PathBuf>,
    pub max_entry_bytes: u64,
    pub max_body_chars: usize,
    pub json: bool,
    /// Parse threads, 1 to `MAX_JOBS`.
    pub jobs: usize,
}

/// A test's hook, called with an item's place in the output (its index
/// among the `.msg` entries of every zip given).
pub type ItemHook = Arc<dyn Fn(usize) + Send + Sync>;

/// Test hooks for the pipeline, all off in production.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct ReadProbe {
    /// Called on the reader thread once an item holds its permit, before
    /// it is read.
    pub admitted: Option<ItemHook>,
    /// Called on the reader thread once an item's bytes are in memory, or
    /// it has been refused unread.
    pub read: Option<ItemHook>,
    /// Called on a worker thread just before an item is parsed. A panic
    /// here is a panic while parsing that item.
    pub parsing: Option<ItemHook>,
    /// Called once an item's record has been written, before its permit
    /// returns.
    pub written: Option<ItemHook>,
}

impl std::fmt::Debug for ReadProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReadProbe")
            .field("admitted", &self.admitted.is_some())
            .field("read", &self.read.is_some())
            .field("parsing", &self.parsing.is_some())
            .field("written", &self.written.is_some())
            .finish()
    }
}

/// What the run counted, for the stderr summary.
#[derive(Debug, Default)]
struct Tally {
    read: usize,
    failed: usize,
    by_class: BTreeMap<&'static str, (usize, usize)>,
    skipped: usize,
}

/// A `.msg` read into memory, for a worker to parse.
struct Job {
    index: usize,
    entry: String,
    part: Arc<str>,
    bytes: Vec<u8>,
}

/// What reaches the output thread.
enum Event {
    /// The record of the item at `index`.
    Record(usize, Value),
    /// The entries that were not a `.msg`, skipped; sent once, when the
    /// reader has walked every zip.
    Skipped(usize),
    /// An items zip that could not be opened; the items before `index` are
    /// written, then the run fails.
    Failed(usize, PurviewError),
}

pub fn run(env: &mut Env, output: &OutputOptions, request: &ReadRequest) -> Result<Produced> {
    if env.stdout_is_terminal {
        return Err(PurviewError::message(
            "export read writes message bodies, which are colleagues' and outside senders' \
             mail, so it does not write them to a terminal; redirect standard output to a file \
             in the data directory",
        ));
    }
    // One marker id for a JSON Lines run, with its notice on stderr once;
    // a `--json` document carries its own marker and notice.
    let marker = if output.wrap_untrusted && !request.json {
        let id = crate::output::untrusted_id()?;
        let _ = writeln!(env.stderr, "{}", crate::output::untrusted_notice(&id));
        Some(id)
    } else {
        None
    };
    let jobs = request.jobs.clamp(1, MAX_JOBS);
    let window = 2 * jobs;
    let redactor = env.redactor.clone();
    let probe = env.export_read_probe.clone();
    // The permits are tokens in a channel of `window`: the reader takes
    // one before each item and the output thread puts it back.
    let (permit_tx, permit_rx) = bounded::<()>(window);
    for _ in 0..window {
        permit_tx.send(()).expect("the channel holds the window");
    }
    let (job_tx, job_rx) = bounded::<Job>(window);
    let (event_tx, event_rx) = unbounded::<Event>();
    let mut tally = Tally::default();
    let mut buffered: Vec<Value> = Vec::new();
    // Set once the output has stopped, so that the reader opens no more
    // zips and walks no more entries for nothing.
    let stopped = AtomicBool::new(false);
    let written = std::thread::scope(|scope| {
        // A thread the system refuses is the command's error. Returning
        // drops the permits and the receiver, so the threads already
        // started end.
        let refused = |_: std::io::Error| {
            PurviewError::message("export read could not start its threads; try a lower --jobs")
        };
        let mut started = {
            let (event_tx, probe, stopped) = (event_tx.clone(), probe.clone(), &stopped);
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    read_zips(request, &probe, stopped, &permit_rx, &job_tx, &event_tx)
                })
                .map(drop)
                .map_err(refused)
        };
        for _ in 0..jobs {
            if started.is_err() {
                break;
            }
            let (job_rx, event_tx) = (job_rx.clone(), event_tx.clone());
            let (redactor, probe) = (&redactor, &probe);
            started = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    parse_jobs(request, redactor, probe, &job_rx, &event_tx)
                })
                .map(drop)
                .map_err(refused);
        }
        drop((job_rx, event_tx));
        if let Err(error) = started {
            stopped.store(true, Ordering::Relaxed);
            drop((permit_tx, event_rx));
            return Err(error);
        }
        // Returning drops the receiver and the permits, which ends every
        // thread: a worker's send fails, and the reader's next permit.
        let written = write_in_order(
            env,
            request,
            marker.as_deref(),
            &probe,
            event_rx,
            permit_tx,
            &mut tally,
            &mut buffered,
        );
        stopped.store(true, Ordering::Relaxed);
        written
    });
    written?;
    summary(&mut env.stderr, &tally);
    let exit_code = if tally.failed > 0 { 4 } else { 0 };
    if request.json {
        let count = buffered.len();
        let document = output.untrusted_json_value(Value::Array(buffered), count, &env.redactor)?;
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// The reader thread: each zip in turn, each `.msg` entry read once it
/// holds a permit. An entry refused before parsing gets its record here.
fn read_zips(
    request: &ReadRequest,
    probe: &ReadProbe,
    stopped: &AtomicBool,
    permits: &Receiver<()>,
    jobs: &Sender<Job>,
    events: &Sender<Event>,
) {
    let limits = ZipLimits {
        entries: EXPORT_ZIP_ENTRIES as usize,
        entry_bytes: request.max_entry_bytes,
        total_bytes: u64::MAX,
        ratio: MAX_RATIO,
    };
    let mut index = 0;
    let mut skipped = 0;
    for path in &request.zips {
        if stopped.load(Ordering::Relaxed) {
            return;
        }
        let part: Arc<str> = part_name(path).into();
        // The path is the user's own argument and is not repeated.
        let mut zip = match ZipReader::open(path, limits) {
            Ok(zip) => zip,
            Err(error) => {
                let error = match error {
                    PurviewError::Io(io) => PurviewError::message(format!(
                        "an items zip given cannot be read: {}",
                        io.kind()
                    )),
                    other => other,
                };
                let _ = events.send(Event::Failed(index, error));
                return;
            }
        };
        let names: Vec<String> = zip.names().to_vec();
        for (at, name) in names.into_iter().enumerate() {
            if !name.to_ascii_lowercase().ends_with(".msg") {
                if stopped.load(Ordering::Relaxed) {
                    return;
                }
                skipped += 1;
                continue;
            }
            // No permit, or one left over once the output has stopped,
            // means nothing more will be written.
            if permits.recv().is_err() || stopped.load(Ordering::Relaxed) {
                return;
            }
            if let Some(hook) = &probe.admitted {
                hook(index);
            }
            let entry = read_entry(&mut zip, at, request.max_entry_bytes, || {
                if let Some(hook) = &probe.read {
                    hook(index);
                }
            });
            let sent = match entry {
                Ok(bytes) => jobs
                    .send(Job {
                        index,
                        entry: name,
                        part: part.clone(),
                        bytes,
                    })
                    .is_ok(),
                Err((code, detail)) => {
                    let record = failed(base_record(&name, &part), code, &detail);
                    events.send(Event::Record(index, record)).is_ok()
                }
            };
            if !sent {
                return;
            }
            index += 1;
        }
    }
    let _ = events.send(Event::Skipped(skipped));
}

/// A worker thread: parses each item it is given. A panic while parsing
/// becomes that item's error rather than ending the run.
fn parse_jobs(
    request: &ReadRequest,
    redactor: &Redactor,
    probe: &ReadProbe,
    jobs: &Receiver<Job>,
    events: &Sender<Event>,
) {
    for job in jobs.iter() {
        let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(hook) = &probe.parsing {
                hook(job.index);
            }
            parse_item(&job, request.max_body_chars, redactor)
        }));
        let record = parsed.unwrap_or_else(|_| {
            failed(
                base_record(&job.entry, &job.part),
                "cfbInvalid",
                "the item could not be read: the reader failed on it",
            )
        });
        if events.send(Event::Record(job.index, record)).is_err() {
            return;
        }
    }
}

/// The calling thread: records put back in zip order and written, each
/// permit returned once its item is written.
#[allow(clippy::too_many_arguments)]
fn write_in_order(
    env: &mut Env,
    request: &ReadRequest,
    marker: Option<&str>,
    probe: &ReadProbe,
    events: Receiver<Event>,
    permits: Sender<()>,
    tally: &mut Tally,
    buffered: &mut Vec<Value>,
) -> Result<()> {
    let mut next = 0;
    // Records that arrived before an earlier one; the permits bound it to
    // the window.
    let mut waiting: BTreeMap<usize, Result<Value>> = BTreeMap::new();
    for event in events.iter() {
        match event {
            Event::Skipped(count) => tally.skipped += count,
            Event::Record(index, record) => {
                waiting.insert(index, Ok(record));
            }
            Event::Failed(index, error) => {
                waiting.insert(index, Err(error));
            }
        }
        while let Some(record) = waiting.remove(&next) {
            let record = record?;
            let class = class_label(record["class"].as_str());
            let mut failed = !record["error"].is_null();
            if request.json {
                if buffered.len() == JSON_MAX_ITEMS {
                    return Err(PurviewError::message(format!(
                        "--json holds every record in memory and stops at {JSON_MAX_ITEMS}; \
                         use JSON Lines (the default) for larger exports"
                    )));
                }
                buffered.push(record);
            } else if !write_line(env, marker, record)? {
                failed = true;
            }
            let counts = tally.by_class.entry(class).or_default();
            counts.0 += 1;
            tally.read += 1;
            if failed {
                counts.1 += 1;
                tally.failed += 1;
            }
            if let Some(hook) = &probe.written {
                hook(next);
            }
            let _ = permits.send(());
            next += 1;
        }
    }
    if waiting.is_empty() {
        Ok(())
    } else {
        // Every thread has ended with an item still missing; not expected.
        Err(PurviewError::message(
            "export read lost track of an item; nothing after it was written",
        ))
    }
}

/// The summary's label for an item class: one of the classes seen in
/// exports, or `other`, so that no text from an item reaches stderr and the
/// tally stays small.
fn class_label(class: Option<&str>) -> &'static str {
    const KNOWN: &[&str] = &[
        "IPM.Note",
        "IPM.Note.SMIME",
        "IPM.Note.SMIME.MultipartSigned",
        "IPM.Schedule.Meeting.Request",
        "IPM.Schedule.Meeting.Resp.Pos",
        "IPM.Schedule.Meeting.Resp.Neg",
        "IPM.Schedule.Meeting.Resp.Tent",
        "IPM.Schedule.Meeting.Canceled",
        "IPM.Appointment",
        "IPM.SkypeTeams.Message",
        "IPM.SkypeTeams.SystemMessage",
    ];
    match class {
        None => "(none)",
        Some(class) => KNOWN
            .iter()
            .find(|known| known.eq_ignore_ascii_case(class))
            .copied()
            .unwrap_or("other"),
    }
}

/// The zip's own file name, as `export index` matches parts by it.
fn part_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn base_record(entry: &str, part: &str) -> Map<String, Value> {
    let mut record = Map::new();
    record.insert("entry".into(), Value::String(entry.to_owned()));
    record.insert("part".into(), Value::String(part.to_owned()));
    record
}

/// Entry `index`'s bytes, or the error its record gets; `done` is called
/// once either is known.
fn read_entry(
    zip: &mut ZipReader,
    index: usize,
    max_entry_bytes: u64,
    done: impl FnOnce(),
) -> std::result::Result<Vec<u8>, (&'static str, String)> {
    let read = read_entry_bytes(zip, index, max_entry_bytes);
    done();
    read
}

fn read_entry_bytes(
    zip: &mut ZipReader,
    index: usize,
    max_entry_bytes: u64,
) -> std::result::Result<Vec<u8>, (&'static str, String)> {
    // An entry whose zip declares it larger than the limit is not read.
    if zip
        .declared_size(index)
        .is_some_and(|size| size > max_entry_bytes)
    {
        let detail = format!("the zip declares the entry larger than {max_entry_bytes} bytes");
        return Err(("entryTooLarge", detail));
    }
    let bytes = zip.read_entry(index, |reader| {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).map_err(read_error)?;
        Ok(bytes)
    });
    bytes.map_err(|error| {
        // Stopped by the per-entry limit (the zip understated the size); a
        // compression ratio refused, or anything else, is unreadable.
        let limit = format!("more than {max_entry_bytes} bytes");
        let too_large =
            matches!(&error, PurviewError::HostileZip(detail) if detail.ends_with(&limit));
        let code = if too_large {
            "entryTooLarge"
        } else {
            "entryUnreadable"
        };
        let detail = match error {
            PurviewError::HostileZip(detail) => detail,
            other => other.metadata().0.to_owned(),
        };
        (code, detail)
    })
}

/// One record: the item's fields, or its error.
fn parse_item(job: &Job, max_body_chars: usize, redactor: &Redactor) -> Value {
    let mut record = base_record(&job.entry, &job.part);
    let item = match parse_msg(&job.bytes) {
        Ok(item) => item,
        Err(error) => return failed(record, error.code(), error.detail()),
    };
    fill(&mut record, &item, max_body_chars, redactor);
    Value::Object(record)
}

fn failed(mut record: Map<String, Value>, code: &str, detail: &str) -> Value {
    record.insert("error".into(), Value::String(code.to_owned()));
    record.insert("errorDetail".into(), Value::String(detail.to_owned()));
    Value::Object(record)
}

fn mailbox(mailbox: &Mailbox) -> Value {
    json!({"name": mailbox.name, "address": mailbox.address})
}

/// The first `max` characters of `text`. A URL the cut falls inside is
/// dropped: redacted again on output, a URL cut short, or its cut
/// `?REDACTED`, could grow past `max` or read as a new query.
fn cut_body(text: &str, max: usize) -> String {
    let mut cut: String = text.chars().take(max).collect();
    let mid_word = text[cut.len()..]
        .chars()
        .next()
        .is_some_and(|next| !next.is_whitespace());
    if mid_word {
        let start = cut
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(at, c)| at + c.len_utf8());
        // From the URL's scheme, so that text joined before it stays.
        let word = cut[start..].to_ascii_lowercase();
        if let Some(at) = ["http://", "https://"]
            .iter()
            .filter_map(|scheme| word.find(scheme))
            .min()
        {
            cut.truncate(start + at);
        }
    }
    cut
}

fn fill(
    record: &mut Map<String, Value>,
    item: &MsgItem,
    max_body_chars: usize,
    redactor: &Redactor,
) {
    let time = |time: &Option<chrono::DateTime<chrono::Utc>>| {
        time.map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    };
    // Every URL in the body loses its query here, before the body is cut,
    // so that a query neither survives as an OData option of a body that
    // is one URL alone nor takes the place of text under the cap.
    let text = item
        .body
        .text()
        .map(|text| crate::redact::urls_in_free_text(text, redactor));
    let (body, truncated) = match text.as_deref() {
        Some(text) if text.chars().count() > max_body_chars => {
            (Some(cut_body(text, max_body_chars)), true)
        }
        Some(text) => (Some(text.to_owned()), false),
        None => (None, false),
    };
    let (error, detail) = match item.body.error() {
        Some((code, detail)) => (Some(code), Some(detail)),
        None => (None, None),
    };
    for (key, value) in [
        ("class", json!(item.class)),
        ("subject", json!(item.subject)),
        ("conversationTopic", json!(item.conversation_topic)),
        ("internetMessageId", json!(item.internet_message_id)),
        ("from", item.from.as_ref().map_or(Value::Null, mailbox)),
        ("sender", item.sender.as_ref().map_or(Value::Null, mailbox)),
        ("to", Value::Array(item.to.iter().map(mailbox).collect())),
        ("cc", Value::Array(item.cc.iter().map(mailbox).collect())),
        ("bcc", Value::Array(item.bcc.iter().map(mailbox).collect())),
        ("sent", json!(time(&item.sent))),
        ("received", json!(time(&item.received))),
        (
            "attachments",
            Value::Array(
                item.attachments
                    .iter()
                    .map(|attachment| json!({"name": attachment.name, "size": attachment.size}))
                    .collect(),
            ),
        ),
        ("body", json!(body)),
        ("bodySource", json!(item.body.source())),
        ("bodyTruncated", json!(truncated)),
        ("error", json!(error)),
        ("errorDetail", json!(detail)),
    ] {
        record.insert(key.into(), value);
    }
}

fn write_line(env: &mut Env, marker: Option<&str>, record: Value) -> Result<bool> {
    crate::output::write_json_line(
        &mut env.stdout,
        &env.redactor,
        marker,
        record,
        &["entry", "part"],
    )
}

fn summary(log: &mut dyn Write, tally: &Tally) {
    let _ = writeln!(
        log,
        "export read: {} item{} read, {} with an error{}",
        tally.read,
        if tally.read == 1 { "" } else { "s" },
        tally.failed,
        if tally.skipped > 0 {
            format!("; {} entries that are not .msg skipped", tally.skipped)
        } else {
            String::new()
        }
    );
    for (class, (read, failed)) in &tally.by_class {
        let _ = writeln!(log, "  {}: {read} read, {failed} with an error", class);
    }
}

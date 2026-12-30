//! `purview export read <items.zip>... [--report <…>]` (`docs/SPEC.md`
//! sections 3.5 and 4.11): local, no sign-in and no configuration read,
//! one record per `.msg` in each items zip and per item of each `.pst`
//! file, read in memory in central-directory order and never extracted. Records are JSON Lines on
//! stdout, or one JSON document with `--json`; a terminal stdout is
//! refused, because bodies are colleagues' and outside senders' mail.
//! A document (`join::is_document_entry`), and an entry that no reader
//! reads, get a record of their metadata alone, from the zip's directory and
//! the report row; nothing of them is read. After the entries comes a record
//! for each row whose item Purview did not export.
//!
//! Every zip is opened and the report read whole before anything is
//! written, so that an input that cannot be read leaves stdout and stderr
//! to its error alone. Then the pipeline of section 4.11: one reader thread
//! walks the zips, joins each item to its report row, applies the
//! selection and the filters, and reads the item into memory once it holds
//! one of `2 × jobs` permits; `jobs` worker threads parse the items; the
//! calling thread puts the records back in zip order, drops repeats under
//! `--thread-dedup`, writes them and returns each permit once its item is
//! written. At most `2 × jobs` items are therefore read and not yet
//! written, however slow one of them is, and the output is the same for
//! every `--jobs`.

use std::borrow::Cow;
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::commands::Produced;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::export::hits::{Category, Evidence, Field, Mark, Matcher, Unchecked};
use crate::export::index::{
    document_fields, pst_reasons, read_report, refuse_report_files, unread_reasons, unreadable_zip,
    Parts, CLASS_UNKNOWN, NO_REPORT,
};
use crate::export::join::{
    is_folder_entry, is_pst_file, kind, normalise_target_path, Join, Left, Verdict, NOT_EXPORTED,
    NOT_UNDERSTOOD, TRANSCRIPT,
};
use crate::export::pst::{with_pst, Faults, Joined};
use crate::export::transcript::{self, Chat};
use crate::msg::body::Body;
use crate::msg::{parse_msg_with, Attached, Mailbox, MsgItem, ParseOptions};
use crate::output::OutputOptions;
use crate::panics::caught;
use crate::pst::{AttachmentError, PstError, RawItem};
use crate::redact::Redactor;
use crate::report::items::{is_copilot_class, Filters, ItemRow};
use crate::report::ReportLimits;
use crate::zipread::{read_error, ZipLimits, ZipReader, EXPORT_ZIP_ENTRIES, MAX_RATIO};

/// `--max-entry-bytes` by default: 64 MiB per `.msg`.
pub const DEFAULT_MAX_ENTRY_BYTES: u64 = 64 << 20;
/// `--max-body-chars` by default.
pub const DEFAULT_MAX_BODY_CHARS: usize = 200_000;
/// `--json` buffers every record; above this many it is refused unless
/// `--force-buffer` is given.
pub const JSON_MAX_ITEMS: usize = 10_000;
/// `--jobs` by default.
pub const DEFAULT_JOBS: usize = 4;
/// The most `--jobs` allows: the window is twice this many items, each up
/// to `--max-entry-bytes`.
pub const MAX_JOBS: usize = 16;
/// The most items one run reads: what is kept of each to find repeats grows
/// with them, to a few hundred megabytes here.
pub const MAX_RUN_ITEMS: usize = 2_000_000;

/// The fields a record takes from its report row, `null` without one.
const ROW_FIELDS: &[&str] = &[
    "date",
    "workload",
    "conversationName",
    "immutableId",
    "locationId",
    "exportStatus",
    "exportError",
];

/// `ROW_FIELDS` as a list in words: `date, workload, … and exportError`.
fn row_fields() -> String {
    let (last, rest) = ROW_FIELDS.split_last().expect("a field");
    format!("{} and {last}", rest.join(", "))
}

/// The checked arguments.
#[derive(Debug, Clone)]
pub struct ReadRequest {
    pub zips: Vec<PathBuf>,
    pub max_entry_bytes: u64,
    pub max_body_chars: usize,
    pub json: bool,
    /// With `--json`, a document of more than `JSON_MAX_ITEMS` records.
    pub force_buffer: bool,
    /// Parse threads, 1 to `MAX_JOBS`.
    pub jobs: usize,
    /// Each export's report: its `Reports-…zip` part, or an `Items_N_*.csv`
    /// file taken out of it.
    pub reports: Vec<PathBuf>,
    /// The body wanted and whether to read the transport headers.
    pub options: ParseOptions,
    pub cut_quoted: bool,
    pub thread_dedup: bool,
    /// `--dedup`: write once a message that several mailboxes or exports
    /// hold the same copy of.
    pub dedup: bool,
    /// On the report's rows; empty without `--report`.
    pub filters: Filters,
    /// `--entry`: read only these entries.
    pub entries: BTreeSet<String>,
    /// `--item`: of the one `.pst` file that `entries` names, read only these
    /// items.
    pub items: BTreeSet<u32>,
    /// `--immutable-id`: read only the items whose row has one of these.
    pub immutable_ids: BTreeSet<String>,
    /// `--match` and `--match-query`: mark each record's local match.
    pub matcher: Option<Matcher>,
}

impl ReadRequest {
    /// Whether the run asks for named items alone.
    fn selects(&self) -> bool {
        !self.entries.is_empty() || !self.immutable_ids.is_empty()
    }

    /// Whether an item of `class` is a Copilot conversation to leave out.
    fn leaves_out(&self, class: Option<&str>) -> bool {
        !self.filters.include_copilot && class.is_some_and(is_copilot_class)
    }
}

/// A test's hook, called with an item's place in the output (its index
/// among the `.msg` entries read from every zip given).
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
    /// Called on the reader thread just before an item of a `.pst` file is
    /// read. A panic here is a panic while reading that item.
    pub reading_pst: Option<ItemHook>,
    /// Called on a worker thread just before an item is parsed. A panic
    /// here is a panic while parsing that item.
    pub parsing: Option<ItemHook>,
    /// Called once an item's record has been written, before its permit
    /// returns.
    pub written: Option<ItemHook>,
    /// Stands in for `JSON_MAX_ITEMS`, so that a test can pass the limit
    /// with a few items.
    pub json_max_items: Option<usize>,
    /// Stands in for `MAX_RUN_ITEMS`.
    pub max_items: Option<usize>,
}

impl ReadProbe {
    /// The most records a `--json` document holds without
    /// `--force-buffer`.
    pub fn json_limit(&self) -> usize {
        self.json_max_items.unwrap_or(JSON_MAX_ITEMS)
    }
}

impl std::fmt::Debug for ReadProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReadProbe")
            .field("admitted", &self.admitted.is_some())
            .field("read", &self.read.is_some())
            .field("reading_pst", &self.reading_pst.is_some())
            .field("parsing", &self.parsing.is_some())
            .field("written", &self.written.is_some())
            .field("json_max_items", &self.json_max_items)
            .field("max_items", &self.max_items)
            .finish()
    }
}

/// What the run counted, for the stderr summary.
#[derive(Debug, Default)]
struct Tally {
    read: usize,
    failed: usize,
    /// The messages read that `attachments_missing` is true of.
    attachments_missing: usize,
    by_class: BTreeMap<&'static str, (usize, usize)>,
    /// Records dropped by `--thread-dedup`; without the flag, the records
    /// written that it would have dropped.
    repeats: usize,
    /// Whether `--thread-dedup` was given.
    dedup: bool,
    /// Copies dropped by `--dedup`, and whether it was given.
    copies: usize,
    uncompared: usize,
    comparing: bool,
    /// Copilot conversations known only from the `.msg`, dropped unwritten.
    copilot: usize,
    /// Records written of metadata only, nothing read: documents, entries
    /// that no reader reads, and rows whose items Purview did not export.
    documents: usize,
    not_understood: usize,
    not_exported: usize,
    /// Those of them that Purview leaves inside their email.
    in_email: usize,
    /// The items with an error, for the summary.
    unread: UnreadList,
    walked: Walked,
    /// Whether `--match` or `--match-query` was given.
    marking: bool,
    /// Records marked by `--match` or `--match-query`, of those read and
    /// not left out as Copilot conversations.
    matched: usize,
    not_matched: usize,
    unchecked: BTreeMap<Unchecked, usize>,
    /// The same records by `Category`, in `Category::ALL` order, each split
    /// into those whose sender matched and the rest.
    categories: [[usize; 2]; Category::ALL.len()],
    /// Whether `--cut-quoted` was given, and how many of the records
    /// counted it cut.
    cut_quoted: bool,
    bodies_cut: usize,
    /// `--within`, when `--near` was given; the records counted whose text
    /// was read and has a term in the body, and those of them with a
    /// `--near` term near it.
    near_within: Option<usize>,
    near_body: usize,
    near_matched: usize,
}

/// The summary lists at most this many items with an error.
const UNREAD_SHOWN: usize = 20;

/// The items with an error: the first `UNREAD_SHOWN` of them, in zip
/// order, and counts, so that memory stays bounded whatever the export.
#[derive(Debug, Default)]
struct UnreadList {
    shown: Vec<Unread>,
    total: usize,
    /// Whether any `.msg`, or any item of a `.pst` file, among them has an
    /// attachment.
    attachments: bool,
    pst_attachments: bool,
    /// The part names in the order the zips were given, so that a part is
    /// shown by its number: its name embeds the export's name.
    parts: Vec<String>,
}

impl UnreadList {
    /// The number of `record`'s part, from 1, noting it when new.
    fn part(&mut self, record: &Value) -> usize {
        let part = record["part"].as_str().unwrap_or_default();
        match self.parts.iter().position(|seen| seen == part) {
            Some(at) => at + 1,
            None => {
                self.parts.push(part.to_owned());
                self.parts.len()
            }
        }
    }

    fn note(&mut self, item: Unread) {
        self.total += 1;
        if item.attachments.is_some_and(|count| count > 0) {
            match item.nid {
                Some(_) => self.pst_attachments = true,
                None => self.attachments = true,
            }
        }
        if self.shown.len() < UNREAD_SHOWN {
            self.shown.push(item);
        }
    }
}

/// An item with an error, as the summary shows it.
#[derive(Debug)]
struct Unread {
    /// Its entry's place in its part, from 1; for an item of a `.pst` file,
    /// that file's place among the part's.
    item: usize,
    /// The item in its `.pst` file.
    nid: Option<String>,
    /// The message in its transcript.
    message: Option<u64>,
    /// The entry, only when it has the form exports give (`Exchange/Items/`
    /// and 32 hexadecimal digits, Observed), which holds no tenant text.
    entry: Option<String>,
    part: usize,
    error: String,
    /// `None` when the item was not read far enough to list them.
    attachments: Option<usize>,
    class: &'static str,
    date: Option<String>,
}

impl Unread {
    fn of(record: &Value, item: usize, part: usize) -> Self {
        static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^Exchange/Items/[0-9A-Fa-f]{32}\.msg$").expect("a valid pattern")
        });
        Self {
            item,
            nid: record["item"].as_str().map(str::to_owned),
            message: record["position"].as_u64(),
            entry: record["entry"]
                .as_str()
                .filter(|entry| ENTRY.is_match(entry))
                .map(str::to_owned),
            part,
            error: error_of(record).unwrap_or_default().into_owned(),
            attachments: record["attachments"].as_array().map(Vec::len),
            class: class_label(record["class"].as_str()),
            date: text(&record["date"])
                .or_else(|| text(&record["sent"]))
                .filter(|date| chrono::DateTime::parse_from_rfc3339(date).is_ok())
                .map(str::to_owned),
        }
    }
}

/// What the reader thread counted, sent once it has walked every zip.
#[derive(Debug, Default)]
struct Walked {
    /// Folders, which hold nothing.
    folders: usize,
    /// Items with a report row, and without one, of those read.
    joined: usize,
    unjoined: usize,
    /// Entries listed and not read with no report row, of `unjoined`.
    unjoined_listed: usize,
    /// Items and rows left out by the filters.
    filtered: usize,
    /// Copilot conversations left out by their row's class, unread.
    copilot: usize,
    /// Items and rows not named by `--entry` or `--immutable-id`.
    unselected: usize,
    /// `--entry` and `--immutable-id` values that matched no item.
    unmatched: usize,
    /// The report rows that no entry took, of those the run asks for.
    left: Option<Left>,
    /// `.pst` files read, and the items read of them.
    psts: usize,
    pst_items: usize,
    faults: Faults,
    /// PST items read whose rows differ, and with no Internet message ID.
    ambiguous: usize,
    no_key: usize,
    /// Items read of the `.pst` file being read whose Internet message ID
    /// could not be.
    keys_unread: usize,
    /// PST items not asked for whose Internet message ID could not be read,
    /// so that `keyCopies` may leave them out.
    keys_skipped: usize,
    /// Transcripts read, the messages in them, and those of the transcripts
    /// with text or a picture outside its messages.
    transcripts: usize,
    messages: usize,
    stray: usize,
    /// The items read, when the run stopped at the most it reads.
    full: Option<usize>,
}

/// A worker's mark of one item beyond its record: why it is `unchecked`,
/// when it is, and what was found, for its category.
#[derive(Debug, Clone, Copy)]
struct Marked {
    unchecked: Option<Unchecked>,
    evidence: Evidence,
}

/// An item read into memory, for a worker to parse.
struct Job {
    index: usize,
    /// As `Unread::item`.
    place: usize,
    source: Source,
    content: Content,
}

enum Content {
    /// A `.msg` file.
    Msg(Vec<u8>),
    /// The item, and when copies are looked for, all of it.
    Pst(Box<RawItem>, Option<Box<RawItem>>),
    /// A message of a transcript; `None` for one not of the form known.
    Chat(Option<Box<transcript::Message>>),
}

/// Where a message is in its transcript.
#[derive(Debug, Clone, Copy)]
struct InFile {
    /// From 1.
    position: usize,
    messages: usize,
    /// `Transcript::stray`.
    stray: bool,
}

/// Where an item is, and its place in the report.
struct Source {
    entry: String,
    part: Arc<str>,
    /// Which item of the `.pst` file `entry` it is.
    item: Option<PstItem>,
    /// Which message of the transcript `entry` it is, from 1, and how many
    /// that holds.
    message: Option<InFile>,
    row: Row,
}

struct PstItem {
    nid: u32,
    folder: Option<Arc<str>>,
    /// How many items of the file have its Internet message ID.
    copies: Option<usize>,
}

/// An item's report row.
#[derive(Default)]
struct Row {
    /// Whether it has one; `None` without `--report`.
    joined: Option<bool>,
    /// The row to show.
    shown: Option<Box<ItemRow>>,
    /// All the rows of its Internet message ID, for an item of a `.pst` file.
    shared: Option<Arc<[ItemRow]>>,
}

impl Row {
    /// What a join gave: `None` without `--report`, `Some(None)` when the
    /// report has no row.
    fn taken(row: Option<Option<ItemRow>>) -> Self {
        Self {
            joined: row.as_ref().map(Option::is_some),
            shown: row.flatten().map(Box::new),
            shared: None,
        }
    }

    fn shared(rows: Arc<[ItemRow]>, shown: Box<ItemRow>) -> Self {
        Self {
            joined: Some(true),
            shown: Some(shown),
            shared: Some(rows),
        }
    }

    /// Every row that can be the item's, for selecting and matching.
    fn all(&self) -> &[ItemRow] {
        match (&self.shared, &self.shown) {
            (Some(rows), _) => rows,
            (None, Some(row)) => std::slice::from_ref(row),
            (None, None) => &[],
        }
    }
}

/// What reaches the output thread.
enum Event {
    /// The record of the item at `index`, its place as `Unread::item` has it,
    /// and the worker's mark when it marked the item; when copies are looked
    /// for, a digest of it that only a copy has.
    Record(usize, usize, Value, Option<Marked>, Option<[u8; 32]>),
    /// The reader's counts, sent once, when it has walked every zip.
    Walked(Box<Walked>),
    /// An items zip that could not be opened again; the items before
    /// `index` are written, then the run fails.
    Failed(usize, PurviewError),
}

/// The inputs, opened and read before anything is written.
struct Inputs {
    /// Each items zip's open file and part name.
    parts: Vec<(File, Arc<str>)>,
    join: Option<Join>,
    warnings: Vec<String>,
    /// The entries of every zip that are neither folders nor `.pst` files,
    /// whose items are known only once read.
    items: usize,
}

pub fn run(env: &mut Env, output: &OutputOptions, request: &ReadRequest) -> Result<Produced> {
    if env.stdout_is_terminal {
        return Err(PurviewError::message(
            "export read writes message bodies, which are colleagues' and outside senders' \
             mail, so it does not write them to a terminal; redirect standard output to a file \
             in the data directory",
        ));
    }
    let limits = ZipLimits {
        entries: EXPORT_ZIP_ENTRIES as usize,
        entry_bytes: request.max_entry_bytes,
        total_bytes: u64::MAX,
        ratio: MAX_RATIO,
    };
    let inputs = open_inputs(request, limits)?;
    // A document past the limit is certain to be refused when every item
    // is read: refuse it now, before any warning.
    let selecting = !request.entries.is_empty()
        || !request.immutable_ids.is_empty()
        || !request.filters.is_empty()
        || request.thread_dedup
        || request.dedup;
    let json_limit = env.export_read_probe.json_limit();
    if request.json && !request.force_buffer && !selecting && inputs.items > json_limit {
        return Err(too_many(json_limit));
    }
    // One marker id for a JSON Lines run, with its notice on stderr once;
    // a `--json` document carries its own marker and notice. The id is made
    // before anything is written, as making it can fail.
    let marker = match output.wrap_untrusted && !request.json {
        true => Some(crate::output::untrusted_id()?),
        false => None,
    };
    // Under `--json` the warnings wait until the document is ready, so that
    // a failure leaves stderr empty.
    let warnings = inputs.warnings;
    if !request.json {
        for warning in &warnings {
            let _ = writeln!(env.stderr, "warning: {warning}");
        }
    }
    if let Some(id) = &marker {
        let _ = writeln!(env.stderr, "{}", crate::output::untrusted_notice(id));
    }
    let joining = inputs.join.is_some();
    let jobs = request.jobs.clamp(1, MAX_JOBS);
    let redactor = env.redactor.clone();
    let probe = env.export_read_probe.clone();
    let mut tally = Tally {
        marking: request.matcher.is_some(),
        dedup: request.thread_dedup,
        comparing: request.dedup,
        cut_quoted: request.cut_quoted,
        near_within: request.matcher.as_ref().and_then(Matcher::within),
        ..Tally::default()
    };
    // Parts are numbered in the order the zips were given, whatever the
    // selection leaves of them.
    tally.unread.parts = inputs
        .parts
        .iter()
        .map(|(_, name)| name.to_string())
        .collect();
    // Under `--thread-dedup` and `--dedup` every item is read twice: a kept
    // record says how many copies it stands for, or where they are, and the
    // later copies are known only once they are read. The first pass counts and writes nothing; it
    // reads the same open files and its own copy of the report's rows,
    // and runs no test hook.
    let mut copies = Copies::default();
    // A zip written to meanwhile could differ in what no record shows.
    let state = |(file, _): &(File, Arc<str>)| {
        let now = file.metadata().map_err(unwatched)?;
        Ok((now.len(), now.modified().map_err(unwatched)?))
    };
    let states =
        |parts: &[(File, Arc<str>)]| -> Result<Vec<_>> { parts.iter().map(state).collect() };
    let before = states(&inputs.parts)?;
    if request.thread_dedup || request.dedup {
        let parts = inputs
            .parts
            .iter()
            .map(|(file, part)| (file, part.clone()))
            .collect();
        let source = (limits, parts, inputs.join.clone());
        let quiet = ReadProbe {
            max_items: probe.max_items,
            ..ReadProbe::default()
        };
        copies = pipeline(
            request,
            source,
            &redactor,
            &quiet,
            (jobs, request.dedup),
            |events, permits| count_copies(request, json_limit, events, permits),
        )?;
        tally.uncompared = copies.uncompared;
    }
    let mut buffered: Vec<Value> = Vec::new();
    let parts = inputs
        .parts
        .iter()
        .map(|(file, part)| (file, part.clone()))
        .collect();
    let source = (limits, parts, inputs.join);
    let written = pipeline(
        request,
        source,
        &redactor,
        &probe,
        (jobs, false),
        |events, permits| {
            let sink = (marker.as_deref(), &probe, &copies);
            write_in_order(
                env,
                request,
                sink,
                events,
                permits,
                &mut tally,
                &mut buffered,
            )
        },
    );
    written?;
    if request.dedup && states(&inputs.parts)? != before {
        return Err(read_differently());
    }
    let reasons = reasons(&tally);
    let exit_code = if reasons.is_empty() { 0 } else { 4 };
    if request.json {
        let count = buffered.len();
        // Exit 4 prints the whole envelope, whatever --results-only says,
        // so that the outcome has somewhere to go.
        let options = OutputOptions {
            results_only: output.results_only && reasons.is_empty(),
            ..output.clone()
        };
        let mut document =
            options.untrusted_json_value(Value::Array(buffered), count, &env.redactor)?;
        if let (true, Value::Object(object)) = (tally.marking, &mut document) {
            object.insert("matchSummary".into(), match_summary(&tally));
        }
        if let (false, Value::Object(object)) = (reasons.is_empty(), &mut document) {
            object.insert(
                "outcome".into(),
                json!({"code": "Incomplete", "reasons": reasons}),
            );
        }
        for warning in &warnings {
            let _ = writeln!(env.stderr, "warning: {warning}");
        }
        summary(&mut env.stderr, &tally, joining, &reasons);
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    summary(&mut env.stderr, &tally, joining, &reasons);
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// What a pass reads: the zip limits, each items zip's open file and part
/// name, and the report's rows. A pass takes a handle of its own only when it
/// reaches the part, so that there are never two for every part.
type Inputted<'a> = (ZipLimits, Vec<(&'a File, Arc<str>)>, Option<Join>);

/// One pass over the items: the reader thread and `jobs` workers, with
/// `consume` on the calling thread taking the events and returning each
/// permit. The window is `2 × jobs` items.
fn pipeline<T>(
    request: &ReadRequest,
    (limits, parts, join): Inputted<'_>,
    redactor: &Redactor,
    probe: &ReadProbe,
    (jobs, compare): (usize, bool),
    consume: impl FnOnce(Receiver<Event>, Sender<()>) -> Result<T>,
) -> Result<T> {
    let window = 2 * jobs;
    // The permits are tokens in a channel of `window`: the reader takes
    // one before each item and the output thread puts it back.
    let (permit_tx, permit_rx) = bounded::<()>(window);
    for _ in 0..window {
        permit_tx.send(()).expect("the channel holds the window");
    }
    let (job_tx, job_rx) = bounded::<Job>(window);
    let (event_tx, event_rx) = unbounded::<Event>();
    // Set once the output has stopped, so that the reader opens no more
    // zips and walks no more entries for nothing.
    let stopped = AtomicBool::new(false);
    std::thread::scope(|scope| {
        // A thread the system refuses is the command's error. Returning
        // drops the permits and the receiver, so the threads already
        // started end.
        let refused = |_: std::io::Error| {
            PurviewError::message("export read could not start its threads; try a lower --jobs")
        };
        let mut started = {
            let (event_tx, stopped) = (event_tx.clone(), &stopped);
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    let channels = (&permit_rx, &job_tx, &event_tx);
                    read_zips(
                        (request, compare),
                        limits,
                        parts,
                        join,
                        probe,
                        stopped,
                        channels,
                    )
                })
                .map(drop)
                .map_err(refused)
        };
        for _ in 0..jobs {
            if started.is_err() {
                break;
            }
            let (job_rx, event_tx) = (job_rx.clone(), event_tx.clone());
            started = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    parse_jobs((request, compare), redactor, probe, &job_rx, &event_tx)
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
        let consumed = consume(event_rx, permit_tx);
        stopped.store(true, Ordering::Relaxed);
        consumed
    })
}

/// How many records each kept record stands for under `--thread-dedup`:
/// the records dropped as repeats, by the Internet message ID or the
/// thread key they repeat.
#[derive(Default)]
struct Copies {
    ids: HashMap<[u8; 32], u64>,
    keys: HashMap<[u8; 32], u64>,
    /// Under `--dedup`, the records dropped, and where the other copies are
    /// of each record that has any, by index.
    dropped: HashSet<usize>,
    held: HashMap<usize, Vec<Held>>,
    /// Under `--dedup`, a digest of each record's place: the second pass
    /// must see the same ones.
    places: Vec<u64>,
    /// Messages of which too little could be read to compare them.
    uncompared: usize,
}

/// The most places that one record names under `--dedup`.
pub const MAX_HELD_IN: usize = 1_000;

/// A record, and the digest that only a copy of its message shares.
type Compared = (Value, Option<[u8; 32]>);

/// Texts that many copies share, each held once.
type Shared = HashSet<Arc<str>>;

/// Where a copy of a message is.
struct Held([Option<Arc<str>>; 5]);

impl Held {
    const KEYS: [&str; 5] = ["part", "entry", "item", "folder", "locationId"];

    fn of(record: &Value, shared: &mut Shared) -> Self {
        Self(Self::KEYS.map(|key| {
            let text = record[key].as_str()?;
            if let Some(text) = shared.get(text) {
                return Some(text.clone());
            }
            let text: Arc<str> = text.into();
            shared.insert(text.clone());
            Some(text)
        }))
    }

    fn json(&self) -> Value {
        let texts = self.0.iter().map(|text| json!(text.as_deref()));
        Value::Object(
            Self::KEYS
                .map(str::to_owned)
                .into_iter()
                .zip(texts)
                .collect(),
        )
    }
}

/// Whether the report gives a message an attachment that it does not list.
fn attachments_missing(record: &Value) -> bool {
    record["attachmentsMissing"] == Value::Bool(true)
}

/// A digest of what names one record of the run, and of its error, or that of
/// a message attached to it, and of whether an attachment is missing.
fn place(record: &Value) -> u64 {
    let mut hash = Sha256::new();
    for key in ["kind", "part", "entry", "item", "position"] {
        hash.update(record[key].to_string());
        hash.update([0]);
    }
    hash.update([u8::from(attachments_missing(record))]);
    hash.update(error_of(record).unwrap_or_default().as_bytes());
    let digest: [u8; 32] = hash.finalize().into();
    u64::from_le_bytes(*digest.first_chunk().expect("a digest has 32 bytes"))
}

/// Why `--dedup` stopped: the passes read the same open files, and should the
/// second read them differently, dropping a copy could lose the message.
fn read_differently() -> PurviewError {
    PurviewError::message(
        "the items were not read the same way twice, so --dedup stopped; do not use what it \
         wrote, and run it again",
    )
}

fn unwatched(error: std::io::Error) -> PurviewError {
    PurviewError::message(format!("an items zip could not be read: {}", error.kind()))
}

/// What two records must share, beside the message, for one to stand for
/// both: how `--match` marked them, which can rest on their rows.
fn same_marks(digest: [u8; 32], record: &Value) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(digest);
    for key in [
        "localMatch",
        "matchedTerms",
        "matchedFields",
        "weakFields",
        "matchCategory",
        "nearMatched",
    ] {
        hash.update(record[key].to_string());
        hash.update([0]);
    }
    hash.finalize().into()
}

impl Copies {
    fn note(&mut self, seen: &Seen) {
        let slot = match seen.dropped {
            Some(Repeats::Id(id)) => self.ids.entry(id),
            Some(Repeats::Key(key)) => self.keys.entry(key),
            None => return,
        };
        let count = slot.or_default();
        *count = count.saturating_add(1);
    }

    /// The record itself, and each record dropped as a repeat of the ID
    /// or the key that it was the first to bring.
    fn of(&self, seen: &Seen) -> u64 {
        let count = |counts: &HashMap<[u8; 32], u64>, slot: &Option<[u8; 32]>| {
            slot.as_ref().and_then(|slot| counts.get(slot)).copied()
        };
        1u64.saturating_add(count(&self.ids, &seen.first.0).unwrap_or(0))
            .saturating_add(count(&self.keys, &seen.first.1).unwrap_or(0))
    }
}

/// The first pass of `--thread-dedup`: the records in zip order, as the
/// second pass will see them, with the repeats counted and nothing
/// written. A zip that cannot be read ends the run here, before anything
/// is written: counts from a part of the items would be wrong. So does a
/// `--json` document already past its limit, which the second pass would
/// refuse only after every item had been read twice.
fn count_copies(
    request: &ReadRequest,
    json_limit: usize,
    events: Receiver<Event>,
    permits: Sender<()>,
) -> Result<Copies> {
    let mut copies = Copies::default();
    let mut next = 0;
    let mut kept = 0usize;
    let mut waiting = BTreeMap::<usize, Result<Compared>>::new();
    let mut threads = Threads::default();
    let mut firsts: HashMap<[u8; 32], usize> = HashMap::new();
    let mut shared = Shared::new();
    for event in events.iter() {
        match event {
            Event::Walked(_) => {}
            Event::Record(index, _, record, _, digest) => {
                waiting.insert(index, Ok((record, digest)));
            }
            Event::Failed(index, error) => {
                waiting.insert(index, Err(error));
            }
        }
        while let Some(record) = waiting.remove(&next) {
            let (record, digest) = record?;
            if request.dedup {
                copies.places.push(place(&record));
            }
            let copilot = !request.filters.include_copilot
                && record["class"].as_str().is_some_and(is_copilot_class);
            if is_listed(&record) {
                kept += 1;
                if request.json && !request.force_buffer && kept > json_limit {
                    return Err(too_many(json_limit));
                }
            } else if !copilot {
                // The same as `Threads::see` does, a record that the exit
                // code is about is never dropped.
                let compared = digest.filter(|_| {
                    let id = text(&record["internetMessageId"]).is_some();
                    id && error_of(&record).is_none()
                        && record["joined"] != Value::Bool(false)
                        && !attachments_missing(&record)
                });
                let mut dropped = false;
                let message = request.dedup && record["kind"] == "message";
                copies.uncompared += usize::from(message && compared.is_none());
                if let Some(digest) = compared {
                    match firsts.entry(same_marks(digest, &record)) {
                        Entry::Vacant(first) => {
                            first.insert(next);
                        }
                        Entry::Occupied(mut first) => {
                            let held = Held::of(&record, &mut shared);
                            let others = copies.held.entry(*first.get()).or_default();
                            // Each record is written whole, so what it names
                            // is bounded; the next copy starts another.
                            if others.len() + 1 < MAX_HELD_IN {
                                others.push(held);
                                copies.dropped.insert(next);
                                dropped = true;
                            } else {
                                first.insert(next);
                            }
                        }
                    }
                }
                let seen = match request.dedup {
                    true => Seen::default(),
                    false => threads.see(&record),
                };
                if seen.dropped.is_none() && !dropped {
                    kept += 1;
                    if request.json && !request.force_buffer && kept > json_limit {
                        return Err(too_many(json_limit));
                    }
                }
                copies.note(&seen);
            }
            let _ = permits.send(());
            next += 1;
        }
    }
    if waiting.is_empty() {
        Ok(copies)
    } else {
        // As in the writing pass: not expected.
        Err(PurviewError::message(
            "export read lost track of an item; nothing was written",
        ))
    }
}

fn too_many(limit: usize) -> PurviewError {
    PurviewError::message(format!(
        "--json holds every record in memory and stops at {limit}; use JSON Lines \
         (the default, or --jsonl), or add --force-buffer"
    ))
}

/// Opens every items zip, names its part as `export index` does, checks
/// that it is an items zip and counts its entries; then reads the
/// report whole, under the built-in report limits.
fn open_inputs(request: &ReadRequest, limits: ZipLimits) -> Result<Inputs> {
    let mut names = Parts::default();
    let mut parts = Vec::with_capacity(request.zips.len());
    let mut items = 0;
    let mut psts = Vec::new();
    let mut named_psts = 0;
    for given in &request.zips {
        let (file, part, _) = names.open(given)?;
        // The listing is read from a second handle on the same open file;
        // the reader thread reads the entries through the first.
        let listing = file.try_clone().map_err(unreadable_zip)?;
        let zip = ZipReader::from_file(listing, limits).map_err(|error| match error {
            PurviewError::Io(io) => unreadable_zip(io),
            other => other,
        })?;
        refuse_report_files(zip.names())?;
        items += zip
            .names()
            .iter()
            .enumerate()
            .filter(|(at, name)| {
                !is_folder_entry(name, declared_size(&zip, *at)) && !is_pst_file(name)
            })
            .count();
        for name in zip.names().iter().filter(|name| is_pst_file(name)) {
            named_psts += usize::from(request.entries.contains(name));
            if !request.reports.is_empty() {
                psts.push((part.clone(), name.clone()));
            }
        }
        parts.push((file, Arc::from(part)));
    }
    // An item's number is its own only within one file.
    if !request.items.is_empty() && named_psts > 1 {
        return Err(PurviewError::message(
            "--item needs one .pst file, and more than one part given holds a file with the name \
             given to --entry; give the part of the item alone",
        ));
    }
    let mut warnings = names.warnings();
    let join = match &request.reports[..] {
        [] => None,
        reports => {
            let limits = ReportLimits::from_config(&BTreeMap::new())?;
            Some(read_report(reports, limits, psts, &mut warnings)?)
        }
    };
    Ok(Inputs {
        parts,
        join,
        warnings,
        items,
    })
}

/// The size the zip declares for entry `at`.
fn declared_size(zip: &ZipReader, at: usize) -> u64 {
    zip.declared_sizes(at).map_or(0, |(_, size)| size)
}

/// The reader thread's channels: the permits, the jobs for the workers,
/// and the events for the output thread.
type Channels<'a> = (&'a Receiver<()>, &'a Sender<Job>, &'a Sender<Event>);

/// Why the reader thread stops before the last item.
enum Halt {
    /// The output has stopped, so nothing more will be written.
    Stopped,
    /// The run has read as many items as one run may.
    Full,
}

type Step = std::result::Result<(), Halt>;

/// The error code and detail of an entry that could not be read.
type Unreadable = Option<(&'static str, String)>;

/// The reader thread: each zip in turn, each `.msg` entry and each item of a
/// `.pst` file joined to its row, selected, filtered, then read once it holds
/// a permit. An item refused before parsing gets its record here.
fn read_zips(
    (request, compare): (&ReadRequest, bool),
    limits: ZipLimits,
    parts: Vec<(&File, Arc<str>)>,
    join: Option<Join>,
    probe: &ReadProbe,
    stopped: &AtomicBool,
    channels: Channels<'_>,
) {
    let mut walk = Walk {
        request,
        compare,
        probe,
        stopped,
        channels,
        walked: Walked::default(),
        index: 0,
        admitted: 0,
        entries_seen: BTreeSet::new(),
        ids_seen: BTreeSet::new(),
        items_seen: BTreeSet::new(),
        named_psts: BTreeSet::new(),
    };
    match walk.zips(limits, parts, join) {
        Ok(()) => {}
        Err(Halt::Full) => walk.walked.full = Some(walk.admitted),
        Err(Halt::Stopped) => return,
    }
    let (_, _, events) = walk.channels;
    let _ = events.send(Event::Walked(Box::new(walk.walked)));
}

/// The reader thread's state.
struct Walk<'a> {
    request: &'a ReadRequest,
    /// Whether copies are looked for in this pass.
    compare: bool,
    probe: &'a ReadProbe,
    stopped: &'a AtomicBool,
    channels: Channels<'a>,
    walked: Walked,
    /// The next record's place in the output.
    index: usize,
    /// The items read.
    admitted: usize,
    /// The values of `--entry`, `--immutable-id` and `--item` that matched.
    entries_seen: BTreeSet<&'a str>,
    ids_seen: BTreeSet<&'a str>,
    items_seen: BTreeSet<u32>,
    /// The `.pst` files given that an `--entry` names, by part and entry.
    named_psts: BTreeSet<(String, String)>,
}

impl<'a> Walk<'a> {
    fn zips(
        &mut self,
        limits: ZipLimits,
        parts: Vec<(&File, Arc<str>)>,
        mut join: Option<Join>,
    ) -> Step {
        let given: BTreeSet<String> = parts.iter().map(|(_, part)| part.to_string()).collect();
        for (number, (file, part)) in (1..).zip(parts) {
            self.going()?;
            let opened = file.try_clone().map_err(PurviewError::Io);
            let mut zip = match opened.and_then(|file| ZipReader::from_file(file, limits)) {
                Ok(zip) => zip,
                Err(error) => {
                    let error = match error {
                        PurviewError::Io(io) => unreadable_zip(io),
                        other => other,
                    };
                    let _ = self.channels.2.send(Event::Failed(self.index, error));
                    return Err(Halt::Stopped);
                }
            };
            let names: Vec<String> = zip.names().to_vec();
            let mut psts = 0;
            for (at, name) in names.into_iter().enumerate() {
                self.going()?;
                if is_folder_entry(&name, declared_size(&zip, at)) {
                    self.walked.folders += 1;
                } else if is_pst_file(&name) {
                    psts += 1;
                    self.walked.faults.file(number, psts);
                    if self.request.entries.contains(&name) {
                        let file = (part.to_string(), name.clone());
                        self.named_psts.insert(file);
                    }
                    self.pst(&mut zip, at, psts, &name, &part, &mut join)?;
                } else {
                    self.entry(&mut zip, at, name, &part, &mut join)?;
                }
            }
        }
        match join {
            Some(join) => self.rows_left(join, &given)?,
            None => self.count_unmatched(),
        }
        Ok(())
    }

    /// Whether the output still wants records.
    fn going(&self) -> Step {
        if self.stopped.load(Ordering::Relaxed) {
            return Err(Halt::Stopped);
        }
        Ok(())
    }

    /// Waits for a permit. No permit, or one left over once the output has
    /// stopped, means nothing more will be written.
    fn permit(&mut self) -> Step {
        let (permits, _, _) = self.channels;
        permits.recv().map_err(|_| Halt::Stopped)?;
        self.going()?;
        if let Some(hook) = &self.probe.admitted {
            hook(self.index);
        }
        Ok(())
    }

    /// Waits for a permit to read an item, unless the run has read all it
    /// may.
    fn admit(&mut self) -> Step {
        if self.admitted == self.probe.max_items.unwrap_or(MAX_RUN_ITEMS) {
            return Err(Halt::Full);
        }
        self.permit()?;
        self.admitted += 1;
        Ok(())
    }

    /// Calls the test hook for an item now in memory, or refused unread.
    fn was_read(&self) {
        if let Some(hook) = &self.probe.read {
            hook(self.index);
        }
    }

    fn record(&mut self, place: usize, record: Value) -> Step {
        let (_, _, events) = self.channels;
        let event = Event::Record(self.index, place, record, None, None);
        events.send(event).map_err(|_| Halt::Stopped)?;
        self.index += 1;
        Ok(())
    }

    fn job(&mut self, place: usize, source: Source, content: Content) -> Step {
        let (_, jobs, _) = self.channels;
        let job = Job {
            index: self.index,
            place,
            source,
            content,
        };
        jobs.send(job).map_err(|_| Halt::Stopped)?;
        self.index += 1;
        Ok(())
    }

    /// Whether the run asks for the item with these rows: `entry`, or item
    /// `nid` of the `.pst` file `entry`. One left out is counted. An item
    /// with no row passes every filter, so that it is reported as unjoined
    /// rather than left out unseen; one with several passes when one of them
    /// does. Any of the rows in `maybe` may be its own, so an Immutable ID in
    /// them asks for it.
    fn wants(
        &mut self,
        entry: &str,
        nid: Option<u32>,
        rows: &[ItemRow],
        maybe: &[ItemRow],
    ) -> bool {
        let request = self.request;
        if !self.asked_for(entry, nid, rows, maybe) {
            return false;
        }
        if rows
            .iter()
            .any(|row| request.leaves_out(row.item.class.as_deref()))
        {
            self.walked.copilot += 1;
            return false;
        }
        let filters = &request.filters;
        if !rows.is_empty() && !filters.is_empty() && !rows.iter().any(|row| filters.may_match(row))
        {
            self.walked.filtered += 1;
            return false;
        }
        true
    }

    /// Whether `--entry`, `--item` and `--immutable-id` ask for it.
    fn asked_for(
        &mut self,
        entry: &str,
        nid: Option<u32>,
        rows: &[ItemRow],
        maybe: &[ItemRow],
    ) -> bool {
        let request = self.request;
        if request.selects() {
            let named = request.entries.get(entry);
            self.entries_seen.extend(named.map(String::as_str));
            let named = match nid {
                Some(nid) if named.is_some() && !request.items.is_empty() => {
                    let named = request.items.contains(&nid);
                    self.items_seen.extend(named.then_some(nid));
                    named
                }
                _ => named.is_some(),
            };
            let ids = rows
                .iter()
                .chain(maybe)
                .filter_map(|row| row.item.immutable_id.as_deref());
            let mut ids = ids
                .filter_map(|id| request.immutable_ids.get(id))
                .peekable();
            if !named && ids.peek().is_none() {
                self.walked.unselected += 1;
                return false;
            }
            self.ids_seen.extend(ids.map(String::as_str));
        }
        true
    }

    /// One entry that is not a `.pst` file: a message, or what is listed from
    /// the zip's directory and its row alone.
    fn entry(
        &mut self,
        zip: &mut ZipReader,
        at: usize,
        name: String,
        part: &Arc<str>,
        join: &mut Option<Join>,
    ) -> Step {
        let listed = kind(&name) != "message";
        // The row is taken whether or not the item is then read, so that it
        // does not count as a row with no item.
        let row = Row::taken(join.as_mut().map(|join| join.take(part, &name)));
        let partial = |join: &Join| join.is_failed_copilot(part, &name);
        if row.joined == Some(false)
            && !self.request.filters.include_copilot
            && join.as_ref().is_some_and(partial)
        {
            return Ok(());
        }
        let mut source = Source {
            entry: name,
            part: part.clone(),
            item: None,
            message: None,
            row,
        };
        let mut unread = None;
        if transcript::is_html_entry(&source.entry) {
            // The filters on who and when are asked of each message, since the
            // row's date and sender are the first one's. One that the others
            // leave out is not read, as any other item.
            let rows = source.row.all();
            let shared = self.request.filters.for_whole_file();
            let kept = rows.is_empty() || rows.iter().any(|row| shared.may_match(row));
            let kept = match kept {
                true => self.asked_for(&source.entry, None, rows, &[]),
                false => self.wants(&source.entry, None, rows, &[]),
            };
            if !kept {
                return Ok(());
            }
            match self.transcript(zip, at, source)? {
                Ok(()) => return Ok(()),
                Err((given, error)) => (source, unread) = (given, error),
            }
        }
        let Source { entry, row, .. } = &source;
        // The row says nothing of the messages of a file that was not read.
        if unread.is_none() && !self.wants(entry, None, row.all(), &[]) {
            return Ok(());
        }
        let not_understood = kind(entry) == NOT_UNDERSTOOD;
        if !listed {
            self.admit()?;
        }
        match source.row.joined {
            Some(true) => self.walked.joined += 1,
            // What is not understood is a reason of its own.
            Some(false) if not_understood => {}
            Some(false) => {
                self.walked.unjoined += 1;
                self.walked.unjoined_listed += usize::from(listed);
            }
            None => {}
        }
        if listed {
            self.permit()?;
            self.was_read();
            let mut record = listed_record(&source, declared_size(zip, at));
            if let Some((code, detail)) = unread {
                record["error"] = json!(code);
                record["errorDetail"] = json!(detail);
            }
            return self.record(at + 1, record);
        }
        let read = read_entry_bytes(zip, at, self.request.max_entry_bytes);
        self.was_read();
        match read {
            Ok(bytes) => self.job(at + 1, source, Content::Msg(bytes)),
            Err((code, detail)) => self.record(at + 1, failed(base_record(&source), code, &detail)),
        }
    }

    /// The messages of the HTML file at entry `at`; the source again when it
    /// is not a transcript, and why it could not be read, if it could not.
    fn transcript(
        &mut self,
        zip: &mut ZipReader,
        at: usize,
        source: Source,
    ) -> std::result::Result<std::result::Result<(), (Source, Unreadable)>, Halt> {
        let request = self.request;
        let class = |row: &ItemRow| request.leaves_out(row.item.class.as_deref());
        if source.row.all().iter().any(class) {
            return Ok(Err((source, None)));
        }
        let max = request.max_entry_bytes.min(transcript::MAX_BYTES);
        let read = match read_entry_bytes(zip, at, max).and_then(transcript::read) {
            Ok(read) => read,
            Err(error) => return Ok(Err((source, Some(error)))),
        };
        let Some(read) = read else {
            return Ok(Err((source, None)));
        };
        self.walked.transcripts += 1;
        self.walked.stray += usize::from(read.stray);
        let count = read.messages.len();
        // For a message whose author has no address.
        let any_sender = request.filters.for_any_sender();
        let mut joined = source.row.joined;
        for (position, message) in (1..).zip(read.messages) {
            self.going()?;
            let mut filters = &request.filters;
            if let (Some(row), false) = (&source.row.shown, filters.is_empty()) {
                let mut row = (**row).clone();
                // Whose and when an unreadable one is, is not known.
                if let Some(message) = &message {
                    row.item.date = message.sent();
                    row.date_unreadable = message.sent().is_none();
                    // The row's sender is the first message's.
                    let address = message.from_address().map(str::to_owned);
                    if position > 1 || address.is_some() {
                        row.item.sender = address;
                    }
                    if row.item.sender.is_none() {
                        filters = &any_sender;
                    }
                }
                if message.is_some() && !filters.may_match(&row) {
                    self.walked.filtered += 1;
                    continue;
                }
            }
            self.admit()?;
            self.walked.messages += 1;
            // The file has one row, however many messages.
            match std::mem::take(&mut joined) {
                Some(true) => self.walked.joined += 1,
                Some(false) if !read.stray => self.walked.unjoined += 1,
                _ => {}
            }
            let source = Source {
                entry: source.entry.clone(),
                part: source.part.clone(),
                item: None,
                message: Some(InFile {
                    position,
                    messages: count,
                    stray: read.stray,
                }),
                row: Row {
                    joined: source.row.joined,
                    shown: source.row.shown.clone(),
                    shared: None,
                },
            };
            self.was_read();
            self.job(at + 1, source, Content::Chat(message))?;
        }
        Ok(Ok(()))
    }

    /// The items of the `.pst` file at entry `at`, the `position`th of its
    /// part. They are read here one at a time, as they share the file.
    fn pst(
        &mut self,
        zip: &mut ZipReader,
        at: usize,
        position: usize,
        name: &str,
        part: &Arc<str>,
        join: &mut Option<Join>,
    ) -> Step {
        let compare = self.compare;
        let request = self.request;
        // A file that holds nothing asked for is not opened, and its rows
        // stay in the join, where the selection leaves them out.
        if request.selects() && request.immutable_ids.is_empty() && !request.entries.contains(name)
        {
            self.walked.unselected += usize::from(join.is_none());
            return Ok(());
        }
        let rows = join.as_mut().map(|join| join.take_pst(part, name));
        let max = request.max_entry_bytes;
        // An item that is too large to read still has its row.
        let scan_max = max.max(DEFAULT_MAX_ENTRY_BYTES);
        let mut faults = std::mem::take(&mut self.walked.faults);
        let (walked, left) = with_pst(zip, at, rows, scan_max, &mut faults, |pst, scan| {
            // The rows that a message with no ID may have, one for each ID
            // asked for, found once for the file.
            let mut found = BTreeSet::new();
            let mut keyless = scan.keyless.clone();
            keyless.retain(|row| {
                let id = row.item.immutable_id.as_ref();
                id.is_some_and(|id| request.immutable_ids.contains(id) && found.insert(id.clone()))
            });
            for (place, item) in scan.items.iter().enumerate() {
                self.going()?;
                let joined = scan.joined(place);
                let no_key = matches!(joined, Some(Joined::NoKey));
                let key_unread = matches!(joined, Some(Joined::Unreadable | Joined::TooLarge));
                let ambiguous = matches!(joined, Some(Joined::Ambiguous(_)));
                // An item asked for by one of these may be this one.
                let maybe = match joined {
                    Some(Joined::Ambiguous(rows)) => rows,
                    Some(Joined::NoKey) => &keyless[..],
                    _ => &[],
                };
                let (row, copies) = match joined {
                    None => (Row::default(), None),
                    Some(Joined::Rows {
                        rows,
                        shown,
                        copies,
                    }) => (Row::shared(rows.clone(), shown), Some(copies)),
                    Some(_) => (Row::taken(Some(None)), None),
                };
                if !self.wants(name, Some(item.nid), row.all(), maybe) {
                    self.walked.keys_skipped += usize::from(key_unread);
                    continue;
                }
                if request.leaves_out(item.class.as_deref()) {
                    self.walked.keys_unread += usize::from(key_unread);
                    self.walked.copilot += 1;
                    continue;
                }
                self.admit()?;
                self.walked.keys_unread += usize::from(key_unread);
                match row.joined {
                    Some(true) => self.walked.joined += 1,
                    Some(false) if ambiguous => self.walked.ambiguous += 1,
                    Some(false) if !no_key && !key_unread => self.walked.unjoined += 1,
                    _ => {}
                }
                self.walked.pst_items += 1;
                let source = Source {
                    entry: name.to_owned(),
                    part: part.clone(),
                    item: Some(PstItem {
                        nid: item.nid,
                        folder: item.folder.clone(),
                        copies,
                    }),
                    message: None,
                    row,
                };
                // As the workers do, so that a panic costs one item.
                let read = caught(AssertUnwindSafe(|| {
                    if let Some(hook) = &self.probe.reading_pst {
                        hook(self.index);
                    }
                    pst.item(item.nid, &[], request.options, max)
                }));
                // What it takes to compare it never fails it.
                let whole = (compare && matches!(read, Ok(Ok(_))))
                    .then(|| {
                        let whole = || pst.item(item.nid, &[], ParseOptions::DIGEST, max).ok();
                        caught(AssertUnwindSafe(whole)).unwrap_or_default()
                    })
                    .flatten();
                self.was_read();
                let error = match read {
                    Ok(Ok(raw)) => {
                        self.walked.no_key += usize::from(no_key);
                        self.job(
                            position,
                            source,
                            Content::Pst(Box::new(raw), whole.map(Box::new)),
                        )?;
                        continue;
                    }
                    Ok(Err(error)) => pst_item_error(error, max),
                    Err(_) => PANICKED_PST,
                };
                // It has an error, which is what it is counted under.
                let (code, detail) = error;
                self.record(position, failed(base_record(&source), code, &detail))?;
            }
            Ok(())
        });
        for _ in 0..std::mem::take(&mut self.walked.keys_unread) {
            faults.item();
        }
        self.walked.faults = faults;
        if let Some(join) = join {
            join.put_back(left);
        }
        self.walked.psts += usize::from(walked.is_some());
        walked.unwrap_or(Ok(()))
    }

    /// The rows that no item took: those that Purview did not export get a
    /// record, and the rest are counted.
    fn rows_left(&mut self, join: Join, given: &BTreeSet<String>) -> Step {
        let request = self.request;
        let left = join.left(given, |rows| {
            // A message asked for by name is missed wherever its row says
            // it is; of the others nothing was asked.
            let named: Vec<_> = rows.iter().map(|row| self.selected(row, given)).collect();
            let entry = named.iter().filter_map(|(entry, _)| *entry);
            let id = named.iter().filter_map(|(_, id)| *id);
            if request.selects() && entry.clone().chain(id.clone()).next().is_none() {
                return Verdict::Unselected;
            }
            let copilot = rows
                .iter()
                .any(|row| request.leaves_out(row.item.class.as_deref()));
            let filters = &request.filters;
            let filtered = !filters.is_empty() && !rows.iter().any(|row| filters.may_match(row));
            // Left out, or given a record of its own, it is answered for; an
            // item that is missing is asked for and not found.
            if copilot || filtered || rows.iter().any(ItemRow::not_exported) {
                self.entries_seen.extend(entry);
                self.ids_seen.extend(id);
            }
            match (copilot, filtered) {
                (true, _) => Verdict::Copilot,
                (_, true) => Verdict::Filtered,
                _ => Verdict::Wanted,
            }
        });
        self.walked.copilot += left.copilot;
        self.walked.filtered += left.filtered;
        self.walked.unselected += left.unselected;
        self.count_unmatched();
        for (at, row) in left.not_exported.iter().enumerate() {
            self.permit()?;
            self.record(at + 1, not_exported_record(row))?;
        }
        self.walked.left = Some(left);
        Ok(())
    }

    /// The `--entry` and the `--immutable-id` that name a row. An `--entry`
    /// that names a `.pst` file names every row in it, unless `--item` asks
    /// for some of its items alone. Whether what the path calls a `.pst` is a
    /// file or a folder of that name is not known in a part not given, whose
    /// rows are counted.
    fn selected(
        &self,
        row: &ItemRow,
        given: &BTreeSet<String>,
    ) -> (Option<&'a str>, Option<&'a str>) {
        let request = self.request;
        let path = row.target_path.as_deref().and_then(normalise_target_path);
        let entry = path.and_then(|(part, entry)| {
            // Which of a file's items a row is for is known only by its ID.
            if !request.items.is_empty() {
                return None;
            }
            let own = request.entries.get(&entry);
            own.or_else(|| {
                let is_given = given.contains(&part);
                let mut folders = entry.match_indices('/').map(|(at, _)| &entry[..at]);
                folders.find_map(|file| {
                    let file = request.entries.get(file)?;
                    let is_file = match is_given {
                        true => self.named_psts.contains(&(part.clone(), file.clone())),
                        false => is_pst_file(file),
                    };
                    is_file.then_some(file)
                })
            })
        });
        let id = row.item.immutable_id.as_deref();
        let id = id.and_then(|id| request.immutable_ids.get(id));
        (entry.map(String::as_str), id.map(String::as_str))
    }

    fn count_unmatched(&mut self) {
        let request = self.request;
        self.walked.unmatched = (request.entries.len() - self.entries_seen.len())
            + (request.immutable_ids.len() - self.ids_seen.len())
            + (request.items.len() - self.items_seen.len());
    }
}

/// The error of a PST item that could not be read, and its text.
fn pst_item_error(error: AttachmentError, max: u64) -> (&'static str, Cow<'static, str>) {
    match error {
        AttachmentError::Pst(PstError::TooLarge) => (
            "entryTooLarge",
            format!("the item holds more than {max} bytes").into(),
        ),
        AttachmentError::Pst(PstError::Unreadable(what) | PstError::Unsupported(what)) => {
            ("pstItemUnreadable", what.into())
        }
        _ => ("pstItemUnreadable", "the item could not be read".into()),
    }
}

/// The error of a PST item on which the reader panicked.
const PANICKED_PST: (&str, Cow<'static, str>) = (
    "pstItemUnreadable",
    Cow::Borrowed("the item could not be read: the reader failed on it"),
);

/// A worker thread: parses each item it is given. A panic while parsing
/// becomes that item's error rather than ending the run.
fn parse_jobs(
    (request, compare): (&ReadRequest, bool),
    redactor: &Redactor,
    probe: &ReadProbe,
    jobs: &Receiver<Job>,
    events: &Sender<Event>,
) {
    for mut job in jobs.iter() {
        // Read apart from the record, which is then the one the second pass
        // makes.
        let digest = caught(AssertUnwindSafe(|| match &mut job.content {
            Content::Msg(bytes) if compare => {
                let item = parse_msg_with(bytes, ParseOptions::DIGEST);
                item.ok().and_then(|item| item.digest())
            }
            Content::Pst(_, whole) => {
                let whole = whole.take()?;
                whole.finish(ParseOptions::DIGEST).digest()
            }
            _ => None,
        }));
        let digest = digest.unwrap_or_default();
        let parsed = caught(AssertUnwindSafe(|| {
            if let Some(hook) = &probe.parsing {
                hook(job.index);
            }
            parse_item(&mut job, request, redactor)
        }));
        let (record, marked) = parsed.unwrap_or_else(|_| {
            let record = base_record(&job.source);
            let (pst_code, detail) = PANICKED_PST;
            let code = match job.content {
                Content::Msg(_) => "cfbInvalid",
                Content::Pst(..) => pst_code,
                Content::Chat(_) => TRANSCRIPT_UNREADABLE.0,
            };
            (failed(record, code, &detail), None)
        });
        if events
            .send(Event::Record(job.index, job.place, record, marked, digest))
            .is_err()
        {
            return;
        }
    }
}

/// The calling thread: records put back in zip order, repeats dropped
/// under `--thread-dedup`, the rest written, each permit returned once its
/// item is done with.
fn write_in_order(
    env: &mut Env,
    request: &ReadRequest,
    (marker, probe, copies): (Option<&str>, &ReadProbe, &Copies),
    events: Receiver<Event>,
    permits: Sender<()>,
    tally: &mut Tally,
    buffered: &mut Vec<Value>,
) -> Result<()> {
    let mut next = 0;
    // Records that arrived before an earlier one; the permits bound it to
    // the window.
    let mut waiting: BTreeMap<usize, Result<(usize, Value, Option<Marked>)>> = BTreeMap::new();
    let mut threads = Threads::default();
    for event in events.iter() {
        match event {
            Event::Walked(walked) => tally.walked = *walked,
            Event::Record(index, place, record, marked, _) => {
                waiting.insert(index, Ok((place, record, marked)));
            }
            Event::Failed(index, error) => {
                waiting.insert(index, Err(error));
            }
        }
        while let Some(record) = waiting.remove(&next) {
            let (position, mut record, marked) = record?;
            if request.dedup && copies.places.get(next) != Some(&place(&record)) {
                return Err(read_differently());
            }
            if is_listed(&record) {
                let sink = (marker, probe, &mut *tally, &mut *buffered);
                write_listed(env, request, sink, record, position)?;
                if let Some(hook) = &probe.written {
                    hook(next);
                }
                let _ = permits.send(());
                next += 1;
                continue;
            }
            // An item with no row is known to be a Copilot conversation only
            // once read; its record is dropped here, never written. It was
            // read, so it counts as read, and an error it had still counts,
            // so that the run's exit code does not hide it.
            if !request.filters.include_copilot
                && record["class"].as_str().is_some_and(is_copilot_class)
            {
                tally.copilot += 1;
                tally.read += 1;
                let counts = tally
                    .by_class
                    .entry(class_label(record["class"].as_str()))
                    .or_default();
                counts.0 += 1;
                // Counted, but not listed: the command leaves the item out,
                // so it offers nothing to look at.
                if error_of(&record).is_some() {
                    counts.1 += 1;
                    tally.failed += 1;
                }
                if let Some(hook) = &probe.written {
                    hook(next);
                }
                let _ = permits.send(());
                next += 1;
                continue;
            }
            if let Some(matcher) = &request.matcher {
                count_mark(tally, &mut record, marked, matcher.weak_given());
            }
            let class = class_label(record["class"].as_str());
            let mut failed = error_of(&record).is_some();
            let part = tally.unread.part(&record);
            // Taken before the record is written, which moves it; a record
            // the writer refuses is shown with that error.
            let mut unread = Unread::of(&record, position, part);
            let counts = tally.by_class.entry(class).or_default();
            counts.0 += 1;
            tally.read += 1;
            tally.attachments_missing += usize::from(attachments_missing(&record));
            let seen = match request.dedup {
                true => Seen::default(),
                false => threads.see(&record),
            };
            if seen.dropped.is_some() {
                tally.repeats += 1;
            }
            let copy = copies.dropped.contains(&next);
            tally.copies += usize::from(copy);
            let repeat = copy || request.thread_dedup && seen.dropped.is_some();
            // Each message written names every place it is in.
            if request.dedup && record["kind"] == "message" {
                let own = Held::of(&record, &mut Shared::new());
                let others = copies.held.get(&next).into_iter().flatten();
                record["heldIn"] = std::iter::once(&own)
                    .chain(others)
                    .map(Held::json)
                    .collect();
            }
            // A record with an error keeps its few fields and has no count.
            if request.thread_dedup && !repeat && !failed {
                record["copies"] = json!(copies.of(&seen));
            }
            if repeat {
                // Counted above.
            } else if request.json {
                if !request.force_buffer && buffered.len() == probe.json_limit() {
                    return Err(too_many(probe.json_limit()));
                }
                buffered.push(record);
            } else if !write_line(env, marker, record)? {
                failed = true;
                unread.error = "redactionFailed".into();
            }
            if failed {
                let counts = tally.by_class.entry(class).or_default();
                counts.1 += 1;
                tally.failed += 1;
                tally.unread.note(unread);
            }
            if let Some(hook) = &probe.written {
                hook(next);
            }
            let _ = permits.send(());
            next += 1;
        }
    }
    if request.dedup && next != copies.places.len() {
        return Err(read_differently());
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

/// What `--thread-dedup` has seen (`docs/SPEC.md` section 4.11, "Reading
/// threads"), as SHA-256 digests, so that each costs the same whatever its
/// text.
#[derive(Default)]
struct Threads {
    /// The Internet message IDs of the records kept.
    ids: HashSet<[u8; 32]>,
    /// The thread keys of the records kept.
    keys: HashSet<[u8; 32]>,
}

/// What `Threads` made of one record.
#[derive(Default)]
struct Seen {
    /// What the record repeats, when `--thread-dedup` drops it.
    dropped: Option<Repeats>,
    /// The Internet message ID and the thread key, each when this record
    /// is the first kept with it.
    first: (Option<[u8; 32]>, Option<[u8; 32]>),
}

/// What a dropped record repeats.
enum Repeats {
    Id([u8; 32]),
    Key([u8; 32]),
}

impl Threads {
    /// Whether `record` repeats one kept before; if not, it is noted. A
    /// record with an Internet message ID repeats only a record kept with
    /// the same ID, so that two messages are never taken for one whatever
    /// their order; one without an ID repeats any record kept with its
    /// thread key. A record with an error, with no row in the report given,
    /// or without an attachment its row gives it is never dropped: it is
    /// what the exit code is about.
    fn see(&mut self, record: &Value) -> Seen {
        // It has no identifier of its own: an ID on its row is the file's.
        if record["kind"] == TRANSCRIPT {
            return Seen::default();
        }
        // An unjoined copy, or one whose attachment is missing, is kept whatever it repeats, and noted, so that a
        // later copy is a repeat of it. A copy with an error is kept and not
        // noted, so that a later readable copy is not lost.
        if error_of(record).is_some() {
            return Seen::default();
        }
        let kept = record["joined"] == Value::Bool(false) || attachments_missing(record);
        let key = thread_key(record);
        let id = text(&record["internetMessageId"]).map(|id| digest(id.trim()));
        let repeats = match (id, key) {
            (Some(id), _) => self.ids.contains(&id).then_some(Repeats::Id(id)),
            (None, Some(key)) => self.keys.contains(&key).then_some(Repeats::Key(key)),
            (None, None) => None,
        };
        let mut first = (None, None);
        if kept || repeats.is_none() {
            first = (
                id.filter(|id| self.ids.insert(*id)),
                key.filter(|key| self.keys.insert(*key)),
            );
        }
        Seen {
            dropped: repeats.filter(|_| !kept),
            first,
        }
    }
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// The thread key: the report's `Conversation name`, else the normalised
/// subject; the report's date, else the sent time; and the address the
/// item is from, lowercased. `None` unless all three are there.
fn thread_key(record: &Value) -> Option<[u8; 32]> {
    let conversation = text(&record["conversationName"])
        .map(|name| name.trim().to_lowercase())
        .or_else(|| text(&record["subject"]).map(normalise_subject))
        .filter(|conversation| !conversation.is_empty())?;
    let date = text(&record["date"]).or_else(|| text(&record["sent"]))?;
    let from = text(&record["from"]["address"])
        .or_else(|| text(&record["sender"]["address"]))?
        .trim()
        .to_lowercase();
    Some(digest(&json!([conversation, date, from]).to_string()))
}

/// A subject with its reply and forward prefixes (`RE:`, `FW:`, `FWD:`, in
/// any case and any number) removed, its runs of white space made one
/// space, and lowercased.
fn normalise_subject(subject: &str) -> String {
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^\s*(?:re|fwd?)\s*:\s*").expect("a valid pattern"));
    let mut subject = subject.trim();
    while let Some(found) = PREFIX.find(subject) {
        subject = &subject[found.end()..];
    }
    subject
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// HTML with every URL redacted as in free text, the URL ending where the
/// markup ends it (see below), and a space
/// written after it. The output's own redaction ends a URL only at white
/// space; the space stops it there, so that the markup and text after a
/// URL are kept.
fn urls_in_html(html: &str, redactor: &Redactor) -> String {
    let lower = html.to_ascii_lowercase();
    let mut output = String::with_capacity(html.len());
    let mut position = 0;
    while let Some(found) = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| lower[position..].find(scheme))
        .min()
    {
        let start = position + found;
        // Inside a tag a URL is an attribute value: it ends at the quote that
        // opened the value, or, unquoted, at white space or `>`. Between tags
        // it ends at white space or `<`, which text cannot hold unescaped;
        // quotes there may be part of the URL, so they do not end it.
        let tag = tag_state(&html[..start]);
        let end = html[start..]
            .find(|c: char| {
                // A URL ends only where the markup surely ends it: a query
                // is removed up to that point, so ending earlier could leave
                // part of one, such as a quote inside a query, in the text.
                c.is_whitespace()
                    || match tag {
                        Some(Some(quote)) => c == quote,
                        Some(None) => c == '>',
                        None => c == '<',
                    }
            })
            .map_or(html.len(), |end| start + end);
        output.push_str(&html[position..start]);
        output.push_str(&crate::redact::urls_in_free_text(
            &html[start..end],
            redactor,
        ));
        if html[end..]
            .chars()
            .next()
            .is_some_and(|next| !next.is_whitespace())
        {
            output.push(' ');
        }
        // The scheme alone is at least seven bytes, so this always moves.
        position = end.max(start + 1);
    }
    output.push_str(&html[position..]);
    output
}

/// Where HTML that ends with `before` is: `None` between tags; inside a
/// tag, `Some` of the quote of the attribute value it is in, if any. The
/// tag is read from its `<` with its quotes followed, so that a `>` inside
/// a quoted value does not end it.
fn tag_state(before: &str) -> Option<Option<char>> {
    let open = before.rfind('<')?;
    let mut quote = None;
    for c in before[open..].chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '>' => return None,
            None => {}
        }
    }
    Some(quote)
}

/// The first line that starts quoted reply history (`docs/SPEC.md` section
/// 4.11, "Reading threads").
static QUOTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^(?:From: .+|-----\s*Original Message\s*-----|On .+ wrote:|_{32})[^\S\n]*$")
        .expect("a valid pattern")
});

/// `text` up to the first quoted-reply marker, with the white space before
/// it removed; `None` when it has no marker.
fn cut_quoted(text: &str) -> Option<&str> {
    QUOTED
        .find(text)
        .map(|found| text[..found.start()].trim_end())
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

/// The fields every record has: the entry, its part, whether it joined
/// (`null` without `--report`), and the row's fields (`null` without a
/// row). What places an item in a `.pst` file is `null` for every other.
fn base_record(source: &Source) -> Map<String, Value> {
    let mut record = Map::new();
    let item = source.item.as_ref();
    let kind = match (item, source.message) {
        (_, Some(_)) => TRANSCRIPT,
        (Some(_), None) => "message",
        (None, None) => kind(&source.entry),
    };
    for (key, value) in [
        ("entry", json!(source.entry)),
        ("part", json!(&*source.part)),
        ("kind", json!(kind)),
        ("item", json!(item.map(|item| format!("{:08x}", item.nid)))),
        (
            "folder",
            json!(item.and_then(|item| item.folder.as_deref())),
        ),
        ("joined", json!(source.row.joined)),
        ("keyCopies", json!(item.and_then(|item| item.copies))),
        ("heldIn", Value::Null),
        // Set once the message is read.
        ("attachmentsMissing", Value::Null),
    ] {
        record.insert(key.into(), value);
    }
    if let Some(file) = source.message {
        record.insert("position".into(), json!(file.position));
        record.insert("messages".into(), json!(file.messages));
        record.insert("fileNotUnderstood".into(), json!(file.stray));
    }
    // Set by `mark` when matching; a record that could not be read is
    // marked `unchecked` by the writer.
    record.insert("localMatch".into(), Value::Null);
    record.insert("matchedTerms".into(), Value::Null);
    record.insert("matchedFields".into(), Value::Null);
    record.insert("weakFields".into(), Value::Null);
    record.insert("matchCategory".into(), Value::Null);
    record.insert("nearMatched".into(), Value::Null);
    let fields = source.row.shown.as_deref().map(|row| {
        let mut fields = row.record();
        fields["conversationName"] = json!(row.item.conversation_name);
        fields["exportStatus"] = json!(row.status);
        fields["exportError"] = json!(row.export_error);
        fields
    });
    for key in ROW_FIELDS {
        let value = fields
            .as_ref()
            .and_then(|fields| fields.get(key))
            .cloned()
            .unwrap_or(Value::Null);
        record.insert((*key).into(), value);
    }
    record
}

/// The record of an entry listed and not read, a document
/// (`docs/SPEC.md` section 4.11, "Documents") or one that no reader reads:
/// the fields every record has, the row's class, the size the zip declares
/// and the row's document fields, and no error.
fn listed_record(source: &Source, size: u64) -> Value {
    let mut record = base_record(source);
    let row = source.row.shown.as_deref();
    record.insert(
        "class".into(),
        json!(row.and_then(|row| row.item.class.as_deref())),
    );
    record.insert("size".into(), json!(size));
    record.insert("document".into(), document_fields(row));
    record.insert("error".into(), Value::Null);
    record.insert("errorDetail".into(), Value::Null);
    Value::Object(record)
}

/// The record of a row whose item Purview did not export: no entry, part or
/// size, and what the row says of the item, a message or a file.
fn not_exported_record(row: &ItemRow) -> Value {
    let mut record = base_record(&Source {
        entry: String::new(),
        part: "".into(),
        item: None,
        message: None,
        row: Row::taken(Some(Some(row.clone()))),
    });
    for key in ["entry", "part", "joined"] {
        record.insert(key.into(), Value::Null);
    }
    let item = &row.item;
    let from = item
        .sender
        .as_deref()
        .map(|address| json!({"name": null, "address": address}));
    for (key, value) in [
        ("kind", json!(NOT_EXPORTED)),
        ("class", json!(item.class)),
        ("subject", json!(item.title)),
        ("internetMessageId", json!(item.internet_message_id)),
        ("from", from.unwrap_or(Value::Null)),
        ("size", Value::Null),
        ("document", document_fields(Some(row))),
        ("error", Value::Null),
        ("errorDetail", Value::Null),
    ] {
        record.insert(key.into(), value);
    }
    Value::Object(record)
}

/// Whether a record is of metadata alone, with nothing read: only
/// `listed_record` and `not_exported_record` set `document`.
fn is_listed(record: &Value) -> bool {
    record.get("document").is_some()
}

/// Writes a record of metadata alone: marked `unchecked` when matching, as
/// no text was read; never a repeat under `--thread-dedup`. A record the
/// writer refuses counts as an item with an error.
fn write_listed(
    env: &mut Env,
    request: &ReadRequest,
    (marker, probe, tally, buffered): (Option<&str>, &ReadProbe, &mut Tally, &mut Vec<Value>),
    mut record: Value,
    place: usize,
) -> Result<()> {
    if let Some(matcher) = &request.matcher {
        count_mark(tally, &mut record, None, matcher.weak_given());
    }
    let kind = record["kind"].as_str().unwrap_or_default();
    *match kind {
        NOT_EXPORTED => &mut tally.not_exported,
        NOT_UNDERSTOOD => &mut tally.not_understood,
        _ => &mut tally.documents,
    } += 1;
    let in_email =
        kind == NOT_EXPORTED && super::index::is_in_email(record["exportError"].as_str());
    tally.in_email += usize::from(in_email);
    // A row whose item was not exported is in no part.
    let part = match kind {
        NOT_EXPORTED => 0,
        _ => tally.unread.part(&record),
    };
    let mut unread = Unread::of(&record, place, part);
    if request.json {
        if !request.force_buffer && buffered.len() == probe.json_limit() {
            return Err(too_many(probe.json_limit()));
        }
        buffered.push(record);
    } else if !write_line(env, marker, record)? {
        unread.error = "redactionFailed".into();
        tally.failed += 1;
        tally.unread.note(unread);
    }
    Ok(())
}

/// Entry `index`'s bytes, or the error its record gets.
pub(crate) fn read_entry_bytes(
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
        use std::io::Read as _;
        let mut bytes = Vec::new();
        let limit = max_entry_bytes.saturating_add(1);
        reader
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(read_error)?;
        if bytes.len() as u64 > max_entry_bytes {
            let detail = format!("an entry holds more than {max_entry_bytes} bytes");
            return Err(PurviewError::HostileZip(detail));
        }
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

/// One record: the item's fields, or its error; and its mark, when
/// matching.
fn parse_item(
    job: &mut Job,
    request: &ReadRequest,
    redactor: &Redactor,
) -> (Value, Option<Marked>) {
    let mut record = base_record(&job.source);
    let mut chat = None;
    let item = match &mut job.content {
        Content::Msg(bytes) => match parse_msg_with(bytes, request.options) {
            Ok(item) => item,
            Err(error) => return (failed(record, error.code(), error.detail()), None),
        },
        Content::Pst(raw, _) => std::mem::take(&mut **raw).finish(request.options),
        Content::Chat(None) => {
            let (code, detail) = TRANSCRIPT_UNREADABLE;
            return (failed(record, code, detail), None);
        }
        Content::Chat(Some(message)) => {
            let row = job.source.row.shown.as_deref();
            let class = row.and_then(|row| row.item.class.clone());
            let (item, read) = std::mem::take(&mut **message).finish(class, request.options);
            chat_fields(&mut record, &read, redactor);
            chat = Some(read);
            item
        }
    };
    fill(&mut record, &item, request, redactor);
    // A transcript's files and pictures have fields of their own.
    let rows = job.source.row.all();
    if chat.is_none() && !rows.is_empty() {
        let unknown = || rows.iter().any(|row| row.item.has_attachment.is_none());
        let missing = match item.attachments.is_empty() {
            false => Some(false),
            true if row_has_attachment(rows) => Some(true),
            true if unknown() => None,
            true => Some(false),
        };
        record.insert("attachmentsMissing".into(), json!(missing));
    }
    let mut marked = None;
    if let Some(matcher) = &request.matcher {
        let mut rows = Cow::Borrowed(job.source.row.all());
        if let Some(InFile { position, .. }) = job.source.message {
            // The row's title and sender are the first message's. An author's
            // own address comes before the row's.
            let own = item
                .from
                .as_ref()
                .is_some_and(|from| from.address.is_some());
            for row in rows.to_mut() {
                let first = |_: &String| position == 1;
                row.item.sender = row.item.sender.take().filter(first).filter(|_| !own);
                row.item.title = row.item.title.take().filter(first);
            }
        }
        let cut = request.cut_quoted;
        let (mark, evidence) = mark(matcher, &item, chat.as_ref(), &rows, cut);
        let unchecked = match mark {
            Mark::Unchecked(why) => Some(why),
            _ => None,
        };
        set_mark(&mut record, mark, &evidence, matcher.weak_given());
        marked = Some(Marked {
            unchecked,
            evidence,
        });
    }
    (Value::Object(record), marked)
}

/// Whether any row that can be the item's says that it has an attachment.
fn row_has_attachment(rows: &[ItemRow]) -> bool {
    rows.iter().any(|row| row.item.has_attachment == Some(true))
}

/// An item's local match (`docs/SPEC.md` section 4.11, "Marking local
/// matches"), and what it found, by field ("Counting by field"). Every
/// field is matched on its own: the subject, the conversation topic, the
/// text body before any cut, the HTML body's link targets, the attachments'
/// names, each sender's and recipient's name and address, and the title,
/// sender and conversation name of each report row that can be the item's.
fn mark(
    matcher: &Matcher,
    item: &MsgItem,
    chat: Option<&Chat>,
    rows: &[ItemRow],
    cut: bool,
) -> (Mark, Evidence) {
    let text = item.match_body.as_ref().unwrap_or(&item.body).text();
    let links = item.link_targets.iter().map(String::as_str);
    let whole: Vec<&str> = text.into_iter().chain(links).collect();
    // The body field is the body as `--cut-quoted` writes it. A cut body
    // leaves out the link targets, which cannot be placed before or after
    // the cut.
    let cut_text = text.filter(|_| cut).and_then(cut_quoted);
    let body = cut_text.map_or_else(|| whole.clone(), |cut| vec![cut]);
    let mut from = names(item.from.iter().chain(&item.sender));
    from.extend(rows.iter().filter_map(|row| row.item.sender.as_deref()));
    let mut subject: Vec<&str> = [item.subject.as_deref(), item.conversation_topic.as_deref()]
        .into_iter()
        .flatten()
        .collect();
    subject.extend(rows.iter().flat_map(|row| {
        [
            row.item.title.as_deref(),
            row.item.conversation_name.as_deref(),
        ]
        .into_iter()
        .flatten()
    }));
    let files = chat.map_or(&[][..], |chat| &chat.files);
    let attachments: Vec<&str> = item
        .attachments
        .iter()
        .filter_map(|attachment| attachment.name.as_deref())
        .chain(files.iter().flat_map(|file| file.name.as_deref()))
        .chain(files.iter().map(|file| file.url.as_str()))
        .collect();
    let reactions = chat.map_or(&[][..], |chat| &chat.reactions);
    let reactions = names(reactions.iter().map(|reaction| &reaction.by));
    let (to, cc, bcc) = (names(&item.to), names(&item.cc), names(&item.bcc));
    let attached = AttachedText::of(item, cut);
    let fields: [(Field, &[&str]); 9] = [
        (Field::Body, &body),
        (Field::Subject, &subject),
        (Field::From, &from),
        (Field::To, &to),
        (Field::Cc, &cc),
        (Field::Bcc, &bcc),
        (Field::AttachmentNames, &attachments),
        (Field::AttachedMessage, &attached.shown),
        (Field::Reactions, &reactions),
    ];
    // The terms found anywhere: the whole body, and every field but the
    // body as cut. Without a cut the body field's hits are the whole body's.
    let whole_hits = matcher.hits(whole.iter().copied());
    let mut hits = whole_hits.clone();
    // What a cut left out of an attached message's body.
    let cut_hits = matcher.hits(attached.cut.iter().copied());
    for (hit, found) in hits.iter_mut().zip(cut_hits) {
        *hit |= found;
    }
    let mut evidence = Evidence {
        text_read: text.is_some(),
        // The `.msg` is the primary evidence: the row's `Has attachment`
        // counts only when the `.msg` lists no attachment at all.
        files: attached.unread
            || !files.is_empty()
            || chat.is_some_and(|chat| chat.pictures)
            || (item.attachments.is_empty() && row_has_attachment(rows)),
        ..Evidence::default()
    };
    for (field, values) in fields {
        let found = match (field, cut_text) {
            (Field::Body, None) => whole_hits.clone(),
            _ => matcher.hits(values.iter().copied()),
        };
        if found.contains(&true) {
            evidence.strong.insert(field);
        }
        if field != Field::Body {
            for (hit, found) in hits.iter_mut().zip(found) {
                *hit |= found;
            }
        }
        if matcher.weak_found(values.iter().copied()) {
            evidence.weak.insert(field);
        }
    }
    let found = matcher.shown(&hits);
    evidence.matched = !found.is_empty();
    // Measured in the body field as `matchedFields` reads it, each string
    // on its own, and only where a term is in it; unknown when no text
    // body was read.
    if matcher.within().is_some() && evidence.text_read {
        evidence.near =
            Some(evidence.strong.contains(Field::Body) && matcher.near_found(body.iter().copied()));
    }
    let mark = if !found.is_empty() {
        Mark::Matched(found)
    } else if !evidence.text_read {
        Mark::Unchecked(Unchecked::NoText)
    } else if evidence.files {
        Mark::Unchecked(Unchecked::Attachments)
    } else if !matcher.decidable() {
        Mark::Unchecked(Unchecked::Query)
    } else {
        Mark::NotMatched
    };
    evidence.unchecked = matches!(mark, Mark::Unchecked(_));
    (mark, evidence)
}

/// The text of the messages attached to an item, at every level.
#[derive(Default)]
struct AttachedText<'a> {
    /// The strings of the field `attachedMessage`: each message's subject,
    /// conversation topic, people, body as `--cut-quoted` writes it with its
    /// link targets when nothing was cut, and attachments' names.
    shown: Vec<&'a str>,
    /// The whole bodies, with their link targets, that a cut shortened.
    cut: Vec<&'a str>,
    /// Whether a file is attached at any level, the item's own included, or
    /// a message attached has no text that could be read.
    unread: bool,
}

impl<'a> AttachedText<'a> {
    fn of(item: &'a MsgItem, cut: bool) -> Self {
        let mut text = Self::default();
        text.add(item, cut);
        text
    }

    /// Adds what is attached to `item`.
    fn add(&mut self, item: &'a MsgItem, cut: bool) {
        for attachment in &item.attachments {
            let message = match attachment.message.as_deref() {
                Some(Attached::Read(message)) => message,
                _ => {
                    self.unread = true;
                    continue;
                }
            };
            let subjects = [
                message.subject.as_deref(),
                message.conversation_topic.as_deref(),
            ];
            self.shown.extend(subjects.into_iter().flatten());
            let people = message.from.iter().chain(&message.sender);
            let people = people.chain(&message.to).chain(&message.cc);
            self.shown.extend(names(people.chain(&message.bcc)));
            let files = message.attachments.iter();
            self.shown
                .extend(files.filter_map(|file| file.name.as_deref()));
            let body = message.match_body.as_ref().unwrap_or(&message.body);
            let links = message.link_targets.iter().map(String::as_str);
            match body.text() {
                None => self.unread = true,
                Some(text) => match cut.then(|| cut_quoted(text)).flatten() {
                    Some(short) => {
                        self.shown.push(short);
                        self.cut.extend(std::iter::once(text).chain(links));
                    }
                    None => self.shown.extend(std::iter::once(text).chain(links)),
                },
            }
            self.add(message, cut);
        }
    }
}

/// Each mailbox's name and address, those it has.
fn names<'a>(mailboxes: impl IntoIterator<Item = &'a Mailbox>) -> Vec<&'a str> {
    mailboxes
        .into_iter()
        .flat_map(|mailbox| [mailbox.name.as_deref(), mailbox.address.as_deref()])
        .flatten()
        .collect()
}

/// Sets a record's `localMatch`, `matchedTerms`, `matchedFields`,
/// `matchCategory`, `nearMatched` (`null` without `--near`) and, with
/// `--match-weak`, `weakFields`.
fn set_mark(record: &mut Map<String, Value>, mark: Mark, evidence: &Evidence, weak: bool) {
    record.insert("localMatch".into(), json!(mark.name()));
    let terms = match mark {
        Mark::Matched(terms) => terms,
        _ => Vec::new(),
    };
    record.insert("matchedTerms".into(), json!(terms));
    record.insert("matchedFields".into(), json!(evidence.strong.names()));
    record.insert("matchCategory".into(), json!(evidence.category().name()));
    record.insert("nearMatched".into(), json!(evidence.near));
    if weak {
        record.insert("weakFields".into(), json!(evidence.weak.names()));
    }
}

/// Counts a record's mark and category; one the worker did not mark could
/// not be read, and is marked `unchecked` here.
fn count_mark(tally: &mut Tally, record: &mut Value, marked: Option<Marked>, weak: bool) {
    // Nothing was read of a record the worker did not mark, which makes it
    // `unchecked` in its category too.
    let evidence = marked.map_or_else(Evidence::default, |marked| marked.evidence);
    let category = evidence.category();
    let at = Category::ALL
        .iter()
        .position(|known| *known == category)
        .expect("every category is listed");
    tally.categories[at][usize::from(!evidence.sender())] += 1;
    tally.bodies_cut += bodies_cut(record);
    if let Some(near) = evidence.near {
        tally.near_body += usize::from(evidence.strong.contains(Field::Body));
        tally.near_matched += usize::from(near);
    }
    match record["localMatch"].as_str() {
        Some("matched") => tally.matched += 1,
        Some("notMatched") => tally.not_matched += 1,
        _ => {
            let why = marked
                .and_then(|marked| marked.unchecked)
                .unwrap_or(Unchecked::NoText);
            if let Value::Object(record) = record {
                if record["localMatch"].is_null() {
                    set_mark(record, Mark::Unchecked(why), &evidence, weak);
                }
            }
            *tally.unchecked.entry(why).or_default() += 1;
        }
    }
}

/// The error of a record, or of the first attachment, at any level, that has
/// one.
fn error_of(record: &Value) -> Option<Cow<'_, str>> {
    if let Some(code) = record["error"].as_str() {
        return Some(code.into());
    }
    let attachments = record["attachments"].as_array()?;
    attachments.iter().find_map(|attachment| {
        let code = error_of(&attachment["message"])?;
        Some(match code {
            Cow::Borrowed(code) if attachment["embedded"] == true => {
                format!("{code} in an attached message").into()
            }
            Cow::Borrowed(code) => format!("{code} in an attachment").into(),
            nested => nested,
        })
    })
}

/// How many bodies of a record were cut, its own and those of the messages
/// attached to it.
fn bodies_cut(record: &Value) -> usize {
    let attached = record["attachments"].as_array().into_iter().flatten();
    usize::from(record["quotedCut"] == Value::Bool(true))
        + attached
            .map(|attachment| bodies_cut(&attachment["message"]))
            .sum::<usize>()
}

/// A transcript message that is not of the form known.
const TRANSCRIPT_UNREADABLE: (&str, &str) = (
    "transcriptUnreadable",
    "the message does not have the form of a Teams transcript that is known",
);

/// The fields that only a transcript's message has.
fn chat_fields(record: &mut Map<String, Value>, chat: &Chat, redactor: &Redactor) {
    // The whole text is the address, spaces and all, so its query is cut here.
    let url = |url: &str| {
        let end = url.find(['?', '#']).unwrap_or(url.len());
        let query = if url[end..].starts_with('?') {
            "?REDACTED"
        } else {
            ""
        };
        crate::redact::urls_in_free_text(&url[..end], redactor) + query
    };
    let files = chat.files.iter();
    let files = files.map(|file| json!({"name": file.name, "url": url(&file.url)}));
    let reactions = chat.reactions.iter().map(|reaction| {
        json!({
            "name": reaction.by.name,
            "address": reaction.by.address,
            "reaction": reaction.reaction,
            "dateText": reaction.date_text,
        })
    });
    for (key, value) in [
        ("messageLabel", json!(chat.label)),
        ("dateText", json!(chat.date_text)),
        ("toCount", json!(chat.to_count)),
        ("reactions", reactions.collect()),
        ("fileLinks", files.collect()),
        ("hasPicture", json!(chat.pictures)),
    ] {
        record.insert(key.into(), value);
    }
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

/// The keys of a message attached to another, as those of an item.
const ATTACHED_KEYS: &[&str] = &[
    "class",
    "subject",
    "conversationTopic",
    "internetMessageId",
    "from",
    "sender",
    "to",
    "cc",
    "bcc",
    "sent",
    "received",
    "attachments",
    "body",
    "bodySource",
    "bodyTruncated",
    "quotedCut",
    "error",
    "errorDetail",
];

/// An attachment's `message`: `null` for a file, else the attached message's
/// fields, or its error alone.
fn attached_message(
    attached: Option<&Attached>,
    request: &ReadRequest,
    redactor: &Redactor,
) -> Value {
    let mut fields = Map::new();
    match attached {
        None => return Value::Null,
        Some(Attached::Read(message)) => {
            fill(&mut fields, message, request, redactor);
            fields.retain(|key, _| ATTACHED_KEYS.contains(&key.as_str()));
        }
        Some(Attached::Unread { code, detail }) => {
            for key in ATTACHED_KEYS {
                fields.insert((*key).into(), Value::Null);
            }
            return failed(fields, code, detail);
        }
    }
    Value::Object(fields)
}

fn fill(
    record: &mut Map<String, Value>,
    item: &MsgItem,
    request: &ReadRequest,
    redactor: &Redactor,
) {
    let time = |time: &Option<chrono::DateTime<chrono::Utc>>| {
        time.map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    };
    // Quoted history is cut from text, never from HTML, which `cli`
    // refuses with `--cut-quoted`.
    let mut quoted_cut = false;
    let text = item.body.text().map(|text| match &item.body {
        Body::HtmlSource(_) => text,
        _ if request.cut_quoted => match cut_quoted(text) {
            Some(cut) => {
                quoted_cut = true;
                cut
            }
            None => text,
        },
        _ => text,
    });
    // Every URL in the body loses its query here, before the body is cut,
    // so that a query neither survives as an OData option of a body that
    // is one URL alone nor takes the place of text under the cap.
    let text = text.map(|text| match &item.body {
        Body::HtmlSource(_) => urls_in_html(text, redactor),
        _ => crate::redact::urls_in_free_text(text, redactor),
    });
    let max_body_chars = request.max_body_chars;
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
                    .map(|attachment| {
                        json!({
                            "name": attachment.name,
                            "size": attachment.size,
                            "contentType": attachment.content_type,
                            "embedded": attachment.embedded,
                            "message": attached_message(
                                attachment.message.as_deref(),
                                request,
                                redactor,
                            ),
                        })
                    })
                    .collect(),
            ),
        ),
        ("headers", json!(item.headers)),
        ("body", json!(body)),
        ("bodySource", json!(item.body.source())),
        ("bodyTruncated", json!(truncated)),
        ("quotedCut", json!(quoted_cut)),
        ("error", json!(error)),
        ("errorDetail", json!(detail)),
    ] {
        record.insert(key.into(), value);
    }
}

fn write_line(env: &mut Env, marker: Option<&str>, record: Value) -> Result<bool> {
    // A record replaced because it held a secret keeps its mark, which is
    // one of three fixed words and the terms given.
    crate::output::write_json_line(
        &mut env.stdout,
        &env.redactor,
        marker,
        record,
        &[
            "entry",
            "part",
            "kind",
            "item",
            "position",
            "messages",
            "localMatch",
            "matchedTerms",
            "matchedFields",
            "weakFields",
            "matchCategory",
            "nearMatched",
            "heldIn",
            "attachmentsMissing",
        ],
    )
}

/// What `addressOnly` bounds (Derived): with `--cut-quoted` a reply whose
/// quoted history names the person can be `addressOnly`, so the count is an
/// upper bound; without it, any quoted message naming them makes the reply
/// `bodyMatched`, so it is a lower bound. Either holds only for the terms
/// given, the quote markers the cut recognises and the text read: quoted
/// history in another style, or a form of the name not searched for, can
/// each hide a mention.
fn address_bound(tally: &Tally) -> &'static str {
    if tally.cut_quoted {
        "upper"
    } else {
        "lower"
    }
}

/// The `--json` document's `matchSummary`: the counts by field, numbers and
/// fixed words only.
fn match_summary(tally: &Tally) -> Value {
    let mut categories = Map::new();
    for (category, [sender, other]) in Category::ALL.iter().zip(tally.categories) {
        categories.insert(
            category.name().into(),
            json!({"senderMatched": sender, "senderNotMatched": other}),
        );
    }
    json!({
        "cutQuoted": tally.cut_quoted,
        "bodiesCut": tally.bodies_cut,
        "addressOnlyBound": address_bound(tally),
        "categories": categories,
        "near": tally.near_within.map(|within| json!({
            "within": within,
            "bodyMatched": tally.near_body,
            "nearMatched": tally.near_matched,
        })),
    })
}

/// The summary's counts by field, after the marks line.
fn category_lines(log: &mut dyn Write, tally: &Tally) {
    let cut = if tally.cut_quoted {
        format!(
            "with --cut-quoted, which cut {} bod{}",
            tally.bodies_cut,
            if tally.bodies_cut == 1 { "y" } else { "ies" }
        )
    } else {
        "without --cut-quoted, so quoted history counts as body".to_owned()
    };
    let _ = writeln!(
        log,
        "  local match by field, {cut}; addressOnly is a{} {} bound only for the terms given, \
         the quote markers recognised and the text read:",
        if tally.cut_quoted { "n" } else { "" },
        address_bound(tally)
    );
    for (category, [sender, other]) in Category::ALL.iter().zip(tally.categories) {
        let _ = writeln!(
            log,
            "    {}: {} ({sender} where the sender matched)",
            category.name(),
            sender + other
        );
    }
    if let Some(within) = tally.near_within {
        let _ = writeln!(
            log,
            "  near: of the {} record{} with a term in the body, {} ha{} a --near term within \
             {within} word{} of one",
            tally.near_body,
            if tally.near_body == 1 { "" } else { "s" },
            tally.near_matched,
            if tally.near_matched == 1 { "s" } else { "ve" },
            if within == 1 { "" } else { "s" },
        );
    }
}

/// The exit-4 reasons, with counts only.
fn reasons(tally: &Tally) -> Vec<Value> {
    let walked = &tally.walked;
    let mut reasons = unread_reasons(
        tally.not_understood,
        walked.stray,
        tally.not_exported,
        tally.in_email,
    );
    let mut add = |code: &str, count: usize, one: &str, many: &str| {
        if count > 0 {
            let text = if count == 1 { one } else { many };
            reasons.push(json!({"code": code, "message": format!("{count} {text}")}));
        }
    };
    add(
        "ItemsFailed",
        tally.failed,
        "item has an error",
        "items have an error",
    );
    add(
        "AttachmentsMissing",
        tally.attachments_missing,
        "message has an attachment according to the report and lists none, so look at it: its \
         attachmentsMissing is true",
        "messages have an attachment according to the report and list none, so look at each: \
         their attachmentsMissing is true",
    );
    // With any entry that is listed and not read, the count is of entries.
    let split = format!(
        "no row in the report: {} {} read and {} listed",
        walked.unjoined - walked.unjoined_listed,
        if walked.unjoined - walked.unjoined_listed == 1 {
            "item"
        } else {
            "items"
        },
        walked.unjoined_listed,
    );
    let (one, many) = match walked.unjoined_listed {
        0 => (
            "item read has no row in the report".to_owned(),
            "items read have no row in the report".to_owned(),
        ),
        _ => (
            format!("entry has {split}"),
            format!("entries have {split}"),
        ),
    };
    add("ItemsUnjoined", walked.unjoined, &one, &many);
    add(
        "SelectionUnmatched",
        walked.unmatched,
        "--entry, --item or --immutable-id value matched no item",
        "--entry, --item or --immutable-id values matched no item",
    );
    for (code, message) in pst_reasons(&walked.faults, walked.ambiguous, walked.no_key) {
        reasons.push(json!({"code": code, "message": message}));
    }
    if let Some(items) = walked.full {
        let message = format!(
            "the run stopped after {items} items, the most one run reads; nothing after them was \
             read, and no report row was checked for its item"
        );
        reasons.push(json!({"code": "TooManyItems", "message": message}));
    }
    for (code, message) in walked.left.iter().flat_map(Left::reasons) {
        reasons.push(json!({"code": code, "message": message}));
    }
    reasons
}

/// The items with an error: each was not read, and may be what the
/// search matched, since Purview's index reads text in images and attached
/// files (docs/api-notes.md; Derived). Each is shown by its place, its
/// part's number and, in the form exports give, its entry; no name from
/// the export or the message.
fn unread_lines(log: &mut dyn Write, unread: &UnreadList) {
    if unread.total == 0 {
        return;
    }
    let _ = writeln!(
        log,
        "  not read, so look at each or report it as unread before the export is removed: {}",
        unread.total
    );
    for item in &unread.shown {
        let attachments = match item.attachments {
            None => "attachment count unknown".to_owned(),
            Some(0) => "no attachment".to_owned(),
            Some(1) => "1 attachment".to_owned(),
            Some(count) => format!("{count} attachments"),
        };
        let entry = item
            .entry
            .as_deref()
            .map_or(String::new(), |entry| format!(" ({entry})"));
        let name = match (&item.nid, item.message) {
            (Some(nid), _) => format!("{nid} of PST file {}", item.item),
            (None, Some(message)) => format!("{}, message {message},", item.item),
            (None, None) => item.item.to_string(),
        };
        let _ = writeln!(
            log,
            "    item {name}{entry} {}: {}, {attachments}, {}, {}",
            match item.part {
                0 => "of those not exported".to_owned(),
                part => format!("in part {part}"),
            },
            item.error,
            item.class,
            item.date.as_deref().unwrap_or("no date")
        );
    }
    if unread.total > unread.shown.len() {
        let _ = writeln!(log, "    and {} more", unread.total - unread.shown.len());
    }
    for (any, item, file) in [
        (unread.attachments, "", ".msg"),
        (unread.pst_attachments, "--item <item> ", ".pst file"),
    ] {
        if any {
            let _ = writeln!(
                log,
                "  'purview export attachment <items.zip> --entry <entry> {item}--out <dir>' \
                 writes an attachment out; or open the {file} the entry names"
            );
        }
    }
}

fn summary(log: &mut dyn Write, tally: &Tally, joining: bool, reasons: &[Value]) {
    let walked = &tally.walked;
    let _ = writeln!(
        log,
        "export read: {} item{} read, {} with an error{}",
        tally.read,
        if tally.read == 1 { "" } else { "s" },
        tally.failed,
        match walked.folders {
            0 => String::new(),
            1 => "; 1 empty folder not listed".to_owned(),
            folders => format!("; {folders} empty folders not listed"),
        }
    );
    if walked.psts > 0 {
        let _ = writeln!(
            log,
            "  items in PST files: {}, in {} file{}",
            walked.pst_items,
            walked.psts,
            if walked.psts == 1 { "" } else { "s" }
        );
    }
    if walked.transcripts > 0 {
        let _ = writeln!(
            log,
            "  Teams transcripts: {} message{} in {} file{}",
            walked.messages,
            if walked.messages == 1 { "" } else { "s" },
            walked.transcripts,
            if walked.transcripts == 1 { "" } else { "s" }
        );
    }
    if walked.keys_skipped > 0 {
        let _ = writeln!(
            log,
            "  warning: the Internet message ID of {} PST item{} not asked for could not be read, \
             so keyCopies may be too low",
            walked.keys_skipped,
            if walked.keys_skipped == 1 { "" } else { "s" }
        );
    }
    if tally.documents > 0 {
        let _ = writeln!(
            log,
            "  documents: {}, each from the zip's directory and its report row, not read; \
             'purview export document <items.zip> --entry <entry> --out <dir>' writes one out",
            tally.documents
        );
    }
    if joining {
        let _ = writeln!(
            log,
            "  joined to the report: {}; with no report row: {}",
            walked.joined,
            walked.unjoined + walked.ambiguous + walked.no_key
        );
    } else {
        let _ = writeln!(log, "  {NO_REPORT}");
        if tally.not_understood > 0 {
            let _ = writeln!(log, "  {CLASS_UNKNOWN}");
        }
        let _ = writeln!(
            log,
            "  no --report: {} are null in every record; sent and received are each message's \
             own times",
            row_fields()
        );
    }
    if walked.filtered > 0 {
        let _ = writeln!(log, "  left out by the filters: {}", walked.filtered);
    }
    let copilot = walked.copilot + tally.copilot;
    if copilot > 0 {
        let _ = writeln!(
            log,
            "  Copilot conversations left out: {copilot} (--include-copilot writes them)"
        );
    }
    let _ = writeln!(log, "  note: {}", crate::commands::action::CHANNEL_GAP);
    if walked.unselected > 0 || walked.unmatched > 0 {
        let _ = writeln!(
            log,
            "  not asked for: {}; asked for and not found: {}",
            walked.unselected, walked.unmatched
        );
    }
    if tally.marking {
        let unchecked = |why| tally.unchecked.get(&why).copied().unwrap_or(0);
        let _ = writeln!(
            log,
            "  marked by local match: {} matched, {} not matched, {} unchecked ({} with no text \
             read, {} with attachments not read, {} where the query can match without a term)",
            tally.matched,
            tally.not_matched,
            tally.unchecked.values().sum::<usize>(),
            unchecked(Unchecked::NoText),
            unchecked(Unchecked::Attachments),
            unchecked(Unchecked::Query),
        );
        category_lines(log, tally);
    }
    if tally.comparing {
        let _ = writeln!(
            log,
            "  copies dropped by --dedup, each named in heldIn: {}",
            tally.copies
        );
        if tally.uncompared > 0 {
            let _ = writeln!(
                log,
                "  messages not compared, each written: {} (no Internet message ID or report row, \
                 not all of it could be read, or its attachment is missing)",
                tally.uncompared
            );
        }
    } else if tally.repeats > 0 && tally.dedup {
        let _ = writeln!(
            log,
            "  repeats dropped by --thread-dedup: {}",
            tally.repeats
        );
    } else if tally.repeats > 0 {
        let _ = writeln!(
            log,
            "  records that repeat an earlier one: {}; --thread-dedup drops them and gives \
             each kept record its copies",
            tally.repeats
        );
    }
    for (class, (read, failed)) in &tally.by_class {
        let _ = writeln!(log, "  {}: {read} read, {failed} with an error", class);
    }
    unread_lines(log, &tally.unread);
    for reason in reasons {
        let _ = writeln!(
            log,
            "incomplete: {}: {}",
            reason["code"].as_str().unwrap_or_default(),
            reason["message"].as_str().unwrap_or_default()
        );
    }
}

//! `purview export index <items.zip>... [--report <…>]` (`docs/SPEC.md`
//! sections 3.5 and 4.8): local, no sign-in. Lists the items entries of an
//! export's items zips from their central directories, without reading
//! any message, and joins each to its row of the export's report through
//! `Target path`. Documents (`join::is_document_entry`) are listed and
//! joined the same way, and their records add `document`. A `.pst` file is
//! opened, and each of its items listed from its folders' tables, with no
//! message read but, with `--report`, its Internet message ID. One JSON Lines
//! record per entry or item, or one document with `--json`, and a summary
//! on stderr.

use std::collections::BTreeSet;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::join::{
    is_document_entry, is_folder_entry, is_pst_file, is_pst_part_name, kind, Join, Left, Verdict,
    NOT_EXPORTED, NOT_UNDERSTOOD, TRANSCRIPT,
};
use super::pst::{with_pst, Faults, Joined};
use super::read::read_entry_bytes;
use super::transcript::{self, is_html_entry};
use crate::commands::parse::JSON_MAX_RECORDS;
use crate::commands::Produced;
use crate::download::manifest::Manifest;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::output::OutputOptions;
use crate::pst::Listed;
use crate::report::items::{self, is_copilot_class, DocumentFields, Filters, ItemRow};
use crate::report::ReportLimits;
use crate::zipread::{ZipLimits, ZipReader};

/// The fields a record takes from its report row, `null` when it has
/// none, so that every record has the same keys.
const ROW_FIELDS: [&str; 16] = [
    "key",
    "keyKind",
    "class",
    "date",
    "sender",
    "senderDomain",
    "recipientCount",
    "title",
    "conversationType",
    "workload",
    "hasAttachment",
    "immutableId",
    "internetMessageId",
    "locationId",
    "exportStatus",
    "exportError",
];

/// The fields of a PST item, `null` on every other record.
const ITEM_FIELDS: [&str; 6] = [
    "item",
    "folder",
    "itemClass",
    "itemSize",
    "itemDelivered",
    "keyCopies",
];

/// The checked arguments.
#[derive(Debug, Clone)]
pub struct IndexRequest {
    pub zips: Vec<PathBuf>,
    /// The export's report: its `Reports-…zip` part, or an `Items_N_*.csv`
    /// file taken out of it.
    pub reports: Vec<PathBuf>,
    /// One document rather than JSON Lines.
    pub json: bool,
    pub force_buffer: bool,
    /// List Copilot conversations too; without it, an entry whose row's
    /// class is one is counted and not listed, because its title can hold
    /// the prompt.
    pub include_copilot: bool,
}

/// The most bytes read of one PST item for its Internet message ID, as
/// `export read` allows for a whole item by default.
const ITEM_BYTES: u64 = super::read::DEFAULT_MAX_ENTRY_BYTES;

/// One zip's entries.
struct Listing {
    entries: Vec<Entry>,
    /// The number of folders, which are not among them.
    folders: usize,
    /// The zip's own open file, when it holds `.pst` or HTML files to read.
    file: Option<std::fs::File>,
}

struct Entry {
    /// Its place in the zip.
    index: usize,
    name: String,
    compressed: u64,
    size: u64,
}

/// What the run counted.
#[derive(Debug, Default)]
struct Tally {
    listed: usize,
    joined: usize,
    /// Entries with no row in the report.
    unjoined: usize,
    /// Folders, which hold nothing.
    folders: usize,
    /// Entries listed whose content no reader reads.
    not_understood: usize,
    /// Teams transcripts listed, the messages in them, and those of them
    /// with text or a picture outside its messages.
    transcripts: usize,
    messages: usize,
    stray: usize,
    /// Rows listed whose items Purview did not export.
    not_exported: usize,
    /// Those of them that Purview leaves inside their email.
    in_email: usize,
    /// Documents listed, of `listed`.
    documents: usize,
    unprinted: usize,
    /// Copilot conversations not listed, without `--include-copilot`.
    copilot: usize,
    /// `.pst` files read, and the items of theirs listed.
    psts: usize,
    pst_items: usize,
    /// PST items that join no row for a reason of their own.
    ambiguous: usize,
    no_key: usize,
    too_large: usize,
    items_unread: usize,
    faults: Faults,
}

/// `export index`. `report_limits` reads the report; `items_limits` the
/// items zips' central directories.
pub fn run(
    env: &mut Env,
    output: &OutputOptions,
    request: &IndexRequest,
    report_limits: ReportLimits,
    items_limits: ZipLimits,
) -> Result<Produced> {
    // Every zip is opened, and the report read whole, before any record or
    // warning is written, so that a zip or report that cannot be read
    // leaves stdout and stderr to the error alone.
    let mut warnings = Vec::new();
    let (mut listings, parts) = open_parts(&request.zips, items_limits, &mut warnings)?;
    let mut join = match &request.reports[..] {
        [] => None,
        reports => {
            let files = listings.iter().zip(&parts).flat_map(|(listing, part)| {
                let names = listing.entries.iter().map(|entry| &entry.name);
                let psts = names.filter(|name| is_pst_file(name));
                psts.map(|name| (part.clone(), name.clone()))
            });
            let psts = files.collect();
            Some(read_report(reports, report_limits, psts, &mut warnings)?)
        }
    };
    // A document past the limit is certain to be refused: refuse it now. How
    // many items a `.pst` holds is known only once it is listed.
    let copilot_class =
        |class: Option<&str>| !request.include_copilot && class.is_some_and(is_copilot_class);
    let copilot = |row: &ItemRow| copilot_class(row.item.class.as_deref());
    let entries = listings.iter().flat_map(|listing| &listing.entries);
    let entries = entries.filter(|entry| !is_pst_file(&entry.name)).count();
    let not_exported = join.iter().flat_map(Join::not_exported);
    let records = entries + not_exported.filter(|row| !copilot(row)).count();
    if request.json && !request.force_buffer && records > JSON_MAX_RECORDS {
        return Err(too_many());
    }
    // The marker's id is made before anything is written, as making it can
    // fail.
    let marker = match output.wrap_untrusted && !request.json {
        true => Some(crate::output::untrusted_id()?),
        false => None,
    };
    // Under `--json` the warnings wait until the document is ready, so that
    // a failure leaves stderr empty.
    if !request.json {
        for warning in &warnings {
            let _ = writeln!(env.stderr, "warning: {warning}");
        }
    }
    if let Some(id) = &marker {
        let _ = writeln!(env.stderr, "{}", crate::output::untrusted_notice(id));
    }
    let mut tally = Tally::default();
    let mut buffered: Vec<Value> = Vec::new();
    let write = |env: &mut Env, tally: &mut Tally, buffered: &mut Vec<Value>, record| {
        if request.json {
            if !request.force_buffer && buffered.len() == JSON_MAX_RECORDS {
                return Err(too_many());
            }
            buffered.push(record);
        } else if !crate::output::write_json_line(
            &mut env.stdout,
            &env.redactor,
            marker.as_deref(),
            record,
            &["entry", "part", "kind", "item"],
        )? {
            tally.unprinted += 1;
        }
        Ok::<(), PurviewError>(())
    };
    for (number, (listing, part)) in (1..).zip(listings.iter_mut().zip(&parts)) {
        tally.folders += listing.folders;
        let mut zip = listing
            .file
            .take()
            .map(|file| open_zip(file, items_limits))
            .transpose()?;
        let mut position = 0;
        for entry in &listing.entries {
            let name = &entry.name;
            let sizes = Some((entry.compressed, entry.size));
            if let (true, Some(zip)) = (is_pst_file(name), &mut zip) {
                let rows = join.as_mut().map(|join| join.take_pst(part, name));
                let mut faults = std::mem::take(&mut tally.faults);
                position += 1;
                faults.file(number, position);
                let (listed, left) = with_pst(
                    zip,
                    entry.index,
                    rows,
                    ITEM_BYTES,
                    &mut faults,
                    |_, scan| {
                        for (at, item) in scan.items.iter().enumerate() {
                            let joined = scan.joined(at);
                            let (row, copies) = match &joined {
                                Some(Joined::Rows { shown, copies, .. }) => {
                                    (Some(shown.as_ref()), Some(*copies))
                                }
                                _ => (None, None),
                            };
                            let class = row.and_then(|row| row.item.class.as_deref());
                            tally.joined += usize::from(row.is_some());
                            // Counted for a Copilot item left out too, since
                            // other items' keyCopies may miss it.
                            match &joined {
                                Some(Joined::Unreadable) => tally.items_unread += 1,
                                Some(Joined::TooLarge) => tally.too_large += 1,
                                _ => {}
                            }
                            if copilot_class(class) || copilot_class(item.class.as_deref()) {
                                tally.copilot += 1;
                                continue;
                            }
                            match &joined {
                                Some(Joined::NoRow) => tally.unjoined += 1,
                                Some(Joined::Ambiguous(_)) => tally.ambiguous += 1,
                                Some(Joined::NoKey) => tally.no_key += 1,
                                _ => {}
                            }
                            tally.listed += 1;
                            tally.pst_items += 1;
                            let joined = joined.is_some().then_some(row.is_some());
                            let mut record = record(name, part, sizes, json!(joined), row);
                            record["kind"] = json!("message");
                            item_fields(&mut record, item, copies);
                            write(env, &mut tally, &mut buffered, record)?;
                        }
                        Ok::<(), PurviewError>(())
                    },
                );
                for _ in 0..std::mem::take(&mut tally.items_unread) {
                    faults.item();
                }
                tally.faults = faults;
                if let Some(listed) = listed {
                    tally.psts += 1;
                    listed?;
                }
                if let Some(join) = &mut join {
                    join.put_back(left);
                }
                continue;
            }
            let row = join.as_mut().and_then(|join| join.take(part, name));
            let left_out = row.as_ref().is_some_and(copilot);
            let read = match &mut zip {
                Some(zip) if is_html_entry(name) && !left_out => {
                    let bytes = read_entry_bytes(zip, entry.index, transcript::MAX_BYTES);
                    bytes.and_then(transcript::read).ok().flatten()
                }
                _ => None,
            };
            let not_understood = kind(name) == NOT_UNDERSTOOD && read.is_none();
            let stray = read.as_ref().is_some_and(|read| read.stray);
            let partial = |join: &Join| join.is_failed_copilot(part, name);
            if row.is_none() && !request.include_copilot && join.as_ref().is_some_and(partial) {
                continue;
            }
            let joined = match (&join, &row) {
                (None, _) => Value::Null,
                (Some(_), Some(_)) => Value::Bool(true),
                (Some(_), None) => Value::Bool(false),
            };
            match joined {
                Value::Bool(true) => tally.joined += 1,
                // What is not understood is a reason of its own.
                Value::Bool(false) if !not_understood && !stray => tally.unjoined += 1,
                _ => {}
            }
            if left_out {
                tally.copilot += 1;
                continue;
            }
            tally.listed += 1;
            tally.documents += usize::from(is_document_entry(name));
            tally.not_understood += usize::from(not_understood);
            let mut record = record(name, part, sizes, joined, row.as_ref());
            if let Some(read) = read {
                tally.transcripts += 1;
                tally.messages += read.messages.len();
                tally.stray += usize::from(stray);
                record["kind"] = json!(TRANSCRIPT);
                record["messages"] = json!(read.messages.len());
                record["fileNotUnderstood"] = json!(stray);
            }
            write(env, &mut tally, &mut buffered, record)?;
        }
    }
    let given: BTreeSet<String> = parts.into_iter().collect();
    let left = join.map(|join| {
        join.left(&given, |rows| {
            if rows.iter().all(copilot) {
                Verdict::Copilot
            } else {
                Verdict::Wanted
            }
        })
    });
    tally.copilot += left.as_ref().map_or(0, |left| left.copilot);
    for row in left.iter().flat_map(|left| &left.not_exported) {
        tally.not_exported += 1;
        tally.in_email += usize::from(is_in_email(row.export_error.as_deref()));
        write(env, &mut tally, &mut buffered, not_exported_record(row))?;
    }
    let reasons = reasons(&tally, left.as_ref());
    if request.json {
        for warning in &warnings {
            let _ = writeln!(env.stderr, "warning: {warning}");
        }
    }
    summary(&mut env.stderr, &tally, left.is_some(), &reasons);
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
        if let (false, Value::Object(object)) = (reasons.is_empty(), &mut document) {
            object.insert(
                "outcome".into(),
                json!({"code": "Incomplete", "reasons": reasons}),
            );
        }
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

fn too_many() -> PurviewError {
    PurviewError::message(format!(
        "--json holds every record in memory and stops at {JSON_MAX_RECORDS}; use JSON Lines \
         (the default, or --jsonl), or add --force-buffer"
    ))
}

/// Opens each zip once, names its part and lists it, then closes it unless
/// it holds a `.pst` or an HTML file, so that an export of many parts of messages holds one
/// file open at a time. The part's
/// name is the name the service gave it, from the `manifest.json` beside
/// the file when that lists the file under its name, or under another name
/// for the same file, at the size the open file has (`docs/SPEC.md`
/// section 4.7); else its own file name. The size, the identity and the
/// listing all come from the one open file, so that a replacement written
/// meanwhile cannot lend another file's entries to the part. One file
/// given twice, or two with one part name, are refused, as their rows
/// could not be told apart.
fn open_parts(
    zips: &[PathBuf],
    limits: ZipLimits,
    warnings: &mut Vec<String>,
) -> Result<(Vec<Listing>, Vec<String>)> {
    let mut listings: Vec<Listing> = Vec::with_capacity(zips.len());
    let mut parts = Parts::default();
    for given in zips {
        let (file, _part, _) = parts.open(given)?;
        // A second handle, closed with the listing: a part with such a file in
        // it keeps its first until its turn to be read.
        let listed = file.try_clone().map_err(unreadable_zip)?;
        let zip = open_zip(listed, limits)?;
        refuse_report_files(zip.names())?;
        let mut entries = Vec::new();
        let mut folders = 0;
        for (index, name) in zip.names().iter().enumerate() {
            let (compressed, size) = zip.declared_sizes(index).unwrap_or_default();
            if is_folder_entry(name, size) {
                folders += 1;
            } else {
                entries.push(Entry {
                    index,
                    name: name.clone(),
                    compressed,
                    size,
                });
            }
        }
        let reads = |entry: &Entry| is_pst_file(&entry.name) || is_html_entry(&entry.name);
        let holds_read = entries.iter().any(reads);
        listings.push(Listing {
            entries,
            folders,
            file: holds_read.then_some(file),
        });
    }
    warnings.extend(parts.warnings());
    Ok((listings, parts.names))
}

fn open_zip(file: std::fs::File, limits: ZipLimits) -> Result<ZipReader> {
    ZipReader::from_file(file, limits).map_err(|error| match error {
        PurviewError::Io(io) => unreadable_zip(io),
        other => other,
    })
}

/// An items zip given that cannot be read. The path is the user's own
/// argument and is not repeated.
pub(crate) fn unreadable_zip(error: std::io::Error) -> PurviewError {
    PurviewError::message(format!(
        "an items zip given cannot be read: {}",
        error.kind()
    ))
}

/// Refuses a zip given as an items zip that holds report files or other
/// zips.
pub(crate) fn refuse_report_files(names: &[String]) -> Result<()> {
    if holds_report_files(names) {
        return Err(PurviewError::message(
            "a zip given as an items zip holds report files or other zips, so it is a \
             report, an estimate or a whole export package; give an export's items parts, \
             and its report with --report",
        ));
    }
    Ok(())
}

/// The items zips given so far, each opened once and named. The part's
/// name is the name the service gave it, from the `manifest.json` beside
/// the file when that lists the file under its name, or under another name
/// for the same file, at the size the open file has (`docs/SPEC.md`
/// section 4.7); else its own file name. One file given twice, or two
/// with one part name, are refused, as their rows could not be told apart.
#[derive(Default)]
pub(crate) struct Parts {
    /// The part names, in the order given.
    pub names: Vec<String>,
    /// Each opened file's identity, from its open handle, so that a path
    /// replaced meanwhile cannot hide a file given twice.
    seen: Vec<Identity>,
    unreadable: bool,
    mismatched: bool,
    /// An entry recovered by an earlier release without a check against
    /// the server's file was found, and not trusted.
    uncompared: bool,
}

impl Parts {
    /// Opens `given` and names its part. The size, the identity and
    /// whatever is read next all come from the one open file, so that a
    /// replacement written meanwhile cannot lend another file's entries to
    /// the part.
    /// The third value says whether the `manifest.json` beside it lists a
    /// part of PST files of the same case and operation; the caller
    /// refuses the zip for it only after the zip's own checks
    /// (`refuse_pst_part`).
    pub fn open(&mut self, given: &Path) -> Result<(std::fs::File, String, bool)> {
        use crate::commands::download::entry_for;
        // The file itself, through any link: its manifest is the one
        // beside it, and a link to a part given too is that part again.
        let real = std::fs::canonicalize(given).map_err(unreadable_zip)?;
        let file = std::fs::File::open(&real).map_err(unreadable_zip)?;
        let metadata = file.metadata().map_err(unreadable_zip)?;
        let identity = identity(&real, &metadata);
        if self.seen.contains(&identity) {
            return Err(PurviewError::message(
                "an items zip is given twice; give each part once",
            ));
        }
        let file_name = real
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = match real.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let mut in_pst_export = false;
        let part = match Manifest::load(&dir) {
            Err(_) => {
                self.unreadable = true;
                file_name
            }
            Ok(manifest) => match entry_for(&dir, &manifest, &file_name, &metadata) {
                None => file_name,
                Some(entry) => {
                    // Its operation's own files, as downloaded beside it:
                    // a part of PST files among them makes it a PST export,
                    // whether or not the entry is trusted to name the part.
                    in_pst_export = manifest.files.iter().any(|other| {
                        other.case_id == entry.case_id
                            && other.operation_id == entry.operation_id
                            && is_pst_part_name(&other.server_file_name)
                    });
                    if entry.size != metadata.len() {
                        // A replacement whose rename failed leaves an entry
                        // that names another file: its size tells it apart.
                        self.mismatched = true;
                        file_name
                    } else if entry.recovered && !entry.compared {
                        // `download` does not reuse such an entry either.
                        self.uncompared = true;
                        file_name
                    } else {
                        entry.server_file_name.clone()
                    }
                }
            },
        };
        if self.names.contains(&part) {
            return Err(PurviewError::message(
                "two items zips given have the same part name; give each part once",
            ));
        }
        self.names.push(part.clone());
        self.seen.push(identity);
        Ok((file, part, in_pst_export))
    }

    /// The warnings for manifests that could not be used.
    pub fn warnings(&self) -> Vec<String> {
        let mut warnings = Vec::new();
        // The manifest's path holds the user's argument, so it is not
        // repeated.
        if self.unreadable {
            warnings.push(
                "a manifest.json beside an items zip could not be read; the zip's own file name \
                 is used as its part name"
                    .into(),
            );
        }
        if self.mismatched {
            warnings.push(
                "a manifest.json entry for an items zip records another size than the file has; \
                 the zip's own file name is used as its part name"
                    .into(),
            );
        }
        if self.uncompared {
            warnings.push(
                "a manifest.json entry for an items zip was recovered by an earlier release \
                 without a check against the server; the zip's own file name is used as its part \
                 name; 'purview download <case> <op>' checks it while the operation's download \
                 links are live, and a zip path given directly is read as given"
                    .into(),
            );
        }
        warnings
    }
}

/// A file's identity: its device and inode on Unix, read from an open
/// handle; elsewhere its canonical path, as `download` compares files.
#[cfg(unix)]
type Identity = (u64, u64);
#[cfg(not(unix))]
type Identity = PathBuf;

#[cfg(unix)]
fn identity(_path: &Path, metadata: &std::fs::Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

#[cfg(not(unix))]
fn identity(path: &Path, _metadata: &std::fs::Metadata) -> Identity {
    path.to_path_buf()
}

/// Refuses an items zip that belongs to a PST export: it holds no `.msg`
/// item, and either an entry whose name ends in `.pst`, in any ASCII
/// case, or `in_pst_export`, which `Parts::open` reads from the manifest
/// beside it. A document's entry (`is_document_entry`) is a user's own
/// file and never counts either way: a OneDrive can hold a `.msg` or a
/// `.pst`.
/// Only the names are read, so nothing is decompressed.
pub(crate) fn refuse_pst_part(names: &[String], in_pst_export: bool) -> Result<()> {
    let msg_item = names
        .iter()
        .any(|name| ends_with_ascii(name, ".msg") && !is_document_entry(name));
    if msg_item {
        return Ok(());
    }
    let pst_entry = names
        .iter()
        .any(|name| is_pst_entry(name) && !is_document_entry(name));
    if in_pst_export || pst_entry {
        return Err(pst_export());
    }
    Ok(())
}

/// Whether `name` ends in `.pst`, in any ASCII case.
pub(crate) fn is_pst_entry(name: &str) -> bool {
    ends_with_ascii(name, ".pst")
}

fn ends_with_ascii(name: &str, suffix: &str) -> bool {
    name.len() >= suffix.len()
        && name.as_bytes()[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix.as_bytes())
}

/// The refusal of a zip or report of a PST export. It names no file.
pub(crate) fn pst_export() -> PurviewError {
    PurviewError::PstPart(
        "the items zip given is a PST export's part that holds no document of that name: export \
         index lists its items, export read reads them and export attachment writes an \
         attachment of one"
            .to_owned(),
    )
}

/// Whether a zip's entries include report files (`Items_N_*.csv` or
/// `Items_N-*.csv`,
/// `Locations-`, `Statistics-`, `Summary-` or `Settings-*.csv`) or a zip,
/// as a report, an estimate or a whole export package would. A document's
/// entry (`is_document_entry`) is a user's own file and is not judged: a
/// user's `.zip` in OneDrive made a part look like a package (Observed, PR
/// 7.0).
fn holds_report_files(names: &[String]) -> bool {
    names
        .iter()
        .filter(|name| !is_document_entry(name))
        .any(|name| {
            let base = name.rsplit('/').next().unwrap_or(name);
            let lower = base.to_ascii_lowercase();
            // An items file with `Items_` in any ASCII case.
            let items_file = lower.strip_prefix("items_").is_some_and(|rest| {
                crate::report::items_file_number(&format!("Items_{rest}")).is_some()
            });
            items_file
                || lower.ends_with(".zip")
                || (lower.ends_with(".csv")
                    && ["locations-", "statistics-", "summary-", "settings-"]
                        .iter()
                        .any(|prefix| lower.starts_with(prefix)))
        })
}

/// Reads the export's report: a zip, by its `.zip` extension in any
/// ASCII case, or else one items CSV file.
/// The filters for reading a report into the join: none, Copilot rows
/// included, so that every item finds its row. `export read` and
/// `export index` leave Copilot items out themselves.
fn every_row() -> Filters {
    Filters {
        include_copilot: true,
        ..Filters::default()
    }
}

/// What messages call the one report given.
const THE_REPORT: &str = "the report given";

/// The reports' rows, for zips that hold the `.pst` files `psts`, each by its
/// part and entry.
pub(crate) fn read_report(
    paths: &[PathBuf],
    limits: ReportLimits,
    psts: Vec<(String, String)>,
    warnings: &mut Vec<String>,
) -> Result<Join> {
    let mut join = Join::new(psts);
    // Whose rows name each part: two exports can use one name.
    let mut parts: HashMap<String, usize> = HashMap::new();
    // A report that names no part would not show that it is given twice.
    let mut files = HashSet::new();
    for (number, path) in (1..).zip(paths) {
        let mut shared = false;
        let mut each = |row: ItemRow| {
            let path = row
                .target_path
                .as_deref()
                .and_then(crate::export::join::normalise_target_path);
            if let Some((part, _)) = path {
                shared |= *parts.entry(part).or_insert(number) != number;
            }
            join.add(row);
        };
        let given = match paths.len() {
            1 => THE_REPORT.to_owned(),
            _ => format!("--report number {number}"),
        };
        if paths.len() > 1 {
            let file = std::fs::canonicalize(path).and_then(|real| {
                let metadata = std::fs::metadata(&real)?;
                Ok(identity(&real, &metadata))
            });
            // One that cannot be read is refused below.
            if file.is_ok_and(|file| !files.insert(file)) {
                return Err(PurviewError::message(format!(
                    "{given} is an earlier --report again; give each report once"
                )));
            }
        }
        read_one_report(path, limits, &given, &mut each, warnings)?;
        if shared {
            return Err(PurviewError::message(format!(
                "{given} and an earlier --report name the same part, so the items of the two \
                 exports cannot be told apart; give one of each part name, and each report once"
            )));
        }
    }
    Ok(join)
}

/// Reads the report at `path`, which messages call `given`.
fn read_one_report(
    path: &Path,
    limits: ReportLimits,
    given: &str,
    add: &mut dyn FnMut(ItemRow),
    warnings: &mut Vec<String>,
) -> Result<()> {
    let is_zip = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    let each = |row: ItemRow| {
        add(row);
        Ok(())
    };
    // The path is the user's own argument and is not repeated.
    let read = if is_zip {
        items::read(path, limits, &every_row(), each)
    } else {
        items::read_csv(path, limits, &every_row(), each)
    };
    let tally = read.map_err(|error| match error {
        PurviewError::Io(io) => {
            PurviewError::message(format!("{given} cannot be read: {}", io.kind()))
        }
        other => other,
    })?;
    if tally.missing_export_columns.contains("Target path") {
        return Err(PurviewError::NotAReportZip(
            "the report has no Target path column, so it is not an export's report".into(),
        ));
    }
    let mut missing: Vec<&str> = tally.missing_columns.iter().copied().collect();
    missing.extend(tally.missing_export_columns.iter().copied());
    if !missing.is_empty() {
        warnings.push(format!(
            "columns missing from {}: {}",
            match given {
                THE_REPORT => "the report's Items files".to_owned(),
                _ => format!("the Items files of {given}"),
            },
            missing.join(", ")
        ));
    }
    Ok(())
}

/// One record: the entry, its compressed and decompressed sizes, and its
/// row's fields. Those of a PST item are `null` until `item_fields`.
fn record(
    entry: &str,
    part: &str,
    sizes: Option<(u64, u64)>,
    joined: Value,
    row: Option<&ItemRow>,
) -> Value {
    let mut record = serde_json::Map::new();
    record.insert("entry".into(), json!(entry));
    record.insert("part".into(), json!(part));
    record.insert("kind".into(), json!(kind(entry)));
    record.insert(
        "compressedSize".into(),
        json!(sizes.map(|(compressed, _)| compressed)),
    );
    record.insert("size".into(), json!(sizes.map(|(_, size)| size)));
    record.insert("joined".into(), joined);
    let fields = row.map(|row| {
        let mut fields = row.record();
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
        record.insert(key.into(), value);
    }
    for key in ITEM_FIELDS {
        record.insert(key.into(), Value::Null);
    }
    // A document's record alone has `document`, so that a mail item's is
    // as before.
    if is_document_entry(entry) {
        record.insert("document".into(), document_fields(row));
    }
    Value::Object(record)
}

/// A PST item's own fields: its place in the `.pst`, what its folder's table
/// says of it, and how many items of the `.pst` have its Internet message ID.
fn item_fields(record: &mut Value, item: &Listed, copies: Option<usize>) {
    let delivered = item.delivered;
    let delivered = delivered.map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let values = [
        json!(format!("{:08x}", item.nid)),
        json!(item.folder.as_deref()),
        json!(item.class.as_deref()),
        json!(item.size),
        json!(delivered),
        json!(copies),
    ];
    for (key, value) in ITEM_FIELDS.into_iter().zip(values) {
        record[key] = value;
    }
}

/// Whether the reason Purview gives for not exporting an item is that it is
/// an attachment inside its email (Observed, one export).
pub(crate) fn is_in_email(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| {
        reason
            .trim()
            .eq_ignore_ascii_case("Skipped email native attachment")
    })
}

/// The record of a row whose item Purview did not export: no entry, part or
/// size, the row's fields, and `document`, since it can be a file.
fn not_exported_record(row: &ItemRow) -> Value {
    let mut record = record("", "", None, Value::Null, Some(row));
    record["entry"] = Value::Null;
    record["part"] = Value::Null;
    record["kind"] = json!(NOT_EXPORTED);
    record["document"] = document_fields(Some(row));
    record
}

/// The exit-4 reasons for what no reader reads and what Purview did not
/// export, with counts only.
pub(crate) fn unread_reasons(
    not_understood: usize,
    stray: usize,
    not_exported: usize,
    in_email: usize,
) -> Vec<Value> {
    let mut reasons = Vec::new();
    if not_understood > 0 {
        reasons.push(json!({
            "code": "ContentNotUnderstood",
            "message": format!(
                "{not_understood} {} content that this tool does not read, so look at {}: {} kind \
                 is notUnderstood",
                plural(not_understood, "entry holds", "entries hold"),
                plural(not_understood, "it", "each"),
                plural(not_understood, "its", "their"),
            ),
        }));
    }
    if stray > 0 {
        reasons.push(json!({
            "code": "ContentNotUnderstood",
            "message": format!(
                "{stray} Teams {} text or a picture outside {} messages, or a card that this tool \
                 does not read, so look at {}: {} records have \
                 fileNotUnderstood true",
                plural(stray, "transcript holds", "transcripts hold"),
                plural(stray, "its", "their"),
                plural(stray, "it", "each"),
                plural(stray, "its", "their"),
            ),
        }));
    }
    if not_exported > 0 {
        let mut message = format!(
            "{not_exported} {} not exported by Purview, as its report says: {} kind is \
             notExported, and exportError gives the reason",
            plural(not_exported, "item was", "items were"),
            plural(not_exported, "its", "their"),
        );
        if in_email > 0 {
            message += &format!(
                ". {in_email} of them {} of an email, which Purview leaves inside the email; \
                 whether it is there was not checked",
                plural(in_email, "is an attachment", "are attachments"),
            );
        }
        reasons.push(json!({"code": "ItemsNotExported", "message": message}));
    }
    reasons
}

/// A document record's `document`: its row's document fields, every key
/// `null` without a row. `export read` gives the same.
pub(crate) fn document_fields(row: Option<&ItemRow>) -> Value {
    row.map_or_else(DocumentFields::empty_record, |row| row.document.record())
}

/// The exit-4 reasons, as `{"code", "message"}`, with counts only.
fn reasons(tally: &Tally, left: Option<&Left>) -> Vec<Value> {
    let mut reasons = unread_reasons(
        tally.not_understood,
        tally.stray,
        tally.not_exported,
        tally.in_email,
    );
    let mut add = |code: &str, message: String| {
        reasons.push(json!({"code": code, "message": message}));
    };
    if tally.unjoined > 0 {
        add(
            "EntriesUnjoined",
            format!(
                "{} {} no row in the report",
                tally.unjoined,
                plural(tally.unjoined, "entry has", "entries have")
            ),
        );
    }
    for (code, message) in pst_reasons(&tally.faults, tally.ambiguous, tally.no_key) {
        add(code, message);
    }
    if tally.too_large > 0 {
        add(
            "ItemsTooLarge",
            format!(
                "{} PST {} no Internet message ID that can be read within {ITEM_BYTES} bytes, so \
                 {} not joined and keyCopies may be short",
                tally.too_large,
                plural(tally.too_large, "item has", "items have"),
                plural(tally.too_large, "it is", "they are")
            ),
        );
    }
    for (code, message) in left.iter().flat_map(|left| left.reasons()) {
        add(code, message);
    }
    if tally.unprinted > 0 {
        add(
            "RedactionFailed",
            format!(
                "{} {} a secret that could not be removed, and {} written as entry and part \
                 alone",
                tally.unprinted,
                plural(tally.unprinted, "record held", "records held"),
                plural(tally.unprinted, "was", "were")
            ),
        );
    }
    reasons
}

/// The exit-4 reasons of PST files: what of them could not be listed, and
/// the items that no row can be told for.
pub(crate) fn pst_reasons(
    faults: &Faults,
    ambiguous: usize,
    no_key: usize,
) -> Vec<(&'static str, String)> {
    let mut reasons = Vec::new();
    if let Some(message) = faults.reason() {
        reasons.push(("PstUnreadable", message));
    }
    if ambiguous > 0 {
        reasons.push((
            "JoinAmbiguous",
            format!(
                "{ambiguous} PST {} an Internet message ID whose report rows differ, so none is \
                 given to {}",
                plural(ambiguous, "item has", "items have"),
                plural(ambiguous, "it", "them")
            ),
        ));
    }
    if no_key > 0 {
        reasons.push((
            "JoinKeyMissing",
            format!(
                "{no_key} PST {} no Internet message ID, so no report row is \
                 found for {}",
                plural(no_key, "item has", "items have"),
                plural(no_key, "it", "them")
            ),
        ));
    }
    reasons
}

/// What a run without `--report` cannot tell.
pub(crate) const NO_REPORT: &str = "no --report: nothing shows whether the export is complete";
/// Another: an entry not understood is known to be a Copilot conversation
/// only from its row, and with a friendly name its entry is its title.
pub(crate) const CLASS_UNKNOWN: &str =
    "no --report: an entry not understood can be a Copilot conversation, listed by its name";

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 {
        one
    } else {
        many
    }
}

fn summary(log: &mut dyn Write, tally: &Tally, joining: bool, reasons: &[Value]) {
    let _ = write!(
        log,
        "export index: {} {} listed",
        tally.listed,
        plural(tally.listed, "entry", "entries")
    );
    let kinds: Vec<String> = [
        (
            tally.documents,
            plural(tally.documents, "document", "documents"),
        ),
        (
            tally.transcripts,
            plural(tally.transcripts, "Teams transcript", "Teams transcripts"),
        ),
        (tally.not_understood, "not understood"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, noun)| format!("{count} {noun}"))
    .collect();
    if !kinds.is_empty() {
        let _ = write!(log, " ({})", kinds.join(", "));
    }
    if joining {
        let _ = write!(
            log,
            ", {} joined, {} unjoined",
            tally.joined, tally.unjoined
        );
    }
    if tally.psts > 0 {
        let _ = write!(
            log,
            "; {} in {} PST {}",
            tally.pst_items,
            tally.psts,
            plural(tally.psts, "file", "files")
        );
    }
    if tally.folders > 0 {
        let _ = write!(
            log,
            "; {} empty {} not listed",
            tally.folders,
            plural(tally.folders, "folder", "folders")
        );
    }
    let _ = writeln!(log);
    if !joining {
        let _ = writeln!(log, "  {NO_REPORT}");
        if tally.not_understood > 0 {
            let _ = writeln!(log, "  {CLASS_UNKNOWN}");
        }
    }
    if tally.copilot > 0 {
        let _ = writeln!(
            log,
            "  Copilot conversations not listed: {} (--include-copilot lists them)",
            tally.copilot
        );
    }
    for reason in reasons {
        let _ = writeln!(
            log,
            "incomplete: {}: {}",
            reason["code"].as_str().unwrap_or_default(),
            reason["message"].as_str().unwrap_or_default()
        );
    }
}

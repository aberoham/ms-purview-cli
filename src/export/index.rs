//! `purview export index <items.zip>... [--report <…>]` (`docs/SPEC.md`
//! sections 3.5 and 4.8): local, no sign-in. Lists the items entries of an
//! export's items zips from their central directories, without reading
//! any message, and joins each to its row of the export's report through
//! `Target path`. Documents (`join::is_document_entry`) are listed and
//! joined the same way, and their records add `document`. One JSON Lines
//! record per entry, or one document with `--json`, and a summary on
//! stderr.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::join::{is_document_entry, is_item_entry, is_pst_part_name, kind, Join, Left};
use crate::commands::parse::JSON_MAX_RECORDS;
use crate::commands::Produced;
use crate::download::manifest::Manifest;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::output::OutputOptions;
use crate::report::items::{self, DocumentFields, Filters, ItemRow};
use crate::report::ReportLimits;
use crate::zipread::{ZipLimits, ZipReader};

/// The fields a record takes from its report row, `null` when it has
/// none, so that every record has the same keys.
const ROW_FIELDS: [&str; 15] = [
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
];

/// The checked arguments.
#[derive(Debug, Clone)]
pub struct IndexRequest {
    pub zips: Vec<PathBuf>,
    /// The export's report: its `Reports-…zip` part, or an `Items_N_*.csv`
    /// file taken out of it.
    pub report: Option<PathBuf>,
    /// One document rather than JSON Lines.
    pub json: bool,
    pub force_buffer: bool,
    /// List Copilot conversations too; without it, an entry whose row's
    /// class is one is counted and not listed, because its title can hold
    /// the prompt.
    pub include_copilot: bool,
}

/// One zip's item entries, with their compressed and decompressed sizes,
/// and the number of other entries.
type Listing = (Vec<(String, u64, u64)>, usize);

/// What the run counted.
#[derive(Debug, Default)]
struct Tally {
    listed: usize,
    joined: usize,
    /// Entries with no row in the report.
    unjoined: usize,
    /// Entries that are not items, such as directories.
    skipped: usize,
    /// Documents listed, of `listed`.
    documents: usize,
    unprinted: usize,
    /// Copilot conversations not listed, without `--include-copilot`.
    copilot: usize,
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
    let (listings, parts) = open_parts(&request.zips, items_limits, &mut warnings)?;
    let mut join = match &request.report {
        None => None,
        Some(path) => Some(read_report(path, report_limits, &mut warnings)?),
    };
    // A document past the limit is certain to be refused: refuse it now,
    // before any warning.
    let entries: usize = listings.iter().map(|(items, _)| items.len()).sum();
    if request.json && !request.force_buffer && entries > JSON_MAX_RECORDS {
        return Err(too_many());
    }
    // The marker's id is made before anything is written, as making it can
    // fail.
    let marker = match output.wrap_untrusted && !request.json {
        true => Some(crate::output::untrusted_id()?),
        false => None,
    };
    for warning in &warnings {
        let _ = writeln!(env.stderr, "warning: {warning}");
    }
    if let Some(id) = &marker {
        let _ = writeln!(env.stderr, "{}", crate::output::untrusted_notice(id));
    }
    let mut tally = Tally::default();
    let mut buffered: Vec<Value> = Vec::new();
    for ((items, skipped), part) in listings.iter().zip(&parts) {
        tally.skipped += skipped;
        for (name, compressed, size) in items {
            let (compressed, size) = (Some(*compressed), Some(*size));
            let row = join.as_mut().and_then(|join| join.take(part, name));
            let joined = match (&join, &row) {
                (None, _) => Value::Null,
                (Some(_), Some(_)) => Value::Bool(true),
                (Some(_), None) => Value::Bool(false),
            };
            match joined {
                Value::Bool(true) => tally.joined += 1,
                Value::Bool(false) => tally.unjoined += 1,
                _ => {}
            }
            let copilot = row
                .as_ref()
                .and_then(|row| row.item.class.as_deref())
                .is_some_and(crate::report::items::is_copilot_class);
            if copilot && !request.include_copilot {
                tally.copilot += 1;
                continue;
            }
            tally.listed += 1;
            tally.documents += usize::from(is_document_entry(name));
            let record = record(name, part, compressed, size, joined, row.as_ref());
            if request.json {
                buffered.push(record);
            } else if !crate::output::write_json_line(
                &mut env.stdout,
                &env.redactor,
                marker.as_deref(),
                record,
                &["entry", "part", "kind"],
            )? {
                tally.unprinted += 1;
            }
        }
    }
    let given: BTreeSet<String> = parts.into_iter().collect();
    let left = join.as_ref().map(|join| join.left(&given));
    let reasons = reasons(&tally, join.as_ref(), left.as_ref());
    summary(&mut env.stderr, &tally, join.is_some(), &reasons);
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

/// Opens each zip once, names its part and lists it, then closes it, so
/// that an export of many parts holds one file open at a time. The part's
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
        let (file, _part, in_pst_export) = parts.open(given)?;
        let zip = ZipReader::from_file(file, limits).map_err(|error| match error {
            PurviewError::Io(io) => unreadable_zip(io),
            other => other,
        })?;
        refuse_report_files(zip.names())?;
        refuse_pst_part(zip.names(), in_pst_export)?;
        let mut items = Vec::new();
        let mut skipped = 0;
        for (index, name) in zip.names().iter().enumerate() {
            match zip.declared_sizes(index) {
                Some((compressed, size)) if is_item_entry(name) || is_document_entry(name) => {
                    items.push((name.clone(), compressed, size));
                }
                _ => skipped += 1,
            }
        }
        listings.push((items, skipped));
    }
    warnings.extend(parts.warnings());
    Ok((listings, parts.names))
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

/// The refusal of an `export attachment --entry` that names a `.pst`
/// file, in any zip. It names neither the file nor the entry.
pub(crate) fn pst_entry() -> PurviewError {
    PurviewError::PstPart(
        "the entry given to --entry is a PST file, which export attachment does not read: it \
         reads attachments of .msg items only. Open a PST export's parts in a mail client, or \
         export again with purview export create --format msg"
            .to_owned(),
    )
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
        "an items zip or report given belongs to a PST export: export index, export read, \
         export attachment and export document read exports of .msg items only. Make one \
         with purview export create --format msg, the default"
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

pub(crate) fn read_report(
    path: &Path,
    limits: ReportLimits,
    warnings: &mut Vec<String>,
) -> Result<Join> {
    let mut join = Join::default();
    let is_zip = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    let each = |row: ItemRow| {
        join.add(row);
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
            PurviewError::message(format!("the report given cannot be read: {}", io.kind()))
        }
        other => other,
    })?;
    if join.in_pst_part > 0 {
        return Err(pst_export());
    }
    if tally.missing_export_columns.contains("Target path") {
        return Err(PurviewError::NotAReportZip(
            "the report has no Target path column, so it is not an export's report".into(),
        ));
    }
    let mut missing: Vec<&str> = tally.missing_columns.iter().copied().collect();
    missing.extend(tally.missing_export_columns.iter().copied());
    if !missing.is_empty() {
        warnings.push(format!(
            "columns missing from the report's Items files: {}",
            missing.join(", ")
        ));
    }
    Ok(join)
}

/// One record: the entry, its sizes, and its row's fields.
fn record(
    entry: &str,
    part: &str,
    compressed: Option<u64>,
    size: Option<u64>,
    joined: Value,
    row: Option<&ItemRow>,
) -> Value {
    let mut record = serde_json::Map::new();
    record.insert("entry".into(), json!(entry));
    record.insert("part".into(), json!(part));
    record.insert("kind".into(), json!(kind(entry)));
    record.insert("compressedSize".into(), json!(compressed));
    record.insert("size".into(), json!(size));
    record.insert("joined".into(), joined);
    let fields = row.map(|row| {
        let mut fields = row.record();
        fields["exportStatus"] = json!(row.status);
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
    // A document's record alone has `document`, so that a mail item's is
    // as before.
    if is_document_entry(entry) {
        record.insert("document".into(), document_fields(row));
    }
    Value::Object(record)
}

/// A document record's `document`: its row's document fields, every key
/// `null` without a row. `export read` gives the same.
pub(crate) fn document_fields(row: Option<&ItemRow>) -> Value {
    row.map_or_else(DocumentFields::empty_record, |row| row.document.record())
}

/// The exit-4 reasons, as `{"code", "message"}`, with counts only.
fn reasons(tally: &Tally, join: Option<&Join>, left: Option<&Left>) -> Vec<Value> {
    let mut reasons = Vec::new();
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
    if let (Some(join), Some(left)) = (join, left) {
        let rows = left.unjoined + join.repeated + join.unusable;
        if rows > 0 {
            add(
                "RowsUnjoined",
                format!(
                    "{rows} report {} no entry: {} not in {} part, {} {} an earlier row's \
                     Target path, {} without a Target path that can be read",
                    plural(rows, "row has", "rows have"),
                    left.unjoined,
                    plural(left.unjoined, "its", "their"),
                    join.repeated,
                    plural(join.repeated, "repeats", "repeat"),
                    join.unusable
                ),
            );
        }
        if left.part_missing > 0 {
            add(
                "PartMissing",
                format!(
                    "{} report {} in {} {} not given",
                    left.part_missing,
                    plural(left.part_missing, "row is", "rows are"),
                    left.parts_missing,
                    plural(left.parts_missing, "part", "parts")
                ),
            );
        }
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
    if tally.documents > 0 {
        let _ = write!(
            log,
            " ({} {})",
            tally.documents,
            plural(tally.documents, "document", "documents")
        );
    }
    if joining {
        let _ = write!(
            log,
            ", {} joined, {} unjoined",
            tally.joined, tally.unjoined
        );
    }
    if tally.skipped > 0 {
        let _ = write!(
            log,
            "; {} other {} skipped",
            tally.skipped,
            plural(tally.skipped, "entry", "entries")
        );
    }
    let _ = writeln!(log);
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

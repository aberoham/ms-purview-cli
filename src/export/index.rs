//! `purview export index <items.zip>... [--report <…>]` (`docs/SPEC.md`
//! sections 3.5 and 4.8): local, no sign-in. Lists the items entries of an
//! export's items zips from their central directories, without reading
//! any message, and joins each to its row of the export's report through
//! `Target path`. One JSON Lines record per entry, or one document with
//! `--json`, and a summary on stderr.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::join::{is_item_entry, Join, Left};
use crate::commands::parse::JSON_MAX_RECORDS;
use crate::commands::Produced;
use crate::download::manifest::Manifest;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::output::OutputOptions;
use crate::report::items::{self, Filters, ItemRow};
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
    unprinted: usize,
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
    let (paths, parts) = part_names(&request.zips, &mut warnings)?;
    // Each zip's item entries with their sizes, and the other entries'
    // count. The file read is the one its part was named from, and it is
    // closed once listed, so that an export of many parts holds one file
    // open at a time.
    let mut listings: Vec<Listing> = Vec::with_capacity(paths.len());
    for path in &paths {
        // The path is the user's own argument and is not repeated.
        let zip = ZipReader::open(path, items_limits).map_err(|error| match error {
            PurviewError::Io(io) => {
                PurviewError::message(format!("an items zip given cannot be read: {}", io.kind()))
            }
            other => other,
        })?;
        if holds_report_files(zip.names()) {
            return Err(PurviewError::message(
                "a zip given as an items zip holds report files or other zips, so it is a \
                 report, an estimate or a whole export package; give an export's items parts, \
                 and its report with --report",
            ));
        }
        let mut items = Vec::new();
        let mut skipped = 0;
        for (index, name) in zip.names().iter().enumerate() {
            match zip.declared_sizes(index) {
                Some((compressed, size)) if is_item_entry(name) => {
                    items.push((name.clone(), compressed, size));
                }
                _ => skipped += 1,
            }
        }
        listings.push((items, skipped));
    }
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
            tally.listed += 1;
            let record = record(name, part, compressed, size, joined, row.as_ref());
            if request.json {
                buffered.push(record);
            } else if !crate::output::write_json_line(
                &mut env.stdout,
                &env.redactor,
                marker.as_deref(),
                record,
                &["entry", "part"],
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

/// Each zip's part name: the name the service gave it, from the
/// `manifest.json` beside it when that lists the file under its name, or
/// under another name for the same file, at the size the file has
/// (`docs/SPEC.md` section 4.7); else its own file name. One file given
/// twice, or two with one part name, are refused, as their rows could not
/// be told apart.
fn part_names(zips: &[PathBuf], warnings: &mut Vec<String>) -> Result<(Vec<PathBuf>, Vec<String>)> {
    use crate::commands::download::{entry_for, same_file};
    let mut parts: Vec<String> = Vec::with_capacity(zips.len());
    let mut seen: Vec<(PathBuf, std::fs::Metadata)> = Vec::with_capacity(zips.len());
    let (mut unreadable, mut mismatched) = (false, false);
    let unreadable_zip = |error: std::io::Error| {
        // The path is the user's own argument and is not repeated.
        PurviewError::message(format!(
            "an items zip given cannot be read: {}",
            error.kind()
        ))
    };
    for given in zips {
        // The file itself, through any link: its manifest is the one
        // beside it, and a link to a part given too is that part again.
        let real = std::fs::canonicalize(given).map_err(unreadable_zip)?;
        let path = &real;
        let metadata = std::fs::symlink_metadata(path).map_err(unreadable_zip)?;
        if seen
            .iter()
            .any(|(other, _)| same_file(path, &metadata, other))
        {
            return Err(PurviewError::message(
                "an items zip is given twice; give each part once",
            ));
        }
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
            _ => PathBuf::from("."),
        };
        let part = match Manifest::load(&dir) {
            Err(_) => {
                unreadable = true;
                file_name
            }
            Ok(manifest) => match entry_for(&dir, &manifest, &file_name, &metadata) {
                None => file_name,
                // A replacement whose rename failed leaves an entry that
                // names another file: its size tells it apart.
                Some(entry) if entry.size != metadata.len() => {
                    mismatched = true;
                    file_name
                }
                Some(entry) => entry.server_file_name.clone(),
            },
        };
        if parts.contains(&part) {
            return Err(PurviewError::message(
                "two items zips given have the same part name; give each part once",
            ));
        }
        parts.push(part);
        seen.push((real, metadata));
    }
    // The manifest's path holds the user's argument, so it is not repeated.
    if unreadable {
        warnings.push(
            "a manifest.json beside an items zip could not be read; the zip's own file name is \
             used as its part name"
                .into(),
        );
    }
    if mismatched {
        warnings.push(
            "a manifest.json entry for an items zip records another size than the file has; \
             the zip's own file name is used as its part name"
                .into(),
        );
    }
    Ok((seen.into_iter().map(|(real, _)| real).collect(), parts))
}

/// Whether a zip's entries include report files (`Items_N_*.csv`,
/// `Locations-`, `Statistics-`, `Summary-` or `Settings-*.csv`) or a zip,
/// as a report, an estimate or a whole export package would.
fn holds_report_files(names: &[String]) -> bool {
    names.iter().any(|name| {
        let base = name.rsplit('/').next().unwrap_or(name);
        let lower = base.to_ascii_lowercase();
        lower.ends_with(".zip")
            || (lower.ends_with(".csv")
                && [
                    "items_",
                    "locations-",
                    "statistics-",
                    "summary-",
                    "settings-",
                ]
                .iter()
                .any(|prefix| lower.starts_with(prefix)))
    })
}

/// Reads the export's report: a zip, by its `.zip` extension in any
/// ASCII case, or else one items CSV file.
fn read_report(path: &Path, limits: ReportLimits, warnings: &mut Vec<String>) -> Result<Join> {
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
        items::read(path, limits, &Filters::default(), each)
    } else {
        items::read_csv(path, limits, &Filters::default(), each)
    };
    let tally = read.map_err(|error| match error {
        PurviewError::Io(io) => {
            PurviewError::message(format!("the report given cannot be read: {}", io.kind()))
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
            "columns missing from the report's Items files, whose fields are null: {}",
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
    Value::Object(record)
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
    for reason in reasons {
        let _ = writeln!(
            log,
            "incomplete: {}: {}",
            reason["code"].as_str().unwrap_or_default(),
            reason["message"].as_str().unwrap_or_default()
        );
    }
}

//! `purview parse locations|failures|coverage|summary|items|profile <zip>` (`docs/SPEC.md`
//! section 3.5): local, no sign-in. The zip is read through the limits of
//! `report::ReportLimits`, which `cli` takes from `config.json`.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::Produced;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::output::{sanitize, write_rows, OutputFormat, OutputOptions};
use crate::report::estimate::{
    self, by_hits, Coverage, FailedLocation, LocationCoverage, LocationRow, RunEvidence,
};
use crate::report::items::{self, Dedup, Filters, Tally};
use crate::report::profile::{self, Identity, Options};
use crate::report::{EvidenceOf, Kind, ReportFiles, ReportLimits};

pub const LOCATION_COLUMNS: &[&str] = &["LOCATION", "SUBTYPE", "COUNT", "SIZE", "STATUS"];
pub const FAILURE_COLUMNS: &[&str] = &["LOCATION", "SUBTYPE", "SOURCES", "MESSAGE"];
pub const SUMMARY_COLUMNS: &[&str] = &["FILE", "KEY", "VALUE"];
pub const COVERAGE_COLUMNS: &[&str] = &[
    "LOCATION", "SUBTYPE", "COVERAGE", "FULL", "FAILED", "RUNS", "MESSAGE",
];
pub const PROFILE_COLUMNS: &[&str] = &["SECTION", "NAME", "COUNT"];
/// The width `NAME` is cut to in the table; JSON keeps the whole name.
const PROFILE_NAME_WIDTH: usize = 80;

/// `--subtype` of `parse locations`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubType {
    Primary,
    Archive,
    System,
}

impl SubType {
    /// The `LocationSubType` value (Observed), compared ignoring case.
    fn value(self) -> &'static str {
        match self {
            Self::Primary => "PrimaryMailBox",
            Self::Archive => "ArchiveMailBox",
            Self::System => "SystemMailbox",
        }
    }
}

/// The filters of `parse locations`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocationFilters {
    pub top: Option<usize>,
    pub with_hits: bool,
    pub sub_type: Option<SubType>,
}

/// Which `parse` subcommand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Locations(LocationFilters),
    Failures,
    Summary,
}

impl What {
    pub fn columns(self) -> &'static [&'static str] {
        match self {
            Self::Locations(_) => LOCATION_COLUMNS,
            Self::Failures => FAILURE_COLUMNS,
            Self::Summary => SUMMARY_COLUMNS,
        }
    }
}

/// The downloaded report of an operation: `parse <case> <op>`
/// (`docs/SPEC.md` section 4.8). Local: the directory is the one
/// `download` and the actions write to, `<root>/cases/<case>/<op>/`, so
/// both values are ids. Its `manifest.json` names the files; the report
/// is the file that may be the action's evidence, by the rule of
/// `action::evidence_files`: an export's `Reports-` file, else an
/// estimate's or item report's file that is not an items part. Of several
/// such files, the first that reads as a report zip with the action's
/// evidence is the report, as `operation get --check` chooses it. Nothing
/// is created, no link below the data root is followed, and a file whose
/// size is not the manifest's is refused. No message names a path.
pub fn downloaded(root: &Path, case: &Path, op: &str, limits: ReportLimits) -> Result<PathBuf> {
    use crate::download::manifest::Manifest;
    use crate::report::EvidenceOf;
    use crate::routes::{CaseId, OperationId};
    let refused = |what: &str| PurviewError::ReportNotDownloaded(what.to_owned());
    let missing = |what: &str| {
        refused(&format!(
            "{what}; download it with 'purview operation get <case> <op> --check', or give \
             the path of the zip, which is the only way to read a file of an add to a review \
             set or of a review set's export"
        ))
    };
    let case = case.to_str().and_then(CaseId::parse).ok_or_else(|| {
        PurviewError::message(
            "with <OP>, the first value is a case id: the report is found in the data \
             directory without signing in, so a case name or a path cannot be used",
        )
    })?;
    let op = OperationId::parse(op)
        .ok_or_else(|| PurviewError::message("<OP> is not an operation id"))?;
    // The data root is used as it is given, as `download` uses it; below
    // it, a link or a file where a directory belongs is refused.
    let mut dir = std::path::absolute(crate::config::normalise(root))?;
    let mut parts = vec!["cases".to_owned(), case.to_string(), op.to_string()].into_iter();
    loop {
        match std::fs::symlink_metadata(&dir) {
            Ok(metadata) if crate::config::is_link_like(&metadata) || !metadata.is_dir() => {
                return Err(refused(
                    "the download directory of this operation, or one above it in the data \
                     directory, is a link or is not a directory",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(missing(
                    "no download of this operation is in the data directory",
                ));
            }
            Err(error) => return Err(error.into()),
        }
        match parts.next() {
            Some(part) => dir.push(part),
            None => break,
        }
    }
    // The manifest's own refusals name its path, which holds both ids.
    let manifest = Manifest::load(&dir).map_err(|error| match error {
        PurviewError::Io(_) => error,
        _ => refused(
            "the manifest.json of this operation's download directory cannot be used: it is \
             a link, too large, not a manifest, of a version this release does not read, or \
             holds a file name that this tool does not write",
        ),
    })?;
    let (case, op) = (case.to_string(), op.to_string());
    let mut found: Vec<(PathBuf, EvidenceOf)> = Vec::new();
    let mut changed = false;
    let mut uncompared = false;
    let mut of_review_set = false;
    for entry in &manifest.files {
        if !entry.case_id.eq_ignore_ascii_case(&case)
            || !entry.operation_id.eq_ignore_ascii_case(&op)
        {
            continue;
        }
        // Only the actions whose evidence a report is; `download` may
        // record another by Graph's own name.
        let (keep, evidence_of) = match entry.action.as_str() {
            "export" => (super::download::Keep::Reports, EvidenceOf::Report),
            "report" => (super::download::Keep::NoItems, EvidenceOf::Report),
            "estimate" => (super::download::Keep::NoItems, EvidenceOf::Estimate),
            super::review_set_write::ADD_ACTION | crate::model::wire::REVIEW_SET_EXPORT_ACTION => {
                of_review_set = true;
                continue;
            }
            _ => continue,
        };
        if entry.server_file_name.is_empty() || !keep.allows(&entry.server_file_name) {
            continue;
        }
        // A recovery an earlier release recorded without comparing the
        // file with the server's is not evidence, as `download` does not
        // reuse it either.
        if entry.recovered && !entry.compared {
            uncompared = true;
            continue;
        }
        // A manifest names files of its own directory only.
        let mut components = Path::new(&entry.file_name).components();
        let (Some(std::path::Component::Normal(name)), None) =
            (components.next(), components.next())
        else {
            continue;
        };
        let path = dir.join(name);
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if !metadata.is_file() || crate::config::is_link_like(&metadata) {
            continue;
        }
        // A changed file is no candidate; it is the refusal only when
        // nothing else is the report, as the check would still find it.
        if metadata.len() != entry.size {
            changed = true;
            continue;
        }
        if !found.iter().any(|(known, _)| *known == path) {
            found.push((path, evidence_of));
        }
    }
    match found.len() {
        0 if changed => Err(refused(
            "the downloaded report is not the size its manifest records; move it aside and \
             download it again with 'purview operation get <case> <op> --check'",
        )),
        0 if uncompared => Err(refused(
            "the downloaded report was recorded by an earlier release without a check against \
             the server; check it with 'purview operation get <case> <op> --check', which needs \
             the operation's download links to be live, or give the zip's path, which is read \
             as given",
        )),
        // No check downloads a file that this lookup would take.
        0 if of_review_set => Err(refused(
            "the files downloaded for this operation are of an add to a review set or of a \
             review set's export, and are never taken as a search's report; to read one, give \
             its path",
        )),
        0 => Err(missing("no report of this operation is downloaded")),
        1 => Ok(found.remove(0).0),
        _ => found
            .into_iter()
            .find(|(path, evidence_of)| {
                ReportFiles::read_for(path, limits, *evidence_of)
                    .is_ok_and(|files| files.has_evidence_for(*evidence_of))
            })
            .map(|(path, _)| path)
            .ok_or_else(|| {
                refused(
                    "more than one downloaded file could be this operation's report and \
                     none reads as one; give the path of the one to read",
                )
            }),
    }
}

/// Reads the zip at `path`, or the folder of an unzipped report's files
/// there, and prints what `what` asks for.
pub fn run(
    env: &mut Env,
    output: &OutputOptions,
    path: &Path,
    limits: ReportLimits,
    what: What,
) -> Result<Produced> {
    // The path is the user's own argument and is not repeated.
    let noun = crate::report::source::noun(path);
    let files = ReportFiles::read_any(path, limits).map_err(|error| unreadable(error, noun))?;
    warn_missing_columns_of(&mut env.stderr, &files, noun);
    match what {
        What::Locations(filters) => locations(env, output, &files, filters, noun),
        What::Failures => failures(env, output, &files, noun),
        What::Summary => summary(env, output, &files, noun),
    }
}

/// `parse coverage`.
#[derive(Debug, Clone)]
pub struct CoverageRequest {
    /// The estimates of one query: the first path, then each `--also`.
    pub paths: Vec<PathBuf>,
    /// `--mailbox`: locations to show whatever the runs found.
    pub mailboxes: Vec<String>,
    /// `--all`: every location, not only those with a failure.
    pub all: bool,
    /// `--allow-renamed`: runs whose Summary files give different search
    /// or case names are read as estimates of one search, unverified.
    pub allow_renamed: bool,
}

/// Reads several estimates of one query and prints, for each location
/// that failed in at least one of them, whether another run searched it
/// in full, or `failed` when none did (`docs/SPEC.md` section 3.5). Each `--mailbox` is shown
/// whatever was found, as `notEstablished` when no run lists it. The
/// JSON envelope's `allSearchedInFull` and the last stderr line say
/// whether every location listed, and every mailbox named, has a run that
/// shows it searched in full (#133). Exit 0
/// whatever is found. The paths are the user's own arguments and are not
/// repeated: a run is named by its position.
pub fn coverage(
    env: &mut Env,
    output: &OutputOptions,
    request: &CoverageRequest,
    limits: ReportLimits,
) -> Result<Produced> {
    // Warnings wait until every run is read and checked, so that a failure
    // under --json leaves standard error empty.
    let mut warnings: Vec<u8> = Vec::new();
    let mut runs = Vec::new();
    for (index, path) in request.paths.iter().enumerate() {
        let number = index + 1;
        let noun = crate::report::source::noun(path);
        let files = ReportFiles::read_any(path, limits)
            .map_err(|error| unreadable(error, noun).context(format!("reading run {number}")))?;
        if files.kind != Kind::Estimate {
            return Err(PurviewError::NotAReportZip(format!(
                "run {number} has no Statistics-*.csv, so it is not an estimate {noun}; \
                 coverage compares estimates"
            )));
        }
        let mut own: Vec<u8> = Vec::new();
        warn_missing_columns_of(&mut own, &files, noun);
        for line in String::from_utf8_lossy(&own).lines() {
            let line = line.strip_prefix("warning: ").unwrap_or(line);
            let _ = writeln!(warnings, "warning: run {number}: {line}");
        }
        runs.push(files);
    }
    // The query a Locations file repeats must be the same in every run;
    // two searches can share a query, so `same_search` compares the names
    // the Summary files give as well.
    let mut first: Option<(usize, &str)> = None;
    let mut every_run_has_query = true;
    for (index, files) in runs.iter().enumerate() {
        let number = index + 1;
        if files.locations.as_ref().is_some_and(|l| l.mixed_queries) {
            return Err(PurviewError::message(format!(
                "run {number} holds rows of more than one query, so its locations cannot be \
                 compared with another run's"
            )));
        }
        match (
            files.locations.as_ref().and_then(|l| l.query.as_deref()),
            first,
        ) {
            (None, _) => {
                every_run_has_query = false;
                let _ = writeln!(
                    warnings,
                    "warning: run {number} does not give its query, so it could not be checked \
                     to be an estimate of the same query as the others"
                );
            }
            (Some(query), None) => first = Some((number, query)),
            (Some(query), Some((earlier, expected))) => {
                if query != expected {
                    return Err(PurviewError::message(format!(
                        "run {earlier} and run {number} are estimates of different queries, so \
                         their locations cannot be compared"
                    )));
                }
            }
        }
    }
    let names_agree = same_search(&runs, request.allow_renamed, &mut warnings)?;
    location_set_warnings(&runs, &mut warnings);
    let evidence: Vec<RunEvidence<'_>> = runs
        .iter()
        .enumerate()
        .map(|(index, files)| {
            let checked = files.collection(EvidenceOf::Estimate)
                != crate::report::estimate::Collection::Unchecked;
            if !checked {
                let _ = writeln!(
                    warnings,
                    "warning: run {} cannot show a location searched in full: its Locations or \
                     Statistics file is missing, lacks a column or has a row that cannot be \
                     read; only its failures are counted, and the rows it names",
                    index + 1
                );
            }
            RunEvidence {
                locations: files.locations.as_ref(),
                errors: files
                    .statistics_errors
                    .as_ref()
                    .map(|read| read.errors.as_slice()),
                checked,
            }
        })
        .collect();
    let all = estimate::coverage(&evidence);
    let named = |location: &LocationCoverage| {
        request
            .mailboxes
            .iter()
            .any(|mailbox| mailbox.eq_ignore_ascii_case(&location.location))
    };
    let failed_once = all.iter().filter(|l| l.runs_failed > 0).count();
    let failed_always = all
        .iter()
        .filter(|l| l.coverage == Coverage::Failed)
        .count();
    let mut shown: Vec<LocationCoverage> = all
        .iter()
        .filter(|location| request.all || location.runs_failed > 0 || named(location))
        .cloned()
        .collect();
    // A named mailbox no run lists: its coverage cannot be established.
    let mut absent: Vec<&String> = Vec::new();
    for mailbox in &request.mailboxes {
        let listed = all
            .iter()
            .any(|location| mailbox.eq_ignore_ascii_case(&location.location));
        let repeated = absent
            .iter()
            .any(|earlier| earlier.eq_ignore_ascii_case(mailbox));
        if !listed && !repeated {
            absent.push(mailbox);
        }
    }
    let absent_count = absent.len();
    for mailbox in absent {
        shown.push(LocationCoverage {
            location: mailbox.clone(),
            sub_type: None,
            coverage: Coverage::NotEstablished,
            runs_searched_in_full: 0,
            runs_failed: 0,
            runs: runs.len(),
            message: None,
        });
    }
    estimate::sort_coverage(&mut shown);
    // Every location a run lists, and every mailbox named, has a run that
    // shows it searched in full. A run that lists nothing shows nothing.
    let listed = all.len();
    let not_shown = all
        .iter()
        .filter(|l| l.coverage != Coverage::SearchedInFull)
        .count();
    let all_searched = listed > 0 && not_shown == 0 && absent_count == 0;
    // Whether the runs were shown to be of one search: one run alone, or
    // a query, a search name and a case name from every run, with no
    // difference that --allow-renamed let by.
    let verified = runs.len() == 1 || (names_agree && every_run_has_query);
    if output.format == OutputFormat::Json {
        let count = shown.len();
        let mut document =
            output.untrusted_json_value(serde_json::to_value(&shown)?, count, &env.redactor)?;
        // Under --results-only the document is the list alone.
        if let (false, Some(envelope)) = (output.results_only, document.as_object_mut()) {
            envelope.insert("allSearchedInFull".into(), all_searched.into());
            envelope.insert("locationsListed".into(), listed.into());
            envelope.insert("sameSearchVerified".into(), verified.into());
        }
        // Only now, so that a failure above leaves standard error empty.
        let _ = env.stderr.write_all(&warnings);
        return Ok(Produced::success(Some(document)));
    }
    let _ = env.stderr.write_all(&warnings);
    let text = |text: &str| crate::redact::shown(text, &env.redactor);
    let table: Vec<Vec<String>> = shown
        .iter()
        .map(|location| {
            vec![
                text(&location.location),
                text(location.sub_type.as_deref().unwrap_or_default()),
                location.coverage.as_str().to_owned(),
                location.runs_searched_in_full.to_string(),
                location.runs_failed.to_string(),
                location.runs.to_string(),
                text(location.message.as_deref().unwrap_or_default()),
            ]
        })
        .collect();
    write_rows(&mut env.stdout, output, COVERAGE_COLUMNS, &table)?;
    let failures = if failed_once == 0 {
        "no location is recorded as failed in any".to_owned()
    } else {
        format!(
            "{failed_once} locations failed in at least one, and {failed_always} of them have \
             no run that shows them searched in full"
        )
    };
    let mut whole =
        if all_searched {
            format!(
            "every one of the {listed} locations listed was searched in full in at least one run"
        )
        } else if listed == 0 {
            "no run lists a location, so none is shown searched in full".to_owned()
        } else if not_shown == 0 {
            format!(
                "each of the {listed} locations listed was searched in full in at least one run"
            )
        } else {
            format!(
            "{not_shown} of the {listed} locations listed have no run that shows them searched \
             in full{}",
            if request.all { "" } else { " (--all lists each)" }
        )
        };
    if absent_count > 0 {
        whole.push_str(&format!(
            "; {absent_count} of the mailboxes named are in no run, so they are not shown \
             searched in full"
        ));
    }
    if !verified {
        whole.push_str("; the runs were not shown to be estimates of one search");
    }
    let _ = writeln!(
        env.stderr,
        "{} runs of one query: {failures}; {whole}",
        runs.len()
    );
    Ok(Produced::success(None))
}

/// The value of a known key of a run's Summary file.
fn summary_value<'a>(files: &'a ReportFiles, key: &str) -> Option<&'a str> {
    files
        .summary
        .as_ref()
        .and_then(|summary| summary.values.get(key))
        .map(String::as_str)
}

/// Refuses runs whose Summary files name different searches, or different
/// cases: two searches can share a query and differ in their sources, and
/// then one's locations say nothing about the other's (#133). A run whose
/// Summary gives no search name is a warning. The names are tenant text
/// and are not repeated. Returns whether every run gave both names and
/// they agreed, so that the comparison covered them all. An estimate's
/// Summary gives both names as `Search Name` and `Case Name` (Observed).
///
/// A search or case renamed between two runs is expected to give
/// different names for one search (Assumption: no pair read spans a
/// rename), and no row of the Summary identifies the search otherwise:
/// `Job ID` is the operation's id (Observed, `docs/api-notes.md`). With
/// `allow_renamed` a difference is a warning, one for each kind that
/// names every run differing from the first, and the result is false:
/// the runs were not shown to be of one search.
fn same_search(runs: &[ReportFiles], allow_renamed: bool, warnings: &mut Vec<u8>) -> Result<bool> {
    // The first run to give each name, and the name: a run that gives
    // only one of the two is still compared on that one.
    let mut searches: Option<(usize, &str)> = None;
    let mut cases: Option<(usize, &str)> = None;
    let mut every_run_named = true;
    // For each kind of name that differed: the runs whose name is not the
    // first one given, and every distinct name seen.
    let mut differed: Vec<(&str, usize, Vec<usize>, std::collections::BTreeSet<&str>)> = Vec::new();
    // A blank name is no name.
    let named = |key: &str, files| summary_value(files, key).filter(|name| !name.trim().is_empty());
    for (index, files) in runs.iter().enumerate() {
        let number = index + 1;
        let search = named("Search Name", files);
        let case = named("Case Name", files);
        every_run_named &= search.is_some() && case.is_some();
        if search.is_none() && runs.len() > 1 {
            let _ = writeln!(
                warnings,
                "warning: run {number} does not give its search's name, so it could not be \
                 checked to be an estimate of the same search as the others"
            );
        }
        let named = [
            (search, &mut searches, "search"),
            (case, &mut cases, "case"),
        ];
        for (name, first, kind) in named {
            let Some(name) = name else { continue };
            match *first {
                None => *first = Some((number, name)),
                Some((earlier, expected)) if expected != name => {
                    if !allow_renamed {
                        return Err(PurviewError::message(format!(
                            "run {earlier} and run {number} are estimates of different \
                             searches (their Summary files give different {kind} names), so \
                             their locations cannot be compared; if they are of one search \
                             that was renamed, or whose case was, add --allow-renamed"
                        )));
                    }
                    let at = match differed.iter().position(|entry| entry.0 == kind) {
                        Some(at) => at,
                        None => {
                            differed.push((kind, earlier, Vec::new(), [expected].into()));
                            differed.len() - 1
                        }
                    };
                    differed[at].2.push(number);
                    differed[at].3.insert(name);
                }
                Some(_) => {}
            }
        }
    }
    // One warning for each kind, naming every run that differs, so that
    // a third name among the runs is not let by unseen.
    for (kind, first, others, names) in &differed {
        let others: Vec<String> = others.iter().map(usize::to_string).collect();
        let _ = writeln!(
            warnings,
            "warning: the runs give {} different {kind} names (run {first}'s is not that of \
             run {}); --allow-renamed reads them as estimates of one search, which their \
             files cannot show",
            names.len(),
            others.join(", "),
        );
    }
    Ok(every_run_named && differed.is_empty())
}

/// A warning for each run whose locations are not the first run's: the
/// search's sources changed between the runs, or the runs are of two
/// searches. A run's locations are those its Locations file lists and
/// those it records a failure for, compared without regard to case or
/// subtype, so that a location that failed with no row in one run and was
/// listed by the rerun is not a difference. Counts only; a location is
/// tenant text.
fn location_set_warnings(runs: &[ReportFiles], warnings: &mut Vec<u8>) {
    let keys = |files: &ReportFiles| -> std::collections::BTreeSet<String> {
        let listed = files
            .locations
            .iter()
            .flat_map(|locations| &locations.rows)
            .map(|row| row.location.to_lowercase());
        let failed = files
            .failed_locations()
            .into_iter()
            .map(|failure| failure.location.to_lowercase());
        listed.chain(failed).collect()
    };
    let Some((first, later)) = runs.split_first() else {
        return;
    };
    let expected = keys(first);
    for (index, files) in later.iter().enumerate() {
        let found = keys(files);
        let added = found.difference(&expected).count();
        let lacking = expected.difference(&found).count();
        if added + lacking > 0 {
            let _ = writeln!(
                warnings,
                "warning: run {} has {added} locations that run 1 does not, and lacks \
                 {lacking} that run 1 has; the runs may be estimates of different searches, \
                 or of one search whose sources changed",
                index + 2
            );
        }
    }
}

/// An I/O error as a message that names the kind of path given (`noun`:
/// `zip` or `folder`) and never the path.
fn unreadable(error: PurviewError, noun: &str) -> PurviewError {
    match error {
        PurviewError::Io(io) => {
            PurviewError::message(format!("the {noun} given cannot be read: {}", io.kind()))
        }
        other => other,
    }
}

/// A warning for each column the parser looked for and did not find.
pub fn warn_missing_columns(log: &mut dyn Write, files: &ReportFiles) {
    warn_missing_columns_of(log, files, "zip");
}

/// `warn_missing_columns` for a `noun` of `zip` or `folder`.
fn warn_missing_columns_of(log: &mut dyn Write, files: &ReportFiles, noun: &str) {
    if !files.missing_columns.is_empty() {
        let _ = writeln!(
            log,
            "warning: columns missing from the {noun}'s files: {}",
            files.missing_columns.join(", ")
        );
    }
    if !files.duplicates.is_empty() {
        let _ = writeln!(
            log,
            "warning: the {noun} holds more than one file of these kinds, and only the first \
             of each was read: {}",
            files.duplicates.join(", ")
        );
    }
    if files.unusable_rows() > 0 {
        let _ = writeln!(
            log,
            "warning: {} Locations or Statistics rows have no location, status or StatType, so \
             the collection cannot be checked",
            files.unusable_rows()
        );
    }
    if let Some(count) = files
        .locations
        .as_ref()
        .map(|locations| locations.unreadable_counts)
        .filter(|count| *count > 0)
    {
        let _ = writeln!(
            log,
            "warning: {count} Locations rows have a Count or Size that is not a whole number; \
             they are shown as unknown"
        );
    }
}

fn locations(
    env: &mut Env,
    output: &OutputOptions,
    files: &ReportFiles,
    filters: LocationFilters,
    noun: &str,
) -> Result<Produced> {
    let Some(locations) = &files.locations else {
        return Err(PurviewError::NotAReportZip(format!(
            "the {noun} has no Locations-*.csv, so it is not an estimate or report {noun}"
        )));
    };
    let mut rows: Vec<LocationRow> = locations
        .rows
        .iter()
        .filter(|row| !filters.with_hits || row.count.is_some_and(|count| count > 0))
        .filter(|row| {
            filters.sub_type.is_none_or(|wanted| {
                row.sub_type
                    .as_deref()
                    .is_some_and(|sub| sub.eq_ignore_ascii_case(wanted.value()))
            })
        })
        .cloned()
        .collect();
    by_hits(&mut rows);
    if let Some(top) = filters.top {
        rows.truncate(top);
    }
    if output.format == OutputFormat::Json {
        let count = rows.len();
        return Ok(Produced::success(Some(output.untrusted_json_value(
            serde_json::to_value(&rows)?,
            count,
            &env.redactor,
        )?)));
    }
    let table: Vec<Vec<String>> = rows.iter().map(|row| location_cells(row, env)).collect();
    write_rows(&mut env.stdout, output, LOCATION_COLUMNS, &table)?;
    Ok(Produced::success(None))
}

/// One location as table cells, tenant text through `redact::shown`.
pub fn location_cells(row: &LocationRow, env: &Env) -> Vec<String> {
    let shown = |text: &str| crate::redact::shown(text, &env.redactor);
    let number = |value: Option<u64>| {
        value
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".into())
    };
    vec![
        shown(&row.location),
        shown(row.sub_type.as_deref().unwrap_or_default()),
        number(row.count),
        number(row.size),
        shown(row.status.as_deref().unwrap_or_default()),
    ]
}

/// One failed location as table cells.
pub fn failure_cells(failure: &FailedLocation, env: &Env) -> Vec<String> {
    let shown = |text: &str| crate::redact::shown(text, &env.redactor);
    vec![
        shown(&failure.location),
        shown(failure.sub_type.as_deref().unwrap_or_default()),
        failure.sources.join(","),
        shown(failure.message.as_deref().unwrap_or_default()),
    ]
}

fn failures(
    env: &mut Env,
    output: &OutputOptions,
    files: &ReportFiles,
    noun: &str,
) -> Result<Produced> {
    if files.locations.is_none() && files.statistics_errors.is_none() {
        return Err(PurviewError::NotAReportZip(format!(
            "the {noun} has neither Locations-*.csv nor Statistics-*.csv, so it is not an \
             estimate or report {noun}"
        )));
    }
    if files.kind == crate::report::Kind::Estimate && files.locations.is_none() {
        let _ = writeln!(
            env.stderr,
            "warning: the estimate {noun} has no Locations-*.csv; only Statistics errors are shown"
        );
    }
    let failed = files.failed_locations();
    if output.format == OutputFormat::Json {
        let count = failed.len();
        return Ok(Produced::success(Some(output.untrusted_json_value(
            serde_json::to_value(&failed)?,
            count,
            &env.redactor,
        )?)));
    }
    let table: Vec<Vec<String>> = failed
        .iter()
        .map(|failure| failure_cells(failure, env))
        .collect();
    write_rows(&mut env.stdout, output, FAILURE_COLUMNS, &table)?;
    Ok(Produced::success(None))
}

fn summary(
    env: &mut Env,
    output: &OutputOptions,
    files: &ReportFiles,
    noun: &str,
) -> Result<Produced> {
    if files.summary.is_none() && files.settings.is_none() {
        return Err(PurviewError::NotAReportZip(format!(
            "the {noun} has neither Summary-*.csv nor Settings-*.csv"
        )));
    }
    if output.format == OutputFormat::Json {
        let value = json!({
            "kind": files.kind.as_str(),
            "summary": files.summary.as_ref().map(|summary| json!({
                "values": summary.values,
                "groups": summary.groups,
                "locationCount": summary.location_count(),
                "startTime": summary.start_time().map(|time| time.to_rfc3339()),
            })),
            "settings": files.settings,
        });
        return Ok(Produced::success(Some(output.untrusted_json_value(
            value,
            1,
            &env.redactor,
        )?)));
    }
    let shown = |text: &str| sanitize(&crate::redact::shown(text, &env.redactor));
    let mut table: Vec<Vec<String>> = Vec::new();
    if let Some(summary) = &files.summary {
        for (key, value) in &summary.values {
            table.push(vec!["Summary".into(), shown(key), shown(value)]);
        }
    }
    for setting in files.settings.iter().flatten() {
        table.push(vec![
            "Settings".into(),
            shown(&setting.name),
            shown(setting.value.as_deref().unwrap_or_default()),
        ]);
    }
    write_rows(&mut env.stdout, output, SUMMARY_COLUMNS, &table)?;
    Ok(Produced::success(None))
}

/// `--json` holds every record in memory; above this many it is refused
/// unless `--force-buffer` is given.
pub const JSON_MAX_RECORDS: usize = 10_000;

/// The checked arguments of `parse items`.
#[derive(Debug, Clone)]
pub struct ItemsRequest {
    pub zip: PathBuf,
    /// `--also`: further reports read with `zip` as one set.
    pub also: Vec<PathBuf>,
    pub filters: Filters,
    pub all_rows: bool,
    pub max_unique: usize,
    /// One document rather than JSON Lines.
    pub json: bool,
    pub force_buffer: bool,
}

/// `parse items`: JSON Lines on stdout (after the pass, or as each row is
/// read with `--all-rows`), or one document with `--json`, and a summary
/// on stderr. Exit 4 when a record could not be printed.
pub fn items(
    env: &mut Env,
    output: &OutputOptions,
    request: &ItemsRequest,
    limits: ReportLimits,
) -> Result<Produced> {
    let marker = if output.wrap_untrusted && !request.json {
        let id = crate::output::untrusted_id()?;
        let _ = writeln!(env.stderr, "{}", crate::output::untrusted_notice(&id));
        Some(id)
    } else {
        None
    };
    let too_many = || {
        PurviewError::message(format!(
            "--json holds every record in memory and stops at {JSON_MAX_RECORDS}; use JSON \
             Lines (the default, or --jsonl), or add --force-buffer"
        ))
    };
    let mut buffered: Vec<serde_json::Value> = Vec::new();
    let mut unprinted = 0usize;
    let mut written = 0usize;
    let mut dedup = Dedup::new(request.max_unique);
    let read = {
        let stdout = &mut env.stdout;
        let redactor = env.redactor.clone();
        let mut each = |row: items::ItemRow| {
            if !request.all_rows {
                dedup.add(row)?;
                // A document past the limit is certain to be refused: stop
                // now rather than hold the rest.
                if request.json && !request.force_buffer && dedup.len() > JSON_MAX_RECORDS {
                    return Err(too_many());
                }
                return Ok(());
            }
            if request.json {
                if buffered.len() == JSON_MAX_RECORDS && !request.force_buffer {
                    return Err(too_many());
                }
                buffered.push(row.record());
                return Ok(());
            }
            written += 1;
            if !crate::output::write_json_line(
                stdout,
                &redactor,
                marker.as_deref(),
                row.record(),
                &["key"],
            )? {
                unprinted += 1;
            }
            Ok(())
        };
        // The report, then each --also report in the order given, as one
        // set: the same de-duplication runs over all of them.
        let mut tally = Tally::default();
        let mut failed = None;
        for (index, path) in std::iter::once(&request.zip)
            .chain(&request.also)
            .enumerate()
        {
            match items::read_any(path, limits, &request.filters, &mut each) {
                Ok(read) => tally.absorb(read),
                Err(error) => {
                    failed = Some((index, error));
                    break;
                }
            }
        }
        match failed {
            Some(failure) => Err(failure),
            None => Ok(tally),
        }
    };
    // The path is the user's own argument and is not repeated. A failed
    // stdout under --all-rows keeps its own error, for cli to report.
    let tally = read.map_err(|(index, error)| match error {
        PurviewError::Io(_) if !env.stdout.has_failed() => {
            unreadable(error, &given(index, &request.zip, &request.also))
        }
        other => of_also(index, other),
    })?;
    let by_kind = dedup.by_kind();
    let unique = (dedup.len(), dedup.hash_keys());
    if !request.all_rows {
        let found = dedup.finish();
        if request.json && found.len() > JSON_MAX_RECORDS && !request.force_buffer {
            return Err(too_many());
        }
        for (key, agg) in &found {
            let record = items::unique_record(key, agg);
            if request.json {
                buffered.push(record);
                continue;
            }
            written += 1;
            if !crate::output::write_json_line(
                &mut env.stdout,
                &env.redactor,
                marker.as_deref(),
                record,
                &["key"],
            )? {
                unprinted += 1;
            }
        }
    }
    items_summary(
        &mut env.stderr,
        "parse items",
        &tally,
        request.all_rows.then_some(written),
        unique,
    );
    pooled_summary(
        &mut env.stderr,
        1 + request.also.len(),
        (!request.all_rows).then_some(by_kind),
    );
    if unprinted > 0 {
        let _ = writeln!(
            env.stderr,
            "warning: {unprinted} records held a secret that could not be removed, and were \
             written as their key and an error"
        );
    }
    let exit_code = if unprinted > 0 { 4 } else { 0 };
    if request.json {
        let count = buffered.len();
        let document = output.untrusted_json_value(
            serde_json::Value::Array(buffered),
            count,
            &env.redactor,
        )?;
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

/// The checked arguments of `parse profile`.
#[derive(Debug, Clone)]
pub struct ProfileRequest {
    pub zip: PathBuf,
    /// `--also`: further reports read with `zip` as one set.
    pub also: Vec<PathBuf>,
    pub filters: Filters,
    pub max_unique: usize,
    pub identity: Identity,
    pub options: Options,
}

/// `parse profile`: one document, or a `SECTION`, `NAME`, `COUNT` table,
/// and the summary of `parse items` on stderr.
pub fn profile(
    env: &mut Env,
    output: &OutputOptions,
    request: &ProfileRequest,
    limits: ReportLimits,
) -> Result<Produced> {
    let paths: Vec<&Path> = std::iter::once(&request.zip)
        .chain(&request.also)
        .map(PathBuf::as_path)
        .collect();
    let read = profile::read_all(
        &paths,
        true,
        limits,
        &request.filters,
        request.max_unique,
        &request.identity,
        request.options,
    )
    // The path is the user's own argument and is not repeated.
    .map_err(|(index, error)| {
        of_also(
            index,
            unreadable(error, &given(index, &request.zip, &request.also)),
        )
    })?;
    items_summary(
        &mut env.stderr,
        "parse profile",
        &read.tally,
        None,
        read.unique,
    );
    pooled_summary(&mut env.stderr, paths.len(), Some(read.by_kind));
    channel_note(&mut env.stderr);
    if output.format == OutputFormat::Json {
        return Ok(Produced::success(Some(output.untrusted_json_value(
            read.profile.to_value(),
            1,
            &env.redactor,
        )?)));
    }
    let table: Vec<Vec<String>> = read
        .profile
        .rows()
        .into_iter()
        .map(|[section, name, count]| {
            vec![
                section,
                super::cut(
                    &sanitize(&crate::redact::shown(&name, &env.redactor)),
                    PROFILE_NAME_WIDTH,
                ),
                count,
            ]
        })
        .collect();
    write_rows(&mut env.stdout, output, PROFILE_COLUMNS, &table)?;
    Ok(Produced::success(None))
}

/// What to call the report at `index` of the set in an error: the zip or
/// folder given, or the one given by the `--also` at that position, from
/// 1. Never the path.
fn given(index: usize, zip: &Path, also: &[PathBuf]) -> String {
    match index.checked_sub(1).and_then(|at| also.get(at)) {
        None => crate::report::source::noun(zip).to_owned(),
        Some(path) => format!(
            "{} of --also number {index}",
            crate::report::source::noun(path)
        ),
    }
}

/// `error` from the report at `index` of the set: one about what the
/// report holds says which `--also` it came from, under the same code.
fn of_also(index: usize, error: PurviewError) -> PurviewError {
    if index == 0 {
        return error;
    }
    match error {
        PurviewError::NotAReportZip(_)
        | PurviewError::ReportFolderRefused(_)
        | PurviewError::HostileZip(_)
        | PurviewError::RecordTooLarge { .. } => error.context(format!("--also number {index}")),
        other => other,
    }
}

/// Under `items_summary`, for `parse items` and `parse profile`: how many
/// reports were read as one set, when more than one, and the unique items
/// by key kind, so that a reader sees how much of the count rests on the
/// weaker keys (#75). `by_kind` is `None` under `--all-rows`.
pub fn pooled_summary(log: &mut dyn Write, reports: usize, by_kind: Option<[usize; 3]>) {
    if reports > 1 {
        let _ = writeln!(
            log,
            "  {reports} reports read as one set: an item in more than one of them is one \
             unique item{}",
            if by_kind.is_some() {
                ", with its copies and locations counted across all"
            } else {
                "; --all-rows writes every row of each"
            }
        );
    }
    if let Some([message_id, immutable_id, hash]) = by_kind {
        let _ = writeln!(
            log,
            "  unique items by key: {message_id} by Internet message ID, {immutable_id} by \
             Immutable ID, {hash} by a hash of their fields"
        );
    }
}

/// The note under the summary of `parse profile`: what a search over every
/// mailbox leaves out of Teams (`action::CHANNEL_GAP`).
pub fn channel_note(log: &mut dyn Write) {
    let _ = writeln!(log, "  note: {}", super::action::CHANNEL_GAP);
}

/// The stderr summary of `parse items` and `parse profile` (`command`):
/// counts and column names only, never a field's text. `rows_written` is
/// set under `--all-rows`. `unique` is the unique items and those keyed by
/// hash.
pub fn items_summary(
    log: &mut dyn Write,
    command: &str,
    tally: &Tally,
    rows_written: Option<usize>,
    unique: (usize, usize),
) {
    let plural =
        |count: u64, word: &str| format!("{count} {word}{}", if count == 1 { "" } else { "s" });
    let what = match rows_written {
        Some(_) => format!("{} written", plural(tally.matched, "row")),
        None => format!(
            "{} ({} keyed by a hash of their fields)",
            plural(unique.0 as u64, "unique item"),
            unique.1
        ),
    };
    let _ = writeln!(
        log,
        "{command}: {} read from {}, {} matched the filters; {what}",
        plural(tally.rows, "row"),
        plural(tally.files as u64, "Items file"),
        tally.matched,
    );
    if tally.copilot > 0 {
        let _ = writeln!(
            log,
            "  Copilot conversations left out: {} (parse items or parse profile with \
             --include-copilot keeps them)",
            plural(tally.copilot, "row")
        );
    }
    if !tally.missing_columns.is_empty() {
        let names: Vec<&str> = tally.missing_columns.iter().copied().collect();
        let _ = writeln!(
            log,
            "warning: columns missing from the report's Items files: {}",
            names.join(", ")
        );
    }
    if tally.hash_rows > 0 {
        let _ = writeln!(
            log,
            "warning: {} had neither an Internet message ID nor an Immutable ID and were \
             keyed by a hash of their class, date, sender, subject and conversation name; \
             copies of one item may then count as different items",
            plural(tally.hash_rows, "matched row")
        );
    }
    if tally.unreadable_dates > 0 {
        let _ = writeln!(
            log,
            "warning: {} had a Date that could not be read; their date is null, and a date \
             filter leaves them out",
            plural(tally.unreadable_dates, "row")
        );
    }
}

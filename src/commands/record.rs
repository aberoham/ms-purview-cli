//! `case record <case>` (`docs/SPEC.md` section 3.5): a read-only record
//! of what a case searched, where, and with what result, for handing over
//! with an investigation. It reads the case, its searches and their
//! sources, its operations and its hold lists from Graph, and the reports
//! already downloaded into the data directory. It never downloads.
//!
//! Graph's operation records do not name their search (`$expand=search`
//! is refused, Observed, `docs/api-notes.md`), so an operation is put
//! under a search only through a downloaded report: its Summary file's
//! `Job ID` must be the operation's id (Observed, #140) and its `Search
//! Name` and `Query` must be those of exactly one listed search.

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::case::{failure_text, hold_reads};
use super::operation::{resolve, Entry};
use super::search::SOURCES;
use super::{date_text, resolve_case, time_text, Produced, Session};
use crate::error::{PurviewError, Result};
use crate::graph::{ListStop, MAX_PAGES};
use crate::model::valid::CaseKey;
use crate::model::wire::{
    identity, Action, OperationDetail, OperationRecord, SearchRecord, Source,
};
use crate::output::{sanitize, write_fields, write_rows, OutputFormat, OutputOptions};
use crate::report::estimate::FailedLocation;
use crate::report::{EvidenceOf, ReportFiles, ReportLimits};
use crate::routes::{CaseId, OperationId, Query, ReadRoute, SearchId};
use crate::sources::{Found, Intended, IntendedList};

/// What `case record` reads with, checked before sign-in.
#[derive(Debug, Clone)]
pub struct Options {
    /// `--markdown`: a Markdown document on stdout.
    pub markdown: bool,
    /// The data directory root that `download` writes to.
    pub data_root: PathBuf,
    pub limits: ReportLimits,
}

/// The statements every record carries about what it cannot show.
pub const NOTES: &[&str] = &[
    "A search over every tenant mailbox is not shown to cover a team's channel posts: in field \
     checks such searches missed standard, shared and new private channel posts. Only a search \
     that names the team as a source, with --team, searches them.",
    "A search whose query has neither kind:email nor kind:microsoftteams can match both email \
     and Teams messages; which of them it searches depends on its sources, as each search's \
     Teams line says.",
    "Graph's operation records do not name their search. An operation is matched to a search \
     only through its report downloaded into the data directory; an operation listed as not \
     matched has no local evidence that ties it to one listed search, and 'purview operation \
     get <case> <op> --check' downloads the report of one with none.",
    "The record shows what Graph and the downloaded reports held when it was made. It does not \
     show who approved each action or why a search was made.",
];

/// The note added when the search list did not reach its end.
const SEARCHES_INCOMPLETE_NOTE: &str = "The search list was not read to its end, so an \
     operation not matched to a search may belong to a search this record does not list, and a \
     match is not shown to be the only search with that name and query.";

/// One list as read: its entries, and why it stopped before its last
/// page, as fixed text with no tenant text.
struct ListRead {
    items: Vec<Value>,
    gap: Option<String>,
}

impl ListRead {
    fn complete(&self) -> bool {
        self.gap.is_none()
    }
}

fn stop_text(stop: ListStop) -> String {
    match stop {
        ListStop::RepeatedLink => "Graph's paging repeated a link".to_owned(),
        ListStop::PageLimit => format!("it did not end within {MAX_PAGES} pages"),
    }
}

fn failed_text(error: &PurviewError) -> String {
    format!("a read failed ({})", failure_text(error))
}

/// Reads a list to its end, through paging links to that collection
/// alone, as the hold and source checks read them, keeping the pages read
/// before a page that failed or a link that was refused. A token that
/// cannot be had fails the command.
async fn read_list(session: &mut Session<'_>, route: &ReadRoute) -> Result<ListRead> {
    let read = session
        .graph
        .list_bound_partial(route, &Query::new(), &mut session.env.stderr)
        .await;
    match read {
        Ok((listing, None)) => Ok(ListRead {
            gap: listing.stopped.map(stop_text),
            items: listing.items,
        }),
        Ok((_, Some(error))) | Err(error) if error.is_token_unavailable() => Err(error),
        Ok((listing, Some(error))) => Ok(ListRead {
            items: listing.items,
            gap: Some(failed_text(&error)),
        }),
        Err(error) => Ok(ListRead {
            items: Vec::new(),
            gap: Some(failed_text(&error)),
        }),
    }
}

/// The reasons the record is incomplete, each a code and a message
/// naming the list or operation, with no tenant text.
#[derive(Default)]
struct Gaps {
    reasons: Vec<(&'static str, String)>,
    /// Whether the search list is not known in full, so that a search an
    /// operation belongs to may be missing from it.
    searches_incomplete: bool,
}

impl Gaps {
    fn note(&mut self, what: impl FnOnce() -> String, read: &ListRead) {
        if let Some(gap) = &read.gap {
            self.push(
                LIST_INCOMPLETE,
                format!("the {} was not read to its last page: {gap}", what()),
            );
        }
    }

    fn push(&mut self, code: &'static str, message: String) {
        self.reasons.push((code, message));
    }

    fn messages(&self) -> Vec<String> {
        self.reasons
            .iter()
            .map(|(_, message)| message.clone())
            .collect()
    }
}

const LIST_INCOMPLETE: &str = "ListIncomplete";
const OPERATION_NOT_READ: &str = "OperationNotRead";

/// One search of the case, with its source lists.
struct SearchEntry {
    record: SearchRecord,
    id: Option<SearchId>,
    /// The custodian, non-custodial and additional sources, in the order
    /// of `search::SOURCES`; `None` when the search has no valid id.
    sources: Option<[ListRead; 3]>,
}

/// What the data directory holds for one operation.
enum Local {
    /// Not an estimate, item report or export, or no valid id.
    NotApplicable,
    NotDownloaded,
    /// A download whose report cannot be found or read.
    Unusable,
    Read(Box<LocalReport>),
}

/// What a downloaded report says.
struct LocalReport {
    search_name: Option<String>,
    query: Option<String>,
    job_id: Option<String>,
    /// Whether the report holds more than one Summary file, so that which
    /// search it names is not known.
    several_summaries: bool,
    /// Whether the Summary gives one of the keys a match reads more than
    /// once, with different values.
    summary_conflict: bool,
    /// `None` when the zip has no single Locations file with a `Location`
    /// column.
    location_count: Option<usize>,
    /// `None` as for `location_count`, or when a row that did not fail
    /// has no readable `Count`, so that the figure is never a guess.
    locations_with_hits: Option<usize>,
    unreadable_counts: usize,
    collection: crate::report::estimate::Collection,
    failed: Vec<FailedLocation>,
}

/// Why an operation is not under a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unmatched {
    NotAReport,
    NoLocalFiles,
    LocalFilesUnusable,
    NoSearchName,
    NoJobId,
    JobIdUnreadable,
    OtherOperation,
    NoSearchWithName,
    QueryDiffers,
    SeveralSearches,
    SearchListIncomplete,
    SearchNotRuledOut,
    SeveralSummaries,
    SummaryConflict,
}

impl Unmatched {
    pub fn code(self) -> &'static str {
        match self {
            Self::NotAReport => "notAReport",
            Self::NoLocalFiles => "noLocalFiles",
            Self::LocalFilesUnusable => "localFilesUnusable",
            Self::NoSearchName => "noSearchName",
            Self::NoJobId => "noJobId",
            Self::JobIdUnreadable => "jobIdUnreadable",
            Self::OtherOperation => "otherOperation",
            Self::NoSearchWithName => "noSearchWithName",
            Self::QueryDiffers => "queryDiffers",
            Self::SeveralSearches => "severalSearches",
            Self::SearchListIncomplete => "searchListIncomplete",
            Self::SearchNotRuledOut => "searchNotRuledOut",
            Self::SeveralSummaries => "severalSummaries",
            Self::SummaryConflict => "summaryConflict",
        }
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::NotAReport => "not an estimate, item report or export",
            Self::NoLocalFiles => "no report downloaded",
            Self::LocalFilesUnusable => "the downloaded report cannot be read",
            Self::NoSearchName => "the report's Summary gives no search name",
            Self::NoJobId => "the report's Summary gives no Job ID",
            Self::JobIdUnreadable => "the report's Summary has a Job ID that is not an id",
            Self::OtherOperation => "the report's Summary names another operation",
            Self::NoSearchWithName => "no listed search has the report's search name",
            Self::QueryDiffers => "the search with that name now has another query",
            Self::SeveralSearches => "several searches have that name and query",
            Self::SearchListIncomplete => {
                "the search list was not read to its end, so a match is not shown to be the only one"
            }
            Self::SearchNotRuledOut => {
                "a listed search's name or query cannot be read, so it cannot be ruled out"
            }
            Self::SeveralSummaries => "the report holds more than one Summary file",
            Self::SummaryConflict => {
                "the report's Summary gives its Job ID, Search Name or Query more than once, \
                 with different values"
            }
        }
    }
}

/// The search a downloaded report belongs to, by index into `searches`
/// (each a name and a query): the Summary must give a `Job ID` that is
/// `op`, and exactly one search must have the Summary's search name and
/// query, compared with surrounding white space removed.
fn match_search(
    op: &OperationId,
    report: &LocalReport,
    searches: &[(Option<&str>, Option<&str>)],
) -> std::result::Result<usize, Unmatched> {
    if report.several_summaries {
        return Err(Unmatched::SeveralSummaries);
    }
    if report.summary_conflict {
        return Err(Unmatched::SummaryConflict);
    }
    let job = report
        .job_id
        .as_deref()
        .filter(|job| !job.trim().is_empty())
        .ok_or(Unmatched::NoJobId)?;
    match OperationId::parse(job) {
        None => return Err(Unmatched::JobIdUnreadable),
        Some(job) if job != *op => return Err(Unmatched::OtherOperation),
        Some(_) => {}
    }
    let name = report
        .search_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or(Unmatched::NoSearchName)?;
    // A search whose name, or same-named search whose query, cannot be
    // read may be the one the report names, so no match is unique.
    if searches.iter().any(|(found, _)| found.is_none()) {
        return Err(Unmatched::SearchNotRuledOut);
    }
    let named: Vec<usize> = searches
        .iter()
        .enumerate()
        .filter(|(_, (found, _))| found.map(str::trim) == Some(name))
        .map(|(index, _)| index)
        .collect();
    if named.is_empty() {
        return Err(Unmatched::NoSearchWithName);
    }
    if named.iter().any(|index| searches[*index].1.is_none()) {
        return Err(Unmatched::SearchNotRuledOut);
    }
    let query = report.query.as_deref().map(str::trim);
    let same: Vec<usize> = named
        .into_iter()
        .filter(|index| query.is_some() && searches[*index].1.map(str::trim) == query)
        .collect();
    match same.as_slice() {
        [] => Err(Unmatched::QueryDiffers),
        [only] => Ok(*only),
        _ => Err(Unmatched::SeveralSearches),
    }
}

/// `case record <case>`.
pub async fn run(session: &mut Session<'_>, key: &CaseKey, options: &Options) -> Result<Produced> {
    let case = resolve_case(&session.graph, key, &mut session.env.stderr)
        .await
        .map_err(without_graph_message)?;
    let mut gaps = Gaps::default();
    let searches = read_searches(session, case.id, &mut gaps).await?;
    let operations = read_operations(session, case.id, &mut gaps).await?;
    let mut holds = Vec::new();
    for (name, route) in hold_reads(case.id) {
        let read = read_list(session, &route).await?;
        gaps.note(|| format!("case's {name} list"), &read);
        holds.push(HoldList {
            name,
            count: read.complete().then_some(read.items.len()),
            any: !read.items.is_empty(),
        });
    }
    let locals: Vec<Local> = operations
        .iter()
        .map(|entry| local_report(entry, case.id, options))
        .collect();
    let keys: Vec<(Option<&str>, Option<&str>)> = searches
        .iter()
        .map(|search| {
            (
                search.record.display_name.as_deref(),
                search.record.content_query.as_deref(),
            )
        })
        .collect();
    let mut matched: Vec<Vec<Value>> = vec![Vec::new(); searches.len()];
    let mut unmatched = Vec::new();
    for (entry, local) in operations.iter().zip(&locals) {
        let id = entry.record.id.as_deref().and_then(OperationId::parse);
        let found = match (local, &id) {
            (Local::Read(report), Some(id)) => match match_search(id, report, &keys) {
                Ok(_) if gaps.searches_incomplete => Err(Unmatched::SearchListIncomplete),
                found => found,
            },
            (Local::NotDownloaded, _) => Err(Unmatched::NoLocalFiles),
            (Local::Unusable, _) => Err(Unmatched::LocalFilesUnusable),
            _ => Err(Unmatched::NotAReport),
        };
        let mut value = operation_json(entry, local, case.id);
        match found {
            Ok(index) => matched[index].push(value),
            Err(reason) => {
                value["unmatchedReason"] = json!(reason.code());
                unmatched.push(value);
            }
        }
    }
    let mut notes: Vec<&str> = NOTES.to_vec();
    if gaps.searches_incomplete {
        notes.push(SEARCHES_INCOMPLETE_NOTE);
    }
    let results = json!({
        "case": case.record.raw,
        "searches": searches
            .iter()
            .zip(matched)
            .map(|(search, operations)| search_json(search, operations))
            .collect::<Vec<_>>(),
        "unmatchedOperations": unmatched,
        "holds": holds_json(&holds),
        "notes": notes,
    });
    print(session, options, results, &gaps)
}

/// The error with Graph's own message removed, at any depth of context:
/// the message can quote tenant text. The code, status and support
/// identifiers stay.
fn without_graph_message(error: PurviewError) -> PurviewError {
    match error {
        PurviewError::Graph(mut details) => {
            details.message.clear();
            PurviewError::Graph(details)
        }
        PurviewError::Context { context, source } => PurviewError::Context {
            context,
            source: Box::new(without_graph_message(*source)),
        },
        other => other,
    }
}

async fn read_searches(
    session: &mut Session<'_>,
    case: CaseId,
    gaps: &mut Gaps,
) -> Result<Vec<SearchEntry>> {
    let read = read_list(session, &ReadRoute::Searches(case)).await?;
    gaps.note(|| "search list".to_owned(), &read);
    gaps.searches_incomplete = !read.complete();
    let total = read.items.len();
    let records: Vec<SearchRecord> = read
        .items
        .into_iter()
        .filter_map(SearchRecord::from_value)
        .collect();
    if records.len() < total {
        gaps.searches_incomplete = true;
        gaps.push(
            LIST_INCOMPLETE,
            format!(
                "{} entries of the search list are not JSON objects",
                total - records.len()
            ),
        );
    }
    let mut searches = Vec::new();
    for (index, record) in records.into_iter().enumerate() {
        let id = record.id.as_deref().and_then(SearchId::parse);
        let sources = match id {
            None => {
                gaps.push(
                    LIST_INCOMPLETE,
                    format!(
                        "search {} of the list has no valid id, so its sources were not read",
                        index + 1
                    ),
                );
                None
            }
            Some(id) => {
                let mut reads = Vec::new();
                for (sources, key, _) in SOURCES {
                    let read =
                        read_list(session, &ReadRoute::SearchSources(case, id, sources)).await?;
                    gaps.note(|| format!("{key} list of search {id}"), &read);
                    reads.push(read);
                }
                reads.try_into().ok()
            }
        };
        searches.push(SearchEntry {
            record,
            id,
            sources,
        });
    }
    Ok(searches)
}

async fn read_operations(
    session: &mut Session<'_>,
    case: CaseId,
    gaps: &mut Gaps,
) -> Result<Vec<Entry>> {
    let read = read_list(session, &ReadRoute::Operations(case)).await?;
    gaps.note(|| "operation list".to_owned(), &read);
    let total = read.items.len();
    let mut entries: Vec<Entry> = read
        .items
        .into_iter()
        .filter_map(OperationRecord::from_value)
        .map(|record| Entry {
            record,
            source: Source::List,
            not_read: None,
        })
        .collect();
    if entries.len() < total {
        gaps.push(
            LIST_INCOMPLETE,
            format!(
                "{} entries of the operation list are not JSON objects",
                total - entries.len()
            ),
        );
    }
    resolve(session, case, &mut entries).await?;
    for entry in &entries {
        if let Some((code, status)) = &entry.not_read {
            let which = match entry.record.id.as_deref().and_then(OperationId::parse) {
                Some(id) => format!("operation {id}"),
                None => "an operation with no valid id".to_owned(),
            };
            let why = match status {
                0 => code.clone(),
                status => format!("{code}, HTTP {status}"),
            };
            // Only the list's one action for both item reports and exports
            // leaves the kind open; any other action is known from the list.
            let open = match entry.record.action(entry.source) {
                Action::ExportReportOrResult => ", so it may be an item report or an export",
                _ => "",
            };
            gaps.push(
                OPERATION_NOT_READ,
                format!("{which} could not be read ({why}){open}"),
            );
        }
    }
    entries.sort_by_key(|entry| entry.record.created_date_time);
    Ok(entries)
}

/// The Summary keys a match reads.
const MATCH_KEYS: [&str; 3] = ["Job ID", "Search Name", "Query"];

/// What the data directory holds for the operation. Nothing is
/// downloaded; a report that cannot be found or read is `Unusable`.
fn local_report(entry: &Entry, case: CaseId, options: &Options) -> Local {
    let evidence_of = match entry.record.action(entry.source) {
        Action::Estimate => EvidenceOf::Estimate,
        Action::ExportReport | Action::ExportResult | Action::ExportReportOrResult => {
            EvidenceOf::Report
        }
        Action::Other(_) => return Local::NotApplicable,
    };
    let Some(op) = entry.record.id.as_deref().and_then(OperationId::parse) else {
        return Local::NotApplicable;
    };
    let case = case.to_string();
    let path = match super::parse::downloaded(
        &options.data_root,
        Path::new(&case),
        &op.to_string(),
        options.limits,
    ) {
        Ok(path) => path,
        Err(PurviewError::ReportNotDownloaded(_)) if download_missing(options, &case, &op) => {
            return Local::NotDownloaded
        }
        Err(_) => return Local::Unusable,
    };
    // Every file is read, for the Summary that names the search.
    let Ok(files) = ReportFiles::read(&path, options.limits) else {
        return Local::Unusable;
    };
    let summary = |key: &str| {
        files
            .summary
            .as_ref()
            .and_then(|summary| summary.values.get(key))
            .cloned()
    };
    // Without the `Location` column every row is discarded, and with two
    // Locations files only the first is read: neither gives a count.
    // A row dropped for an empty `Location` (counted as unusable, as is a
    // kept row with no `Status`) leaves the count unknown too.
    let locations = files.locations.as_ref().filter(|l| {
        !l.missing_columns.contains(&"Location")
            && !files.duplicates.contains(&"Locations")
            && l.unusable_rows == l.rows.iter().filter(|row| row.status.is_none()).count()
    });
    // A failed location, in either file, is in `failed` and never a hit;
    // any other row without a readable `Count` leaves the number of
    // locations with hits unknown.
    let failed = files.failed_locations_of(evidence_of);
    let is_failed = |row: &crate::report::estimate::LocationRow| {
        row.failed()
            || failed
                .iter()
                .any(|f| f.location == row.location && f.sub_type == row.sub_type)
    };
    let hits = locations
        .filter(|l| !l.missing_columns.contains(&"Count"))
        .filter(|l| {
            l.rows
                .iter()
                .all(|row| row.status.is_some() && (row.count.is_some() || is_failed(row)))
        })
        .map(|l| {
            l.rows
                .iter()
                .filter(|row| !is_failed(row) && row.count.unwrap_or(0) > 0)
                .count()
        });
    Local::Read(Box::new(LocalReport {
        search_name: summary("Search Name"),
        query: summary("Query"),
        job_id: summary("Job ID"),
        several_summaries: files.duplicates.contains(&"Summary"),
        summary_conflict: files
            .summary
            .as_ref()
            .is_some_and(|summary| MATCH_KEYS.iter().any(|key| summary.conflicts(key))),
        location_count: locations.map(|l| l.rows.len()),
        locations_with_hits: hits,
        unreadable_counts: files.locations.as_ref().map_or(0, |l| l.unreadable_counts),
        collection: files.collection(evidence_of),
        failed,
    }))
}

/// Whether the operation's download directory is missing: some part of
/// `<root>/cases/<case>/<op>` does not exist, and every part above it is
/// a directory that is not a link. A link, a file in place of a
/// directory, or a directory with no usable report is `Unusable`.
fn download_missing(options: &Options, case: &str, op: &OperationId) -> bool {
    let Ok(mut dir) = std::path::absolute(crate::config::normalise(&options.data_root)) else {
        return false;
    };
    let op = op.to_string();
    let mut parts = ["cases", case, op.as_str()].into_iter();
    loop {
        match std::fs::symlink_metadata(&dir) {
            Ok(metadata) if crate::config::is_link_like(&metadata) || !metadata.is_dir() => {
                return false
            }
            Ok(_) => {}
            Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
        }
        match parts.next() {
            Some(part) => dir.push(part),
            None => return false,
        }
    }
}

/// The keys of a search record that the record keeps, as Graph sent them.
const SEARCH_KEYS: &[&str] = &[
    "id",
    "displayName",
    "description",
    "contentQuery",
    "dataSourceScopes",
    "createdBy",
    "createdDateTime",
    "lastModifiedBy",
    "lastModifiedDateTime",
];

fn search_json(search: &SearchEntry, operations: Vec<Value>) -> Value {
    let mut object = Map::new();
    for key in SEARCH_KEYS {
        if let Some(value) = search.record.raw.get(*key) {
            object.insert((*key).to_owned(), value.clone());
        }
    }
    let query = search.record.content_query.as_deref().unwrap_or_default();
    let parsed = crate::kql::parser::parse(query).ok();
    object.insert(
        "excludesTeams".into(),
        json!(parsed.as_ref().map(crate::kql::parser::excludes_teams)),
    );
    // A description that is absent or not a string cannot show whether
    // it holds a list, as the action preflight reads it; `null` is no
    // description.
    let readable = matches!(
        search.record.raw.get("description"),
        Some(Value::String(_) | Value::Null)
    );
    let found = if readable {
        crate::sources::find(search.record.description.as_deref())
    } else {
        Found::None
    };
    let (state, intended) = match &found {
        Found::None if readable && every_mailbox(search) => ("tenantWide", Value::Null),
        Found::None => ("unlisted", Value::Null),
        Found::One(list) => ("listed", intended_json(list)),
        Found::Malformed => ("malformed", Value::Null),
    };
    let verified = match (state, &found) {
        ("tenantWide", _) => Some(None),
        (_, Found::One(list)) if sources_equal(search, list) => Some(Some(list)),
        _ => None,
    };
    object.insert(
        "teamsCoverage".into(),
        json!(teams_coverage(query, parsed.is_some(), verified)),
    );
    object.insert("intendedSourcesState".into(), json!(state));
    object.insert("intendedSources".into(), intended);
    let mut sources = Map::new();
    if let Some(reads) = &search.sources {
        for ((_, key, _), read) in SOURCES.iter().zip(reads) {
            let mut entry = json!({
                "count": read.complete().then_some(read.items.len()),
                "complete": read.complete(),
            });
            if *key == "additionalSources" && read.complete() {
                entry["items"] = read.items.iter().map(source_item_json).collect();
            }
            sources.insert((*key).to_owned(), entry);
        }
        if let (Found::One(list), additional) = (&found, &reads[2]) {
            if additional.complete() {
                let differences = crate::sources::differences(list, &additional.items);
                object.insert("sourceDifferences".into(), json!(differences));
            }
        }
    }
    object.insert("sources".into(), Value::Object(sources));
    object.insert("operations".into(), Value::Array(operations));
    if search.id.is_none() {
        object.insert("idValid".into(), json!(false));
    }
    Value::Object(object)
}

/// One of a search's additional sources, with the address or URL under
/// `namedSource`, which `--wrap-untrusted` wraps; the rest of Graph's
/// record is left out.
fn source_item_json(item: &Value) -> Value {
    let kind = item["@odata.type"].as_str().unwrap_or_default();
    let (kind, named) = match kind.strip_prefix('#').unwrap_or(kind) {
        "microsoft.graph.security.userSource" => ("user", item.get("email")),
        "microsoft.graph.security.siteSource" => ("site", item["site"].get("webUrl")),
        _ => ("other", None),
    };
    json!({
        "kind": kind,
        "namedSource": named.and_then(Value::as_str),
        "includedSources": item.get("includedSources").and_then(Value::as_str),
        "holdStatus": item.get("holdStatus").and_then(Value::as_str),
    })
}

/// Whether a search with an intended list is shown to search exactly
/// that list, as the action preflight requires: the scope
/// `allTenantMailboxes`, no custodian or non-custodial source, and
/// additional sources, read to their end, equal to the list.
fn sources_equal(search: &SearchEntry, list: &IntendedList) -> bool {
    search.record.data_source_scopes.as_deref() == Some("allTenantMailboxes")
        && search
            .sources
            .as_ref()
            .is_some_and(|[custodian, noncustodial, additional]| {
                [custodian, noncustodial]
                    .iter()
                    .all(|read| read.complete() && read.items.is_empty())
                    && additional.complete()
                    && crate::sources::differences(list, &additional.items).is_empty()
            })
}

/// What the search covers of Teams, as fixed text. `verified` is `None`
/// when its scope and sources are not shown to be a search over every
/// mailbox or exactly its intended list, and then, or when the query
/// cannot be parsed, the coverage is unknown; otherwise the words are
/// those of the action plans (`action::channel_warning`).
fn teams_coverage(query: &str, parsed: bool, verified: Option<Option<&IntendedList>>) -> String {
    const PREFIX: &str = "this query can match Teams messages: ";
    let Some(list) = verified else {
        return "unknown: the search's scope and sources are not shown to be every tenant \
                mailbox or exactly its intended list"
            .to_owned();
    };
    if !parsed {
        return "unknown: the query cannot be parsed".to_owned();
    }
    match super::action::channel_warning(query, list) {
        None => "none: the query leaves Teams messages out".to_owned(),
        Some(text) => text.strip_prefix(PREFIX).unwrap_or(&text).to_owned(),
    }
}

/// Whether the search is shown to cover every tenant mailbox and nothing
/// named, as the action preflight requires of one: the scope
/// `allTenantMailboxes`, and each source list read to its end and empty.
fn every_mailbox(search: &SearchEntry) -> bool {
    search.record.data_source_scopes.as_deref() == Some("allTenantMailboxes")
        && search.sources.as_ref().is_some_and(|reads| {
            reads
                .iter()
                .all(|read| read.complete() && read.items.is_empty())
        })
}

fn intended_json(list: &IntendedList) -> Value {
    list.sources()
        .iter()
        .map(|source| match source {
            Intended::Mailbox { id, mail } | Intended::Team { id, mail } => {
                json!({"kind": source.kind(), "id": id, "namedSource": mail})
            }
            Intended::OneDrive { id, url } => {
                json!({"kind": source.kind(), "id": id, "namedSource": url.as_str()})
            }
            Intended::Site { url } => json!({"kind": source.kind(), "namedSource": url.as_str()}),
        })
        .collect()
}

/// One of the case's hold lists: its length when read to its end, and
/// whether the pages read hold any entry.
struct HoldList {
    name: &'static str,
    count: Option<usize>,
    any: bool,
}

/// The hold lists, and `none`: false when any list read holds an entry,
/// null when a list was not read to its end, else true.
fn holds_json(holds: &[HoldList]) -> Value {
    let mut object = Map::new();
    for hold in holds {
        object.insert(hold.name.to_owned(), json!(hold.count));
    }
    let none = if holds.iter().any(|hold| hold.any) {
        json!(false)
    } else if holds.iter().any(|hold| hold.count.is_none()) {
        Value::Null
    } else {
        json!(true)
    };
    object.insert("none".into(), none);
    Value::Object(object)
}

/// The command that downloads the operation's report: an operation not
/// yet finished is waited for first.
fn check_command(case: CaseId, op: Option<&OperationId>, finished: bool) -> Value {
    match (op, finished) {
        (Some(op), true) => json!(format!("purview operation get {case} {op} --check")),
        (Some(op), false) => json!(format!("purview operation get {case} {op} --wait --check")),
        (None, _) => Value::Null,
    }
}

fn local_json(local: &Local, case: CaseId, op: Option<&OperationId>, finished: bool) -> Value {
    match local {
        Local::NotApplicable => json!({"state": "notApplicable"}),
        Local::NotDownloaded => json!({
            "state": "notDownloaded",
            "checkCommand": check_command(case, op, finished),
        }),
        Local::Unusable => json!({
            "state": "unusable",
            "checkCommand": check_command(case, op, finished),
        }),
        Local::Read(report) => json!({
            "state": "read",
            "summary": {
                "searchName": report.search_name,
                "query": report.query,
                "jobId": report.job_id,
            },
            "locationCount": report.location_count,
            "locationsWithHits": report.locations_with_hits,
            "unreadableCounts": report.unreadable_counts,
            "collection": report.collection.as_str(),
            "failedLocations": report.failed.iter().map(failed_json).collect::<Vec<_>>(),
        }),
    }
}

/// A failed location, its name and subtype under `location`, which
/// `--wrap-untrusted` wraps whole: both come from the report's files.
fn failed_json(failed: &FailedLocation) -> Value {
    json!({
        "location": {"name": failed.location, "subType": failed.sub_type},
        "failureMessage": failed.message,
        "sources": failed.sources,
    })
}

fn operation_json(entry: &Entry, local: &Local, case: CaseId) -> Value {
    let record = &entry.record;
    let op = record.id.as_deref().and_then(OperationId::parse);
    let mut object = Map::new();
    let raw = |key: &str| record.raw.get(key).cloned().unwrap_or(Value::Null);
    object.insert("id".into(), raw("id"));
    object.insert("action".into(), json!(record.action(entry.source).label()));
    object.insert("actionSource".into(), json!(entry.source.as_str()));
    object.insert("status".into(), raw("status"));
    object.insert("createdDateTime".into(), raw("createdDateTime"));
    object.insert("completedDateTime".into(), raw("completedDateTime"));
    object.insert("createdBy".into(), raw("createdBy"));
    let detail = (entry.source == Source::Single)
        .then(|| record.detail())
        .flatten();
    match detail {
        Some(OperationDetail::Estimate(estimate)) => {
            object.insert(
                "estimate".into(),
                json!({
                    "indexedItemCount": estimate.indexed_item_count,
                    "indexedItemsSize": estimate.indexed_items_size,
                    "unindexedItemCount": estimate.unindexed_item_count,
                    "unindexedItemsSize": estimate.unindexed_items_size,
                    "mailboxCount": estimate.mailbox_count,
                    "siteCount": estimate.site_count,
                }),
            );
        }
        Some(OperationDetail::SearchExport(export)) => {
            object.insert("displayName".into(), json!(export.display_name));
            object.insert("description".into(), json!(export.description));
        }
        None => {}
    }
    if let Some((code, status)) = &entry.not_read {
        object.insert(
            "resolveError".into(),
            json!({"code": code, "status": status}),
        );
    }
    object.insert(
        "local".into(),
        local_json(local, case, op.as_ref(), entry.record.status.is_terminal()),
    );
    Value::Object(object)
}

/// Prints the record in the format asked for. Exit 4 when a list was not
/// read to its end; the JSON envelope is then whole, with the reasons
/// under `outcome`, whatever `--results-only` says.
fn print(
    session: &mut Session<'_>,
    options: &Options,
    results: Value,
    gaps: &Gaps,
) -> Result<Produced> {
    let exit_code = if gaps.reasons.is_empty() { 0 } else { 4 };
    for (_, message) in &gaps.reasons {
        let _ = writeln!(session.env.stderr, "warning: {message}");
    }
    if session.output.format == OutputFormat::Json {
        let mut output = session.output.clone();
        if exit_code != 0 {
            output.results_only = false;
        }
        let mut document = output.untrusted_json_value(results, 1, &session.env.redactor)?;
        if !gaps.reasons.is_empty() {
            let reasons: Vec<Value> = gaps
                .reasons
                .iter()
                .map(|(code, message)| json!({"code": code, "message": message}))
                .collect();
            document["outcome"] = json!({"code": "Incomplete", "reasons": reasons});
        }
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    let shown = |text: &str| crate::redact::shown(text, &session.env.redactor);
    if options.markdown {
        let text = markdown(&results, &gaps.messages(), &shown);
        session.env.stdout.write_all(text.as_bytes())?;
    } else {
        human(
            &mut session.env.stdout,
            session.output,
            &results,
            &gaps.messages(),
            &shown,
        )?;
    }
    Ok(Produced {
        exit_code,
        document: None,
    })
}

fn text<'v>(value: &'v Value, key: &str) -> &'v str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn time_of(value: &Value, key: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    crate::model::wire::graph_time(value.get(key))
}

fn count_text(value: &Value) -> String {
    value
        .as_u64()
        .map(|count| count.to_string())
        .unwrap_or_else(|| "unknown".to_owned())
}

/// The case's fields, in both views.
fn case_fields(case: &Value) -> Vec<(&'static str, String)> {
    vec![
        ("Case ID", text(case, "id").to_owned()),
        ("Name", text(case, "displayName").to_owned()),
        ("Description", text(case, "description").to_owned()),
        ("Status", text(case, "status").to_owned()),
        ("Created", time_text(time_of(case, "createdDateTime"))),
        ("Created by", identity::shown(case.get("createdBy"))),
        ("Closed", time_text(time_of(case, "closedDateTime"))),
    ]
}

fn holds_text(holds: &Value) -> String {
    let counts = format!(
        "{} custodians, {} non-custodial data sources, {} legal holds",
        count_text(&holds["custodians"]),
        count_text(&holds["noncustodialDataSources"]),
        count_text(&holds["legalHolds"])
    );
    match holds["none"].as_bool() {
        Some(true) => format!("none ({counts})"),
        Some(false) => format!("present ({counts})"),
        None => format!("unknown, a list was not read to its end ({counts})"),
    }
}

fn intended_text(search: &Value) -> Vec<String> {
    match text(search, "intendedSourcesState") {
        "tenantWide" => vec!["none named: every tenant mailbox".to_owned()],
        "unlisted" => vec![
            "unknown: no readable intended list, and the search is not shown to cover every \
             tenant mailbox alone (its scope or sources differ, or were not read to their end)"
                .to_owned(),
        ],
        "malformed" => vec!["the description holds a source list that cannot be read".to_owned()],
        _ => search["intendedSources"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|source| format!("{} {}", text(source, "kind"), text(source, "namedSource")))
            .collect(),
    }
}

fn sources_text(search: &Value) -> String {
    let sources = &search["sources"];
    if sources.as_object().is_none_or(Map::is_empty) {
        return "not read".to_owned();
    }
    format!(
        "{} custodian, {} non-custodial, {} additional",
        count_text(&sources["custodianSources"]["count"]),
        count_text(&sources["noncustodialSources"]["count"]),
        count_text(&sources["additionalSources"]["count"])
    )
}

fn search_fields(search: &Value) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("Search ID", text(search, "id").to_owned()),
        ("Name", text(search, "displayName").to_owned()),
        ("Description", text(search, "description").to_owned()),
        ("Scope", text(search, "dataSourceScopes").to_owned()),
        ("Created", time_text(time_of(search, "createdDateTime"))),
        ("Created by", identity::shown(search.get("createdBy"))),
        ("Query", text(search, "contentQuery").to_owned()),
        ("Teams", text(search, "teamsCoverage").to_owned()),
    ];
    // One field for each source, so that each is shown on its own and a
    // URL cannot run into the next.
    let label = if text(search, "intendedSourcesState") == "listed" {
        "Named source"
    } else {
        "Named sources"
    };
    fields.extend(
        intended_text(search)
            .into_iter()
            .map(|entry| (label, entry)),
    );
    fields.push(("Sources read", sources_text(search)));
    for difference in search["sourceDifferences"].as_array().into_iter().flatten() {
        fields.push((
            "Difference",
            difference.as_str().unwrap_or_default().to_owned(),
        ));
    }
    fields
}

pub const MATCHED_COLUMNS: &[&str] = &[
    "ID",
    "ACTION",
    "STATUS",
    "CREATED",
    "ITEMS",
    "SIZE",
    "LOCATIONS",
    "WITH HITS",
    "COLLECTION",
];

pub const UNMATCHED_COLUMNS: &[&str] = &["ID", "ACTION", "STATUS", "CREATED", "ITEMS", "WHY"];

fn number_cell(value: &Value) -> String {
    value.as_u64().map(|n| n.to_string()).unwrap_or_default()
}

/// A count the report may not give: `unknown` when it does not.
fn known_cell(value: &Value) -> String {
    value
        .as_u64()
        .map_or_else(|| "unknown".to_owned(), |n| n.to_string())
}

fn collection_cell(local: &Value) -> String {
    match text(local, "collection") {
        "incomplete" => format!(
            "incomplete ({} failed)",
            local["failedLocations"].as_array().map_or(0, Vec::len)
        ),
        other => other.to_owned(),
    }
}

fn matched_row(operation: &Value) -> Vec<String> {
    let local = &operation["local"];
    let with_hits = known_cell(&local["locationsWithHits"]);
    vec![
        text(operation, "id").to_owned(),
        text(operation, "action").to_owned(),
        text(operation, "status").to_owned(),
        date_text(time_of(operation, "createdDateTime")),
        number_cell(&operation["estimate"]["indexedItemCount"]),
        number_cell(&operation["estimate"]["indexedItemsSize"]),
        known_cell(&local["locationCount"]),
        with_hits,
        collection_cell(local),
    ]
}

fn unmatched_row(operation: &Value) -> Vec<String> {
    let why = UNMATCHED_REASONS
        .iter()
        .find(|reason| reason.code() == text(operation, "unmatchedReason"))
        .map(|reason| reason.text())
        .unwrap_or_default();
    vec![
        text(operation, "id").to_owned(),
        text(operation, "action").to_owned(),
        text(operation, "status").to_owned(),
        date_text(time_of(operation, "createdDateTime")),
        number_cell(&operation["estimate"]["indexedItemCount"]),
        why.to_owned(),
    ]
}

const UNMATCHED_REASONS: &[Unmatched] = &[
    Unmatched::NotAReport,
    Unmatched::NoLocalFiles,
    Unmatched::LocalFilesUnusable,
    Unmatched::NoSearchName,
    Unmatched::JobIdUnreadable,
    Unmatched::OtherOperation,
    Unmatched::NoSearchWithName,
    Unmatched::QueryDiffers,
    Unmatched::SeveralSearches,
    Unmatched::NoJobId,
    Unmatched::SearchListIncomplete,
    Unmatched::SearchNotRuledOut,
    Unmatched::SeveralSummaries,
    Unmatched::SummaryConflict,
];

/// The failed locations of the operations, as `op: location (subtype):
/// message` lines.
fn failure_lines(operations: &[Value]) -> Vec<String> {
    let mut lines = Vec::new();
    for operation in operations {
        for failed in operation["local"]["failedLocations"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let location = &failed["location"];
            let mut line = format!("{}: {}", text(operation, "id"), text(location, "name"));
            let sub_type = text(location, "subType");
            if !sub_type.is_empty() {
                let _ = write!(line, " ({sub_type})");
            }
            let message = text(failed, "failureMessage");
            if !message.is_empty() {
                let _ = write!(line, ": {message}");
            }
            lines.push(line);
        }
    }
    lines
}

fn check_commands(operations: &[Value]) -> Vec<&str> {
    operations
        .iter()
        .filter_map(|operation| operation["local"]["checkCommand"].as_str())
        .collect()
}

fn array<'v>(value: &'v Value, key: &str) -> &'v [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Tenant text through `shown`, once, before it is sanitised.
fn shown_all(
    fields: Vec<(&'static str, String)>,
    shown: &dyn Fn(&str) -> String,
) -> Vec<(&'static str, String)> {
    fields
        .into_iter()
        .map(|(label, value)| (label, shown(&value)))
        .collect()
}

fn shown_cells(rows: Vec<Vec<String>>, shown: &dyn Fn(&str) -> String) -> Vec<Vec<String>> {
    rows.into_iter()
        .map(|row| row.iter().map(|cell| shown(cell)).collect())
        .collect()
}

fn human(
    out: &mut dyn Write,
    output: &OutputOptions,
    results: &Value,
    gaps: &[String],
    shown: &dyn Fn(&str) -> String,
) -> Result<()> {
    let mut fields = case_fields(&results["case"]);
    fields.push(("Holds", holds_text(&results["holds"])));
    write_fields(&mut *out, &shown_all(fields, shown))?;
    let searches = array(results, "searches");
    for (index, search) in searches.iter().enumerate() {
        writeln!(out, "\nSearch {} of {}", index + 1, searches.len())?;
        write_fields(&mut *out, &shown_all(search_fields(search), shown))?;
        let operations = array(search, "operations");
        if operations.is_empty() {
            writeln!(out, "No operation is matched to this search.")?;
            continue;
        }
        let rows: Vec<Vec<String>> = operations.iter().map(matched_row).collect();
        writeln!(out)?;
        write_rows(
            &mut *out,
            output,
            MATCHED_COLUMNS,
            &shown_cells(rows, shown),
        )?;
        for line in failure_lines(operations) {
            writeln!(out, "failed: {}", sanitize(&shown(&line)))?;
        }
    }
    let unmatched = array(results, "unmatchedOperations");
    writeln!(out, "\nNot matched to a search")?;
    if unmatched.is_empty() {
        writeln!(out, "None.")?;
    } else {
        let rows: Vec<Vec<String>> = unmatched.iter().map(unmatched_row).collect();
        write_rows(
            &mut *out,
            output,
            UNMATCHED_COLUMNS,
            &shown_cells(rows, shown),
        )?;
        let commands = check_commands(unmatched);
        if !commands.is_empty() {
            writeln!(out, "To download a report and match its operation, run:")?;
            for command in commands {
                writeln!(out, "  {command}")?;
            }
        }
    }
    writeln!(out, "\nWhat this record cannot show")?;
    for note in array(results, "notes") {
        writeln!(out, "- {}", note.as_str().unwrap_or_default())?;
    }
    if !gaps.is_empty() {
        writeln!(out, "\nIncomplete")?;
        for gap in gaps {
            writeln!(out, "- {gap}")?;
        }
    }
    Ok(())
}

/// Tenant text for Markdown prose or a table cell: through `shown` and
/// `sanitize`, with every character that Markdown or inline HTML reads
/// escaped.
fn md(text: &str, shown: &dyn Fn(&str) -> String) -> String {
    let mut escaped = String::new();
    for character in sanitize(&shown(text)).chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            // `:` and `@` are escaped, and the `.` after `www`, so that no
            // URL, `www.` name or address becomes a link.
            '\\' | '`' | '*' | '_' | '[' | ']' | '|' | '#' | '~' | ':' | '@' => {
                escaped.push('\\');
                escaped.push(character);
            }
            '.' if ends_with_www(&escaped) => escaped.push_str("\\."),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// Whether the text ends in `www`, in any case.
fn ends_with_www(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b"www")
}

/// Tenant text as a Markdown code span, fenced by more backticks than any
/// run it holds.
fn md_code(text: &str, shown: &dyn Fn(&str) -> String) -> String {
    let text = sanitize(&shown(text));
    if text.is_empty() {
        return String::new();
    }
    let mut longest = 0;
    let mut run = 0;
    for character in text.chars() {
        run = if character == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    format!("{fence} {text} {fence}")
}

fn md_table(headers: &[&str], rows: &[Vec<String>], shown: &dyn Fn(&str) -> String) -> String {
    let mut table = format!("| {} |\n", headers.join(" | "));
    let _ = writeln!(table, "|{}", "---|".repeat(headers.len()));
    for row in rows {
        let cells: Vec<String> = row.iter().map(|cell| md(cell, shown)).collect();
        let _ = writeln!(table, "| {} |", cells.join(" | "));
    }
    table
}

fn md_fields(fields: &[(&str, String)], code: &[&str], shown: &dyn Fn(&str) -> String) -> String {
    let mut text = String::new();
    for (label, value) in fields.iter().filter(|(_, value)| !value.is_empty()) {
        let value = if code.contains(label) {
            md_code(value, shown)
        } else {
            md(value, shown)
        };
        let _ = writeln!(text, "- **{label}:** {value}");
    }
    text
}

fn markdown(results: &Value, gaps: &[String], shown: &dyn Fn(&str) -> String) -> String {
    let case = &results["case"];
    let mut doc = format!(
        "# Case record: {}\n\n",
        md(text(case, "displayName"), shown)
    );
    let mut fields = case_fields(case);
    fields.push(("Holds", holds_text(&results["holds"])));
    doc.push_str(&md_fields(&fields, &["Case ID"], shown));
    let searches = array(results, "searches");
    for search in searches {
        let _ = write!(
            doc,
            "\n## Search: {}\n\n",
            md(text(search, "displayName"), shown)
        );
        doc.push_str(&md_fields(
            &search_fields(search),
            &["Search ID", "Query"],
            shown,
        ));
        let operations = array(search, "operations");
        if operations.is_empty() {
            doc.push_str("\nNo operation is matched to this search.\n");
            continue;
        }
        let rows: Vec<Vec<String>> = operations.iter().map(matched_row).collect();
        let _ = write!(doc, "\n{}", md_table(MATCHED_COLUMNS, &rows, shown));
        let failures = failure_lines(operations);
        if !failures.is_empty() {
            doc.push_str("\nFailed locations:\n\n");
            for line in failures {
                let _ = writeln!(doc, "- {}", md(&line, shown));
            }
        }
    }
    doc.push_str("\n## Operations not matched to a search\n\n");
    let unmatched = array(results, "unmatchedOperations");
    if unmatched.is_empty() {
        doc.push_str("None.\n");
    } else {
        let rows: Vec<Vec<String>> = unmatched.iter().map(unmatched_row).collect();
        doc.push_str(&md_table(UNMATCHED_COLUMNS, &rows, shown));
        let commands = check_commands(unmatched);
        if !commands.is_empty() {
            doc.push_str("\nTo download a report and match its operation, run:\n\n```\n");
            for command in commands {
                let _ = writeln!(doc, "{command}");
            }
            doc.push_str("```\n");
        }
    }
    doc.push_str("\n## What this record cannot show\n\n");
    for note in array(results, "notes") {
        let _ = writeln!(doc, "- {}", md(note.as_str().unwrap_or_default(), shown));
    }
    if !gaps.is_empty() {
        doc.push_str("\n## Incomplete\n\n");
        for gap in gaps {
            let _ = writeln!(doc, "- {}", md(gap, shown));
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op(n: u8) -> OperationId {
        OperationId::parse(&format!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa000{n}")).unwrap()
    }

    fn report(name: Option<&str>, query: Option<&str>, job: Option<&str>) -> LocalReport {
        LocalReport {
            search_name: name.map(str::to_owned),
            query: query.map(str::to_owned),
            job_id: job.map(str::to_owned),
            several_summaries: false,
            summary_conflict: false,
            location_count: None,
            locations_with_hits: None,
            unreadable_counts: 0,
            collection: crate::report::estimate::Collection::Unchecked,
            failed: Vec::new(),
        }
    }

    #[test]
    fn a_report_is_matched_by_job_id_name_and_query() {
        let searches = [
            (Some("Orders"), Some("subject:orders")),
            (Some("Refunds"), Some("subject:refunds")),
            (Some("Twin"), Some("q")),
            (Some("Twin"), Some("q")),
        ];
        let job = "AAAAAAAAAAAAAAAAAAAAAAAAAAAA0001";
        let check = |name, query, job| match_search(&op(1), &report(name, query, job), &searches);
        assert_eq!(
            check(Some(" Refunds"), Some("subject:refunds "), Some(job)),
            Ok(1)
        );
        assert_eq!(
            check(Some("Orders"), Some("subject:orders"), None),
            Err(Unmatched::NoJobId)
        );
        assert_eq!(
            check(Some("Orders"), Some("subject:orders"), Some(" ")),
            Err(Unmatched::NoJobId)
        );
        assert_eq!(
            check(
                Some("Orders"),
                Some("subject:orders"),
                Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002")
            ),
            Err(Unmatched::OtherOperation)
        );
        assert_eq!(
            check(Some("Orders"), Some("subject:orders"), Some("job")),
            Err(Unmatched::JobIdUnreadable)
        );
        assert_eq!(
            check(None, Some("q"), Some(job)),
            Err(Unmatched::NoSearchName)
        );
        assert_eq!(
            check(Some("Gone"), Some("q"), Some(job)),
            Err(Unmatched::NoSearchWithName)
        );
        assert_eq!(
            check(Some("Orders"), Some("other"), Some(job)),
            Err(Unmatched::QueryDiffers)
        );
        assert_eq!(
            check(Some("Orders"), None, Some(job)),
            Err(Unmatched::QueryDiffers)
        );
        assert_eq!(
            check(Some("Twin"), Some("q"), Some(job)),
            Err(Unmatched::SeveralSearches)
        );
        let unreadable_query = [
            (Some("Orders"), Some("subject:orders")),
            (Some("Orders"), None),
        ];
        assert_eq!(
            match_search(
                &op(1),
                &report(Some("Orders"), Some("subject:orders"), Some(job)),
                &unreadable_query
            ),
            Err(Unmatched::SearchNotRuledOut)
        );
        let unreadable_name = [(Some("Orders"), Some("subject:orders")), (None, Some("q"))];
        assert_eq!(
            match_search(
                &op(1),
                &report(Some("Orders"), Some("subject:orders"), Some(job)),
                &unreadable_name
            ),
            Err(Unmatched::SearchNotRuledOut)
        );
        let mut several = report(Some("Orders"), Some("subject:orders"), Some(job));
        several.several_summaries = true;
        assert_eq!(
            match_search(&op(1), &several, &searches),
            Err(Unmatched::SeveralSummaries)
        );
        let mut conflict = report(Some("Orders"), Some("subject:orders"), Some(job));
        conflict.summary_conflict = true;
        assert_eq!(
            match_search(&op(1), &conflict, &searches),
            Err(Unmatched::SummaryConflict)
        );
    }

    #[test]
    fn markdown_text_is_escaped_and_code_spans_outrun_backticks() {
        let shown = |text: &str| text.to_owned();
        assert_eq!(
            md("a|b <i>*x*</i>", &shown),
            "a\\|b &lt;i&gt;\\*x\\*&lt;/i&gt;"
        );
        assert_eq!(md("[link](x)", &shown), "\\[link\\](x)");
        // Joined at run time, so that the public-data lint does not read a
        // URL here.
        let url = ["https", "://x.example/p"].concat();
        assert_eq!(
            md(
                &format!("see {url}, WWW.y.example and a@contoso.example"),
                &shown
            ),
            "see https\\://x.example/p, WWW\\.y.example and a\\@contoso.example"
        );
        assert_eq!(md_code("a ``b`` c", &shown), "``` a ``b`` c ```");
        assert_eq!(md_code("", &shown), "");
    }

    #[test]
    fn every_reason_has_a_row_text() {
        for reason in UNMATCHED_REASONS {
            assert!(!reason.text().is_empty());
        }
        assert_eq!(UNMATCHED_REASONS.len(), 14);
    }
}

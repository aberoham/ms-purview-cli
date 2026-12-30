//! `operation list` and `operation get` (`docs/SPEC.md` section 3.5).

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::{
    case_id, date_text, shown, shown_fields, shown_rows, time_text, warn_incomplete,
    warn_unreadable, Produced, Session,
};
use crate::error::{PurviewError, Result};
use crate::graph::GraphClient;
use crate::model::valid::CaseKey;
use crate::model::wire::{
    identity, Action, OperationDetail, OperationRecord, OperationStatus, Source,
};
use crate::output::{sanitize, write_fields, write_rows, OutputFormat};
use crate::poll::{elapsed_text, PollEnd, Poller, Timing};
use crate::report::estimate::Collection;
use crate::routes::{CaseId, OperationId, Query, ReadRoute};

/// Operations read at once by `operation list --resolve`.
pub const RESOLVE_CONCURRENCY: usize = 4;

pub const LIST_COLUMNS: &[&str] = &[
    "ID",
    "ACTION",
    "STATUS",
    "CREATED",
    "COMPLETED",
    "CREATED BY",
    "ITEMS",
    "FILES",
];

/// `--action` of `operation list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActionFilter {
    #[default]
    Any,
    Estimate,
    Report,
    Export,
}

impl ActionFilter {
    /// Whether the filter needs each operation read on its own: the list
    /// shows a report and an export alike (Observed).
    pub fn needs_resolve(self) -> bool {
        matches!(self, Self::Report | Self::Export)
    }

    /// Whether an entry of the list could pass, before it is resolved.
    fn may_admit(self, action: &Action) -> bool {
        match self {
            Self::Any => true,
            Self::Estimate => *action == Action::Estimate,
            Self::Report | Self::Export => matches!(
                action,
                Action::ExportReport | Action::ExportResult | Action::ExportReportOrResult
            ),
        }
    }

    fn admits(self, action: &Action) -> bool {
        match self {
            Self::Any => true,
            Self::Estimate => *action == Action::Estimate,
            Self::Report => *action == Action::ExportReport,
            Self::Export => *action == Action::ExportResult,
        }
    }
}

/// The filters of `operation list`, already checked.
#[derive(Debug, Clone, Default)]
pub struct ListFilters {
    pub action: ActionFilter,
    /// A status as Graph spells it.
    pub status: Option<String>,
    pub resolve: bool,
}

/// A `--status` value: one of the documented statuses, ignoring case,
/// returned as Graph spells it.
pub fn status_filter(text: &str) -> Result<String> {
    OperationStatus::KNOWN
        .iter()
        .find(|known| known.eq_ignore_ascii_case(text.trim()))
        .map(|known| (*known).to_owned())
        .ok_or_else(|| {
            PurviewError::message(format!(
                "--status must be one of {}",
                OperationStatus::KNOWN.join(", ")
            ))
        })
}

/// One entry of the list, and where its record came from.
pub(crate) struct Entry {
    pub(crate) record: OperationRecord,
    pub(crate) source: Source,
    /// Why `--resolve` could not read it: the error's code and HTTP status.
    /// The entry keeps its list record.
    pub(crate) not_read: Option<(String, u16)>,
}

/// What a table's ACTION shows after the label of an entry `--resolve`
/// could not read.
const NOT_READ_MARK: &str = " (not read)";

/// `operation list <case>`.
pub async fn list(
    session: &mut Session<'_>,
    case: &CaseKey,
    filters: &ListFilters,
) -> Result<Produced> {
    let case = case_id(&session.graph, case, &mut session.env.stderr).await?;
    let listing = session
        .graph
        .list(
            &ReadRoute::Operations(case),
            &Query::new(),
            &mut session.env.stderr,
        )
        .await?;
    warn_incomplete(&mut session.env.stderr, "operation", &listing);
    let total = listing.items.len();
    let records: Vec<OperationRecord> = listing
        .items
        .into_iter()
        .filter_map(OperationRecord::from_value)
        .collect();
    warn_unreadable(&mut session.env.stderr, "operation", total - records.len());
    let status_admits = |record: &OperationRecord| {
        filters
            .status
            .as_deref()
            .is_none_or(|wanted| record.status.as_str() == wanted)
    };
    let mut entries: Vec<Entry> = records
        .into_iter()
        .filter(|record| status_admits(record))
        .filter(|record| filters.action.may_admit(&record.action(Source::List)))
        .map(|record| Entry {
            record,
            source: Source::List,
            not_read: None,
        })
        .collect();
    if filters.resolve {
        resolve(session, case, &mut entries).await?;
        entries.retain(|entry| status_admits(&entry.record));
    }
    // An entry that could not be read passed the filter on its list
    // record, which cannot say whether it is a report or an export; it is
    // kept, marked, rather than dropped.
    entries.retain(|entry| {
        entry.not_read.is_some() || filters.action.admits(&entry.record.action(entry.source))
    });
    let reasons: Vec<Value> = entries
        .iter()
        .filter_map(|entry| {
            let (code, status) = entry.not_read.as_ref()?;
            // Only an id that passes the check is repeated: any other
            // string is tenant text.
            let which = match entry.record.id.as_deref().and_then(OperationId::parse) {
                Some(id) => format!("operation {id}"),
                None => "an operation with no valid id".to_owned(),
            };
            let why = match status {
                0 => code.clone(),
                status => format!("{code}, HTTP {status}"),
            };
            Some(json!({
                "code": "OperationNotRead",
                "message": format!("{which} could not be read ({why})"),
            }))
        })
        .collect();
    if !reasons.is_empty() {
        let _ = writeln!(
            session.env.stderr,
            "warning: {} operations could not be read, so the list is incomplete: their \
             ACTION is the list's and is marked not read, and they are kept whatever \
             --action says",
            reasons.len()
        );
    }
    let exit_code = if reasons.is_empty() { 0 } else { 4 };
    warn_invalid_counts(
        &session.env.redactor.clone(),
        &mut session.env.stderr,
        entries.iter().map(|entry| &entry.record),
    );
    if session.output.format == OutputFormat::Json {
        let count = entries.len();
        let raw: Vec<Value> = entries
            .into_iter()
            .map(|entry| {
                let mut raw = entry.record.raw;
                if let Value::Object(object) = &mut raw {
                    object.insert("actionSource".into(), json!(entry.source.as_str()));
                    if let Some((code, status)) = entry.not_read {
                        object.insert(
                            "resolveError".into(),
                            json!({"code": code, "status": status}),
                        );
                    }
                }
                raw
            })
            .collect();
        let mut output = session.output.clone();
        if exit_code != 0 {
            // Exit 4 prints the whole envelope, so that the outcome has
            // somewhere to go.
            output.results_only = false;
        }
        let mut document =
            output.untrusted_json_value(Value::Array(raw), count, &session.env.redactor)?;
        if let Value::Object(object) = &mut document {
            if !reasons.is_empty() {
                object.insert(
                    "outcome".into(),
                    json!({"code": "Incomplete", "reasons": reasons}),
                );
            }
        }
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|entry| {
            let record = &entry.record;
            let detail = (entry.source == Source::Single)
                .then(|| record.detail())
                .flatten();
            vec![
                record.id.clone().unwrap_or_else(|| "?".to_owned()),
                match entry.not_read {
                    Some(_) => format!("{}{NOT_READ_MARK}", record.action(entry.source).label()),
                    None => record.action(entry.source).label().to_owned(),
                },
                record.status.as_str().to_owned(),
                date_text(record.created_date_time),
                date_text(record.completed_date_time),
                identity::shown(record.created_by.as_ref()),
                match &detail {
                    Some(OperationDetail::Estimate(estimate)) => estimate
                        .indexed_item_count
                        .map(|count| count.to_string())
                        .unwrap_or_default(),
                    _ => String::new(),
                },
                detail
                    .as_ref()
                    .map(|detail| detail.files().len().to_string())
                    .unwrap_or_default(),
            ]
        })
        .collect();
    let rows = shown_rows(session, rows);
    write_rows(&mut session.env.stdout, session.output, LIST_COLUMNS, &rows)?;
    // With --resolve, an exportResult? row is one that could not be read,
    // which the warning above explains.
    if !filters.resolve
        && entries
            .iter()
            .any(|entry| entry.record.action(entry.source) == Action::ExportReportOrResult)
    {
        let _ = writeln!(
            session.env.stderr,
            "note: the operation list shows both item reports and exports as exportResult, so \
             their ACTION reads exportResult?; --resolve reads each operation to tell them apart"
        );
    }
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// Replaces each list entry with a single GET of the operation, at most
/// `RESOLVE_CONCURRENCY` at a time. An entry whose read fails, or that has
/// no valid id, keeps its list record and is marked `not_read`, and the
/// other reads go on. A token that cannot be had fails the command: reads
/// not yet sent are skipped, since each would fail the same way.
pub(crate) async fn resolve(
    session: &mut Session<'_>,
    case: CaseId,
    entries: &mut [Entry],
) -> Result<()> {
    let semaphore = Arc::new(tokio::sync::Semaphore::new(RESOLVE_CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    let mut unresolvable = 0;
    let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for (index, entry) in entries.iter_mut().enumerate() {
        let Some(id) = entry.record.id.as_deref().and_then(OperationId::parse) else {
            unresolvable += 1;
            entry.not_read = Some(("InvalidOperationId".to_owned(), 0));
            continue;
        };
        let graph: Arc<GraphClient> = session.graph.clone();
        let semaphore = semaphore.clone();
        let failed = failed.clone();
        tasks.spawn(async move {
            let _permit = semaphore.acquire_owned().await;
            let mut log = Vec::new();
            if failed.load(std::sync::atomic::Ordering::SeqCst) {
                return (index, None, log);
            }
            let read = graph
                .get(&ReadRoute::Operation(case, id), &Query::new(), &mut log)
                .await;
            if read.as_ref().is_err_and(PurviewError::is_token_unavailable) {
                failed.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            (index, Some(read), log)
        });
    }
    let mut results = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        results.push(
            // Fixed text: a join error can repeat a panic's message.
            joined.map_err(|_| PurviewError::message("a read stopped unexpectedly"))?,
        );
    }
    results.sort_by_key(|(index, _, _)| *index);
    let mut failure: Option<PurviewError> = None;
    for (index, read, log) in results {
        session.env.stderr.write_all(&log)?;
        let Some(read) = read else {
            // Skipped after a token failure, which fails the command.
            entries[index].not_read = Some(("NotSent".to_owned(), 0));
            continue;
        };
        let requested = entries[index]
            .record
            .id
            .as_deref()
            .and_then(OperationId::parse);
        match read {
            Ok(body) => {
                // The record must be an object and the operation asked for,
                // or the row would lose the id the list gave.
                match OperationRecord::from_value(body)
                    .filter(|record| record.id.as_deref().and_then(OperationId::parse) == requested)
                {
                    Some(record) => {
                        entries[index] = Entry {
                            record,
                            source: Source::Single,
                            not_read: None,
                        };
                    }
                    None => {
                        entries[index].not_read = Some(("UnusableRecord".to_owned(), 0));
                    }
                }
            }
            Err(error) if error.is_token_unavailable() => {
                failure.get_or_insert(error);
            }
            Err(error) => {
                let (code, status) = error.metadata();
                entries[index].not_read = Some((code.to_owned(), status));
            }
        }
    }
    if let Some(error) = failure {
        return Err(error.context("resolving the operations"));
    }
    if unresolvable > 0 {
        let _ = writeln!(
            session.env.stderr,
            "warning: {unresolvable} operations have no valid id and were not resolved"
        );
    }
    Ok(())
}

pub(crate) fn warn_invalid_counts<'a>(
    redactor: &crate::redact::Redactor,
    log: &mut dyn Write,
    records: impl Iterator<Item = &'a OperationRecord>,
) {
    for record in records {
        if !record.invalid_counts.is_empty() {
            let _ = writeln!(
                log,
                "warning: operation {} has fields that are not counts ({}); they are shown as \
                 unknown",
                sanitize(&crate::redact::shown(
                    record.id.as_deref().unwrap_or("?"),
                    redactor
                )),
                record.invalid_counts.join(", ")
            );
        }
    }
}

/// What `operation get --check` downloads and reads with.
pub struct Check<'a> {
    pub download: &'a super::download::Context,
    pub limits: crate::report::ReportLimits,
}

/// How `operation get` waits, if it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wait {
    pub timing: Timing,
}

/// `operation get <case> <op>`, and with `--wait`, until it finishes. A
/// finished operation whose status is not `succeeded` exits 4; the
/// deadline exits 5, and Ctrl-C 130 (`docs/SPEC.md` section 3.3).
pub async fn get(
    session: &mut Session<'_>,
    case: &CaseKey,
    operation: &OperationId,
    wait: Option<Wait>,
    check: Option<Check<'_>>,
) -> Result<Produced> {
    let command_started = session.env.clock.elapsed();
    // With --check, resuming must check again, never download everything.
    let resume_kind = if check.is_some() {
        Resume::Check { wait: true }
    } else {
        Resume::WaitThenDownload
    };
    let case = case_id(&session.graph, case, &mut session.env.stderr).await?;
    let route = ReadRoute::Operation(case, operation.clone());
    let record = match wait {
        None => {
            let body = session
                .graph
                .get(&route, &Query::new(), &mut session.env.stderr)
                .await?;
            crate::poll::checked(body, &route)?
        }
        Some(wait) => {
            let started = session.env.clock.elapsed();
            let show_progress = session.env.stderr_is_terminal && !session.verbose;
            let interrupt = session.env.interrupt.clone();
            let clock = session.env.clock.clone();
            let poller = Poller {
                graph: &session.graph,
                clock: clock.as_ref(),
                interrupt: interrupt.as_ref(),
                timing: wait.timing,
                not_found_grace: None,
            };
            let shown_id = short_id(operation);
            let redactor = session.env.redactor.clone();
            let mut progress =
                |record: &OperationRecord, waited: Duration, log: &mut (dyn Write + Send)| {
                    if show_progress {
                        let _ = writeln!(
                            log,
                            "{} {shown_id}: {} · {}",
                            sanitize(&crate::redact::shown(
                                record.action(Source::Single).label(),
                                &redactor
                            )),
                            sanitize(&crate::redact::shown(record.status.as_str(), &redactor)),
                            elapsed_text(waited)
                        );
                    }
                };
            let end = poller
                .wait(&route, &mut session.env.stderr, &mut progress)
                .await?;
            let waited = clock.elapsed().saturating_sub(started);
            match end {
                PollEnd::Finished(record) => record,
                PollEnd::TimedOut { last } => {
                    return stopped(session, case, operation, last, waited, false, resume_kind);
                }
                PollEnd::Interrupted { last } => {
                    return stopped(session, case, operation, last, waited, true, resume_kind);
                }
            }
        }
    };
    warn_invalid_counts(
        &session.env.redactor.clone(),
        &mut session.env.stderr,
        std::iter::once(&record),
    );
    let checked = match check {
        Some(check) => match check_collection(session, case, operation, &record, check).await? {
            Some(checked) => Some(checked),
            None => {
                let waited = session.env.clock.elapsed().saturating_sub(command_started);
                return stopped(
                    session,
                    case,
                    operation,
                    Some(record),
                    waited,
                    true,
                    Resume::Check { wait: false },
                );
            }
        },
        None => None,
    };
    show(session, &record, checked)
}

/// What `--check` read from an operation's evidence file.
struct Checked {
    collection: Collection,
    /// `settings` as `estimate` shows it (`summary::estimate_settings`):
    /// present when the operation is an estimate whose zip was read as
    /// evidence and has a Settings file.
    settings: Option<Value>,
}

impl Checked {
    /// Nothing was read.
    const UNCHECKED: Self = Self {
        collection: Collection::Unchecked,
        settings: None,
    };
}

/// `--check`: the evidence file of a finished estimate, item report or
/// export downloaded into the data directory (a verified copy there is
/// reused), and the collection check for its action. An operation that is
/// not finished, or of another action, stays unchecked. `None` when
/// Ctrl-C stopped the download.
async fn check_collection(
    session: &mut Session<'_>,
    case: CaseId,
    operation: &OperationId,
    record: &OperationRecord,
    check: Check<'_>,
) -> Result<Option<Checked>> {
    let collects = matches!(
        record.action(Source::Single),
        Action::Estimate | Action::ExportReport | Action::ExportResult
    ) || super::review_set_write::is_add(record)
        || super::review_set_export::is_set_export(record);
    if !collects {
        return Ok(Some(Checked::UNCHECKED));
    }
    if !record.status.is_terminal() {
        let _ = writeln!(
            session.env.stderr,
            "notice: the operation is not finished, so --check has nothing to read yet"
        );
        return Ok(Some(Checked::UNCHECKED));
    }
    // The same rule as the actions: no items part is ever fetched.
    let Some((evidence_of, names)) = super::action::evidence_files(record) else {
        let _ = writeln!(
            session.env.stderr,
            "warning: collection unchecked: the operation's detail is not that of its action, so \
             no file was fetched"
        );
        return Ok(Some(Checked::UNCHECKED));
    };
    // The whole listing is checked once, as `download` would, so that a
    // file that cannot be downloaded is reported even when an earlier one
    // settles the check; nothing is fetched for this.
    let keep = super::action::evidence_keep(&record.action(Source::Single));
    let listed = record
        .detail()
        .map(|detail| detail.files().to_vec())
        .unwrap_or_default();
    for reason in super::download::listing_reasons(
        check.download.client.rule(),
        &session.env.redactor,
        &listed,
        keep,
    ) {
        let _ = writeln!(
            session.env.stderr,
            "warning: {}",
            sanitize(reason["message"].as_str().unwrap_or_default())
        );
    }
    let export = record.action(Source::Single) == Action::ExportResult;
    // One Ctrl-C listener for every fetch below.
    let interrupt = session.env.interrupt.clone();
    let mut interrupted: crate::download::Interrupted<'_> = interrupt.wait();
    // Polled once at once, so that it listens from here on.
    if crate::download::fired(&mut interrupted).await {
        return Ok(None);
    }
    if names.is_empty() {
        let _ = writeln!(
            session.env.stderr,
            "warning: collection unchecked: {}",
            super::action::NO_EVIDENCE_FILE
        );
        if export {
            let notice = super::action::export_count_notice(record, &[], check.limits, operation);
            let _ = writeln!(session.env.stderr, "{notice}");
        }
        return Ok(Some(Checked::UNCHECKED));
    }
    // An add's files are downloaded and listed, never read (`docs/SPEC.md`
    // section 3.5, "Evidence"); its relationships are shown, never checked.
    let Some(evidence_of) = evidence_of else {
        let request = super::download::Request {
            case: CaseKey::Id(case),
            operation: operation.clone(),
            out: None,
            file: None,
            overwrite: false,
            keep,
            just_submitted: false,
        };
        let fetched = super::download::fetch(
            session,
            case,
            record,
            &request,
            check.download,
            &mut interrupted,
        )
        .await?;
        if fetched.interrupted {
            return Ok(None);
        }
        // The file's name is made from the tenant's, so the notice names it
        // by the position `fetch` gave it, the one its warnings use, and
        // gives the directory, which holds ids only. A file left unverified
        // is listed in its place, so the two cannot be confused.
        let mut lines: Vec<(usize, String)> = fetched
            .done
            .iter()
            .map(|done| {
                let dir = done
                    .path
                    .parent()
                    .map(|dir| dir.display().to_string())
                    .unwrap_or_default();
                let line = format!(
                    "notice: downloaded file {} of {} ({} bytes) into {}",
                    done.position,
                    done.of,
                    done.bytes,
                    sanitize(&dir)
                );
                (done.position, line)
            })
            .collect();
        lines.extend(fetched.unverified.iter().map(|(position, of)| {
            let line = format!(
                "notice: file {position} of {of} is unverified: it was not checked against the \
                 server, has no manifest entry and is not taken as downloaded"
            );
            (*position, line)
        }));
        lines.sort_by_key(|(position, _)| *position);
        for (_, line) in lines {
            let _ = writeln!(session.env.stderr, "{line}");
        }
        let _ = writeln!(
            session.env.stderr,
            "warning: collection unchecked: {}",
            if super::review_set_export::is_set_export(record) {
                super::action::SET_EXPORT_FILES_UNREAD
            } else {
                super::action::ADD_FILES_UNREAD
            }
        );
        return Ok(Some(Checked::UNCHECKED));
    };
    // Each candidate in Graph's order, fetched on its own, until one holds
    // the evidence: a later file that fails cannot hide an earlier result.
    let mut fetched_reports: Vec<super::download::Done> = Vec::new();
    for name in names {
        let request = super::download::Request {
            case: CaseKey::Id(case),
            operation: operation.clone(),
            out: None,
            file: Some(name),
            overwrite: false,
            keep,
            just_submitted: false,
        };
        // Its reasons were reported with the listing above.
        let fetched = super::download::fetch(
            session,
            case,
            record,
            &request,
            check.download,
            &mut interrupted,
        )
        .await?;
        if fetched.interrupted {
            return Ok(None);
        }
        // Only this fetch's files are read; earlier ones were.
        let start = fetched_reports.len();
        fetched_reports.extend(fetched.done);
        for done in &fetched_reports[start..] {
            match crate::report::ReportFiles::read_for(&done.path, check.limits, evidence_of) {
                // Read by path, so a file replaced since it was verified is
                // not evidence.
                Ok(files) if files.has_evidence_for(evidence_of) && !done.unchanged() => {
                    let _ = writeln!(
                        session.env.stderr,
                        "warning: {}",
                        super::action::CHANGED_AFTER_VERIFIED
                    );
                }
                Ok(files) if files.has_evidence_for(evidence_of) => {
                    super::parse::warn_missing_columns(&mut session.env.stderr, &files);
                    let _ = writeln!(
                        session.env.stderr,
                        "notice: checked {}",
                        sanitize(&done.path.display().to_string())
                    );
                    let collection = files.collection(evidence_of);
                    if export {
                        let notice = super::action::export_count_notice(
                            record,
                            &fetched_reports,
                            check.limits,
                            operation,
                        );
                        let _ = writeln!(session.env.stderr, "{notice}");
                    }
                    // A report is read for its Locations alone
                    // (`ReportFiles::read_for`), so only an estimate has
                    // the file.
                    let settings = files
                        .settings
                        .as_deref()
                        .map(crate::report::summary::estimate_settings);
                    return Ok(Some(Checked {
                        collection,
                        settings,
                    }));
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = writeln!(
                        session.env.stderr,
                        "warning: a downloaded file could not be read as a report zip ({})",
                        error.metadata().0
                    );
                }
            }
        }
    }
    let _ = writeln!(
        session.env.stderr,
        "warning: collection unchecked: no downloaded evidence file is a report zip"
    );
    // The size, and the warning about `download`, are still owed.
    if export {
        let notice =
            super::action::export_count_notice(record, &fetched_reports, check.limits, operation);
        let _ = writeln!(session.env.stderr, "{notice}");
    }
    Ok(Some(Checked::UNCHECKED))
}

/// `3f2a…` for progress lines.
fn short_id(operation: &OperationId) -> String {
    let text = operation.to_string();
    format!("{}…", &text[..8.min(text.len())])
}

/// Where a reader finds Graph's `resultInfo` message, which an exit-4
/// reason never repeats.
pub(crate) enum MessageAt<'a> {
    /// In the record that the same document prints (`operation get`).
    Record,
    /// Only by reading the operation, because the document does not
    /// print its record (`download`, `estimate`, `report`, `export
    /// create`).
    OperationGet {
        case: CaseId,
        operation: &'a OperationId,
    },
}

/// The exit-4 reason for a finished operation that did not succeed, or
/// `None` when it succeeded. The reason is fixed text with the status and
/// `resultInfo`'s numeric code and subcode, and says where Graph's
/// message is: it is added to the document after `--wrap-untrusted` has
/// run, so it never holds that message, which can quote tenant text
/// (Observed in a 409 that repeated a hold's name), nor an unknown
/// status, which is Graph's own text.
pub(crate) fn incomplete_reason(record: &OperationRecord, at: MessageAt<'_>) -> Option<Value> {
    let code = match &record.status {
        OperationStatus::Succeeded => return None,
        OperationStatus::PartiallySucceeded => "OperationPartiallySucceeded",
        OperationStatus::Failed => "OperationFailed",
        OperationStatus::SubmissionFailed => "OperationSubmissionFailed",
        OperationStatus::NotStarted | OperationStatus::Running => return None,
        OperationStatus::Missing | OperationStatus::Other(_) => "UnknownStatus",
    };
    let mut message = match &record.status {
        OperationStatus::Missing | OperationStatus::Other(_) => {
            "the operation finished with a status this tool does not know".to_owned()
        }
        status => format!("the operation finished with status {}", status.as_str()),
    };
    if let Some(info) = &record.result_info {
        if let Some(code) = info.code {
            message.push_str(&format!("; code {code}"));
        }
        if let Some(subcode) = info.subcode {
            message.push_str(&format!("; subcode {subcode}"));
        }
        if info.message.as_deref().is_some_and(|text| !text.is_empty()) {
            match at {
                MessageAt::Record => {
                    message.push_str("; Graph's message is in the record's resultInfo")
                }
                MessageAt::OperationGet { case, operation } => message.push_str(&format!(
                    "; see purview operation get {case} {operation} for Graph's message"
                )),
            }
        }
    }
    Some(json!({"code": code, "message": message}))
}

/// Prints the operation. JSON keeps Graph's record, `downloadUrl`
/// included, and adds `collection: unchecked` for an estimate, report or
/// export, whose collection check arrives with `--check`, and `settings`
/// on an estimate when `--check` read its Settings file. Graph documents
/// neither key on an operation (Docs).
fn show(
    session: &mut Session<'_>,
    record: &OperationRecord,
    checked: Option<Checked>,
) -> Result<Produced> {
    let checked = checked.unwrap_or(Checked::UNCHECKED);
    let collection_text = checked.collection.as_str();
    let action = record.action(Source::Single);
    let add = super::review_set_write::is_add(record)
        && matches!(record.detail(), Some(OperationDetail::AddToReviewSet(_)));
    let set_export = super::review_set_export::is_set_export(record)
        && matches!(record.detail(), Some(OperationDetail::ReviewSetExport(_)));
    let collects = matches!(
        action,
        Action::Estimate | Action::ExportReport | Action::ExportResult
    ) || add
        || set_export;
    // A review set's export: its review set's id when Graph gives one, else
    // `null` with `relationships: unread`, as for an add.
    let exported = set_export.then(|| super::review_set_export::shown_review_set(&record.raw));
    // An add's review set and search, when Graph gives them (`docs/SPEC.md`
    // section 3.5): each id, else `null` with `relationships: unread`.
    let related = add.then(|| super::review_set_write::shown_relationships(&record.raw));
    // The reason is fixed text, but redaction is kept as a second guard.
    let reason = incomplete_reason(record, MessageAt::Record).map(|mut reason| {
        let message = shown(session, reason["message"].as_str().unwrap_or_default());
        reason["message"] = json!(message);
        reason
    });
    let exit_code = if reason.is_some() { 4 } else { 0 };
    // An export of partially indexed items: whether its options can be read
    // from the record (`docs/SPEC.md` section 3.5).
    let options_echo = matches!(action, Action::ExportResult)
        .then(|| super::action::recorded_echo(&record.raw))
        .flatten();
    if session.output.format == OutputFormat::Json {
        let mut raw = record.raw.clone();
        if let (true, Value::Object(object)) = (collects, &mut raw) {
            object.insert("collection".into(), json!(collection_text));
        }
        if let (Some(echo), Value::Object(object)) = (options_echo, &mut raw) {
            object.insert("optionsEcho".into(), json!(echo));
        }
        if let (Some((set, search, read)), Value::Object(object)) = (&related, &mut raw) {
            object.insert("reviewSetId".into(), set.clone());
            object.insert("searchId".into(), search.clone());
            object.insert("relationships".into(), json!(read));
        }
        if let (Some((set, read)), Value::Object(object)) = (&exported, &mut raw) {
            object.insert("reviewSetId".into(), set.clone());
            object.insert("relationships".into(), json!(read));
        }
        // On an estimate `settings` is the tool's key: one of Graph's own
        // with this name is replaced or removed there, so that it is only
        // ever what the file said. Any other operation's record stays as
        // it came.
        if let (Action::Estimate, Value::Object(object)) = (&action, &mut raw) {
            match checked.settings {
                Some(settings) => object.insert("settings".into(), settings),
                None => object.remove("settings"),
            };
        }
        let document = match &reason {
            None => session
                .output
                .untrusted_json_value(raw, 1, &session.env.redactor)?,
            // Exit 4 prints the whole envelope, whatever --results-only
            // says, so that the outcome has somewhere to go.
            Some(reason) => {
                let mut output = session.output.clone();
                output.results_only = false;
                let mut document = output.untrusted_json_value(raw, 1, &session.env.redactor)?;
                if let Value::Object(object) = &mut document {
                    object.insert(
                        "outcome".into(),
                        json!({"code": "Incomplete", "reasons": [reason]}),
                    );
                }
                document
            }
        };
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    let mut fields = vec![
        ("ID", record.id.clone().unwrap_or_default()),
        ("Action", action.label().to_owned()),
        ("Status", record.status.as_str().to_owned()),
        (
            "Progress",
            record
                .percent_progress
                .map(|percent| format!("{percent}%"))
                .unwrap_or_default(),
        ),
        (
            "Created",
            super::precise_time_text(record.created_date_time),
        ),
        ("Created by", identity::shown(record.created_by.as_ref())),
        ("Completed", time_text(record.completed_date_time)),
        (
            "Result",
            record
                .result_info
                .as_ref()
                .map(|info| info.summary())
                .unwrap_or_default(),
        ),
    ];
    let count = |value: Option<u64>| value.map(|value| value.to_string()).unwrap_or_default();
    let detail = record.detail();
    match &detail {
        Some(OperationDetail::Estimate(estimate)) => fields.extend([
            ("Indexed items", count(estimate.indexed_item_count)),
            ("Indexed size", count(estimate.indexed_items_size)),
            ("Unindexed items", count(estimate.unindexed_item_count)),
            ("Unindexed size", count(estimate.unindexed_items_size)),
            ("Mailbox count", count(estimate.mailbox_count)),
            ("Sites with hits", count(estimate.site_count)),
        ]),
        Some(OperationDetail::SearchExport(export)) => fields.extend([
            ("Name", export.display_name.clone().unwrap_or_default()),
            (
                "Description",
                export.description.clone().unwrap_or_default(),
            ),
            ("Format", export.export_format.clone().unwrap_or_default()),
            (
                "Criteria",
                export.export_criteria.clone().unwrap_or_default(),
            ),
            (
                "Location",
                export.export_location.clone().unwrap_or_default(),
            ),
            (
                "Options",
                // `ExportDetail` keeps only a string; another value is shown
                // as such, as an add's options are.
                match record.raw.get("additionalOptions") {
                    Some(Value::String(text)) => text.clone(),
                    None | Some(Value::Null) => String::new(),
                    Some(_) => "(unreadable)".to_owned(),
                },
            ),
        ]),
        Some(OperationDetail::AddToReviewSet(detail)) => {
            let option = |value: &Option<Value>| match value {
                Some(Value::String(text)) => text.clone(),
                Some(_) => "(unreadable)".to_owned(),
                None => String::new(),
            };
            // What the manual check of an unverified add compares with the
            // signed-in account (`docs/SPEC.md` section 3.5).
            fields.push((
                "Created by (user id)",
                record
                    .created_by
                    .as_ref()
                    .and_then(crate::model::wire::identity::user_id)
                    .map_or_else(|| "(not given)".to_owned(), str::to_owned),
            ));
            fields.push(("Items to include", option(&detail.items_to_include)));
            fields.push(("Data options", option(&detail.additional_data_options)));
            if let Some((set, search, read)) = &related {
                let id = |value: &Value| value.as_str().unwrap_or("(not given)").to_owned();
                fields.push(("Review set", id(set)));
                fields.push(("Search", id(search)));
                fields.push(("Relationships", (*read).to_owned()));
            }
        }
        Some(OperationDetail::ReviewSetExport(export)) => {
            // What the manual check of an unverified export compares with
            // the signed-in account and the name sent.
            fields.push((
                "Created by (user id)",
                record
                    .created_by
                    .as_ref()
                    .and_then(crate::model::wire::identity::user_id)
                    .map_or_else(|| "(not given)".to_owned(), str::to_owned),
            ));
            // Only for an export by its action too, as the JSON keys are.
            if let Some((set, read)) = &exported {
                fields.push((
                    "Review set",
                    set.as_str().unwrap_or("(not given)").to_owned(),
                ));
                fields.push(("Relationships", (*read).to_owned()));
            }
            fields.extend([
                ("Name", export.output_name.clone().unwrap_or_default()),
                (
                    "Description",
                    export.description.clone().unwrap_or_default(),
                ),
                (
                    "Structure",
                    export.export_structure.clone().unwrap_or_default(),
                ),
                ("Options", export.export_options.clone().unwrap_or_default()),
            ]);
        }
        None => {}
    }
    if let Some(echo) = options_echo {
        fields.push(("Options echo", echo.to_owned()));
    }
    if let Some(detail) = &detail {
        for file in detail.files() {
            fields.push((
                "File",
                format!(
                    "{} ({})",
                    file.file_name.as_deref().unwrap_or("?"),
                    file.size
                        .map(|size| format!("{size} bytes"))
                        .unwrap_or_else(|| "size unknown".to_owned())
                ),
            ));
        }
    }
    if collects {
        fields.push(("Collection", collection_text.to_owned()));
    }
    let fields = shown_fields(session, fields);
    write_fields(&mut session.env.stdout, &fields)?;
    if let Some(reason) = reason {
        let _ = writeln!(
            session.env.stderr,
            "warning: operation {}: {}",
            sanitize(record.id.as_deref().unwrap_or("?")),
            sanitize(&shown(
                session,
                reason["message"].as_str().unwrap_or_default()
            ))
        );
    }
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// What a stopped command resumes with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resume {
    /// The wait, then the download of every file.
    WaitThenDownload,
    /// `operation get --check`, with `--wait` while the operation runs,
    /// which fetches only the evidence file: an export's other files are
    /// item content.
    Check { wait: bool },
}

/// Exit 5 at the deadline, 130 on Ctrl-C: the last status read and the
/// command that resumes the wait (`docs/SPEC.md` section 3.3).
pub(crate) fn stopped(
    session: &mut Session<'_>,
    case: CaseId,
    operation: &OperationId,
    last: Option<OperationRecord>,
    waited: Duration,
    interrupted: bool,
    kind: Resume,
) -> Result<Produced> {
    // An unknown status is Graph's text, so it is shown as tenant text.
    let status = last
        .as_ref()
        .map(|record| shown(session, record.status.as_str()));
    // Only a status read as still running is described as running.
    let still_running = last
        .as_ref()
        .is_some_and(|record| !record.status.is_terminal());
    let carries_on = if still_running {
        "; the service carries on running the operation"
    } else {
        ""
    };
    // The account is named, attached with `=` so that a name beginning
    // with `-` stays its value, and the command resumes as the same
    // identity whatever the default is then.
    let account = shell_word(&session.account.email);
    // Every command of this release that carries on from here: the wait,
    // then the download of the finished operation's files.
    let resume: Vec<String> = match kind {
        Resume::WaitThenDownload => vec![
            format!("purview --account={account} operation get {case} {operation} --wait"),
            format!("purview --account={account} download {case} {operation}"),
        ],
        Resume::Check { wait } => vec![format!(
            "purview --account={account} operation get {case} {operation}{} --check",
            if wait { " --wait" } else { "" }
        )],
    };
    let (exit_code, code, message) = if interrupted {
        (
            130,
            "Interrupted",
            format!("interrupted after {}{carries_on}", elapsed_text(waited)),
        )
    } else {
        (
            5,
            "WaitTimeout",
            format!("stopped waiting after {}{carries_on}", elapsed_text(waited)),
        )
    };
    if session.output.format == OutputFormat::Json {
        return Ok(Produced {
            exit_code,
            document: Some(json!({
                "caseId": case.to_string(),
                "operationId": operation.to_string(),
                "status": status,
                "elapsedSeconds": waited.as_secs(),
                "resume": resume,
                "error": {"code": code, "status": 0, "message": message},
            })),
        });
    }
    // The human line never repeats an unknown status, which is Graph's
    // text; the JSON document keeps it.
    let status = match last.as_ref().map(|record| &record.status) {
        None => "not read yet".to_owned(),
        Some(OperationStatus::Other(_) | OperationStatus::Missing) => {
            "in a status this tool does not know".to_owned()
        }
        Some(_) => status.as_deref().map(sanitize).unwrap_or_default(),
    };
    match resume.as_slice() {
        [wait, download] => {
            let _ = writeln!(
                session.env.stderr,
                "{message}. Operation {operation} was {status}. Resume with: {}\nThen download \
                 its files with: {}",
                sanitize(wait),
                sanitize(download)
            );
        }
        commands => {
            let _ = writeln!(
                session.env.stderr,
                "{message}. Operation {operation} was {status}. Resume with: {}",
                sanitize(&commands.join(" ; "))
            );
        }
    }
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// `text` as one shell word: as it is when it holds only characters no
/// shell treats specially, else in single quotes.
pub(crate) fn shell_word(text: &str) -> String {
    if !text.is_empty()
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "@._+-=:/,".contains(character))
    {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_words_are_quoted_only_when_needed() {
        assert_eq!(
            shell_word("alex.w@contoso.example"),
            "alex.w@contoso.example"
        );
        assert_eq!(
            shell_word("o'neil@contoso.example"),
            "'o'\\''neil@contoso.example'"
        );
        assert_eq!(shell_word("a b"), "'a b'");
    }
}

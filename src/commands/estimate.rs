//! `purview estimate <case> <search>` (`docs/SPEC.md` section 3.5).
//!
//! Preflight is the action preflight of section 6.4 and the concurrency
//! check of section 6.7. After approval, one `POST …/estimateStatistics`;
//! then, unless `--no-wait`, the operation is polled to its end, and,
//! unless `--no-download`, its report zip is downloaded and read for the
//! collection check.

use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::action::{
    active_operations, check_search, resume_check, started_since, ActionRun, Checked, Sent,
};
use crate::error::{PurviewError, Result};
use crate::graph::WriteResponse;
use crate::kql::GuardConfig;
use crate::model::requests::{EstimateRequest, IncludeQueryStats};
use crate::model::valid::{CaseKey, SearchKey};
use crate::model::wire::{OperationDetail, OperationRecord, OperationStatus};
use crate::poll::Timing;
use crate::report::estimate::{by_hits, Collection};
use crate::report::volume::{ShareOver, Volume, VolumeLimits, VolumeUse};
use crate::report::{EvidenceOf, ReportFiles, ReportLimits};
use crate::routes::{CaseId, OperationId, SearchId, WriteRoute};
use crate::safety::{
    After, Applied, Blocked, PlanInput, Planned, Preflight, Reconciled, WriteCommand, WritePlan,
    WriteSettings,
};
use crate::sources::IntendedList;

/// The locations with most hits that the result shows.
pub const TOP_LOCATIONS: usize = 10;
/// How far before the POST reconciliation looks for new operations, for
/// clock differences.
const CLOCK_SKEW: chrono::Duration = chrono::Duration::minutes(5);

/// The flags of `estimate`, checked.
#[derive(Debug, Clone)]
pub struct EstimateFlags {
    pub case: CaseKey,
    pub search: SearchKey,
    /// `--allow-generic --reason TEXT`.
    pub override_reason: Option<String>,
    /// `--agreed-term`, checked.
    pub agreed_terms: Vec<String>,
    pub allow_concurrent: bool,
    /// `--after-running`: wait for the case's unfinished estimates first.
    pub after_running: bool,
    pub no_wait: bool,
    pub no_download: bool,
    pub strict: bool,
    pub timing: Timing,
    pub out: Option<PathBuf>,
}

pub struct Estimate {
    flags: EstimateFlags,
    guard: Option<GuardConfig>,
    /// `--agreed-term` values that `guard.generic_terms` overrides.
    overridden_agreed: Vec<String>,
    limits: Option<ReportLimits>,
    volume: Option<VolumeLimits>,
    /// What the plan sends to, and when preflight ended, for
    /// reconciliation.
    planned: Option<(CaseId, SearchId, DateTime<Utc>)>,
    /// The query, verdict and named sources the plan showed.
    shown: Option<(String, bool, Option<IntendedList>)>,
    /// `--expect-digest`, checked.
    expect_digest: Option<String>,
}

impl Estimate {
    pub fn new(flags: EstimateFlags) -> Self {
        Self {
            flags,
            guard: None,
            overridden_agreed: Vec::new(),
            limits: None,
            volume: None,
            planned: None,
            expect_digest: None,
            shown: None,
        }
    }
    /// Holds a run to an earlier plan's digest (`--expect-digest`,
    /// already checked).
    pub fn expecting(mut self, digest: Option<String>) -> Self {
        self.expect_digest = digest;
        self
    }
}

#[async_trait]
impl WriteCommand for Estimate {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        let (applied, overridden) = settings.guard.split_agreed(&self.flags.agreed_terms);
        self.flags.agreed_terms = applied;
        self.overridden_agreed = overridden;
        self.guard = Some(settings.guard.with_agreed(&self.flags.agreed_terms));
        self.limits = Some(settings.report);
        self.volume = Some(settings.volume);
        Ok(())
    }

    fn downloads(&self) -> bool {
        !self.flags.no_download && !self.flags.no_wait
    }

    fn volume_use(&self) -> VolumeUse {
        VolumeUse::All
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let guard = self
            .guard
            .clone()
            .ok_or_else(|| PurviewError::message("estimate ran without its settings"))?;
        // With --after-running the case's unfinished estimates are waited
        // for first, and the search is then read again, so that the plan
        // shows the search as it is after the wait.
        let wait_started = preflight.clock.elapsed();
        let deadline = wait_started + self.flags.timing.timeout;
        // The case's operations as the wait last read them, and the case
        // waited in: after a wait, the search is read again under the same
        // deadline and Ctrl-C.
        let mut listed: Option<Vec<super::action::Active>> = None;
        let mut waited_in: Option<crate::routes::CaseId> = None;
        let checked = loop {
            let (interrupt, clock) = (preflight.interrupt, preflight.clock);
            let email = preflight.account.email.clone();
            let read = check_search(
                preflight.graph,
                &self.flags.case,
                &self.flags.search,
                &guard,
                self.flags.override_reason.as_deref(),
                preflight.log,
            );
            let checked = match waited_in {
                None => read.await?,
                Some(case) => {
                    match super::action::bounded(interrupt, clock, deadline, read).await {
                        Ok(checked) => checked?,
                        Err(interrupted) => {
                            return Ok(super::action::stopped_wait(
                                &email,
                                case,
                                "estimate",
                                interrupted,
                                clock.elapsed().saturating_sub(wait_started),
                                &[],
                            ))
                        }
                    }
                }
            };
            if self.flags.after_running && !preflight.dry_run {
                match super::action::wait_for_active(
                    preflight,
                    checked.case,
                    &["estimateStatistics"],
                    "estimate",
                    self.flags.timing,
                    wait_started,
                )
                .await?
                {
                    super::action::Waited::Stopped(stopped) => return Ok(*stopped),
                    super::action::Waited::Finished => {
                        waited_in = Some(checked.case);
                        continue;
                    }
                    super::action::Waited::Clear(active) => listed = Some(active),
                }
            }
            break checked;
        };
        let Checked {
            case,
            search,
            query,
            narrowed,
            uncommon,
            sources,
            ..
        } = checked.clone();
        // With --after-running, the list the wait read last.
        let active = match listed {
            Some(active) => active,
            None => {
                active_operations(
                    preflight.graph,
                    case,
                    &["estimateStatistics"],
                    preflight.log,
                )
                .await?
            }
        };
        let mut warnings = Vec::new();
        if checked.overridden() {
            warnings.push(format!(
                "the guard found the search's query not narrowed; --allow-generic overrides it, \
                 for this reason: {}",
                self.flags.override_reason.as_deref().unwrap_or_default()
            ));
        }
        for operation in &active {
            warnings.push(format!(
                "estimate {} in the case may be a duplicate: the operation list does not say \
                 which search an operation runs",
                operation.describe()
            ));
        }
        warnings.extend(super::action::or_terms_warning(&query));
        warnings.extend(crate::kql::guard::agreed_line(&self.flags.agreed_terms));
        warnings.extend(crate::kql::guard::overridden_agreed_warning(
            &self.overridden_agreed,
        ));
        warnings.extend(crate::kql::guard::uncommon_count_warning_in(
            uncommon.len(),
            if checked.sources.is_some() {
                "the named sources"
            } else {
                "every mailbox"
            },
        ));
        warnings.extend(super::action::copilot_warning(&query));
        warnings.extend(crate::kql::guard::participants_warning(&query, &guard));
        warnings.extend(crate::kql::guard::near_lines_of(&query));
        warnings.extend(checked.sources_warnings());
        warnings.extend(super::action::channel_warning(
            &query,
            checked.sources.as_ref(),
        ));
        let blocked = (!active.is_empty() && !self.flags.allow_concurrent).then(|| {
            Blocked::Concurrent(format!(
                "case {case} has {} estimate{} not yet finished that may be a duplicate ({}); \
                 nothing was sent. Graph's operation records do not say which search an \
                 operation runs (Observed), so an estimate of another search in the case \
                 counts too. Wait for {} with 'purview operation get {case} <op> --wait' or \
                 run the command with --after-running, or, when you know every one listed is \
                 another search's, pass --allow-concurrent to start this one",
                active.len(),
                if active.len() == 1 { "" } else { "s" },
                active
                    .iter()
                    .map(super::action::Active::describe)
                    .collect::<Vec<_>>()
                    .join("; "),
                if active.len() == 1 { "it" } else { "them" },
            ))
        });
        let body = serde_json::to_value(EstimateRequest {
            statistics_options: IncludeQueryStats,
        })?;
        self.planned = Some((case, search.id, preflight.clock.now() - CLOCK_SKEW));
        self.shown = Some((query.clone(), narrowed, sources));
        Ok(Planned::Write(WritePlan::new(PlanInput {
            command: "estimate",
            account: preflight.account.email.clone(),
            tenant: preflight.account.tenant_id.clone(),
            route: WriteRoute::EstimateStatistics(case, search.id),
            body,
            effects: vec![
                format!(
                    "Runs search {} over {}, and adds an estimate operation and its report file \
                     to case {case}.",
                    search.id,
                    checked.scope_text()
                ),
                "Reads no item content, changes no mailbox and places no hold.".into(),
            ],
            warnings,
            preflight: checked
                .scope_lines()
                .into_iter()
                .chain([
                    // An object, so that --wrap-untrusted marks the query
                    // and the words of it the plan warns about.
                    json!({ "contentQuery": query, "uncommonWords": uncommon }),
                    Value::String(checked.guard_line()),
                ])
                .chain([Value::String(if active.is_empty() {
                    "estimates not yet finished in the case: none".into()
                } else {
                    format!("estimates not yet finished in the case: {}", active.len())
                })])
                .collect(),
            blocked,
        })?))
    }

    /// The search again, by its id: its scope and sources are checked as
    /// in preflight, and its query and the guard's verdict must be the
    /// ones the plan showed.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let (Some((case, search, _)), Some((query, narrowed, sources)), Some(guard)) =
            (self.planned, self.shown.clone(), self.guard.clone())
        else {
            return Err(PurviewError::message(
                "estimate was approved without a plan",
            ));
        };
        let changed = |what: &str| {
            PurviewError::SearchChanged(format!(
                "search {search} changed after the plan was shown ({what}); nothing was sent. Run \
                 the command again to see a new plan"
            ))
        };
        let again = check_search(
            preflight.graph,
            &CaseKey::Id(case),
            &SearchKey::Id(search),
            &guard,
            self.flags.override_reason.as_deref(),
            preflight.log,
        )
        .await
        // The check's own error keeps its code, a read that failed
        // included.
        .map_err(|error| {
            error.context(format!(
                "reading search {search} again after approval; nothing was sent"
            ))
        })?;
        if again.search.id != search || again.query != query {
            return Err(changed("its query is not the one shown"));
        }
        if again.narrowed != narrowed {
            return Err(changed("the guard's verdict is not the one shown"));
        }
        if again.sources != sources {
            return Err(changed("its sources are not the ones shown"));
        }
        // An estimate that another person started while the prompt was
        // open may be a duplicate too.
        if !self.flags.allow_concurrent {
            let active = active_operations(
                preflight.graph,
                case,
                &["estimateStatistics"],
                preflight.log,
            )
            .await
            .map_err(|error| {
                error.context(format!(
                    "listing the operations of case {case} again after approval; \
                             nothing was sent"
                ))
            })?;
            if !active.is_empty() {
                return Err(PurviewError::ConcurrentOperation(format!(
                    "an estimate of case {case} was started after the plan was shown and may be \
                     a duplicate ({}); nothing was sent. Pass --allow-concurrent to start \
                     another",
                    active
                        .iter()
                        .map(super::action::Active::describe)
                        .collect::<Vec<_>>()
                        .join("; ")
                )));
            }
        }
        // Reconciliation looks for operations from just before the send:
        // after these reads, not when the plan was shown, since the prompt
        // or a slow read may have taken a long time.
        self.planned = Some((case, search, preflight.clock.now() - CLOCK_SKEW));
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let Some((case, _, _)) = self.planned else {
            return Err(PurviewError::message("estimate was applied without a plan"));
        };
        let run = ActionRun {
            label: "estimate",
            noun: "an estimate",
            action: "estimateStatistics",
            evidence_of: Some(EvidenceOf::Estimate),
            add: None,
            set_export: None,
            existed: Vec::new(),
            export_format: None,
            export_echo: None,
            list_hint: "--action estimate",
            no_wait: self.flags.no_wait,
            no_download: self.flags.no_download,
            timing: self.flags.timing,
            out: self.flags.out.clone(),
            limits: self.limits,
            gate: None,
        };
        let mut finished = match run.after_send(after, response, case).await? {
            Sent::Produced(produced) => return Ok(Applied::Produced(produced)),
            Sent::Submitted(operation) => {
                return Ok(Applied::result(json!({
                    "operationId": operation.to_string(),
                    "operationStatus": Value::Null,
                    "collection": Collection::Unchecked.as_str(),
                    "resume": resume_check(after, case, &operation),
                })))
            }
            Sent::Finished(finished) => finished,
        };
        let log = &mut after.session.env.stderr;
        let volume = volume_of(
            self.volume.unwrap_or_default(),
            &finished.record,
            finished.evidence.as_ref(),
            finished.collection,
            match &self.shown {
                Some((_, _, Some(list))) => ShareOver::Sources(sources_for_share(list)),
                _ => ShareOver::Locations,
            },
        );
        for line in volume.warnings() {
            let _ = writeln!(log, "{line}");
        }
        if let (Some((_, _, Some(list))), Some(locations)) = (
            &self.shown,
            finished
                .evidence
                .as_ref()
                .and_then(|evidence| evidence.locations.as_ref()),
        ) {
            for line in super::action::location_warnings(list, &locations.rows) {
                let _ = writeln!(log, "warning: {line}");
            }
        }
        finished.finish(log, self.flags.no_download, self.flags.strict);
        Ok(Applied::Result {
            result: result_value(
                &finished.operation,
                &finished.record,
                finished.collection,
                finished.evidence.as_ref(),
                finished.files,
                &volume,
            ),
            reasons: finished.reasons,
        })
    }

    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some((case, _, since)) = self.planned else {
            return Ok(Reconciled::default());
        };
        let (found, incomplete, failure) = started_since(
            preflight.graph,
            case,
            &["estimateStatistics"],
            since,
            preflight.account,
            preflight.log,
        )
        .await?;
        let candidates: Vec<String> = found
            .iter()
            .map(|operation| format!("estimate {} in case {case}", operation.describe()))
            .collect();
        let mut notes = Vec::new();
        if candidates.is_empty() {
            notes.push(format!(
                "No estimate started since the request was listed; Purview may not list a new \
                 operation at once, so run 'purview operation list {case} --action estimate' \
                 again before running the command again"
            ));
        }
        if let Some(failure) = failure {
            let (code, status) = failure.metadata();
            notes.push(format!(
                "The operation list stopped before its last page, at a read that failed ({code}{}), \
                 so others may exist",
                if status == 0 {
                    String::new()
                } else {
                    format!(", HTTP {status}")
                }
            ));
        } else if incomplete {
            notes.push(
                "The operation list stopped before its last page, so others may exist".into(),
            );
        }
        Ok(Reconciled { candidates, notes })
    }
}

/// The sources of `list` for the share check: a OneDrive is not counted
/// apart from its person when the list holds that person's mailbox, so
/// that one person with their OneDrive is one source, whose mailbox
/// would hold most of the hits of nearly every mail query.
fn sources_for_share(list: &IntendedList) -> usize {
    use crate::sources::Intended;
    let sources = list.sources();
    sources
        .iter()
        .filter(|source| match source {
            Intended::OneDrive { id, .. } => !sources
                .iter()
                .any(|other| matches!(other, Intended::Mailbox { id: person, .. } if person == id)),
            _ => true,
        })
        .count()
}

/// The volume check of a finished estimate (`docs/SPEC.md` section 6.9):
/// its counts, and the hits per location when the zip was read. The
/// counts of an estimate that failed, or whose status is not known, are
/// not used: every limit is unchecked, except the share on a search over
/// one source, which has no such check.
fn volume_of(
    limits: VolumeLimits,
    record: &OperationRecord,
    evidence: Option<&ReportFiles>,
    collection: Collection,
    share_over: ShareOver,
) -> Volume {
    let check = |items, size, locations, all_searched| match share_over {
        ShareOver::Locations => Volume::check(limits, items, size, locations, all_searched),
        ShareOver::Sources(sources) => {
            Volume::check_named(limits, (items, size), locations, all_searched, sources)
        }
    };
    if !matches!(
        record.status,
        OperationStatus::Succeeded | OperationStatus::PartiallySucceeded
    ) {
        return check(None, None, None, false);
    }
    let (items, size) = match record.detail() {
        Some(OperationDetail::Estimate(estimate)) => {
            (estimate.indexed_item_count, estimate.indexed_items_size)
        }
        _ => (None, None),
    };
    check(
        items,
        size,
        evidence.and_then(|files| files.locations.as_ref()),
        // A partial success may have left a location out of the files.
        record.status == OperationStatus::Succeeded && collection == Collection::Complete,
    )
}

/// The estimate's result (`docs/SPEC.md` section 3.5).
fn result_value(
    operation: &OperationId,
    record: &OperationRecord,
    collection: Collection,
    evidence: Option<&ReportFiles>,
    files: Vec<Value>,
    volume: &Volume,
) -> Value {
    let (indexed, indexed_size, unindexed, mailboxes) = match record.detail() {
        Some(OperationDetail::Estimate(estimate)) => (
            estimate.indexed_item_count,
            estimate.indexed_items_size,
            estimate.unindexed_item_count,
            estimate.mailbox_count,
        ),
        _ => (None, None, None, None),
    };
    // Unknown, not zero, when the Locations file has no Count column, as
    // for `report`.
    let with_hits = evidence
        .and_then(|files| files.locations.as_ref())
        .filter(|locations| !locations.missing_columns.contains(&"Count"))
        .map(|locations| {
            locations
                .rows
                .iter()
                .filter(|row| row.count.is_some_and(|count| count > 0))
                .count()
        });
    let mut top = evidence
        .and_then(|files| files.locations.as_ref())
        .map(|locations| {
            locations
                .rows
                .iter()
                .filter(|row| row.count.is_some_and(|count| count > 0))
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    by_hits(&mut top);
    top.truncate(TOP_LOCATIONS);
    let mut result = json!({
        "operationId": operation.to_string(),
        "operationStatus": record.status.as_str(),
        "collection": collection.as_str(),
        "indexedItemCount": indexed,
        "indexedItemsSize": indexed_size,
        "unindexedItemCount": unindexed,
        // Graph's own count. It is not the number of locations with hits:
        // one estimate gave about three quarters of the Locations file's
        // rows with hits (docs/api-notes.md; Observed), so that number is
        // given apart.
        "mailboxCount": mailboxes,
        "locationsWithHits": with_hits,
        "locationsSearched": evidence
            .and_then(|files| files.summary.as_ref())
            .and_then(|summary| summary.location_count()),
        "topLocations": top,
        "failedLocations": evidence.map(ReportFiles::failed_locations),
        "files": files,
        "volume": volume.to_json(),
    });
    // Absent, not null, when the zip was not read as evidence or has no
    // Settings file.
    if let Some(settings) = evidence.and_then(|files| files.settings.as_deref()) {
        result["settings"] = crate::report::summary::estimate_settings(settings);
    }
    result
}

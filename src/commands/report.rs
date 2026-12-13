//! `purview report <case> <search>` and `purview export create <case>
//! <search>` (`docs/SPEC.md` section 3.5).
//!
//! Preflight is the action preflight of section 6.4, the concurrency check
//! of section 6.7 and the size limit of section 6.9, against the search's
//! latest estimate. After approval, one `POST …/exportReport` or
//! `…/exportResult`; then, unless `--no-wait`, the operation is polled to
//! its end, and, unless `--no-download`, its files are downloaded and the
//! report's `Locations` file read for the collection check. An export's
//! report is its `Reports-…zip` part; its `Items.*.zip` parts are item
//! content, downloaded and never read here. `report --profile` then reads
//! the report's items for `report::profile`.

use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::action::{
    active_operations, check_search, resume_check, started_since, ActionRun, Active, Checked,
    Finished, ItemsGate, Sent, EXPORT_ACTIONS,
};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, WriteResponse};
use crate::kql::GuardConfig;
use crate::model::requests::{
    ExportOptions, ExportReportRequest, ExportResultRequest, MsgFormat, ResponsiveLocations,
    SearchHits, TeamsConversations,
};
use crate::model::valid::{CaseKey, SearchKey, SearchRef};
use crate::model::wire::{Action, OperationRecord, OperationStatus, Source};
use crate::naming::{Naming, Values};
use crate::poll::Timing;
use crate::report::estimate::Collection;
use crate::report::volume::{grouped, size_text, size_texts, VolumeLimits, VolumeUse};
use crate::report::{EvidenceOf, ReportLimits};
use crate::routes::{CaseId, OperationId, Query, ReadRoute, SearchId, WriteRoute};
use crate::safety::{
    After, Applied, Blocked, PlanInput, Planned, Preflight, ProfileSettings, Reconciled, ReuseName,
    WriteCommand, WritePlan, WriteSettings,
};
use crate::sources::IntendedList;

/// How far before the POST reconciliation looks for new operations, for
/// clock differences.
const CLOCK_SKEW: chrono::Duration = chrono::Duration::minutes(5);
/// Candidates reconciliation reads one by one to tell a report from an
/// export (`docs/SPEC.md` section 6.7).
const RESOLVE_AT_MOST: usize = 10;
/// The rows per estimated item seen in item reports with Teams context on
/// (`docs/SPEC.md` section 6.6; Observed, one tenant).
const ROWS_PER_ITEM: (u64, u64) = (10, 37);

/// What the command collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collect {
    /// `report`: an item report, metadata only.
    Report,
    /// `export create`: the items as `.msg` files, with the item report.
    Export,
}

impl Collect {
    /// The command, for the plan and messages.
    fn command(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Export => "export create",
        }
    }

    /// `report` or `export`: the `{action}` of `naming.export_name`, and
    /// the label in progress lines.
    fn label(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Export => "export",
        }
    }
}

/// The flags of `report` and `export create`, checked.
#[derive(Debug, Clone)]
pub struct ReportFlags {
    pub collect: Collect,
    pub case: CaseKey,
    pub search: SearchKey,
    /// `--name`, else `naming.export_name`.
    pub name: Option<String>,
    /// `--teams-context` (true) or `--no-teams-context` (false): exactly
    /// one is required, so this is the operator's choice for this run.
    pub teams_context: bool,
    /// `--allow-generic` with `--reason`.
    pub allow_generic: bool,
    /// `--allow-large` with `--reason`.
    pub allow_large: bool,
    /// `--reason`, for either override.
    pub reason: Option<String>,
    /// `--agreed-term`, checked; recorded in the description with the
    /// reason.
    pub agreed_terms: Vec<String>,
    /// `--expect-digest`, checked: the digest the plan must have.
    pub expect_digest: Option<String>,
    pub allow_concurrent: bool,
    /// `--after-running`: wait for the case's unfinished item reports and
    /// exports first.
    pub after_running: bool,
    pub no_wait: bool,
    pub no_download: bool,
    pub strict: bool,
    /// `--profile`, which `report` alone has.
    pub profile: bool,
    /// `--max-items` and `--max-size`, which `export create` alone has.
    pub max_items: Option<u64>,
    pub max_size: Option<u64>,
    pub timing: Timing,
    pub out: Option<PathBuf>,
}

pub struct Report {
    flags: ReportFlags,
    naming: Option<Naming>,
    guard: Option<GuardConfig>,
    /// `--agreed-term` values that `guard.generic_terms` overrides.
    overridden_agreed: Vec<String>,
    limits: Option<ReportLimits>,
    volume: Option<VolumeLimits>,
    /// `identity` and `defaults.top`, read before sign-in under `--profile`.
    profile_settings: Option<ProfileSettings>,
    /// What the plan sends to, and when preflight ended, for
    /// reconciliation.
    planned: Option<(CaseId, SearchId, DateTime<Utc>)>,
    /// The query, the verdict and the estimate the plan showed.
    shown: Option<Shown>,
    /// The items gate the plan showed, for an export that downloads.
    gate: Option<ItemsGate>,
}

#[derive(Debug, Clone)]
struct Shown {
    query: String,
    narrowed: bool,
    /// The named sources the plan showed, `None` for a tenant-wide search.
    sources: Option<IntendedList>,
    /// The latest estimate as the plan read it.
    basis: Basis,
    display_name: String,
    teams_context: bool,
}

impl Report {
    /// `--profile`: the profile of the report zip read for the collection
    /// check, with the defaults of `parse profile` and no filter, or `null`
    /// and the exit-4 reason `ProfileUnavailable`.
    fn profile_of(
        &self,
        finished: &Finished,
        log: &mut (dyn Write + Send),
    ) -> (Value, Option<Value>) {
        use crate::report::items::{Filters, DEFAULT_MAX_UNIQUE};
        use crate::report::profile::{self, Bucket, Options};
        let unavailable = |why: &str| {
            (
                Value::Null,
                Some(json!({
                    "code": "ProfileUnavailable",
                    "message": format!("the report's profile could not be made: {why}"),
                })),
            )
        };
        let Some(settings) = &self.profile_settings else {
            return unavailable("its settings were not read");
        };
        let Some(path) = &finished.evidence_path else {
            return unavailable("no downloaded file was read as the report zip");
        };
        let limits = self.limits.unwrap_or_else(|| {
            ReportLimits::from_config(&Default::default()).expect("the defaults are valid")
        });
        let options = Options {
            top: settings.top,
            bucket: Bucket::Month,
            merge_local_part: false,
        };
        match profile::read(
            path,
            false,
            limits,
            &Filters::default(),
            DEFAULT_MAX_UNIQUE,
            &settings.identity,
            options,
        ) {
            Ok(read) => {
                super::parse::items_summary(log, "profile", &read.tally, None, read.unique);
                super::parse::channel_note(log);
                (read.profile.to_value(), None)
            }
            Err(error) => {
                // The code only: a message could name the path.
                let (code, _) = error.metadata();
                unavailable(&format!("the report zip could not be read for it ({code})"))
            }
        }
    }

    pub fn new(flags: ReportFlags) -> Self {
        Self {
            flags,
            naming: None,
            guard: None,
            overridden_agreed: Vec::new(),
            limits: None,
            volume: None,
            profile_settings: None,
            planned: None,
            shown: None,
            gate: None,
        }
    }

    fn teams_context(&self) -> bool {
        self.flags.teams_context
    }

    /// The reason the overrides given carry, for the plan and the
    /// operation's `description`.
    fn description(&self) -> Option<String> {
        let flags: Vec<&str> = [
            (self.flags.allow_generic, "--allow-generic"),
            (self.flags.allow_large, "--allow-large"),
        ]
        .into_iter()
        .filter_map(|(given, flag)| given.then_some(flag))
        .collect();
        let overridden = match (self.flags.reason.as_deref(), flags.is_empty()) {
            (Some(reason), false) => Some(format!("{}: {reason}", flags.join(" and "))),
            _ => None,
        };
        let agreed = (!self.flags.agreed_terms.is_empty()).then(|| {
            let listed: Vec<String> = self
                .flags
                .agreed_terms
                .iter()
                .map(|term| format!("{term:?}"))
                .collect();
            format!(
                "Agreed as specific with --agreed-term: {}",
                listed.join(", ")
            )
        });
        match (overridden, agreed) {
            (Some(overridden), Some(agreed)) => Some(format!("{overridden} {agreed}")),
            (overridden, agreed) => overridden.or(agreed),
        }
    }
}

/// The search's latest estimate, as the size limit reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Basis {
    /// A finished estimate whose size can be compared.
    Sized {
        operation: String,
        items: Option<u64>,
        size: u64,
        /// A partial success: its size is at least this.
        partial: bool,
    },
    /// Why no size can be compared; `operation` when one was read.
    Unknown {
        operation: Option<String>,
        why: String,
    },
}

impl Basis {
    fn operation(&self) -> Option<&str> {
        match self {
            Self::Sized { operation, .. } => Some(operation),
            Self::Unknown { operation, .. } => operation.as_deref(),
        }
    }
}

/// `GET …/searches/{search}/lastEstimateStatisticsOperation` (Docs), read
/// as the basis of the size limit. An HTTP error is a basis that cannot
/// be compared, by its code and status only; an error with no answer from
/// Graph, such as a sign-in that cannot be refreshed, is the command's.
pub(crate) async fn latest_estimate(
    graph: &GraphClient,
    case: CaseId,
    search: &SearchRef,
    log: &mut (dyn Write + Send),
) -> Result<Basis> {
    let unknown = |operation: Option<String>, why: String| Basis::Unknown { operation, why };
    let value = match graph
        .get(
            &ReadRoute::LastEstimate(case, search.id),
            &Query::new(),
            log,
        )
        .await
    {
        Ok(value) => value,
        // An answer with no operation in it.
        Err(PurviewError::GraphBodyNotObject { status }) => {
            return Ok(unknown(
                None,
                format!("Graph's answer (HTTP {status}) holds no operation"),
            ))
        }
        Err(error) => {
            // Only Graph's own answer is a basis; a sign-in that could not
            // be refreshed, or no answer, is the command's error.
            let Some(status) = error.graph_status() else {
                return Err(error.context(format!(
                    "reading the latest estimate of search {}",
                    search.id
                )));
            };
            let (code, _) = error.metadata();
            return Ok(unknown(
                None,
                if status == 404 {
                    "Graph found no estimate of the search (HTTP 404)".into()
                } else {
                    format!("its latest estimate could not be read ({code}, HTTP {status})")
                },
            ));
        }
    };
    let Some(record) = OperationRecord::from_value(value) else {
        return Ok(unknown(None, "Graph's answer is not an operation".into()));
    };
    // Ids are checked: anything else is Graph's text.
    let operation = record
        .id
        .as_deref()
        .and_then(OperationId::parse)
        .map(|id| id.to_string());
    let detail = match (record.action.as_deref(), record.estimate_detail()) {
        (Some("estimateStatistics"), Some(detail)) => detail,
        _ => {
            return Ok(unknown(
                operation,
                "Graph's answer is not an estimate operation".into(),
            ))
        }
    };
    let partial = match record.status {
        OperationStatus::Succeeded => false,
        OperationStatus::PartiallySucceeded => true,
        OperationStatus::NotStarted | OperationStatus::Running => {
            return Ok(unknown(
                operation,
                "its latest estimate is not finished".into(),
            ))
        }
        _ => {
            return Ok(unknown(
                operation,
                "its latest estimate did not succeed".into(),
            ))
        }
    };
    // An estimate older than the search's last change may count another
    // query.
    match (
        record.created_date_time,
        search.record.last_modified_date_time,
    ) {
        (Some(created), Some(modified)) if modified <= created => {}
        (Some(_), Some(_)) => {
            return Ok(unknown(
                operation,
                "the search was changed after its latest estimate ran".into(),
            ))
        }
        _ => {
            return Ok(unknown(
                operation,
                "the times that show the estimate is newer than the search's last change are \
                 missing"
                    .into(),
            ))
        }
    }
    let Some(operation) = operation else {
        return Ok(unknown(
            None,
            "its latest estimate has no readable id".into(),
        ));
    };
    match detail.indexed_items_size {
        Some(size) => Ok(Basis::Sized {
            operation,
            items: detail.indexed_item_count,
            size,
            partial,
        }),
        None => Ok(unknown(
            Some(operation),
            "its latest estimate has no indexedItemsSize".into(),
        )),
    }
}

/// The size limit's verdict: a block without `--allow-large`, a warning
/// with it, and a line for the plan's preflight.
pub(crate) fn size_check(
    basis: &Basis,
    limit: u64,
    allow_large: bool,
    search: SearchId,
) -> (Option<Blocked>, Option<String>, String) {
    let limit_text = size_text(limit);
    let rerun = format!(
        "run 'purview estimate <case> {search}' for a current estimate, narrow the query, or pass \
         --allow-large --reason to collect it anyway"
    );
    match basis {
        Basis::Sized {
            operation,
            size,
            partial,
            ..
        } if *size > limit => {
            // Rounded alike, the two would read as equal.
            let (size_shown, limit_text) = size_texts(*size, limit);
            let message = format!(
                "the latest estimate of search {search} ({operation}) found {}{} of items, more \
                 than volume.max_export_size ({limit_text}), and a report or export collects \
                 more than the estimate counts; nothing was sent. Narrow the query, or pass \
                 --allow-large --reason to collect it anyway",
                if *partial { "at least " } else { "" },
                size_shown
            );
            let line = format!(
                "size: the latest estimate {operation} found {}{}, over volume.max_export_size \
                 ({limit_text})",
                if *partial { "at least " } else { "" },
                size_shown
            );
            if allow_large {
                (
                    None,
                    Some(format!(
                        "VOLUME: the latest estimate found {}{} of items, over \
                         volume.max_export_size ({limit_text}); --allow-large overrides it",
                        if *partial { "at least " } else { "" },
                        size_shown
                    )),
                    line,
                )
            } else {
                (Some(Blocked::TooLarge(message)), None, line)
            }
        }
        Basis::Sized {
            operation,
            size,
            partial: true,
            ..
        } => {
            // A partial success's size is only a lower bound.
            let why = format!(
                "its latest estimate ({operation}) only partly succeeded, so its {} is a lower \
                 bound",
                size_text(*size)
            );
            unknown_verdict(&why, &limit_text, &rerun, allow_large, search)
        }
        Basis::Sized {
            operation, size, ..
        } => (
            None,
            None,
            format!(
                "size: the latest estimate {operation} found {}, within volume.max_export_size \
                 ({limit_text})",
                size_text(*size)
            ),
        ),
        Basis::Unknown { why, .. } => {
            unknown_verdict(why, &limit_text, &rerun, allow_large, search)
        }
    }
}

fn unknown_verdict(
    why: &str,
    limit_text: &str,
    rerun: &str,
    allow_large: bool,
    search: SearchId,
) -> (Option<Blocked>, Option<String>, String) {
    let line = format!("size: not compared with volume.max_export_size ({limit_text}): {why}");
    if allow_large {
        (
            None,
            Some(format!(
                "VOLUME: the size was not compared with volume.max_export_size ({limit_text}): \
                 {why}; --allow-large overrides it"
            )),
            line,
        )
    } else {
        (
            Some(Blocked::VolumeUnchecked(format!(
                "the size of search {search} cannot be compared with volume.max_export_size \
                 ({limit_text}): {why}; nothing was sent. To go on, {rerun}"
            ))),
            None,
            line,
        )
    }
}

/// The download window of an item report's or export's files. The
/// download service has refused them with HTTP 400 two to three weeks
/// after the operation, in field use (Observed); the cut-off is Derived
/// from those ages and not documented.
const EXPIRY_WARNING: &str =
    "Download the files within about two weeks: the download service has refused older item \
     report and export files with HTTP 400 (the cut-off is Derived from field use and not \
     documented)";

/// The row-count warning of section 6.6, with the estimate's count when
/// there is one. `growth` is whether Teams context can add rows: it is on
/// and the search can match Teams items.
fn row_warning(basis: &Basis, growth: bool) -> String {
    let (low, high) = ROWS_PER_ITEM;
    let items = match basis {
        Basis::Sized {
            items: Some(items), ..
        } => Some(*items),
        _ => None,
    };
    if !growth {
        // Without Teams context, the one report observed held one row per
        // estimated item (docs/api-notes.md, PR 2.5; Observed).
        let counted = match items {
            Some(items) => format!(
                "; the latest estimate counted {} items, so the report may hold about {} rows",
                grouped(items),
                grouped(items)
            ),
            None => String::new(),
        };
        return format!(
            "an item report has one row per copy of an item: the one report observed without \
             Teams context held one row per estimated item{counted}"
        );
    }
    let counted = match items {
        Some(items) => format!(
            "; the latest estimate counted {} items, so the report may hold on the order of {} \
             to {} rows",
            grouped(items),
            grouped(items.saturating_mul(low)),
            grouped(items.saturating_mul(high))
        ),
        None => String::new(),
    };
    format!(
        "an item report can hold far more rows than the estimate counts: one tenant's reports \
         with Teams context on held about {low} to {high} rows per estimated item{counted}"
    )
}

/// The items gate of an export that downloads: `--max-items`, else
/// `ratio` times the latest estimate's count, else none, so that only the
/// report part is downloaded.
fn items_gate(
    basis: &Basis,
    max_items: Option<u64>,
    max_size: Option<u64>,
    ratio: u64,
) -> ItemsGate {
    let (max_items, source) = match (max_items, basis) {
        (Some(items), _) => (Some(items), "--max-items".to_owned()),
        (
            None,
            Basis::Sized {
                items: Some(items), ..
            },
        ) => (
            Some(items.saturating_mul(ratio)),
            format!(
                "{ratio} times the {} items the latest estimate counted, \
                 volume.export_items_per_estimated_item",
                grouped(*items)
            ),
        ),
        (None, _) => (
            None,
            "the latest estimate gives no item count to set a limit from".to_owned(),
        ),
    };
    ItemsGate {
        max_items,
        source,
        max_size,
    }
}

/// The warnings of an export's plan (`docs/SPEC.md` section 3.5): the
/// estimate undercounts, and the download is large and holds content.
/// `teams_context` is the choice; `growth` is as for `row_warning`.
fn export_warnings(basis: &Basis, teams_context: bool, growth: bool) -> Vec<String> {
    let counted = match basis {
        Basis::Sized {
            items: Some(items),
            size,
            ..
        } => format!(
            "; the latest estimate counted {} items ({})",
            grouped(*items),
            size_text(*size)
        ),
        Basis::Sized { size, .. } => format!("; the latest estimate found {}", size_text(*size)),
        Basis::Unknown { .. } => String::new(),
    };
    let ratio = if growth {
        "two exports with Teams context on held about 4 and 52 times the estimated count, \
         because the context is whole days of each conversation with a hit"
    } else if teams_context {
        "the search excludes Teams messages, so Teams context is expected to add none"
    } else {
        "an export without Teams context held about one report row per estimated item in \
         field use, and the estimate can still undercount"
    };
    vec![
        format!("an export can hold many times the items the estimate counts: {ratio}{counted}"),
        "the download is large, on the order of a few hundred kilobytes per item in one run, \
         and holds message bodies and attachments: keep it in the data directory and remove it \
         when the work is done"
            .into(),
    ]
}

fn concurrent_message(case: CaseId, active: &[Active]) -> String {
    format!(
        "case {case} has {} item report{} or export{} not yet finished that may be a duplicate \
         ({}); nothing was sent. Graph's operation records do not say which search an operation \
         runs (Observed), so an item report or export of another search in the case counts \
         too. Wait for {} \
         with 'purview operation get {case} <op> --wait' or run the command with \
         --after-running, or, when you know every one listed is another search's, pass \
         --allow-concurrent to start this one",
        active.len(),
        if active.len() == 1 { "" } else { "s" },
        if active.len() == 1 { "" } else { "s" },
        active
            .iter()
            .map(Active::describe)
            .collect::<Vec<_>>()
            .join("; "),
        if active.len() == 1 { "it" } else { "them" },
    )
}

#[async_trait]
impl WriteCommand for Report {
    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        self.naming = Some(settings.naming.clone());
        let (applied, overridden) = settings.guard.split_agreed(&self.flags.agreed_terms);
        self.flags.agreed_terms = applied;
        self.overridden_agreed = overridden;
        self.guard = Some(settings.guard.with_agreed(&self.flags.agreed_terms));
        self.limits = Some(settings.report);
        self.volume = Some(settings.volume);
        self.profile_settings = settings.profile.clone();
        Ok(())
    }

    fn downloads(&self) -> bool {
        !self.flags.no_download && !self.flags.no_wait
    }

    fn volume_use(&self) -> VolumeUse {
        // The ratio is read only when it sets the item limit.
        match self.flags.collect {
            Collect::Export if self.downloads() && self.flags.max_items.is_none() => {
                VolumeUse::Export
            }
            _ => VolumeUse::ExportSize,
        }
    }

    fn profiles(&self) -> bool {
        self.flags.profile
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let (Some(guard), Some(naming)) = (self.guard.clone(), self.naming.clone()) else {
            return Err(PurviewError::message(format!(
                "{} ran without its settings",
                self.flags.collect.command()
            )));
        };
        let generic_reason = self
            .flags
            .allow_generic
            .then_some(self.flags.reason.as_deref())
            .flatten();
        // With --after-running the case's unfinished item reports and
        // exports are waited for first, and the search is then read again,
        // so that the plan shows the search as it is after the wait.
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
                generic_reason,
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
                                "item report or export",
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
                    &EXPORT_ACTIONS,
                    "item report or export",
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
            ..
        } = checked.clone();
        // With --after-running, the list the wait read last.
        let active = match listed {
            Some(active) => active,
            None => {
                active_operations(preflight.graph, case, &EXPORT_ACTIONS, preflight.log).await?
            }
        };
        let basis = latest_estimate(preflight.graph, case, &search, preflight.log).await?;
        let limit = self.volume.unwrap_or_default().max_export_size;
        let (size_block, size_warning, size_line) =
            size_check(&basis, limit, self.flags.allow_large, search.id);
        let teams_context = self.teams_context();
        let excludes_teams = super::action::excludes_teams(&query);
        let growth = teams_context && !excludes_teams;
        let display_name = match &self.flags.name {
            Some(name) => name.clone(),
            None => naming.render(
                &naming.export_name,
                &Values {
                    topic: None,
                    requester: None,
                    user: &preflight.account.email,
                    query: Some(&query),
                    action: Some(self.flags.collect.label()),
                    now: Some(preflight.clock.now()),
                },
            )?,
        };
        super::check_sent_text("naming.export_name, rendered,", &display_name)?;
        if display_name.trim().is_empty() {
            return Err(PurviewError::message(
                "naming.export_name rendered an empty name; give --name or change the template",
            ));
        }
        let mut warnings = Vec::new();
        if checked.overridden() {
            warnings.push(format!(
                "the guard found the search's query not narrowed; --allow-generic overrides it, \
                 for this reason: {}",
                self.flags.reason.as_deref().unwrap_or_default()
            ));
        }
        warnings.extend(checked.sources_warnings());
        warnings.extend(size_warning);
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
        warnings.extend(super::action::channel_warning(
            &query,
            checked.sources.as_ref(),
        ));
        let collect = self.flags.collect;
        if excludes_teams {
            warnings.push(
                "The search excludes Teams messages, so this choice is expected to add no Teams \
                 context."
                    .into(),
            );
        }
        match collect {
            Collect::Report => warnings.push(row_warning(&basis, growth)),
            Collect::Export => warnings.extend(export_warnings(&basis, teams_context, growth)),
        }
        warnings.push(EXPIRY_WARNING.into());
        self.gate = (collect == Collect::Export && self.downloads()).then(|| {
            items_gate(
                &basis,
                self.flags.max_items,
                self.flags.max_size,
                self.volume
                    .unwrap_or_default()
                    .export_items_per_estimated_item,
            )
        });
        if !teams_context && collect == Collect::Export {
            warnings.push(
                "Teams context is off: the export asks for Teams hits without the messages around \
                 them"
                    .into(),
            );
        }
        for operation in &active {
            warnings.push(format!(
                "item report or export {} in the case may be a duplicate: the operation list \
                 does not say which search an operation runs",
                operation.describe()
            ));
        }
        let concurrent = (!active.is_empty() && !self.flags.allow_concurrent)
            .then(|| Blocked::Concurrent(concurrent_message(case, &active)));
        let description = self.description();
        let (body, route) = match collect {
            Collect::Report => (
                serde_json::to_value(ExportReportRequest {
                    display_name: &display_name,
                    description: description.as_deref(),
                    export_criteria: SearchHits,
                    export_location: ResponsiveLocations,
                    additional_options: teams_context.then_some(TeamsConversations),
                })?,
                WriteRoute::ExportReport(case, search.id),
            ),
            Collect::Export => (
                serde_json::to_value(ExportResultRequest {
                    display_name: &display_name,
                    description: description.as_deref(),
                    export_criteria: SearchHits,
                    export_location: ResponsiveLocations,
                    additional_options: if teams_context {
                        ExportOptions::TeamsAndReport
                    } else {
                        ExportOptions::ReportOnly
                    },
                    export_format: MsgFormat,
                })?,
                WriteRoute::ExportResult(case, search.id),
            ),
        };
        let effects = match collect {
            Collect::Report => vec![
                format!(
                    "Runs search {} over {}, and adds an item report operation and its report \
                     zip to case {case}: one row of metadata (sender, recipients, subject, \
                     dates, location) per item copy found.",
                    search.id,
                    checked.scope_text()
                ),
                "Collects no message bodies or attachments, changes no mailbox and places no \
                 hold."
                    .into(),
            ],
            Collect::Export => {
                let mut effects = vec![format!(
                    "Runs search {} over {}, and adds an export operation to case {case} that \
                     collects a copy of every item found, with its message body and \
                     attachments, as .msg files (documents in their own format), and the item \
                     report beside them.",
                    search.id,
                    checked.scope_text()
                )];
                if self.downloads() {
                    effects.push(
                        "Downloads the export's report part, then its items parts if the \
                         item limit in preflight allows, into the directory the result names: \
                         item content of colleagues and outside senders, kept on disk until it \
                         is removed."
                            .into(),
                    );
                }
                effects.push("Changes no mailbox and places no hold.".into());
                effects
            }
        };
        let teams_line = match (collect, teams_context) {
            (Collect::Report, true) => {
                "Teams context: on (additionalOptions teamsAndYammerConversations)"
            }
            (Collect::Export, true) => {
                "Teams context: on (additionalOptions teamsAndYammerConversations,includeReport)"
            }
            (Collect::Report, false) => "Teams context: off (no additionalOptions)",
            (Collect::Export, false) => "Teams context: off (additionalOptions includeReport)",
        };
        self.planned = Some((case, search.id, preflight.clock.now() - CLOCK_SKEW));
        self.shown = Some(Shown {
            query: query.clone(),
            narrowed,
            sources: checked.sources.clone(),
            basis: basis.clone(),
            display_name: display_name.clone(),
            teams_context,
        });
        let plan = WritePlan::new(PlanInput {
            command: collect.command(),
            account: preflight.account.email.clone(),
            tenant: preflight.account.tenant_id.clone(),
            route,
            body,
            effects,
            warnings,
            preflight: checked
                .scope_lines()
                .into_iter()
                .chain([
                    // An object, so that --wrap-untrusted marks the query
                    // and the words of it the plan warns about.
                    json!({ "contentQuery": query, "uncommonWords": uncommon }),
                    Value::String(checked.guard_line()),
                    Value::String(size_line),
                ])
                .chain(
                    self.gate
                        .as_ref()
                        .map(|gate| Value::String(gate.plan_line())),
                )
                .chain([
                    Value::String(teams_line.into()),
                    Value::String(if active.is_empty() {
                        "item reports or exports not yet finished in the case: none".into()
                    } else {
                        format!(
                            "item reports or exports not yet finished in the case: {}",
                            active.len()
                        )
                    }),
                ])
                .collect(),
            // The size comes first: --allow-concurrent does not cover it.
            blocked: size_block.or(concurrent),
        })?;
        // A run held to a digest already has its name and digest.
        Ok(Planned::Write(if self.flags.expect_digest.is_none() {
            plan.with_reuse_hint(if self.flags.name.is_some() {
                ReuseName::Given
            } else {
                ReuseName::Rendered
            })
        } else {
            plan
        }))
    }

    fn expected_digest(&self) -> Option<&str> {
        self.flags.expect_digest.as_deref()
    }

    /// The search again, by its id, as in preflight, and its latest
    /// estimate: each must be the one the plan showed.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let (Some((case, search, _)), Some(shown), Some(guard)) =
            (self.planned, self.shown.clone(), self.guard.clone())
        else {
            return Err(PurviewError::message(format!(
                "{} was approved without a plan",
                self.flags.collect.command()
            )));
        };
        let changed = |what: &str| {
            PurviewError::SearchChanged(format!(
                "search {search} changed after the plan was shown ({what}); nothing was sent. Run \
                 the command again to see a new plan"
            ))
        };
        let generic_reason = self
            .flags
            .allow_generic
            .then_some(self.flags.reason.as_deref())
            .flatten();
        let again = check_search(
            preflight.graph,
            &CaseKey::Id(case),
            &SearchKey::Id(search),
            &guard,
            generic_reason,
            preflight.log,
        )
        .await
        .map_err(|error| {
            error.context(format!(
                "reading search {search} again after approval; nothing was sent"
            ))
        })?;
        if again.search.id != search || again.query != shown.query {
            return Err(changed("its query is not the one shown"));
        }
        if again.narrowed != shown.narrowed {
            return Err(changed("the guard's verdict is not the one shown"));
        }
        if again.sources != shown.sources {
            return Err(changed("its sources are not the ones shown"));
        }
        let basis = latest_estimate(preflight.graph, case, &again.search, preflight.log)
            .await
            .map_err(|error| {
                error.context(format!(
                    "reading the latest estimate of search {search} again after approval; \
                     nothing was sent"
                ))
            })?;
        let limit = self.volume.unwrap_or_default().max_export_size;
        if let (Some(blocked), _, _) = size_check(&basis, limit, self.flags.allow_large, search) {
            return Err(blocked.error());
        }
        // Another estimate, or the same one with another size, status or
        // verdict, is not the plan that was approved.
        if basis != shown.basis {
            return Err(changed("its latest estimate is not the one shown"));
        }
        if !self.flags.allow_concurrent {
            let active = active_operations(preflight.graph, case, &EXPORT_ACTIONS, preflight.log)
                .await
                .map_err(|error| {
                    error.context(format!(
                        "listing the operations of case {case} again after approval; \
                             nothing was sent"
                    ))
                })?;
            if !active.is_empty() {
                return Err(PurviewError::ConcurrentOperation(format!(
                    "an item report or export of case {case} was started after the plan was \
                     shown and may be a duplicate ({}); nothing was sent. Pass \
                     --allow-concurrent to start another",
                    active
                        .iter()
                        .map(Active::describe)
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
        let (Some((case, _, _)), Some(shown)) = (self.planned, self.shown.clone()) else {
            return Err(PurviewError::message(format!(
                "{} was applied without a plan",
                self.flags.collect.command()
            )));
        };
        let collect = self.flags.collect;
        let run = ActionRun {
            label: collect.label(),
            noun: match collect {
                Collect::Report => "an item report",
                Collect::Export => "an export",
            },
            action: match collect {
                Collect::Report => "exportReport",
                Collect::Export => "exportResult",
            },
            evidence_of: EvidenceOf::Report,
            list_hint: match collect {
                Collect::Report => "--action report --resolve",
                Collect::Export => "--action export --resolve",
            },
            no_wait: self.flags.no_wait,
            no_download: self.flags.no_download,
            timing: self.flags.timing,
            out: self.flags.out.clone(),
            limits: self.limits,
            gate: self.gate.clone(),
        };
        let mut finished = match run.after_send(after, response, case).await? {
            Sent::Produced(produced) => return Ok(Applied::Produced(produced)),
            Sent::Submitted(operation) => {
                return Ok(Applied::result(json!({
                    "operationId": operation.to_string(),
                    "operationStatus": Value::Null,
                    "collection": Collection::Unchecked.as_str(),
                    "displayName": shown.display_name,
                    "teamsContext": shown.teams_context,
                    "resume": resume_check(after, case, &operation),
                })))
            }
            Sent::Finished(finished) => finished,
        };
        finished.finish(
            &mut after.session.env.stderr,
            self.flags.no_download,
            self.flags.strict,
        );
        let mut result = json!({
                "operationId": finished.operation.to_string(),
                "operationStatus": finished.record.status.as_str(),
                "collection": finished.collection.as_str(),
                "displayName": shown.display_name,
                "teamsContext": shown.teams_context,
                "estimateId": shown.basis.operation(),
                "locationsWithHits": finished
                    .evidence
                    .as_ref()
                    .and_then(|files| files.locations.as_ref())
                    // Rows with a count above zero, as estimate and parse
                    // count them; unknown without a Count column.
                    .filter(|locations| !locations.missing_columns.contains(&"Count"))
                    .map(|locations| {
                        locations
                            .rows
                            .iter()
                            .filter(|row| row.count.is_some_and(|count| count > 0))
                            .count()
                    }),
                "failedLocations": finished
                    .evidence
                    .as_ref()
                    .map(|files| files.failed_locations_of(EvidenceOf::Report)),
                "files": finished.files,
        });
        if let Some(items) = finished.items.take() {
            result["items"] = items;
        }
        let mut reasons = std::mem::take(&mut finished.reasons);
        if self.flags.profile {
            let (profile, reason) = self.profile_of(&finished, &mut after.session.env.stderr);
            result["profile"] = profile;
            reasons.extend(reason);
        }
        Ok(Applied::Result { result, reasons })
    }

    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some((case, _, since)) = self.planned else {
            return Ok(Reconciled::default());
        };
        let (found, incomplete, failure) = started_since(
            preflight.graph,
            case,
            &EXPORT_ACTIONS,
            since,
            preflight.account,
            preflight.log,
        )
        .await?;
        // The list shows reports and exports alike, so each candidate is
        // read on its own, up to a limit, for its true action.
        let mut candidates = Vec::new();
        let mut unresolved = 0usize;
        for (index, operation) in found.iter().enumerate() {
            let kind = match OperationId::parse(&operation.id) {
                Some(id) if index < RESOLVE_AT_MOST => {
                    let route = ReadRoute::Operation(case, id);
                    preflight
                        .graph
                        .get(&route, &Query::new(), preflight.log)
                        .await
                        .ok()
                        // Only an answer about the operation asked for
                        // names its action.
                        .and_then(|body| crate::poll::checked(body, &route).ok())
                        .map(|record| record.action(Source::Single))
                }
                _ => None,
            };
            let label = match kind {
                Some(Action::ExportReport) => "item report",
                Some(Action::ExportResult) => "export",
                _ => {
                    unresolved += 1;
                    "report or export"
                }
            };
            candidates.push(format!("{label} {} in case {case}", operation.describe()));
        }
        let mut notes = Vec::new();
        if candidates.is_empty() {
            notes.push(format!(
                "No item report or export started since the request was listed; Purview may not \
                 list a new operation at once, so run 'purview operation list {case} --action \
                 {} --resolve' again before running the command again",
                self.flags.collect.label()
            ));
        }
        if unresolved > 0 {
            notes.push(format!(
                "{unresolved} candidate{} could not be read on {} own, so {} shown as \"report or \
                 export\"",
                if unresolved == 1 { "" } else { "s" },
                if unresolved == 1 { "its" } else { "their" },
                if unresolved == 1 { "it is" } else { "they are" },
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

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = "00000000-0000-4000-8000-000000000002";
    const GIB: u64 = 1 << 30;

    fn search() -> SearchId {
        SearchId::parse(SEARCH).unwrap()
    }

    fn sized(size: u64, partial: bool) -> Basis {
        Basis::Sized {
            operation: "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001".into(),
            items: Some(120),
            size,
            partial,
        }
    }

    #[test]
    fn a_size_above_the_limit_blocks_and_one_equal_to_it_does_not() {
        let (blocked, warning, line) =
            size_check(&sized(10 * GIB + 1, false), 10 * GIB, false, search());
        assert!(matches!(blocked, Some(Blocked::TooLarge(_))), "{blocked:?}");
        assert!(warning.is_none());
        assert!(line.contains("over volume.max_export_size"), "{line}");
        let (blocked, warning, line) =
            size_check(&sized(10 * GIB, false), 10 * GIB, false, search());
        assert!(blocked.is_none() && warning.is_none(), "{blocked:?}");
        assert!(line.contains("within"), "{line}");
    }

    #[test]
    fn allow_large_turns_each_block_into_a_warning() {
        for basis in [
            sized(11 * GIB, false),
            sized(GIB, true),
            Basis::Unknown {
                operation: None,
                why: "Graph found no estimate of the search (HTTP 404)".into(),
            },
        ] {
            let (blocked, _, _) = size_check(&basis, 10 * GIB, false, search());
            assert!(blocked.is_some(), "{basis:?}");
            let (blocked, warning, _) = size_check(&basis, 10 * GIB, true, search());
            assert!(blocked.is_none(), "{basis:?}");
            assert!(warning.unwrap().starts_with("VOLUME:"), "{basis:?}");
        }
    }

    #[test]
    fn a_partial_estimate_below_the_limit_is_unchecked_and_above_it_too_large() {
        let (blocked, _, _) = size_check(&sized(GIB, true), 10 * GIB, false, search());
        assert!(
            matches!(blocked, Some(Blocked::VolumeUnchecked(_))),
            "{blocked:?}"
        );
        let (blocked, _, _) = size_check(&sized(11 * GIB, true), 10 * GIB, false, search());
        let Some(Blocked::TooLarge(message)) = blocked else {
            panic!("{blocked:?}");
        };
        assert!(message.contains("at least"), "{message}");
    }

    #[test]
    fn the_row_warning_gives_the_range_from_the_estimate() {
        let text = row_warning(&sized(GIB, false), true);
        assert!(text.contains("counted 120 items"), "{text}");
        assert!(text.contains("1,200 to 4,440 rows"), "{text}");
        let text = row_warning(
            &Basis::Unknown {
                operation: None,
                why: String::new(),
            },
            true,
        );
        assert!(!text.contains("counted"), "{text}");
    }
}

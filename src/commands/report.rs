//! `purview report <case> <search>` and `purview export create <case>
//! <search>` (`docs/SPEC.md` section 3.5).
//!
//! Preflight is the action preflight of section 6.4, the concurrency check
//! of section 6.7 and the size limit of section 6.9, against the search's
//! latest estimate. After approval, one `POST …/exportReport` or
//! `…/exportResult`; then, unless `--no-wait`, the operation is polled to
//! its end, and, unless `--no-download`, its files are downloaded and the
//! report's `Locations` file read for the collection check. An export's
//! report is its `Reports-…zip` part; its `Items.*.zip` and `PSTs.*.zip`
//! parts are item content, downloaded and never read here. With `--format
//! pst` and one of `ExportExtras` only the report part is downloaded
//! (`ItemsGate::report_only_because`). `report --profile` then reads the
//! report's items for `report::profile`.

use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::action::{
    check_search, list_operations, resume_check, started_since, ActionRun, Active, Checked,
    ExportEcho, Finished, ItemsGate, Sent, EXPORT_ACTIONS,
};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, WriteResponse};
use crate::kql::GuardConfig;
use crate::model::requests::{
    ExportExtras, ExportFormat, ExportOptions, ExportReportRequest, ExportResultRequest,
    PartiallyIndexed, ResponsiveLocations, SearchHits, TeamsConversations,
};
use crate::model::valid::{CaseKey, SearchKey, SearchRef};
use crate::model::wire::{option_set, Action, OperationRecord, OperationStatus, Source};
use crate::naming::{Naming, Values};
use crate::poll::Timing;
use crate::report::estimate::Collection;
use crate::report::volume::{
    factor_text, grouped, scaled, scaled_exact, size_text, size_texts, VolumeLimits, VolumeUse,
};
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
/// The plan's warning for `export create --format pst` (`docs/SPEC.md`
/// section 3.5).
const PST_WARNING: &str = "Mail is delivered as .pst files in PSTs.* parts. export index \
                           lists what they hold, export read reads it and export attachment \
                           writes an attachment out.";
/// The plan's warning for `export create --include-partially-indexed`
/// (`docs/SPEC.md` section 3.5).
const PARTIALLY_INDEXED_WARNING: &str =
    "The export asks for partially indexed items too (exportCriteria \
     searchHits,partiallyIndexed), which need not match the query or its dates: in one live \
     check they added about one item for every four found, none within the query's dates, and \
     made the export about seven times its estimate. With --advanced-indexing the same export \
     held only what the query found.";
/// The same under `--advanced-indexing`.
const PARTIALLY_INDEXED_ADVANCED_WARNING: &str =
    "The export asks for partially indexed items too (exportCriteria \
     searchHits,partiallyIndexed), which Purview indexes further first. In one live check it \
     then held only what the query found; without --advanced-indexing it held many items \
     outside the query's dates.";
/// The plan's warning under `--advanced-indexing`: Graph is documented to
/// return `advancedIndexing` and `includeReport` on a read only with `Prefer:
/// include-unknown-enum-members`, which the tool does not send. It returned
/// both without it (Observed, PR 9.8), but if it did not, the two would read
/// as one `unknownFutureValue` that cannot show whether advanced indexing ran.
const ADVANCED_INDEXING_WARNING: &str =
    "Graph may not show advancedIndexing when the export is read back (Docs: it needs a Prefer \
     header this tool does not send; in one live check it was shown). If it does not, the \
     export's options are unverified, and a command that waits for the export does not download \
     its items parts: it exits 4 and names the 'purview download' command for them.";
/// The plan's warning when the default item limit applies to an export of
/// partially indexed items (Derived: the limit is set from the estimate's
/// `indexedItemCount`, which does not count them).
const LOW_DEFAULT_WARNING: &str =
    "The default item limit is set from the latest estimate's indexedItemCount, which does not \
     count partially indexed items, so it may be low and leave the items parts not downloaded; \
     --max-items replaces it.";
/// The plan's warning for the options of `ExportExtras`.
const EXTRAS_WARNING: &str =
    "Graph is documented to show only some options when an export is read back. Once the export \
     has succeeded, optionsEcho in the result of a run that waits for it says whether they could \
     be confirmed; if not, the parts beyond the report stay in Purview.";
/// The plan's warning under `--cloud-attachments`: linked files are not in
/// Graph's estimate (Observed, issue #15).
const CLOUD_ATTACHMENTS_WARNING: &str =
    "The files that messages link to are not in the estimate, so the size compared with \
     volume.max_export_size leaves them out: one user's exports came out 1.2 to 2.5 times their estimate.";
/// Why a PST export with one of `ExportExtras` downloads its report part only.
const REPORT_ONLY: &str =
    "--format pst with these additionalOptions downloads the report part only, until such an \
     export made by this tool has been observed";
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
    /// `--max-items` and `--max-size`, which `export create` alone has;
    /// `cli` refuses both with `--format pst` and one of `ExportExtras`.
    pub max_items: Option<u64>,
    pub max_size: Option<u64>,
    /// `--format`, which `export create` alone has; `msg` for `report`.
    pub format: ExportFormat,
    /// `--include-partially-indexed` and `--advanced-indexing`, which
    /// `export create` alone has; `Excluded` for `report`.
    pub partially_indexed: PartiallyIndexed,
    /// `--html-transcripts` to `--split-by-location`, which `export create`
    /// alone has; none for `report`.
    pub extras: ExportExtras,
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
    /// The ids of the case's operations as last listed before the request.
    existed: Vec<String>,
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
    fn profile_of_checked(
        &self,
        finished: &Finished,
        faults: Option<&crate::download::DownloadFaults>,
        log: &mut (dyn std::io::Write + Send),
    ) -> (Value, Option<Value>) {
        if let (Some(hook), Some(path)) = (
            faults.and_then(|faults| faults.before_profile.as_ref()),
            &finished.evidence_path,
        ) {
            hook(path);
        }
        let (profile, reason) = self.profile_of(finished, log);
        // The report is reopened by path, so the profile stands only for
        // the bytes verified.
        let unchanged = match (&finished.evidence_path, &finished.evidence_digest) {
            (Some(path), Some((bytes, sha256))) => crate::download::digest_file(path)
                .is_ok_and(|(read, digest)| read == *bytes && digest == *sha256),
            _ => true,
        };
        if reason.is_none() && !unchanged {
            return (
                Value::Null,
                Some(json!({
                    "code": "ProfileUnavailable",
                    "message": format!(
                        "the report's profile could not be made: {}",
                        super::action::CHANGED_AFTER_VERIFIED
                    ),
                })),
            );
        }
        (profile, reason)
    }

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
            existed: Vec::new(),
            shown: None,
            gate: None,
        }
    }

    fn teams_context(&self) -> bool {
        self.flags.teams_context
    }

    /// Whether the export asks for partially indexed items, so that the
    /// size compared adds the estimate's `unindexedItemsSize`.
    fn unindexed(&self) -> bool {
        self.flags.collect == Collect::Export && self.flags.partially_indexed.included()
    }

    /// An export's `exportCriteria` and `additionalOptions`.
    fn export_options(&self) -> ExportOptions {
        ExportOptions {
            teams_context: self.teams_context(),
            partially_indexed: self.flags.partially_indexed,
            extras: self.flags.extras,
        }
    }

    fn is_pst(&self) -> bool {
        self.flags.collect == Collect::Export && self.flags.format == ExportFormat::Pst
    }

    fn has_extras(&self) -> bool {
        self.flags.collect == Collect::Export && self.flags.extras.any()
    }

    /// Whether only the export's report part may be downloaded: `export
    /// create --format pst` with one of `ExportExtras`, until such an
    /// export made by the tool is observed. Each was observed without the
    /// other (`docs/SPEC.md` sections 3.5 and 4.13).
    fn report_only(&self) -> bool {
        self.is_pst() && self.has_extras()
    }

    /// The size factor for this run's export settings and `query`.
    fn size_factor(&self, query: &str) -> SizeFactor {
        SizeFactor::of(
            self.volume.unwrap_or_default(),
            self.teams_context(),
            super::action::excludes_teams(query),
        )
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
        /// Asked for with its partially indexed items, which it did not
        /// count: its size is at least this.
        uncounted: bool,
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
/// With `unindexed` (`review-set add --include-partially-indexed`) the size
/// is `indexedItemsSize` plus `unindexedItemsSize`, both properties of an
/// estimate (Docs). A missing one leaves no size to compare, and with a 0
/// from an estimate that did not count them the size is a lower bound.
pub(crate) async fn latest_estimate(
    graph: &GraphClient,
    case: CaseId,
    search: &SearchRef,
    unindexed: bool,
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
    let Some(indexed) = detail.indexed_items_size else {
        return Ok(unknown(
            Some(operation),
            "its latest estimate has no indexedItemsSize".into(),
        ));
    };
    // An estimate counts them only when asked to (Docs); one that was not
    // gives 0 (Observed), as the estimates of this tool do.
    let uncounted = unindexed
        && detail.unindexed_items_size == Some(0)
        && !option_set(record.raw.get("statisticsOptions"))
            .is_some_and(|options| options.contains("includeUnindexedStats"));
    let size =
        if unindexed {
            match detail
                .unindexed_items_size
                .map(|extra| indexed.checked_add(extra))
            {
                Some(Some(size)) => size,
                Some(None) => {
                    return Ok(unknown(
                        Some(operation),
                        "its latest estimate's indexedItemsSize and unindexedItemsSize add up to \
                     more than can be compared"
                            .into(),
                    ))
                }
                None => return Ok(unknown(
                    Some(operation),
                    "its latest estimate has no unindexedItemsSize, which the size of partially \
                     indexed items needs"
                        .into(),
                )),
            }
        } else {
            indexed
        };
    Ok(Basis::Sized {
        operation,
        items: detail.indexed_item_count,
        size,
        partial,
        uncounted,
    })
}

/// What the size limit multiplies the estimate's size by before comparing
/// it with `volume.max_export_size`, for the export settings of this run
/// (`docs/SPEC.md` section 6.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SizeFactor {
    /// In thousandths, as `VolumeLimits` keeps it.
    pub thousandths: u64,
    /// The key under `volume` that set it; `None` when the factor is 1.
    pub setting: Option<&'static str>,
    /// Why the factor is 1, when `setting` is `None`.
    pub unscaled: &'static str,
}

impl SizeFactor {
    /// 1 when no export setting scales the size.
    pub const NONE: Self = Self {
        thousandths: 1_000,
        setting: None,
        unscaled: "no export setting scales it",
    };

    /// The factor for a run with Teams context on or off: Teams context
    /// scales the size only when the query can match Teams items
    /// (`excludes_teams` false), the condition under which the plan says
    /// it adds nothing. None exists for `--cloud-attachments`, and
    /// the plan warns of that.
    pub fn of(volume: VolumeLimits, teams_context: bool, excludes_teams: bool) -> Self {
        match (teams_context, excludes_teams) {
            (true, false) => Self {
                thousandths: volume.size_factor_teams_context,
                setting: Some("size_factor_teams_context"),
                unscaled: "",
            },
            (true, true) => Self {
                unscaled: "the query cannot match Teams items",
                ..Self::NONE
            },
            (false, _) => Self::NONE,
        }
    }

    /// `4`, `2.5`.
    pub fn text(self) -> String {
        factor_text(self.thousandths)
    }

    /// `times 4 for Teams context (volume.size_factor_teams_context)`.
    fn phrase(self) -> String {
        match self.setting {
            Some(setting) => format!("times {} for Teams context (volume.{setting})", self.text()),
            None => format!("times 1, as {}", self.unscaled),
        }
    }

    /// The factor as a JSON number.
    pub fn to_json(self) -> Value {
        json!(self.thousandths as f64 / 1000.0)
    }
}

/// The size limit's verdict: a block without `--allow-large`, a warning
/// with it, and a line for the plan's preflight. The estimate's size is
/// multiplied by `factor` before it is compared.
pub(crate) fn size_check(
    basis: &Basis,
    limit: u64,
    factor: SizeFactor,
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
            uncounted,
            ..
        } if scaled_exact(*size, factor.thousandths) > u128::from(limit) => {
            let at_least = match *partial || *uncounted {
                true => "at least ",
                false => "",
            };
            // Rounded alike, the two would read as equal. A scaled size past
            // u64 is shown as more than the largest, never as that value.
            let (scaled_shown, limit_text) =
                match u64::try_from(scaled_exact(*size, factor.thousandths)) {
                    Ok(scaled_size) => {
                        let (shown, limit_text) = size_texts(scaled_size, limit);
                        (format!("{at_least}{shown}"), limit_text)
                    }
                    Err(_) => (beyond_u64(), size_text(limit)),
                };
            let found = match factor.setting {
                None => format!("{scaled_shown} of items"),
                Some(setting) => format!(
                    "{at_least}{} of items, {scaled_shown} when multiplied by {} for \
                     Teams context (volume.{setting})",
                    size_text(*size),
                    factor.text()
                ),
            };
            let message = format!(
                "the latest estimate of search {search} ({operation}) found {found}, more than \
                 volume.max_export_size ({limit_text}), and a report or export collects more \
                 than the estimate counts; nothing was sent. Narrow the query, or pass \
                 --allow-large --reason to collect it anyway"
            );
            let line = format!(
                "size: the latest estimate {operation} found {at_least}{}; {}: {scaled_shown}, \
                 over volume.max_export_size ({limit_text})",
                size_text(*size),
                factor.phrase()
            );
            if allow_large {
                (
                    None,
                    Some(format!(
                        "VOLUME: the latest estimate found {found}, over volume.max_export_size \
                         ({limit_text}); --allow-large overrides it"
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
            uncounted: true,
            partial,
            ..
        } => {
            // Another estimate of this tool would not count them either.
            let partly = match partial {
                true => "only partly succeeded and ",
                false => "",
            };
            let why = format!(
                "its latest estimate ({operation}) {partly}did not count partially indexed items, as \
                 this tool's estimates do not, so its {} is a lower bound",
                size_text(*size)
            );
            let on = match partial {
                true => format!("leave out --include-partially-indexed and {rerun}"),
                false => "leave out --include-partially-indexed, or pass --allow-large --reason \
                          to collect them anyway"
                    .to_owned(),
            };
            unknown_verdict(&why, &limit_text, &on, allow_large, search)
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
                 bound; {}: at least {}",
                size_text(*size),
                factor.phrase(),
                scaled_text(*size, factor.thousandths)
            );
            unknown_verdict(&why, &limit_text, &rerun, allow_large, search)
        }
        Basis::Sized {
            operation, size, ..
        } => {
            let (scaled_shown, limit_text) = size_texts(scaled(*size, factor.thousandths), limit);
            (
                None,
                None,
                format!(
                    "size: the latest estimate {operation} found {}; {}: {scaled_shown}, within \
                     volume.max_export_size ({limit_text})",
                    size_text(*size),
                    factor.phrase()
                ),
            )
        }
        Basis::Unknown { why, .. } => {
            unknown_verdict(why, &limit_text, &rerun, allow_large, search)
        }
    }
}

/// The text of a scaled size too large for a u64.
fn beyond_u64() -> String {
    format!("more than {}", size_text(u64::MAX))
}

/// A scaled size as text, or `beyond_u64` past a u64.
fn scaled_text(bytes: u64, thousandths: u64) -> String {
    u64::try_from(scaled_exact(bytes, thousandths)).map_or_else(|_| beyond_u64(), size_text)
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

/// `size` in an export's result: the latest estimate's indexed size (with
/// `--include-partially-indexed`, plus its `unindexedItemsSize`), the
/// factor the plan scaled it by and the scaled size, and, once every items
/// part was downloaded, their total bytes and its ratio to the estimate,
/// so that the factors can be tuned (`docs/SPEC.md` section 3.5). The
/// ratio needs an estimate that succeeded in full with a size above zero:
/// the size of a partial success, or of one that did not count the
/// partially indexed items asked for, is a lower bound.
fn export_size(basis: &Basis, factor: SizeFactor, complete: bool, files: &[Value]) -> Value {
    let (estimated, partial, uncounted) = match basis {
        Basis::Sized {
            size,
            partial,
            uncounted,
            ..
        } => (Some(*size), *partial, *uncounted),
        Basis::Unknown { .. } => (None, false, false),
    };
    let downloaded = complete.then(|| {
        files
            .iter()
            .filter(|file| {
                file["fileName"]
                    .as_str()
                    .is_some_and(super::action::beyond_report)
            })
            .filter_map(|file| file["size"].as_u64())
            .fold(0u64, u64::saturating_add)
    });
    let ratio = match (downloaded, estimated) {
        (Some(downloaded), Some(estimated)) if estimated > 0 && !partial && !uncounted => {
            Some(hundredths(downloaded, estimated) as f64 / 100.0)
        }
        _ => None,
    };
    json!({
        "estimatedSize": estimated,
        "estimatePartial": estimated.map(|_| partial),
        "sizeFactor": factor.to_json(),
        // `null` when the scaled size does not fit a u64; the comparison
        // in `size_check` is exact either way.
        "scaledEstimate": estimated
            .and_then(|size| u64::try_from(scaled_exact(size, factor.thousandths)).ok()),
        "downloadedSize": downloaded,
        "ratio": ratio,
    })
}

/// `value / of` in hundredths, rounded half up, in integers so that a tie
/// such as 1,015 / 1,000 rounds to 102 and not to a float's 101.
fn hundredths(value: u64, of: u64) -> u128 {
    let (value, of) = (u128::from(value), u128::from(of));
    (value * 200 + of) / (of * 2)
}

/// Whether every file `record` lists has a name and was downloaded in this
/// run, so that the items parts' total is the export's whole. An entry
/// that is not an object, or has no name, cannot be shown downloaded.
fn every_file_downloaded(record: &OperationRecord, files: &[Value]) -> bool {
    let listed = record
        .detail()
        .map(|detail| detail.files().to_vec())
        .unwrap_or_default();
    let entries = record
        .raw
        .get("exportFileMetadata")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    entries == listed.len()
        && listed.iter().all(|file| {
            file.file_name.as_deref().is_some_and(|name| {
                !name.is_empty()
                    && files
                        .iter()
                        .any(|done| done["fileName"].as_str() == Some(name))
            })
        })
}

/// The stderr line for `size`, once the items parts were downloaded.
/// `unindexed` says that the estimate's size includes its partially
/// indexed items (`--include-partially-indexed`), and `uncounted` that it
/// did not count them.
fn size_line(
    operation: &OperationId,
    size: &Value,
    unindexed: bool,
    uncounted: bool,
) -> Option<String> {
    let what = if unindexed && !uncounted {
        "indexed and partially indexed size"
    } else {
        "indexed size"
    };
    let downloaded = size["downloadedSize"].as_u64()?;
    let factor = size["sizeFactor"].as_f64().unwrap_or(1.0);
    let compared = match (size["estimatedSize"].as_u64(), size["ratio"].as_f64()) {
        (Some(estimated), Some(ratio)) => format!(
            ", {ratio} times the latest estimate's {what} ({}); the plan scaled the estimate \
             by {factor}",
            size_text(estimated)
        ),
        (Some(estimated), None) if size["estimatePartial"] == true => format!(
            "; the latest estimate only partly succeeded, so its {what} ({}) is a lower bound \
             and no ratio is given",
            size_text(estimated)
        ),
        (Some(estimated), None) if uncounted => format!(
            "; the latest estimate did not count partially indexed items, so its {what} ({}) is \
             a lower bound and no ratio is given",
            size_text(estimated)
        ),
        _ => "; the latest estimate gave no size above zero to compare it with".into(),
    };
    Some(format!(
        "notice: export {operation}: its items parts total {}{compared}",
        size_text(downloaded)
    ))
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
        report_only: false,
    }
}

/// What an export plan's warnings need to know about the run.
#[derive(Debug, Clone, Copy)]
struct ExportRun {
    /// The Teams context choice.
    teams_context: bool,
    /// As for `row_warning`.
    growth: bool,
    /// This export's content parts are never downloaded by the command
    /// (`Report::report_only`), so the content download is a later `purview
    /// download`.
    report_only: bool,
    /// This run downloads the report part (not under `--no-download` or
    /// `--no-wait`).
    downloads: bool,
    /// The estimate's size includes its partially indexed items
    /// (`--include-partially-indexed`), while its count does not.
    unindexed: bool,
}

/// The warnings of an export's plan (`docs/SPEC.md` section 3.5): the
/// estimate undercounts, and the download is large and holds content.
fn export_warnings(basis: &Basis, run: ExportRun) -> Vec<String> {
    let ExportRun {
        teams_context,
        growth,
        report_only,
        downloads,
        unindexed,
    } = run;
    let counted = match basis {
        Basis::Sized {
            items: Some(items),
            size,
            uncounted: false,
            ..
        } if unindexed => format!(
            "; the latest estimate counted {} indexed items ({} with its partially indexed items)",
            grouped(*items),
            size_text(*size)
        ),
        Basis::Sized {
            items: Some(items),
            size,
            ..
        } => format!(
            "; the latest estimate counted {} items ({})",
            grouped(*items),
            size_text(*size)
        ),
        Basis::Sized {
            size,
            uncounted: false,
            ..
        } if unindexed => format!(
            "; the latest estimate found {} with its partially indexed items",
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
    let later = "a later 'purview download' of the parts beyond the report is large and holds \
                 message bodies and attachments: keep it in the data directory and remove it \
                 when the work is done";
    let download = if report_only && downloads {
        format!("this run downloads the report part only; {later}")
    } else if report_only {
        later.to_owned()
    } else {
        "the download is large, on the order of a few hundred kilobytes per item in one run, \
         and holds message bodies and attachments: keep it in the data directory and remove it \
         when the work is done"
            .to_owned()
    };
    vec![
        format!("an export can hold many times the items the estimate counts: {ratio}{counted}"),
        download,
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
        // The description quotes --reason and each --agreed-term; checked
        // whole, as sent, before sign-in.
        if let Some(description) = self.description() {
            super::check_sent_text(
                "the description built from --reason and --agreed-term",
                &description,
            )?;
        }
        Ok(())
    }

    fn downloads(&self) -> bool {
        !self.flags.no_download && !self.flags.no_wait
    }

    fn volume_use(&self) -> VolumeUse {
        // The ratio is read only when it sets the item limit, which a
        // report-only export never has.
        match self.flags.collect {
            Collect::Export
                if self.downloads() && self.flags.max_items.is_none() && !self.report_only() =>
            {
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
                let (active, listed) =
                    list_operations(preflight.graph, case, &EXPORT_ACTIONS, preflight.log).await?;
                self.existed.extend(listed);
                active
            }
        };
        let basis = latest_estimate(
            preflight.graph,
            case,
            &search,
            self.unindexed(),
            preflight.log,
        )
        .await?;
        let limit = self.volume.unwrap_or_default().max_export_size;
        let (size_block, size_warning, size_line) = size_check(
            &basis,
            limit,
            self.size_factor(&query),
            self.flags.allow_large,
            search.id,
        );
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
                    case_short: None,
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
        warnings.extend(super::action::copilot_warning_in(
            &query,
            self.report_only(),
        ));
        warnings.extend(crate::kql::guard::participants_warning(&query, &guard));
        warnings.extend(crate::kql::guard::near_lines_of(&query));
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
            Collect::Export => warnings.extend(export_warnings(
                &basis,
                ExportRun {
                    teams_context,
                    growth,
                    report_only: self.report_only(),
                    downloads: self.downloads(),
                    unindexed: self.unindexed(),
                },
            )),
        }
        if self.is_pst() {
            warnings.push(PST_WARNING.into());
        }
        if self.has_extras() {
            let options = self.flags.extras.values().join(", ");
            warnings.push(format!("The export asks for {options}. {EXTRAS_WARNING}"));
        }
        if self.has_extras() && self.flags.extras.cloud_attachments {
            warnings.push(CLOUD_ATTACHMENTS_WARNING.into());
        }
        if self.unindexed() {
            let advanced = PartiallyIndexed::WithAdvancedIndexing;
            warnings.push(match self.flags.partially_indexed == advanced {
                true => PARTIALLY_INDEXED_ADVANCED_WARNING.into(),
                false => PARTIALLY_INDEXED_WARNING.into(),
            });
        }
        if self.flags.collect == Collect::Export
            && self.flags.partially_indexed == PartiallyIndexed::WithAdvancedIndexing
        {
            warnings.push(ADVANCED_INDEXING_WARNING.into());
        }
        warnings.push(EXPIRY_WARNING.into());
        let report_only = self.report_only();
        self.gate = (collect == Collect::Export && self.downloads()).then(|| {
            if report_only {
                return ItemsGate::report_only_because(REPORT_ONLY);
            }
            items_gate(
                &basis,
                self.flags.max_items,
                self.flags.max_size,
                self.volume
                    .unwrap_or_default()
                    .export_items_per_estimated_item,
            )
        });
        // The default item limit counts indexed items only (Derived).
        if self.unindexed() && self.gate.is_some() && !report_only && self.flags.max_items.is_none()
        {
            warnings.push(LOW_DEFAULT_WARNING.into());
        }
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
                    options: self.export_options(),
                    export_location: ResponsiveLocations,
                    export_format: self.flags.format,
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
                     attachments{}, and the item report beside them.",
                    search.id,
                    checked.scope_text(),
                    if self.is_pst() {
                        ": mail as .pst files in PSTs.* parts"
                    } else if self.flags.extras.html_transcripts {
                        ", as .msg files (Teams conversations asked for as HTML transcripts, \
                         documents in their own format)"
                    } else {
                        ", as .msg files (documents in their own format)"
                    }
                )];
                if self.downloads() && self.report_only() {
                    effects.push(
                        "Downloads the export's report part only, into the directory the result \
                         names; its other parts stay in Purview until 'purview \
                         download' fetches them."
                            .into(),
                    );
                } else if self.downloads() {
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
                "Teams context: on (additionalOptions teamsAndYammerConversations)".to_owned()
            }
            (Collect::Report, false) => "Teams context: off (no additionalOptions)".to_owned(),
            (Collect::Export, on) => format!(
                "Teams context: {} (additionalOptions {})",
                if on { "on" } else { "off" },
                self.export_options().additional()
            ),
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
                .chain(
                    self.is_pst()
                        .then(|| Value::String("export format: pst (exportFormat pst)".into())),
                )
                .chain(self.unindexed().then(|| {
                    let options = self.export_options();
                    Value::String(format!(
                        "partially indexed items: included (exportCriteria {}; additionalOptions \
                         {}; exportLocation responsiveLocations); the size compared is the \
                         latest estimate's indexedItemsSize plus unindexedItemsSize",
                        options.criteria(),
                        options.additional()
                    ))
                }))
                .chain([
                    Value::String(teams_line),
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
        let basis = latest_estimate(
            preflight.graph,
            case,
            &again.search,
            self.unindexed(),
            preflight.log,
        )
        .await
        .map_err(|error| {
            error.context(format!(
                "reading the latest estimate of search {search} again after approval; \
                     nothing was sent"
            ))
        })?;
        let limit = self.volume.unwrap_or_default().max_export_size;
        if let (Some(blocked), _, _) = size_check(
            &basis,
            limit,
            self.size_factor(&again.query),
            self.flags.allow_large,
            search,
        ) {
            return Err(blocked.error());
        }
        // Another estimate, or the same one with another size, status or
        // verdict, is not the plan that was approved.
        if basis != shown.basis {
            return Err(changed("its latest estimate is not the one shown"));
        }
        if !self.flags.allow_concurrent {
            let (active, listed) =
                list_operations(preflight.graph, case, &EXPORT_ACTIONS, preflight.log)
                    .await
                    .map_err(|error| {
                        error.context(format!(
                            "listing the operations of case {case} again after approval; \
                             nothing was sent"
                        ))
                    })?;
            self.existed.extend(listed);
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
            evidence_of: Some(EvidenceOf::Report),
            add: None,
            set_export: None,
            existed: self.existed.clone(),
            export_format: (collect == Collect::Export).then_some(self.flags.format),
            export_echo: (self.unindexed() || self.has_extras()).then(|| {
                let options = self.export_options();
                ExportEcho {
                    criteria: options.criteria(),
                    location: ResponsiveLocations::VALUE,
                    additional: options.additional(),
                }
            }),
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
                let mut result = json!({
                    "operationId": operation.to_string(),
                    "operationStatus": Value::Null,
                    "collection": Collection::Unchecked.as_str(),
                    "displayName": shown.display_name,
                    "teamsContext": shown.teams_context,
                    "resume": resume_check(after, case, &operation),
                });
                if let Some(echo) = &run.export_echo {
                    result["sent"] = echo.sent();
                }
                return Ok(Applied::result(result));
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
        if let Some(echo) = finished.options_echo {
            result["optionsEcho"] = json!(echo.as_str());
        }
        if let Some(items) = finished.items.take() {
            let complete = items["itemsDownloaded"] == true
                && every_file_downloaded(&finished.record, &finished.files);
            let size = export_size(
                &shown.basis,
                self.size_factor(&shown.query),
                complete,
                &finished.files,
            );
            let uncounted = matches!(shown.basis, Basis::Sized { uncounted, .. } if uncounted);
            let line = size_line(&finished.operation, &size, self.unindexed(), uncounted);
            if let Some(line) = line {
                let _ = writeln!(after.session.env.stderr, "{line}");
            }
            result["items"] = items;
            result["size"] = size;
        }
        let mut reasons = std::mem::take(&mut finished.reasons);
        if self.flags.profile {
            let faults = after.download.map(|context| &context.faults);
            let (profile, reason) =
                self.profile_of_checked(&finished, faults, &mut after.session.env.stderr);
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
            uncounted: false,
        }
    }

    #[test]
    fn a_size_above_the_limit_blocks_and_one_equal_to_it_does_not() {
        let (blocked, warning, line) = size_check(
            &sized(10 * GIB + 1, false),
            10 * GIB,
            SizeFactor::NONE,
            false,
            search(),
        );
        assert!(matches!(blocked, Some(Blocked::TooLarge(_))), "{blocked:?}");
        assert!(warning.is_none());
        assert!(line.contains("over volume.max_export_size"), "{line}");
        let (blocked, warning, line) = size_check(
            &sized(10 * GIB, false),
            10 * GIB,
            SizeFactor::NONE,
            false,
            search(),
        );
        assert!(blocked.is_none() && warning.is_none(), "{blocked:?}");
        assert!(line.contains("within"), "{line}");
    }

    #[test]
    fn a_size_without_the_partially_indexed_items_is_a_lower_bound() {
        let basis = Basis::Sized {
            operation: "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001".into(),
            items: Some(120),
            size: GIB,
            partial: false,
            uncounted: true,
        };
        for (limit, too_large) in [(10 * GIB, false), (GIB / 2, true)] {
            let (blocked, _, _) = size_check(&basis, limit, SizeFactor::NONE, false, search());
            let blocked = blocked.unwrap();
            assert_eq!(matches!(blocked, Blocked::TooLarge(_)), too_large);
            assert_eq!(matches!(blocked, Blocked::VolumeUnchecked(_)), !too_large);
        }
        let files = [json!({"fileName": "Items.1.001.zip", "size": 7 * GIB})];
        let size = export_size(&basis, SizeFactor::NONE, true, &files);
        assert_eq!(size["estimatePartial"], false);
        assert_eq!(size["ratio"], Value::Null);
        let operation = OperationId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001").unwrap();
        let line = size_line(&operation, &size, true, true).unwrap();
        assert!(
            line.contains("did not count partially indexed items"),
            "{line}"
        );
        assert!(!line.contains("partly succeeded"), "{line}");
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
            let (blocked, _, _) = size_check(&basis, 10 * GIB, SizeFactor::NONE, false, search());
            assert!(blocked.is_some(), "{basis:?}");
            let (blocked, warning, _) =
                size_check(&basis, 10 * GIB, SizeFactor::NONE, true, search());
            assert!(blocked.is_none(), "{basis:?}");
            assert!(warning.unwrap().starts_with("VOLUME:"), "{basis:?}");
        }
    }

    #[test]
    fn a_partial_estimate_below_the_limit_is_unchecked_and_above_it_too_large() {
        let (blocked, _, _) = size_check(
            &sized(GIB, true),
            10 * GIB,
            SizeFactor::NONE,
            false,
            search(),
        );
        assert!(
            matches!(blocked, Some(Blocked::VolumeUnchecked(_))),
            "{blocked:?}"
        );
        let (blocked, _, _) = size_check(
            &sized(11 * GIB, true),
            10 * GIB,
            SizeFactor::NONE,
            false,
            search(),
        );
        let Some(Blocked::TooLarge(message)) = blocked else {
            panic!("{blocked:?}");
        };
        assert!(message.contains("at least"), "{message}");
    }

    #[test]
    fn the_factor_scales_the_estimate_before_the_comparison_and_is_shown() {
        let teams = SizeFactor {
            thousandths: 4_000,
            setting: Some("size_factor_teams_context"),
            unscaled: "",
        };
        // 3 GiB times 4 passes 10 GiB.
        let (blocked, _, line) =
            size_check(&sized(3 * GIB, false), 10 * GIB, teams, false, search());
        let Some(Blocked::TooLarge(message)) = blocked else {
            panic!("{blocked:?}");
        };
        assert!(
            message.contains(
                "3.0 GiB of items, 12.0 GiB when multiplied by 4 for Teams context \
                 (volume.size_factor_teams_context), more than volume.max_export_size (10.0 GiB)"
            ),
            "{message}"
        );
        assert!(
            line.contains(
                "found 3.0 GiB; times 4 for Teams context \
                 (volume.size_factor_teams_context): 12.0 GiB, over"
            ),
            "{line}"
        );
        // Without a factor the same estimate is within the limit.
        let (blocked, _, line) = size_check(
            &sized(3 * GIB, false),
            10 * GIB,
            SizeFactor::NONE,
            false,
            search(),
        );
        assert!(blocked.is_none(), "{blocked:?}");
        assert!(
            line.contains("times 1, as no export setting scales it: 3.0 GiB, within"),
            "{line}"
        );
        // Teams context on a query that cannot match Teams items adds
        // nothing, so the size is not scaled.
        let email_only = SizeFactor::of(VolumeLimits::default(), true, true);
        let (blocked, _, line) = size_check(
            &sized(3 * GIB, false),
            10 * GIB,
            email_only,
            false,
            search(),
        );
        assert!(blocked.is_none(), "{blocked:?}");
        assert!(
            line.contains("times 1, as the query cannot match Teams items: 3.0 GiB, within"),
            "{line}"
        );
        assert_eq!(
            SizeFactor::of(VolumeLimits::default(), true, false).thousandths,
            4_000
        );
        assert_eq!(
            SizeFactor::of(VolumeLimits::default(), false, false),
            SizeFactor::NONE
        );
        // 2.5 GiB times 4 is exactly the limit.
        let (blocked, _, _) = size_check(
            &sized(10 * GIB / 4, false),
            10 * GIB,
            teams,
            false,
            search(),
        );
        assert!(blocked.is_none(), "{blocked:?}");
    }

    #[test]
    fn the_export_size_gives_a_ratio_only_after_every_items_part_and_a_full_estimate() {
        let teams = SizeFactor {
            thousandths: 4_000,
            setting: Some("size_factor_teams_context"),
            unscaled: "",
        };
        let files = vec![
            json!({"fileName": "Reports-x.zip", "size": 100}),
            json!({"fileName": "Items.1.001.x.zip", "size": 3 * GIB}),
            json!({"fileName": "Items.1.002.x.zip", "size": GIB}),
        ];
        let size = export_size(&sized(2 * GIB, false), teams, true, &files);
        assert_eq!(
            size,
            json!({
                "estimatedSize": 2 * GIB,
                "estimatePartial": false,
                "sizeFactor": 4.0,
                "scaledEstimate": 8 * GIB,
                "downloadedSize": 4 * GIB,
                "ratio": 2.0,
            })
        );
        let line = size_line(
            &OperationId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001").unwrap(),
            &size,
            false,
            false,
        )
        .unwrap();
        assert!(
            line.contains(
                "its items parts total 4.0 GiB, 2 times the latest estimate's indexed \
                 size (2.0 GiB); the plan scaled the estimate by 4"
            ),
            "{line}"
        );
        let size = export_size(&sized(2 * GIB, false), teams, false, &files);
        assert_eq!(size["downloadedSize"], Value::Null);
        assert_eq!(size["ratio"], Value::Null);
        let size = export_size(&sized(2 * GIB, true), teams, true, &files);
        assert_eq!(size["downloadedSize"], 4 * GIB);
        assert_eq!(size["ratio"], Value::Null);
        let size = export_size(&sized(0, false), teams, true, &files);
        assert_eq!(size["ratio"], Value::Null);
    }

    #[test]
    fn a_scaled_size_past_u64_is_still_over_the_largest_limit() {
        let teams = SizeFactor {
            thousandths: 4_000,
            setting: Some("size_factor_teams_context"),
            unscaled: "",
        };
        let (blocked, _, line) = size_check(
            &sized(u64::MAX / 2, false),
            u64::MAX,
            teams,
            false,
            search(),
        );
        let Some(Blocked::TooLarge(message)) = blocked else {
            panic!("{blocked:?}");
        };
        let beyond = format!("more than {}", size_text(u64::MAX));
        assert!(message.contains(&beyond), "{message}");
        assert!(line.contains(&format!(": {beyond}, over")), "{line}");
        let size = export_size(&sized(u64::MAX / 2, false), teams, false, &[]);
        assert_eq!(size["scaledEstimate"], Value::Null);
        assert_eq!(size["estimatedSize"], u64::MAX / 2);
        let (blocked, _, _) = size_check(
            &sized(u64::MAX / 4, false),
            u64::MAX,
            teams,
            false,
            search(),
        );
        assert!(blocked.is_none(), "{blocked:?}");
    }

    #[test]
    fn the_ratio_rounds_half_up_in_hundredths() {
        assert_eq!(hundredths(1_015, 1_000), 102);
        assert_eq!(hundredths(1_014, 1_000), 101);
        assert_eq!(hundredths(1_005, 1_000), 101);
        assert_eq!(hundredths(2, 3), 67);
        assert_eq!(hundredths(u64::MAX, 1), u128::from(u64::MAX) * 100);
    }

    fn export_record(files: Value) -> OperationRecord {
        OperationRecord::from_value(json!({
            "@odata.type": "#microsoft.graph.security.ediscoverySearchExportOperation",
            "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
            "action": "exportResult",
            "status": "succeeded",
            "exportFileMetadata": files,
        }))
        .unwrap()
    }

    #[test]
    fn completeness_needs_every_listed_file_named_and_downloaded() {
        let done = vec![
            json!({"fileName": "Reports-x.zip", "size": 1}),
            json!({"fileName": "Items.1.001.x.zip", "size": 2}),
        ];
        let both = json!([{"fileName": "Reports-x.zip"}, {"fileName": "Items.1.001.x.zip"}]);
        assert!(every_file_downloaded(&export_record(both), &done));
        // An entry with no name, an empty name, an entry that is not an
        // object, and a listed file not downloaded each leave it unknown.
        for files in [
            json!([{"fileName": "Reports-x.zip"}, {"fileName": "Items.1.001.x.zip"}, {"size": 3}]),
            json!([{"fileName": "Reports-x.zip"}, {"fileName": ""}]),
            json!([{"fileName": "Reports-x.zip"}, {"fileName": "Items.1.001.x.zip"}, 7]),
            json!([{"fileName": "Reports-x.zip"}, {"fileName": "Items.1.002.x.zip"}]),
        ] {
            assert!(
                !every_file_downloaded(&export_record(files.clone()), &done),
                "{files}"
            );
        }
    }

    #[test]
    fn a_partial_estimate_within_the_scaled_limit_shows_the_factor_and_the_lower_bound() {
        let teams = SizeFactor {
            thousandths: 4_000,
            setting: Some("size_factor_teams_context"),
            unscaled: "",
        };
        for allow_large in [false, true] {
            let (blocked, warning, line) =
                size_check(&sized(GIB, true), 10 * GIB, teams, allow_large, search());
            assert!(
                line.contains(
                    "1.0 GiB is a lower bound; times 4 for Teams context \
                     (volume.size_factor_teams_context): at least 4.0 GiB"
                ),
                "{line}"
            );
            if allow_large {
                assert!(blocked.is_none());
                assert!(warning.unwrap().contains("at least 4.0 GiB"));
            } else {
                assert!(
                    matches!(blocked, Some(Blocked::VolumeUnchecked(_))),
                    "{blocked:?}"
                );
            }
        }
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

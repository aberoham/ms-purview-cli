//! `review-set export` (`docs/SPEC.md` section 3.5, phase 10, PR 10.3):
//! collect a copy of what a review set holds into export packages. The
//! export's report files are downloaded and listed, never read, and no
//! content part is fetched: `download` fetches those. Nothing here changes
//! a review set.

use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::action::{active_unless, started_since, ActionRun, Active, Sent, Waited};
use super::hold_write::active_case;
use super::review_set::resolve_review_set;
use super::review_set_write::{
    compare_id, creator_and_time, not_verified, readable_name, related, require_object_id, set_id,
    NotVerified, Related, SameId, ADD_ACTION, CLOCK_SKEW, RESOLVE_AT_MOST,
};
use super::{active_case_line, check_sent_text, with_marker, Produced, Session};
use crate::config::AccountRecord;
use crate::error::{PurviewError, Result};
use crate::graph::WriteResponse;
use crate::model::requests::{ExportFormat, ExportReviewSet, OriginalFiles};
use crate::model::valid::{CaseKey, CaseRef, ReviewSetKey};
use crate::model::wire::{
    OperationDetail, OperationRecord, OperationStatus, ReviewSetRecord, REVIEW_SET_EXPORT_ACTION,
};
use crate::output::{sanitize, OutputFormat};
use crate::poll::Timing;
use crate::report::estimate::Collection;
use crate::report::ReportLimits;
use crate::routes::{CaseId, OperationId, Query, ReadRoute, ReviewSetId};
use crate::safety::{
    After, Applied, Blocked, PlanText, Planned, Preflight, Reconciled, WriteCommand, WritePlan,
    WriteSettings,
};

/// The actions the duplicate check and reconciliation look at.
const EXPORT_ACTIONS: [&str; 1] = [REVIEW_SET_EXPORT_ACTION];
/// The actions Graph documents that are neither an export of nor an add to
/// a review set (`caseAction`, Docs). An unfinished operation with any
/// other action, `unknownFutureValue` among them, cannot be ruled out as
/// either, and counts as both.
const OTHER_ACTIONS: [&str; 9] = [
    "applyTags",
    "convertToPdf",
    "index",
    "estimateStatistics",
    "holdUpdate",
    "purgeData",
    "exportReport",
    "exportResult",
    "holdPolicySync",
];
/// The finished adds a plan lists; the rest are counted.
const FINISHED_SHOWN: usize = 20;

/// The fixed note on an export verified without its review set.
const UNREAD_NOTE: &str = "Graph does not show which review set an export used: its operation \
     record had no reviewSet (Observed, PR 10.0). The tool relies on the Location header of its \
     own request and on the output name echoed";

/// What the plan says of the set's content, in fixed text.
const CONTENT_UNKNOWN: &str = "what the review set holds: Graph gives no count of a review set's \
     items (Derived: none of the reads tried in PR 10.0 gave one) and does not show which review \
     set or search an add used (Derived, PR 10.0), so neither the total nor the searches added \
     are known; judge from the finished adds listed";

/// Whether `record` is a review set's export by its action.
pub(crate) fn is_set_export(record: &OperationRecord) -> bool {
    record.action.as_deref() == Some(REVIEW_SET_EXPORT_ACTION)
}

/// An export operation's `reviewSet` as `operation get` shows it: the id
/// when Graph gives one the tool accepts, else `null`, and `relationships`,
/// `read` only with an id.
pub(crate) fn shown_review_set(raw: &Value) -> (Value, &'static str) {
    match related(raw, "reviewSet", set_id) {
        Related::Id(id) => (json!(id), "read"),
        _ => (Value::Null, "unread"),
    }
}

/// The flags of `review-set export`, checked by `cli`.
#[derive(Debug, Clone)]
pub struct ExportFlags {
    pub case: CaseKey,
    pub set: ReviewSetId,
    /// `--name`, the export's `outputName`.
    pub name: String,
    pub description: Option<String>,
    /// `--format`, sent as `exportStructure`.
    pub format: ExportFormat,
    pub expect_digest: Option<String>,
    pub allow_concurrent: bool,
    pub after_running: bool,
    pub no_wait: bool,
    pub no_download: bool,
    pub timing: Timing,
    pub out: Option<PathBuf>,
}

/// The operation check of a review set's export (`docs/SPEC.md` section
/// 3.5, "The operation"), with what was sent.
#[derive(Debug, Clone)]
pub struct ExportCheck {
    set: ReviewSetId,
    name: String,
    format: ExportFormat,
    /// Five minutes before the end of the recheck: the earliest
    /// `createdDateTime` accepted.
    since: DateTime<Utc>,
}

impl ExportCheck {
    /// What was sent, for a result or a stopped run. `outputName` is a key
    /// of `output::UNTRUSTED_KEYS`, so `--wrap-untrusted` wraps the name;
    /// the other values are a validated id and fixed options.
    pub fn sent(&self) -> Value {
        json!({
            "reviewSetId": self.set.as_str(),
            "outputName": self.name,
            "exportOptions": OriginalFiles::VALUE,
            "exportStructure": self.format.as_str(),
        })
    }

    fn since_text(&self) -> String {
        // With its fraction, when it has one: the check compares the whole
        // timestamp, so a time cut to the second would name an earlier
        // limit than the one applied.
        self.since
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    }

    /// Checks `record`, already shown to be a review set's export with its
    /// detail, against what was sent: `read` or `unread` for its review
    /// set, or why it is not this export, in fixed text that repeats no
    /// name.
    pub fn verify(
        &self,
        record: &OperationRecord,
        account: &AccountRecord,
    ) -> std::result::Result<&'static str, NotVerified> {
        let Some(OperationDetail::ReviewSetExport(detail)) = record.detail() else {
            return Err(NotVerified::Differs("it has no export detail".into()));
        };
        let (mut differs, mut missing) =
            creator_and_time(record, account, self.since, &self.since_text());
        match detail.output_name.as_deref() {
            // Absent or null is missing; a value of another type is not
            // the name sent.
            None if record
                .raw
                .get("outputName")
                .is_some_and(|name| !name.is_null()) =>
            {
                differs.push("its outputName is not the one sent".to_owned());
            }
            None => missing.push("it gives no outputName".to_owned()),
            Some(name) if name != self.name => {
                differs.push("its outputName is not the one sent".to_owned());
            }
            Some(_) => {}
        }
        let relationships = match related(&record.raw, "reviewSet", set_id) {
            Related::Unread => "unread",
            Related::Id(id) => match compare_id(&id, self.set.as_str()) {
                SameId::Same => "read",
                // Not a mismatch, and not a set the tool can say it read.
                SameId::Maybe => "unread",
                SameId::Different => {
                    differs.push("it names another review set than the one sent".to_owned());
                    "unread"
                }
            },
            Related::Unusable => {
                differs.push("it names another review set than the one sent".to_owned());
                "unread"
            }
        };
        not_verified(differs, missing)?;
        Ok(relationships)
    }

    /// How a candidate of an unclear export compares with what was sent,
    /// in fixed text.
    fn mark(&self, record: Option<&OperationRecord>) -> String {
        let Some(OperationDetail::ReviewSetExport(detail)) =
            record.and_then(OperationRecord::detail)
        else {
            return "outputName not read".to_owned();
        };
        let name = match detail.output_name.as_deref() {
            Some(name) if name == self.name => "outputName matches the one sent",
            Some(_) => "another outputName",
            None => "outputName not read",
        };
        let set = match record.map(|record| related(&record.raw, "reviewSet", set_id)) {
            Some(Related::Id(id)) => match compare_id(&id, self.set.as_str()) {
                SameId::Same => ", this review set",
                SameId::Maybe => ", a review set that may be this one",
                SameId::Different => ", another review set",
            },
            Some(Related::Unusable) => ", another review set",
            _ => ", review set not given",
        };
        format!("{name}{set}")
    }

    /// A stopped run's document with what was sent: after the `POST` and
    /// before the operation finished, `verified` false; during the
    /// download, true. This document is not a success envelope, so
    /// `--wrap-untrusted` is applied here, to the name under `outputName`,
    /// with the notice that explains the markers. The human line never
    /// repeats the name.
    pub fn stopped(
        &self,
        session: &mut Session<'_>,
        produced: Produced,
        verified: bool,
    ) -> Result<Produced> {
        if session.output.format == OutputFormat::Json {
            let mut produced = produced;
            if let Some(Value::Object(document)) = produced.document.as_mut() {
                // A web address in the name is shown as every document
                // shows one, before the name is wrapped.
                let mut sent = crate::trace::redact_urls(&self.sent(), &session.env.redactor);
                if session.output.wrap_untrusted {
                    let id = crate::output::untrusted_id()?;
                    crate::output::wrap_untrusted(&mut sent, &id);
                    document.insert(
                        "untrustedNotice".into(),
                        json!(crate::output::untrusted_notice(&id)),
                    );
                }
                document.insert("verified".into(), json!(verified));
                document.insert("sent".into(), sent);
                document.insert("earliestCreatedDateTime".into(), json!(self.since_text()));
            }
            return Ok(produced);
        }
        let state = if verified {
            "The operation was verified; some of its report files may already be in the data \
             directory."
        } else {
            "The export was submitted and is not verified: check the operation's createdBy, \
             createdDateTime and output name against what was sent."
        };
        let _ = writeln!(
            session.env.stderr,
            "{state} Sent: review set {}, the output name given with --name, exportOptions {}, \
             exportStructure {}; earliest creation time accepted: {}",
            sanitize(self.set.as_str()),
            OriginalFiles::VALUE,
            self.format.as_str(),
            self.since_text()
        );
        Ok(produced)
    }
}

/// What the case's operation list says that bears on an export.
struct Busy {
    /// Unfinished exports of a review set, and entries that cannot be
    /// ruled out as one, each with the `outputName` the list gives.
    exports: Vec<(Active, Value)>,
    /// Unfinished adds to this review set, or to one that cannot be read,
    /// and entries that cannot be ruled out as one.
    adds: Vec<Active>,
    /// Unfinished adds that name another review set, which do not block.
    other_adds: Vec<Active>,
    /// Finished adds to a review set in the case, whichever set.
    finished_adds: Vec<Active>,
    /// The id of every entry listed, as Graph gave it.
    ids: Vec<String>,
    /// Whether `--after-running` would wait: every entry that blocks the
    /// plan (`blocks`), which are the ones its wait examines, can be
    /// waited for. One that cannot ends the wait at once.
    waitable: bool,
}

/// An operation as a plan line names it: a checked id and a status Graph
/// documents, never Graph's own text.
fn listed(record: &OperationRecord) -> Active {
    Active {
        id: record
            .id
            .as_deref()
            .and_then(OperationId::parse)
            .map_or_else(|| "?".to_owned(), |id| id.to_string()),
        status: match &record.status {
            OperationStatus::Missing => "?".to_owned(),
            OperationStatus::Other(_) => "unknown status".to_owned(),
            known => known.as_str().to_owned(),
        },
        created: record.created_date_time,
    }
}

/// The case's operations, read to the last page, sorted into what blocks
/// an export of `set` and what the plan lists. An add blocks when its
/// `reviewSet` is `set` or cannot be read; it reads `null` while an add
/// runs (Observed, PR 10.0), so in practice every unfinished add does
/// (Derived). An entry whose action cannot be read, or is none that Graph
/// documents (`OTHER_ACTIONS`), counts as both an export and an add, since
/// neither can be ruled out. An add is finished only with a status Graph
/// documents as finished, the rule the unfinished ones are kept by, so no
/// add is listed as both. Graph's message about a failed read is dropped:
/// it could quote an export's name.
async fn busy(preflight: &mut Preflight<'_>, case: CaseId, set: &ReviewSetId) -> Result<Busy> {
    let items = operations(preflight, case).await?;
    Ok(sorted(items, set))
}

/// The case's operation list, read to its last page.
async fn operations(preflight: &mut Preflight<'_>, case: CaseId) -> Result<Vec<Value>> {
    let listed = preflight
        .graph
        .list(&ReadRoute::Operations(case), &Query::new(), preflight.log)
        .await
        .map_err(super::without_graph_message)?;
    listed.complete().map_err(|error| {
        super::without_graph_message(error).context("listing the case's operations")
    })
}

/// Whether `record` is of an action Graph documents that is neither an
/// export of a review set nor an add to one.
fn other_action(record: &OperationRecord) -> bool {
    super::action::action_is(record, |action| OTHER_ACTIONS.contains(&action))
}

/// Whether `record` is an add known to be to another review set than
/// `set`. Only an id known to be another set's: one that may be this
/// set's in another form blocks, as an unread one does.
fn other_set(record: &OperationRecord, set: &ReviewSetId) -> bool {
    super::action::action_is(record, |action| action == ADD_ACTION)
        && matches!(
            related(&record.raw, "reviewSet", set_id),
            Related::Id(id) if compare_id(&id, set.as_str()) == SameId::Different
        )
}

/// Whether an unfinished `record` does not block an export of `set`: the
/// one rule for the plan's blocking entries and for the entries
/// `--after-running` waits for.
fn does_not_block(record: &OperationRecord, set: &ReviewSetId) -> bool {
    other_action(record) || other_set(record, set)
}

fn sorted(items: Vec<Value>, set: &ReviewSetId) -> Busy {
    let finished_adds = items
        .iter()
        .filter_map(|item| OperationRecord::from_value(item.clone()))
        .filter(|record| {
            super::review_set_write::is_add(record) && record.status.is_known_finished()
        })
        .map(|record| listed(&record))
        .collect();
    let mut busy = Busy {
        exports: Vec::new(),
        adds: Vec::new(),
        other_adds: Vec::new(),
        finished_adds,
        ids: super::action::listed_ids(&items),
        waitable: true,
    };
    for (active, record) in active_unless(items, other_action) {
        // An add known to be to another review set does not block and is
        // not waited for, so it does not count.
        if record.as_ref().is_none_or(|record| !other_set(record, set)) {
            busy.waitable &= active.waitable();
        }
        let action = record
            .as_ref()
            .and_then(|record| record.action.as_deref())
            .map(str::trim);
        let name = record
            .as_ref()
            .and_then(|record| record.raw.get("outputName"))
            .filter(|name| name.is_string())
            .cloned()
            .unwrap_or(Value::Null);
        match (action, &record) {
            (Some(REVIEW_SET_EXPORT_ACTION), _) => busy.exports.push((active, name)),
            (Some(ADD_ACTION), Some(record)) => {
                if other_set(record, set) {
                    busy.other_adds.push(active);
                } else {
                    busy.adds.push(active);
                }
            }
            _ => {
                busy.exports.push((active.clone(), name));
                busy.adds.push(active);
            }
        }
    }
    busy
}

fn described(active: &[Active]) -> String {
    active
        .iter()
        .map(Active::describe)
        .collect::<Vec<_>>()
        .join("; ")
}

fn plural(count: usize) -> &'static str {
    if count == 1 {
        ""
    } else {
        "s"
    }
}

/// How to get past the entries that block: `--after-running` waits only
/// when every unfinished entry it examines, blocking or not, has a usable
/// id and a status read as not started or running (`Active::waitable`), so
/// it is advised only then (`Busy::waitable`).
fn wait_advice(case: CaseId, waitable: bool) -> String {
    if waitable {
        format!(
            "Wait with 'purview operation get {case} <op> --wait', or run the command with \
             --after-running"
        )
    } else {
        format!(
            "An unfinished entry of the case's operation list has no usable id, or a status that \
             cannot be read, so it cannot be waited for, and --after-running then waits for \
             nothing: check 'purview operation list {case}' and run the command again once it \
             is finished or no longer listed"
        )
    }
}

fn filling_message(
    case: CaseId,
    set: &ReviewSetId,
    adds: &[Active],
    waitable: bool,
    when: &str,
) -> String {
    format!(
        "case {case} has {} add{} to a review set not yet finished{when} ({}), so what review \
         set {} holds may still be changing; nothing was sent. An add's review set reads null \
         while it runs (Observed, PR 10.0), so an add to another review set counts too, as \
         does an operation whose action is none Graph documents, and --allow-concurrent does \
         not override this. {}",
        adds.len(),
        plural(adds.len()),
        described(adds),
        sanitize(set.as_str()),
        wait_advice(case, waitable),
    )
}

fn concurrent_message(
    case: CaseId,
    exports: &[(Active, Value)],
    waitable: bool,
    when: &str,
) -> String {
    let exports: Vec<Active> = exports.iter().map(|(active, _)| active.clone()).collect();
    format!(
        "case {case} has {} export{} of a review set not yet finished{when} that may be a \
         duplicate ({}); nothing was sent. {}; or, when you know every one listed is another \
         export, pass --allow-concurrent to start this one",
        exports.len(),
        plural(exports.len()),
        described(&exports),
        wait_advice(case, waitable),
    )
}

/// Ctrl-C after an `--after-running` wait, before the export was sent.
fn interrupted_after_wait(case: CaseId) -> Planned {
    let message = format!(
        "interrupted after the wait for the unfinished exports of and adds to a review set of \
         case {case}, before the export was sent; nothing was sent. Run the command again"
    );
    Planned::Stopped {
        exit_code: 130,
        document: json!({
            "caseId": case.to_string(),
            "waitingFor": [],
            "resume": [],
            "error": {"code": "Interrupted", "status": 0, "message": message},
        }),
        message,
    }
}

#[derive(Debug, Clone)]
struct PlannedExport {
    case: CaseId,
    set: ReviewSetId,
    set_name: Option<String>,
}

/// `review-set export <case> --review-set-id ID --name OUTPUT`.
pub struct ReviewSetExport {
    flags: ExportFlags,
    marker: Option<String>,
    limits: Option<ReportLimits>,
    planned: Option<PlannedExport>,
    /// The end of the recheck, less five minutes.
    since: Option<DateTime<Utc>>,
    /// Whether an `--after-running` wait ran, so that later reads listen
    /// for Ctrl-C.
    waited: bool,
    /// The ids of the case's operations as listed after approval.
    existed: Vec<String>,
}

impl ReviewSetExport {
    /// `name` and `description` are checked by `cli` before sign-in.
    pub fn new(flags: ExportFlags) -> Self {
        Self {
            flags,
            marker: None,
            limits: None,
            planned: None,
            since: None,
            waited: false,
            existed: Vec::new(),
        }
    }

    fn description(&self) -> Result<String> {
        let marker = self
            .marker
            .as_deref()
            .ok_or_else(|| PurviewError::message("review-set export ran without its checks"))?;
        // Checked whole, as sent: `--description` and the marker were each
        // checked alone.
        let description = with_marker(self.flags.description.clone().unwrap_or_default(), marker);
        check_sent_text("the export description with naming.marker", &description)?;
        Ok(description)
    }

    fn check_of(&self, planned: &PlannedExport, since: DateTime<Utc>) -> ExportCheck {
        ExportCheck {
            set: planned.set.clone(),
            name: self.flags.name.clone(),
            format: self.flags.format,
            since,
        }
    }

    /// The plan from the case and the review set as read; `None` after an
    /// `--after-running` wait, which can be long, so that both are read
    /// again and the plan shows them as they are now.
    async fn plan_from(
        &mut self,
        preflight: &mut Preflight<'_>,
        case: CaseId,
        read: Option<(CaseRef, ReviewSetId, ReviewSetRecord)>,
    ) -> Result<Planned> {
        let description = self.description()?;
        let (case, set, record) = match read {
            Some(read) => read,
            None => {
                let case = active_case(
                    preflight,
                    &CaseKey::Id(case),
                    "its review sets cannot be exported",
                )
                .await?;
                let (set, record, _) = resolve_review_set(
                    preflight.graph,
                    case.id,
                    &ReviewSetKey::Id(self.flags.set.clone()),
                    preflight.log,
                )
                .await?;
                (case, set, record)
            }
        };
        let set_name = readable_name(&set, &record)?;
        let busy = busy(preflight, case.id, &set).await?;
        let mut warnings = Vec::new();
        // Only when the flag does start the export: an unfinished add
        // blocks the plan whatever the flag says.
        if self.flags.allow_concurrent && busy.adds.is_empty() {
            for (export, _) in &busy.exports {
                warnings.push(format!(
                    "export of a review set {} in the case may be a duplicate; \
                     --allow-concurrent starts this one all the same",
                    export.describe()
                ));
            }
        }
        if self.flags.format == ExportFormat::Pst {
            warnings.push(
                "With exportStructure pst, mail and Teams messages are written into .pst files, \
                 and an email's attachments stay inside it: their report rows read Skipped \
                 (Observed, PR 10.0)."
                    .to_owned(),
            );
        }
        // The unfinished adds come first: no flag overrides them.
        let blocked = if !busy.adds.is_empty() {
            Some(Blocked::Filling(filling_message(
                case.id,
                &set,
                &busy.adds,
                busy.waitable,
                "",
            )))
        } else if !busy.exports.is_empty() && !self.flags.allow_concurrent {
            Some(Blocked::Concurrent(concurrent_message(
                case.id,
                &busy.exports,
                busy.waitable,
                "",
            )))
        } else {
            None
        };
        let mut lines = vec![
            active_case_line(case.id, &self.flags.case),
            json!({
                "reviewSet": set.as_str(),
                "displayName": record.raw.get("displayName").cloned().unwrap_or(Value::Null),
            }),
            Value::String(format!(
                "exportOptions: {}; exportStructure: {}",
                OriginalFiles::VALUE,
                self.flags.format.as_str()
            )),
            Value::String(CONTENT_UNKNOWN.to_owned()),
            Value::String(format!(
                "adds to a review set finished in the case, whichever review set: {}{}",
                busy.finished_adds.len(),
                if busy.finished_adds.len() > FINISHED_SHOWN {
                    format!("; the first {FINISHED_SHOWN} listed follow")
                } else {
                    String::new()
                }
            )),
        ];
        lines.extend(
            busy.finished_adds
                .iter()
                .take(FINISHED_SHOWN)
                .map(|add| Value::String(format!("finished add {}", add.describe()))),
        );
        lines.push(Value::String(if busy.adds.is_empty() {
            "adds not yet finished to this review set, or to one Graph does not name: none"
                .to_owned()
        } else {
            format!(
                "adds not yet finished to this review set, or to one Graph does not name: {} ({})",
                busy.adds.len(),
                described(&busy.adds)
            )
        }));
        if !busy.other_adds.is_empty() {
            lines.push(Value::String(format!(
                "adds not yet finished that name another review set, which do not block: {} ({})",
                busy.other_adds.len(),
                described(&busy.other_adds)
            )));
        }
        lines.push(Value::String(format!(
            "exports of a review set not yet finished in the case: {}",
            if busy.exports.is_empty() {
                "none".to_owned()
            } else {
                busy.exports.len().to_string()
            }
        )));
        // Another export's name is tenant text: in an object, under its
        // untrusted key, never in a plain line.
        lines.extend(busy.exports.iter().map(|(export, name)| {
            json!({
                "export": export.id,
                "status": export.status,
                "created": export
                    .created
                    .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)),
                "outputName": name,
            })
        }));
        lines.push(Value::String(
            if self.downloads() {
                "download: the export's report files only (Reports-*); its content parts \
                 (Items.* and PSTs.*) are not downloaded, and the run then exits 4 with \
                 ItemsNotDownloaded: 'purview download <case> <op>' fetches them"
            } else {
                "download: none"
            }
            .to_owned(),
        ));
        let mut effects = vec![
            "Collects a copy of the items the review set holds when the export runs, with their \
             content, into export packages."
                .to_owned(),
            format!(
                "Exports review set {} of case {} with exportStructure {}.",
                sanitize(set.as_str()),
                case.id,
                self.flags.format.as_str()
            ),
        ];
        if self.downloads() {
            effects.push(
                "Downloads the export's report files into the directory the result names; no \
                 report parser is applied to them, and no content part is downloaded."
                    .to_owned(),
            );
        }
        effects.push(
            "Changes no mailbox, places no hold and changes nothing in the review set.".to_owned(),
        );
        let plan = WritePlan::export_review_set(
            PlanText {
                command: "review-set export",
                account: preflight.account.email.clone(),
                tenant: preflight.account.tenant_id.clone(),
                effects,
                warnings,
                preflight: lines,
            },
            case.id,
            set.clone(),
            &ExportReviewSet {
                output_name: &self.flags.name,
                description: &description,
                export_options: OriginalFiles,
                export_structure: self.flags.format,
            },
            blocked,
        )?;
        self.planned = Some(PlannedExport {
            case: case.id,
            set,
            set_name,
        });
        self.since = Some(preflight.clock.now() - CLOCK_SKEW);
        Ok(Planned::Write(plan))
    }
}

#[async_trait]
impl WriteCommand for ReviewSetExport {
    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        check_sent_text("naming.marker", &settings.naming.marker)?;
        self.marker = Some(settings.naming.marker.clone());
        self.limits = Some(settings.report);
        Ok(())
    }

    fn downloads(&self) -> bool {
        !self.flags.no_download && !self.flags.no_wait
    }

    fn expected_digest(&self) -> Option<&str> {
        self.flags.expect_digest.as_deref()
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        self.description()?;
        // The operation check after the send compares the operation's
        // creator with the account's object id; without one it could never
        // pass, so nothing is read or sent.
        require_object_id(preflight.account)?;
        let case = active_case(
            preflight,
            &self.flags.case,
            "its review sets cannot be exported",
        )
        .await?;
        let (set, record, _) = resolve_review_set(
            preflight.graph,
            case.id,
            &ReviewSetKey::Id(self.flags.set.clone()),
            preflight.log,
        )
        .await?;
        readable_name(&set, &record)?;
        if !self.flags.after_running || preflight.dry_run {
            let id = case.id;
            return self
                .plan_from(preflight, id, Some((case, set, record)))
                .await;
        }
        let started = preflight.clock.elapsed();
        // Exactly the entries the plan would block on, an operation of an
        // undocumented action among them. An add known to be to another
        // review set is neither waited for nor ends the wait.
        let waited_set = set.clone();
        let other = move |record: &OperationRecord| does_not_block(record, &waited_set);
        if let Waited::Stopped(stopped) = super::action::wait_for_active_unless(
            preflight,
            case.id,
            &other,
            super::action::WaitText {
                none_left: &format!(
                    "no operation of case {} that the export waits for is unfinished",
                    case.id
                ),
                next: "reading the case again",
                noun: "review-set operation",
            },
            self.flags.timing,
            started,
        )
        .await
        .map_err(super::without_graph_message)?
        {
            return Ok(*stopped);
        }
        // The wait installed tokio's Ctrl-C handler, which stays after the
        // wait ends, so Ctrl-C no longer ends the process: every read left
        // before the send listens for it, here and in the check after
        // approval, and stops with nothing sent.
        self.waited = true;
        let interrupt = preflight.interrupt;
        let case = case.id;
        tokio::select! {
            biased;
            () = interrupt.wait() => Ok(interrupted_after_wait(case)),
            planned = self.plan_from(preflight, case, None) => planned,
        }
    }

    /// The check after approval, listening for Ctrl-C once an
    /// `--after-running` wait has run (see `plan`).
    async fn recheck_or_stop(&mut self, preflight: &mut Preflight<'_>) -> Result<Option<Planned>> {
        if !self.waited {
            return self.recheck(preflight).await.map(|()| None);
        }
        let interrupt = preflight.interrupt;
        let case = self
            .planned
            .as_ref()
            .map(|planned| planned.case)
            .ok_or_else(|| {
                PurviewError::message("review-set export was approved without a plan")
            })?;
        tokio::select! {
            biased;
            () = interrupt.wait() => Ok(Some(interrupted_after_wait(case))),
            checked = self.recheck(preflight) => checked.map(|()| None),
        }
    }

    /// After approval: the case still active, the review set with the same
    /// name, no unfinished add and no new export, else nothing is sent.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "review-set export was approved without a plan",
            ));
        };
        let case = planned.case;
        active_case(
            preflight,
            &CaseKey::Id(case),
            "its review sets cannot be exported",
        )
        .await
        .map_err(|error| {
            error.context("reading the case again after approval; nothing was sent")
        })?;
        let set_changed = |what: &str| {
            PurviewError::ReviewSetChanged(format!(
                "review set {} of case {case} changed after the plan was shown ({what}); nothing \
                 was sent. Run the command again to see a new plan",
                sanitize(planned.set.as_str())
            ))
        };
        let (_, record, _) = resolve_review_set(
            preflight.graph,
            case,
            &ReviewSetKey::Id(planned.set.clone()),
            preflight.log,
        )
        .await
        .map_err(|error| match error {
            error if error.is_token_unavailable() => error,
            PurviewError::ReviewSetNotFound(_) => set_changed("it is no longer listed"),
            error => error.context("reading the review set again after approval; nothing was sent"),
        })?;
        let name = readable_name(&planned.set, &record)
            .map_err(|error| error.context("reading the review set again after approval"))?;
        if name != planned.set_name {
            return Err(set_changed("its name is not the one shown"));
        }
        let busy = busy(preflight, case, &planned.set).await.map_err(|error| {
            error.context(format!(
                "listing the operations of case {case} again after approval; nothing was sent"
            ))
        })?;
        if !busy.adds.is_empty() {
            return Err(PurviewError::ReviewSetFilling(filling_message(
                case,
                &planned.set,
                &busy.adds,
                busy.waitable,
                " when the case was read again after approval",
            )));
        }
        if !busy.exports.is_empty() && !self.flags.allow_concurrent {
            return Err(PurviewError::ConcurrentOperation(concurrent_message(
                case,
                &busy.exports,
                busy.waitable,
                " when the case was read again after approval",
            )));
        }
        // An operation listed here existed before the request, so it is
        // never the export the request started.
        self.existed = busy.ids;
        // The operation check and reconciliation look from just before the
        // send: after these reads, not when the plan was shown.
        self.since = Some(preflight.clock.now() - CLOCK_SKEW);
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let (Some(planned), Some(since)) = (self.planned.clone(), self.since) else {
            return Err(PurviewError::message(
                "review-set export was applied without a plan",
            ));
        };
        let case = planned.case;
        let check = self.check_of(&planned, since);
        let run = ActionRun {
            label: "review-set export",
            noun: "an export of a review set",
            action: REVIEW_SET_EXPORT_ACTION,
            evidence_of: None,
            add: None,
            set_export: Some(check.clone()),
            existed: self.existed.clone(),
            export_format: None,
            export_echo: None,
            list_hint: "",
            no_wait: self.flags.no_wait,
            no_download: self.flags.no_download,
            timing: self.flags.timing,
            out: self.flags.out.clone(),
            limits: self.limits,
            gate: None,
        };
        let finished = match run.after_send(after, response, case).await? {
            Sent::Produced(produced) => return Ok(Applied::Produced(produced)),
            Sent::Submitted(operation) => {
                return Ok(Applied::result(json!({
                    "operationId": operation.to_string(),
                    "operationStatus": Value::Null,
                    "verified": false,
                    "sent": check.sent(),
                    "earliestCreatedDateTime": check.since_text(),
                    "collection": Collection::Unchecked.as_str(),
                    "resume": super::action::resume_check(after, case, &operation),
                })))
            }
            Sent::Finished(finished) => finished,
        };
        let mut finished = finished;
        finished.finish(&mut after.session.env.stderr, self.flags.no_download, false);
        let relationships = finished.relationships.unwrap_or("unread");
        let mut result = json!({
            "operationId": finished.operation.to_string(),
            "operationStatus": finished.record.status.as_str(),
            "verified": finished.unverified.is_none(),
            "relationships": relationships,
            "sent": check.sent(),
            "collection": finished.collection.as_str(),
            "files": finished.files,
        });
        if let Some(note) = finished.unverified.as_deref() {
            result["notes"] = json!([note]);
        } else if relationships == "unread" {
            result["notes"] = json!([UNREAD_NOTE]);
        }
        Ok(Applied::Result {
            result,
            reasons: std::mem::take(&mut finished.reasons),
        })
    }

    /// An unclear export: the case's exports of a review set created since
    /// five minutes before the end of the recheck, by the signed-in account
    /// where the record says, each read and marked by whether its output
    /// name, and its review set when Graph gives one, are the ones sent,
    /// and listed by id, status and creation date only.
    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let (Some(planned), Some(since)) = (self.planned.clone(), self.since) else {
            return Ok(Reconciled::default());
        };
        let case = planned.case;
        let check = self.check_of(&planned, since);
        let (found, incomplete, failure) = started_since(
            preflight.graph,
            case,
            &EXPORT_ACTIONS,
            since,
            preflight.account,
            preflight.log,
        )
        .await?;
        let mut candidates = Vec::new();
        for (index, operation) in found.iter().enumerate() {
            let record = match OperationId::parse(&operation.id) {
                Some(id) if index < RESOLVE_AT_MOST => {
                    let route = ReadRoute::Operation(case, id);
                    preflight
                        .graph
                        .get(&route, &Query::new(), preflight.log)
                        .await
                        .ok()
                        .and_then(|body| crate::poll::checked(body, &route).ok())
                }
                _ => None,
            };
            candidates.push(format!(
                "export of a review set {} in case {case}: {}",
                operation.describe(),
                check.mark(record.as_ref())
            ));
        }
        let mut notes = vec![format!(
            "These candidates are shown, never used: check one with 'purview operation get \
             {case} <op>' before running the command again"
        )];
        if candidates.is_empty() {
            notes.push(format!(
                "No export of a review set started since the request was listed; Purview may \
                 not list a new operation at once, so run 'purview operation list {case}' again \
                 before running the command again"
            ));
        }
        if let Some(failure) = failure {
            let (code, status) = failure.metadata();
            notes.push(format!(
                "The operation list stopped before its last page, at a read that failed \
                 ({code}{}), so others may exist",
                if status == 0 {
                    String::new()
                } else {
                    format!(", HTTP {status}")
                }
            ));
        } else if incomplete {
            notes.push(
                "The operation list stopped before its last page, so others may exist".to_owned(),
            );
        }
        Ok(Reconciled { candidates, notes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SET: &str = "00000000-0000-4000-8000-000000000081";
    const OID: &str = "00000000-0000-4000-8000-000000000011";

    fn check() -> ExportCheck {
        ExportCheck {
            set: ReviewSetId::parse(SET).unwrap(),
            name: "orders set export".to_owned(),
            format: ExportFormat::Msg,
            since: "2026-01-05T09:00:00Z".parse().unwrap(),
        }
    }

    fn account() -> AccountRecord {
        serde_json::from_value(json!({"email": "alex.wilber@contoso.example", "oid": OID})).unwrap()
    }

    fn operation(change: impl Fn(&mut Value)) -> OperationRecord {
        let mut raw = json!({
            "@odata.type": "#microsoft.graph.security.ediscoveryExportOperation",
            "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
            "action": "contentExport",
            "status": "succeeded",
            "createdDateTime": "2026-01-05T09:01:00Z",
            "createdBy": {"user": {"id": OID}},
            "outputName": "orders set export",
            "exportFileMetadata": [],
        });
        change(&mut raw);
        OperationRecord::from_value(raw).unwrap()
    }

    #[test]
    fn an_export_is_verified_by_name_creator_time_and_any_review_set_given() {
        let account = account();
        assert_eq!(check().verify(&operation(|_| {}), &account), Ok("unread"));
        assert_eq!(
            check().verify(&operation(|raw| raw["reviewSet"] = Value::Null), &account),
            Ok("unread")
        );
        assert_eq!(
            check().verify(
                &operation(|raw| raw["reviewSet"] = json!({"id": SET})),
                &account
            ),
            Ok("read")
        );
        // The same GUID in another form may be the set sent: no mismatch,
        // and nothing read.
        assert_eq!(
            check().verify(
                &operation(|raw| raw["reviewSet"] = json!({"id": SET.replace('-', "")})),
                &account
            ),
            Ok("unread")
        );
        // A value that is missing is told apart from one that differs, and
        // a difference comes first.
        for key in ["outputName", "createdBy", "createdDateTime"] {
            let missing = check().verify(&operation(|raw| raw[key] = Value::Null), &account);
            assert!(
                matches!(missing, Err(NotVerified::Missing(_))),
                "{key}: {missing:?}"
            );
        }
        let both = check().verify(
            &operation(|raw| {
                raw["createdBy"] = Value::Null;
                raw["outputName"] = json!("another");
            }),
            &account,
        );
        assert!(matches!(both, Err(NotVerified::Differs(_))), "{both:?}");
        type Change = Box<dyn Fn(&mut Value)>;
        let refused: [(&str, Change); 5] = [
            (
                "outputName",
                Box::new(|raw| raw["outputName"] = json!("orders set export ")),
            ),
            (
                "createdBy",
                Box::new(|raw| raw["createdBy"]["user"]["id"] = json!("other")),
            ),
            (
                "createdDateTime",
                Box::new(|raw| raw["createdDateTime"] = json!("2026-01-05T08:59:59Z")),
            ),
            (
                "another review set",
                Box::new(|raw| {
                    raw["reviewSet"] = json!({"id": "00000000-0000-4000-8000-000000000082"});
                }),
            ),
            (
                "another review set",
                Box::new(|raw| raw["reviewSet"] = json!({"id": "not an id"})),
            ),
        ];
        for (why, change) in refused {
            let error = check().verify(&operation(change), &account).unwrap_err();
            // Present and not the one sent: never taken for a missing value.
            assert!(matches!(error, NotVerified::Differs(_)), "{why}: {error:?}");
            let error = error.why();
            assert!(error.contains(why), "{why}: {error}");
            assert!(!error.contains("orders set export"), "{error}");
        }
    }

    #[test]
    fn a_candidate_is_marked_without_its_name() {
        let check = check();
        assert_eq!(
            check.mark(Some(&operation(|_| {}))),
            "outputName matches the one sent, review set not given"
        );
        assert_eq!(
            check.mark(Some(&operation(|raw| {
                raw["outputName"] = json!("another");
                raw["reviewSet"] = json!({"id": SET});
            }))),
            "another outputName, this review set"
        );
        assert_eq!(check.mark(None), "outputName not read");
    }
}

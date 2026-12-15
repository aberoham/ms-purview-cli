//! `hold release` (`docs/SPEC.md` sections 3.5 and 6.10, PR 8.3): delete
//! one hold policy, named by `--hold-id`, which releases every mailbox and
//! site in it (Docs). The plan shows the whole scope as read; its digest
//! covers the hold as read (`WritePlan::release_hold`), and `--yes`
//! approves it only with that digest given with `--expect-digest`. After
//! approval the case, the policy and both source lists are read again, and
//! any change in the hold's subject refuses with `HoldChanged`. The one
//! request is sent once; `--wait` reads the policy until Graph answers 404
//! (`Poller::until_gone`).

use std::io::Write;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::case::{failure_text, hold_reads};
use super::hold::{not_found_listing, resolve_hold_listed};
use super::hold_write::{active_case, hold_get_command, hold_list_command, RELEASE_ADVICE};
use super::operation::shell_word;
use super::{active_case_line, without_graph_message, Produced, Session};
use crate::error::{PurviewError, Result};
use crate::graph::WriteResponse;
use crate::holds::{self, HoldFound};
use crate::model::valid::{CaseKey, CaseRef, HoldKey};
use crate::model::wire::HoldRecord;
use crate::output::OutputFormat;
use crate::poll::{elapsed_text, GoneEnd, Poller, Timing};
use crate::routes::{CaseId, HoldId, HoldSources, Query, ReadRoute};
use crate::safety::{
    After, Applied, PlanText, Planned, Preflight, Reconciled, WriteCommand, WritePlan,
    WriteSettings,
};

/// The default deadline of `hold release --wait` (`docs/SPEC.md` section
/// 3.5).
pub const RELEASE_WAIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// The plan's effects (`docs/SPEC.md` section 6.10). The sentence is Docs
/// ("Manage hold policies for eDiscovery cases", under "Delete a hold
/// policy").
const RELEASE_EFFECT: &str = "Deletes the hold policy and releases every mailbox and site in \
     it. Other holds and retention policies on those locations are not changed.";

/// The plan's warning on what a release lets happen (`docs/SPEC.md`
/// section 6.10). The delay hold is Docs for removing a location and for
/// closing a case, and an Assumption for deleting a policy.
const RELEASE_WARNING: &str = "once no hold keeps it, content in these locations may be \
     permanently deleted by retention policies, by users emptying deleted items, or by site \
     deletion. Microsoft describes a delay hold of up to 30 days after a location leaves a hold, \
     handled differently for mailboxes and for sites; other holds and retention policies can keep \
     content longer. Placing a new hold later does not bring back what was deleted, and this tool \
     cannot undo the release";

/// The plan's warning on the race that remains: Graph offers no
/// conditional delete (Docs, by absence).
const RACE_WARNING: &str = "Graph offers no conditional delete, so a source added to this hold \
     after the check made after approval is released too";

/// The plan's warning when the query check reads `changed` or
/// `unreadable` (`docs/SPEC.md` section 3.5, "Query check").
const QUERY_WARNING: &str = "this hold's query is not the one its list of intended sources \
     records: it has been changed since it was placed, or the list cannot be read. Check what it \
     holds before releasing it";

/// `hold release <case> --hold-id ID [--wait …]`.
pub struct HoldRelease {
    case: CaseKey,
    hold: HoldId,
    wait: Option<Timing>,
    /// `naming.marker`, shown for information only.
    marker: String,
    planned: Option<PlannedRelease>,
    expect_digest: Option<String>,
}

/// What the plan read, for the recheck, the result and reconciliation.
#[derive(Debug, Clone)]
struct PlannedRelease {
    case: CaseId,
    hold: HoldId,
    subject: Value,
    query: &'static str,
    sources: usize,
}

impl HoldRelease {
    /// `wait` is the `--wait` timing, or `None` to send the request and
    /// stop.
    pub fn new(case: CaseKey, hold: HoldId, wait: Option<Timing>) -> Self {
        Self {
            case,
            hold,
            wait,
            marker: String::new(),
            planned: None,
            expect_digest: None,
        }
    }

    /// Holds a run to an earlier plan's digest (`--expect-digest`, already
    /// checked). Under `--yes` the release is approved only with it.
    pub fn expecting(mut self, digest: Option<String>) -> Self {
        self.expect_digest = digest;
        self
    }
}

/// The hold, the other entries of the case's hold list, both source lists
/// read to their last pages, and the hold's subject (`holds::subject`).
struct HoldRead {
    record: HoldRecord,
    others: Vec<Value>,
    users: Vec<Value>,
    sites: Vec<Value>,
    subject: Value,
}

/// A read the release needs that failed, by its error code and HTTP status
/// only. A broken sign-in keeps its own error.
fn precheck_failed(what: &str, error: PurviewError) -> PurviewError {
    if error.is_token_unavailable() {
        return error;
    }
    PurviewError::HoldPrecheckFailed(format!(
        "{what} failed ({}), so what the release would remove cannot be shown; nothing was sent",
        failure_text(&error)
    ))
}

/// The case `key` names, which must be active (`hold_write::active_case`).
/// A read of it that fails refuses with `HoldPrecheckFailed` by code and
/// status, as every other read the release needs does; a case that is not
/// found or not unique by name, and a broken sign-in, keep their errors.
async fn release_case(preflight: &mut Preflight<'_>, key: &CaseKey) -> Result<CaseRef> {
    active_case(preflight, key, "this command releases none of its holds")
        .await
        .map_err(|error| match error {
            error @ (PurviewError::CaseNotActive(_)
            | PurviewError::CaseNotFound(_)
            | PurviewError::AmbiguousCase(_)) => error,
            error => precheck_failed("reading the case", error),
        })
}

/// Refuses a policy whose subject would not pin what the plan showed:
/// `isEnabled` that is not a boolean, or a `displayName` that is missing
/// or neither a string nor `null`. Either would read the same in a later answer that
/// changed it, so the digest and the recheck could not tell. A disabled
/// hold, a name that shows as nothing and a query that cannot be read are
/// kept: the plan shows them, and the query check warns.
fn readable_policy(record: &HoldRecord) -> Result<()> {
    let enabled = matches!(record.raw.get("isEnabled"), Some(Value::Bool(_)));
    // A missing key is refused too: with it the hold's name was never
    // read, and the prompt would fall back to the id unseen.
    let named = matches!(
        record.raw.get("displayName"),
        Some(Value::Null | Value::String(_))
    );
    if enabled && named {
        return Ok(());
    }
    Err(PurviewError::HoldPrecheckFailed(format!(
        "the hold's {} cannot be read, so the plan cannot show what would be released; nothing \
         was sent",
        if enabled { "displayName" } else { "isEnabled" }
    )))
}

/// Finds `hold` in the case's hold list read to its last page, reads it by
/// that id and reads both source lists to their last pages through paging
/// links to that list alone. Any read that is denied, malformed or partial
/// refuses with `HoldPrecheckFailed`, by code and status only; a scope
/// that cannot be established refuses with `HoldScopeUnverified`.
async fn read_hold(preflight: &mut Preflight<'_>, case: CaseId, hold: &HoldId) -> Result<HoldRead> {
    let key = HoldKey::Id(hold.clone());
    let list_command = hold_list_command(&preflight.account.email, case);
    let (_, record, _, items) = resolve_hold_listed(preflight.graph, case, &key, preflight.log)
        .await
        .map_err(|error| match error {
            PurviewError::HoldNotFound(_) => not_found_listing(case, &key, &list_command),
            error @ PurviewError::HoldPrecheckFailed(_) => error,
            // Fixed text: until the lookup matches, the id is only the
            // argument as given, which a diagnostic never repeats.
            error => precheck_failed("reading the case's hold list or the hold", error),
        })?;
    readable_policy(&record)?;
    let mut lists = Vec::new();
    for (kind, name) in [
        (HoldSources::User, "user sources"),
        (HoldSources::Site, "site sources"),
    ] {
        let items = preflight
            .graph
            .list(
                &ReadRoute::LegalHoldSources(case, hold.clone(), kind),
                &Query::new(),
                preflight.log,
            )
            .await
            .and_then(crate::graph::Listing::complete)
            .map_err(|error| {
                precheck_failed(
                    &format!("reading the {name} of hold {hold} to their last page"),
                    error,
                )
            })?;
        lists.push(items);
    }
    let sites = lists.pop().unwrap_or_default();
    let users = lists.pop().unwrap_or_default();
    let subject = holds::subject(&record.raw, Some(&users), Some(&sites)).map_err(|reason| {
        PurviewError::HoldScopeUnverified(format!(
            "the scope of hold {hold} cannot be established: {reason}; nothing was sent"
        ))
    })?;
    let others = items
        .into_iter()
        .filter(|item| item["id"].as_str() != Some(hold.as_str()))
        .collect();
    Ok(HoldRead {
        record,
        others,
        users,
        sites,
        subject,
    })
}

/// The query check of `docs/SPEC.md` section 3.5: `matches` when the hold
/// list records the query the hold reads (or none, for a hold with none),
/// `changed` when it records another, `unreadable` for a `contentQuery` or
/// a description that cannot be read or a malformed list, and
/// `unrecorded` for a description with no hold list.
fn query_check(record: &HoldRecord) -> &'static str {
    // A query that cannot be read is `unreadable` whatever the description
    // holds, so a hold with no list still gets the warning.
    if !matches!(
        record.raw.get("contentQuery"),
        None | Some(Value::Null | Value::String(_))
    ) {
        return "unreadable";
    }
    let description = match record.raw.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.as_str()),
        Some(_) => return "unreadable",
    };
    match holds::find(description) {
        HoldFound::One(list) => match list.query_state(record.raw.get("contentQuery")) {
            None | Some("matches") => "matches",
            Some(other) => other,
        },
        HoldFound::None => "unrecorded",
        HoldFound::Malformed => "unreadable",
    }
}

/// Whether the scope read equals the hold list: every listed source
/// `present` and no source the list does not hold. `null` without one
/// well-formed list.
fn scope_equals_list(read: &HoldRead) -> Value {
    let HoldFound::One(list) = holds::find(read.record.description.as_deref()) else {
        return Value::Null;
    };
    let check = holds::source_check(
        &list,
        read.record.raw.get("contentQuery"),
        Some(&read.users),
        Some(&read.sites),
    );
    let all_present = check["listed"]
        .as_array()
        .into_iter()
        .flatten()
        .all(|entry| entry["state"] == "present");
    let none_unlisted = check["unlisted"].as_array().is_none_or(Vec::is_empty);
    Value::Bool(all_present && none_unlisted)
}

/// The hold as the plan read it (`docs/SPEC.md` section 3.5, "Plan"). Every
/// string from the tenant sits under a key of `output::UNTRUSTED_KEYS`
/// (`displayName`, `description`, `contentQuery`, `errors`, `email`,
/// `siteWebUrl`, `webUrl`), so that `--wrap-untrusted` wraps it.
fn hold_state(hold: &HoldId, read: &HoldRead, marker: &str, query: &str) -> Value {
    let raw = &read.record.raw;
    let field = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
    let marked = !marker.is_empty()
        && read
            .record
            .description
            .as_deref()
            .is_some_and(|description| description.contains(marker));
    let mut sources = Vec::new();
    for (index, user) in read.users.iter().enumerate() {
        let mut entry = json!({
            "source": format!("user source #{}", index + 1),
            "email": user.get("email").cloned().unwrap_or(Value::Null),
            "includedSources": user.get("includedSources").cloned().unwrap_or(Value::Null),
            "holdStatus": user.get("holdStatus").cloned().unwrap_or(Value::Null),
        });
        if let Some(url) = user.get("siteWebUrl") {
            entry["siteWebUrl"] = url.clone();
        }
        sources.push(entry);
    }
    for (index, site) in read.sites.iter().enumerate() {
        sources.push(json!({
            "source": format!("site source #{}", index + 1),
            "webUrl": site.pointer("/site/webUrl").cloned().unwrap_or(Value::Null),
            "holdStatus": site.get("holdStatus").cloned().unwrap_or(Value::Null),
        }));
    }
    json!({
        "hold": hold.as_str(),
        "displayName": field("displayName"),
        "description": field("description"),
        "status": field("status"),
        "isEnabled": field("isEnabled"),
        "errors": field("errors"),
        "contentQuery": field("contentQuery"),
        "keeps": keeps(raw.get("contentQuery")),
        "query": query,
        "marked": marked,
        "scopeEqualsList": scope_equals_list(read),
        "sources": sources,
    })
}

/// What the hold keeps, in fixed text beside the raw `contentQuery`
/// (`docs/SPEC.md` section 3.5, "Plan": its query, or "all content"): a
/// hold with no query, or an empty or blank one, keeps all content in its
/// sources.
fn keeps(query: Option<&Value>) -> &'static str {
    match query {
        None | Some(Value::Null) => "all content",
        Some(Value::String(text)) if text.trim().is_empty() => "all content",
        Some(Value::String(_)) => "what its query matches",
        Some(_) => "unknown: its query cannot be read",
    }
}

/// The case's other holds as one plain preflight line: how many, and the
/// ids of those that do not read `Success` and enabled. An id that cannot
/// be used in a path is counted, never shown.
fn others_line(others: &[Value]) -> String {
    if others.is_empty() {
        return "the case's hold list, read to its last page, shows no other hold".to_owned();
    }
    let mut shown = Vec::new();
    let mut hidden = 0;
    for other in others {
        let success = other["status"]
            .as_str()
            .is_some_and(|status| status.eq_ignore_ascii_case("success"));
        if success && other["isEnabled"] == Value::Bool(true) {
            continue;
        }
        match other["id"].as_str().and_then(HoldId::parse) {
            Some(id) => shown.push(id.to_string()),
            None => hidden += 1,
        }
    }
    let mut line = format!(
        "the case holds {} other hold{}; {} do not read Success and enabled",
        others.len(),
        if others.len() == 1 { "" } else { "s" },
        shown.len() + hidden
    );
    if !shown.is_empty() {
        line.push_str(&format!(": {}", shown.join(", ")));
    }
    if hidden > 0 {
        line.push_str(&format!(
            " ({hidden} with an id that cannot be shown; 'purview hold list' lists them)"
        ));
    }
    line
}

/// The hold name a person types to approve: its display name, or its id
/// when the terminal would show the name as nothing.
fn typed_name(hold: &HoldId, record: &HoldRecord) -> String {
    record
        .display_name
        .clone()
        .filter(|name| !crate::output::sanitize(name).trim().is_empty())
        .unwrap_or_else(|| hold.to_string())
}

/// The plan's warnings: what a release lets happen, the race that remains,
/// the query check's, and the release rule when the case holds another
/// hold.
fn release_warnings(query: &str, others: usize) -> Vec<String> {
    let mut warnings = vec![RELEASE_WARNING.to_owned(), RACE_WARNING.to_owned()];
    if matches!(query, "changed" | "unreadable") {
        warnings.push(QUERY_WARNING.to_owned());
    }
    if others > 0 {
        warnings.push(format!(
            "the case holds another hold, and whatever its status reads it may not replace this \
             one (a hold whose series stopped part way reads Success and enabled with only its \
             first sources): {RELEASE_ADVICE}"
        ));
    }
    warnings
}

#[async_trait]
impl WriteCommand for HoldRelease {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    /// Keeps `naming.marker`, which the plan shows for information only.
    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        self.marker = settings.naming.marker.clone();
        Ok(())
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let case = release_case(preflight, &self.case).await?;
        let read = read_hold(preflight, case.id, &self.hold).await?;
        let hold = self.hold.clone();
        let query = query_check(&read.record);
        let sources = read.users.len() + read.sites.len();
        let mut lines = vec![
            active_case_line(case.id, &self.case),
            hold_state(&hold, &read, &self.marker, query),
            Value::String(format!(
                "sources read to their last page: {} user, {} site",
                read.users.len(),
                read.sites.len()
            )),
            Value::String(others_line(&read.others)),
        ];
        if query == "unrecorded" {
            lines.push(Value::String(
                "the hold's description holds no list of intended sources (a hold placed in the \
                 Purview portal, say), so its query cannot be compared with an intent"
                    .to_owned(),
            ));
        }
        let plan = WritePlan::release_hold(
            PlanText {
                command: "hold release",
                account: preflight.account.email.clone(),
                tenant: preflight.account.tenant_id.clone(),
                effects: vec![
                    format!(
                        "Releases hold {hold} in case {}, with its {sources} source{}.",
                        case.id,
                        if sources == 1 { "" } else { "s" }
                    ),
                    RELEASE_EFFECT.to_owned(),
                ],
                warnings: release_warnings(query, read.others.len()),
                preflight: lines,
            },
            case.id,
            hold.clone(),
            &read.subject,
        )?
        .with_typed_confirmation("hold name", typed_name(&hold, &read.record));
        self.planned = Some(PlannedRelease {
            case: case.id,
            hold,
            subject: read.subject,
            query,
            sources,
        });
        Ok(Planned::Write(plan))
    }

    /// The case, the policy and both source lists again, after approval,
    /// with the plan's refusals: the subject and the query check must be
    /// the plan's. A change only in `status`, `errors` or a `holdStatus`
    /// is not one.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "hold release was approved without a plan",
            ));
        };
        let hold = &planned.hold;
        let changed = |what: &str| {
            PurviewError::HoldChanged(format!(
                "hold {hold} changed after the plan was shown ({what}); nothing was sent. Run the \
                 command again to see a new plan"
            ))
        };
        release_case(preflight, &CaseKey::Id(planned.case))
            .await
            .map_err(|error| match error {
                PurviewError::CaseNotActive(_) => changed("the case is no longer active"),
                error => error,
            })?;
        let read = read_hold(preflight, planned.case, hold)
            .await
            .map_err(|error| match error {
                PurviewError::HoldNotFound(_) => changed("it is no longer in the case's hold list"),
                error => error,
            })?;
        if read.subject != planned.subject {
            return Err(changed(
                "its name, description, query, enabled state or sources",
            ));
        }
        if query_check(&read.record) != planned.query {
            return Err(changed("its query check"));
        }
        Ok(())
    }

    /// Graph's message is dropped from a refusal: it can quote the hold's
    /// text, as a 409 that repeated a hold's name did (Observed, PR 8.0d).
    fn refusal(&self, error: PurviewError) -> PurviewError {
        without_graph_message(error)
    }

    async fn applied(
        &mut self,
        after: &mut After<'_>,
        _response: WriteResponse,
    ) -> Result<Applied> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "hold release was applied without a plan",
            ));
        };
        // The runner calls this only after a 204: any other answer is an
        // unclear outcome there (`cli::run_write`).
        let session = &mut after.session;
        let check = hold_get_command(&session.account.email, planned.case, &planned.hold);
        let gone = match self.wait {
            None => {
                let _ = writeln!(
                    session.env.stderr,
                    "notice: Graph accepted the release; the policy may read as pending deletion \
                     for a while. Check it with '{check}'"
                );
                Value::Null
            }
            Some(timing) => match wait_until_gone(session, &planned, timing).await? {
                Waited::Gone => {
                    let _ = writeln!(
                        session.env.stderr,
                        "notice: hold {} can no longer be read by its id; this does not show that \
                         each mailbox and site has left the hold, which follows the workloads' own \
                         processing (Docs)",
                        planned.hold
                    );
                    Value::Bool(true)
                }
                Waited::Stopped(produced) => return Ok(Applied::Produced(produced)),
            },
        };
        close_notice(session, planned.case).await;
        Ok(Applied::result(json!({
            "deleteAccepted": true,
            "policyGone": gone,
            "holdId": planned.hold.as_str(),
            "sources": planned.sources,
        })))
    }

    /// After an unclear outcome: one read of the policy by its id. The
    /// request is never sent again.
    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some(planned) = self.planned.clone() else {
            return Ok(Reconciled::default());
        };
        let hold = &planned.hold;
        let check = hold_get_command(&preflight.account.email, planned.case, hold);
        let read = preflight
            .graph
            .get(
                &ReadRoute::LegalHold(planned.case, hold.clone()),
                &Query::new(),
                preflight.log,
            )
            .await;
        let note = match read {
            Ok(_) => format!(
                "Hold {hold} is still present: it still reads by its id, so the release may not \
                 have been applied, or not yet; check it with '{check}'."
            ),
            Err(error) if error.graph_status() == Some(404) => format!(
                "Hold {hold}: the policy no longer reads by its id. That does not show that each \
                 mailbox and site has left the hold."
            ),
            // A broken sign-in too: this note keeps the hold get command,
            // which the runner's generic note would lose.
            Err(error) => format!(
                "Reading hold {hold} failed ({}), so whether it was released is unknown; check it \
                 with '{check}'.",
                failure_text(&error)
            ),
        };
        Ok(Reconciled {
            candidates: Vec::new(),
            notes: vec![note],
        })
    }
}

/// How `--wait` ended, when it did not fail.
enum Waited {
    Gone,
    /// The deadline or Ctrl-C: the command's own document.
    Stopped(Produced),
}

/// Reads the policy until Graph answers 404 (`Poller::until_gone`). A read
/// that fails in a way a later read may not changes nothing (`poll.rs`);
/// any other failure ends the command with exit 1, since it proves
/// nothing, and the error keeps Graph's code and status but not its
/// message.
async fn wait_until_gone(
    session: &mut Session<'_>,
    planned: &PlannedRelease,
    timing: Timing,
) -> Result<Waited> {
    let started = session.env.clock.elapsed();
    let clock = session.env.clock.clone();
    let interrupt = session.env.interrupt.clone();
    let graph = session.graph.clone();
    let poller = Poller {
        graph: &graph,
        clock: clock.as_ref(),
        interrupt: interrupt.as_ref(),
        timing,
        not_found_grace: None,
    };
    let show_progress = session.env.stderr_is_terminal && !session.verbose;
    let shown_id: String = planned.hold.as_str().chars().take(8).collect();
    let mut progress = |waited: Duration, log: &mut (dyn Write + Send)| {
        if show_progress {
            let _ = writeln!(
                log,
                "hold {shown_id}…: still reads · {}",
                elapsed_text(waited)
            );
        }
    };
    let route = ReadRoute::LegalHold(planned.case, planned.hold.clone());
    let check = hold_get_command(&session.account.email, planned.case, &planned.hold);
    let end = poller
        .until_gone(&route, &mut session.env.stderr, &mut progress)
        .await
        .map_err(|error| {
            if error.is_token_unavailable() {
                return error;
            }
            without_graph_message(error).context(format!(
                "Graph accepted the release of hold {}, but a read of the policy during the wait \
                 failed, so whether it is gone is unknown; check it with '{check}'",
                planned.hold
            ))
        })?;
    let waited = clock.elapsed().saturating_sub(started);
    Ok(match end {
        GoneEnd::Gone => Waited::Gone,
        GoneEnd::TimedOut { present } => {
            Waited::Stopped(release_stopped(session, planned, waited, false, present))
        }
        GoneEnd::Interrupted { present } => {
            Waited::Stopped(release_stopped(session, planned, waited, true, present))
        }
    })
}

/// The release document at the `--wait` deadline (exit 5) or after Ctrl-C
/// (exit 130), `docs/SPEC.md` section 3.5.
fn release_stopped(
    session: &mut Session<'_>,
    planned: &PlannedRelease,
    waited: Duration,
    interrupted: bool,
    present: bool,
) -> Produced {
    let account = shell_word(&session.account.email);
    let resume = vec![format!(
        "purview --account={account} hold get {} --hold-id={}",
        planned.case,
        shell_word(planned.hold.as_str())
    )];
    let (exit_code, code, verb) = if interrupted {
        (130, "Interrupted", "interrupted")
    } else {
        (5, "WaitTimeout", "stopped waiting")
    };
    // "Still read" only when a read returned the policy: a wait whose
    // reads all failed, or that read nothing, shows nothing either way.
    let state = if present {
        "and the policy still read by its id at the last read"
    } else {
        "but whether the policy is gone could not be confirmed, because the last read failed or \
         none completed"
    };
    let message = format!(
        "{verb} after {}; the release was accepted, {state}",
        elapsed_text(waited)
    );
    if session.output.format == OutputFormat::Json {
        return Produced {
            exit_code,
            document: Some(json!({
                "caseId": planned.case.to_string(),
                "holdId": planned.hold.as_str(),
                "elapsedSeconds": waited.as_secs(),
                "resume": resume,
                "error": {"code": code, "status": 0, "message": message},
            })),
        };
    }
    let _ = writeln!(
        session.env.stderr,
        "{message}. Check hold {} with: {}",
        planned.hold,
        crate::output::sanitize(&resume[0])
    );
    Produced {
        exit_code,
        document: None,
    }
}

/// After the request, the case's custodians, non-custodial data sources
/// and legal holds are each read to their last page. Only when all three
/// are complete and empty does a notice say the case can be closed; any
/// other outcome says nothing, and nothing here fails the command.
async fn close_notice(session: &mut Session<'_>, case: CaseId) {
    for (_, route) in hold_reads(case) {
        let read = session
            .graph
            .list(&route, &Query::new(), &mut session.env.stderr)
            .await
            .and_then(crate::graph::Listing::complete);
        if !matches!(read, Ok(items) if items.is_empty()) {
            return;
        }
    }
    let _ = writeln!(
        session.env.stderr,
        "notice: case {case} has no holds, custodians or data sources left, so it can be closed \
         with 'purview case close {case}' if that command's other checks pass (the case's \
         naming.marker or --any-case)"
    );
}

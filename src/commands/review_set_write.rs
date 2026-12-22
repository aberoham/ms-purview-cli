//! `review-set create` and `review-set add` (`docs/SPEC.md` section 3.5,
//! phase 10, PR 10.2): make an empty review set in an active case, and copy
//! a search's results into one. Nothing here exports, updates or deletes a
//! review set, and no review set or item is ever removed: Purview offers no
//! way to (Docs).

use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::action::{check_search, started_since, ActionRun, Active, Checked, Sent};
use super::hold_write::active_case;
use super::report::{latest_estimate, size_check, Basis, SizeFactor};
use super::review_set::{list_error, resolve_review_set};
use super::{
    active_case_line, candidates, check_sent_text, matched_line, reconcile_notes, split_by_name,
    with_marker, without_graph_message, Produced, Session,
};
use crate::config::AccountRecord;
use crate::error::{PurviewError, Result};
use crate::graph::WriteResponse;
use crate::kql::GuardConfig;
use crate::model::requests::{
    AddToReviewSet, ConversationExpansion, CreateReviewSet, ItemsToInclude, SearchReference,
};
use crate::model::valid::{CaseKey, ReviewSetKey, SearchKey};
use crate::model::wire::{identity, option_set, OperationDetail, OperationRecord, ReviewSetRecord};
use crate::output::{sanitize, OutputFormat};
use crate::poll::Timing;
use crate::report::estimate::Collection;
use crate::report::volume::{VolumeLimits, VolumeUse};
use crate::report::ReportLimits;
use crate::routes::{CaseId, OperationId, Query, ReadRoute, ReviewSetId, SearchId};
use crate::safety::{
    After, Applied, Blocked, PlanText, Planned, Preflight, Reconciled, WriteCommand, WritePlan,
    WriteSettings,
};
use crate::sources::{Intended, IntendedList};

/// The operation action of an add (Docs; Observed, PR 10.0).
pub const ADD_ACTION: &str = "addToReviewSet";
/// The actions the duplicate check, `--after-running` and reconciliation
/// look at.
pub const ADD_ACTIONS: [&str; 1] = [ADD_ACTION];
/// The longest review set name Graph takes (Docs: `displayName`, at most
/// 64 characters).
pub const NAME_MAX: usize = 64;
/// How far before the end of the recheck an add's operation may have been
/// created, for clock differences: the window `started_since` uses.
pub(crate) const CLOCK_SKEW: chrono::Duration = chrono::Duration::minutes(5);
/// Candidates reconciliation reads one by one for their options.
pub(crate) const RESOLVE_AT_MOST: usize = 10;

/// The fixed note on an add's candidates and verified result.
const UNREAD_NOTE: &str = "Graph does not show which review set and search an add used: its \
     reviewSet and search read null while it runs and are absent once it finishes, and every \
     way tried to read them was refused (Observed, PR 10.0). The tool relies on the Location \
     header of its own request";

/// The name a person types to approve: the review set's display name, or
/// its id when the name is `null` or the terminal would show it as nothing.
fn typed_name(set: &ReviewSetId, name: Option<&str>) -> String {
    name.filter(|name| !sanitize(name).trim().is_empty())
        .map_or_else(|| set.as_str().to_owned(), str::to_owned)
}

/// The review set's `displayName` as read: a string, or `None` for `null`.
/// A missing key or a value of another type cannot be pinned for the check
/// after approval, so it refuses with `ReviewSetPrecheckFailed`, as
/// `hold release` refuses an unreadable policy name.
pub(crate) fn readable_name(set: &ReviewSetId, record: &ReviewSetRecord) -> Result<Option<String>> {
    match record.raw.get("displayName") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(name)) => Ok(Some(name.clone())),
        _ => Err(PurviewError::ReviewSetPrecheckFailed(format!(
            "review set {} has a displayName that is missing or not a string, so its name \
             cannot be shown or checked again after approval; nothing was sent",
            sanitize(set.as_str())
        ))),
    }
}

/// The search's `displayName` as read, kept for the check after approval:
/// the JSON value itself, so that a missing key, `null` and a string all
/// compare as they are.
fn search_name(checked: &Checked) -> Value {
    checked
        .search
        .record
        .raw
        .get("displayName")
        .cloned()
        .unwrap_or(Value::Null)
}

/// `purview review-set list <case>`, as the signed-in account.
fn list_command(account: &str, case: CaseId) -> String {
    format!(
        "purview --account={} review-set list {case}",
        super::operation::shell_word(account)
    )
}

/// `id (created date)` for each review set, never its name.
fn set_candidates(sets: &[ReviewSetRecord]) -> String {
    candidates(sets.iter().map(|set| {
        (
            set.id
                .as_deref()
                .and_then(ReviewSetId::parse)
                .map(|id| id.to_string()),
            String::new(),
            set.created_date_time,
        )
    }))
}

/// The case's review-set list, read to its last page, holds no review set
/// named `name`: how many it lists. A review set with the name is
/// `ReviewSetNameInUse`; a list that cannot be read in full, or an entry
/// whose name cannot be read, is `ReviewSetPrecheckFailed`; a first page
/// that fails is Graph's error without its message, and a broken sign-in
/// stays its own error.
async fn name_free(preflight: &mut Preflight<'_>, case: CaseId, name: &str) -> Result<usize> {
    let (listing, failure) = preflight
        .graph
        .list_partial(&ReadRoute::ReviewSets(case), &Query::new(), preflight.log)
        .await
        .map_err(|error| {
            list_error(error)
                .context("checking whether a review set in the case has the name already")
        })?;
    let incomplete = |why: String| {
        PurviewError::ReviewSetPrecheckFailed(format!(
            "the review-set list of case {case} cannot be read in full, so it cannot be shown \
             that no review set has the name: {why}; nothing was sent"
        ))
    };
    let items = match failure {
        Some(error) if error.is_token_unavailable() => return Err(error),
        Some(error) => {
            return Err(incomplete(format!(
                "a read failed ({})",
                super::case::failure_text(&error)
            )))
        }
        None => listing
            .complete()
            .map_err(|error| incomplete(error.to_string()))?,
    };
    let listed = items.len();
    let (matches, unreadable) = split_by_name(items, name);
    if unreadable > 0 {
        return Err(PurviewError::ReviewSetPrecheckFailed(format!(
            "{unreadable} entries of the review-set list of case {case} have a display name that \
             cannot be read, so it cannot be shown that none has the name; nothing was sent"
        )));
    }
    if !matches.is_empty() {
        let sets: Vec<ReviewSetRecord> = matches
            .into_iter()
            .filter_map(ReviewSetRecord::from_value)
            .collect();
        return Err(PurviewError::ReviewSetNameInUse(format!(
            "{} in case {case} already {} the name; nothing was sent: {}. Choose another --name, \
             or add to that review set with 'purview review-set add <case> --review-set-id=<id> \
             <search>'",
            if sets.len() == 1 {
                "a review set".to_owned()
            } else {
                format!("{} review sets", sets.len())
            },
            if sets.len() == 1 { "has" } else { "have" },
            set_candidates(&sets)
        )));
    }
    Ok(listed)
}

/// `review-set create <case> --name NAME [--description TEXT]`.
pub struct ReviewSetCreate {
    case: CaseKey,
    name: String,
    description: Option<String>,
    marker: Option<String>,
    expect_digest: Option<String>,
    /// The case and the name planned, for the recheck and reconciliation.
    planned: Option<(CaseId, String)>,
}

impl ReviewSetCreate {
    /// `name` and `description` are checked by `cli` before sign-in.
    pub fn new(case: CaseKey, name: String, description: Option<String>) -> Self {
        Self {
            case,
            name,
            description,
            marker: None,
            expect_digest: None,
            planned: None,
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
impl WriteCommand for ReviewSetCreate {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        check_sent_text("naming.marker", &settings.naming.marker)?;
        self.marker = Some(settings.naming.marker.clone());
        Ok(())
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let marker = self
            .marker
            .clone()
            .ok_or_else(|| PurviewError::message("review-set create ran without its checks"))?;
        // Checked whole, as sent, before any read: `--description` and the
        // marker were each checked alone.
        let description = with_marker(self.description.clone().unwrap_or_default(), &marker);
        check_sent_text(
            "the review set description with naming.marker",
            &description,
        )?;
        let case = active_case(preflight, &self.case, "no review set can be made in it").await?;
        let listed = name_free(preflight, case.id, &self.name).await?;
        let plan = WritePlan::create_review_set(
            PlanText {
                command: "review-set create",
                account: preflight.account.email.clone(),
                tenant: preflight.account.tenant_id.clone(),
                effects: vec![
                    format!(
                        "Creates an empty review set in case {}. Purview says a review set cannot \
                         be deleted from its case (Docs).",
                        case.id
                    ),
                    "Adds nothing to it: 'purview review-set add' copies a search's results \
                     into it."
                        .to_owned(),
                ],
                warnings: Vec::new(),
                preflight: vec![
                    active_case_line(case.id, &self.case),
                    Value::String(format!(
                        "review sets listed in the case: {listed}; none has this name"
                    )),
                ],
            },
            case.id,
            &CreateReviewSet {
                display_name: &self.name,
                description: &description,
            },
        )?
        // The name and description come from the flags and naming.marker
        // alone.
        .with_own_text();
        self.planned = Some((case.id, self.name.clone()));
        Ok(Planned::Write(plan))
    }

    /// The case and its review-set names again, after approval: the case
    /// must still be active and no review set may have taken the name.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some((case, name)) = self.planned.clone() else {
            return Err(PurviewError::message(
                "review-set create was approved without a plan",
            ));
        };
        active_case(
            preflight,
            &CaseKey::Id(case),
            "no review set can be made in it",
        )
        .await
        .map_err(|error| error.context("reading the case again after approval"))?;
        name_free(preflight, case, &name)
            .await
            .map_err(|error| match error {
                error @ PurviewError::ReviewSetNameInUse(_) => error,
                error => error.context("reading the case's review sets again after approval"),
            })?;
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let Some((case, _)) = self.planned else {
            return Err(PurviewError::message(
                "review-set create was applied without a plan",
            ));
        };
        let account = after.session.account.email.clone();
        let log = &mut after.session.env.stderr;
        if response.status != 201 {
            let _ = writeln!(
                log,
                "warning: Graph answered HTTP {}, where 201 was observed",
                response.status
            );
        }
        // The id comes from the answer's body; the Location header of a
        // create named another host (Observed, PR 10.0) and is never read.
        let body = response.body.unwrap_or(Value::Null);
        let id = ReviewSetRecord::from_value(body.clone())
            .and_then(|set| set.id)
            .and_then(|id| ReviewSetId::parse(&id));
        match &id {
            Some(id) => {
                let _ = writeln!(
                    log,
                    "notice: review set {} created; add a search's results with 'purview \
                     --account={} review-set add {case} --review-set-id={} <search> \
                     --no-teams-context'",
                    sanitize(id.as_str()),
                    super::operation::shell_word(&account),
                    super::operation::shell_word(id.as_str())
                );
            }
            None => {
                let _ = writeln!(
                    log,
                    "warning: Graph's answer carries no usable review set id; '{}' lists the \
                     new review set",
                    list_command(&account, case)
                );
            }
        }
        Ok(Applied::result(body))
    }

    /// An unclear create: the case's review sets with the planned name, as
    /// candidates, by id and creation date only.
    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some((case, name)) = self.planned.clone() else {
            return Ok(Reconciled::default());
        };
        let (listing, failure) = preflight
            .graph
            .list_partial(&ReadRoute::ReviewSets(case), &Query::new(), preflight.log)
            .await
            .map_err(without_graph_message)?;
        let incomplete = failure.is_some() || listing.stopped.is_some();
        let (matches, unreadable) = split_by_name(listing.items, &name);
        let sets: Vec<ReviewSetRecord> = matches
            .into_iter()
            .filter_map(ReviewSetRecord::from_value)
            .collect();
        let candidates: Vec<String> = sets
            .iter()
            .map(|set| {
                format!(
                    "review set {} in case {case}",
                    set_candidates(std::slice::from_ref(set))
                )
            })
            .collect();
        Ok(Reconciled {
            notes: reconcile_notes(
                "review set",
                candidates.is_empty(),
                incomplete,
                failure.as_ref(),
                unreadable,
                list_command(&preflight.account.email, case),
            ),
            candidates,
        })
    }
}

/// The flags of `review-set add`, checked by `cli`.
#[derive(Debug, Clone)]
pub struct AddFlags {
    pub case: CaseKey,
    pub set: ReviewSetId,
    pub search: SearchKey,
    /// `--teams-context` (true) or `--no-teams-context` (false): exactly one
    /// is required.
    pub teams_context: bool,
    /// `--include-partially-indexed`.
    pub partially_indexed: bool,
    pub allow_generic: bool,
    pub allow_large: bool,
    /// `--reason`, for either override.
    pub reason: Option<String>,
    pub agreed_terms: Vec<String>,
    pub expect_digest: Option<String>,
    pub allow_concurrent: bool,
    pub after_running: bool,
    pub no_wait: bool,
    pub no_download: bool,
    pub timing: Timing,
    pub out: Option<PathBuf>,
}

/// What an add sends, beside its search: the options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Options {
    items: ItemsToInclude,
    teams_context: bool,
}

impl Options {
    fn body(self, search: SearchId) -> AddToReviewSet {
        AddToReviewSet {
            search: SearchReference { id: search },
            items_to_include: self.items,
            additional_data_options: self.teams_context.then_some(ConversationExpansion),
        }
    }

    /// `additionalDataOptions` as sent: `null` when left out.
    fn additional(self) -> Value {
        if self.teams_context {
            json!(ConversationExpansion::VALUE)
        } else {
            Value::Null
        }
    }

    /// Whether `detail` echoes these options, each compared as a set; a
    /// property that is not a string is not these options.
    fn echoed(self, items: Option<&Value>, additional: Option<&Value>) -> bool {
        let sent_items = option_set(Some(&json!(self.items.as_str())));
        let sent_additional = option_set(Some(&self.additional()));
        let (Some(got_items), Some(got_additional)) = (option_set(items), option_set(additional))
        else {
            return false;
        };
        sent_items == Some(got_items) && sent_additional == Some(got_additional)
    }
}

/// What a relationship of an add's operation gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Related {
    /// An object holding an id that `parse` accepts.
    Id(String),
    /// Absent, `null`, or an object or value with no string id: nothing to
    /// compare.
    Unread,
    /// An id that `parse` refuses, which is no id the tool sends.
    Unusable,
}

/// The `key` relationship (`reviewSet` or `search`) of an operation.
pub(crate) fn related(raw: &Value, key: &str, parse: fn(&str) -> Option<String>) -> Related {
    // Only an absent or null relationship, or one with an absent or null
    // id, is not given. Anything else that is not an id the tool accepts
    // is there and is not the one sent.
    match raw.get(key) {
        None | Some(Value::Null) => Related::Unread,
        Some(Value::Object(related)) => match related.get("id") {
            None | Some(Value::Null) => Related::Unread,
            Some(Value::String(id)) => parse(id).map_or(Related::Unusable, Related::Id),
            Some(_) => Related::Unusable,
        },
        Some(_) => Related::Unusable,
    }
}

pub(crate) fn set_id(text: &str) -> Option<String> {
    ReviewSetId::parse(text).map(|id| id.to_string())
}

fn search_id(text: &str) -> Option<String> {
    SearchId::parse(text).map(|id| id.to_string())
}

/// How an id Graph gives compares with the one sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SameId {
    /// The same id, by the rule paging links follow
    /// (`routes::same_opaque_text`): equal exactly, or two GUIDs in
    /// hyphenated form equal ignoring ASCII case.
    Same,
    /// Not the same text, but the same GUID once both are parsed as one:
    /// 32 bare digits or braces against the hyphenated form. A review set
    /// id is opaque, so the tool cannot say it is the same set, and
    /// cannot rule it out: each use fails closed.
    Maybe,
    Different,
}

/// Compares `found`, an id Graph gave, with `sent`.
pub(crate) fn compare_id(found: &str, sent: &str) -> SameId {
    if crate::routes::same_opaque_text(found, sent) {
        return SameId::Same;
    }
    match (uuid::Uuid::parse_str(found), uuid::Uuid::parse_str(sent)) {
        (Ok(found), Ok(sent)) if found == sent => SameId::Maybe,
        _ => SameId::Different,
    }
}

/// Why an operation is not verified as the one sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotVerified {
    /// A value the check compares is present and is not the one sent.
    Differs(String),
    /// Nothing differs, but the record does not carry a value the check
    /// compares (absent or `null`).
    Missing(String),
}

impl NotVerified {
    /// The reason, in fixed text.
    pub fn why(&self) -> &str {
        match self {
            Self::Differs(why) | Self::Missing(why) => why,
        }
    }
}

/// The note on an operation that finished without succeeding and whose
/// record did not carry the values the operation check compares.
pub fn failed_unverified(case: CaseId) -> String {
    format!(
        "the operation the request's Location header named finished without succeeding, and \
         its record did not carry every value the tool compares with what it sent, so the tool \
         could not confirm that it is the operation this request started; the request sent may \
         still be running. Nothing was downloaded. Check 'purview operation list {case}' \
         before sending again"
    )
}

/// The creator and creation-time checks an add and an export share: what
/// differs, and what is missing, each in fixed text.
pub(crate) fn creator_and_time(
    record: &OperationRecord,
    account: &AccountRecord,
    since: DateTime<Utc>,
    since_text: &str,
) -> (Vec<String>, Vec<String>) {
    let (mut differs, mut missing) = (Vec::new(), Vec::new());
    // Only a value that is absent or null is missing: one that is there in
    // a form the tool does not read is not the value expected.
    let given = |value: Option<&Value>| value.is_some_and(|value| !value.is_null());
    let creator = record.raw.get("createdBy");
    let user = creator.and_then(|creator| creator.get("user"));
    let unreadable_creator = given(creator) && !creator.is_some_and(Value::is_object)
        || given(user) && !user.is_some_and(Value::is_object)
        || given(user.and_then(|user| user.get("id")));
    match record.created_by.as_ref().and_then(identity::user_id) {
        None if unreadable_creator => {
            differs.push("its createdBy gives no user id the tool can read".to_owned());
        }
        None => missing.push("its createdBy carries no user id".to_owned()),
        Some(id) if account.oid.is_empty() || !id.eq_ignore_ascii_case(&account.oid) => {
            differs.push("its createdBy is not the signed-in account's object id".to_owned())
        }
        Some(_) => {}
    }
    match record.created_date_time {
        None if given(record.raw.get("createdDateTime")) => {
            differs.push("its createdDateTime is not a time the tool can read".to_owned());
        }
        None => missing.push("its createdDateTime is missing".to_owned()),
        Some(created) if created < since => differs.push(format!(
            "its createdDateTime is earlier than {since_text}, five minutes before the checks \
             after approval ended"
        )),
        Some(_) => {}
    }
    (differs, missing)
}

/// The first difference, else the first missing value, else nothing.
pub(crate) fn not_verified(
    differs: Vec<String>,
    missing: Vec<String>,
) -> std::result::Result<(), NotVerified> {
    match (differs.into_iter().next(), missing.into_iter().next()) {
        (Some(why), _) => Err(NotVerified::Differs(why)),
        (None, Some(why)) => Err(NotVerified::Missing(why)),
        (None, None) => Ok(()),
    }
}

/// An add operation's `reviewSet` and `search` as `operation get` shows
/// them: each id when Graph gives one the tool accepts, else `null`, and
/// `relationships`, `unread` unless both are ids.
pub(crate) fn shown_relationships(raw: &Value) -> (Value, Value, &'static str) {
    let id = |related: Related| match related {
        Related::Id(id) => (json!(id), true),
        _ => (Value::Null, false),
    };
    let (set, set_read) = id(related(raw, "reviewSet", set_id));
    let (search, search_read) = id(related(raw, "search", search_id));
    let read = if set_read && search_read {
        "read"
    } else {
        "unread"
    };
    (set, search, read)
}

/// Whether `record` is an add to a review set by its action.
pub(crate) fn is_add(record: &OperationRecord) -> bool {
    record.action.as_deref() == Some(ADD_ACTION)
}

/// The weaker operation check of an add (`docs/SPEC.md` section 3.5,
/// "Sending and after"), with what was sent.
#[derive(Debug, Clone)]
pub struct AddCheck {
    set: ReviewSetId,
    search: SearchId,
    options: Options,
    /// Five minutes before the end of the recheck: the earliest
    /// `createdDateTime` accepted.
    since: DateTime<Utc>,
}

impl AddCheck {
    /// What was sent, for a result or a stopped run. Every value is a
    /// validated id or a fixed option, so none is wrapped.
    pub fn sent(&self) -> Value {
        json!({
            "reviewSetId": self.set.as_str(),
            "searchId": self.search.to_string(),
            "itemsToInclude": self.options.items.as_str(),
            "additionalDataOptions": self.options.additional(),
        })
    }

    fn since_text(&self) -> String {
        // With its fraction, when it has one: the limit the check applies.
        self.since
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
    }

    /// Checks `record`, already shown to be an add with add detail, against
    /// what was sent: `read` or `unread` for its relationships, or why it
    /// is not this add, in fixed text.
    pub fn verify(
        &self,
        record: &OperationRecord,
        account: &AccountRecord,
    ) -> std::result::Result<&'static str, NotVerified> {
        let Some(OperationDetail::AddToReviewSet(detail)) = record.detail() else {
            return Err(NotVerified::Differs("it has no add detail".into()));
        };
        let (mut differs, mut missing) =
            creator_and_time(record, account, self.since, &self.since_text());
        let (items, additional) = (
            detail.items_to_include.as_ref(),
            detail.additional_data_options.as_ref(),
        );
        // Each option on its own: one that is absent is missing, not a
        // difference, whatever the other says.
        for (sent, got, name) in [
            (json!(self.options.items.as_str()), items, "itemsToInclude"),
            (
                self.options.additional(),
                additional,
                "additionalDataOptions",
            ),
        ] {
            let sent = option_set(Some(&sent));
            if sent.is_some() && option_set(got) == sent {
                continue;
            }
            if got.is_none_or(Value::is_null) {
                missing.push(format!("it gives no {name}"));
            } else {
                differs.push(
                    "its itemsToInclude or additionalDataOptions are not the ones sent".to_owned(),
                );
            }
        }
        let mut unread = false;
        for (related, sent, what) in [
            (
                related(&record.raw, "reviewSet", set_id),
                self.set.as_str().to_owned(),
                "review set",
            ),
            (
                related(&record.raw, "search", search_id),
                self.search.to_string(),
                "search",
            ),
        ] {
            let same = match &related {
                Related::Id(id) => Some(compare_id(id, &sent)),
                Related::Unread => None,
                Related::Unusable => Some(SameId::Different),
            };
            match same {
                Some(SameId::Same) => {}
                // An id that may be the one sent is not a mismatch, and
                // not one the tool can say it read.
                Some(SameId::Maybe) | None => unread = true,
                Some(SameId::Different) => {
                    differs.push(format!("it names another {what} than the one sent"));
                }
            }
        }
        not_verified(differs, missing)?;
        Ok(if unread { "unread" } else { "read" })
    }

    /// A stopped run's document with what was sent: after the `POST` and
    /// before the operation finished, `verified` false; during the
    /// download, true.
    pub fn stopped(
        &self,
        session: &mut Session<'_>,
        produced: Produced,
        verified: bool,
    ) -> Produced {
        if session.output.format == OutputFormat::Json {
            let mut produced = produced;
            if let Some(Value::Object(document)) = produced.document.as_mut() {
                document.insert("verified".into(), json!(verified));
                document.insert("sent".into(), self.sent());
                document.insert("earliestCreatedDateTime".into(), json!(self.since_text()));
            }
            return produced;
        }
        let state = if verified {
            "The operation was verified; some of its files may already be in the data directory."
        } else {
            "The add was submitted and is not verified: check the operation's createdBy, \
             createdDateTime and options against what was sent."
        };
        let _ = writeln!(
            session.env.stderr,
            "{state} Sent: review set {}, search {}, itemsToInclude {}, additionalDataOptions {}; \
             earliest creation time accepted: {}",
            sanitize(self.set.as_str()),
            self.search,
            self.options.items.as_str(),
            if self.options.teams_context {
                ConversationExpansion::VALUE
            } else {
                "none"
            },
            self.since_text()
        );
        produced
    }
}

/// `review-set add <case> --review-set-id ID <search>`.
pub struct ReviewSetAdd {
    flags: AddFlags,
    guard: Option<GuardConfig>,
    overridden_agreed: Vec<String>,
    limits: Option<ReportLimits>,
    volume: Option<VolumeLimits>,
    planned: Option<PlannedAdd>,
    /// The end of the recheck, less five minutes.
    since: Option<DateTime<Utc>>,
    /// Whether an `--after-running` wait ran, so that later reads listen
    /// for Ctrl-C.
    waited: bool,
    /// The ids of the case's operations as listed after approval, or,
    /// when those checks do not list (`--allow-concurrent`), as the plan
    /// listed them.
    existed: Vec<String>,
}

/// What the plan has read when the search check (and any wait) ends.
struct First {
    guard: GuardConfig,
    case: crate::model::valid::CaseRef,
    set: ReviewSetId,
    set_record: ReviewSetRecord,
    checked: Checked,
    listed: Option<Vec<Active>>,
}

/// Refuses an account whose object id is empty: the operation check after
/// an add compares the operation's creator with it, so it could never
/// pass, after an add that cannot be undone. Loading a credential already
/// refuses one without an object id, and the account file must match it;
/// this keeps the add safe if that ever changes. The message names no
/// value.
pub(crate) fn require_object_id(account: &AccountRecord) -> Result<()> {
    if account.oid.trim().is_empty() {
        return Err(PurviewError::message(
            "the signed-in account records no object id, which the check of the operation after \
             the request needs; nothing was sent. Sign in again with 'purview auth login'",
        ));
    }
    Ok(())
}

/// Ctrl-C after an `--after-running` wait, before the add was sent.
fn interrupted_after_wait(case: CaseId) -> Planned {
    let message = format!(
        "interrupted after the wait for the unfinished adds to a review set of case {case}, \
         before the add was sent; nothing was sent. Run the command again"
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
struct PlannedAdd {
    case: CaseId,
    set: ReviewSetId,
    set_name: Option<String>,
    search: SearchId,
    search_name: Value,
    query: String,
    narrowed: bool,
    sources: Option<IntendedList>,
    basis: Basis,
}

impl ReviewSetAdd {
    pub fn new(flags: AddFlags) -> Self {
        Self {
            flags,
            guard: None,
            overridden_agreed: Vec::new(),
            limits: None,
            volume: None,
            planned: None,
            since: None,
            waited: false,
            existed: Vec::new(),
        }
    }

    fn options(&self) -> Options {
        Options {
            items: if self.flags.partially_indexed {
                ItemsToInclude::WithPartiallyIndexed
            } else {
                ItemsToInclude::SearchHits
            },
            teams_context: self.flags.teams_context,
        }
    }

    fn generic_reason(&self) -> Option<&str> {
        self.flags
            .allow_generic
            .then_some(self.flags.reason.as_deref())
            .flatten()
    }

    fn size_factor(&self, query: &str) -> SizeFactor {
        SizeFactor::of(
            self.volume.unwrap_or_default(),
            self.flags.teams_context,
            super::action::excludes_teams(query),
        )
    }

    /// The plan after the search check (and any `--after-running` wait).
    async fn plan_from(&mut self, preflight: &mut Preflight<'_>, first: First) -> Result<Planned> {
        let First {
            guard,
            case,
            set,
            set_record,
            checked,
            listed,
        } = first;
        // Under --after-running the wait can be long: the case and the
        // review set are read again, so the plan shows them as they are now
        // and asks for the name the review set has now.
        let (case, set, set_record) = if listed.is_some() {
            let case = active_case(
                preflight,
                &CaseKey::Id(case.id),
                "nothing can be added to its review sets",
            )
            .await?;
            let (set, record, _) = resolve_review_set(
                preflight.graph,
                case.id,
                &ReviewSetKey::Id(set),
                preflight.log,
            )
            .await?;
            (case, set, record)
        } else {
            (case, set, set_record)
        };
        let set_name = readable_name(&set, &set_record)?;
        let active = match listed {
            Some(active) => active,
            None => {
                let items = preflight
                    .graph
                    .list(
                        &ReadRoute::Operations(case.id),
                        &Query::new(),
                        preflight.log,
                    )
                    .await?
                    .complete()
                    .map_err(|error| error.context("listing the case's operations"))?;
                // Kept for the operation check when the checks after
                // approval do not list (--allow-concurrent): an operation
                // listed here existed before the request.
                self.existed = super::action::listed_ids(&items);
                super::action::active_among(items, &ADD_ACTIONS)
                    .into_iter()
                    .map(|(active, _)| active)
                    .collect()
            }
        };
        let search = checked.search.id;
        let basis = latest_estimate(
            preflight.graph,
            case.id,
            &checked.search,
            self.flags.partially_indexed,
            preflight.log,
        )
        .await?;
        let limit = self.volume.unwrap_or_default().max_export_size;
        let (size_block, size_warning, size_line) = size_check(
            &basis,
            limit,
            self.size_factor(&checked.query),
            self.flags.allow_large,
            search,
        );
        let options = self.options();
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
        if self.flags.allow_large {
            if let Some(reason) = &self.flags.reason {
                warnings.push(format!("--allow-large is given for this reason: {reason}"));
            }
        }
        warnings.extend(crate::kql::guard::agreed_line(&self.flags.agreed_terms));
        warnings.extend(crate::kql::guard::overridden_agreed_warning(
            &self.overridden_agreed,
        ));
        warnings.extend(crate::kql::guard::uncommon_count_warning_in(
            checked.uncommon.len(),
            if checked.sources.is_some() {
                "the named sources"
            } else {
                "every mailbox"
            },
        ));
        warnings.extend(super::action::copilot_warning_review_set(&checked.query));
        warnings.extend(crate::kql::guard::participants_warning(
            &checked.query,
            &guard,
        ));
        warnings.extend(crate::kql::guard::near_lines_of(&checked.query));
        warnings.extend(super::action::channel_warning(
            &checked.query,
            checked.sources.as_ref(),
        ));
        if super::action::excludes_teams(&checked.query) {
            warnings.push(
                "The search excludes Teams messages, so this choice is expected to add no Teams \
                 context."
                    .into(),
            );
        }
        for operation in &active {
            warnings.push(format!(
                "add to a review set {} in the case may be a duplicate: the operation list does \
                 not say which review set or search an add uses",
                operation.describe()
            ));
        }
        let concurrent = (!active.is_empty() && !self.flags.allow_concurrent)
            .then(|| Blocked::Concurrent(concurrent_message(case.id, &active)));
        let mut lines = vec![active_case_line(case.id, &self.flags.case)];
        lines.push(json!({
            "reviewSet": set.as_str(),
            "displayName": set_record.raw.get("displayName").cloned().unwrap_or(Value::Null),
        }));
        lines.extend(search_lines(&checked));
        lines.extend([
            Value::String(checked.guard_line()),
            Value::String(size_line),
            Value::String(format!("itemsToInclude: {}", options.items.as_str())),
            Value::String(
                if options.teams_context {
                    "Teams context: on (additionalDataOptions messageConversationExpansion)"
                } else {
                    "Teams context: off (no additionalDataOptions)"
                }
                .into(),
            ),
            Value::String(if active.is_empty() {
                "adds to a review set not yet finished in the case: none".into()
            } else {
                format!(
                    "adds to a review set not yet finished in the case: {}",
                    active.len()
                )
            }),
        ]);
        let mut effects = vec![
            "Copies the search's results into the review set. Items cannot be removed from a \
             review set, and the review set cannot be deleted (Docs)."
                .to_owned(),
            format!(
                "Runs search {search} over {} and adds its results to review set {} in case {}.",
                checked.scope_text(),
                sanitize(set.as_str()),
                case.id
            ),
        ];
        if self.downloads() {
            effects.push(
                "Downloads the add's report files into the directory the result names; no \
                 report parser is applied to them."
                    .to_owned(),
            );
        }
        effects.push("Changes no mailbox and places no hold.".to_owned());
        let plan = WritePlan::add_to_review_set(
            PlanText {
                command: "review-set add",
                account: preflight.account.email.clone(),
                tenant: preflight.account.tenant_id.clone(),
                effects,
                warnings,
                preflight: lines,
            },
            case.id,
            set.clone(),
            &options.body(search),
            // The size comes first: --allow-concurrent does not cover it.
            size_block.or(concurrent),
        )?
        .with_typed_confirmation("review set name", typed_name(&set, set_name.as_deref()));
        self.planned = Some(PlannedAdd {
            case: case.id,
            set,
            set_name,
            search,
            search_name: search_name(&checked),
            query: checked.query.clone(),
            narrowed: checked.narrowed,
            sources: checked.sources.clone(),
            basis,
        });
        self.since = Some(preflight.clock.now() - CLOCK_SKEW);
        Ok(Planned::Write(plan))
    }

    /// The search through the action preflight, waiting out unfinished adds
    /// first under `--after-running`: the search, and the add operations
    /// the wait read last, or the stopped wait.
    async fn checked(
        &self,
        preflight: &mut Preflight<'_>,
        case: CaseId,
        guard: &GuardConfig,
    ) -> Result<std::result::Result<(Checked, Option<Vec<Active>>), Planned>> {
        let wait_started = preflight.clock.elapsed();
        let deadline = wait_started + self.flags.timing.timeout;
        let mut waited = false;
        loop {
            let (interrupt, clock) = (preflight.interrupt, preflight.clock);
            let email = preflight.account.email.clone();
            let case_key = CaseKey::Id(case);
            let read = check_search(
                preflight.graph,
                &case_key,
                &self.flags.search,
                guard,
                self.generic_reason(),
                preflight.log,
            );
            let checked = if waited {
                match super::action::bounded(interrupt, clock, deadline, read).await {
                    Ok(checked) => checked?,
                    Err(interrupted) => {
                        return Ok(Err(super::action::stopped_wait(
                            &email,
                            case,
                            "add to a review set",
                            interrupted,
                            clock.elapsed().saturating_sub(wait_started),
                            &[],
                        )))
                    }
                }
            } else {
                read.await?
            };
            if !self.flags.after_running || preflight.dry_run {
                return Ok(Ok((checked, None)));
            }
            match super::action::wait_for_active(
                preflight,
                case,
                &ADD_ACTIONS,
                "add to a review set",
                self.flags.timing,
                wait_started,
            )
            .await?
            {
                super::action::Waited::Stopped(stopped) => return Ok(Err(*stopped)),
                super::action::Waited::Finished => waited = true,
                super::action::Waited::Clear(active) => return Ok(Ok((checked, Some(active)))),
            }
        }
    }
}

/// The plan's lines for the search: its id, name and query in an object,
/// so that `--wrap-untrusted` wraps the tenant's text, and each named
/// source in an object under `namedSource`. Fixed text stays in plain
/// strings, which never hold a name, a query, an address or a URL.
fn search_lines(checked: &Checked) -> Vec<Value> {
    let mut lines = Vec::new();
    if checked.search_by_name {
        lines.push(matched_line("search", checked.search.id));
    }
    lines.push(json!({
        "search": checked.search.id.to_string(),
        "displayName": checked.search.record.raw.get("displayName").cloned().unwrap_or(Value::Null),
        "contentQuery": checked.query,
        "uncommonWords": checked.uncommon,
    }));
    lines.push(Value::String(format!(
        "search {}: dataSourceScopes {}",
        checked.search.id,
        super::action::ALL_TENANT_MAILBOXES
    )));
    match &checked.sources {
        None => lines.push(Value::String(
            "sources: the custodian, non-custodial and additional source lists are empty".into(),
        )),
        Some(list) => {
            lines.push(Value::String(format!(
                "sources: the custodian and non-custodial lists are empty, and the additional \
                 sources, read to the end, equal the intended list in the description: {}",
                list.summary()
            )));
            for (index, source) in list.sources().iter().enumerate() {
                let label = list.label(index);
                lines.push(match source {
                    Intended::Mailbox { id, mail } | Intended::Team { id, mail } => {
                        json!({"source": label, "id": id, "namedSource": mail})
                    }
                    Intended::OneDrive { id, url } => {
                        json!({"source": label, "id": id, "namedSource": url.as_str()})
                    }
                    Intended::Site { url } => json!({"source": label, "namedSource": url.as_str()}),
                });
            }
        }
    }
    lines
}

fn concurrent_message(case: CaseId, active: &[Active]) -> String {
    format!(
        "case {case} has {} add{} to a review set not yet finished that may be a duplicate ({}); \
         nothing was sent. Graph's operation records do not say which review set or search an \
         add uses (Observed, PR 10.0), so an add to another review set counts too. Wait for {} \
         with 'purview operation get {case} <op> --wait' or run the command with \
         --after-running, or, when you know every one listed is another add's, pass \
         --allow-concurrent to start this one",
        active.len(),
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
impl WriteCommand for ReviewSetAdd {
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
        VolumeUse::ExportSize
    }

    fn expected_digest(&self) -> Option<&str> {
        self.flags.expect_digest.as_deref()
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let guard = self
            .guard
            .clone()
            .ok_or_else(|| PurviewError::message("review-set add ran without its settings"))?;
        // The operation check after the send compares the operation's
        // creator with the account's object id. Without one it could never
        // pass, after an add that cannot be undone, so nothing is read or
        // sent.
        require_object_id(preflight.account)?;
        let case = active_case(
            preflight,
            &self.flags.case,
            "nothing can be added to its review sets",
        )
        .await?;
        let (set, set_record, _) = resolve_review_set(
            preflight.graph,
            case.id,
            &ReviewSetKey::Id(self.flags.set.clone()),
            preflight.log,
        )
        .await?;
        readable_name(&set, &set_record)?;
        let (checked, listed) = match self.checked(preflight, case.id, &guard).await? {
            Ok(found) => found,
            Err(stopped) => return Ok(stopped),
        };
        let waited = listed.is_some();
        let first = First {
            guard,
            case,
            set,
            set_record,
            checked,
            listed,
        };
        if !waited {
            return self.plan_from(preflight, first).await;
        }
        // The wait installed tokio's Ctrl-C handler, which stays after the
        // wait ends, so Ctrl-C no longer ends the process: every read left
        // before the send listens for it, here and in the check after
        // approval, and stops with nothing sent.
        self.waited = true;
        let interrupt = preflight.interrupt;
        let case = first.case.id;
        tokio::select! {
            biased;
            () = interrupt.wait() => Ok(interrupted_after_wait(case)),
            planned = self.plan_from(preflight, first) => planned,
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
            .ok_or_else(|| PurviewError::message("review-set add was approved without a plan"))?;
        tokio::select! {
            biased;
            () = interrupt.wait() => Ok(Some(interrupted_after_wait(case))),
            checked = self.recheck(preflight) => checked.map(|()| None),
        }
    }

    /// After approval: the case still active, the review set with the same
    /// name, the search as the plan showed it, its latest estimate within
    /// the limit and the one shown, and no new add, else nothing is sent.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let (Some(planned), Some(guard)) = (self.planned.clone(), self.guard.clone()) else {
            return Err(PurviewError::message(
                "review-set add was approved without a plan",
            ));
        };
        let case = planned.case;
        let search = planned.search;
        active_case(
            preflight,
            &CaseKey::Id(case),
            "nothing can be added to its review sets",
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
            self.generic_reason(),
            preflight.log,
        )
        .await
        .map_err(|error| {
            error.context(format!(
                "reading search {search} again after approval; nothing was sent"
            ))
        })?;
        if again.search.id != search || again.query != planned.query {
            return Err(changed("its query is not the one shown"));
        }
        if search_name(&again) != planned.search_name {
            return Err(changed("its name is not the one shown"));
        }
        if again.narrowed != planned.narrowed {
            return Err(changed("the guard's verdict is not the one shown"));
        }
        if again.sources != planned.sources {
            return Err(changed("its sources are not the ones shown"));
        }
        let basis = latest_estimate(
            preflight.graph,
            case,
            &again.search,
            self.flags.partially_indexed,
            preflight.log,
        )
        .await
        .map_err(|error| {
            error.context(format!(
                "reading the latest estimate of search {search} again after approval; nothing \
                 was sent"
            ))
        })?;
        let limit = self.volume.unwrap_or_default().max_export_size;
        // A size check that now blocks refuses with its own code first.
        if let (Some(blocked), _, _) = size_check(
            &basis,
            limit,
            self.size_factor(&again.query),
            self.flags.allow_large,
            search,
        ) {
            return Err(blocked.error());
        }
        if basis != planned.basis {
            return Err(changed("its latest estimate is not the one shown"));
        }
        if !self.flags.allow_concurrent {
            let listing_failed = |error: PurviewError| {
                error.context(format!(
                    "listing the operations of case {case} again after approval; nothing was sent"
                ))
            };
            let items = preflight
                .graph
                .list(&ReadRoute::Operations(case), &Query::new(), preflight.log)
                .await
                .map_err(listing_failed)?
                .complete()
                .map_err(|error| listing_failed(error.context("listing the case's operations")))?;
            // Kept for the operation check: one listed here existed before
            // the request, so it is never the add the request started.
            self.existed = super::action::listed_ids(&items);
            let active: Vec<Active> = super::action::active_among(items, &ADD_ACTIONS)
                .into_iter()
                .map(|(active, _)| active)
                .collect();
            if !active.is_empty() {
                return Err(PurviewError::ConcurrentOperation(format!(
                    "an add to a review set in case {case} was started after the plan was shown \
                     and may be a duplicate ({}); nothing was sent. Pass --allow-concurrent to \
                     start another",
                    active
                        .iter()
                        .map(Active::describe)
                        .collect::<Vec<_>>()
                        .join("; ")
                )));
            }
        }
        // The operation check and reconciliation look from just before the
        // send: after these reads, not when the plan was shown.
        self.since = Some(preflight.clock.now() - CLOCK_SKEW);
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let (Some(planned), Some(since)) = (self.planned.clone(), self.since) else {
            return Err(PurviewError::message(
                "review-set add was applied without a plan",
            ));
        };
        let case = planned.case;
        let check = AddCheck {
            set: planned.set.clone(),
            search: planned.search,
            options: self.options(),
            since,
        };
        let run = ActionRun {
            label: "add to a review set",
            noun: "an add to a review set",
            action: ADD_ACTION,
            evidence_of: None,
            add: Some(check.clone()),
            set_export: None,
            existed: self.existed.clone(),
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
        let mut notes = Vec::new();
        if let Some(note) = finished.unverified.as_deref() {
            notes.push(note);
        } else if relationships == "unread" {
            notes.push(UNREAD_NOTE);
        }
        if result["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file.get("declaredSize").is_some()))
        {
            notes.push(super::download::DECLARED_SIZE_NOTE);
        }
        if !notes.is_empty() {
            result["notes"] = json!(notes);
        }
        Ok(Applied::Result {
            result,
            reasons: std::mem::take(&mut finished.reasons),
        })
    }

    /// An unclear add: the case's adds created since five minutes before
    /// the end of the recheck, by the signed-in account where the record
    /// says, each read and marked by whether its options match the ones
    /// sent, and listed by id, status and creation date only.
    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let (Some(planned), Some(since)) = (self.planned.clone(), self.since) else {
            return Ok(Reconciled::default());
        };
        let case = planned.case;
        let (found, incomplete, failure) = started_since(
            preflight.graph,
            case,
            &ADD_ACTIONS,
            since,
            preflight.account,
            preflight.log,
        )
        .await?;
        let options = self.options();
        let mut candidates = Vec::new();
        for (index, operation) in found.iter().enumerate() {
            let mark = match OperationId::parse(&operation.id) {
                Some(id) if index < RESOLVE_AT_MOST => {
                    let route = ReadRoute::Operation(case, id);
                    let record = preflight
                        .graph
                        .get(&route, &Query::new(), preflight.log)
                        .await
                        .ok()
                        .and_then(|body| crate::poll::checked(body, &route).ok());
                    match record.as_ref().and_then(OperationRecord::detail) {
                        Some(OperationDetail::AddToReviewSet(detail)) => {
                            if options.echoed(
                                detail.items_to_include.as_ref(),
                                detail.additional_data_options.as_ref(),
                            ) {
                                "options match the ones sent"
                            } else {
                                "other options"
                            }
                        }
                        _ => "options not read",
                    }
                }
                _ => "options not read",
            };
            candidates.push(format!(
                "add to a review set {} in case {case}: {mark}",
                operation.describe()
            ));
        }
        let mut notes = vec![format!(
            "{UNREAD_NOTE}, so these candidates cannot be told apart by review set or search; \
             Graph accepts a second add to a review set while one runs (Observed, PR 10.0). They \
             are shown, never used"
        )];
        if candidates.is_empty() {
            notes.push(format!(
                "No add to a review set started since the request was listed; Purview may not \
                 list a new operation at once, so run 'purview operation list {case}' again \
                 before running the command again"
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
                "The operation list stopped before its last page, so others may exist".to_owned(),
            );
        }
        Ok(Reconciled { candidates, notes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_compare_as_sets_with_absent_null_empty_and_none_as_empty() {
        let off = Options {
            items: ItemsToInclude::SearchHits,
            teams_context: false,
        };
        for additional in [
            None,
            Some(Value::Null),
            Some(json!("")),
            Some(json!("none")),
            // An add sent with no additionalDataOptions echoed "0"
            // (Observed, PR 10.2).
            Some(json!("0")),
            Some(json!(" 0 ")),
        ] {
            assert!(off.echoed(Some(&json!("searchHits")), additional.as_ref()));
        }
        assert!(!off.echoed(Some(&json!("searchHits")), Some(&json!(0))));
        assert!(!off.echoed(Some(&json!("0")), None));
        assert!(!off.echoed(
            Some(&json!("searchHits")),
            Some(&json!("messageConversationExpansion"))
        ));
        assert!(!off.echoed(Some(&json!(["searchHits"])), None));
        let on = Options {
            items: ItemsToInclude::WithPartiallyIndexed,
            teams_context: true,
        };
        assert!(on.echoed(
            Some(&json!("partiallyIndexed, searchHits")),
            Some(&json!("messageConversationExpansion"))
        ));
        assert!(!on.echoed(
            Some(&json!("searchHits")),
            Some(&json!("messageConversationExpansion"))
        ));
        assert!(!on.echoed(
            Some(&json!("partiallyIndexed,searchHits")),
            Some(&json!("0"))
        ));
        assert!(!on.echoed(
            Some(&json!("searchHits,partiallyIndexed")),
            Some(&json!("messageConversationExpansion,linkedFiles"))
        ));
        // `none` or `0` inside a list is a value of its own, not nothing.
        assert!(!on.echoed(
            Some(&json!("searchHits,partiallyIndexed")),
            Some(&json!("messageConversationExpansion,none"))
        ));
        assert!(!on.echoed(
            Some(&json!("searchHits,partiallyIndexed,0")),
            Some(&json!("messageConversationExpansion"))
        ));
        assert!(!off.echoed(Some(&json!("searchHits,")), None));
    }

    #[test]
    fn an_account_without_an_object_id_cannot_add() {
        let mut account: AccountRecord = serde_json::from_value(json!({
            "email": "alex.wilber@contoso.example",
            "oid": "00000000-0000-4000-8000-000000000011",
        }))
        .unwrap();
        assert!(require_object_id(&account).is_ok());
        for empty in ["", "  "] {
            account.oid = empty.to_owned();
            let error = require_object_id(&account).unwrap_err().to_string();
            assert!(error.contains("purview auth login"), "{error}");
            assert!(error.contains("nothing was sent"), "{error}");
        }
        let missing: AccountRecord =
            serde_json::from_value(json!({"email": "alex.wilber@contoso.example"})).unwrap();
        assert!(require_object_id(&missing).is_err());
    }

    #[test]
    fn a_relationship_is_an_id_only_when_it_holds_one() {
        let raw = json!({
            "reviewSet": {"id": "00000000-0000-4000-8000-000000000061"},
            "search": null,
        });
        assert_eq!(
            related(&raw, "reviewSet", set_id),
            Related::Id("00000000-0000-4000-8000-000000000061".into())
        );
        assert_eq!(related(&raw, "search", search_id), Related::Unread);
        assert_eq!(related(&json!({}), "search", search_id), Related::Unread);
        assert_eq!(
            related(&json!({"search": {}}), "search", search_id),
            Related::Unread
        );
        assert_eq!(
            related(&json!({"search": {"id": null}}), "search", search_id),
            Related::Unread
        );
        // There, and not an id: never taken for "not given".
        for present in [
            json!({"id": 7}),
            json!({"id": ["x"]}),
            json!(7),
            json!("x"),
            json!([]),
        ] {
            assert_eq!(
                related(&json!({"search": present}), "search", search_id),
                Related::Unusable,
                "{present}"
            );
        }
        assert_eq!(
            related(
                &json!({"search": {"id": "not a guid"}}),
                "search",
                search_id
            ),
            Related::Unusable
        );
        let same_id = |found: &str, sent: &str| compare_id(found, sent) == SameId::Same;
        assert!(same_id(
            "00000000-0000-4000-8000-0000000000AB",
            "00000000-0000-4000-8000-0000000000ab"
        ));
        assert!(!same_id("Set-A", "set-a"));
        assert_eq!(compare_id("Set-A", "set-a"), SameId::Different);
        assert_eq!(
            compare_id(
                "00000000-0000-4000-8000-0000000000ac",
                "00000000-0000-4000-8000-0000000000ab"
            ),
            SameId::Different
        );
        // Opaque ids: 32 bare digits, braces or a prefix never equal the
        // hyphenated form of the same GUID.
        for other in [
            "000000000000400080000000000000ab",
            "{00000000-0000-4000-8000-0000000000ab}",
            "urn:uuid:00000000-0000-4000-8000-0000000000ab",
        ] {
            // Never the same, and never ruled out.
            assert_eq!(
                compare_id(other, "00000000-0000-4000-8000-0000000000ab"),
                SameId::Maybe,
                "{other}"
            );
            assert!(same_id(other, other));
        }
    }
}

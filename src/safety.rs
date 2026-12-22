//! Plan, approve, send (`docs/SPEC.md` section 6.2).
//!
//! A write command runs its read-only preflight and builds a `WritePlan`:
//! the account and tenant, the `WriteRoute`, the body serialised once to
//! bytes, a SHA-256 digest of method, path and body, the effects as plain
//! sentences, warnings and the preflight results. `decide` turns the plan
//! into a `Decision` from `--dry-run`, `--yes`, `--no-input`, the digest
//! given with `--expect-digest` and, at a terminal, the person's answer.
//! Only `approve` builds an `ApprovedWrite`, and only this module can make
//! the `Approval` it needs, so the one request method that sends a write,
//! `GraphClient::send_write`, can only send a plan that was approved,
//! exactly as it was shown.
//!
//! A search with sources, and a hold, is one plan holding an ordered series
//! (`docs/SPEC.md` section 6.2): the create, then one source request per
//! source, whose path holds `{search}` or `{hold}` until the create
//! answers. One approval covers the series; `ApprovedWrite::split_series`
//! yields the create, and `PendingSources::bind_sources` the source
//! requests, each sent once. A hold plan is built only by
//! `WritePlan::create_hold`, `WritePlan::add_hold_source` or
//! `WritePlan::release_hold`, never by `WritePlan::new`, so a hold route is
//! never paired with another body. A release plan's digest also covers the
//! hold as read (`docs/SPEC.md` section 3.5, "Digest"), and `--yes`
//! approves it only with that digest given (`requires_digest`).

use std::io::Write;
use std::path::PathBuf;

use async_trait::async_trait;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::config::AccountRecord;
use crate::env::Input;
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, WriteResponse};
use crate::kql::GuardConfig;
use crate::model::requests::{
    AddToReviewSet, CreateHold, CreateReviewSet, ExportReviewSet, HoldSource,
};
use crate::naming::Naming;
use crate::output::{sanitize, sanitize_multiline};
use crate::redact::Redactor;
use crate::routes::{CaseId, HoldId, ReviewSetId, SearchId, WriteRoute};

/// One write, as preflight planned it.
#[derive(Debug, Clone, PartialEq)]
pub struct WritePlan {
    command: &'static str,
    account: String,
    tenant: String,
    route: WriteRoute,
    path: String,
    body: Vec<u8>,
    digest: String,
    effects: Vec<String>,
    warnings: Vec<String>,
    preflight: Vec<Value>,
    blocked: Option<Blocked>,
    /// Text the person must type at the terminal to approve, instead of
    /// `y`: the case name for `case close`, the hold name for `hold
    /// release`.
    typed: Option<String>,
    /// What `typed` is, for the prompt: `case name` or `hold name`.
    typed_label: &'static str,
    /// Whether `--yes` approves the plan only with its digest given with
    /// `--expect-digest` (`hold release`).
    requires_digest: bool,
    own_text: bool,
    /// The source requests that follow a create, in send order; empty for
    /// a single request.
    sources: Vec<SeriesEntry>,
    /// Whether the plan for a person says how a later run is held to this
    /// request: `--name` with the body's `displayName`, and
    /// `--expect-digest`.
    reuse_hint: Option<ReuseName>,
}

/// Where the name of a plan with a reuse hint came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReuseName {
    /// Rendered from a template, so a later run must be given it with
    /// `--name`.
    Rendered,
    /// Given with `--name`, which a later run repeats as it is.
    Given,
}

/// One source request of a series before the create answers: its route,
/// one of the source routes with a placeholder id, and its body. A
/// constructor per kind of series fixes the route, so a search's
/// `AddSource` and a hold's source route are never mixed in one plan.
#[derive(Debug, Clone, PartialEq)]
struct SeriesEntry {
    route: WriteRoute,
    body: Vec<u8>,
}

impl SeriesEntry {
    /// The path before the create answers: the source route's template
    /// with the case filled in and the literal `{search}` or `{hold}` left
    /// in the created object's segment.
    fn template(&self, case: CaseId) -> String {
        self.route.template().replace("{case}", &case.to_string())
    }
}

/// The object a series' create made, as its own answer names it. Only
/// the kind its plan names is bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bound {
    Search(SearchId),
    Hold(HoldId),
}

/// Why a series' source requests were not bound, so none was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unbound {
    /// The create's answer named no id of the kind the plan names.
    NoId,
    /// A hold's create answered with a `contentQuery` other than the one
    /// sent (`docs/SPEC.md` section 3.5, "Sending"): the hold exists, with
    /// this id, and no source was placed under it.
    QueryChanged(HoldId),
    /// A hold's create answered with an id that is path-safe but not a
    /// hyphenated GUID, the form observed in PR 8.0a: no source is sent
    /// under it.
    NotGuid(HoldId),
}

/// Why a plan may be shown but not sent. A dry run prints the plan; any
/// other run fails with the reason's own error before anyone is asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocked {
    /// An operation that may be a duplicate, without `--allow-concurrent`
    /// (`ConcurrentOperation`).
    Concurrent(String),
    /// The search's latest estimate passes `volume.max_export_size`,
    /// without `--allow-large` (`TooLarge`).
    TooLarge(String),
    /// The search has no estimate whose size can be compared with
    /// `volume.max_export_size`, without `--allow-large`
    /// (`VolumeUnchecked`).
    VolumeUnchecked(String),
    /// An add to the review set, or one whose review set cannot be read,
    /// is not yet finished (`ReviewSetFilling`); no flag overrides it.
    Filling(String),
}

impl Blocked {
    pub fn error(&self) -> PurviewError {
        match self {
            Self::Concurrent(message) => PurviewError::ConcurrentOperation(message.clone()),
            Self::TooLarge(message) => PurviewError::TooLarge(message.clone()),
            Self::VolumeUnchecked(message) => PurviewError::VolumeUnchecked(message.clone()),
            Self::Filling(message) => PurviewError::ReviewSetFilling(message.clone()),
        }
    }
}

/// What a command gives to build its plan.
#[derive(Debug, Clone)]
pub struct PlanInput {
    /// The command as typed, such as `case create`.
    pub command: &'static str,
    pub account: String,
    pub tenant: String,
    pub route: WriteRoute,
    pub body: Value,
    /// What the write changes, as plain sentences.
    pub effects: Vec<String>,
    pub warnings: Vec<String>,
    /// What each preflight read found.
    pub preflight: Vec<Value>,
    /// Why the plan may be shown but not sent, such as an operation that
    /// may be a duplicate without `--allow-concurrent`.
    pub blocked: Option<Blocked>,
}

/// What a hold plan gives besides its typed request: the command, the
/// signed-in account and the plan's sentences.
#[derive(Debug, Clone)]
pub struct PlanText {
    pub command: &'static str,
    pub account: String,
    pub tenant: String,
    pub effects: Vec<String>,
    pub warnings: Vec<String>,
    pub preflight: Vec<Value>,
}

impl PlanText {
    fn input(self, route: WriteRoute, body: Value) -> PlanInput {
        PlanInput {
            command: self.command,
            account: self.account,
            tenant: self.tenant,
            route,
            body,
            effects: self.effects,
            warnings: self.warnings,
            preflight: self.preflight,
            blocked: None,
        }
    }
}

impl WritePlan {
    /// The plan, with the body serialised once: these bytes are the ones
    /// shown, digested and sent. A route that takes no body
    /// (`WriteRoute::takes_body`) is given `null` and sends no bytes. A
    /// hold route is refused: only `create_hold` and `add_hold_source`
    /// build one, from a typed request; so is a review-set route, which
    /// only `create_review_set`, `add_to_review_set` and `export_review_set`
    /// build.
    pub fn new(input: PlanInput) -> Result<Self> {
        if input.route.is_hold() {
            return Err(PurviewError::message(
                "a hold write is planned only from its typed request",
            ));
        }
        if input.route.is_review_set() {
            return Err(PurviewError::message(
                "a review-set write is planned only from its typed request",
            ));
        }
        Self::build(input)
    }

    fn build(input: PlanInput) -> Result<Self> {
        let body = if input.route.takes_body() {
            if !input.body.is_object() {
                return Err(PurviewError::message("a write body must be a JSON object"));
            }
            serde_json::to_vec(&input.body)?
        } else {
            if !input.body.is_null() {
                return Err(PurviewError::message("this write takes no body"));
            }
            Vec::new()
        };
        let path = format!("/{}", input.route.segments().join("/"));
        let digest = digest(input.route.method().as_str(), &path, &body);
        Ok(Self {
            command: input.command,
            account: input.account,
            tenant: input.tenant,
            route: input.route,
            path,
            body,
            digest,
            effects: input.effects,
            warnings: input.warnings,
            preflight: input.preflight,
            blocked: input.blocked,
            reuse_hint: None,
            typed: None,
            typed_label: "case name",
            requires_digest: false,
            own_text: false,
            sources: Vec::new(),
        })
    }

    /// The plan of a search create followed by one `AddSource` per body,
    /// in that order (`docs/SPEC.md` section 6.2). The digest then covers
    /// every request: each request's method, path template and body, each
    /// field prefixed by its length.
    pub fn with_sources(mut self, bodies: Vec<Value>) -> Result<Self> {
        let WriteRoute::CreateSearch(case) = self.route else {
            return Err(PurviewError::message(
                "only a search create can be followed by source requests",
            ));
        };
        if bodies.is_empty() || !bodies.iter().all(Value::is_object) {
            return Err(PurviewError::message(
                "each source request needs a JSON object body",
            ));
        }
        self.sources = bodies
            .iter()
            .map(|body| {
                Ok(SeriesEntry {
                    route: WriteRoute::AddSource(case, SearchId::NIL),
                    body: serde_json::to_vec(body)?,
                })
            })
            .collect::<Result<_>>()?;
        self.digest = series_digest(&self.requests_raw(case));
        Ok(self)
    }

    /// The plan of a hold (`docs/SPEC.md` sections 4.3 and 6.2): the create
    /// `POST …/legalHolds`, then one `AddHoldUserSource` or
    /// `AddHoldSiteSource` per source, in
    /// that order, under one approval, with `{hold}` in each source path
    /// until the create answers. At least one source is needed: a hold has
    /// no tenant-wide scope (Docs).
    pub fn create_hold(
        text: PlanText,
        case: CaseId,
        hold: &CreateHold<'_>,
        sources: &[HoldSource<'_>],
    ) -> Result<Self> {
        if sources.is_empty() {
            return Err(PurviewError::message("a hold needs at least one source"));
        }
        let mut plan =
            Self::build(text.input(WriteRoute::CreateHold(case), serde_json::to_value(hold)?))?;
        plan.sources = sources
            .iter()
            .map(|source| {
                Ok(SeriesEntry {
                    route: hold_source_route(case, HoldId::nil(), source),
                    body: serde_json::to_vec(source)?,
                })
            })
            .collect::<Result<_>>()?;
        plan.digest = series_digest(&plan.requests_raw(case));
        Ok(plan)
    }

    /// The plan of one source added to an existing hold (`hold source
    /// add`): a single request whose route follows from the source's type.
    pub fn add_hold_source(
        text: PlanText,
        case: CaseId,
        hold: HoldId,
        source: &HoldSource<'_>,
    ) -> Result<Self> {
        Self::build(text.input(
            hold_source_route(case, hold, source),
            serde_json::to_value(source)?,
        ))
    }

    /// The plan of releasing one hold (`hold release`, `docs/SPEC.md`
    /// sections 3.5 and 6.2): the one request deletes the policy and has no
    /// body. Its digest covers the method, the path, the empty body and
    /// `subject`, the hold as read (`holds::subject`), under the tag
    /// `SUBJECT_TAG`, so that `--expect-digest` binds the hold someone saw,
    /// not only its id. There is no other way to build a release plan, so
    /// none lacks its subject. The plan is marked `requires_digest`.
    pub fn release_hold(
        text: PlanText,
        case: CaseId,
        hold: HoldId,
        subject: &Value,
    ) -> Result<Self> {
        let mut plan = Self::build(text.input(WriteRoute::ReleaseHold(case, hold), Value::Null))?;
        plan.digest = subject_digest(plan.method(), &plan.path, &plan.body, subject);
        plan.requires_digest = true;
        Ok(plan)
    }

    /// The plan of a new review set (`review-set create`, `docs/SPEC.md`
    /// section 3.5): one `POST …/{case}/reviewSets` with its name and
    /// description.
    pub fn create_review_set(
        text: PlanText,
        case: CaseId,
        request: &CreateReviewSet<'_>,
    ) -> Result<Self> {
        Self::build(text.input(
            WriteRoute::CreateReviewSet(case),
            serde_json::to_value(request)?,
        ))
    }

    /// The plan of adding a search's results to a review set (`review-set
    /// add`, `docs/SPEC.md` section 3.5): one `POST
    /// …/reviewSets/{set}/addToReviewSet`. `blocked` is the size limit's or
    /// the duplicate check's refusal, which a dry run shows.
    pub fn add_to_review_set(
        text: PlanText,
        case: CaseId,
        set: ReviewSetId,
        request: &AddToReviewSet,
        blocked: Option<Blocked>,
    ) -> Result<Self> {
        let mut input = text.input(
            WriteRoute::AddToReviewSet(case, set),
            serde_json::to_value(request)?,
        );
        input.blocked = blocked;
        Self::build(input)
    }

    /// The plan of exporting a review set (`review-set export`,
    /// `docs/SPEC.md` section 3.5): one `POST …/reviewSets/{set}/export`.
    /// `blocked` is the refusal of the unfinished-add check or the
    /// duplicate check, which a dry run shows.
    pub fn export_review_set(
        text: PlanText,
        case: CaseId,
        set: ReviewSetId,
        request: &ExportReviewSet<'_>,
        blocked: Option<Blocked>,
    ) -> Result<Self> {
        let mut input = text.input(
            WriteRoute::ExportReviewSet(case, set),
            serde_json::to_value(request)?,
        );
        input.blocked = blocked;
        Self::build(input)
    }

    /// Every request in send order, as (method, path, body).
    fn requests_raw(&self, case: CaseId) -> Vec<(&'static str, String, &[u8])> {
        let mut requests = vec![(self.method(), self.path.clone(), self.body.as_slice())];
        requests.extend(self.sources.iter().map(|entry| {
            (
                entry.route.method().as_str(),
                entry.template(case),
                entry.body.as_slice(),
            )
        }));
        requests
    }

    /// The case a series' create writes to.
    fn series_case(&self) -> Option<CaseId> {
        match self.route {
            WriteRoute::CreateSearch(case) | WriteRoute::CreateHold(case) => Some(case),
            _ => None,
        }
    }

    /// The number of source requests after the first.
    pub fn source_count(&self) -> usize {
        self.sources.len()
    }

    /// The plan, approved at a terminal only when the person types `text`
    /// exactly (ignoring surrounding spaces), rather than `y`. `label` says
    /// what it is in the prompt, such as `case name`. `--yes` still
    /// approves it, under the plan's digest rule.
    pub fn with_typed_confirmation(mut self, label: &'static str, text: String) -> Self {
        self.typed = Some(text);
        self.typed_label = label;
        self
    }

    /// Whether `--yes` approves this plan only with its digest given with
    /// `--expect-digest`.
    pub fn requires_digest(&self) -> bool {
        self.requires_digest
    }

    /// The plan, marked as one whose name, description and query the
    /// command made from the operator's own flags and `config.json` alone,
    /// with no text read from the tenant: `--wrap-untrusted` then leaves
    /// them unwrapped where the command's document repeats them (`sent`).
    /// A plan whose body can hold tenant text, such as a report named
    /// after a search's query, must not be marked.
    pub fn with_own_text(mut self) -> Self {
        self.own_text = true;
        self
    }

    /// The plan, with a line for a person that says how a later run is
    /// held to this request (`--name` and `--expect-digest`). For a plan
    /// whose default name holds the time, so that a run after a dry run
    /// would otherwise plan another body.
    pub fn with_reuse_hint(mut self, name: ReuseName) -> Self {
        self.reuse_hint = Some(name);
        self
    }

    /// The plan with one more warning. The digest covers method, path and
    /// body, so a warning does not change it.
    pub fn with_warning(mut self, warning: String) -> Self {
        self.warnings.push(warning);
        self
    }

    pub fn command(&self) -> &'static str {
        self.command
    }

    pub fn route(&self) -> &WriteRoute {
        &self.route
    }

    pub fn account(&self) -> &str {
        &self.account
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    pub fn method(&self) -> &'static str {
        self.route.method().as_str()
    }

    /// The path below the Graph base, such as
    /// `/security/cases/ediscoveryCases`.
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Lowercase hexadecimal SHA-256 of method, path and body; for a
    /// series, of every request; for a release, of the request and the
    /// hold as read.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Why the plan may not be sent, when it may not.
    pub fn blocked(&self) -> Option<&Blocked> {
        self.blocked.as_ref()
    }

    /// The plan as JSON: `{"command", "account", "tenant", "method",
    /// "path", "body", "digest", "effects", "warnings", "preflight"}`, and
    /// for a series `requests`, every request in send order. The body is
    /// read back from the bytes that will be sent.
    pub fn to_value(&self) -> Value {
        let mut value = json!({
            "command": self.command,
            "account": self.account,
            "tenant": self.tenant,
            "method": self.method(),
            "path": self.path,
            "body": serde_json::from_slice::<Value>(&self.body).unwrap_or(Value::Null),
            "digest": self.digest,
            "effects": self.effects,
            "warnings": self.warnings,
            "preflight": self.preflight,
        });
        if let (Some(case), false) = (self.series_case(), self.sources.is_empty()) {
            let requests: Vec<Value> = self
                .requests_raw(case)
                .into_iter()
                .map(|(method, path, body)| {
                    json!({
                        "method": method,
                        "path": path,
                        "body": serde_json::from_slice::<Value>(body).unwrap_or(Value::Null),
                    })
                })
                .collect();
            value["requests"] = Value::Array(requests);
        }
        value
    }

    /// The name, description and query this plan's first request sends,
    /// which `--wrap-untrusted` leaves unwrapped in the command's own
    /// document; nothing unless the plan is marked `with_own_text`.
    pub fn sent(&self) -> crate::output::Sent {
        if !self.own_text {
            return crate::output::Sent::default();
        }
        let body = serde_json::from_slice::<Value>(&self.body).unwrap_or(Value::Null);
        crate::output::Sent::of(&body)
    }

    /// The plan for a person. It is built from the JSON form after the
    /// redaction every printed document gets (URLs as in the trace, then
    /// the secrets the tool holds, as values, before anything is escaped),
    /// and every value is then sanitised.
    pub fn write_text(&self, out: &mut dyn Write, redactor: &Redactor) -> Result<()> {
        let shown = redactor.redact_value(&crate::trace::redact_urls(&self.to_value(), redactor));
        let text = |key: &str| sanitize(shown[key].as_str().unwrap_or_default());
        let list = |key: &str| -> Vec<Value> { shown[key].as_array().cloned().unwrap_or_default() };
        writeln!(out, "Plan: purview {}", text("command"))?;
        writeln!(out, "  account: {}", text("account"))?;
        writeln!(out, "  tenant:  {}", text("tenant"))?;
        writeln!(out, "  request: {} {}", text("method"), text("path"))?;
        let body = serde_json::to_string_pretty(&shown["body"]).unwrap_or_default();
        writeln!(out, "  body:")?;
        for line in sanitize_multiline(&body).lines() {
            writeln!(out, "    {line}")?;
        }
        if let Some(requests) = shown["requests"].as_array() {
            writeln!(out, "  then, under the same approval, in this order:")?;
            for (index, request) in requests.iter().enumerate().skip(1) {
                writeln!(
                    out,
                    "    {index}. {} {}",
                    sanitize(request["method"].as_str().unwrap_or_default()),
                    sanitize(request["path"].as_str().unwrap_or_default())
                )?;
                writeln!(out, "       {}", sanitize(&request["body"].to_string()))?;
            }
        }
        writeln!(out, "  digest:  sha256:{}", text("digest"))?;
        match self.reuse_hint {
            None => {}
            Some(ReuseName::Given) => writeln!(
                out,
                "  to send this request in a later run, add: --expect-digest {}",
                text("digest")
            )?,
            Some(ReuseName::Rendered) => {
                // The name that will be sent, not the one shown: a name the
                // display changed could not reproduce the digest. It is
                // printed for pasting only when it is letters, digits,
                // spaces and `.`, `_`, `:` or `-`, which no shell reads as
                // more than text inside quotes; any other name is pointed
                // at instead.
                let sent = serde_json::from_slice::<Value>(&self.body).unwrap_or(Value::Null);
                let name = sent["displayName"].as_str().unwrap_or_default();
                let plain = !name.is_empty()
                    && shown["body"]["displayName"].as_str() == Some(name)
                    && !name.starts_with('-')
                    && name.chars().all(|character| {
                        character.is_ascii_alphanumeric() || " ._:-".contains(character)
                    });
                if plain {
                    writeln!(
                        out,
                        "  to send this request in a later run, add: --name \"{name}\" \
                         --expect-digest {}",
                        text("digest")
                    )?;
                } else {
                    writeln!(
                        out,
                        "  to send this request in a later run, add --name with the exact \
                         displayName of the body (in JSON, plan.body.displayName) and \
                         --expect-digest {}",
                        text("digest")
                    )?;
                }
            }
        }
        writeln!(out, "  effects:")?;
        for effect in list("effects") {
            writeln!(
                out,
                "    - {}",
                sanitize(effect.as_str().unwrap_or_default())
            )?;
        }
        let preflight = list("preflight");
        if !preflight.is_empty() {
            writeln!(out, "  preflight:")?;
            for result in preflight {
                let line = match &result {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                writeln!(out, "    - {}", sanitize(&line))?;
            }
        }
        for warning in list("warnings") {
            writeln!(
                out,
                "  warning: {}",
                sanitize(warning.as_str().unwrap_or_default())
            )?;
        }
        Ok(())
    }
}

/// SHA-256 of `method`, a line feed, `path`, a line feed and `body`, as
/// lowercase hexadecimal.
pub fn digest(method: &str, path: &str, body: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(method.as_bytes());
    hasher.update(b"\n");
    hasher.update(path.as_bytes());
    hasher.update(b"\n");
    hasher.update(body);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// SHA-256 over every request of a series in order: for each, its method,
/// path template and body, each preceded by its length as eight bytes,
/// big-endian, so that no two series share an encoding.
pub fn series_digest(requests: &[(&str, String, &[u8])]) -> String {
    let mut hasher = Sha256::new();
    for (method, path, body) in requests {
        for field in [method.as_bytes(), path.as_bytes(), body] {
            hasher.update((field.len() as u64).to_be_bytes());
            hasher.update(field);
        }
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The tag a release plan's digest starts with, so that no subject digest
/// can equal a series digest or a single request's (`docs/SPEC.md` section
/// 3.5, "Digest").
pub const SUBJECT_TAG: &str = "purview-hold-subject-v1";

/// The keys of a hold's subject (`holds::subject`), in the order the digest
/// takes them, then the keys of one source.
const SUBJECT_KEYS: [&str; 5] = [
    "id",
    "displayName",
    "description",
    "contentQuery",
    "isEnabled",
];
const SOURCE_KEYS: [&str; 5] = ["id", "email", "includedSources", "siteWebUrl", "webUrl"];

/// SHA-256 of a release: `SUBJECT_TAG`, the method, the path and the body,
/// then the subject field by field in a fixed order, never through a JSON
/// object's key order. Each field is preceded by its length as eight
/// bytes, big-endian, as in `series_digest`. A field's value is its JSON
/// text, so `null` and `""` differ; a key a source lacks is an empty field,
/// which no JSON text is. Each source list gives its length first.
pub fn subject_digest(method: &str, path: &str, body: &[u8], subject: &Value) -> String {
    let mut fields: Vec<Vec<u8>> = vec![
        SUBJECT_TAG.as_bytes().to_vec(),
        method.as_bytes().to_vec(),
        path.as_bytes().to_vec(),
        body.to_vec(),
    ];
    let json_text = |value: Option<&Value>| {
        value
            .map(|value| serde_json::to_vec(value).unwrap_or_default())
            .unwrap_or_default()
    };
    for key in SUBJECT_KEYS {
        fields.push(key.as_bytes().to_vec());
        fields.push(json_text(subject.get(key)));
    }
    for key in ["users", "sites"] {
        let entries = subject[key].as_array().cloned().unwrap_or_default();
        fields.push(key.as_bytes().to_vec());
        fields.push(entries.len().to_string().into_bytes());
        for entry in &entries {
            for field in SOURCE_KEYS {
                fields.push(field.as_bytes().to_vec());
                fields.push(json_text(entry.get(field)));
            }
        }
    }
    let mut hasher = Sha256::new();
    for field in &fields {
        hasher.update((field.len() as u64).to_be_bytes());
        hasher.update(field);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Proof that a plan was approved: by `--yes`, or by the person at the
/// terminal. Only this module can make one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Approval(Approver);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Approver {
    YesFlag,
    Prompt,
}

/// A plan that may be sent, once. `GraphClient::send_write` takes it by
/// value and sends its method, path and bytes as they are. It is not
/// `Clone`, so one approval cannot be sent twice.
#[derive(Debug, PartialEq)]
pub struct ApprovedWrite {
    plan: WritePlan,
    approval: Approval,
    /// Whether its source requests have been handed out, so that a series
    /// can be split once only.
    split: bool,
}

impl ApprovedWrite {
    pub fn plan(&self) -> &WritePlan {
        &self.plan
    }

    pub fn route(&self) -> &WriteRoute {
        &self.plan.route
    }

    pub fn method(&self) -> &'static str {
        self.plan.method()
    }

    pub fn body(&self) -> &[u8] {
        &self.plan.body
    }

    /// Whether `--yes` approved it, rather than an answer at the terminal.
    pub fn by_flag(&self) -> bool {
        self.approval.0 == Approver::YesFlag
    }

    pub fn into_plan(self) -> WritePlan {
        self.plan
    }

    /// The first request, carrying the whole plan, and for a series the
    /// source requests still to be bound to the search the create makes.
    pub fn split_series(mut self) -> (ApprovedWrite, Option<PendingSources>) {
        let pending = match (
            self.plan.series_case(),
            self.plan.sources.is_empty(),
            self.split,
        ) {
            (Some(case), false, false) => Some(PendingSources {
                case,
                hold: matches!(self.plan.route, WriteRoute::CreateHold(_)),
                sent_query: serde_json::from_slice::<Value>(&self.plan.body)
                    .ok()
                    .and_then(
                        |body| match crate::holds::query_of(body.get("contentQuery")) {
                            crate::holds::QueryRead::Text(query) => Some(query.to_owned()),
                            _ => None,
                        },
                    ),
                entries: self.plan.sources.clone(),
                command: self.plan.command,
                account: self.plan.account.clone(),
                tenant: self.plan.tenant.clone(),
                approval: self.approval,
            }),
            _ => None,
        };
        self.split = true;
        (self, pending)
    }
}

/// The source route that adds `source` to the hold `hold`: a mailbox (a
/// person's or a team's) to its user sources, a site or OneDrive to its
/// site sources.
fn hold_source_route(case: CaseId, hold: HoldId, source: &HoldSource<'_>) -> WriteRoute {
    match source {
        HoldSource::Mailbox { .. } => WriteRoute::AddHoldUserSource(case, hold),
        HoldSource::Site { .. } => WriteRoute::AddHoldSiteSource(case, hold),
    }
}

/// The source requests of an approved series, before the create has
/// answered. Only `ApprovedWrite::split_series` makes one, and it is not
/// `Clone`, so each request can be bound and sent once.
#[derive(Debug, PartialEq)]
pub struct PendingSources {
    case: CaseId,
    /// Whether the create makes a hold, whose id and query its answer
    /// must give; otherwise a search.
    hold: bool,
    /// The `contentQuery` the hold's create sent, `None` for no query.
    sent_query: Option<String>,
    entries: Vec<SeriesEntry>,
    command: &'static str,
    account: String,
    tenant: String,
    approval: Approval,
}

impl PendingSources {
    /// How many source requests there are.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The source requests with `{search}` or `{hold}` bound to the object
    /// the create made, each an `ApprovedWrite` under the series'
    /// approval, in send order, with that object's id. The id comes only
    /// from the create's own answer, `response`, and must parse as the
    /// kind the plan names: a `SearchId` for a search, a `HoldId` for a
    /// hold. A hold's answer must also give the `contentQuery` sent (no
    /// query, by the rule of `holds::query_of`, when none was), so that no
    /// source is placed under a policy other than the one approved. The
    /// `Location` header is never read. When nothing is bound, nothing can
    /// be sent.
    pub(crate) fn bind_sources(
        self,
        response: &WriteResponse,
    ) -> std::result::Result<(Bound, Vec<ApprovedWrite>), Unbound> {
        let id = response.body.as_ref().and_then(|body| body["id"].as_str());
        let bound = if self.hold {
            let hold = id.and_then(HoldId::parse).ok_or(Unbound::NoId)?;
            if !hold.is_hyphenated_guid() {
                return Err(Unbound::NotGuid(hold));
            }
            let body = response.body.as_ref();
            let echoed = body.and_then(|body| body.get("contentQuery"));
            if !crate::holds::query_is(echoed, self.sent_query.as_deref()) {
                return Err(Unbound::QueryChanged(hold));
            }
            Bound::Hold(hold)
        } else {
            Bound::Search(id.and_then(SearchId::parse).ok_or(Unbound::NoId)?)
        };
        let requests = self
            .entries
            .into_iter()
            .map(|entry| {
                let route = match (&entry.route, &bound) {
                    (WriteRoute::AddSource(case, _), Bound::Search(search)) => {
                        WriteRoute::AddSource(*case, *search)
                    }
                    (WriteRoute::AddHoldUserSource(case, _), Bound::Hold(hold)) => {
                        WriteRoute::AddHoldUserSource(*case, hold.clone())
                    }
                    (WriteRoute::AddHoldSiteSource(case, _), Bound::Hold(hold)) => {
                        WriteRoute::AddHoldSiteSource(*case, hold.clone())
                    }
                    // A constructor per kind fixes every entry's route.
                    (route, _) => route.clone(),
                };
                (route, entry.body)
            })
            .map(|(route, body)| {
                let path = format!("/{}", route.segments().join("/"));
                ApprovedWrite {
                    plan: WritePlan {
                        command: self.command,
                        account: self.account.clone(),
                        tenant: self.tenant.clone(),
                        digest: digest(route.method().as_str(), &path, &body),
                        route,
                        path,
                        body,
                        effects: Vec::new(),
                        warnings: Vec::new(),
                        preflight: Vec::new(),
                        blocked: None,
                        reuse_hint: None,
                        typed: None,
                        typed_label: "case name",
                        requires_digest: false,
                        own_text: false,
                        sources: Vec::new(),
                    },
                    approval: self.approval,
                    split: true,
                }
            })
            .collect();
        Ok((bound, requests))
    }
}

/// The only way to an `ApprovedWrite`, and only `decide` holds an
/// `Approval` to give it.
fn approve(plan: WritePlan, approval: Approval) -> ApprovedWrite {
    ApprovedWrite {
        plan,
        approval,
        split: false,
    }
}

/// The flags and terminal state approval depends on.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApprovalSettings {
    pub dry_run: bool,
    pub yes: bool,
    pub no_input: bool,
    /// Standard input and standard error are both terminals.
    pub interactive: bool,
    /// The digest given with `--expect-digest`, already checked, which a
    /// plan marked `requires_digest` must have for `--yes` to approve it.
    pub expected_digest: Option<String>,
}

/// Why a write was not sent, for exit 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotApplied {
    /// No `--yes`, and no one to ask: not a terminal, or `--no-input`.
    ConfirmationRequired,
    /// The person at the terminal did not answer yes.
    Declined,
    /// The plan's digest is not the one given with `--expect-digest`.
    DigestMismatch,
    /// A plan marked `requires_digest` (`hold release`) without `--yes`
    /// and the plan's own digest given with `--expect-digest`, and no one
    /// to type the name: its code is `ConfirmationRequired`.
    DigestRequired,
}

impl NotApplied {
    pub fn code(self) -> &'static str {
        match self {
            Self::ConfirmationRequired | Self::DigestRequired => "ConfirmationRequired",
            Self::Declined => "Declined",
            Self::DigestMismatch => "DigestMismatch",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::ConfirmationRequired => {
                "the write was not sent: pass --yes to approve it, or run the command at a \
                 terminal without --no-input to be asked"
            }
            Self::Declined => "the write was not sent: it was declined",
            Self::DigestRequired => {
                "the write was not sent: --yes (or PURVIEW_YES=true) approves this write only \
                 together with --expect-digest and the digest of a plan shown first. Run the \
                 command with --dry-run, check the plan, then run it again with --yes \
                 --expect-digest and the plan's digest; or run it at a terminal without --yes or \
                 --no-input and type the name it asks for"
            }
            Self::DigestMismatch => {
                "the write was not sent: the plan's digest is not the one given with \
                 --expect-digest, so this is not the request that was approved. Compare the \
                 plan with the approved one. A name rendered from a naming template with a \
                 date or time changes with it; for report, export create and hold create, whose \
                 default name holds the time, give the approved plan's displayName with --name"
            }
        }
    }
}

/// A digest given with `flag` (`--expect-digest`): 64 hexadecimal
/// characters, with or without the `sha256:` the plan prints before them,
/// in lowercase as a plan's digest is. The error names the flag, never
/// the value.
pub fn expected_digest(flag: &str, value: &str) -> Result<String> {
    let hex = match value.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("sha256:") => &value[7..],
        _ => value,
    };
    if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(PurviewError::message(format!(
            "{flag} takes the digest a plan prints: 64 hexadecimal characters, with or without \
             sha256: before them"
        )));
    }
    Ok(hex.to_ascii_lowercase())
}

/// What happens to a plan.
#[derive(Debug, PartialEq)]
pub enum Decision {
    /// `--dry-run`: printed, not sent. It wins over `--yes`.
    DryRun(WritePlan),
    Approved(ApprovedWrite),
    NotApplied(WritePlan, NotApplied),
}

/// Decides what to do with `plan`. `--dry-run` wins over `--yes`; `--yes`
/// approves, except a plan marked `requires_digest`, which it approves only
/// when `settings.expected_digest` is the plan's digest, at a terminal or
/// not (`NotApplied::DigestRequired` otherwise, with no prompt); without
/// either, the person is asked only when both standard input and standard
/// error are terminals and `--no-input` is not given.
/// The prompt is `Apply? [y/N]` on `prompt`, after the plan; `y` or `yes`,
/// in any case, approves, and anything else, end of input included,
/// declines. A plan with a typed confirmation asks for that text instead,
/// and only that text approves. Only `cli`'s write runner calls it, with the parsed flags;
/// `tests/write_allow_list.rs` checks that.
pub(crate) async fn decide(
    plan: WritePlan,
    settings: ApprovalSettings,
    input: &dyn Input,
    prompt: &mut dyn Write,
    redactor: &Redactor,
) -> Result<Decision> {
    if settings.dry_run {
        return Ok(Decision::DryRun(plan));
    }
    let digest_given = settings.expected_digest.as_deref() == Some(plan.digest());
    if settings.yes {
        if plan.requires_digest && !digest_given {
            return Ok(Decision::NotApplied(plan, NotApplied::DigestRequired));
        }
        return Ok(Decision::Approved(approve(
            plan,
            Approval(Approver::YesFlag),
        )));
    }
    if settings.no_input || !settings.interactive {
        let reason = if plan.requires_digest {
            NotApplied::DigestRequired
        } else {
            NotApplied::ConfirmationRequired
        };
        return Ok(Decision::NotApplied(plan, reason));
    }
    plan.write_text(prompt, redactor)?;
    // The text is tenant text: shown as every printed value is. Either the
    // text or the form shown approves, so that a name holding a character
    // the terminal does not show can still be typed.
    let shown = plan
        .typed
        .as_deref()
        .map(|text| sanitize(&crate::redact::shown(text, redactor)));
    match &shown {
        Some(shown) => write!(prompt, "Type the {} to apply ({shown}): ", plan.typed_label)?,
        None => write!(prompt, "Apply? [y/N] ")?,
    }
    prompt.flush()?;
    let answer = input.read_line().await?;
    if answer.is_none() {
        // The input ended at the prompt, so nothing ended its line; what
        // stderr gets next starts on a line of its own.
        writeln!(prompt)?;
    }
    let yes = answer.as_deref().map(str::trim).is_some_and(|answer| {
        match (plan.typed.as_deref(), shown.as_deref()) {
            (Some(text), Some(shown)) => {
                !answer.is_empty() && (answer == text.trim() || answer == shown.trim())
            }
            _ => answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"),
        }
    });
    Ok(if yes {
        Decision::Approved(approve(plan, Approval(Approver::Prompt)))
    } else {
        Decision::NotApplied(plan, NotApplied::Declined)
    })
}

/// The settings from `config.json` that a write reads before sign-in:
/// the naming templates and the guard's term lists, each checked.
#[derive(Debug, Clone)]
pub struct WriteSettings {
    pub naming: Naming,
    pub guard: GuardConfig,
    /// The limits for reading report zips (`limits` in `config.json`).
    pub report: crate::report::ReportLimits,
    /// The volume warning's limits (`volume` in `config.json`).
    pub volume: crate::report::volume::VolumeLimits,
    /// What a profile needs, for a command whose `profiles()` is true.
    pub profile: Option<ProfileSettings>,
    /// `defaults.data_dir`, or the test root, for a command whose
    /// `reads_data_root()` is true; `None` there means the platform's own.
    pub data_root: Option<PathBuf>,
}

/// The settings of a profile (`docs/SPEC.md` section 4.8): `identity` and
/// `defaults.top` in `config.json`.
#[derive(Debug, Clone)]
pub struct ProfileSettings {
    pub identity: crate::report::profile::Identity,
    pub top: usize,
}

/// What preflight decided.
#[derive(Debug)]
#[allow(clippy::large_enum_variant)] // One per command run; never stored.
pub enum Planned {
    /// A write to decide on.
    Write(WritePlan),
    /// Nothing to send, because what the command would create exists
    /// already and may be used (`case create --reuse-existing`). `result`
    /// is shown as the command's result, after `notice`.
    Existing { result: Value, notice: String },
    /// Nothing was sent, because a wait the command made before its plan
    /// ended first: exit 5 at the deadline, 130 on Ctrl-C (`--after-running`).
    /// `document` is the whole JSON document; `message` is for a person.
    Stopped {
        exit_code: i32,
        document: Value,
        message: String,
    },
}

/// What reconciliation found: candidates the write may have created, each
/// named by id, and notes on how far the check got.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciled {
    pub candidates: Vec<String>,
    pub notes: Vec<String>,
}

/// What a write command gets while it plans, reconciles or reads its
/// result: the Graph client, the signed-in account and a log for notices.
/// Not `Env`: the terminal, the approval input and the prompt belong to the
/// runner, so a command cannot take part in its own approval. The account
/// is shared, so the command cannot change whom the plan is checked
/// against.
pub struct Preflight<'a> {
    pub graph: &'a GraphClient,
    pub account: &'a AccountRecord,
    pub log: &'a mut (dyn Write + Send),
    pub verbose: bool,
    pub clock: &'a dyn crate::env::Clock,
    /// Ctrl-C, for a command that waits before its plan.
    pub interrupt: &'a dyn crate::env::Interrupt,
    /// `--dry-run`: a command that would wait before its plan does not.
    pub dry_run: bool,
    /// Whether standard error is a terminal, for a wait's progress lines.
    pub stderr_is_terminal: bool,
}

/// What a write command gets after Graph accepted the write, to read and
/// show its result: the session (streams, output settings, Graph client,
/// account) and, for a command that asked for it, the download client.
/// The approval has been used by then, and the runner sends nothing more.
pub struct After<'a> {
    pub session: crate::commands::Session<'a>,
    pub download: Option<&'a crate::commands::download::Context>,
    /// For a series, what happened to each source request.
    pub series: Option<SeriesOutcome>,
}

/// What happened to the source requests of a series (`docs/SPEC.md`
/// section 6.2), in send order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesOutcome {
    /// The object the create made, when its answer named one of the
    /// plan's kind, or why none was bound. Without it no source request
    /// was sent.
    pub created: std::result::Result<Bound, Unbound>,
    pub sends: Vec<SourceSend>,
}

impl SeriesOutcome {
    /// The search the create made, when one was bound.
    pub fn search(&self) -> Option<SearchId> {
        match &self.created {
            Ok(Bound::Search(search)) => Some(*search),
            _ => None,
        }
    }

    /// The hold the create made, when its answer gave a usable id: bound,
    /// or not bound because its query differs.
    pub fn hold(&self) -> Option<&HoldId> {
        match &self.created {
            Ok(Bound::Hold(hold)) | Err(Unbound::QueryChanged(hold)) => Some(hold),
            _ => None,
        }
    }
}

/// One source request of a series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSend {
    /// Graph accepted it.
    Sent { status: u16 },
    /// Graph refused it with a client error: Graph's code and the status.
    Refused { code: String, status: u16 },
    /// It may or may not have been applied.
    Unclear,
    /// It was not sent: an earlier request stopped the series, or no
    /// token could be had for it.
    NotSent,
}

impl SourceSend {
    /// `sent`, `refused`, `unclear` or `not sent`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Sent { .. } => "sent",
            Self::Refused { .. } => "refused",
            Self::Unclear => "unclear",
            Self::NotSent => "not sent",
        }
    }
}

/// What the result of a write is.
#[derive(Debug)]
pub enum Applied {
    /// The result, printed in the write envelope. A reason, such as an
    /// operation that did not succeed, makes the exit 4, with the reasons
    /// as the envelope's `outcome`.
    Result { result: Value, reasons: Vec<Value> },
    /// A document the command printed in its own shape, such as the wait
    /// deadline's exit 5 (`docs/SPEC.md` section 3.3).
    Produced(crate::commands::Produced),
}

impl Applied {
    /// A result with no reasons.
    pub fn result(result: Value) -> Self {
        Self::Result {
            result,
            reasons: Vec::new(),
        }
    }
}

/// The body of one write command, run by `cli`'s write runner, which
/// checks `--no-write` and the read-only session, signs in, decides on the
/// plan, sends it and prints the outcome.
#[async_trait]
pub trait WriteCommand: Send {
    /// Checks that need no sign-in, such as the KQL guard on a query given
    /// on the command line, with the settings from `config.json`. Runs
    /// before sign-in; a command keeps what it needs from `settings`.
    fn check(&mut self, _settings: &WriteSettings) -> Result<()> {
        Ok(())
    }

    /// The read-only preflight, then the plan, or what already exists when
    /// nothing needs to be sent. Only Graph GETs and token refreshes may be
    /// sent here.
    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned>;

    /// Runs after approval and before the send: a command whose plan
    /// rests on state another person can change (an action's search)
    /// reads it again and refuses when it differs from what the plan
    /// showed. Reads only. A change after this read is still possible.
    async fn recheck(&mut self, _preflight: &mut Preflight<'_>) -> Result<()> {
        Ok(())
    }

    /// `recheck`, or a stop with nothing sent: a command whose earlier wait
    /// installed the Ctrl-C handler listens for it here and returns
    /// `Planned::Stopped`, which the runner prints as it prints a plan's.
    async fn recheck_or_stop(&mut self, preflight: &mut Preflight<'_>) -> Result<Option<Planned>> {
        self.recheck(preflight).await.map(|()| None)
    }

    /// Whether the command downloads files after its write, so that the
    /// runner sets up the download client.
    fn downloads(&self) -> bool {
        false
    }

    /// Which keys of `volume` in `config.json` the command reads, so that a
    /// bad setting there stops only the commands that use it.
    fn volume_use(&self) -> crate::report::volume::VolumeUse {
        crate::report::volume::VolumeUse::None
    }

    /// Whether the command looks at what was downloaded for a case, so
    /// that it reads `defaults.data_dir`.
    fn reads_data_root(&self) -> bool {
        false
    }

    /// Whether the command makes a profile of a report, so that it reads
    /// `identity` and `defaults.top` and a bad setting there stops only the
    /// commands that use them.
    fn profiles(&self) -> bool {
        false
    }

    /// The error of a first request that Graph refused with a client error
    /// (`PurviewError::Graph`), for a command that tells one refusal apart,
    /// such as a hold name already used in another case. It runs before
    /// Graph's text is removed from the error. Nothing was created.
    fn refusal(&self, error: PurviewError) -> PurviewError {
        error
    }

    /// The digest given with `--expect-digest`, which the plan's must
    /// equal: otherwise the runner sends nothing and exits 3
    /// (`DigestMismatch`); a dry run shows the plan with a warning.
    fn expected_digest(&self) -> Option<&str> {
        None
    }

    /// The result shown after Graph accepted the write.
    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied>;

    /// After an unclear outcome: what the write may have created, for the
    /// person to check. Reads only.
    async fn reconcile(&mut self, _preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        Ok(Reconciled::default())
    }
}

/// The JSON document of a write that was not sent (exit 3).
pub fn not_applied_value(plan: &WritePlan, reason: NotApplied) -> Value {
    json!({
        "plan": plan.to_value(),
        "applied": false,
        "error": {
            "code": reason.code(),
            "status": 0,
            "message": reason.message(),
        }
    })
}

/// The `results` of a write that was not needed (exit 0): `{"applied":
/// false, "plan": null, "result", "reused": true}`.
pub fn existing_value(result: Value) -> Value {
    json!({
        "applied": false,
        "plan": Value::Null,
        "result": result,
        "reused": true,
    })
}

/// The `results` of a write that ran (exit 0): `{"applied", "plan",
/// "result"}`, with `result` null after a dry run.
pub fn results_value(plan: &WritePlan, applied: bool, result: Option<Value>) -> Value {
    json!({
        "applied": applied,
        "plan": plan.to_value(),
        "result": result.unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::ScriptedInput;
    use crate::routes::CaseId;

    fn plan() -> WritePlan {
        WritePlan::new(PlanInput {
            command: "search create",
            account: "alex@contoso.example".into(),
            tenant: "00000000-0000-4000-8000-000000000002".into(),
            route: WriteRoute::CreateSearch(
                CaseId::parse("00000000-0000-4000-8000-000000000011").unwrap(),
            ),
            body: json!({"displayName": "s", "contentQuery": "\"orders-api\""}),
            effects: vec!["Creates a search over all tenant mailboxes. Places no hold.".into()],
            warnings: vec!["w".into()],
            preflight: vec![json!({"read": "case", "status": "active"})],
            blocked: None,
        })
        .unwrap()
    }

    #[test]
    fn the_plan_holds_what_will_be_sent() {
        let plan = plan();
        let value = plan.to_value();
        assert_eq!(value["command"], "search create");
        assert_eq!(value["account"], "alex@contoso.example");
        assert_eq!(value["method"], "POST");
        assert_eq!(
            value["path"],
            "/security/cases/ediscoveryCases/00000000-0000-4000-8000-000000000011/searches"
        );
        assert_eq!(value["body"]["contentQuery"], "\"orders-api\"");
        assert_eq!(value["effects"][0], plan.effects[0]);
        assert_eq!(value["warnings"], json!(["w"]));
        assert_eq!(value["preflight"][0]["read"], "case");
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "account",
                "body",
                "command",
                "digest",
                "effects",
                "method",
                "path",
                "preflight",
                "tenant",
                "warnings"
            ]
        );
    }

    #[test]
    fn the_digest_covers_method_path_and_the_bytes() {
        let plan = plan();
        assert_eq!(plan.digest(), digest("POST", plan.path(), plan.body()));
        assert_eq!(plan.to_value()["digest"], plan.digest());
        assert_eq!(plan.digest().len(), 64);
        let mut changed = plan.body().to_vec();
        changed.push(b' ');
        assert_ne!(plan.digest(), digest("POST", plan.path(), &changed));
        assert_ne!(plan.digest(), digest("POST", "/other", plan.body()));
        // Known value, from `printf 'POST\n/p\n{}' | shasum -a 256`.
        assert_eq!(
            digest("POST", "/p", b"{}"),
            "70afba2bdaa6e008e2c7c76079284057d04446716920855bb1c95f65a9b7fece"
        );
    }

    fn series() -> WritePlan {
        plan()
            .with_sources(vec![
                json!({"@odata.type": "microsoft.graph.security.userSource", "email": "a"}),
                json!({"@odata.type": "microsoft.graph.security.siteSource"}),
            ])
            .unwrap()
    }

    #[test]
    fn a_series_lists_every_request_and_digests_them_all() {
        let plan = series();
        let value = plan.to_value();
        let requests = value["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0]["path"], value["path"]);
        assert_eq!(
            requests[1]["path"],
            "/security/cases/ediscoveryCases/00000000-0000-4000-8000-000000000011/searches/\
             {search}/additionalSources"
        );
        assert_eq!(
            requests[2]["body"]["@odata.type"],
            "microsoft.graph.security.siteSource"
        );
        assert_ne!(plan.digest(), self::plan().digest());
        // Moving a byte from one body to the next changes the digest.
        let one = series_digest(&[("POST", "/p".into(), b"ab"), ("POST", "/p".into(), b"c")]);
        let two = series_digest(&[("POST", "/p".into(), b"a"), ("POST", "/p".into(), b"bc")]);
        assert_ne!(one, two);
        assert!(self::plan().to_value().get("requests").is_none());
        let mut text = Vec::new();
        plan.write_text(&mut text, &Redactor::new()).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert!(text.contains("    2. POST /security/cases/"), "{text}");
        // Only a search create takes sources, and at least one.
        let close = WritePlan::new(PlanInput {
            command: "case close",
            account: String::new(),
            tenant: String::new(),
            route: WriteRoute::CloseCase(CaseId::NIL),
            body: Value::Null,
            effects: Vec::new(),
            warnings: Vec::new(),
            preflight: Vec::new(),
            blocked: None,
        })
        .unwrap();
        assert!(close.with_sources(vec![json!({})]).is_err());
        assert!(self::plan().with_sources(Vec::new()).is_err());
    }

    #[tokio::test]
    async fn an_approved_series_binds_its_sources_to_the_new_search() {
        let settings = ApprovalSettings {
            yes: true,
            ..Default::default()
        };
        let decision = decide(
            series(),
            settings,
            &ScriptedInput::new(&[]),
            &mut Vec::new(),
            &Redactor::new(),
        )
        .await
        .unwrap();
        let Decision::Approved(write) = decision else {
            panic!("{decision:?}")
        };
        let (first, pending) = write.split_series();
        assert_eq!(first.route(), series().route());
        // A second split hands out nothing.
        let (first, again) = first.split_series();
        assert!(again.is_none());
        assert_eq!(first.route(), series().route());
        let pending = pending.unwrap();
        assert_eq!(pending.len(), 2);
        let answer = |body: Option<Value>| WriteResponse {
            status: 201,
            location: None,
            body,
        };
        let search = SearchId::parse("00000000-0000-4000-8000-000000000012").unwrap();
        let (bound, sources) = pending
            .bind_sources(&answer(Some(json!({"id": search.to_string()}))))
            .unwrap();
        assert_eq!(bound, Bound::Search(search));
        assert_eq!(sources.len(), 2);
        for source in &sources {
            assert!(matches!(source.route(), WriteRoute::AddSource(_, s) if *s == search));
            assert!(source.by_flag());
        }
        assert_eq!(
            serde_json::from_slice::<Value>(sources[0].body()).unwrap()["email"],
            "a"
        );
    }

    const HOLD_CASE: &str = "00000000-0000-4000-8000-000000000031";

    fn hold_text() -> PlanText {
        PlanText {
            command: "hold create",
            account: "alex@contoso.example".into(),
            tenant: "00000000-0000-4000-8000-000000000002".into(),
            effects: vec!["e".into()],
            warnings: Vec::new(),
            preflight: Vec::new(),
        }
    }

    fn hold_series(query: Option<&str>) -> WritePlan {
        WritePlan::create_hold(
            hold_text(),
            CaseId::parse(HOLD_CASE).unwrap(),
            &CreateHold {
                display_name: "h",
                description: "d",
                content_query: query,
            },
            &[
                HoldSource::Mailbox {
                    email: "alex@contoso.example",
                },
                HoldSource::Mailbox {
                    email: "sam@contoso.example",
                },
            ],
        )
        .unwrap()
    }

    #[test]
    fn a_review_set_write_is_planned_only_from_its_typed_request() {
        use crate::model::requests::{ConversationExpansion, ItemsToInclude, SearchReference};
        let case = CaseId::parse(HOLD_CASE).unwrap();
        for route in [
            WriteRoute::CreateReviewSet(case),
            WriteRoute::AddToReviewSet(case, ReviewSetId::nil()),
            WriteRoute::ExportReviewSet(case, ReviewSetId::nil()),
        ] {
            let refused = WritePlan::new(PlanInput {
                command: "review-set create",
                account: String::new(),
                tenant: String::new(),
                route,
                body: json!({"displayName": "r"}),
                effects: Vec::new(),
                warnings: Vec::new(),
                preflight: Vec::new(),
                blocked: None,
            });
            assert!(refused.is_err());
        }
        let text = || PlanText {
            command: "review-set add",
            account: "a@contoso.example".into(),
            tenant: "t".into(),
            effects: Vec::new(),
            warnings: Vec::new(),
            preflight: Vec::new(),
        };
        let created = WritePlan::create_review_set(
            text(),
            case,
            &CreateReviewSet {
                display_name: "r",
                description: "d",
            },
        )
        .unwrap();
        assert_eq!(
            created.to_value()["path"],
            format!("/security/cases/ediscoveryCases/{HOLD_CASE}/reviewSets")
        );
        let search = SearchId::parse("00000000-0000-4000-8000-000000000051").unwrap();
        let set = ReviewSetId::parse("00000000-0000-4000-8000-000000000061").unwrap();
        let added = WritePlan::add_to_review_set(
            text(),
            case,
            set,
            &AddToReviewSet {
                search: SearchReference { id: search },
                items_to_include: ItemsToInclude::WithPartiallyIndexed,
                additional_data_options: Some(ConversationExpansion),
            },
            Some(Blocked::Concurrent("c".into())),
        )
        .unwrap();
        let value = added.to_value();
        assert_eq!(
            value["path"],
            format!(
                "/security/cases/ediscoveryCases/{HOLD_CASE}/reviewSets/\
                 00000000-0000-4000-8000-000000000061/addToReviewSet"
            )
        );
        assert_eq!(
            value["body"],
            json!({
                "search": {"id": "00000000-0000-4000-8000-000000000051"},
                "itemsToInclude": "searchHits,partiallyIndexed",
                "additionalDataOptions": "messageConversationExpansion",
            })
        );
        assert!(added.blocked().is_some());
        let exported = WritePlan::export_review_set(
            text(),
            case,
            ReviewSetId::parse("00000000-0000-4000-8000-000000000061").unwrap(),
            &crate::model::requests::ExportReviewSet {
                output_name: "orders",
                description: "d",
                export_options: crate::model::requests::OriginalFiles,
                export_structure: crate::model::requests::ExportFormat::Pst,
            },
            Some(Blocked::Filling("f".into())),
        )
        .unwrap();
        let value = exported.to_value();
        assert_eq!(
            value["path"],
            format!(
                "/security/cases/ediscoveryCases/{HOLD_CASE}/reviewSets/\
                 00000000-0000-4000-8000-000000000061/export"
            )
        );
        assert_eq!(
            value["body"],
            json!({
                "outputName": "orders",
                "description": "d",
                "exportOptions": "originalFiles",
                "exportStructure": "pst",
            })
        );
        assert!(matches!(
            exported.blocked().map(Blocked::error),
            Some(PurviewError::ReviewSetFilling(_))
        ));
    }

    #[test]
    fn a_hold_is_planned_only_from_its_typed_request() {
        let case = CaseId::parse(HOLD_CASE).unwrap();
        for route in [
            WriteRoute::CreateHold(case),
            WriteRoute::AddHoldUserSource(case, HoldId::nil()),
            WriteRoute::AddHoldSiteSource(case, HoldId::nil()),
        ] {
            let refused = WritePlan::new(PlanInput {
                command: "hold create",
                account: String::new(),
                tenant: String::new(),
                route,
                body: json!({"displayName": "h"}),
                effects: Vec::new(),
                warnings: Vec::new(),
                preflight: Vec::new(),
                blocked: None,
            });
            assert!(refused.is_err());
        }
        let plan = hold_series(None);
        let value = plan.to_value();
        assert_eq!(
            value["path"],
            format!("/security/cases/ediscoveryCases/{HOLD_CASE}/legalHolds")
        );
        assert_eq!(
            value["body"],
            json!({"displayName": "h", "description": "d"})
        );
        let requests = value["requests"].as_array().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requests[1]["path"],
            format!("/security/cases/ediscoveryCases/{HOLD_CASE}/legalHolds/{{hold}}/userSources")
        );
        assert_eq!(
            requests[2]["body"],
            json!({"email": "sam@contoso.example", "includedSources": "mailbox"})
        );
        // The digest covers every request, and the query.
        assert_ne!(
            plan.digest(),
            hold_series(Some("sent>=2025-01-01")).digest()
        );
        // A change to a source alone, with the create's body the same,
        // changes the digest.
        let other_source = WritePlan::create_hold(
            hold_text(),
            case,
            &CreateHold {
                display_name: "h",
                description: "d",
                content_query: None,
            },
            &[
                HoldSource::Mailbox {
                    email: "alex@contoso.example",
                },
                HoldSource::Mailbox {
                    email: "kim@contoso.example",
                },
            ],
        )
        .unwrap();
        assert_ne!(plan.digest(), other_source.digest());
        assert_eq!(plan.digest(), hold_series(None).digest());
        assert!(WritePlan::create_hold(
            hold_text(),
            case,
            &CreateHold {
                display_name: "h",
                description: "d",
                content_query: None
            },
            &[]
        )
        .is_err());
        // A search create cannot be given hold sources, nor the reverse.
        assert!(hold_series(None).with_sources(vec![json!({})]).is_err());
        let single = WritePlan::add_hold_source(
            hold_text(),
            case,
            HoldId::parse("00000000-0000-4000-8000-000000000041").unwrap(),
            &HoldSource::Mailbox {
                email: "alex@contoso.example",
            },
        )
        .unwrap();
        assert_eq!(
            single.path(),
            format!(
                "/security/cases/ediscoveryCases/{HOLD_CASE}/legalHolds/\
                 00000000-0000-4000-8000-000000000041/userSources"
            )
        );
        assert!(single.to_value().get("requests").is_none());
    }

    async fn approved(plan: WritePlan) -> ApprovedWrite {
        let decision = decide(
            plan,
            ApprovalSettings {
                yes: true,
                ..Default::default()
            },
            &ScriptedInput::new(&[]),
            &mut Vec::new(),
            &Redactor::new(),
        )
        .await
        .unwrap();
        let Decision::Approved(write) = decision else {
            panic!("{decision:?}")
        };
        write
    }

    #[tokio::test]
    async fn a_hold_series_binds_only_a_hold_id_whose_answer_echoes_the_query() {
        let answer = |body: Value| WriteResponse {
            status: 201,
            location: Some("https://other.example/x".into()),
            body: Some(body),
        };
        let hold = "00000000-0000-4000-8000-000000000041";
        // No query sent: an empty string, null or a missing key echo it.
        for echo in [json!(""), Value::Null, json!("  ")] {
            let (_, pending) = approved(hold_series(None)).await.split_series();
            let (bound, sources) = pending
                .unwrap()
                .bind_sources(&answer(json!({"id": hold, "contentQuery": echo})))
                .unwrap();
            assert_eq!(bound, Bound::Hold(HoldId::parse(hold).unwrap()));
            assert_eq!(sources.len(), 2);
            assert!(sources[0]
                .plan()
                .path()
                .ends_with(&format!("/legalHolds/{hold}/userSources")));
        }
        let (_, pending) = approved(hold_series(None)).await.split_series();
        assert!(pending
            .unwrap()
            .bind_sources(&answer(json!({"id": hold})))
            .is_ok());
        // A query that differs, or one where none was sent, binds nothing.
        for (sent, echo) in [
            (Some("sent>=2025-01-01"), json!("sent>=2025-01-02")),
            (Some("sent>=2025-01-01"), json!("sent>=2025-01-01 ")),
            (Some("sent>=2025-01-01"), json!("")),
            (Some("sent>=2025-01-01"), json!(1)),
            (None, json!("x")),
        ] {
            let (_, pending) = approved(hold_series(sent)).await.split_series();
            assert_eq!(
                pending
                    .unwrap()
                    .bind_sources(&answer(json!({"id": hold, "contentQuery": echo})))
                    .map(|(bound, _)| bound),
                Err(Unbound::QueryChanged(HoldId::parse(hold).unwrap()))
            );
        }
        let (_, pending) = approved(hold_series(Some("sent>=2025-01-01")))
            .await
            .split_series();
        assert!(pending
            .unwrap()
            .bind_sources(&answer(
                json!({"id": hold, "contentQuery": "sent>=2025-01-01"})
            ))
            .is_ok());
        // An id that is no hold id, or none, binds nothing.
        for body in [json!({"id": "a/b"}), json!({"id": 7}), json!({})] {
            let (_, pending) = approved(hold_series(None)).await.split_series();
            assert_eq!(
                pending
                    .unwrap()
                    .bind_sources(&answer(body))
                    .map(|(bound, _)| bound),
                Err(Unbound::NoId)
            );
        }
        // A search series binds a search id only.
        let (_, pending) = approved(series()).await.split_series();
        assert_eq!(
            pending
                .unwrap()
                .bind_sources(&answer(json!({"id": "not-a-guid"})))
                .map(|(bound, _)| bound),
            Err(Unbound::NoId)
        );
    }

    /// A site source in a hold's series goes to the hold's site sources,
    /// bound to the hold the create made, never to the placeholder.
    #[tokio::test]
    async fn a_hold_series_binds_a_site_source_to_the_new_hold() {
        let site = "https://contoso.sharepoint.example/sites/orders";
        let plan = WritePlan::create_hold(
            hold_text(),
            CaseId::parse(HOLD_CASE).unwrap(),
            &CreateHold {
                display_name: "h",
                description: "d",
                content_query: None,
            },
            &[
                HoldSource::Mailbox {
                    email: "alex@contoso.example",
                },
                HoldSource::Site { web_url: site },
            ],
        )
        .unwrap();
        let requests = plan.to_value()["requests"].clone();
        assert_eq!(
            requests[2]["path"],
            format!("/security/cases/ediscoveryCases/{HOLD_CASE}/legalHolds/{{hold}}/siteSources")
        );
        assert_eq!(requests[2]["body"], json!({"site": {"webUrl": site}}));
        let hold = "00000000-0000-4000-8000-000000000041";
        let (_, pending) = approved(plan).await.split_series();
        let (_, sources) = pending
            .unwrap()
            .bind_sources(&WriteResponse {
                status: 201,
                location: None,
                body: Some(json!({"id": hold, "contentQuery": ""})),
            })
            .unwrap();
        assert_eq!(
            sources[1].plan().path(),
            format!("/security/cases/ediscoveryCases/{HOLD_CASE}/legalHolds/{hold}/siteSources")
        );
        assert_eq!(
            sources[1].plan().route(),
            &WriteRoute::AddHoldSiteSource(
                CaseId::parse(HOLD_CASE).unwrap(),
                HoldId::parse(hold).unwrap()
            )
        );
    }

    #[test]
    fn a_body_that_is_not_an_object_is_refused() {
        let mut input = PlanInput {
            command: "case create",
            account: String::new(),
            tenant: String::new(),
            route: WriteRoute::CreateCase,
            body: json!([]),
            effects: Vec::new(),
            warnings: Vec::new(),
            preflight: Vec::new(),
            blocked: None,
        };
        assert!(WritePlan::new(input.clone()).is_err());
        input.body = json!({});
        assert!(WritePlan::new(input).is_ok());
    }

    async fn decision(settings: ApprovalSettings, answers: &[&str]) -> (Decision, String) {
        let input = ScriptedInput::new(answers);
        let mut prompt = Vec::new();
        let decision = decide(plan(), settings, &input, &mut prompt, &Redactor::new())
            .await
            .unwrap();
        (decision, String::from_utf8(prompt).unwrap())
    }

    #[tokio::test]
    async fn dry_run_wins_over_yes() {
        let settings = ApprovalSettings {
            dry_run: true,
            yes: true,
            interactive: true,
            ..Default::default()
        };
        let (decision, prompt) = decision(settings.clone(), &["y"]).await;
        assert!(matches!(decision, Decision::DryRun(_)));
        assert!(prompt.is_empty());
    }

    #[tokio::test]
    async fn yes_approves_without_asking() {
        let settings = ApprovalSettings {
            yes: true,
            interactive: true,
            ..Default::default()
        };
        let (decision, prompt) = decision(settings, &[]).await;
        let Decision::Approved(write) = decision else {
            panic!("{decision:?}")
        };
        assert!(write.by_flag());
        assert_eq!(write.body(), plan().body());
        assert!(prompt.is_empty());
    }

    #[tokio::test]
    async fn without_yes_no_one_to_ask_means_confirmation_required() {
        for settings in [
            ApprovalSettings::default(),
            ApprovalSettings {
                no_input: true,
                interactive: true,
                ..Default::default()
            },
        ] {
            let (decision, prompt) = decision(settings.clone(), &["y"]).await;
            assert!(
                matches!(
                    decision,
                    Decision::NotApplied(_, NotApplied::ConfirmationRequired)
                ),
                "{settings:?}"
            );
            assert!(prompt.is_empty());
        }
    }

    #[tokio::test]
    async fn at_a_terminal_only_yes_approves() {
        let settings = ApprovalSettings {
            interactive: true,
            ..Default::default()
        };
        for answer in ["y", "Y", "yes", " YES\n"] {
            let (decision, prompt) = decision(settings.clone(), &[answer]).await;
            let Decision::Approved(write) = decision else {
                panic!("{answer:?}: {decision:?}")
            };
            assert!(!write.by_flag());
            assert!(
                prompt.starts_with("Plan: purview search create\n"),
                "{prompt}"
            );
            assert!(prompt.ends_with("Apply? [y/N] "), "{prompt}");
        }
        for answers in [&["n"][..], &[""], &["no"], &["yess"], &[]] {
            let (decision, _) = decision(settings.clone(), answers).await;
            assert!(
                matches!(decision, Decision::NotApplied(_, NotApplied::Declined)),
                "{answers:?}"
            );
        }
    }

    /// Compiles only while `ApprovedWrite` is not `Clone`: with a `Clone`
    /// impl, the call below would be ambiguous.
    #[test]
    fn an_approved_write_cannot_be_copied() {
        trait AmbiguousIfClone<A> {
            fn check() {}
        }
        impl<T: ?Sized> AmbiguousIfClone<()> for T {}
        impl<T: Clone> AmbiguousIfClone<u8> for T {}
        <ApprovedWrite as AmbiguousIfClone<_>>::check();
    }

    #[test]
    fn the_exit_3_document_has_the_plan_and_the_reason() {
        let value = not_applied_value(&plan(), NotApplied::ConfirmationRequired);
        assert_eq!(value["applied"], false);
        assert_eq!(value["error"]["code"], "ConfirmationRequired");
        assert_eq!(value["error"]["status"], 0);
        assert_eq!(value["plan"], plan().to_value());
        assert_eq!(
            not_applied_value(&plan(), NotApplied::Declined)["error"]["code"],
            "Declined"
        );
    }

    #[test]
    fn the_plan_text_is_sanitised() {
        let mut input = PlanInput {
            command: "case create",
            account: "alex@contoso.example".into(),
            tenant: "t".into(),
            route: WriteRoute::CreateCase,
            body: json!({"displayName": "a\u{1b}[31mb"}),
            effects: vec!["e\u{7}".into()],
            warnings: vec!["w\u{1b}".into()],
            preflight: Vec::new(),
            blocked: None,
        };
        input.account.push('\u{1b}');
        let mut out = Vec::new();
        WritePlan::new(input)
            .unwrap()
            .write_text(&mut out, &Redactor::new())
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\u{7}'), "{text:?}");
    }

    #[test]
    fn the_plan_text_is_redacted_and_shows_the_preflight() {
        let secret = ["canary", "\"quoted\\secret-0042"].concat();
        let redactor = Redactor::new();
        redactor.register(&secret);
        let signed = ["https://", "files.contoso.example/a?sig=canary-sig-0043"].concat();
        let input = PlanInput {
            command: "case create",
            account: "alex@contoso.example".into(),
            tenant: "t".into(),
            route: WriteRoute::CreateCase,
            body: json!({"description": format!("see {signed} and {secret}")}),
            effects: vec![format!("e {secret}")],
            warnings: vec![format!("w {signed}")],
            preflight: vec![
                json!({"case": "none with that name"}),
                json!("holds: none"),
                json!({ signed.clone(): "a signed link used as a key" }),
            ],
            blocked: None,
        };
        let mut out = Vec::new();
        WritePlan::new(input)
            .unwrap()
            .write_text(&mut out, &redactor)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("canary-sig-0043"), "{text}");
        assert!(!text.contains("secret-0042"), "{text}");
        assert!(text.contains("  preflight:\n"), "{text}");
        assert!(text.contains("none with that name"), "{text}");
        assert!(text.contains("    - holds: none\n"), "{text}");
    }
    const RELEASE_HOLD: &str = "00000000-0000-4000-8000-000000000041";

    fn subject() -> Value {
        json!({
            "id": RELEASE_HOLD,
            "displayName": "h",
            "description": "d",
            "contentQuery": "",
            "isEnabled": true,
            "users": [{"id": "u1", "email": "alex@contoso.example", "includedSources": ["mailbox"]}],
            "sites": [],
        })
    }

    fn release(subject: &Value) -> WritePlan {
        WritePlan::release_hold(
            PlanText {
                command: "hold release",
                ..hold_text()
            },
            CaseId::parse(HOLD_CASE).unwrap(),
            HoldId::parse(RELEASE_HOLD).unwrap(),
            subject,
        )
        .unwrap()
        .with_typed_confirmation("hold name", "h".into())
    }

    #[test]
    fn a_release_digest_covers_the_hold_as_read() {
        let plan = release(&subject());
        let method = ["DEL", "ETE"].concat();
        assert_eq!(plan.method(), method);
        assert!(plan.body().is_empty());
        assert!(plan.requires_digest());
        assert_eq!(
            plan.path(),
            format!("/security/cases/ediscoveryCases/{HOLD_CASE}/legalHolds/{RELEASE_HOLD}")
        );
        assert_eq!(plan.to_value()["body"], Value::Null);
        // Not the digest of the request alone, nor of a one-request series.
        assert_ne!(plan.digest(), digest(&method, plan.path(), b""));
        assert_ne!(
            plan.digest(),
            series_digest(&[(method.as_str(), plan.path().to_owned(), b"")])
        );
        assert_eq!(plan.digest(), release(&subject()).digest());
        // Every field of the subject counts, and null is not "".
        for (pointer, value) in [
            ("/displayName", json!("h2")),
            ("/description", Value::Null),
            ("/description", json!("")),
            ("/contentQuery", Value::Null),
            ("/isEnabled", json!(false)),
            ("/users/0/email", json!("sam@contoso.example")),
            ("/users/0/id", json!("u2")),
            ("/users/0/includedSources", json!(["mailbox", "site"])),
        ] {
            let mut changed = subject();
            *changed.pointer_mut(pointer).unwrap() = value.clone();
            assert_ne!(
                release(&changed).digest(),
                plan.digest(),
                "{pointer} {value}"
            );
        }
        let mut more = subject();
        more["sites"] = json!([{"id": "s1", "webUrl": "https://contoso.example/sites/a"}]);
        assert_ne!(release(&more).digest(), plan.digest());
        let mut with_url = subject();
        with_url["users"][0]["siteWebUrl"] = Value::Null;
        assert_ne!(release(&with_url).digest(), plan.digest());
        // Only the typed constructor builds a release.
        let refused = WritePlan::new(PlanInput {
            command: "hold release",
            account: String::new(),
            tenant: String::new(),
            route: WriteRoute::ReleaseHold(CaseId::NIL, HoldId::nil()),
            body: Value::Null,
            effects: Vec::new(),
            warnings: Vec::new(),
            preflight: Vec::new(),
            blocked: None,
        });
        assert!(refused.is_err());
        assert!(!self::plan().requires_digest());
    }

    async fn release_decision(
        settings: ApprovalSettings,
        answers: &[&str],
    ) -> (Decision, String, usize) {
        let input = ScriptedInput::new(answers);
        let mut prompt = Vec::new();
        let decision = decide(
            release(&subject()),
            settings,
            &input,
            &mut prompt,
            &Redactor::new(),
        )
        .await
        .unwrap();
        (decision, String::from_utf8(prompt).unwrap(), input.reads())
    }

    #[tokio::test]
    async fn yes_approves_a_release_only_with_its_digest() {
        let digest = release(&subject()).digest().to_owned();
        for interactive in [false, true] {
            for expected in [None, Some("0".repeat(64))] {
                let settings = ApprovalSettings {
                    yes: true,
                    interactive,
                    expected_digest: expected.clone(),
                    ..Default::default()
                };
                let (decision, prompt, reads) = release_decision(settings, &["h"]).await;
                assert!(
                    matches!(
                        decision,
                        Decision::NotApplied(_, NotApplied::DigestRequired)
                    ),
                    "{interactive} {expected:?}"
                );
                assert!(prompt.is_empty());
                assert_eq!(reads, 0);
            }
            let settings = ApprovalSettings {
                yes: true,
                interactive,
                expected_digest: Some(digest.clone()),
                ..Default::default()
            };
            let (decision, _, reads) = release_decision(settings, &[]).await;
            let Decision::Approved(write) = decision else {
                panic!("{decision:?}")
            };
            assert!(write.by_flag());
            assert_eq!(reads, 0);
        }
        // No one to ask: the digest rule's message, whatever the digest.
        for settings in [
            ApprovalSettings::default(),
            ApprovalSettings {
                no_input: true,
                interactive: true,
                expected_digest: Some(digest.clone()),
                ..Default::default()
            },
        ] {
            let (decision, _, reads) = release_decision(settings, &["h"]).await;
            assert!(matches!(
                decision,
                Decision::NotApplied(_, NotApplied::DigestRequired)
            ));
            assert_eq!(reads, 0);
        }
        assert_eq!(NotApplied::DigestRequired.code(), "ConfirmationRequired");
        let message = NotApplied::DigestRequired.message();
        assert!(message.contains("--yes"), "{message}");
        assert!(message.contains("--expect-digest"), "{message}");
        assert!(message.contains("--dry-run"), "{message}");
        // Other plans keep today's message.
        assert!(!NotApplied::ConfirmationRequired
            .message()
            .contains("--expect-digest"));
    }

    #[tokio::test]
    async fn at_a_terminal_a_release_needs_the_hold_name_typed() {
        let settings = ApprovalSettings {
            interactive: true,
            ..Default::default()
        };
        let (decision, prompt, _) = release_decision(settings.clone(), &[" h "]).await;
        assert!(matches!(decision, Decision::Approved(_)), "{decision:?}");
        assert!(
            prompt.ends_with("Type the hold name to apply (h): "),
            "{prompt}"
        );
        for answers in [&["y"][..], &["yes"], &[""], &[]] {
            let (decision, _, _) = release_decision(settings.clone(), answers).await;
            assert!(
                matches!(decision, Decision::NotApplied(_, NotApplied::Declined)),
                "{answers:?}"
            );
        }
    }
}

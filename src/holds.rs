//! A hold policy's intended list, effective scope and state
//! (`docs/SPEC.md` section 3.5, phase 8).
//!
//! The hold list is its own type with its own marker, so that a search's
//! list (`sources::IntendedList`, which must hold a mailbox) and a hold's
//! (which may hold sites alone) can never be read as each other. The two
//! share only the entry format. A hold list may also open with one
//! `query sha256:<hex>` entry, the SHA-256 of the `contentQuery` sent, so
//! that `hold source add` can tell the hold still holds what its plan
//! showed; a list without it records a hold with no query. `hold create`
//! writes the list.
//!
//! What a hold covers is its sources as read, not its list. A source's
//! kind comes from the collection it was read from. The "List userSources"
//! and "List siteSources" examples carry no `@odata.type` (Docs), so none
//! is required; one that names another type means the scope cannot be
//! established.

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::sources::{usable_address, Intended, SiteUrl};

/// The start of a hold's intended list in its description.
pub const LIST_START: &str = "[[purview-hold-sources v1:";
/// The end of the list.
pub const LIST_END: &str = "]]";
/// What marks text as holding a hold list, of any version.
const MARKER: &str = "[[purview-hold-sources";
/// The start of the list's query entry.
const QUERY_ENTRY: &str = "query sha256:";

/// The SHA-256 of `query`'s UTF-8 bytes, as 64 lower-case hexadecimal
/// digits: what a hold list records of the `contentQuery` sent.
pub fn query_sha256(query: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(query.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The sources a hold is meant to have, in send order: people's
/// mailboxes, teams, OneDrives, then sites, and the digest of its query
/// when it has one. Unlike a search's list, it may hold sites alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldList {
    query: Option<String>,
    sources: Vec<Intended>,
}

impl HoldList {
    /// The list in send order. `None` when it is empty, when two entries
    /// name one source, or when two mailbox or team entries give one
    /// address (ignoring ASCII case) under different object ids: the
    /// source check matches user sources by address, so such a list would
    /// read one source as both present and absent. Also `None` when a site
    /// entry does not name a site's root (`SiteUrl::is_site_root`), the
    /// rule `--site` follows: the tool never writes one, and a hold on a
    /// subsite is placed on its parent (Docs).
    pub fn new(mut sources: Vec<Intended>) -> Option<Self> {
        sources.sort_by_key(Intended::rank);
        let repeated = sources.iter().enumerate().any(|(index, a)| {
            sources[index + 1..]
                .iter()
                .any(|b| a.same(b) || a.same_mail(b))
        });
        let subsite = sources
            .iter()
            .any(|source| matches!(source, Intended::Site { url } if !url.is_site_root()));
        (!sources.is_empty() && !repeated && !subsite).then_some(Self {
            query: None,
            sources,
        })
    }

    /// The list, recording `query` as the hold's `contentQuery` by its
    /// SHA-256.
    pub fn with_query(mut self, query: &str) -> Self {
        self.query = Some(query_sha256(query));
        self
    }

    pub fn sources(&self) -> &[Intended] {
        &self.sources
    }

    /// The SHA-256 the list records of the hold's query, or `None` for a
    /// hold with no query.
    pub fn query_digest(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// `[[purview-hold-sources v1: query sha256:…; mailbox <id> <mail>]]`,
    /// the one form `find` accepts.
    pub fn render(&self) -> String {
        format!("{LIST_START} {}{LIST_END}", self.entries())
    }

    /// Whether `content_query`, as the hold reads it, is what the list
    /// records: `matches`, `changed` or `unreadable`, or `None` when the
    /// list records no query and the hold has none.
    pub fn query_state(&self, content_query: Option<&Value>) -> Option<&'static str> {
        match (query_of(content_query), &self.query) {
            (QueryRead::Unreadable, _) => Some("unreadable"),
            (QueryRead::None, None) => None,
            (QueryRead::Text(query), Some(digest)) if query_sha256(query) == *digest => {
                Some("matches")
            }
            _ => Some("changed"),
        }
    }

    /// The position of each source among those of its kind, from 1:
    /// `site #2`.
    pub fn label(&self, index: usize) -> String {
        let kind = self.sources[index].kind();
        let position = self.sources[..=index]
            .iter()
            .filter(|source| source.kind() == kind)
            .count();
        format!("{kind} #{position}")
    }

    /// The entries as the list's one accepted form writes them.
    fn entries(&self) -> String {
        let mut entries: Vec<String> = Vec::new();
        if let Some(digest) = &self.query {
            entries.push(format!("{QUERY_ENTRY}{digest}"));
        }
        entries.extend(self.sources.iter().map(Intended::encode));
        entries.join("; ")
    }
}

/// What a hold's description holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldFound {
    /// No hold-list marker.
    None,
    /// Exactly one well-formed hold list.
    One(HoldList),
    /// A marker, but not exactly one well-formed list.
    Malformed,
}

/// Whether `text` holds anything that starts a hold list.
pub fn holds_marker(text: &str) -> bool {
    text.contains(MARKER)
}

/// The hold list in a hold's description.
pub fn find(description: Option<&str>) -> HoldFound {
    let Some(description) = description else {
        return HoldFound::None;
    };
    let Some(start) = description.find(MARKER) else {
        return HoldFound::None;
    };
    let Some(body) = description[start..].strip_prefix(LIST_START) else {
        return HoldFound::Malformed;
    };
    let Some(end) = body.find(LIST_END) else {
        return HoldFound::Malformed;
    };
    if holds_marker(&body[..end]) || holds_marker(&body[end..]) {
        return HoldFound::Malformed;
    }
    let Some(entries) = body[..end].strip_prefix(' ') else {
        return HoldFound::Malformed;
    };
    let mut parts: Vec<&str> = entries.split("; ").collect();
    // One query entry, first, with exactly 64 lower-case hexadecimal digits.
    let query = match parts
        .first()
        .and_then(|first| first.strip_prefix(QUERY_ENTRY))
    {
        Some(digest)
            if digest.len() == 64
                && digest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) =>
        {
            parts.remove(0);
            Some(digest.to_owned())
        }
        Some(_) => return HoldFound::Malformed,
        None => None,
    };
    let sources: Option<Vec<Intended>> = parts.into_iter().map(Intended::decode).collect();
    let list = sources
        .and_then(HoldList::new)
        .map(|list| HoldList { query, ..list });
    match list {
        // Only the list's own form is accepted: entries in send order, each
        // as the tool writes it.
        Some(list) if list.entries() == entries => HoldFound::One(list),
        _ => HoldFound::Malformed,
    }
}

/// A hold's `contentQuery` as every phase 8 command reads it
/// (`docs/SPEC.md` section 3.5): absent, `null`, or a string that is empty
/// or holds only white space is no query; any other string is a query,
/// compared byte for byte; any other type cannot be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryRead<'a> {
    None,
    Text(&'a str),
    Unreadable,
}

/// `contentQuery` read by that rule.
pub fn query_of(value: Option<&Value>) -> QueryRead<'_> {
    match value {
        None | Some(Value::Null) => QueryRead::None,
        Some(Value::String(query)) if query.trim().is_empty() => QueryRead::None,
        Some(Value::String(query)) => QueryRead::Text(query),
        Some(_) => QueryRead::Unreadable,
    }
}

/// Whether a hold's `contentQuery` is the query sent (`None` for no
/// query): no query by the rule above, or the same string byte for byte.
pub fn query_is(value: Option<&Value>, sent: Option<&str>) -> bool {
    match (query_of(value), sent) {
        (QueryRead::None, None) => true,
        (QueryRead::Text(found), Some(sent)) => found == sent,
        _ => false,
    }
}

/// The collection a source was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    User,
    Site,
}

impl Kind {
    /// `user source` or `site source`, for messages.
    pub fn noun(self) -> &'static str {
        match self {
            Self::User => "user source",
            Self::Site => "site source",
        }
    }

    /// The collection's name on the hold.
    pub fn list_name(self) -> &'static str {
        match self {
            Self::User => "userSources",
            Self::Site => "siteSources",
        }
    }

    fn odata_type(self) -> &'static str {
        match self {
            Self::User => "microsoft.graph.security.userSource",
            Self::Site => "microsoft.graph.security.siteSource",
        }
    }
}

/// The values `includedSources` may hold on a user source (Docs).
const INCLUDED: [&str; 2] = ["mailbox", "site"];

/// One source as the scope reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    User {
        id: String,
        email: String,
        included: BTreeSet<&'static str>,
        /// Present only when `included` holds `site`.
        site_web_url: Option<String>,
    },
    Site {
        id: String,
        web_url: String,
    },
}

impl Held {
    fn to_json(&self) -> Value {
        match self {
            Self::User {
                id,
                email,
                included,
                site_web_url,
            } => {
                let mut object = Map::new();
                object.insert("id".into(), json!(id));
                object.insert("email".into(), json!(email));
                object.insert("includedSources".into(), json!(included));
                if let Some(url) = site_web_url {
                    object.insert("siteWebUrl".into(), json!(url));
                }
                Value::Object(object)
            }
            Self::Site { id, web_url } => json!({"id": id, "webUrl": web_url}),
        }
    }
}

/// A string under `key` that holds more than white space.
fn text<'a>(item: &'a Value, key: &str) -> Option<&'a str> {
    item.get(key)?
        .as_str()
        .filter(|text| !text.trim().is_empty())
}

/// Whether `@odata.type`, if present, names `kind`'s type, with or without
/// the leading `#`.
fn type_agrees(item: &Value, kind: Kind) -> bool {
    match item.get("@odata.type") {
        None => true,
        Some(Value::String(found)) => found.strip_prefix('#').unwrap_or(found) == kind.odata_type(),
        Some(_) => false,
    }
}

/// `includedSources` split at commas, as a set of the documented values;
/// `None` when it is missing, empty, or holds anything else.
fn included_sources(item: &Value) -> Option<BTreeSet<&'static str>> {
    let mut set = BTreeSet::new();
    for part in text(item, "includedSources")?.split(',') {
        let part = part.trim();
        set.insert(*INCLUDED.iter().find(|known| **known == part)?);
    }
    Some(set)
}

/// One entry of `kind`'s list, at `position` (from 1), or the reason its
/// scope cannot be read, naming the source by kind and position only.
fn held(kind: Kind, position: usize, item: &Value) -> Result<Held, String> {
    let at = || format!("{} #{position}", kind.noun());
    if !item.is_object() {
        return Err(format!("{} is not a JSON object", at()));
    }
    if !type_agrees(item, kind) {
        return Err(format!(
            "{} has an @odata.type other than the {} type",
            at(),
            kind.noun()
        ));
    }
    let id = text(item, "id")
        .ok_or_else(|| format!("{} has no id", at()))?
        .to_owned();
    match kind {
        Kind::User => {
            let email = text(item, "email").ok_or_else(|| format!("{} has no email", at()))?;
            // The raw value is kept, for the subject and the release's
            // digest; one that is not a usable address leaves the scope
            // unestablished.
            if !usable_address(email) {
                return Err(format!(
                    "{} has an email that is not a usable mailbox address",
                    at()
                ));
            }
            let email = email.to_owned();
            let included = included_sources(item).ok_or_else(|| {
                format!(
                    "{} has an includedSources that is missing or holds a value other than \
                     mailbox and site",
                    at()
                )
            })?;
            let site_web_url = if included.contains("site") {
                let url = text(item, "siteWebUrl")
                    .ok_or_else(|| format!("{} includes site but has no siteWebUrl", at()))?;
                // A user source holds a OneDrive, `/personal/<name>`; any
                // other site there leaves the scope unestablished.
                if !SiteUrl::from_graph(url).is_some_and(|url| url.is_onedrive()) {
                    return Err(format!(
                        "{} has a siteWebUrl that is not a OneDrive URL of the allowed form",
                        at()
                    ));
                }
                Some(url.to_owned())
            } else {
                None
            };
            Ok(Held::User {
                id,
                email,
                included,
                site_web_url,
            })
        }
        Kind::Site => {
            let web_url = item
                .get("site")
                .and_then(|site| text(site, "webUrl"))
                .ok_or_else(|| format!("{} has no site.webUrl", at()))?;
            // The raw value is kept, for the subject and the release's
            // digest; a value that is not a usable URL leaves the scope
            // unestablished rather than resting on it.
            let Some(url) = SiteUrl::from_graph(web_url) else {
                return Err(format!(
                    "{} has a site.webUrl that is not a site URL of the allowed form",
                    at()
                ));
            };
            if !holdable_site(&url) {
                return Err(format!(
                    "{} has a site.webUrl that names neither a site's root nor a OneDrive",
                    at()
                ));
            }
            let web_url = web_url.to_owned();
            Ok(Held::Site { id, web_url })
        }
    }
}

/// Whether a site source's URL is one a hold can name: a site's root or a
/// OneDrive, the rule placement uses. A subsite's hold is placed on its
/// parent site (Docs), so a subsite URL read back names less than is held.
fn holdable_site(url: &SiteUrl) -> bool {
    url.is_site_root() || url.is_onedrive()
}

/// A source list as read: its entries when read to its last page, else
/// `None`.
pub type ReadList<'a> = Option<&'a [Value]>;

/// The effective scope of a hold: every source of both lists, or the
/// reason it cannot be established. Both lists must have been read to
/// their last pages.
pub fn scope(users: ReadList<'_>, sites: ReadList<'_>) -> Result<Value, String> {
    let mut out = Map::new();
    for (kind, list, key) in [(Kind::User, users, "users"), (Kind::Site, sites, "sites")] {
        let items = list.ok_or_else(|| {
            format!(
                "the hold's {} were not read to their last page",
                kind.list_name()
            )
        })?;
        let entries = items
            .iter()
            .enumerate()
            .map(|(index, item)| held(kind, index + 1, item).map(|held| held.to_json()))
            .collect::<Result<Vec<Value>, String>>()?;
        out.insert(key.into(), Value::Array(entries));
    }
    Ok(Value::Object(out))
}

/// The subject of a hold write (`docs/SPEC.md` section 3.5): the hold's
/// `id`, `displayName`, `description`, `contentQuery` and `isEnabled`, and
/// each source's kind, `id` and scope fields, sorted by kind and `id`.
/// Fields that change while a hold is applied (`status`, `errors`, each
/// `holdStatus`, the `lastModified` fields, `createdBy` and a source's
/// `displayName`) are left out. `Err` when the scope cannot be established.
pub fn subject(hold: &Value, users: ReadList<'_>, sites: ReadList<'_>) -> Result<Value, String> {
    let mut scope = scope(users, sites)?;
    for key in ["users", "sites"] {
        if let Some(Value::Array(entries)) = scope.get_mut(key) {
            entries.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        }
    }
    let field = |key: &str| hold.get(key).cloned().unwrap_or(Value::Null);
    Ok(json!({
        "id": field("id"),
        "displayName": field("displayName"),
        "description": field("description"),
        "contentQuery": field("contentQuery"),
        "isEnabled": field("isEnabled"),
        "users": scope["users"],
        "sites": scope["sites"],
    }))
}

/// The sources of `before`, a hold's `scope` (or `subject`), that a later read of the
/// hold's two source lists no longer shows as they were: each named by its
/// kind and position in `before`. A source changed in any scope field, or
/// gone, counts. Empty when the later lists cannot establish a scope, which
/// `placement_problems` reports on its own.
pub fn removed_since(before: &Value, users: ReadList<'_>, sites: ReadList<'_>) -> Vec<String> {
    let Ok(now) = scope(users, sites) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for (key, kind) in [("users", "user source"), ("sites", "site source")] {
        let later = now[key].as_array().cloned().unwrap_or_default();
        for (index, entry) in before[key].as_array().into_iter().flatten().enumerate() {
            if !later.contains(entry) {
                removed.push(format!(
                    "{kind} #{} of the read before approval is no longer held as it was",
                    index + 1
                ));
            }
        }
    }
    removed
}

/// A `holdStatus` that is exactly one of the documented values (Docs), or
/// `None` for any other value. Unlike the policy's `status`, it is
/// compared case-sensitively: Graph documents it as an enumeration in
/// this spelling, so another spelling is a value the tool does not know.
fn hold_status(value: Option<&Value>) -> Option<&'static str> {
    let found = value?.as_str()?;
    ["notApplied", "applied", "applying", "removing", "partial"]
        .into_iter()
        .find(|known| *known == found)
}

/// Why the hold's own report does not show it effective: empty only when
/// `status` is `Success` (ignoring case), `isEnabled` is `true`, `errors`
/// is an empty list, both source lists were read to their last pages, at
/// least one source exists, the scope can be established, and every
/// source reads `holdStatus: applied`. Anything missing or unknown fails.
/// Each reason is fixed text naming sources by kind and position.
pub fn not_effective(hold: &Value, users: ReadList<'_>, sites: ReadList<'_>) -> Vec<String> {
    let mut reasons = Vec::new();
    match hold.get("status") {
        Some(Value::String(status)) if status.eq_ignore_ascii_case("success") => {}
        Some(Value::String(status)) if status.eq_ignore_ascii_case("pending") => {
            reasons.push("status is Pending".to_owned())
        }
        Some(Value::String(status)) if status.eq_ignore_ascii_case("error") => {
            reasons.push("status is Error".to_owned())
        }
        Some(Value::String(_)) => reasons.push("status is not one Graph documents".to_owned()),
        None | Some(Value::Null) => reasons.push("status was not returned".to_owned()),
        Some(_) => reasons.push("status is not a string".to_owned()),
    }
    if hold.get("isEnabled") != Some(&Value::Bool(true)) {
        reasons.push("the hold is not enabled (isEnabled is not true)".to_owned());
    }
    match hold.get("errors") {
        Some(Value::Array(errors)) if errors.is_empty() => {}
        Some(Value::Array(errors)) => reasons.push(format!("errors lists {}", errors.len())),
        _ => reasons.push("errors was not returned as a list".to_owned()),
    }
    let mut sources = 0;
    for (kind, list) in [(Kind::User, users), (Kind::Site, sites)] {
        let Some(items) = list else {
            reasons.push(format!(
                "the hold's {} were not read to their last page",
                kind.list_name()
            ));
            continue;
        };
        sources += items.len();
        for (index, item) in items.iter().enumerate() {
            let at = format!("{} #{}", kind.noun(), index + 1);
            match hold_status(item.get("holdStatus")) {
                Some("applied") => {}
                Some(status) => reasons.push(format!("{at} reads holdStatus {status}")),
                None if item.get("holdStatus").is_none() => {
                    reasons.push(format!("{at} has no holdStatus"))
                }
                None => reasons.push(format!("{at} reads a holdStatus Graph does not document")),
            }
        }
    }
    if users.is_some() && sites.is_some() {
        if sources == 0 {
            reasons.push("the hold has no sources".to_owned());
        }
        if let Err(reason) = scope(users, sites) {
            reasons.push(format!(
                "the scope cannot be established (HoldScopeUnverified): {reason}"
            ));
        }
    }
    reasons
}

/// Why a hold that `hold create` placed, or `hold source add` extended,
/// reads as failed after its requests (`docs/SPEC.md` section 3.5,
/// "Result"), each a reason code and fixed text naming sources by kind and
/// position only. Unlike `not_effective`, a hold still being applied
/// passes: `status` `Success` or `Pending` (ignoring ASCII case),
/// `isEnabled` `true`, `errors` an empty array, the scope established, and
/// each source's `holdStatus` `applied`, `applying`, or `notApplied` while
/// `status` is `Pending` (Docs: a hold can take up to 24 hours; Observed,
/// PR 8.0a: a source read `notApplied` under a pending policy, then
/// `applied` under `Success` within ten minutes). Anything missing,
/// unknown or of another type fails. Whether every listed source is
/// present, and the query, are the command's own checks.
pub fn placement_problems(
    hold: &Value,
    users: ReadList<'_>,
    sites: ReadList<'_>,
) -> Vec<(&'static str, String)> {
    const FAILED: &str = "HoldNotApplied";
    let mut problems = Vec::new();
    let mut pending = false;
    let status_name = match hold.get("status") {
        Some(Value::String(status)) if status.eq_ignore_ascii_case("success") => "Success",
        Some(Value::String(status)) if status.eq_ignore_ascii_case("error") => "Error",
        Some(Value::String(_)) => "not one Graph documents",
        None | Some(Value::Null) => "not returned",
        Some(_) => "not a string",
    };
    match hold.get("status") {
        Some(Value::String(status)) if status.eq_ignore_ascii_case("success") => {}
        Some(Value::String(status)) if status.eq_ignore_ascii_case("pending") => pending = true,
        Some(Value::String(status)) if status.eq_ignore_ascii_case("error") => {
            problems.push((FAILED, "the hold's status is Error".to_owned()))
        }
        Some(Value::String(_)) => problems.push((
            FAILED,
            "the hold's status is not one Graph documents".to_owned(),
        )),
        None | Some(Value::Null) => {
            problems.push((FAILED, "the hold's status was not returned".to_owned()))
        }
        Some(_) => problems.push((FAILED, "the hold's status is not a string".to_owned())),
    }
    if hold.get("isEnabled") != Some(&Value::Bool(true)) {
        problems.push((
            FAILED,
            "the hold is not enabled (isEnabled is not true)".to_owned(),
        ));
    }
    match hold.get("errors") {
        Some(Value::Array(errors)) if errors.is_empty() => {}
        Some(Value::Array(errors)) => {
            problems.push((FAILED, format!("the hold lists {} errors", errors.len())))
        }
        _ => problems.push((
            FAILED,
            "the hold's errors were not returned as a list".to_owned(),
        )),
    }
    if let Err(reason) = scope(users, sites) {
        problems.push((
            "HoldScopeUnverified",
            format!("the hold's scope cannot be established: {reason}"),
        ));
    }
    for (kind, list) in [(Kind::User, users), (Kind::Site, sites)] {
        for (index, item) in list.unwrap_or_default().iter().enumerate() {
            let at = format!("{} #{}", kind.noun(), index + 1);
            match hold_status(item.get("holdStatus")) {
                Some("applied" | "applying") => {}
                Some("notApplied") if pending => {}
                Some("notApplied") => problems.push((
                    FAILED,
                    format!(
                        "{at} reads holdStatus notApplied under a hold whose status is \
                         {status_name}"
                    ),
                )),
                Some(status) => problems.push((FAILED, format!("{at} reads holdStatus {status}"))),
                None if item.get("holdStatus").is_none() => {
                    problems.push((FAILED, format!("{at} has no holdStatus")))
                }
                None => problems.push((
                    FAILED,
                    format!("{at} reads a holdStatus Graph does not document"),
                )),
            }
        }
    }
    problems
}

/// Whether `item`, read from `kind`'s list, names the listed source by the
/// field the check compares, whatever its type: a user source's `email`
/// for a mailbox or team, its `siteWebUrl` for a OneDrive, and a site
/// source's `site.webUrl` for a OneDrive or site.
fn names(intended: &Intended, kind: Kind, item: &Value) -> bool {
    let same_url = |url: &SiteUrl, found: Option<&str>| {
        found
            .and_then(SiteUrl::from_graph)
            .is_some_and(|found| url.same(&found))
    };
    match (intended, kind) {
        (Intended::Mailbox { mail, .. } | Intended::Team { mail, .. }, Kind::User) => {
            text(item, "email").is_some_and(|email| email.eq_ignore_ascii_case(mail))
        }
        (Intended::OneDrive { url, .. }, Kind::User) => same_url(url, text(item, "siteWebUrl")),
        (Intended::OneDrive { url, .. } | Intended::Site { url }, Kind::Site) => {
            same_url(url, item.get("site").and_then(|site| text(site, "webUrl")))
        }
        _ => false,
    }
}

/// Whether `item`, read from `kind`'s list, is typed as another kind and
/// names the listed source by the fields of either kind: such a source
/// neither shows the listed source present nor shows it absent, whichever
/// list it came from.
fn typed_as_other(intended: &Intended, kind: Kind, item: &Value) -> bool {
    item.is_object()
        && !type_agrees(item, kind)
        && (names(intended, Kind::User, item) || names(intended, Kind::Site, item))
}

/// Whether `item`, read from `kind`'s list and typed as that kind (or
/// untyped), gives the field the check compares for the listed source's
/// kind in a readable form: a user
/// source's `email` for a mailbox or team, a site source's `site.webUrl`
/// in `SiteUrl` form and naming a site's root or a OneDrive
/// (`holdable_site`) for a OneDrive or site. One that does not could be
/// the listed source, so the listed source is not shown absent. Whether a
/// read site source carries `site.webUrl` without `$expand=site` is Not
/// checked (PR 8.0b).
fn names_anything(intended: &Intended, kind: Kind, item: &Value) -> bool {
    // An entry that is not an object could be anything, the listed source
    // included; one typed as the other kind is judged by `typed_as_other`.
    if !item.is_object() {
        return false;
    }
    if !type_agrees(item, kind) {
        return true;
    }
    match (intended, kind) {
        (Intended::Mailbox { .. } | Intended::Team { .. }, Kind::User) => {
            text(item, "email").is_some_and(usable_address)
        }
        (Intended::OneDrive { .. } | Intended::Site { .. }, Kind::Site) => item
            .get("site")
            .and_then(|site| text(site, "webUrl"))
            .and_then(SiteUrl::from_graph)
            .is_some_and(|url| holdable_site(&url)),
        _ => true,
    }
}

/// Whether `item` is a user source that gives the listed OneDrive as its
/// `siteWebUrl` but whose `includedSources` cannot be read (missing,
/// blank or holding an undocumented value): it may cover the OneDrive, so
/// the OneDrive is neither shown present nor shown absent.
fn may_cover_onedrive(intended: &Intended, item: &Value) -> bool {
    matches!(intended, Intended::OneDrive { .. })
        && item.is_object()
        && type_agrees(item, Kind::User)
        && included_sources(item).is_none()
        && names(intended, Kind::User, item)
}

/// Whether `item`, from the user source list, could hold the listed
/// OneDrive without showing it: an entry that is not an object, or a user
/// source (typed so, or untyped) whose `includedSources` is missing,
/// unreadable or holds `site`, with no `siteWebUrl` that is a OneDrive URL
/// in `SiteUrl` form. Such an entry leaves the OneDrive `unread`, never
/// `absent`.
fn may_hold_onedrive(intended: &Intended, item: &Value) -> bool {
    if !matches!(intended, Intended::OneDrive { .. }) {
        return false;
    }
    if !item.is_object() {
        return true;
    }
    let usable_url = text(item, "siteWebUrl")
        .and_then(SiteUrl::from_graph)
        .is_some_and(|url| url.is_onedrive());
    type_agrees(item, Kind::User)
        && included_sources(item).is_none_or(|set| set.contains("site"))
        && !usable_url
}

/// What the source check reads from one source: its email and included
/// sources, or its site URL. A source of another type matches nothing.
fn matches(intended: &Intended, kind: Kind, item: &Value) -> bool {
    if !item.is_object() || !type_agrees(item, kind) || !names(intended, kind, item) {
        return false;
    }
    match kind {
        Kind::User => {
            intended.mail().is_some()
                && included_sources(item).is_some_and(|set| set == BTreeSet::from(["mailbox"]))
        }
        Kind::Site => true,
    }
}

/// Whether `item` is a user source for the listed mailbox's address
/// whatever its `includedSources`: one that covers another scope than the
/// list's conflicts with it rather than being absent, as a search's
/// conflicting user source is told from a missing one
/// (`commands/search.rs`).
fn same_address(intended: &Intended, kind: Kind, item: &Value) -> bool {
    kind == Kind::User
        && intended.mail().is_some()
        && item.is_object()
        && type_agrees(item, kind)
        && names(intended, kind, item)
}

/// How a list's user sources stand towards one OneDrive URL, for a
/// search's additional sources (`commands/search.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OneDriveHolder {
    /// No user source names or may hold it.
    None,
    /// A user source includes `site` with that `siteWebUrl`
    /// (`covers_onedrive`).
    Covers,
    /// A user source may hold it but cannot be read to tell
    /// (`may_cover_onedrive`, `may_hold_onedrive`).
    Unread,
}

/// How the user sources among `items` stand towards the OneDrive at
/// `url`, by the checks a hold's source check uses for a listed OneDrive.
/// Only entries typed as user sources are judged: an untyped entry in a
/// search's list is unreadable on its own (`sources::unreadable_for`).
pub fn onedrive_holder(url: &SiteUrl, items: &[Value]) -> OneDriveHolder {
    let intended = Intended::OneDrive {
        id: String::new(),
        url: url.clone(),
    };
    let users = items
        .iter()
        .filter(|item| item.get("@odata.type").is_some() && type_agrees(item, Kind::User));
    let mut found = OneDriveHolder::None;
    for item in users {
        if covers_onedrive(&intended, item) {
            return OneDriveHolder::Covers;
        }
        if may_cover_onedrive(&intended, item) || may_hold_onedrive(&intended, item) {
            found = OneDriveHolder::Unread;
        }
    }
    found
}

/// Whether `item` is a user source that already covers the listed
/// OneDrive in another shape: its `includedSources` holds `site` and its
/// `siteWebUrl` is the OneDrive's URL in `SiteUrl` form.
fn covers_onedrive(intended: &Intended, item: &Value) -> bool {
    matches!(intended, Intended::OneDrive { .. })
        && item.is_object()
        && type_agrees(item, Kind::User)
        && included_sources(item).is_some_and(|set| set.contains("site"))
        && names(intended, Kind::User, item)
}

/// The value a listed source names, for `namedSource`.
fn named(intended: &Intended) -> &str {
    match intended {
        Intended::Mailbox { mail, .. } | Intended::Team { mail, .. } => mail,
        Intended::OneDrive { url, .. } | Intended::Site { url } => url.as_str(),
    }
}

/// One listed source's entry: its state and the matched source's `id` and
/// `holdStatus`, or `null` for both.
fn listed_entry(label: String, intended: &Intended, state: &str, item: Option<&Value>) -> Value {
    let field = |key: &str| {
        item.map_or(Value::Null, |item| {
            item.get(key).cloned().unwrap_or_default()
        })
    };
    json!({
        "source": label,
        "namedSource": named(intended),
        "state": state,
        "id": field("id"),
        "holdStatus": field("holdStatus"),
    })
}

/// The source check of `list` against the sources read: one entry per
/// listed source, `present`, `conflicting`, `absent` or `unread`, each
/// with the matching source's `id` and `holdStatus`, then each source read
/// that the list does not hold.
///
/// A listed mailbox is `present` when a user source has its `email`
/// (ignoring ASCII case) with `includedSources` exactly `mailbox`, and
/// `conflicting` when one has its `email` with any other
/// `includedSources`. A listed OneDrive or site is `present` when a site
/// source has its URL as `site.webUrl` in `SiteUrl` form (Assumption until
/// PR 8.0a and 8.0b); a listed OneDrive is `conflicting` when no site
/// source has it but a user source that includes `site` gives it as
/// `siteWebUrl`, even one already matched to the listed mailbox. Each
/// other source read is matched at most once. `absent` needs both lists
/// read to their last pages: a source the check cannot place while either
/// list is unread is `unread`, since the unread list could hold it in
/// either shape. It is `unread` too when a source in either list names it
/// by address or URL but carries an `@odata.type` other than its list's,
/// and, for a listed OneDrive, when a user source gives its URL as
/// `siteWebUrl` with an `includedSources` that cannot be read, or when a
/// user source could hold it without a readable OneDrive URL
/// (`may_hold_onedrive`). It is
/// `unread` too when a source in the listed source's own list does not give
/// its address or URL in a readable form (`names_anything`).
///
/// `query` says whether the hold's `contentQuery` is what the list
/// records (`HoldList::query_state`): `matches`, `changed`, `unreadable`,
/// or `null` when the list records no query and the hold has none.
pub fn source_check(
    list: &HoldList,
    content_query: Option<&Value>,
    users: ReadList<'_>,
    sites: ReadList<'_>,
) -> Value {
    let lists = [(Kind::User, users), (Kind::Site, sites)];
    let both_read = users.is_some() && sites.is_some();
    let mut used: Vec<Vec<bool>> = lists
        .iter()
        .map(|(_, items)| vec![false; items.map_or(0, <[Value]>::len)])
        .collect();
    let mut listed = Vec::new();
    for (index, intended) in list.sources().iter().enumerate() {
        let label = list.label(index);
        let slot = usize::from(intended.url().is_some());
        let (kind, items) = lists[slot];
        let Some(items) = items else {
            listed.push(listed_entry(label, intended, "unread", None));
            continue;
        };
        let find = |rule: fn(&Intended, Kind, &Value) -> bool, used: &[bool]| {
            items
                .iter()
                .enumerate()
                .position(|(at, item)| !used[at] && rule(intended, kind, item))
        };
        if let Some(at) = find(matches, &used[slot]) {
            used[slot][at] = true;
            listed.push(listed_entry(label, intended, "present", Some(&items[at])));
            continue;
        }
        if let Some(at) = find(same_address, &used[slot]) {
            used[slot][at] = true;
            listed.push(listed_entry(
                label,
                intended,
                "conflicting",
                Some(&items[at]),
            ));
            continue;
        }
        let covering = users.and_then(|user_items| {
            user_items
                .iter()
                .position(|item| covers_onedrive(intended, item))
                .map(|at| (at, &user_items[at]))
        });
        if let Some((at, item)) = covering {
            used[0][at] = true;
            listed.push(listed_entry(label, intended, "conflicting", Some(item)));
            continue;
        }
        // A source that names the listed one but carries another type
        // leaves the question open, as an unread list does.
        let typed_away =
            lists.iter().any(|(list_kind, list_items)| {
                list_items
                    .unwrap_or_default()
                    .iter()
                    .any(|item| typed_as_other(intended, *list_kind, item))
            }) || users.unwrap_or_default().iter().any(|item| {
                may_cover_onedrive(intended, item) || may_hold_onedrive(intended, item)
            }) || items
                .iter()
                .any(|item| !names_anything(intended, kind, item));
        let state = if both_read && !typed_away {
            "absent"
        } else {
            "unread"
        };
        listed.push(listed_entry(label, intended, state, None));
    }
    let mut unlisted = Vec::new();
    for (slot, (kind, items)) in lists.iter().enumerate() {
        for (at, item) in items.unwrap_or_default().iter().enumerate() {
            if !used[slot][at] {
                unlisted.push(json!({
                    "source": format!("{} #{}", kind.noun(), at + 1),
                    "id": item.get("id").cloned().unwrap_or_default(),
                    "holdStatus": item.get("holdStatus").cloned().unwrap_or_default(),
                }));
            }
        }
    }
    json!({
        "query": list.query_state(content_query),
        "listed": listed,
        "unlisted": unlisted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALEX: &str = "00000000-0000-4000-8000-000000000001";
    const SITE: &str = "https://contoso.sharepoint.example/sites/Orders";

    fn site(text: &str) -> SiteUrl {
        SiteUrl::parse(text).unwrap()
    }

    fn mailbox() -> Intended {
        Intended::Mailbox {
            id: ALEX.into(),
            mail: "alex@contoso.example".into(),
        }
    }

    fn site_entry() -> Intended {
        Intended::Site { url: site(SITE) }
    }

    fn rendered(list: &HoldList) -> String {
        format!("{LIST_START} {}{LIST_END}", list.entries())
    }

    #[test]
    fn a_hold_list_may_hold_sites_alone_and_round_trips() {
        let only_site = HoldList::new(vec![site_entry()]).unwrap();
        let description = format!("Hold. {} purview-cli", rendered(&only_site));
        assert_eq!(find(Some(&description)), HoldFound::One(only_site));
        let both = HoldList::new(vec![site_entry(), mailbox()]).unwrap();
        assert_eq!(both.label(1), "site #1");
        assert_eq!(find(Some(&rendered(&both))), HoldFound::One(both));
        assert!(HoldList::new(Vec::new()).is_none());
        assert!(HoldList::new(vec![site_entry(), site_entry()]).is_none());
    }

    #[test]
    fn a_search_list_is_not_a_hold_list_and_the_reverse() {
        let search = crate::sources::IntendedList::new(vec![mailbox()]).unwrap();
        assert_eq!(find(Some(&search.render())), HoldFound::None);
        let hold = HoldList::new(vec![site_entry()]).unwrap();
        assert_eq!(
            crate::sources::find(Some(&rendered(&hold))),
            crate::sources::Found::None
        );
    }

    #[test]
    fn markers_without_one_good_hold_list_are_malformed() {
        let good = rendered(&HoldList::new(vec![mailbox(), site_entry()]).unwrap());
        assert_eq!(find(Some("Hold")), HoldFound::None);
        assert_eq!(find(None), HoldFound::None);
        for bad in [
            format!("{good} {good}"),
            "[[purview-hold-sources v2: site x]]".to_owned(),
            format!("{LIST_START} site {SITE}"),
            format!("{LIST_START}{LIST_END}"),
            format!("{LIST_START} mailbox {ALEX} not-an-address{LIST_END}"),
            format!("{LIST_START} site {SITE}; mailbox {ALEX} alex@contoso.example{LIST_END}"),
            format!("{good} [[purview-hold-sources"),
        ] {
            assert_eq!(find(Some(&bad)), HoldFound::Malformed, "{bad}");
        }
    }

    fn user(email: &str, included: &str) -> Value {
        json!({"id": "u1", "email": email, "includedSources": included, "holdStatus": "applied"})
    }

    fn site_source(url: &str) -> Value {
        json!({"id": "s1", "site": {"webUrl": url}, "holdStatus": "applied"})
    }

    #[test]
    fn the_scope_reads_both_shapes_with_or_without_a_matching_type() {
        let mut typed_user = user("alex@contoso.example", "mailbox, site");
        typed_user["siteWebUrl"] = json!("https://contoso-my.sharepoint.example/personal/alex");
        typed_user["@odata.type"] = json!("#microsoft.graph.security.userSource");
        let mut typed_site = site_source(SITE);
        typed_site["@odata.type"] = json!("microsoft.graph.security.siteSource");
        let users = [typed_user, user("sam@contoso.example", "mailbox")];
        let sites = [typed_site, site_source(SITE)];
        let found = scope(Some(&users), Some(&sites)).unwrap();
        assert_eq!(
            found["users"][0]["includedSources"],
            json!(["mailbox", "site"])
        );
        assert_eq!(found["users"][1].get("siteWebUrl"), None);
        assert_eq!(found["sites"][1]["webUrl"], SITE);
    }

    #[test]
    fn a_scope_that_cannot_be_read_names_the_source_only() {
        let good = [user("alex@contoso.example", "mailbox")];
        let mut conflicting = site_source(SITE);
        conflicting["@odata.type"] = json!("#microsoft.graph.security.userSource");
        let mut no_id = user("alex@contoso.example", "mailbox");
        no_id["id"] = json!("");
        let mut site_without_url = user("alex@contoso.example", "site");
        site_without_url
            .as_object_mut()
            .unwrap()
            .remove("siteWebUrl");
        for (users, sites, reason) in [
            (
                vec![user("alex@contoso.example", "mailbox,archive")],
                vec![],
                "user source #1",
            ),
            (vec![no_id], vec![], "user source #1 has no id"),
            (vec![site_without_url], vec![], "no siteWebUrl"),
            (
                good.to_vec(),
                vec![conflicting],
                "site source #1 has an @odata.type",
            ),
            (good.to_vec(), vec![json!("x")], "not a JSON object"),
            (good.to_vec(), vec![json!({"id": "s"})], "no site.webUrl"),
        ] {
            let error = scope(Some(&users), Some(&sites)).unwrap_err();
            assert!(error.contains(reason), "{error}");
            assert!(!error.contains("contoso"), "{error}");
        }
        let error = scope(Some(&good), None).unwrap_err();
        assert!(error.contains("siteSources"), "{error}");
    }

    #[test]
    fn effective_needs_success_enabled_no_errors_and_every_source_applied() {
        let hold = json!({"status": "success", "isEnabled": true, "errors": []});
        let users = [user("alex@contoso.example", "mailbox")];
        assert!(not_effective(&hold, Some(&users), Some(&[])).is_empty());
        assert_eq!(
            not_effective(&hold, Some(&[]), Some(&[])),
            ["the hold has no sources"]
        );
        let mut applying = users.clone();
        applying[0]["holdStatus"] = json!("applying");
        assert_eq!(
            not_effective(&hold, Some(&applying), Some(&[])),
            ["user source #1 reads holdStatus applying"]
        );
        // holdStatus is matched exactly; only the policy's status ignores
        // case.
        for odd in ["APPLIED", "Applied", "held"] {
            let mut other = users.clone();
            other[0]["holdStatus"] = json!(odd);
            assert_eq!(
                not_effective(&hold, Some(&other), Some(&[])),
                ["user source #1 reads a holdStatus Graph does not document"],
                "{odd}"
            );
        }
        let odd = json!({"status": "Pending", "isEnabled": false, "errors": ["x"]});
        let reasons = not_effective(&odd, Some(&users), None);
        assert_eq!(reasons.len(), 4, "{reasons:?}");
        assert!(reasons.iter().all(|reason| !reason.contains('x')));
        let unknown = json!({"status": "<b>", "isEnabled": true});
        let reasons = not_effective(&unknown, Some(&users), Some(&[]));
        assert!(
            reasons.iter().all(|reason| !reason.contains("<b>")),
            "{reasons:?}"
        );
    }

    #[test]
    fn the_source_check_matches_by_address_and_url_once_each() {
        let list = HoldList::new(vec![mailbox(), site_entry()]).unwrap();
        let users = [
            user("Alex@Contoso.example", "mailbox,site"),
            user("ALEX@contoso.example", "mailbox"),
        ];
        let wider = [users[0].clone()];
        let check = source_check(&list, None, Some(&wider), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "conflicting");
        assert_eq!(check["listed"][0]["id"], "u1");
        assert_eq!(check["unlisted"], json!([]));
        let sites = [site_source(
            "https://contoso.sharepoint.example/sites/orders/",
        )];
        let check = source_check(&list, None, Some(&users), Some(&sites));
        assert_eq!(check["listed"][0]["state"], "present");
        assert_eq!(check["listed"][1]["state"], "present");
        assert_eq!(check["listed"][1]["namedSource"], SITE);
        assert_eq!(
            check["unlisted"],
            json!([{"source": "user source #1", "id": "u1",
            "holdStatus": "applied"}])
        );
        // Absent needs both lists read: either one unread leaves every
        // unmatched entry unread.
        let check = source_check(&list, None, Some(&[]), None);
        assert_eq!(check["listed"][0]["state"], "unread");
        assert_eq!(check["listed"][1]["state"], "unread");
        let check = source_check(&list, None, None, Some(&[]));
        assert_eq!(check["listed"][0]["state"], "unread");
        assert_eq!(check["listed"][1]["state"], "unread");
        let check = source_check(&list, None, Some(&users[1..]), None);
        assert_eq!(check["listed"][0]["state"], "present");
        assert_eq!(check["listed"][1]["state"], "unread");
        let check = source_check(&list, None, Some(&[]), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "absent");
        assert_eq!(check["listed"][1]["state"], "absent");
        let mut other_type = users[1].clone();
        other_type["@odata.type"] = json!("#microsoft.graph.security.siteSource");
        // A source with the listed address but another kind's type shows
        // neither presence nor absence.
        let check = source_check(&list, None, Some(&[other_type]), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "unread");
        assert_eq!(check["listed"][1]["state"], "absent");
        assert_eq!(check["unlisted"].as_array().unwrap().len(), 1);
        let mut typed_site = sites[0].clone();
        typed_site["@odata.type"] = json!("#microsoft.graph.security.userSource");
        let check = source_check(&list, None, Some(&[]), Some(&[typed_site]));
        assert_eq!(check["listed"][0]["state"], "absent");
        assert_eq!(check["listed"][1]["state"], "unread");
        // A user source typed as a site source, whose siteWebUrl is a
        // listed OneDrive, leaves that OneDrive unread.
        let drive = "https://contoso-my.sharepoint.example/personal/alex";
        let only = HoldList::new(vec![Intended::OneDrive {
            id: ALEX.into(),
            url: site(drive),
        }])
        .unwrap();
        let mut typed_user = user("alex@contoso.example", "mailbox,site");
        typed_user["siteWebUrl"] = json!(drive);
        typed_user["@odata.type"] = json!("#microsoft.graph.security.siteSource");
        let check = source_check(&only, None, Some(&[typed_user]), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "unread");
        // A mistyped source in the other collection counts the same: a
        // user-typed object in siteSources with the listed address, and a
        // site-typed object in userSources with the listed site's URL.
        let mut user_in_sites = user("alex@contoso.example", "mailbox");
        user_in_sites["@odata.type"] = json!("#microsoft.graph.security.userSource");
        let check = source_check(&list, None, Some(&[]), Some(&[user_in_sites]));
        assert_eq!(check["listed"][0]["state"], "unread");
        assert_eq!(check["listed"][1]["state"], "absent");
        let mut site_in_users = site_source(SITE);
        site_in_users["@odata.type"] = json!("#microsoft.graph.security.siteSource");
        let check = source_check(&list, None, Some(&[site_in_users]), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "absent");
        assert_eq!(check["listed"][1]["state"], "unread");
    }

    #[test]
    fn blank_source_fields_leave_the_scope_unverified_and_match_nothing() {
        let hold = json!({"status": "success", "isEnabled": true, "errors": []});
        let mut blank_id = user("alex@contoso.example", "mailbox");
        blank_id["id"] = json!("  ");
        let blank_email = user(" \t", "mailbox");
        let mut blank_url = user("alex@contoso.example", "mailbox,site");
        blank_url["siteWebUrl"] = json!(" ");
        for (users, sites, reason) in [
            (vec![blank_id], vec![], "user source #1 has no id"),
            (vec![blank_email], vec![], "user source #1 has no email"),
            (vec![blank_url], vec![], "no siteWebUrl"),
            (
                vec![],
                vec![site_source(" ")],
                "site source #1 has no site.webUrl",
            ),
        ] {
            let error = scope(Some(&users), Some(&sites)).unwrap_err();
            assert!(error.contains(reason), "{error}");
            let reasons = not_effective(&hold, Some(&users), Some(&sites));
            assert!(
                reasons
                    .iter()
                    .any(|found| found.contains("HoldScopeUnverified")),
                "{reasons:?}"
            );
        }
    }

    #[test]
    fn a_hold_list_refuses_one_address_under_two_entries() {
        let other = Intended::Mailbox {
            id: "00000000-0000-4000-8000-000000000002".into(),
            mail: "ALEX@contoso.example".into(),
        };
        assert!(HoldList::new(vec![mailbox(), other]).is_none());
        let team = Intended::Team {
            id: "00000000-0000-4000-8000-000000000003".into(),
            mail: "alex@contoso.example".into(),
        };
        assert!(HoldList::new(vec![mailbox(), team]).is_none());
        let description = format!(
            "{LIST_START} mailbox {ALEX} alex@contoso.example; mailbox \
             00000000-0000-4000-8000-000000000002 Alex@contoso.example{LIST_END}"
        );
        assert_eq!(find(Some(&description)), HoldFound::Malformed);
    }

    #[test]
    fn a_hold_list_refuses_a_site_that_is_not_a_site_root() {
        let host = "https://contoso.sharepoint.example";
        for (path, root) in [
            ("/sites/orders", true),
            ("/", true),
            ("/sites/orders/sub", false),
        ] {
            let url = site(&format!("{host}{path}"));
            let list = HoldList::new(vec![mailbox(), Intended::Site { url: url.clone() }]);
            assert_eq!(list.is_some(), root, "{path}");
            let description = format!(
                "{LIST_START} mailbox {ALEX} alex@contoso.example; site {}{LIST_END}",
                url.as_str()
            );
            assert_eq!(
                matches!(find(Some(&description)), HoldFound::One(_)),
                root,
                "{path}"
            );
        }
    }

    #[test]
    fn a_listed_onedrive_that_a_user_source_covers_is_conflicting() {
        const DRIVE: &str = "https://contoso-my.sharepoint.example/personal/alex";
        let onedrive = Intended::OneDrive {
            id: ALEX.into(),
            url: site(DRIVE),
        };
        let list = HoldList::new(vec![mailbox(), onedrive.clone()]).unwrap();
        let mut wider = user("alex@contoso.example", "mailbox,site");
        wider["siteWebUrl"] = json!(format!("{DRIVE}/"));
        wider["holdStatus"] = json!("applying");
        // The one user source is matched to the mailbox and also covers
        // the OneDrive.
        let check = source_check(&list, None, Some(&[wider.clone()]), Some(&[]));
        for entry in 0..2 {
            assert_eq!(check["listed"][entry]["state"], "conflicting");
            assert_eq!(check["listed"][entry]["id"], "u1");
            assert_eq!(check["listed"][entry]["holdStatus"], "applying");
        }
        assert_eq!(check["unlisted"], json!([]));
        // A OneDrive listed alone is conflicting with that source too.
        let only = HoldList::new(vec![onedrive]).unwrap();
        let check = source_check(&only, None, Some(&[wider.clone()]), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "conflicting");
        assert_eq!(check["unlisted"], json!([]));
        // A site source for the OneDrive is present, and the user source
        // is then not listed.
        let check = source_check(
            &only,
            None,
            Some(&[wider.clone()]),
            Some(&[site_source(DRIVE)]),
        );
        assert_eq!(check["listed"][0]["state"], "present");
        assert_eq!(check["unlisted"][0]["source"], "user source #1");
        // A user source that does not include site does not cover it.
        let mut mailbox_only = wider;
        mailbox_only["includedSources"] = json!("mailbox");
        let check = source_check(&only, None, Some(&[mailbox_only.clone()]), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "absent");
        // One whose includedSources cannot be read may cover it: missing,
        // blank or holding an undocumented value leaves it unread.
        for included in [None, Some(" "), Some("mailbox,archive"), Some("site,other")] {
            let mut unknown = mailbox_only.clone();
            match included {
                None => {
                    unknown.as_object_mut().unwrap().remove("includedSources");
                }
                Some(value) => unknown["includedSources"] = json!(value),
            }
            let check = source_check(&only, None, Some(&[unknown]), Some(&[]));
            assert_eq!(check["listed"][0]["state"], "unread", "{included:?}");
        }
    }

    #[test]
    fn a_hold_list_records_its_query_by_digest_and_round_trips() {
        let list = HoldList::new(vec![mailbox()])
            .unwrap()
            .with_query("sent>=2025-01-01");
        let rendered = list.render();
        assert!(
            rendered.starts_with(&format!("{LIST_START} query sha256:")),
            "{rendered}"
        );
        assert_eq!(
            find(Some(&format!("Hold. {rendered} m"))),
            HoldFound::One(list.clone())
        );
        assert_eq!(
            list.query_digest().unwrap(),
            query_sha256("sent>=2025-01-01")
        );
        // Known value, from `printf 'a' | shasum -a 256`.
        assert_eq!(
            query_sha256("a"),
            "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb"
        );
        let digest = query_sha256("x");
        let entry = mailbox().encode();
        for bad in [
            // Upper case, short, a second query entry, a query entry last,
            // and a query alone.
            format!(
                "{LIST_START} query sha256:{}; {entry}{LIST_END}",
                digest.to_uppercase()
            ),
            format!(
                "{LIST_START} query sha256:{}; {entry}{LIST_END}",
                &digest[1..]
            ),
            format!("{LIST_START} query sha256:{digest}; query sha256:{digest}; {entry}{LIST_END}"),
            format!("{LIST_START} {entry}; query sha256:{digest}{LIST_END}"),
            format!("{LIST_START} query sha256:{digest}{LIST_END}"),
            format!("{LIST_START} query md5:{digest}; {entry}{LIST_END}"),
        ] {
            assert_eq!(find(Some(&bad)), HoldFound::Malformed, "{bad}");
        }
    }

    #[test]
    fn the_query_state_compares_the_hold_with_its_list() {
        let none = HoldList::new(vec![mailbox()]).unwrap();
        let some = none.clone().with_query("sent>=2025-01-01");
        for absent in [
            None,
            Some(&Value::Null),
            Some(&json!("")),
            Some(&json!("  ")),
        ] {
            assert_eq!(none.query_state(absent), None);
            assert_eq!(some.query_state(absent), Some("changed"));
        }
        assert_eq!(none.query_state(Some(&json!("x"))), Some("changed"));
        assert_eq!(
            some.query_state(Some(&json!("sent>=2025-01-01"))),
            Some("matches")
        );
        assert_eq!(
            some.query_state(Some(&json!("sent>=2025-01-01 "))),
            Some("changed")
        );
        assert_eq!(none.query_state(Some(&json!(3))), Some("unreadable"));
        assert_eq!(some.query_state(Some(&json!(["x"]))), Some("unreadable"));
        let check = source_check(&some, Some(&json!("y")), Some(&[]), Some(&[]));
        assert_eq!(check["query"], "changed");
        let check = source_check(&none, None, Some(&[]), Some(&[]));
        assert_eq!(check["query"], Value::Null);
    }

    #[test]
    fn a_placed_hold_passes_while_pending_and_fails_closed_otherwise() {
        let codes = |hold: &Value, users: &[Value]| -> Vec<String> {
            placement_problems(hold, Some(users), Some(&[]))
                .into_iter()
                .map(|(code, message)| format!("{code}: {message}"))
                .collect()
        };
        let with = |status: &str| {
            let mut source = user("alex@contoso.example", "mailbox");
            source["holdStatus"] = json!(status);
            vec![source]
        };
        let pending = json!({"status": "pending", "isEnabled": true, "errors": []});
        let success = json!({"status": "Success", "isEnabled": true, "errors": []});
        for status in ["applied", "applying", "notApplied"] {
            assert!(codes(&pending, &with(status)).is_empty(), "{status}");
        }
        assert!(codes(&success, &with("applied")).is_empty());
        assert!(codes(&success, &with("applying")).is_empty());
        assert_eq!(
            codes(&success, &with("notApplied")),
            [
                "HoldNotApplied: user source #1 reads holdStatus notApplied under a hold whose \
              status is Success"
            ]
        );
        for status in ["partial", "removing", "APPLIED", "held"] {
            assert_eq!(codes(&pending, &with(status)).len(), 1, "{status}");
        }
        let mut missing = with("applied");
        missing[0].as_object_mut().unwrap().remove("holdStatus");
        assert_eq!(
            codes(&pending, &missing),
            ["HoldNotApplied: user source #1 has no holdStatus"]
        );
        let mut number = with("applied");
        number[0]["holdStatus"] = json!(1);
        assert_eq!(codes(&pending, &number).len(), 1);
        for (hold, expected) in [
            (
                json!({"status": "Error", "isEnabled": true, "errors": []}),
                "status is Error",
            ),
            (
                json!({"isEnabled": true, "errors": []}),
                "status was not returned",
            ),
            (
                json!({"status": 1, "isEnabled": true, "errors": []}),
                "status is not a string",
            ),
            (
                json!({"status": "Paused", "isEnabled": true, "errors": []}),
                "not one Graph documents",
            ),
            (
                json!({"status": "Pending", "isEnabled": false, "errors": []}),
                "not enabled",
            ),
            (json!({"status": "Pending", "errors": []}), "not enabled"),
            (
                json!({"status": "Pending", "isEnabled": true, "errors": ["x"]}),
                "lists 1 errors",
            ),
            (
                json!({"status": "Pending", "isEnabled": true}),
                "not returned as a list",
            ),
            (
                json!({"status": "Pending", "isEnabled": true, "errors": "x"}),
                "not returned as a list",
            ),
        ] {
            let found = codes(&hold, &with("applied"));
            assert_eq!(found.len(), 1, "{hold}: {found:?}");
            assert!(found[0].contains(expected), "{hold}: {found:?}");
        }
        let unverified = placement_problems(&pending, Some(&with("applied")), None);
        assert_eq!(unverified.len(), 1);
        assert_eq!(unverified[0].0, "HoldScopeUnverified");
    }

    #[test]
    fn the_subject_leaves_out_what_changes_while_a_hold_applies() {
        let hold = json!({"id": "h", "displayName": "n", "description": "d", "isEnabled": true,
                          "status": "pending", "errors": []});
        let mut first = user("alex@contoso.example", "mailbox");
        first["id"] = json!("u2");
        let mut second = user("sam@contoso.example", "mailbox");
        second["id"] = json!("u1");
        let one = subject(&hold, Some(&[first.clone(), second.clone()]), Some(&[])).unwrap();
        assert_eq!(one["users"][0]["id"], "u1");
        assert_eq!(one["contentQuery"], Value::Null);
        let mut later = hold.clone();
        later["status"] = json!("success");
        let mut applied = first.clone();
        applied["holdStatus"] = json!("notApplied");
        let two = subject(&later, Some(&[second.clone(), applied]), Some(&[])).unwrap();
        assert_eq!(one, two);
        let mut disabled = hold.clone();
        disabled["isEnabled"] = json!(false);
        assert_ne!(
            subject(&disabled, Some(&[first.clone()]), Some(&[])).unwrap(),
            subject(&hold, Some(&[first.clone()]), Some(&[])).unwrap()
        );
        assert!(subject(&hold, Some(&[first]), None).is_err());
    }

    #[test]
    fn a_source_gone_or_changed_since_the_plan_is_named_by_position() {
        let hold = json!({"id": "h"});
        let mut alex = user("alex@contoso.example", "mailbox");
        alex["id"] = json!("u1");
        let mut sam = user("sam@contoso.example", "mailbox");
        sam["id"] = json!("u2");
        let before = subject(&hold, Some(&[alex.clone(), sam.clone()]), Some(&[])).unwrap();
        assert!(removed_since(&before, Some(&[sam.clone(), alex.clone()]), Some(&[])).is_empty());
        let gone = removed_since(&before, Some(&[sam.clone()]), Some(&[]));
        assert_eq!(gone.len(), 1);
        assert!(gone[0].starts_with("user source #1"), "{gone:?}");
        let mut widened = sam.clone();
        widened["includedSources"] = json!("mailbox");
        widened["email"] = json!("kim@contoso.example");
        assert_eq!(
            removed_since(&before, Some(&[alex, widened]), Some(&[])).len(),
            1
        );
        assert!(removed_since(&before, None, Some(&[])).is_empty());
    }

    #[test]
    fn a_not_applied_source_names_the_status_the_hold_reads() {
        let source = json!({"email": "alex@contoso.example", "includedSources": "mailbox",
                            "holdStatus": "notApplied"});
        for (status, named) in [
            (json!("Error"), "Error"),
            (json!("paused"), "not one Graph"),
            (Value::Null, "not returned"),
            (json!("success"), "Success"),
        ] {
            let hold = json!({"status": status, "isEnabled": true, "errors": []});
            let problems =
                placement_problems(&hold, Some(std::slice::from_ref(&source)), Some(&[]));
            let text: Vec<&String> = problems
                .iter()
                .filter(|(_, message)| message.contains("notApplied"))
                .map(|(_, message)| message)
                .collect();
            assert_eq!(text.len(), 1, "{status}");
            assert!(text[0].contains(named), "{status}: {}", text[0]);
            if named != "Success" {
                assert!(!text[0].contains("Success"), "{status}");
            }
        }
    }

    /// A site source read without a usable `site.webUrl` could be the
    /// listed site, so the site is `unread`, never `absent`, and the scope
    /// cannot be established; a user source with no `email` does the same
    /// for a listed mailbox.
    #[test]
    fn a_source_without_its_address_or_url_leaves_the_listed_one_unread() {
        let list = HoldList::new(vec![mailbox(), site_entry()]).unwrap();
        let alex = json!({"id": "u1", "email": "alex@contoso.example",
                          "includedSources": "mailbox", "holdStatus": "applied"});
        for unnamed in [
            json!({"id": "s1", "holdStatus": "applied"}),
            json!({"id": "s1", "site": {}, "holdStatus": "applied"}),
            json!({"id": "s1", "site": {"webUrl": "not a url"}, "holdStatus": "applied"}),
        ] {
            let sites = [unnamed];
            let check = source_check(&list, None, Some(std::slice::from_ref(&alex)), Some(&sites));
            assert_eq!(check["listed"][0]["state"], "present");
            assert_eq!(check["listed"][1]["state"], "unread", "{}", sites[0]);
        }
        let check = source_check(&list, None, Some(std::slice::from_ref(&alex)), Some(&[]));
        assert_eq!(check["listed"][1]["state"], "absent");
        assert!(scope(
            Some(std::slice::from_ref(&alex)),
            Some(&[json!({"id": "s1"})])
        )
        .is_err());
        let nameless = [json!({"id": "u1", "includedSources": "mailbox"})];
        let check = source_check(&list, None, Some(&nameless), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "unread");
        // An entry that is not an object could be the listed source.
        for odd in [json!("s1"), json!(null), json!(7), json!([SITE])] {
            let sites = [odd];
            let check = source_check(&list, None, Some(std::slice::from_ref(&alex)), Some(&sites));
            assert_eq!(check["listed"][1]["state"], "unread", "{}", sites[0]);
            let users = [sites[0].clone()];
            let check = source_check(&list, None, Some(&users), Some(&[]));
            assert_eq!(check["listed"][0]["state"], "unread", "{}", users[0]);
        }
    }

    #[test]
    fn a_hold_list_with_a_url_outside_the_allowlist_is_malformed() {
        // A URL of a form an earlier release wrote (escapes, a host with no
        // `/`) or not in the form the tool writes makes the list malformed.
        let digest = "0".repeat(64);
        for url in [
            "https://contoso.sharepoint.example/sites/a%C3%A9",
            "https://contoso.sharepoint.example/sites/%6Frders",
            "https://contoso.sharepoint.example",
            "https://contoso.sharepoint.example/sites/a/",
        ] {
            let description = format!(
                "Hold. [[purview-hold-sources v1: query sha256:{digest}; mailbox {ALEX} \
                 alex@contoso.example; site {url}]]"
            );
            assert_eq!(find(Some(&description)), HoldFound::Malformed, "{url}");
        }
        let description = format!(
            "Hold. [[purview-hold-sources v1: query sha256:{digest}; mailbox {ALEX} \
             alex@contoso.example; site https://contoso.sharepoint.example/]]"
        );
        assert!(matches!(find(Some(&description)), HoldFound::One(_)));
    }

    #[test]
    fn a_mailbox_address_must_pass_the_allowlist() {
        for good in [
            "alex@contoso.example",
            "a.b+c_d-e@sub.contoso.example",
            "o'neil@contoso.example",
        ] {
            assert!(usable_address(good), "{good}");
        }
        for bad in [
            "",
            "alex",
            "@contoso.example",
            "alex@",
            "alex@contoso",
            "alex@.contoso.example",
            "alex@contoso.example.",
            "a@b@contoso.example",
            "a/b@contoso.example",
            "a%b@contoso.example",
            "a:b@contoso.example",
            "alex@contoso..example",
            ".@contoso.example",
            "a b@contoso.example",
            "alex@contoso_x.example",
            "al\u{e9}x@contoso.example",
            "alex@contoso.example\t",
            " alex@contoso.example",
        ] {
            assert!(!usable_address(bad), "{bad:?}");
        }
        // A user source whose address fails the allowlist leaves a listed
        // mailbox unread, never absent.
        let list = HoldList::new(vec![mailbox()]).unwrap();
        for email in ["a/b@contoso.example", "alex@contoso"] {
            let users = [json!({"id": "u2", "email": email, "includedSources": "mailbox"})];
            let check = source_check(&list, None, Some(&users), Some(&[]));
            assert_eq!(check["listed"][0]["state"], "unread", "{email}");
        }
        let users = [json!({"id": "u2", "email": "sam@contoso.example",
                            "includedSources": "mailbox"})];
        let check = source_check(&list, None, Some(&users), Some(&[]));
        assert_eq!(check["listed"][0]["state"], "absent");
    }

    #[test]
    fn every_address_the_tool_places_establishes_a_hold_scope() {
        // The addresses `--person`, a list entry or the directory may give,
        // and some it may not: each one `mail_address` accepts is accepted
        // by the scope that `hold get`, `hold source add` and `hold release`
        // read back, so nothing is placed that read-back refuses.
        for address in [
            "alex@contoso.example",
            "a.b+c_d-e@sub.contoso.example",
            "o'neil@contoso.example",
            "x#y$z&w=v?u^t`s{r|q}p~o*n!m@contoso-1.example",
            "alex@contoso..example",
            ".alex@contoso.example",
            "a/b@contoso.example",
            "a%b@contoso.example",
            "alex@contoso",
            "-alex@contoso.example",
        ] {
            let placed = crate::sources::mail_address(address).is_some();
            let user = json!({"id": "u1", "email": address, "includedSources": "mailbox"});
            let read_back = scope(Some(std::slice::from_ref(&user)), Some(&[])).is_ok();
            assert!(!placed || read_back, "{address}");
            assert_eq!(usable_address(address), read_back, "{address}");
        }
    }

    #[test]
    fn a_user_source_that_could_hold_a_listed_onedrive_leaves_it_unread() {
        let drive = "https://contoso-my.sharepoint.example/personal/alex";
        let other = "https://contoso-my.sharepoint.example/personal/sam";
        let list = HoldList::new(vec![
            mailbox(),
            Intended::OneDrive {
                id: ALEX.into(),
                url: site(drive),
            },
        ])
        .unwrap();
        let alex = json!({"id": "u1", "email": "alex@contoso.example",
                          "includedSources": "mailbox", "holdStatus": "applied"});
        let state = |extra: Value| {
            let users = [alex.clone(), extra];
            source_check(&list, None, Some(&users), Some(&[]))["listed"][1]["state"].clone()
        };
        for unclear in [
            json!("u2"),
            json!(null),
            json!({"id": "u2", "email": "sam@contoso.example"}),
            json!({"id": "u2", "email": "sam@contoso.example", "includedSources": "odd"}),
            json!({"id": "u2", "email": "sam@contoso.example",
                   "includedSources": "mailbox,site"}),
            json!({"id": "u2", "email": "sam@contoso.example", "includedSources": "site",
                   "siteWebUrl": "not a url"}),
            json!({"id": "u2", "email": "sam@contoso.example", "includedSources": "site",
                   "siteWebUrl": "https://contoso-my.sharepoint.example/sites/x"}),
            json!({"@odata.type": "#microsoft.graph.security.userSource",
                   "id": "u2", "includedSources": "site"}),
        ] {
            assert_eq!(state(unclear.clone()), "unread", "{unclear}");
        }
        // A user source that gives another OneDrive, or holds the mailbox
        // alone, or is typed as a site source, does not hold this one.
        for clear in [
            json!({"id": "u2", "email": "sam@contoso.example", "includedSources": "site",
                   "siteWebUrl": other}),
            json!({"id": "u2", "email": "sam@contoso.example", "includedSources": "mailbox"}),
        ] {
            assert_eq!(state(clear.clone()), "absent", "{clear}");
        }
        let users = [alex.clone()];
        let check = source_check(&list, None, Some(&users), Some(&[]));
        assert_eq!(check["listed"][1]["state"], "absent");
    }
}

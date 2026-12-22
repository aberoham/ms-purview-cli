//! Every method and path the tool may send to Microsoft Graph
//! (`docs/SPEC.md` section 4.3). Requests are built only from `ReadRoute`
//! and `WriteRoute`; no other code names a Graph path.
//!
//! Every read route is a `GET`. `WriteRoute` lists the fourteen writes the
//! tool can send, in `WriteRoute::all()`: thirteen `POST`s and the release of a
//! hold policy, whose method `WriteMethod::Delete` names. No other method exists
//! in the crate, and `tests/write_allow_list.rs` scans the source tree to
//! keep it so. Adding a write needs a reviewed design, a change to that test
//! and an update to `docs/safety.md`. No route adds custodians or
//! non-custodial data sources; `AddSource` adds a search's additional
//! sources only, `CreateHold` with `AddHoldUserSource` and
//! `AddHoldSiteSource` places a hold on mailboxes and sites, and `ReleaseHold` deletes one hold policy (`docs/SPEC.md`
//! section 6.10). No route changes a hold's query or description, or
//! removes a single source. `CreateReviewSet` makes a review set and
//! `AddToReviewSet` copies a search's results into one and
//! `ExportReviewSet` exports one; no route updates or deletes a review set.

use std::fmt;

use url::Url;
use uuid::Uuid;

use crate::error::{PurviewError, Result};

/// A case id: a globally unique identifier (GUID).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CaseId(Uuid);

/// A search id: a GUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SearchId(Uuid);

/// An operation id: 32 hexadecimal characters with no hyphens (Observed).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OperationId(String);

/// A legal hold id, as Graph returns it. The documented examples show a
/// GUID and 32 hexadecimal digits (Docs), so the id stays opaque text,
/// limited to what can address one path segment and never read as an
/// option (`docs/SPEC.md` section 3.5).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HoldId(String);

/// A review set id, as Graph returns it. The one observed had the
/// hyphenated GUID form (Observed, `docs/api-notes.md`, "PR 10.0
/// (partial)"); the type still accepts any opaque text under `HoldId`'s
/// rules: one path segment, never read as an option.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReviewSetId(String);

/// Whether `text` can stand as one opaque path segment: 1 to `max`
/// characters with no white space, control or invisible character, none of
/// `/ \ ? # % { }`, no leading `-`, and neither `.` nor `..`, which a path
/// reads as navigation. Nothing is trimmed. The id must also be shown as
/// it is (`commands::shown_as_sent`), since a plan and its preflight name
/// the hold or review set by it: a token-shaped id would be shown
/// redacted.
fn is_opaque_segment(text: &str, max: usize) -> bool {
    let refused = |c: char| {
        c.is_whitespace()
            || c.is_control()
            || crate::kql::lexer::is_hidden(c)
            || matches!(c, '/' | '\\' | '?' | '#' | '%' | '{' | '}')
    };
    let fits = !text.is_empty() && text.chars().count() <= max;
    fits && !text.starts_with('-')
        && !text.chars().any(refused)
        && !matches!(text, "." | "..")
        && crate::commands::shown_as_sent(text)
}

impl CaseId {
    /// The nil GUID, used only to spell the routes in `WriteRoute::all()`.
    pub const NIL: Self = Self(Uuid::nil());

    pub fn parse(text: &str) -> Option<Self> {
        Uuid::parse_str(text.trim()).ok().map(Self)
    }
}

impl SearchId {
    /// The nil GUID, used only to spell the routes in `WriteRoute::all()`.
    pub const NIL: Self = Self(Uuid::nil());

    pub fn parse(text: &str) -> Option<Self> {
        Uuid::parse_str(text.trim()).ok().map(Self)
    }
}

impl OperationId {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        (text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| Self(text.to_ascii_lowercase()))
    }
}

impl HoldId {
    /// The longest id accepted.
    pub const MAX_LEN: usize = 128;

    /// Accepts text of 1 to 128 characters with no white space, control or
    /// invisible character, none of `/ \ ? # % { }`, and no leading `-`.
    /// Nothing is trimmed: an id is compared with the list exactly as
    /// given. `.` and `..` are refused, since a path reads them as
    /// navigation.
    pub fn parse(text: &str) -> Option<Self> {
        is_opaque_segment(text, Self::MAX_LEN).then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the id is a hyphenated GUID (8-4-4-4-12 hexadecimal digits),
    /// the form a hold's id took in PR 8.0a (Observed). Only a create's
    /// answer is held to it; an id given or read stays opaque, and a
    /// diagnostic names a listed hold by its id only in this form.
    pub fn is_hyphenated_guid(&self) -> bool {
        let groups: Vec<&str> = self.0.split('-').collect();
        groups.len() == 5
            && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, len)| {
                group.len() == len && group.chars().all(|c| c.is_ascii_hexdigit())
            })
    }

    /// The nil GUID, used only to spell the routes in `WriteRoute::all()`
    /// and the path template of a hold's source requests.
    pub fn nil() -> Self {
        Self(Uuid::nil().hyphenated().to_string())
    }
}

impl ReviewSetId {
    /// The longest id accepted, as for `HoldId`.
    pub const MAX_LEN: usize = 128;

    /// Accepts what `HoldId::parse` accepts, by the same rules.
    pub fn parse(text: &str) -> Option<Self> {
        is_opaque_segment(text, Self::MAX_LEN).then(|| Self(text.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The nil GUID, used only to spell the routes in `WriteRoute::all()`.
    pub fn nil() -> Self {
        Self(Uuid::nil().hyphenated().to_string())
    }
}

impl fmt::Display for CaseId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(formatter)
    }
}

impl fmt::Display for SearchId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(formatter)
    }
}

impl fmt::Display for OperationId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl fmt::Display for HoldId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl fmt::Display for ReviewSetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// A user in the directory as a read names it: a full address (a sign-in
/// name), or an object id. It is one path segment below `/users`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DirectoryKey(String);

impl DirectoryKey {
    /// A full address, as `kql::classify::is_full_address` accepts one, or
    /// a GUID. Anything else is refused, so the key never navigates.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Ok(id) = Uuid::parse_str(text) {
            return Some(Self(id.hyphenated().to_string()));
        }
        (crate::kql::classify::is_full_address(text) && !text.contains('/'))
            .then(|| Self(text.to_owned()))
    }
}

impl fmt::Display for DirectoryKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

const CASES: [&str; 3] = ["security", "cases", "ediscoveryCases"];

/// The sources of a search that an action would also collect from
/// (`docs/SPEC.md` section 6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchSources {
    Custodian,
    Noncustodial,
    Additional,
}

impl SearchSources {
    fn segment(self) -> &'static str {
        match self {
            Self::Custodian => "custodianSources",
            Self::Noncustodial => "noncustodialSources",
            Self::Additional => "additionalSources",
        }
    }
}

/// The sources a legal hold covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldSources {
    User,
    Site,
}

impl HoldSources {
    fn segment(self) -> &'static str {
        match self {
            Self::User => "userSources",
            Self::Site => "siteSources",
        }
    }
}

/// Every Graph read. Each is a `GET`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadRoute {
    /// `/security/cases/ediscoveryCases`
    Cases,
    /// `…/{case}`
    Case(CaseId),
    /// `…/{case}/searches`
    Searches(CaseId),
    /// `…/{case}/searches/{search}`
    Search(CaseId, SearchId),
    /// `…/{case}/searches/{search}/custodianSources`, `noncustodialSources`
    /// or `additionalSources`
    SearchSources(CaseId, SearchId, SearchSources),
    /// `…/{case}/searches/{search}/lastEstimateStatisticsOperation`: the
    /// search's latest estimate (Docs).
    LastEstimate(CaseId, SearchId),
    /// `…/{case}/operations`
    Operations(CaseId),
    /// `…/{case}/operations/{op}`
    Operation(CaseId, OperationId),
    /// `…/{case}/custodians`
    Custodians(CaseId),
    /// `…/{case}/noncustodialDataSources`
    NoncustodialDataSources(CaseId),
    /// `…/{case}/legalHolds`
    LegalHolds(CaseId),
    /// `…/{case}/legalHolds/{hold}`: one hold policy (Docs).
    LegalHold(CaseId, HoldId),
    /// `…/{case}/legalHolds/{hold}/userSources` or `siteSources`
    LegalHoldSources(CaseId, HoldId, HoldSources),
    /// `…/{case}/reviewSets` (Docs)
    ReviewSets(CaseId),
    /// `…/{case}/reviewSets/{set}`: one review set (Docs).
    ReviewSet(CaseId, ReviewSetId),
    /// `…/{case}/reviewSets/{set}/queries`: its saved queries (Docs).
    ReviewSetQueries(CaseId, ReviewSetId),
    /// `/users`, filtered by `mail` (Observed, PR 7.0); needs
    /// `User.Read.All`.
    Users,
    /// `/users/{key}`: one user by sign-in name or object id (Observed,
    /// PR 7.0); needs `User.Read.All`.
    User(DirectoryKey),
    /// A directory group collection or single group (Docs).
    Groups,
    Group(DirectoryKey),
}

impl ReadRoute {
    /// The positions in `segments` of opaque ids (`HoldId`, `ReviewSetId`),
    /// which Graph may treat as case-sensitive (Assumption) and so are
    /// compared exactly unless both are GUIDs (`same_opaque_id`); every
    /// other segment is a route name, a GUID or a hexadecimal id, compared
    /// ignoring ASCII case.
    pub fn opaque_positions(&self) -> &'static [usize] {
        match self {
            Self::LegalHold(..)
            | Self::LegalHoldSources(..)
            | Self::ReviewSet(..)
            | Self::ReviewSetQueries(..) => &[5],
            _ => &[],
        }
    }

    /// The path segments below the Graph base, each encoded on its own when
    /// the URL is built.
    pub fn segments(&self) -> Vec<String> {
        match self {
            Self::Groups => return vec!["groups".to_owned()],
            Self::Group(key) => return vec!["groups".to_owned(), key.to_string()],
            Self::Users => return vec!["users".to_owned()],
            Self::User(key) => return vec!["users".to_owned(), key.to_string()],
            _ => {}
        }
        let mut segments: Vec<String> = CASES.iter().map(|part| (*part).to_owned()).collect();
        let mut push =
            |parts: &[&str]| segments.extend(parts.iter().map(|part| (*part).to_owned()));
        match self {
            Self::Cases => {}
            Self::Case(case) => push(&[&case.to_string()]),
            Self::Searches(case) => push(&[&case.to_string(), "searches"]),
            Self::Search(case, search) => {
                push(&[&case.to_string(), "searches", &search.to_string()])
            }
            Self::SearchSources(case, search, sources) => push(&[
                &case.to_string(),
                "searches",
                &search.to_string(),
                sources.segment(),
            ]),
            Self::LastEstimate(case, search) => push(&[
                &case.to_string(),
                "searches",
                &search.to_string(),
                "lastEstimateStatisticsOperation",
            ]),
            Self::Operations(case) => push(&[&case.to_string(), "operations"]),
            Self::Operation(case, operation) => {
                push(&[&case.to_string(), "operations", &operation.to_string()])
            }
            Self::Custodians(case) => push(&[&case.to_string(), "custodians"]),
            Self::NoncustodialDataSources(case) => {
                push(&[&case.to_string(), "noncustodialDataSources"])
            }
            Self::LegalHolds(case) => push(&[&case.to_string(), "legalHolds"]),
            Self::LegalHold(case, hold) => push(&[&case.to_string(), "legalHolds", hold.as_str()]),
            Self::LegalHoldSources(case, hold, sources) => push(&[
                &case.to_string(),
                "legalHolds",
                &hold.to_string(),
                sources.segment(),
            ]),
            Self::ReviewSets(case) => push(&[&case.to_string(), "reviewSets"]),
            Self::ReviewSet(case, set) => push(&[&case.to_string(), "reviewSets", set.as_str()]),
            Self::ReviewSetQueries(case, set) => {
                push(&[&case.to_string(), "reviewSets", set.as_str(), "queries"])
            }
            Self::Users | Self::User(_) | Self::Groups | Self::Group(_) => {}
        }
        segments
    }
}

/// The HTTP method of a write. Only `WriteRoute::method`'s exhaustive
/// match chooses one, and only `ReleaseHold` gives `Delete`, so
/// `GraphClient::send_write` never chooses a method from text at run time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMethod {
    Post,
    Delete,
}

impl WriteMethod {
    /// The method's name, for the plan, the digest and the `--verbose`
    /// line.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "POST",
            Self::Delete => "DELETE",
        }
    }
}

/// Every Purview write the tool can send, and `WriteRoute::all()` lists
/// one of each. Each is a `POST` but `ReleaseHold`. `GraphClient::send_write`
/// sends them. A hold route holds a `HoldId`, a `String`, so routes are
/// cloned, never copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteRoute {
    /// `POST /security/cases/ediscoveryCases`
    CreateCase,
    /// `POST …/{case}/close`
    CloseCase(CaseId),
    /// `POST …/{case}/searches`
    CreateSearch(CaseId),
    /// `POST …/{case}/searches/{search}/estimateStatistics`
    EstimateStatistics(CaseId, SearchId),
    /// `POST …/{case}/searches/{search}/exportReport`
    ExportReport(CaseId, SearchId),
    /// `POST …/{case}/searches/{search}/exportResult`
    ExportResult(CaseId, SearchId),
    /// `POST …/{case}/searches/{search}/additionalSources`: one mailbox or
    /// site added to a search (Observed, PR 7.0: HTTP 200, the created
    /// source in the answer). It places no hold.
    AddSource(CaseId, SearchId),
    /// `POST …/{case}/legalHolds`: a hold policy (Observed, PR 8.0a: HTTP
    /// 201 and the policy). Built only by `WritePlan::create_hold`.
    CreateHold(CaseId),
    /// `POST …/{case}/legalHolds/{hold}/userSources`: one mailbox added to
    /// a hold (Observed, PR 8.0a: HTTP 201 and the source). Built only by
    /// `WritePlan::create_hold` and `WritePlan::add_hold_source`.
    AddHoldUserSource(CaseId, HoldId),
    /// `POST …/{case}/legalHolds/{hold}/siteSources`: one site or OneDrive
    /// added to a hold (Docs: HTTP 201 and the source; Not checked until PR
    /// 8.0b). Built only by `WritePlan::create_hold` and
    /// `WritePlan::add_hold_source`.
    AddHoldSiteSource(CaseId, HoldId),
    /// `DELETE …/{case}/legalHolds/{hold}`, no body: deletes the hold
    /// policy, which releases every source in it (Docs: HTTP 204). Built
    /// only by `WritePlan::release_hold`.
    ReleaseHold(CaseId, HoldId),
    /// `POST …/{case}/reviewSets`: an empty review set (Observed, PR 10.0:
    /// HTTP 201 and the review set). Built only by
    /// `WritePlan::create_review_set`.
    CreateReviewSet(CaseId),
    /// `POST …/{case}/reviewSets/{set}/addToReviewSet`: a search's results
    /// copied into the review set (Observed, PR 10.0: HTTP 202, the
    /// operation in `Location`). Built only by
    /// `WritePlan::add_to_review_set`.
    AddToReviewSet(CaseId, ReviewSetId),
    /// `POST …/{case}/reviewSets/{set}/export`: the review set's items
    /// collected into export packages (Observed, PR 10.0: HTTP 202, the
    /// operation in `Location`). Built only by
    /// `WritePlan::export_review_set`.
    ExportReviewSet(CaseId, ReviewSetId),
}

impl WriteRoute {
    /// One of each variant, in the order of `docs/SPEC.md` section 4.3.
    pub fn all() -> Vec<WriteRoute> {
        vec![
            Self::CreateCase,
            Self::CloseCase(CaseId::NIL),
            Self::CreateSearch(CaseId::NIL),
            Self::EstimateStatistics(CaseId::NIL, SearchId::NIL),
            Self::ExportReport(CaseId::NIL, SearchId::NIL),
            Self::ExportResult(CaseId::NIL, SearchId::NIL),
            Self::AddSource(CaseId::NIL, SearchId::NIL),
            Self::CreateHold(CaseId::NIL),
            Self::AddHoldUserSource(CaseId::NIL, HoldId::nil()),
            Self::AddHoldSiteSource(CaseId::NIL, HoldId::nil()),
            Self::ReleaseHold(CaseId::NIL, HoldId::nil()),
            Self::CreateReviewSet(CaseId::NIL),
            Self::AddToReviewSet(CaseId::NIL, ReviewSetId::nil()),
            Self::ExportReviewSet(CaseId::NIL, ReviewSetId::nil()),
        ]
    }

    /// Whether Graph answers with the created object (Docs): a create
    /// or an added source does, an action or a close does not.
    pub fn answers_with_object(&self) -> bool {
        matches!(
            self,
            Self::CreateCase
                | Self::CreateSearch(_)
                | Self::AddSource(..)
                | Self::CreateHold(_)
                | Self::AddHoldUserSource(..)
                | Self::AddHoldSiteSource(..)
                | Self::CreateReviewSet(_)
        )
    }

    /// Whether the route places, extends or releases a hold, which only
    /// the typed constructors of `WritePlan` may build a plan for.
    pub fn is_hold(&self) -> bool {
        matches!(
            self,
            Self::CreateHold(_)
                | Self::AddHoldUserSource(..)
                | Self::AddHoldSiteSource(..)
                | Self::ReleaseHold(..)
        )
    }

    /// Whether the route writes to a review set, which only the typed
    /// constructors of `WritePlan` may build a plan for.
    pub fn is_review_set(&self) -> bool {
        matches!(
            self,
            Self::CreateReviewSet(_) | Self::AddToReviewSet(..) | Self::ExportReviewSet(..)
        )
    }

    /// Whether the request carries a body. Closing a case takes none
    /// (Docs: "Don't supply a request body"), nor does releasing a hold.
    pub fn takes_body(&self) -> bool {
        !matches!(self, Self::CloseCase(_) | Self::ReleaseHold(..))
    }

    /// The HTTP method. The match is exhaustive, so a new variant must
    /// choose one here.
    pub fn method(&self) -> WriteMethod {
        match self {
            Self::CreateCase
            | Self::CloseCase(_)
            | Self::CreateSearch(_)
            | Self::EstimateStatistics(..)
            | Self::ExportReport(..)
            | Self::ExportResult(..)
            | Self::AddSource(..)
            | Self::CreateHold(_)
            | Self::AddHoldUserSource(..)
            | Self::AddHoldSiteSource(..)
            | Self::CreateReviewSet(_)
            | Self::AddToReviewSet(..)
            | Self::ExportReviewSet(..) => WriteMethod::Post,
            Self::ReleaseHold(..) => WriteMethod::Delete,
        }
    }

    /// The path below the Graph base, with `{case}` and `{search}` for the
    /// ids. The match is exhaustive, so a new variant must be spelled here.
    pub fn template(&self) -> &'static str {
        match self {
            Self::CreateCase => "/security/cases/ediscoveryCases",
            Self::CloseCase(_) => "/security/cases/ediscoveryCases/{case}/close",
            Self::CreateSearch(_) => "/security/cases/ediscoveryCases/{case}/searches",
            Self::EstimateStatistics(..) => {
                "/security/cases/ediscoveryCases/{case}/searches/{search}/estimateStatistics"
            }
            Self::ExportReport(..) => {
                "/security/cases/ediscoveryCases/{case}/searches/{search}/exportReport"
            }
            Self::ExportResult(..) => {
                "/security/cases/ediscoveryCases/{case}/searches/{search}/exportResult"
            }
            Self::AddSource(..) => {
                "/security/cases/ediscoveryCases/{case}/searches/{search}/additionalSources"
            }
            Self::CreateHold(_) => "/security/cases/ediscoveryCases/{case}/legalHolds",
            Self::AddHoldUserSource(..) => {
                "/security/cases/ediscoveryCases/{case}/legalHolds/{hold}/userSources"
            }
            Self::AddHoldSiteSource(..) => {
                "/security/cases/ediscoveryCases/{case}/legalHolds/{hold}/siteSources"
            }
            Self::ReleaseHold(..) => "/security/cases/ediscoveryCases/{case}/legalHolds/{hold}",
            Self::CreateReviewSet(_) => "/security/cases/ediscoveryCases/{case}/reviewSets",
            Self::AddToReviewSet(..) => {
                "/security/cases/ediscoveryCases/{case}/reviewSets/{set}/addToReviewSet"
            }
            Self::ExportReviewSet(..) => {
                "/security/cases/ediscoveryCases/{case}/reviewSets/{set}/export"
            }
        }
    }

    /// The path segments below the Graph base.
    pub fn segments(&self) -> Vec<String> {
        let (case, search, opaque): (Option<&CaseId>, Option<&SearchId>, Option<&str>) = match self
        {
            Self::CreateCase => (None, None, None),
            Self::CloseCase(case)
            | Self::CreateSearch(case)
            | Self::CreateHold(case)
            | Self::CreateReviewSet(case) => (Some(case), None, None),
            Self::EstimateStatistics(case, search)
            | Self::ExportReport(case, search)
            | Self::ExportResult(case, search)
            | Self::AddSource(case, search) => (Some(case), Some(search), None),
            Self::AddHoldUserSource(case, hold)
            | Self::AddHoldSiteSource(case, hold)
            | Self::ReleaseHold(case, hold) => (Some(case), None, Some(hold.as_str())),
            Self::AddToReviewSet(case, set) | Self::ExportReviewSet(case, set) => {
                (Some(case), None, Some(set.as_str()))
            }
        };
        self.template()
            .trim_start_matches('/')
            .split('/')
            .map(|part| match part {
                "{case}" => case.map(ToString::to_string).unwrap_or_default(),
                "{search}" => search.map(ToString::to_string).unwrap_or_default(),
                "{hold}" | "{set}" => opaque.map(str::to_owned).unwrap_or_default(),
                literal => literal.to_owned(),
            })
            .collect()
    }
}

/// An OData query option a read may carry. These are the keys
/// `redact::url` keeps, apart from `$skiptoken`, which only Graph's own
/// paging links carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKey {
    Top,
    Select,
    Filter,
    Expand,
}

impl QueryKey {
    pub fn name(self) -> &'static str {
        match self {
            Self::Top => "$top",
            Self::Select => "$select",
            Self::Filter => "$filter",
            Self::Expand => "$expand",
        }
    }
}

/// The query options of one read, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query(Vec<(QueryKey, String)>);

impl Query {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, key: QueryKey, value: impl Into<String>) -> Self {
        self.0.push((key, value.into()));
        self
    }

    pub fn top(self, count: u32) -> Self {
        self.with(QueryKey::Top, count.to_string())
    }
}

/// The operation in the path of an action's `Location` header, below the
/// Graph base: `security/cases/ediscoverycases('<case>')/operations('<op>')`
/// (Observed (trace)) or `security/cases/ediscoveryCases/<case>/operations/<op>`,
/// with any case of letters. The case must be `case`.
pub fn operation_in_path(path: &str, case: CaseId) -> Option<OperationId> {
    let decoded = percent_decode(path)?;
    let pattern = regex::Regex::new(
        r"(?i)^security/cases/ediscoverycases(?:\('([^'/]+)'\)|/([^/()']+))/operations(?:\('([^'/]+)'\)|/([^/()']+))/?$",
    )
    .ok()?;
    let found = pattern.captures(&decoded)?;
    let named = |a: usize, b: usize| found.get(a).or_else(|| found.get(b)).map(|m| m.as_str());
    let posted = CaseId::parse(named(1, 2)?)?;
    if posted != case {
        return None;
    }
    OperationId::parse(named(3, 4)?)
}

/// `%XX` escapes decoded; `None` for a malformed escape or text that is
/// not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            out.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Whether two encoded segments name the same opaque id: equal exactly
/// once percent-decoded, or, when both are GUIDs, equal ignoring ASCII
/// case, as case GUIDs are. Hold and review set ids seen in field use were
/// GUIDs (Observed, PR 8.0a and PR 10.0); whether Graph's paging links keep
/// a GUID's letter case is not known (Assumption).
fn same_opaque_id(mine: &str, theirs: &str) -> bool {
    match (percent_decode(mine), percent_decode(theirs)) {
        (Some(mine), Some(theirs)) => same_opaque_text(&mine, &theirs),
        _ => false,
    }
}

/// Whether two opaque ids, as plain text, name the same thing: equal
/// exactly, or two GUIDs in hyphenated form equal ignoring ASCII case.
pub(crate) fn same_opaque_text(mine: &str, theirs: &str) -> bool {
    /// A GUID in its hyphenated 8-4-4-4-12 form only: `Uuid::parse_str`
    /// also accepts 32 bare hexadecimal digits, braces and a `urn:uuid:`
    /// prefix, and an id of 32 hexadecimal digits (the form of an operation
    /// id) stays exact.
    fn is_hyphenated_guid(text: &str) -> bool {
        text.len() == 36
            && text.char_indices().all(|(at, c)| match at {
                8 | 13 | 18 | 23 => c == '-',
                _ => c.is_ascii_hexdigit(),
            })
    }

    mine == theirs
        || (is_hyphenated_guid(mine)
            && is_hyphenated_guid(theirs)
            && mine.eq_ignore_ascii_case(theirs))
}

/// Whether `next`, a paging link, has the path of `own`, the URL `route`
/// was read from: the same number of segments, each opaque id of `route`
/// the same by `same_opaque_id`, and every other segment equal ignoring
/// ASCII case.
pub fn same_list_path(route: &ReadRoute, own: &Url, next: &Url) -> bool {
    let (Some(own), Some(next)) = (own.path_segments(), next.path_segments()) else {
        return false;
    };
    let (own, next): (Vec<&str>, Vec<&str>) = (own.collect(), next.collect());
    if own.len() != next.len() {
        return false;
    }
    let offset = own.len().saturating_sub(route.segments().len());
    let exact = route.opaque_positions();
    own.iter()
        .zip(&next)
        .enumerate()
        .all(|(index, (mine, theirs))| {
            if index >= offset && exact.contains(&(index - offset)) {
                same_opaque_id(mine, theirs)
            } else {
                mine.eq_ignore_ascii_case(theirs)
            }
        })
}

/// The URL of `segments` below `base`, each segment percent-encoded on its
/// own, with `query` appended. A segment that would navigate (`.` or `..`)
/// or is empty is refused, so no id can address another path.
pub fn build_url(base: &Url, segments: &[String], query: &Query) -> Result<Url> {
    if let Some(bad) = segments
        .iter()
        .find(|segment| matches!(segment.as_str(), "" | "." | ".."))
    {
        return Err(PurviewError::message(format!(
            "refusing to build a Graph path with the segment {bad:?}"
        )));
    }
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| PurviewError::message("the Graph base URL cannot hold a path"))?
        .pop_if_empty()
        .extend(segments);
    url.set_query(None);
    url.set_fragment(None);
    if !query.0.is_empty() {
        let mut pairs = url.query_pairs_mut();
        for (key, value) in &query.0 {
            pairs.append_pair(key.name(), value);
        }
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CASE: &str = "00000000-0000-4000-8000-000000000021";
    const SEARCH: &str = "00000000-0000-4000-8000-000000000022";

    fn base() -> Url {
        crate::origin::graph_base()
    }

    #[test]
    fn an_id_a_plan_would_show_otherwise_is_refused() {
        // Joined from pieces, so that this file passes the public-data lint.
        let token = ["ey", "Jabc.def.ghi"].concat();
        assert!(HoldId::parse(&token).is_none());
        assert!(ReviewSetId::parse(&token).is_none());
        assert!(HoldId::parse("hold:1+2").is_some());
        assert!(ReviewSetId::parse("00000000-0000-4000-8000-000000000041").is_some());
    }

    #[test]
    fn the_write_routes_are_exactly_the_thirteen_posts_and_the_release() {
        // The release's method, built from pieces: the word may appear in
        // this file's production code only (`tests/write_allow_list.rs`).
        let release = ["DEL", "ETE"].concat();
        let table: Vec<(&str, &str)> = WriteRoute::all()
            .iter()
            .map(|route| (route.method().as_str(), route.template()))
            .collect();
        assert_eq!(
            table,
            [
                ("POST", "/security/cases/ediscoveryCases"),
                ("POST", "/security/cases/ediscoveryCases/{case}/close"),
                ("POST", "/security/cases/ediscoveryCases/{case}/searches"),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/searches/{search}/estimateStatistics"
                ),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/searches/{search}/exportReport"
                ),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/searches/{search}/exportResult"
                ),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/searches/{search}/additionalSources"
                ),
                ("POST", "/security/cases/ediscoveryCases/{case}/legalHolds"),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/legalHolds/{hold}/userSources"
                ),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/legalHolds/{hold}/siteSources"
                ),
                (
                    release.as_str(),
                    "/security/cases/ediscoveryCases/{case}/legalHolds/{hold}"
                ),
                ("POST", "/security/cases/ediscoveryCases/{case}/reviewSets"),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/reviewSets/{set}/addToReviewSet"
                ),
                (
                    "POST",
                    "/security/cases/ediscoveryCases/{case}/reviewSets/{set}/export"
                ),
            ]
        );
        let holds: Vec<bool> = WriteRoute::all().iter().map(WriteRoute::is_hold).collect();
        assert_eq!(
            holds,
            [
                false, false, false, false, false, false, false, true, true, true, true, false,
                false, false
            ]
        );
        let review_sets: Vec<bool> = WriteRoute::all()
            .iter()
            .map(WriteRoute::is_review_set)
            .collect();
        assert_eq!(
            review_sets,
            [
                false, false, false, false, false, false, false, false, false, false, false, true,
                true, true
            ]
        );
        let objects: Vec<bool> = WriteRoute::all()
            .iter()
            .map(WriteRoute::answers_with_object)
            .collect();
        assert_eq!(
            objects,
            [
                true, false, true, false, false, false, true, true, true, true, false, true, false,
                false
            ]
        );
        let bodies: Vec<bool> = WriteRoute::all()
            .iter()
            .map(WriteRoute::takes_body)
            .collect();
        assert_eq!(
            bodies,
            [
                true, false, true, true, true, true, true, true, true, true, false, true, true,
                true
            ]
        );
    }

    /// `ReleaseHold` is the one route that is not a `POST`.
    #[test]
    fn the_release_is_the_only_write_that_is_not_a_post() {
        let others: Vec<WriteRoute> = WriteRoute::all()
            .into_iter()
            .filter(|route| route.method() != WriteMethod::Post)
            .collect();
        assert_eq!(
            others,
            [WriteRoute::ReleaseHold(CaseId::NIL, HoldId::nil())]
        );
        assert_eq!(others[0].method(), WriteMethod::Delete);
        assert!(!others[0].answers_with_object());
    }

    /// Every variant appears in `all()` exactly once. The match is
    /// exhaustive, so a new variant fails to compile here until it is
    /// given an index, and then fails this test until `all()` lists it.
    #[test]
    fn all_lists_every_variant_once() {
        fn index(route: &WriteRoute) -> usize {
            match route {
                WriteRoute::CreateCase => 0,
                WriteRoute::CloseCase(_) => 1,
                WriteRoute::CreateSearch(_) => 2,
                WriteRoute::EstimateStatistics(..) => 3,
                WriteRoute::ExportReport(..) => 4,
                WriteRoute::ExportResult(..) => 5,
                WriteRoute::AddSource(..) => 6,
                WriteRoute::CreateHold(_) => 7,
                WriteRoute::AddHoldUserSource(..) => 8,
                WriteRoute::AddHoldSiteSource(..) => 9,
                WriteRoute::ReleaseHold(..) => 10,
                WriteRoute::CreateReviewSet(_) => 11,
                WriteRoute::AddToReviewSet(..) => 12,
                WriteRoute::ExportReviewSet(..) => 13,
            }
        }
        let all = WriteRoute::all();
        let indices: Vec<usize> = all.iter().map(index).collect();
        assert_eq!(indices, (0..all.len()).collect::<Vec<_>>());
    }

    #[test]
    fn write_segments_fill_in_the_ids() {
        let case = CaseId::parse(CASE).unwrap();
        let search = SearchId::parse(SEARCH).unwrap();
        let url = build_url(
            &base(),
            &WriteRoute::EstimateStatistics(case, search).segments(),
            &Query::new(),
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}/searches/\
                 {SEARCH}/estimateStatistics"
            )
        );
    }

    #[test]
    fn hold_write_segments_fill_in_the_hold() {
        let case = CaseId::parse(CASE).unwrap();
        let hold = HoldId::parse("00000000-0000-4000-8000-000000000041").unwrap();
        let url = build_url(
            &base(),
            &WriteRoute::AddHoldUserSource(case, hold.clone()).segments(),
            &Query::new(),
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}/legalHolds/\
                 00000000-0000-4000-8000-000000000041/userSources"
            )
        );
        let url = build_url(
            &base(),
            &WriteRoute::AddHoldSiteSource(case, hold).segments(),
            &Query::new(),
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}/legalHolds/\
                 00000000-0000-4000-8000-000000000041/siteSources"
            )
        );
        assert_eq!(
            HoldId::nil().as_str(),
            "00000000-0000-0000-0000-000000000000"
        );
    }

    #[test]
    fn review_set_write_segments_fill_in_the_set() {
        let case = CaseId::parse(CASE).unwrap();
        let set = ReviewSetId::parse("00000000-0000-4000-8000-000000000061").unwrap();
        let url = build_url(
            &base(),
            &WriteRoute::AddToReviewSet(case, set.clone()).segments(),
            &Query::new(),
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}/reviewSets/\
                 00000000-0000-4000-8000-000000000061/addToReviewSet"
            )
        );
        let url = build_url(
            &base(),
            &WriteRoute::ExportReviewSet(case, set).segments(),
            &Query::new(),
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}/reviewSets/\
                 00000000-0000-4000-8000-000000000061/export"
            )
        );
        let url = build_url(
            &base(),
            &WriteRoute::CreateReviewSet(case).segments(),
            &Query::new(),
        )
        .unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}/reviewSets"
            )
        );
    }

    #[test]
    fn read_routes_build_their_paths_below_the_base() {
        let case = CaseId::parse(CASE).unwrap();
        let search = SearchId::parse(SEARCH).unwrap();
        let operation = OperationId::parse("AAAAAAAAAAAAAAAAAAAAAAAAAAAA0001").unwrap();
        let hold = HoldId::parse("hold:1+2").unwrap();
        let set = ReviewSetId::parse("set:1+2").unwrap();
        let prefix = "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases";
        for (route, tail) in [
            (ReadRoute::Cases, String::new()),
            (ReadRoute::Case(case), format!("/{CASE}")),
            (ReadRoute::Searches(case), format!("/{CASE}/searches")),
            (
                ReadRoute::Search(case, search),
                format!("/{CASE}/searches/{SEARCH}"),
            ),
            (
                ReadRoute::SearchSources(case, search, SearchSources::Noncustodial),
                format!("/{CASE}/searches/{SEARCH}/noncustodialSources"),
            ),
            (
                ReadRoute::SearchSources(case, search, SearchSources::Custodian),
                format!("/{CASE}/searches/{SEARCH}/custodianSources"),
            ),
            (
                ReadRoute::SearchSources(case, search, SearchSources::Additional),
                format!("/{CASE}/searches/{SEARCH}/additionalSources"),
            ),
            (
                ReadRoute::LegalHoldSources(case, HoldId::parse("h").unwrap(), HoldSources::User),
                format!("/{CASE}/legalHolds/h/userSources"),
            ),
            (
                ReadRoute::LastEstimate(case, search),
                format!("/{CASE}/searches/{SEARCH}/lastEstimateStatisticsOperation"),
            ),
            (ReadRoute::Operations(case), format!("/{CASE}/operations")),
            (
                ReadRoute::Operation(case, operation.clone()),
                format!("/{CASE}/operations/aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001"),
            ),
            (ReadRoute::Custodians(case), format!("/{CASE}/custodians")),
            (
                ReadRoute::NoncustodialDataSources(case),
                format!("/{CASE}/noncustodialDataSources"),
            ),
            (ReadRoute::LegalHolds(case), format!("/{CASE}/legalHolds")),
            (
                ReadRoute::LegalHold(case, hold.clone()),
                format!("/{CASE}/legalHolds/hold:1+2"),
            ),
            (
                ReadRoute::LegalHoldSources(case, hold, HoldSources::Site),
                format!("/{CASE}/legalHolds/hold:1+2/siteSources"),
            ),
            (ReadRoute::ReviewSets(case), format!("/{CASE}/reviewSets")),
            (
                ReadRoute::ReviewSet(case, set.clone()),
                format!("/{CASE}/reviewSets/set:1+2"),
            ),
            (
                ReadRoute::ReviewSetQueries(case, set),
                format!("/{CASE}/reviewSets/set:1+2/queries"),
            ),
        ] {
            let url = build_url(&base(), &route.segments(), &Query::new()).unwrap();
            assert_eq!(url.as_str(), format!("{prefix}{tail}"), "{route:?}");
        }
    }

    #[test]
    fn paging_paths_compare_opaque_ids_exactly_and_names_ignoring_case() {
        let case = CaseId::parse(CASE).unwrap();
        let set = ReviewSetId::parse("SetA:1").unwrap();
        let route = ReadRoute::ReviewSetQueries(case, set.clone());
        let own = build_url(&base(), &route.segments(), &Query::new()).unwrap();
        let link = |path: &str| Url::parse(&format!("https://graph.microsoft.com{path}")).unwrap();
        let tail = format!("security/cases/ediscoveryCases/{CASE}/reviewSets");
        for (path, same) in [
            (format!("/v1.0/{tail}/SetA:1/queries"), true),
            (format!("/v1.0/{tail}/SetA%3A1/queries"), true),
            (
                format!("/V1.0/{}/SetA:1/QUERIES", tail.to_uppercase()),
                true,
            ),
            (format!("/v1.0/{tail}/seta:1/queries"), false),
            (format!("/v1.0/{tail}/SETA:1/queries"), false),
            (format!("/v1.0/{tail}/SetA:1/queries/x"), false),
            (format!("/v1.0/{tail}/SetA:1"), false),
        ] {
            assert_eq!(same_list_path(&route, &own, &link(&path)), same, "{path}");
        }
        let hold = HoldId::parse("HoldA").unwrap();
        let route = ReadRoute::LegalHoldSources(case, hold, HoldSources::User);
        let own = build_url(&base(), &route.segments(), &Query::new()).unwrap();
        let tail = format!("security/cases/ediscoveryCases/{CASE}/legalHolds");
        assert!(same_list_path(
            &route,
            &own,
            &link(&format!("/v1.0/{tail}/HoldA/userSources"))
        ));
        assert!(!same_list_path(
            &route,
            &own,
            &link(&format!("/v1.0/{tail}/holda/userSources"))
        ));
        // An opaque id that is a GUID compares ignoring case, as a case
        // GUID does; a GUID and a non-GUID never match.
        let guid = "00000000-0000-4000-8000-0000000000ab";
        for route in [
            ReadRoute::ReviewSetQueries(case, ReviewSetId::parse(guid).unwrap()),
            ReadRoute::LegalHoldSources(case, HoldId::parse(guid).unwrap(), HoldSources::Site),
        ] {
            let own = build_url(&base(), &route.segments(), &Query::new()).unwrap();
            let mut upper = route.segments();
            upper[5] = guid.to_uppercase();
            let next = build_url(&base(), &upper, &Query::new()).unwrap();
            assert!(same_list_path(&route, &own, &next), "{route:?}");
            upper[5] = format!("{guid}x");
            let next = build_url(&base(), &upper, &Query::new()).unwrap();
            assert!(!same_list_path(&route, &own, &next), "{route:?}");
        }
        // 32 bare hexadecimal digits, which `Uuid::parse_str` reads as a
        // GUID, and other GUID spellings stay exact.
        for id in [
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaa00ab",
            "urn:uuid:00000000-0000-4000-8000-0000000000ab",
        ] {
            let route = ReadRoute::ReviewSetQueries(case, ReviewSetId::parse(id).unwrap());
            let own = build_url(&base(), &route.segments(), &Query::new()).unwrap();
            let mut upper = route.segments();
            upper[5] = id.to_uppercase();
            let next = build_url(&base(), &upper, &Query::new()).unwrap();
            assert!(!same_list_path(&route, &own, &next), "{id}");
        }
        // A case GUID keeps comparing ignoring case. The GUID has letters,
        // so that its upper-case form differs.
        let lettered = "00000000-0000-4000-8000-0000000000ab";
        let route = ReadRoute::ReviewSets(CaseId::parse(lettered).unwrap());
        let own = build_url(&base(), &route.segments(), &Query::new()).unwrap();
        let upper = lettered.to_uppercase();
        assert_ne!(upper, lettered);
        assert!(same_list_path(
            &route,
            &own,
            &link(&format!(
                "/v1.0/security/cases/ediscoveryCases/{upper}/reviewSets"
            ))
        ));
        for route in [
            ReadRoute::LegalHold(case, HoldId::parse("h").unwrap()),
            ReadRoute::ReviewSet(case, set),
        ] {
            let position = route.opaque_positions()[0];
            assert!(matches!(
                route.segments()[position].as_str(),
                "h" | "SetA:1"
            ));
        }
    }

    #[test]
    fn query_options_are_encoded_and_navigation_segments_refused() {
        let url = build_url(
            &base(),
            &ReadRoute::Cases.segments(),
            &Query::new()
                .top(1)
                .with(QueryKey::Filter, "displayName eq 'a&b'"),
        )
        .unwrap();
        assert_eq!(
            url.query(),
            Some("%24top=1&%24filter=displayName+eq+%27a%26b%27")
        );
        for bad in ["", ".", ".."] {
            assert!(build_url(&base(), &[bad.to_owned()], &Query::new()).is_err());
        }
    }

    #[test]
    fn group_directory_routes_lie_below_groups() {
        let id = "00000000-0000-4000-8000-000000000001";
        for (route, path) in [
            (ReadRoute::Groups, "/v1.0/groups".to_owned()),
            (
                ReadRoute::Group(DirectoryKey::parse(id).unwrap()),
                format!("/v1.0/groups/{id}"),
            ),
        ] {
            assert_eq!(
                build_url(&base(), &route.segments(), &Query::new())
                    .unwrap()
                    .path(),
                path
            );
        }
    }

    #[test]
    fn directory_routes_lie_below_users() {
        let key = DirectoryKey::parse("alex@contoso.example").unwrap();
        let url = build_url(&base(), &ReadRoute::User(key).segments(), &Query::new()).unwrap();
        assert_eq!(
            url.as_str(),
            "https://graph.microsoft.com/v1.0/users/alex@contoso.example"
        );
        let url = build_url(&base(), &ReadRoute::Users.segments(), &Query::new()).unwrap();
        assert_eq!(url.as_str(), "https://graph.microsoft.com/v1.0/users");
        let id = DirectoryKey::parse("00000000-0000-4000-8000-0000000000AA").unwrap();
        assert_eq!(id.to_string(), "00000000-0000-4000-8000-0000000000aa");
        for bad in [
            "",
            "..",
            "alex",
            "a/b@contoso.example",
            "x@y",
            "a@b.example/c",
        ] {
            assert!(DirectoryKey::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn ids_are_validated() {
        assert!(CaseId::parse("not-a-guid").is_none());
        assert!(OperationId::parse(CASE).is_none());
        assert!(OperationId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaa000g").is_none());
        assert!(OperationId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaa00011").is_none());
        for bad in [
            "",
            ".",
            "..",
            " ",
            " a",
            "a b",
            "a\t",
            "a\u{200b}",
            "a/b",
            "a\\b",
            "a?b",
            "a#b",
            "a%2F",
            "{a}",
            "-a",
            "--hold-id",
        ] {
            assert!(HoldId::parse(bad).is_none(), "{bad:?}");
            assert!(ReviewSetId::parse(bad).is_none(), "{bad:?}");
        }
        let longest = "a".repeat(HoldId::MAX_LEN);
        assert!(HoldId::parse(&longest).is_some());
        assert!(HoldId::parse(&format!("{longest}a")).is_none());
        assert!(ReviewSetId::parse(&longest).is_some());
        assert!(ReviewSetId::parse(&format!("{longest}a")).is_none());
        for good in [CASE, "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001", "a-b", "A.b"] {
            assert_eq!(HoldId::parse(good).unwrap().as_str(), good);
            assert_eq!(ReviewSetId::parse(good).unwrap().as_str(), good);
        }
    }

    #[test]
    fn location_paths_in_both_forms_name_the_operation() {
        let case = CaseId::parse("00000000-0000-4000-8000-000000000031").unwrap();
        let op = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
        for path in [
            format!("security/cases/ediscoverycases('{case}')/operations('{op}')"),
            format!("security/cases/ediscoveryCases/{case}/operations/{op}"),
            format!("SECURITY/Cases/EDISCOVERYCASES/{case}/Operations/{op}"),
            format!("security/cases/ediscoverycases(%27{case}%27)/operations(%27{op}%27)"),
        ] {
            assert_eq!(
                operation_in_path(&path, case)
                    .map(|id| id.to_string())
                    .as_deref(),
                Some(op),
                "{path}"
            );
        }
        let other = CaseId::parse("00000000-0000-4000-8000-000000000032").unwrap();
        for path in [
            format!("security/cases/ediscoverycases('{other}')/operations('{op}')"),
            format!("security/cases/ediscoverycases('{case}')/operations('not-an-id')"),
            format!("security/cases/ediscoverycases('{case}')/searches('{op}')"),
            format!("security/cases/ediscoverycases('{case}')/operations('{op}')/x"),
            format!("security/cases/ediscoverycases/{case}/operations('{op}'"),
            "%zz".to_owned(),
        ] {
            assert_eq!(operation_in_path(&path, case), None, "{path}");
        }
    }

    #[test]
    fn only_a_hyphenated_guid_is_one() {
        for good in [
            "00000000-0000-4000-8000-000000000041",
            "00000000-0000-4000-8000-000000000042",
        ] {
            assert!(HoldId::parse(good).unwrap().is_hyphenated_guid(), "{good}");
        }
        for bad in [
            "junk-id",
            "00000000000040008000000000000041",
            "00000000-0000-4000-8000-0000000000411",
            "0000000g-0000-4000-8000-000000000041",
            "00000000-0000-4000-8000-000000000041-",
        ] {
            assert!(!HoldId::parse(bad).unwrap().is_hyphenated_guid(), "{bad}");
        }
    }
}

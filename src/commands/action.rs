//! The preflight every action on a search runs (`docs/SPEC.md` sections
//! 6.4 and 6.7): the search's scope and sources, the guard on its current
//! query, and the case's active operations that may be duplicates.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::download::{fetch, Request};
use super::operation::{incomplete_reason, stopped, MessageAt, Resume};
use super::{case_id_quietly, matched_line, resolve_search_quietly, Produced};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, WriteResponse};
use crate::kql::{enforce, GuardConfig, Override};
use crate::model::requests::ExportFormat;
use crate::model::valid::{CaseKey, SearchKey, SearchRef};
use crate::model::wire::{Action, OperationDetail, OperationRecord, OperationStatus, Source};
use crate::output::sanitize;
use crate::poll::{elapsed_text, PollEnd, Poller, Timing};
use crate::report::estimate::Collection;
use crate::report::volume::{grouped, size_text, size_texts};
use crate::report::{EvidenceOf, ReportFiles, ReportLimits};
use crate::routes::{CaseId, OperationId, Query, ReadRoute, SearchSources};
use crate::safety::After;
use crate::sources::{Intended, IntendedList};

/// The one scope an action may run on.
pub const ALL_TENANT_MAILBOXES: &str = "allTenantMailboxes";

/// How long a 404 on a fresh operation counts as "not visible yet"
/// (`docs/SPEC.md` section 4.6; Assumption).
pub const NOT_FOUND_GRACE: Duration = Duration::from_secs(30);

/// The `action` values the operation list shows for an item report or an
/// export: `exportResult` for both (Observed), and `exportReport`, which a
/// single GET shows, in case the list ever does too.
pub const EXPORT_ACTIONS: [&str; 2] = ["exportResult", "exportReport"];

/// The three source lists, with their names in messages.
const SOURCES: [(SearchSources, &str); 3] = [
    (SearchSources::Custodian, "custodian"),
    (SearchSources::Noncustodial, "non-custodial"),
    (SearchSources::Additional, "additional"),
];

/// Whether a query cannot match Teams items (`kql::parser::excludes_teams`):
/// every branch is restricted to email. A query that does not parse is
/// taken as able to match them.
pub fn excludes_teams(query: &str) -> bool {
    crate::kql::parser::parse(query).is_ok_and(|node| crate::kql::parser::excludes_teams(&node))
}

/// What a query says about Copilot conversations through `itemclass:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopilotAsk {
    /// No item class restriction decides it: the query's kinds do.
    Unrestricted,
    /// Every branch leaves them out, and the query holds the item class
    /// restriction, so the plan says that it does.
    Exclude,
    /// Every item matched is one.
    Only,
    /// Asked for and left out at once.
    Nothing,
}

impl CopilotAsk {
    pub fn of(node: &crate::kql::parser::Node) -> Self {
        use crate::kql::parser::{has_item_class, leaves_out_copilot, only_copilot};
        let only = only_copilot(node);
        if only && leaves_out_copilot(node) {
            Self::Nothing
        } else if only {
            Self::Only
        } else if leaves_out_copilot(node) && has_item_class(node) {
            Self::Exclude
        } else {
            Self::Unrestricted
        }
    }
}

/// The plan warning for a query that can match Teams messages: Microsoft
/// 365 Copilot conversations are stored with them, and a Teams search finds
/// them (Observed, 29 November 2026). `None` for a query that excludes
/// Teams, or one that cannot be parsed (the guard refuses those).
///
/// A query that restricts by item class (`--exclude-copilot`,
/// `--only-copilot`) gets a warning of its own instead: the restriction
/// is documented, and its effect on a search is not yet Observed (#34), so
/// the plan never says that the conversations are left out, only that the
/// query asks for it and how to check.
pub fn copilot_warning(query: &str) -> Option<String> {
    copilot_warning_in(query, false)
}

/// `copilot_warning` for a plan whose run downloads no content part
/// (`Report::report_only`): Purview still collects the
/// conversations into the export, and only a later explicit `purview
/// download` would bring them to this computer.
pub fn copilot_warning_in(query: &str, report_only: bool) -> Option<String> {
    let (treat, downloads) = if report_only {
        (
            "as collecting them, for a later explicit 'purview download' to bring",
            "Purview collects them into the export, and a later explicit 'purview download' \
             brings them",
        )
    } else {
        ("as downloading them", "an export downloads them")
    };
    copilot_warning_with(query, "an export", treat, downloads)
}

/// `copilot_warning` for `review-set add`: Purview copies the
/// conversations into the review set, from which no item can be removed
/// (Docs).
pub fn copilot_warning_review_set(query: &str) -> Option<String> {
    copilot_warning_with(
        query,
        "an add",
        "as copying them into the review set",
        "Purview copies them into the review set, from which they cannot be removed",
    )
}

/// The Copilot warning with the plan's own words for what happens to the
/// conversations: `subject` and `treat` in "treat <subject> of a search …
/// <treat>", and `downloads` as a clause.
fn copilot_warning_with(
    query: &str,
    subject: &str,
    treat: &str,
    downloads: &str,
) -> Option<String> {
    let node = crate::kql::parser::parse(query).ok()?;
    match CopilotAsk::of(&node) {
        CopilotAsk::Nothing => {
            return Some(
                "the query asks for Microsoft 365 Copilot conversations only, by item class, \
                 and also leaves them out (by item class, or by leaving out Teams items): \
                 it is expected to match nothing"
                    .to_owned(),
            )
        }
        CopilotAsk::Exclude => {
            return Some(format!(
                "the query asks Purview to leave out Microsoft 365 Copilot conversations by \
                 item class (NOT itemclass:IPM.SkypeTeams.Message.Copilot*); this is \
                 documented but not yet observed to take effect, so check the Item class \
                 column of an item report before relying on it (copilotItems in an export's \
                 result counts the same column, and is 0 too when the report has no such \
                 column); until it is observed, treat {subject} of a search that can match \
                 Teams messages {treat}, and Teams context is not filtered by \
                 the query"
            ))
        }
        CopilotAsk::Only => {
            return Some(format!(
                "the query asks Purview for Microsoft 365 Copilot conversations only (a \
                 person's prompts and Copilot's answers), by item class \
                 (itemclass:IPM.SkypeTeams.Message.Copilot*); this is documented but not yet \
                 observed to take effect; {downloads}, and parse items, parse \
                 profile, export index and export read leave these items out unless \
                 --include-copilot is given"
            ))
        }
        CopilotAsk::Unrestricted => {}
    }
    (!crate::kql::parser::excludes_teams(&node)).then(|| {
        format!(
            "a search that can match Teams messages also finds Microsoft 365 Copilot \
             conversations (a person's prompts and Copilot's answers, Item class \
             IPM.SkypeTeams.Message.Copilot.*); parse items, parse profile, export index and \
             export read leave them out unless --include-copilot is given, but {downloads}"
        )
    })
}

/// The plan warning of an estimate whose query ORs several text terms: an
/// estimate gives one total for the whole query, and its files hold no
/// count for each term (Observed, `docs/api-notes.md`), so a term that
/// brings most of the hits cannot be told from the total (#47). `None`
/// for a query with no such OR, or one that cannot be parsed (the guard
/// refuses those). Words, phrases and `subject:` values count as terms, and an OR
/// inside a NOT is left out, since it removes hits.
pub fn or_terms_warning(query: &str) -> Option<String> {
    use crate::kql::lexer::Restriction;
    use crate::kql::parser::{LeafKind, Node};
    fn has_text(node: &Node) -> bool {
        match node {
            Node::Leaf(leaf) => matches!(
                leaf.kind,
                LeafKind::Word(_)
                    | LeafKind::Phrase(_)
                    | LeafKind::Restriction(Restriction::Subject { .. })
            ),
            Node::Not { .. } => false,
            Node::Group { inner, .. } => has_text(inner),
            Node::And(children)
            | Node::Or(children)
            | Node::Near {
                operands: children, ..
            } => children.iter().any(has_text),
        }
    }
    // The alternatives with text of the OR at `node`, an OR in brackets
    // inside it counted by its own alternatives: `(a OR b) OR c` is three.
    fn alternatives(node: &Node) -> usize {
        match node {
            Node::Group { inner, .. } => alternatives(inner),
            Node::Or(children) => children.iter().map(alternatives).sum(),
            other => usize::from(has_text(other)),
        }
    }
    // The most alternatives that any one OR of the query has.
    fn widest(node: &Node) -> usize {
        match node {
            // A NEAR pair holds two operands and no OR.
            Node::Leaf(_) | Node::Not { .. } | Node::Near { .. } => 0,
            Node::Group { inner, .. } => widest(inner),
            Node::And(children) => children.iter().map(widest).max().unwrap_or(0),
            Node::Or(children) => children
                .iter()
                .map(widest)
                .max()
                .unwrap_or(0)
                .max(alternatives(node)),
        }
    }
    let node = crate::kql::parser::parse(query).ok()?;
    let terms = widest(&node);
    (terms >= 2).then(|| or_terms_text(terms))
}

/// The text of `or_terms_warning` for an OR of `terms` alternatives. It
/// holds no word of the query, which is tenant text.
fn or_terms_text(terms: usize) -> String {
    format!(
        "the query ORs {terms} terms or groups of terms: the estimate gives one total for the \
         whole query and no count for each, so which of them brings the hits cannot be read \
         from it. To test one, estimate a search whose query keeps the rest of this one and \
         holds that alternative alone"
    )
}

/// The plan warning for a search with OneDrive or site sources whose query
/// restricts by an address property: documents have authors, not
/// participants, so such a restriction may leave them out (Assumption).
pub fn documents_warning(list: &IntendedList, query: &str) -> Option<String> {
    let documents = list
        .sources()
        .iter()
        .any(|source| matches!(source, Intended::Site { .. } | Intended::OneDrive { .. }));
    let restricted = crate::kql::parser::parse(query)
        .is_ok_and(|node| crate::kql::parser::has_address_restriction(&node));
    (documents && restricted).then(|| {
        "the query restricts by participants:, from:, to:, cc: or bcc:, which may leave out the \
         documents of the OneDrives and sites: documents have authors, not participants (not yet \
         observed)"
            .to_owned()
    })
}

/// After an estimate of a named search, the warnings from comparing its
/// Locations rows with the intended list (`docs/SPEC.md` section 6.4):
/// the distinct `Site` and `OneDriveSite` locations against the sites and
/// OneDrives listed, and whether any mailbox location appears. Subtypes are
/// Observed (PR 7.0), and one named mailbox with no hits was listed
/// (Observed, PR 7.1); which column identifies each source is not, so a
/// difference is reported, never treated as a failure.
pub fn location_warnings(
    list: &IntendedList,
    rows: &[crate::report::estimate::LocationRow],
) -> Vec<String> {
    let distinct = |wanted: &dyn Fn(&str) -> bool| {
        let mut seen: Vec<&str> = rows
            .iter()
            .filter(|row| row.sub_type.as_deref().is_some_and(wanted))
            .map(|row| row.location.as_str())
            .collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    };
    let intended = |kind: &str| list.sources().iter().filter(|s| s.kind() == kind).count();
    let mut warnings = Vec::new();
    for (subtype, kind, noun) in [
        ("Site", "site", "sites"),
        ("OneDriveSite", "onedrive", "OneDrives"),
    ] {
        let found = distinct(&|sub: &str| sub.eq_ignore_ascii_case(subtype));
        let wanted = intended(kind);
        if found != wanted {
            warnings.push(format!(
                "the estimate's Locations list {found} location{} of subtype {subtype}, where \
                 the intended list has {wanted} {noun}; check the search with 'purview search \
                 get'",
                if found == 1 { "" } else { "s" }
            ));
        }
    }
    let mailboxes = distinct(&|sub: &str| sub.to_ascii_lowercase().contains("mailbox"));
    if mailboxes == 0 && intended("mailbox") + intended("team") > 0 {
        warnings.push(
            "the estimate's Locations list no mailbox location, where the intended list has a \
             mailbox (a named mailbox with no hits was still listed when this was observed)"
                .to_owned(),
        );
    }
    warnings
}

/// What a search over every mailbox leaves out of Teams: posts in standard
/// channels are kept in the team's group mailbox (Docs), which was not among
/// such a search's locations and whose known posts it missed (Observed,
/// #80), so such a search does not find them (Derived). In field checks
/// (Observed, #89), such a search missed a shared-channel post and a new
/// private-channel post, and returned an older private-channel post only
/// from some people's mailboxes, while a search of the group mailbox of the
/// team that hosts the channel found each.
/// The plan warnings and the summaries of `parse profile` and `export read`
/// say it.
pub const CHANNEL_GAP: &str = "a search over every mailbox does not search posts in standard \
     Teams channels, which are kept in each team's group mailbox; in field checks it also \
     missed a shared-channel post and a new private-channel post, and returned an older \
     private-channel post only from some people's mailboxes, while --team of the team that \
     hosts the channel found each";

/// The plan warning for a query that can match Teams messages. A search
/// over every mailbox does not search standard-channel posts
/// (`CHANNEL_GAP`); a named search searches the group mailboxes of the
/// teams it names, where `--team` of the host team found a post of each
/// kind of channel (Observed, #89; Derived in general), and a named
/// person's mailbox may hold copies of older private-channel posts
/// (Observed: a search over every mailbox returned an older post from
/// several people's mailboxes, and a new post from none, #89). `None` for a query that excludes Teams, or
/// one that cannot be parsed (the guard refuses those).
pub fn channel_warning(query: &str, list: Option<&IntendedList>) -> Option<String> {
    let node = crate::kql::parser::parse(query).ok()?;
    if crate::kql::parser::excludes_teams(&node) {
        return None;
    }
    let has = |team: bool| {
        list.is_some_and(|list| {
            list.sources().iter().any(|source| match source {
                Intended::Team { .. } => team,
                Intended::Mailbox { .. } => !team,
                _ => false,
            })
        })
    };
    let coverage = match (list.is_some(), has(true), has(false)) {
        (false, ..) => format!("one-to-one and group chats are searched, but {CHANNEL_GAP}"),
        (true, true, true) => "channel posts are searched in the group mailboxes of the \
             named teams (for a shared channel, name the team that hosts it), and one-to-one and \
             group chats only in the named people's mailboxes, which may also hold copies of \
             older private-channel posts"
            .to_owned(),
        (true, true, false) => "channel posts are searched only in the group mailboxes of the \
             named teams (for a shared channel, name the team that hosts it); this search names \
             no person, so no one-to-one or group chats are searched"
            .to_owned(),
        (true, false, _) => "this search names no team, so no team's group mailbox is searched: \
             no posts in standard Teams channels are found, and in field checks neither were a \
             shared-channel post or a new private-channel post (name the team that hosts the \
             channel with --team); one-to-one and group chats are searched only in the named \
             people's mailboxes, which may also hold copies of older private-channel posts"
            .to_owned(),
    };
    Some(format!("this query can match Teams messages: {coverage}"))
}

/// A search that passed the action preflight.
#[derive(Debug, Clone)]
pub struct Checked {
    pub case: CaseId,
    pub search: SearchRef,
    /// The search's `contentQuery`, which the guard checked.
    pub query: String,
    /// Whether the guard found it narrowed; `false` means the override
    /// let it through.
    pub narrowed: bool,
    /// The words that narrowed it only by not being common English words.
    pub uncommon: Vec<String>,
    /// For a search over named sources, the intended list its additional
    /// sources were shown to equal; `None` for a tenant-wide search.
    pub sources: Option<IntendedList>,
    /// Whether the case and the search were matched by their display
    /// names, which the plan's preflight says.
    pub case_by_name: bool,
    pub search_by_name: bool,
}

impl Checked {
    /// Whether the guard's generic-term rule let the query through only
    /// because `--allow-generic` overrode it: never on a named search.
    pub fn overridden(&self) -> bool {
        !self.narrowed && self.sources.is_none()
    }

    /// What an action runs the search over, for its effects.
    pub fn scope_text(&self) -> String {
        match &self.sources {
            None => "every mailbox in the tenant".to_owned(),
            Some(list) => format!(
                "only the named sources of its intended list ({})",
                list.summary()
            ),
        }
    }

    /// The plan's preflight lines for the scope and the sources.
    pub fn scope_lines(&self) -> Vec<Value> {
        let mut lines = Vec::new();
        if self.case_by_name {
            lines.push(matched_line("case", self.case));
        }
        if self.search_by_name {
            lines.push(matched_line("search", self.search.id));
        }
        lines.push(Value::String(format!(
            "search {}: dataSourceScopes {ALL_TENANT_MAILBOXES}",
            self.search.id
        )));
        match &self.sources {
            None => lines.push(Value::String(
                "sources: the custodian, non-custodial and additional source lists are empty"
                    .into(),
            )),
            Some(list) => {
                lines.push(Value::String(format!(
                    "sources: the custodian and non-custodial lists are empty, and the additional \
                     sources, read to the end, equal the intended list in the description: {}",
                    list.summary()
                )));
                lines.extend(
                    (0..list.sources().len()).map(|index| super::named_source_line(list, index)),
                );
            }
        }
        lines
    }

    /// The plan's guard line.
    pub fn guard_line(&self) -> String {
        match (self.narrowed, self.sources.is_some()) {
            (true, _) => "guard: the query is narrowed".into(),
            (false, true) => "guard: a search over named sources, so the generic-term rule does \
                              not apply; parse errors and web addresses are still refused"
                .into(),
            (false, false) => {
                "guard: the query is not narrowed; overridden with --allow-generic".into()
            }
        }
    }

    /// The warnings a named search adds to an action's plan.
    pub fn sources_warnings(&self) -> Vec<String> {
        self.sources
            .as_ref()
            .and_then(|list| documents_warning(list, &self.query))
            .into_iter()
            .collect()
    }
}

/// The source lists of a search with sources, checked against the
/// intended list in its description (`docs/SPEC.md` section 6.4): `None`
/// for a tenant-wide search, the list for a named one whose additional
/// sources equal it, and `SourcesUnverified` for anything else.
fn named_sources(search: &SearchRef, additional: &[Value]) -> Result<Option<IntendedList>> {
    let unverified = |what: String| {
        PurviewError::SourcesUnverified(format!("search {} {what}; nothing was sent", search.id))
    };
    // A description that is absent or not a string cannot show whether it
    // holds a list, and only the list tells a search whose sources never
    // landed from a tenant-wide one. `null` reads as no description.
    match search.record.raw.get("description") {
        Some(Value::String(_) | Value::Null) => {}
        _ => {
            return Err(unverified(
                "has no readable description in Graph's answer, so whether it holds an \
                 intended list of sources cannot be checked"
                    .into(),
            ))
        }
    }
    match crate::sources::find(search.record.description.as_deref()) {
        crate::sources::Found::None if additional.is_empty() => Ok(None),
        crate::sources::Found::None => Err(PurviewError::SearchHasSources(format!(
            "search {} has {} additional source{} and no intended list of sources in its \
             description, so what it covers cannot be checked; an action runs only on a search \
             over every tenant mailbox with no sources, or on one whose sources equal the list \
             'search create' wrote; nothing was sent",
            search.id,
            additional.len(),
            if additional.len() == 1 { "" } else { "s" }
        ))),
        crate::sources::Found::Malformed => Err(unverified(
            "has an intended list of sources in its description that is not of the tool's form \
             (or names no mailbox)"
                .into(),
        )),
        crate::sources::Found::One(_) if additional.is_empty() => Err(unverified(
            "has an intended list of sources in its description but no sources, so they never \
             landed and the search covers every mailbox"
                .into(),
        )),
        crate::sources::Found::One(list) => {
            let problems = crate::sources::differences(&list, additional);
            if problems.is_empty() {
                Ok(Some(list))
            } else {
                Err(unverified(format!(
                    "has sources that differ from the intended list in its description: {}. \
                     'purview search get' shows them; 'purview search source add' adds a missing \
                     one",
                    problems.join("; ")
                )))
            }
        }
    }
}

/// Steps 1 to 4 of section 6.4: the search by id or unique name, read by
/// its id; `dataSourceScopes` exactly `allTenantMailboxes`; the three
/// source lists empty, each read to its last page; and the guard on its
/// current query.
pub async fn check_search(
    graph: &GraphClient,
    case: &CaseKey,
    search: &SearchKey,
    guard: &GuardConfig,
    override_reason: Option<&str>,
    log: &mut (dyn Write + Send),
) -> Result<Checked> {
    // A match by name writes no notice, which a later failure under
    // `--json` would leave on stderr; the plan's preflight says it
    // instead (`scope_lines`).
    let case_by_name = matches!(case, CaseKey::Name(_));
    let search_by_name = matches!(search, SearchKey::Name(_));
    let (case, _) = case_id_quietly(graph, case, log).await?;
    let search = resolve_search_quietly(graph, case, search, log).await?;
    match search.record.data_source_scopes.as_deref() {
        Some(ALL_TENANT_MAILBOXES) => {}
        None => {
            return Err(PurviewError::ScopeUnverified(format!(
                "search {} has no dataSourceScopes, so it cannot be shown to cover every tenant \
                 mailbox and nothing else; nothing was sent",
                search.id
            )))
        }
        // The scope is Graph's text and is not repeated.
        Some(_) => {
            return Err(PurviewError::ScopeNotAllowed(format!(
                "search {} has a dataSourceScopes other than {ALL_TENANT_MAILBOXES}, and an action \
                 runs only on a search with that scope, over every tenant mailbox or over the \
                 named sources of its intended list; nothing was sent",
                search.id
            )))
        }
    }
    let mut additional = Vec::new();
    for (sources, name) in SOURCES {
        let items = graph
            .list(
                &ReadRoute::SearchSources(case, search.id, sources),
                &Query::new(),
                log,
            )
            .await
            .and_then(|listing| listing.complete())
            .map_err(|error| {
                let (code, status) = error.metadata();
                PurviewError::ScopeUnverified(format!(
                    "the {name} sources of search {} could not be read to their end ({code}{}), \
                     so the search cannot be shown to have none; nothing was sent",
                    search.id,
                    if status == 0 {
                        String::new()
                    } else {
                        format!(", HTTP {status}")
                    }
                ))
            })?;
        // Additional sources are checked against the intended list below.
        if sources == SearchSources::Additional {
            additional = items;
            continue;
        }
        if !items.is_empty() {
            return Err(PurviewError::SearchHasSources(format!(
                "search {} has {} {name} source{}, which an action would also collect from; an \
                 action runs only on a search with no custodian or non-custodial sources; nothing \
                 was sent",
                search.id,
                items.len(),
                if items.len() == 1 { "" } else { "s" }
            )));
        }
    }
    let Some(query) = search
        .record
        .content_query
        .clone()
        .filter(|query| !query.trim().is_empty())
    else {
        return Err(PurviewError::message(format!(
            "search {} has no query, so the guard cannot check it; nothing was sent",
            search.id
        )));
    };
    // A search with sources that fails the check is refused before the
    // guard runs (`docs/SPEC.md` section 6.3).
    let sources = named_sources(&search, &additional)?;
    let allow = match (override_reason, &sources) {
        (_, Some(_)) => Override::Named,
        (Some(reason), None) => Override::AllowGeneric { reason },
        (None, None) => Override::None,
    };
    let analysis = enforce(&query, guard, allow)
        .map_err(|error| error.context(format!("the query of search {}", search.id)))?;
    Ok(Checked {
        case,
        search,
        query,
        narrowed: analysis.narrowed,
        uncommon: analysis.uncommon_words(),
        sources,
        case_by_name,
        search_by_name,
    })
}

/// An operation that may be a duplicate of the one an action would start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub id: String,
    pub status: String,
    pub created: Option<DateTime<Utc>>,
}

impl Active {
    /// `<id> (<status>, created <time>)`.
    pub fn describe(&self) -> String {
        format!(
            "{} ({}, created {})",
            self.id,
            self.status,
            self.created
                .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
                .unwrap_or_else(|| "?".into())
        )
    }
}

/// The case's operations with one of `actions` (`estimateStatistics`, or
/// `EXPORT_ACTIONS` for reports and exports) that are not known to be
/// finished, read to the last page; an entry whose action or status cannot
/// be read is kept, since it cannot be ruled out. `$expand=search` is
/// refused (Observed), so they cannot be narrowed to the search.
pub async fn active_operations(
    graph: &GraphClient,
    case: CaseId,
    actions: &[&str],
    log: &mut (dyn Write + Send),
) -> Result<Vec<Active>> {
    let (active, _) = list_operations(graph, case, actions, log).await?;
    Ok(active)
}

/// `active_operations`, and the ids of every operation listed.
pub async fn list_operations(
    graph: &GraphClient,
    case: CaseId,
    actions: &[&str],
    log: &mut (dyn Write + Send),
) -> Result<(Vec<Active>, Vec<String>)> {
    let items = graph
        .list(&ReadRoute::Operations(case), &Query::new(), log)
        .await?
        .complete()
        .map_err(|error| error.context("listing the case's operations"))?;
    let listed = listed_ids(&items);
    let active = active_among(items, actions)
        .into_iter()
        .map(|(active, _)| active)
        .collect();
    Ok((active, listed))
}

/// The ids of an operation list's entries, as Graph gave them.
pub fn listed_ids(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .filter_map(|item| item.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect()
}

/// As `active_operations`, by the rule `active_unless` takes.
async fn active_operations_unless(
    graph: &GraphClient,
    case: CaseId,
    other: &(dyn Fn(&OperationRecord) -> bool + Sync),
    log: &mut (dyn Write + Send),
) -> Result<Vec<Active>> {
    let items = graph
        .list(&ReadRoute::Operations(case), &Query::new(), log)
        .await?
        .complete()
        .map_err(|error| error.context("listing the case's operations"))?;
    Ok(active_unless(items, other)
        .into_iter()
        .map(|(active, _)| active)
        .collect())
}

/// The entries of a case's whole operation list that `active_operations`
/// keeps, each with the list's record of it: `None` for an entry that
/// cannot be read, which no action is ruled out for. A caller that looks
/// at more than one action tells them apart by the record.
pub fn active_among(items: Vec<Value>, actions: &[&str]) -> Vec<(Active, Option<OperationRecord>)> {
    active_unless(items, |record| {
        action_is(record, |found| !actions.contains(&found))
    })
}

/// Whether `record` gives an action, trimmed and not empty, that `rule`
/// holds for: an entry with no readable action is of no known action.
pub fn action_is(record: &OperationRecord, rule: impl Fn(&str) -> bool) -> bool {
    record
        .action
        .as_deref()
        .map(str::trim)
        .is_some_and(|found| !found.is_empty() && rule(found))
}

/// As `active_among`, with the caller's own rule for which entry is ruled
/// out: `other` is asked about each entry that can be read, and says
/// whether it is known to be one the caller does not look for.
pub fn active_unless(
    items: Vec<Value>,
    other: impl Fn(&OperationRecord) -> bool,
) -> Vec<(Active, Option<OperationRecord>)> {
    let mut active = Vec::new();
    for item in items {
        // An entry that cannot be read could be an unfinished estimate,
        // so it counts as one that may be a duplicate.
        let Some(record) = OperationRecord::from_value(item) else {
            active.push((
                Active {
                    id: "?".into(),
                    status: "unreadable".into(),
                    created: None,
                },
                None,
            ));
            continue;
        };
        // Only an entry known to be another kind, or known to be finished,
        // is ruled out.
        if other(&record) || record.status.is_known_finished() {
            continue;
        }
        // Ids are checked: anything else is Graph's text.
        let id = record
            .id
            .as_deref()
            .and_then(OperationId::parse)
            .map(|id| id.to_string())
            .unwrap_or_else(|| "?".into());
        let status = match &record.status {
            OperationStatus::NotStarted | OperationStatus::Running => {
                record.status.as_str().to_owned()
            }
            _ => "unknown status".to_owned(),
        };
        active.push((
            Active {
                id,
                status,
                created: record.created_date_time,
            },
            Some(record),
        ));
    }
    active
}

impl Active {
    /// Whether the entry is an operation that can be seen to finish: one
    /// with a valid id and a status read as not started or running. Any
    /// other entry may never leave the list, so waiting for it would only
    /// reach the deadline.
    pub fn waitable(&self) -> bool {
        self.id != "?" && matches!(self.status.as_str(), "notStarted" | "running")
    }
}

/// How the wait of `--after-running` ended.
pub enum Waited {
    /// Nothing to wait for (an empty list), or entries that cannot be
    /// waited for, which then block the plan as without the flag. The
    /// list is the one read, so that the plan is made from it and not
    /// from a later read that could differ.
    Clear(Vec<Active>),
    /// Operations were waited for and have finished; what was read before
    /// the wait may be out of date.
    Finished,
    /// The deadline or Ctrl-C came first: nothing is sent.
    Stopped(Box<crate::safety::Planned>),
}

/// The stop of an `--after-running` wait: exit 5 at the deadline
/// (`WaitTimeout`), 130 on Ctrl-C, nothing sent. `ids` are the operations
/// last seen unfinished; the commands that wait for them name the
/// account, as every resume command does.
pub fn stopped_wait(
    account: &str,
    case: CaseId,
    noun: &str,
    interrupted: bool,
    waited: std::time::Duration,
    ids: &[String],
) -> crate::safety::Planned {
    let account = super::operation::shell_word(account);
    let (exit_code, code, what) = if interrupted {
        (130, "Interrupted", "interrupted")
    } else {
        (5, "WaitTimeout", "stopped waiting")
    };
    let resume: Vec<String> = ids
        .iter()
        .map(|id| format!("purview --account={account} operation get {case} {id} --wait"))
        .collect();
    let found = if ids.is_empty() {
        format!("for the unfinished {noun}s of case {case}")
    } else {
        format!(
            "for {} unfinished {noun}{} of case {case}",
            ids.len(),
            if ids.len() == 1 { "" } else { "s" },
        )
    };
    let next = if resume.is_empty() {
        "Run the command again".to_owned()
    } else {
        format!(
            "Wait with: {} ; then run the command again",
            resume.join(" ; ")
        )
    };
    let message = format!(
        "{what} after {} {found}; nothing was sent. {next}",
        crate::poll::elapsed_text(waited),
    );
    crate::safety::Planned::Stopped {
        exit_code,
        document: serde_json::json!({
            "caseId": case.to_string(),
            "waitingFor": ids,
            "elapsedSeconds": waited.as_secs(),
            "resume": resume,
            "error": {"code": code, "status": 0, "message": message},
        }),
        message,
    }
}

/// `read` under the deadline and Ctrl-C of an `--after-running` wait:
/// `Err(true)` when interrupted, `Err(false)` when `deadline` (on the
/// clock's `elapsed`) passes first or has passed when the read ends.
pub async fn bounded<T>(
    interrupt: &dyn crate::env::Interrupt,
    clock: &dyn crate::env::Clock,
    deadline: std::time::Duration,
    read: impl std::future::Future<Output = T>,
) -> std::result::Result<T, bool> {
    let Some(remaining) = deadline
        .checked_sub(clock.elapsed())
        .filter(|left| !left.is_zero())
    else {
        return Err(false);
    };
    let read = tokio::select! {
        biased;
        () = interrupt.wait() => return Err(true),
        read = tokio::time::timeout(remaining, read) => read,
    };
    match read {
        Ok(value) if clock.elapsed() < deadline => Ok(value),
        _ => Err(false),
    }
}

/// `--after-running` (#48): waits until the case has no unfinished
/// operation with one of `actions`, listing its operations at the
/// interval of `timing` until `started` plus its timeout, the one
/// `--wait-timeout` gives the wait for the command's own operation.
/// `started` is the clock's `elapsed` when the command began to wait, so
/// that one deadline covers every call a command makes. Nothing is sent
/// while it waits or when it stops: the deadline is exit 5
/// (`WaitTimeout`), Ctrl-C exit 130, and a list read that ends after
/// either does not count, whatever it says, a failed one included. `noun`
/// names the kind of operation, in the singular. Progress goes to a
/// terminal only, as for an operation wait.
pub async fn wait_for_active(
    preflight: &mut crate::safety::Preflight<'_>,
    case: CaseId,
    actions: &[&str],
    noun: &str,
    timing: crate::poll::Timing,
    started: std::time::Duration,
) -> Result<Waited> {
    let other =
        |record: &OperationRecord| action_is(record, |found: &str| !actions.contains(&found));
    wait_for_active_unless(
        preflight,
        case,
        &other,
        WaitText {
            none_left: &format!("no {noun} of case {case} is unfinished"),
            next: "reading the search again",
            noun,
        },
        timing,
        started,
    )
    .await
}

/// The words of an `--after-running` wait: the kind of operation, in the
/// singular, and the two parts of the progress line that ends the wait.
#[derive(Clone, Copy)]
pub struct WaitText<'a> {
    pub none_left: &'a str,
    pub next: &'a str,
    pub noun: &'a str,
}

/// As `wait_for_active`, with the caller's own rule for which entry is
/// ruled out (`active_unless`), so that a command waits for exactly the
/// entries its plan would block on, and, for the progress line that ends
/// the wait, `none_left` (what is no longer unfinished, which is not every
/// operation of the noun's kind when the rule leaves some out) and `next`
/// (what the command does then).
pub async fn wait_for_active_unless(
    preflight: &mut crate::safety::Preflight<'_>,
    case: CaseId,
    other: &(dyn Fn(&OperationRecord) -> bool + Sync),
    text: WaitText<'_>,
    timing: crate::poll::Timing,
    started: std::time::Duration,
) -> Result<Waited> {
    let WaitText {
        none_left,
        next,
        noun,
    } = text;
    let deadline = started + timing.timeout;
    let show_progress = preflight.stderr_is_terminal && !preflight.verbose;
    let (interrupt, clock) = (preflight.interrupt, preflight.clock);
    let email = preflight.account.email.clone();
    // The operations last seen unfinished, for the document of a stop.
    let mut last: Vec<String> = Vec::new();
    let stopped = |interrupted: bool, ids: &[String]| {
        let waited = clock.elapsed().saturating_sub(started);
        Waited::Stopped(Box::new(stopped_wait(
            &email,
            case,
            noun,
            interrupted,
            waited,
            ids,
        )))
    };
    loop {
        let read = bounded(
            interrupt,
            clock,
            deadline,
            active_operations_unless(preflight.graph, case, other, preflight.log),
        )
        .await;
        let active = match read {
            Err(interrupted) => return Ok(stopped(interrupted, &last)),
            Ok(read) => read.map_err(|error| {
                if last.is_empty() {
                    error
                } else {
                    error.context(format!(
                        "waiting for the unfinished operations of case {case}; nothing was sent"
                    ))
                }
            })?,
        };
        let waited = clock.elapsed().saturating_sub(started);
        if active.is_empty() {
            if last.is_empty() {
                return Ok(Waited::Clear(active));
            }
            if show_progress {
                let _ = writeln!(
                    preflight.log,
                    "{none_left} after {}; {next}",
                    crate::poll::elapsed_text(waited)
                );
            }
            return Ok(Waited::Finished);
        }
        // The plan is then blocked, and its error names the entry.
        if !active.iter().all(Active::waitable) {
            return Ok(Waited::Clear(active));
        }
        last = active
            .iter()
            .map(|operation| operation.id.clone())
            .collect();
        if show_progress {
            let _ = writeln!(
                preflight.log,
                "waiting for {} unfinished {noun}{} of case {case}: {} · {}",
                active.len(),
                if active.len() == 1 { "" } else { "s" },
                active
                    .iter()
                    .map(Active::describe)
                    .collect::<Vec<_>>()
                    .join("; "),
                crate::poll::elapsed_text(waited)
            );
        }
        let interval = timing
            .interval
            .unwrap_or_else(|| crate::poll::scheduled_interval(waited));
        let Some(remaining) = deadline
            .checked_sub(clock.elapsed())
            .filter(|left| !left.is_zero())
        else {
            return Ok(stopped(false, &last));
        };
        tokio::select! {
            biased;
            () = interrupt.wait() => return Ok(stopped(true, &last)),
            () = clock.sleep(interval.min(remaining)) => {}
        }
    }
}

/// The operations with one of `actions` that the signed-in account may
/// have started at or after `since`, for reconciliation (`docs/SPEC.md`
/// section 6.7): by `createdBy` when the record has it, else every one
/// created since then. Pages read before a failure are kept.
pub async fn started_since(
    graph: &GraphClient,
    case: CaseId,
    actions: &[&str],
    since: DateTime<Utc>,
    account: &crate::config::AccountRecord,
    log: &mut (dyn Write + Send),
) -> Result<(Vec<Active>, bool, Option<PurviewError>)> {
    let (listing, failure) = graph
        .list_partial(&ReadRoute::Operations(case), &Query::new(), log)
        .await?;
    let incomplete = failure.is_some() || listing.stopped.is_some();
    let mut found = Vec::new();
    for item in listing.items {
        let Some(record) = OperationRecord::from_value(item) else {
            continue;
        };
        if !record
            .action
            .as_deref()
            .is_some_and(|found| actions.contains(&found))
            || record
                .created_date_time
                .is_none_or(|created| created < since)
        {
            continue;
        }
        if let Some(creator) = record.created_by.as_ref() {
            if !created_by(creator, account) {
                continue;
            }
        }
        found.push(Active {
            id: record
                .id
                .as_deref()
                .and_then(OperationId::parse)
                .map(|id| id.to_string())
                .unwrap_or_else(|| "?".into()),
            // Only a status Graph documents is repeated: anything else is
            // Graph's text.
            status: match &record.status {
                OperationStatus::Missing => "?".to_owned(),
                OperationStatus::Other(_) => "unknown status".to_owned(),
                known => known.as_str().to_owned(),
            },
            created: record.created_date_time,
        });
    }
    Ok((found, incomplete, failure))
}

/// Whether `creator` (a `createdBy` identity set) is the account: by user
/// id, else by user principal name, ignoring case. A set with neither is
/// taken as a match, since it cannot be ruled out.
fn created_by(creator: &Value, account: &crate::config::AccountRecord) -> bool {
    use crate::model::wire::identity;
    if let Some(id) = identity::user_id(creator) {
        return !account.oid.is_empty() && id.eq_ignore_ascii_case(&account.oid);
    }
    match identity::upn(creator) {
        Some(upn) => {
            let stored = account
                .upn
                .as_deref()
                .filter(|upn| !upn.is_empty())
                .unwrap_or(&account.email);
            upn.eq_ignore_ascii_case(stored)
        }
        None => true,
    }
}

/// What an action sent, for the part of its run after the one `POST`: the
/// 202 and its `Location` header, the wait, the check that the operation
/// is of the action sent, the download and the collection check
/// (`docs/SPEC.md` section 3.5).
pub struct ActionRun {
    /// `estimate` or `report`, for messages.
    pub label: &'static str,
    /// `an estimate` or `an item report`.
    pub noun: &'static str,
    /// The operation's `action`: `estimateStatistics`, `exportReport`,
    /// `exportResult` or `addToReviewSet`.
    pub action: &'static str,
    /// What the evidence file is read as; `None` for an add to a review
    /// set, whose files are downloaded and listed, never read, since no
    /// report parser is known to apply to them (`docs/SPEC.md` section
    /// 3.5, "Evidence").
    pub evidence_of: Option<EvidenceOf>,
    /// The weaker operation check of an add to a review set, and what it
    /// sent (`docs/SPEC.md` section 3.5, "Sending and after").
    pub add: Option<super::review_set_write::AddCheck>,
    /// The operation check of a review set's export, and what it sent
    /// (`docs/SPEC.md` section 3.5, "The operation"). Its report files are
    /// downloaded and listed, never read, and no content part is fetched.
    pub set_export: Option<super::review_set_export::ExportCheck>,
    /// The ids of the case's operations as listed in the checks after
    /// approval, when the command listed them: an operation that existed
    /// before the request was sent is never the one the request started.
    pub existed: Vec<String>,
    /// The `exportFormat` an export sent, which its operation must have.
    pub export_format: Option<ExportFormat>,
    /// The options an export of partially indexed items sent, which its
    /// operation must echo; `None` for every other run.
    pub export_echo: Option<ExportEcho>,
    /// The command that lists the operation, after the case id.
    pub list_hint: &'static str,
    pub no_wait: bool,
    pub no_download: bool,
    pub timing: Timing,
    pub out: Option<PathBuf>,
    pub limits: Option<ReportLimits>,
    /// An export's check between its report part and its items parts;
    /// `None` for an estimate or item report.
    pub gate: Option<ItemsGate>,
}

/// The `exportCriteria`, `exportLocation` and `additionalOptions` that an
/// export of partially indexed items, or with one of `ExportExtras`, sent
/// (`docs/SPEC.md` sections 3.5 and 4.13), which the
/// finished operation must echo, each compared as a set through
/// `wire::option_set`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportEcho {
    pub criteria: &'static str,
    pub location: &'static str,
    pub additional: String,
}

/// What an export's operation echoes of the options sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Echo {
    /// Every value sent and nothing else, or the one value sent that Graph
    /// hides read back as `unknownFutureValue`, which can stand for nothing
    /// else.
    Verified,
    /// The criteria and location sent, and `additionalOptions` holding one
    /// `unknownFutureValue` in place of two or more values Graph hides
    /// without `Prefer: include-unknown-enum-members`: which of them the
    /// export ran with cannot be told, so its items parts are not
    /// downloaded.
    Unverified,
    /// The criteria and location sent, and any other `additionalOptions`
    /// (another set, absent, or not a string): its items parts are not
    /// downloaded.
    OptionsMismatch,
    /// Another `exportCriteria` or `exportLocation`, or one absent or not a
    /// string: not the export sent, so nothing is downloaded.
    Refused,
}

impl Echo {
    /// `optionsEcho` in the result.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Unverified => "unverified",
            Self::OptionsMismatch => "mismatch",
            Self::Refused => "refused",
        }
    }

    /// Why the items parts are withheld, for `ItemsNotDownloaded`.
    fn withheld(self) -> Option<&'static str> {
        match self {
            Self::Unverified => Some(
                "the export's additionalOptions read back without the values sent, such as \
                 includeReport, which Graph hides on a read, so which options it ran with is \
                 unverified",
            ),
            Self::OptionsMismatch => Some(
                "the export's additionalOptions read back are not the ones the tool sent, so \
                 which options it ran with is unverified",
            ),
            Self::Verified | Self::Refused => None,
        }
    }
}

/// The `additionalOptions` values that Graph returns on a read only with
/// `Prefer: include-unknown-enum-members`, which the tool does not send
/// (Docs, "ediscoverySearch: exportResult": the values from
/// `htmlTranscripts` on).
const UNKNOWN_ENUM_OPTIONS: [&str; 8] = [
    "htmlTranscripts",
    "advancedIndexing",
    "allItemsInFolder",
    "includeFolderAndPath",
    "condensePaths",
    "friendlyName",
    "splitSource",
    "includeReport",
];

/// Why a flagged export that did not succeed downloads its report part
/// only: its options were not checked.
const OPTIONS_NOT_CHECKED: &str =
    "the export did not succeed, so its options were not checked against those sent";

/// The sentinel Graph returns in place of such a value (Docs).
const UNKNOWN_FUTURE_VALUE: &str = "unknownFutureValue";

/// A string property of `raw` as a set, or `None` when it is absent or not
/// a string.
fn string_set(raw: &Value, key: &str) -> Option<std::collections::BTreeSet<String>> {
    match raw.get(key) {
        Some(value @ Value::String(_)) => crate::model::wire::option_set(Some(value)),
        _ => None,
    }
}

/// `optionsEcho` of an export read on its own, by `operation get`, with
/// nothing sent to compare it with: `null` unless its `exportCriteria`
/// includes `partiallyIndexed`; then `unverified` when its
/// `additionalOptions` holds `unknownFutureValue` or is not a string, else
/// `read`, the options shown being Graph's own (`docs/SPEC.md` section
/// 3.5).
pub fn recorded_echo(raw: &Value) -> Option<&'static str> {
    let criteria = string_set(raw, "exportCriteria")?;
    if !criteria.contains("partiallyIndexed") {
        return None;
    }
    Some(match string_set(raw, "additionalOptions") {
        Some(options) if !options.contains(UNKNOWN_FUTURE_VALUE) => "read",
        _ => "unverified",
    })
}

impl ExportEcho {
    /// What was sent, for a submitted or stopped run's document.
    pub fn sent(&self) -> Value {
        json!({
            "exportCriteria": self.criteria,
            "exportLocation": self.location,
            "additionalOptions": self.additional,
        })
    }

    /// How `raw`, an export operation, echoes what was sent. Its
    /// `exportCriteria` and `exportLocation` must be the sets sent, else
    /// `Refused`. Its `additionalOptions` is `Verified` when it is the set
    /// sent, or that set with its one value of `UNKNOWN_ENUM_OPTIONS`
    /// (always `includeReport`) replaced by `unknownFutureValue`, as Graph
    /// is documented to read it without the `Prefer` header (Docs), or left
    /// out, as the hand-written fixture `operation-exportresult-succeeded.json`
    /// echoes `teamsAndYammerConversations` alone (Derived from the fixture
    /// and the Docs; neither shape checked live). With two such values sent
    /// (`includeReport` and `advancedIndexing`, say), either shape cannot show
    /// whether both were applied: `Unverified`. Anything else is
    /// `OptionsMismatch`.
    pub fn check(&self, raw: &Value) -> Echo {
        let sent = |text: &str| crate::model::wire::option_set(Some(&json!(text)));
        let (Some(criteria), Some(location)) = (
            string_set(raw, "exportCriteria"),
            string_set(raw, "exportLocation"),
        ) else {
            return Echo::Refused;
        };
        if sent(self.criteria) != Some(criteria) || sent(self.location) != Some(location) {
            return Echo::Refused;
        }
        let Some(additional) = string_set(raw, "additionalOptions") else {
            return Echo::OptionsMismatch;
        };
        let sent = sent(&self.additional).unwrap_or_default();
        if additional == sent {
            return Echo::Verified;
        }
        let (hidden, mut masked): (Vec<String>, std::collections::BTreeSet<String>) = (
            sent.iter()
                .filter(|value| UNKNOWN_ENUM_OPTIONS.contains(&value.as_str()))
                .cloned()
                .collect(),
            sent.iter()
                .filter(|value| !UNKNOWN_ENUM_OPTIONS.contains(&value.as_str()))
                .cloned()
                .collect(),
        );
        let dropped = masked.clone();
        masked.insert(UNKNOWN_FUTURE_VALUE.to_owned());
        match hidden.len() {
            0 => Echo::OptionsMismatch,
            _ if additional != masked && additional != dropped => Echo::OptionsMismatch,
            1 => Echo::Verified,
            _ => Echo::Unverified,
        }
    }

    /// A stopped run's document with what was sent: in `sent` under JSON,
    /// else a line on stderr.
    pub fn stopped(
        &self,
        session: &mut crate::commands::Session<'_>,
        produced: Produced,
    ) -> Produced {
        if session.output.format == crate::output::OutputFormat::Json {
            let mut produced = produced;
            if let Some(Value::Object(document)) = produced.document.as_mut() {
                document.insert("sent".into(), self.sent());
            }
            return produced;
        }
        let _ = writeln!(
            session.env.stderr,
            "Sent: exportCriteria {}, exportLocation {}, additionalOptions {}; compare the \
             operation's own values with them",
            self.criteria, self.location, self.additional
        );
        produced
    }
}

/// What `export create` checks after downloading its report part and
/// before downloading its items parts (`docs/SPEC.md` section 3.5): the
/// items its report lists, and the items parts' total size. The plan shows
/// both limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemsGate {
    /// The most items the report may list; `None` when no limit could be
    /// set, so that the items parts are never downloaded.
    pub max_items: Option<u64>,
    /// Where `max_items` came from, or why there is none, for messages.
    pub source: String,
    /// `--max-size`.
    pub max_size: Option<u64>,
    /// Set only by `report_only_because`: no part beyond the report is downloaded,
    /// whatever the limits say.
    pub report_only: bool,
}

impl ItemsGate {
    /// The gate of a PST export with one of `ExportExtras`, or of an export
    /// whose `additionalOptions` could not be verified (`Echo::Unverified` or
    /// `Echo::OptionsMismatch`): the report part is downloaded and counted,
    /// and every other part is refused before any limit is looked at, so that
    /// neither the latest estimate nor the `volume` settings can open the
    /// second fetch.
    pub fn report_only_because(why: &str) -> Self {
        Self {
            max_items: None,
            source: why.to_owned(),
            max_size: None,
            report_only: true,
        }
    }

    /// The plan's preflight line.
    pub fn plan_line(&self) -> String {
        if self.report_only {
            return format!(
                "items download: none; the report part alone is downloaded and counted, because \
                 {}. The parts beyond the report are not downloaded: once the export has \
                 finished, 'purview download <case> <op>' fetches them",
                self.source
            );
        }
        let size = self.max_size.map_or(String::new(), |size| {
            format!(
                ", and the items parts total at most {} (--max-size)",
                size_text(size)
            )
        });
        match self.max_items {
            Some(items) => format!(
                "items download: after the report part, only if the export's report lists at \
                 most {} items ({}){size}",
                grouped(items),
                self.source
            ),
            None => format!(
                "items download: none; the report part alone is downloaded and counted, because \
                 {}. Pass --max-items to download the items",
                self.source
            ),
        }
    }

    /// Why the items parts are not to be downloaded, or `None` when they
    /// may be, as when there are none.
    fn refusal(&self, counted: &ExportCount) -> Option<String> {
        if counted.parts == 0 {
            return None;
        }
        if self.report_only {
            return Some(self.source.clone());
        }
        let Some(max_items) = self.max_items else {
            return Some(format!("no item limit is set: {}", self.source));
        };
        let Some(items) = counted.items else {
            return Some(format!(
                "the export's report could not be counted ({})",
                counted
                    .why
                    .as_deref()
                    .unwrap_or("no report part was downloaded")
            ));
        };
        if items > max_items {
            return Some(format!(
                "its report lists {} items, more than the {} allowed ({})",
                grouped(items),
                grouped(max_items),
                self.source
            ));
        }
        let max_size = self.max_size?;
        match counted.bytes {
            None => Some(
                "the operation does not give the size of every items part, so --max-size cannot \
                 be checked"
                    .into(),
            ),
            Some(bytes) if bytes > max_size => {
                let (shown, limit) = size_texts(bytes, max_size);
                Some(format!(
                    "its items parts total {shown}, more than --max-size ({limit})"
                ))
            }
            Some(_) => None,
        }
    }
}

/// The two fetches of an export as one: the first's files keep their
/// status (the second finds them again in the manifest), the second's are
/// added, and the second's reasons replace the first's, which it repeats.
fn merged(
    first: super::download::Fetched,
    second: super::download::Fetched,
) -> super::download::Fetched {
    let mut done = first.done;
    for file in second.done {
        if !done.iter().any(|kept| kept.server_name == file.server_name) {
            done.push(file);
        }
    }
    super::download::Fetched {
        done,
        reasons: second.reasons,
        unverified: second.unverified,
        interrupted: second.interrupted,
    }
}

/// Whether the zip at `path` names an items file (`Items_N_*.csv` or
/// `Items_N-*.csv`); `true` when it cannot be opened, so that doubt stops
/// the items download.
fn has_items_file(path: &std::path::Path, limits: ReportLimits) -> bool {
    match crate::zipread::ZipReader::open(path, limits.zip) {
        Ok(zip) => zip.names().iter().any(|name| {
            crate::report::items_file_number(name.rsplit('/').next().unwrap_or(name)).is_some()
        }),
        Err(_) => true,
    }
}

/// Whether every items part `record` names was downloaded.
fn items_parts_done(record: &OperationRecord, done: &[super::download::Done]) -> bool {
    record
        .detail()
        .map(|detail| detail.files().to_vec())
        .unwrap_or_default()
        .iter()
        .filter_map(|file| file.file_name.as_deref())
        .filter(|name| beyond_report(name))
        .all(|name| done.iter().any(|done| done.server_name == name))
}

/// Whether the second fetch, not the report part's, downloads a file
/// named `name`: every items part, and any other file that is not a
/// `Reports-` one, so that the limits cover all of them.
pub(crate) fn beyond_report(name: &str) -> bool {
    !name.is_empty() && !super::download::Keep::Reports.allows(name)
}

/// The `download` command that fetches an export's items parts, as the
/// signed-in account and into the directory `export create` used.
fn download_command(
    after: &After<'_>,
    case: CaseId,
    operation: &OperationId,
    out: &Option<PathBuf>,
) -> String {
    let account = super::operation::shell_word(&after.session.account.email);
    let out = out.as_ref().map_or(String::new(), |out| {
        let out = std::path::absolute(crate::config::normalise(out)).unwrap_or(out.clone());
        format!(
            " --out {}",
            super::operation::shell_word(&out.to_string_lossy())
        )
    });
    format!("purview --account={account} download {case} {operation}{out}")
}

/// The count line `export create` prints before its items parts, for
/// `operation get --check` on an export, which resumes one: the count to
/// show the requester before `download` fetches the items, since no limit
/// is checked on that path.
pub(crate) fn export_count_notice(
    record: &OperationRecord,
    done: &[super::download::Done],
    limits: ReportLimits,
    operation: &OperationId,
) -> String {
    let counted = ExportCount::of(record, done, limits);
    format!(
        "notice: {}; 'purview download' fetches the items parts with no limit, so show these \
         counts to the requester first",
        counted.line(operation)
    )
}

/// Why a downloaded file read by path is not trusted: it no longer has
/// the length and SHA-256 its download or comparison verified.
pub(crate) const CHANGED_AFTER_VERIFIED: &str = "a report part changed after it was verified";

/// A report part as verified: its path, length and SHA-256.
struct Verified<'a> {
    path: &'a std::path::Path,
    bytes: u64,
    sha256: &'a str,
}

/// An export's counts, read before its items parts are downloaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ExportCount {
    /// The rows of the report part's `Items_N_*.csv` files: one per
    /// exported file (Observed). The items gate compares these, since they
    /// measure the files to download.
    items: Option<u64>,
    /// Of those, Copilot conversations.
    copilot: u64,
    /// Why `items` is `None`.
    why: Option<String>,
    /// The unique items of every report part, keyed as `parse items` keys
    /// them (`report::items::Dedup`), Copilot conversations left out as
    /// `parse items` leaves them out by default. `None` when the count
    /// could not be completed: never a partial number.
    unique: Option<u64>,
    /// Why `unique` is `None`.
    unique_why: Option<String>,
    /// Of `unique`, the items keyed by a hash of their fields, for rows
    /// with neither an Internet message ID nor an Immutable ID: copies of
    /// one item may then count as different items, and different items
    /// with the same fields as one.
    unique_hashed: Option<u64>,
    /// The items parts the operation names.
    parts: usize,
    /// Their total size; `None` when one has no size.
    bytes: Option<u64>,
}

impl ExportCount {
    /// Counts the report part among `done`, and the items parts `record`
    /// names.
    fn of(record: &OperationRecord, done: &[super::download::Done], limits: ReportLimits) -> Self {
        let parts: Vec<Option<u64>> = record
            .detail()
            .map(|detail| detail.files().to_vec())
            .unwrap_or_default()
            .iter()
            .filter(|file| file.file_name.as_deref().is_some_and(beyond_report))
            .map(|file| file.size)
            .collect();
        let mut count = Self {
            parts: parts.len(),
            // `None` when a part has no size or the total overflows.
            bytes: parts.iter().try_fold(0u64, |total, size| {
                size.and_then(|size| total.checked_add(size))
            }),
            ..Self::default()
        };
        let names = evidence_files(record)
            .map(|(_, names)| names)
            .unwrap_or_default();
        // Every report part is counted, and the counts added, so that a
        // second part cannot hold items the limit did not see. A part that
        // is not an item report (no items file) adds nothing; one that
        // was not downloaded, or cannot be read, leaves the count unknown.
        if names.is_empty() {
            count.set_unknown("no report part was downloaded");
            return count;
        }
        let mut parts = Vec::with_capacity(names.len());
        for name in &names {
            let Some(report) = done.iter().find(|done| done.server_name == *name) else {
                count.set_unknown("a report part was not downloaded");
                return count;
            };
            parts.push(Verified {
                path: report.path.as_path(),
                bytes: report.bytes,
                sha256: &report.sha256,
            });
        }
        count.count_verified(&parts, limits, crate::report::items::DEFAULT_MAX_UNIQUE);
        count
    }

    /// Counts the report parts as `count_parts` does, then reads each
    /// again and keeps the counts only when every part still has the
    /// length and SHA-256 its download or comparison verified. The parts
    /// are read by path, so a file replaced after it was verified could
    /// otherwise lend its rows to the item limit.
    fn count_verified(&mut self, parts: &[Verified<'_>], limits: ReportLimits, max_unique: usize) {
        let paths: Vec<&std::path::Path> = parts.iter().map(|part| part.path).collect();
        self.count_parts(&paths, limits, max_unique);
        let unchanged = parts.iter().all(|part| {
            crate::download::digest_file(part.path)
                .is_ok_and(|(bytes, sha256)| bytes == part.bytes && sha256 == part.sha256)
        });
        if !unchanged {
            *self = Self {
                parts: self.parts,
                bytes: self.bytes,
                ..Self::default()
            };
            self.set_unknown(CHANGED_AFTER_VERIFIED);
        }
    }

    /// Both counts unknown, for `why`.
    fn set_unknown(&mut self, why: &str) {
        self.why = Some(why.to_owned());
        self.unique_why = Some(why.to_owned());
    }

    /// Counts the rows, the Copilot rows and the unique items of the
    /// report parts at `paths`. A failure of the unique count alone
    /// (`TooManyUnique` past `max_unique`) leaves the rows counted, so
    /// that it never changes what the items gate decides.
    fn count_parts(&mut self, paths: &[&std::path::Path], limits: ReportLimits, max_unique: usize) {
        use crate::report::items::{Dedup, Filters, COLUMNS};
        // Copilot rows are counted apart and kept out of the unique count,
        // as `parse items` does by default; every row still counts.
        let filters = Filters::default();
        let mut dedup = Some(Dedup::new(max_unique));
        let mut unique_failure: Option<PurviewError> = None;
        let (mut items, mut copilot, mut counted) = (0u64, 0u64, false);
        // Without `Item class` in every file, Copilot rows cannot be told
        // apart, so a unique count could not keep its promise to leave them
        // out.
        let mut no_class = false;
        for path in paths {
            let read = crate::report::items::read(path, limits, &filters, |row| {
                if let Some(unique) = dedup.as_mut() {
                    if let Err(error) = unique.add(row) {
                        unique_failure = Some(error);
                        dedup = None;
                    }
                }
                Ok(())
            });
            match read {
                // An items file without a header, so with no rows to count.
                Ok(tally)
                    if tally.missing_columns.len() + tally.missing_export_columns.len()
                        == COLUMNS.len() =>
                {
                    self.set_unknown("a report part's items file has none of its columns");
                    return;
                }
                Ok(tally) => {
                    items = items.saturating_add(tally.rows);
                    copilot = copilot.saturating_add(tally.copilot);
                    no_class |= tally.missing_columns.contains("Item class");
                    counted = true;
                }
                // Only a part that holds no items file adds nothing; one
                // that holds one but reads as another kind (with a
                // Statistics file, say) leaves the count unknown.
                Err(PurviewError::NotAReportZip(_)) if !has_items_file(path, limits) => {}
                Err(error) => {
                    self.set_unknown(error.metadata().0);
                    return;
                }
            }
        }
        if !counted {
            self.set_unknown("no report part holds an items file");
            return;
        }
        self.items = Some(items);
        self.copilot = copilot;
        match (dedup, unique_failure) {
            _ if no_class => {
                self.unique_why = Some(
                    "a report part's Items file has no Item class column, so Copilot \
                     conversations cannot be left out"
                        .to_owned(),
                )
            }
            (Some(dedup), None) => {
                self.unique = Some(dedup.len() as u64);
                self.unique_hashed = Some(dedup.hash_keys() as u64);
            }
            (_, failure) => {
                self.unique_why = Some(match failure {
                    Some(PurviewError::TooManyUnique(max)) => format!(
                        "the report parts hold more than {} unique items (TooManyUnique)",
                        grouped(max as u64)
                    ),
                    Some(error) => error.metadata().0.to_owned(),
                    None => "the unique items could not be counted".to_owned(),
                })
            }
        }
    }

    fn to_json(&self, gate: &ItemsGate, downloaded: bool) -> Value {
        json!({
            "reportItems": self.items,
            "copilotItems": self.items.map(|_| self.copilot),
            "uniqueItems": self.unique,
            "uniqueItemsReason": self.unique_why,
            "uniqueHashKeyed": self.unique_hashed,
            "uniqueExcludesCopilot": true,
            "itemsParts": self.parts,
            "itemsPartsSize": self.bytes,
            "maxItems": gate.max_items,
            "maxSize": gate.max_size,
            "itemsDownloaded": downloaded,
        })
    }

    /// The line on stderr, before the items parts are downloaded or not.
    fn line(&self, operation: &OperationId) -> String {
        let items = match self.items {
            Some(items) => format!(
                "its report lists {} items{}",
                grouped(items),
                if self.copilot > 0 {
                    format!(" ({} of them Copilot conversations)", grouped(self.copilot))
                } else {
                    String::new()
                }
            ),
            None => "its report could not be counted".into(),
        };
        let unique = match (self.unique, &self.unique_why) {
            (Some(unique), _) => format!(
                "; {} unique item{}, Copilot conversations left out{}",
                grouped(unique),
                if unique == 1 { "" } else { "s" },
                match self.unique_hashed {
                    Some(hashed) if hashed > 0 => format!(
                        " ({} keyed by a hash of their fields, with no message ID, so the \
                         count is approximate)",
                        grouped(hashed)
                    ),
                    _ => String::new(),
                }
            ),
            // With no row count the reason is already given.
            (None, Some(why)) if self.items.is_some() => {
                format!("; unique items not counted: {why}")
            }
            (None, _) => String::new(),
        };
        let size = match self.bytes {
            Some(bytes) => size_text(bytes),
            None => "a size the operation does not give".into(),
        };
        format!(
            "export {operation}: {items}{unique}{} in {} items part{} of {size}",
            if unique.is_empty() { "," } else { ";" },
            self.parts,
            if self.parts == 1 { "" } else { "s" }
        )
    }
}

/// How the run after the send ended.
#[allow(clippy::large_enum_variant)] // One per command run; never stored.
pub enum Sent {
    /// A document in its own shape: the wait deadline or Ctrl-C.
    Produced(Produced),
    /// `--no-wait`: the operation the 202 named.
    Submitted(OperationId),
    /// The operation finished, and its files were read unless
    /// `--no-download`.
    Finished(Finished),
}

/// A finished action.
pub struct Finished {
    pub operation: OperationId,
    pub record: OperationRecord,
    pub evidence: Option<ReportFiles>,
    /// Where the evidence file was written, when one was read.
    pub evidence_path: Option<PathBuf>,
    /// The evidence file's length and SHA-256 as its download or
    /// comparison verified them, for a reader that reopens it by path.
    pub evidence_digest: Option<(u64, String)>,
    /// Why the collection is unchecked, when it is for want of evidence.
    pub evidence_note: Option<String>,
    /// Each file with its path, size, SHA-256 and download status.
    pub files: Vec<Value>,
    /// Exit-4 reasons so far.
    pub reasons: Vec<Value>,
    pub collection: Collection,
    /// An export's counts and limits, when a gate checked them.
    pub items: Option<Value>,
    /// For an add to a review set: `read` when Graph gave both its
    /// `reviewSet` and `search` and they were the ones sent, `unread` when
    /// either could not be compared.
    pub relationships: Option<&'static str>,
    /// For an export of partially indexed items that succeeded, in full or
    /// in part, how its operation echoed the options sent: never
    /// `Refused`, which ends the run.
    pub options_echo: Option<Echo>,
    /// For an add to or an export of a review set that finished without
    /// succeeding and whose record lacked a value the operation check
    /// compares: the fixed note. Nothing was downloaded.
    pub unverified: Option<String>,
}

impl ActionRun {
    /// How a stopped run resumes, `waiting` while the operation may still
    /// run: with `operation get --check`, which fetches only the evidence
    /// file, never `download`. The operation the `Location` header names is
    /// not checked until the wait ends, and an export's other files are
    /// item content.
    fn resume_kind(&self, waiting: bool) -> Resume {
        Resume::Check { wait: waiting }
    }

    fn hint(&self, case: CaseId) -> String {
        let hint = if self.list_hint.is_empty() {
            String::new()
        } else {
            format!(" {}", self.list_hint)
        };
        format!(
            "the {} may be running; 'purview operation list {case}{hint}' lists it",
            self.label
        )
    }

    /// A stopped run's document, with what an add, or an export of
    /// partially indexed items, sent when this is one.
    fn stopped_after(
        &self,
        session: &mut crate::commands::Session<'_>,
        produced: Produced,
        verified: bool,
    ) -> Result<Produced> {
        if let Some(export) = &self.set_export {
            return export.stopped(session, produced, verified);
        }
        Ok(match (&self.add, &self.export_echo) {
            (Some(add), _) => add.stopped(session, produced, verified),
            (None, Some(echo)) => echo.stopped(session, produced),
            (None, None) => produced,
        })
    }

    /// The run after the one `POST`. Before returning a finished run, it
    /// warns of missing columns and, for an operation that succeeded, of
    /// locations not searched in full.
    pub async fn after_send(
        &self,
        after: &mut After<'_>,
        response: WriteResponse,
        case: CaseId,
    ) -> Result<Sent> {
        let label = self.label;
        let hint = self.hint(case);
        if response.status != 202 {
            return Err(PurviewError::UnexpectedLocation(format!(
                "Graph answered the {label} with HTTP {}, where 202 and a Location header were \
                 observed; {hint}",
                response.status
            )));
        }
        let operation = response
            .location
            .as_deref()
            .and_then(|location| after.session.graph.operation_in_location(location, case))
            .ok_or_else(|| {
                // The header is Graph's text and is not repeated.
                PurviewError::UnexpectedLocation(format!(
                    "Graph accepted the {label} (HTTP {}) but its Location header does not name \
                     an operation of case {case} in a known form; {hint}",
                    response.status
                ))
            })?;
        // An operation listed before the request was sent cannot be the
        // one it started, whatever its record says.
        let named = operation.to_string();
        if self
            .existed
            .iter()
            .any(|id| id.trim().eq_ignore_ascii_case(&named))
        {
            return Err(PurviewError::UnexpectedLocation(format!(
                "operation {operation} of case {case}, which the {label}'s Location header \
                 named, was already listed before the request was sent, so it is not the \
                 operation of this request; nothing was downloaded. {hint}"
            )));
        }
        if self.no_wait {
            return Ok(Sent::Submitted(operation));
        }
        let session = &mut after.session;
        let started = session.env.clock.elapsed();
        let clock = session.env.clock.clone();
        let interrupt = session.env.interrupt.clone();
        let graph = session.graph.clone();
        let poller = Poller {
            graph: &graph,
            clock: clock.as_ref(),
            interrupt: interrupt.as_ref(),
            timing: self.timing,
            not_found_grace: Some(NOT_FOUND_GRACE),
        };
        let show_progress = session.env.stderr_is_terminal && !session.verbose;
        let shown_id = format!("{}…", &operation.to_string()[..8]);
        let mut progress =
            |record: &OperationRecord, waited: Duration, log: &mut (dyn Write + Send)| {
                if show_progress {
                    let _ = writeln!(
                        log,
                        "{label} {shown_id}: {} · {}",
                        sanitize(record.status.as_str()),
                        elapsed_text(waited)
                    );
                }
            };
        let route = ReadRoute::Operation(case, operation.clone());
        // Graph's message about a review set's export could quote its
        // output name, so a read that ends the wait keeps code and status
        // only.
        let end = poller
            .wait(&route, &mut session.env.stderr, &mut progress)
            .await
            .map_err(|error| match self.set_export {
                Some(_) => super::without_graph_message(error),
                None => error,
            })?;
        let waited = clock.elapsed().saturating_sub(started);
        let record = match end {
            PollEnd::Finished(record) => record,
            PollEnd::TimedOut { last } => {
                let produced = stopped(
                    session,
                    case,
                    &operation,
                    last,
                    waited,
                    false,
                    self.resume_kind(true),
                )?;
                return Ok(Sent::Produced(
                    self.stopped_after(session, produced, false)?,
                ));
            }
            PollEnd::Interrupted { last } => {
                let produced = stopped(
                    session,
                    case,
                    &operation,
                    last,
                    waited,
                    true,
                    self.resume_kind(true),
                )?;
                return Ok(Sent::Produced(
                    self.stopped_after(session, produced, false)?,
                ));
            }
        };
        // The operation the header named must be of the action sent: its
        // files are then a report, never item content.
        let detail_matches = match (self.evidence_of, record.detail()) {
            (Some(EvidenceOf::Estimate), Some(OperationDetail::Estimate(_)))
            | (Some(EvidenceOf::Report), Some(OperationDetail::SearchExport(_))) => true,
            (None, Some(OperationDetail::AddToReviewSet(_))) => self.add.is_some(),
            (None, Some(OperationDetail::ReviewSetExport(_))) => self.set_export.is_some(),
            _ => false,
        };
        if record.action.as_deref() != Some(self.action) || !detail_matches {
            return Err(PurviewError::UnexpectedLocation(format!(
                "operation {operation} of case {case}, which the {label}'s Location header named, \
                 is not {}; nothing was downloaded. {hint}",
                self.noun
            )));
        }
        // Another format is another export, whose parts the plan did not show.
        if let Some(format) = self.export_format {
            let given = record.raw.get("exportFormat").unwrap_or(&Value::Null);
            if !given.is_null() && *given != json!(format) {
                return Err(PurviewError::UnexpectedLocation(format!(
                    "operation {operation} of case {case}, which the {label}'s Location header \
                     named, does not have the exportFormat sent, so it may not be the export \
                     asked for; nothing was downloaded. {hint}"
                )));
            }
        }
        // An export with an ExportEcho must echo the options sent:
        // otherwise its report may not hold what the plan asked for. An
        // echo that hides values behind unknownFutureValue cannot show them,
        // so only the report part is downloaded.
        // A failed export keeps its own failure: the echo is checked only
        // on one that succeeded, in full or in part.
        let ran = matches!(
            record.status,
            OperationStatus::Succeeded | OperationStatus::PartiallySucceeded
        );
        let options_echo = self
            .export_echo
            .as_ref()
            .filter(|_| ran)
            .map(|echo| echo.check(&record.raw));
        if options_echo == Some(Echo::Refused) {
            let echo = self.export_echo.as_ref().expect("checked above");
            return Err(PurviewError::UnexpectedLocation(format!(
                "operation {operation} of case {case}, which the {label}'s Location header \
                 named, does not echo the exportCriteria ({}) and exportLocation ({}) sent, \
                 so it may not be the export asked for; nothing was downloaded. {hint}",
                echo.criteria, echo.location
            )));
        }
        // For such an export, only a verified echo
        // lets the ordinary gate decide: one not checked, because the export
        // did not succeed, or not verified downloads the report part only.
        let unconfirmed = match (&self.export_echo, options_echo) {
            (None, _) | (Some(_), Some(Echo::Verified)) => None,
            (Some(_), Some(echo)) => echo.withheld(),
            (Some(_), None) => Some(OPTIONS_NOT_CHECKED),
        };
        let gate = match unconfirmed {
            Some(why) => Some(ItemsGate::report_only_because(why)),
            None => self.gate.clone(),
        };
        // An add's review set and search cannot be read back (Observed, PR
        // 10.0), so the check is the weaker one the maintainer chose: the
        // account, the time, the options sent, and any relationship Graph
        // does give.
        // A review set's export echoes the output name sent and carries no
        // reviewSet (Observed, PR 10.0): the same weaker check.
        let checked = match (&self.add, &self.set_export) {
            (Some(add), _) => Some((add.verify(&record, &after.session.account), "add")),
            (None, Some(export)) => {
                Some((export.verify(&record, &after.session.account), "export"))
            }
            (None, None) => None,
        };
        let failed = matches!(
            record.status,
            OperationStatus::Failed | OperationStatus::SubmissionFailed
        );
        let relationships = match checked {
            None => None,
            Some((Ok(relationships), _)) => Some(relationships),
            // An operation that failed may carry no name, creator or time
            // to compare: the operator is told that it failed, not that it
            // is another operation. A value that is there and differs is
            // still another operation.
            Some((Err(super::review_set_write::NotVerified::Missing(_)), _)) if failed => {
                let note = super::review_set_write::failed_unverified(case);
                // The reason carries the note, so that it reaches stderr in
                // the human view whatever the download flags say.
                let mut reasons: Vec<Value> = incomplete_reason(
                    &record,
                    MessageAt::OperationGet {
                        case,
                        operation: &operation,
                    },
                )
                .into_iter()
                .collect();
                for reason in &mut reasons {
                    let message = reason["message"].as_str().unwrap_or_default();
                    reason["message"] = json!(if message.is_empty() {
                        note.clone()
                    } else {
                        format!("{}. Also: {note}", message.trim_end_matches('.'))
                    });
                }
                return Ok(Sent::Finished(Finished {
                    operation,
                    record,
                    evidence: None,
                    evidence_path: None,
                    evidence_digest: None,
                    evidence_note: None,
                    files: Vec::new(),
                    reasons,
                    collection: Collection::Unchecked,
                    items: None,
                    relationships: None,
                    options_echo: None,
                    unverified: Some(note),
                }));
            }
            Some((Err(not), what)) => {
                return Err(PurviewError::UnexpectedLocation(format!(
                    "operation {operation} of case {case}, which the {label}'s Location header \
                     named, is not the {what} that was sent: {}; nothing was downloaded. {hint}",
                    not.why()
                )))
            }
        };
        super::operation::warn_invalid_counts(
            &after.session.env.redactor.clone(),
            &mut after.session.env.stderr,
            std::iter::once(&record),
        );
        let mut reasons: Vec<Value> = Vec::new();
        let mut files: Vec<Value> = Vec::new();
        let mut evidence: Option<ReportFiles> = None;
        let mut evidence_path: Option<PathBuf> = None;
        let mut evidence_digest: Option<(u64, String)> = None;
        let mut evidence_note: Option<String> = None;
        let mut items: Option<Value> = None;
        if self.no_download {
            reasons.extend(incomplete_reason(
                &record,
                MessageAt::OperationGet {
                    case,
                    operation: &operation,
                },
            ));
            // Options that could not be verified are a reason whether or not
            // anything is downloaded, when there are parts to withhold.
            if let Some(why) = options_echo.and_then(Echo::withheld) {
                let beyond = record.detail().is_some_and(|detail| {
                    detail
                        .files()
                        .iter()
                        .any(|file| file.file_name.as_deref().is_some_and(beyond_report))
                });
                if beyond {
                    let command = download_command(after, case, &operation, &self.out);
                    let message = format!(
                        "the items parts of export {operation} were not checked against the \
                         options sent and were not downloaded (--no-download): {why}. To \
                         download them after the requester agrees: '{command}'"
                    );
                    let _ = writeln!(after.session.env.stderr, "warning: {message}");
                    reasons.push(json!({"code": "ItemsNotDownloaded", "message": message}));
                }
            }
            evidence_note = Some("--no-download: the report zip was not read".into());
        } else {
            let context = after
                .download
                .ok_or_else(|| PurviewError::message(format!("{label} has no download client")))?;
            let limits = self.limits.unwrap_or_else(|| {
                ReportLimits::from_config(&Default::default()).expect("the defaults are valid")
            });
            let mut request = Request {
                case: CaseKey::Id(case),
                operation: operation.clone(),
                out: self.out.clone(),
                file: None,
                overwrite: false,
                // An export collects its parts, its report part first when
                // a gate checks it; an estimate or item report fetches only
                // what can be its evidence, never an items part.
                keep: match (self.action, &gate) {
                    // A review set's export is report-only: its Reports-
                    // files, never a content part.
                    _ if self.set_export.is_some() => super::download::Keep::Reports,
                    ("exportResult", Some(_)) => super::download::Keep::Reports,
                    ("exportResult", None) => super::download::Keep::Every,
                    _ => super::download::Keep::NoItems,
                },
                just_submitted: true,
            };
            // One Ctrl-C listener across both fetches and the count
            // between them, so that a Ctrl-C after the report part is
            // published stops the run before any items part is requested.
            // It is polled once at once, so that it listens from here even
            // when every file is reused and nothing else polls it before
            // the count.
            let interrupt = after.session.env.interrupt.clone();
            let mut interrupted: crate::download::Interrupted<'_> = interrupt.wait();
            let mut fetched = if crate::download::fired(&mut interrupted).await {
                super::download::Fetched {
                    interrupted: true,
                    ..super::download::Fetched::default()
                }
            } else {
                fetch(
                    &mut after.session,
                    case,
                    &record,
                    &request,
                    context,
                    &mut interrupted,
                )
                .await?
            };
            if let (Some(gate), false) = (&gate, fetched.interrupted) {
                if let (Some(hook), Some(first)) =
                    (&context.faults.before_count, fetched.done.first())
                {
                    hook(&first.path);
                }
                let counted = ExportCount::of(&record, &fetched.done, limits);
                if crate::download::fired(&mut interrupted).await {
                    fetched.interrupted = true;
                }
                let command = download_command(after, case, &operation, &self.out);
                let log = &mut after.session.env.stderr;
                let _ = writeln!(log, "{}", counted.line(&operation));
                match gate.refusal(&counted) {
                    _ if fetched.interrupted => {}
                    // Nothing past the report part: no second fetch.
                    None if counted.parts == 0 => items = Some(counted.to_json(gate, false)),
                    None => {
                        request.keep = super::download::Keep::Every;
                        let second = fetch(
                            &mut after.session,
                            case,
                            &record,
                            &request,
                            context,
                            &mut interrupted,
                        )
                        .await?;
                        fetched = merged(fetched, second);
                        let every = items_parts_done(&record, &fetched.done);
                        items = Some(counted.to_json(gate, every && !fetched.interrupted));
                    }
                    Some(why) => {
                        let message = format!(
                            "the items parts of export {operation} were not downloaded: {why}. \
                             To download them after the requester agrees: '{command}'"
                        );
                        let _ = writeln!(log, "warning: {message}");
                        reasons.push(json!({"code": "ItemsNotDownloaded", "message": message}));
                        items = Some(counted.to_json(gate, false));
                    }
                }
            }
            // The deadline covers the wait; the download has its own
            // timeouts (`docs/SPEC.md` section 4.7). Ctrl-C during it
            // reports the time since the action was sent.
            if fetched.interrupted {
                let waited = clock.elapsed().saturating_sub(started);
                let produced = stopped(
                    &mut after.session,
                    case,
                    &operation,
                    Some(record),
                    waited,
                    true,
                    self.resume_kind(false),
                )?;
                return Ok(Sent::Produced(self.stopped_after(
                    &mut after.session,
                    produced,
                    true,
                )?));
            }
            reasons.extend(fetched.reasons);
            // A review set's export downloads its report files only: no
            // count is known to compare its content with (`docs/SPEC.md`
            // section 3.5, "Evidence and download").
            if self.set_export.is_some() {
                let parts = record.detail().map_or(0, |detail| {
                    detail
                        .files()
                        .iter()
                        .filter(|file| file.file_name.as_deref().is_some_and(beyond_report))
                        .count()
                });
                if parts > 0 {
                    let command = download_command(after, case, &operation, &self.out);
                    let message = format!(
                        "the {parts} content part{} of export {operation} {} not downloaded: a \
                         review set's export downloads its report files only, until a count is \
                         known to compare its content with. To download {} after the requester \
                         agrees: '{command}'",
                        if parts == 1 { "" } else { "s" },
                        if parts == 1 { "was" } else { "were" },
                        if parts == 1 { "it" } else { "them" },
                    );
                    let _ = writeln!(after.session.env.stderr, "warning: {message}");
                    reasons.push(json!({"code": "ItemsNotDownloaded", "message": message}));
                }
            }
            // The detail matches the action, checked above.
            let evidence_names = evidence_files(&record)
                .map(|(_, names)| names)
                .unwrap_or_default();
            for done in &fetched.done {
                // An add's local path ends in a name made from the tenant's
                // file name, so it goes under `localPath`, a key that
                // `--wrap-untrusted` wraps. The other actions keep `path`.
                let path_key = if self.add.is_some() || self.set_export.is_some() {
                    "localPath"
                } else {
                    "path"
                };
                let mut entry = json!({
                    "fileName": done.server_name,
                    "size": done.bytes,
                    "sha256": done.sha256,
                    "status": done.status(),
                });
                entry[path_key] = json!(done.path.to_string_lossy());
                if let Some(declared) = done.declared_size {
                    entry["declaredSize"] = json!(declared);
                }
                files.push(entry);
                let Some(evidence_of) = self.evidence_of else {
                    continue;
                };
                if evidence.is_none() && evidence_names.contains(&done.server_name) {
                    match ReportFiles::read_for(&done.path, limits, evidence_of) {
                        // Read by path, so a file replaced since it was
                        // verified is not evidence.
                        Ok(read) if read.has_evidence_for(evidence_of) && !done.unchanged() => {
                            evidence_note = Some(CHANGED_AFTER_VERIFIED.into());
                        }
                        Ok(read) if read.has_evidence_for(evidence_of) => {
                            evidence = Some(read);
                            evidence_path = Some(done.path.clone());
                            evidence_digest = Some((done.bytes, done.sha256.clone()));
                            // A note about an earlier file no longer
                            // explains the collection.
                            evidence_note = None;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            let (code, _) = error.metadata();
                            evidence_note = Some(format!(
                                "a downloaded file could not be read as a report zip ({code})"
                            ));
                        }
                    }
                }
            }
            if self.evidence_of.is_none() {
                evidence_note = Some(
                    if self.set_export.is_some() {
                        SET_EXPORT_FILES_UNREAD
                    } else {
                        ADD_FILES_UNREAD
                    }
                    .into(),
                );
            }
            // An add lists every file Graph names, so one on a refused host
            // or with an unusable name does not disappear from its result:
            // by name and size only, never its URL (`docs/SPEC.md` section
            // 3.5). The reason is already among the exit-4 reasons.
            if self.add.is_some() {
                let fetched_names: Vec<&str> = fetched
                    .done
                    .iter()
                    .map(|done| done.server_name.as_str())
                    .collect();
                for file in record
                    .detail()
                    .map(|detail| detail.files().to_vec())
                    .unwrap_or_default()
                {
                    let name = file.file_name.as_deref();
                    if name.is_some_and(|name| fetched_names.contains(&name)) {
                        continue;
                    }
                    // Graph's `size` for an add's file is not its length
                    // (Observed, PR 10.2), so it is named for what it is.
                    files.push(json!({
                        "fileName": name,
                        "declaredSize": file.size,
                        "status": "notDownloaded",
                    }));
                }
            }
            // A review set's export lists the files it did not fetch too, by
            // name and size only. Its `size` is the file's length (Observed,
            // PR 10.0).
            if self.set_export.is_some() {
                for file in record
                    .detail()
                    .map(|detail| detail.files().to_vec())
                    .unwrap_or_default()
                {
                    let name = file.file_name.as_deref();
                    if name.is_some_and(|name| {
                        fetched.done.iter().any(|done| done.server_name == name)
                    }) {
                        continue;
                    }
                    files.push(json!({
                        "fileName": name,
                        "size": file.size,
                        "status": "notDownloaded",
                    }));
                }
            }
            if evidence.is_none() && evidence_note.is_none() {
                evidence_note = Some(if evidence_names.is_empty() {
                    NO_EVIDENCE_FILE.into()
                } else {
                    "no downloaded evidence file is a report zip".into()
                });
            }
        }
        let collection = match (&evidence, self.evidence_of) {
            (Some(files), Some(evidence_of)) => files.collection(evidence_of),
            _ => Collection::Unchecked,
        };
        let log = &mut after.session.env.stderr;
        if let Some(files) = &evidence {
            super::parse::warn_missing_columns(log, files);
        }
        if let Collection::Incomplete { failed } = collection {
            if record.status == OperationStatus::Succeeded {
                let _ = writeln!(
                    log,
                    "warning: the {label} succeeded, but {failed} location{} {} not searched in \
                     full; --strict makes this exit 4",
                    if failed == 1 { "" } else { "s" },
                    if failed == 1 { "was" } else { "were" }
                );
            }
        }
        Ok(Sent::Finished(Finished {
            operation,
            record,
            evidence,
            evidence_path,
            evidence_digest,
            evidence_note,
            files,
            reasons,
            collection,
            items,
            relationships,
            options_echo,
            unverified: None,
        }))
    }
}

impl Finished {
    /// The warning that the collection is unchecked for want of evidence,
    /// then, under `--strict`, the reason an incomplete or unchecked
    /// collection gives.
    pub fn finish(&mut self, log: &mut (dyn Write + Send), no_download: bool, strict: bool) {
        if let (Collection::Unchecked, Some(note), false) =
            (self.collection, &self.evidence_note, no_download)
        {
            let _ = writeln!(log, "warning: collection unchecked: {note}");
        }
        if strict {
            match self.collection {
                Collection::Incomplete { failed } => self.reasons.push(json!({
                    "code": "FailedLocations",
                    "message": format!("{failed} locations were not searched in full"),
                })),
                Collection::Unchecked => self.reasons.push(json!({
                    "code": "EvidenceMissing",
                    "message": format!(
                        "the collection could not be checked: {}",
                        self.evidence_note.as_deref().unwrap_or(
                            "the report zip lacks a file, column or row value that the check \
                             needs, or holds two of a file"
                        )
                    ),
                })),
                Collection::Complete => {}
            }
        }
    }
}

/// Why an add's collection is unchecked: its files are downloaded and
/// listed, never read.
pub const ADD_FILES_UNREAD: &str =
    "no report parser is applied to the files of an add to a review set until a live check shows \
     which file and layout give the collection";

/// Why a review set's export has an unchecked collection: its report files
/// are downloaded and listed, never read.
pub const SET_EXPORT_FILES_UNREAD: &str =
    "no report parser is applied to the report files of a review set's export, which name no \
     search; 'purview parse' reads one given its path";

/// Why the collection is unchecked when an operation lists no file that
/// can hold its evidence.
pub const NO_EVIDENCE_FILE: &str =
    "the operation lists no file that can hold its evidence (for an export, a Reports- file)";

/// Whether `name` is an export's content part, which holds item content
/// and is never fetched or read as evidence: an items part (`Items.….zip`,
/// Observed) or a part of `.pst` files (`PSTs.….zip`, Observed, one export
/// not made by this tool), in any ASCII case. Nothing is asked of the text
/// between prefix and suffix, so `Items.zip` is a content part too.
pub fn is_content_part(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.starts_with("items.") || lower.starts_with("psts.")) && lower.ends_with(".zip")
}

/// The one rule for which files of a finished operation may hold the
/// collection evidence of its own action, used by every action and by
/// `operation get --check` (`docs/SPEC.md` section 3.5). `None` unless the
/// operation is an estimate with estimate detail, an item report or
/// export with export detail, an add to a review set with add detail, or a
/// review set's export (`contentExport`) with its detail. Otherwise the
/// action's evidence kind (`None` for an add and for a review set's export,
/// whose files are downloaded and never read) and the server names to try,
/// in Graph's order: for an export, of a search or of a review set, the
/// files named `Reports-…` (Observed; PR 10.0 for a review set's); for an
/// estimate, item report or add, every file that is not a content part. No
/// content part is ever a candidate.
pub fn evidence_files(record: &OperationRecord) -> Option<(Option<EvidenceOf>, Vec<String>)> {
    let action = record.action(Source::Single);
    let detail = record.detail()?;
    let evidence_of = match (&action, &detail) {
        (Action::Estimate, OperationDetail::Estimate(_)) => Some(EvidenceOf::Estimate),
        (Action::ExportReport | Action::ExportResult, OperationDetail::SearchExport(_)) => {
            Some(EvidenceOf::Report)
        }
        (Action::Other(other), OperationDetail::AddToReviewSet(_))
            if other == super::review_set_write::ADD_ACTION =>
        {
            None
        }
        (Action::Other(other), OperationDetail::ReviewSetExport(_))
            if other == crate::model::wire::REVIEW_SET_EXPORT_ACTION =>
        {
            None
        }
        _ => return None,
    };
    let mut names: Vec<String> = Vec::new();
    for name in detail
        .files()
        .iter()
        .filter_map(|file| file.file_name.clone())
    {
        if name.is_empty() || !evidence_keep(&action).allows(&name) || names.contains(&name) {
            continue;
        }
        names.push(name);
    }
    Some((evidence_of, names))
}

/// The files an action's evidence may come from: an export's `Reports-`
/// files, else every file but an items part.
pub fn evidence_keep(action: &Action) -> super::download::Keep {
    let set_export = matches!(
        action,
        Action::Other(other) if other == crate::model::wire::REVIEW_SET_EXPORT_ACTION
    );
    if *action == Action::ExportResult || set_export {
        super::download::Keep::Reports
    } else {
        super::download::Keep::NoItems
    }
}

/// The command that carries on from a submitted action, as the signed-in
/// account: the wait, then the collection check, which fetches only the
/// evidence file whatever the operation turns out to be.
pub fn resume_check(after: &After<'_>, case: CaseId, operation: &OperationId) -> Vec<String> {
    let account = super::operation::shell_word(&after.session.account.email);
    vec![format!(
        "purview --account={account} operation get {case} {operation} --wait --check"
    )]
}

#[cfg(test)]
mod or_terms_tests {
    use super::{or_terms_text, or_terms_warning};

    #[test]
    fn a_query_that_ors_several_terms_is_warned_about_with_their_count() {
        // The whole text is compared, so that no word of a query can be
        // added to it unseen.
        for (query, terms) in [
            (
                "participants:alex@contoso.example AND (orders-api OR \"billing run\")",
                2,
            ),
            (
                "orders-api OR billing-api OR (ledger AND sent>=2026-01-01)",
                3,
            ),
            // An OR in brackets inside an OR adds its alternatives.
            ("(orders-api OR billing-api) OR ledger", 3),
            ("orders-api OR (billing-api OR (ledger OR invoices))", 4),
            // Each alternative may be a group of terms.
            ("(orders-api AND billing-api) OR (ledger AND invoices)", 2),
            // A subject: value is a text term, as in the guard.
            ("subject:orders-api OR subject:billing-api", 2),
            ("subject:\"orders api\" OR subject:\"billing run\"", 2),
            ("orders-api OR billing-api OR subject:ledger", 3),
            ("orders* OR billing*", 2),
            // Two ORs joined by AND: the widest is counted.
            (
                "(orders-api OR billing-api) AND (ledger OR invoices OR payroll)",
                3,
            ),
        ] {
            assert_eq!(
                or_terms_warning(query),
                Some(or_terms_text(terms)),
                "{query}"
            );
        }
        let text = or_terms_text(2);
        assert!(text.starts_with("the query ORs 2 terms or groups of terms:"));
        // One term, an OR of restrictions that hold no text, and an OR inside a NOT
        // are not several terms whose hits add up.
        for query in [
            "orders-api AND participants:alex@contoso.example",
            "orders-api AND (kind:email OR kind:microsoftteams)",
            "orders-api AND NOT (draft OR test)",
            "orders-api OR kind:email",
            "orders-api AND (participants:alex@contoso.example OR participants:sam@contoso.example)",
            "not ( a query",
        ] {
            assert_eq!(or_terms_warning(query), None, "{query}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_echo_is_compared_as_sets_and_only_an_ambiguous_sentinel_is_unverified() {
        let echo = ExportEcho {
            criteria: "searchHits,partiallyIndexed",
            location: "responsiveLocations",
            additional: "teamsAndYammerConversations,includeReport,advancedIndexing".into(),
        };
        let raw = |criteria: Value, location: Value, additional: Value| {
            json!({
                "exportCriteria": criteria,
                "exportLocation": location,
                "additionalOptions": additional,
            })
        };
        let criteria = json!("searchHits,partiallyIndexed");
        let location = json!("responsiveLocations");
        let sent = json!("teamsAndYammerConversations,includeReport,advancedIndexing");
        use Echo::{OptionsMismatch, Refused, Unverified, Verified};
        for (criteria, location, additional, expected) in [
            (criteria.clone(), location.clone(), sent.clone(), Verified),
            (
                json!("partiallyIndexed, searchHits"),
                json!(" responsiveLocations "),
                json!("advancedIndexing,teamsAndYammerConversations,includeReport"),
                Verified,
            ),
            // Two hidden values in one sentinel: ambiguous.
            (
                criteria.clone(),
                location.clone(),
                json!("teamsAndYammerConversations,unknownFutureValue"),
                Unverified,
            ),
            (
                criteria.clone(),
                location.clone(),
                json!("teamsAndYammerConversations,includeReport,unknownFutureValue"),
                OptionsMismatch,
            ),
            // Both hidden values left out rather than replaced: ambiguous too.
            (
                criteria.clone(),
                location.clone(),
                json!("teamsAndYammerConversations"),
                Unverified,
            ),
            // One hidden value kept and the other left out.
            (
                criteria.clone(),
                location.clone(),
                json!("teamsAndYammerConversations,includeReport"),
                OptionsMismatch,
            ),
            (
                criteria.clone(),
                location.clone(),
                json!("teamsAndYammerConversations,advancedIndexing"),
                OptionsMismatch,
            ),
            (
                criteria.clone(),
                location.clone(),
                json!("includeReport"),
                OptionsMismatch,
            ),
            (
                criteria.clone(),
                location.clone(),
                json!("teamsAndYammerConversations,includeReport,advancedIndexing,none"),
                OptionsMismatch,
            ),
            (
                criteria.clone(),
                location.clone(),
                json!("unknownFutureValue"),
                OptionsMismatch,
            ),
            (
                criteria.clone(),
                location.clone(),
                Value::Null,
                OptionsMismatch,
            ),
            (
                criteria.clone(),
                location.clone(),
                json!(["includeReport"]),
                OptionsMismatch,
            ),
            (json!("searchHits"), location.clone(), sent.clone(), Refused),
            (
                json!("searchHits,partiallyIndexed,none"),
                location.clone(),
                sent.clone(),
                Refused,
            ),
            (
                json!("searchHits,partiallyIndexed,"),
                location.clone(),
                sent.clone(),
                Refused,
            ),
            (Value::Null, location.clone(), sent.clone(), Refused),
            (
                json!(["searchHits", "partiallyIndexed"]),
                location.clone(),
                sent.clone(),
                Refused,
            ),
            (
                criteria.clone(),
                json!("allLocations"),
                sent.clone(),
                Refused,
            ),
            (criteria.clone(), Value::Null, sent.clone(), Refused),
            (
                criteria.clone(),
                json!("responsiveLocations,none"),
                sent.clone(),
                Refused,
            ),
        ] {
            assert_eq!(
                echo.check(&raw(criteria.clone(), location.clone(), additional.clone())),
                expected,
                "{criteria} {location} {additional}"
            );
        }
        // includeReport alone, the only hidden value sent, is unambiguous.
        let report_only = ExportEcho {
            additional: "teamsAndYammerConversations,includeReport".into(),
            ..echo.clone()
        };
        let collapsed = raw(
            criteria.clone(),
            location.clone(),
            json!("teamsAndYammerConversations,unknownFutureValue"),
        );
        assert_eq!(report_only.check(&collapsed), Verified);
        // Or left out, as the fixture echoes it.
        let left_out = raw(
            criteria.clone(),
            location.clone(),
            json!("teamsAndYammerConversations"),
        );
        assert_eq!(report_only.check(&left_out), Verified);
        for other in ["", "teamsAndYammerConversations,none", "includeReport,none"] {
            assert_eq!(
                report_only.check(&raw(criteria.clone(), location.clone(), json!(other))),
                OptionsMismatch,
                "{other}"
            );
        }
        let plain = ExportEcho {
            additional: "includeReport".into(),
            ..echo.clone()
        };
        assert_eq!(
            plain.check(&raw(
                criteria.clone(),
                location.clone(),
                json!("unknownFutureValue")
            )),
            Verified
        );
        // With advancedIndexing too, the same read back is ambiguous.
        let advanced = ExportEcho {
            additional: "includeReport,advancedIndexing".into(),
            ..echo.clone()
        };
        assert_eq!(
            advanced.check(&raw(
                criteria.clone(),
                location.clone(),
                json!("unknownFutureValue")
            )),
            Unverified
        );
        // Nothing sent that Graph hides: the sentinel is no echo.
        let none_hidden = ExportEcho {
            additional: "teamsAndYammerConversations".into(),
            ..echo
        };
        assert_eq!(
            none_hidden.check(&raw(criteria, location, json!("unknownFutureValue"))),
            OptionsMismatch
        );
    }

    #[test]
    fn an_export_read_on_its_own_shows_whether_its_options_can_be_read() {
        let raw = |criteria: Value, additional: Value| json!({"exportCriteria": criteria, "additionalOptions": additional});
        let partial = json!("searchHits,partiallyIndexed");
        assert_eq!(recorded_echo(&raw(json!("searchHits"), json!("x"))), None);
        assert_eq!(recorded_echo(&raw(Value::Null, json!("x"))), None);
        assert_eq!(
            recorded_echo(&raw(
                partial.clone(),
                json!("includeReport,advancedIndexing")
            )),
            Some("read")
        );
        assert_eq!(
            recorded_echo(&raw(partial.clone(), json!("unknownFutureValue"))),
            Some("unverified")
        );
        assert_eq!(recorded_echo(&raw(partial, json!(3))), Some("unverified"));
    }

    #[test]
    fn a_pst_part_is_content_and_no_items_never_fetches_it() {
        use super::super::download::Keep;
        for name in [
            "PSTs.001.export 2026-01-05 0900Z.zip",
            "psts.001.EXPORT.ZIP",
            "Items.1.001.export.zip",
            "Items.zip",
        ] {
            assert!(is_content_part(name), "{name}");
            assert!(!Keep::NoItems.allows(name), "{name}");
            assert!(!Keep::Reports.allows(name), "{name}");
            assert!(Keep::Every.allows(name), "{name}");
            assert!(beyond_report(name), "{name}");
        }
        for name in [
            "Reports-export-2026-01-05.zip",
            "PSTs.001.export.zip.part",
            "Exchange/mailbox.001.pst",
        ] {
            assert!(!is_content_part(name), "{name}");
            assert!(Keep::NoItems.allows(name), "{name}");
        }
    }

    #[test]
    fn a_report_only_gate_refuses_every_part_beyond_the_report_before_any_limit() {
        let gate = ItemsGate::report_only_because("of a test reason");
        // Counts and sizes that any limit would allow change nothing.
        let counted = ExportCount {
            items: Some(1),
            parts: 2,
            bytes: Some(1),
            ..Default::default()
        };
        let why = gate.refusal(&counted).unwrap();
        assert_eq!(why, "of a test reason");
        // Nothing beyond the report: nothing to refuse.
        assert_eq!(gate.refusal(&ExportCount::default()), None);
        // A limit that would allow the parts does not open them either.
        let limited = ItemsGate {
            max_items: Some(10),
            max_size: None,
            ..gate.clone()
        };
        assert_eq!(limited.refusal(&counted), Some(why));
        let line = gate.plan_line();
        assert!(line.contains("items download: none"), "{line}");
        assert!(line.contains("'purview download <case> <op>'"), "{line}");
        assert!(!line.contains("--max-items"), "{line}");
        assert!(!line.contains("--max-size"), "{line}");
        assert_eq!(gate.max_items, None);
        assert_eq!(gate.max_size, None);
    }

    /// A report part whose items file holds `rows`, each an Internet
    /// message ID and an item class; rows with one ID are one item.
    fn report_part(rows: &[(&str, &str)]) -> tempfile::NamedTempFile {
        use std::io::Write as _;
        let mut items = String::from("\u{feff}Internet message ID,Sender,Item class\r\n");
        for (id, class) in rows {
            items.push_str(&format!(
                "<{id}@contoso.example>,alex@contoso.example,{class}\r\n"
            ));
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut writer = zip::ZipWriter::new(file.reopen().unwrap());
        writer
            .start_file(
                "Items_0_2026-01-05_09-00-00.csv",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.write_all(items.as_bytes()).unwrap();
        writer.finish().unwrap();
        file
    }

    fn limits() -> ReportLimits {
        ReportLimits::from_config(&Default::default()).unwrap()
    }

    #[test]
    fn a_part_that_changed_after_it_was_verified_leaves_the_count_unknown() {
        let part = report_part(&[("a", "IPM.Note"), ("b", "IPM.Note")]);
        let (bytes, sha256) = crate::download::digest_file(part.path()).unwrap();
        let verified = |sha256| Verified {
            path: part.path(),
            bytes,
            sha256,
        };
        let mut count = ExportCount::default();
        count.count_verified(&[verified(&sha256)], limits(), 10);
        assert_eq!(count.items, Some(2));
        let mut count = ExportCount {
            parts: 1,
            ..ExportCount::default()
        };
        count.count_verified(&[verified("00")], limits(), 10);
        assert_eq!(count.items, None);
        assert_eq!(count.unique, None);
        assert_eq!(count.parts, 1);
        assert_eq!(
            count.why.as_deref(),
            Some("a report part changed after it was verified")
        );
    }

    #[test]
    fn unique_items_are_counted_across_parts_without_copilot() {
        const COPILOT: &str = "IPM.SkypeTeams.Message.Copilot.BizChat";
        let first = report_part(&[("a", "IPM.Note"), ("b", "IPM.Note"), ("c", COPILOT)]);
        let second = report_part(&[("a", "IPM.Note"), ("b", "IPM.Note"), ("d", "IPM.Note")]);
        let mut count = ExportCount::default();
        count.count_parts(&[first.path(), second.path()], limits(), 10);
        assert_eq!(count.items, Some(6));
        assert_eq!(count.copilot, 1);
        assert_eq!(count.unique, Some(3));
        assert_eq!(count.unique_hashed, Some(0));
        assert_eq!(count.unique_why, None);
    }

    #[test]
    fn without_an_item_class_column_the_unique_count_is_unknown_and_the_rows_still_count() {
        use std::io::Write as _;
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut writer = zip::ZipWriter::new(file.reopen().unwrap());
        writer
            .start_file(
                "Items_0_2026-01-05_09-00-00.csv",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer
            .write_all(
                "\u{feff}Internet message ID,Sender\r\n<a@contoso.example>,alex@contoso.example\r\n"
                    .as_bytes(),
            )
            .unwrap();
        writer.finish().unwrap();
        let with_class = report_part(&[("b", "IPM.Note")]);
        let mut count = ExportCount::default();
        count.count_parts(&[with_class.path(), file.path()], limits(), 10);
        assert_eq!(count.items, Some(2));
        assert_eq!(count.why, None);
        assert_eq!(count.unique, None);
        let why = count.unique_why.clone().unwrap();
        assert!(why.contains("no Item class column"), "{why}");
    }

    #[test]
    fn a_unique_count_past_its_limit_is_unknown_and_the_rows_still_count() {
        let first = report_part(&[("a", "IPM.Note"), ("b", "IPM.Note")]);
        let second = report_part(&[("c", "IPM.Note"), ("a", "IPM.Note")]);
        let mut count = ExportCount::default();
        count.count_parts(&[first.path(), second.path()], limits(), 2);
        // The rows, which the items gate compares, are all counted.
        assert_eq!(count.items, Some(4));
        assert_eq!(count.why, None);
        assert_eq!(count.unique, None);
        let why = count.unique_why.clone().unwrap();
        assert!(
            why.contains("more than 2 unique items (TooManyUnique)"),
            "{why}"
        );
        let gate = ItemsGate {
            max_items: Some(4),
            source: "--max-items".into(),
            max_size: None,
            report_only: false,
        };
        let shown = count.to_json(&gate, false);
        assert_eq!(shown["uniqueItems"], Value::Null);
        assert_eq!(shown["uniqueItemsReason"], json!(why));
        assert_eq!(shown["reportItems"], 4);
        let line = count.line(&OperationId::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001").unwrap());
        assert!(
            line.contains("; unique items not counted: the report parts hold more than 2"),
            "{line}"
        );
    }

    #[test]
    fn a_report_only_copilot_warning_says_purview_collects_them() {
        let class = "itemclass:IPM.SkypeTeams.Message.Copilot*";
        for query in [
            "orders-api".to_owned(),
            format!("orders-api AND {class}"),
            format!("orders-api AND NOT {class}"),
        ] {
            let msg = copilot_warning(&query).unwrap();
            let pst = copilot_warning_in(&query, true).unwrap();
            assert!(!pst.contains("downloads them"), "{pst}");
            assert!(!pst.contains("as downloading them"), "{pst}");
            assert!(pst.contains("a later explicit 'purview download'"), "{pst}");
            assert_eq!(copilot_warning_in(&query, false).unwrap(), msg);
        }
        assert!(copilot_warning("orders-api")
            .unwrap()
            .ends_with("but an export downloads them"));
        assert_eq!(copilot_warning_in("orders-api AND kind:email", true), None);
    }

    #[test]
    fn the_copilot_warning_follows_what_the_query_says() {
        let warning = |query: &str| copilot_warning(query).unwrap_or_default();
        assert!(warning("orders-api").contains("also finds Microsoft 365 Copilot"));
        assert_eq!(warning("orders-api AND kind:email"), "");
        let class = "itemclass:IPM.SkypeTeams.Message.Copilot*";
        let excluded = warning(&format!("orders-api AND NOT {class}"));
        assert!(excluded.contains("asks Purview to leave out"), "{excluded}");
        assert!(excluded.contains("not yet observed"), "{excluded}");
        // An email search with the restriction still says what it sends,
        // and the value may be in quotes.
        assert!(
            warning(&format!("orders-api AND kind:email AND NOT {class}"))
                .contains("asks Purview to leave out")
        );
        assert!(
            warning("orders-api AND NOT itemclass:\"IPM.SkypeTeams.Message.Copilot*\"")
                .contains("asks Purview to leave out")
        );
        let only = warning(&format!("orders-api AND {class}"));
        assert!(only.contains("Copilot conversations only") && only.contains("not yet observed"));
        // Each branch leaves them out its own way.
        let mixed = warning(&format!(
            "orders-api AND (kind:email OR (kind:microsoftteams AND NOT {class}))"
        ));
        assert!(mixed.contains("asks Purview to leave out"), "{mixed}");
        // A raw or stored query can ask for both: it matches nothing.
        let split = warning(&format!(
            "orders-api AND {class} AND (kind:email OR (kind:microsoftteams AND NOT {class}))"
        ));
        assert!(split.contains("expected to match nothing"), "{split}");
        let neither = warning(&format!("orders-api AND kind:email AND {class}"));
        assert!(neither.contains("expected to match nothing"), "{neither}");
        let both = warning(&format!("orders-api AND {class} AND NOT {class}"));
        assert!(both.contains("expected to match nothing"), "{both}");
        // An OR with a branch that does not exclude them is the usual case.
        assert!(warning(&format!("orders-api OR (sam AND NOT {class})"))
            .contains("also finds Microsoft 365 Copilot"));
    }

    /// The channel warning says what each kind of search covers.
    #[test]
    fn the_channel_warning_follows_the_sources_named() {
        let person = Intended::Mailbox {
            id: "00000000-0000-4000-8000-000000000001".into(),
            mail: "alex@contoso.example".into(),
        };
        let team = Intended::Team {
            id: "00000000-0000-4000-8000-000000000002".into(),
            mail: "orders@contoso.example".into(),
        };
        let list = |sources: Vec<Intended>| IntendedList::new(sources).unwrap();
        let query = "\"orders-api\"";
        let warning = |list: Option<&IntendedList>| channel_warning(query, list).unwrap();
        let tenant = warning(None);
        assert!(tenant.contains(
            "a search over every mailbox does not search posts in standard Teams channels"
        ));
        assert!(
            tenant.contains(
                "in field checks it also missed a shared-channel post and a new \
                 private-channel post, and returned an older private-channel post only from \
                 some people's mailboxes, while --team of the team that hosts the channel \
                 found each"
            ),
            "{tenant}"
        );
        let both = warning(Some(&list(vec![person.clone(), team.clone()])));
        assert!(
            both.ends_with(
                "channel posts are searched in the group mailboxes of the named teams (for a \
                 shared channel, name the team that hosts it), and one-to-one and group chats \
                 only in the named people's mailboxes, which may also hold copies of \
                 older private-channel posts"
            ),
            "{both}"
        );
        let teams = warning(Some(&list(vec![team])));
        assert!(
            teams.ends_with(
                "(for a shared channel, name the team that hosts it); this search names no \
                 person, so no one-to-one or group chats are searched"
            ),
            "{teams}"
        );
        let people = warning(Some(&list(vec![person])));
        assert!(
            people.ends_with(
                "this search names no team, so no team's group mailbox is searched: no posts in \
                 standard Teams channels are found, and in field checks neither were a \
                 shared-channel post or a new private-channel post (name the team that hosts \
                 the channel with --team); one-to-one and group chats are searched only in the \
                 named people's mailboxes, which may also hold copies of older private-channel \
                 posts"
            ),
            "{people}"
        );
        for text in [&tenant, &both, &teams, &people] {
            assert!(!text.contains("untested"), "{text}");
        }
        assert!(channel_warning("\"orders-api\" AND kind:email", None).is_none());
    }
}

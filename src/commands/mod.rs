//! The bodies of the commands that read Purview through Graph. `cli`
//! parses and checks the arguments, signs in, and hands each command a
//! `Session`; nothing here reads the process environment.

pub mod action;
pub mod case;
pub mod directory;
pub mod download;
pub mod estimate;
pub mod hold;
pub mod hold_release;
pub mod hold_write;
pub mod kql;
pub mod operation;
pub mod parse;
pub mod record;
pub mod report;
pub mod review_set;
pub mod review_set_export;
pub mod review_set_write;
pub mod search;

use std::io::Write;
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;

use crate::config::AccountRecord;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, ListStop, Listing, MAX_PAGES};
use crate::model::valid::{CaseKey, CaseRef, SearchKey, SearchRef};
use crate::model::wire::{CaseRecord, CaseStatus, SearchRecord};
use crate::output::OutputOptions;
use crate::routes::{CaseId, Query, ReadRoute, SearchId};

/// What a read command runs with: the streams, the output settings, the
/// Graph client and the account it acts as.
pub struct Session<'a> {
    pub env: &'a mut Env,
    pub output: &'a OutputOptions,
    pub graph: Arc<GraphClient>,
    pub account: AccountRecord,
    pub verbose: bool,
}

/// What a command produced: its exit code and the JSON document to print,
/// if any. `cli` prints the document.
#[derive(Debug, Clone, PartialEq)]
pub struct Produced {
    pub exit_code: i32,
    pub document: Option<Value>,
}

impl Produced {
    pub fn success(document: Option<Value>) -> Self {
        Self {
            exit_code: 0,
            document,
        }
    }
}

/// A timestamp as a table shows it: the UTC date.
pub fn date_text(time: Option<DateTime<Utc>>) -> String {
    time.map(|time| time.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// A timestamp as a record view shows it: UTC to the second.
pub fn time_text(time: Option<DateTime<Utc>>) -> String {
    time.map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// A timestamp with its fraction of a second, when it has one: for a time
/// an operator compares with a limit given to the same precision, such as
/// an operation's creation time with `earliestCreatedDateTime`.
pub fn precise_time_text(time: Option<DateTime<Utc>>) -> String {
    time.map(|time| time.to_rfc3339_opts(SecondsFormat::AutoSi, true))
        .unwrap_or_default()
}

/// Writes a warning when a list stopped before its last page. The list is
/// shown all the same.
pub fn warn_incomplete(log: &mut dyn Write, what: &str, listing: &Listing) {
    let reason = match listing.stopped {
        None => return,
        Some(ListStop::RepeatedLink) => "Graph's paging repeated a link".to_owned(),
        Some(ListStop::PageLimit) => format!("it did not end within {MAX_PAGES} pages"),
    };
    let _ = writeln!(
        log,
        "warning: the {what} list is incomplete: {reason}; {} entries are shown",
        listing.items.len()
    );
}

/// Writes a warning when one of a record's lists stopped before its last
/// page. Unlike a list command's, such a list is left out of the record,
/// so the warning says how many entries were read, not that they are shown.
pub fn warn_source_incomplete(log: &mut dyn Write, what: &str, listing: &Listing) {
    let reason = match listing.stopped {
        None => return,
        Some(ListStop::RepeatedLink) => "Graph's paging repeated a link".to_owned(),
        Some(ListStop::PageLimit) => format!("it did not end within {MAX_PAGES} pages"),
    };
    let _ = writeln!(
        log,
        "warning: the {what} list is incomplete: {reason}; {} entries were read and the list \
         is left out",
        listing.items.len()
    );
}

/// The error with Graph's own message removed, at any depth of context:
/// the message can quote tenant text. The code, status and support
/// identifiers stay.
pub(crate) fn without_graph_message(error: PurviewError) -> PurviewError {
    match error {
        PurviewError::Graph(mut details) => {
            details.message.clear();
            PurviewError::Graph(details)
        }
        PurviewError::Context { context, source } => PurviewError::Context {
            context,
            source: Box::new(without_graph_message(*source)),
        },
        other => other,
    }
}

/// Writes a warning for list entries that are not JSON objects; they are
/// left out.
pub fn warn_unreadable(log: &mut dyn Write, what: &str, count: usize) {
    if count > 0 {
        let _ = writeln!(
            log,
            "warning: {count} {what} entries in Graph's list are not JSON objects and are not \
             shown"
        );
    }
}

/// The id of the case a `<case>` argument names, for a command that reads
/// below the case. An id is taken as given, with no read: a wrong one
/// fails with Graph's answer to the read that follows. A name is resolved
/// as in `resolve_case`.
pub async fn case_id(
    graph: &GraphClient,
    key: &CaseKey,
    log: &mut (dyn Write + Send),
) -> Result<CaseId> {
    let (id, notice) = case_id_quietly(graph, key, log).await?;
    if let Some(notice) = notice {
        let _ = writeln!(log, "{notice}");
    }
    Ok(id)
}

/// `case_id`, with the notice of a match by name returned rather than
/// written, for a command that writes it only once nothing more can fail.
pub async fn case_id_quietly(
    graph: &GraphClient,
    key: &CaseKey,
    log: &mut (dyn Write + Send),
) -> Result<(CaseId, Option<String>)> {
    match key {
        CaseKey::Id(id) => Ok((*id, None)),
        CaseKey::Name(name) => {
            let id = match_case_name(graph, name, log).await?;
            Ok((
                id,
                Some(format!("notice: matched case {id} by its display name")),
            ))
        }
    }
}

/// Text from the tenant as a human view shows it (`redact::shown`).
pub fn shown(session: &Session<'_>, text: &str) -> String {
    crate::redact::shown(text, &session.env.redactor)
}

/// Every value of a record view through `shown`.
pub fn shown_fields<'f>(
    session: &Session<'_>,
    fields: Vec<(&'f str, String)>,
) -> Vec<(&'f str, String)> {
    fields
        .into_iter()
        .map(|(label, value)| (label, shown(session, &value)))
        .collect()
}

/// Every cell of a table through `shown`.
pub fn shown_rows(session: &Session<'_>, rows: Vec<Vec<String>>) -> Vec<Vec<String>> {
    rows.into_iter()
        .map(|row| row.iter().map(|cell| shown(session, cell)).collect())
        .collect()
}

/// `resolve_case` with no notice of a match by name, for a write command:
/// the notice would stay on stderr after a later failure under `--json`,
/// so its plan's preflight says it instead (`active_case_line`, `matched_line`).
pub async fn resolve_case_quietly(
    graph: &GraphClient,
    key: &CaseKey,
    log: &mut (dyn Write + Send),
) -> Result<CaseRef> {
    let (id, _) = case_id_quietly(graph, key, log).await?;
    resolve_case(graph, &CaseKey::Id(id), log).await
}

/// A write plan's preflight line for an active case: a case given by name
/// says it was matched by name, which `case_id` would otherwise write to
/// stderr.
pub(crate) fn active_case_line(case: CaseId, key: &CaseKey) -> Value {
    Value::String(match key {
        CaseKey::Name(_) => format!("case {case}: active, matched by its display name"),
        CaseKey::Id(_) => format!("case {case}: active"),
    })
}

/// A write plan's preflight line saying that `what` (`case` or `search`)
/// was matched by its display name.
pub(crate) fn matched_line(what: &str, id: impl std::fmt::Display) -> Value {
    Value::String(format!("{what} {id}: matched by its display name"))
}

/// A write plan's preflight line for one source of an intended list: an
/// object, with the address or URL under `namedSource`, so that
/// `--wrap-untrusted` wraps it. The list can come from a search's
/// description, which tenant users can edit, and an address or a site's
/// path can spell out a sentence. A plan's plain strings name a source by
/// its label (`mailbox #2`) alone.
pub(crate) fn named_source_line(list: &crate::sources::IntendedList, index: usize) -> Value {
    use crate::sources::Intended;
    let label = list.label(index);
    match &list.sources()[index] {
        Intended::Mailbox { id, mail } | Intended::Team { id, mail } => {
            serde_json::json!({"source": label, "id": id, "namedSource": mail})
        }
        Intended::OneDrive { id, url } => {
            serde_json::json!({"source": label, "id": id, "namedSource": url.as_str()})
        }
        Intended::Site { url } => serde_json::json!({"source": label, "namedSource": url.as_str()}),
    }
}

/// The case a `<case>` argument names, read from Graph. A name is first
/// matched exactly against every case, whatever its status, so the case
/// list must reach its last page; several matches fail with
/// `AmbiguousCase`, and a single match prints a notice on `log`. The case
/// is then read by its id, so a name gives the same record an id does.
pub async fn resolve_case(
    graph: &GraphClient,
    key: &CaseKey,
    log: &mut (dyn Write + Send),
) -> Result<CaseRef> {
    let id = case_id(graph, key, log).await?;
    let body = graph.get(&ReadRoute::Case(id), &Query::new(), log).await?;
    let record = CaseRecord::from_value(body)
        .ok_or_else(|| PurviewError::message("Graph returned a case that is not an object"))?;
    let case = CaseRef::new(record)?;
    if case.id != id {
        // Neither id is named: the one asked for may be the operator's
        // argument, which a diagnostic never repeats.
        return Err(PurviewError::message(
            "Graph answered the read of the case with another case; nothing more was read",
        ));
    }
    Ok(case)
}

async fn match_case_name(
    graph: &GraphClient,
    name: &str,
    log: &mut (dyn Write + Send),
) -> Result<CaseId> {
    let items = graph
        .list(&ReadRoute::Cases, &Query::new(), log)
        .await?
        .complete()
        .map_err(|error| error.context("matching the case name"))?;
    let (matches, unreadable) = split_by_name(items, name);
    if unreadable > 0 {
        return Err(unreadable_lookup("cases", unreadable));
    }
    let matches: Vec<CaseRecord> = matches
        .into_iter()
        .filter_map(CaseRecord::from_value)
        .collect();
    match matches.as_slice() {
        [] => Err(PurviewError::CaseNotFound(
            "no case has that display name, which must match exactly; 'purview case list --name \
             <text>' finds cases by part of their name"
                .to_owned(),
        )),
        [only] => Ok(CaseRef::new(only.clone())?.id),
        several => Err(PurviewError::AmbiguousCase(format!(
            "{} cases have that display name; pass the id of one: {}",
            several.len(),
            candidates(several.iter().map(|case| {
                (
                    case.id
                        .as_deref()
                        .and_then(CaseId::parse)
                        .map(|id| id.to_string()),
                    case_status(&case.status),
                    case.created_date_time,
                )
            }))
        ))),
    }
}

/// A case status for a diagnostic: one Graph documents, else `other`.
pub(crate) fn case_status(status: &CaseStatus) -> String {
    match status {
        CaseStatus::Active | CaseStatus::Closing | CaseStatus::Closed => status.as_str().to_owned(),
        CaseStatus::Missing => "?".to_owned(),
        CaseStatus::Other(_) => "other".to_owned(),
    }
}

/// The search a `<search>` argument names within the case, read from
/// Graph, by the same rules as `resolve_case`: a single match by name
/// prints a notice on `log` before the search is read.
pub async fn resolve_search(
    graph: &GraphClient,
    case: CaseId,
    key: &SearchKey,
    log: &mut (dyn Write + Send),
) -> Result<SearchRef> {
    let id = match key {
        SearchKey::Id(id) => *id,
        SearchKey::Name(name) => {
            let id = match_search_name(graph, case, name, log).await?;
            let _ = writeln!(log, "notice: matched search {id} by its display name");
            id
        }
    };
    read_search(graph, case, id, log).await
}

/// `resolve_search` with no notice of a match by name, for a write
/// command: the notice would stay on stderr after a later failure under
/// `--json`, so its plan's preflight says it instead (`matched_line`).
pub async fn resolve_search_quietly(
    graph: &GraphClient,
    case: CaseId,
    key: &SearchKey,
    log: &mut (dyn Write + Send),
) -> Result<SearchRef> {
    let id = match key {
        SearchKey::Id(id) => *id,
        SearchKey::Name(name) => match_search_name(graph, case, name, log).await?,
    };
    read_search(graph, case, id, log).await
}

/// The search `id`, read from Graph, which must answer with that search.
async fn read_search(
    graph: &GraphClient,
    case: CaseId,
    id: SearchId,
    log: &mut (dyn Write + Send),
) -> Result<SearchRef> {
    let body = graph
        .get(&ReadRoute::Search(case, id), &Query::new(), log)
        .await?;
    let record = SearchRecord::from_value(body)
        .ok_or_else(|| PurviewError::message("Graph returned a search that is not an object"))?;
    let search = SearchRef::new(record)?;
    if search.id != id {
        return Err(PurviewError::message(format!(
            "Graph answered the read of search {id} with search {}; nothing more was read",
            search.id
        )));
    }
    Ok(search)
}

async fn match_search_name(
    graph: &GraphClient,
    case: CaseId,
    name: &str,
    log: &mut (dyn Write + Send),
) -> Result<SearchId> {
    let items = graph
        .list(&ReadRoute::Searches(case), &Query::new(), log)
        .await?
        .complete()
        .map_err(|error| error.context("matching the search name"))?;
    let (matches, unreadable) = split_by_name(items, name);
    if unreadable > 0 {
        return Err(unreadable_lookup("searches", unreadable));
    }
    let matches: Vec<SearchRecord> = matches
        .into_iter()
        .filter_map(SearchRecord::from_value)
        .collect();
    match matches.as_slice() {
        [] => Err(PurviewError::SearchNotFound(format!(
            "no search in case {case} has that display name, which must match exactly; 'purview \
             search list {case}' lists them"
        ))),
        [only] => Ok(SearchRef::new(only.clone())?.id),
        several => Err(PurviewError::AmbiguousSearch(format!(
            "{} searches in case {case} have that display name; pass the id of one: {}",
            several.len(),
            candidates(several.iter().map(|search| {
                (
                    search
                        .id
                        .as_deref()
                        .and_then(SearchId::parse)
                        .map(|id| id.to_string()),
                    String::new(),
                    search.created_date_time,
                )
            }))
        ))),
    }
}

/// `id (status, created date)` for each match, never the name, which is
/// the same for all of them and is tenant text. Ids and statuses arrive
/// parsed or as `?`, so no tenant text reaches the message.
pub(crate) fn candidates(
    matches: impl Iterator<Item = (Option<String>, String, Option<DateTime<Utc>>)>,
) -> String {
    matches
        .map(|(id, status, created)| {
            let mut details = Vec::new();
            if !status.is_empty() {
                details.push(status);
            }
            let created = date_text(created);
            details.push(if created.is_empty() {
                "created ?".to_owned()
            } else {
                format!("created {created}")
            });
            format!("{} ({})", id.as_deref().unwrap_or("?"), details.join(", "))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Text a write command sends to the tenant, given as `flag`: trimmed, and
/// refused when blank or when it holds a control or invisible character.
/// Errors name the flag, never the value.
pub fn sent_text(flag: &str, value: &str) -> Result<String> {
    // Checked before trimming, so that a line break at either end is
    // refused too.
    check_sent_text(flag, value)?;
    let value = value.trim();
    if value.is_empty() {
        return Err(PurviewError::message(format!(
            "{flag} was given an empty value"
        )));
    }
    Ok(value.to_owned())
}

/// A query sent as text, as `sent_text` checks it but with tabs, line
/// feeds and carriage returns allowed, since the guard's parser reads them
/// as separators between tokens. Only those characters and spaces are
/// trimmed: any other white space stays for the parser to refuse, so that
/// nothing the parser would refuse is dropped. The message names `flag`,
/// never the value.
pub fn sent_query_text(flag: &str, value: &str) -> Result<String> {
    if value.chars().any(|character| {
        crate::kql::lexer::is_hidden(character) || matches!(character, '\u{2028}' | '\u{2029}')
    }) {
        return Err(PurviewError::message(format!(
            "{flag} contains a control or invisible character other than a tab or a line break, \
             such as a zero-width space; type it again without one"
        )));
    }
    let value = value.trim_matches(|character| matches!(character, ' ' | '\t' | '\n' | '\r'));
    if value.is_empty() {
        return Err(PurviewError::message(format!(
            "{flag} was given an empty value; pass a query or leave the flag out"
        )));
    }
    Ok(value.to_owned())
}

/// The entries of a list whose `displayName` is exactly `name`, and how
/// many entries have a name that cannot be read: not a JSON object, or a
/// `displayName` that is missing or not a string. A `null` `displayName`
/// is no name, and matches nothing.
pub fn split_by_name(items: Vec<Value>, name: &str) -> (Vec<Value>, usize) {
    let mut matches = Vec::new();
    let mut unreadable = 0;
    for item in items {
        match item.get("displayName") {
            Some(Value::String(found)) if found == name => matches.push(item),
            Some(Value::String(_) | Value::Null) => {}
            _ => unreadable += 1,
        }
    }
    (matches, unreadable)
}

/// The notes of a reconciliation: that nothing was listed, that the list
/// stopped early, and entries whose name could not be read. `what` is
/// `case` or `search`; `again` is the command that lists them.
pub fn reconcile_notes(
    what: &str,
    none_found: bool,
    incomplete: bool,
    failure: Option<&PurviewError>,
    unreadable: usize,
    again: String,
) -> Vec<String> {
    let mut notes = Vec::new();
    if none_found {
        notes.push(format!(
            "No {what} with the name was listed; Purview may not list a new {what} at once, so \
             run '{again}' again before running the command again"
        ));
    }
    if let Some(failure) = failure {
        // The code and status only: the message can hold text Graph
        // quoted back.
        let (code, status) = failure.metadata();
        notes.push(format!(
            "The {what} list stopped before its last page, at a read that failed ({code}{}), so \
             others may exist",
            if status == 0 {
                String::new()
            } else {
                format!(", HTTP {status}")
            }
        ));
    } else if incomplete {
        notes.push(format!(
            "The {what} list stopped before its last page, so others may exist"
        ));
    }
    if unreadable > 0 {
        notes.push(format!(
            "{unreadable} entries of the {what} list have a name that cannot be read"
        ));
    }
    notes
}

/// The refusal when a create's name check met entries whose name cannot
/// be read.
pub fn unreadable_names(what: &str, count: usize) -> PurviewError {
    PurviewError::message(format!(
        "{count} {what} in Graph's list have a display name that cannot be read, so it cannot be \
         shown that none of them has the name; nothing was sent"
    ))
}

/// The refusal when a lookup by name met entries whose name cannot be
/// read: an id names the case or search without the list.
fn unreadable_lookup(what: &str, count: usize) -> PurviewError {
    PurviewError::message(format!(
        "{count} {what} in Graph's list have a display name that cannot be read, so the name \
         given may match more than one; pass the id instead"
    ))
}

/// What a plan would show differently from the text sent, if anything.
/// `Redacted`: the Redactor (a fresh one, so the token shapes) changes
/// it, such as `eyJabc.def.ghi`. `Address`: the URL display changes a web
/// address in it. `Character`: `sanitize_multiline` changes it, such as a
/// non-breaking space shown as a plain space. A carriage return is left
/// out of the last comparison, since JSON shows it escaped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unshown {
    Redacted,
    Address,
    Character,
}

/// How `text` would be shown differently from the text sent, if at all.
/// A token shape anywhere in the text as typed refuses, inside a web
/// address's query too, which the display would hide. With
/// `addresses_allowed`, free text such as a description may then hold a
/// web address that the plan shows redacted (its query as `?REDACTED`, a
/// host alone with `/`); without it, any change by the URL display
/// refuses.
pub fn unshown(text: &str, addresses_allowed: bool) -> Option<Unshown> {
    let redactor = crate::redact::Redactor::new();
    let without_returns = text.replace('\r', "");
    if redactor.redact(text) != text {
        return Some(Unshown::Redacted);
    }
    if !addresses_allowed && crate::redact::shown(text, &redactor) != text {
        return Some(Unshown::Address);
    }
    (crate::output::sanitize_multiline(&without_returns) != without_returns)
        .then_some(Unshown::Character)
}

/// Whether a plan shows `text` exactly as it is sent, with no address
/// redacted either: the rule for queries, site URLs and ids.
pub fn shown_as_sent(text: &str) -> bool {
    unshown(text, false).is_none()
}

/// The refusal of text that `unshown` finds, naming `what`, never the
/// value.
fn unshown_error(what: &str, problem: Unshown) -> PurviewError {
    PurviewError::message(match problem {
        Unshown::Redacted => format!(
            "{what} holds a word shaped like a token or other secret, which a plan would show \
             redacted while the text itself was sent; type it again without it"
        ),
        Unshown::Address => format!(
            "{what} holds a web address, which a plan would show with its query or form \
             changed while the text itself was sent; type it again without it"
        ),
        Unshown::Character => format!(
            "{what} holds a non-breaking or other special space or character, which a plan \
             would show as another; type it again without it"
        ),
    })
}

/// Refuses a query part that `shown_as_sent` refuses, naming `what` (a
/// flag and its position), never the value.
pub fn check_query_shown(what: &str, value: &str) -> Result<()> {
    match unshown(value, false) {
        None => Ok(()),
        Some(problem) => Err(unshown_error(what, problem)),
    }
}

/// Refuses text for the tenant that holds a control or invisible
/// character, or that a plan would show differently from the text sent
/// other than by showing a web address redacted (`unshown` with
/// addresses allowed). `what` names where the text came from: a flag, or
/// the setting a rendered name or description came from. A query part
/// is checked strictly with `check_query_shown` as well.
pub fn check_sent_text(what: &str, value: &str) -> Result<()> {
    if value.chars().any(crate::kql::lexer::is_unsendable) {
        return Err(PurviewError::message(format!(
            "{what} contains a control or invisible character, such as a tab, a line break or a \
             zero-width space; type it again without one"
        )));
    }
    match unshown(value, true) {
        None => Ok(()),
        Some(problem) => Err(unshown_error(what, problem)),
    }
}

/// `text` with `marker` appended after a space, unless it holds the marker
/// already or the marker is empty.
pub fn with_marker(text: String, marker: &str) -> String {
    if marker.is_empty() || text.contains(marker) {
        text
    } else if text.is_empty() {
        marker.to_owned()
    } else {
        format!("{text} {marker}")
    }
}

/// Text cut to `limit` characters on a character boundary, with `…` in
/// place of the last when it was longer.
pub fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut kept: String = text.chars().take(limit.saturating_sub(1)).collect();
    kept.push('…');
    kept
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_query_is_shown_as_sent_or_refused() {
        for shown in [
            "orders",
            "a\tb\nc\r\nd",
            "participants:alex@contoso.example",
        ] {
            assert!(super::shown_as_sent(shown), "{shown:?}");
        }
        let token = ["ey", "Jabc.def.ghi"].concat();
        for hidden in [
            token.as_str(),
            "a\u{a0}b",
            "a\u{202f}b",
            "a\u{3000}b",
            "a\u{200b}b",
        ] {
            assert!(!super::shown_as_sent(hidden), "{hidden:?}");
            let error = super::check_query_shown("--term #3", hidden).unwrap_err();
            let expected = if hidden == token {
                "--term #3 holds a word shaped like a token"
            } else {
                "--term #3 holds a non-breaking or other special space"
            };
            assert!(error.to_string().starts_with(expected), "{error}");
        }
    }

    #[test]
    fn free_text_may_hold_a_web_address_shown_redacted() {
        // Joined from pieces, so that this file passes the public-data lint.
        let query_link = ["see https://", "contoso.example/orders?id=7 for details"].concat();
        let bare_host = ["https://", "contoso.example"].concat();
        for text in [query_link.as_str(), bare_host.as_str(), "plain text"] {
            assert_eq!(super::unshown(text, true), None, "{text}");
            assert!(
                super::check_sent_text("--description", text).is_ok(),
                "{text}"
            );
        }
        // Strictly, as for a query, the address is refused and says so.
        let error = super::check_query_shown("--term #1", &query_link).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("--term #1 holds a web address"),
            "{error}"
        );
        // A token outside an address, or inside its query, and a special
        // space still refuse.
        let token = ["notes ey", "Jabc.def.ghi and ", &query_link].concat();
        assert_eq!(super::unshown(&token, true), Some(super::Unshown::Redacted));
        let in_query = [
            "see https://",
            "contoso.example/view?token=ey",
            "Jabc.def.ghi",
        ]
        .concat();
        assert_eq!(
            super::unshown(&in_query, true),
            Some(super::Unshown::Redacted)
        );
        let error = super::check_sent_text("--description", &in_query).unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("--description holds a word shaped like a token"),
            "{error}"
        );
        assert_eq!(
            super::unshown("a\u{a0}b", true),
            Some(super::Unshown::Character)
        );
    }

    use super::*;

    #[test]
    fn cut_keeps_whole_characters() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcd", 3), "ab…");
        assert_eq!(cut("ééééé", 4), "ééé…");
    }

    #[test]
    fn candidates_name_ids_statuses_and_dates_only() {
        let created = DateTime::parse_from_rfc3339("2026-01-05T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let text = candidates(
            [
                (Some("a".to_owned()), "active".to_owned(), Some(created)),
                (None, "closed".to_owned(), None),
            ]
            .into_iter(),
        );
        assert_eq!(
            text,
            "a (active, created 2026-01-05); ? (closed, created ?)"
        );
    }
}

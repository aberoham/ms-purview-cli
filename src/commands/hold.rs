//! `hold list` and `hold get` (`docs/SPEC.md` section 3.5, phase 8):
//! read-only views of a case's hold policies. Nothing here places,
//! changes or releases a hold.

use std::io::Write;

use serde_json::{json, Value};

use super::case::{failure_parts, failure_text};
use super::{
    candidates, case_id_quietly, cut, date_text, shown, shown_fields, time_text, warn_unreadable,
    without_graph_message, Produced, Session,
};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, ListStop, Listing, MAX_PAGES};
use crate::holds::{self, HoldFound, Kind};
use crate::model::valid::{CaseKey, HoldKey};
use crate::model::wire::{identity, HoldRecord};
use crate::output::{sanitize, write_fields, write_rows, OutputFormat};
use crate::routes::{CaseId, HoldId, HoldSources, Query, ReadRoute};

pub const LIST_COLUMNS: &[&str] = &[
    "ID", "NAME", "STATUS", "ENABLED", "CREATED", "MARKED", "QUERY",
];
/// The `QUERY` column's width; JSON keeps the whole query.
pub const QUERY_WIDTH: usize = 80;
/// The `QUERY` cell of a hold with no query, which holds all content in
/// its sources (Docs).
const ALL_CONTENT: &str = "(all content)";
/// The `QUERY` cell of a hold whose `contentQuery` is neither a string nor
/// `null`: the tool cannot tell what it holds, so it never reads as all
/// content.
const UNREADABLE: &str = "(unreadable)";
/// The `QUERY` cell of a listed hold that could not be read by its id:
/// the list answer's empty `contentQuery` says nothing (Observed), so it
/// never reads as all content.
const UNREAD: &str = "(unread)";

/// A hold's `contentQuery` as a human view reads it, from the raw record:
/// missing, `null` or blank is no query; any other non-string is
/// unreadable.
enum QueryShown<'a> {
    AllContent,
    Text(&'a str),
    Unreadable,
}

fn query_shown(hold: &HoldRecord) -> QueryShown<'_> {
    match hold.raw.get("contentQuery") {
        None | Some(Value::Null) => QueryShown::AllContent,
        Some(Value::String(query)) if query.trim().is_empty() => QueryShown::AllContent,
        Some(Value::String(query)) => QueryShown::Text(query),
        Some(_) => QueryShown::Unreadable,
    }
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "?",
    }
}

/// Whether the description holds `naming.marker`, for information only.
fn marked(hold: &HoldRecord, marker: &str) -> bool {
    !marker.is_empty()
        && hold
            .description
            .as_deref()
            .is_some_and(|description| description.contains(marker))
}

/// `hold list <case>`: every hold policy, read to the last page, then each
/// read by its id. Graph's list answer gives every hold `status: null`
/// and an empty `contentQuery`, even a query hold whose read by id gives
/// both (Observed, `docs/api-notes.md`), so the status, the query and
/// `isEnabled` come only from the read by id, and JSON gives the record
/// that read returned. A list that stops early, or whose later page fails,
/// is exit 4 with `ListIncomplete` and the pages read; a hold that cannot
/// be read by its id is exit 4 with `HoldNotRead`, shown with an unknown
/// status and query; a first page that fails is the command's error.
pub async fn list(session: &mut Session<'_>, case: &CaseKey, marker: &str) -> Result<Produced> {
    let (case, case_notice) = find_case(session, case).await?;
    let (listing, failure) = session
        .graph
        .list_partial(
            &ReadRoute::LegalHolds(case),
            &Query::new(),
            &mut session.env.stderr,
        )
        .await
        .map_err(without_graph_message)?;
    // A broken sign-in on a later page is the command's error, not a gap.
    let failure = match failure {
        Some(error) if error.is_token_unavailable() => return Err(error),
        other => other,
    };
    let gap = match (&failure, listing.stopped) {
        (Some(error), _) => Some(format!("a read failed ({})", failure_text(error))),
        (None, Some(ListStop::RepeatedLink)) => Some("Graph's paging repeated a link".to_owned()),
        (None, Some(ListStop::PageLimit)) => {
            Some(format!("it did not end within {MAX_PAGES} pages"))
        }
        (None, None) => None,
    };
    let total = listing.items.len();
    let entries: Vec<HoldRecord> = listing
        .items
        .into_iter()
        .filter_map(HoldRecord::from_value)
        .collect();
    let unreadable = total - entries.len();
    // Every read comes before the first line on stderr, so that a broken
    // sign-in under `--json` leaves it empty.
    let holds = read_each(session, case, entries).await?;
    write_notice(session, case_notice);
    warn_unreadable(&mut session.env.stderr, "hold", unreadable);
    let mut reasons = Vec::new();
    if let Some(gap) = gap {
        reasons.push(json!({
            "code": "ListIncomplete",
            "message": format!(
                "the hold list of case {case} was not read to its last page: {gap}"
            ),
        }));
    }
    for (position, hold) in holds.iter().enumerate() {
        if let Some(unread) = &hold.unread {
            reasons.push(json!({
                "code": "HoldNotRead",
                "message": unread_reason(position, hold, unread),
            }));
        }
    }
    for reason in &reasons {
        let _ = writeln!(
            session.env.stderr,
            "warning: {}",
            reason["message"].as_str().unwrap_or_default()
        );
    }
    let exit_code = if reasons.is_empty() { 0 } else { 4 };
    if session.output.format == OutputFormat::Json {
        return list_json(session, holds, reasons);
    }
    let rows: Vec<Vec<String>> = holds
        .iter()
        .map(|hold| list_row(session, hold, marker))
        .collect();
    write_rows(&mut session.env.stdout, session.output, LIST_COLUMNS, &rows)?;
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// A listed hold after its read by id: the record that read returned, or
/// the list entry with why it was not read.
struct Listed {
    record: HoldRecord,
    unread: Option<Unread>,
}

/// Why a listed hold was not read by its id: the error's code and HTTP
/// status (0 when no answer gave one), never Graph's message.
struct Unread {
    code: String,
    status: u16,
    /// The id could not be used in a request path, so no read was sent.
    no_usable_id: bool,
}

/// Reads each listed hold by its id, one at a time (a case has few holds).
/// An entry whose id `HoldId::parse` refuses is not read. A broken sign-in
/// is the command's error; any other failure, an answer that is not an
/// object or that carries another id, leaves the list entry with an
/// `Unread`.
async fn read_each(
    session: &mut Session<'_>,
    case: CaseId,
    entries: Vec<HoldRecord>,
) -> Result<Vec<Listed>> {
    let mut holds = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(id) = entry.id.as_deref().and_then(HoldId::parse) else {
            holds.push(Listed {
                record: entry,
                unread: Some(Unread {
                    code: "HoldNotRead".to_owned(),
                    status: 0,
                    no_usable_id: true,
                }),
            });
            continue;
        };
        let read = read_by_id(&session.graph, case, &id, &mut session.env.stderr).await;
        holds.push(match read {
            Ok(record) => Listed {
                record,
                unread: None,
            },
            Err(error) if error.is_token_unavailable() => return Err(error),
            Err(error) => {
                // An answer that is not an object, or that `read_by_id`
                // refuses for another id, has no code of Graph's, so it is
                // `HoldNotRead`.
                let (code, status) = match error {
                    PurviewError::Message(_) | PurviewError::GraphBodyNotObject { .. } => {
                        ("HoldNotRead".to_owned(), 0)
                    }
                    error => failure_parts(&error),
                };
                Listed {
                    record: entry,
                    unread: Some(Unread {
                        code,
                        status,
                        no_usable_id: false,
                    }),
                }
            }
        });
    }
    Ok(holds)
}

/// The `HoldNotRead` reason of a listed hold: by its id only when it is a
/// hyphenated GUID, the form Graph gives (Observed, PR 8.0a), else by its
/// position in the list, since an opaque id can hold tenant text such as an
/// address.
fn unread_reason(position: usize, hold: &Listed, unread: &Unread) -> String {
    let unknown = "so its status, query and enabled state are unknown";
    if unread.no_usable_id {
        return format!(
            "hold #{} in the list has no id that can be used in a request path, so it was not \
             read by its id, {unknown}",
            position + 1
        );
    }
    let id = hold
        .record
        .id
        .as_deref()
        .and_then(HoldId::parse)
        .filter(HoldId::is_hyphenated_guid)
        .map_or_else(
            || format!("#{} in the list", position + 1),
            |id| id.to_string(),
        );
    let failure = if unread.status == 0 {
        unread.code.clone()
    } else {
        format!("{}, HTTP {}", unread.code, unread.status)
    };
    format!("hold {id} could not be read by its id ({failure}), {unknown}")
}

/// `hold list`'s JSON: each hold's record as its read by id returned it,
/// or, for a hold not read, the list entry without `status`, `contentQuery`
/// and `isEnabled`, which come only from the read by id, with `readError`;
/// and the
/// reasons under `outcome`, the envelope whole on exit 4.
fn list_json(
    session: &mut Session<'_>,
    holds: Vec<Listed>,
    reasons: Vec<Value>,
) -> Result<Produced> {
    let count = holds.len();
    let raw: Vec<Value> = holds
        .into_iter()
        .map(|hold| {
            let mut raw = hold.record.raw;
            if let (Some(unread), Value::Object(object)) = (hold.unread, &mut raw) {
                for key in ["status", "contentQuery", "isEnabled"] {
                    object.remove(key);
                }
                object.insert(
                    "readError".into(),
                    json!({"code": unread.code, "status": unread.status}),
                );
            }
            raw
        })
        .collect();
    let exit_code = if reasons.is_empty() { 0 } else { 4 };
    let mut output = session.output.clone();
    if exit_code != 0 {
        output.results_only = false;
    }
    let mut document =
        output.untrusted_json_value(Value::Array(raw), count, &session.env.redactor)?;
    if !reasons.is_empty() {
        document["outcome"] = json!({"code": "Incomplete", "reasons": reasons});
    }
    Ok(Produced {
        exit_code,
        document: Some(document),
    })
}

/// The case `key` names, with the notice of a match by name held back for
/// `write_notice`, so that a later failure under `--json` leaves stderr
/// empty. Graph's message is dropped from the error, as from every hold
/// read; a broken sign-in keeps its own error.
async fn find_case(session: &mut Session<'_>, key: &CaseKey) -> Result<(CaseId, Option<String>)> {
    case_id_quietly(&session.graph, key, &mut session.env.stderr)
        .await
        .map_err(without_graph_message)
}

fn write_notice(session: &mut Session<'_>, notice: Option<String>) {
    if let Some(notice) = notice {
        let _ = writeln!(session.env.stderr, "{notice}");
    }
}

/// One row of `hold list`. The status, `ENABLED` and the query come from
/// the read by id; a hold not read shows `?`, `?` and `(unread)`. The
/// query is redacted and sanitised before it is cut, as `search list`
/// does.
fn list_row(session: &Session<'_>, listed: &Listed, marker: &str) -> Vec<String> {
    let hold = &listed.record;
    let read = listed.unread.is_none();
    let status = hold.status.as_deref().filter(|_| read).unwrap_or("?");
    let query = if read {
        match query_shown(hold) {
            QueryShown::Text(query) => cut(&sanitize(&shown(session, query)), QUERY_WIDTH),
            QueryShown::AllContent => ALL_CONTENT.to_owned(),
            QueryShown::Unreadable => UNREADABLE.to_owned(),
        }
    } else {
        UNREAD.to_owned()
    };
    vec![
        shown(
            session,
            hold.id
                .as_deref()
                .filter(|id| !id.is_empty())
                .unwrap_or("?"),
        ),
        shown(
            session,
            hold.display_name
                .as_deref()
                .filter(|name| !name.is_empty())
                .unwrap_or("?"),
        ),
        shown(session, status),
        yes_no(hold.is_enabled.filter(|_| read)).to_owned(),
        date_text(hold.created_date_time),
        yes_no(Some(marked(hold, marker))).to_owned(),
        query,
    ]
}

/// The policy `id` read by its id. An answer that is not an object, or
/// that carries another id or none, is refused with fixed text. Graph's
/// message is dropped from the error.
async fn read_by_id(
    graph: &GraphClient,
    case: CaseId,
    id: &HoldId,
    log: &mut (dyn Write + Send),
) -> Result<HoldRecord> {
    let body = graph
        .get(&ReadRoute::LegalHold(case, id.clone()), &Query::new(), log)
        .await
        .map_err(without_graph_message)?;
    let record = HoldRecord::from_value(body)
        .ok_or_else(|| PurviewError::message("Graph returned a hold that is not an object"))?;
    if record.id.as_deref() != Some(id.as_str()) {
        return Err(PurviewError::message(
            "Graph answered the read of the hold with another hold, or with no id; nothing more \
             was read",
        ));
    }
    Ok(record)
}

/// The hold `key` names in the case, found in the case's hold list read to
/// its last page, then read by its id. The list must read cleanly: an
/// entry that is not an object or whose `id` is not a non-empty string
/// refuses the lookup with `HoldPrecheckFailed`, as does a later page that
/// fails or a list that stops early. A matched id that `HoldId::parse`
/// refuses is `HoldPrecheckFailed` too; an unmatched one does not matter.
/// A first page that fails is Graph's error, as in the case and search
/// lookups. `--hold-id` matches ids only; `<hold>` one policy's id or one
/// policy's name. No match is `HoldNotFound`; several are `AmbiguousHold`,
/// listing ids and creation dates, never a name. An answer that
/// carries another id refuses. From then on the id alone is used. Graph's
/// own message is dropped from every error here, since it can quote
/// tenant text. The third value says whether the hold was matched by its
/// name; the caller writes that notice once nothing more can fail, so
/// that a failure under `--json` leaves stderr empty.
pub async fn resolve_hold(
    graph: &GraphClient,
    case: CaseId,
    key: &HoldKey,
    log: &mut (dyn Write + Send),
) -> Result<(HoldId, HoldRecord, bool)> {
    let (id, record, by_name, _) = resolve_hold_listed(graph, case, key, log).await?;
    Ok((id, record, by_name))
}

/// As `resolve_hold`, also giving every entry of the case's hold list as
/// read to find the hold, so that a caller needs no second read of it
/// (`hold release`'s warning about the case's other holds).
pub async fn resolve_hold_listed(
    graph: &GraphClient,
    case: CaseId,
    key: &HoldKey,
    log: &mut (dyn Write + Send),
) -> Result<(HoldId, HoldRecord, bool, Vec<Value>)> {
    let (listing, failure) = graph
        .list_partial(&ReadRoute::LegalHolds(case), &Query::new(), log)
        .await
        .map_err(|error| {
            without_graph_message(error).context("finding the hold in the case's hold list")
        })?;
    let incomplete = |why: String| {
        PurviewError::HoldPrecheckFailed(format!(
            "the hold list of case {case} cannot be read in full, so the hold cannot be found \
             with certainty: {why}"
        ))
    };
    let items = match failure {
        Some(error) if error.is_token_unavailable() => return Err(error),
        // The code and status only: the message can hold text Graph
        // quoted back.
        Some(error) => {
            return Err(incomplete(format!(
                "a read failed ({})",
                failure_text(&error)
            )))
        }
        None => listing
            .complete()
            .map_err(|error| incomplete(error.to_string()))?,
    };
    let (matched, by_name) = matching(case, items.clone(), key)?;
    let id = match matched.as_slice() {
        [] => return Err(not_found(case, key)),
        [only] => only.id.as_deref().and_then(HoldId::parse).ok_or_else(|| {
            PurviewError::HoldPrecheckFailed(format!(
                "the matching hold's id in case {case} cannot be used in a request path; \
                 'purview hold list {case}' shows the hold"
            ))
        })?,
        several => {
            return Err(PurviewError::AmbiguousHold(format!(
                "{} holds in case {case} match; pass one with --hold-id: {}",
                several.len(),
                candidates(several.iter().map(|hold| {
                    (
                        hold.id
                            .as_deref()
                            .and_then(HoldId::parse)
                            .map(|id| id.to_string()),
                        // No status: the list answer leaves it `null`
                        // (Observed, `docs/api-notes.md`).
                        String::new(),
                        hold.created_date_time,
                    )
                }))
            )));
        }
    };
    let record = read_by_id(graph, case, &id, log).await?;
    Ok((id, record, by_name, items))
}

/// The entries of the hold list that `key` selects, and whether the one
/// match (if one) was selected by its name rather than its id.
fn matching(case: CaseId, items: Vec<Value>, key: &HoldKey) -> Result<(Vec<HoldRecord>, bool)> {
    let mut bad_ids = 0;
    let mut bad_names = 0;
    let mut matched = Vec::new();
    let mut by_id = false;
    for item in items {
        let usable_id = matches!(item.get("id"), Some(Value::String(id)) if !id.is_empty());
        let Some(hold) = HoldRecord::from_value(item).filter(|_| usable_id) else {
            bad_ids += 1;
            continue;
        };
        let raw_name = hold.raw.get("displayName");
        // As `split_by_name`: a missing name, or one of another type,
        // cannot be read; `null` is no name.
        if !matches!(raw_name, Some(Value::Null | Value::String(_))) {
            bad_names += 1;
        }
        let id = hold.id.as_deref().unwrap_or_default();
        let (id_hit, name_hit) = match key {
            HoldKey::Id(wanted) => (id == wanted.as_str(), false),
            HoldKey::IdOrName(text) => (id == text, hold.display_name.as_deref() == Some(text)),
        };
        if id_hit || name_hit {
            by_id |= id_hit;
            matched.push(hold);
        }
    }
    if bad_ids > 0 {
        return Err(PurviewError::HoldPrecheckFailed(format!(
            "{bad_ids} entries of the hold list of case {case} are not JSON objects or have no \
             usable id, so the hold cannot be found with certainty"
        )));
    }
    if bad_names > 0 && matches!(key, HoldKey::IdOrName(_)) {
        return Err(PurviewError::HoldPrecheckFailed(format!(
            "{bad_names} entries of the hold list of case {case} have a display name that cannot \
             be read, so the name given may match more than one; pass --hold-id instead"
        )));
    }
    let by_name = matched.len() == 1 && !by_id;
    Ok((matched, by_name))
}

/// `hold get` has no signed-in account in hand when it looks the hold up,
/// so its hint names no account; `hold source add` gives its own command
/// through `not_found_listing`.
fn not_found(case: CaseId, key: &HoldKey) -> PurviewError {
    not_found_listing(case, key, &format!("purview hold list {case}"))
}

/// `HoldNotFound` for `key` in `case`, naming `list_command` as the
/// command that lists the case's holds.
pub fn not_found_listing(case: CaseId, key: &HoldKey, list_command: &str) -> PurviewError {
    PurviewError::HoldNotFound(match key {
        HoldKey::Id(_) => format!(
            "no hold in case {case} has that id; --hold-id matches ids only, never a name; \
             '{list_command}' lists them"
        ),
        HoldKey::IdOrName(_) => format!(
            "no hold in case {case} has that id or display name, which must match exactly; \
             '{list_command}' lists them"
        ),
    })
}

/// One source list of the hold as `hold get` read it: its entries when
/// read to the last page.
struct SourceRead {
    kind: Kind,
    items: Option<Vec<Value>>,
    /// The human view's count: `N`, `N or more` or `unknown`.
    count: String,
}

/// `hold get <case> (<hold> | --hold-id ID)`: the policy, read again by
/// id, with both source lists read to their last pages and put on the
/// record under Graph's names, and the tool's own keys `scope` (with
/// `scopeReason` when it is `null`), `sourceCheck` when the description
/// holds a hold list, and `effective` with `effectiveReasons`. A source
/// list that cannot be read, or stops early, is a warning and is removed
/// from the JSON; a token that cannot be had is the command's error.
pub async fn get(
    session: &mut Session<'_>,
    case: &CaseKey,
    key: &HoldKey,
    marker: &str,
) -> Result<Produced> {
    let (case, case_notice) = find_case(session, case).await?;
    let (id, hold, by_name) =
        resolve_hold(&session.graph, case, key, &mut session.env.stderr).await?;
    let reads = read_sources(session, case, &id).await?;
    // Written only now: a broken sign-in during the source reads is the
    // command's error, and under `--json` a failure leaves stderr empty.
    write_notice(session, case_notice);
    if by_name {
        let _ = writeln!(
            session.env.stderr,
            "notice: matched hold {} by its display name",
            sanitize(id.as_str())
        );
    }
    let mut record = hold.raw.clone();
    let [users, sites] = &reads;
    let (users_items, sites_items) = (users.items.as_deref(), sites.items.as_deref());
    if let Value::Object(object) = &mut record {
        for read in &reads {
            let key = read.kind.list_name();
            match &read.items {
                Some(items) => {
                    object.insert(key.to_owned(), Value::Array(items.clone()));
                }
                None => {
                    object.remove(key);
                    object.remove(&format!("{key}@odata.context"));
                }
            }
        }
        match holds::scope(users_items, sites_items) {
            Ok(scope) => {
                object.insert("scope".into(), scope);
            }
            Err(reason) => {
                object.insert("scope".into(), Value::Null);
                object.insert("scopeReason".into(), json!(reason));
            }
        }
        match holds::find(hold.description.as_deref()) {
            HoldFound::None => {}
            HoldFound::One(list) => {
                object.insert(
                    "sourceCheck".into(),
                    holds::source_check(
                        &list,
                        hold.raw.get("contentQuery"),
                        users_items,
                        sites_items,
                    ),
                );
            }
            HoldFound::Malformed => {
                let _ = writeln!(
                    session.env.stderr,
                    "warning: the hold's description holds a hold-list marker but not exactly \
                     one well-formed list, so no source check was made"
                );
                object.insert("sourceCheck".into(), Value::Null);
            }
        }
        let reasons = holds::not_effective(&hold.raw, users_items, sites_items);
        object.insert("effective".into(), json!(reasons.is_empty()));
        object.insert("effectiveReasons".into(), json!(reasons));
    }
    if session.output.format == OutputFormat::Json {
        return Ok(Produced::success(Some(
            session
                .output
                .untrusted_json_value(record, 1, &session.env.redactor)?,
        )));
    }
    human(session, case, &hold, &record, &reads, marker)?;
    Ok(Produced::success(None))
}

/// Both source lists of the hold, read at once through paging links to
/// each list alone.
async fn read_sources(
    session: &mut Session<'_>,
    case: CaseId,
    id: &HoldId,
) -> Result<[SourceRead; 2]> {
    let graph = &session.graph;
    let mut logs: [Vec<u8>; 2] = Default::default();
    let [first, second] = &mut logs;
    let users_route = ReadRoute::LegalHoldSources(case, id.clone(), HoldSources::User);
    let sites_route = ReadRoute::LegalHoldSources(case, id.clone(), HoldSources::Site);
    let query = Query::new();
    let (users, sites) = tokio::join!(
        graph.list(&users_route, &query, first),
        graph.list(&sites_route, &query, second),
    );
    for log in &logs {
        session.env.stderr.write_all(log)?;
    }
    let mut reads = vec![users, sites];
    if let Some(position) = reads
        .iter()
        .position(|read| read.as_ref().is_err_and(PurviewError::is_token_unavailable))
    {
        reads.swap_remove(position)?;
    }
    let mut out = Vec::new();
    for (kind, read) in [Kind::User, Kind::Site].into_iter().zip(reads) {
        let key = kind.list_name();
        out.push(match read {
            Err(error) => {
                // The code and status only: Graph's message can quote
                // tenant text.
                let _ = writeln!(
                    session.env.stderr,
                    "warning: could not read the hold's {key} ({})",
                    failure_text(&error)
                );
                SourceRead {
                    kind,
                    items: None,
                    count: "unknown".to_owned(),
                }
            }
            Ok(listing) => {
                warn_sources_incomplete(&mut session.env.stderr, key, &listing);
                let count = listing.items.len();
                match listing.stopped {
                    None => SourceRead {
                        kind,
                        items: Some(listing.items),
                        count: count.to_string(),
                    },
                    Some(_) => SourceRead {
                        kind,
                        items: None,
                        count: format!("{count} or more"),
                    },
                }
            }
        });
    }
    let [users, sites]: [SourceRead; 2] = out
        .try_into()
        .map_err(|_| PurviewError::message("the hold's source lists were not both read"))?;
    Ok([users, sites])
}

/// Writes a warning when a source list stopped before its last page. Unlike
/// `search get`'s list views, `hold get` shows none of the entries read,
/// so that neither the JSON nor the table shows a list that was not read
/// to its end.
fn warn_sources_incomplete(log: &mut dyn Write, key: &str, listing: &Listing) {
    let reason = match listing.stopped {
        None => return,
        Some(ListStop::RepeatedLink) => "Graph's paging repeated a link".to_owned(),
        Some(ListStop::PageLimit) => format!("it did not end within {MAX_PAGES} pages"),
    };
    let _ = writeln!(
        log,
        "warning: the hold's {key} list is incomplete: {reason}; {} entries were read and the \
         list is left out",
        listing.items.len()
    );
}

/// The human view of `hold get`: the policy, each source with its kind,
/// position, `holdStatus` and address or URL, the scope, the source check
/// and whether the policy reports itself effective.
fn human(
    session: &mut Session<'_>,
    case: CaseId,
    hold: &HoldRecord,
    record: &Value,
    reads: &[SourceRead; 2],
    marker: &str,
) -> Result<()> {
    let errors = match hold.raw.get("errors") {
        Some(Value::Array(errors)) => errors.len().to_string(),
        _ => "(not returned)".to_owned(),
    };
    let query = match query_shown(hold) {
        QueryShown::Text(query) => query.to_owned(),
        QueryShown::AllContent => ALL_CONTENT.to_owned(),
        QueryShown::Unreadable => UNREADABLE.to_owned(),
    };
    let mut fields = vec![
        ("ID", hold.id.clone().unwrap_or_default()),
        ("Case", case.to_string()),
        ("Name", hold.display_name.clone().unwrap_or_default()),
        ("Description", hold.description.clone().unwrap_or_default()),
        (
            "Status",
            hold.status.clone().unwrap_or_else(|| "?".to_owned()),
        ),
        ("Enabled", yes_no(hold.is_enabled).to_owned()),
        ("Marked", yes_no(Some(marked(hold, marker))).to_owned()),
        ("Errors", errors),
        ("Created", time_text(hold.created_date_time)),
        ("Created by", identity::shown(hold.created_by.as_ref())),
        ("Last modified", time_text(hold.last_modified_date_time)),
        (
            "Last modified by",
            identity::shown(hold.last_modified_by.as_ref()),
        ),
        ("Query", query),
        ("User sources", reads[0].count.clone()),
        ("Site sources", reads[1].count.clone()),
    ];
    for read in reads {
        for (index, item) in read.items.iter().flatten().enumerate() {
            let label = match read.kind {
                Kind::User => "User source",
                Kind::Site => "Site source",
            };
            fields.push((label, source_line(index, read.kind, item)));
        }
    }
    fields.push((
        "Scope",
        match record.get("scopeReason").and_then(Value::as_str) {
            Some(reason) => format!("cannot be established: {reason}"),
            None => "established".to_owned(),
        },
    ));
    fields.extend(check_lines(record.get("sourceCheck")));
    let reasons: Vec<&str> = record["effectiveReasons"]
        .as_array()
        .map(|reasons| reasons.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let query_differs = matches!(
        record.pointer("/sourceCheck/query").and_then(Value::as_str),
        Some("changed" | "unreadable")
    );
    fields.push((
        "Effective",
        match (reasons.is_empty(), query_differs) {
            (true, false) => "yes (the policy's own report)".to_owned(),
            (true, true) => "yes (the policy's own report), but its query is not the one its \
                             hold list records"
                .to_owned(),
            (false, _) => format!("no: {}", reasons.join("; ")),
        },
    ));
    let fields = shown_fields(session, fields);
    write_fields(&mut session.env.stdout, &fields)?;
    Ok(())
}

/// `#1 applied alex@…` for a source: its position, `holdStatus` and
/// address or URL, as Graph gave them.
fn source_line(index: usize, kind: Kind, item: &Value) -> String {
    let text = |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or("?").to_owned();
    let place = match kind {
        Kind::User => {
            let included = text(item.get("includedSources"));
            format!("{} ({included})", text(item.get("email")))
        }
        Kind::Site => text(item.get("site").and_then(|site| site.get("webUrl"))),
    };
    format!("#{} {} {place}", index + 1, text(item.get("holdStatus")))
}

/// The source check as lines: each listed source and its state, then the
/// sources the list does not hold.
fn check_lines(check: Option<&Value>) -> Vec<(&'static str, String)> {
    match check {
        None => Vec::new(),
        Some(Value::Null) => vec![("Source check", "the hold list cannot be read".to_owned())],
        Some(check) => {
            let text = |value: &Value| value.as_str().unwrap_or("?").to_owned();
            let mut lines = Vec::new();
            match check["query"].as_str() {
                Some("matches") => lines.push((
                    "Query check",
                    "the query is the one its hold list records".into(),
                )),
                Some("changed") => lines.push((
                    "Query check",
                    "changed: the query is not the one its hold list records".into(),
                )),
                Some("unreadable") => lines.push((
                    "Query check",
                    "unreadable: the query cannot be compared with its hold list".into(),
                )),
                _ => {}
            }
            for entry in check["listed"].as_array().into_iter().flatten() {
                lines.push((
                    "Listed",
                    format!(
                        "{} {} {}",
                        text(&entry["source"]),
                        text(&entry["state"]),
                        text(&entry["namedSource"])
                    ),
                ));
            }
            for entry in check["unlisted"].as_array().into_iter().flatten() {
                lines.push((
                    "Not listed",
                    format!("{} {}", text(&entry["source"]), text(&entry["holdStatus"])),
                ));
            }
            lines
        }
    }
}

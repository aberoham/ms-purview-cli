//! `review-set list` and `review-set get` (`docs/SPEC.md` section 3.5,
//! phase 10, PR 10.1): read-only views of a case's review sets and their
//! saved queries. Nothing here creates, adds to or exports a review set.

use std::io::Write;

use serde_json::{json, Value};

use super::case::failure_text;
use super::{
    candidates, case_id_quietly, date_text, shown, shown_fields, time_text, warn_unreadable,
    without_graph_message, Produced, Session,
};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, ListStop, MAX_PAGES};
use crate::model::valid::{CaseKey, ReviewSetKey};
use crate::model::wire::{identity, ReviewSetRecord};
use crate::output::{write_fields, write_rows, OutputFormat};
use crate::routes::{CaseId, Query, ReadRoute, ReviewSetId};

pub const LIST_COLUMNS: &[&str] = &["ID", "NAME", "CREATED", "MARKED"];

/// The key under which `review-set get` puts the saved queries, the name
/// of Graph's relationship (Docs).
const QUERIES: &str = "queries";

/// Whether the description holds `naming.marker`, for information only.
fn marked(set: &ReviewSetRecord, marker: &str) -> bool {
    !marker.is_empty()
        && set
            .description
            .as_deref()
            .is_some_and(|description| description.contains(marker))
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "yes"
    } else {
        "no"
    }
}

/// The fixed message for a case that does not support review sets.
const NO_REVIEW_SETS: &str = "this case does not support review sets: it is a content search \
     case, not an eDiscovery (Premium) case; review sets are made in Premium cases";

/// A failed first page of a case's review-set list, with Graph's message
/// dropped. A case that is not an eDiscovery (Premium) case answers `400`
/// with a message naming "the content search case" (Observed,
/// `docs/api-notes.md`, PR 10.1); that answer keeps Graph's code and status
/// and gets `NO_REVIEW_SETS` in place of Graph's text.
pub(crate) fn list_error(error: PurviewError) -> PurviewError {
    let content_search = matches!(
        &error,
        PurviewError::Graph(details) if details.status == 400
            && details.message.to_ascii_lowercase().contains("content search case")
    );
    match without_graph_message(error) {
        PurviewError::Graph(mut details) if content_search => {
            details.message = NO_REVIEW_SETS.to_owned();
            PurviewError::Graph(details)
        }
        other => other,
    }
}

/// Why a listing stopped before its last page, for a warning or reason.
fn gap_text(failure: Option<&PurviewError>, stopped: Option<ListStop>) -> Option<String> {
    match (failure, stopped) {
        // The code and status only: Graph's message can quote tenant text.
        (Some(error), _) => Some(format!("a read failed ({})", failure_text(error))),
        (None, Some(ListStop::RepeatedLink)) => Some("Graph's paging repeated a link".to_owned()),
        (None, Some(ListStop::PageLimit)) => {
            Some(format!("it did not end within {MAX_PAGES} pages"))
        }
        (None, None) => None,
    }
}

/// `review-set list <case>`: every review set, read to the last page. A
/// list that stops early, or whose later page fails, is exit 4 with
/// `ListIncomplete` and the pages read; a first page that fails is the
/// command's error.
pub async fn list(session: &mut Session<'_>, case: &CaseKey, marker: &str) -> Result<Produced> {
    let (case, case_notice) = find_case(session, case).await?;
    let (listing, failure) = session
        .graph
        .list_partial(
            &ReadRoute::ReviewSets(case),
            &Query::new(),
            &mut session.env.stderr,
        )
        .await
        .map_err(list_error)?;
    // A broken sign-in on a later page is the command's error, not a gap.
    let failure = match failure {
        Some(error) if error.is_token_unavailable() => return Err(error),
        other => other,
    };
    write_notice(session, case_notice);
    let reason = gap_text(failure.as_ref(), listing.stopped).map(|gap| {
        format!("the review-set list of case {case} was not read to its last page: {gap}")
    });
    let total = listing.items.len();
    let sets: Vec<ReviewSetRecord> = listing
        .items
        .into_iter()
        .filter_map(ReviewSetRecord::from_value)
        .collect();
    warn_unreadable(&mut session.env.stderr, "review set", total - sets.len());
    let exit_code = if reason.is_some() { 4 } else { 0 };
    if let Some(reason) = &reason {
        let _ = writeln!(session.env.stderr, "warning: {reason}");
    }
    if session.output.format == OutputFormat::Json {
        let count = sets.len();
        let raw: Vec<Value> = sets.into_iter().map(|set| set.raw).collect();
        let mut output = session.output.clone();
        if exit_code != 0 {
            output.results_only = false;
        }
        let mut document =
            output.untrusted_json_value(Value::Array(raw), count, &session.env.redactor)?;
        if let Some(reason) = reason {
            document["outcome"] = json!({
                "code": "Incomplete",
                "reasons": [{"code": "ListIncomplete", "message": reason}],
            });
        }
        return Ok(Produced {
            exit_code,
            document: Some(document),
        });
    }
    let rows: Vec<Vec<String>> = sets
        .iter()
        .map(|set| list_row(session, set, marker))
        .collect();
    write_rows(&mut session.env.stdout, session.output, LIST_COLUMNS, &rows)?;
    Ok(Produced {
        exit_code,
        document: None,
    })
}

/// The case `key` names, with the notice of a match by name held back for
/// `write_notice`, so that a later failure under `--json` leaves stderr
/// empty. Graph's message is dropped from the error, as from every
/// review-set read; a broken sign-in keeps its own error.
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

fn list_row(session: &Session<'_>, set: &ReviewSetRecord, marker: &str) -> Vec<String> {
    let text = |value: Option<&str>| {
        shown(
            session,
            value.filter(|value| !value.is_empty()).unwrap_or("?"),
        )
    };
    vec![
        text(set.id.as_deref()),
        text(set.display_name.as_deref()),
        date_text(set.created_date_time),
        yes_no(marked(set, marker)).to_owned(),
    ]
}

/// The review set `key` names in the case, found in the case's review-set
/// list read to its last page, then read by its id. The list must read
/// cleanly: an entry that is not an object or whose `id` is not a
/// non-empty string refuses the lookup with `ReviewSetPrecheckFailed`, as
/// does a later page that fails or a list that stops early. A matched id
/// that `ReviewSetId::parse` refuses is `ReviewSetPrecheckFailed` too; an
/// unmatched one does not matter. A first page that fails is Graph's
/// error, as in the case and search lookups. `--review-set-id` matches
/// ids only; `<review-set>` one set's id or one set's name. No match is
/// `ReviewSetNotFound`; several are `AmbiguousReviewSet`, listing ids and
/// creation dates, never a name. An answer that carries another id
/// refuses. Graph's own message is dropped from every error here. The
/// third value says whether the set was matched by its name; the caller
/// writes that notice once nothing more can fail.
pub async fn resolve_review_set(
    graph: &GraphClient,
    case: CaseId,
    key: &ReviewSetKey,
    log: &mut (dyn Write + Send),
) -> Result<(ReviewSetId, ReviewSetRecord, bool)> {
    let (listing, failure) = graph
        .list_partial(&ReadRoute::ReviewSets(case), &Query::new(), log)
        .await
        .map_err(|error| list_error(error).context("finding the review set in the case's list"))?;
    let incomplete = |why: String| {
        PurviewError::ReviewSetPrecheckFailed(format!(
            "the review-set list of case {case} cannot be read in full, so the review set cannot \
             be found with certainty: {why}"
        ))
    };
    let items = match failure {
        Some(error) if error.is_token_unavailable() => return Err(error),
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
    let (matched, by_name) = matching(case, items, key)?;
    let id = match matched.as_slice() {
        [] => return Err(not_found(case, key)),
        [only] => only
            .id
            .as_deref()
            .and_then(ReviewSetId::parse)
            .ok_or_else(|| {
                PurviewError::ReviewSetPrecheckFailed(format!(
                    "the matching review set's id in case {case} cannot be used in a request \
                     path; 'purview review-set list {case}' shows the review set"
                ))
            })?,
        several => {
            return Err(PurviewError::AmbiguousReviewSet(format!(
                "{} review sets in case {case} match; pass one with --review-set-id: {}",
                several.len(),
                candidates(several.iter().map(|set| {
                    (
                        set.id
                            .as_deref()
                            .and_then(ReviewSetId::parse)
                            .map(|id| id.to_string()),
                        String::new(),
                        set.created_date_time,
                    )
                }))
            )))
        }
    };
    let body = graph
        .get(&ReadRoute::ReviewSet(case, id.clone()), &Query::new(), log)
        .await
        .map_err(without_graph_message)?;
    let record = ReviewSetRecord::from_value(body).ok_or_else(|| {
        PurviewError::message("Graph returned a review set that is not an object")
    })?;
    if record.id.as_deref() != Some(id.as_str()) {
        return Err(PurviewError::message(
            "Graph answered the read of the review set with another review set, or with no id; \
             nothing more was read",
        ));
    }
    Ok((id, record, by_name))
}

/// The entries of the review-set list that `key` selects, and whether the
/// one match (if one) was selected by its name rather than its id.
fn matching(
    case: CaseId,
    items: Vec<Value>,
    key: &ReviewSetKey,
) -> Result<(Vec<ReviewSetRecord>, bool)> {
    let mut bad_ids = 0;
    let mut bad_names = 0;
    let mut matched = Vec::new();
    let mut by_id = false;
    for item in items {
        let usable_id = matches!(item.get("id"), Some(Value::String(id)) if !id.is_empty());
        let Some(set) = ReviewSetRecord::from_value(item).filter(|_| usable_id) else {
            bad_ids += 1;
            continue;
        };
        // A missing name, or one of another type, cannot be read; `null`
        // is no name.
        if !matches!(
            set.raw.get("displayName"),
            Some(Value::Null | Value::String(_))
        ) {
            bad_names += 1;
        }
        let id = set.id.as_deref().unwrap_or_default();
        let (id_hit, name_hit) = match key {
            ReviewSetKey::Id(wanted) => (id == wanted.as_str(), false),
            ReviewSetKey::IdOrName(text) => (id == text, set.display_name.as_deref() == Some(text)),
        };
        if id_hit || name_hit {
            by_id |= id_hit;
            matched.push(set);
        }
    }
    if bad_ids > 0 {
        return Err(PurviewError::ReviewSetPrecheckFailed(format!(
            "{bad_ids} entries of the review-set list of case {case} are not JSON objects or \
             have no usable id, so the review set cannot be found with certainty"
        )));
    }
    if bad_names > 0 && matches!(key, ReviewSetKey::IdOrName(_)) {
        return Err(PurviewError::ReviewSetPrecheckFailed(format!(
            "{bad_names} entries of the review-set list of case {case} have a display name that \
             cannot be read, so the name given may match more than one; pass --review-set-id \
             instead"
        )));
    }
    let by_name = matched.len() == 1 && !by_id;
    Ok((matched, by_name))
}

fn not_found(case: CaseId, key: &ReviewSetKey) -> PurviewError {
    PurviewError::ReviewSetNotFound(match key {
        ReviewSetKey::Id(_) => format!(
            "no review set in case {case} has that id; --review-set-id matches ids only, never \
             a name; 'purview review-set list {case}' lists them"
        ),
        ReviewSetKey::IdOrName(_) => format!(
            "no review set in case {case} has that id or display name, which must match \
             exactly; 'purview review-set list {case}' lists them"
        ),
    })
}

/// The saved queries as `review-set get` read them: the entries when read
/// to the last page, else `None` with the human view's count.
struct QueriesRead {
    items: Option<Vec<Value>>,
    /// The human view's count: `N`, `N or more` or `unknown`.
    count: String,
}

/// The review set's saved queries, read through paging links to that list
/// alone. A read that fails or stops early is a warning; a token that
/// cannot be had is the command's error.
async fn read_queries(
    session: &mut Session<'_>,
    case: CaseId,
    id: &ReviewSetId,
) -> Result<QueriesRead> {
    let read = session
        .graph
        .list(
            &ReadRoute::ReviewSetQueries(case, id.clone()),
            &Query::new(),
            &mut session.env.stderr,
        )
        .await;
    let listing = match read {
        Err(error) if error.is_token_unavailable() => return Err(error),
        Err(error) => {
            let _ = writeln!(
                session.env.stderr,
                "warning: could not read the review set's queries ({})",
                failure_text(&error)
            );
            return Ok(QueriesRead {
                items: None,
                count: "unknown".to_owned(),
            });
        }
        Ok(listing) => listing,
    };
    let count = listing.items.len();
    if let Some(gap) = gap_text(None, listing.stopped) {
        let _ = writeln!(
            session.env.stderr,
            "warning: the review set's queries list is incomplete: {gap}; {count} entries were \
             read and the list is left out"
        );
        return Ok(QueriesRead {
            items: None,
            count: format!("{count} or more"),
        });
    }
    Ok(QueriesRead {
        items: Some(listing.items),
        count: count.to_string(),
    })
}

/// `review-set get <case> (<review-set> | --review-set-id ID)`: the review
/// set, read again by id, with its saved queries read to the last page and
/// put on the record as `queries`. A list that cannot be read, or stops
/// early, is a warning and is removed from the JSON.
pub async fn get(
    session: &mut Session<'_>,
    case: &CaseKey,
    key: &ReviewSetKey,
    marker: &str,
) -> Result<Produced> {
    let (case, case_notice) = find_case(session, case).await?;
    let (id, set, by_name) =
        resolve_review_set(&session.graph, case, key, &mut session.env.stderr).await?;
    let queries = read_queries(session, case, &id).await?;
    // Written only now: a broken sign-in during the queries read is the
    // command's error, and under `--json` a failure leaves stderr empty.
    write_notice(session, case_notice);
    if by_name {
        let _ = writeln!(
            session.env.stderr,
            "notice: matched review set {} by its display name",
            crate::output::sanitize(id.as_str())
        );
    }
    let mut record = set.raw.clone();
    if let Value::Object(object) = &mut record {
        match &queries.items {
            Some(items) => {
                object.insert(QUERIES.to_owned(), Value::Array(items.clone()));
            }
            None => {
                object.remove(QUERIES);
                object.remove(&format!("{QUERIES}@odata.context"));
            }
        }
    }
    if session.output.format == OutputFormat::Json {
        return Ok(Produced::success(Some(
            session
                .output
                .untrusted_json_value(record, 1, &session.env.redactor)?,
        )));
    }
    human(session, case, &set, &queries, marker)?;
    Ok(Produced::success(None))
}

/// The human view of `review-set get`: the review set, then each saved
/// query with its position, name and query.
fn human(
    session: &mut Session<'_>,
    case: CaseId,
    set: &ReviewSetRecord,
    queries: &QueriesRead,
    marker: &str,
) -> Result<()> {
    let size = match set.raw.get("size") {
        Some(Value::Number(size)) => size.to_string(),
        _ => "(not returned)".to_owned(),
    };
    let mut fields = vec![
        ("ID", set.id.clone().unwrap_or_default()),
        ("Case", case.to_string()),
        ("Name", set.display_name.clone().unwrap_or_default()),
        ("Description", set.description.clone().unwrap_or_default()),
        ("Marked", yes_no(marked(set, marker)).to_owned()),
        ("Size", size),
        ("Created", time_text(set.created_date_time)),
        ("Created by", identity::shown(set.created_by.as_ref())),
        ("Queries", queries.count.clone()),
    ];
    for (index, query) in queries.items.iter().flatten().enumerate() {
        fields.push(("Query", query_line(index, query)));
    }
    let fields = shown_fields(session, fields);
    write_fields(&mut session.env.stdout, &fields)?;
    Ok(())
}

/// `#1 Name: query` for a saved query, as Graph gave them.
fn query_line(index: usize, query: &Value) -> String {
    let text = |key: &str| query.get(key).and_then(Value::as_str).unwrap_or("?");
    format!(
        "#{} {}: {}",
        index + 1,
        text("displayName"),
        text("contentQuery")
    )
}

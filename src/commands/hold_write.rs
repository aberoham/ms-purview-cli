//! `hold create` and `hold source add` (`docs/SPEC.md` sections 3.5 and
//! 6.10, PR 8.2): place a hold policy on named people's mailboxes and
//! OneDrives, teams' group mailboxes and sites, with or without a query, and
//! add a source its hold list holds. Whether Graph accepts a site source or
//! a group mailbox on a hold, and reads it back, is an Assumption until the
//! live checks of PR 8.0b and 8.0c. Nothing here releases a hold, changes
//! its query or description, or removes a source.

use std::io::Write;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::directory::{find_person, find_team, PersonReads};
use super::hold::resolve_hold;
use super::{
    active_case_line, candidates, case_id_quietly, case_status, check_sent_text, reconcile_notes,
    resolve_case, sent_text, split_by_name, with_marker, without_graph_message,
};
use crate::error::{PurviewError, Result};
use crate::graph::{GraphClient, WriteResponse};
use crate::holds::{self, HoldFound, HoldList, QueryRead};
use crate::kql::{enforce, Override};
use crate::model::requests::{CreateHold, HoldSource};
use crate::model::valid::{CaseKey, CaseRef, HoldKey};
use crate::model::wire::{CaseStatus, HoldRecord};
use crate::naming::{Naming, Values};
use crate::routes::{CaseId, HoldId, HoldSources, Query, ReadRoute};
use crate::safety::{
    After, Applied, PlanText, Planned, Preflight, Reconciled, ReuseName, SeriesOutcome, SourceSend,
    Unbound, WriteCommand, WritePlan, WriteSettings,
};
use crate::sources::{Intended, SiteUrl};

/// The literal markers a hold's description may hold only in the one list
/// the tool writes: a search's list and a hold's.
const LIST_MARKERS: [&str; 2] = ["[[purview-sources", "[[purview-hold-sources"];

/// Whether `text` holds the start of a search's or a hold's list.
fn holds_list_marker(text: &str) -> bool {
    LIST_MARKERS.iter().any(|marker| text.contains(marker))
}

fn list_marker_refused(what: &str) -> PurviewError {
    PurviewError::SourceRefused(format!(
        "{what} holds '[[purview-sources' or '[[purview-hold-sources', which only the tool's own \
         list of a hold's sources may hold; nothing was sent"
    ))
}

/// `the hold`'s effects for `count` sources: all content without a query,
/// or what the query matches (`docs/SPEC.md` section 6.10).
fn hold_effects(count: usize, query: bool) -> Vec<String> {
    let sources = if count == 1 {
        "1 source".to_owned()
    } else {
        format!("{count} sources")
    };
    let mut effects = if query {
        vec![format!(
            "Places a query-based preservation hold on {sources}. Content that matches the \
             query, including items users delete, is kept until the hold is released. Content \
             that does not match is cleared every seven to fourteen days, except in a location \
             where more than five holds apply, where nothing is cleared; partially indexed items \
             are always kept."
        )]
    } else {
        vec![format!(
            "Places a preservation hold on {sources}. Their content, including items users \
             delete, is kept until the hold is released, for as long as that takes."
        )]
    };
    effects.push(
        "The hold is listed in the case's Hold policies, on each held mailbox, and in the \
         tenant's hold reporting. It may take up to 24 hours to take effect."
            .to_owned(),
    );
    effects
}

/// The one advice on releasing or removing a hold, used by every plan,
/// result and reason that speaks of it (`docs/SPEC.md` section 3.5,
/// "Replacing a hold"): a replacement is verified first, and only a hold
/// that reads holding no source may go without one. Nothing else in the
/// tool advises removing or releasing a hold.
pub const RELEASE_ADVICE: &str = "never release or remove this hold before a replacement is \
     verified: the replacement is made with 'purview hold create', so that its hold list can be \
     checked (one made any other way cannot be verified by this tool, and releasing the old hold \
     then is the case owner's decision on their own checks), and must read effective true in \
     'purview hold get' (Success, enabled, no errors, every source applied), with a sourceCheck \
     that is not null, shows every listed source present and no source its list does not hold, \
     and whose query reads matches (null only for a hold with no query; changed or unreadable \
     fail), sources that cover every location this hold should keep, and a query that keeps at \
     least what this one kept, which you compare yourself; a create that stopped part way does \
     not qualify. Only a hold that 'purview hold get' shows holding no source may be removed in \
     the Purview portal without a replacement";

/// The plan warning on narrowing a hold, which ends in `RELEASE_ADVICE`.
fn replacement_warning() -> String {
    format!(
        "this tool cannot narrow a hold later: it removes no source and changes no query. To hold \
         less, create the correct hold; {RELEASE_ADVICE}"
    )
}

/// What a hold's sources include, for its plan's warnings.
#[derive(Debug, Clone, Copy, Default)]
struct Kinds {
    /// A team's group mailbox.
    team: bool,
    /// A site or a OneDrive.
    files: bool,
}

impl Kinds {
    fn of(list: &HoldList) -> Self {
        Self {
            team: list
                .sources()
                .iter()
                .any(|source| matches!(source, Intended::Team { .. })),
            files: list.sources().iter().any(|source| source.url().is_some()),
        }
    }
}

/// The plan warning of a hold with a team: what a group mailbox holds,
/// what only `--site` holds, and that the site is not checked as the
/// team's (`docs/SPEC.md` section 6.10).
const TEAM_WARNING: &str = "a team's group mailbox holds its standard-channel posts, not its \
     files, which are in the team's SharePoint site and held only when that site is given with \
     --site, nor its members' chats and OneDrives (Docs); each private or shared channel has its \
     own SharePoint site (Docs), which the team's site does not cover (Derived) and which is held \
     only when given with --site. This tool does not check that a --site is the team's site";

/// The plan warning of a hold with a team, until PR 8.0c.
const TEAM_UNCHECKED: &str = "whether Graph accepts a team's group mailbox as a hold's user \
     source and reads it back with the group's mail is not checked yet (Assumption until PR \
     8.0c); the result reads the hold once and exits 4 when the source does not read present";

/// The plan warning of a hold with a site or OneDrive, until PR 8.0b.
const SITE_UNCHECKED: &str = "whether Graph accepts a site or OneDrive as a hold's site source \
     in the form sent ({\"site\": {\"webUrl\": …}}), and reads it back with site.webUrl, is not \
     checked yet (Assumption until PR 8.0b); the result reads the hold once and exits 4 when the \
     source does not read present";

/// The plan warning of a query hold with a site or OneDrive.
const FILES_QUERY_WARNING: &str = "sent, participants:, from:, to:, cc:, bcc: and kind: in a \
     --kql query do not select files (Derived from Purview's searchable properties, Docs), so a \
     query that relies on them keeps no file in a site or OneDrive; date>= and date<= are refused \
     in such a hold until PR 8.0b's comparison passes them, so no date restriction the tool \
     accepts is known to select files, and how a hold applies a query to a site is Not checked \
     (PR 8.0b)";

/// The warnings every hold plan carries, those of its kinds of source and
/// those of a query.
fn hold_warnings(query: Option<&str>, kinds: Kinds) -> Vec<String> {
    let mut warnings = vec![
        "each held user needs a licence with eDiscovery hold rights (Docs)".to_owned(),
        replacement_warning(),
    ];
    if kinds.team {
        warnings.push(TEAM_WARNING.to_owned());
        warnings.push(TEAM_UNCHECKED.to_owned());
    }
    if kinds.files {
        warnings.push(SITE_UNCHECKED.to_owned());
        if query.is_some() {
            warnings.push(FILES_QUERY_WARNING.to_owned());
        }
    }
    if let Some(query) = query {
        warnings.push(
            "a query-based hold needs a higher licence tier than a hold of all content (Docs)"
                .to_owned(),
        );
        if crate::kql::parser::parse(query)
            .map_or(true, |node| crate::kql::parser::relies_on_keywords(&node))
        {
            warnings.push(
                "the query relies on keywords (a word, a phrase or subject:, excluded ones \
                 included): keyword conditions do not apply reliably to encrypted or partially \
                 indexed items, and an excluded keyword decides what is cleared as much as an \
                 included one. Date, participant and type conditions are the reliable ones (Docs)"
                    .to_owned(),
            );
        }
    }
    warnings
}

/// The command that reads the hold again, as the signed-in account
/// (`docs/SPEC.md` section 3.3, `resume`).
pub(crate) fn hold_get_command(account: &str, case: CaseId, hold: &HoldId) -> String {
    format!(
        "purview --account={} hold get {case} --hold-id={}",
        super::operation::shell_word(account),
        super::operation::shell_word(hold.as_str())
    )
}

/// `purview hold list` for `case`, as the signed-in account.
pub(crate) fn hold_list_command(account: &str, case: CaseId) -> String {
    format!(
        "purview --account={} hold list {case}",
        super::operation::shell_word(account)
    )
}

/// The case name a person types to approve: its display name, or its id
/// when the terminal would show the name as nothing.
fn typed_name(case: &CaseRef) -> String {
    case.record
        .display_name
        .clone()
        .filter(|name| !crate::output::sanitize(name).trim().is_empty())
        .unwrap_or_else(|| case.id.to_string())
}

/// A listed source for a plan's effects: its kind and directory object
/// id, never its address or URL, which reach the plan only in the request
/// body's `email` or `site.webUrl`, keys `--wrap-untrusted` wraps.
fn source_text(source: &Intended) -> String {
    match source {
        Intended::Mailbox { id, .. } => {
            format!("the mailbox of user {id} (its address is in the request body)")
        }
        Intended::Team { id, .. } => {
            format!("the group mailbox of team {id} (its address is in the request body)")
        }
        Intended::OneDrive { id, .. } => {
            format!("the OneDrive of user {id} (its URL is in the request body)")
        }
        Intended::Site { .. } => {
            "a site given with --site (its URL is in the request body)".to_owned()
        }
    }
}

/// The body that adds a listed source to a hold: a person's or a team's
/// mailbox as a user source with its listed address, a OneDrive or site
/// as a site source with its listed URL.
fn hold_source(source: &Intended) -> HoldSource<'_> {
    match source {
        Intended::Mailbox { mail, .. } | Intended::Team { mail, .. } => {
            HoldSource::Mailbox { email: mail }
        }
        Intended::OneDrive { url, .. } | Intended::Site { url } => HoldSource::Site {
            web_url: url.as_str(),
        },
    }
}

/// Whether a `--site` URL names a site's root, as `hold create` and `hold
/// source add` require (`docs/SPEC.md` section 3.5): in `SiteUrl` form, a
/// path that is empty or exactly two segments whose first is `sites` or
/// `teams` (ignoring ASCII case), and no `%2F` or `%5C`, in any case,
/// anywhere in the path. `SiteUrl` keeps percent escapes as the URL parser
/// leaves them, so `/sites/a%2Fb` would otherwise count as two segments. A
/// subsite is refused because a hold on one is placed on its parent site
/// (Docs), so the plan would name a narrower location than the one held.
fn site_root(url: &SiteUrl) -> bool {
    let path = url
        .as_str()
        .strip_prefix("https://")
        .and_then(|rest| rest.find('/').map(|at| &rest[at..]))
        .unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if lower.contains("%2f") || lower.contains("%5c") {
        return false;
    }
    // One leading slash only: `//sites/<name>` keeps its empty segment
    // and is refused, since the URL is sent with the double slash.
    let segments: Vec<&str> = path.strip_prefix('/').unwrap_or(path).split('/').collect();
    match segments.as_slice() {
        [""] => true,
        [first, second] => {
            !second.is_empty()
                && (first.eq_ignore_ascii_case("sites") || first.eq_ignore_ascii_case("teams"))
        }
        _ => false,
    }
}

/// The refusal of a `--site` that does not name a site's root.
fn not_site_root(flag: &str) -> PurviewError {
    PurviewError::SourceRefused(format!(
        "{flag} does not name a site's root (https://<host>, or https://<host>/sites/<name> or \
         /teams/<name>, with no %2F or %5C): a hold on a subsite is placed on its parent site \
         (Docs), and a site under another managed path is placed in the Purview portal; nothing \
         was sent"
    ))
}

/// The `--site` values of `hold create`: `search create`'s checks, then
/// the site-root rule, naming `--site #N`.
fn checked_hold_sites(sites: &[String]) -> Result<Vec<SiteUrl>> {
    let checked = super::search::checked_sites(sites)?;
    if let Some(index) = checked.iter().position(|url| !site_root(url)) {
        return Err(not_site_root(&format!("--site #{}", index + 1)));
    }
    Ok(checked)
}

/// The query flags that build mail-only restrictions, which a hold with a
/// site or OneDrive source refuses (`docs/SPEC.md` section 3.5).
pub const MAIL_ONLY_FLAGS: [&str; 5] = [
    "--participant",
    "--exclude-from",
    "--kind",
    "--since",
    "--until",
];

/// The refusal of a `date>=` or `date<=` in the query of a hold with a
/// site or OneDrive source, or `None`: each operator is refused until PR
/// 8.0b's comparison over known documents passes it, because a file the
/// restriction cannot match is not held. A query the parser cannot read is
/// left to `check`, which refuses it.
fn date_refusal(query: &str, what: &str) -> Option<PurviewError> {
    let node = crate::kql::parser::parse(query).ok()?;
    let (column, comparison) = *crate::kql::parser::date_restrictions(&node).first()?;
    Some(PurviewError::HoldQueryRefused(format!(
        "{what} holds date{} at column {column}, which the query of a hold with a site or \
         OneDrive source may not hold until PR 8.0b's comparison over known documents shows that \
         it selects files: a file the restriction cannot match is not held; nothing was sent",
        comparison.symbol()
    )))
}

/// What a read of a hold's two source lists covered, for a reason's
/// wording: a complete read only when both reached their last pages.
fn lists_read_text(users: bool, sites: bool) -> &'static str {
    match (users, sites) {
        (true, true) => "a complete read of the hold's sources",
        (true, false) => {
            "a read of the hold's user sources (the site sources could not be read in full)"
        }
        (false, true) => {
            "a read of the hold's site sources (the user sources could not be read in full)"
        }
        (false, false) => "a read in which neither of the hold's source lists was read in full",
    }
}

/// The case `key` names, which must be active. A match by name writes no
/// notice: a later failure under `--json` must leave stderr empty, so the
/// plan's preflight says it instead (`active_case_line`).
pub(crate) async fn active_case(
    preflight: &mut Preflight<'_>,
    key: &CaseKey,
    what: &str,
) -> Result<CaseRef> {
    // Graph's message is dropped: a failed read's text can quote tenant
    // text, as hold reads do (`commands::without_graph_message`).
    let (id, _) = case_id_quietly(preflight.graph, key, preflight.log)
        .await
        .map_err(without_graph_message)?;
    let case = resolve_case(preflight.graph, &CaseKey::Id(id), preflight.log)
        .await
        .map_err(without_graph_message)?;
    if case.record.status != CaseStatus::Active {
        return Err(PurviewError::CaseNotActive(format!(
            "case {} is {}, not active, so {what}; nothing was sent",
            case.id,
            case_status(&case.record.status)
        )));
    }
    Ok(case)
}

/// The two source lists of a hold, each read to its last page, else
/// `None`. A broken sign-in is the error.
async fn source_lists(
    graph: &GraphClient,
    case: CaseId,
    hold: &HoldId,
    log: &mut (dyn Write + Send),
) -> Result<(Option<Vec<Value>>, Option<Vec<Value>>)> {
    let mut lists = Vec::new();
    for kind in [HoldSources::User, HoldSources::Site] {
        let read = graph
            .list(
                &ReadRoute::LegalHoldSources(case, hold.clone(), kind),
                &Query::new(),
                log,
            )
            .await
            .and_then(|listing| listing.complete());
        lists.push(match read {
            Ok(items) => Some(items),
            Err(error) if error.is_token_unavailable() => return Err(error),
            Err(_) => None,
        });
    }
    let sites = lists.pop().flatten();
    let users = lists.pop().flatten();
    Ok((users, sites))
}

/// The policy as read after the requests: the record, when it read, and
/// both source lists when each reached its last page.
struct ReadBack {
    record: Option<Value>,
    users: Option<Vec<Value>>,
    sites: Option<Vec<Value>>,
}

async fn read_back(
    graph: &GraphClient,
    case: CaseId,
    hold: &HoldId,
    log: &mut (dyn Write + Send),
) -> ReadBack {
    let record = graph
        .get(
            &ReadRoute::LegalHold(case, hold.clone()),
            &Query::new(),
            log,
        )
        .await
        .ok()
        .filter(|record| record["id"].as_str() == Some(hold.as_str()));
    let (users, sites) = source_lists(graph, case, hold, log)
        .await
        .unwrap_or((None, None));
    ReadBack {
        record,
        users,
        sites,
    }
}

/// What the hold's query must be after the requests.
#[derive(Clone, Copy)]
enum QueryWanted<'a> {
    /// The query `hold create` sent, `None` for none.
    Sent(Option<&'a str>),
    /// What the hold list records, for `hold source add`, which sends none.
    Listed,
}

/// Whether `hold source add` may be advised for a hold read back: what
/// it checks before it sends anything, verified here. The policy was read,
/// is enabled, still holds `list` in its description with the query it
/// records (`query_kept`), and both source lists were read to their last
/// pages with a scope that can be established. Whether a listed source is
/// absent is the caller's question.
fn add_advisable(read: &ReadBack, list: &HoldList, query_kept: bool) -> bool {
    let Some(record) = read.record.as_ref() else {
        return false;
    };
    query_kept
        && record.get("isEnabled") == Some(&Value::Bool(true))
        && holds_list(Some(record), list)
        && holds::scope(read.users.as_deref(), read.sites.as_deref()).is_ok()
}

/// Whether a hold read back still holds `list`, exactly, in its
/// description: the one fact `hold source add` works from.
fn holds_list(record: Option<&Value>, list: &HoldList) -> bool {
    let description = record
        .and_then(|record| record.get("description"))
        .and_then(Value::as_str);
    matches!(holds::find(description), HoldFound::One(found) if found == *list)
}

/// What a read after the requests covered, for a reason's wording: a
/// complete read only when both source lists reached their last pages.
fn read_text(read: &ReadBack) -> &'static str {
    lists_read_text(read.users.is_some(), read.sites.is_some())
}

/// The reasons and fields of a hold's result, from the read after its
/// requests (`docs/SPEC.md` section 3.5, "Result"): the policy's own state,
/// its scope, its query, and the sources the list does not hold. Adds
/// `userSources`, `siteSources`, `effective`, `effectiveReasons` and
/// `resume` to `result`, and returns the source check.
fn state_reasons(
    resume: String,
    hold: &HoldId,
    read: &ReadBack,
    list: &HoldList,
    wanted: QueryWanted<'_>,
    result: &mut Value,
    reasons: &mut Vec<Value>,
) -> Value {
    let reason = |code: &str, message: String| json!({"code": code, "message": message});
    let (users, sites) = (read.users.as_deref(), read.sites.as_deref());
    let check = holds::source_check(
        list,
        read.record
            .as_ref()
            .and_then(|record| record.get("contentQuery")),
        users,
        sites,
    );
    match &read.record {
        None => reasons.push(reason(
            "HoldNotRead",
            format!("hold {hold} could not be read after the requests, so its state is not known"),
        )),
        Some(record) => {
            for (code, message) in holds::placement_problems(record, users, sites) {
                reasons.push(reason(code, message));
            }
            let same = match wanted {
                QueryWanted::Sent(sent) => holds::query_is(record.get("contentQuery"), sent),
                QueryWanted::Listed => {
                    matches!(
                        list.query_state(record.get("contentQuery")),
                        None | Some("matches")
                    )
                }
            };
            if !same {
                reasons.push(reason(
                    "QueryChanged",
                    format!(
                        "hold {hold} reads a contentQuery other than the one approved, so it may \
                         not hold what was approved; {RELEASE_ADVICE}"
                    ),
                ));
            }
        }
    }
    for entry in check["unlisted"].as_array().into_iter().flatten() {
        reasons.push(reason(
            "SourcesIncomplete",
            format!(
                "{} of the hold is a source its hold list does not hold",
                entry["source"].as_str().unwrap_or("a source")
            ),
        ));
    }
    if let Value::Object(object) = result {
        for (key, items) in [("userSources", users), ("siteSources", sites)] {
            match items {
                Some(items) => {
                    object.insert(key.into(), Value::Array(items.to_vec()));
                }
                None => {
                    object.remove(key);
                }
            }
        }
        let not_effective = read
            .record
            .as_ref()
            .map(|record| holds::not_effective(record, users, sites))
            .unwrap_or_else(|| vec!["the hold was not read".to_owned()]);
        object.insert("effective".into(), json!(not_effective.is_empty()));
        object.insert("effectiveReasons".into(), json!(not_effective));
        object.insert("resume".into(), json!([resume]));
    }
    check
}

/// `hold create <case> (--person ADDRESS | --team TEAM | --site URL)...
/// [--with-onedrive] [query flags]`.
pub struct HoldCreate {
    case: CaseKey,
    /// `--name`, checked; else `naming.hold_name`.
    name: Option<String>,
    description: Option<String>,
    requester: Option<String>,
    /// The query built from the query flags, or `None` for a hold of all
    /// content.
    kql: Option<String>,
    /// `--person`, each a full address, none repeated.
    persons: Vec<String>,
    /// `--team`, each a group object id or full address, none repeated.
    teams: Vec<String>,
    /// `--with-onedrive`.
    with_onedrive: bool,
    /// `--site`, each a site's root in the one form compared, none
    /// repeated.
    sites: Vec<SiteUrl>,
    now: DateTime<Utc>,
    naming: Option<Naming>,
    /// What the plan sends to, for the result and reconciliation.
    planned: Option<PlannedHold>,
    expect_digest: Option<String>,
}

#[derive(Debug, Clone)]
struct PlannedHold {
    case: CaseId,
    name: String,
    list: HoldList,
}

/// The flags of `hold create`, with the query already built.
#[derive(Debug, Clone)]
pub struct HoldCreateFlags {
    pub case: CaseKey,
    pub name: Option<String>,
    pub description: Option<String>,
    pub requester: Option<String>,
    pub kql: Option<String>,
    /// Which of `MAIL_ONLY_FLAGS` built the query, in that order.
    pub mail_flags: Vec<&'static str>,
    pub persons: Vec<String>,
    pub teams: Vec<String>,
    pub with_onedrive: bool,
    pub sites: Vec<String>,
}

impl HoldCreate {
    /// Checks the flags before sign-in: each `--person` a full address,
    /// each `--team` a group id or address, each `--site` a site's root,
    /// none repeated, and at least one source; a `--team` only with a
    /// `--site`; on a hold with a site or OneDrive, no mail-only query flag
    /// and no `date>=` or `date<=`; the text flags trimmed, and blank text
    /// or text with a control or invisible character refused.
    pub fn new(flags: HoldCreateFlags, now: DateTime<Utc>) -> Result<Self> {
        let persons = super::search::checked_persons(&flags.persons)?;
        let teams = super::search::checked_teams(&flags.teams)?;
        let sites = checked_hold_sites(&flags.sites)?;
        if persons.is_empty() && teams.is_empty() && sites.is_empty() {
            return Err(PurviewError::SourceRefused(
                "a hold needs at least one --person, --team or --site: a hold has no tenant-wide \
                 scope; nothing was sent"
                    .to_owned(),
            ));
        }
        if persons.is_empty() && flags.with_onedrive {
            return Err(PurviewError::SourceRefused(
                "--with-onedrive needs at least one --person; nothing was sent".to_owned(),
            ));
        }
        // A team's channel files are in its SharePoint site, which only
        // --site holds, and looking the site up would need a permission
        // the app does not have (`docs/SPEC.md` section 3.5).
        if !teams.is_empty() && sites.is_empty() {
            return Err(PurviewError::SourceRefused(
                "--team #1 needs at least one --site: a team's group mailbox holds its \
                 standard-channel posts, while its files are in its SharePoint site, which only \
                 --site holds; nothing was sent"
                    .to_owned(),
            ));
        }
        let checked = |flag: &str, value: Option<String>| -> Result<Option<String>> {
            value.map(|value| sent_text(flag, &value)).transpose()
        };
        // Trimmed and checked as the other text sent: Graph's answer must
        // echo the query byte for byte (`bind_sources`), and white space at
        // either end, or a line break, could come back changed.
        let kql = checked("the hold's query", flags.kql)?;
        if flags.with_onedrive || !sites.is_empty() {
            if let Some(flag) = flags.mail_flags.first() {
                return Err(PurviewError::HoldQueryRefused(format!(
                    "{flag} builds a mail-only restriction, which does not select files, so a \
                     hold with a --site or --with-onedrive source takes only --term and --kql as \
                     query flags; nothing was sent"
                )));
            }
            if let Some(error) = kql
                .as_deref()
                .and_then(|kql| date_refusal(kql, "the hold's query"))
            {
                return Err(error);
            }
        }
        Ok(Self {
            case: flags.case,
            name: checked("--name", flags.name)?,
            description: checked("--description", flags.description)?,
            requester: checked("--requester", flags.requester)?,
            kql,
            persons,
            teams,
            with_onedrive: flags.with_onedrive,
            sites,
            now,
            naming: None,
            planned: None,
            expect_digest: None,
        })
    }

    /// Holds a run to an earlier plan's digest (`--expect-digest`,
    /// already checked).
    pub fn expecting(mut self, digest: Option<String>) -> Self {
        self.expect_digest = digest;
        self
    }

    fn values<'a>(&'a self, user: &'a str, case_short: &'a str) -> Values<'a> {
        Values {
            topic: None,
            requester: self.requester.as_deref(),
            user,
            query: None,
            action: None,
            now: Some(self.now),
            case_short: Some(case_short),
        }
    }

    /// The sources from the directory: each `--person`'s mailbox, with
    /// `--with-onedrive` their OneDrive, each `--team`'s group mailbox,
    /// then each `--site`. Two people who are one user, two teams that are
    /// one group, and a site that is a looked-up OneDrive are refused by
    /// position.
    async fn intended(&self, preflight: &mut Preflight<'_>) -> Result<HoldList> {
        let mut sources: Vec<Intended> = Vec::new();
        let mut people: Vec<String> = Vec::new();
        for (index, address) in self.persons.iter().enumerate() {
            let flag = format!("--person #{}", index + 1);
            let person = find_person(
                preflight.graph,
                address,
                &flag,
                PersonReads {
                    onedrive: self.with_onedrive,
                    names: false,
                    hold: true,
                },
                preflight.log,
            )
            .await?;
            if let Some(first) = people.iter().position(|id| *id == person.id) {
                return Err(PurviewError::SourceRefused(format!(
                    "{flag} and --person #{} name the same user; nothing was sent",
                    first + 1
                )));
            }
            people.push(person.id.clone());
            if let Some(url) = &person.onedrive {
                let shared = sources.iter().any(
                    |source| matches!(source, Intended::OneDrive { url: seen, .. } if seen.same(url)),
                );
                if shared {
                    return Err(PurviewError::SourceRefused(format!(
                        "{flag} has the same OneDrive URL in the directory as an earlier \
                         --person; nothing was sent"
                    )));
                }
            }
            sources.push(Intended::Mailbox {
                id: person.id.clone(),
                mail: person.mail,
            });
            if let Some(url) = person.onedrive {
                sources.push(Intended::OneDrive { id: person.id, url });
            }
        }
        let mut groups: Vec<String> = Vec::new();
        for (index, key) in self.teams.iter().enumerate() {
            let flag = format!("--team #{}", index + 1);
            let team = find_team(preflight.graph, key, &flag, preflight.log).await?;
            if let Some(first) = groups.iter().position(|id| *id == team.id) {
                return Err(PurviewError::SourceRefused(format!(
                    "{flag} and --team #{} name the same group; nothing was sent",
                    first + 1
                )));
            }
            groups.push(team.id.clone());
            sources.push(Intended::Team {
                id: team.id,
                mail: team.mail,
            });
        }
        for (index, url) in self.sites.iter().enumerate() {
            let onedrive = sources.iter().any(
                |source| matches!(source, Intended::OneDrive { url: found, .. } if found.same(url)),
            );
            if onedrive {
                return Err(PurviewError::SourceRefused(format!(
                    "--site #{} is the OneDrive of a --person, which --with-onedrive adds; \
                     nothing was sent",
                    index + 1
                )));
            }
            sources.push(Intended::Site { url: url.clone() });
        }
        // Repeats of one user, group or URL are refused above by position;
        // a list that still repeats an address (a person and a team with one
        // mail) is not one the source check can read.
        let list = HoldList::new(sources).ok_or_else(|| {
            PurviewError::SourceRefused(
                "two sources give one mail address in the directory (a --person and a --team, or \
                 two of either); nothing was sent"
                    .to_owned(),
            )
        })?;
        Ok(match &self.kql {
            Some(query) => list.with_query(query),
            None => list,
        })
    }
}

/// `2 mailboxes, 1 OneDrive and 1 site`: the list's sources counted by
/// kind, in send order.
fn counted_sources(list: &HoldList) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (kind, one, many) in [
        ("mailbox", "mailbox", "mailboxes"),
        ("team", "team's group mailbox", "teams' group mailboxes"),
        ("onedrive", "OneDrive", "OneDrives"),
        ("site", "site", "sites"),
    ] {
        let count = list
            .sources()
            .iter()
            .filter(|source| source.kind() == kind)
            .count();
        match count {
            0 => {}
            1 => parts.push(format!("1 {one}")),
            count => parts.push(format!("{count} {many}")),
        }
    }
    match parts.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => "no source".to_owned(),
    }
}

/// The plan's line on what was looked up, and what was not.
fn directory_line(list: &HoldList) -> String {
    let has = |kind: &str| list.sources().iter().any(|source| source.kind() == kind);
    let mut parts: Vec<&str> = Vec::new();
    if has("mailbox") {
        parts.push("each --person found as one user");
    }
    if has("onedrive") {
        parts.push("each --person's OneDrive read from mySite");
    }
    if has("team") {
        parts.push("each --team found as one Microsoft 365 group that is a team");
    }
    if has("site") {
        parts.push(
            "each --site checked for its form and as a site's root only; no read confirms that \
             it exists or that it is a team's site",
        );
    }
    format!("directory: {}", parts.join("; "))
}

/// The case's hold list, read to its last page, holds no hold named `name`:
/// how many holds it lists. A hold with the name is `HoldNameInUse`
/// (status 0); a list that cannot be read in full, or an entry with no
/// usable id or an unreadable name, is `HoldPrecheckFailed`; a broken
/// sign-in stays its own error.
async fn name_free(preflight: &mut Preflight<'_>, case: CaseId, name: &str) -> Result<usize> {
    let (listing, failure) = preflight
        .graph
        .list_partial(&ReadRoute::LegalHolds(case), &Query::new(), preflight.log)
        .await
        .map_err(|error| {
            without_graph_message(error)
                .context("checking whether a hold in the case has the name already")
        })?;
    let incomplete = |why: String| {
        PurviewError::HoldPrecheckFailed(format!(
            "the hold list of case {} cannot be read in full, so it cannot be shown that no \
                 hold has the name: {why}; nothing was sent",
            case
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
    let unusable = items
        .iter()
        .filter(|item| !item["id"].as_str().is_some_and(|id| !id.trim().is_empty()))
        .count();
    if unusable > 0 {
        return Err(PurviewError::HoldPrecheckFailed(format!(
            "{unusable} entries of the hold list of case {} have no usable id, so the list \
                 cannot be trusted to show every hold; nothing was sent",
            case
        )));
    }
    let (matches, unreadable) = split_by_name(items, name);
    if unreadable > 0 {
        return Err(PurviewError::HoldPrecheckFailed(format!(
            "{unreadable} entries of the hold list of case {} have a display name that cannot \
                 be read, so it cannot be shown that none has the name; nothing was sent",
            case
        )));
    }
    if !matches.is_empty() {
        let holds: Vec<HoldRecord> = matches
            .into_iter()
            .filter_map(HoldRecord::from_value)
            .collect();
        return Err(PurviewError::HoldNameInUse {
            status: 0,
            message: format!(
                "{} in case {} already {} the hold name; nothing was sent: {}. Choose \
                     another --name",
                if holds.len() == 1 {
                    "a hold".to_owned()
                } else {
                    format!("{} holds", holds.len())
                },
                case,
                if holds.len() == 1 { "has" } else { "have" },
                hold_candidates(&holds)
            ),
        });
    }
    Ok(listed)
}

/// `id (created date)` for each hold, never its name.
fn hold_candidates(holds: &[HoldRecord]) -> String {
    candidates(holds.iter().map(|hold| {
        (
            hold.id
                .as_deref()
                .and_then(HoldId::parse)
                .map(|id| id.to_string()),
            String::new(),
            hold.created_date_time,
        )
    }))
}

#[async_trait]
impl WriteCommand for HoldCreate {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    /// The hold templates' variables, the literal text of the description
    /// for list markers, and the query: parsed as for a search, web
    /// addresses refused, `itemclass:` refused, and no generic-query
    /// refusal (`docs/SPEC.md` section 3.5).
    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        let naming = &settings.naming;
        naming.check_hold_templates()?;
        for (what, text) in [
            ("--description", self.description.clone()),
            ("--requester", self.requester.clone()),
            (
                "naming.hold_description",
                Some(naming.hold_description.literal_text()),
            ),
            ("naming.marker", Some(naming.marker.clone())),
        ] {
            if text.as_deref().is_some_and(holds_list_marker) {
                return Err(list_marker_refused(what));
            }
        }
        if let Some(kql) = &self.kql {
            enforce(kql, &settings.guard, Override::Named)?;
            let node = crate::kql::parser::parse(kql)?;
            if let Some(pair) = crate::kql::parser::near_pairs(&node).first() {
                return Err(PurviewError::HoldQueryRefused(format!(
                    "--kql holds NEAR(n=N) at column {}, which a hold's query may not hold: \
                     NEAR has been checked against the service in a search only, not in a \
                     hold, and items a hold does not keep can be deleted; nothing was sent",
                    pair.column
                )));
            }
            if crate::kql::parser::has_item_class(&node) {
                return Err(PurviewError::HoldQueryRefused(
                    "--kql holds an itemclass: restriction, which a hold's query may not hold \
                     until a search has shown what it does (#34): a hold that clears what it was \
                     meant to keep cannot be undone; nothing was sent"
                        .to_owned(),
                ));
            }
        }
        self.naming = Some(naming.clone());
        Ok(())
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let naming = self
            .naming
            .clone()
            .ok_or_else(|| PurviewError::message("hold create ran without its checks"))?;
        let case = active_case(preflight, &self.case, "no hold can be placed in it").await?;
        let case_short: String = case.id.to_string().chars().take(8).collect();
        let user = preflight.account.email.clone();
        // The rendered text is checked before the hold list or the
        // directory is read.
        let (name, reuse) = match &self.name {
            Some(name) => (name.clone(), ReuseName::Given),
            None => {
                let name = naming.render(&naming.hold_name, &self.values(&user, &case_short))?;
                check_sent_text("the hold name from naming.hold_name", &name)?;
                if name.is_empty() {
                    return Err(PurviewError::message(
                        "naming.hold_name rendered an empty name; pass --name",
                    ));
                }
                (name, ReuseName::Rendered)
            }
        };
        let rendered = match &self.description {
            Some(description) => description.clone(),
            None => naming.render(&naming.hold_description, &self.values(&user, &case_short))?,
        };
        if holds_list_marker(&rendered) {
            return Err(list_marker_refused("the hold description"));
        }
        let listed = name_free(preflight, case.id, &name).await?;
        let list = self.intended(preflight).await?;
        let mut description = with_marker(rendered, &naming.marker);
        if !description.is_empty() {
            description.push(' ');
        }
        description.push_str(&list.render());
        check_sent_text("the hold description", &description)?;
        // One request per listed source, in the list's order, so that each
        // send's outcome is that source's.
        let sources: Vec<HoldSource<'_>> = list.sources().iter().map(hold_source).collect();
        let mut effects = vec![format!(
            "Creates a hold policy in case {}, then adds {} to it, one request each, under this \
             one approval:",
            case.id,
            counted_sources(&list)
        )];
        effects.extend(
            list.sources()
                .iter()
                .enumerate()
                .map(|(index, source)| format!("{}: {}", list.label(index), source_text(source))),
        );
        effects.extend(hold_effects(sources.len(), self.kql.is_some()));
        if self.kql.is_none() {
            effects.push("Sends no query: the hold keeps all content in its sources.".to_owned());
        }
        effects.push("Adds no custodians or non-custodial data sources.".to_owned());
        let mut warnings = hold_warnings(self.kql.as_deref(), Kinds::of(&list));
        warnings.push(format!(
            "hold names are unique across the tenant, and this plan can check only the holds of \
             case {}: if a hold in another case has this name, Graph refuses the create (HTTP \
             409, Observed) and the command exits with HoldNameInUse, having created nothing",
            case.id
        ));
        warnings.push(
            "a source's holdStatus reads notApplied at first, while the hold is pending; the \
             result reads the hold once, and 'purview hold get' reads it again later"
                .to_owned(),
        );
        let preflight_lines = vec![
            active_case_line(case.id, &self.case),
            Value::String(format!(
                "holds listed in the case: {listed}; none has this name"
            )),
            Value::String(directory_line(&list)),
            Value::String(match &self.kql {
                Some(_) => {
                    "query: parsed; the generic-query refusal does not apply to a hold".to_owned()
                }
                None => "query: none, so the hold keeps all content".to_owned(),
            }),
        ];
        let plan = WritePlan::create_hold(
            PlanText {
                command: "hold create",
                account: user,
                tenant: preflight.account.tenant_id.clone(),
                effects,
                warnings,
                preflight: preflight_lines,
            },
            case.id,
            &CreateHold {
                display_name: &name,
                description: &description,
                content_query: self.kql.as_deref(),
            },
            &sources,
        )?
        .with_typed_confirmation("case name", typed_name(&case));
        // A run held to a digest already has its name and digest.
        let plan = if self.expect_digest.is_none() {
            plan.with_reuse_hint(reuse)
        } else {
            plan
        };
        self.planned = Some(PlannedHold {
            case: case.id,
            name,
            list,
        });
        Ok(Planned::Write(plan))
    }

    /// The case, its hold names and the hold's sources again, after
    /// approval: the case must still be active, no hold in it may have
    /// taken the name (`HoldNameInUse`), and the directory must still give
    /// each `--person` (with their OneDrive) and `--team` as the plan's hold
    /// list holds them; a `--site` is not looked up. Anything else is `HoldChanged`; a
    /// broken sign-in stays its own error.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "hold create was approved without a plan",
            ));
        };
        let case = planned.case;
        let changed = |what: String| {
            PurviewError::HoldChanged(format!(
                "case {case} changed after the plan was shown ({what}); nothing was sent. Run \
                 the command again to see a new plan"
            ))
        };
        active_case(preflight, &CaseKey::Id(case), "no hold can be placed in it")
            .await
            .map_err(|error| {
                changed_unless_token(error, |error| match error {
                    PurviewError::CaseNotActive(_) => changed("it is no longer active".to_owned()),
                    error => changed(format!("the case could not be read again: {error}")),
                })
            })?;
        name_free(preflight, case, &planned.name)
            .await
            .map_err(|error| {
                changed_unless_token(error, |error| match error {
                    PurviewError::HoldNameInUse { .. } => error,
                    error => changed(format!("its hold list could not be checked again: {error}")),
                })
            })?;
        let list = self.intended(preflight).await.map_err(|error| {
            changed_unless_token(error, |error| {
                changed(format!(
                    "the directory lookup of the hold's sources after approval did not \
                     succeed: {error}"
                ))
            })
        })?;
        if list != planned.list {
            return Err(changed(
                "the directory no longer gives each --person and --team as the plan's hold list \
                 holds them"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// A 409 `Conflict` on the create: a hold in another case has the
    /// name, since hold names are unique across the tenant (Observed, PR
    /// 8.0d). Graph's message is dropped: it repeats the name.
    fn refusal(&self, error: PurviewError) -> PurviewError {
        match &error {
            PurviewError::Graph(details) if details.status == 409 && details.code == "Conflict" => {
                PurviewError::HoldNameInUse {
                    status: 409,
                    message: "Graph refused the hold's name (HTTP 409, Conflict): a hold in \
                              another case of the tenant has it, and hold names are unique \
                              across the tenant. Nothing was created and no source was sent. \
                              Choose another --name"
                        .to_owned(),
                }
            }
            _ => error,
        }
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "hold create was applied without a plan",
            ));
        };
        let log = &mut after.session.env.stderr;
        if response.status != 201 {
            let _ = writeln!(
                log,
                "warning: Graph answered HTTP {}, where 201 was observed",
                response.status
            );
        }
        // The Location header is never read: in PR 8.0a it named a host
        // other than Graph's (Observed).
        let series = after.series.take().unwrap_or(SeriesOutcome {
            created: Err(Unbound::NoId),
            sends: vec![SourceSend::NotSent; planned.list.sources().len()],
        });
        // The create's answer is not evidence of the policy's state: the
        // result holds the policy only as read after the requests, and
        // otherwise only the validated id.
        drop(response.body);
        let mut reasons = Vec::new();
        let hold = series.hold().cloned();
        let mut result = match &hold {
            Some(id) => json!({ "id": id.as_str() }),
            None => json!({}),
        };
        match &series.created {
            Err(Unbound::NoId) => reasons.push(json!({
                "code": "SourcesIncomplete",
                "message": format!(
                    "Graph's answer to the create gave no usable hold id, so no source was sent \
                     and nothing was read back: whether a hold was created, and what it holds, \
                     is not known. '{}' lists the case's holds; check one with the planned name \
                     with 'purview hold get', and {RELEASE_ADVICE}",
                    hold_list_command(&after.session.account.email, planned.case)
                ),
            })),
            // The id is not shown: it failed the form a create's answer must
            // have, and the message is not wrapped by --wrap-untrusted.
            Err(Unbound::NotGuid(_)) => reasons.push(json!({
                "code": "SourcesIncomplete",
                "message": format!(
                    "Graph's answer to the create gave a hold id that is not a hyphenated GUID, \
                     the form observed (PR 8.0a), so no source was sent and nothing was read \
                     back: whether a hold was created, and what it holds, is not known. '{}' \
                     lists the case's holds; check one with the planned name with 'purview hold \
                     get', and {RELEASE_ADVICE}",
                    hold_list_command(&after.session.account.email, planned.case)
                ),
            })),
            Err(Unbound::QueryChanged(id)) => reasons.push(json!({
                "code": "QueryChanged",
                "message": format!(
                    "Graph's answer to the create gave a contentQuery other than the one sent, so \
                     no source was placed under hold {id}; {RELEASE_ADVICE}"
                ),
            })),
            Ok(_) => {}
        }
        let read = match &hold {
            Some(id) => Some(
                read_back(
                    &after.session.graph,
                    planned.case,
                    id,
                    &mut after.session.env.stderr,
                )
                .await,
            ),
            None => None,
        };
        // Each piece of advice rests on the facts verified for it. A hold
        // whose query is not the one approved gets only `RELEASE_ADVICE`,
        // so nothing is advised about adding to it.
        let record = read.as_ref().and_then(|read| read.record.as_ref());
        let query_kept = !matches!(series.created, Err(Unbound::QueryChanged(_)))
            && record.is_none_or(|record| {
                holds::query_is(record.get("contentQuery"), self.kql.as_deref())
            });
        // `hold source add` works only from the hold list in the
        // description, so a description read back without the list written
        // (Graph may shorten or change a long one) is a reason of its own.
        let list_kept = holds_list(record, &planned.list);
        let check = match (&hold, &read) {
            (Some(id), Some(read)) => {
                if let Some(record) = &read.record {
                    result = record.clone();
                    if !list_kept {
                        let enabled = record.get("isEnabled") == Some(&Value::Bool(true));
                        let advice = if query_kept && enabled {
                            "; add any missing source in the Purview portal"
                        } else {
                            ""
                        };
                        reasons.push(json!({
                            "code": "SourcesUnverified",
                            "message": format!(
                                "hold {id} reads a description that does not hold the hold list \
                                 this command wrote, so 'purview hold source add' cannot add to \
                                 it{advice}"
                            ),
                        }));
                    }
                }
                Some(state_reasons(
                    hold_get_command(&after.session.account.email, planned.case, id),
                    id,
                    read,
                    &planned.list,
                    QueryWanted::Sent(self.kql.as_deref()),
                    &mut result,
                    &mut reasons,
                ))
            }
            _ => None,
        };
        let mut outcomes = Vec::new();
        for (index, send) in series.sends.iter().enumerate() {
            let label = planned.list.label(index);
            let entry = check
                .as_ref()
                .map(|check| check["listed"][index].clone())
                .unwrap_or(Value::Null);
            let read_back = entry["state"].as_str().unwrap_or("unread").to_owned();
            let mut outcome = json!({
                "source": label,
                "sent": send.label(),
                "readBack": read_back,
                "holdStatus": entry.get("holdStatus").cloned().unwrap_or(Value::Null),
            });
            let detail = match send {
                SourceSend::Sent { status } => {
                    outcome["status"] = json!(status);
                    format!(" (HTTP {status})")
                }
                SourceSend::Refused { code, status } => {
                    outcome["status"] = json!(status);
                    outcome["code"] = json!(code);
                    format!(" ({code}, HTTP {status})")
                }
                SourceSend::Unclear | SourceSend::NotSent => String::new(),
            };
            let sent = matches!(send, SourceSend::Sent { .. });
            if series.created.is_ok() && (!sent || read_back != "present") {
                reasons.push(json!({
                    "code": "SourcesIncomplete",
                    "message": format!("{label}: {}{detail}; read back: {read_back}", send.label()),
                }));
            }
            outcomes.push(outcome);
        }
        if let Value::Object(object) = &mut result {
            object.insert("sourceOutcomes".into(), Value::Array(outcomes));
        }
        if let Some(id) = &hold {
            let command = hold_get_command(&after.session.account.email, planned.case, id);
            let _ = writeln!(
                after.session.env.stderr,
                "notice: a hold may take up to 24 hours to apply (Docs); check it with '{command}'"
            );
        }
        let missing = reasons
            .iter()
            .any(|reason| reason["code"] == "SourcesIncomplete");
        if let (true, Ok(_), Some(id), true) = (missing, &series.created, &hold, query_kept) {
            let complete = read
                .as_ref()
                .is_some_and(|read| read.users.is_some() && read.sites.is_some());
            // A listed source that a complete read shows absent, on a hold
            // `hold source add` would accept.
            let absent = check.as_ref().is_some_and(|check| {
                check["listed"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|entry| entry["state"] == "absent")
            });
            let advisable = read
                .as_ref()
                .is_some_and(|read| add_advisable(read, &planned.list, query_kept));
            if advisable && absent {
                reasons.push(json!({
                    "code": "SourcesIncomplete",
                    "message": "the hold holds only the sources it reads; 'purview hold source \
                                add' adds a missing source of its hold list",
                }));
            } else if record.is_none() || !complete {
                let command = hold_get_command(&after.session.account.email, planned.case, id);
                reasons.push(json!({
                    "code": "SourcesIncomplete",
                    "message": format!(
                        "the hold and its sources could not be read in full, so no next step is \
                         certain; check them with '{command}' first"
                    ),
                }));
            }
        }
        Ok(Applied::Result { result, reasons })
    }

    /// An unclear create: the case's holds with the planned name, as
    /// candidates. A hold's `createdBy` cannot identify the account
    /// (Observed, PR 8.0a), so the match is by name only.
    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some(planned) = self.planned.clone() else {
            return Ok(Reconciled::default());
        };
        let (listing, failure) = preflight
            .graph
            .list_partial(
                &ReadRoute::LegalHolds(planned.case),
                &Query::new(),
                preflight.log,
            )
            .await
            .map_err(without_graph_message)?;
        let incomplete = failure.is_some() || listing.stopped.is_some();
        let (matches, unreadable) = split_by_name(listing.items, &planned.name);
        let holds: Vec<HoldRecord> = matches
            .into_iter()
            .filter_map(HoldRecord::from_value)
            .collect();
        let candidates: Vec<String> = holds
            .iter()
            .map(|hold| {
                format!(
                    "hold {} in case {}",
                    hold_candidates(std::slice::from_ref(hold)),
                    planned.case
                )
            })
            .collect();
        Ok(Reconciled {
            notes: reconcile_notes(
                "hold",
                candidates.is_empty(),
                incomplete,
                failure.as_ref(),
                unreadable,
                hold_list_command(&preflight.account.email, planned.case),
            ),
            candidates,
        })
    }
}

/// `hold source add <case> --hold-id ID (--person ADDRESS [--onedrive] |
/// --team TEAM | --site URL)`: one source of the hold's list that a
/// complete read shows absent, under its own approval.
pub struct HoldSourceAdd {
    case: CaseKey,
    hold: HoldKey,
    source: AddedSource,
    /// `naming.marker`, shown for information only.
    marker: String,
    planned: Option<PlannedAdd>,
    expect_digest: Option<String>,
}

#[derive(Debug, Clone)]
struct PlannedAdd {
    case: CaseId,
    hold: HoldId,
    list: HoldList,
    index: usize,
    /// The subject of the hold as the plan read it.
    subject: Value,
    /// The sources as the plan read them, in Graph's order, which the read
    /// after the request must all still show.
    scope: Value,
}

/// The one source `hold source add` names, checked before sign-in.
#[derive(Debug, Clone)]
enum AddedSource {
    /// A person's mailbox, or with `--onedrive` their OneDrive.
    Person { address: String, onedrive: bool },
    /// A team's group mailbox, by group id or address.
    Team(String),
    /// A site's root.
    Site(SiteUrl),
}

/// The flags of `hold source add`'s one source, as given.
#[derive(Debug, Clone, Default)]
pub struct AddedSourceFlags {
    pub person: Option<String>,
    pub onedrive: bool,
    pub team: Option<String>,
    pub site: Option<String>,
}

impl AddedSource {
    fn new(flags: AddedSourceFlags) -> Result<Self> {
        let refused = |what: &str| PurviewError::SourceRefused(format!("{what}; nothing was sent"));
        match (flags.person, flags.team, flags.site, flags.onedrive) {
            (Some(person), None, None, onedrive) => Ok(Self::Person {
                address: crate::sources::mail_address(&person)
                    .ok_or_else(|| refused("--person is not a full address (name@domain)"))?,
                onedrive,
            }),
            (None, Some(team), None, false) => Ok(Self::Team(
                super::search::team_key(&team)
                    .ok_or_else(|| refused("--team is not a group object id or full address"))?,
            )),
            (None, None, Some(site), false) => {
                let url = SiteUrl::parse(site.trim()).ok_or_else(|| {
                    refused(&format!(
                        "--site is not a site URL of the allowed form ({})",
                        crate::sources::SITE_FORM_TEXT
                    ))
                })?;
                if !site_root(&url) {
                    return Err(not_site_root("--site"));
                }
                Ok(Self::Site(url))
            }
            _ => Err(refused(
                "give exactly one of --person (with --onedrive for their OneDrive), --team and \
                 --site",
            )),
        }
    }

    /// The flag the source came from, for messages.
    fn flag(&self) -> &'static str {
        match self {
            Self::Person { onedrive: true, .. } => "--person with --onedrive",
            Self::Person { .. } => "--person",
            Self::Team(_) => "--team",
            Self::Site(_) => "--site",
        }
    }
}

/// The listed source `found` names, by kind and directory object id for a
/// person, OneDrive or team, by URL for a site; `None` when the list holds
/// no such entry.
fn listed_index(list: &HoldList, found: &Intended) -> Option<usize> {
    list.sources()
        .iter()
        .position(|listed| match (listed, found) {
            (Intended::Mailbox { id: a, .. }, Intended::Mailbox { id: b, .. })
            | (Intended::Team { id: a, .. }, Intended::Team { id: b, .. })
            | (Intended::OneDrive { id: a, .. }, Intended::OneDrive { id: b, .. }) => a == b,
            (Intended::Site { url: a }, Intended::Site { url: b }) => a.same(b),
            _ => false,
        })
}

/// Whether the directory still gives a listed source as the list holds
/// it: the same address for a mailbox or team, the same URL for a
/// OneDrive. The list's value is what is sent; if the directory now gives
/// another, it may belong to someone else by now.
fn same_as_listed(listed: &Intended, found: &Intended) -> bool {
    match (listed, found) {
        (Intended::Mailbox { id: a, mail: x }, Intended::Mailbox { id: b, mail: y })
        | (Intended::Team { id: a, mail: x }, Intended::Team { id: b, mail: y }) => {
            a == b && x.eq_ignore_ascii_case(y)
        }
        (Intended::OneDrive { id: a, url: x }, Intended::OneDrive { id: b, url: y }) => {
            a == b && x.same(y)
        }
        (Intended::Site { url: x }, Intended::Site { url: y }) => x.same(y),
        _ => false,
    }
}

impl HoldSourceAdd {
    /// Checks the flags before sign-in: exactly one source, a person's
    /// full address, a team's group id or address, or a site's root.
    pub fn new(case: CaseKey, hold: HoldKey, source: AddedSourceFlags) -> Result<Self> {
        Ok(Self {
            case,
            hold,
            source: AddedSource::new(source)?,
            marker: String::new(),
            planned: None,
            expect_digest: None,
        })
    }

    /// Holds a run to an earlier plan's digest (`--expect-digest`,
    /// already checked).
    pub fn expecting(mut self, digest: Option<String>) -> Self {
        self.expect_digest = digest;
        self
    }

    /// The hold as the plan read it (`docs/SPEC.md` section 3.5): its
    /// status, enabled state, errors and query, whether its description
    /// holds `naming.marker`, and each source with its `holdStatus`. Tenant
    /// text sits under `contentQuery`, `errors`, `email` and `siteWebUrl`,
    /// which `--wrap-untrusted` wraps.
    fn hold_state(&self, hold: &HoldId, now: &HoldNow) -> Value {
        let raw = &now.record.raw;
        let field = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
        let marked = !self.marker.is_empty()
            && now
                .record
                .description
                .as_deref()
                .is_some_and(|description| description.contains(&self.marker));
        let mut sources = Vec::new();
        for (index, user) in now.users.iter().enumerate() {
            sources.push(json!({
                "source": format!("user source #{}", index + 1),
                "email": user.get("email").cloned().unwrap_or(Value::Null),
                "includedSources": user.get("includedSources").cloned().unwrap_or(Value::Null),
                "holdStatus": user.get("holdStatus").cloned().unwrap_or(Value::Null),
            }));
        }
        for (index, site) in now.sites.iter().enumerate() {
            sources.push(json!({
                "source": format!("site source #{}", index + 1),
                "siteWebUrl": site.pointer("/site/webUrl").cloned().unwrap_or(Value::Null),
                "holdStatus": site.get("holdStatus").cloned().unwrap_or(Value::Null),
            }));
        }
        json!({
            "hold": hold.as_str(),
            "status": field("status"),
            "isEnabled": field("isEnabled"),
            "errors": field("errors"),
            "contentQuery": field("contentQuery"),
            "marked": marked,
            "sources": sources,
        })
    }

    /// The source as the directory gives it now, or as typed for a site.
    async fn wanted(&self, preflight: &mut Preflight<'_>) -> Result<Intended> {
        Ok(match &self.source {
            AddedSource::Person { address, onedrive } => {
                let person = find_person(
                    preflight.graph,
                    address,
                    "--person",
                    PersonReads {
                        onedrive: *onedrive,
                        names: false,
                        hold: true,
                    },
                    preflight.log,
                )
                .await?;
                match person.onedrive {
                    Some(url) => Intended::OneDrive { id: person.id, url },
                    None => Intended::Mailbox {
                        id: person.id,
                        mail: person.mail,
                    },
                }
            }
            AddedSource::Team(key) => {
                let team = find_team(preflight.graph, key, "--team", preflight.log).await?;
                Intended::Team {
                    id: team.id,
                    mail: team.mail,
                }
            }
            AddedSource::Site(url) => Intended::Site { url: url.clone() },
        })
    }
}

/// The hold, its list, its subject and both source lists as they read now.
struct HoldNow {
    record: HoldRecord,
    list: HoldList,
    subject: Value,
    /// The sources' scope in Graph's order.
    scope: Value,
    users: Vec<Value>,
    sites: Vec<Value>,
}

/// Reads the hold by id and both source lists to their last pages, and
/// refuses what `hold source add` may not extend: no single well-formed
/// hold list (`SourcesUnverified`), a disabled hold or a query other than
/// the list records (`HoldNotAddable`), and a scope that cannot be
/// established (`HoldScopeUnverified`).
async fn hold_now(
    preflight: &mut Preflight<'_>,
    case: CaseId,
    key: &HoldKey,
) -> Result<(HoldId, HoldNow)> {
    let (id, record, _) = resolve_hold(preflight.graph, case, key, preflight.log)
        .await
        .map_err(|error| match error {
            PurviewError::HoldNotFound(_) => super::hold::not_found_listing(
                case,
                key,
                &hold_list_command(&preflight.account.email, case),
            ),
            error => error,
        })?;
    let list = match holds::find(record.description.as_deref()) {
        HoldFound::One(list) => list,
        HoldFound::None => {
            return Err(PurviewError::SourcesUnverified(format!(
                "hold {id} has no hold list in its description, so this command cannot tell which \
                 sources it should have; nothing was sent"
            )))
        }
        HoldFound::Malformed => {
            return Err(PurviewError::SourcesUnverified(format!(
                "the hold list in the description of hold {id} is not of the tool's form; nothing \
                 was sent"
            )))
        }
    };
    // A release can be asynchronous or partial (Docs), so a disabled hold
    // is not said to hold nothing: only that it reads disabled.
    if record.raw.get("isEnabled") != Some(&Value::Bool(true)) {
        let reads = match record.raw.get("isEnabled") {
            Some(Value::Bool(false)) => "reads disabled (isEnabled is false)",
            _ => "has an isEnabled that is missing or not true or false",
        };
        return Err(PurviewError::HoldNotAddable(format!(
            "hold {id} {reads}, so no source is added to it; whether it still preserves content \
             is not confirmed. Nothing was sent"
        )));
    }
    if let Some(state) = list.query_state(record.raw.get("contentQuery")) {
        if state != "matches" {
            return Err(PurviewError::HoldNotAddable(format!(
                "the query of hold {id} is not the one its hold list records ({state}), so the \
                 hold no longer holds what its plan said; nothing was sent"
            )));
        }
    }
    // The restrictions `hold create` applies hold here too (`docs/SPEC.md`
    // section 6.10): a source is never added under a query with
    // `itemclass:` or `NEAR(n=N)`, nor under one the guard's parser cannot
    // read, nor under `date>=` or `date<=` on a hold with a site or
    // OneDrive.
    if let QueryRead::Text(query) = holds::query_of(record.raw.get("contentQuery")) {
        if Kinds::of(&list).files {
            if let Some(error) = date_refusal(query, &format!("the query of hold {id}")) {
                return Err(error);
            }
        }
        let refused = crate::kql::parser::parse(query).map_or(true, |node| {
            crate::kql::parser::has_item_class(&node)
                || !crate::kql::parser::near_pairs(&node).is_empty()
        });
        if refused {
            return Err(PurviewError::HoldQueryRefused(format!(
                "the query of hold {id} holds an itemclass: restriction or NEAR(n=N), or cannot \
                 be parsed, so no source is added under it; nothing was sent"
            )));
        }
    }
    let (users, sites) = source_lists(preflight.graph, case, &id, preflight.log).await?;
    let subject =
        holds::subject(&record.raw, users.as_deref(), sites.as_deref()).map_err(|reason| {
            PurviewError::HoldScopeUnverified(format!(
                "the scope of hold {id} cannot be established: {reason}; nothing was sent"
            ))
        })?;
    // In Graph's order, so that diagnostics number sources as the plan does.
    let scope = holds::scope(users.as_deref(), sites.as_deref()).unwrap_or(Value::Null);
    Ok((
        id,
        HoldNow {
            record,
            list,
            subject,
            scope,
            users: users.unwrap_or_default(),
            sites: sites.unwrap_or_default(),
        },
    ))
}

impl HoldNow {
    /// Each listed source's state, `present`, `conflicting`, `absent` or
    /// `unread`.
    fn states(&self) -> Vec<String> {
        let check = holds::source_check(
            &self.list,
            self.record.raw.get("contentQuery"),
            Some(&self.users),
            Some(&self.sites),
        );
        check["listed"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| entry["state"].as_str().unwrap_or("unread").to_owned())
            .collect()
    }
}

/// A failed read after approval as `HoldChanged` (through `changed`),
/// except a broken sign-in, through any context, which stays the error.
fn changed_unless_token(
    error: PurviewError,
    changed: impl FnOnce(PurviewError) -> PurviewError,
) -> PurviewError {
    if error.is_token_unavailable() {
        error
    } else {
        changed(error)
    }
}

/// Refuses a listed source that is not absent.
fn not_absent(list: &HoldList, index: usize, hold: &HoldId, state: &str) -> Option<PurviewError> {
    let label = list.label(index);
    match state {
        "absent" => None,
        "present" => Some(PurviewError::SourceRefused(format!(
            "{label} of hold {hold} is present already; nothing was sent"
        ))),
        "conflicting" => Some(PurviewError::SourceRefused(format!(
            "{label} of hold {hold} is covered by a user source in another shape (the listed \
             address with other included sources, or the listed OneDrive as its siteWebUrl), so \
             adding it again could not make it match the hold list; nothing was sent"
        ))),
        _ => Some(PurviewError::SourcesUnverified(format!(
            "{label} of hold {hold} cannot be shown absent from the hold's sources; nothing was \
             sent"
        ))),
    }
}

#[async_trait]
impl WriteCommand for HoldSourceAdd {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    /// Keeps `naming.marker`, which the plan shows for information only.
    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        self.marker = settings.naming.marker.clone();
        Ok(())
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let case =
            active_case(preflight, &self.case, "no source can be added to its holds").await?;
        let (hold, now) = hold_now(preflight, case.id, &self.hold).await?;
        let found = self.wanted(preflight).await?;
        let flag = self.source.flag();
        let Some(index) = listed_index(&now.list, &found) else {
            return Err(PurviewError::SourceRefused(format!(
                "{flag} names a source ({}) that is not in the hold list of hold {hold}; only a \
                 source the list holds can be added; nothing was sent",
                found.kind()
            )));
        };
        // The list's address or URL is what is sent. If the directory now
        // gives another one, it may belong to someone else by now.
        if !same_as_listed(&now.list.sources()[index], &found) {
            return Err(PurviewError::SourceRefused(format!(
                "{flag} names {} of hold {hold}, whose mail address or URL in the directory is \
                 no longer the one in the hold list; nothing was sent",
                now.list.label(index)
            )));
        }
        let states = now.states();
        if let Some(error) = not_absent(&now.list, index, &hold, &states[index]) {
            return Err(error);
        }
        let query = match holds::query_of(now.record.raw.get("contentQuery")) {
            QueryRead::Text(query) => Some(query.to_owned()),
            _ => None,
        };
        let source = &now.list.sources()[index];
        let mut effects = vec![format!(
            "Adds {} of the hold list, {}, to hold {hold} in case {}.",
            now.list.label(index),
            source_text(source),
            case.id
        )];
        effects.extend(hold_effects(1, query.is_some()));
        effects.push("Adds no custodians or non-custodial data sources.".to_owned());
        let preflight_lines =
            vec![
            self.hold_state(&hold, &now),
            active_case_line(case.id, &self.case),
            Value::String(format!(
                "hold {hold}: enabled, query {}, hold list of {} sources",
                if query.is_some() {
                    "as its list records"
                } else {
                    "none"
                },
                now.list.sources().len()
            )),
            Value::String(format!(
                "sources read to the end: {} user, {} site; {} is absent",
                now.users.len(),
                now.sites.len(),
                now.list.label(index)
            )),
            Value::String(match &self.source {
                AddedSource::Person { onedrive: true, .. } => {
                    "directory: --person found as the listed user, with the listed OneDrive \
                     URL in mySite"
                }
                AddedSource::Person { .. } => "directory: --person found as the listed user",
                AddedSource::Team(_) => "directory: --team found as the listed team",
                AddedSource::Site(_) => {
                    "--site: checked for its form and as a site's root only, and found in the \
                     hold list; no read confirms that the site exists"
                }
            }
            .to_owned()),
        ];
        let plan = WritePlan::add_hold_source(
            PlanText {
                command: "hold source add",
                account: preflight.account.email.clone(),
                tenant: preflight.account.tenant_id.clone(),
                effects,
                warnings: hold_warnings(query.as_deref(), Kinds::of(&now.list)),
                preflight: preflight_lines,
            },
            case.id,
            hold.clone(),
            &hold_source(source),
        )?
        .with_typed_confirmation("case name", typed_name(&case));
        self.planned = Some(PlannedAdd {
            case: case.id,
            hold,
            subject: now.subject.clone(),
            scope: now.scope.clone(),
            list: now.list,
            index,
        });
        Ok(Planned::Write(plan))
    }

    /// The hold, its sources and the person again, after approval: the
    /// subject must be the plan's, the source still absent, and the
    /// directory must still give the listed id and address.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "hold source add was approved without a plan",
            ));
        };
        let hold = &planned.hold;
        let changed = |what: &str| {
            PurviewError::HoldChanged(format!(
                "hold {hold} changed after the plan was shown ({what}); nothing was sent. Run the \
                 command again to see a new plan"
            ))
        };
        // A case that started closing during approval takes no source.
        active_case(
            preflight,
            &CaseKey::Id(planned.case),
            "no source can be added to its holds",
        )
        .await
        .map_err(|error| {
            changed_unless_token(error, |error| match error {
                PurviewError::CaseNotActive(_) => changed("the case is no longer active"),
                error => changed(&format!("the case could not be read again: {error}")),
            })
        })?;
        let (_, now) = hold_now(preflight, planned.case, &HoldKey::Id(hold.clone()))
            .await
            .map_err(|error| changed_unless_token(error, |error| changed(&error.to_string())))?;
        if now.subject != planned.subject {
            return Err(changed(
                "its name, description, query, enabled state or sources",
            ));
        }
        let state = now.states()[planned.index].clone();
        if state != "absent" {
            return Err(changed(&format!(
                "{} now reads {state}",
                planned.list.label(planned.index)
            )));
        }
        // A person or team no longer found, or found as another, is a
        // change since the plan, not a new refusal.
        let found = self.wanted(preflight).await.map_err(|error| {
            // The lookup's own message keeps a read failure's code, status
            // and hint; it names the flag, never the address.
            changed_unless_token(error, |error| {
                changed(&format!(
                    "the directory lookup of {} after approval did not succeed: {error}",
                    planned.list.label(planned.index)
                ))
            })
        })?;
        let listed = &planned.list.sources()[planned.index];
        if listed_index(&planned.list, &found) != Some(planned.index)
            || !same_as_listed(listed, &found)
        {
            return Err(changed(&format!(
                "the directory no longer gives {} as the hold list holds it",
                planned.list.label(planned.index)
            )));
        }
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let Some(planned) = self.planned.clone() else {
            return Err(PurviewError::message(
                "hold source add was applied without a plan",
            ));
        };
        // Built from a read after the 201, never from the answer, which
        // read applied a minute before a read gave notApplied (Observed,
        // PR 8.0a). The Location header is never read.
        let read = read_back(
            &after.session.graph,
            planned.case,
            &planned.hold,
            &mut after.session.env.stderr,
        )
        .await;
        let mut result = read
            .record
            .clone()
            .unwrap_or_else(|| json!({ "id": planned.hold.as_str() }));
        let mut reasons = Vec::new();
        let check = state_reasons(
            hold_get_command(&after.session.account.email, planned.case, &planned.hold),
            &planned.hold,
            &read,
            &planned.list,
            QueryWanted::Listed,
            &mut result,
            &mut reasons,
        );
        let listed = check["listed"].as_array().cloned().unwrap_or_default();
        let entry = listed.get(planned.index).cloned().unwrap_or(Value::Null);
        let read_back = entry["state"].as_str().unwrap_or("unread").to_owned();
        let label = planned.list.label(planned.index);
        if read_back == "unread" {
            reasons.push(json!({
                "code": "SourcesIncomplete",
                "message": format!(
                    "Graph accepted {label} (HTTP {}), but the hold's sources could not be read \
                     in full afterwards, so it is not shown present",
                    response.status
                ),
            }));
        } else if read_back != "present" {
            reasons.push(json!({
                "code": "SourcesIncomplete",
                "message": format!(
                    "Graph accepted {label} (HTTP {}), but {} shows it {read_back}",
                    response.status,
                    read_text(&read)
                ),
            }));
        }
        // `hold source add` is advised only for a hold that still holds the
        // list, with the query the list records: what it checks before it
        // sends anything.
        let query_kept = !reasons
            .iter()
            .any(|reason| reason["code"] == "QueryChanged");
        let list_kept = holds_list(read.record.as_ref(), &planned.list);
        let advisable = add_advisable(&read, &planned.list, query_kept);
        // As for `hold create`: a hold read back without the list planned
        // against is a reason of its own, with the portal advice only while
        // its query is the one the list records.
        if read.record.is_some() && !list_kept {
            let enabled = read
                .record
                .as_ref()
                .and_then(|record| record.get("isEnabled"))
                == Some(&Value::Bool(true));
            let advice = if query_kept && enabled {
                "; add any missing source in the Purview portal"
            } else {
                ""
            };
            reasons.push(json!({
                "code": "SourcesUnverified",
                "message": format!(
                    "hold {} reads a description that no longer holds the hold list this \
                     command planned against, so 'purview hold source add' cannot add to \
                     it{advice}",
                    planned.hold
                ),
            }));
        }
        // The hold holds only what it reads: every other source of its list
        // must read present too (`docs/safety.md`, "Placing a hold").
        for (at, other) in listed.iter().enumerate() {
            let state = other["state"].as_str().unwrap_or("unread");
            if at == planned.index || state == "present" {
                continue;
            }
            let other_label = planned.list.label(at);
            let message = if state == "unread" {
                format!("{other_label} of the hold list could not be shown present")
            } else if state == "absent" && advisable {
                format!(
                    "{other_label} of the hold list is absent in {}; 'purview hold source add' \
                     adds a listed source that is absent",
                    read_text(&read)
                )
            } else {
                format!(
                    "{other_label} of the hold list is {state} in {}",
                    read_text(&read)
                )
            };
            reasons.push(json!({"code": "SourcesIncomplete", "message": message}));
        }
        for removed in
            holds::removed_since(&planned.scope, read.users.as_deref(), read.sites.as_deref())
        {
            reasons.push(json!({"code": "SourcesIncomplete", "message": removed}));
        }
        if let Value::Object(object) = &mut result {
            object.insert(
                "sourceOutcomes".into(),
                json!([{
                    "source": label,
                    "sent": "sent",
                    "status": response.status,
                    "readBack": read_back,
                    "holdStatus": entry.get("holdStatus").cloned().unwrap_or(Value::Null),
                }]),
            );
        }
        let command = hold_get_command(&after.session.account.email, planned.case, &planned.hold);
        let _ = writeln!(
            after.session.env.stderr,
            "notice: a hold may take up to 24 hours to apply (Docs); check it with '{command}'"
        );
        Ok(Applied::Result { result, reasons })
    }

    /// After an unclear outcome: both source lists once, and the source's
    /// state. Nothing is sent again.
    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some(planned) = self.planned.clone() else {
            return Ok(Reconciled::default());
        };
        let (users, sites) =
            source_lists(preflight.graph, planned.case, &planned.hold, preflight.log).await?;
        let check = holds::source_check(&planned.list, None, users.as_deref(), sites.as_deref());
        let state = check["listed"][planned.index]["state"]
            .as_str()
            .unwrap_or("unread")
            .to_owned();
        let label = planned.list.label(planned.index);
        // A source is seen in its own list only, so that list's read alone
        // can show it present; absence needs both lists.
        let complete = users.is_some() && sites.is_some();
        let (own, other, own_read) = if planned.list.sources()[planned.index].url().is_some() {
            ("site", "user", sites.is_some())
        } else {
            ("user", "site", users.is_some())
        };
        let mut read = lists_read_text(users.is_some(), sites.is_some()).to_owned();
        read[..1].make_ascii_uppercase();
        let note = match state.as_str() {
            "present" => format!("{read} shows {label} present on hold {}.", planned.hold),
            "conflicting" => format!(
                "{read} shows {label} on hold {} covered by a user source in another shape.",
                planned.hold
            ),
            _ if own_read && !complete => format!(
                "The {own} sources of hold {} were read in full and do not show {label}, but the \
                 {other} sources could not be read, so it is not shown absent; check with '{}'.",
                planned.hold,
                hold_get_command(&preflight.account.email, planned.case, &planned.hold)
            ),
            "absent" => format!(
                "A complete read shows {label} absent from hold {}; 'purview hold source add' \
                 sends it only after a complete read shows it absent again.",
                planned.hold
            ),
            _ => format!(
                "The hold's sources could not be read to their end; check with '{}'.",
                hold_get_command(&preflight.account.email, planned.case, &planned.hold)
            ),
        };
        Ok(Reconciled {
            candidates: Vec::new(),
            notes: vec![note],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_sign_in_stays_the_error_through_any_context() {
        let changed = |_| PurviewError::HoldChanged("changed".into());
        let token = || PurviewError::TokenUnavailable(Box::new(PurviewError::message("x")));
        let wrapped = token().context("reading the hold");
        assert!(changed_unless_token(token(), changed).is_token_unavailable());
        assert!(changed_unless_token(wrapped, changed).is_token_unavailable());
        assert!(matches!(
            changed_unless_token(PurviewError::message("gone"), changed),
            PurviewError::HoldChanged(_)
        ));
    }
}

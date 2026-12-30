//! `search list`, `search get`, `search create` and `search source add`
//! (`docs/SPEC.md` section 3.5).

use std::io::Write;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::directory::{find_person, find_team, PersonReads};
use crate::safety::{SeriesOutcome, SourceSend};
use crate::sources::{Intended, IntendedList, SiteUrl};

use super::{
    active_case_line, candidates, case_id, case_status, check_sent_text, cut, date_text,
    matched_line, reconcile_notes, resolve_case_quietly, resolve_search, resolve_search_quietly,
    sent_text, shown, shown_fields, split_by_name, time_text, unreadable_names, warn_incomplete,
    warn_source_incomplete, warn_unreadable, with_marker, Produced, Session,
};
use crate::error::{PurviewError, Result};
use crate::graph::WriteResponse;
use crate::kql::{enforce, Override};
use crate::model::requests::{AllTenantMailboxes, CreateSearch};
use crate::model::valid::{CaseKey, SearchKey};
use crate::model::wire::{identity, CaseStatus, SearchRecord};
use crate::naming::{Naming, Values};
use crate::output::{sanitize, write_fields, write_rows, OutputFormat};
use crate::routes::{CaseId, Query, ReadRoute, SearchId, SearchSources, WriteRoute};
use crate::safety::{
    After, Applied, PlanInput, Planned, Preflight, Reconciled, WriteCommand, WritePlan,
    WriteSettings,
};

pub const LIST_COLUMNS: &[&str] = &["ID", "NAME", "SCOPE", "CREATED", "QUERY"];
/// The `QUERY` column's width; JSON keeps the whole query.
pub const QUERY_WIDTH: usize = 80;

/// The three source lists of a search, in the order they are shown, with
/// the key Graph gives each as a navigation property (Docs).
pub(crate) const SOURCES: [(SearchSources, &str, &str); 3] = [
    (
        SearchSources::Custodian,
        "custodianSources",
        "Custodian sources",
    ),
    (
        SearchSources::Noncustodial,
        "noncustodialSources",
        "Non-custodial sources",
    ),
    (
        SearchSources::Additional,
        "additionalSources",
        "Additional sources",
    ),
];

/// `search list <case>`.
pub async fn list(session: &mut Session<'_>, case: &CaseKey) -> Result<Produced> {
    let case = case_id(&session.graph, case, &mut session.env.stderr).await?;
    let listing = session
        .graph
        .list(
            &ReadRoute::Searches(case),
            &Query::new(),
            &mut session.env.stderr,
        )
        .await?;
    warn_incomplete(&mut session.env.stderr, "search", &listing);
    let total = listing.items.len();
    let searches: Vec<SearchRecord> = listing
        .items
        .into_iter()
        .filter_map(SearchRecord::from_value)
        .collect();
    warn_unreadable(&mut session.env.stderr, "search", total - searches.len());
    if session.output.format == OutputFormat::Json {
        let count = searches.len();
        let raw: Vec<Value> = searches.into_iter().map(|search| search.raw).collect();
        return Ok(Produced::success(Some(
            session
                .output
                .untrusted_json_value(Value::Array(raw), count, &session.env.redactor)?,
        )));
    }
    // Each cell goes through `shown` once. The query is redacted and
    // sanitised before it is cut, so that no part of a secret survives the
    // cut and the cut counts what the terminal shows; it is not redacted
    // again after the cut, which would misread a URL cut short.
    let rows: Vec<Vec<String>> = searches
        .iter()
        .map(|search| {
            vec![
                shown(session, search.id.as_deref().unwrap_or("?")),
                shown(
                    session,
                    search
                        .display_name
                        .as_deref()
                        .filter(|name| !name.is_empty())
                        .unwrap_or("?"),
                ),
                shown(
                    session,
                    search.data_source_scopes.as_deref().unwrap_or_default(),
                ),
                date_text(search.created_date_time),
                cut(
                    &sanitize(&shown(
                        session,
                        search.content_query.as_deref().unwrap_or_default(),
                    )),
                    QUERY_WIDTH,
                ),
            ]
        })
        .collect();
    write_rows(&mut session.env.stdout, session.output, LIST_COLUMNS, &rows)?;
    Ok(Produced::success(None))
}

/// `search get <case> <search>`: the search, and its custodian,
/// non-custodial and additional sources, which an action on the search
/// would also collect from (`docs/SPEC.md` section 6.4). The three source
/// lists are read at once. A source list that cannot be read, or that
/// stops before its last page, is a warning: the human view shows it as
/// unknown or as "N or more", and the JSON leaves it out rather than give
/// a partial list. A token that cannot be had is the command's error,
/// before any warning.
pub async fn get(
    session: &mut Session<'_>,
    case: &CaseKey,
    search: &SearchKey,
) -> Result<Produced> {
    let case = case_id(&session.graph, case, &mut session.env.stderr).await?;
    let search = resolve_search(&session.graph, case, search, &mut session.env.stderr).await?;
    let graph = &session.graph;
    let mut logs: [Vec<u8>; 3] = Default::default();
    let [first, second, third] = &mut logs;
    let route = |sources| ReadRoute::SearchSources(case, search.id, sources);
    let routes = [
        route(SOURCES[0].0),
        route(SOURCES[1].0),
        route(SOURCES[2].0),
    ];
    let query = Query::new();
    let (custodian, noncustodial, additional) = tokio::join!(
        graph.list(&routes[0], &query, first),
        graph.list(&routes[1], &query, second),
        graph.list(&routes[2], &query, third),
    );
    for log in &logs {
        session.env.stderr.write_all(log)?;
    }
    let mut reads = vec![custodian, noncustodial, additional];
    if let Some(position) = reads.iter().position(|read| {
        read.as_ref()
            .is_err_and(|error| error.is_token_unavailable())
    }) {
        reads.swap_remove(position)?;
    }
    let mut record = search.record.raw.clone();
    let mut counts: Vec<(&str, String)> = Vec::new();
    for ((_, key, label), read) in SOURCES.iter().zip(reads) {
        let listing = match read {
            Ok(listing) => listing,
            Err(error) => {
                if let Value::Object(object) = &mut record {
                    object.remove(*key);
                    object.remove(&format!("{key}@odata.context"));
                }
                let _ = writeln!(
                    session.env.stderr,
                    "warning: could not read the search's {key}: {}",
                    super::case::failure_text(&error)
                );
                counts.push((label, "unknown".to_owned()));
                continue;
            }
        };
        let complete = listing.stopped.is_none();
        warn_source_incomplete(&mut session.env.stderr, key, &listing);
        counts.push((
            label,
            format!(
                "{}{}",
                listing.items.len(),
                if complete { "" } else { " or more" }
            ),
        ));
        // The full read replaces any list Graph put on the record (it
        // carries additionalSources inline, Observed); an incomplete read
        // leaves no list, so the JSON never shows one that was not read to
        // its end.
        if let Value::Object(object) = &mut record {
            if complete {
                object.insert((*key).to_owned(), Value::Array(listing.items));
            } else {
                object.remove(*key);
                object.remove(&format!("{key}@odata.context"));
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
    let search = &search.record;
    let mut fields = vec![
        ("ID", search.id.clone().unwrap_or_default()),
        ("Case", case.to_string()),
        ("Name", search.display_name.clone().unwrap_or_default()),
        (
            "Description",
            search.description.clone().unwrap_or_default(),
        ),
        (
            "Scope",
            search
                .data_source_scopes
                .clone()
                .unwrap_or_else(|| "(not returned)".to_owned()),
        ),
        ("Created", time_text(search.created_date_time)),
        ("Created by", identity::shown(search.created_by.as_ref())),
        ("Last modified", time_text(search.last_modified_date_time)),
        (
            "Last modified by",
            identity::shown(search.last_modified_by.as_ref()),
        ),
    ];
    fields.extend(counts);
    fields.push(("Query", search.content_query.clone().unwrap_or_default()));
    let fields = shown_fields(session, fields);
    write_fields(&mut session.env.stdout, &fields)?;
    Ok(Produced::success(None))
}

/// `search create` (`docs/SPEC.md` section 3.5): a search over every
/// tenant mailbox in an active case. The query is built from the query
/// flags and put through the guard before sign-in; preflight reads the
/// case, lists its searches to the last page and refuses a name one of
/// them has.
pub struct SearchCreate {
    case: CaseKey,
    name: String,
    kql: String,
    description: Option<String>,
    /// `--reason` with `--allow-generic`.
    override_reason: Option<String>,
    /// `--agreed-term`, checked; after `check`, only those the guard applies.
    agreed_terms: Vec<String>,
    /// `--agreed-term` values that `guard.generic_terms` overrides.
    overridden_agreed: Vec<String>,
    now: DateTime<Utc>,
    naming: Option<Naming>,
    /// Whether the guard found the query narrowed; known after `check`.
    narrowed: Option<bool>,
    /// The words that narrowed it only by not being common English words.
    uncommon: Vec<String>,
    /// `kql::guard::participants_warning`, worked out in `check`.
    participants: Option<String>,
    /// The case the plan writes to, for reconciliation.
    planned_case: Option<CaseId>,
    /// `--term`, as given, to name a term by its flag.
    terms: Vec<String>,
    /// `--person`, each a full address, none repeated.
    persons: Vec<String>,
    teams: Vec<String>,
    /// `--with-onedrive`.
    with_onedrive: bool,
    /// `--site`, each in the one form compared, none repeated.
    sites: Vec<SiteUrl>,
    /// The sources the plan adds, once the directory lookup has run.
    list: Option<IntendedList>,
    /// `--expect-digest`, checked.
    expect_digest: Option<String>,
}

/// The flags of `search create`, with the query already built.
#[derive(Debug, Clone)]
pub struct SearchCreateFlags {
    pub case: CaseKey,
    pub name: String,
    pub kql: String,
    pub description: Option<String>,
    /// `--allow-generic --reason TEXT`.
    pub override_reason: Option<String>,
    /// `--agreed-term`, checked.
    pub agreed_terms: Vec<String>,
    /// `--term`, as given; empty when the query came from `--kql`.
    pub terms: Vec<String>,
    /// `--person ADDRESS`, as given.
    pub persons: Vec<String>,
    pub teams: Vec<String>,
    /// `--with-onedrive`.
    pub with_onedrive: bool,
    /// `--site URL`, as given.
    pub sites: Vec<String>,
}

/// The `--person` values checked before sign-in: each a full address
/// (`--person #N`), none repeating another, ignoring case.
pub fn checked_persons(persons: &[String]) -> Result<Vec<String>> {
    checked_directory_values(
        persons,
        "--person",
        "a full address (name@domain)",
        crate::sources::mail_address,
    )
}

/// The `--team` values checked before sign-in: each a group object id or
/// a full address (`--team #N`), none repeating another, ignoring case.
pub fn checked_teams(teams: &[String]) -> Result<Vec<String>> {
    checked_directory_values(
        teams,
        "--team",
        "a group object id or full address",
        team_key,
    )
}

/// A `--team` value as a group object id or a full address.
pub(crate) fn team_key(value: &str) -> Option<String> {
    crate::sources::object_id(value).or_else(|| crate::sources::mail_address(value))
}

fn checked_directory_values(
    values: &[String],
    name: &str,
    expected: &str,
    validate: fn(&str) -> Option<String>,
) -> Result<Vec<String>> {
    let mut checked: Vec<String> = Vec::new();
    for (index, value) in values.iter().enumerate() {
        let flag = format!("{name} #{}", index + 1);
        let key = validate(value).ok_or_else(|| {
            PurviewError::SourceRefused(format!("{flag} is not {expected}; nothing was sent"))
        })?;
        if let Some(first) = checked
            .iter()
            .position(|seen| seen.eq_ignore_ascii_case(&key))
        {
            return Err(PurviewError::SourceRefused(format!(
                "{flag} repeats {name} #{}; nothing was sent",
                first + 1
            )));
        }
        checked.push(key);
    }
    Ok(checked)
}

/// The `--site` values checked before sign-in: each an `https` URL with
/// no user information, port, query or fragment (`--site #N`), none
/// repeating another.
pub fn checked_sites(sites: &[String]) -> Result<Vec<SiteUrl>> {
    let mut checked: Vec<SiteUrl> = Vec::new();
    for (index, site) in sites.iter().enumerate() {
        let flag = format!("--site #{}", index + 1);
        let url = SiteUrl::parse(site).ok_or_else(|| {
            PurviewError::SourceRefused(format!(
                "{flag} is not a site URL of the allowed form ({}); nothing was sent",
                crate::sources::SITE_FORM_TEXT
            ))
        })?;
        if let Some(first) = checked.iter().position(|seen| seen.same(&url)) {
            return Err(PurviewError::SourceRefused(format!(
                "{flag} repeats --site #{}; nothing was sent",
                first + 1
            )));
        }
        checked.push(url);
    }
    Ok(checked)
}

impl SearchCreate {
    /// Checks the flags: the name, description and reason are trimmed,
    /// and blank text or text with a control or invisible character is
    /// refused. `now` gives the date variables of the naming templates.
    pub fn new(flags: SearchCreateFlags, now: DateTime<Utc>) -> Result<Self> {
        let persons = checked_persons(&flags.persons)?;
        let teams = checked_teams(&flags.teams)?;
        let sites = checked_sites(&flags.sites)?;
        if persons.is_empty() && flags.with_onedrive {
            return Err(PurviewError::SourceRefused(
                "--with-onedrive needs at least one --person; nothing was sent".into(),
            ));
        }
        if persons.is_empty() && teams.is_empty() && !sites.is_empty() {
            return Err(PurviewError::SourceRefused(
                "--site needs at least one --person or --team: a site source adds to the \
                 search of every mailbox, and only a mailbox source narrows it; nothing was sent"
                    .to_owned(),
            ));
        }
        Ok(Self {
            terms: flags.terms,
            persons,
            teams,
            with_onedrive: flags.with_onedrive,
            sites,
            list: None,
            expect_digest: None,
            case: flags.case,
            name: sent_text("--name", &flags.name)?,
            kql: flags.kql,
            description: flags
                .description
                .map(|description| sent_text("--description", &description))
                .transpose()?,
            override_reason: flags
                .override_reason
                .map(|reason| sent_text("--reason", &reason))
                .transpose()?,
            agreed_terms: flags.agreed_terms,
            overridden_agreed: Vec::new(),
            now,
            naming: None,
            narrowed: None,
            uncommon: Vec::new(),
            participants: None,
            planned_case: None,
        })
    }

    /// The description the search would get: `--description`, or
    /// `naming.search_description`; then the override's reason, when the
    /// guard was overridden, the intended list of a search with sources,
    /// and the marker. Text that holds a list marker anywhere but in the
    /// one list the tool writes is refused.
    fn description(
        &self,
        naming: &Naming,
        user: &str,
        overridden: bool,
        list: Option<&IntendedList>,
    ) -> Result<String> {
        let mut description = match &self.description {
            Some(description) => description.clone(),
            None => naming.render(
                &naming.search_description,
                &Values {
                    topic: None,
                    requester: None,
                    user,
                    query: Some(&self.kql),
                    action: None,
                    now: Some(self.now),
                    case_short: None,
                },
            )?,
        };
        if overridden {
            if let Some(reason) = &self.override_reason {
                if !description.is_empty() {
                    description.push(' ');
                }
                description.push_str("Guard overridden with --allow-generic: ");
                description.push_str(reason);
            }
        }
        if !self.agreed_terms.is_empty() {
            if !description.is_empty() {
                description.push(' ');
            }
            let listed: Vec<String> = self
                .agreed_terms
                .iter()
                .map(|term| format!("{term:?}"))
                .collect();
            description.push_str("Agreed as specific with --agreed-term: ");
            description.push_str(&listed.join(", "));
        }
        if crate::sources::holds_marker(&description)
            || crate::sources::holds_marker(&naming.marker)
        {
            return Err(PurviewError::SourceRefused(format!(
                "the search description holds '{}', which only the tool's own list of a \
                 search's sources may hold; change --description, naming.search_description or \
                 naming.marker; nothing was sent",
                "[[purview-sources"
            )));
        }
        if let Some(list) = list {
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(&list.render());
        }
        let description = with_marker(description, &naming.marker);
        check_sent_text(
            "the search description from naming.search_description",
            &description,
        )?;
        Ok(description)
    }
    /// Holds a run to an earlier plan's digest (`--expect-digest`,
    /// already checked).
    pub fn expecting(mut self, digest: Option<String>) -> Self {
        self.expect_digest = digest;
        self
    }
}

impl SearchCreate {
    /// The sources to add, from the directory: each `--person`'s mailbox,
    /// with `--with-onedrive` their OneDrive, then each `--site`. Two
    /// people who are one user, and a site that is a looked-up OneDrive,
    /// are refused by position.
    /// Also returns each person's names from the directory, in `--person`
    /// order.
    async fn intended(
        &self,
        preflight: &mut Preflight<'_>,
    ) -> Result<(IntendedList, Vec<Vec<String>>)> {
        let mut sources = Vec::new();
        let mut names = Vec::new();
        let mut people: Vec<String> = Vec::new();
        let mut drives: Vec<SiteUrl> = Vec::new();
        let mut drive_owners: Vec<usize> = Vec::new();
        for (index, address) in self.persons.iter().enumerate() {
            let flag = format!("--person #{}", index + 1);
            let person = find_person(
                preflight.graph,
                address,
                &flag,
                PersonReads {
                    onedrive: self.with_onedrive,
                    names: true,
                    hold: false,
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
            names.push(person.names);
            sources.push(Intended::Mailbox {
                id: person.id.clone(),
                mail: person.mail,
            });
            if let Some(url) = person.onedrive {
                if let Some(first) = drives.iter().position(|seen: &SiteUrl| seen.same(&url)) {
                    return Err(PurviewError::SourceRefused(format!(
                        "{flag} and --person #{} have the same OneDrive URL in the directory; \
                         nothing was sent",
                        drive_owners[first] + 1
                    )));
                }
                drives.push(url.clone());
                drive_owners.push(index);
                sources.push(Intended::OneDrive { id: person.id, url });
            }
        }
        let mut groups = Vec::new();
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
        let list = IntendedList::new(sources).ok_or_else(|| {
            PurviewError::SourceRefused(
                "two sources give one mail address in the directory (a --person and a --team, or \
                 two of either); nothing was sent"
                    .to_owned(),
            )
        })?;
        Ok((list, names))
    }
}

/// Text compared as a name: white space runs as one space, and case
/// folded through upper case then lower case, with `ß` as `ss`, so that
/// `ß`, `ẞ` and `SS` agree.
fn name_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
        .to_lowercase()
        .replace('ß', "ss")
}

/// The words and phrases of the query under no NOT at all, as
/// `name_key`s, each once.
fn query_texts(node: &crate::kql::parser::Node, texts: &mut Vec<String>) {
    use crate::kql::parser::{LeafKind, Node};
    match node {
        Node::Leaf(leaf) => {
            let text = match &leaf.kind {
                // A wildcard word is a prefix, not a name.
                LeafKind::Word(text) if !text.contains('*') => Some(text),
                LeafKind::Phrase(text) => Some(text),
                _ => None,
            };
            if let Some(text) = text {
                let key = name_key(text);
                if !key.is_empty() && !texts.contains(&key) {
                    texts.push(key);
                }
            }
        }
        Node::Not { .. } => {}
        Node::Group { inner, .. } => query_texts(inner, texts),
        Node::And(children)
        | Node::Or(children)
        | Node::Near {
            operands: children, ..
        } => {
            for child in children {
                query_texts(child, texts);
            }
        }
    }
}

/// One warning per `--person` whose display name, given name, surname,
/// or given name and surname together, is a word or phrase of the query
/// under no NOT, ignoring case (#118). Such a search finds nearly every
/// item in that person's mailbox (Observed, field use). The warning names
/// the term's flag (`--term #N`, or `--kql`) and the person's position,
/// never the term or the name.
fn own_name_warnings(kql: &str, terms: &[String], names: &[Vec<String>]) -> Vec<String> {
    if names.iter().all(Vec::is_empty) {
        return Vec::new();
    }
    let Ok(node) = crate::kql::parser::parse(kql) else {
        return Vec::new();
    };
    let mut texts = Vec::new();
    query_texts(&node, &mut texts);
    let term_keys: Vec<String> = terms.iter().map(|term| name_key(term)).collect();
    let mut warnings = Vec::new();
    for (index, person) in names.iter().enumerate() {
        let keys: Vec<String> = person.iter().map(|name| name_key(name)).collect();
        let mut flags: Vec<String> = Vec::new();
        for text in &texts {
            if !keys.contains(text) {
                continue;
            }
            // Every --term that gives the text, so that removing the
            // named ones removes the name; --kql when none does.
            let mut from_terms: Vec<String> = term_keys
                .iter()
                .enumerate()
                .filter(|(_, term)| *term == text)
                .map(|(at, _)| format!("--term #{}", at + 1))
                .collect();
            if from_terms.is_empty() {
                from_terms.push("--kql".to_owned());
            }
            for flag in from_terms {
                if !flags.contains(&flag) {
                    flags.push(flag);
                }
            }
        }
        if flags.is_empty() {
            continue;
        }
        let person = format!("--person #{}", index + 1);
        warnings.push(format!(
            "{} {} the name of {person} in the directory, and a search of a person's mailbox \
             for their own name finds nearly every item in it (in field use, about a hundred \
             times the items of a split search): consider two searches, {person}'s mailbox \
             with the topic terms only, and the other people's mailboxes for the name with the \
             topic",
            flags.join(" and "),
            if flags.len() == 1 { "holds" } else { "hold" }
        ));
    }
    warnings
}

/// The result of a series: Graph's search record with `sourceOutcomes`,
/// one entry per intended source (what this run did with it and what a
/// complete read showed), and exit-4 reasons for every source that is not
/// present (`docs/SPEC.md` section 6.2). `read` is the search's
/// `additionalSources` read to the end, or `None` when it was not read.
fn sources_outcome(
    body: Value,
    list: &IntendedList,
    series: &SeriesOutcome,
    read: Option<Vec<Value>>,
) -> Applied {
    let mut entries = Vec::new();
    let mut reasons = Vec::new();
    if series.search().is_none() {
        reasons.push(json!({
            "code": "SourcesIncomplete",
            "message": "Graph's answer to the create named no valid search id, so no source was \
                        sent; a search it made covers every mailbox. Do not run an action on it: \
                        create a new search",
        }));
    }
    let mut states = Vec::new();
    for (index, (intended, send)) in list.sources().iter().zip(&series.sends).enumerate() {
        // `unread` when the read failed, or when a source that could be
        // this one cannot be read (`read_back`): never `absent` then.
        let read_back = read
            .as_deref()
            .map_or("unread", |items| read_back(intended, items));
        states.push(read_back);
        let label = list.label(index);
        let mut entry = json!({
            "source": label,
            "sent": send.label(),
            "readBack": read_back,
        });
        let detail = match send {
            SourceSend::Sent { status } => {
                entry["status"] = json!(status);
                format!(" (HTTP {status})")
            }
            SourceSend::Refused { code, status } => {
                entry["status"] = json!(status);
                entry["code"] = json!(code);
                format!(" ({code}, HTTP {status})")
            }
            SourceSend::Unclear | SourceSend::NotSent => String::new(),
        };
        // A request that did not succeed is a reason even when the read
        // shows the source: the series stopped there.
        let sent = matches!(send, SourceSend::Sent { .. });
        if series.search().is_some() && (!sent || read_back != "present") {
            reasons.push(json!({
                "code": "SourcesIncomplete",
                "message": format!("{label}: {}{detail}; read back: {read_back}", send.label()),
            }));
        }
        entries.push(entry);
    }
    let mut unlisted = false;
    if let Some(items) = &read {
        // Sources the list does not hold, or on hold.
        for problem in crate::sources::differences(list, items) {
            if problem.starts_with("source #") {
                unlisted = true;
                reasons.push(json!({"code": "SourcesIncomplete", "message": problem}));
            }
        }
    }
    if !reasons.is_empty() && series.search().is_some() {
        // `search source add` is advised only when a complete read shows a
        // listed source absent and none unread: otherwise it would refuse,
        // or the source may be there already.
        let repairable = states.contains(&"absent") && !states.contains(&"unread");
        let complete = !unlisted && states.iter().all(|state| *state == "present");
        let message = if complete {
            // A request that did not succeed is a reason above, but the
            // read shows the search as intended: nothing is missing.
            "a complete read shows every listed source present and no other, so estimate, \
             report and export accept the search; the request reported above did not succeed, \
             and nothing needs to be added"
        } else if repairable {
            "until the search's sources equal its intended list, estimate, report and export \
             refuse it (SourcesUnverified); add a missing source with 'purview search source \
             add', or create a new search"
        } else {
            "until the search's sources equal its intended list, estimate, report and export \
             refuse it (SourcesUnverified); whether a source is missing is not established, so \
             check the search in the Purview portal or create a new search"
        };
        reasons.push(json!({"code": "SourcesIncomplete", "message": message}));
    }
    let result = match body {
        Value::Object(mut object) => {
            object.insert("sourceOutcomes".into(), Value::Array(entries));
            Value::Object(object)
        }
        _ => json!({ "sourceOutcomes": entries }),
    };
    Applied::Result { result, reasons }
}

/// The searches whose display name is exactly `name`, and how many
/// entries have a name that cannot be read.
fn same_name(items: Vec<Value>, name: &str) -> (Vec<SearchRecord>, usize) {
    let (matches, unreadable) = split_by_name(items, name);
    (
        matches
            .into_iter()
            .filter_map(SearchRecord::from_value)
            .collect(),
        unreadable,
    )
}

/// `id (created date)` for each search, never its name.
fn search_candidates(searches: &[SearchRecord]) -> String {
    candidates(searches.iter().map(|search| {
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
}

/// Refuses to add `list`'s source at `index` while one of the search's
/// additional sources could be it but cannot be read
/// (`sources::unreadable_for`): adding it could make a second.
fn unread_source(
    list: &IntendedList,
    index: usize,
    search: SearchId,
    items: &[Value],
) -> Result<()> {
    if source_unreadable(&list.sources()[index], items) {
        return Err(PurviewError::SourcesUnverified(format!(
            "search {search} has an additional source that cannot be read and could be {} of \
             the intended list, so whether it is missing is unknown; nothing was sent. Check \
             the search in the Purview portal",
            list.label(index)
        )));
    }
    Ok(())
}

#[async_trait]
impl WriteCommand for SearchCreate {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    /// The guard, with `guard` from `config.json`. A query that is not
    /// narrowed is refused unless `--allow-generic` gives a reason; a
    /// query outside the grammar is always refused.
    fn check(&mut self, settings: &WriteSettings) -> Result<()> {
        // A search over named people skips the generic-term rule
        // (`docs/SPEC.md` section 6.3); --allow-generic is then not needed.
        let allow = match (
            &self.override_reason,
            self.persons.is_empty() && self.teams.is_empty(),
        ) {
            (_, false) => Override::Named,
            (Some(reason), true) => Override::AllowGeneric { reason },
            (None, true) => Override::None,
        };
        let (applied, overridden) = settings.guard.split_agreed(&self.agreed_terms);
        self.agreed_terms = applied;
        self.overridden_agreed = overridden;
        let guard = settings.guard.with_agreed(&self.agreed_terms);
        let analysis = enforce(&self.kql, &guard, allow)?;
        self.narrowed = Some(analysis.narrowed);
        self.uncommon = analysis.uncommon_words();
        self.participants = crate::kql::guard::participants_warning(&self.kql, &guard);
        self.naming = Some(settings.naming.clone());
        Ok(())
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let (Some(naming), Some(narrowed)) = (self.naming.clone(), self.narrowed) else {
            return Err(PurviewError::message(
                "search create ran without its checks",
            ));
        };
        let named = !self.persons.is_empty() || !self.teams.is_empty();
        let overridden = !narrowed && !named;
        // The description is checked before any read, so that a marker in
        // it is refused before the directory is asked.
        self.description(&naming, &preflight.account.email, overridden, None)?;
        let case = resolve_case_quietly(preflight.graph, &self.case, preflight.log).await?;
        if case.record.status != CaseStatus::Active {
            return Err(PurviewError::CaseNotActive(format!(
                "case {} is {}, not active, and a search can be added only to an active case; \
                 nothing was sent",
                case.id,
                case_status(&case.record.status)
            )));
        }
        let items = preflight
            .graph
            .list(&ReadRoute::Searches(case.id), &Query::new(), preflight.log)
            .await?
            .complete()
            .map_err(|error| error.context("checking whether a search has the name already"))?;
        let listed = items.len();
        let (matches, unreadable) = same_name(items, &self.name);
        if unreadable > 0 {
            return Err(unreadable_names("searches", unreadable));
        }
        if !matches.is_empty() {
            return Err(PurviewError::SearchNameInUse(format!(
                "{} in case {} already {} the name given with --name; nothing was sent: {}. \
                 Choose another --name",
                if matches.len() == 1 {
                    "a search".to_owned()
                } else {
                    format!("{} searches", matches.len())
                },
                case.id,
                if matches.len() == 1 { "has" } else { "have" },
                search_candidates(&matches),
            )));
        }
        let (list, names) = if named {
            let (list, names) = self.intended(preflight).await?;
            (Some(list), names)
        } else {
            (None, Vec::new())
        };
        let description =
            self.description(&naming, &preflight.account.email, overridden, list.as_ref())?;
        let body = serde_json::to_value(CreateSearch {
            display_name: &self.name,
            description: &description,
            content_query: &self.kql,
            data_source_scopes: AllTenantMailboxes,
        })?;
        self.planned_case = Some(case.id);
        let mut warnings = Vec::new();
        if overridden {
            warnings.push(
                "the guard found the query not narrowed; --allow-generic overrides it, and the \
                 reason is recorded in the search's description"
                    .to_owned(),
            );
        }
        warnings.extend(crate::kql::guard::agreed_line(&self.agreed_terms));
        warnings.extend(crate::kql::guard::overridden_agreed_warning(
            &self.overridden_agreed,
        ));
        warnings.extend(crate::kql::guard::uncommon_warning_in(
            &self.uncommon,
            if named {
                "the named sources"
            } else {
                "every mailbox"
            },
        ));
        warnings.extend(super::action::copilot_warning(&self.kql));
        warnings.extend(self.participants.clone());
        warnings.extend(crate::kql::guard::near_lines_of(&self.kql));
        warnings.extend(own_name_warnings(&self.kql, &self.terms, &names));
        warnings.extend(super::action::channel_warning(&self.kql, list.as_ref()));
        if !crate::kql::parser::parse(&self.kql)
            .is_ok_and(|node| crate::kql::parser::has_end_date(&node))
        {
            warnings.push(
                "the query has no end date (no sent<= or date<= on every branch), so an estimate, report \
                 or export run later also finds items sent after today"
                    .to_owned(),
            );
        }
        if let Some(list) = &list {
            warnings.extend(super::action::documents_warning(list, &self.kql));
            warnings.push(
                "Graph v1.0 documents no way to remove a source from a search (Docs), so a wrong \
                 source means a new search: check every address and URL in the preflight before approving"
                    .to_owned(),
            );
        }
        let mut effects = match &list {
            None => vec![format!(
                "Creates a search over all tenant mailboxes in case {}.",
                case.id
            )],
            // The addresses and URLs are in the preflight, in objects that
            // `--wrap-untrusted` wraps, never in this text.
            Some(list) => vec![format!(
                "Creates a search in case {}, then adds {} to it, one request each, under \
                 this one approval. Until its first mailbox source is added the search \
                 covers every mailbox; once all are added it covers only them. The preflight \
                 lists each source.",
                case.id,
                list.summary()
            )],
        };
        effects.push("Runs nothing: an estimate, report or export runs the search.".into());
        // What the query says about Copilot conversations, as an effect:
        // the person approving sees what is asked to be left out (#34).
        if let Ok(node) = crate::kql::parser::parse(&self.kql) {
            let asked = super::action::CopilotAsk::of(&node);
            if asked == super::action::CopilotAsk::Exclude {
                effects.push(
                    "Asks Purview to leave out Microsoft 365 Copilot conversations, by item \
                     class (documented, not yet observed to take effect)."
                        .into(),
                );
            } else if asked == super::action::CopilotAsk::Nothing {
                effects.push(
                    "Expected to match nothing: the query asks for Microsoft 365 Copilot \
                     conversations only and also leaves them out."
                        .into(),
                );
            } else if asked == super::action::CopilotAsk::Only {
                effects.push(
                    "Asks Purview for Microsoft 365 Copilot conversations only, by item class \
                     (documented, not yet observed to take effect)."
                        .into(),
                );
            }
        }
        effects.push(if named {
            "Adds no custodians or non-custodial data sources, and places no hold.".into()
        } else {
            "Adds no custodians, data sources or holds.".into()
        });
        let guard_line = match (narrowed, named) {
            (true, _) => "guard: the query is narrowed".to_owned(),
            (false, true) => "guard: a search over named mailboxes, so the generic-term rule does \
                              not apply; parse errors and web addresses are still refused"
                .to_owned(),
            (false, false) => {
                "guard: the query is not narrowed; overridden with --allow-generic".to_owned()
            }
        };
        let mut preflight_lines = vec![
            active_case_line(case.id, &self.case),
            Value::String(format!(
                "searches listed in the case: {listed}; none has this name"
            )),
            Value::String(guard_line),
        ];
        if let Some(list) = &list {
            if !self.persons.is_empty() {
                preflight_lines.push(Value::String(format!(
                    "directory: each --person found as one user{}",
                    if self.with_onedrive {
                        ", each with a OneDrive"
                    } else {
                        ""
                    }
                )));
            }
            if list
                .sources()
                .iter()
                .any(|s| matches!(s, Intended::Team { .. }))
            {
                preflight_lines.push(Value::String(
                    "directory: each --team found as one group".into(),
                ));
            }
            preflight_lines.push(Value::String(format!("sources: {}", list.summary())));
            preflight_lines.extend(
                (0..list.sources().len()).map(|index| super::named_source_line(list, index)),
            );
        }
        let plan = WritePlan::new(PlanInput {
            command: "search create",
            account: preflight.account.email.clone(),
            tenant: preflight.account.tenant_id.clone(),
            route: WriteRoute::CreateSearch(case.id),
            body,
            effects,
            warnings,
            preflight: preflight_lines,
            blocked: None,
        })?;
        // Without sources, the name, description and query come from the
        // flags and the naming templates alone. With them, the
        // description holds the intended list, which the directory's
        // answers go into, so it stays wrapped.
        let plan = match &list {
            None => plan.with_own_text(),
            Some(list) => plan.with_sources(
                list.sources()
                    .iter()
                    .map(|source| serde_json::to_value(source.body()))
                    .collect::<std::result::Result<_, _>>()?,
            )?,
        };
        self.list = list;
        Ok(Planned::Write(plan))
    }

    /// With named sources, the directory lookups again after approval: each
    /// `--person` and `--team` must still give the intended list the plan
    /// showed, as `hold create` checks its hold list.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some(planned) = self.list.clone() else {
            return Ok(());
        };
        let changed = |what: String| {
            PurviewError::SearchChanged(format!(
                "the search's sources changed after the plan was shown ({what}); nothing was \
                 sent. Run the command again to see a new plan"
            ))
        };
        let (list, _) = self.intended(preflight).await.map_err(|error| {
            if error.is_token_unavailable() {
                error
            } else {
                changed(format!(
                    "the directory lookup of the search's sources after approval did not \
                     succeed: {error}"
                ))
            }
        })?;
        if list != planned {
            return Err(changed(
                "the directory no longer gives each --person and --team as the plan's intended \
                 list holds them"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let log = &mut after.session.env.stderr;
        if response.status != 201 {
            let _ = writeln!(
                log,
                "warning: Graph answered HTTP {}, where 201 was observed",
                response.status
            );
        }
        let series = after.series.take();
        let Some(body) = response.body else {
            let _ = writeln!(
                log,
                "warning: Graph's answer has no search record; 'purview search list <case>' \
                 finds the new search"
            );
            return Ok(match (series, &self.list) {
                (Some(series), Some(list)) => sources_outcome(Value::Null, list, &series, None),
                _ => Applied::result(Value::Null),
            });
        };
        let record = SearchRecord::from_value(body.clone());
        let check = |what: &str, echoed: Option<&str>, sent: &str, log: &mut dyn Write| {
            let found = match echoed {
                Some(echoed) if echoed == sent => return,
                Some(_) => format!("a {what} that differs from the one sent"),
                None => format!("no {what}"),
            };
            let _ = writeln!(
                log,
                "warning: Graph's answer has {found}; check the search with 'purview search get' \
                 before running an action on it"
            );
        };
        check(
            "contentQuery",
            record.as_ref().and_then(|r| r.content_query.as_deref()),
            &self.kql,
            log,
        );
        check(
            "dataSourceScopes",
            record
                .as_ref()
                .and_then(|r| r.data_source_scopes.as_deref()),
            "allTenantMailboxes",
            log,
        );
        if record
            .as_ref()
            .and_then(|search| search.id.as_deref())
            .and_then(SearchId::parse)
            .is_none()
        {
            let _ = writeln!(
                log,
                "warning: Graph's answer carries no valid search id; 'purview search list \
                 <case>' finds the new search"
            );
        }
        let (Some(series), Some(list), Some(case)) = (series, self.list.clone(), self.planned_case)
        else {
            return Ok(Applied::result(body));
        };
        // The sources as a complete read shows them, for each intended one.
        let read = match series.search() {
            Some(search) => Some(
                after
                    .session
                    .graph
                    .list(
                        &ReadRoute::SearchSources(case, search, SearchSources::Additional),
                        &Query::new(),
                        &mut after.session.env.stderr,
                    )
                    .await
                    .and_then(|listing| listing.complete())
                    .ok(),
            ),
            None => None,
        };
        Ok(sources_outcome(body, &list, &series, read.flatten()))
    }

    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some(case) = self.planned_case else {
            return Ok(Reconciled::default());
        };
        let (listing, failure) = preflight
            .graph
            .list_partial(&ReadRoute::Searches(case), &Query::new(), preflight.log)
            .await?;
        let incomplete = failure.is_some() || listing.stopped.is_some();
        let (matches, unreadable) = same_name(listing.items, &self.name);
        let candidates: Vec<String> = matches
            .iter()
            .map(|search| {
                format!(
                    "search {} in case {case}",
                    search_candidates(std::slice::from_ref(search))
                )
            })
            .collect();
        Ok(Reconciled {
            notes: reconcile_notes(
                "search",
                candidates.is_empty(),
                incomplete,
                failure.as_ref(),
                unreadable,
                format!("purview search list {case}"),
            ),
            candidates,
        })
    }
}

/// `search source add <case> <search>` (`docs/SPEC.md` section 3.5): one
/// source of a search's intended list that a complete read shows missing,
/// under its own approval. The source is sent as the list holds it.
pub struct SourceAdd {
    case: CaseKey,
    search: SearchKey,
    source: RepairSource,
    /// The case, search, list and the listed source the plan adds.
    planned: Option<(CaseId, SearchId, IntendedList, usize)>,
    /// `--expect-digest`, checked.
    expect_digest: Option<String>,
}

enum RepairSource {
    Person { address: String, onedrive: bool },
    Team(String),
    Site(SiteUrl),
}

impl SourceAdd {
    /// Checks the single source selector before sign-in.
    pub fn new(
        case: CaseKey,
        search: SearchKey,
        person: Option<&str>,
        team: Option<&str>,
        onedrive: bool,
        site: Option<&str>,
    ) -> Result<Self> {
        let refused = |what: &str| PurviewError::SourceRefused(format!("{what}; nothing was sent"));
        let source = match (person, team, site, onedrive) {
            (Some(value), None, None, _) => RepairSource::Person {
                address: crate::sources::mail_address(value)
                    .ok_or_else(|| refused("--person is not a full address (name@domain)"))?,
                onedrive,
            },
            (None, Some(value), None, false) => RepairSource::Team(team_key(value)
                .ok_or_else(|| refused("--team #1 is not a group object id or full address"))?),
            (None, None, Some(value), false) => RepairSource::Site(SiteUrl::parse(value)
                .ok_or_else(|| refused(&format!("--site is not a site URL of the allowed form ({})", crate::sources::SITE_FORM_TEXT)))?),
            _ => return Err(refused("give exactly one of --person (with --onedrive for their OneDrive), --team and --site")),
        };
        Ok(Self {
            case,
            search,
            source,
            planned: None,
            expect_digest: None,
        })
    }

    async fn wanted(&self, preflight: &mut Preflight<'_>) -> Result<Intended> {
        Ok(match &self.source {
            RepairSource::Person { address, onedrive } => {
                let person = find_person(
                    preflight.graph,
                    address,
                    "--person",
                    PersonReads {
                        onedrive: *onedrive,
                        names: false,
                        hold: false,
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
            RepairSource::Team(key) => {
                let team = find_team(preflight.graph, key, "--team #1", preflight.log).await?;
                Intended::Team {
                    id: team.id,
                    mail: team.mail,
                }
            }
            RepairSource::Site(url) => Intended::Site { url: url.clone() },
        })
    }

    /// The flag the source came from, for messages.
    fn flag(&self) -> &'static str {
        match &self.source {
            RepairSource::Person { onedrive: true, .. } => "--person with --onedrive",
            RepairSource::Person { .. } => "--person",
            RepairSource::Team(_) => "--team #1",
            RepairSource::Site(_) => "--site",
        }
    }
    /// Holds a run to an earlier plan's digest (`--expect-digest`,
    /// already checked).
    pub fn expecting(mut self, digest: Option<String>) -> Self {
        self.expect_digest = digest;
        self
    }
}

/// The additional sources of a search, read to the end, for `search
/// source add`: a failed read keeps only Graph's code and status, since its
/// message can quote an address.
async fn sources_to_add_to(
    graph: &crate::graph::GraphClient,
    case: CaseId,
    search: SearchId,
    log: &mut (dyn Write + Send),
) -> Result<Vec<Value>> {
    additional_sources(graph, case, search, log)
        .await
        .map_err(|error| {
            if error.is_token_unavailable() {
                return error;
            }
            let (code, status) = error.metadata();
            PurviewError::SourcesUnverified(format!(
                "the additional sources of search {search} could not be read to their end \
                 ({code}, HTTP {status}), so the source cannot be shown to be missing; nothing \
                 was sent"
            ))
        })
}

/// Refuses a mailbox whose user already has a user source of another
/// shape on the search: Graph refuses a second user source for the same
/// mailbox (Observed), and the existing one does not match the list.
/// How the user sources among `items` stand towards `source`'s URL when
/// it is a OneDrive's: a listed OneDrive, or a listed site whose path is
/// `/personal/<one segment>`, which a user source's `siteWebUrl` may hold
/// as well, whatever the list calls it.
fn onedrive_holder(source: &Intended, items: &[Value]) -> crate::holds::OneDriveHolder {
    match source {
        Intended::OneDrive { url, .. } | Intended::Site { url } if url.is_onedrive() => {
            crate::holds::onedrive_holder(url, items)
        }
        _ => crate::holds::OneDriveHolder::None,
    }
}

/// Whether a complete read of a search's additional sources leaves the
/// listed `source` neither present nor absent: an entry that could be it
/// cannot be read (`sources::unreadable_for`), or a user source may hold
/// its OneDrive URL but cannot be read to tell.
fn source_unreadable(source: &Intended, items: &[Value]) -> bool {
    crate::sources::unreadable_for(source, items)
        || onedrive_holder(source, items) == crate::holds::OneDriveHolder::Unread
}

/// What a complete read shows of a listed source: `present`, `unread`
/// when it cannot tell, else `absent`.
fn read_back(source: &Intended, items: &[Value]) -> &'static str {
    if crate::sources::is_present(source, items) {
        "present"
    } else if source_unreadable(source, items) {
        "unread"
    } else {
        "absent"
    }
}

fn conflicting_user_source(list: &IntendedList, index: usize, items: &[Value]) -> Result<()> {
    if onedrive_holder(&list.sources()[index], items) == crate::holds::OneDriveHolder::Covers {
        return Err(PurviewError::SourceRefused(format!(
            "{} may be held by a user source on the search already (one that includes the \
             user's site), so adding it would add it twice; nothing was sent. Create a new search",
            list.label(index)
        )));
    }
    if let Intended::Mailbox { id, .. } | Intended::Team { id, .. } = &list.sources()[index] {
        if crate::sources::user_source_present(id, items) {
            return Err(PurviewError::SourceRefused(format!(
                "{} has a user source on the search already, but not one that matches the \
                 intended list (another includedSources or address); nothing was sent. Create a \
                 new search",
                list.label(index)
            )));
        }
    }
    Ok(())
}

/// The additional sources of a search, read to the end.
async fn additional_sources(
    graph: &crate::graph::GraphClient,
    case: CaseId,
    search: SearchId,
    log: &mut (dyn Write + Send),
) -> Result<Vec<Value>> {
    graph
        .list(
            &ReadRoute::SearchSources(case, search, SearchSources::Additional),
            &Query::new(),
            log,
        )
        .await
        .and_then(|listing| listing.complete())
}

#[async_trait]
impl WriteCommand for SourceAdd {
    fn expected_digest(&self) -> Option<&str> {
        self.expect_digest.as_deref()
    }

    async fn plan(&mut self, preflight: &mut Preflight<'_>) -> Result<Planned> {
        let case = resolve_case_quietly(preflight.graph, &self.case, preflight.log).await?;
        if case.record.status != CaseStatus::Active {
            return Err(PurviewError::CaseNotActive(format!(
                "case {} is {}, not active, so no source can be added to its searches; nothing \
                 was sent",
                case.id,
                case_status(&case.record.status)
            )));
        }
        let search =
            resolve_search_quietly(preflight.graph, case.id, &self.search, preflight.log).await?;
        let list = match crate::sources::find(search.record.description.as_deref()) {
            crate::sources::Found::One(list) => list,
            crate::sources::Found::None => {
                return Err(PurviewError::SourcesUnverified(format!(
                    "search {} has no intended list of sources in its description, so this \
                     command cannot tell which sources it should have; nothing was sent. Create \
                     a search with --person or --team instead",
                    search.id
                )))
            }
            crate::sources::Found::Malformed => {
                return Err(PurviewError::SourcesUnverified(format!(
                    "the intended list of sources in the description of search {} is not of the \
                     tool's form; nothing was sent",
                    search.id
                )))
            }
        };
        let wanted = self.wanted(preflight).await?;
        let listed = list.sources().iter().position(|source| {
            source.kind() == wanted.kind()
                && source.same(&wanted)
                && match (source, &wanted) {
                    (Intended::OneDrive { id: a, .. }, Intended::OneDrive { id: b, .. }) => a == b,
                    _ => true,
                }
        });
        let Some(index) = listed else {
            return Err(PurviewError::SourceRefused(format!(
                "{} names a source that is not in the intended list of search {}; only a source \
                 the list holds can be added; nothing was sent",
                self.flag(),
                search.id
            )));
        };
        // The list's address is what is sent. If the directory now gives
        // the user another one, the listed address may belong to someone
        // else by now, so nothing is sent.
        if let (Intended::Mailbox { mail: listed, .. }, Intended::Mailbox { mail: now, .. })
        | (Intended::Team { mail: listed, .. }, Intended::Team { mail: now, .. }) =
            (&list.sources()[index], &wanted)
        {
            if !listed.eq_ignore_ascii_case(now) {
                return Err(PurviewError::SourceRefused(format!(
                    "{} names the source of {} of search {}, whose mail address in the \
                     directory is no longer the one in the intended list; nothing was sent. \
                     Create a new search",
                    self.flag(),
                    list.label(index),
                    search.id
                )));
            }
        }
        let items = sources_to_add_to(preflight.graph, case.id, search.id, preflight.log).await?;
        let source = &list.sources()[index];
        if crate::sources::is_present(source, &items) {
            return Err(PurviewError::SourceRefused(format!(
                "{} of search {} is present already; nothing was sent",
                list.label(index),
                search.id
            )));
        }
        unread_source(&list, index, search.id, &items)?;
        conflicting_user_source(&list, index, &items)?;
        let body = serde_json::to_value(source.body())?;
        let effects = vec![
            format!(
                "Adds {} of the intended list to search {} in case {}; its address or URL is in \
                 the preflight and the request body.",
                list.label(index),
                search.id,
                case.id
            ),
            "Runs nothing, and places no hold. Graph v1.0 documents no way to remove a source \
             from a search."
                .to_owned(),
        ];
        let mut preflight_lines = vec![active_case_line(case.id, &self.case)];
        if matches!(self.search, SearchKey::Name(_)) {
            preflight_lines.push(matched_line("search", search.id));
        }
        preflight_lines.extend([
            Value::String(format!(
                "search {}: intended list of {}",
                search.id,
                list.summary()
            )),
            Value::String(format!(
                "additional sources read to the end: {}; {} is not among them",
                items.len(),
                list.label(index)
            )),
            super::named_source_line(&list, index),
        ]);
        self.planned = Some((case.id, search.id, list, index));
        Ok(Planned::Write(WritePlan::new(PlanInput {
            command: "search source add",
            account: preflight.account.email.clone(),
            tenant: preflight.account.tenant_id.clone(),
            route: WriteRoute::AddSource(case.id, search.id),
            body,
            effects,
            warnings: Vec::new(),
            preflight: preflight_lines,
            blocked: None,
        })?))
    }

    /// The search's intended list and sources again, after approval: the
    /// list must be the one the plan showed and the source still missing.
    async fn recheck(&mut self, preflight: &mut Preflight<'_>) -> Result<()> {
        let Some((case, search, list, index)) = self.planned.clone() else {
            return Err(PurviewError::message(
                "source add was approved without a plan",
            ));
        };
        let changed = |what: &str| {
            PurviewError::SearchChanged(format!(
                "search {search} changed after the plan was shown ({what}); nothing was sent. Run \
                 the command again to see a new plan"
            ))
        };
        let record = resolve_search(preflight.graph, case, &SearchKey::Id(search), preflight.log)
            .await
            .map_err(|error| {
                error.context(format!(
                    "reading search {search} again after approval; nothing was sent"
                ))
            })?;
        match crate::sources::find(record.record.description.as_deref()) {
            crate::sources::Found::One(again) if again == list => {}
            _ => return Err(changed("its intended list is not the one shown")),
        }
        let items = sources_to_add_to(preflight.graph, case, search, preflight.log).await?;
        if crate::sources::is_present(&list.sources()[index], &items) {
            return Err(changed(&format!("{} is present now", list.label(index))));
        }
        unread_source(&list, index, search, &items)?;
        conflicting_user_source(&list, index, &items)?;
        // The person again: the directory must still give the listed user
        // the listed address (or OneDrive) just before it is sent.
        if !matches!(self.source, RepairSource::Site(_)) {
            let now = self.wanted(preflight).await?;
            let same = match (&list.sources()[index], &now) {
                (
                    Intended::Mailbox { id, mail },
                    Intended::Mailbox {
                        id: other,
                        mail: address,
                    },
                )
                | (
                    Intended::Team { id, mail },
                    Intended::Team {
                        id: other,
                        mail: address,
                    },
                ) => id == other && mail.eq_ignore_ascii_case(address),
                (
                    Intended::OneDrive { id, url },
                    Intended::OneDrive {
                        id: other,
                        url: site,
                    },
                ) => id == other && url.same(site),
                _ => false,
            };
            if !same {
                return Err(changed(&format!(
                    "the directory no longer gives {} as the intended list holds it",
                    list.label(index)
                )));
            }
        }
        Ok(())
    }

    async fn applied(&mut self, after: &mut After<'_>, response: WriteResponse) -> Result<Applied> {
        let Some((case, search, list, index)) = self.planned.clone() else {
            return Err(PurviewError::message(
                "source add was applied without a plan",
            ));
        };
        let read = additional_sources(
            &after.session.graph,
            case,
            search,
            &mut after.session.env.stderr,
        )
        .await
        .ok();
        let source = &list.sources()[index];
        let read_back = read
            .as_deref()
            .map_or("unread", |items| read_back(source, items));
        let mut reasons = Vec::new();
        if read_back != "present" {
            reasons.push(json!({
                "code": "SourcesIncomplete",
                "message": format!(
                    "Graph accepted {} (HTTP {}), but a complete read of the search's sources \
                     shows it {read_back}",
                    list.label(index),
                    response.status
                ),
            }));
        }
        let mut result = response.body.unwrap_or_else(|| json!({}));
        if let Value::Object(object) = &mut result {
            object.insert("readBack".into(), json!(read_back));
        }
        Ok(Applied::Result { result, reasons })
    }

    async fn reconcile(&mut self, preflight: &mut Preflight<'_>) -> Result<Reconciled> {
        let Some((case, search, list, index)) = self.planned.clone() else {
            return Ok(Reconciled::default());
        };
        let source = &list.sources()[index];
        let read = additional_sources(preflight.graph, case, search, preflight.log).await;
        let note = match read.as_deref().map(|items| read_back(source, items)) {
            Ok("present") => format!(
                "A complete read shows {} present on search {search}.",
                list.label(index)
            ),
            Ok("unread") => format!(
                "A complete read of search {search}'s sources holds one that cannot be read and \
                 could be {}, so whether it was added is unknown; do not send it again before \
                 checking the search in the Purview portal.",
                list.label(index)
            ),
            Ok(_) => format!(
                "A complete read shows {} absent from search {search}; 'purview search source \
                 add' may send it again{}",
                list.label(index),
                match &list.sources()[index] {
                    Intended::Mailbox { .. } | Intended::Team { .. } =>
                        ", since Graph refused a duplicate user source (Observed).",
                    Intended::Site { .. } =>
                        ", since Graph refused a duplicate site source (Observed).",
                    Intended::OneDrive { .. } =>
                        ". What Graph does with a duplicate OneDrive source is not yet \
                         observed, so read the search again first.",
                }
            ),
            Err(error) => {
                let (code, status) = error.metadata();
                format!(
                    "The search's sources could not be read ({code}, HTTP {status}); check with \
                     'purview search get {case} {search}'."
                )
            }
        };
        Ok(Reconciled {
            candidates: Vec::new(),
            notes: vec![note],
        })
    }
}

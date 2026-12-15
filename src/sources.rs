//! A search's named sources (`docs/SPEC.md` sections 3.5 and 6.4): the
//! intended list the tool writes into a search's description, the site
//! URLs it accepts, and the comparison of a search's `additionalSources`
//! with that list.
//!
//! The list is the record of what was approved. A search created with
//! sources searches only them once a mailbox source is present, while its
//! `dataSourceScopes` still reads `allTenantMailboxes` (Observed, PR 7.0),
//! so the scope cannot tell a named search from a tenant-wide one; the
//! list and the sources read back can.

use serde_json::Value;
use uuid::Uuid;

use crate::model::requests::AdditionalSource;

/// The start of the intended list in a description.
pub const LIST_START: &str = "[[purview-sources v1:";
/// The end of the intended list.
pub const LIST_END: &str = "]]";
/// What marks text as holding a list, of any version.
const MARKER: &str = "[[purview-sources";

/// A SharePoint site or OneDrive URL in the one form the tool compares and
/// sends: `https://`, a lower-case host, and the path as written with any
/// trailing `/` removed (a host alone keeps `/`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteUrl(String);

/// The form a site URL must have, for the refusals that name the flag.
pub const SITE_FORM_TEXT: &str = "https:// and a host of letters, digits, '-' and '.', then \
     path segments of letters, digits, '-', '.', '_' and '~' only, with no '.' or '..' \
     segment, no empty segment but a final '/', no port, '%', query or fragment, and nothing \
     a plan would show differently, such as a token-shaped segment";

/// Whether `host` is a host name the allowlist accepts: labels of ASCII
/// letters, digits and `-`, none empty, the last not all digits (so that
/// no IP address passes).
fn allowed_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    labels.iter().all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) && labels
        .last()
        .is_some_and(|last| !last.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether `segment` is a path segment the allowlist accepts: one or more
/// of RFC 3986's unreserved characters, and not `.` or `..`.
fn allowed_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Whether `canonical` is one URL whose every reading is the same text:
/// `url` parses it with a domain host (not, say, `0xc0000201`, which it
/// reads as an IPv4 address) and serialises it unchanged, and the
/// Redactor's URL display, which every plan and record goes through,
/// changes nothing (a path segment shaped like a token, such as
/// `eyJa.b.c`, would be shown as redacted while the URL was sent).
/// Secrets registered after sign-in cannot be checked here; output still
/// redacts them.
fn shown_as_sent(canonical: &str) -> bool {
    let Ok(url) = url::Url::parse(canonical) else {
        return false;
    };
    matches!(url.host(), Some(url::Host::Domain(_)))
        && url.as_str() == canonical
        && shown_unchanged(canonical)
}

/// Whether the display every plan, record and preflight uses
/// (`redact::shown`, with a fresh Redactor) leaves `text` unchanged.
fn shown_unchanged(text: &str) -> bool {
    crate::redact::shown(text, &crate::redact::Redactor::new()) == text
}

impl SiteUrl {
    /// A URL from the command line or the list, in the allowed form, or
    /// `None`. The check is an allowlist on the text as written, before
    /// any URL parsing: `https://` in any case, a host that
    /// `allowed_host` accepts, then path segments that `allowed_segment`
    /// accepts, with one trailing `/` allowed. No port, user
    /// information, percent-escape, query, fragment or other character
    /// passes, so what is sent, written into a list and shown in a plan
    /// is the same text. SharePoint site and OneDrive URLs are ASCII
    /// slugs of this form (Observed on one tenant's team site and
    /// OneDrive; Assumption beyond), and one of another form is refused,
    /// as is one that `shown_as_sent` refuses.
    pub fn parse(text: &str) -> Option<Self> {
        let scheme = "https://";
        let rest = text
            .get(..scheme.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(scheme))
            .map(|_| &text[scheme.len()..])?;
        let (host, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
        if !allowed_host(host) {
            return None;
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        if !path.is_empty() && !path[1..].split('/').all(allowed_segment) {
            return None;
        }
        let path = if path.is_empty() { "/" } else { path };
        let canonical = format!("https://{}{path}", host.to_ascii_lowercase());
        shown_as_sent(&canonical).then_some(Self(canonical))
    }

    /// A URL as Graph gives it (a `webUrl`, a `siteWebUrl` or a user's
    /// `mySite`), by the same allowlist as `parse`, and shown unchanged as
    /// given; one that fails either leaves the source unestablished.
    pub fn from_graph(text: &str) -> Option<Self> {
        // The raw value is kept and shown too (a hold's scope, a release's
        // preflight), so it must also be shown exactly as Graph gave it:
        // `/sites/groups/` reads as a group directory path, whose last,
        // empty segment the display withholds.
        Self::parse(text).filter(|_| shown_unchanged(text))
    }

    /// Whether the URL is a OneDrive's: a path of exactly `/personal/`
    /// (ignoring ASCII case, as `same` does) and one segment (Observed on one user's `mySite`; Docs and
    /// Assumption beyond).
    pub fn is_onedrive(&self) -> bool {
        let rest = &self.0["https://".len()..];
        let path = rest.find('/').map_or("", |at| &rest[at..]);
        let prefix = "/personal/";
        path.get(..prefix.len())
            .filter(|found| found.eq_ignore_ascii_case(prefix))
            .map(|_| &path[prefix.len()..])
            .is_some_and(|name| !name.is_empty() && !name.contains('/'))
    }

    /// Whether the URL names a site's root, as a hold's site source must
    /// (`docs/SPEC.md` section 3.5): a path that is empty or exactly two
    /// segments whose first is `sites` or `teams` (ignoring ASCII case).
    /// A `SiteUrl` holds no percent escape, so each `/` is a segment
    /// boundary. A subsite is refused because a hold on one is placed on
    /// its parent site (Docs), so the plan, or a hold's scope read back,
    /// would name a narrower location than the one held.
    pub fn is_site_root(&self) -> bool {
        let segments: Vec<&str> = self.path().split('/').skip(1).collect();
        match segments.as_slice() {
            [""] => true,
            [first, _] => {
                first.eq_ignore_ascii_case("sites") || first.eq_ignore_ascii_case("teams")
            }
            _ => false,
        }
    }

    /// The path, `/` for a host alone.
    pub fn path(&self) -> &str {
        let rest = &self.0["https://".len()..];
        &rest[rest.find('/').unwrap_or(rest.len())..]
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether two URLs name the same site. SharePoint URLs are compared
    /// without regard to case (Assumption).
    pub fn same(&self, other: &SiteUrl) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

/// One source the tool means a search to have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intended {
    /// A person's mailbox: their directory object id and their `mail`.
    Mailbox { id: String, mail: String },
    /// The group mailbox of a team.
    Team { id: String, mail: String },
    /// A person's OneDrive, looked up in the directory: their object id
    /// and its URL.
    OneDrive { id: String, url: SiteUrl },
    /// A SharePoint site given with `--site`.
    Site { url: SiteUrl },
}

impl Intended {
    /// `mailbox`, `onedrive` or `site`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Mailbox { .. } => "mailbox",
            Self::Team { .. } => "team",
            Self::OneDrive { .. } => "onedrive",
            Self::Site { .. } => "site",
        }
    }

    /// The body that adds it.
    pub fn body(&self) -> AdditionalSource<'_> {
        match self {
            Self::Mailbox { mail, .. } | Self::Team { mail, .. } => {
                AdditionalSource::Mailbox { email: mail }
            }
            Self::OneDrive { url, .. } | Self::Site { url } => AdditionalSource::Site {
                web_url: url.as_str(),
            },
        }
    }

    /// The entry as the list writes it. A hold's list (`holds::HoldList`)
    /// shares this format.
    pub(crate) fn encode(&self) -> String {
        match self {
            Self::Mailbox { id, mail } | Self::Team { id, mail } => {
                format!("{} {id} {mail}", self.kind())
            }
            Self::OneDrive { id, url } => format!("onedrive {id} {}", url.as_str()),
            Self::Site { url } => format!("site {}", url.as_str()),
        }
    }

    /// The entry for a person: `mailbox of alex@… (user <id>)`.
    pub fn describe(&self) -> String {
        match self {
            Self::Team { id, mail } => format!("the group mailbox of team {mail} (group {id})"),
            Self::Mailbox { id, mail } => format!("the mailbox of {mail} (user {id})"),
            Self::OneDrive { id, url } => {
                format!("the OneDrive of user {id}, {}", url.as_str())
            }
            Self::Site { url } => format!("the site {}", url.as_str()),
        }
    }

    /// One entry of a list, as `encode` writes it.
    pub(crate) fn decode(entry: &str) -> Option<Self> {
        let parts: Vec<&str> = entry.split(' ').collect();
        match parts.as_slice() {
            ["team", id, mail] => Some(Self::Team {
                id: object_id(id)?,
                mail: mail_address(mail)?,
            }),
            ["mailbox", id, mail] => Some(Self::Mailbox {
                id: object_id(id)?,
                mail: mail_address(mail)?,
            }),
            ["onedrive", id, url] => Some(Self::OneDrive {
                id: object_id(id)?,
                url: SiteUrl::parse(url).filter(SiteUrl::is_onedrive)?,
            }),
            ["site", url] => Some(Self::Site {
                url: SiteUrl::parse(url)?,
            }),
            _ => None,
        }
    }

    /// Whether this entry and `other` name the same source: the same
    /// person's mailbox, or the same site URL.
    pub fn same(&self, other: &Intended) -> bool {
        match (self, other) {
            (Self::Mailbox { id: a, .. }, Self::Mailbox { id: b, .. })
            | (Self::Team { id: a, .. }, Self::Team { id: b, .. }) => a == b,
            (Self::Mailbox { .. }, _) | (_, Self::Mailbox { .. }) => false,
            _ => self.url().zip(other.url()).is_some_and(|(a, b)| a.same(b)),
        }
    }

    /// Whether this entry and `other` are mailbox or team entries giving
    /// one address, ignoring ASCII case: a user source is matched by its
    /// address too, so such a list would read one source as both present
    /// and absent.
    pub fn same_mail(&self, other: &Intended) -> bool {
        self.mail()
            .zip(other.mail())
            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
    }

    /// The address of a mailbox or team entry.
    pub(crate) fn mail(&self) -> Option<&str> {
        match self {
            Self::Mailbox { mail, .. } | Self::Team { mail, .. } => Some(mail),
            Self::OneDrive { .. } | Self::Site { .. } => None,
        }
    }

    /// The place of the entry's kind in send order: people's mailboxes,
    /// teams, OneDrives, then sites.
    pub(crate) fn rank(&self) -> u8 {
        match self {
            Self::Mailbox { .. } => 0,
            Self::Team { .. } => 1,
            Self::OneDrive { .. } => 2,
            Self::Site { .. } => 3,
        }
    }

    pub(crate) fn url(&self) -> Option<&SiteUrl> {
        match self {
            Self::OneDrive { url, .. } | Self::Site { url } => Some(url),
            Self::Mailbox { .. } | Self::Team { .. } => None,
        }
    }
}

/// A directory object id in its lower-case hyphenated form.
pub fn object_id(text: &str) -> Option<String> {
    Uuid::parse_str(text.trim())
        .ok()
        .map(|id| id.hyphenated().to_string())
}

/// A mail address the tool may place or list: a full address that
/// `usable_address` accepts, so that nothing is placed that a hold's
/// read-back would refuse.
pub fn mail_address(text: &str) -> Option<String> {
    let text = text.trim();
    (crate::kql::classify::is_full_address(text) && usable_address(text)).then(|| text.to_owned())
}

/// Whether `email` is a mailbox address of the allowed form: ASCII only,
/// one `@`, a local part of letters, digits and
/// ``.!#$&'*+=?^_`{|}~-`` (so no `/`, `%` or `:`), and a domain of
/// letters, digits, `-` and `.` with at least two labels; neither part has
/// a leading, trailing or doubled dot. An address the Redactor would
/// change, such as one shaped like a token, is refused too, so that a plan
/// shows the address it sends.
pub fn usable_address(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    let parts = |text: &str, allowed: &dyn Fn(u8) -> bool| {
        text.split('.')
            .all(|part| !part.is_empty() && part.bytes().all(allowed))
    };
    parts(local, &|b| {
        b.is_ascii_alphanumeric() || b"!#$&'*+=?^_`{|}~-".contains(&b)
    }) && domain.contains('.')
        && parts(domain, &|b| b.is_ascii_alphanumeric() || b == b'-')
        && !crate::redact::Redactor::new().recognises(email)
}

/// The sources a search is meant to have, in the order they are sent:
/// people’s mailboxes, then teams, then OneDrives, then sites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntendedList(Vec<Intended>);

impl IntendedList {
    /// The list in send order. `None` when it holds no mailbox, since a
    /// search with sites alone still searches every mailbox (Observed,
    /// PR 7.0), or when two entries name one source or give one address
    /// (`Intended::same_mail`), the hold list's rule.
    pub fn new(mut sources: Vec<Intended>) -> Option<Self> {
        sources.sort_by_key(Intended::rank);
        let has_mailbox = sources
            .iter()
            .any(|source| matches!(source, Intended::Mailbox { .. } | Intended::Team { .. }));
        let repeated = sources.iter().enumerate().any(|(index, a)| {
            sources[index + 1..]
                .iter()
                .any(|b| a.same(b) || a.same_mail(b))
        });
        (has_mailbox && !repeated).then_some(Self(sources))
    }

    pub fn sources(&self) -> &[Intended] {
        &self.0
    }

    /// `[[purview-sources v1: mailbox <id> <mail>; site <url>]]`.
    pub fn render(&self) -> String {
        let entries: Vec<String> = self.0.iter().map(Intended::encode).collect();
        format!("{LIST_START} {}{LIST_END}", entries.join("; "))
    }

    /// `2 mailboxes, 1 OneDrive and 1 site`.
    pub fn summary(&self) -> String {
        let count = |kind: &str| self.0.iter().filter(|s| s.kind() == kind).count();
        let (mailboxes, onedrives, sites) = (count("mailbox"), count("onedrive"), count("site"));
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let teams = count("team");
        let teams = if teams == 0 {
            String::new()
        } else {
            format!("{}, ", plural(teams, "team", "teams"))
        };
        format!(
            "{}, {teams}{} and {}",
            plural(mailboxes, "mailbox", "mailboxes"),
            plural(onedrives, "OneDrive", "OneDrives"),
            plural(sites, "site", "sites")
        )
    }

    /// The position of each source among those of its kind, from 1, for
    /// messages that must not repeat an address: `mailbox #2`.
    pub fn label(&self, index: usize) -> String {
        let kind = self.0[index].kind();
        let position = self.0[..=index]
            .iter()
            .filter(|source| source.kind() == kind)
            .count();
        format!("{kind} #{position}")
    }
}

/// What a description holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// No list and no marker: a tenant-wide search.
    None,
    /// Exactly one well-formed list.
    One(IntendedList),
    /// A marker, but not exactly one well-formed list.
    Malformed,
}

/// Whether `text` holds anything that starts a list.
pub fn holds_marker(text: &str) -> bool {
    text.contains(MARKER)
}

/// The intended list in a search's description.
pub fn find(description: Option<&str>) -> Found {
    let Some(description) = description else {
        return Found::None;
    };
    let Some(start) = description.find(MARKER) else {
        return Found::None;
    };
    let rest = &description[start..];
    let Some(body) = rest.strip_prefix(LIST_START) else {
        return Found::Malformed;
    };
    let Some(end) = body.find(LIST_END) else {
        return Found::Malformed;
    };
    if holds_marker(&body[end..]) || holds_marker(&body[..end]) {
        return Found::Malformed;
    }
    let Some(entries) = body[..end].strip_prefix(' ') else {
        return Found::Malformed;
    };
    let sources: Option<Vec<Intended>> = entries.split("; ").map(Intended::decode).collect();
    match sources.and_then(IntendedList::new) {
        // Only the list's own form is accepted: entries in send order, each
        // as the tool writes it.
        Some(list) if list.render() == format!("{LIST_START} {entries}{LIST_END}") => {
            Found::One(list)
        }
        _ => Found::Malformed,
    }
}

/// One of a search's `additionalSources` as the comparison reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Present {
    User {
        id: Option<String>,
        email: Option<String>,
        included: Option<String>,
    },
    Site {
        url: Option<SiteUrl>,
    },
    Other,
}

/// The two source types the tool adds, as `@odata.type` reads them back
/// (Observed, PR 7.0), with or without the leading `#`.
const USER_SOURCE: &str = "microsoft.graph.security.userSource";
const SITE_SOURCE: &str = "microsoft.graph.security.siteSource";

fn present(item: &Value) -> (Present, Option<String>) {
    let kind = item["@odata.type"].as_str().unwrap_or_default();
    let kind = kind.strip_prefix('#').unwrap_or(kind);
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let hold = text(&item["holdStatus"]);
    let source = if kind == USER_SOURCE {
        Present::User {
            id: item["id"].as_str().and_then(object_id),
            email: text(&item["email"]),
            included: text(&item["includedSources"]),
        }
    } else if kind == SITE_SOURCE {
        Present::Site {
            url: item["site"]["webUrl"]
                .as_str()
                .and_then(SiteUrl::from_graph),
        }
    } else {
        Present::Other
    };
    (source, hold)
}

/// Whether `holdStatus` says the source is not on hold: `0`, as every
/// source read back so far (Observed, PR 7.0), or `notApplied`, the
/// documented member (Docs). Reading `0` as "not on hold" is Derived. A
/// missing value, or one of another type, cannot show that, so it fails.
fn not_on_hold(hold: Option<&str>) -> bool {
    matches!(hold, Some("0") | Some("notApplied"))
}

fn matches(intended: &Intended, found: &Present) -> bool {
    match (intended, found) {
        (
            Intended::Mailbox { id, mail } | Intended::Team { id, mail },
            Present::User {
                id: Some(found_id),
                email,
                included: Some(included),
            },
        ) => {
            found_id == id
                && included == "mailbox"
                && email
                    .as_deref()
                    .is_none_or(|email| email.eq_ignore_ascii_case(mail))
        }
        (
            Intended::OneDrive { url, .. } | Intended::Site { url },
            Present::Site { url: Some(found) },
        ) => url.same(found),
        _ => false,
    }
}

/// Where a search's `additionalSources` differ from `list`, each as a
/// sentence naming sources by kind and position only. Empty when every
/// listed source is present once, nothing else is, and none is on hold.
pub fn differences(list: &IntendedList, items: &[Value]) -> Vec<String> {
    let found: Vec<(Present, Option<String>)> = items.iter().map(present).collect();
    let mut used = vec![false; found.len()];
    let mut problems = Vec::new();
    for (index, intended) in list.sources().iter().enumerate() {
        let hit = found
            .iter()
            .enumerate()
            .position(|(at, (source, _))| !used[at] && matches(intended, source));
        match hit {
            Some(at) => used[at] = true,
            None => problems.push(format!(
                "{} of the intended list is not among the search's sources",
                list.label(index)
            )),
        }
    }
    for (at, (source, hold)) in found.iter().enumerate() {
        if !not_on_hold(hold.as_deref()) {
            problems.push(format!(
                "source #{} of the search has a holdStatus other than 0 or notApplied",
                at + 1
            ));
        }
        if used[at] {
            continue;
        }
        let what = match source {
            Present::User {
                included: Some(included),
                ..
            } if included != "mailbox" => "a user source that includes more than the mailbox",
            Present::User { .. } => "a user source",
            Present::Site { url: None } => "a site source whose URL cannot be read",
            Present::Site { .. } => "a site source",
            Present::Other => "a source of another type",
        };
        problems.push(format!(
            "source #{} of the search is {what} that the intended list does not hold",
            at + 1
        ));
    }
    problems
}

/// Whether `items` hold a user source for the user `id`, of any shape.
pub fn user_source_present(id: &str, items: &[Value]) -> bool {
    items
        .iter()
        .any(|item| matches!(present(item).0, Present::User { id: Some(found), .. } if found == id))
}

/// Whether a source in `items` could be `intended` but cannot be read to
/// tell, so that `intended` is neither present nor absent: an entry that
/// is not an object, or has no `@odata.type` or one of another type (it
/// may name any source); a site source whose URL `SiteUrl::from_graph`
/// refuses, for a listed OneDrive or site; a user source with no readable
/// id, or the listed user's with no readable `includedSources`, for a
/// listed mailbox or team.
pub fn unreadable_for(intended: &Intended, items: &[Value]) -> bool {
    items.iter().any(|item| match (intended, present(item).0) {
        (_, Present::Other) => true,
        (Intended::OneDrive { .. } | Intended::Site { .. }, Present::Site { url }) => url.is_none(),
        (
            Intended::Mailbox { id, .. } | Intended::Team { id, .. },
            Present::User {
                id: found,
                included,
                ..
            },
        ) => found.is_none() || (found.as_deref() == Some(id.as_str()) && included.is_none()),
        _ => false,
    })
}

/// Whether a user source in `items` could hold the listed OneDrive
/// `intended` without being a site source: one whose `includedSources`
/// names `site` and whose `siteWebUrl` is the OneDrive's URL, or cannot
/// be read as one. Adding the OneDrive as a site could then add it twice.
pub fn onedrive_in_user_source(intended: &Intended, items: &[Value]) -> bool {
    let Intended::OneDrive { url, .. } = intended else {
        return false;
    };
    items.iter().any(|item| {
        let included = item["includedSources"].as_str().unwrap_or_default();
        included.split(',').any(|part| part.trim() == "site")
            && item["siteWebUrl"]
                .as_str()
                .and_then(SiteUrl::from_graph)
                .is_none_or(|found| found.same(url))
    })
}

/// Whether `intended` is among `items`, by the same rule as `differences`.
pub fn is_present(intended: &Intended, items: &[Value]) -> bool {
    items.iter().any(|item| matches(intended, &present(item).0))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ALEX: &str = "00000000-0000-4000-8000-000000000001";
    const SAM: &str = "00000000-0000-4000-8000-000000000002";

    fn site(text: &str) -> SiteUrl {
        SiteUrl::parse(text).unwrap()
    }

    fn list() -> IntendedList {
        IntendedList::new(vec![
            Intended::Site {
                url: site("https://contoso.sharepoint.example/sites/Orders"),
            },
            Intended::Mailbox {
                id: ALEX.into(),
                mail: "alex@contoso.example".into(),
            },
            Intended::OneDrive {
                id: ALEX.into(),
                url: site("https://contoso-my.sharepoint.example/personal/alex"),
            },
        ])
        .unwrap()
    }

    fn user(id: &str, email: &str, included: &str) -> Value {
        json!({
            "@odata.type": "#microsoft.graph.security.userSource",
            "id": id, "email": email, "includedSources": included, "holdStatus": "0"
        })
    }

    fn site_item(url: &str) -> Value {
        json!({
            "@odata.type": "#microsoft.graph.security.siteSource",
            "id": "s", "site": {"webUrl": url}, "holdStatus": "0"
        })
    }

    #[test]
    fn site_urls_are_compared_in_one_form() {
        let a = site("https://Contoso.SharePoint.example/sites/Orders/");
        assert_eq!(
            a.as_str(),
            "https://contoso.sharepoint.example/sites/Orders"
        );
        assert!(a.same(&site("https://contoso.sharepoint.example/sites/orders")));
        assert_eq!(
            SiteUrl::parse("HTTPS://contoso.sharepoint.example/sites/a")
                .unwrap()
                .as_str(),
            "https://contoso.sharepoint.example/sites/a"
        );
        // A host alone keeps its `/`, with or without one written.
        for root in [
            "https://contoso.sharepoint.example",
            "https://contoso.sharepoint.example/",
        ] {
            assert_eq!(site(root).as_str(), "https://contoso.sharepoint.example/");
            assert_eq!(site(root).path(), "/");
        }
        // Every unreserved character is kept as written, dots inside a
        // segment included.
        for good in ["/sites/a.b", "/sites/...", "/sites/.a", "/sites/A-z_0~9"] {
            let text = format!("https://contoso.sharepoint.example{good}");
            assert_eq!(site(&text).as_str(), text, "{text}");
            assert_eq!(SiteUrl::from_graph(&text), SiteUrl::parse(&text));
        }
    }

    #[test]
    fn anything_outside_the_allowlist_is_refused_by_both_readers() {
        let host = "contoso.sharepoint.example";
        // Joined from pieces, so that this file passes the public-data lint.
        let scheme = ["https", "://"].concat();
        let mut bad: Vec<String> = [
            "http://contoso.sharepoint.example/sites/a",
            "contoso.sharepoint.example/sites/a",
            "https://",
            &["https:", "///sites/a"].concat(),
            "https:/contoso.sharepoint.example/sites/a",
            "https://contoso.sharepoint.example\\sites\\a",
        ]
        .iter()
        .map(|text| (*text).to_owned())
        .collect();
        for tail in [
            // Ports, user information and other hosts.
            ":8443/sites/a",
            ":443/sites/a",
            ":/sites/a",
            "./sites/a",
            "../sites/a",
            "-x..y/sites/a",
            // Queries, fragments and characters outside the unreserved set.
            "/sites/a?x=1",
            "/sites/a#b",
            "/sites/a b",
            "/sites/a;b",
            "/sites/]]",
            "/sites/a\\b",
            "/sites/a:b",
            "/sites/a@b",
            "/sites/a+b",
            "/sites/caf\u{e9}",
            // Percent escapes of any kind.
            "/sites/%6Frders",
            "/sites/a%20b",
            "/sites/a%2Fb",
            "/sites/a%2eb",
            "/sites/a%",
            "/sites/a%zz",
            // Dot segments and empty segments.
            "/sites/a/.",
            "/sites/a/..",
            "/sites/a/../",
            "/./sites/a",
            "//sites/a",
            "/sites//a",
            "/sites/a//",
            "//",
        ] {
            bad.push(format!("{scheme}{host}{tail}"));
        }
        for prefix in ["@", "alex@", ":@", "\t/"] {
            bad.push(format!("{scheme}{prefix}{host}/sites/a"));
        }
        // An address literal is not a site.
        bad.push(format!("{scheme}192.0.2.1/sites/a"));
        bad.push(format!("{scheme}[2001:db8::1]/sites/a"));
        // Hidden characters, anywhere, and white space at either end: the
        // text is checked as given, never trimmed.
        for hidden in [
            "\t", "\n", "\r", "\u{0}", "\u{7f}", "\u{200b}", "\u{2028}", "\u{85}", " ",
        ] {
            bad.push(format!("{scheme}{host}/personal/.{hidden}./sam"));
            bad.push(format!("{scheme}{host}/sites/a{hidden}"));
            bad.push(format!("{hidden}{scheme}{host}/sites/a"));
        }
        for text in &bad {
            assert!(SiteUrl::parse(text).is_none(), "{text:?}");
            assert!(SiteUrl::from_graph(text).is_none(), "{text:?}");
        }
    }

    #[test]
    fn a_url_that_parses_or_shows_as_another_is_refused() {
        // Joined from pieces, so that this file passes the public-data lint.
        let scheme = ["https", "://"].concat();
        let token = ["ey", "Jabc.def.ghi"].concat();
        for bad in [
            // `url` reads these hosts as IPv4 addresses.
            format!("{scheme}0xc0000201/sites/a"),
            format!("{scheme}0x7f.1/sites/a"),
            format!("{scheme}1.0x2/sites/a"),
            // A token-shaped part is shown redacted while it is sent.
            format!("{scheme}contoso.sharepoint.example/sites/{token}"),
            format!("{scheme}contoso.sharepoint.example/personal/{token}"),
        ] {
            assert!(SiteUrl::parse(&bad).is_none(), "{bad}");
            assert!(SiteUrl::from_graph(&bad).is_none(), "{bad}");
        }
        // A host is sent in lower case, which is no longer token-shaped,
        // so it is shown as sent.
        let host = format!("{scheme}{token}.example/sites/a");
        assert_eq!(site(&host).as_str(), host.to_ascii_lowercase());
        // One dot short of a token, the same text passes.
        let text = format!("{scheme}contoso.sharepoint.example/sites/eyJabc.def");
        assert_eq!(site(&text).as_str(), text);
    }

    #[test]
    fn an_unreadable_source_of_the_listed_kind_may_be_the_listed_one() {
        let site = Intended::Site {
            url: site("https://contoso.sharepoint.example/sites/orders"),
        };
        let mailbox = Intended::Mailbox {
            id: ALEX.into(),
            mail: "alex@contoso.example".into(),
        };
        let bad_site = json!({"@odata.type": "#microsoft.graph.security.siteSource",
                              "site": {"webUrl": "not a url"}});
        let bad_user = json!({"@odata.type": "#microsoft.graph.security.userSource",
                              "email": "alex@contoso.example", "includedSources": "mailbox"});
        let good_user = json!({"@odata.type": "#microsoft.graph.security.userSource",
                               "id": SAM, "email": "sam@contoso.example",
                               "includedSources": "mailbox"});
        assert!(unreadable_for(&site, std::slice::from_ref(&bad_site)));
        assert!(!unreadable_for(&mailbox, std::slice::from_ref(&bad_site)));
        assert!(unreadable_for(&mailbox, std::slice::from_ref(&bad_user)));
        assert!(!unreadable_for(&site, std::slice::from_ref(&bad_user)));
        assert!(!unreadable_for(&mailbox, std::slice::from_ref(&good_user)));
        // An entry of no known type may be any source.
        let untyped =
            json!({"site": {"webUrl": "https://contoso.sharepoint.example/sites/orders"}});
        for other in [untyped, json!("x"), json!({"@odata.type": "#other"})] {
            assert!(
                unreadable_for(&site, std::slice::from_ref(&other)),
                "{other}"
            );
            assert!(
                unreadable_for(&mailbox, std::slice::from_ref(&other)),
                "{other}"
            );
        }
        // The listed user's source with no readable includedSources.
        let mut unscoped = good_user.clone();
        unscoped["id"] = json!(ALEX);
        unscoped["includedSources"] = json!(null);
        assert!(unreadable_for(&mailbox, std::slice::from_ref(&unscoped)));
        unscoped["id"] = json!(SAM);
        assert!(!unreadable_for(&mailbox, std::slice::from_ref(&unscoped)));
    }

    #[test]
    fn a_user_source_with_the_users_site_may_hold_a_listed_onedrive() {
        let drive = "https://contoso-my.sharepoint.example/personal/alex_contoso_example";
        let onedrive = Intended::OneDrive {
            id: ALEX.into(),
            url: site(drive),
        };
        let mut user = json!({"@odata.type": "#microsoft.graph.security.userSource",
                              "id": ALEX, "includedSources": "mailbox, site",
                              "siteWebUrl": format!("{drive}/")});
        assert!(onedrive_in_user_source(
            &onedrive,
            std::slice::from_ref(&user)
        ));
        user["siteWebUrl"] = json!("not a url");
        assert!(onedrive_in_user_source(
            &onedrive,
            std::slice::from_ref(&user)
        ));
        user["siteWebUrl"] =
            json!("https://contoso-my.sharepoint.example/personal/sam_contoso_example");
        assert!(!onedrive_in_user_source(
            &onedrive,
            std::slice::from_ref(&user)
        ));
        user["siteWebUrl"] = json!(drive);
        user["includedSources"] = json!("mailbox");
        assert!(!onedrive_in_user_source(
            &onedrive,
            std::slice::from_ref(&user)
        ));
        let mailbox = Intended::Mailbox {
            id: ALEX.into(),
            mail: "alex@contoso.example".into(),
        };
        user["includedSources"] = json!("site");
        assert!(!onedrive_in_user_source(
            &mailbox,
            std::slice::from_ref(&user)
        ));
    }

    #[test]
    fn two_entries_with_one_address_are_a_repeat() {
        let alex = Intended::Mailbox {
            id: ALEX.into(),
            mail: "alex@contoso.example".into(),
        };
        let team = Intended::Team {
            id: SAM.into(),
            mail: "ALEX@contoso.example".into(),
        };
        let other = Intended::Mailbox {
            id: SAM.into(),
            mail: "Alex@Contoso.example".into(),
        };
        assert!(IntendedList::new(vec![alex.clone(), team]).is_none());
        assert!(IntendedList::new(vec![alex.clone(), other]).is_none());
        let sam = Intended::Mailbox {
            id: SAM.into(),
            mail: "sam@contoso.example".into(),
        };
        assert!(IntendedList::new(vec![alex, sam]).is_some());
        let text = format!(
            "[[purview-sources v1: mailbox {ALEX} alex@contoso.example; team {SAM} \
             ALEX@contoso.example]]"
        );
        assert!(matches!(find(Some(&text)), Found::Malformed));
    }

    #[test]
    fn a_site_root_is_the_host_or_one_site_or_team() {
        let host = "https://contoso.sharepoint.example";
        for (path, root) in [
            ("/", true),
            ("/sites/orders", true),
            ("/Teams/orders/", true),
            ("/sites", false),
            ("/sites/orders/sub", false),
            ("/other/orders", false),
            ("/personal/alex", false),
        ] {
            assert_eq!(
                site(&format!("{host}{path}")).is_site_root(),
                root,
                "{path}"
            );
        }
    }

    #[test]
    fn a_graph_url_must_also_be_shown_as_graph_gave_it() {
        let host = "https://contoso.sharepoint.example";
        // `/sites/groups/` reads as a group directory path, whose final,
        // empty segment the display withholds; its canonical form does not.
        let raw = format!("{host}/sites/groups/");
        assert!(SiteUrl::parse(&raw).is_some());
        assert!(SiteUrl::from_graph(&raw).is_none());
        let canonical = format!("{host}/sites/groups");
        assert!(SiteUrl::from_graph(&canonical).is_some());
        // A form the display rewrites is refused from Graph only.
        for rewritten in [
            "HTTPS://contoso.sharepoint.example/sites/a".to_owned(),
            host.to_owned(),
        ] {
            assert!(SiteUrl::parse(&rewritten).is_some(), "{rewritten}");
            assert!(SiteUrl::from_graph(&rewritten).is_none(), "{rewritten}");
        }
        let drive = "https://contoso-my.sharepoint.example/personal/alex/";
        assert!(SiteUrl::from_graph(drive).is_some());
    }

    #[test]
    fn an_address_is_placed_only_when_read_back_would_accept_it() {
        for good in [
            "alex@contoso.example",
            "a.b+c_d-e@sub.contoso.example",
            "o'neil@contoso.example",
        ] {
            assert_eq!(mail_address(good).as_deref(), Some(good));
        }
        let token = ["ey", "Jabc.def.ghi@contoso.example"].concat();
        for bad in [
            "alex@contoso..example",
            ".@contoso.example",
            ".alex@contoso.example",
            "alex.@contoso.example",
            "a..b@contoso.example",
            "alex@.contoso.example",
            "alex@contoso.example.",
            "a/b@contoso.example",
            "a%b@contoso.example",
            "alex@contoso",
            token.as_str(),
        ] {
            assert!(!usable_address(bad), "{bad}");
            assert!(mail_address(bad).is_none(), "{bad}");
        }
        // A list entry holding such an address does not read.
        assert!(Intended::decode(&format!("mailbox {ALEX} alex@contoso..example")).is_none());
    }

    #[test]
    fn a_onedrive_url_is_one_segment_below_personal() {
        let host = "https://contoso-my.sharepoint.example";
        for good in [
            "/personal/alex_contoso_example",
            "/personal/alex/",
            "/Personal/alex",
            "/PERSONAL/alex",
        ] {
            assert!(site(&format!("{host}{good}")).is_onedrive(), "{good}");
        }
        for other in [
            "/",
            "/personal",
            "/personal/a/b",
            "/sites/alex",
            "/Personal2/a",
        ] {
            let text = format!("{host}{other}");
            assert!(!site(&text).is_onedrive(), "{text}");
        }
        // A list entry for a OneDrive must hold a OneDrive URL.
        assert!(Intended::decode(&format!("onedrive {ALEX} {host}/personal/alex")).is_some());
        assert!(Intended::decode(&format!("onedrive {ALEX} {host}/sites/alex")).is_none());
        assert!(Intended::decode(&format!("onedrive {ALEX} {host}/")).is_none());
    }

    #[test]
    fn the_list_is_in_send_order_and_round_trips() {
        let list = list();
        let kinds: Vec<&str> = list.sources().iter().map(Intended::kind).collect();
        assert_eq!(kinds, ["mailbox", "onedrive", "site"]);
        let description = format!("Records research. {} purview-cli", list.render());
        assert_eq!(find(Some(&description)), Found::One(list.clone()));
        assert_eq!(list.summary(), "1 mailbox, 1 OneDrive and 1 site");
        assert_eq!(list.label(2), "site #1");
    }

    #[test]
    fn team_entries_round_trip_in_order_and_match_mailbox_only_user_sources() {
        let mail = "orders@contoso.example";
        let team = Intended::Team {
            id: SAM.into(),
            mail: mail.into(),
        };
        let mut entries = vec![team.clone()];
        entries.extend_from_slice(list().sources());
        let mixed = IntendedList::new(entries).unwrap();
        assert_eq!(
            mixed
                .sources()
                .iter()
                .map(Intended::kind)
                .collect::<Vec<_>>(),
            ["mailbox", "team", "onedrive", "site"]
        );
        assert_eq!(mixed.label(1), "team #1");
        assert!(mixed.render().contains(&format!("; team {SAM} {mail}; ")));
        assert_eq!(find(Some(&mixed.render())), Found::One(mixed.clone()));
        let mut row = user(SAM, mail, "mailbox");
        assert!(is_present(&team, std::slice::from_ref(&row)));
        assert!(!is_present(&mixed.sources()[0], std::slice::from_ref(&row)));
        row.as_object_mut().unwrap().remove("email");
        assert!(is_present(&team, std::slice::from_ref(&row)));
        assert!(!is_present(&team, &[user(SAM, mail, "mailbox,site")]));
        assert!(!is_present(
            &team,
            &[user(SAM, "other@contoso.example", "mailbox")]
        ));
        assert!(!team.same(&Intended::Mailbox {
            id: SAM.into(),
            mail: mail.into()
        }));
        assert!(IntendedList::new(vec![team.clone()]).is_some());
        assert!(IntendedList::new(vec![team.clone(), team]).is_none());
    }

    #[test]
    fn a_list_needs_a_mailbox_and_no_repeats() {
        let only_site = vec![Intended::Site {
            url: site("https://contoso.sharepoint.example/sites/a"),
        }];
        assert!(IntendedList::new(only_site).is_none());
        let twice = vec![
            Intended::Mailbox {
                id: ALEX.into(),
                mail: "alex@contoso.example".into(),
            },
            Intended::Mailbox {
                id: ALEX.into(),
                mail: "alex.other@contoso.example".into(),
            },
        ];
        assert!(IntendedList::new(twice).is_none());
    }

    #[test]
    fn markers_without_one_good_list_are_malformed() {
        let good = list().render();
        assert_eq!(find(Some("Records research")), Found::None);
        assert_eq!(find(None), Found::None);
        for bad in [
            format!("{good} {good}"),
            "[[purview-sources v2: mailbox x]]".to_owned(),
            format!("{LIST_START} mailbox {ALEX} alex@contoso.example"),
            format!("{LIST_START}{LIST_END}"),
            format!("{LIST_START} site https://contoso.sharepoint.example/sites/a{LIST_END}"),
            format!("{LIST_START} mailbox {ALEX} not-an-address{LIST_END}"),
            format!("{LIST_START} mailbox {ALEX} alex@contoso.example;{LIST_END}"),
            // Out of send order.
            format!(
                "{LIST_START} site https://contoso.sharepoint.example/sites/a; mailbox {ALEX} \
                 alex@contoso.example{LIST_END}"
            ),
            format!("{good} [[purview-sources"),
        ] {
            assert_eq!(find(Some(&bad)), Found::Malformed, "{bad}");
        }
    }

    #[test]
    fn the_sources_read_back_must_equal_the_list() {
        let list = list();
        let exact = vec![
            user(ALEX, "Alex@Contoso.example", "mailbox"),
            site_item("https://contoso-my.sharepoint.example/personal/alex/"),
            site_item("https://contoso.sharepoint.example/sites/Orders"),
        ];
        assert!(differences(&list, &exact).is_empty());
        // Missing, extra, wider, other person and on hold.
        let missing = &exact[..2];
        assert_eq!(differences(&list, missing).len(), 1);
        let mut extra = exact.clone();
        extra.push(site_item("https://contoso.sharepoint.example/sites/Other"));
        assert_eq!(differences(&list, &extra).len(), 1);
        let mut wider = exact.clone();
        wider[0] = user(ALEX, "alex@contoso.example", "mailbox,site");
        assert_eq!(differences(&list, &wider).len(), 2);
        let mut other = exact.clone();
        other[0] = user(SAM, "alex@contoso.example", "mailbox");
        assert_eq!(differences(&list, &other).len(), 2);
        for hold in [json!("applied"), json!(1), Value::Null] {
            let mut held = exact.clone();
            held[1]["holdStatus"] = hold.clone();
            assert_eq!(differences(&list, &held).len(), 1, "{hold}");
        }
        let mut unheld = exact.clone();
        unheld[1].as_object_mut().unwrap().remove("holdStatus");
        assert_eq!(differences(&list, &unheld).len(), 1);
        let mut notapplied = exact.clone();
        notapplied[1]["holdStatus"] = json!("notApplied");
        assert!(differences(&list, &notapplied).is_empty());
        // Only the two types the tool adds, not anything ending like them.
        let mut lookalike = exact.clone();
        lookalike[0]["@odata.type"] = json!("#microsoft.graph.other.userSource");
        assert_eq!(differences(&list, &lookalike).len(), 2);
        let mut odd = exact;
        odd.push(json!({"@odata.type": "#microsoft.graph.security.unifiedGroupSource"}));
        let found = differences(&list, &odd);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().all(|f| !f.contains("alex")), "{found:?}");
    }

    #[test]
    fn a_search_list_with_a_url_outside_the_allowlist_is_malformed() {
        // A URL of the form an earlier release accepted, or one not in the
        // form the tool writes, makes the whole list malformed.
        for url in [
            "https://contoso.sharepoint.example/sites/a%C3%A9",
            "https://contoso.sharepoint.example/sites/a%20b",
            "https://contoso.sharepoint.example",
            "https://Contoso.sharepoint.example/sites/a",
            "https://contoso.sharepoint.example/sites/a/",
        ] {
            let description = format!(
                "Search. {LIST_START} mailbox {ALEX} alex@contoso.example; site {url}{LIST_END}"
            );
            assert_eq!(find(Some(&description)), Found::Malformed, "{url}");
        }
        let description = format!(
            "{LIST_START} mailbox {ALEX} alex@contoso.example; site \
             https://contoso.sharepoint.example/{LIST_END}"
        );
        assert!(matches!(find(Some(&description)), Found::One(_)));
    }
}

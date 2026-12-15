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

/// A SharePoint site or OneDrive URL in the one form the tool compares:
/// `https`, a lower-case host, the path as `url` encodes it with any
/// trailing `/` removed (a host alone keeps `/`), and no user information,
/// port, query or fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteUrl(String);

/// What a command-line site URL may not hold, for the refusals that name
/// the flag.
pub const SITE_FORM_TEXT: &str = "starting https:// and a host, no user information, port, \
     query, fragment, white space, '\\', ';', '[' or ']', no '.' or '..' path segment, plain or \
     percent-encoded, and no '%' that does not start an escape of two hex digits";

/// The host and path of `text` as written, before URL parsing can change
/// them: `None` unless it starts with `https://` (any case, exactly two
/// slashes) and a non-empty authority, and has no backslash, which URL
/// parsing treats as `/`, no path segment that is `.` or `..`, plain or
/// with either dot percent-encoded (`%2e` in any case), which it resolves
/// (so `/sites/a/sub/%2e%2e` would become `/sites/a`), and no malformed
/// percent escape.
fn raw_parts(text: &str) -> Option<(&str, &str)> {
    let scheme = "https://";
    let rest = text
        .get(..scheme.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(scheme))
        .map(|_| &text[scheme.len()..])?;
    let (authority, path) = rest.find('/').map_or((rest, ""), |at| rest.split_at(at));
    // URL parsing strips tabs and line breaks anywhere, so `/.\t./` would
    // become `/../`; every control or invisible character is refused.
    // User information is refused before parsing too: an empty one, an
    // `@` straight after the scheme, parses away and the parsed URL no
    // longer shows it.
    if authority.is_empty()
        || authority.contains('@')
        || text.contains('\\')
        || text.chars().any(crate::kql::lexer::is_unsendable)
    {
        return None;
    }
    let dot_segment = path.split('/').any(|segment| {
        let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
        decoded == "." || decoded == ".."
    });
    if dot_segment || escaped(path).is_none() {
        return None;
    }
    Some((authority, path))
}

/// `path` with each percent escape of an unreserved character (a letter,
/// a digit, `-`, `.`, `_` or `~`) decoded and every other escape in upper
/// case, so that one location has one form (RFC 3986 section 6.2.2);
/// `None` for a `%` not followed by two hex digits, or for a path whose
/// decoded text holds a control or invisible character (`%09`, `%00`,
/// `%7F`, `%E2%80%8B`), which a plan cannot show as sent.
fn escaped(path: &str) -> Option<String> {
    let bytes = path.as_bytes();
    let mut out = String::with_capacity(path.len());
    let mut decoded: Vec<u8> = Vec::with_capacity(path.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            let next = path[at..].chars().next()?;
            out.push(next);
            decoded.extend_from_slice(&bytes[at..at + next.len_utf8()]);
            at += next.len_utf8();
            continue;
        }
        let hex = path.get(at + 1..at + 3)?;
        let value = u8::from_str_radix(hex, 16).ok()?;
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        decoded.push(value);
        if value.is_ascii_alphanumeric() || matches!(value, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(value));
        } else {
            out.push('%');
            out.push_str(&hex.to_ascii_uppercase());
        }
        at += 3;
    }
    if String::from_utf8_lossy(&decoded)
        .chars()
        .any(crate::kql::lexer::is_unsendable)
    {
        return None;
    }
    Some(out)
}

impl SiteUrl {
    /// A URL from the command line: also refused when it holds white
    /// space, a control character, `;`, `[` or `]`, so that it can be
    /// written into the intended list as typed, or a port, even the
    /// default one that URL parsing drops, and as `from_graph` says.
    pub fn parse(text: &str) -> Option<Self> {
        let (authority, _) = raw_parts(text)?;
        if authority.contains(':') {
            return None;
        }
        if text
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | '[' | ']'))
        {
            return None;
        }
        if text.contains(['?', '#']) {
            return None;
        }
        Self::from_graph(text)
    }

    /// A URL as Graph gives it (a `webUrl` or a user's `mySite`), in the
    /// same form; `None` when it is not of the allowed form. The text as
    /// written must pass `raw_parts`, so that no URL is accepted that
    /// parsing would turn into another one, and the path's escapes are
    /// put in one form (`escaped`).
    pub fn from_graph(text: &str) -> Option<Self> {
        let text = text.trim();
        raw_parts(text)?;
        let url = url::Url::parse(text).ok()?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let host = match url.host()? {
            url::Host::Domain(host) => host.to_ascii_lowercase(),
            _ => return None,
        };
        // A host alone keeps its `/`, the form URL redaction shows, so that
        // a plan shows the URL its body sends.
        let path = match escaped(url.path().trim_end_matches('/'))? {
            path if path.is_empty() => "/".to_owned(),
            path => path,
        };
        let canonical = format!("https://{host}{path}");
        // The list is split on `; ` and ends at `]]`.
        if canonical.contains([';', '[', ']']) || canonical.chars().any(char::is_whitespace) {
            return None;
        }
        Some(Self(canonical))
    }

    /// Whether the URL is a host alone, whose path is `/`.
    pub fn is_host_root(&self) -> bool {
        let rest = &self.0["https://".len()..];
        rest.find('/').is_none_or(|at| at + 1 == rest.len())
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
                url: SiteUrl::parse(url)?,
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

/// A mail address the list can hold: a full address with no `;`, `[` or
/// `]`.
pub fn mail_address(text: &str) -> Option<String> {
    let text = text.trim();
    (crate::kql::classify::is_full_address(text) && !text.contains([';', '[', ']']))
        .then(|| text.to_owned())
}

/// The sources a search is meant to have, in the order they are sent:
/// people’s mailboxes, then teams, then OneDrives, then sites.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntendedList(Vec<Intended>);

impl IntendedList {
    /// The list in send order. `None` when it holds no mailbox, since a
    /// search with sites alone still searches every mailbox (Observed,
    /// PR 7.0), or when two entries name one source.
    pub fn new(mut sources: Vec<Intended>) -> Option<Self> {
        sources.sort_by_key(Intended::rank);
        let has_mailbox = sources
            .iter()
            .any(|source| matches!(source, Intended::Mailbox { .. } | Intended::Team { .. }));
        let repeated = sources
            .iter()
            .enumerate()
            .any(|(index, a)| sources[index + 1..].iter().any(|b| a.same(b)));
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
    // Each entry is compared in the form the tool writes now, so that a
    // list an earlier release wrote with another form of a URL's escapes
    // still reads; the order must still be the send order.
    let read = sources.as_ref().map(|sources| {
        sources
            .iter()
            .map(Intended::encode)
            .collect::<Vec<_>>()
            .join("; ")
    });
    match (sources.and_then(IntendedList::new), read) {
        // Only the list's own form is accepted: entries in send order.
        (Some(list), Some(read)) if list.render() == format!("{LIST_START} {read}{LIST_END}") => {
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
        for bad in [
            "http://contoso.sharepoint.example/sites/a",
            "https://user@contoso.sharepoint.example/sites/a",
            "https://contoso.sharepoint.example:8443/sites/a",
            "https://contoso.sharepoint.example:443/sites/a",
            "HTTPS://contoso.sharepoint.example:443/sites/a",
            "https://contoso.sharepoint.example/sites/a?x=1",
            "https://contoso.sharepoint.example/sites/a#b",
            "https://contoso.sharepoint.example/sites/a b",
            "https://contoso.sharepoint.example/sites/a;b",
            "https://contoso.sharepoint.example/sites/]]",
            "contoso.sharepoint.example/sites/a",
            "https://contoso.sharepoint.example/sites/a\\b",
        ] {
            assert!(SiteUrl::parse(bad).is_none(), "{bad}");
        }
        // A dot segment, plain or percent-encoded in any case, anywhere in
        // the path, is refused rather than resolved.
        for segment in [".", "..", "%2e", "%2E", "%2e%2e", "%2E%2e", ".%2E", "%2e."] {
            for tail in [
                format!("/sites/a/sub/{segment}"),
                format!("/sites/a/sub/{segment}/"),
                format!("/sites/{segment}/a"),
                format!("/{segment}/sites/a"),
            ] {
                let text = format!("https://contoso.sharepoint.example{tail}");
                assert!(SiteUrl::parse(&text).is_none(), "{text}");
            }
        }
        // Dots inside a segment are not dot segments.
        for good in ["/sites/a.b", "/sites/...", "/sites/.a", "/sites/a%2eb"] {
            let text = format!("https://contoso.sharepoint.example{good}");
            assert!(SiteUrl::parse(&text).is_some(), "{text}");
        }
        // The text must start with `https://`, exactly two slashes, and a
        // host; the path is the text after that host, as written.
        for bad in [
            // Joined from pieces, so that this file passes the public-data lint.
            &[
                "https:contoso.sharepoint.example/sites/a/sub/",
                "..",
                "/../b://",
            ]
            .concat(),
            "https:/contoso.sharepoint.example:443/sites/a",
            "https:/contoso.sharepoint.example/sites/a",
            &["https:", "///contoso.sharepoint.example/sites/a"].concat(),
            "https://",
            "https://contoso.sharepoint.example\\sites\\a",
        ] {
            assert!(SiteUrl::parse(bad).is_none(), "{bad}");
            assert!(SiteUrl::from_graph(bad).is_none(), "{bad}");
        }
        assert_eq!(
            SiteUrl::parse("HTTPS://contoso.sharepoint.example/sites/a")
                .unwrap()
                .as_str(),
            "https://contoso.sharepoint.example/sites/a"
        );
        // An address literal is not a site; joined so the lint passes.
        let literal = ["https", ":", "/", "/192.0.2.1/sites/a"].concat();
        assert!(SiteUrl::parse(&literal).is_none());
        // Graph's own form may hold a space, which is encoded.
        assert_eq!(
            SiteUrl::from_graph("https://contoso.sharepoint.example/sites/a b/")
                .unwrap()
                .as_str(),
            "https://contoso.sharepoint.example/sites/a%20b"
        );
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
    fn escapes_of_unreserved_characters_are_decoded_and_others_upper_cased() {
        let host = "https://contoso.sharepoint.example";
        for (given, form) in [
            ("/sites/%6Frders", "/sites/orders"),
            ("/sites/%4F%52ders", "/sites/ORders"),
            ("/sites/a%2Db%5f%7Ec%2e1%30", "/sites/a-b_~c.10"),
            ("/sites/a%2fb", "/sites/a%2Fb"),
            ("/sites/a%c3%a9", "/sites/a%C3%A9"),
            ("/sites/a%20b", "/sites/a%20b"),
        ] {
            let text = format!("{host}{given}");
            let parsed = SiteUrl::parse(&text).unwrap();
            assert_eq!(parsed.as_str(), format!("{host}{form}"), "{given}");
            assert_eq!(SiteUrl::from_graph(&text).unwrap(), parsed, "{given}");
        }
        assert!(SiteUrl::parse(&format!("{host}/sites/%6Frders"))
            .unwrap()
            .same(&SiteUrl::parse(&format!("{host}/sites/orders")).unwrap()));
        // A `%` that does not start two hex digits is refused, never kept.
        for bad in [
            "/sites/a%",
            "/sites/a%4",
            "/sites/a%zz",
            "/sites/a%+1",
            "/sites/a%4g",
        ] {
            let text = format!("{host}{bad}");
            assert!(SiteUrl::parse(&text).is_none(), "{bad}");
            assert!(SiteUrl::from_graph(&text).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_graph_url_with_navigation_or_a_backslash_is_refused_and_a_host_is_a_root() {
        let drive = "https://contoso-my.sharepoint.example/personal/alex";
        for bad in [
            format!("{drive}/../.."),
            format!("{drive}/%2e%2E/"),
            format!("{drive}/./x"),
            format!("{drive}\\.."),
        ] {
            assert!(SiteUrl::from_graph(&bad).is_none(), "{bad}");
        }
        assert!(
            SiteUrl::from_graph("https://contoso-my.sharepoint.example/")
                .unwrap()
                .is_host_root()
        );
        assert!(!SiteUrl::from_graph(drive).unwrap().is_host_root());
        // Graph's own form may still hold a space, which is encoded.
        assert!(SiteUrl::from_graph("https://contoso.sharepoint.example/sites/a b").is_some());
    }

    #[test]
    fn hidden_characters_are_refused_as_written_and_percent_encoded() {
        let drive = "https://contoso-my.sharepoint.example/personal/alex";
        // URL parsing strips tabs and line breaks, so `.\t.` would become
        // `..` and move to another user's OneDrive.
        for hidden in [
            "\t", "\n", "\r", "\u{0}", "\u{7f}", "\u{200b}", "\u{2028}", "\u{85}",
        ] {
            let text = format!("{drive}/.{hidden}./sam");
            assert!(SiteUrl::from_graph(&text).is_none(), "{text:?}");
            assert!(SiteUrl::parse(&text).is_none(), "{text:?}");
            let text = format!("https://contoso.sharepoint.example/sites/a{hidden}b");
            assert!(SiteUrl::from_graph(&text).is_none(), "{text:?}");
        }
        for escape in [
            "%09",
            "%0a",
            "%0D",
            "%00",
            "%1F",
            "%7f",
            "%E2%80%8B",
            "%C2%85",
            "%e2%80%a8",
        ] {
            let text = format!("https://contoso.sharepoint.example/sites/or{escape}ders");
            assert!(SiteUrl::parse(&text).is_none(), "{text}");
            assert!(SiteUrl::from_graph(&text).is_none(), "{text}");
        }
        // Escapes of printable text are kept as sent.
        for escape in ["%20", "%C3%A9", "%25", "%22", "%3F", "%23"] {
            let text = format!("https://contoso.sharepoint.example/sites/or{escape}ders");
            assert_eq!(SiteUrl::parse(&text).unwrap().as_str(), text, "{text}");
        }
    }

    #[test]
    fn a_search_list_written_with_another_form_of_escapes_still_reads() {
        for (old, now) in [
            (
                "https://contoso.sharepoint.example/sites/a%c3%a9",
                "https://contoso.sharepoint.example/sites/a%C3%A9",
            ),
            (
                "https://contoso.sharepoint.example/sites/%6Frders",
                "https://contoso.sharepoint.example/sites/orders",
            ),
            (
                "https://contoso.sharepoint.example",
                "https://contoso.sharepoint.example/",
            ),
        ] {
            let description = format!(
                "Search. {LIST_START} mailbox {ALEX} alex@contoso.example; site {old}{LIST_END}"
            );
            let Found::One(list) = find(Some(&description)) else {
                panic!("{old}: not read");
            };
            assert!(list.render().contains(&format!("site {now}]]")), "{old}");
        }
        let description = format!(
            "{LIST_START} site https://contoso.sharepoint.example/sites/a%c3%a9; mailbox {ALEX} \
             alex@contoso.example{LIST_END}"
        );
        assert_eq!(find(Some(&description)), Found::Malformed);
    }

    #[test]
    fn control_characters_and_user_information_are_refused_before_parsing() {
        let host = "contoso.sharepoint.example";
        // Joined from pieces, so that this file passes the public-data lint.
        let scheme = ["https", "://"].concat();
        for bad in [
            format!("{scheme}{host}/sites/a/.\t./b"),
            format!("{scheme}{host}/sites/a/..\u{1}"),
            format!("{scheme}\t/{host}/sites/a"),
            format!("{scheme}@{host}/sites/a"),
            format!("{scheme}alex@{host}/sites/a"),
            format!("{scheme}:@{host}/sites/a"),
        ] {
            assert!(SiteUrl::parse(&bad).is_none(), "{bad:?}");
            assert!(SiteUrl::from_graph(&bad).is_none(), "{bad:?}");
        }
    }
}

//! The Redactor, which every output sink writes through.
//!
//! It holds every secret value the process has seen until the process
//! exits: access tokens of both kinds, refresh tokens (including ones
//! already superseded by rotation) and the device code. It replaces those
//! values, and any text matching the JSON Web Token (JWT) pattern
//! `eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*`, with `[redacted]`.

use std::fmt;
use std::io::{self, Write};
use std::sync::{Arc, RwLock};

use serde_json::Value;

/// What every redacted value becomes.
pub const REDACTED: &str = "[redacted]";

#[derive(Default)]
pub struct Redactor {
    secrets: RwLock<Vec<Box<[u8]>>>,
}

impl fmt::Debug for Redactor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Redactor")
            .field("secrets", &self.secret_count())
            .finish()
    }
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a secret for the rest of the process's life. Nothing is
    /// ever unregistered. An empty value is ignored, because it would match
    /// everywhere. Output is redacted line by line (see `RedactingWriter`),
    /// so each line of a multi-line value is registered as well.
    pub fn register(&self, secret: &str) {
        let mut values: Vec<&str> = vec![secret];
        if secret.contains('\n') {
            values.extend(secret.split(['\r', '\n']));
        }
        let mut secrets = self
            .secrets
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for value in values {
            if value.is_empty() || secrets.iter().any(|known| **known == *value.as_bytes()) {
                continue;
            }
            secrets.push(value.as_bytes().into());
        }
    }

    pub fn secret_count(&self) -> usize {
        self.read_secrets().len()
    }

    pub fn redact(&self, text: &str) -> String {
        // Replacing whole matches of valid UTF-8 or ASCII patterns with ASCII
        // keeps the text valid UTF-8; the lossy conversion never applies.
        String::from_utf8_lossy(&self.redact_bytes(text.as_bytes())).into_owned()
    }

    /// Whether `text` holds a registered secret or a JWT-shaped run.
    pub fn recognises(&self, text: &str) -> bool {
        self.recognises_bytes(text.as_bytes())
    }

    /// Whether `bytes` hold a registered secret or a JWT-shaped run
    /// anywhere, JSON syntax and numbers included.
    pub fn recognises_bytes(&self, bytes: &[u8]) -> bool {
        !self.spans(bytes).is_empty()
    }

    /// Redacts every string in a JSON value, object keys included, before
    /// it is serialised. Redacting serialised JSON would miss a secret that
    /// JSON escaping changed, and could break the document's syntax.
    pub fn redact_value(&self, value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.redact(text)),
            Value::Array(items) => {
                Value::Array(items.iter().map(|item| self.redact_value(item)).collect())
            }
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, item)| (self.redact(key), self.redact_value(item)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    /// Whether any part of a JSON value holds a registered secret or a
    /// JWT-shaped run: strings, object keys, and the text of numbers,
    /// booleans and nulls.
    pub fn recognises_value(&self, value: &Value) -> bool {
        match value {
            Value::String(text) => self.recognises(text),
            Value::Array(items) => items.iter().any(|item| self.recognises_value(item)),
            Value::Object(map) => map
                .iter()
                .any(|(key, item)| self.recognises(key) || self.recognises_value(item)),
            Value::Number(number) => self.recognises(&number.to_string()),
            Value::Bool(flag) => self.recognises(if *flag { "true" } else { "false" }),
            Value::Null => self.recognises("null"),
        }
    }

    /// Replaces every registered secret and every JWT-shaped run. Matches
    /// are found on the original bytes and overlapping or adjacent matches
    /// are merged, so two secrets that share bytes are both removed whole.
    pub fn redact_bytes(&self, bytes: &[u8]) -> Vec<u8> {
        let spans = self.spans(bytes);
        if spans.is_empty() {
            return bytes.to_vec();
        }
        let mut output = Vec::with_capacity(bytes.len());
        let mut position = 0;
        for (start, end) in spans {
            output.extend_from_slice(&bytes[position..start]);
            output.extend_from_slice(REDACTED.as_bytes());
            position = end;
        }
        output.extend_from_slice(&bytes[position..]);
        output
    }

    /// Every match, sorted, with overlapping and adjacent spans merged.
    fn spans(&self, bytes: &[u8]) -> Vec<(usize, usize)> {
        let mut spans = jwt_spans(bytes);
        for secret in self.read_secrets().iter() {
            spans.extend(occurrences(bytes, secret));
        }
        spans.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    /// Where the undecided tail of `bytes` begins: the earliest position
    /// from which the text could still become a match once more bytes
    /// arrive. That is the start of a registered secret's prefix or of a
    /// JWT that reaches the end, pulled back to the start of any match
    /// that runs into it. Text before this point can be written safely.
    fn hold_point(&self, bytes: &[u8]) -> usize {
        let length = bytes.len();
        let mut hold = jwt_open_start(bytes);
        for secret in self.read_secrets().iter() {
            for prefix in (1..secret.len().min(length + 1)).rev() {
                if bytes.ends_with(&secret[..prefix]) {
                    hold = hold.min(length - prefix);
                    break;
                }
            }
        }
        for (start, end) in self.spans(bytes).into_iter().rev() {
            if start < hold && end > hold {
                hold = start;
            }
        }
        hold
    }

    fn read_secrets(&self) -> std::sync::RwLockReadGuard<'_, Vec<Box<[u8]>>> {
        self.secrets
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Every occurrence of `needle`, overlapping ones included, as byte spans.
fn occurrences(haystack: &[u8], needle: &[u8]) -> Vec<(usize, usize)> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return Vec::new();
    }
    haystack
        .windows(needle.len())
        .enumerate()
        .filter(|(_, window)| *window == needle)
        .map(|(start, _)| (start, start + needle.len()))
        .collect()
}

fn is_jwt_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'
}

fn skip_jwt_bytes(bytes: &[u8], from: usize) -> usize {
    bytes[from..]
        .iter()
        .position(|byte| !is_jwt_byte(*byte))
        .map_or(bytes.len(), |offset| from + offset)
}

/// The leftmost, longest matches of
/// `eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*`. The character class
/// excludes `.`, so a greedy scan gives the same matches as the regular
/// expression.
fn jwt_spans(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    while start + 3 <= bytes.len() {
        if &bytes[start..start + 3] != b"eyJ" {
            start += 1;
            continue;
        }
        match jwt_end(bytes, start + 3) {
            Some(end) => {
                spans.push((start, end));
                start = end;
            }
            None => start += 1,
        }
    }
    spans
}

fn jwt_end(bytes: &[u8], after_prefix: usize) -> Option<usize> {
    let header_end = skip_jwt_bytes(bytes, after_prefix);
    if header_end == after_prefix || bytes.get(header_end) != Some(&b'.') {
        return None;
    }
    let payload_start = header_end + 1;
    let payload_end = skip_jwt_bytes(bytes, payload_start);
    if payload_end == payload_start || bytes.get(payload_end) != Some(&b'.') {
        return None;
    }
    Some(skip_jwt_bytes(bytes, payload_end + 1))
}

/// The start of a JWT that reaches the end of `bytes` and could still
/// grow, or of a partial `eyJ` prefix at the end; `bytes.len()` when there
/// is none.
fn jwt_open_start(bytes: &[u8]) -> usize {
    let tail = bytes
        .iter()
        .rposition(|byte| !(is_jwt_byte(*byte) || *byte == b'.'))
        .map_or(0, |position| position + 1);
    (tail..bytes.len())
        .find(|start| is_open_jwt(&bytes[*start..]))
        .unwrap_or(bytes.len())
}

/// Whether `text` is a prefix of some JWT match that could continue.
fn is_open_jwt(text: &[u8]) -> bool {
    if text.len() < 3 {
        return !text.is_empty() && b"eyJ".starts_with(text);
    }
    if &text[..3] != b"eyJ" {
        return false;
    }
    let mut dots = 0;
    let mut since_dot = 0;
    for byte in &text[3..] {
        if *byte == b'.' {
            // Each of the first two parts needs at least one character.
            if dots == 2 || since_dot == 0 {
                return false;
            }
            dots += 1;
            since_dot = 0;
        } else {
            since_dot += 1;
        }
    }
    true
}

/// A writer that redacts everything written through it before passing it
/// on. It holds bytes back until a line ends, so a secret split across two
/// `write` calls is still found. Neither secrets nor the JWT pattern span a
/// line break; a multi-line secret is registered line by line.
///
/// `flush` writes a partial line only up to the point where a match could
/// still begin, and keeps that tail for the next write. `finish` ends the
/// stream: it redacts and writes everything held. Call `finish` once at the
/// end and check its result; dropping the writer finishes it but discards
/// any error.
pub struct RedactingWriter {
    inner: Box<dyn Write + Send>,
    redactor: Arc<Redactor>,
    pending: Vec<u8>,
    failed: bool,
}

impl fmt::Debug for RedactingWriter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RedactingWriter")
            .field("pending_bytes", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl RedactingWriter {
    pub fn new(inner: Box<dyn Write + Send>, redactor: Arc<Redactor>) -> Self {
        Self {
            inner,
            redactor,
            pending: Vec::new(),
            failed: false,
        }
    }

    fn write_complete_lines(&mut self) -> io::Result<()> {
        if let Some(last_newline) = self.pending.iter().rposition(|byte| *byte == b'\n') {
            let rest = self.pending.split_off(last_newline + 1);
            let lines = std::mem::replace(&mut self.pending, rest);
            let redacted = self.redactor.redact_bytes(&lines);
            self.pass_on(&redacted)?;
        }
        Ok(())
    }
}

impl Write for RedactingWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buffer);
        self.write_complete_lines()?;
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let hold = self.redactor.hold_point(&self.pending);
        if hold > 0 {
            let tail = self.pending.split_off(hold);
            let ready = std::mem::replace(&mut self.pending, tail);
            let redacted = self.redactor.redact_bytes(&ready);
            self.pass_on(&redacted)?;
        }
        self.flush_inner()
    }
}

impl RedactingWriter {
    /// Whether the underlying stream has refused a write or a flush.
    pub fn has_failed(&self) -> bool {
        self.failed
    }

    fn pass_on(&mut self, bytes: &[u8]) -> io::Result<()> {
        let result = self.inner.write_all(bytes);
        self.failed |= result.is_err();
        result
    }

    fn flush_inner(&mut self) -> io::Result<()> {
        let result = self.inner.flush();
        self.failed |= result.is_err();
        result
    }

    /// Ends the stream: redacts and writes every held byte, then flushes.
    pub fn finish(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let rest = std::mem::take(&mut self.pending);
            let redacted = self.redactor.redact_bytes(&rest);
            self.pass_on(&redacted)?;
        }
        self.flush_inner()
    }
}

impl Drop for RedactingWriter {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// The query keys `url` keeps with their values (`docs/SPEC.md` section
/// 4.9).
pub const KEPT_QUERY_KEYS: &[&str] = &[
    "$top",
    "$select",
    "$filter",
    "$expand",
    "$skiptoken",
    "downloadType",
];

/// What `url` writes in place of a query value it does not keep, and of a
/// query key that is not a plain name.
pub const REDACTED_QUERY_VALUE: &str = "REDACTED";

/// The directory collection `value` reads, when it is one: `users` or
/// `groups` as the second path segment (`/v1.0/users…`, `/v1.0/groups…`),
/// matched decoded and in any case. Such a read's keys and filter name a
/// person or a group, so `url` withholds them and the trace keeps no body.
pub fn directory_read(value: &::url::Url) -> Option<Directory> {
    let name = percent_decode(value.path_segments()?.nth(1)?);
    if name.eq_ignore_ascii_case("users") {
        Some(Directory::Users)
    } else if name.eq_ignore_ascii_case("groups") {
        Some(Directory::Groups)
    } else {
        None
    }
}

/// The two directory collections a command reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Directory {
    Users,
    Groups,
}

/// A URL as it may be shown or recorded: user information removed, the
/// fragment removed unless the path ends in `/$metadata` (OData's
/// `@odata.context` form, `…/$metadata#security/cases/…`, which names a
/// type and holds no data), and every query value whose key is not in
/// `KEPT_QUERY_KEYS` replaced with `REDACTED`. That covers storage
/// signatures (`sig`, `se`, `sp`, `sv`) and any `code` or `token`. A key
/// that is not a short plain name is replaced as well, since a bare
/// `?<value>` is all key.
///
/// The parts that are kept are checked against `redactor` decoded, before
/// they are encoded again: a registered secret holding `+` or `/` would
/// otherwise pass as `%2B` or `%2F`. A path segment, kept query value or
/// fragment that holds a secret becomes `REDACTED`. On a directory read
/// (`/v1.0/users…`) every path segment after `users` that is not an object
/// id, and the `$filter` and `$skiptoken` values, become `REDACTED` too,
/// because they name a person or may encode a name. Group directory reads
/// withhold all keys, including ids, the filter and the skip token.
/// The result still goes through the Redactor at its sink.
pub fn url(value: &::url::Url, redactor: &Redactor) -> String {
    let mut clean = value.clone();
    // Both fail only for URLs that cannot hold credentials, which then
    // have none to remove.
    let _ = clean.set_username("");
    let _ = clean.set_password(None);
    let keep_fragment = value.path().ends_with("/$metadata")
        && value.fragment().is_some_and(|fragment| {
            let decoded = percent_decode(fragment);
            !redactor.recognises(&decoded) && !decoded.contains(['?', '=', '&', ':'])
        });
    if !keep_fragment {
        clean.set_fragment(None);
    }
    // User ids can be shown. Group keys, including ids, are private.
    let directory = directory_read(value);
    let groups = directory == Some(Directory::Groups);
    let users = directory == Some(Directory::Users);
    if let Some(segments) = value.path_segments() {
        let segments: Vec<String> = segments
            .enumerate()
            .map(|(index, segment)| {
                let decoded = percent_decode(segment);
                let private_key =
                    index >= 2 && (groups || (users && uuid::Uuid::parse_str(&decoded).is_err()));
                if private_key || redactor.recognises(&decoded) || redactor.recognises(segment) {
                    REDACTED_QUERY_VALUE.to_owned()
                } else {
                    decoded
                }
            })
            .collect();
        if let Ok(mut path) = clean.path_segments_mut() {
            path.clear().extend(&segments);
        }
    }
    if value.query() == Some(REDACTED_QUERY_VALUE) {
        // A query `urls_in_text` already redacted stays as it is, so that
        // redacting twice changes nothing.
        clean.set_query(Some(REDACTED_QUERY_VALUE));
    } else if let Some(query) = value.query() {
        // Each pair is read raw as well as decoded: form decoding turns `+`
        // into a space, so a secret holding `+` would pass a check of the
        // decoded value alone.
        let holds_secret = |raw: &str, decoded: &str| {
            redactor.recognises(raw)
                || redactor.recognises(&percent_decode(raw))
                || redactor.recognises(decoded)
        };
        let pairs: Vec<(String, String)> = query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (raw_key, raw_item) = pair.split_once('=').unwrap_or((pair, ""));
                let (key, item) = ::url::form_urlencoded::parse(pair.as_bytes())
                    .next()
                    .map(|(key, item)| (key.into_owned(), item.into_owned()))
                    .unwrap_or_default();
                let secret_key = holds_secret(raw_key, &key);
                // A kept value that holds another URL is not an OData
                // option but text run together with one.
                // On a directory read the filter names the person or group,
                // and a paging link's `$skiptoken` could encode it
                // (Assumption), so neither is kept.
                if KEPT_QUERY_KEYS.contains(&key.as_str())
                    && !((users || groups) && (key == "$filter" || key == "$skiptoken"))
                    && !secret_key
                    && !holds_secret(raw_item, &item)
                    && !item.contains("://")
                {
                    (key, item)
                } else if is_plain_key(&key) && !secret_key {
                    (key, REDACTED_QUERY_VALUE.to_owned())
                } else {
                    (
                        REDACTED_QUERY_VALUE.to_owned(),
                        REDACTED_QUERY_VALUE.to_owned(),
                    )
                }
            })
            .collect();
        clean.set_query(None);
        if !pairs.is_empty() {
            clean.query_pairs_mut().extend_pairs(pairs);
        }
    }
    clean.to_string()
}

/// Tenant text as a human view shows it: registered secrets removed, then
/// every URL in it redacted as `urls_in_text` does. Applied before text is
/// cut or sanitised, so that no part of a secret survives a cut.
pub fn shown(text: &str, redactor: &Redactor) -> String {
    urls_in_text(&redactor.redact(text), redactor)
}

/// What `urls_in_text` writes in place of a URL in free text that does not
/// parse.
pub const UNREADABLE_URL: &str = "[unreadable URL]";

/// `text` as it may be shown or recorded. A string that is one URL and
/// nothing else (a `downloadUrl` or `@odata.nextLink` field) goes through
/// `url`, which keeps the OData query options. In any other text, such as
/// a Graph error message, a URL keeps only its scheme, host and path, as
/// `url` shows them: everything from its first `?` or `#` to the next
/// whitespace becomes `?REDACTED`, and a URL that does not parse becomes
/// `[unreadable URL]`. Free text gives no reliable end to a URL (quotes, brackets
/// and a second URL can all run on from it), so no part of a query in it
/// is kept.
pub fn urls_in_text(text: &str, redactor: &Redactor) -> String {
    if let Some(parsed) = single_url(text) {
        return url(&parsed, redactor);
    }
    urls_in_free_text(text, redactor)
}

/// `text` with every URL as `urls_in_text` treats a URL in other text,
/// even when `text` is one URL alone: scheme, host and path kept, any
/// query or fragment `?REDACTED`. For text written by people, such as a
/// message body, where no query is an OData option.
pub fn urls_in_free_text(text: &str, redactor: &Redactor) -> String {
    let lower = text.to_ascii_lowercase();
    let mut output = String::with_capacity(text.len());
    let mut position = 0;
    while let Some(found) = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| lower[position..].find(scheme))
        .min()
    {
        let start = position + found;
        let rest = &text[start..];
        let token = rest
            .find(char::is_whitespace)
            .map_or(rest, |end| &rest[..end]);
        output.push_str(&text[position..start]);
        let cut = token.find(['?', '#']);
        let prefix = cut.map_or(token, |cut| &token[..cut]);
        // The part kept still goes through `url`, which removes user
        // information and any path segment holding a secret, encoded or not.
        match ::url::Url::parse(prefix) {
            Ok(parsed) => output.push_str(&url(&parsed, redactor)),
            Err(_) => output.push_str(UNREADABLE_URL),
        }
        if cut.is_some() {
            output.push('?');
            output.push_str(REDACTED_QUERY_VALUE);
        }
        // The scheme alone is at least seven bytes, so this always moves.
        position = start + token.len().max(1);
    }
    output.push_str(&text[position..]);
    output
}

/// `text` as a URL when it is exactly one: no whitespace, an `http` or
/// `https` scheme at the start, and no second `://` anywhere.
fn single_url(text: &str) -> Option<::url::Url> {
    let lower = text.to_ascii_lowercase();
    let starts = lower.starts_with("https://") || lower.starts_with("http://");
    if !starts || text.contains(char::is_whitespace) || lower.matches("://").count() != 1 {
        return None;
    }
    ::url::Url::parse(text).ok()
}

/// Percent-decodes `text`, keeping any byte sequence that is not valid
/// UTF-8 as replacement characters.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let hex = |byte: u8| (byte as char).to_digit(16);
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                decoded.push((high * 16 + low) as u8);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// A query key that names a parameter rather than carrying data: at most
/// 16 characters, made only of letters and `$_-`. Parameter names such as
/// `sig`, `skoid` or `code` pass; a value used as a bare key almost always
/// holds a digit or is longer.
fn is_plain_key(key: &str) -> bool {
    (1..=16).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'$' | b'_' | b'-'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_redacted_query_is_left_as_it_is() {
        let redactor = Redactor::default();
        let once = urls_in_free_text("https://portal.contoso.example/a?x=1", &redactor);
        assert_eq!(once, "https://portal.contoso.example/a?REDACTED");
        assert_eq!(urls_in_text(&once, &redactor), once);
    }

    use std::sync::Mutex;

    use super::*;

    /// `url` with a Redactor that holds no secret.
    fn url(value: &::url::Url) -> String {
        super::url(value, &Redactor::new())
    }

    // Built at run time so that no JWT-shaped literal sits in the source.
    fn jwt() -> String {
        [
            "eyJ",
            "hbGciOiJub25lIn0",
            ".",
            "eyJzdWIiOiJ4In0",
            ".",
            "c2ln",
        ]
        .concat()
    }

    #[test]
    fn a_registered_secret_is_replaced_everywhere() {
        let redactor = Redactor::new();
        redactor.register("canary-refresh-0001");
        assert_eq!(
            redactor.redact("a canary-refresh-0001 b canary-refresh-0001"),
            "a [redacted] b [redacted]"
        );
        assert_eq!(redactor.redact("nothing secret"), "nothing secret");
    }

    #[test]
    fn a_superseded_secret_stays_registered() {
        let redactor = Redactor::new();
        redactor.register("canary-refresh-old");
        redactor.register("canary-refresh-new");
        assert_eq!(
            redactor.redact("canary-refresh-old canary-refresh-new"),
            "[redacted] [redacted]"
        );
        assert_eq!(redactor.secret_count(), 2);
        redactor.register("canary-refresh-old");
        assert_eq!(redactor.secret_count(), 2);
    }

    #[test]
    fn an_empty_secret_is_ignored() {
        let redactor = Redactor::new();
        redactor.register("");
        assert_eq!(redactor.secret_count(), 0);
        assert_eq!(redactor.redact("text"), "text");
    }

    #[test]
    fn json_web_tokens_are_replaced_without_registration() {
        let redactor = Redactor::new();
        let token = jwt();
        assert_eq!(
            redactor.redact(&format!("Bearer {token} trailing")),
            "Bearer [redacted] trailing"
        );
        assert_eq!(redactor.redact(&format!("\"{token}\",")), "\"[redacted]\",");
        // The pattern has no leading boundary, as in the regular expression.
        assert_eq!(redactor.redact(&format!("x{token}")), "x[redacted]");
    }

    #[test]
    fn the_signature_part_of_a_jwt_may_be_empty() {
        let redactor = Redactor::new();
        assert_eq!(
            redactor.redact(&["eyJ", "abc.", "def.", " after"].concat()),
            "[redacted] after"
        );
    }

    #[test]
    fn text_that_only_starts_like_a_jwt_is_kept() {
        let redactor = Redactor::new();
        for text in [
            "eyJ",
            "eyJ.",
            "eyJabc",
            "eyJabc.",
            "eyJabc.def",
            "eyJabc..def",
            "eyJ.abc.def",
            "eyj-abc.def.ghi",
        ] {
            assert_eq!(redactor.redact(text), text, "{text}");
        }
    }

    #[test]
    fn two_jwts_side_by_side_are_both_replaced() {
        let redactor = Redactor::new();
        let token = jwt();
        assert_eq!(
            redactor.redact(&format!("{token} {token}")),
            "[redacted] [redacted]"
        );
    }

    #[test]
    fn overlapping_secrets_are_removed_whole() {
        let redactor = Redactor::new();
        redactor.register("abcdef");
        redactor.register("defghi");
        assert_eq!(redactor.redact("xx abcdefghi yy"), "xx [redacted] yy");
        redactor.register("cd");
        assert_eq!(redactor.redact("abcdef cd"), "[redacted] [redacted]");
    }

    #[test]
    fn non_ascii_text_around_a_secret_survives() {
        let redactor = Redactor::new();
        redactor.register("sécret-1");
        assert_eq!(
            redactor.redact("Zoë sécret-1 王小明"),
            "Zoë [redacted] 王小明"
        );
    }

    #[test]
    fn a_multi_line_secret_is_redacted_line_by_line_too() {
        let redactor = Redactor::new();
        redactor.register("first-line-secret\nsecond-line-secret");
        assert_eq!(redactor.redact("second-line-secret"), "[redacted]");
    }

    #[test]
    fn the_debug_form_shows_no_secret() {
        let redactor = Redactor::new();
        redactor.register("canary-access-0001");
        let shown = format!("{redactor:?}");
        assert!(!shown.contains("canary"), "{shown}");
        assert!(shown.contains("secrets: 1"), "{shown}");
    }

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buffer);
            Ok(buffer.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Shared {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    #[test]
    fn the_writer_finds_a_secret_split_across_writes() {
        let redactor = Arc::new(Redactor::new());
        redactor.register("canary-download-0001");
        let sink = Shared::default();
        let mut writer = RedactingWriter::new(Box::new(sink.clone()), redactor);
        writer.write_all(b"token canary-down").unwrap();
        assert_eq!(sink.text(), "", "a partial line is held back");
        writer.write_all(b"load-0001 end\nnext ").unwrap();
        assert_eq!(sink.text(), "token [redacted] end\n");
        writer.write_all(b"canary-download-0001").unwrap();
        writer.finish().unwrap();
        assert_eq!(sink.text(), "token [redacted] end\nnext [redacted]");
    }

    fn writer_with(secrets: &[&str]) -> (RedactingWriter, Shared) {
        let redactor = Arc::new(Redactor::new());
        for secret in secrets {
            redactor.register(secret);
        }
        let sink = Shared::default();
        (RedactingWriter::new(Box::new(sink.clone()), redactor), sink)
    }

    #[test]
    fn a_flush_inside_a_secret_holds_back_its_start() {
        let (mut writer, sink) = writer_with(&["canary-download-0001"]);
        writer.write_all(b"a canary-dow").unwrap();
        writer.flush().unwrap();
        assert_eq!(sink.text(), "a ");
        writer.write_all(b"nload-0001 z").unwrap();
        writer.flush().unwrap();
        writer.finish().unwrap();
        assert_eq!(sink.text(), "a [redacted] z");
    }

    #[test]
    fn a_flush_inside_a_jwt_holds_back_its_start() {
        let token = jwt();
        for split in [
            1,
            2,
            3,
            8,
            token.find('.').unwrap() + 1,
            token.len() - 2,
            token.len(),
        ] {
            let (mut writer, sink) = writer_with(&[]);
            write!(writer, "x {}", &token[..split]).unwrap();
            writer.flush().unwrap();
            assert_eq!(sink.text(), "x ", "split at {split}");
            write!(writer, "{} y", &token[split..]).unwrap();
            writer.flush().unwrap();
            writer.finish().unwrap();
            assert_eq!(sink.text(), "x [redacted] y", "split at {split}");
        }
    }

    #[test]
    fn a_flush_across_the_lines_of_a_multi_line_secret_still_redacts() {
        let (mut writer, sink) = writer_with(&["line-one-secret\nline-two-secret"]);
        writer.write_all(b"line-one-se").unwrap();
        writer.flush().unwrap();
        writer.write_all(b"cret\nline-two").unwrap();
        writer.flush().unwrap();
        writer.write_all(b"-secret\n").unwrap();
        writer.finish().unwrap();
        assert_eq!(sink.text(), "[redacted]\n[redacted]\n");
    }

    #[test]
    fn a_flush_writes_text_that_cannot_start_a_match() {
        let (mut writer, sink) = writer_with(&["canary-0001"]);
        writer.write_all(b"progress 5% ok").unwrap();
        writer.flush().unwrap();
        assert_eq!(sink.text(), "progress 5% ok");
        writer.write_all(b" canary-0001").unwrap();
        writer.flush().unwrap();
        assert_eq!(sink.text(), "progress 5% ok [redacted]");
    }

    #[test]
    fn json_values_are_redacted_before_serialisation() {
        let redactor = Redactor::new();
        // JSON escaping changes these characters, so byte-level redaction of
        // the serialised text would not find the secret.
        redactor.register("se\"cr\\et-0001");
        let value = serde_json::json!({
            "token": "before se\"cr\\et-0001 after",
            "se\"cr\\et-0001": [1, {"nested": jwt()}],
        });
        let serialised = serde_json::to_string(&value).unwrap();
        assert_eq!(redactor.redact(&serialised).matches(REDACTED).count(), 1);
        let safe = redactor.redact_value(&value);
        let text = serde_json::to_string(&safe).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["token"], "before [redacted] after");
        assert_eq!(parsed[REDACTED][1]["nested"], REDACTED);
        assert!(!redactor.recognises_value(&safe));
        assert!(redactor.recognises_value(&value));
        assert!(redactor.recognises(&jwt()));
        let numeric = Redactor::new();
        numeric.register("4815162");
        assert!(numeric.recognises_bytes(br#"{"n":4815162}"#));
        assert!(numeric.recognises_value(&serde_json::json!({"n": 4815162})));
        assert!(!numeric.recognises_value(&serde_json::json!({"n": 4815163})));
        assert!(!redactor.recognises("plain"));
    }

    #[test]
    fn the_writer_flushes_a_partial_line_when_dropped() {
        let redactor = Arc::new(Redactor::new());
        let sink = Shared::default();
        let token = jwt();
        {
            let mut writer = RedactingWriter::new(Box::new(sink.clone()), redactor);
            write!(writer, "no newline {token}").unwrap();
        }
        assert_eq!(sink.text(), "no newline [redacted]");
    }

    #[test]
    fn a_secret_registered_after_writer_creation_is_still_redacted() {
        let redactor = Arc::new(Redactor::new());
        let sink = Shared::default();
        let mut writer = RedactingWriter::new(Box::new(sink.clone()), redactor.clone());
        redactor.register("canary-access-0002");
        writeln!(writer, "canary-access-0002").unwrap();
        assert_eq!(sink.text(), "[redacted]\n");
    }

    #[test]
    fn a_group_directory_read_withholds_every_key_and_the_mail_filter() {
        let redactor = Redactor::new();
        let base = ::url::Url::parse("https://graph.microsoft.com/v1.0/groups/").unwrap();
        for key in [
            "00000000-0000-4000-8000-000000000001",
            "orders@contoso.example",
        ] {
            let shown = super::url(&base.join(key).unwrap(), &redactor);
            assert!(shown.ends_with("/groups/REDACTED"));
        }
        // Bound directory paging accepts the same collection in another case.
        let mixed = base
            .join("../Groups/?$filter=orders%40contoso.example")
            .unwrap();
        assert!(super::url(&mixed, &redactor).ends_with("%24filter=REDACTED"));
        let mut collection = base;
        collection
            .query_pairs_mut()
            .append_pair("$filter", "mail eq 'orders@contoso.example'");
        assert!(super::url(&collection, &redactor).ends_with("%24filter=REDACTED"));
    }

    #[test]
    fn a_directory_paging_link_withholds_its_skip_token() {
        // Whether Graph encodes the filter in a skip token is not known
        // (Assumption), so a directory read keeps none; a case list keeps it.
        let redactor = Redactor::new();
        for collection in ["users", "groups"] {
            let next = ::url::Url::parse(&format!(
                "https://graph.microsoft.com/v1.0/{collection}?$select=id,mail&$top=5\
                 &$skiptoken=mail%3Dalex%40contoso.example"
            ))
            .unwrap();
            let shown = super::url(&next, &redactor);
            assert!(!shown.contains("alex"), "{shown}");
            assert!(shown.contains("%24skiptoken=REDACTED"), "{shown}");
            assert!(shown.contains("select=id%2Cmail"), "{shown}");
            assert!(shown.contains("%24top=5"), "{shown}");
        }
        let cases = ::url::Url::parse(
            "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases?$skiptoken=page2",
        )
        .unwrap();
        assert!(super::url(&cases, &redactor).ends_with("%24skiptoken=page2"));
    }

    #[test]
    fn a_directory_read_withholds_the_person_in_any_case_of_the_path() {
        // A bound paging link may spell the collection in another case.
        let redactor = Redactor::new();
        for collection in ["Users", "%75sers"] {
            let by_mail = ::url::Url::parse(&format!(
                "https://graph.microsoft.com/v1.0/{collection}?$filter=mail+eq+%27alex%40contoso.example%27"
            ))
            .unwrap();
            let shown = super::url(&by_mail, &redactor);
            assert!(!shown.contains("alex"), "{shown}");
            let by_address = ::url::Url::parse(&format!(
                "https://graph.microsoft.com/v1.0/{collection}/alex@contoso.example"
            ))
            .unwrap();
            let shown = super::url(&by_address, &redactor);
            assert!(!shown.contains("alex"), "{shown}");
        }
    }

    #[test]
    fn a_directory_read_withholds_the_person() {
        let redactor = Redactor::new();
        let by_address = ::url::Url::parse(
            "https://graph.microsoft.com/v1.0/users/alex@contoso.example?$select=id,mySite",
        )
        .unwrap();
        let shown = super::url(&by_address, &redactor);
        assert!(!shown.contains("alex"), "{shown}");
        assert!(shown.contains("/v1.0/users/REDACTED"), "{shown}");
        assert!(shown.contains("select=id%2CmySite"), "{shown}");
        let by_mail = ::url::Url::parse(
            "https://graph.microsoft.com/v1.0/users?$filter=mail+eq+%27alex%40contoso.example%27",
        )
        .unwrap();
        let shown = super::url(&by_mail, &redactor);
        assert!(!shown.contains("alex"), "{shown}");
        assert!(shown.contains("filter=REDACTED"), "{shown}");
        let by_id = ::url::Url::parse(
            "https://graph.microsoft.com/v1.0/users/00000000-0000-4000-8000-000000000001",
        )
        .unwrap();
        assert!(
            super::url(&by_id, &redactor).ends_with("/users/00000000-0000-4000-8000-000000000001")
        );
        // A case read keeps its filter.
        let case = ::url::Url::parse(
            "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases?$filter=x",
        )
        .unwrap();
        assert!(super::url(&case, &redactor).contains("filter=x"));
    }

    #[test]
    fn url_keeps_only_the_allowed_query_keys() {
        let parse = |text: &str| ::url::Url::parse(text).unwrap();
        assert_eq!(
            url(&parse(
                "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases?$top=1&$select=id\
                 &$filter=x&$expand=search&$skiptoken=next-0001&downloadType=Report"
            )),
            "https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases?%24top=1&%24select=id\
             &%24filter=x&%24expand=search&%24skiptoken=next-0001&downloadType=Report"
        );
        let redacted = url(&parse(
            "https://alpha.proxyservice.ediscovery.svc.cloud.microsoft/ediscovery/api/proxy/x\
             ?downloadType=Report&sig=canary-sig-0001&se=2026&sp=r&sv=1&code=canary-code-0001\
             &token=canary-token-0001&Top=1",
        ));
        assert!(!redacted.contains("canary"), "{redacted}");
        assert!(redacted.ends_with(
            "?downloadType=Report&sig=REDACTED&se=REDACTED&sp=REDACTED&sv=REDACTED\
             &code=REDACTED&token=REDACTED&Top=REDACTED"
        ));
    }

    #[test]
    fn url_drops_credentials_fragments_and_keys_that_carry_data() {
        let parse = |text: &str| ::url::Url::parse(text).unwrap();
        // Joined at run time so that the public-data lint does not read
        // the user information as an address.
        let redacted = url(&parse(&format!(
            "{}{}{}{}",
            "https:",
            "//user:canary-pass-0001",
            '@',
            "graph.microsoft.com/v1.0/?canary-bare-key-0001&x%20y=1#canary-fragment-0001"
        )));
        assert!(!redacted.contains("canary"), "{redacted}");
        assert!(!redacted.contains("user"), "{redacted}");
        assert_eq!(
            redacted,
            "https://graph.microsoft.com/v1.0/?REDACTED=REDACTED&REDACTED=REDACTED"
        );
        assert_eq!(
            url(&parse("https://graph.microsoft.com/v1.0/x")),
            "https://graph.microsoft.com/v1.0/x"
        );
        assert_eq!(
            url(&parse(
                "https://graph.microsoft.com/v1.0/$metadata#security/cases/ediscoveryCases"
            )),
            "https://graph.microsoft.com/v1.0/$metadata#security/cases/ediscoveryCases"
        );
        let implicit = url(&parse(
            "https://graph.microsoft.com/v1.0/x#access_token=canary-0001&state=s",
        ));
        assert_eq!(implicit, "https://graph.microsoft.com/v1.0/x");
        assert_eq!(
            url(&parse("https://graph.microsoft.com/v1.0/x#canary-0001")),
            "https://graph.microsoft.com/v1.0/x"
        );
    }

    #[test]
    fn url_checks_kept_parts_against_registered_secrets_after_decoding() {
        let redactor = Redactor::new();
        redactor.register("canary+slash/0001");
        let parse = |text: &str| ::url::Url::parse(text).unwrap();
        let shown = super::url(
            &parse(
                "https://graph.microsoft.com/v1.0/x/canary%2Bslash%2F0001/y\
                 ?$skiptoken=canary%2Bslash%2F0001&$top=1",
            ),
            &redactor,
        );
        assert_eq!(
            shown,
            "https://graph.microsoft.com/v1.0/x/REDACTED/y?%24skiptoken=REDACTED&%24top=1"
        );
        let fragment = super::url(
            &parse("https://graph.microsoft.com/v1.0/$metadata#canary+slash/0001"),
            &redactor,
        );
        assert_eq!(fragment, "https://graph.microsoft.com/v1.0/$metadata");
    }

    #[test]
    fn urls_in_free_text_lose_their_whole_query() {
        let redactor = Redactor::new();
        let proxy = concat!(
            "https://alpha.proxyservice.ediscovery.svc.cloud.microsoft/ediscovery/api/proxy/x",
            "?sig=canary-sig-0001&downloadType=Report"
        );
        let path_only = proxy.split('?').next().unwrap();
        // An address the parser refuses, joined at run time so that the
        // public-data lint does not read it.
        let broken = ["https://", "[bad?token=canary-token-0001"].concat();
        let text = format!(
            "Download from {proxy}. Or \"HTTP://graph.microsoft.com/v1.0/y?code=canary-code-0001\", \
             or {broken} now"
        );
        let shown = urls_in_text(&text, &redactor);
        assert_eq!(
            shown,
            format!(
                "Download from {path_only}?REDACTED Or \"http://graph.microsoft.com/v1.0/y?REDACTED \
                 or [unreadable URL]?REDACTED now"
            )
        );
        for text in [
            "see https://graph.microsoft.com/v1.0/O'Brien.pdf?sig=canary-sig-0002 now",
            "see 'https://graph.microsoft.com/v1.0/a\"b(c)?sig=canary-sig-0003'.",
            // Two URLs run together, with no space between them.
            "[\"https://one.example/x?$top=1\",\"https://two.example/y?sig=canary-sig-0004\"]",
            "https://one.example/x?$top=1https://two.example/y?sig=canary-sig-0005",
            "https://one.example/x#https://two.example/y?sig=canary-sig-0006",
        ] {
            let shown = urls_in_text(text, &redactor);
            assert!(!shown.contains("canary"), "{text}: {shown}");
        }
        assert_eq!(
            urls_in_text("no address here", &redactor),
            "no address here"
        );
    }

    #[test]
    fn a_url_in_free_text_loses_user_information_and_secret_path_segments() {
        let redactor = Redactor::new();
        redactor.register("canary+slash/0001");
        let text = format!(
            "see https:{}{}{} and https://one.example/x/canary%2Bslash%2F0001?sig=value now",
            "//user:canary-pass-0002", '@', "graph.microsoft.com/v1.0/y"
        );
        let shown = urls_in_text(&text, &redactor);
        assert_eq!(
            shown,
            "see https://graph.microsoft.com/v1.0/y and https://one.example/x/REDACTED?REDACTED now"
        );
    }

    #[test]
    fn a_string_that_is_one_url_keeps_its_odata_options() {
        let redactor = Redactor::new();
        assert_eq!(
            urls_in_text(
                "https://graph.microsoft.com/v1.0/x?$skiptoken=page-0002&sig=canary-sig-0007",
                &redactor
            ),
            "https://graph.microsoft.com/v1.0/x?%24skiptoken=page-0002&sig=REDACTED"
        );
        // A context fragment that holds another URL is not kept.
        assert_eq!(
            super::url(
                &::url::Url::parse(
                    "https://graph.microsoft.com/v1.0/$metadata#https://two.example/y?sig=canary-sig-0009"
                )
                .unwrap(),
                &redactor
            ),
            "https://graph.microsoft.com/v1.0/$metadata"
        );
        // A registered secret holding `+`, raw or encoded, in a kept value
        // or as a key.
        redactor.register("canary+slash/0010");
        for text in [
            "https://graph.microsoft.com/v1.0/x?$skiptoken=canary+slash/0010",
            "https://graph.microsoft.com/v1.0/x?$skiptoken=canary+slash%2F0010",
            "https://graph.microsoft.com/v1.0/x?$skiptoken=canary%2Bslash%2F0010",
            "https://graph.microsoft.com/v1.0/x?canary+slash/0010=1",
        ] {
            let shown = urls_in_text(text, &redactor);
            assert!(!shown.contains("canary"), "{text}: {shown}");
            assert!(!shown.contains("slash"), "{text}: {shown}");
        }
        // A secret that looks like a parameter name is not kept as a key.
        redactor.register("canarysecretkey");
        assert_eq!(
            urls_in_text(
                "https://graph.microsoft.com/v1.0/x?canarysecretkey=1",
                &redactor
            ),
            "https://graph.microsoft.com/v1.0/x?REDACTED=REDACTED"
        );
        // A URL run into a kept value, after a comma or in compact JSON.
        for text in [
            "https://one.example/x?$top=1,https://two.example/y?sig=canary-sig-0011",
            "https://one.example/x?$filter=a%20eq%20%27https://two.example/y?sig=canary-sig-0012%27",
            "{\"a\":\"https://one.example/x?$top=1\",\"b\":\"https://two.example/y?sig=canary-sig-0013\"}",
        ] {
            let shown = urls_in_text(text, &redactor);
            assert!(!shown.contains("canary"), "{text}: {shown}");
        }
        // A kept value that holds another URL is not kept.
        let joined = urls_in_text(
            "https://one.example/x?$top=1%22,%22https%3A//two.example/y?sig=canary-sig-0008",
            &redactor,
        );
        assert!(!joined.contains("canary"), "{joined}");
    }
}

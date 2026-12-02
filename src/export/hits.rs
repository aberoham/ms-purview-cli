//! Local hit marking for `export read` (`docs/SPEC.md` section 4.11,
//! "Marking local matches"): the terms of `--match` and `--match-query`,
//! and whether an item's own text holds any of them.
//!
//! A local match is evidence that an item holds a term; a miss is not
//! evidence that Purview did not match it, since Purview also reads
//! attachments, images and metadata the item's text does not show. So a
//! miss is `notMatched` only when nothing was left unread and the query
//! could not have matched the item without a term; otherwise `unchecked`.

use std::collections::VecDeque;

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

use crate::error::{PurviewError, Result};
use crate::kql::lexer::{is_hidden, web_url_at, Restriction};
use crate::kql::parser::{parse, Leaf, LeafKind, Node};

/// One term: its words, folded, and whether the last is a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    /// As `matchedTerms` shows it: the term as given, without KQL's quotes
    /// or `subject:`, keeping a trailing `*`.
    shown: String,
    words: Vec<String>,
    prefix: bool,
}

/// The terms to look for, and whether a miss can be decided locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matcher {
    terms: Vec<Term>,
    /// False when the query could match an item that holds none of its
    /// terms (`orders-api OR participants:…`, `orders-api OR NOT x`): a
    /// miss is then `unchecked`.
    decidable: bool,
}

/// Why a record is `unchecked`, for the summary's counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Unchecked {
    /// The item, or its text, could not be read.
    NoText,
    /// The text does not match, and the item has attachments, which are
    /// not read.
    Attachments,
    /// The text does not match, and the query could match without a term.
    Query,
}

/// An item's mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mark {
    /// The terms found, as shown, in the order of the matcher's terms.
    Matched(Vec<String>),
    NotMatched,
    Unchecked(Unchecked),
}

impl Mark {
    /// The record's `localMatch`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Matched(_) => "matched",
            Self::NotMatched => "notMatched",
            Self::Unchecked(_) => "unchecked",
        }
    }
}

/// Which of a repeated flag's values is meant, without repeating it.
fn ordinal(index: usize, count: usize) -> String {
    if count == 1 {
        String::new()
    } else {
        format!(" (value {} of {count})", index + 1)
    }
}

/// `text` decomposed (Unicode NFD), so that a precomposed letter and the
/// same letter with a combining mark read the same, then lower case and
/// without accents, as the guard reads words.
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.nfd().flat_map(char::to_lowercase) {
        match character {
            // Every combining mark, in any script (Hebrew points among
            // them), not only the Latin ones the guard drops.
            mark if is_combining_mark(mark) => {}
            // Final sigma, which lower-casing keeps apart from sigma.
            'ς' => out.push('σ'),
            // Letters with a stroke, which NFD leaves whole.
            'ł' => out.push('l'),
            'đ' => out.push('d'),
            'ħ' => out.push('h'),
            'ı' => out.push('i'),
            other => crate::kql::classify::push_plain(other, &mut out),
        }
    }
    out
}

/// The words of folded text: split at every character that is not a
/// letter or a digit.
fn split(folded: &str) -> impl Iterator<Item = &str> {
    folded
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// The words of `text`, folded.
pub fn words(text: &str) -> Vec<String> {
    split(&fold(text)).map(str::to_owned).collect()
}

impl Term {
    /// `text` as a term: a trailing `*` makes its last word a prefix.
    /// `None` when it holds no letter or digit.
    fn new(text: &str) -> Option<Self> {
        let (body, prefix) = match text.strip_suffix('*') {
            Some(body) => (body, true),
            None => (text, false),
        };
        let words = words(body);
        if words.is_empty() {
            return None;
        }
        Some(Self {
            shown: text.to_owned(),
            words,
            prefix,
        })
    }

    /// Whether the last words read, `recent`, end with this term's words.
    fn ends(&self, recent: &VecDeque<&str>) -> bool {
        let count = self.words.len();
        let Some(start) = recent.len().checked_sub(count) else {
            return false;
        };
        self.words.iter().enumerate().all(|(at, word)| {
            let have = recent[start + at];
            if self.prefix && at == count - 1 {
                have.starts_with(word.as_str())
            } else {
                have == word
            }
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.words == other.words && self.prefix == other.prefix
    }
}

impl Matcher {
    /// The matcher for `--match` values and a `--match-query`, or `None`
    /// when neither is given. Every refusal names the flag, never the value.
    pub fn new(matches: &[String], query: Option<&str>) -> Result<Option<Self>> {
        if matches.is_empty() && query.is_none() {
            return Ok(None);
        }
        let mut terms: Vec<Term> = Vec::new();
        let count = matches.len();
        for (index, value) in matches.iter().enumerate() {
            let term = match_term(value, index, count)?;
            if !terms.iter().any(|seen| seen.same(&term)) {
                terms.push(term);
            }
        }
        let mut decidable = true;
        if let Some(query) = query {
            let (found, query_decidable) = query_terms(query)?;
            decidable = query_decidable;
            for term in found {
                if !terms.iter().any(|seen| seen.same(&term)) {
                    terms.push(term);
                }
            }
        }
        Ok(Some(Self { terms, decidable }))
    }

    /// Whether a miss can be decided from the item's text.
    pub fn decidable(&self) -> bool {
        self.decidable
    }

    /// The terms found in any of `fields`, each matched on its own so that
    /// a phrase never runs from one field into the next, as shown.
    ///
    /// Words are read one at a time, keeping only as many as the longest
    /// term has, so that a long body costs one folded copy and no more.
    pub fn found<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        let mut found = vec![false; self.terms.len()];
        let longest = self.terms.iter().map(|term| term.words.len()).max();
        let longest = longest.unwrap_or(1);
        for field in fields {
            if found.iter().all(|found| *found) {
                break;
            }
            let folded = fold(field);
            let mut recent = VecDeque::with_capacity(longest);
            for word in split(&folded) {
                if recent.len() == longest {
                    recent.pop_front();
                }
                recent.push_back(word);
                for (term, found) in self.terms.iter().zip(found.iter_mut()) {
                    if !*found && term.ends(&recent) {
                        *found = true;
                    }
                }
            }
        }
        self.terms
            .iter()
            .zip(found)
            .filter(|(_, found)| *found)
            .map(|(term, _)| term.shown.clone())
            .collect()
    }
}

/// One `--match` value, checked as `search create --term` checks a term,
/// but with a trailing `*` allowed.
fn match_term(value: &str, index: usize, count: usize) -> Result<Term> {
    let which = ordinal(index, count);
    // Checked before trimming, which would remove a control character at
    // either end.
    if value
        .chars()
        .any(|character| character.is_control() || is_hidden(character))
    {
        return Err(PurviewError::message(format!(
            "--match{which} contains a control or invisible character, such as a tab or a \
             zero-width space"
        )));
    }
    let value = value.trim();
    if value.is_empty() {
        return Err(PurviewError::message(format!(
            "--match was given an empty value{which}"
        )));
    }
    if web_url_at(value).is_some() {
        return Err(PurviewError::message(format!(
            "--match{which} contains a web address (an http or https link); match its host \
             name or path without the scheme"
        )));
    }
    let stars = value.matches('*').count();
    if stars > 1 || (stars == 1 && !value.ends_with('*')) {
        return Err(PurviewError::message(format!(
            "--match{which} has a * that is not its last character; a * may only end a term"
        )));
    }
    // Folded first, so that a combining mark before the `*` is not taken
    // for the character it follows.
    if value.strip_suffix('*').is_some_and(|body| {
        fold(body)
            .chars()
            .last()
            .is_none_or(|last| !last.is_alphanumeric())
    }) {
        return Err(PurviewError::message(format!(
            "--match{which} has a * that does not follow a letter or digit"
        )));
    }
    Term::new(value).ok_or_else(|| {
        PurviewError::message(format!(
            "--match{which} holds no letter or digit, so it can match no word"
        ))
    })
}

/// The words and phrases of a query that are not negated, in the order
/// the query writes them, with the values of `subject:`; and whether every
/// item the query matches must hold one of them.
fn query_terms(query: &str) -> Result<(Vec<Term>, bool)> {
    if query.trim().is_empty() {
        return Err(PurviewError::message(
            "--match-query was given an empty value",
        ));
    }
    let node = parse(query).map_err(|error| {
        // One refused construct reads as it did; several are numbered,
        // each with its column, as the guard's own error lists them.
        let places = if error.others.is_empty() {
            format!("at column {}: {}", error.column, error.reason)
        } else {
            let listed = std::iter::once((error.column, error.reason))
                .chain(error.others)
                .enumerate()
                .map(|(index, (column, reason))| {
                    format!("({}) column {column}: {reason}", index + 1)
                })
                .collect::<Vec<_>>();
            format!(
                "in {} places{}: {}",
                listed.len() + error.unlisted,
                if error.unlisted > 0 {
                    ", of which the first are listed"
                } else {
                    ""
                },
                listed.join("; ")
            )
            )
        };
        PurviewError::message(format!(
            "--match-query could not be read as KQL {places}; the guard's parser reads \
             a subset of KQL, so give the query's terms with --match instead"
        ))
    })?;
    let mut terms = Vec::new();
    collect(&node, false, &mut terms);
    if terms.is_empty() {
        return Err(PurviewError::message(
            "--match-query has no word, phrase or subject: value outside NOT to look for; \
             give terms with --match",
        ));
    }
    Ok((terms, needs_term(&node, false)))
}

/// The term a leaf looks for, if it is a word, a phrase or `subject:`.
fn leaf_text(leaf: &Leaf) -> Option<&str> {
    match &leaf.kind {
        LeafKind::Word(word) => Some(word),
        LeafKind::Phrase(phrase) => Some(phrase),
        LeafKind::Restriction(Restriction::Subject { value, .. }) => Some(value),
        LeafKind::Restriction(_) => None,
    }
}

/// The terms of the leaves `node` holds that are not negated (an even
/// number of NOTs above them), left to right.
fn collect(node: &Node, negated: bool, terms: &mut Vec<Term>) {
    match node {
        Node::Leaf(leaf) => {
            if !negated {
                if let Some(term) = leaf_text(leaf).and_then(Term::new) {
                    if !terms.iter().any(|seen| seen.same(&term)) {
                        terms.push(term);
                    }
                }
            }
        }
        Node::Not { inner, .. } => collect(inner, !negated, terms),
        Node::Group { inner, .. } => collect(inner, negated, terms),
        Node::And(children) | Node::Or(children) => {
            for child in children {
                collect(child, negated, terms);
            }
        }
    }
}

/// Whether every item `node` matches holds one of its terms that are not
/// negated: each branch of an OR needs one, and one in any part of an AND
/// is enough. A NOT flips the polarity and swaps AND and OR (De Morgan),
/// as the guard's `every_match` does for restrictions.
fn needs_term(node: &Node, negated: bool) -> bool {
    match node {
        Node::Leaf(leaf) => !negated && leaf_text(leaf).and_then(Term::new).is_some(),
        Node::Not { inner, .. } => needs_term(inner, !negated),
        Node::Group { inner, .. } => needs_term(inner, negated),
        Node::And(children) if negated => {
            !children.is_empty() && children.iter().all(|child| needs_term(child, true))
        }
        Node::Or(children) if negated => children.iter().any(|child| needs_term(child, true)),
        Node::And(children) => children.iter().any(|child| needs_term(child, false)),
        Node::Or(children) => {
            !children.is_empty() && children.iter().all(|child| needs_term(child, false))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(matches: &[&str], query: Option<&str>) -> Matcher {
        let matches: Vec<String> = matches.iter().map(|term| (*term).to_owned()).collect();
        Matcher::new(&matches, query).unwrap().unwrap()
    }

    fn shown(matcher: &Matcher) -> Vec<&str> {
        matcher
            .terms
            .iter()
            .map(|term| term.shown.as_str())
            .collect()
    }

    #[test]
    fn no_option_gives_no_matcher() {
        assert_eq!(Matcher::new(&[], None).unwrap(), None);
    }

    #[test]
    fn words_are_folded_and_split_at_every_other_character() {
        assert_eq!(
            words("Re: Brindlewick's orders-api, RÉSUMÉ re\u{0301}sume\u{0301}"),
            [
                "re",
                "brindlewick",
                "s",
                "orders",
                "api",
                "resume",
                "resume"
            ]
        );
        assert_eq!(words("--- 👍 ---"), Vec::<String>::new());
        // A precomposed letter and its decomposed form read the same,
        // beyond the Latin letters the guard maps by hand.
        assert_eq!(words("čaj"), words("c\u{030C}aj"));
        assert_eq!(words("čaj"), ["caj"]);
        assert_eq!(words("ﬁnance Straße"), ["finance", "strasse"]);
        assert_eq!(words("Łukasz Đorđe Dvořák"), ["lukasz", "dorde", "dvorak"]);
        assert_eq!(words("ΌΡΟΣ"), words("όρος"));
        assert_eq!(words("שָׁלוֹם"), words("שלום"));
    }

    #[test]
    fn a_term_matches_whole_words_phrases_and_prefixes() {
        let m = matcher(&["orders-api", "Brindle*", "invoice"], None);
        assert_eq!(m.found(["see the ORDERS API notes"]), ["orders-api"]);
        assert_eq!(m.found(["orders, api"]), ["orders-api"]);
        assert_eq!(m.found(["ordersapi"]), Vec::<String>::new());
        assert_eq!(m.found(["from brindlewick.example"]), ["Brindle*"]);
        assert_eq!(m.found(["brin"]), Vec::<String>::new());
        assert_eq!(m.found(["invoices"]), Vec::<String>::new());
        assert_eq!(m.found(["the Invoice"]), ["invoice"]);
    }

    #[test]
    fn a_decomposed_prefix_term_is_taken() {
        let m = matcher(&["cafe\u{0301}*"], None);
        assert_eq!(m.found(["Cafés nearby"]), ["cafe\u{0301}*"]);
        // A mark outside the Latin range (the kana voicing mark) neither
        // ends a word nor stands for the character a * follows.
        let m = matcher(&["ブログ*"], None);
        assert_eq!(m.found(["新しいブログ記事"]), Vec::<String>::new());
        assert_eq!(m.found(["ブログ 記事"]), ["ブログ*"]);
        assert_eq!(words("データ"), ["テータ"]);
    }

    #[test]
    fn a_prefix_applies_to_the_last_word_of_a_phrase() {
        let m = matcher(&["orders-ap*"], None);
        assert_eq!(m.found(["orders-api"]), ["orders-ap*"]);
        assert_eq!(m.found(["orders"]), Vec::<String>::new());
        assert_eq!(m.found(["ordersx api"]), Vec::<String>::new());
    }

    #[test]
    fn a_phrase_never_runs_from_one_field_into_the_next() {
        let m = matcher(&["orders api"], None);
        assert_eq!(m.found(["orders", "api"]), Vec::<String>::new());
        assert_eq!(m.found(["x", "orders api"]), ["orders api"]);
    }

    #[test]
    fn terms_are_shown_once_in_order_given_then_query_order() {
        let m = matcher(
            &["Invoice", "invoice", "orders-api"],
            Some(r#"billing OR "Orders API" OR subject:"stock report" OR svc*"#),
        );
        assert_eq!(
            shown(&m),
            ["Invoice", "orders-api", "billing", "stock report", "svc*"]
        );
        assert_eq!(m.found(["svc2 and INVOICE"]), ["Invoice", "svc*"]);
    }

    #[test]
    fn negated_terms_are_not_looked_for() {
        let m = matcher(&[], Some("orders-api AND NOT billing AND NOT NOT payments"));
        assert_eq!(shown(&m), ["orders-api", "payments"]);
    }

    #[test]
    fn a_miss_is_decidable_only_when_every_match_needs_a_term() {
        for (query, decidable) in [
            ("orders-api", true),
            ("orders-api AND kind:email", true),
            ("orders-api AND participants:alex@contoso.example", true),
            ("orders-api OR participants:alex@contoso.example", false),
            ("orders-api OR kind:email", false),
            ("orders-api OR NOT billing", false),
            ("(orders-api OR billing) AND sent>=2026-01-01", true),
            ("NOT NOT orders-api", true),
            ("NOT (billing AND NOT orders-api)", false),
            ("NOT (NOT orders-api OR NOT billing)", true),
            (
                "NOT (NOT orders-api OR participants:alex@contoso.example)",
                true,
            ),
            ("subject:orders-api OR billing", true),
            (r#"orders-api OR "---""#, false),
        ] {
            assert_eq!(matcher(&[], Some(query)).decidable(), decidable, "{query}");
        }
        assert!(matcher(&["orders-api"], None).decidable());
        // An explicit term does not make the query's misses decidable.
        assert!(!matcher(&["kind"], Some("orders-api OR kind:email")).decidable());
    }

    #[test]
    fn match_values_are_refused_without_being_repeated() {
        for (value, reason) in [
            ("", "an empty value"),
            ("   ", "an empty value"),
            ("tab\there", "control or invisible"),
            ("zero\u{200B}width", "control or invisible"),
            ("see https://contoso.example/x", "web address"),
            ("a*b", "not its last character"),
            ("ab**", "not its last character"),
            ("ab-*", "does not follow a letter or digit"),
            ("*", "does not follow a letter or digit"),
            ("---", "no letter or digit"),
        ] {
            let values = vec!["fine".to_owned(), value.to_owned()];
            let error = Matcher::new(&values, None).unwrap_err().to_string();
            assert!(error.contains(reason), "{value:?}: {error}");
            assert!(error.contains("(value 2 of 2)"), "{value:?}: {error}");
            if value.trim().len() > 3 {
                assert!(!error.contains(value.trim()), "{value:?}: {error}");
            }
        }
    }

    #[test]
    fn match_queries_are_refused_without_being_repeated() {
        for (query, reason) in [
            ("", "an empty value"),
            ("orders-api billing", "could not be read as KQL"),
            ("participants:alex@contoso.example", "no word, phrase"),
            ("NOT orders-api", "no word, phrase"),
            ("kind:email AND \"---\"", "no word, phrase"),
        ] {
            let error = Matcher::new(&[], Some(query)).unwrap_err().to_string();
            assert!(error.contains(reason), "{query:?}: {error}");
            assert!(!error.contains("orders-api"), "{query:?}: {error}");
            assert!(!error.contains("contoso"), "{query:?}: {error}");
        }
    }
}

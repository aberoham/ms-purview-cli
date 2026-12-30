//! Local hit marking for `export read` (`docs/SPEC.md` section 4.11,
//! "Marking local matches"): the terms of `--match` and `--match-query`,
//! and whether an item's own text holds any of them.
//!
//! A local match is evidence that an item holds a term; a miss is not
//! evidence that Purview did not match it, since Purview also reads
//! attachments, images and metadata the item's text does not show. So a
//! miss is `notMatched` only when nothing was left unread and the query
//! could not have matched the item without a term; otherwise `unchecked`.
//!
//! Beside the mark, each item gets the fields its terms were found in
//! (`matchedFields`) and one `Category`, which tells mail that names a
//! person only as a sender or recipient from mail whose text names them.
//!
//! With `--near` and `--within`, each item also gets `nearMatched`: whether
//! its body holds a term within a number of words of a `--near` term
//! ("Measuring proximity"). The distance is this tool's own, counted in
//! the words the matcher folds; it is not Purview's `NEAR(n=N)`, whose
//! way of counting words is Not checked.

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
    /// `--match-weak`: forms such as a forename, which never mark an item
    /// `matched` and only keep it out of `addressOnly`.
    weak: Vec<Term>,
    /// Whether `--match-weak` was given, though every value duplicated a
    /// term: records then still carry `weakFields`.
    weak_given: bool,
    /// False when the query could match an item that holds none of its
    /// terms (`orders-api OR participants:…`, `orders-api OR NOT x`): a
    /// miss is then `unchecked`.
    decidable: bool,
    /// `--near` and `--within`: the terms to measure from the terms, and
    /// the most words that may stand between the two.
    near: Option<Near>,
}

/// The `--near` terms and the `--within` distance.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Near {
    terms: Vec<Term>,
    within: usize,
}

/// The largest `--within`.
pub const MAX_WITHIN: usize = 50;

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

/// A field that `matchedFields` names, in the order it lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    /// The text body, cut under `--cut-quoted`, and the HTML body's link
    /// targets when no cut was made.
    Body,
    /// The subject and conversation topic, and the report row's title and
    /// conversation name.
    Subject,
    /// The `from` and `sender` mailboxes, and the report row's sender.
    From,
    To,
    Cc,
    Bcc,
    AttachmentNames,
    /// The messages attached to the item, at any level: the subject, people,
    /// body and attachments' names of each.
    AttachedMessage,
    /// Who reacted to a message of a transcript.
    Reactions,
}

impl Field {
    pub const ALL: [Self; 9] = [
        Self::Body,
        Self::Subject,
        Self::From,
        Self::To,
        Self::Cc,
        Self::Bcc,
        Self::AttachmentNames,
        Self::AttachedMessage,
        Self::Reactions,
    ];

    /// The name `matchedFields` gives it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Body => "body",
            Self::Subject => "subject",
            Self::From => "from",
            Self::To => "to",
            Self::Cc => "cc",
            Self::Bcc => "bcc",
            Self::AttachmentNames => "attachmentNames",
            Self::AttachedMessage => "attachedMessage",
            Self::Reactions => "reactions",
        }
    }

    fn bit(self) -> u16 {
        1 << self as u8
    }
}

/// The address fields, which name people.
const ADDRESSES: [Field; 5] = [
    Field::From,
    Field::To,
    Field::Cc,
    Field::Bcc,
    Field::Reactions,
];

/// A set of fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fields(u16);

impl Fields {
    pub fn insert(&mut self, field: Field) {
        self.0 |= field.bit();
    }

    pub fn contains(self, field: Field) -> bool {
        self.0 & field.bit() != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn any(self, fields: &[Field]) -> bool {
        fields.iter().any(|field| self.contains(*field))
    }

    /// The names of the fields held, in `Field::ALL` order.
    pub fn names(self) -> Vec<&'static str> {
        Field::ALL
            .into_iter()
            .filter(|field| self.contains(*field))
            .map(Field::name)
            .collect()
    }
}

/// What a record's local match says about it, for the summary's counts by
/// field (`docs/SPEC.md` section 4.11, "Counting by field"). Each record
/// marked has exactly one, the first that `Evidence::category` finds; the
/// order of this list, and of `Category::ALL`, is the order the summary
/// shows them in, not that precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// A term is in the body.
    BodyMatched,
    /// A term is in the subject or an attachment's name, not the body.
    SubjectOnly,
    /// A term is in an attached message, and not in the body, the subject or
    /// an attachment's name.
    AttachedOnly,
    /// No term is in the body, the subject, an attachment's name or an
    /// attached message, but a weak term is in one of them; or, with no term found anywhere, a weak
    /// term is in an address field.
    WeakOnly,
    /// A term is in an address field alone, the text was read, and the item
    /// has no file attachment.
    AddressOnly,
    /// A term was found only in the quoted history `--cut-quoted` removed,
    /// or in a link target of a body it cut, and in no address field.
    QuotedOnly,
    /// Nothing in the text matched, and the text was not read, or `files`
    /// (below) holds; or nothing was found and `localMatch` is `unchecked`,
    /// as for a query that can match without a term.
    Unchecked,
    NotMatched,
}

impl Category {
    pub const ALL: [Self; 8] = [
        Self::BodyMatched,
        Self::SubjectOnly,
        Self::AttachedOnly,
        Self::WeakOnly,
        Self::AddressOnly,
        Self::QuotedOnly,
        Self::Unchecked,
        Self::NotMatched,
    ];

    /// The name the summary gives it.
    pub fn name(self) -> &'static str {
        match self {
            Self::BodyMatched => "bodyMatched",
            Self::SubjectOnly => "subjectOnly",
            Self::AttachedOnly => "attachedOnly",
            Self::WeakOnly => "weakOnly",
            Self::AddressOnly => "addressOnly",
            Self::QuotedOnly => "quotedOnly",
            Self::Unchecked => "unchecked",
            Self::NotMatched => "notMatched",
        }
    }
}

/// What was found in one item, from which its category follows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Evidence {
    /// The fields a term was found in: the record's `matchedFields`.
    pub strong: Fields,
    /// The fields a weak term was found in: the record's `weakFields`.
    pub weak: Fields,
    /// Whether any term was found anywhere, the quoted history a cut
    /// removed among it: `localMatch` is `matched`.
    pub matched: bool,
    /// Whether a text body was read.
    pub text_read: bool,
    /// Whether something attached was not read: a file, to the item or to a
    /// message attached at any level; an attached message with no text read;
    /// or, when the item lists no attachment, one that its report row says it
    /// has, of a kind unknown.
    pub files: bool,
    /// Whether `localMatch` is `unchecked`.
    pub unchecked: bool,
    /// With `--near`, whether the body field holds a term and a `--near`
    /// term within `--within` words of each other: the record's
    /// `nearMatched`. `None` without `--near`, and for an item whose text
    /// body was not read.
    pub near: Option<bool>,
}

impl Evidence {
    pub fn category(&self) -> Category {
        let (strong, weak) = (self.strong, self.weak);
        let text = [
            Field::Body,
            Field::Subject,
            Field::AttachmentNames,
            Field::AttachedMessage,
        ];
        if strong.contains(Field::Body) {
            Category::BodyMatched
        } else if strong.any(&[Field::Subject, Field::AttachmentNames]) {
            Category::SubjectOnly
        } else if strong.contains(Field::AttachedMessage) {
            Category::AttachedOnly
        } else if weak.any(&text) {
            Category::WeakOnly
        } else if !self.text_read || self.files {
            Category::Unchecked
        } else if strong.any(&ADDRESSES) {
            Category::AddressOnly
        } else if self.matched {
            // A term in the text a cut removed outranks a weak term in an
            // address field.
            Category::QuotedOnly
        } else if !weak.is_empty() {
            Category::WeakOnly
        } else if self.unchecked {
            Category::Unchecked
        } else {
            Category::NotMatched
        }
    }

    /// Whether a term was found in the `from` field: mail the person sent.
    pub fn sender(&self) -> bool {
        self.strong.contains(Field::From)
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
    /// The matcher for `--match` values, a `--match-query` and
    /// `--match-weak` values, or `None` when neither of the first two is
    /// given; `--match-weak` alone is refused. A weak term that folds to the
    /// same words as a term is dropped, as the term already covers it.
    /// Every refusal names the flag, never the value.
    pub fn new(matches: &[String], query: Option<&str>, weak: &[String]) -> Result<Option<Self>> {
        if matches.is_empty() && query.is_none() {
            if !weak.is_empty() {
                return Err(PurviewError::message(
                    "--match-weak goes with --match or --match-query, whose terms it adds to",
                ));
            }
            return Ok(None);
        }
        let mut terms: Vec<Term> = Vec::new();
        let count = matches.len();
        for (index, value) in matches.iter().enumerate() {
            let term = match_term("--match", value, index, count)?;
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
        let mut weak_terms: Vec<Term> = Vec::new();
        for (index, value) in weak.iter().enumerate() {
            let term = match_term("--match-weak", value, index, weak.len())?;
            if !terms.iter().chain(&weak_terms).any(|seen| seen.same(&term)) {
                weak_terms.push(term);
            }
        }
        Ok(Some(Self {
            terms,
            weak: weak_terms,
            weak_given: !weak.is_empty(),
            decidable,
            near: None,
        }))
    }

    /// The matcher with the `--near` terms, each at most `within` words
    /// from a term. Each value is checked as a `--match` value is. One
    /// that folds to the same words as a term, with or without a trailing
    /// `*`, is refused: it would measure how close two mentions of the
    /// term are to each other, not how close the term is to another
    /// topic. A repeat is dropped. Every refusal names the flag, never the
    /// value.
    pub fn with_near(mut self, near: &[String], within: usize) -> Result<Self> {
        let mut terms: Vec<Term> = Vec::new();
        for (index, value) in near.iter().enumerate() {
            let term = match_term("--near", value, index, near.len())?;
            if self.terms.iter().any(|seen| seen.words == term.words) {
                return Err(PurviewError::message(format!(
                    "--near{} has the same words as a --match or --match-query term, so it \
                     would measure the distance between two mentions of that term; give a \
                     different word",
                    ordinal(index, near.len())
                )));
            }
            if !terms.iter().any(|seen| seen.same(&term)) {
                terms.push(term);
            }
        }
        self.near = Some(Near { terms, within });
        Ok(self)
    }

    /// The `--within` distance, when `--near` was given.
    pub fn within(&self) -> Option<usize> {
        self.near.as_ref().map(|near| near.within)
    }

    /// Whether any of `fields` holds a term and a `--near` term with at
    /// most `--within` words between them; false without `--near`.
    pub fn near_found<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        let Some(near) = &self.near else {
            return false;
        };
        fields
            .into_iter()
            .any(|field| near_in(&self.terms, near, field))
    }

    /// Whether `--match-weak` left any weak term.
    pub fn has_weak(&self) -> bool {
        !self.weak.is_empty()
    }

    /// Whether `--match-weak` was given.
    pub fn weak_given(&self) -> bool {
        self.weak_given
    }

    /// Whether a miss can be decided from the item's text.
    pub fn decidable(&self) -> bool {
        self.decidable
    }

    /// The terms found in any of `fields`, each matched on its own so that
    /// a phrase never runs from one field into the next, as shown.
    pub fn found<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        self.shown(&scan(&self.terms, fields))
    }

    /// Which terms are found in any of `fields`, one flag per term, in the
    /// matcher's order; as `found`, without naming them.
    pub fn hits<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> Vec<bool> {
        scan(&self.terms, fields)
    }

    /// The terms `hits` flags, as shown.
    pub fn shown(&self, hits: &[bool]) -> Vec<String> {
        self.terms
            .iter()
            .zip(hits)
            .filter(|(_, found)| **found)
            .map(|(term, _)| term.shown.clone())
            .collect()
    }

    /// Whether any weak term is found in any of `fields`.
    pub fn weak_found<'a>(&self, fields: impl IntoIterator<Item = &'a str>) -> bool {
        self.has_weak() && scan(&self.weak, fields).contains(&true)
    }
}

/// Which of `terms` are found in any of `fields`, each field matched on
/// its own. Words are read one at a time, keeping only as many as the
/// longest term has, so that a long body costs one folded copy and no more.
fn scan<'a>(terms: &[Term], fields: impl IntoIterator<Item = &'a str>) -> Vec<bool> {
    let mut found = vec![false; terms.len()];
    let longest = terms.iter().map(|term| term.words.len()).max();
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
            for (term, found) in terms.iter().zip(found.iter_mut()) {
                if !*found && term.ends(&recent) {
                    *found = true;
                }
            }
        }
    }
    found
}

/// The word positions where each occurrence of any of `terms` starts and
/// ends in `words`, as two flags per word. A phrase occupies its whole
/// span, and a prefix ends at the word it begins.
fn spans(terms: &[Term], words: &[&str]) -> (Vec<bool>, Vec<bool>) {
    let mut starts = vec![false; words.len()];
    let mut ends = vec![false; words.len()];
    let longest = terms.iter().map(|term| term.words.len()).max();
    let longest = longest.unwrap_or(1);
    let mut recent = VecDeque::with_capacity(longest);
    for (end, word) in words.iter().enumerate() {
        if recent.len() == longest {
            recent.pop_front();
        }
        recent.push_back(*word);
        for term in terms {
            if term.ends(&recent) {
                starts[end + 1 - term.words.len()] = true;
                ends[end] = true;
            }
        }
    }
    (starts, ends)
}

/// Whether `field` holds an occurrence of a term and one of a `--near`
/// term that do not share a word and have at most `near.within` words
/// strictly between them, in either order. Adjacent occurrences have none
/// between them.
fn near_in(terms: &[Term], near: &Near, field: &str) -> bool {
    let folded = fold(field);
    let words: Vec<&str> = split(&folded).collect();
    let (term_starts, term_ends) = spans(terms, &words);
    if !term_ends.contains(&true) {
        return false;
    }
    let (near_starts, near_ends) = spans(&near.terms, &words);
    let within = near.within;
    let any = |flags: &[bool], from: usize, to: usize| {
        flags[from..=to.min(flags.len() - 1)].contains(&true)
    };
    // An occurrence ending before another starts shares no word with it;
    // the words between them are those after the first's end and before
    // the second's start.
    let before = |ends: &[bool], start: usize| {
        start > 0 && any(ends, start.saturating_sub(within + 1), start - 1)
    };
    let after = |starts: &[bool], end: usize| {
        end + 1 < words.len() && any(starts, end + 1, end + 1 + within)
    };
    (0..words.len()).any(|at| {
        // Each near occurrence, from its start and its end, against the
        // terms' occurrences before and after it.
        (near_starts[at] && before(&term_ends, at)) || (near_ends[at] && after(&term_starts, at))
    })
}

/// One value of `flag` (`--match`, `--match-weak` or `--near`), checked as `search
/// create --term` checks a term, but with a trailing `*` allowed.
fn match_term(flag: &str, value: &str, index: usize, count: usize) -> Result<Term> {
    let which = ordinal(index, count);
    // Checked before trimming, which would remove a control character at
    // either end.
    if value
        .chars()
        .any(|character| character.is_control() || is_hidden(character))
    {
        return Err(PurviewError::message(format!(
            "{flag}{which} contains a control or invisible character, such as a tab or a \
             zero-width space"
        )));
    }
    let value = value.trim();
    if value.is_empty() {
        return Err(PurviewError::message(format!(
            "{flag} was given an empty value{which}"
        )));
    }
    if web_url_at(value).is_some() {
        return Err(PurviewError::message(format!(
            "{flag}{which} contains a web address (an http or https link); match its host \
             name or path without the scheme"
        )));
    }
    let stars = value.matches('*').count();
    if stars > 1 || (stars == 1 && !value.ends_with('*')) {
        return Err(PurviewError::message(format!(
            "{flag}{which} has a * that is not its last character; a * may only end a term"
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
            "{flag}{which} has a * that does not follow a letter or digit"
        )));
    }
    Term::new(value).ok_or_else(|| {
        PurviewError::message(format!(
            "{flag}{which} holds no letter or digit, so it can match no word"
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
        // Each operand of a NEAR pair is looked for as a term; the distance
        // is not measured here (`--near` and `--within` measure it).
        Node::And(children)
        | Node::Or(children)
        | Node::Near {
            operands: children, ..
        } => {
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
        Node::And(children)
        | Node::Near {
            operands: children, ..
        } if negated => {
            !children.is_empty() && children.iter().all(|child| needs_term(child, true))
        }
        Node::Or(children) if negated => children.iter().any(|child| needs_term(child, true)),
        Node::And(children)
        | Node::Near {
            operands: children, ..
        } => children.iter().any(|child| needs_term(child, false)),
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
        Matcher::new(&matches, query, &[]).unwrap().unwrap()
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
        assert_eq!(Matcher::new(&[], None, &[]).unwrap(), None);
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

    /// Issue 127: each operand of a NEAR pair is a term, and the pair
    /// decides a miss as their AND does; the distance is not measured.
    #[test]
    fn a_near_pair_gives_both_operands_as_terms() {
        let m = matcher(&[], Some("orders-api NEAR(n=3) \"stock report\""));
        assert_eq!(shown(&m), ["orders-api", "stock report"]);
        assert!(m.decidable());
        assert!(!matcher(&[], Some("svc2 OR NOT (orders-api NEAR(n=3) billing)")).decidable());
        let negated = matcher(&[], Some("svc2 AND NOT (orders-api NEAR(n=3) billing)"));
        assert_eq!(shown(&negated), ["svc2"]);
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
            let error = Matcher::new(&values, None, &[]).unwrap_err().to_string();
            assert!(error.contains(reason), "{value:?}: {error}");
            assert!(error.contains("(value 2 of 2)"), "{value:?}: {error}");
            if value.trim().len() > 3 {
                assert!(!error.contains(value.trim()), "{value:?}: {error}");
            }
        }
    }

    fn fields(list: &[Field]) -> Fields {
        let mut fields = Fields::default();
        for field in list {
            fields.insert(*field);
        }
        fields
    }

    #[test]
    fn fields_are_named_in_a_fixed_order() {
        let set = fields(&[Field::AttachmentNames, Field::To, Field::Body]);
        assert_eq!(set.names(), ["body", "to", "attachmentNames"]);
        assert!(Fields::default().names().is_empty());
    }

    #[test]
    fn each_record_gets_the_first_category_that_fits() {
        use Field::*;
        let read = Evidence {
            matched: true,
            text_read: true,
            ..Evidence::default()
        };
        let with = |strong: &[Field], weak: &[Field]| Evidence {
            strong: fields(strong),
            weak: fields(weak),
            ..read
        };
        for (evidence, category) in [
            (with(&[Body, From, To], &[]), Category::BodyMatched),
            (with(&[Subject, To], &[Body]), Category::SubjectOnly),
            (with(&[AttachmentNames], &[]), Category::SubjectOnly),
            (with(&[To], &[Body]), Category::WeakOnly),
            (with(&[To], &[To]), Category::AddressOnly),
            (with(&[From], &[]), Category::AddressOnly),
            (
                Evidence {
                    matched: false,
                    ..with(&[], &[Cc])
                },
                Category::WeakOnly,
            ),
            (with(&[], &[]), Category::QuotedOnly),
            // A term only in cut quoted history beats a weak term in an
            // address field.
            (with(&[], &[To]), Category::QuotedOnly),
            (
                Evidence {
                    files: true,
                    ..with(&[To], &[])
                },
                Category::Unchecked,
            ),
            (
                Evidence {
                    files: true,
                    ..with(&[To], &[Subject])
                },
                Category::WeakOnly,
            ),
            (
                Evidence {
                    files: true,
                    ..with(&[], &[])
                },
                Category::Unchecked,
            ),
            (
                Evidence {
                    text_read: false,
                    ..with(&[Bcc], &[])
                },
                Category::Unchecked,
            ),
            (
                Evidence {
                    text_read: false,
                    ..with(&[Subject], &[])
                },
                Category::SubjectOnly,
            ),
            // An attached message alone, or a query that can match
            // without a term, leaves `localMatch` unchecked.
            (
                Evidence {
                    matched: false,
                    unchecked: true,
                    ..with(&[], &[])
                },
                Category::Unchecked,
            ),
            (
                Evidence {
                    matched: false,
                    ..with(&[], &[])
                },
                Category::NotMatched,
            ),
            (Evidence::default(), Category::Unchecked),
        ] {
            assert_eq!(evidence.category(), category, "{evidence:?}");
        }
        assert!(with(&[From], &[]).sender());
        assert!(!with(&[To], &[From]).sender());
    }

    #[test]
    fn weak_terms_need_a_term_and_never_repeat_one() {
        let error = Matcher::new(&[], None, &["Pat".to_owned()])
            .unwrap_err()
            .to_string();
        assert!(error.contains("--match-weak goes with"), "{error}");
        assert!(!error.contains("Pat"), "{error}");
        let weak = ["pat".to_owned(), "Brindlewick".to_owned(), "PAT".to_owned()];
        let m = Matcher::new(&["brindlewick".to_owned()], None, &weak)
            .unwrap()
            .unwrap();
        // The weak term a term already covers is dropped, and so is a repeat.
        assert_eq!(m.weak.len(), 1);
        assert!(m.weak_found(["Thanks Pat"]));
        assert!(!m.weak_found(["Brindlewick"]));
        assert_eq!(m.found(["Thanks Pat"]), Vec::<String>::new());
        let none = Matcher::new(&["x".to_owned()], None, &[]).unwrap().unwrap();
        assert!(!none.has_weak() && !none.weak_found(["pat"]) && !none.weak_given());
        // Every weak value duplicating a term leaves none, but it was given.
        let covered = Matcher::new(&["pat".to_owned()], None, &["Pat".to_owned()])
            .unwrap()
            .unwrap();
        assert!(!covered.has_weak() && covered.weak_given());
    }

    fn near(matches: &[&str], near: &[&str], within: usize) -> Matcher {
        let near: Vec<String> = near.iter().map(|term| (*term).to_owned()).collect();
        matcher(matches, None).with_near(&near, within).unwrap()
    }

    /// `count` filler words.
    fn gap(count: usize) -> String {
        vec!["filler"; count].join(" ")
    }

    #[test]
    fn near_counts_the_words_strictly_between_in_either_order() {
        let m = near(&["brindlewick"], &["invoice"], 3);
        assert_eq!(m.within(), Some(3));
        for (between, found) in [(0, true), (2, true), (3, true), (4, false)] {
            let after = format!("Brindlewick {} invoice", gap(between));
            let before = format!("Invoice {} brindlewick", gap(between));
            assert_eq!(m.near_found([after.as_str()]), found, "{after}");
            assert_eq!(m.near_found([before.as_str()]), found, "{before}");
        }
        // Any pair of occurrences will do, not only the nearest ones read.
        let far_then_near = format!("invoice {} brindlewick {} invoice", gap(9), gap(1));
        assert!(m.near_found([far_then_near.as_str()]));
        assert!(!m.near_found(["brindlewick"]));
        assert!(!m.near_found(["invoice"]));
        assert!(!matcher(&["brindlewick"], None).near_found(["brindlewick invoice"]));
        assert_eq!(matcher(&["brindlewick"], None).within(), None);
    }

    #[test]
    fn a_phrase_occupies_its_whole_span() {
        let m = near(&["pat brindlewick"], &["final invoice"], 2);
        for (between, found) in [(1, true), (2, true), (3, false)] {
            let after = format!("Pat Brindlewick {} final invoice", gap(between));
            let before = format!("final invoice {} pat brindlewick", gap(between));
            assert_eq!(m.near_found([after.as_str()]), found, "{after}");
            assert_eq!(m.near_found([before.as_str()]), found, "{before}");
        }
        // A prefix ends at the word it begins.
        let m = near(&["brindle*"], &["invoic*"], 1);
        // The possessive s is a word of its own.
        assert!(m.near_found(["BRINDLEWICK'S Invoices"]));
        assert!(!m.near_found(["brindlewick filler filler invoices"]));
    }

    #[test]
    fn near_occurrences_must_not_share_a_word_or_a_field() {
        let m = near(&["orders api"], &["api"], 5);
        assert!(!m.near_found(["the orders api notes"]));
        assert!(m.near_found(["the orders api and the api notes"]));
        let m = near(&["brindle*"], &["brindlewick"], 5);
        assert!(!m.near_found(["brindlewick"]));
        let m = near(&["brindlewick"], &["invoice"], 5);
        assert!(!m.near_found(["brindlewick", "invoice"]));
        assert!(m.near_found(["nothing", "brindlewick invoice"]));
    }

    #[test]
    fn near_terms_are_refused_without_being_repeated() {
        let base = || matcher(&["brindlewick"], Some("orders-api"));
        for (values, reason) in [
            (
                vec!["invoice", "Brindlewick"],
                "has the same words as a --match or --match-query term",
            ),
            (
                vec!["invoice", "ORDERS API"],
                "has the same words as a --match or --match-query term",
            ),
            // The same words count as the same, a trailing * or not.
            (
                vec!["invoice", "brindlewick*"],
                "has the same words as a --match or --match-query term",
            ),
            (
                vec!["invoice", "  "],
                "--near was given an empty value (value 2 of 2)",
            ),
            (vec!["invoice", "inv*oice"], "--near (value 2 of 2) has a *"),
        ] {
            let values: Vec<String> = values.iter().map(|value| (*value).to_owned()).collect();
            let error = base().with_near(&values, 5).unwrap_err().to_string();
            assert!(error.contains(reason), "{values:?}: {error}");
            assert!(!error.to_lowercase().contains("brindlewick"), "{error}");
            assert!(!error.contains("inv"), "{error}");
        }
        // A repeat is dropped.
        let values = ["invoice".to_owned(), "INVOICE".to_owned()];
        let m = base().with_near(&values, 5).unwrap();
        assert_eq!(m.near.unwrap().terms.len(), 1);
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
            let error = Matcher::new(&[], Some(query), &[]).unwrap_err().to_string();
            assert!(error.contains(reason), "{query:?}: {error}");
            assert!(!error.contains("orders-api"), "{query:?}: {error}");
            assert!(!error.contains("contoso"), "{query:?}: {error}");
        }
    }
}

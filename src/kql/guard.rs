//! The narrowing verdict (`docs/SPEC.md` section 6.3): every branch of the
//! query that can match a message must be narrowed, by a positive specific
//! term or by a positive `participants:` restriction on a full address.
//!
//! The guard catches mistakes. It is not a security control: anyone with
//! the Purview role can use the portal.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use super::classify::{classify, Class, TermClass, TermLists};
use super::lexer::{KqlError, Restriction};
use super::parser::{near_pairs, parse, LeafKind, NearPair, Node};
use crate::error::{PurviewError, Result};

/// `guard` in `config.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardConfig {
    pub lists: TermLists,
}

impl GuardConfig {
    /// Reads `guard.specific_terms` and `guard.generic_terms` from the
    /// keys `Config` keeps. A missing object or list, or `null`, is unset;
    /// any other value of the wrong type, or a blank entry, is an error.
    pub fn from_config(extra: &BTreeMap<String, Value>) -> Result<Self> {
        let guard = match extra.get("guard") {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(Value::Object(guard)) => guard,
            Some(_) => {
                return Err(PurviewError::message(
                    "config.json: guard must be an object",
                ))
            }
        };
        let list = |key: &str| -> Result<Vec<String>> {
            let refusal = || {
                PurviewError::message(format!(
                    "config.json: guard.{key} must be a list of non-blank strings"
                ))
            };
            match guard.get(key) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| match item {
                        Value::String(text) if !text.trim().is_empty() => Ok(text.clone()),
                        _ => Err(refusal()),
                    })
                    .collect(),
                Some(_) => Err(refusal()),
            }
        };
        Ok(Self {
            lists: TermLists::new(&list("specific_terms")?, &list("generic_terms")?),
        })
    }

    /// The agreed terms split into those that apply and those that
    /// `guard.generic_terms` overrides, so that a plan and a description
    /// never claim an agreement the guard did not apply.
    pub fn split_agreed(&self, terms: &[String]) -> (Vec<String>, Vec<String>) {
        terms
            .iter()
            .cloned()
            .partition(|term| !self.lists.is_configured_generic(term))
    }

    /// The configuration with `terms` agreed as specific (`--agreed-term`),
    /// for one command. `guard.generic_terms` still wins over them.
    pub fn with_agreed(&self, terms: &[String]) -> Self {
        Self {
            lists: self.lists.with_agreed(terms),
        }
    }
}

impl Analysis {
    /// The words the query is narrowed by only because they are not common
    /// English words (rule 7), once each, as written: a plan names them so
    /// that whoever approves can check each is a name and not an ordinary
    /// word in another language. Negated leaves do not narrow and are left
    /// out.
    pub fn uncommon_words(&self) -> Vec<String> {
        let mut words: Vec<String> = Vec::new();
        for leaf in self.leaves.iter().filter(|leaf| !leaf.negated) {
            for token in leaf.tokens.iter().filter(|token| token.rule == 7) {
                for word in super::classify::uncommon_parts(&token.token) {
                    if !words.contains(&word) {
                        words.push(word);
                    }
                }
            }
        }
        words
    }
}

/// The plan warning for `Analysis::uncommon_words`, or `None` when there are
/// none.
pub fn uncommon_warning(words: &[String]) -> Option<String> {
    uncommon_warning_in(words, "every mailbox")
}

/// `uncommon_warning`, saying where the words would be searched for:
/// "every mailbox", or "the named sources" for a search over named people.
pub fn uncommon_warning_in(words: &[String], place: &str) -> Option<String> {
    if words.is_empty() {
        return None;
    }
    let listed: Vec<String> = words.iter().map(|word| format!("{word:?}")).collect();
    Some(format!(
        "taken as names because they are not common English words: {}. Check that each is \
         a name, not an ordinary word in another language: an ordinary word would be searched \
         for in {place}",
        listed.join(", ")
    ))
}

/// The plan warning for a saved search's query, whose words are tenant
/// text: it gives their number only, and the plan carries the words under
/// `uncommonWords`, which `--wrap-untrusted` wraps.
pub fn uncommon_count_warning(count: usize) -> Option<String> {
    uncommon_count_warning_in(count, "every mailbox")
}

/// `uncommon_count_warning` for a search over `place`: `every mailbox`, or
/// `the named sources` of a named search.
pub fn uncommon_count_warning_in(count: usize, place: &str) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{count} word{} of the search's query narrow{} it only by not being common English \
             words (listed as uncommonWords in the preflight). Check that each is a name, not an \
             ordinary word in another language: an ordinary word would be searched for in \
             {place}",
            if count == 1 { "" } else { "s" },
            if count == 1 { "s" } else { "" }
        )
    })
}

/// The plan warning for agreed terms that `guard.generic_terms` overrides.
pub fn overridden_agreed_warning(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let listed: Vec<String> = terms.iter().map(|term| format!("{term:?}")).collect();
    Some(format!(
        "not applied: --agreed-term {} is in guard.generic_terms, which wins",
        listed.join(", ")
    ))
}

/// The plan's line for `--agreed-term`, or `None` without any.
pub fn agreed_line(terms: &[String]) -> Option<String> {
    if terms.is_empty() {
        return None;
    }
    let listed: Vec<String> = terms.iter().map(|term| format!("{term:?}")).collect();
    Some(format!(
        "guard: agreed as specific with --agreed-term: {}",
        listed.join(", ")
    ))
}

/// What the guard found in a query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    pub kql: String,
    pub narrowed: bool,
    /// The column of a branch that is not narrowed, when the query is not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unnarrowed_at: Option<usize>,
    pub leaves: Vec<LeafReport>,
    /// Each `NEAR(n=N)` pair, by columns; absent from the JSON when the
    /// query has none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub near: Vec<NearPair>,
}

/// Where a query with `NEAR` is accepted, for `purview kql`'s report.
pub const NEAR_SCOPE: &str = "NEAR(n=N) is accepted only on a search with named sources \
    (search create with --person or --team, and an estimate, report, export or review-set \
    add of such a search); it is refused for a search over every mailbox and in a hold's \
    query";

/// The plan lines for `pairs`: what each `NEAR` pair matches, with its
/// operands named by column, never by their text.
pub fn near_lines(pairs: &[NearPair]) -> Vec<String> {
    pairs
        .iter()
        .map(|pair| {
            format!(
                "NEAR(n={within}) at column {column}{under}: this pair matches only items where \
                 the operands at columns {left} and {right} are at most {within} words apart; \
                 how Purview counts the words is not checked, and the query is sent as written",
                within = pair.within,
                column = pair.column,
                under = if pair.excluded { ", under NOT" } else { "" },
                left = pair.operands[0],
                right = pair.operands[1],
            )
        })
        .collect()
}

/// `near_lines` for the pairs of `kql`; empty for a query that does not
/// parse, which the guard refuses before any plan.
pub fn near_lines_of(kql: &str) -> Vec<String> {
    parse(kql)
        .map(|root| near_lines(&near_pairs(&root)))
        .unwrap_or_default()
}

/// One leaf of the query, as `purview kql` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LeafReport {
    pub column: usize,
    /// `term` for a phrase or word, otherwise the property name.
    pub field: &'static str,
    pub value: String,
    pub quoted: bool,
    /// Under a `NOT`, at any depth.
    pub negated: bool,
    /// `specific` or `generic` for text; `narrowing` or `not narrowing`
    /// for a restriction.
    pub class: &'static str,
    /// The number of the classification rule that decided, for text.
    pub rule: Option<u8>,
    pub reason: String,
    /// Each token's rule, for text that rule 1 did not decide whole.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tokens: Vec<TokenReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenReport {
    pub token: String,
    pub class: Class,
    pub rule: u8,
}

/// The classification of every text leaf, worked out once.
struct Classified<'a> {
    lists: &'a TermLists,
}

impl Classified<'_> {
    fn text_class(&self, kind: &LeafKind) -> Option<TermClass> {
        match kind {
            LeafKind::Phrase(text)
            | LeafKind::Word(text)
            | LeafKind::Restriction(Restriction::Subject { value: text, .. }) => {
                Some(classify(text, self.lists))
            }
            LeafKind::Restriction(_) => None,
        }
    }

    /// The branches of `node`: an OR's are those of each child, and an
    /// AND's are every combination of its children's. A NOT requires
    /// nothing here, except that `NOT kind:microsoftteams` leaves Teams
    /// out. `None` past `MAX_BRANCHES`.
    fn branches(&self, node: &Node) -> Option<Vec<Branch>> {
        use super::lexer::{AddressProperty, KindValue};
        let one = |branch: Branch| Some(vec![branch]);
        match node {
            Node::Leaf(leaf) => match &leaf.kind {
                LeafKind::Restriction(Restriction::Address { property, address }) => match property
                {
                    AddressProperty::Participants => one(Branch {
                        participants: vec![address.to_lowercase()],
                        ..Branch::default()
                    }),
                    AddressProperty::From => one(Branch {
                        held: true,
                        ..Branch::default()
                    }),
                    _ => one(Branch::default()),
                },
                LeafKind::Restriction(Restriction::Kind(KindValue::Email)) => one(Branch {
                    no_teams: true,
                    ..Branch::default()
                }),
                kind => one(Branch {
                    held: self
                        .text_class(kind)
                        .is_some_and(|class| class.class == Class::Specific),
                    ..Branch::default()
                }),
            },
            // The parser's rule decides whether a negation leaves Teams
            // out, a negated group included.
            Node::Not { .. } => one(Branch {
                no_teams: super::parser::excludes_teams(node),
                ..Branch::default()
            }),
            Node::Group { inner, .. } => self.branches(inner),
            Node::Or(children) => {
                let mut all = Vec::new();
                for child in children {
                    all.extend(self.branches(child)?);
                    if all.len() > MAX_BRANCHES {
                        return None;
                    }
                }
                Some(all)
            }
            Node::And(children)
            | Node::Near {
                operands: children, ..
            } => {
                let mut all = vec![Branch::default()];
                for child in children {
                    let next = self.branches(child)?;
                    if all.len().saturating_mul(next.len()) > MAX_BRANCHES {
                        return None;
                    }
                    all = all
                        .iter()
                        .flat_map(|left| next.iter().map(|right| left.and(right)))
                        .collect();
                }
                Some(all)
            }
        }
    }

    /// Whether some branch that can match a Teams message requires two
    /// or more participants and neither a sender nor specific text.
    fn only_participants(&self, node: &Node) -> bool {
        self.branches(node).is_some_and(|branches| {
            branches
                .iter()
                .any(|branch| branch.participants.len() >= 2 && !branch.held && !branch.no_teams)
        })
    }

    /// `narrowed` of `docs/SPEC.md` section 6.3.
    fn narrowed(&self, node: &Node) -> bool {
        match node {
            Node::Leaf(leaf) => match &leaf.kind {
                LeafKind::Restriction(Restriction::Address { property, .. }) => {
                    *property == super::lexer::AddressProperty::Participants
                }
                LeafKind::Restriction(
                    Restriction::Kind(_)
                    | Restriction::CopilotClass
                    | Restriction::Sent { .. }
                    | Restriction::Date { .. },
                ) => false,
                kind => self
                    .text_class(kind)
                    .is_some_and(|class| class.class == Class::Specific),
            },
            Node::Not { .. } => false,
            Node::And(children)
            | Node::Near {
                operands: children, ..
            } => children.iter().any(|child| self.narrowed(child)),
            Node::Or(children) => children.iter().all(|child| self.narrowed(child)),
            Node::Group { inner, .. } => self.narrowed(inner),
        }
    }

    /// The column of a branch that is not narrowed, the smallest that
    /// explains the verdict: an OR's first such child; for an AND none of
    /// whose children narrows, its first child that could have narrowed
    /// (a term, a subject, a group), else the AND itself; a NOT; or a leaf.
    fn unnarrowed_at(&self, node: &Node) -> Option<usize> {
        if self.narrowed(node) {
            return None;
        }
        match node {
            Node::Or(children) => children.iter().find_map(|child| self.unnarrowed_at(child)),
            Node::And(children)
            | Node::Near {
                operands: children, ..
            } => children
                .iter()
                .find(|child| could_narrow(child))
                .and_then(|child| self.unnarrowed_at(child))
                .or(Some(node.column())),
            Node::Group { inner, .. } => self.unnarrowed_at(inner),
            _ => Some(node.column()),
        }
    }

    /// Collects the leaves. `negated` is whether any NOT encloses a leaf,
    /// which the verdict treats as not narrowing; `excluded` is whether an
    /// odd number do, so that the leaf's items are left out, which only the
    /// reason text uses.
    fn leaves(&self, node: &Node, polarity: Polarity, out: &mut Vec<LeafReport>) {
        match node {
            Node::Leaf(leaf) => out.push(self.report(leaf, polarity)),
            Node::Not { inner, .. } => self.leaves(
                inner,
                Polarity {
                    negated: true,
                    excluded: !polarity.excluded,
                },
                out,
            ),
            Node::Group { inner, .. } => self.leaves(inner, polarity, out),
            Node::And(children)
            | Node::Or(children)
            | Node::Near {
                operands: children, ..
            } => {
                for child in children {
                    self.leaves(child, polarity, out);
                }
            }
        }
    }

    fn report(&self, leaf: &super::parser::Leaf, polarity: Polarity) -> LeafReport {
        let Polarity { negated, excluded } = polarity;
        let restriction = |field, value: String, class, reason: &str| LeafReport {
            column: leaf.column,
            field,
            value,
            quoted: false,
            negated,
            class,
            rule: None,
            reason: reason.to_owned(),
            tokens: Vec::new(),
        };
        let (field, text, quoted) = match &leaf.kind {
            LeafKind::Phrase(text) => ("term", text, true),
            LeafKind::Word(text) => ("term", text, false),
            LeafKind::Restriction(Restriction::Subject { value, quoted }) => {
                ("subject", value, *quoted)
            }
            LeafKind::Restriction(Restriction::Address { property, address }) => {
                let participants = *property == super::lexer::AddressProperty::Participants;
                return if participants && !negated {
                    restriction(
                        property.name(),
                        address.clone(),
                        "narrowing",
                        "participants: on a full address",
                    )
                } else if participants {
                    restriction(
                        property.name(),
                        address.clone(),
                        "not narrowing",
                        "participants: under a NOT, which does not narrow",
                    )
                } else if excluded {
                    restriction(
                        property.name(),
                        address.clone(),
                        "not narrowing",
                        "an exclusion, which leaves items out but does not narrow",
                    )
                } else {
                    restriction(
                        property.name(),
                        address.clone(),
                        "not narrowing",
                        &format!(
                            "only participants: narrows; write participants:x AND {}:x",
                            property.name()
                        ),
                    )
                };
            }
            LeafKind::Restriction(Restriction::Kind(kind)) => {
                return restriction(
                    "kind",
                    kind.name().to_owned(),
                    "not narrowing",
                    "a filter on the kind of item",
                )
            }
            LeafKind::Restriction(Restriction::CopilotClass) => {
                return restriction(
                    "itemclass",
                    super::lexer::COPILOT_CLASS.to_owned(),
                    "not narrowing",
                    "a filter on the item class",
                )
            }
            LeafKind::Restriction(Restriction::Sent { comparison, date }) => {
                return restriction(
                    "sent",
                    format!("{}{}", comparison.symbol(), date.format("%Y-%m-%d")),
                    "not narrowing",
                    "a filter on the date",
                )
            }
            LeafKind::Restriction(Restriction::Date { comparison, date }) => {
                return restriction(
                    "date",
                    format!("{}{}", comparison.symbol(), date.format("%Y-%m-%d")),
                    "not narrowing",
                    "a filter on the date",
                )
            }
        };
        let class = classify(text, self.lists);
        let rule = class.deciding_rule();
        let reason = match rule {
            Some(rule) => rule.description().to_owned(),
            None => "no token is specific".to_owned(),
        };
        LeafReport {
            column: leaf.column,
            field,
            value: text.clone(),
            quoted,
            negated,
            class: class.class.name(),
            rule: rule.map(|rule| rule.number()),
            reason,
            tokens: class
                .tokens
                .iter()
                .map(|token| TokenReport {
                    token: token.token.clone(),
                    class: token.rule.class(),
                    rule: token.rule.number(),
                })
                .collect(),
        }
    }
}

/// Whether a node is of a kind that can narrow: a term or subject whose
/// text is specific, a `participants:` restriction, or a group, AND or OR
/// holding one. A date, a kind, another address property and a NOT never
/// narrow, so pointing at one would not show what to change.
fn could_narrow(node: &Node) -> bool {
    match node {
        Node::Leaf(leaf) => matches!(
            leaf.kind,
            LeafKind::Phrase(_)
                | LeafKind::Word(_)
                | LeafKind::Restriction(Restriction::Subject { .. })
                | LeafKind::Restriction(Restriction::Address {
                    property: super::lexer::AddressProperty::Participants,
                    ..
                })
        ),
        Node::Not { .. } => false,
        Node::Group { inner, .. } => could_narrow(inner),
        Node::And(children)
        | Node::Or(children)
        | Node::Near {
            operands: children, ..
        } => children.iter().any(could_narrow),
    }
}

/// Where a leaf sits under NOTs; see `Classified::leaves`.
#[derive(Debug, Clone, Copy, Default)]
struct Polarity {
    negated: bool,
    excluded: bool,
}

impl From<KqlError> for PurviewError {
    fn from(error: KqlError) -> Self {
        if error.others.is_empty() {
            return Self::KqlNotUnderstood {
                column: error.column,
                reason: error.reason,
            };
        }
        let count = 1 + error.others.len() + error.unlisted;
        let list = std::iter::once((error.column, error.reason))
            .chain(error.others)
            .enumerate()
            .map(|(index, (column, reason))| format!("({}) column {column}: {reason}", index + 1))
            .collect::<Vec<_>>()
            .join("; ");
        Self::KqlNotUnderstoodMany {
            count,
            list,
            unlisted: error.unlisted,
        }
    }
}

/// The warning for a query that can match Teams messages and has a
/// branch held only by two or more `participants:` restrictions, with no
/// sender and no specific text beside them: the guard counts such a branch
/// as narrowed, but that says nothing of how much it matches, and a group chat or a
/// channel with those participants may match too (#81). What
/// `participants:` and `from:` match on Teams items is not yet observed
/// (Assumption). `None` when no such branch can match a Teams message,
/// for a query that cannot be parsed, and for one with more than
/// `MAX_BRANCHES` branches.
pub fn participants_warning(kql: &str, config: &GuardConfig) -> Option<String> {
    let root = parse(kql).ok()?;
    let classified = Classified {
        lists: &config.lists,
    };
    classified.only_participants(&root).then(|| {
        "the query can match Teams messages and a branch of it is held only by two or more \
         participants: restrictions; these do not show that a message came from a one-to-one \
         chat, because a group chat or a channel with the same participants may match too, so \
         the result may be larger than the guard's verdict suggests (what participants: and \
         from: match on Teams items is not yet observed)"
            .to_owned()
    })
}

/// One way a query can match, for `participants_warning`: what a
/// conjunction of leaves requires.
#[derive(Debug, Clone, Default)]
struct Branch {
    /// The addresses of its positive `participants:` restrictions, at
    /// most two of them.
    participants: Vec<String>,
    /// It has a positive `from:` or specific text.
    held: bool,
    /// It cannot match a Teams message: `kind:email`, or a negated
    /// `kind:microsoftteams`.
    no_teams: bool,
}

impl Branch {
    fn and(&self, other: &Branch) -> Branch {
        let mut participants = self.participants.clone();
        for address in &other.participants {
            // Two different addresses are all the warning needs.
            if participants.len() < 2 && !participants.contains(address) {
                participants.push(address.clone());
            }
        }
        Branch {
            participants,
            held: self.held || other.held,
            no_teams: self.no_teams || other.no_teams,
        }
    }
}

/// The most branches `participants_warning` works out; past it, a query
/// gets no warning.
const MAX_BRANCHES: usize = 256;

/// Parses `kql` and reports each leaf and the verdict. A query outside the
/// grammar is `KqlNotUnderstood`; a query that is not narrowed is still an
/// `Analysis`, with `narrowed` false.
pub fn analyse(kql: &str, config: &GuardConfig) -> Result<Analysis> {
    let root = parse(kql)?;
    let classified = Classified {
        lists: &config.lists,
    };
    let mut leaves = Vec::new();
    classified.leaves(&root, Polarity::default(), &mut leaves);
    Ok(Analysis {
        kql: kql.to_owned(),
        narrowed: classified.narrowed(&root),
        unnarrowed_at: classified.unnarrowed_at(&root),
        leaves,
        near: near_pairs(&root),
    })
}

/// The refusal for a query that is not narrowed. It names the column of a
/// branch that is not, and never repeats the query's text.
pub fn generic_query(analysis: &Analysis) -> PurviewError {
    let place = analysis
        .unnarrowed_at
        .map(|column| format!("the branch at column {column}"))
        .unwrap_or_else(|| "a branch".to_owned());
    PurviewError::GenericQuery(format!(
        "the query is not narrowed: {place} can match messages without a specific term or a \
         participants: restriction on a full address. Add --participant, use a more specific \
         term, pass --agreed-term for a name the requester agrees is specific, or add the term \
         to guard.specific_terms in config.json; docs/safety.md explains the rules"
    ))
}

/// The `--allow-generic` override of a write command: a non-blank reason
/// is required, and only a "not narrowed" verdict is overridden.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Override<'a> {
    None,
    AllowGeneric {
        reason: &'a str,
    },
    /// A search over named people (`docs/SPEC.md` section 6.3): a term
    /// that is generic across the tenant can be specific to them, so the
    /// generic-term rule does not apply. Parse errors and web addresses
    /// are still refused.
    Named,
}

/// The guard as a write command runs it: the analysis when the query is
/// narrowed or the override applies, otherwise the refusal. A parse error
/// is never overridden, and the reason is checked before the query.
pub fn enforce(kql: &str, config: &GuardConfig, allow: Override<'_>) -> Result<Analysis> {
    if let Override::AllowGeneric { reason } = allow {
        if reason.trim().is_empty() {
            return Err(PurviewError::message(
                "--allow-generic needs --reason with a reason that is not blank",
            ));
        }
    }
    let analysis = analyse(kql, config)?;
    if let (Some(pair), false) = (analysis.near.first(), allow == Override::Named) {
        return Err(PurviewError::NearNeedsNamedSources(format!(
            "the query holds NEAR(n=N) at column {}, which is accepted only on a search with \
             named sources (search create with --person or --team); a search over every \
             mailbox may not use it, and --allow-generic does not change that; nothing was sent",
            pair.column
        )));
    }
    match (analysis.narrowed, allow) {
        (true, _) | (false, Override::AllowGeneric { .. } | Override::Named) => Ok(analysis),
        (false, Override::None) => Err(generic_query(&analysis)),
    }
}

//! A recursive-descent parser for the guard's KQL subset
//! (`docs/SPEC.md` section 6.3):
//!
//! ```text
//! query   = or_expr EOF
//! or_expr = and_expr { "OR" and_expr }
//! and_expr= unary { "AND" unary }
//! unary   = "NOT" unary | primary
//! primary = "(" or_expr ")" | near | restriction | phrase | word
//! near    = operand "NEAR(n=" N ")" operand
//! operand = phrase | word        (a word without *)
//! ```
//!
//! Two operands with no operator between them (juxtaposition) are
//! refused, as is nesting deeper than `MAX_DEPTH`. A `NEAR` pair stands
//! alone: it is the whole query or the whole of a group, so that how KQL
//! orders `NEAR` against `AND`, `OR` and `NOT` never matters; a chain of
//! two `NEAR`s is refused.

use super::lexer::{tokens, Comparison, KindValue, KqlError, Restriction, Token, TokenKind};

/// The deepest nesting of parentheses and `NOT` the parser accepts, so that
/// a hostile query cannot exhaust the stack.
pub const MAX_DEPTH: usize = 64;

/// A node of the syntax tree. Every node knows the column it starts at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Leaf(Leaf),
    Not {
        column: usize,
        inner: Box<Node>,
    },
    And(Vec<Node>),
    Or(Vec<Node>),
    Group {
        column: usize,
        inner: Box<Node>,
    },
    /// `a NEAR(n=N) b`: `operands` are the two leaves, each a word or a
    /// phrase, and `column` is that of `NEAR`. It matches a subset of
    /// what the AND of its operands matches (Derived from the counts in
    /// `docs/api-notes.md`, issue 127), so every rule of the guard reads
    /// it as that AND.
    Near {
        column: usize,
        within: u8,
        operands: Vec<Node>,
    },
}

impl Node {
    pub fn column(&self) -> usize {
        match self {
            Self::Leaf(leaf) => leaf.column,
            Self::Not { column, .. } | Self::Group { column, .. } => *column,
            Self::And(children)
            | Self::Or(children)
            | Self::Near {
                operands: children, ..
            } => children.first().map_or(1, Node::column),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leaf {
    pub column: usize,
    pub kind: LeafKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeafKind {
    Phrase(String),
    Word(String),
    Restriction(Restriction),
}

struct Parser {
    tokens: Vec<Token>,
    position: usize,
    /// The column just past the query, for errors at its end.
    end: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn peek_kind(&self) -> Option<&TokenKind> {
        self.peek().map(|token| &token.kind)
    }

    fn column(&self) -> usize {
        self.peek().map_or(self.end, |token| token.column)
    }

    fn or_expr(&mut self, depth: usize) -> Result<Node, KqlError> {
        let mut children = vec![self.and_expr(depth)?];
        while self.peek_kind() == Some(&TokenKind::Or) {
            self.position += 1;
            children.push(self.and_expr(depth)?);
        }
        Ok(if children.len() == 1 {
            children.remove(0)
        } else {
            Node::Or(children)
        })
    }

    fn and_expr(&mut self, depth: usize) -> Result<Node, KqlError> {
        let mut children = vec![self.unary(depth)?];
        loop {
            match self.peek_kind() {
                Some(TokenKind::And) => {
                    self.position += 1;
                    children.push(self.unary(depth)?);
                }
                None | Some(TokenKind::Or | TokenKind::RightParen) => break,
                Some(TokenKind::Near(_)) => return Err(near_without_left(self.column())),
                Some(_) => {
                    return Err(KqlError::new(
                        self.column(),
                        "two operands with no operator between them; join them with AND or OR",
                    ))
                }
            }
        }
        Ok(if children.len() == 1 {
            children.remove(0)
        } else {
            Node::And(children)
        })
    }

    fn unary(&mut self, depth: usize) -> Result<Node, KqlError> {
        if self.peek_kind() == Some(&TokenKind::Not) {
            let column = self.column();
            let depth = deeper(depth, column)?;
            self.position += 1;
            let inner = self.unary(depth)?;
            return Ok(Node::Not {
                column,
                inner: Box::new(inner),
            });
        }
        self.primary(depth)
    }

    fn primary(&mut self, depth: usize) -> Result<Node, KqlError> {
        let column = self.column();
        let Some(token) = self.peek().cloned() else {
            return Err(KqlError::new(
                column,
                "the query ends where a term, phrase, restriction or ( was expected",
            ));
        };
        self.position += 1;
        let kind = match token.kind {
            TokenKind::LeftParen => {
                let depth = deeper(depth, column)?;
                let inner = self.or_expr(depth)?;
                if self.peek_kind() != Some(&TokenKind::RightParen) {
                    return Err(KqlError::new(
                        column,
                        "unbalanced parentheses: this ( has no closing )",
                    ));
                }
                self.position += 1;
                return Ok(Node::Group {
                    column,
                    inner: Box::new(inner),
                });
            }
            TokenKind::Phrase(text) => LeafKind::Phrase(text),
            TokenKind::Word(text) => LeafKind::Word(text),
            TokenKind::Near(_) => return Err(near_without_left(column)),
            TokenKind::Restriction(restriction) => LeafKind::Restriction(restriction),
            TokenKind::RightParen => {
                return Err(KqlError::new(
                    column,
                    "a ) where a term, phrase, restriction or ( was expected",
                ))
            }
            TokenKind::And | TokenKind::Or => {
                return Err(KqlError::new(
                    column,
                    "an AND or OR where a term, phrase, restriction or ( was expected",
                ))
            }
            TokenKind::Not => unreachable!("unary reads NOT"),
        };
        let leaf = Leaf { column, kind };
        let operand = matches!(leaf.kind, LeafKind::Phrase(_) | LeafKind::Word(_));
        if let (true, Some(&TokenKind::Near(within))) = (operand, self.peek_kind()) {
            return self.near(leaf, within);
        }
        Ok(Node::Leaf(leaf))
    }

    /// The rest of a `NEAR` pair whose left operand, `left`, has been read;
    /// `NEAR(n=within)` is the next token.
    fn near(&mut self, left: Leaf, within: u8) -> Result<Node, KqlError> {
        let column = self.column();
        let before = self
            .position
            .checked_sub(2)
            .and_then(|index| self.tokens.get(index));
        if before.is_some_and(|token| token.kind != TokenKind::LeftParen) {
            return Err(near_in_parentheses(column));
        }
        operand(&left)?;
        self.position += 1;
        let Some(token) = self.peek().cloned() else {
            return Err(KqlError::new(
                column,
                "NEAR(n=N) needs a word or a quoted phrase on its right; the query ends here",
            ));
        };
        let kind =
            match token.kind {
                TokenKind::Phrase(text) => LeafKind::Phrase(text),
                TokenKind::Word(text) => LeafKind::Word(text),
                _ => return Err(KqlError::new(
                    token.column,
                    "NEAR(n=N) needs a word or a quoted phrase on its right, not a restriction, \
                     an operator or a parenthesis",
                )),
            };
        let right = Leaf {
            column: token.column,
            kind,
        };
        operand(&right)?;
        self.position += 1;
        match self.peek_kind() {
            None | Some(TokenKind::RightParen) => {}
            Some(TokenKind::Near(_)) => {
                return Err(KqlError::new(
                    self.column(),
                    "NEAR joins two operands only; join a third with AND, each NEAR pair in its \
                     own parentheses",
                ))
            }
            Some(_) => return Err(near_in_parentheses(column)),
        }
        Ok(Node::Near {
            column,
            within,
            operands: vec![Node::Leaf(left), Node::Leaf(right)],
        })
    }
}

/// Refuses an operand of `NEAR` that is a word with a `*`: the live check
/// used two quoted terms, and a prefix inside `NEAR` is Not checked
/// (issue 127).
fn operand(leaf: &Leaf) -> Result<(), KqlError> {
    match &leaf.kind {
        LeafKind::Word(text) if text.ends_with('*') => Err(KqlError::new(
            leaf.column,
            "a word with a * beside NEAR is not supported: a prefix search inside NEAR has not \
             been checked against the service",
        )),
        _ => Ok(()),
    }
}

/// The refusal for a `NEAR` with no word or phrase straight before it.
fn near_without_left(column: usize) -> KqlError {
    KqlError::new(
        column,
        "NEAR(n=N) needs a word or a quoted phrase on its left, not a restriction, a group, an \
         operator or the start of the query",
    )
}

/// The refusal for a `NEAR` pair joined to the rest of the query without
/// parentheses of its own.
fn near_in_parentheses(column: usize) -> KqlError {
    KqlError::new(
        column,
        "a NEAR pair joined with AND, OR or NOT needs parentheses of its own, as in ( … \
         NEAR(n=N) … ) AND …; how KQL orders NEAR against those operators is not checked",
    )
}

fn deeper(depth: usize, column: usize) -> Result<usize, KqlError> {
    if depth >= MAX_DEPTH {
        return Err(KqlError::new(
            column,
            format!("parentheses and NOT are nested more than {MAX_DEPTH} deep"),
        ));
    }
    Ok(depth + 1)
}

/// Parses `query`, or names every construct the lexer refuses; an error
/// of structure is found only when there is none, and one at a time.
pub fn parse(query: &str) -> Result<Node, KqlError> {
    let tokens = tokens(query)?;
    let end = query.chars().count() + 1;
    if tokens.is_empty() {
        return Err(KqlError::new(1, "the query is empty"));
    }
    let mut parser = Parser {
        tokens,
        position: 0,
        end,
    };
    let node = parser.or_expr(0)?;
    if let Some(token) = parser.peek() {
        // `and_expr` stops only at OR, ) or the end, and `or_expr` consumes
        // every OR, so what is left is a ) with no (.
        return Err(KqlError::new(
            token.column,
            "unbalanced parentheses: this ) has no opening (",
        ));
    }
    Ok(node)
}

/// Whether every item the query matches was sent before some date: each
/// branch of an OR needs an upper bound, and one in any part of an AND is
/// enough. `sent<=` is an upper bound, and so is a negated `sent>=`; NOT
/// swaps AND and OR (De Morgan). A query without one also matches items
/// sent after the search was created.
pub fn has_end_date(node: &Node) -> bool {
    every_match(node, false, &|restriction, negated| match restriction {
        // `date<=` counts as `sent<=` does (Assumption: whether the two
        // give the same hits on mail is not checked).
        Restriction::Sent { comparison, .. } | Restriction::Date { comparison, .. } => {
            match comparison {
                Comparison::AtMost => !negated,
                Comparison::AtLeast => negated,
            }
        }
        _ => false,
    })
}

/// Whether no item the query matches is a Teams message: each branch of an
/// OR needs `kind:email` or a negated `kind:microsoftteams`, and one in any
/// part of an AND is enough, as for `has_end_date`.
pub fn excludes_teams(node: &Node) -> bool {
    every_match(node, false, &|restriction, negated| match restriction {
        Restriction::Kind(KindValue::Email) => !negated,
        Restriction::Kind(KindValue::MicrosoftTeams) => negated,
        _ => false,
    })
}

/// Whether no item the query matches is a Copilot conversation, as far as
/// the query says: each branch of an OR needs a negated `itemclass:`
/// restriction, and one in any part of an AND is enough.
pub fn excludes_copilot(node: &Node) -> bool {
    every_match(node, false, &|restriction, negated| {
        matches!(restriction, Restriction::CopilotClass) && negated
    })
}

/// Whether an `itemclass:` restriction appears in `node`, negated or not.
pub fn has_item_class(node: &Node) -> bool {
    match node {
        Node::Leaf(Leaf {
            kind: LeafKind::Restriction(Restriction::CopilotClass),
            ..
        }) => true,
        Node::Leaf(_) => false,
        Node::Not { inner, .. } | Node::Group { inner, .. } => has_item_class(inner),
        Node::And(children)
        | Node::Or(children)
        | Node::Near {
            operands: children, ..
        } => children.iter().any(has_item_class),
    }
}

/// Whether every branch of the query leaves Copilot conversations out one
/// way or the other: by the negated `itemclass:` restriction, or by
/// leaving Teams items out, since they are found by a Teams search
/// (Observed) and have a Teams item class (Docs; that `kind:email` leaves
/// them out is Derived from those two). A query whose
/// email branch and Teams branch each do so is covered, where
/// `excludes_copilot` and `excludes_teams` alone are not.
pub fn leaves_out_copilot(node: &Node) -> bool {
    every_match(node, false, &|restriction, negated| match restriction {
        Restriction::CopilotClass => negated,
        Restriction::Kind(KindValue::Email) => !negated,
        Restriction::Kind(KindValue::MicrosoftTeams) => negated,
        _ => false,
    })
}

/// Whether every item the query matches is a Copilot conversation, as far
/// as the query says.
pub fn only_copilot(node: &Node) -> bool {
    every_match(node, false, &|restriction, negated| {
        matches!(restriction, Restriction::CopilotClass) && !negated
    })
}

/// Whether the query relies on keywords anywhere, a `NOT` included: any
/// word or phrase, or any `subject:` restriction. For a query-based hold,
/// keyword conditions do not apply reliably to encrypted or partially
/// indexed items (Docs), and an excluding keyword decides what is cleared
/// as much as an including one does (Derived). Only `participants:`,
/// `from:`, `to:`, `cc:`, `bcc:`, `sent`, `date` and `kind:` are the
/// reliable conditions (`docs/SPEC.md` section 6.10).
pub fn relies_on_keywords(node: &Node) -> bool {
    match node {
        Node::Leaf(Leaf {
            kind: LeafKind::Word(_) | LeafKind::Phrase(_),
            ..
        })
        | Node::Leaf(Leaf {
            kind: LeafKind::Restriction(Restriction::Subject { .. }),
            ..
        }) => true,
        Node::Leaf(_) => false,
        Node::Not { inner, .. } | Node::Group { inner, .. } => relies_on_keywords(inner),
        Node::And(children)
        | Node::Or(children)
        | Node::Near {
            operands: children, ..
        } => children.iter().any(relies_on_keywords),
    }
}

/// Whether any `participants:`, `from:`, `to:`, `cc:` or `bcc:`
/// restriction appears in `node`, negated or not.
pub fn has_address_restriction(node: &Node) -> bool {
    match node {
        Node::Leaf(Leaf {
            kind: LeafKind::Restriction(Restriction::Address { .. }),
            ..
        }) => true,
        Node::Leaf(_) => false,
        Node::Not { inner, .. } | Node::Group { inner, .. } => has_address_restriction(inner),
        Node::And(children)
        | Node::Or(children)
        | Node::Near {
            operands: children, ..
        } => children.iter().any(has_address_restriction),
    }
}

/// The column and comparison of every `date>=` and `date<=` restriction in
/// `node`, negated or not, left to right. A hold with a site or OneDrive
/// source refuses each operator until PR 8.0b's comparison over known
/// documents passes it (`docs/SPEC.md` section 3.5), so each is reported on
/// its own.
pub fn date_restrictions(node: &Node) -> Vec<(usize, Comparison)> {
    fn walk(node: &Node, out: &mut Vec<(usize, Comparison)>) {
        match node {
            Node::Leaf(Leaf {
                column,
                kind: LeafKind::Restriction(Restriction::Date { comparison, .. }),
            }) => out.push((*column, *comparison)),
            Node::Leaf(_) => {}
            Node::Not { inner, .. } | Node::Group { inner, .. } => walk(inner, out),
            Node::And(children)
            | Node::Or(children)
            | Node::Near {
                operands: children, ..
            } => {
                for child in children {
                    walk(child, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(node, &mut out);
    out
}

/// Whether every item `node` matches is held to a condition that `holds`
/// decides for one restriction, given whether it is negated. A NOT flips
/// the polarity and swaps AND and OR (De Morgan); words and phrases never
/// hold it.
fn every_match(node: &Node, negated: bool, holds: &dyn Fn(&Restriction, bool) -> bool) -> bool {
    let all = |children: &[Node], negated| {
        !children.is_empty()
            && children
                .iter()
                .all(|child| every_match(child, negated, holds))
    };
    let any = |children: &[Node], negated| {
        children
            .iter()
            .any(|child| every_match(child, negated, holds))
    };
    match node {
        Node::Leaf(Leaf {
            kind: LeafKind::Restriction(restriction),
            ..
        }) => holds(restriction, negated),
        Node::Leaf(_) => false,
        Node::Not { inner, .. } => every_match(inner, !negated, holds),
        Node::Group { inner, .. } => every_match(inner, negated, holds),
        Node::And(children)
        | Node::Near {
            operands: children, ..
        } if negated => all(children, true),
        Node::Or(children) if negated => any(children, true),
        Node::And(children)
        | Node::Near {
            operands: children, ..
        } => any(children, false),
        Node::Or(children) => all(children, false),
    }
}

/// One `NEAR` pair of a query, by columns only: a plan names its operands
/// by where they start, never by their text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NearPair {
    /// The column of `NEAR`.
    pub column: usize,
    pub within: u8,
    /// The columns of the two operands.
    pub operands: [usize; 2],
    /// Under an odd number of `NOT`s, so that what it matches is left out.
    pub excluded: bool,
}

/// Every `NEAR` pair in `node`, left to right.
pub fn near_pairs(node: &Node) -> Vec<NearPair> {
    fn walk(node: &Node, excluded: bool, out: &mut Vec<NearPair>) {
        match node {
            Node::Leaf(_) => {}
            Node::Not { inner, .. } => walk(inner, !excluded, out),
            Node::Group { inner, .. } => walk(inner, excluded, out),
            Node::And(children) | Node::Or(children) => {
                for child in children {
                    walk(child, excluded, out);
                }
            }
            Node::Near {
                column,
                within,
                operands,
            } => out.push(NearPair {
                column: *column,
                within: *within,
                operands: [
                    operands.first().map_or(*column, Node::column),
                    operands.get(1).map_or(*column, Node::column),
                ],
                excluded,
            }),
        }
    }
    let mut out = Vec::new();
    walk(node, false, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_restrictions_are_found_anywhere_with_their_columns() {
        let node =
            parse("a AND (date>=2025-01-01 OR NOT date<=2025-02-01) AND sent>=2025-01-01").unwrap();
        assert_eq!(
            date_restrictions(&node),
            [(8, Comparison::AtLeast), (32, Comparison::AtMost)]
        );
        assert!(date_restrictions(&parse("a AND sent<=2025-01-01").unwrap()).is_empty());
    }

    #[test]
    fn copilot_predicates_follow_and_or_and_not() {
        let class = "itemclass:IPM.SkypeTeams.Message.Copilot*";
        for (query, excludes, only) in [
            (format!("a AND NOT {class}"), true, false),
            (format!("a AND {class}"), false, true),
            (format!("a OR NOT {class}"), false, false),
            (
                format!("(a AND NOT {class}) OR (b AND NOT {class})"),
                true,
                false,
            ),
            (format!("(a AND NOT {class}) OR b"), false, false),
            // De Morgan: NOT (x OR class) leaves the class out; NOT (x AND
            // class) does not.
            (format!("a AND NOT (b OR {class})"), true, false),
            (format!("a AND NOT (b AND {class})"), false, false),
            (format!("a AND NOT (NOT {class})"), false, true),
            (format!("a AND NOT (b OR NOT {class})"), false, true),
            ("a AND kind:microsoftteams".to_owned(), false, false),
        ] {
            assert_eq!(
                leaves_out_copilot(&parse(&query).unwrap()),
                excludes,
                "{query}"
            );
            let node = parse(&query).unwrap();
            assert_eq!(excludes_copilot(&node), excludes, "{query}");
            assert_eq!(only_copilot(&node), only, "{query}");
        }
        // Each branch leaves them out its own way.
        let mixed = format!("a AND (kind:email OR (kind:microsoftteams AND NOT {class}))");
        let node = parse(&mixed).unwrap();
        assert!(leaves_out_copilot(&node));
        assert!(!excludes_copilot(&node) && !excludes_teams(&node));
        assert!(!leaves_out_copilot(
            &parse("a AND (kind:email OR b)").unwrap()
        ));
    }

    #[test]
    fn a_query_excludes_teams_only_when_every_branch_is_email() {
        for (query, excludes) in [
            ("orders-api", false),
            ("orders-api AND kind:email", true),
            ("orders-api AND kind:microsoftteams", false),
            ("orders-api AND NOT kind:microsoftteams", true),
            ("(orders-api AND kind:email) OR billing-api", false),
            ("(orders-api OR billing-api) AND kind:email", true),
            ("orders-api AND NOT kind:email", false),
            // kind:im never shows that Teams messages are left out.
            ("orders-api AND kind:im", false),
            ("orders-api AND NOT kind:im", false),
            ("orders-api AND (kind:im OR kind:email)", false),
        ] {
            assert_eq!(excludes_teams(&parse(query).unwrap()), excludes, "{query}");
        }
    }

    #[test]
    fn a_query_ends_only_when_every_branch_has_a_sent_at_most() {
        for (query, ends) in [
            ("orders-api", false),
            ("orders-api AND sent<=2026-01-31", true),
            ("orders-api AND sent>=2026-01-01", false),
            ("(orders-api AND sent<=2026-01-31) OR billing-api", false),
            ("(orders-api OR billing-api) AND sent<=2026-01-31", true),
            ("orders-api AND NOT sent<=2026-01-31", false),
            ("orders-api AND NOT sent>=2026-01-01", true),
            ("orders-api AND NOT NOT sent<=2026-01-31", true),
            // date counts as sent does.
            ("orders-api AND date<=2026-01-31", true),
            ("orders-api AND date>=2026-01-01", false),
            ("orders-api AND NOT date>=2026-01-01", true),
            ("(orders-api AND date<=2026-01-31) OR billing-api", false),
            ("orders-api AND NOT (sent>=2026-01-01 OR kind:email)", true),
            (
                "orders-api AND NOT (sent>=2026-01-01 AND kind:email)",
                false,
            ),
            (
                "(orders-api AND sent<=2026-01-31) OR (billing-api AND sent<=2026-02-28)",
                true,
            ),
        ] {
            assert_eq!(has_end_date(&parse(query).unwrap()), ends, "{query}");
        }
    }

    fn word(column: usize, text: &str) -> Node {
        Node::Leaf(Leaf {
            column,
            kind: LeafKind::Word(text.into()),
        })
    }

    #[test]
    fn a_near_pair_is_a_node_of_two_leaves() {
        let phrase = |column, text: &str| {
            Node::Leaf(Leaf {
                column,
                kind: LeafKind::Phrase(text.into()),
            })
        };
        assert_eq!(
            parse("\"a1aa\" NEAR(n=10) b2bb").unwrap(),
            Node::Near {
                column: 8,
                within: 10,
                operands: vec![phrase(1, "a1aa"), word(19, "b2bb")],
            }
        );
        let node = parse("NOT (a1aa NEAR(n=3) b2bb) AND (c3cc NEAR(n=50) \"d4dd e5ee\")").unwrap();
        assert_eq!(
            near_pairs(&node),
            [
                NearPair {
                    column: 11,
                    within: 3,
                    operands: [6, 21],
                    excluded: true,
                },
                NearPair {
                    column: 37,
                    within: 50,
                    operands: [32, 48],
                    excluded: false,
                },
            ]
        );
        assert!(near_pairs(&parse("a1aa AND b2bb").unwrap()).is_empty());
        // Two NOTs cancel.
        let twice = parse("NOT NOT (a1aa NEAR(n=3) b2bb)").unwrap();
        assert!(!near_pairs(&twice)[0].excluded);
        // The predicates read a pair as the AND of its operands.
        let pair = parse("a1aa NEAR(n=3) b2bb").unwrap();
        assert!(relies_on_keywords(&pair));
        assert!(!has_address_restriction(&pair));
        assert!(!has_end_date(&pair));
    }

    #[test]
    fn a_near_pair_stands_alone_and_joins_two_words_or_phrases() {
        for (query, column, says) in [
            ("NEAR(n=3) b", 1, "on its left"),
            ("a NEAR(n=3)", 3, "on its right"),
            ("(a) NEAR(n=3) b", 5, "on its left"),
            ("kind:email NEAR(n=3) b", 12, "on its left"),
            ("subject:svc2 NEAR(n=3) b", 14, "on its left"),
            ("a AND NEAR(n=3) b", 7, "on its left"),
            ("a NEAR(n=3) kind:email", 13, "on its right"),
            ("a NEAR(n=3) (b)", 13, "on its right"),
            ("a NEAR(n=3) NOT b", 13, "on its right"),
            ("a NEAR(n=3) AND b", 13, "on its right"),
            ("a NEAR(n=3) NEAR(n=3) b", 13, "on its right"),
            ("a NEAR(n=3) b NEAR(n=3) c", 15, "two operands only"),
            ("(a NEAR(n=3) b NEAR(n=3) c)", 16, "two operands only"),
            ("x AND a NEAR(n=3) b", 9, "parentheses of its own"),
            ("a NEAR(n=3) b AND x", 3, "parentheses of its own"),
            ("a NEAR(n=3) b OR x", 3, "parentheses of its own"),
            ("x OR a NEAR(n=3) b", 8, "parentheses of its own"),
            ("NOT a NEAR(n=3) b", 7, "parentheses of its own"),
            ("(x AND a NEAR(n=3) b)", 10, "parentheses of its own"),
            ("a* NEAR(n=3) b", 1, "a word with a *"),
            ("a NEAR(n=3) b*", 13, "a word with a *"),
            ("a NEAR(n=3) b c", 3, "parentheses of its own"),
        ] {
            let error = parse(query).expect_err(query);
            assert_eq!(error.column, column, "{query}: {error:?}");
            assert!(error.reason.contains(says), "{query}: {}", error.reason);
        }
        for query in [
            "a NEAR(n=3) b",
            "\"a b\" NEAR(n=3) \"c d\"",
            "(a NEAR(n=3) b)",
            "((a NEAR(n=3) b))",
            "NOT (a NEAR(n=3) b)",
            "(a NEAR(n=3) b) AND (c NEAR(n=3) d)",
            "x OR (a NEAR(n=3) b)",
            "(a NEAR(n=3) b) AND participants:alex@contoso.example",
        ] {
            assert!(parse(query).is_ok(), "{query}");
        }
    }

    #[test]
    fn and_binds_tighter_than_or() {
        assert_eq!(
            parse("a1aa OR b2bb AND c3cc").unwrap(),
            Node::Or(vec![
                word(1, "a1aa"),
                Node::And(vec![word(9, "b2bb"), word(18, "c3cc")])
            ])
        );
    }

    #[test]
    fn not_applies_to_the_next_operand_and_groups_nest() {
        assert_eq!(
            parse("NOT NOT (a1aa OR b2bb) AND c3cc").unwrap(),
            Node::And(vec![
                Node::Not {
                    column: 1,
                    inner: Box::new(Node::Not {
                        column: 5,
                        inner: Box::new(Node::Group {
                            column: 9,
                            inner: Box::new(Node::Or(vec![word(10, "a1aa"), word(18, "b2bb")]))
                        })
                    })
                },
                word(28, "c3cc"),
            ])
        );
    }

    #[test]
    fn refusals_and_their_columns() {
        for (query, column) in [
            ("", 1),
            ("   ", 1),
            ("alpha beta", 7),
            ("\"stock\" \"report\"", 9),
            ("a1aa NOT b2bb", 6),
            ("(a1aa", 1),
            ("a1aa)", 5),
            ("((a1aa)", 1),
            ("()", 2),
            ("a1aa AND", 9),
            ("a1aa OR OR b2bb", 9),
            ("AND a1aa", 1),
            ("NOT", 4),
            ("a1aa (b2bb)", 6),
            ("participants:alex@contoso.example retention", 35),
        ] {
            let error = parse(query).expect_err(query);
            assert_eq!(error.column, column, "{query:?}: {error:?}");
        }
        for query in ["alpha beta", "a1aa NOT b2bb", "a1aa (b2bb)"] {
            let error = parse(query).unwrap_err();
            assert!(error.reason.contains("no operator"), "{query}: {error:?}");
        }
        for query in ["(a1aa", "a1aa)"] {
            let error = parse(query).unwrap_err();
            assert!(error.reason.contains("unbalanced"), "{query}: {error:?}");
        }
    }

    #[test]
    fn nesting_is_bounded() {
        let ok = format!("{}a1aa{}", "(".repeat(MAX_DEPTH), ")".repeat(MAX_DEPTH));
        assert!(parse(&ok).is_ok());
        let deep = format!(
            "{}a1aa{}",
            "(".repeat(MAX_DEPTH + 1),
            ")".repeat(MAX_DEPTH + 1)
        );
        assert!(parse(&deep).unwrap_err().reason.contains("nested"));
        let nots = format!("{}a1aa", "NOT ".repeat(100_000));
        assert!(parse(&nots).unwrap_err().reason.contains("nested"));
        let parens = "(".repeat(100_000);
        assert!(parse(&parens).is_err());
    }

    #[test]
    fn keyword_reliance_counts_words_phrases_and_subject_even_under_not() {
        for (query, expected) in [
            ("\"orders-api\"", true),
            ("orders", true),
            ("sent>=2025-01-01 AND NOT orders", true),
            ("participants:alex@contoso.example AND subject:\"q3\"", true),
            ("NOT subject:q3 AND kind:email", true),
            (
                "participants:alex@contoso.example AND sent>=2025-01-01",
                false,
            ),
            (
                "to:alex@contoso.example OR cc:sam@contoso.example OR bcc:kim@contoso.example",
                false,
            ),
            (
                "date>=2025-01-01 AND kind:email AND NOT from:alex@contoso.example",
                false,
            ),
        ] {
            assert_eq!(
                relies_on_keywords(&parse(query).unwrap()),
                expected,
                "{query}"
            );
        }
    }
}

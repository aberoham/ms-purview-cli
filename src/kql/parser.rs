//! A recursive-descent parser for the guard's KQL subset
//! (`docs/SPEC.md` section 6.3):
//!
//! ```text
//! query   = or_expr EOF
//! or_expr = and_expr { "OR" and_expr }
//! and_expr= unary { "AND" unary }
//! unary   = "NOT" unary | primary
//! primary = "(" or_expr ")" | restriction | phrase | word
//! ```
//!
//! Two operands with no operator between them (juxtaposition) are
//! refused, as is nesting deeper than `MAX_DEPTH`.

use super::lexer::{tokens, Comparison, KindValue, KqlError, Restriction, Token, TokenKind};

/// The deepest nesting of parentheses and `NOT` the parser accepts, so that
/// a hostile query cannot exhaust the stack.
pub const MAX_DEPTH: usize = 64;

/// A node of the syntax tree. Every node knows the column it starts at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    Leaf(Leaf),
    Not { column: usize, inner: Box<Node> },
    And(Vec<Node>),
    Or(Vec<Node>),
    Group { column: usize, inner: Box<Node> },
}

impl Node {
    pub fn column(&self) -> usize {
        match self {
            Self::Leaf(leaf) => leaf.column,
            Self::Not { column, .. } | Self::Group { column, .. } => *column,
            Self::And(children) | Self::Or(children) => children.first().map_or(1, Node::column),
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
        Ok(Node::Leaf(Leaf { column, kind }))
    }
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
        Node::And(children) | Node::Or(children) => children.iter().any(has_item_class),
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
        Node::And(children) | Node::Or(children) => children.iter().any(relies_on_keywords),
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
        Node::And(children) | Node::Or(children) => children.iter().any(has_address_restriction),
    }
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
        Node::And(children) if negated => all(children, true),
        Node::Or(children) if negated => any(children, true),
        Node::And(children) => any(children, false),
        Node::Or(children) => all(children, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

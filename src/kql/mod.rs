//! The guard against generic tenant-wide searches (`docs/SPEC.md`
//! section 6.3): a lexer and a recursive-descent parser for a small subset
//! of the Keyword Query Language (KQL), term and address classification,
//! the narrowing verdict, and the builder behind the query flags.
//!
//! `purview kql` runs it locally; the write commands of phase 2 run
//! `guard::enforce` before sign-in on a query from the command line.

pub mod build;
pub mod classify;
pub mod guard;
pub mod lexer;
pub mod parser;

pub use guard::{analyse, enforce, Analysis, GuardConfig, Override};

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;

    use super::build::{build, Kind, QueryFlags};
    use super::classify::TermLists;
    use super::*;
    use crate::error::PurviewError;

    fn verdict(kql: &str) -> bool {
        analyse(kql, &GuardConfig::default())
            .unwrap_or_else(|error| panic!("{kql}: {error}"))
            .narrowed
    }

    fn not_understood(kql: &str) -> bool {
        matches!(
            analyse(kql, &GuardConfig::default()),
            Err(PurviewError::KqlNotUnderstood { .. })
        )
    }

    fn date(text: &str) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
    }

    /// One table for both forms: the flags must build exactly the raw
    /// KQL, and both get the verdict.
    #[test]
    fn the_flags_and_raw_kql_get_the_same_verdicts() {
        let terms = |values: &[&str]| values.iter().map(|value| (*value).to_owned()).collect();
        let cases: Vec<(QueryFlags, &str, bool)> = vec![
            (
                QueryFlags {
                    terms: terms(&["orders-api"]),
                    participants: terms(&["alex@contoso.example"]),
                    ..QueryFlags::default()
                },
                "\"orders-api\" AND participants:alex@contoso.example",
                true,
            ),
            (
                QueryFlags {
                    terms: terms(&["orders-api"]),
                    ..QueryFlags::default()
                },
                "\"orders-api\"",
                true,
            ),
            (
                QueryFlags {
                    terms: terms(&["retention"]),
                    ..QueryFlags::default()
                },
                "\"retention\"",
                false,
            ),
            (
                QueryFlags {
                    terms: terms(&["retention"]),
                    participants: terms(&["alex@contoso.example"]),
                    ..QueryFlags::default()
                },
                "\"retention\" AND participants:alex@contoso.example",
                true,
            ),
            (
                QueryFlags {
                    terms: terms(&["orders-api", "retention"]),
                    ..QueryFlags::default()
                },
                "(\"orders-api\" OR \"retention\")",
                false,
            ),
            (
                QueryFlags {
                    terms: terms(&["orders-api", "retention"]),
                    participants: terms(&["alex@contoso.example", "sam@contoso.example"]),
                    ..QueryFlags::default()
                },
                "(\"orders-api\" OR \"retention\") AND (participants:alex@contoso.example OR \
                 participants:sam@contoso.example)",
                true,
            ),
            (
                QueryFlags {
                    participants: terms(&["alex@contoso.example"]),
                    ..QueryFlags::default()
                },
                "participants:alex@contoso.example",
                true,
            ),
            (
                QueryFlags {
                    since: date("2025-01-01"),
                    until: date("2025-12-31"),
                    ..QueryFlags::default()
                },
                "sent>=2025-01-01 AND sent<=2025-12-31",
                false,
            ),
            (
                QueryFlags {
                    kind: Some(Kind::Email),
                    ..QueryFlags::default()
                },
                "kind:email",
                false,
            ),
            (
                QueryFlags {
                    kind: Some(Kind::Teams),
                    terms: terms(&["PagerDuty"]),
                    ..QueryFlags::default()
                },
                "\"PagerDuty\" AND kind:microsoftteams",
                true,
            ),
            (
                QueryFlags {
                    exclude_from: terms(&["noreply@notify.example"]),
                    ..QueryFlags::default()
                },
                "NOT from:noreply@notify.example",
                false,
            ),
            (
                QueryFlags {
                    terms: terms(&["follow-up meeting"]),
                    exclude_from: terms(&["noreply@notify.example"]),
                    ..QueryFlags::default()
                },
                "\"follow-up meeting\" AND NOT from:noreply@notify.example",
                false,
            ),
            (
                QueryFlags {
                    terms: terms(&["orders-api migration"]),
                    since: date("2025-01-01"),
                    kind: Some(Kind::Email),
                    exclude_from: terms(&["noreply@notify.example"]),
                    ..QueryFlags::default()
                },
                "\"orders-api migration\" AND sent>=2025-01-01 AND kind:email AND NOT \
                 from:noreply@notify.example",
                true,
            ),
        ];
        for (flags, raw, narrowed) in cases {
            let built = build(&flags).unwrap();
            assert_eq!(built, raw);
            assert_eq!(verdict(&built), narrowed, "{raw}");
            let raw_flags = QueryFlags {
                kql: Some(raw.to_owned()),
                ..QueryFlags::default()
            };
            assert_eq!(verdict(&build(&raw_flags).unwrap()), narrowed, "{raw}");
        }
    }

    #[test]
    fn every_grammar_production_is_accepted() {
        for kql in [
            "orders-api",
            "\"orders-api migration\"",
            "orders-api*",
            "a1aa OR b2bb",
            "a1aa AND b2bb",
            "NOT a1aa",
            "NOT NOT a1aa",
            "(a1aa)",
            "((a1aa OR b2bb) AND (c3cc OR NOT d4dd))",
            "participants:alex@contoso.example",
            "PARTICIPANTS:Alex@Contoso.example",
            "from:alex@contoso.example",
            "to:alex@contoso.example",
            "cc:alex@contoso.example",
            "bcc:alex@contoso.example",
            "subject:\"stock report\"",
            "subject:orders-api",
            "subject:orders-api*",
            "Subject:retention",
            "kind:email",
            "kind:microsoftteams",
            "sent>=2025-01-01",
            "sent<=2025-01-01",
            "Sent>=2025-01-01",
            "a1aa AND\tb2bb\nOR c3cc",
            "a1aa NEAR(n=1) b2bb",
            "\"a1aa b2bb\" NEAR(n=50) c3cc",
            "(a1aa NEAR(n=3) b2bb) AND kind:email",
        ] {
            assert!(analyse(kql, &GuardConfig::default()).is_ok(), "{kql}");
        }
    }

    #[test]
    fn every_refused_construct_is_not_understood() {
        for kql in [
            // Juxtaposition.
            "orders-api retention",
            "\"stock\" \"report\"",
            "orders-api NOT retention",
            "(orders-api) retention",
            // Lower-case operators and NEAR.
            "orders-api and retention",
            "orders-api or retention",
            "not orders-api",
            "orders-api Or retention",
            "orders-api NEAR retention",
            "orders-api near retention",
            "orders-api ONEAR retention",
            "orders-api NEAR(3) retention",
            "orders-api NEAR(n=0) retention",
            "orders-api NEAR(n=51) retention",
            "orders-api ONEAR(n=3) retention",
            "orders-api NEAR(n=3) retention NEAR(n=3) svc2",
            "svc2 AND orders-api NEAR(n=3) retention",
            "participants:alex@contoso.example NEAR(n=3) retention",
            // Prefix operators.
            "-retention",
            "+retention",
            "orders-api AND -retention",
            // property:(…), unknown properties, comparisons.
            "participants:(alex@contoso.example OR sam@contoso.example)",
            "subject:(retention)",
            "body:\"stock report\"",
            "body:retention",
            "recipients:alex@contoso.example",
            "title:retention",
            "size>1000",
            "sent=2025-01-01",
            "sent>2025-01-01",
            "sent<2025-01-01",
            "sent:2025-01-01",
            "sent>=2025-01-01..2025-02-01",
            "subject=retention",
            // Wildcards.
            "ord*ers",
            "*orders",
            "orders**",
            "\"orders*\"",
            "participants:*@contoso.example",
            "participants:alex*@contoso.example",
            "from:*@contoso.example",
            // Addresses.
            "participants:contoso.example",
            "participants:@contoso.example",
            "participants:\"Alex Wilber\"",
            "participants:\"alex*@contoso.example\"",
            "date=2025-01-01",
            "participants:alex",
            // Quotes and parentheses.
            "\"orders-api",
            "orders-api\"",
            "\"\"",
            "(orders-api",
            "orders-api)",
            "(orders-api))",
            "()",
            // Empty and dangling.
            "",
            " ",
            "orders-api AND",
            "OR orders-api",
            "NOT",
            // Other syntax.
            "orders-api~",
            "orders-api^2",
            "kind:sms",
            "1..5",
            "“orders-api”",
        ] {
            assert!(not_understood(kql), "{kql:?}");
        }
    }

    /// Issue 81: two or more participants alone, on a query that can
    /// match Teams, is warned about; the verdict is unchanged.
    #[test]
    fn participants_alone_on_a_teams_query_are_warned_about() {
        let config = GuardConfig::default();
        let (a, b) = (
            "participants:alex@contoso.example",
            "participants:sam@contoso.example",
        );
        for (kql, warned) in [
            (format!("{a} AND {b} AND kind:microsoftteams"), true),
            (format!("{a} AND {b}"), true),
            (format!("({a} AND {b}) AND sent>=2026-01-01"), true),
            (format!("({a} AND {b}) OR orders-api"), true),
            // A term required on every branch holds each of them.
            (format!("orders-api AND ({a} AND {b} OR svc2)"), false),
            (format!("meeting AND ({a} AND {b} OR svc2)"), true),
            // Two participants required across an OR.
            (
                format!("{a} AND ({b} OR participants:kim@contoso.example)"),
                true,
            ),
            // Only the mail branch has the pair.
            (
                format!("(kind:email AND {a} AND {b}) OR (kind:microsoftteams AND orders-api)"),
                false,
            ),
            (format!("{a} AND {b} AND (orders-api OR meeting)"), true),
            // A generic word holds nothing, and neither does an exclusion.
            (format!("{a} AND {b} AND meeting"), true),
            (
                format!("{a} AND {b} AND NOT from:kim@contoso.example"),
                true,
            ),
            // One participant, or the same one twice.
            (a.to_owned(), false),
            (
                format!(
                    "{a} AND {}",
                    a.to_uppercase().replace("PARTICIPANTS", "participants")
                ),
                false,
            ),
            // A sender or specific text beside them.
            (format!("{a} AND {b} AND from:alex@contoso.example"), false),
            (format!("{a} AND {b} AND orders-api"), false),
            (format!("{a} AND {b} AND subject:orders-api"), false),
            (format!("{a} AND {b} AND (orders-api OR svc2)"), false),
            // An OR of participants is not a conjunction of them.
            (format!("{a} OR {b}"), false),
            // No Teams messages can match.
            (format!("{a} AND {b} AND kind:email"), false),
            (format!("{a} AND {b} AND NOT kind:microsoftteams"), false),
            (
                format!("{a} AND {b} AND NOT (kind:microsoftteams OR subject:meeting)"),
                false,
            ),
        ] {
            assert_eq!(
                guard::participants_warning(&kql, &config).is_some(),
                warned,
                "{kql}"
            );
            assert!(analyse(&kql, &config).is_ok(), "{kql}");
            // The branches agree with the parser's rule for the whole query.
            if parser::excludes_teams(&parser::parse(&kql).unwrap()) {
                assert!(!warned, "{kql}");
            }
        }
        assert!(guard::participants_warning("not ( kql", &config).is_none());
    }

    #[test]
    fn every_verdict_row() {
        // Specific phrase or word, and subject: with a specific value.
        assert!(verdict("\"orders-api migration\""));
        assert!(verdict("orders-api"));
        assert!(verdict("subject:orders-api"));
        assert!(verdict("subject:\"orders-api migration\""));
        // participants: with a valid address.
        assert!(verdict("participants:alex@contoso.example"));
        // Generic text, from:, to:, cc:, bcc:, kind:, sent.
        assert!(!verdict("\"retention\""));
        assert!(!verdict("retention"));
        assert!(!verdict("subject:retention"));
        assert!(!verdict("from:alex@contoso.example"));
        assert!(!verdict("to:alex@contoso.example"));
        assert!(!verdict("cc:alex@contoso.example"));
        assert!(!verdict("bcc:alex@contoso.example"));
        assert!(!verdict("kind:email"));
        assert!(!verdict("sent>=2025-01-01"));
        // NOT x, whatever x is.
        assert!(!verdict("NOT \"orders-api\""));
        assert!(!verdict("NOT participants:alex@contoso.example"));
        assert!(!verdict("NOT NOT \"orders-api\""));
        // AND: any child.
        assert!(verdict("retention AND participants:alex@contoso.example"));
        assert!(verdict("kind:email AND orders-api AND sent>=2025-01-01"));
        assert!(!verdict("retention AND kind:email AND sent>=2025-01-01"));
        // OR: every child.
        assert!(verdict("orders-api OR participants:alex@contoso.example"));
        assert!(!verdict("orders-api OR retention"));
        assert!(!verdict("participants:alex@contoso.example OR kind:email"));
        // Parentheses: the inner node.
        assert!(verdict("(orders-api)"));
        assert!(!verdict("(retention)"));
        // The section's examples.
        assert!(verdict(
            "\"retention\" AND participants:alex@contoso.example"
        ));
        assert!(!verdict(
            "(participants:alex@contoso.example OR kind:email) AND \"retention\""
        ));
    }

    /// A NEAR pair is read as the AND of its operands (it matches a
    /// subset of what that AND matches; Derived, `docs/api-notes.md`).
    #[test]
    fn a_near_pair_is_narrowed_as_the_and_of_its_operands() {
        for (near, and) in [
            ("orders-api NEAR(n=5) retention", "orders-api AND retention"),
            ("retention NEAR(n=5) orders-api", "retention AND orders-api"),
            ("retention NEAR(n=5) meeting", "retention AND meeting"),
            (
                "\"stock report\" NEAR(n=5) svc2",
                "\"stock report\" AND svc2",
            ),
            (
                "NOT (orders-api NEAR(n=5) svc2)",
                "NOT (orders-api AND svc2)",
            ),
            (
                "(retention NEAR(n=5) meeting) OR svc2",
                "(retention AND meeting) OR svc2",
            ),
            (
                "(retention NEAR(n=5) meeting) AND participants:alex@contoso.example",
                "(retention AND meeting) AND participants:alex@contoso.example",
            ),
        ] {
            let config = GuardConfig::default();
            let (near, and) = (
                analyse(near, &config).unwrap(),
                analyse(and, &config).unwrap(),
            );
            assert_eq!(near.narrowed, and.narrowed, "{}", near.kql);
            assert_eq!(near.unnarrowed_at, and.unnarrowed_at, "{}", near.kql);
            assert_eq!(near.leaves.len(), and.leaves.len(), "{}", near.kql);
            assert_eq!(near.near.len(), 1, "{}", near.kql);
            assert!(and.near.is_empty());
        }
        // The participants warning reads it as the AND too.
        let config = GuardConfig::default();
        let (a, b) = (
            "participants:alex@contoso.example",
            "participants:sam@contoso.example",
        );
        assert!(guard::participants_warning(
            &format!("{a} AND {b} AND (meeting NEAR(n=3) notes)"),
            &config
        )
        .is_some());
        assert!(guard::participants_warning(
            &format!("{a} AND {b} AND (svc2 NEAR(n=3) notes)"),
            &config
        )
        .is_none());
    }

    /// NEAR is accepted only on a search with named sources: no other
    /// override admits it, and the refusal names the column only.
    #[test]
    fn near_needs_a_search_with_named_sources() {
        let config = GuardConfig::default();
        let kql = "Brindlewick NEAR(n=4) \"orders-api\"";
        let named = enforce(kql, &config, Override::Named).unwrap();
        assert_eq!(named.near.len(), 1);
        for allow in [
            Override::None,
            Override::AllowGeneric {
                reason: "legal hold review",
            },
        ] {
            let error = enforce(kql, &config, allow).unwrap_err();
            assert_eq!(error.metadata(), ("NearNeedsNamedSources", 0));
            let message = error.to_string();
            assert!(message.contains("column 13"), "{message}");
            for word in ["Brindlewick", "orders-api"] {
                assert!(!message.contains(word), "{message}");
            }
        }
        // A query that is not understood stays KqlNotUnderstood, and one
        // without NEAR is unchanged.
        assert!(matches!(
            enforce("a NEAR(n=0) b", &config, Override::Named),
            Err(PurviewError::KqlNotUnderstood { .. })
        ));
        assert!(enforce("orders-api", &config, Override::None).is_ok());
        // The plan names the operands by column and the distance.
        let lines = guard::near_lines(&named.near);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].starts_with(
                "NEAR(n=4) at column 13: this pair matches only items where the operands at \
                 columns 1 and 23 are at most 4 words apart"
            ),
            "{}",
            lines[0]
        );
        assert!(!lines[0].contains("Brindlewick"));
        let negated = guard::near_lines_of("svc2 AND NOT (a1aa NEAR(n=2) b2bb)");
        assert!(negated[0].starts_with("NEAR(n=2) at column 20, under NOT: this pair"));
        let twice = guard::near_lines_of("svc2 AND NOT NOT (a1aa NEAR(n=2) b2bb)");
        assert!(twice[0].starts_with("NEAR(n=2) at column 24: this pair"));
        // A pair in one branch of an OR is described as the pair alone.
        let branch = guard::near_lines_of("svc2 OR (a1aa NEAR(n=2) b2bb)");
        assert!(branch[0].contains("this pair matches only items"));
        assert!(guard::near_lines_of("not ( kql").is_empty());
        assert!(guard::near_lines_of("orders-api").is_empty());
        // The JSON of a query without NEAR has no near key.
        let plain = serde_json::to_value(analyse("orders-api", &config).unwrap()).unwrap();
        assert!(plain.get("near").is_none());
    }

    #[test]
    fn the_unnarrowed_branch_is_located() {
        let at = |kql: &str| analyse(kql, &GuardConfig::default()).unwrap().unnarrowed_at;
        assert_eq!(at("orders-api"), None);
        assert_eq!(at("retention"), Some(1));
        assert_eq!(at("orders-api OR retention"), Some(15));
        assert_eq!(at("orders-api OR (retention AND kind:email)"), Some(16));
        assert_eq!(at("orders-api OR NOT svc2"), Some(15));
        // An AND with nothing narrowing points at the term, not at the
        // date that comes first or at the AND itself.
        assert_eq!(at("sent>=2025-01-01 AND retention"), Some(22));
        assert_eq!(at("retention AND sent>=2025-01-01"), Some(1));
        assert_eq!(
            at("sent>=2025-01-01 AND (retention OR orders-api)"),
            Some(23)
        );
        assert_eq!(at("kind:email AND sent>=2025-01-01"), Some(1));
    }

    #[test]
    fn an_excluded_sender_is_not_told_to_become_a_participant() {
        let leaves = analyse(
            "orders-api AND NOT from:bot@contoso.example AND from:sam@contoso.example",
            &GuardConfig::default(),
        )
        .unwrap()
        .leaves;
        assert!(leaves[1].negated);
        assert!(
            leaves[1].reason.starts_with("an exclusion"),
            "{}",
            leaves[1].reason
        );
        assert!(!leaves[2].negated);
        assert!(leaves[2].reason.contains("participants:x AND from:x"));
    }

    #[test]
    fn two_nots_cancel_in_the_reason_but_not_in_the_verdict() {
        let reason = |kql: &str, index: usize| {
            let leaves = analyse(kql, &GuardConfig::default()).unwrap().leaves;
            (leaves[index].negated, leaves[index].reason.clone())
        };
        let (negated, text) = reason("orders-api AND NOT NOT from:sam@contoso.example", 1);
        assert!(negated);
        assert!(text.contains("participants:x AND from:x"), "{text}");
        let kql = "orders-api AND NOT (from:a@contoso.example OR NOT from:b@contoso.example)";
        assert!(reason(kql, 1).1.starts_with("an exclusion"));
        assert!(reason(kql, 2).0);
        assert!(reason(kql, 2).1.contains("participants:x AND from:x"));
    }

    #[test]
    fn address_reasons_follow_the_property_and_the_not() {
        let leaf = |kql: &str| {
            let leaves = analyse(kql, &GuardConfig::default()).unwrap().leaves;
            (leaves[1].class, leaves[1].reason.clone())
        };
        let (class, reason) = leaf("retention AND NOT participants:sam@contoso.example");
        assert_eq!(class, "not narrowing");
        assert!(reason.contains("under a NOT"), "{reason}");
        let (_, reason) = leaf("retention AND cc:sam@contoso.example");
        assert!(reason.ends_with("participants:x AND cc:x"), "{reason}");
    }

    #[test]
    fn a_group_of_filters_is_not_where_the_refusal_points() {
        let at = |kql: &str| analyse(kql, &GuardConfig::default()).unwrap().unnarrowed_at;
        assert_eq!(at("kind:email AND (kind:email) AND retention"), Some(33));
        // An OR with a participants: branch points at its branch that fails.
        assert_eq!(
            at("sent>=2025-01-01 AND (participants:alex@contoso.example OR kind:email)"),
            Some(60)
        );
    }

    #[test]
    fn the_refusal_offers_agreed_term() {
        let analysis = analyse("retention", &GuardConfig::default()).unwrap();
        let message = guard::generic_query(&analysis).to_string();
        assert!(message.contains("--agreed-term"), "{message}");
    }

    #[test]
    fn the_plan_names_only_the_uncommon_words_that_narrow() {
        let words = |kql: &str| {
            analyse(kql, &GuardConfig::default())
                .unwrap()
                .uncommon_words()
        };
        assert_eq!(
            words("Brindlewick OR \"brwick deals\""),
            ["Brindlewick", "brwick"]
        );
        // A negated word narrows nothing, and a word decided by another
        // rule is not named.
        assert!(words("orders-api AND NOT Brindlewick").is_empty());
        assert!(words("orders-api OR retention").is_empty());
        assert_eq!(words("Brindlewick OR Brindlewick"), ["Brindlewick"]);
        assert_eq!(words("\"DOESN'T\u{2013}Brindlewick\""), ["Brindlewick"]);
    }

    #[test]
    fn configured_terms_change_the_verdict() {
        let config = GuardConfig {
            lists: TermLists::new(&["Slack".to_owned()], &["orders-api".to_owned()]),
        };
        let narrowed = |kql: &str| analyse(kql, &config).unwrap().narrowed;
        assert!(narrowed("Slack"));
        assert!(narrowed("subject:slack"));
        assert!(!narrowed("\"orders-api\""));
        // A product name that is also a common word needs the list.
        assert!(!verdict("Slack"));
        // One that is not a common word does not.
        assert!(verdict("Okta"));
        // An agreed term counts for the one command it is given to.
        let agreed = GuardConfig::default().with_agreed(&["Silver Lantern".to_owned()]);
        assert!(analyse("\"silver lantern\"", &agreed).unwrap().narrowed);
        assert!(!verdict("\"silver lantern\""));
        // The generic list wins over an agreed term.
        let both = config.with_agreed(&["orders-api".to_owned()]);
        assert!(!analyse("\"orders-api\"", &both).unwrap().narrowed);
    }

    /// Every guard bypass that the reviews of the first specification
    /// found, each refused.
    #[test]
    fn the_v1_bypasses_are_refused() {
        // Zero free-text terms passed vacuously.
        assert!(!verdict("kind:email"));
        assert!(!verdict("sent>=2020-01-01"));
        assert!(!verdict("NOT from:a@contoso.example"));
        // Content properties skipped classification.
        assert!(!verdict("subject:retention"));
        assert!(not_understood("body:\"stock report\""));
        // A negated specific term matched almost everything.
        assert!(!verdict("NOT \"orders-api\""));
        // Negated participants, and a participant in a mixed OR.
        assert!(!verdict("NOT participants:alex@contoso.example"));
        assert!(!verdict("NOT (participants:alex@contoso.example)"));
        assert!(!verdict(
            "(participants:alex@contoso.example OR kind:email) AND \"retention\""
        ));
        // A participant ORed with a generic term at the top.
        assert!(!verdict(
            "\"retention\" OR participants:alex@contoso.example"
        ));
        // Wildcard and bare-domain participants.
        assert!(not_understood("participants:*@contoso.example"));
        assert!(not_understood("participants:contoso.example"));
        // from:, to:, cc: and recipients: counted as narrowing.
        assert!(!verdict("retention AND from:alex@contoso.example"));
        assert!(!verdict("retention AND to:alex@contoso.example"));
        assert!(!verdict("retention AND cc:alex@contoso.example"));
        assert!(not_understood("recipients:alex@contoso.example"));
        // Heuristic false specifics.
        assert!(!verdict("\"CONTRACT\""));
        assert!(!verdict("\"RETENTION\""));
        assert!(!verdict("\"2025 contract\""));
        assert!(!verdict("\"follow-up meeting\""));
        // Plain multi-word phrases.
        assert!(!verdict("\"stock report\""));
        assert!(!verdict("\"retention policy\""));
        // A tokenizer could not see precedence, NOT scope or nesting.
        assert!(verdict(
            "orders-api OR retention AND participants:alex@contoso.example"
        ));
        assert!(!verdict(
            "retention AND participants:alex@contoso.example OR retention"
        ));
        assert!(!verdict("NOT orders-api AND NOT svc2-api"));
        assert!(!verdict("((orders-api OR (retention)))"));
        // Syntax KQL would read differently, refused outright.
        assert!(not_understood("orders-api retention"));
        assert!(not_understood("orders-api or retention"));
        assert!(not_understood("orders-api -retention"));
        assert!(not_understood("orders-api NEAR retention"));
        assert!(not_understood("participants:(alex@contoso.example)"));
        assert!(not_understood("ord*ers"));
        assert!(not_understood("\"orders-api"));
        assert!(not_understood("(orders-api"));
    }

    #[test]
    fn a_named_search_skips_only_the_generic_term_rule() {
        let config = GuardConfig::default();
        let named = enforce("retention", &config, Override::Named).unwrap();
        assert!(!named.narrowed);
        assert!(matches!(
            enforce("retention more", &config, Override::Named),
            Err(PurviewError::KqlNotUnderstood { .. })
        ));
        let address = ["\"https", "://contoso.example/a\""].concat();
        assert!(enforce(&address, &config, Override::Named).is_err());
    }

    #[test]
    fn the_override_needs_a_reason_and_never_covers_a_parse_error() {
        let config = GuardConfig::default();
        let allow = |reason| Override::AllowGeneric { reason };
        assert!(enforce("orders-api", &config, Override::None).is_ok());
        assert!(matches!(
            enforce("retention", &config, Override::None),
            Err(PurviewError::GenericQuery(_))
        ));
        let overridden = enforce("retention", &config, allow("legal hold review")).unwrap();
        assert!(!overridden.narrowed);
        for reason in ["", "  \t"] {
            let error = enforce("retention", &config, allow(reason)).unwrap_err();
            assert_eq!(error.metadata().0, "CommandFailed");
            assert!(error.to_string().contains("--reason"));
            assert!(enforce("orders-api", &config, allow(reason)).is_err());
        }
        assert!(matches!(
            enforce("retention more", &config, allow("legal hold review")),
            Err(PurviewError::KqlNotUnderstood { .. })
        ));
    }

    #[test]
    fn the_refusal_names_a_column_and_never_the_query() {
        let analysis = analyse("orders-api OR confidential", &GuardConfig::default()).unwrap();
        let message = guard::generic_query(&analysis).to_string();
        assert!(message.contains("column 15"), "{message}");
        assert!(!message.contains("confidential"), "{message}");
        assert_eq!(
            guard::generic_query(&analysis).metadata(),
            ("GenericQuery", 0)
        );
    }

    #[test]
    fn guard_config_reads_the_lists_and_refuses_wrong_types() {
        let extra = |value: serde_json::Value| {
            value
                .as_object()
                .unwrap()
                .clone()
                .into_iter()
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        let config = GuardConfig::from_config(&extra(serde_json::json!({
            "guard": {"specific_terms": ["Okta"], "generic_terms": null}
        })))
        .unwrap();
        assert!(analyse("okta", &config).unwrap().narrowed);
        for value in [
            serde_json::json!({}),
            serde_json::json!({"guard": null}),
            serde_json::json!({"guard": {}}),
        ] {
            assert_eq!(
                GuardConfig::from_config(&extra(value)).unwrap(),
                GuardConfig::default()
            );
        }
        for value in [
            serde_json::json!({"guard": []}),
            serde_json::json!({"guard": {"specific_terms": "Okta"}}),
            serde_json::json!({"guard": {"generic_terms": [1]}}),
            serde_json::json!({"guard": {"specific_terms": [" "]}}),
        ] {
            assert!(GuardConfig::from_config(&extra(value)).is_err());
        }
    }
}

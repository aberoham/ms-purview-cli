//! `purview kql` in-process: the guard's verdict, its output shapes, and
//! the configured term lists. The command is local, so every `Env` here
//! keeps the unreachable Graph and identity-platform hosts of
//! `Env::in_memory()`: a network call would fail the command.

use std::path::Path;

use ms_purview_cli::cli::execute_with;
use ms_purview_cli::env::{Captured, Env};
use ms_purview_cli::kql::classify::BUILT_IN_GENERIC;
use serde_json::Value;

const SMOKE: &[&str] = &[
    "kql",
    "--term",
    "orders-api",
    "--participant",
    "alex@contoso.example",
];

fn env_with_config(dir: &Path, config: Option<&str>) -> (Env, Captured) {
    let (mut env, captured) = Env::in_memory();
    // A configuration directory exists only when there is a config.json,
    // created private, as the tool keeps it.
    let dir = dir.join("config");
    if let Some(config) = config {
        std::fs::create_dir(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        std::fs::write(dir.join("config.json"), config).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.join("config.json"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
    }
    env.config_dir = Some(dir);
    (env, captured)
}

async fn run(config: Option<&str>, args: &[&str]) -> (i32, String, String, Option<Value>) {
    let dir = tempfile::tempdir().unwrap();
    let (env, captured) = env_with_config(dir.path(), config);
    let mut argv = vec!["purview"];
    argv.extend_from_slice(args);
    let outcome = execute_with(env, argv).await;
    (
        outcome.exit_code,
        captured.stdout.text(),
        captured.stderr.text(),
        outcome.stdout_value,
    )
}

#[tokio::test]
async fn the_release_smoke_test_is_narrowed() {
    let (code, stdout, stderr, _) = run(None, SMOKE).await;
    assert_eq!(code, 0, "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines.first(),
        Some(&"kql: \"orders-api\" AND participants:alex@contoso.example")
    );
    assert!(lines[1].starts_with("COLUMN  FIELD"), "{stdout}");
    assert!(lines[2].contains("specific"), "{stdout}");
    assert!(lines[3].contains("narrowing"), "{stdout}");
    assert_eq!(lines.last(), Some(&"verdict: narrowed"));
}

#[tokio::test]
async fn json_success_is_the_results_envelope() {
    let mut args = vec!["--json"];
    args.extend_from_slice(SMOKE);
    let (code, stdout, stderr, value) = run(None, &args).await;
    assert_eq!(code, 0, "{stderr}");
    let value = value.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap(), value);
    assert_eq!(value["count"], 1);
    let results = &value["results"];
    assert_eq!(
        results["kql"],
        "\"orders-api\" AND participants:alex@contoso.example"
    );
    assert_eq!(results["narrowed"], true);
    assert!(results.get("unnarrowedAt").is_none());
    assert_eq!(results["leaves"][0]["field"], "term");
    assert_eq!(results["leaves"][0]["class"], "specific");
    assert_eq!(results["leaves"][0]["rule"], 6);
    assert_eq!(results["leaves"][1]["field"], "participants");
    assert_eq!(results["leaves"][1]["class"], "narrowing");
    assert_eq!(results["leaves"][1]["column"], 18);
}

#[tokio::test]
async fn a_generic_query_prints_its_report_then_fails() {
    let (code, stdout, stderr, value) = run(None, &["kql", "--term", "retention"]).await;
    assert_eq!(code, 1);
    assert!(value.is_none());
    assert!(stdout.contains("generic"), "{stdout}");
    assert!(stdout.ends_with("verdict: not narrowed\n"), "{stdout}");
    assert!(
        stderr.starts_with("Error: the query is not narrowed: the branch at column 1"),
        "{stderr}"
    );
    assert!(!stderr.contains("retention"), "{stderr}");
}

#[tokio::test]
async fn a_generic_query_under_json_is_one_document_with_the_analysis() {
    for args in [
        &["--json", "kql", "--term", "retention"][..],
        &["--json", "--results-only", "kql", "--term", "retention"][..],
    ] {
        let (code, stdout, stderr, value) = run(None, args).await;
        assert_eq!(code, 1);
        assert!(stderr.is_empty(), "{stderr}");
        let value = value.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap(), value);
        assert_eq!(value["error"]["code"], "GenericQuery");
        assert_eq!(value["error"]["status"], 0);
        assert_eq!(value["analysis"]["narrowed"], false);
        assert_eq!(value["analysis"]["unnarrowedAt"], 1);
        assert_eq!(value["analysis"]["leaves"][0]["rule"], 8);
        assert!(value.get("results").is_none());
    }
}

#[tokio::test]
async fn a_query_outside_the_grammar_is_an_error_naming_only_the_column() {
    let (code, stdout, stderr, value) =
        run(None, &["--json", "kql", "--kql", "orders-api secretword"]).await;
    assert_eq!(code, 1);
    assert!(stderr.is_empty());
    let value = value.unwrap();
    assert_eq!(value["error"]["code"], "KqlNotUnderstood");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(message.contains("column 12"), "{message}");
    assert!(!message.contains("secretword"), "{message}");
    assert!(value.get("analysis").is_none());
    assert!(!stdout.contains("secretword"));
}

/// Issue 81: the table warns when a Teams query is held only by several
/// participants; the verdict, the exit code and the JSON are unchanged.
#[tokio::test]
async fn participants_alone_on_a_teams_query_get_a_warning_line() {
    let kql = "participants:alex@contoso.example AND participants:sam@contoso.example AND \
               kind:microsoftteams";
    let (code, stdout, stderr, _) = run(None, &["kql", "--kql", kql]).await;
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("verdict: narrowed"), "{stdout}");
    assert!(
        stdout.contains(
            "warning: the query can match Teams messages and a branch of it is held only by \
             two or more participants: restrictions"
        ),
        "{stdout}"
    );
    let (code, _, _, value) = run(None, &["--json", "kql", "--kql", kql]).await;
    assert_eq!(code, 0);
    assert!(!value.unwrap().to_string().contains("one-to-one"));
    let (code, plain, _, _) = run(None, &["--plain", "kql", "--kql", kql]).await;
    assert_eq!(code, 0);
    assert!(!plain.contains("warning"), "{plain}");
    let with_sender = format!("{kql} AND from:alex@contoso.example");
    let (_, stdout, _, _) = run(None, &["kql", "--kql", &with_sender]).await;
    assert!(
        !stdout.contains("warning: the query can match Teams"),
        "{stdout}"
    );
}

/// Issue 72: the forms the Purview portal writes are read, and a query
/// with several refused constructs lists every one in one message.
#[tokio::test]
async fn portal_syntax_is_read_and_every_problem_is_listed() {
    let portal = "(orders-api OR svc2) AND date>=2025-01-01 AND date<=2025-06-30 AND \
                  (kind:im OR kind:microsoftteams) AND \
                  participants:\"alex@contoso.example\"";
    let (code, _, stderr, value) = run(None, &["--json", "kql", "--kql", portal]).await;
    assert_eq!(code, 0, "{stderr} {value:?}");
    let results = &value.unwrap()["results"];
    assert_eq!(results["narrowed"], true);
    // The query is shown as it was given: date stays date.
    assert_eq!(results["kql"], portal);
    let leaves = results["leaves"].to_string();
    assert!(leaves.contains("\"date\""), "{leaves}");
    assert!(!leaves.contains("\"sent\""), "{leaves}");

    let (code, stdout, stderr, value) = run(
        None,
        &[
            "--json",
            "kql",
            "--kql",
            "\"orders secretphrase*\" AND received>=2025-01-01 AND kind:sms",
        ],
    )
    .await;
    assert_eq!(code, 1);
    assert!(stderr.is_empty());
    let value = value.unwrap();
    assert_eq!(value["error"]["code"], "KqlNotUnderstood");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("the query is not understood in 3 places: (1) column 21: "),
        "{message}"
    );
    assert!(message.contains("; (2) column 28: "), "{message}");
    assert!(message.contains("; (3) column 58: "), "{message}");
    assert!(!stdout.contains("secretphrase"), "{stdout}");
    assert!(!stdout.contains("received"), "{stdout}");

    // In a table the same message is the one error line.
    let (code, stdout, stderr, _) = run(None, &["kql", "--kql", "kind:sms AND +svc2"]).await;
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(
        stderr.starts_with("Error: the query is not understood in 2 places: (1) column 6: "),
        "{stderr}"
    );
    assert_eq!(stderr.trim_end().lines().count(), 1, "{stderr}");
}

#[tokio::test]
async fn the_configured_lists_change_the_verdict_and_generic_wins() {
    let config = r#"{"guard": {"specific_terms": ["Slack", "orders-api"], "generic_terms": ["orders-api"]}}"#;
    let (code, _, stderr, _) = run(Some(config), &["kql", "--term", "slack"]).await;
    assert_eq!(code, 0, "{stderr}");
    let (code, stdout, _, _) = run(Some(config), &["kql", "--term", "orders-api"]).await;
    assert_eq!(code, 1);
    assert!(stdout.contains("1: in guard.generic_terms"), "{stdout}");
    let (code, _, _, _) = run(None, &["kql", "--term", "slack"]).await;
    assert_eq!(code, 1);
    // Nulls are unset.
    let (code, _, stderr, _) = run(
        Some(r#"{"guard": {"specific_terms": null, "generic_terms": null}}"#),
        SMOKE,
    )
    .await;
    assert_eq!(code, 0, "{stderr}");
}

#[tokio::test]
async fn a_wrong_guard_setting_is_an_error() {
    let (code, stdout, stderr, _) =
        run(Some(r#"{"guard": {"specific_terms": "Okta"}}"#), SMOKE).await;
    assert_eq!(code, 1);
    assert!(stdout.is_empty());
    assert!(
        stderr.contains("guard.specific_terms must be a list of non-blank strings"),
        "{stderr}"
    );
}

#[tokio::test]
async fn arguments_are_checked_before_config_json_is_read() {
    for (args, expected) in [
        (&["kql"][..], "no query given"),
        (
            &["kql", "--participant", "contoso.example"][..],
            "--participant needs a full address",
        ),
        (&["kql", "--term", "a\"b"][..], "double quote"),
        (
            &["kql", "--select", "NOPE", "--term", "orders-api"][..],
            "--select names a column",
        ),
    ] {
        let (code, _, stderr, _) = run(Some("{not json"), args).await;
        assert_eq!(code, 1);
        assert!(stderr.contains(expected), "{args:?}: {stderr}");
    }
}

#[tokio::test]
async fn select_is_checked_under_json_too_and_plain_prints_rows_only() {
    let (code, _, _, value) = run(
        None,
        &["--json", "--select", "NOPE", "kql", "--term", "orders-api"],
    )
    .await;
    assert_eq!(code, 1);
    assert_eq!(value.unwrap()["error"]["code"], "CommandFailed");
    let (code, stdout, _, _) = run(
        None,
        &[
            "--plain",
            "--select",
            "field,class",
            "kql",
            "--term",
            "orders-api",
        ],
    )
    .await;
    assert_eq!(code, 0);
    assert_eq!(stdout, "term\tspecific\n");
}

#[tokio::test]
async fn kql_conflicts_with_every_query_flag() {
    for flag in [
        &["--term", "orders-api"][..],
        &["--participant", "alex@contoso.example"][..],
        &["--since", "2025-01-01"][..],
        &["--until", "2025-01-01"][..],
        &["--kind", "email"][..],
        &["--exclude-from", "alex@contoso.example"][..],
        &["--exclude-copilot"][..],
        &["--only-copilot"][..],
    ] {
        let mut args = vec!["--json", "kql", "--kql", "orders-api"];
        args.extend_from_slice(flag);
        let (code, _, _, value) = run(None, &args).await;
        assert_eq!(code, 1, "{flag:?}");
        assert_eq!(value.unwrap()["error"]["code"], "CommandFailed");
    }
}

/// #34: the two Copilot flags build the one `itemclass:` restriction the
/// guard accepts, which never narrows a query.
#[tokio::test]
async fn the_copilot_flags_build_an_item_class_restriction() {
    let (code, _, _, value) = run(
        None,
        &["--json", "kql", "--term", "orders-api", "--exclude-copilot"],
    )
    .await;
    assert_eq!(code, 0);
    let results = value.unwrap()["results"].clone();
    assert_eq!(
        results["kql"],
        "\"orders-api\" AND NOT itemclass:IPM.SkypeTeams.Message.Copilot*"
    );
    let leaf = &results["leaves"][1];
    assert_eq!(leaf["field"], "itemclass");
    assert_eq!(leaf["negated"], true);
    let (code, _, _, value) = run(
        None,
        &["--json", "kql", "--term", "orders-api", "--only-copilot"],
    )
    .await;
    assert_eq!(code, 0);
    assert_eq!(
        value.unwrap()["results"]["kql"],
        "\"orders-api\" AND itemclass:IPM.SkypeTeams.Message.Copilot*"
    );
    // Alone, the restriction does not narrow the query.
    let (code, _, _, value) = run(None, &["--json", "kql", "--only-copilot"]).await;
    assert_eq!(code, 1);
    assert_eq!(value.unwrap()["error"]["code"], "GenericQuery");
    // The two flags conflict, and so do --only-copilot and --kind email.
    for args in [
        &[
            "--term",
            "orders-api",
            "--exclude-copilot",
            "--only-copilot",
        ][..],
        &["--term", "orders-api", "--only-copilot", "--kind", "email"][..],
    ] {
        let mut all = vec!["--json", "kql"];
        all.extend_from_slice(args);
        let (code, _, _, value) = run(None, &all).await;
        assert_eq!(code, 1, "{args:?}");
        assert_eq!(value.unwrap()["error"]["code"], "CommandFailed");
    }
    // In a raw query the property takes that one value, in any case.
    let (code, _, _, _) = run(
        None,
        &[
            "--json",
            "kql",
            "--kql",
            "orders-api AND NOT ItemClass:ipm.skypeteams.message.copilot*",
        ],
    )
    .await;
    assert_eq!(code, 0);
    for query in [
        "orders-api AND itemclass:IPM.Note",
        "orders-api AND itemclass:IPM.SkypeTeams.Message.Copilot.BizChat",
        "orders-api AND itemclass:\"IPM.SkypeTeams.Message.Copilot\"",
    ] {
        let (code, _, _, value) = run(None, &["--json", "kql", "--kql", query]).await;
        assert_eq!(code, 1, "{query}");
        let error = value.unwrap()["error"].clone();
        assert_eq!(error["code"], "KqlNotUnderstood", "{query}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("itemclass takes only IPM.SkypeTeams.Message.Copilot*"),
            "{error}"
        );
    }
}

#[tokio::test]
async fn negated_leaves_are_marked() {
    let (code, _, _, value) = run(
        None,
        &[
            "--json",
            "kql",
            "--term",
            "orders-api",
            "--exclude-from",
            "noreply@notify.example",
            "--kind",
            "teams",
            "--since",
            "2025-01-01",
        ],
    )
    .await;
    assert_eq!(code, 0);
    let leaves = value.unwrap()["results"]["leaves"].clone();
    let fields: Vec<(&str, bool)> = leaves
        .as_array()
        .unwrap()
        .iter()
        .map(|leaf| {
            (
                leaf["field"].as_str().unwrap(),
                leaf["negated"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        fields,
        [
            ("term", false),
            ("sent", false),
            ("kind", false),
            ("from", true)
        ]
    );
}

/// The list between the markers in a document, one entry per word.
fn documented_list(path: &str) -> Vec<String> {
    let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap();
    let start = text
        .find("<!-- built-in-generic-list:start -->")
        .unwrap_or_else(|| panic!("{path} has no start marker"));
    let end = text
        .find("<!-- built-in-generic-list:end -->")
        .unwrap_or_else(|| panic!("{path} has no end marker"));
    text[start..end]
        .lines()
        .skip(1)
        .filter(|line| !line.starts_with("```"))
        .flat_map(str::split_whitespace)
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_built_in_generic_list_matches_the_documents() {
    let code: Vec<String> = BUILT_IN_GENERIC
        .iter()
        .map(|word| (*word).to_owned())
        .collect();
    assert_eq!(documented_list("docs/safety.md"), code);
    assert_eq!(documented_list("docs/SPEC.md"), code);
}

#[tokio::test]
async fn an_unquoted_second_word_is_never_repeated() {
    for args in [
        &["kql", "--kql", "retention", "sampleword"][..],
        &["--json", "kql", "--kql", "retention", "sampleword"][..],
        &["sampleword"][..],
    ] {
        let (code, stdout, stderr, _) = run(None, args).await;
        assert_eq!(code, 1);
        assert!(!stdout.contains("sampleword"), "{stdout}");
        assert!(!stderr.contains("sampleword"), "{stderr}");
        assert!(
            stdout.contains("does not take") || stderr.contains("does not take"),
            "{stdout}{stderr}"
        );
    }
}

#[tokio::test]
async fn date_flags_take_exactly_the_form_the_query_takes() {
    for date in ["2025-1-2", "+10000-01-01", "20250102", "2025-02-30"] {
        let (code, _, stderr, _) =
            run(None, &["kql", "--term", "orders-api", "--since", date]).await;
        assert_eq!(code, 1, "{date}");
        assert!(stderr.contains("YYYY-MM-DD"), "{date}: {stderr}");
    }
    let (code, _, stderr, _) = run(
        None,
        &["kql", "--term", "orders-api", "--until", "2025-01-02"],
    )
    .await;
    assert_eq!(code, 0, "{stderr}");
}

#[tokio::test]
async fn a_hidden_character_in_a_term_is_refused_before_config_json() {
    for term in [
        "follow-up\u{200B}",
        "follow\tup",
        "\torders-api",
        "orders-api\u{000B}",
        "orders-api\n",
    ] {
        let (code, _, stderr, _) = run(Some("{not json"), &["kql", "--term", term]).await;
        assert_eq!(code, 1);
        assert!(stderr.contains("control or invisible"), "{stderr}");
    }
    let (code, _, _, value) = run(None, &["--json", "kql", "--kql", "\"follow-up\u{200B}\""]).await;
    assert_eq!(code, 1);
    assert_eq!(value.unwrap()["error"]["code"], "KqlNotUnderstood");
}

#[tokio::test]
async fn an_unexpected_argument_holding_usage_is_not_repeated() {
    let marker = ["Usage:", "sample", "marker"].concat();
    for json in [true, false] {
        let mut args = vec![];
        if json {
            args.push("--json");
        }
        args.extend_from_slice(&["kql", "--kql", "orders-api", marker.as_str()]);
        let (code, stdout, stderr, _) = run(None, &args).await;
        assert_eq!(code, 1);
        assert!(!stdout.contains("samplemarker") && !stderr.contains("samplemarker"));
        assert!(
            (stdout.clone() + &stderr).contains("Usage: purview kql"),
            "{stdout}{stderr}"
        );
    }
}

/// A web address anywhere in a query is refused, so no output has a URL to
/// redact and the JSON query is always printed as it was given. Rewriting a URL for display
/// changed its classification, or what it parsed as.
#[tokio::test]
async fn a_url_in_a_phrase_is_refused_and_never_printed() {
    let marker = ["sample", "marker"].concat();
    let scheme = ["https", "://"].concat();
    let link = format!("{scheme}files.contoso.example/report?sig={marker}");
    for kql in [
        format!("\"{link}\" AND orders-api"),
        format!("\"{link}\""),
        format!("subject:\"{link}\""),
        format!(
            "\"review {}intranet?$filter={marker}\"",
            ["HTTP", "://"].concat()
        ),
    ] {
        for json in [true, false] {
            let mut args = if json { vec!["--json"] } else { vec![] };
            args.extend_from_slice(&["kql", "--kql", kql.as_str()]);
            let (code, stdout, stderr, value) = run(None, &args).await;
            assert_eq!(code, 1, "{kql}");
            assert!(
                !stdout.contains(&marker) && !stderr.contains(&marker),
                "{stdout}{stderr}"
            );
            assert!(
                !stdout.contains(&scheme) && !stderr.contains(&scheme),
                "{stdout}{stderr}"
            );
            if json {
                assert_eq!(value.unwrap()["error"]["code"], "KqlNotUnderstood");
            } else {
                assert!(stderr.contains("a web address"), "{stderr}");
            }
        }
    }
    let (code, _, stderr, _) = run(Some("{not json"), &["kql", "--term", link.as_str()]).await;
    assert_eq!(code, 1);
    assert!(
        stderr.contains("--term") && stderr.contains("web address"),
        "{stderr}"
    );
    assert!(!stderr.contains(&marker));
    // A host name or path without the scheme is an ordinary phrase.
    let (code, stdout, _, _) =
        run(None, &["kql", "--kql", "\"files.contoso.example/report\""]).await;
    assert_eq!(code, 0);
    assert!(
        stdout.starts_with("kql: \"files.contoso.example/report\"\n"),
        "{stdout}"
    );
}

#[tokio::test]
async fn a_participant_cannot_start_with_slashes() {
    let marker = ["sample", "marker"].concat();
    let value = format!("//files.contoso.example/r?sig={marker}@contoso.example");
    let kql = format!("participants:{value}");
    let (code, stdout, stderr, _) = run(None, &["kql", "--kql", kql.as_str()]).await;
    assert_eq!(code, 1);
    assert!(!stdout.contains(&marker) && !stderr.contains(&marker));
    let (code, _, stderr, _) = run(None, &["kql", "--participant", value.as_str()]).await;
    assert_eq!(code, 1);
    assert!(stderr.contains("full address"), "{stderr}");
}

#[tokio::test]
async fn the_table_shows_carriage_returns_as_spaces() {
    let query = "orders-api\rOR\rretention";
    let (code, stdout, _, value) = run(None, &["kql", "--kql", query]).await;
    assert_eq!(code, 1);
    assert!(value.is_none());
    assert!(
        stdout.starts_with("kql: orders-api OR retention\n"),
        "{stdout}"
    );
    let (_, _, _, value) = run(None, &["--json", "kql", "--kql", query]).await;
    assert_eq!(value.unwrap()["analysis"]["kql"], query);
}

#[tokio::test]
async fn a_pattern_naming_no_address_is_an_ordinary_phrase() {
    let pattern = ["https?", "://"].concat();
    let args = [
        "kql",
        "--term",
        pattern.as_str(),
        "--participant",
        "alex@contoso.example",
    ];
    let (code, stdout, stderr, _) = run(None, &args).await;
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains(&pattern), "{stdout}");
}

/// A single word that is not a common English word is taken for a name,
/// whatever its case, and the report says so; a common word is not.
#[tokio::test]
async fn an_uncommon_word_is_a_name_and_the_report_says_why() {
    for term in ["Brindlewick", "brindlewick", "BRINDLEWICK"] {
        let (code, stdout, stderr, _) = run(None, &["kql", "--term", term]).await;
        assert_eq!(code, 0, "{term}: {stderr}");
        assert!(stdout.contains("7: not a common English word"), "{stdout}");
    }
    // A word that narrows only by rule 7 is named under the verdict, even
    // inside a phrase that rule 6 decided.
    let (code, stdout, _, _) = run(None, &["kql", "--term", "orders-api brindlewick"]).await;
    assert_eq!(code, 0);
    assert!(
        stdout.contains(
            "warning: taken as names because they are not common English words: \"brindlewick\""
        ),
        "{stdout}"
    );
    // Only the uncommon part of a joined token is named.
    let (_, stdout, _, _) = run(None, &["kql", "--term", "invoice\u{2013}Brindlewick"]).await;
    assert!(
        stdout.contains("English words: \"Brindlewick\""),
        "{stdout}"
    );
    for term in ["retention", "Retention", "RETENTION", "invoices"] {
        let (code, _, _, _) = run(None, &["kql", "--term", term]).await;
        assert_eq!(code, 1, "{term}");
    }
}

/// `--agreed-term` makes the phrase it names specific for this one run,
/// and the report names the rule; a blank one is refused before anything.
#[tokio::test]
async fn an_agreed_term_is_specific_for_the_run() {
    let (code, _, _, _) = run(None, &["kql", "--term", "Silver Lantern"]).await;
    assert_eq!(code, 1);
    let (code, stdout, stderr, _) = run(
        None,
        &[
            "kql",
            "--term",
            "Silver Lantern",
            "--agreed-term",
            "silver lantern",
        ],
    )
    .await;
    assert_eq!(code, 0, "{stderr}");
    assert!(
        stdout.contains("1: agreed as specific with --agreed-term"),
        "{stdout}"
    );
    // With --kql too.
    let (code, _, stderr, _) = run(
        None,
        &[
            "kql",
            "--kql",
            "\"silver lantern\"",
            "--agreed-term",
            "Silver Lantern",
        ],
    )
    .await;
    assert_eq!(code, 0, "{stderr}");
    let (code, _, stderr, _) = run(
        None,
        &["kql", "--term", "Silver Lantern", "--agreed-term", " "],
    )
    .await;
    assert_eq!(code, 1);
    assert!(
        stderr.contains("--agreed-term was given an empty value"),
        "{stderr}"
    );
}

/// Issue 127: a NEAR pair is analysed as the AND of its operands, the
/// table says what it matches and where it is accepted, and the JSON
/// lists it by columns.
#[tokio::test]
async fn a_near_pair_is_analysed_and_its_scope_stated() {
    let kql = "Brindlewick NEAR(n=10) \"orders-api\"";
    let (code, stdout, stderr, _) = run(None, &["kql", "--kql", kql]).await;
    assert_eq!(code, 0, "{stderr}");
    assert!(stdout.contains("verdict: narrowed"), "{stdout}");
    assert!(
        stdout.contains(
            "note: NEAR(n=10) at column 13: this pair matches only items where the operands at \
             columns 1 and 24 are at most 10 words apart"
        ),
        "{stdout}"
    );
    assert!(
        stdout.contains("note: NEAR(n=N) is accepted only on a search with named sources"),
        "{stdout}"
    );
    let (code, _, _, value) = run(None, &["--json", "kql", "--kql", kql]).await;
    assert_eq!(code, 0);
    let value = value.unwrap();
    assert_eq!(
        value["results"]["near"],
        serde_json::json!([{"column": 13, "within": 10, "operands": [1, 24], "excluded": false}])
    );
    assert_eq!(value["results"]["leaves"].as_array().unwrap().len(), 2);
    // Generic operands are not narrowed, as their AND is not.
    let (code, stdout, _, _) = run(None, &["kql", "--kql", "retention NEAR(n=3) meeting"]).await;
    assert_eq!(code, 1);
    assert!(stdout.contains("verdict: not narrowed"), "{stdout}");
    assert!(stdout.contains("note: NEAR(n=3)"), "{stdout}");
    // Without NEAR there is no note and no key.
    let (_, stdout, _, value) = run(None, &["--json", "kql", "--kql", "orders-api"]).await;
    assert!(!stdout.contains("near"), "{stdout}");
    assert!(value.unwrap()["results"].get("near").is_none());
}

#[tokio::test]
async fn a_refused_near_names_only_its_column() {
    for (kql, column) in [
        ("secretword NEAR(n=51) orders-api", "column 12"),
        ("secretword near(n=3) orders-api", "column 12"),
        ("secretword ONEAR(n=3) orders-api", "column 12"),
        ("secretword NEAR orders-api", "column 12"),
        ("svc2 AND secretword NEAR(n=3) orders-api", "column 21"),
    ] {
        let (code, stdout, _, value) = run(None, &["--json", "kql", "--kql", kql]).await;
        assert_eq!(code, 1, "{kql}");
        let value = value.unwrap();
        assert_eq!(value["error"]["code"], "KqlNotUnderstood", "{kql}");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(message.contains(column), "{kql}: {message}");
        assert!(!message.contains("secretword"), "{message}");
        assert!(!message.contains("51"), "{message}");
        assert!(!stdout.contains("secretword"));
    }
}

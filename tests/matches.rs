//! `purview export read --match` and `--match-query`: each record's local
//! match (`docs/SPEC.md` section 4.11, "Marking local matches"), in
//! process, on items zips of `msggen` messages and reports written here.
//! Every value is synthetic.

use crate::support;

use serde_json::{json, Value};
use support::msggen::{attachment, embedded_message, items_zip, recipient, Message, Value as P};
use support::*;

const HTML: u16 = 0x1013;
const BODY: u16 = 0x1000;
const RTF: u16 = 0x1009;

const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Conversation type,Recipient count,Workload,\
                      Has attachment,Location ID,Target path,Status";

const PART: &str = "Items.1.001.export_2026_07_01_0900Z.zip";

const COPILOT: &str = "IPM.SkypeTeams.Message.Copilot.BizChat";

fn entry(n: u32) -> String {
    format!("Exchange/Items/{n:032x}.msg")
}

/// One report row for item `n`, of `class`, with `conversation` as its
/// `Conversation name`.
fn row(n: u32, class: &str, conversation: &str) -> String {
    format!(
        "<m{n}@contoso.example>,IMM{n},{class},2026-07-0{n} 08:00:00Z,\
         \"Alex <alex@contoso.example>\",Orders {n},{conversation},Mail,2,Exchange,False,\
         00000000-0000-4000-8000-{n:012},{PART}\\Exchange\\Items\\{n:032x}.msg,Successful\n"
    )
}

fn write(harness: &Harness, name: &str, bytes: Vec<u8>) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

fn items(harness: &Harness, items: &[(u32, Vec<u8>)]) -> String {
    let entries: Vec<(String, Vec<u8>)> = items
        .iter()
        .map(|(n, bytes)| (entry(*n), bytes.clone()))
        .collect();
    let borrowed: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    write(harness, PART, items_zip(&borrowed))
}

fn report(harness: &Harness, rows: &[String]) -> String {
    let csv = format!("\u{feff}{HEADER}\n{}", rows.concat());
    write(
        harness,
        "Reports-x-StartDirectExport-export-2026-07-01.zip",
        items_zip(&[("Items_0_2026-07-01.csv", csv.into_bytes())]),
    )
}

fn note(subject: &str, body: &str) -> Message {
    Message::note(subject).with(BODY, P::Unicode(body.into()))
}

fn lines(run: &Run) -> Vec<Value> {
    run.stdout()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn marks(run: &Run) -> Vec<(Value, Value)> {
    lines(run)
        .into_iter()
        .map(|record| (record["localMatch"].clone(), record["matchedTerms"].clone()))
        .collect()
}

/// Without a match option every record, one with an error too, has both
/// fields as `null`, and the summary has no marks line.
#[tokio::test]
async fn without_a_match_option_the_fields_are_null() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "orders-api").build()),
            (2, b"not a compound file".to_vec()),
        ],
    );
    let run = harness.run(&["export", "read", &zip]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    // Present and null, not missing, which indexing would also read as null.
    for record in lines(&run) {
        assert_eq!(record.get("localMatch"), Some(&Value::Null), "{record}");
        assert_eq!(record.get("matchedTerms"), Some(&Value::Null), "{record}");
        assert_eq!(record.get("matchedFields"), Some(&Value::Null), "{record}");
        assert_eq!(record.get("weakFields"), Some(&Value::Null), "{record}");
        assert_eq!(record.get("matchCategory"), Some(&Value::Null), "{record}");
        assert_eq!(record.get("nearMatched"), Some(&Value::Null), "{record}");
    }
    assert!(!run.stderr().contains("by field"), "{}", run.stderr());
    assert!(!run.stderr().contains("local match"), "{}", run.stderr());
}

/// Each way an item can be marked, and the summary's counts.
#[tokio::test]
async fn items_are_marked_matched_not_matched_or_unchecked() {
    let harness = Harness::new().await;
    let mut with_file = note("Three", "Nothing here");
    with_file
        .attachments
        .push(attachment("screen.png", &[1_u8; 64]));
    let mut named_file = note("Four", "Nothing here");
    named_file
        .attachments
        .push(attachment("Brindlewick-terms.pdf", &[1_u8; 64]));
    let link = Message::note("Five").with(
        HTML,
        P::Binary(
            b"<html><body><a href=\"https://brindlewick.example/terms?x=1\">the terms</a></body></html>"
                .to_vec(),
        ),
    );
    let rtf_only = Message::note("Seven").with(RTF, P::Binary(vec![1, 2, 3]));
    let rtf_subject = Message::note("Brindlewick seven").with(RTF, P::Binary(vec![1, 2, 3]));
    let mut addressed = note("Nine", "Nothing here");
    addressed
        .recipients
        .push(recipient("Pat", "brindlewick@contoso.example", 2));
    let zip = items(
        &harness,
        &[
            (1, note("One", "See the ORDERS API notes").build()),
            (2, note("Two", "Nothing here").build()),
            (3, with_file.build()),
            (4, named_file.build()),
            (5, link.build()),
            (6, b"not a compound file".to_vec()),
            (7, rtf_only.build()),
            (8, rtf_subject.build()),
            (9, addressed.build()),
        ],
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--match",
            "Brindlewick",
        ])
        .await;
    // Items 6 to 8 have an error, which matching does not change.
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let matched = |terms: &[&str]| (json!("matched"), json!(terms));
    let none = |mark: &str| (json!(mark), json!([]));
    assert_eq!(
        marks(&run),
        vec![
            matched(&["orders-api"]),
            none("notMatched"),
            none("unchecked"),
            matched(&["Brindlewick"]),
            matched(&["Brindlewick"]),
            none("unchecked"),
            none("unchecked"),
            matched(&["Brindlewick"]),
            matched(&["Brindlewick"]),
        ]
    );
    let records = lines(&run);
    assert_eq!(records[5]["error"], "cfbInvalid");
    assert_eq!(records[6]["error"], "rtfOnly");
    assert_eq!(records[7]["error"], "rtfOnly");
    // The link's target matched; the body shows only its text.
    assert_eq!(records[4]["body"], "the terms");
    assert!(
        run.stderr().contains(
            "marked by local match: 5 matched, 1 not matched, 3 unchecked (2 with no text read, \
             1 with attachments not read, 0 where the query can match without a term)"
        ),
        "{}",
        run.stderr()
    );
}

/// The body is matched whole, before `--max-body-chars` and
/// `--cut-quoted` cut it.
#[tokio::test]
async fn the_body_is_matched_before_it_is_cut() {
    let harness = Harness::new().await;
    let body = format!(
        "Thanks.\n\nFrom: Sam\n{} the orders-api plan",
        "words ".repeat(50)
    );
    let zip = items(&harness, &[(1, note("One", &body).build())]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--max-body-chars",
            "5",
            "--cut-quoted",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let record = &lines(&run)[0];
    assert_eq!(record["localMatch"], "matched");
    assert_eq!(record["body"], "Thank");
    assert_eq!(record["quotedCut"], true);
}

/// `--body none` and `--body html` read the text for matching; the record
/// is otherwise as without matching, and a text that cannot be read makes
/// the item `unchecked` with no error.
#[tokio::test]
async fn other_body_modes_read_the_text_for_matching() {
    let harness = Harness::new().await;
    let html = Message::note("One").with(
        HTML,
        P::Binary(b"<html><body><p>The <b>orders-api</b> plan</p></body></html>".to_vec()),
    );
    let rtf_only = Message::note("Two").with(RTF, P::Binary(vec![1, 2, 3]));
    let zip = items(
        &harness,
        &[
            (1, html.build()),
            (2, rtf_only.build()),
            (3, note("Three", "x").build()),
        ],
    );
    for body in ["none", "html"] {
        let args = ["export", "read", &zip, "--body", body];
        let plain = harness.run(&args).await;
        let run = harness
            .run(&[&args[..], &["--match", "orders-api"]].concat())
            .await;
        assert_eq!(
            run.outcome.exit_code,
            plain.outcome.exit_code,
            "{body}: {}",
            run.stderr()
        );
        assert_eq!(
            marks(&run),
            vec![
                (json!("matched"), json!(["orders-api"])),
                (json!("unchecked"), json!([])),
                (json!("notMatched"), json!([])),
            ],
            "{body}"
        );
        for (mut marked, unmarked) in lines(&run).into_iter().zip(lines(&plain)) {
            let object = marked.as_object_mut().unwrap();
            object.insert("localMatch".into(), Value::Null);
            object.insert("matchedTerms".into(), Value::Null);
            object.insert("matchedFields".into(), Value::Null);
            object.insert("matchCategory".into(), Value::Null);
            assert_eq!(marked, unmarked, "{body}");
        }
    }
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--body",
            "none",
            "--match",
            "orders-api",
        ])
        .await;
    assert_eq!(lines(&run)[1]["error"], Value::Null);
    assert!(
        run.stderr().contains("1 unchecked (1 with no text read"),
        "{}",
        run.stderr()
    );
}

/// `--match-query` takes the words and phrases outside NOT; when the query
/// could match without them, a miss is `unchecked`.
#[tokio::test]
async fn match_query_terms_and_undecidable_misses() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "the stock report is late").build()),
            (2, note("Two", "billing only").build()),
            (3, note("Three", "nothing").build()),
        ],
    );
    let decidable = r#""stock report" AND NOT billing AND kind:email"#;
    let run = harness
        .run(&["export", "read", &zip, "--match-query", decidable])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        marks(&run),
        vec![
            (json!("matched"), json!(["stock report"])),
            (json!("notMatched"), json!([])),
            (json!("notMatched"), json!([])),
        ]
    );
    let undecidable = "subject:Orders OR participants:pat@fabrikam.example";
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match-query",
            undecidable,
            "--match",
            "billing",
        ])
        .await;
    assert_eq!(
        marks(&run),
        vec![
            (json!("unchecked"), json!([])),
            (json!("matched"), json!(["billing"])),
            (json!("unchecked"), json!([])),
        ]
    );
    assert!(
        run.stderr()
            .contains("2 unchecked (0 with no text read, 0 with attachments not read, 2 where"),
        "{}",
        run.stderr()
    );
}

/// With `--report`, the row's title, sender and conversation name are
/// matched too, as a Teams chat's name may hold the term alone.
#[tokio::test]
async fn the_report_row_is_matched_too() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[(1, note("", "ok").build()), (2, note("", "ok").build())],
    );
    let report = report(
        &harness,
        &[
            row(1, "IPM.SkypeTeams.Message", "Brindlewick rollout"),
            row(2, "IPM.SkypeTeams.Message", "Lunch"),
        ],
    );
    let run = harness
        .run(&[
            "export", "read", &zip, "--report", &report, "--match", "rollout",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        marks(&run),
        vec![
            (json!("matched"), json!(["rollout"])),
            (json!("notMatched"), json!([])),
        ]
    );
    // The row's title (`Orders 2`) is matched as well.
    let run = harness
        .run(&[
            "export", "read", &zip, "--report", &report, "--match", "orders 2",
        ])
        .await;
    assert_eq!(
        marks(&run),
        vec![
            (json!("notMatched"), json!([])),
            (json!("matched"), json!(["orders 2"])),
        ]
    );
}

/// A Copilot conversation left out is not counted; a `--thread-dedup`
/// repeat is counted before it is dropped.
#[tokio::test]
async fn copilot_items_are_not_counted_and_repeats_are() {
    let harness = Harness::new().await;
    let copilot = note("Prompt", "orders-api")
        .with(0x001A, P::Unicode(COPILOT.into()))
        .build();
    let one = note("One", "orders-api")
        .with(0x1035, P::Unicode("<m1@contoso.example>".into()))
        .build();
    let zip = items(&harness, &[(1, one.clone()), (2, one), (3, copilot)]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--thread-dedup",
        ])
        .await;
    assert_eq!(lines(&run).len(), 1, "{}", run.stdout());
    let stderr = run.stderr();
    assert!(
        stderr.contains("marked by local match: 2 matched,"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Copilot conversations left out: 1"),
        "{stderr}"
    );
    assert!(
        stderr.contains("repeats dropped by --thread-dedup: 1"),
        "{stderr}"
    );
    // The counts by field are taken where the marks are.
    assert!(stderr.contains("    bodyMatched: 2 (0 where"), "{stderr}");
    // So are the --near counts: the Copilot conversation is left out of
    // both, and the repeat counted before it is dropped.
    let run = harness
        .run(&[
            "--json",
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--near",
            "notes",
            "--within",
            "2",
            "--thread-dedup",
        ])
        .await;
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(
        document["results"].as_array().unwrap().len(),
        1,
        "{document}"
    );
    assert_eq!(
        document["matchSummary"]["near"],
        json!({"within": 2, "bodyMatched": 2, "nearMatched": 0}),
        "{document}"
    );
    let near_copilot = note("Prompt", "orders-api notes")
        .with(0x001A, P::Unicode(COPILOT.into()))
        .build();
    let near_one = note("One", "orders-api notes")
        .with(0x1035, P::Unicode("<m1@contoso.example>".into()))
        .build();
    let zip = items(
        &harness,
        &[(1, near_one.clone()), (2, near_one), (3, near_copilot)],
    );
    let run = harness
        .run(&[
            "--json",
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--near",
            "notes",
            "--within",
            "2",
            "--thread-dedup",
        ])
        .await;
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(
        document["results"].as_array().unwrap().len(),
        1,
        "{document}"
    );
    assert_eq!(
        document["matchSummary"]["near"],
        json!({"within": 2, "bodyMatched": 2, "nearMatched": 2}),
        "{document}"
    );
}

/// The marks, and the whole output, are the same for every `--jobs`.
#[tokio::test]
async fn marks_are_the_same_for_every_jobs_value() {
    let harness = Harness::new().await;
    let all: Vec<(u32, Vec<u8>)> = (1..=40)
        .map(|n| {
            let body = if n % 3 == 0 { "orders-api" } else { "other" };
            (n, note(&format!("Item {n}"), body).build())
        })
        .collect();
    let zip = items(&harness, &all);
    let mut outputs = Vec::new();
    for jobs in ["1", "16"] {
        let run = harness
            .run(&[
                "export",
                "read",
                &zip,
                "--match",
                "orders-api",
                "--jobs",
                jobs,
            ])
            .await;
        outputs.push((run.stdout(), run.stderr()));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert!(
        outputs[0].1.contains("13 matched, 27 not matched"),
        "{}",
        outputs[0].1
    );
}

/// `--wrap-untrusted` wraps `matchedTerms`, which may come from a search's
/// query.
#[tokio::test]
async fn wrap_untrusted_wraps_matched_terms() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "orders-api").build())]);
    let run = harness
        .run(&[
            "--wrap-untrusted",
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
        ])
        .await;
    let record = &lines(&run)[0];
    assert_eq!(record["localMatch"], "matched");
    let term = record["matchedTerms"][0].as_str().unwrap();
    assert!(term.starts_with("[UNTRUSTED:"), "{term}");
    // The field names are fixed words, not tenant text.
    assert_eq!(record["matchedFields"], json!(["body"]), "{record}");
    assert_eq!(record["matchCategory"], "bodyMatched", "{record}");
}

/// A bad term or query is refused before any zip is opened, and its value
/// is never repeated.
#[tokio::test]
async fn bad_terms_are_refused_before_any_zip_is_read() {
    let harness = Harness::new().await;
    let missing = harness.root.path().join("missing.zip");
    let missing = missing.to_string_lossy();
    for (args, reason) in [
        (vec!["--match", " "], "--match was given an empty value"),
        (vec!["--match", "brindle*wick"], "a * may only end a term"),
        (
            vec!["--match-query", "brindlewick rollout"],
            "--match-query could not be read as KQL",
        ),
        // Several refused constructs are all listed.
        (
            vec!["--match-query", "kind:sms AND +brindlewick"],
            "--match-query could not be read as KQL in 2 places: (1) column 6: ",
        ),
        (
            vec!["--match-query", "kind:sms AND +brindlewick"],
            "; (2) column 14: a prefix +",
        ),
        (
            vec!["--match-query", "NOT brindlewick"],
            "--match-query has no word, phrase or subject: value",
        ),
    ] {
        let run = harness
            .run(&[&["export", "read", &missing][..], &args].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        let stderr = run.stderr();
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(!stderr.contains("brindle"), "{args:?}: {stderr}");
        assert!(run.stdout().is_empty());
    }
}

/// A matching run prints its counts even when no record is read.
#[tokio::test]
async fn the_counts_are_printed_when_nothing_is_read() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "orders-api").build())]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--entry",
            "Exchange/Items/absent.msg",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(
        run.stderr()
            .contains("marked by local match: 0 matched, 0 not matched, 0 unchecked"),
        "{}",
        run.stderr()
    );
}

/// The report's `Has attachment` makes a miss `unchecked` even when the
/// `.msg` has no attachment.
#[tokio::test]
async fn a_row_with_an_attachment_makes_a_miss_unchecked() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[(1, note("One", "x").build()), (2, note("Two", "x").build())],
    );
    let report = report(
        &harness,
        &[
            row(1, "IPM.Note", "").replace(",False,", ",True,"),
            row(2, "IPM.Note", ""),
        ],
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--match",
            "orders-api",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert_eq!(
        marks(&run),
        vec![
            (json!("unchecked"), json!([])),
            (json!("notMatched"), json!([])),
        ]
    );
}

/// The report's `Has attachment` on a message that lists none is a reason and
/// a field of its record, with a match and without one.
#[tokio::test]
async fn an_attachment_only_the_report_knows_is_never_silent() {
    let harness = Harness::new().await;
    let mut with_file = note("Three", "x");
    with_file
        .attachments
        .push(crate::support::msggen::attachment("orders.txt", b"x"));
    let zip = items(
        &harness,
        &[
            (1, note("One", "orders-api").build()),
            (2, note("Two", "x").build()),
            (3, with_file.build()),
        ],
    );
    let says = |n| row(n, "IPM.Note", "").replace(",False,", ",True,");
    let report = report(&harness, &[says(1), row(2, "IPM.Note", ""), says(3)]);
    let base = ["export", "read", &zip, "--report", &report];
    for flags in [&[][..], &["--match", "orders-api"], &["--thread-dedup"]] {
        let run = harness.run(&[&base[..], flags].concat()).await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        assert!(
            run.stderr().contains(
                "incomplete: AttachmentsMissing: 1 message has an attachment according to the \
                 report and lists none"
            ),
            "{}",
            run.stderr()
        );
        let missing: Vec<Value> = lines(&run)
            .iter()
            .map(|record| record["attachmentsMissing"].clone())
            .collect();
        assert_eq!(missing, [json!(true), json!(false), json!(false)]);
    }
    // A row that does not say leaves it open.
    let blank = |n| row(n, "IPM.Note", "").replace(",False,", ",,");
    let report = self::report(&harness, &[blank(1), row(2, "IPM.Note", ""), blank(3)]);
    let run = harness.run(&[&base[..4], &[&report]].concat()).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let missing: Vec<Value> = lines(&run)
        .iter()
        .map(|record| record["attachmentsMissing"].clone())
        .collect();
    assert_eq!(missing, [json!(null), json!(false), json!(false)]);
    // Without a report nothing says so.
    let run = harness.run(&base[..3]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(lines(&run)[0]["attachmentsMissing"], Value::Null);
}

/// A record replaced because it held a secret that could not be removed
/// keeps its mark.
#[tokio::test]
async fn a_record_replaced_for_a_secret_keeps_its_mark() {
    let harness = Harness::new().await;
    let mut message = note("One", "orders-api");
    // The attachment's size, a number, is the secret: it cannot be redacted
    // as a value, so the record is replaced.
    message
        .attachments
        .push(attachment("a.bin", &vec![0_u8; 43_210]));
    let zip = items(&harness, &[(1, message.build())]);
    let run = harness
        .run_with(
            &["export", "read", &zip, "--match", "orders-api"],
            |env, _| {
                env.redactor.register("43210");
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let record = &lines(&run)[0];
    assert_eq!(record["error"], "redactionFailed", "{record}");
    assert_eq!(record["localMatch"], "matched", "{record}");
    assert!(record.get("attachmentsMissing").is_some(), "{record}");
    assert_eq!(record["matchedTerms"], json!(["orders-api"]), "{record}");
    assert_eq!(record["matchedFields"], json!(["body"]), "{record}");
    assert_eq!(record["matchCategory"], "bodyMatched", "{record}");
    assert_eq!(record["entry"], entry(1), "{record}");
}

/// An item whose HTML body is most of its size reads under every body mode
/// with matching: each body stream is read once, within the container's
/// read budget of twice the item's size.
#[tokio::test]
async fn a_large_html_body_is_read_once() {
    let harness = Harness::new().await;
    let html = format!(
        "<html><body><p>{} the invoice</p></body></html>",
        "words ".repeat(40_000)
    );
    let message = Message::note("One").with(HTML, P::Binary(html.into_bytes()));
    let zip = items(&harness, &[(1, message.build())]);
    for body in ["text", "html", "none"] {
        let run = harness
            .run(&["export", "read", &zip, "--body", body, "--match", "invoice"])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{body}: {}", run.stderr());
        assert_eq!(
            marks(&run),
            vec![(json!("matched"), json!(["invoice"]))],
            "{body}"
        );
    }
}

/// A record made on the reader thread (`entryTooLarge`) is `unchecked`
/// and counted with no text read.
#[tokio::test]
async fn a_record_the_reader_refused_is_unchecked() {
    let harness = Harness::new().await;
    let big = note("Big", &"orders-api ".repeat(2_000)).build();
    let small = note("Two", "x").build();
    let limit = format!("{}", small.len() + 100);
    let zip = items(&harness, &[(1, big), (2, small)]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
            "--max-entry-bytes",
            &limit,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records[0]["error"], "entryTooLarge");
    assert_eq!(records[0]["matchedFields"], json!([]));
    assert_eq!(records[0]["matchCategory"], "unchecked");
    assert_eq!(records[1]["matchCategory"], "notMatched");
    assert_record_categories(&run.stdout(), &run.stderr());
    assert!(
        run.stderr().contains("    unchecked: 1 ("),
        "{}",
        run.stderr()
    );
    assert_eq!(
        marks(&run),
        vec![
            (json!("unchecked"), json!([])),
            (json!("notMatched"), json!([])),
        ]
    );
    assert!(
        run.stderr().contains("1 unchecked (1 with no text read"),
        "{}",
        run.stderr()
    );
}

/// A term only in a URL's query is matched, though the body written loses
/// the query.
#[tokio::test]
async fn a_term_in_a_url_query_is_matched_before_redaction() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[(
            1,
            note("One", "see https://contoso.example/p?ref=rollout now").build(),
        )],
    );
    let run = harness
        .run(&["export", "read", &zip, "--match", "rollout"])
        .await;
    let record = &lines(&run)[0];
    assert_eq!(record["localMatch"], "matched", "{record}");
    assert!(
        !record["body"].as_str().unwrap().contains("rollout"),
        "{record}"
    );
}

/// Under `--json` the marks are in the document, and `--wrap-untrusted`
/// wraps the terms there too.
#[tokio::test]
async fn json_documents_carry_the_marks() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "orders-api").build())]);
    let run = harness
        .run(&[
            "--json",
            "--wrap-untrusted",
            "export",
            "read",
            &zip,
            "--match",
            "orders-api",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    let record = &document["results"][0];
    assert_eq!(record["localMatch"], "matched", "{document}");
    let term = record["matchedTerms"][0].as_str().unwrap();
    assert!(term.starts_with("[UNTRUSTED:"), "{term}");
    assert_eq!(record["matchedFields"], json!(["body"]), "{document}");
}

/// Sets the FAT entry of the sector where `marker` starts, which names the
/// next sector of the stream holding it, to `next`.
/// The sector size is named at 0x1E and the first FAT sector at 0x4C; the
/// header fills the first sector of the file.
fn set_next_sector(bytes: &mut [u8], marker: &str, next: u32) {
    let at = bytes
        .windows(marker.len())
        .position(|window| window == marker.as_bytes())
        .expect("the marker is in the item");
    let size = 1_usize << u16::from_le_bytes([bytes[0x1E], bytes[0x1F]]);
    let sector = at / size - 1;
    assert!(
        sector < size / 4,
        "the sector's entry is in the first FAT sector"
    );
    let fat = u32::from_le_bytes(bytes[0x4C..0x50].try_into().unwrap()) as usize;
    let entry = size * (fat + 1) + 4 * sector;
    let now = u32::from_le_bytes(bytes[entry..entry + 4].try_into().unwrap());
    assert!(now < 0xFFFF_FFFA, "the stream goes on after this sector");
    bytes[entry..entry + 4].copy_from_slice(&next.to_le_bytes());
}

fn html_with_a_long_text_body() -> Vec<u8> {
    Message::note("One")
        .with(
            HTML,
            P::Binary(b"<html><body><p>the invoice</p></body></html>".to_vec()),
        )
        .with(BODY, P::Unicode("z".repeat(20_000)))
        .build()
}

/// A sector table that names a sector the file does not have is damage to
/// the container, so the item is refused whichever body is wanted.
#[tokio::test]
async fn a_damaged_sector_table_refuses_the_item_for_every_body() {
    let harness = Harness::new().await;
    let mut bytes = html_with_a_long_text_body();
    set_next_sector(&mut bytes, &"z\0".repeat(256), 0x00FF_FFF0);
    let zip = items(&harness, &[(1, bytes)]);
    for body in ["text", "html", "none"] {
        let run = harness.run(&["export", "read", &zip, "--body", body]).await;
        assert_eq!(run.outcome.exit_code, 4, "{body}: {}", run.stdout());
        let record = &lines(&run)[0];
        assert_eq!(record["error"], "cfbInvalid", "{body}");
        assert_eq!(
            record["errorDetail"], "not a compound file that can be read",
            "{body}"
        );
    }
}

/// A text body that cannot be read changes nothing under `--body html`
/// when the HTML serves, nor under `--body none`: the text stream is read
/// only when needed. Matching needs it, so then the item fails.
#[tokio::test]
async fn an_unreadable_text_body_is_not_read_when_the_html_serves() {
    let harness = Harness::new().await;
    let mut bytes = html_with_a_long_text_body();
    // The stream ends early, so it is shorter than its length.
    set_next_sector(&mut bytes, &"z\0".repeat(256), 0xFFFF_FFFE);
    let zip = items(&harness, &[(1, bytes)]);
    let text = harness.run(&["export", "read", &zip]).await;
    assert_eq!(lines(&text)[0]["error"], "cfbInvalid", "{}", text.stdout());
    for args in [vec!["--body", "html"], vec!["--body", "none"]] {
        let run = harness
            .run(&[&["export", "read", &zip][..], &args].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{args:?}: {}", run.stdout());
        let run = harness
            .run(&[&["export", "read", &zip, "--match", "invoice"][..], &args].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{args:?}: {}", run.stdout());
        let record = &lines(&run)[0];
        assert_eq!(record["error"], "cfbInvalid", "{args:?}: {record}");
        assert_eq!(
            record["errorDetail"], "a property stream of the item could not be read in full",
            "{args:?}"
        );
        assert_eq!(record["localMatch"], "unchecked", "{args:?}: {record}");
    }
}

/// The same for the HTML stream under `--body none`, which matching reads.
#[tokio::test]
async fn an_unreadable_html_body_is_read_under_body_none_only_for_matching() {
    let harness = Harness::new().await;
    let html = format!("<html><body><p>{}</p></body></html>", "z".repeat(20_000));
    let mut bytes = note("One", "the invoice")
        .with(HTML, P::Binary(html.into_bytes()))
        .build();
    set_next_sector(&mut bytes, &"z".repeat(512), 0xFFFF_FFFE);
    let zip = items(&harness, &[(1, bytes)]);
    let args = ["export", "read", &zip, "--body", "none"];
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let run = harness
        .run(&[&args[..], &["--match", "invoice"]].concat())
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let record = &lines(&run)[0];
    assert_eq!(record["error"], "cfbInvalid", "{record}");
    assert_eq!(record["localMatch"], "unchecked", "{record}");
}

/// Damage in an attached message: a stream that ends early costs only that
/// message, and a sector table that is broken costs the item, since both are
/// in one container.
#[tokio::test]
async fn damage_in_an_attached_message_costs_the_item_only_when_found_on_opening() {
    let harness = Harness::new().await;
    let mut message = note("Outer", "the invoice");
    message.embedded.push((
        support::msggen::embedded_message("Forwarded"),
        note("Inner", &"z".repeat(20_000)),
    ));
    message.embedded.push((
        support::msggen::embedded_message("After"),
        note("Next", "the order"),
    ));
    for (next, item_error) in [
        (0xFFFF_FFFE, Value::Null),
        (0x00FF_FFF0, json!("cfbInvalid")),
    ] {
        let mut bytes = message.build();
        set_next_sector(&mut bytes, &"z\0".repeat(256), next);
        let zip = items(&harness, &[(1, bytes)]);
        let run = harness.run(&["export", "read", &zip]).await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
        let record = &lines(&run)[0];
        assert_eq!(record["error"], item_error, "{record}");
        if !item_error.is_null() {
            assert_eq!(
                record["errorDetail"], "not a compound file that can be read",
                "{record}"
            );
        } else {
            assert_eq!(record["body"], "the invoice", "{record}");
            let attached = &record["attachments"][0]["message"];
            assert_eq!(attached["error"], "cfbInvalid", "{record}");
            // The one after it is still read.
            let next = &record["attachments"][1]["message"];
            assert_eq!(next["error"], Value::Null, "{record}");
            assert_eq!(next["body"], "the order", "{record}");
        }
    }
}

/// Under `--body html`, an item with only a text body gets that body once:
/// matching reads it from `body`, with no second copy, and still finds a
/// term past the output's cut.
#[tokio::test]
async fn a_text_only_item_under_body_html_is_read_once() {
    use ms_purview_cli::msg::{parse_msg_with, BodyWanted, ParseOptions};
    let body = format!("{} the invoice", "words ".repeat(100));
    let bytes = note("One", &body).build();
    let options = ParseOptions {
        digest: false,
        body: BodyWanted::Html,
        headers: false,
        match_text: true,
    };
    let item = parse_msg_with(&bytes, options).unwrap();
    assert!(item.match_body.is_none());
    assert!(item
        .body
        .text()
        .is_some_and(|text| text.ends_with("invoice")));
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, bytes)]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--body",
            "html",
            "--max-body-chars",
            "10",
            "--match",
            "invoice",
        ])
        .await;
    assert_eq!(marks(&run), vec![(json!("matched"), json!(["invoice"]))]);
}

/// A message from `name` at `address`, as both the representing and the
/// actual sender.
fn from(message: Message, name: &str, address: &str) -> Message {
    message
        .with(0x0042, P::Unicode(name.into()))
        .with(0x5D02, P::Unicode(address.into()))
        .with(0x0C1A, P::Unicode(name.into()))
        .with(0x5D01, P::Unicode(address.into()))
}

/// The summary's line for one category: its count, and how many of those
/// had the sender matched.
fn category_line(category: &str, count: usize, sender: usize) -> String {
    format!("    {category}: {count} ({sender} where the sender matched)\n")
}

/// Checks that each record's `matchCategory` is the category it is
/// counted under: the records of each category number what the summary
/// says, and add up to every record. Only for runs that drop no record.
fn assert_record_categories(stdout: &str, stderr: &str) {
    let records: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let counts = category_counts(stderr);
    assert_eq!(counts.len(), 8, "{stderr}");
    for (category, count) in &counts {
        let have = records
            .iter()
            .filter(|record| record["matchCategory"] == category.as_str())
            .count();
        assert_eq!(have, *count, "{category}: {stdout}{stderr}");
    }
    let total: usize = counts.iter().map(|(_, count)| count).sum();
    assert_eq!(total, records.len(), "{stderr}");
}

/// Every category's count in the summary, which must add up to the
/// records counted.
fn category_counts(stderr: &str) -> Vec<(String, usize)> {
    stderr
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.strip_prefix("    ")?.split_once(": ")?;
            let count = rest.split_once(' ')?.0.parse().ok()?;
            Some((name.to_owned(), count))
        })
        .collect()
}

/// `matchedFields` names each field a term was found in, in a fixed
/// order, and the summary counts each record in one category.
#[tokio::test]
async fn matched_fields_name_where_each_term_was_found() {
    let harness = Harness::new().await;
    let mut to = note("Two", "Nothing here");
    to.recipients
        .push(recipient("Pat Brindlewick", "pat@fabrikam.example", 1));
    let mut cc = note("Three", "Nothing here");
    cc.recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 2));
    let mut bcc = note("Four", "Nothing here");
    bcc.recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 3));
    let sent = from(
        note("Five", "Nothing here"),
        "Pat Brindlewick",
        "pat@fabrikam.example",
    );
    let mut named = note("Six", "Nothing here");
    named.attachments.push(attachment("Brindlewick.txt", b"x"));
    let mut everywhere = from(
        note("Brindlewick seven", "Brindlewick wrote"),
        "Pat Brindlewick",
        "pat@fabrikam.example",
    );
    everywhere
        .recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 2));
    let zip = items(
        &harness,
        &[
            (1, note("One", "Ask Brindlewick").build()),
            (2, to.build()),
            (3, cc.build()),
            (4, bcc.build()),
            (5, sent.build()),
            (6, named.build()),
            (7, everywhere.build()),
            (8, note("Brindlewick plan", "Nothing here").build()),
            (9, note("Nine", "Nothing here").build()),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--match", "brindlewick"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let fields: Vec<Value> = lines(&run)
        .iter()
        .map(|record| record["matchedFields"].clone())
        .collect();
    assert_eq!(
        fields,
        vec![
            json!(["body"]),
            json!(["to"]),
            json!(["cc"]),
            json!(["bcc"]),
            json!(["from"]),
            json!(["attachmentNames"]),
            json!(["body", "subject", "from", "cc"]),
            json!(["subject"]),
            json!([]),
        ]
    );
    // Without --match-weak there is no weak field to report.
    assert!(lines(&run)
        .iter()
        .all(|record| record["weakFields"].is_null()));
    let stderr = run.stderr();
    assert!(
        stderr.contains(
            "  local match by field, without --cut-quoted, so quoted history counts as body; \
             addressOnly is a lower bound only for the terms given, the quote markers recognised \
             and the text read:\n"
        ),
        "{stderr}"
    );
    // The named attachment is subjectOnly: its name holds the term.
    let expected = [
        category_line("bodyMatched", 2, 1),
        category_line("subjectOnly", 2, 0),
        category_line("attachedOnly", 0, 0),
        category_line("weakOnly", 0, 0),
        category_line("addressOnly", 4, 1),
        category_line("quotedOnly", 0, 0),
        category_line("unchecked", 0, 0),
        category_line("notMatched", 1, 0),
    ]
    .concat();
    assert!(stderr.contains(&expected), "{stderr}");
    let total: usize = category_counts(&stderr).iter().map(|(_, n)| n).sum();
    assert_eq!(total, 9, "{stderr}");
    assert_record_categories(&run.stdout(), &run.stderr());
}

/// `--cut-quoted` matches the body as cut: a term only in quoted history
/// leaves `body` out of `matchedFields`, so the record is `addressOnly`
/// when an address holds the term, and `quotedOnly` when nothing else does.
/// `localMatch` reads the whole body either way.
#[tokio::test]
async fn cut_quoted_counts_quoted_history_apart_from_the_body() {
    let harness = Harness::new().await;
    let reply = "Thanks.\n\nFrom: Sam\nBrindlewick asked for the plan";
    let mut addressed = note("Re: plan", reply);
    addressed
        .recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
    let zip = items(
        &harness,
        &[
            (1, addressed.build()),
            (2, note("Re: plan", reply).build()),
            (3, note("Plan", "Brindlewick asked").build()),
        ],
    );
    let args = ["export", "read", &zip, "--match", "brindlewick"];
    let whole = harness.run(&args).await;
    let cut = harness.run(&[&args[..], &["--cut-quoted"]].concat()).await;
    for run in [&whole, &cut] {
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        assert!(lines(run)
            .iter()
            .all(|record| record["localMatch"] == "matched"));
    }
    let fields = |run: &Run| -> Vec<Value> {
        lines(run)
            .iter()
            .map(|record| record["matchedFields"].clone())
            .collect()
    };
    assert_eq!(
        fields(&whole),
        vec![json!(["body", "to"]), json!(["body"]), json!(["body"])]
    );
    assert_eq!(
        fields(&cut),
        vec![json!(["to"]), json!([]), json!(["body"])]
    );
    assert!(
        whole.stderr().contains(&category_line("bodyMatched", 3, 0)),
        "{}",
        whole.stderr()
    );
    let stderr = cut.stderr();
    assert!(
        stderr.contains(
            "  local match by field, with --cut-quoted, which cut 2 bodies; addressOnly is an \
             upper bound only for the terms given, the quote markers recognised and the text \
             read:\n"
        ),
        "{stderr}"
    );
    for line in [
        category_line("bodyMatched", 1, 0),
        category_line("addressOnly", 1, 0),
        category_line("quotedOnly", 1, 0),
    ] {
        assert!(stderr.contains(&line), "{line}{stderr}");
    }
    for run in [&whole, &cut] {
        assert_record_categories(&run.stdout(), &run.stderr());
    }
}

/// A weak term keeps a record out of `addressOnly` when it is in the text,
/// and alone makes a record `weakOnly`. In a display name beside a term it
/// changes nothing. It never touches `localMatch`, `matchedTerms` or
/// `matchedFields`.
#[tokio::test]
async fn a_weak_term_keeps_a_record_out_of_address_only() {
    let harness = Harness::new().await;
    let mut forename = note("One", "Thanks Pat, see you");
    forename
        .recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
    let mut display = note("Two", "Thanks, see you");
    display
        .recipients
        .push(recipient("Pat Brindlewick", "pat@fabrikam.example", 1));
    let mut weak_address = note("Four", "Thanks, see you");
    weak_address
        .recipients
        .push(recipient("Pat Other", "other@fabrikam.example", 2));
    let zip = items(
        &harness,
        &[
            (1, forename.build()),
            (2, display.build()),
            (3, note("Three", "Pat will join").build()),
            (4, weak_address.build()),
            (5, note("Five", "Nothing here").build()),
        ],
    );
    let args = ["export", "read", &zip, "--match", "brindlewick"];
    let strong = harness.run(&args).await;
    let run = harness
        .run(&[&args[..], &["--match-weak", "pat"]].concat())
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    // The marks and matched fields are the same as without the weak term.
    for (with, without) in lines(&run).iter().zip(lines(&strong)) {
        for key in ["localMatch", "matchedTerms", "matchedFields"] {
            assert_eq!(with[key], without[key], "{key}");
        }
    }
    let weak: Vec<Value> = lines(&run)
        .iter()
        .map(|record| record["weakFields"].clone())
        .collect();
    assert_eq!(
        weak,
        vec![
            json!(["body", "to"]),
            json!(["to"]),
            json!(["body"]),
            json!(["cc"]),
            json!([]),
        ]
    );
    assert!(
        strong
            .stderr()
            .contains(&category_line("addressOnly", 2, 0)),
        "{}",
        strong.stderr()
    );
    let stderr = run.stderr();
    for line in [
        category_line("weakOnly", 3, 0),
        category_line("addressOnly", 1, 0),
        category_line("notMatched", 1, 0),
    ] {
        assert!(stderr.contains(&line), "{line}{stderr}");
    }
    assert_record_categories(&run.stdout(), &run.stderr());
}

/// A file attachment is not read, so a record whose text holds no term is
/// `unchecked`, even when an address does; a term in the body still makes
/// it `bodyMatched`. An attached message does not stop `addressOnly`, as
/// the issue defines it; with nothing found it stays `unchecked`, as
/// `localMatch` says.
#[tokio::test]
async fn a_file_attachment_makes_an_address_match_unchecked() {
    let harness = Harness::new().await;
    let addressed = |body: &str| {
        let mut message = note("One", body);
        message
            .recipients
            .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
        message
    };
    let mut file = addressed("Nothing here");
    file.attachments.push(attachment("scan.pdf", &[1_u8; 32]));
    let mut forwarded = addressed("Nothing here");
    forwarded
        .embedded
        .push((embedded_message("Fwd: plan"), note("Plan", "Quiet")));
    let mut read = addressed("Brindlewick, see attached");
    read.attachments.push(attachment("scan.pdf", &[1_u8; 32]));
    let mut unaddressed = note("Five", "Nothing here");
    unaddressed
        .embedded
        .push((embedded_message("Fwd: plan"), note("Plan", "Quiet")));
    let zip = items(
        &harness,
        &[
            (1, file.build()),
            (2, forwarded.build()),
            (3, read.build()),
            (4, addressed("Nothing here").build()),
            (5, unaddressed.build()),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--match", "brindlewick"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records[1]["attachments"][0]["embedded"], true);
    assert!(records[..4]
        .iter()
        .all(|record| record["localMatch"] == "matched"));
    // The attached message was read whole, and holds no term.
    assert_eq!(records[4]["localMatch"], "notMatched");
    let stderr = run.stderr();
    for line in [
        category_line("bodyMatched", 1, 0),
        category_line("addressOnly", 2, 0),
        category_line("unchecked", 1, 0),
        category_line("notMatched", 1, 0),
    ] {
        assert!(stderr.contains(&line), "{line}{stderr}");
    }
    assert_record_categories(&run.stdout(), &run.stderr());
}

/// A term in an attached message, at any level and in any of its fields, is
/// a match of its own kind; a file or a message there that was not read
/// leaves a miss unchecked.
#[tokio::test]
async fn a_term_in_an_attached_message_is_found_and_told_apart() {
    let harness = Harness::new().await;
    let holding = |outer: &str, inner: Message| {
        let mut message = note("Outer", outer);
        message.embedded.push((embedded_message("Fwd"), inner));
        message
    };
    let mut with_file = note("Inner", "Quiet");
    with_file.attachments.push(attachment("scan.pdf", &[1; 32]));
    let mut named = note("Inner", "Quiet");
    named
        .attachments
        .push(attachment("brindlewick.pdf", &[1; 32]));
    let quoted = "Hi\n\nFrom: Sam\nBrindlewick";
    let zip = items(
        &harness,
        &[
            (1, holding("Quiet", note("Inner", "Brindlewick")).build()),
            (
                2,
                holding("Quiet", holding("Quiet", note("Brindlewick", "x"))).build(),
            ),
            (3, holding("Quiet", named).build()),
            (
                4,
                holding("Brindlewick", note("Inner", "Brindlewick")).build(),
            ),
            (5, holding("Quiet", holding("Quiet", with_file)).build()),
            (6, holding("Quiet", note("Inner", "Quiet")).build()),
            (7, holding("Quiet", note("Inner", "Maybe later")).build()),
            (8, holding("Quiet", note("Inner", quoted)).build()),
        ],
    );
    let flags = ["--match", "brindlewick", "--match-weak", "maybe"];
    let args = [&["export", "read", &zip], &flags[..]].concat();
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    let of = |key: &str| -> Vec<&Value> { records.iter().map(|record| &record[key]).collect() };
    let categories = [
        "attachedOnly",
        "attachedOnly",
        "attachedOnly",
        "bodyMatched",
        "unchecked",
        "notMatched",
        "weakOnly",
        "attachedOnly",
    ];
    assert_eq!(of("matchCategory"), categories);
    assert_eq!(records[0]["matchedFields"], json!(["attachedMessage"]));
    assert_eq!(
        records[3]["matchedFields"],
        json!(["body", "attachedMessage"])
    );
    assert_eq!(records[6]["weakFields"], json!(["attachedMessage"]));
    assert_eq!(records[4]["localMatch"], "unchecked");
    assert_record_categories(&run.stdout(), &run.stderr());
    // A cut applies to an attached message's body too.
    let run = harness.run(&[&args[..], &["--cut-quoted"]].concat()).await;
    let last = &lines(&run)[7];
    assert_eq!(last["matchCategory"], "quotedOnly");
    assert_eq!(last["localMatch"], "matched");
    assert_eq!(last["attachments"][0]["message"]["quotedCut"], true);
    assert!(
        run.stderr().contains("which cut 1 body"),
        "{}",
        run.stderr()
    );
}

/// Each category is split by whether the sender matched, and the `--json`
/// document carries the same counts.
#[tokio::test]
async fn the_counts_are_split_by_sender_and_in_the_json_document() {
    let harness = Harness::new().await;
    let wrote =
        |body: &str| from(note("One", body), "Pat Brindlewick", "pat@fabrikam.example").build();
    let mut received = note("Three", "Nothing here");
    received
        .recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
    let zip = items(
        &harness,
        &[
            (1, wrote("Nothing here")),
            (2, wrote("Brindlewick here")),
            (3, received.build()),
            (4, note("Four", "Brindlewick").build()),
        ],
    );
    let run = harness
        .run(&[
            "--json",
            "export",
            "read",
            &zip,
            "--match",
            "brindlewick",
            "--cut-quoted",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    let summary = &document["matchSummary"];
    assert_eq!(summary["cutQuoted"], true, "{document}");
    assert_eq!(summary["bodiesCut"], 0, "{document}");
    assert_eq!(summary["addressOnlyBound"], "upper", "{document}");
    let split = |category: &str| {
        let counts = &summary["categories"][category];
        (
            counts["senderMatched"].as_u64().unwrap(),
            counts["senderNotMatched"].as_u64().unwrap(),
        )
    };
    assert_eq!(split("bodyMatched"), (1, 1), "{document}");
    assert_eq!(split("addressOnly"), (1, 1), "{document}");
    assert_eq!(split("notMatched"), (0, 0), "{document}");
    let names: Vec<&String> = summary["categories"].as_object().unwrap().keys().collect();
    assert_eq!(names.len(), 8, "{document}");
    let stderr = run.stderr();
    assert!(
        stderr.contains(&category_line("bodyMatched", 2, 1)),
        "{stderr}"
    );
    assert!(
        stderr.contains(&category_line("addressOnly", 2, 1)),
        "{stderr}"
    );
    // Without a match option the document has no summary.
    let plain = harness.run(&["--json", "export", "read", &zip]).await;
    let document: Value = serde_json::from_str(&plain.stdout()).unwrap();
    assert!(document.get("matchSummary").is_none(), "{document}");
}

/// The fields, categories and counts are the same for every `--jobs`.
#[tokio::test]
async fn fields_and_counts_are_the_same_for_every_jobs_value() {
    let harness = Harness::new().await;
    let all: Vec<(u32, Vec<u8>)> = (1..=40)
        .map(|n| {
            let mut message = match n % 5 {
                0 => note(&format!("Item {n}"), "Brindlewick here"),
                1 => note(&format!("Item {n}"), "Hi\n\nFrom: Sam\nBrindlewick"),
                2 => note(&format!("Item {n}"), "Thanks Pat"),
                _ => note(&format!("Item {n}"), "Nothing here"),
            };
            if n % 3 == 0 {
                message
                    .recipients
                    .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
            }
            if n % 7 == 0 {
                message.attachments.push(attachment("a.txt", b"x"));
            }
            (n, message.build())
        })
        .collect();
    let zip = items(&harness, &all);
    let mut outputs = Vec::new();
    for jobs in ["1", "16"] {
        let run = harness
            .run(&[
                "export",
                "read",
                &zip,
                "--match",
                "brindlewick",
                "--match-weak",
                "pat",
                "--cut-quoted",
                "--jobs",
                jobs,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        outputs.push((run.stdout(), run.stderr()));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_record_categories(&outputs[0].0, &outputs[0].1);
    let total: usize = category_counts(&outputs[0].1).iter().map(|(_, n)| n).sum();
    assert_eq!(total, 40, "{}", outputs[0].1);
}

/// `--match-weak` needs a term to add to, and a bad value is refused by
/// its place, never repeated, before any zip is opened.
#[tokio::test]
async fn bad_weak_terms_are_refused() {
    let harness = Harness::new().await;
    let missing = harness.root.path().join("missing.zip");
    let missing = missing.to_string_lossy();
    for (args, reason) in [
        (
            vec!["--match-weak", "brindlewick"],
            "--match-weak goes with --match or --match-query",
        ),
        (
            vec![
                "--match",
                "x",
                "--match-weak",
                "ok",
                "--match-weak",
                "brindle*wick",
            ],
            "--match-weak (value 2 of 2) has a * that is not its last character",
        ),
        (
            vec!["--match", "x", "--match-weak", " "],
            "--match-weak was given an empty value",
        ),
    ] {
        let run = harness
            .run(&[&["export", "read", &missing][..], &args].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        let stderr = run.stderr();
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(!stderr.contains("brindle"), "{args:?}: {stderr}");
    }
}

/// The category of each record, read back from a run's counts: the one
/// category whose count is 1 when the run read a single item.
fn only_category(run: &Run) -> String {
    let found: Vec<String> = category_counts(&run.stderr())
        .into_iter()
        .filter(|(_, count)| *count == 1)
        .map(|(name, _)| name)
        .collect();
    assert_eq!(found.len(), 1, "{}", run.stderr());
    found[0].clone()
}

/// A term only in quoted history the cut removed outranks a weak term in an
/// address field: the record is `quotedOnly`, not `weakOnly`.
#[tokio::test]
async fn a_cut_mention_outranks_a_weak_address() {
    let harness = Harness::new().await;
    let mut reply = note("Re: plan", "Thanks.\n\nFrom: Sam\nBrindlewick asked");
    reply
        .recipients
        .push(recipient("Pat Other", "other@fabrikam.example", 2));
    let zip = items(&harness, &[(1, reply.build())]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "brindlewick",
            "--match-weak",
            "pat",
            "--cut-quoted",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let record = &lines(&run)[0];
    assert_eq!(record["matchedFields"], json!([]), "{record}");
    assert_eq!(record["weakFields"], json!(["cc"]), "{record}");
    assert_eq!(only_category(&run), "quotedOnly");
    assert_record_categories(&run.stdout(), &run.stderr());
}

/// The `.msg` is the primary evidence: a report row's `Has attachment`
/// makes an address match `unchecked` only when the `.msg` lists no
/// attachment, not when it lists only an attached message.
#[tokio::test]
async fn a_row_attachment_counts_only_when_the_msg_lists_none() {
    let harness = Harness::new().await;
    let addressed = || {
        let mut message = note("One", "Nothing here");
        message
            .recipients
            .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
        message
    };
    let mut forwarded = addressed();
    forwarded
        .embedded
        .push((embedded_message("Fwd: plan"), note("Plan", "Quiet")));
    let zip = items(
        &harness,
        &[(1, forwarded.build()), (2, addressed().build())],
    );
    let report = report(
        &harness,
        &[
            row(1, "IPM.Note", "").replace(",False,", ",True,"),
            row(2, "IPM.Note", "").replace(",False,", ",True,"),
        ],
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--match",
            "brindlewick",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let stderr = run.stderr();
    for line in [
        category_line("addressOnly", 1, 0),
        category_line("unchecked", 1, 0),
    ] {
        assert!(stderr.contains(&line), "{line}{stderr}");
    }
    let records = lines(&run);
    assert_eq!(records[0]["matchCategory"], "addressOnly");
    // No attachment in the .msg, the row says it has one: told apart from
    // addressOnly only by its category.
    assert_eq!(records[1]["matchCategory"], "unchecked");
    assert_eq!(records[1]["matchedFields"], records[0]["matchedFields"]);
    assert_record_categories(&run.stdout(), &run.stderr());
}

/// Every `--match-weak` value duplicating a term leaves no weak term, but
/// each record still has `weakFields`, empty.
#[tokio::test]
async fn weak_fields_are_empty_when_every_weak_term_is_a_term() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "Brindlewick").build())]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "brindlewick",
            "--match-weak",
            "Brindlewick",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(lines(&run)[0]["weakFields"], json!([]));
}

/// `--results-only` prints the records alone on exit 0, without
/// `matchSummary`; on exit 4 the whole envelope is printed, so the summary
/// is there too.
#[tokio::test]
async fn results_only_keeps_the_summary_only_on_exit_4() {
    let harness = Harness::new().await;
    let good = items(&harness, &[(1, note("One", "brindlewick").build())]);
    let args = [
        "--json",
        "--results-only",
        "export",
        "read",
        &good,
        "--match",
        "brindlewick",
    ];
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert!(document.is_array(), "{document}");
    let bad = items(
        &harness,
        &[
            (1, note("One", "brindlewick").build()),
            (2, b"not a compound file".to_vec()),
        ],
    );
    let args = [
        "--json",
        "--results-only",
        "export",
        "read",
        &bad,
        "--match",
        "brindlewick",
    ];
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["outcome"]["code"], "Incomplete", "{document}");
    let counts = &document["matchSummary"]["categories"];
    assert_eq!(counts["bodyMatched"]["senderNotMatched"], 1, "{document}");
    assert_eq!(counts["unchecked"]["senderNotMatched"], 1, "{document}");
}

/// A term only in a link target of a body the cut cut is left out of
/// `body`: the record is `quotedOnly`, or `addressOnly` when an address
/// holds the term. Without the cut the link counts as body.
#[tokio::test]
async fn a_cut_link_target_is_not_body() {
    let harness = Harness::new().await;
    let html = b"<html><body><p>Thanks</p><p>From: Sam</p>\
                 <p>see <a href=\"https://brindlewick.example/terms\">the terms</a></p>\
                 </body></html>"
        .to_vec();
    let message = Message::note("Re: plan").with(HTML, P::Binary(html));
    let mut addressed = message.clone();
    addressed
        .recipients
        .push(recipient("Pat", "brindlewick@fabrikam.example", 1));
    for (bytes, cut_category) in [
        (message.build(), "quotedOnly"),
        (addressed.build(), "addressOnly"),
    ] {
        let zip = items(&harness, &[(1, bytes)]);
        let args = ["export", "read", &zip, "--match", "brindlewick"];
        let whole = harness.run(&args).await;
        assert_eq!(only_category(&whole), "bodyMatched");
        let cut = harness.run(&[&args[..], &["--cut-quoted"]].concat()).await;
        let record = &lines(&cut)[0];
        assert_eq!(record["quotedCut"], true, "{record}");
        assert_eq!(record["localMatch"], "matched", "{record}");
        assert_eq!(only_category(&cut), cut_category);
    }
}

/// With `--report`, the row's title counts as `subject` and its sender as
/// `from`, which also counts as the sender matched.
#[tokio::test]
async fn report_row_fields_count_as_subject_and_from() {
    let harness = Harness::new().await;
    let message = from(note("", "ok"), "Pat", "pat@fabrikam.example");
    let zip = items(&harness, &[(1, message.build())]);
    let report = report(&harness, &[row(1, "IPM.Note", "")]);
    let base = ["export", "read", &zip, "--report", &report];
    // The row's sender is alex@contoso.example; the .msg's is not.
    let run = harness
        .run(&[&base[..], &["--match", "alex"]].concat())
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(lines(&run)[0]["matchedFields"], json!(["from"]));
    assert!(
        run.stderr().contains(&category_line("addressOnly", 1, 1)),
        "{}",
        run.stderr()
    );
    // The row's title is `Orders 1`.
    let run = harness
        .run(&[&base[..], &["--match", "orders 1"]].concat())
        .await;
    assert_eq!(lines(&run)[0]["matchedFields"], json!(["subject"]));
    assert_eq!(only_category(&run), "subjectOnly");
}

/// `weakFields` holds fixed words, which `--wrap-untrusted` leaves as they
/// are, and a record replaced for a secret keeps it.
#[tokio::test]
async fn weak_fields_are_not_wrapped_and_survive_replacement() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "Thanks Pat").build())]);
    let run = harness
        .run(&[
            "--wrap-untrusted",
            "export",
            "read",
            &zip,
            "--match",
            "brindlewick",
            "--match-weak",
            "pat",
        ])
        .await;
    assert_eq!(lines(&run)[0]["weakFields"], json!(["body"]));
    let mut message = note("One", "Thanks Pat");
    message
        .attachments
        .push(attachment("a.bin", &vec![0_u8; 43_210]));
    let zip = items(&harness, &[(1, message.build())]);
    let run = harness
        .run_with(
            &[
                "export",
                "read",
                &zip,
                "--match",
                "brindlewick",
                "--match-weak",
                "pat",
            ],
            |env, _| {
                env.redactor.register("43210");
            },
        )
        .await;
    let record = &lines(&run)[0];
    assert_eq!(record["error"], "redactionFailed", "{record}");
    assert_eq!(record["weakFields"], json!(["body"]), "{record}");
}

/// `count` filler words.
fn gap(count: usize) -> String {
    vec!["filler"; count].join(" ")
}

fn near_marks(run: &Run) -> Vec<Value> {
    lines(run)
        .iter()
        .map(|record| record["nearMatched"].clone())
        .collect()
}

/// `--near` sets `nearMatched` by the words between a term and a `--near`
/// term, at most `--within`, in either order, with phrases occupying their
/// span and case folded; the summary counts it.
#[tokio::test]
async fn near_marks_records_by_the_words_between() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (
                1,
                note("One", &format!("Pat Brindlewick {} invoice", gap(2))).build(),
            ),
            (
                2,
                note("Two", &format!("pat brindlewick {} INVOICE", gap(3))).build(),
            ),
            (
                3,
                note("Three", &format!("Invoice {} PAT BRINDLEWICK", gap(4))).build(),
            ),
            (4, note("Four", "Pat Brindlewick, nothing else").build()),
            (5, note("Pat Brindlewick invoice", "Nothing here").build()),
            (
                6,
                note("Six", &format!("Final  Bill {} pat brindlewick", gap(3))).build(),
            ),
            (7, b"not a compound file".to_vec()),
        ],
    );
    let run = harness
        .run(&[
            "--json",
            "export",
            "read",
            &zip,
            "--match",
            "pat brindlewick",
            "--near",
            "invoice",
            "--near",
            "final bill",
            "--within",
            "3",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    let near: Vec<Value> = document["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["nearMatched"].clone())
        .collect();
    // Two and three words between are within 3; four are not; a term only
    // in the subject is not in the body; an item not read is null.
    assert_eq!(
        near,
        [
            json!(true),
            json!(true),
            json!(false),
            json!(false),
            json!(false),
            json!(true),
            Value::Null,
        ],
        "{document}"
    );
    let summary = &document["matchSummary"];
    assert_eq!(
        summary["near"],
        json!({"within": 3, "bodyMatched": 5, "nearMatched": 3}),
        "{document}"
    );
    // The body count is the bodyMatched category's.
    let body = &summary["categories"]["bodyMatched"];
    let total =
        body["senderMatched"].as_u64().unwrap() + body["senderNotMatched"].as_u64().unwrap();
    assert_eq!(total, 5, "{document}");
    let stderr = run.stderr();
    assert!(
        stderr.contains(
            "  near: of the 5 records with a term in the body, 3 have a --near term within 3 \
             words of one\n"
        ),
        "{stderr}"
    );
    assert!(
        !stderr.contains("invoice") && !stderr.contains("brindlewick"),
        "{stderr}"
    );
    // Without --near the summary's near is null and no line is printed.
    let plain = harness
        .run(&[
            "--json",
            "export",
            "read",
            &zip,
            "--match",
            "pat brindlewick",
        ])
        .await;
    let document: Value = serde_json::from_str(&plain.stdout()).unwrap();
    assert_eq!(document["matchSummary"]["near"], Value::Null, "{document}");
    assert!(document["results"]
        .as_array()
        .unwrap()
        .iter()
        .all(|record| record["nearMatched"].is_null()));
    assert!(!plain.stderr().contains("  near:"), "{}", plain.stderr());
}

/// `--within 1`: adjacent and one word between are near, two are not.
#[tokio::test]
async fn within_one_allows_one_word_between() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "brindlewick invoice").build()),
            (2, note("Two", "brindlewick filler invoice").build()),
            (
                3,
                note("Three", "brindlewick filler filler invoice").build(),
            ),
        ],
    );
    let args = [
        "export",
        "read",
        &zip,
        "--match",
        "brindlewick",
        "--near",
        "invoice",
        "--within",
        "1",
    ];
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(near_marks(&run), [json!(true), json!(true), json!(false)]);
}

/// The body is the body as `--cut-quoted` leaves it: a `--near` term only
/// in the quoted history does not count.
#[tokio::test]
async fn cut_quoted_removes_a_near_term_in_quoted_history() {
    let harness = Harness::new().await;
    let reply = "Brindlewick here.\n\nFrom: Sam\nthe invoice";
    let zip = items(&harness, &[(1, note("Re: plan", reply).build())]);
    let args = [
        "export",
        "read",
        &zip,
        "--match",
        "brindlewick",
        "--near",
        "invoice",
        "--within",
        "5",
    ];
    let whole = harness.run(&args).await;
    assert_eq!(near_marks(&whole), [json!(true)], "{}", whole.stderr());
    let cut = harness.run(&[&args[..], &["--cut-quoted"]].concat()).await;
    assert_eq!(near_marks(&cut), [json!(false)], "{}", cut.stderr());
    assert!(
        cut.stderr()
            .contains("of the 1 record with a term in the body, 0 have"),
        "{}",
        cut.stderr()
    );
}

/// `--near` and `--within` go together and need a match option; a bad
/// distance or term is refused before any zip is opened, and no value is
/// repeated.
#[tokio::test]
async fn near_and_within_are_refused_without_their_partners() {
    let harness = Harness::new().await;
    let missing = harness.root.path().join("missing.zip");
    let missing = missing.to_string_lossy();
    let matching = ["--match", "brindlewick"];
    for (args, reason) in [
        (
            vec!["--near", "quixotic", "--within", "5"],
            "--near and --within go with --match or --match-query",
        ),
        (
            vec!["--within", "5"],
            "--near and --within go with --match or --match-query",
        ),
        (
            [&matching[..], &["--near", "quixotic"]].concat(),
            "--near needs --within",
        ),
        (
            [&matching[..], &["--within", "5"]].concat(),
            "--within goes with --near",
        ),
        (
            [&matching[..], &["--near", "quixotic", "--within", "0"]].concat(),
            "--within must be a whole number from 1 to 50",
        ),
        (
            [&matching[..], &["--near", "quixotic", "--within", "51"]].concat(),
            "--within must be a whole number from 1 to 50",
        ),
        (
            [&matching[..], &["--near", "quixotic", "--within", "777"]].concat(),
            "--within must be a whole number from 1 to 50",
        ),
        (
            [
                &matching[..],
                &["--near", "quixotic", "--within", "quixotic"],
            ]
            .concat(),
            "--within must be a whole number from 1 to 50",
        ),
        (
            [&matching[..], &["--near", "quixotic", "--within", " "]].concat(),
            "--within",
        ),
        (
            [&matching[..], &["--near", "BRINDLEWICK", "--within", "5"]].concat(),
            "--near has the same words as a --match or --match-query term",
        ),
        (
            [
                &matching[..],
                &["--near", "quixotic", "--near", "quix*otic", "--within", "5"],
            ]
            .concat(),
            "--near (value 2 of 2) has a * that is not its last character",
        ),
    ] {
        let run = harness
            .run(&[&["export", "read", &missing][..], &args].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        let stderr = run.stderr();
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        for value in [
            "quixotic",
            "quix",
            "brindlewick",
            "BRINDLEWICK",
            "777",
            "missing.zip",
        ] {
            assert!(!stderr.contains(value), "{args:?}: {stderr}");
        }
        assert!(run.stdout().is_empty());
    }
}

/// `nearMatched` and the counts are the same for every `--jobs`.
#[tokio::test]
async fn near_marks_are_the_same_for_every_jobs_value() {
    let harness = Harness::new().await;
    let all: Vec<(u32, Vec<u8>)> = (1..=40)
        .map(|n| {
            let body = format!("brindlewick {} invoice", gap((n % 7) as usize));
            (n, note(&format!("Item {n}"), &body).build())
        })
        .collect();
    let zip = items(&harness, &all);
    let mut outputs = Vec::new();
    for jobs in ["1", "16"] {
        let run = harness
            .run(&[
                "export",
                "read",
                &zip,
                "--match",
                "brindlewick",
                "--near",
                "invoice",
                "--within",
                "3",
                "--jobs",
                jobs,
            ])
            .await;
        outputs.push((run.stdout(), run.stderr()));
    }
    assert_eq!(outputs[0], outputs[1]);
    // Gaps 0 to 3 of each 7: n % 7 in 0..=3.
    assert!(
        outputs[0]
            .1
            .contains("of the 40 records with a term in the body, 23 have"),
        "{}",
        outputs[0].1
    );
}

/// `nearMatched` is a boolean, which `--wrap-untrusted` leaves as it is,
/// and a record replaced for a secret keeps it.
#[tokio::test]
async fn near_marks_are_not_wrapped_and_survive_replacement() {
    let harness = Harness::new().await;
    let args = |zip: &str| -> Vec<String> {
        [
            "export",
            "read",
            zip,
            "--match",
            "brindlewick",
            "--near",
            "invoice",
            "--within",
            "2",
        ]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect()
    };
    let zip = items(&harness, &[(1, note("One", "brindlewick invoice").build())]);
    let wrapped: Vec<String> = [vec!["--wrap-untrusted".to_owned()], args(&zip)].concat();
    let wrapped: Vec<&str> = wrapped.iter().map(String::as_str).collect();
    let run = harness.run(&wrapped).await;
    assert_eq!(lines(&run)[0]["nearMatched"], true, "{}", run.stdout());
    let mut message = note("One", "brindlewick invoice");
    message
        .attachments
        .push(attachment("a.bin", &vec![0_u8; 43_210]));
    let zip = items(&harness, &[(1, message.build())]);
    let plain = args(&zip);
    let plain: Vec<&str> = plain.iter().map(String::as_str).collect();
    let run = harness
        .run_with(&plain, |env, _| {
            env.redactor.register("43210");
        })
        .await;
    let record = &lines(&run)[0];
    assert_eq!(record["error"], "redactionFailed", "{record}");
    assert_eq!(record["nearMatched"], true, "{record}");
}

/// A record the reader refused unread, or whose text body was not read,
/// has `nearMatched` null and is not counted.
#[tokio::test]
async fn a_record_not_read_has_no_near_mark() {
    let harness = Harness::new().await;
    let big = note("Big", &"brindlewick invoice ".repeat(2_000)).build();
    let small = note("Two", "brindlewick invoice").build();
    let limit = format!("{}", small.len() + 100);
    let rtf_only = Message::note("Brindlewick invoice").with(RTF, P::Binary(vec![1, 2, 3]));
    let zip = items(&harness, &[(1, big), (2, small), (3, rtf_only.build())]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match",
            "brindlewick",
            "--near",
            "invoice",
            "--within",
            "1",
            "--max-entry-bytes",
            &limit,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert_eq!(near_marks(&run), [Value::Null, json!(true), Value::Null]);
    assert_eq!(lines(&run)[2]["error"], "rtfOnly");
    assert!(
        run.stderr()
            .contains("of the 1 record with a term in the body, 1 has"),
        "{}",
        run.stderr()
    );
}

/// The terms of `--match-query` are measured from, and `--within 50` is
/// the largest distance taken.
#[tokio::test]
async fn match_query_terms_are_measured_from_up_to_fifty_words() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (
                1,
                note("One", &format!("Pat Brindlewick {} invoice", gap(50))).build(),
            ),
            (
                2,
                note("Two", &format!("Pat Brindlewick {} invoice", gap(51))).build(),
            ),
            (3, note("Three", "invoice brindlewick").build()),
        ],
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--match-query",
            r#""pat brindlewick" AND kind:email"#,
            "--near",
            "invoice",
            "--within",
            "50",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    // The third item holds only part of the query's phrase.
    assert_eq!(near_marks(&run), [json!(true), json!(false), json!(false)]);
    assert!(
        run.stderr()
            .contains("of the 2 records with a term in the body, 1 has"),
        "{}",
        run.stderr()
    );
}

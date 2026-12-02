//! `purview export read --match` and `--match-query`: each record's local
//! match (`docs/SPEC.md` section 4.11, "Marking local matches"), in
//! process, on items zips of `msggen` messages and reports written here.
//! Every value is synthetic.

mod support;

use serde_json::{json, Value};
use support::msggen::{attachment, items_zip, recipient, Message, Value as P};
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
    }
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
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        marks(&run),
        vec![
            (json!("unchecked"), json!([])),
            (json!("notMatched"), json!([])),
        ]
    );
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
    assert_eq!(record["matchedTerms"], json!(["orders-api"]), "{record}");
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
}

/// Points the FAT entry of the sector where `marker` starts at a sector
/// the file does not have, so that the stream holding it cannot be read.
/// The sector size is named at 0x1E and the first FAT sector at 0x4C; the
/// header fills the first sector of the file.
fn break_chain(bytes: &mut [u8], marker: &str) {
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
    bytes[entry..entry + 4].copy_from_slice(&0x00FF_FFF0_u32.to_le_bytes());
}

/// A text body that cannot be read changes nothing under `--body html`
/// when the HTML serves: the text stream is read only when needed, as
/// without matching.
#[tokio::test]
async fn an_unreadable_text_body_is_not_read_when_the_html_serves() {
    let harness = Harness::new().await;
    let mut bytes = Message::note("One")
        .with(
            HTML,
            P::Binary(b"<html><body><p>the invoice</p></body></html>".to_vec()),
        )
        .with(BODY, P::Unicode("z".repeat(20_000)))
        .build();
    break_chain(&mut bytes, &"z\0".repeat(256));
    let zip = items(&harness, &[(1, bytes)]);
    let text = harness.run(&["export", "read", &zip]).await;
    assert_eq!(lines(&text)[0]["error"], "cfbInvalid", "{}", text.stdout());
    for args in [vec!["--body", "html"], vec!["--body", "none"]] {
        let run = harness
            .run(&[&["export", "read", &zip][..], &args].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{args:?}: {}", run.stdout());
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

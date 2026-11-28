//! `purview export read` with the report join, the selection, the filters
//! and the thread options (`docs/SPEC.md` sections 3.5, 4.11 and 8.7), in
//! process, on items zips of `msggen` messages and reports written here.
//! Every value is synthetic.

mod support;

use serde_json::Value;
use support::msggen::{items_zip, Message, Value as P};
use support::*;

const HTML: u16 = 0x1013;
const BODY: u16 = 0x1000;
const RTF: u16 = 0x1009;
const HEADERS: u16 = 0x007D;
const FROM_SMTP: u16 = 0x5D02;
const SUBMIT: u16 = 0x0039;

const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Conversation type,Recipient count,Workload,\
                      Has attachment,Location ID,Target path,Status";

/// The part name the items zips are written under.
const PART: &str = "Items.1.001.export_2026_07_01_0900Z.zip";

fn entry(n: u32) -> String {
    format!("Exchange/Items/{n:032x}.msg")
}

/// One report row for item `n` of `part`, of `class`, dated 2026-07-0`n`.
fn row(n: u32, part: &str, class: &str) -> String {
    format!(
        "<m{n}@contoso.example>,IMM{n},{class},2026-07-0{n} 08:00:00Z,\
         \"Alex <alex@contoso.example>\",Orders {n},,Mail,2,Exchange,False,\
         00000000-0000-4000-8000-{n:012},{part}\\Exchange\\Items\\{n:032x}.msg,Successful\n"
    )
}

/// Writes `bytes` under the harness root and returns its path.
fn write(harness: &Harness, name: &str, bytes: Vec<u8>) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

/// An items zip of `items` (number, message) under `PART`.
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

/// A report zip whose items file holds `rows`.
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

#[tokio::test]
async fn each_item_joins_its_row_and_an_item_without_one_exits_4() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, b"not a compound file".to_vec()),
            (3, note("Three", "Text").build()),
        ],
    );
    // Rows for items 1 and 2, for an item the part lacks, and for a part
    // not given.
    let report = report(
        &harness,
        &[
            row(1, PART, "IPM.Note"),
            row(2, PART, "IPM.Note"),
            row(4, PART, "IPM.Note"),
            row(5, "Items.1.002.export_2026_07_01_0900Z.zip", "IPM.Note"),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["joined"], true);
    assert_eq!(records[0]["date"], "2026-07-01T08:00:00Z");
    assert_eq!(records[0]["workload"], "Exchange");
    assert_eq!(records[0]["immutableId"], "IMM1");
    assert_eq!(
        records[0]["locationId"],
        "00000000-0000-4000-8000-000000000001"
    );
    assert_eq!(records[0]["exportStatus"], "Successful");
    assert_eq!(records[0]["conversationName"], Value::Null);
    assert_eq!(records[0]["subject"], "One");
    // A record for an item that could not be parsed keeps its row.
    assert_eq!(records[1]["error"], "cfbInvalid");
    assert_eq!(records[1]["joined"], true);
    assert_eq!(records[1]["immutableId"], "IMM2");
    assert_eq!(records[2]["joined"], false);
    assert_eq!(records[2]["immutableId"], Value::Null);
    let stderr = run.stderr();
    assert!(
        stderr.contains("joined to the report: 2; with no report row: 1"),
        "{stderr}"
    );
    assert!(
        stderr.contains("report rows with no item in the parts given: 1"),
        "{stderr}"
    );
    assert!(
        stderr.contains("report rows for parts not given: 1 (in 1 part)"),
        "{stderr}"
    );
}

#[tokio::test]
async fn every_record_has_the_join_fields_null_without_a_report() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, b"not a compound file".to_vec()),
        ],
    );
    let run = harness.run(&["export", "read", &zip]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    for record in lines(&run) {
        for key in [
            "joined",
            "date",
            "workload",
            "conversationName",
            "immutableId",
            "locationId",
            "exportStatus",
        ] {
            assert_eq!(record[key], Value::Null, "{key}");
            assert!(record.get(key).is_some(), "{key}");
        }
    }
    assert!(!run.stderr().contains("joined to the report"));
}

#[tokio::test]
async fn a_report_given_as_its_items_csv_joins_the_same() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "Text").build())]);
    let report_zip = report(&harness, &[row(1, PART, "IPM.Note")]);
    let csv = format!("{HEADER}\n{}", row(1, PART, "IPM.Note"));
    let csv = write(&harness, "Items_0_2026-07-01.csv", csv.into_bytes());
    let from_zip = harness
        .run(&["export", "read", &zip, "--report", &report_zip])
        .await;
    let from_csv = harness
        .run(&["export", "read", &zip, "--report", &csv])
        .await;
    assert_eq!(from_zip.outcome.exit_code, 0, "{}", from_zip.stderr());
    assert_eq!(from_csv.stdout(), from_zip.stdout());
    assert_eq!(lines(&from_csv)[0]["joined"], true);
}

#[tokio::test]
async fn filters_read_the_rows_and_an_unjoined_item_is_still_read() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, note("Two", "Text").build()),
            (3, note("Three", "Text").build()),
        ],
    );
    let report = report(
        &harness,
        &[
            row(1, PART, "IPM.Note"),
            row(2, PART, "IPM.SkypeTeams.Message"),
        ],
    );
    let run = harness
        .run(&[
            "export", "read", &zip, "--report", &report, "--class", "ipm.note",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    let entries: Vec<&str> = records
        .iter()
        .map(|record| record["entry"].as_str().unwrap())
        .collect();
    assert_eq!(entries, [entry(1), entry(3)]);
    assert_eq!(records[1]["joined"], false);
    assert!(
        run.stderr().contains("left out by the filters: 1"),
        "{}",
        run.stderr()
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--since",
            "2026-07-02",
        ])
        .await;
    let entries: Vec<String> = lines(&run)
        .iter()
        .map(|record| record["entry"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(entries, [entry(2), entry(3)]);
}

#[tokio::test]
async fn entries_and_immutable_ids_select_items_and_one_not_found_exits_4() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, note("Two", "Text").build()),
            (3, note("Three", "Text").build()),
        ],
    );
    let report = report(
        &harness,
        &[
            row(1, PART, "IPM.Note"),
            row(2, PART, "IPM.Note"),
            row(3, PART, "IPM.Note"),
        ],
    );
    let first = entry(1);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--entry",
            &first,
            "--immutable-id",
            "IMM3",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let entries: Vec<String> = lines(&run)
        .iter()
        .map(|record| record["entry"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(entries, [entry(1), entry(3)]);
    // Without a report, --entry alone selects.
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--entry",
            &first,
            "--entry",
            "Exchange/Items/none.msg",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert_eq!(lines(&run).len(), 1);
    let stderr = run.stderr();
    assert!(
        stderr.contains("not asked for: 2; asked for and not found: 1"),
        "{stderr}"
    );
    assert!(!stderr.contains("none.msg"), "{stderr}");
}

/// Every flag value is checked before any input is opened: the zip given
/// does not exist, so any later check would fail differently.
#[tokio::test]
async fn bad_flag_values_are_refused_before_any_input_is_read() {
    let harness = Harness::new().await;
    let missing = harness.root.path().join("missing.zip");
    let missing = missing.to_string_lossy().into_owned();
    for (args, message) in [
        (vec!["--report", " "], "--report was given an empty value"),
        (vec!["--entry", " "], "--entry"),
        (vec!["--immutable-id", ""], "--immutable-id"),
        (vec!["--class", " "], "--class"),
        (vec!["--class", "IPM.Note"], "give the report with --report"),
        (
            vec!["--immutable-id", "IMM1"],
            "give the report with --report",
        ),
        (
            vec!["--cut-quoted", "--body", "html"],
            "--cut-quoted cuts text bodies",
        ),
        (vec!["--force-buffer"], "--force-buffer goes with --json"),
    ] {
        let mut argv = vec!["export", "read", missing.as_str()];
        argv.extend(&args);
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        assert!(run.stdout().is_empty(), "{args:?}");
        assert!(run.stderr().contains(message), "{args:?}: {}", run.stderr());
    }
    let run = harness
        .run(&["--json", "export", "read", &missing, "--jsonl"])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert!(document["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--jsonl and --json"));
}

#[tokio::test]
async fn cut_quoted_cuts_text_at_the_first_reply_marker() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (
                1,
                note(
                    "Plan",
                    "Yes, Monday.\n\nOn Mon, 5 Jan 2026, Sam wrote:\n> Monday?",
                )
                .build(),
            ),
            (
                2,
                note("Plan", "Agreed.\n-----Original Message-----\nFrom: Sam").build(),
            ),
            (3, note("Plan", "No history here.").build()),
        ],
    );
    let run = harness.run(&["export", "read", &zip, "--cut-quoted"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records[0]["body"], "Yes, Monday.");
    assert_eq!(records[0]["quotedCut"], true);
    assert_eq!(records[1]["body"], "Agreed.");
    assert_eq!(records[1]["quotedCut"], true);
    assert_eq!(records[2]["body"], "No history here.");
    assert_eq!(records[2]["quotedCut"], false);
    // Without the flag nothing is cut.
    let run = harness.run(&["export", "read", &zip]).await;
    let records = lines(&run);
    assert!(records[0]["body"].as_str().unwrap().contains("wrote:"));
    assert_eq!(records[0]["quotedCut"], false);
}

#[tokio::test]
async fn thread_dedup_drops_a_repeat_of_conversation_date_and_sender() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("Plan", "First copy").build()),
            // The same message in another mailbox, its subject prefixed.
            (2, note("RE:  plan", "Second copy").build()),
            // Another sender.
            (
                3,
                note("Plan", "Kim's")
                    .with(FROM_SMTP, P::Unicode("kim@fabrikam.example".into()))
                    .build(),
            ),
            // Another time.
            (
                4,
                note("Plan", "Later")
                    .with(SUBMIT, P::Time(1_767_607_200))
                    .build(),
            ),
            // Items with an error are never dropped.
            (5, b"not a compound file".to_vec()),
            (6, b"not a compound file".to_vec()),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--thread-dedup"])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let entries: Vec<String> = lines(&run)
        .iter()
        .map(|record| record["entry"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(entries, [entry(1), entry(3), entry(4), entry(5), entry(6)]);
    assert!(
        run.stderr()
            .contains("repeats dropped by --thread-dedup: 1"),
        "{}",
        run.stderr()
    );
}

/// `docs/SPEC.md` section 8.7: `--cut-quoted` and `--thread-dedup` give the
/// same results for `--jobs 1` and `--jobs 8`.
#[tokio::test]
async fn cut_quoted_and_thread_dedup_are_the_same_for_every_jobs_value() {
    let harness = Harness::new().await;
    let mut all = Vec::new();
    for n in 0..60_u32 {
        let subject = format!("Topic {}", n % 7);
        let body = format!("Reply {n}\nOn Mon, Sam wrote:\n> earlier");
        let bytes = if n % 11 == 5 {
            b"not a compound file".to_vec()
        } else {
            note(&subject, &body).build()
        };
        all.push((n + 1, bytes));
    }
    let zip = items(&harness, &all);
    let mut outputs = Vec::new();
    for jobs in ["1", "8"] {
        let run = harness
            .run(&[
                "export",
                "read",
                &zip,
                "--cut-quoted",
                "--thread-dedup",
                "--jobs",
                jobs,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        outputs.push((run.stdout(), run.stderr()));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert!(outputs[0]
        .1
        .contains("repeats dropped by --thread-dedup: 48"));
}

#[tokio::test]
async fn body_html_gives_the_html_and_body_none_reads_no_body() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (
                1,
                Message::note("Html")
                    .with(HTML, P::Binary(b"<p>Moving <b>orders-api</b></p>".to_vec()))
                    .build(),
            ),
            (2, note("Text", "Plain").build()),
            (
                3,
                Message::note("Rich").with(RTF, P::Binary(vec![1])).build(),
            ),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--body", "html"])
        .await;
    let records = lines(&run);
    assert_eq!(records[0]["body"], "<p>Moving <b>orders-api</b></p>");
    assert_eq!(records[0]["bodySource"], "html");
    assert_eq!(records[1]["body"], "Plain");
    assert_eq!(records[1]["bodySource"], "text");
    assert_eq!(records[2]["error"], "noBody");
    let run = harness
        .run(&["export", "read", &zip, "--body", "none"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    for record in lines(&run) {
        assert_eq!(record["body"], Value::Null);
        assert_eq!(record["bodySource"], Value::Null);
        assert_eq!(record["error"], Value::Null);
    }
}

#[tokio::test]
async fn headers_come_only_when_asked_for_and_are_wrapped() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[(
            1,
            note("One", "Text")
                .with(
                    HEADERS,
                    P::Unicode("Received: from mx.contoso.example\r\n".into()),
                )
                .build(),
        )],
    );
    let run = harness.run(&["export", "read", &zip]).await;
    assert_eq!(lines(&run)[0]["headers"], Value::Null);
    let run = harness.run(&["export", "read", &zip, "--headers"]).await;
    assert_eq!(
        lines(&run)[0]["headers"],
        "Received: from mx.contoso.example\r\n"
    );
    let run = harness
        .run(&["--wrap-untrusted", "export", "read", &zip, "--headers"])
        .await;
    let headers = lines(&run)[0]["headers"].as_str().unwrap().to_owned();
    assert!(headers.starts_with("[UNTRUSTED:"), "{headers}");
}

#[tokio::test]
async fn json_past_10000_items_needs_force_buffer() {
    let harness = Harness::new().await;
    let note = note("One", "Text").build();
    let all: Vec<(u32, Vec<u8>)> = (1..=10_001).map(|n| (n, note.clone())).collect();
    let zip = items(&harness, &all);
    let run = harness.run(&["--json", "export", "read", &zip]).await;
    assert_eq!(run.outcome.exit_code, 1);
    // Refused before anything is read or written.
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert!(document["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--force-buffer"));
    let run = harness
        .run(&["--json", "export", "read", &zip, "--force-buffer"])
        .await;
    assert_eq!(run.outcome.exit_code, 0);
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["count"], 10_001);
}

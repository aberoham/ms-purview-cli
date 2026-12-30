//! `purview export read` with the report join, the selection, the filters
//! and the thread options (`docs/SPEC.md` sections 3.5, 4.11 and 8.7), in
//! process, on items zips of `msggen` messages and reports written here.
//! Every value is synthetic.

use crate::support;

use serde_json::Value;
use support::msggen::{items_zip, Message, Value as P};
use support::*;

const HTML: u16 = 0x1013;
const BODY: u16 = 0x1000;
const RTF: u16 = 0x1009;
const HEADERS: u16 = 0x007D;
const FROM_SMTP: u16 = 0x5D02;
const SUBMIT: u16 = 0x0039;
const MESSAGE_ID: u16 = 0x1035;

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
    // Rows for items 1 (with a conversation name) and 2, a repeat of item
    // 2's, one for an item the part lacks, and one for a part not given.
    let report = report(
        &harness,
        &[
            row(1, PART, "IPM.Note").replace("Orders 1,,", "Orders 1,Orders channel,"),
            row(2, PART, "IPM.Note"),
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
    assert_eq!(records[0]["conversationName"], "Orders channel");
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
    assert!(!stderr.contains("no --report"), "{stderr}");
    assert!(
        stderr.contains("incomplete: PartMissing: 1 report row is in 1 part not given"),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "incomplete: RowsUnjoined: 2 report rows have no entry: 1 not matched in its part, 1 repeats \
             an earlier row's Target path, 0 without"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("incomplete: ItemsUnjoined: 1 item read has no row in the report"),
        "{stderr}"
    );
}

/// An item with no row is enough for exit 4, with no item failing.
#[tokio::test]
async fn an_unjoined_item_alone_exits_4_with_its_reason_in_the_document() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, note("Two", "Text").build()),
        ],
    );
    let report = report(&harness, &[row(1, PART, "IPM.Note")]);
    let run = harness
        .run(&[
            "--json",
            "--results-only",
            "export",
            "read",
            &zip,
            "--report",
            &report,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    // The whole envelope, whatever --results-only says.
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["count"], 2);
    assert_eq!(document["outcome"]["code"], "Incomplete");
    assert_eq!(document["outcome"]["reasons"][0]["code"], "ItemsUnjoined");
    let run = harness
        .run(&[
            "--json",
            "--results-only",
            "export",
            "read",
            &zip,
            "--entry",
            "Exchange/Items/none.msg",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["count"], 0);
    assert_eq!(
        document["outcome"]["reasons"][0]["code"],
        "SelectionUnmatched"
    );
    // A run with nothing wrong keeps --results-only.
    let run = harness
        .run(&["--json", "--results-only", "export", "read", &zip])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert!(document.is_array());
}

/// A panic while a joined item is parsed keeps the item's row.
#[tokio::test]
async fn a_panic_on_a_joined_item_keeps_its_row() {
    use std::sync::Arc;
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "Text").build())]);
    let report = report(&harness, &[row(1, PART, "IPM.Note")]);
    let probe = ms_purview_cli::export::read::ReadProbe {
        parsing: Some(Arc::new(|_| panic!("a synthetic parser failure"))),
        ..Default::default()
    };
    let run = harness
        .run_with(&["export", "read", &zip, "--report", &report], |env, _| {
            env.export_read_probe = probe;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let record = &lines(&run)[0];
    assert_eq!(record["error"], "cfbInvalid");
    assert_eq!(record["joined"], true);
    assert_eq!(record["immutableId"], "IMM1");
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
    // The summary says which fields need the report, and where the time is.
    let note = "  no --report: date, workload, conversationName, immutableId, locationId, \
                exportStatus and exportError are null in every record; sent and received are each message's \
                own times\n";
    assert!(run.stderr().contains(note), "{}", run.stderr());
    let json = harness.run(&["export", "read", &zip, "--json"]).await;
    assert!(json.stderr().contains(note), "{}", json.stderr());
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

    // --sender-domain keeps the rows from that domain, and the unjoined item.
    let domains = self::report(
        &harness,
        &[
            row(1, PART, "IPM.Note"),
            row(2, PART, "IPM.Note").replace("alex@contoso.example", "sam@fabrikam.example"),
        ],
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &domains,
            "--sender-domain",
            "FABRIKAM.example",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    let entries: Vec<&str> = records
        .iter()
        .map(|record| record["entry"].as_str().unwrap())
        .collect();
    assert_eq!(entries, [entry(2), entry(3)]);
    assert_eq!(records[1]["joined"], false);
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
            vec!["--sender-domain", "contoso.example"],
            "give the report with --report",
        ),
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
    let run = harness.run(&["--plain", "export", "read", &missing]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stdout().is_empty());
    assert!(run.stderr().contains("--plain"), "{}", run.stderr());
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
            // Items with an error are never dropped, even with the same
            // subject, time and sender.
            (
                5,
                Message::note("Plan").with(RTF, P::Binary(vec![1])).build(),
            ),
            (
                6,
                Message::note("Plan").with(RTF, P::Binary(vec![1])).build(),
            ),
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
    // The kept record stands for itself and the copy dropped; a record
    // with an error has no count.
    let records = lines(&run);
    assert_eq!(copies(&records), [Some(2), Some(1), Some(1), None, None]);
    assert!(records[3].get("copies").is_none());
    // Without the flag every record is written as before, with no count,
    // and the summary names the flag.
    let run = harness.run(&["export", "read", &zip]).await;
    let records = lines(&run);
    assert_eq!(records.len(), 6);
    assert!(records.iter().all(|record| record.get("copies").is_none()));
    assert!(
        run.stderr()
            .contains("records that repeat an earlier one: 1; --thread-dedup drops them"),
        "{}",
        run.stderr()
    );
    assert!(
        !run.stderr().contains("repeats dropped"),
        "{}",
        run.stderr()
    );
    // The same line under --json.
    let run = harness.run(&["--json", "export", "read", &zip]).await;
    assert!(
        run.stderr()
            .contains("records that repeat an earlier one: 1;"),
        "{}",
        run.stderr()
    );
}

/// Each record's `copies`, in order.
fn copies(records: &[Value]) -> Vec<Option<u64>> {
    records
        .iter()
        .map(|record| record["copies"].as_u64())
        .collect()
}

/// A copy with no report row is never dropped: it is what exit 4 is about.
/// It still counts as seen, so a later joined copy is a repeat.
#[tokio::test]
async fn thread_dedup_keeps_an_unjoined_copy_and_counts_it_as_seen() {
    let harness = Harness::new().await;
    let copy = note("Receipt", "Text")
        .with(MESSAGE_ID, P::Unicode("<r1@contoso.example>".into()))
        .build();
    let zip = items(&harness, &[(1, copy.clone()), (2, copy.clone()), (3, copy)]);
    // Item 1 joins, item 2 has no row, item 3 joins.
    let both = report(
        &harness,
        &[row(1, PART, "IPM.Note"), row(3, PART, "IPM.Note")],
    );
    let run = harness
        .run(&["export", "read", &zip, "--report", &both, "--thread-dedup"])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let entries: Vec<String> = lines(&run)
        .iter()
        .map(|record| record["entry"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(entries, [entry(1), entry(2)]);
    // The dropped copy is counted on the first record kept with its ID;
    // the unjoined copy, kept in its own right, stands for itself.
    assert_eq!(copies(&lines(&run)), [Some(2), Some(1)]);
    // With the unjoined copy first, the joined copy after it is a repeat.
    let third = report(&harness, &[row(3, PART, "IPM.Note")]);
    let zip = items(
        &harness,
        &[
            (
                2,
                note("Receipt", "Text")
                    .with(MESSAGE_ID, P::Unicode("<r1@contoso.example>".into()))
                    .build(),
            ),
            (
                3,
                note("Receipt", "Text")
                    .with(MESSAGE_ID, P::Unicode("<r1@contoso.example>".into()))
                    .build(),
            ),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--report", &third, "--thread-dedup"])
        .await;
    let records = lines(&run);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["joined"], false);
    assert_eq!(records[0]["copies"], 2);
    // Without the report, copies after the first are repeats.
    let run = harness
        .run(&["export", "read", &zip, "--thread-dedup"])
        .await;
    assert_eq!(lines(&run).len(), 1);
    // A copy with an error does not hide a later readable copy.
    let zip = items(
        &harness,
        &[
            (
                1,
                Message::note("Receipt")
                    .with(MESSAGE_ID, P::Unicode("<r1@contoso.example>".into()))
                    .with(RTF, P::Binary(vec![1]))
                    .build(),
            ),
            (
                2,
                note("Receipt", "Text")
                    .with(MESSAGE_ID, P::Unicode("<r1@contoso.example>".into()))
                    .build(),
            ),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--thread-dedup"])
        .await;
    let records = lines(&run);
    assert_eq!(records.len(), 2);
    assert_eq!(records[1]["body"], "Text");
    assert_eq!(copies(&records), [None, Some(1)]);
}

/// A message in two items zips: the copy in the second part is dropped and
/// counted on the record kept from the first, which is written before the
/// second part is read.
#[tokio::test]
async fn thread_dedup_counts_a_copy_in_a_later_part() {
    let harness = Harness::new().await;
    let copy = |body: &str| {
        note("Receipt", body)
            .with(MESSAGE_ID, P::Unicode("<r1@contoso.example>".into()))
            .build()
    };
    let part = |name: &str, n: u32, bytes: Vec<u8>| {
        write(&harness, name, items_zip(&[(entry(n).as_str(), bytes)]))
    };
    let first = part(PART, 1, copy("First"));
    let second = part("Items.1.002.export_2026_07_01_0900Z.zip", 2, copy("Second"));
    let run = harness
        .run(&["export", "read", &first, &second, "--thread-dedup"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["body"], "First");
    assert_eq!(records[0]["copies"], 2);
    // Without the flag both are written and the summary counts the repeat.
    let run = harness.run(&["export", "read", &first, &second]).await;
    assert_eq!(lines(&run).len(), 2);
    assert!(
        run.stderr()
            .contains("records that repeat an earlier one: 1;"),
        "{}",
        run.stderr()
    );
}

/// Two records with Internet message IDs repeat only when the IDs do; a
/// record with neither an ID nor a full key is never dropped.
#[tokio::test]
async fn thread_dedup_compares_message_ids_first() {
    let harness = Harness::new().await;
    let with_id =
        |subject: &str, id: &str| note(subject, "Text").with(MESSAGE_ID, P::Unicode(id.into()));
    let zip = items(
        &harness,
        &[
            // Two receipts: the same subject, time and sender, other IDs.
            (1, with_id("Receipt", "<r1@contoso.example>").build()),
            (2, with_id("Receipt", "<r2@contoso.example>").build()),
            // A copy of receipt 1 in another mailbox, delivered later.
            (
                3,
                with_id("Receipt", "<r1@contoso.example>")
                    .with(SUBMIT, P::Time(1_767_607_200))
                    .build(),
            ),
            // With no ID, the same key as receipt 1: a repeat.
            (4, note("Receipt", "Text").build()),
            // Receipt 3 after an ID-less copy of it with receipt 1's key:
            // a message with an ID is dropped only for its own ID.
            (
                7,
                note("Receipt", "Text")
                    .with(SUBMIT, P::Time(1_767_610_800))
                    .build(),
            ),
            (
                8,
                with_id("Receipt", "<r3@contoso.example>")
                    .with(SUBMIT, P::Time(1_767_610_800))
                    .build(),
            ),
            // Drafts with no sent time and no ID: no full key.
            (5, note("Draft", "Text").without(SUBMIT).build()),
            (6, note("Draft", "Text").without(SUBMIT).build()),
        ],
    );
    let run = harness
        .run(&["export", "read", &zip, "--thread-dedup"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let entries: Vec<String> = lines(&run)
        .iter()
        .map(|record| record["entry"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        entries,
        [entry(1), entry(2), entry(7), entry(8), entry(5), entry(6)]
    );
    // Receipt 1 stands for itself, its copy by ID and the ID-less copy
    // with its key; every count together is every record read.
    let counts = copies(&lines(&run));
    assert_eq!(
        counts,
        [Some(3), Some(1), Some(1), Some(1), Some(1), Some(1)]
    );
    assert_eq!(counts.iter().flatten().sum::<u64>(), 8);
    // A run with nothing to drop says nothing about repeats.
    let zip = items(&harness, &[(1, note("One", "Text").build())]);
    let run = harness.run(&["export", "read", &zip]).await;
    assert!(!run.stderr().contains("repeat"), "{}", run.stderr());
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
    // A URL loses its query and keeps the markup and text after it.
    let link = items_zip(&[(
        entry(1).as_str(),
        Message::note("Link")
                .with(
                    HTML,
                    P::Binary(
                        b"<p><a href=\"https://portal.contoso.example/a?token=x1\">Link</a></p><p>Thank you</p>\
                          <a href='https://portal.contoso.example/b?q=x2'>Receipt</a>\
                          <a href=\"https://portal.contoso.example/it's?sig=x3\">Note</a>\
                          <p>'https://portal.contoso.example/O'Brien?sig=x4' and https://portal.contoso.example/c?d=x5</p>\
                          <a title=\"Sales > Returns\" href=\" https://portal.contoso.example/r?id=x6\">Refund</a>\
                          <style>p{background:url(\"https://cdn.contoso.example/bg.png?sig=x7\")}b{color:red}</style>\
                          <a title=\"a > b\" href='https://portal.contoso.example/s?q=x8'>Single</a>\
                          <a href='https://portal.contoso.example/j?f={\"case\":\"x9\"}&amp;token=x10'>Json</a>"
                            .to_vec(),
                    ),
                )
                .build(),
    )]);
    let link = write(&harness, "link.zip", link);
    let run = harness
        .run(&["export", "read", &link, "--body", "html"])
        .await;
    // In a tag a URL ends at the quote that opened its value; between tags
    // at white space or the next tag. Other quotes are part of the URL, so
    // no part of a query is left; a CSS url() loses what follows it.
    assert_eq!(
        lines(&run)[0]["body"],
        "<p><a href=\"https://portal.contoso.example/a?REDACTED \">Link</a></p><p>Thank you</p>\
         <a href='https://portal.contoso.example/b?REDACTED '>Receipt</a>\
         <a href=\"https://portal.contoso.example/it's?REDACTED \">Note</a>\
         <p>'https://portal.contoso.example/O'Brien?REDACTED and https://portal.contoso.example/c?REDACTED </p>\
         <a title=\"Sales > Returns\" href=\" https://portal.contoso.example/r?REDACTED \">Refund</a>\
         <style>p{background:url(\"https://cdn.contoso.example/bg.png?REDACTED </style>\
         <a title=\"a > b\" href='https://portal.contoso.example/s?REDACTED '>Single</a>\
         <a href='https://portal.contoso.example/j?REDACTED '>Json</a>"
    );
    assert_eq!(records[0]["bodySource"], "html");
    assert_eq!(records[1]["body"], "Plain");
    assert_eq!(records[1]["bodySource"], "text");
    assert_eq!(records[2]["error"], "rtfOnly");
    let run = harness
        .run(&["export", "read", &zip, "--body", "none"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(lines(&run).len(), 3);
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
async fn json_past_the_limit_needs_force_buffer() {
    // The limit is lowered for speed; `the_json_limit_is_10000` holds the
    // one the tool ships with.
    const LIMIT: usize = 20;
    const PAST: u32 = 21;
    let limited = |env: &mut ms_purview_cli::env::Env, _: &ms_purview_cli::env::Captured| {
        env.export_read_probe.json_max_items = Some(LIMIT);
    };
    let harness = Harness::new().await;
    let note = note("One", "Text").build();
    let all: Vec<(u32, Vec<u8>)> = (1..=PAST).map(|n| (n, note.clone())).collect();
    let zip = items(&harness, &all);
    let admitted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let probe = ms_purview_cli::export::read::ReadProbe {
        admitted: Some({
            let admitted = admitted.clone();
            std::sync::Arc::new(move |_| {
                admitted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })
        }),
        json_max_items: Some(LIMIT),
        ..Default::default()
    };
    let run = harness
        .run_with(&["--json", "export", "read", &zip], |env, _| {
            env.export_read_probe = probe;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    // Refused before anything is read or written.
    assert_eq!(admitted.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    let message = document["error"]["message"].as_str().unwrap();
    assert!(message.contains("stops at 20; use JSON Lines"), "{message}");
    assert!(message.contains("--force-buffer"), "{message}");
    let run = harness
        .run_with(
            &["--json", "export", "read", &zip, "--force-buffer"],
            limited,
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0);
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["count"], PAST);
    // --thread-dedup may bring the document under the limit, so it is not
    // refused up front: 21 copies of one message are one record.
    let run = harness
        .run_with(
            &["--json", "export", "read", &zip, "--thread-dedup"],
            limited,
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["count"], 1);
    assert_eq!(document["results"][0]["copies"], PAST);
    // 21 messages that are not copies stay past the limit: refused
    // while they are counted, with nothing written.
    let distinct: Vec<(u32, Vec<u8>)> = (1..=PAST)
        .map(|n| {
            let id = format!("<m{n}@contoso.example>");
            let message = self::note("One", "Text").with(MESSAGE_ID, P::Unicode(id));
            (n, message.build())
        })
        .collect();
    let distinct = items(&harness, &distinct);
    let run = harness
        .run_with(
            &["--json", "export", "read", &distinct, "--thread-dedup"],
            limited,
        )
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert!(document["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--force-buffer"));
    let run = harness
        .run_with(
            &[
                "--json",
                "export",
                "read",
                &distinct,
                "--thread-dedup",
                "--force-buffer",
            ],
            limited,
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0);
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert_eq!(document["count"], PAST);
    // With a filter the limit is met while reading; the report's warning
    // about a missing column waits for the document, so stderr stays
    // empty when the run fails.
    let header = HEADER.replace(",Conversation type", "");
    // More rows than messages, so that the report is read in several
    // 64 KiB pieces.
    let rows: String = (1..=1_000)
        .map(|n| {
            format!(
                "<m{n}@contoso.example>,IMM{n},IPM.Note,2026-07-01 08:00:00Z,alex@contoso.example,\
                 Orders,,2,Exchange,False,00000000-0000-4000-8000-000000000001,\
                 {PART}\\Exchange\\Items\\{n:032x}.msg,Successful\n"
            )
        })
        .collect();
    assert!(rows.len() > 64 << 10);
    let report = write(
        &harness,
        "Reports-x.zip",
        items_zip(&[("Items_0_x.csv", format!("{header}\n{rows}").into_bytes())]),
    );
    let run = harness
        .run_with(
            &[
                "--json",
                "export",
                "read",
                &zip,
                "--report",
                &report,
                "--workload",
                "exchange",
            ],
            limited,
        )
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    let document: Value = serde_json::from_str(&run.stdout()).unwrap();
    assert!(document["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--force-buffer"));
    let run = harness
        .run_with(
            &[
                "export",
                "read",
                &zip,
                "--report",
                &report,
                "--entry",
                &entry(1),
            ],
            limited,
        )
        .await;
    assert!(
        run.stderr().contains("warning: columns missing"),
        "{}",
        run.stderr()
    );
}

#[test]
fn the_json_limit_is_10000() {
    use ms_purview_cli::export::read::{ReadProbe, JSON_MAX_ITEMS};
    assert_eq!(JSON_MAX_ITEMS, 10_000);
    assert_eq!(ReadProbe::default().json_limit(), JSON_MAX_ITEMS);
}

/// A part saved under another name joins by the server's name in the
/// `manifest.json` beside it, as in `export index`.
#[tokio::test]
async fn a_part_saved_under_another_name_joins_by_its_manifest_name() {
    let harness = Harness::new().await;
    let bytes = items_zip(&[(entry(1).as_str(), note("One", "Text").build())]);
    let saved = write(&harness, "saved.zip", bytes);
    let size = std::fs::metadata(&saved).unwrap().len();
    let manifest = serde_json::json!({
        "version": 1,
        "files": [{
            "caseId": "00000000-0000-4000-8000-000000000001",
            "operationId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
            "action": "export",
            "serverFileName": PART,
            "fileName": "saved.zip",
            "size": size,
            "sha256": "00",
            "downloadedAt": "2026-07-01T09:00:00Z"
        }]
    });
    write(&harness, "manifest.json", manifest.to_string().into_bytes());
    let report = report(&harness, &[row(1, PART, "IPM.Note")]);
    let run = harness
        .run(&["export", "read", &saved, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let record = &lines(&run)[0];
    assert_eq!(record["part"], PART);
    assert_eq!(record["joined"], true);
}

#[tokio::test]
async fn cut_quoted_knows_every_marker_with_trailing_spaces() {
    let harness = Harness::new().await;
    let underscores = "_".repeat(32);
    let zip = items(
        &harness,
        &[
            (
                1,
                note("A", "Kept.\nFrom: Sam Example\nSent: Monday").build(),
            ),
            (
                2,
                note("B", &format!("Kept.\n{underscores}  \nFrom earlier")).build(),
            ),
            (
                3,
                note("C", "Kept.\n----- Original Message ----- \nOld").build(),
            ),
            (
                4,
                note("D", "Kept.\nOn Monday, Sam wrote:\t\n> Old").build(),
            ),
            // A marker inside a line is not one.
            (5, note("E", "Kept. On Monday, Sam wrote: yes").build()),
        ],
    );
    let run = harness.run(&["export", "read", &zip, "--cut-quoted"]).await;
    let records = lines(&run);
    for record in &records[..4] {
        assert_eq!(record["body"], "Kept.", "{}", record["entry"]);
        assert_eq!(record["quotedCut"], true);
    }
    assert_eq!(records[4]["quotedCut"], false);
    let run = harness
        .run(&["export", "read", &zip, "--cut-quoted", "--body", "none"])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stderr().contains("--cut-quoted cuts text bodies"));
}

#[tokio::test]
async fn body_html_with_an_empty_html_body_gives_the_text_body() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[(
            1,
            note("One", "Plain text")
                .with(HTML, P::Binary(b"  \r\n".to_vec()))
                .build(),
        )],
    );
    let run = harness
        .run(&["export", "read", &zip, "--body", "html"])
        .await;
    let record = &lines(&run)[0];
    assert_eq!(record["body"], "Plain text");
    assert_eq!(record["bodySource"], "text");
}

#[tokio::test]
async fn an_immutable_id_that_matches_nothing_exits_4_and_a_blank_zip_is_refused() {
    let harness = Harness::new().await;
    let zip = items(&harness, &[(1, note("One", "Text").build())]);
    let report = report(&harness, &[row(1, PART, "IPM.Note")]);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--immutable-id",
            "IMM9",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(run.stdout().is_empty());
    assert!(
        run.stderr()
            .contains("not asked for: 1; asked for and not found: 1"),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("IMM9"));
    let run = harness.run(&["export", "read", " "]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run
        .stderr()
        .contains("<ITEMS_ZIP> was given an empty value"));
}

const COPILOT: &str = "IPM.SkypeTeams.Message.Copilot.BizChat";

/// A Copilot conversation, by its row's class or, with no row, its own, is
/// left out and counted unless `--include-copilot`; the other items are
/// read as before, and the exit code is unchanged.
#[tokio::test]
async fn copilot_conversations_are_left_out_unless_asked_for() {
    let harness = Harness::new().await;
    let copilot = note("Copilot prompt", "Prompt text")
        .with(0x001A, P::Unicode(COPILOT.into()))
        .build();
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, note("Two", "Prompt text").build()),
            (3, copilot),
        ],
    );
    // Item 2 is a Copilot conversation by its row alone (its own class is
    // IPM.Note), so it is skipped unread; item 3 has no row and is one by
    // its own class.
    let report = report(&harness, &[row(1, PART, "IPM.Note"), row(2, PART, COPILOT)]);
    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    let records = lines(&run);
    assert_eq!(records.len(), 1, "{}", run.stdout());
    assert_eq!(records[0]["entry"], entry(1));
    assert!(!run.stdout().contains("Prompt text"));
    // Item 3 has no row, so the run is still incomplete (exit 4) for that.
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(
        run.stderr()
            .contains("Copilot conversations left out: 2 (--include-copilot writes them)"),
        "{}",
        run.stderr()
    );
    assert!(
        run.stderr()
            .contains("note: a search over every mailbox does not search posts in standard Teams"),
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
            "--include-copilot",
        ])
        .await;
    assert_eq!(lines(&run).len(), 3, "{}", run.stdout());
    assert!(!run.stderr().contains("Copilot"), "{}", run.stderr());
    assert!(
        run.stderr()
            .contains("note: a search over every mailbox does not search posts in standard Teams"),
        "{}",
        run.stderr()
    );

    // Without a report, the class is the item's own: only item 3 is one.
    let run = harness.run(&["export", "read", &zip]).await;
    assert_eq!(lines(&run).len(), 2, "{}", run.stdout());
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.stderr().contains("Copilot conversations left out: 1"));

    // A Copilot item with an error is left out, and the error still makes
    // the run incomplete.
    let empty = Message::note("Empty")
        .with(0x001A, P::Unicode(COPILOT.into()))
        .build();
    let zip = items(&harness, &[(1, note("One", "Text").build()), (2, empty)]);
    let run = harness.run(&["export", "read", &zip]).await;
    assert_eq!(lines(&run).len(), 1, "{}", run.stdout());
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(run.stderr().contains("Copilot conversations left out: 1"));
    assert!(
        run.stderr()
            .contains("export read: 2 items read, 1 with an error"),
        "{}",
        run.stderr()
    );
}

/// `export index` does not list an entry whose row is a Copilot
/// conversation, because its title can hold the prompt; it still joins.
#[tokio::test]
async fn export_index_does_not_list_copilot_conversations_unless_asked_for() {
    let harness = Harness::new().await;
    let zip = items(
        &harness,
        &[
            (1, note("One", "Text").build()),
            (2, note("Two", "Text").build()),
        ],
    );
    let report = report(&harness, &[row(1, PART, "IPM.Note"), row(2, PART, COPILOT)]);
    let run = harness
        .run(&["export", "index", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 1, "{}", run.stdout());
    assert_eq!(records[0]["entry"], entry(1));
    assert!(!run.stdout().contains("Orders 2"));
    assert!(
        run.stderr()
            .contains("Copilot conversations not listed: 1 (--include-copilot lists them)"),
        "{}",
        run.stderr()
    );
    let run = harness
        .run(&[
            "export",
            "index",
            &zip,
            "--report",
            &report,
            "--include-copilot",
        ])
        .await;
    assert_eq!(lines(&run).len(), 2, "{}", run.stdout());
}

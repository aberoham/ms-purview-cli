//! `export index` and `export read` account for every entry of the parts
//! given and every row of the report (`docs/SPEC.md` section 4.13): each is
//! read, listed, left out as asked, or a reason for exit 4. Every value is
//! synthetic.

use crate::support;

use serde_json::{json, Value};
use support::msggen::{items_zip, Message, Value as P};
use support::*;

const PART: &str = "Items.1.001.export.zip";
const OTHER_PART: &str = "Items.1.002.export.zip";
const HTML: &str = "Exchange/alex/TeamsMessagesData/Fragment.html";
const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Conversation type,Recipient count,Workload,\
                      Has attachment,Location ID,Target path,Status,Error detail";
const COPILOT: &str = "IPM.SkypeTeams.Message.Copilot.Word";

fn mail(n: u32) -> String {
    format!("Exchange/Items/{n:032x}.msg")
}

/// Row `n`, dated 2026-07-0`n`, for `entry` of `part`, with `status`, the
/// `Status` and `Error detail` columns.
fn row(n: u32, class: &str, part: &str, entry: &str, status: &str) -> String {
    let path = match entry {
        "" => String::new(),
        entry => format!("{part}\\{}", entry.replace('/', "\\")),
    };
    format!(
        "<m{n}@contoso.example>,IMM{n},{class},2026-07-0{n} 08:00:00Z,alex@contoso.example,\
         Orders {n},,Mail,1,Exchange,False,L{n},\"{path}\",{status}\n"
    )
}

fn write(harness: &Harness, name: &str, entries: &[(&str, Vec<u8>)]) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, items_zip(entries)).unwrap();
    path.to_string_lossy().into_owned()
}

fn report(harness: &Harness, rows: &[String]) -> String {
    let csv = format!("{HEADER}\n{}", rows.concat()).into_bytes();
    write(harness, "Reports-x.zip", &[("Items_0_2026-07-01.csv", csv)])
}

fn note(n: u32) -> Vec<u8> {
    Message::note(&format!("Orders {n}"))
        .with(0x1000, P::Unicode("Text".into()))
        .build()
}

/// An export with one of everything: an item, a document, a fragment, two
/// folders, and rows for those three, for two items Purview did not export,
/// for one that its part lacks, for two of a part not given, a repeat and
/// one with no path.
fn export(harness: &Harness) -> (String, String) {
    export_with(harness, "Canary reason")
}

/// `export`, with the reason that one item was not exported.
fn export_with(harness: &Harness, reason: &str) -> (String, String) {
    let zip = write(
        harness,
        PART,
        &[
            ("Exchange/", Vec::new()),
            ("Exchange/Items/", Vec::new()),
            (&mail(1), note(1)),
            ("SharePoint/Items/Plan.pdf", b"%PDF-1.7".to_vec()),
            (HTML, b"<p>Part of a message</p>".to_vec()),
        ],
    );
    let rows = [
        row(1, "IPM.Note", PART, &mail(1), "Successful,"),
        row(
            2,
            "IPM.File",
            PART,
            "SharePoint/Items/Plan.pdf",
            "Successful,",
        ),
        row(3, "IPM.File", PART, HTML, "Successful,"),
        row(4, "IPM.Note", PART, "", &format!("Skipped,{reason}")),
        row(5, "IPM.File", PART, &mail(5), "Retrieval error,Timed out"),
        row(6, "IPM.Note", PART, &mail(6), "Successful,"),
        row(7, "IPM.Note", OTHER_PART, &mail(7), "Successful,"),
        row(8, "IPM.Note", OTHER_PART, &mail(8), "Successful,"),
        row(1, "IPM.Note", PART, &mail(1), "Successful,"),
        row(9, "IPM.Note", PART, "", "Successful,"),
        row(9, COPILOT, PART, "", "Skipped,A prompt"),
    ];
    (zip, report(harness, &rows))
}

fn lines(run: &Run) -> Vec<Value> {
    run.stdout()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn kinds(records: &[Value]) -> Vec<&str> {
    records
        .iter()
        .map(|record| record["kind"].as_str().unwrap())
        .collect()
}

/// The codes of the run's exit-4 reasons, from stderr.
fn reasons(run: &Run) -> Vec<String> {
    run.stderr()
        .lines()
        .filter_map(|line| line.strip_prefix("incomplete: "))
        .map(|line| line.split(": ").take(2).collect::<Vec<_>>().join(": "))
        .collect()
}

#[tokio::test]
async fn every_entry_and_row_is_listed_or_a_reason() {
    let harness = Harness::new().await;
    let (zip, report) = export(&harness);
    for command in ["index", "read"] {
        let run = harness
            .run(&["export", command, &zip, "--report", &report])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        let records = lines(&run);
        assert_eq!(
            kinds(&records),
            [
                "message",
                "document",
                "notUnderstood",
                "notExported",
                "notExported"
            ],
            "{command}"
        );
        let fragment = &records[2];
        assert_eq!(fragment["entry"], HTML);
        assert_eq!(fragment["joined"], true);
        assert_eq!(fragment["size"], 24);
        assert_eq!(fragment["class"], "IPM.File");
        let skipped = &records[3];
        for key in ["entry", "part", "joined", "size"] {
            assert_eq!(skipped[key], Value::Null, "{key}");
        }
        assert_eq!(skipped["exportStatus"], "Skipped");
        assert_eq!(skipped["exportError"], "Canary reason");
        assert_eq!(skipped["class"], "IPM.Note");
        assert_eq!(skipped["immutableId"], "IMM4");
        assert_eq!(skipped["internetMessageId"], "<m4@contoso.example>");
        assert_eq!(skipped["date"], "2026-07-04T08:00:00Z");
        assert_eq!(records[4]["exportStatus"], "Retrieval error");
        assert_eq!(records[0]["exportError"], Value::Null);
        assert_eq!(
            reasons(&run),
            [
                "ContentNotUnderstood: 1 entry holds content that this tool does not read, so \
                 look at it",
                "ItemsNotExported: 2 items were not exported by Purview, as its report says",
                "RowsUnjoined: 3 report rows have no entry",
                "PartMissing: 2 report rows are in 1 part not given",
            ],
            "{command}"
        );
        assert!(run.stderr().contains("2 empty folders not listed"));
        assert!(run.stderr().contains("Copilot conversations"));
        assert!(!run.stderr().contains("Canary"), "{}", run.stderr());
        assert!(!run.stdout().contains("A prompt"));
    }
    // `export read` gives what the row says of the message, in its own keys.
    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    let skipped = &lines(&run)[3];
    assert_eq!(skipped["subject"], "Orders 4");
    assert_eq!(
        skipped["from"],
        json!({"name": null, "address": "alex@contoso.example"})
    );
    assert_eq!(skipped["error"], Value::Null);
}

/// A review set's PST export has such a row for each attachment of an email.
#[tokio::test]
async fn attachments_left_inside_their_email_are_counted_as_such() {
    let harness = Harness::new().await;
    let (zip, report) = export_with(&harness, "Skipped email native attachment");
    for command in ["index", "read"] {
        let run = harness
            .run(&["export", command, &zip, "--report", &report])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        let told = "2 items were not exported by Purview, as its report says: their kind is \
                    notExported, and exportError gives the reason. 1 of them is an attachment of \
                    an email, which Purview leaves inside the email";
        assert!(run.stderr().contains(told), "{command}: {}", run.stderr());
    }
}

#[tokio::test]
async fn a_run_asked_for_less_answers_for_what_it_was_asked() {
    let harness = Harness::new().await;
    let (zip, report) = export(&harness);
    let read = async |flags: &[&str]| {
        let mut args = vec!["export", "read", &zip, "--report", &report];
        args.extend(flags);
        let run = harness.run(&args).await;
        let kinds = kinds(&lines(&run)).join(",");
        (run.outcome.exit_code, kinds, reasons(&run))
    };
    // A filter hides no row that passes it, and answers for no other.
    let (code, kinds, why) = read(&["--until", "2026-07-02"]).await;
    assert_eq!((code, kinds.as_str()), (4, "message,document"));
    assert_eq!(why, ["RowsUnjoined: 1 report row has no entry"]);
    let (code, kinds, why) = read(&["--since", "2026-07-08"]).await;
    assert_eq!((code, kinds.as_str()), (4, ""));
    assert_eq!(why.len(), 2, "{why:?}");
    assert!(why[0].starts_with("RowsUnjoined: 1 "), "{why:?}");
    assert!(why[1].starts_with("PartMissing: 1 "), "{why:?}");
    // A selection answers for the items named alone.
    let plan = "SharePoint/Items/Plan.pdf";
    let (code, kinds, why) = read(&["--entry", plan]).await;
    assert_eq!((code, kinds.as_str(), why.len()), (0, "document", 0));
    // The entry is read; the second row that names it has nothing left.
    let (code, kinds, why) = read(&["--entry", &mail(1)]).await;
    assert_eq!((code, kinds.as_str()), (4, "message"));
    assert_eq!(why, ["RowsUnjoined: 1 report row has no entry"]);
    let (code, kinds, why) = read(&["--immutable-id", "IMM4"]).await;
    assert_eq!((code, kinds.as_str(), why.len()), (4, "notExported", 1));
    // Found, and left out by the filter as an item that is there would be.
    let (code, kinds, _) = read(&["--immutable-id", "IMM4", "--since", "2026-07-05"]).await;
    assert_eq!((code, kinds.as_str()), (0, ""));
    let (code, kinds, _) = read(&["--immutable-id", "IMM7", "--since", "2026-07-08"]).await;
    assert_eq!((code, kinds.as_str()), (0, ""));
    let (code, kinds, why) = read(&["--immutable-id", "IMM7"]).await;
    assert_eq!((code, kinds.as_str()), (4, ""));
    assert!(why[0].starts_with("SelectionUnmatched: 1 "), "{why:?}");
    assert!(why[1].starts_with("PartMissing: 1 "), "{why:?}");
    let (code, kinds, why) = read(&["--entry", &mail(6)]).await;
    assert_eq!((code, kinds.as_str(), why.len()), (4, "", 2));
}

/// An item whose row has a date that cannot be read may be the one asked for.
#[tokio::test]
async fn a_date_filter_never_hides_an_undated_row() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &[(&mail(1), note(1))]);
    let no_date = |row: String| row.replace("08:00:00Z", "").replace("2026-07-0", "x");
    let undated = no_date(row(4, "IPM.Note", PART, "", "Skipped,"));
    let rows = [
        no_date(row(1, "IPM.Note", PART, &mail(1), "Successful,")),
        undated.clone(),
        undated.replace("Exchange,False", "SharePoint,False"),
    ];
    let report = report(&harness, &rows);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--since",
            "2026-07-01",
            "--workload",
            "Exchange",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4);
    assert_eq!(kinds(&lines(&run)), ["message", "notExported"]);
}

/// An entry whose row says that the export of it failed may be a part of
/// the item, so it is not joined to that row and both are reasons.
#[tokio::test]
async fn an_entry_whose_own_row_says_it_failed_is_not_taken_as_whole() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &[(&mail(1), note(1))]);
    let failed = row(1, "IPM.Note", PART, &mail(1), "Retrieval error,Timed out");
    let report = report(&harness, &[failed]);
    for command in ["index", "read"] {
        let run = harness
            .run(&["export", command, &zip, "--report", &report])
            .await;
        let records = lines(&run);
        assert_eq!(kinds(&records), ["message", "notExported"]);
        assert_eq!(records[0]["joined"], false);
        assert_eq!(reasons(&run).len(), 2, "{}", run.stderr());
    }
}

#[tokio::test]
async fn one_entry_or_row_is_one_reason() {
    let harness = Harness::new().await;
    // A fragment with no row, and Copilot rows that are left out.
    let zip = write(&harness, PART, &[(HTML, b"x".to_vec())]);
    let report = report(
        &harness,
        &[
            row(1, COPILOT, OTHER_PART, &mail(1), "Successful,"),
            row(2, COPILOT, PART, "", "Successful,"),
        ],
    );
    for command in ["index", "read"] {
        let run = harness
            .run(&["export", command, &zip, "--report", &report])
            .await;
        assert_eq!(run.outcome.exit_code, 4);
        let why = reasons(&run);
        assert_eq!(why.len(), 1, "{why:?}");
        assert!(why[0].starts_with("ContentNotUnderstood: 1 "), "{why:?}");
        assert!(run.stderr().contains("Copilot conversations"));
    }
}

/// Two rows can name one entry when Purview tried an item twice.
#[tokio::test]
async fn a_row_that_was_not_exported_never_takes_the_entry_of_one_that_was() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &[(&mail(1), note(1))]);
    let failed = row(2, "IPM.Note", PART, &mail(1), "Retrieval error,Timed out");
    let good = row(1, "IPM.Note", PART, &mail(1), "Successful,");
    for rows in [[failed.clone(), good.clone()], [good, failed]] {
        let report = report(&harness, &rows);
        for command in ["index", "read"] {
            let run = harness
                .run(&["export", command, &zip, "--report", &report])
                .await;
            let records = lines(&run);
            assert_eq!(kinds(&records), ["message", "notExported"]);
            assert_eq!(records[0]["immutableId"], "IMM1");
            assert_eq!(records[1]["immutableId"], "IMM2");
            assert_eq!(reasons(&run).len(), 1, "{}", run.stderr());
        }
    }
}

/// What Purview left of a Copilot conversation can have its title as its
/// name, and only the row that failed says what it is.
#[tokio::test]
async fn a_failed_copilot_conversation_is_not_listed_by_its_name() {
    let harness = Harness::new().await;
    let left = "Exchange/alex/TeamsMessagesData/Canary title.html";
    let zip = write(
        &harness,
        PART,
        &[(&mail(1), note(1)), (left, b"<p>x</p>".to_vec())],
    );
    let rows = [
        row(1, "IPM.Note", PART, &mail(1), "Successful,"),
        row(2, COPILOT, PART, left, "Retrieval error,Timed out"),
    ];
    let report = report(&harness, &rows);
    for command in ["index", "read"] {
        let args = ["export", command, &zip, "--report", &report];
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        assert_eq!(kinds(&lines(&run)), ["message"]);
        assert!(!format!("{}{}", run.stdout(), run.stderr()).contains("Canary"));
        let all = harness
            .run(&[&args[..], &["--include-copilot"]].concat())
            .await;
        assert_eq!(all.outcome.exit_code, 4);
        assert_eq!(
            kinds(&lines(&all)),
            ["message", "notUnderstood", "notExported"]
        );
    }
}

#[tokio::test]
async fn the_reason_of_purview_is_wrapped_and_the_order_is_the_same_for_every_jobs() {
    let harness = Harness::new().await;
    let (zip, report) = export(&harness);
    let read = async |flags: &[&str]| {
        let mut args = vec!["export", "read", &zip, "--report", &report];
        args.extend(flags);
        harness.run(&args).await
    };
    let wrapped = read(&["--json", "--wrap-untrusted", "--results-only"]).await;
    assert_eq!(wrapped.outcome.exit_code, 4);
    let document = wrapped.json();
    let record = &document["results"][3];
    for key in ["exportError", "exportStatus", "subject"] {
        let text = record[key].as_str().unwrap();
        assert!(text.starts_with("[UNTRUSTED:"), "{key}: {text}");
    }
    assert_eq!(record["kind"], "notExported");
    let codes: Vec<&Value> = document["outcome"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reason| &reason["code"])
        .collect();
    assert_eq!(codes.len(), 4, "{codes:?}");
    let one = read(&["--jobs", "1"]).await;
    for flags in [&["--jobs", "8"][..], &["--thread-dedup"]] {
        let other = read(flags).await;
        assert_eq!(kinds(&lines(&other)), kinds(&lines(&one)), "{flags:?}");
        assert_eq!(reasons(&other), reasons(&one), "{flags:?}");
    }
    assert_eq!(read(&["--jobs", "8"]).await.stdout(), one.stdout());
}

//! `purview export read` and `export index` on several exports in one run,
//! and `--dedup` (`docs/SPEC.md` section 4.13), in process, on parts and
//! reports written here. Every value is synthetic.

use crate::support;
use ms_purview_cli::export::read::MAX_HELD_IN;

use serde_json::Value;
use support::msggen::{attachment, embedded_message, items_zip, Message, Value as P};
use support::pstgen::{Folder, Pst};
use support::*;

const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Location ID,Target path,Status";
const ONE: &str = "Items.1.001.export_2026_07_01_0900Z.zip";
const TWO: &str = "Items.1.001.export_2026_07_02_0900Z.zip";

fn write(harness: &Harness, name: &str, bytes: Vec<u8>) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

/// An export of `messages` in the mailbox `location`: its part and report.
fn export(harness: &Harness, name: &str, location: &str, messages: &[Message]) -> [String; 2] {
    let entry = |n: usize| format!("Exchange/Items/{n:032x}.msg");
    let names: Vec<String> = (1..=messages.len()).map(entry).collect();
    let items: Vec<(&str, Vec<u8>)> = names
        .iter()
        .zip(messages)
        .map(|(name, message)| (name.as_str(), message.build()))
        .collect();
    let rows: String = names
        .iter()
        .map(|entry| {
            let path = entry.replace('/', "\\");
            format!(
                ",IMM,IPM.Note,2026-01-05 09:00:00Z,alex@contoso.example,Row {location},{location},\
                 {name}\\{path},Successful\n"
            )
        })
        .collect();
    let csv = format!("\u{feff}{HEADER}\n{rows}").into_bytes();
    let report = items_zip(&[("Items_0_2026-07-01.csv", csv)]);
    [
        write(harness, name, items_zip(&items)),
        write(harness, &format!("Reports-{name}"), report),
    ]
}

/// A message with an ID, a body and a file attached.
fn note(id: &str, body: &str, file: &[u8]) -> Message {
    let mut message = Message::note("Orders")
        .with(0x1000, P::Unicode(body.into()))
        .with(0x1035, P::Unicode(format!("<{id}@contoso.example>")));
    message.attachments.push(attachment("orders.txt", file));
    message
}

fn lines(run: &Run) -> Vec<Value> {
    let lines = run.stdout();
    let lines = lines.lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn locations(record: &Value) -> Vec<&str> {
    let held = record["heldIn"].as_array().unwrap();
    held.iter()
        .map(|held| held["locationId"].as_str().unwrap())
        .collect()
}

/// One run reads two exports, joins each to its own report and writes the
/// message that both hold once, whatever `--jobs` says.
#[tokio::test]
async fn a_message_in_two_exports_is_written_once() {
    let harness = Harness::new().await;
    let same = note("m1", "The order", b"one");
    // The time it arrived is each mailbox's own.
    let received = same.clone().with(0x0E06, P::Time(1_767_603_900));
    let only = note("m2", "Another", b"one");
    let [one, report_one] = export(&harness, ONE, "L1", &[same]);
    let [two, report_two] = export(&harness, TWO, "L2", &[only, received]);
    let base = [
        "export",
        "read",
        &one,
        &two,
        "--report",
        &report_one,
        "--report",
        &report_two,
    ];
    let run = harness.run(&base).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    for record in &records {
        assert_eq!(record["joined"], true);
        assert!(record["heldIn"].is_null());
    }
    let run = harness.run(&[&base[..], &["--dedup"]].concat()).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let kept = lines(&run);
    assert_eq!(kept.len(), 2);
    assert_eq!(locations(&kept[0]), ["L1", "L2"]);
    assert_eq!(kept[0]["heldIn"][1]["part"], TWO);
    assert_eq!(kept[0]["heldIn"][1]["entry"], records[2]["entry"]);
    assert_eq!(locations(&kept[1]), ["L2"]);
    assert!(run
        .stderr()
        .contains("copies dropped by --dedup, each named in heldIn: 1"));
    for jobs in ["1", "8"] {
        let args = [&base[..], &["--dedup", "--jobs", jobs]].concat();
        assert_eq!(harness.run(&args).await.stdout(), run.stdout());
    }
    let index = harness
        .run(&[
            "export",
            "index",
            &one,
            &two,
            "--report",
            &report_one,
            "--report",
            &report_two,
        ])
        .await;
    assert_eq!(index.outcome.exit_code, 0, "{}", index.stderr());
    assert_eq!(lines(&index).len(), 3);
}

/// Copies that differ in anything a reader could care about are all written,
/// even where the record itself would not show the difference.
#[tokio::test]
async fn copies_that_differ_are_all_written() {
    let harness = Harness::new().await;
    let base = note("m1", "The order", b"one");
    let mut bcc = base.clone();
    bcc.recipients
        .push(support::msggen::recipient("Kim", "kim@contoso.example", 3));
    let forward = |text: &str| {
        let mut message = base.clone();
        let inner = note("m9", text, b"same");
        message
            .embedded
            .push((embedded_message("Forwarded"), inner));
        message
    };
    let lost = base
        .clone()
        .with(0x1000, P::Unicode("The \u{fffd}rder".into()));
    // A body in another form, an attachment's declared type, and RTF that
    // cannot be decoded.
    let odd = base.clone().with(0x1000, P::String8(b"x".to_vec()));
    let mut typed = base.clone();
    typed.attachments[0] = attachment("orders.txt", b"one").with(0x370E, P::Unicode("a/b".into()));
    let rich = base.clone().with(0x1009, P::Binary(b"not RTF".to_vec()));
    // A type that text is not read from.
    let binary = base.clone().with(0x0070, P::Binary(b"topic".to_vec()));
    let mut named = base.clone();
    named.attachments[0] = attachment("orders.txt", b"one").with(0x3707, P::Binary(b"a".to_vec()));
    let no_id = base.clone().without(0x1035);
    let link = |to: &str| {
        let html = format!("<p>See <a href=\"https://contoso.example/{to}\">this</a></p>");
        base.clone().with(0x1013, P::Binary(html.into_bytes()))
    };
    let messages = [
        base.clone(),
        note("m1", "The order", b"two"),
        bcc,
        forward("First"),
        forward("Second"),
        link("a"),
        link("b"),
        lost.clone(),
        lost,
        no_id.clone(),
        no_id,
        odd,
        typed,
        rich.clone(),
        rich,
        binary.clone(),
        binary,
        named.clone(),
        named,
    ];
    let [part, report] = export(&harness, ONE, "L1", &messages);
    let args = [
        "export", "read", &part, "--report", &report, "--body", "none",
    ];
    let run = harness.run(&[&args[..], &["--dedup"]].concat()).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(lines(&run).len(), messages.len());
    assert!(
        run.stderr()
            .contains("messages not compared, each written: 10 "),
        "{}",
        run.stderr()
    );
}

/// An item of a `.pst` file is compared as a `.msg` is, and named by its item.
#[tokio::test]
async fn copies_in_pst_files_are_compared() {
    let harness = Harness::new().await;
    let file = |other: &str| {
        let folder = Folder::new("Inbox")
            .message(note("m1", "The order", b"one"))
            .message(note("m2", other, b"one"));
        Pst::new(&[folder]).build()
    };
    let part = write(
        &harness,
        "PSTs.1.001.export_2026_07_01_0900Z.zip",
        items_zip(&[
            ("Exchange/alex.pst", file("A")),
            ("Exchange/sam.pst", file("B")),
        ]),
    );
    let run = harness.run(&["export", "read", &part, "--dedup"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    let held = records[0]["heldIn"].as_array().unwrap();
    assert_eq!(held.len(), 2);
    assert_eq!(held[1]["entry"], "Exchange/sam.pst");
    assert_eq!(held[1]["item"], records[0]["item"]);
}

/// `--match` marks a message by its row too, so copies marked otherwise are
/// both written; and what cannot be one run is refused.
#[tokio::test]
async fn marks_are_compared_and_reports_must_differ() {
    let harness = Harness::new().await;
    let message = note("m1", "The order", b"one");
    let [one, report_one] = export(&harness, ONE, "L1", std::slice::from_ref(&message));
    let [two, report_two] = export(&harness, TWO, "L2", &[message]);
    let base = ["export", "read", &one, &two, "--dedup", "--match", "order"];
    let run = harness
        .run(
            &[
                &base[..],
                &["--report", &report_one, "--report", &report_two],
            ]
            .concat(),
        )
        .await;
    assert_eq!(lines(&run).len(), 1);
    let args = ["export", "read", &one, &two, "--dedup", "--match", "L2"];
    let run = harness
        .run(
            &[
                &args[..],
                &["--report", &report_one, "--report", &report_two],
            ]
            .concat(),
        )
        .await;
    let marks: Vec<Value> = lines(&run)
        .iter()
        .map(|r| r["localMatch"].clone())
        .collect();
    assert_eq!(marks.len(), 2, "{marks:?}");
    let twice = [
        &base[..],
        &["--report", &report_one, "--report", &report_one],
    ]
    .concat();
    let run = harness.run(&twice).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.stdout(), "");
    assert!(
        run.stderr().contains("give each report once"),
        "{}",
        run.stderr()
    );
    let copy = write(
        &harness,
        "Reports-copy.zip",
        std::fs::read(&report_one).unwrap(),
    );
    let twice = [&base[..], &["--report", &report_one, "--report", &copy]].concat();
    let run = harness.run(&twice).await;
    assert!(
        run.stderr().contains("name the same part"),
        "{}",
        run.stderr()
    );
    let run = harness
        .run(&[&base[..], &["--thread-dedup"]].concat())
        .await;
    assert_eq!(run.outcome.exit_code, 1);
}

/// A record names a bounded number of places; no copy past them is lost.
#[tokio::test]
async fn a_message_held_in_very_many_places_is_written_again() {
    let harness = Harness::new().await;
    let count = 2 * MAX_HELD_IN + 1;
    let folder = (0..count).fold(Folder::new("Inbox"), |folder, _| {
        folder.message(note("m1", "The order", b"one"))
    });
    let part = write(
        &harness,
        "PSTs.1.001.export_2026_07_01_0900Z.zip",
        items_zip(&[("Exchange/alex.pst", Pst::new(&[folder]).build())]),
    );
    let run = harness.run(&["export", "read", &part, "--dedup"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let held: Vec<usize> = lines(&run)
        .iter()
        .map(|record| record["heldIn"].as_array().unwrap().len())
        .collect();
    assert_eq!(held, [MAX_HELD_IN, MAX_HELD_IN, 1]);
}

/// Should an item be read differently the second time, whether or not it has
/// copies, nothing that rests on the first is written after it.
#[tokio::test]
async fn a_second_pass_that_differs_stops_the_run() {
    let harness = Harness::new().await;
    let folder = Folder::new("Inbox")
        .message(note("m1", "The order", b"one"))
        .message(note("m2", "Alone", b"one"))
        .message(note("m1", "The order", b"one"));
    let part = write(
        &harness,
        "PSTs.1.001.export_2026_07_01_0900Z.zip",
        items_zip(&[("Exchange/alex.pst", Pst::new(&[folder]).build())]),
    );
    for item in 0..3 {
        // The first pass runs no hook.
        let hook: ms_purview_cli::export::read::ItemHook = std::sync::Arc::new(move |index| {
            assert_ne!(index, item, "a synthetic failure");
        });
        let run = harness
            .run_with(&["export", "read", &part, "--dedup"], |env, _| {
                env.export_read_probe.reading_pst = Some(hook.clone());
            })
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{item}");
        assert!(run.stderr().contains("same way twice"), "{}", run.stderr());
        assert_eq!(lines(&run).len(), item);
    }
}

/// A copy whose own row gives it an attachment that it does not list is never
/// dropped, so that the record the exit code is about is there.
#[tokio::test]
async fn a_copy_without_its_attachment_is_written() {
    let harness = Harness::new().await;
    let bare = Message::note("Orders")
        .with(0x1000, P::Unicode("The order".into()))
        .with(0x1035, P::Unicode("<m1@contoso.example>".into()));
    let one = write(
        &harness,
        ONE,
        items_zip(&[("Exchange/Items/1.msg", bare.build())]),
    );
    let two = write(
        &harness,
        TWO,
        items_zip(&[("Exchange/Items/1.msg", bare.build())]),
    );
    let report = |name: &str, has: &str| {
        let csv = format!(
            "\u{feff}Internet message ID,Has attachment,Target path,Status\n\
             ,{has},{name}\\Exchange\\Items\\1.msg,Successful\n"
        );
        let zip = items_zip(&[("Items_0_2026-07-01.csv", csv.into_bytes())]);
        write(&harness, &format!("Reports-{name}"), zip)
    };
    let (first, second) = (report(ONE, "False"), report(TWO, "True"));
    let base = [
        "export", "read", &one, &two, "--report", &first, "--report", &second,
    ];
    for flag in ["--dedup", "--thread-dedup"] {
        let run = harness.run(&[&base[..], &[flag]].concat()).await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        assert!(run.stderr().contains("AttachmentsMissing: 1 message"));
        let missing: Vec<_> = lines(&run)
            .iter()
            .map(|record| record["attachmentsMissing"].clone())
            .collect();
        assert_eq!(missing, [false, true], "{flag}");
    }
}

//! The commands over an export's `.pst` files (`docs/SPEC.md` section
//! 4.12): zips of files `pstgen` writes, and reports for them. Every value
//! is synthetic.

use crate::support;

use serde_json::{json, Value};
use support::msggen::{items_zip, Message, Value as P};
use support::pstgen::{Folder, Pst};
use support::*;

const PART: &str = "PSTs.001.export.zip";
const ITEMS_PART: &str = "Items.1.001.export.zip";
const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Conversation type,Recipient count,Workload,\
                      Has attachment,Location ID,Target path,Status,Error detail";
const COPILOT: &str = "IPM.SkypeTeams.Message.Copilot.Word";

/// A mailbox's file, `<address>.<n>.pst`, joined here so that the public-data
/// lint does not read `.001.pst` as part of a domain.
fn file(n: u32) -> String {
    format!(
        "Exchange/alex@contoso.example{}",
        [".00", &n.to_string(), ".pst"].concat()
    )
}

/// Message `n`, whose Internet message ID is `m<id>`.
fn mail(n: u32, id: u32) -> Message {
    Message::note(&format!("Orders {n}"))
        .with(0x1000, P::Unicode(format!("Text {n}")))
        .with(0x1035, P::Unicode(format!("<m{id}@contoso.example>")))
        .with(0x0E08, P::Long(1234))
}

fn keyless(n: u32) -> Message {
    Message::note(&format!("Draft {n}")).with(0x1000, P::Unicode("Text".into()))
}

/// A report's row: the message ID's number, the copy's number, the title,
/// and the path below the part.
fn row(id: &str, copy: u32, title: &str, part: &str, path: &str) -> String {
    let path = path.replace('/', "\\");
    format!(
        "{id},IMM{copy},IPM.Note,2026-07-01 08:00:00Z,alex@contoso.example,{title},,Mail,1,\
         Exchange,False,L{copy},\"{part}\\{path}\",Successful,\n"
    )
}

fn id(n: u32) -> String {
    format!("<m{n}@contoso.example>")
}

fn write(harness: &Harness, name: &str, bytes: &[u8]) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

fn part(harness: &Harness, files: &[(&str, Vec<u8>)]) -> String {
    write(harness, PART, &items_zip(files))
}

fn report(harness: &Harness, rows: &[String]) -> String {
    let csv = format!("{HEADER}\n{}", rows.concat()).into_bytes();
    let zip = items_zip(&[("Items_0_2026-07-01.csv", csv)]);
    write(harness, "Reports-x.zip", &zip)
}

fn lines(run: &Run) -> Vec<Value> {
    run.stdout()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// `key` of each record.
fn all<'a>(records: &'a [Value], key: &str) -> Vec<&'a Value> {
    records.iter().map(|record| &record[key]).collect()
}

/// The run's exit-4 reasons, from stderr.
fn reasons(run: &Run) -> Vec<String> {
    let stderr = run.stderr();
    let lines = stderr.lines();
    lines
        .filter_map(|line| line.strip_prefix("incomplete: "))
        .map(str::to_owned)
        .collect()
}

/// The code and the count that starts each reason.
fn codes(run: &Run) -> Vec<String> {
    let short = |reason: String| reason.split(' ').take(2).collect::<Vec<_>>().join(" ");
    reasons(run).into_iter().map(short).collect()
}

async fn index(harness: &Harness, zips: &[&str], report: Option<&str>, flags: &[&str]) -> Run {
    let mut args = vec!["export", "index"];
    args.extend(zips);
    if let Some(report) = report {
        args.extend(["--report", report]);
    }
    args.extend(flags);
    harness.run(&args).await
}

#[tokio::test]
async fn index_lists_and_joins_every_item_of_every_pst() {
    let harness = Harness::new().await;
    let one = Pst::new(&[
        Folder::new("Inbox")
            .message(mail(1, 1))
            .folder(Folder::new("Projects").message(mail(2, 2))),
        Folder::new("Sent Items").message(mail(3, 3)),
    ]);
    let two = Pst::new(&[Folder::new("Inbox").message(mail(1, 1))]);
    let zip = part(
        &harness,
        &[(&file(1), one.build()), (&file(2), two.build())],
    );
    let rows = [
        row(
            &id(3),
            3,
            "Orders 3",
            PART,
            &format!("{}/Sent-Items/Orders 3", file(1)),
        ),
        row(
            &id(1),
            1,
            "Orders 1",
            PART,
            &format!("{}/Inbox/Orders 1", file(1)),
        ),
        row(
            &id(2),
            2,
            "Orders 2",
            PART,
            &format!("{}/Inbox/Projects/x", file(1)),
        ),
        // The same message in another mailbox's file is another item.
        row(
            &id(1),
            4,
            "Orders 1",
            PART,
            &format!("{}/Inbox/Orders 1", file(2)),
        ),
    ];
    let report = report(&harness, &rows);
    let run = index(&harness, &[&zip], Some(&report), &[]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(
        all(&records, "immutableId"),
        ["IMM1", "IMM2", "IMM3", "IMM4"]
    );
    assert_eq!(
        all(&records, "folder"),
        ["Inbox", "Inbox/Projects", "Sent Items", "Inbox"]
    );
    let nids = one.messages();
    let items: Vec<String> = nids.iter().map(|nid| format!("{nid:08x}")).collect();
    assert_eq!(all(&records[..3], "item"), items.iter().collect::<Vec<_>>());
    for record in &records {
        assert_eq!(record["kind"], "message");
        assert_eq!(record["joined"], true);
        assert_eq!(record["keyCopies"], 1);
        assert_eq!(record["itemClass"], "IPM.Note");
        assert_eq!(record["itemSize"], 1234);
        assert_eq!(record["itemDelivered"], "2026-01-05T09:00:01Z");
        assert_eq!(record["part"], PART);
    }
    assert_eq!(records[0]["entry"], file(1));
    assert_eq!(records[3]["entry"], file(2));
    let stderr = run.stderr();
    assert!(
        stderr.contains("4 entries listed, 4 joined, 0 unjoined; 4 in 2 PST files"),
        "{stderr}"
    );
    assert!(!stderr.contains("alex@"), "{stderr}");

    // Without a report, the same items with nothing joined.
    let bare = index(&harness, &[&zip], None, &[]).await;
    assert_eq!(bare.outcome.exit_code, 0);
    let bare = lines(&bare);
    assert_eq!(all(&bare, "item"), all(&records, "item"));
    assert_eq!(bare[0]["joined"], Value::Null);
    assert_eq!(bare[0]["keyCopies"], Value::Null);
}

/// The rows and items of one Internet message ID in one file.
#[tokio::test]
async fn copies_of_one_message_join_together_and_a_missing_one_is_counted() {
    let harness = Harness::new().await;
    let path = |folder: &str| format!("{}/{folder}/Orders", file(1));
    let pst = Pst::new(&[
        Folder::new("Inbox")
            .message(mail(1, 1))
            .message(mail(2, 2))
            .message(mail(3, 3))
            .message(keyless(4))
            .message(mail(5, 5)),
        Folder::new("Sent Items").message(mail(1, 1)),
    ]);
    let zip = part(&harness, &[(&file(1), pst.build())]);
    let rows = [
        // Two items and two rows, which differ in the copy alone.
        row(&id(1), 1, "Orders", PART, &path("Inbox")),
        row(&id(1), 2, "Orders", PART, &path("Sent-Items")),
        // One item and three rows: two items are missing.
        row(&id(2), 3, "Orders", PART, &path("Inbox")),
        row(&id(2), 4, "Orders", PART, &path("Inbox")),
        row(&id(2), 5, "Orders", PART, &path("Inbox")),
        // Rows that are not the same message.
        row(&id(3), 6, "Orders", PART, &path("Inbox")),
        row(&id(3), 7, "Canary", PART, &path("Inbox")),
        // A row with no ID joins nothing.
        row("", 8, "Orders", PART, &path("Inbox")),
        // A message the file lacks.
        row(&id(9), 9, "Orders", PART, &path("Inbox")),
    ];
    let report = report(&harness, &rows);
    let run = index(&harness, &[&zip], Some(&report), &[]).await;
    assert_eq!(run.outcome.exit_code, 4);
    let records = lines(&run);
    assert_eq!(
        all(&records, "joined"),
        [true, true, false, false, false, true]
    );
    let copies: Vec<&Value> = all(&records, "keyCopies");
    assert_eq!(
        copies,
        [
            &json!(2),
            &json!(1),
            &Value::Null,
            &Value::Null,
            &Value::Null,
            &json!(2)
        ]
    );
    // Which copy each item is cannot be told.
    for copy in [&records[0], &records[5]] {
        assert_eq!(copy["title"], "Orders");
        assert_eq!(copy["immutableId"], Value::Null);
        assert_eq!(copy["locationId"], Value::Null);
    }
    assert_eq!(records[2]["title"], Value::Null);
    assert_eq!(
        codes(&run),
        [
            "EntriesUnjoined: 1",
            "JoinAmbiguous: 1",
            "JoinKeyMissing: 1",
            // Two copies, two that differ, one with no ID and one missing.
            "RowsUnjoined: 6",
        ]
    );
    assert!(!run.stderr().contains("Canary"));
}

#[tokio::test]
async fn a_pst_that_cannot_be_read_is_a_reason_and_the_others_are_listed() {
    let harness = Harness::new().await;
    let good = Pst::new(&[Folder::new("Inbox").message(mail(1, 1))]);
    let mut ansi = good.build();
    ansi[10] = 14;
    support::pstgen::sign_header(&mut ansi);
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let deflated = stored.compression_method(zip::CompressionMethod::Deflated);
        for (n, bytes, options) in [
            (1, b"not a PST".to_vec(), stored),
            (2, ansi, stored),
            (3, good.build(), deflated),
            (4, good.build(), stored),
        ] {
            writer.start_file(file(n), options).unwrap();
            writer.write_all(&bytes).unwrap();
        }
        writer.finish().unwrap();
    }
    let zip = write(&harness, PART, &buffer.into_inner());
    let rows: Vec<String> = (1..=4)
        .map(|n| row(&id(1), n, "Orders 1", PART, &format!("{}/Inbox/x", file(n))))
        .collect();
    let report = report(&harness, &rows);
    let run = index(&harness, &[&zip], Some(&report), &[]).await;
    assert_eq!(run.outcome.exit_code, 4);
    assert_eq!(all(&lines(&run), "immutableId"), ["IMM4"]);
    assert_eq!(
        reasons(&run)[0],
        "PstUnreadable: 3 PST files not read (1 damaged, 1 of a kind this tool does not read, \
         1 compressed in the zip): PST file 1 of part 1, PST file 2 of part 1, PST file 3 of \
         part 1"
    );
    assert!(
        reasons(&run)[1].starts_with("RowsUnjoined: 3 "),
        "{:?}",
        reasons(&run)
    );
}

/// A PST export has an `Items.` part too, for what is not mail.
#[tokio::test]
async fn both_parts_of_a_pst_export_are_read_with_one_report() {
    let harness = Harness::new().await;
    let pst = Pst::new(&[Folder::new("Inbox").message(mail(1, 1))]);
    let zip = part(&harness, &[(&file(1), pst.build())]);
    let fragment = "Exchange/alex/TeamsMessagesData/a.html";
    // A folder of a mailbox can be named as a `.pst` file is, and so can a
    // person's own file.
    let odd = "Exchange/alex/archive.pst/b.html";
    let own = "SharePoint/Team/old.pst";
    let items = items_zip(&[
        (fragment, b"<p>x</p>".to_vec()),
        (odd, b"<p>y</p>".to_vec()),
        (own, b"!BDN".to_vec()),
    ]);
    let items = write(&harness, ITEMS_PART, &items);
    let rows = [
        row(&id(1), 1, "Orders 1", PART, &format!("{}/Inbox/x", file(1))),
        row("", 2, "a", ITEMS_PART, fragment),
        row("", 3, "b", ITEMS_PART, odd),
        row("", 4, "old", ITEMS_PART, own),
    ];
    let report = report(&harness, &rows);
    let run = index(&harness, &[&zip, &items], Some(&report), &[]).await;
    let records = lines(&run);
    assert_eq!(
        all(&records, "kind"),
        ["message", "notUnderstood", "notUnderstood", "document"]
    );
    assert_eq!(
        all(&records, "immutableId"),
        ["IMM1", "IMM2", "IMM3", "IMM4"]
    );
    assert_eq!(codes(&run), ["ContentNotUnderstood: 2"]);

    // Each part alone: the other's rows are in a part not given.
    let run = index(&harness, &[&zip], Some(&report), &[]).await;
    assert_eq!(codes(&run), ["PartMissing: 3"]);
    let run = index(&harness, &[&items], Some(&report), &[]).await;
    assert_eq!(codes(&run), ["ContentNotUnderstood: 2", "PartMissing: 1"]);
}

#[tokio::test]
async fn index_wraps_a_pst_item_s_text_and_leaves_copilot_items_out() {
    let harness = Harness::new().await;
    let copilot = mail(2, 2).with(0x001A, P::Unicode(COPILOT.into()));
    let pst = Pst::new(&[Folder::new("Inbox").message(mail(1, 1)).message(copilot)]);
    let zip = part(&harness, &[(&file(1), pst.build())]);
    let run = index(&harness, &[&zip], None, &["--json", "--wrap-untrusted"]).await;
    assert_eq!(run.outcome.exit_code, 0);
    let document = run.json();
    assert_eq!(document["count"], 1);
    let record = &document["results"][0];
    for key in ["folder", "itemClass"] {
        assert!(
            record[key].as_str().unwrap().starts_with("[UNTRUSTED:"),
            "{key}"
        );
    }
    assert_eq!(record["item"].as_str().unwrap().len(), 8);
    let run = index(&harness, &[&zip], None, &["--include-copilot"]).await;
    assert_eq!(lines(&run).len(), 2);
}

/// A row's path is split only at a `.pst` file that the part holds.
#[tokio::test]
async fn a_row_is_of_the_pst_file_that_the_part_holds() {
    let harness = Harness::new().await;
    let nested = format!("Exchange/archive.pst/{}", file(1).replace('/', "-"));
    let pst = Pst::new(&[Folder::new("Inbox").message(mail(1, 1))]);
    let zip = part(&harness, &[(&nested, pst.build())]);
    let rows = [row(
        &id(1),
        1,
        "Orders 1",
        PART,
        &format!("{nested}/Inbox/x"),
    )];
    let run = index(&harness, &[&zip], Some(&report(&harness, &rows)), &[]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(all(&lines(&run), "immutableId"), ["IMM1"]);

    // In a folder with such a name an entry joins by its path, the first row
    // of it first, as in any other.
    let entry = "Exchange/archive.pst/a.msg";
    let items = items_zip(&[(entry, mail(1, 1).build())]);
    let items = write(&harness, ITEMS_PART, &items);
    let rows = [
        row("", 2, "First", ITEMS_PART, entry),
        row(&id(1), 3, "Second", ITEMS_PART, entry),
    ];
    let run = index(&harness, &[&items], Some(&report(&harness, &rows)), &[]).await;
    assert_eq!(all(&lines(&run), "title"), ["First"]);
    assert_eq!(codes(&run), ["RowsUnjoined: 1"]);
}

#[tokio::test]
async fn rows_whose_dates_cannot_be_read_are_not_taken_for_one_message() {
    let harness = Harness::new().await;
    let inbox = Folder::new("Inbox").message(mail(1, 1)).message(mail(1, 1));
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let path = format!("{}/Inbox/x", file(1));
    let rows = ["01/07/2026 08:00", "02/07/2026 08:00"]
        .map(|date| row(&id(1), 1, "Orders 1", PART, &path).replace("2026-07-01 08:00:00Z", date));
    let run = index(&harness, &[&zip], Some(&report(&harness, &rows)), &[]).await;
    assert_eq!(codes(&run), ["JoinAmbiguous: 2", "RowsUnjoined: 2"]);
}

#[tokio::test]
async fn an_id_that_cannot_be_read_is_not_one_the_item_lacks() {
    let harness = Harness::new().await;
    let damaged = mail(2, 2).with(0x1035, P::Long(1));
    let inbox = Folder::new("Inbox").message(mail(1, 1)).message(damaged);
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let rows = [row(
        &id(1),
        1,
        "Orders 1",
        PART,
        &format!("{}/Inbox/x", file(1)),
    )];
    let run = index(&harness, &[&zip], Some(&report(&harness, &rows)), &[]).await;
    assert_eq!(all(&lines(&run), "joined"), [true, false]);
    assert_eq!(
        reasons(&run),
        [
            "PstUnreadable: 1 item whose Internet message ID could not be read, so keyCopies may \
          leave it out"
        ]
    );
}

/// The ID of an item left out may be another item's too, and a row's path
/// may end at the `.pst` file.
#[tokio::test]
async fn a_copilot_item_whose_id_cannot_be_read_is_reported() {
    let harness = Harness::new().await;
    let damaged = mail(2, 2)
        .with(0x001A, P::Unicode(COPILOT.into()))
        .with(0x1035, P::Long(1));
    let inbox = Folder::new("Inbox").message(mail(1, 1)).message(damaged);
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let rows = [row(&id(1), 1, "Orders 1", PART, &file(1))];
    let run = index(&harness, &[&zip], Some(&report(&harness, &rows)), &[]).await;
    assert_eq!(all(&lines(&run), "joined"), [true]);
    assert_eq!(codes(&run), ["PstUnreadable: 1"]);
}

/// A Copilot conversation left out is not also an item with no row.
#[tokio::test]
async fn a_copilot_item_left_out_is_counted_once() {
    let harness = Harness::new().await;
    let copilot = keyless(2).with(0x001A, P::Unicode(COPILOT.into()));
    let inbox = Folder::new("Inbox").message(mail(1, 1)).message(copilot);
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let path = format!("{}/Inbox/x", file(1));
    let orders = row(&id(1), 1, "Orders 1", PART, &path);
    let run = index(
        &harness,
        &[&zip],
        Some(&report(&harness, std::slice::from_ref(&orders))),
        &[],
    )
    .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    // Two rows of one ID with no item, one of them a Copilot conversation's.
    let rows = [
        orders,
        row(&id(3), 2, "x", PART, &path),
        row(&id(3), 3, "x", PART, &path).replace("IPM.Note", COPILOT),
    ];
    let run = index(&harness, &[&zip], Some(&report(&harness, &rows)), &[]).await;
    assert_eq!(codes(&run), ["RowsUnjoined: 1"]);
}

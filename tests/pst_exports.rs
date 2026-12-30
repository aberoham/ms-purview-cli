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

async fn read(harness: &Harness, zips: &[&str], flags: &[&str]) -> Run {
    let mut args = vec!["export", "read"];
    args.extend(zips);
    args.extend(flags);
    harness.run(&args).await
}

/// The PST file at `file(n)`'s row of message `m<id>`.
fn orders(n: u32, id_: u32, copy: u32) -> String {
    let path = format!("{}/Inbox/x", file(n));
    row(&id(id_), copy, "Orders", PART, &path)
}

#[tokio::test]
async fn read_gives_a_pst_item_the_record_of_a_msg() {
    let harness = Harness::new().await;
    let pst = Pst::new(&[Folder::new("Inbox").folder(Folder::new("Old").message(mail(1, 1)))]);
    let zip = part(&harness, &[(&file(1), pst.build())]);
    let msg = items_zip(&[("Exchange/Items/a.msg", mail(1, 1).build())]);
    let msg = write(&harness, ITEMS_PART, &msg);
    let report = report(&harness, &[orders(1, 1, 7)]);
    let run = read(&harness, &[&zip], &["--report", &report]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run
        .stderr()
        .contains("  items in PST files: 1, in 1 file\n"));
    let item = &lines(&run)[0];
    assert_eq!(item["entry"], file(1).as_str());
    assert_eq!(item["kind"], "message");
    assert_eq!(item["item"].as_str().unwrap().len(), 8);
    assert_eq!(item["folder"], "Inbox/Old");
    assert_eq!(item["keyCopies"], 1);
    assert_eq!(item["immutableId"], "IMM7");
    assert_eq!(item["joined"], true);
    assert_eq!(item["body"], "Text 1");

    let run = read(&harness, &[&msg], &[]).await;
    let entry = &lines(&run)[0];
    let keys = |record: &Value| {
        record
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(keys(item), keys(entry));
    for key in ["item", "folder", "keyCopies"] {
        assert_eq!(entry[key], Value::Null, "{key}");
    }
    for key in [
        "subject",
        "from",
        "to",
        "internetMessageId",
        "body",
        "bodySource",
        "sent",
    ] {
        assert_eq!(item[key], entry[key], "{key}");
    }
}

/// The same bytes for every `--jobs`, with copies in distant folders, items
/// that fail and several files.
#[tokio::test]
async fn read_writes_pst_items_in_the_same_order_for_every_jobs_value() {
    let harness = Harness::new().await;
    let many = |from: u32| {
        (from..from + 60).fold(Folder::new("Inbox"), |folder, n| folder.message(mail(n, n)))
    };
    let mut damaged = Pst::new(&[many(1), Folder::new("Sent").message(mail(1, 1))]);
    let broken = damaged.messages()[3];
    damaged.node_mut(broken).data = 0;
    let other = Pst::new(&[many(40)]);
    let zip = part(
        &harness,
        &[(&file(1), damaged.build()), (&file(2), other.build())],
    );
    for flags in [&[][..], &["--thread-dedup"], &["--match", "orders"]] {
        let mut outputs = Vec::new();
        for jobs in ["1", "3", "8"] {
            let run = read(&harness, &[&zip], &[&["--jobs", jobs], flags].concat()).await;
            assert_eq!(codes(&run), ["ItemsFailed: 1"]);
            outputs.push((run.stdout(), run.stderr()));
        }
        assert_eq!(outputs[0], outputs[1]);
        assert_eq!(outputs[0], outputs[2]);
        // The items are 121, of which m1 and m40 to m60 are there twice.
        let records = outputs[0].0.lines().count();
        assert_eq!(records, if flags == ["--thread-dedup"] { 99 } else { 121 });
        // A PST file's name can hold an address: its place stands for it.
        let place = format!("item {broken:08x} of PST file 1 in part 1: pstItemUnreadable");
        assert!(outputs[0].1.contains(&place), "{}", outputs[0].1);
        assert!(!outputs[0].1.contains("contoso"), "{}", outputs[0].1);
    }
}

#[tokio::test]
async fn read_selects_items_by_entry_item_and_immutable_id() {
    let harness = Harness::new().await;
    let inbox = (1..=3).fold(Folder::new("Inbox"), |folder, n| folder.message(mail(n, n)));
    let pst = Pst::new(&[inbox.message(mail(1, 1))]);
    let items: Vec<String> = pst
        .messages()
        .iter()
        .map(|nid| format!("{nid:08x}"))
        .collect();
    let other = Pst::new(&[Folder::new("Inbox").message(mail(9, 9))]);
    let zip = part(
        &harness,
        &[(&file(1), pst.build()), (&file(2), other.build())],
    );
    let rows = [
        orders(1, 1, 1),
        orders(1, 1, 2),
        orders(1, 2, 3),
        orders(1, 3, 4),
        // Exported, says the report, and not there.
        orders(1, 4, 5),
        orders(2, 9, 6),
    ];
    let report = report(&harness, &rows);
    let run = async |flags: &[&str]| {
        read(&harness, &[&zip], &[&["--report", &report], flags].concat()).await
    };
    let (one, two) = (file(1), file(2));
    let subjects = |run: &Run| -> Vec<String> {
        let records = lines(run);
        let subjects = records
            .iter()
            .map(|record| record["subject"].as_str().unwrap());
        subjects
            .map(|subject| subject.replace("Orders ", ""))
            .collect()
    };

    // A whole file, with the row of it that has no item.
    let whole = run(&["--entry", &one]).await;
    assert_eq!(subjects(&whole), ["1", "2", "3", "1"]);
    assert_eq!(codes(&whole), ["RowsUnjoined: 1"]);
    let whole = run(&["--entry", &two]).await;
    assert_eq!(
        (subjects(&whole), whole.outcome.exit_code),
        (vec!["9".into()], 0)
    );
    // One item: of the rest of the file nothing is asked.
    let item = run(&["--entry", &one, "--item", &items[1].to_uppercase()]).await;
    assert_eq!(
        (subjects(&item), item.outcome.exit_code),
        (vec!["2".into()], 0)
    );
    let none = run(&["--entry", &one, "--item", "00000004"]).await;
    assert_eq!(codes(&none), ["SelectionUnmatched: 1"]);
    // Either ID of a message there twice finds both copies.
    for ids in [&["IMM1"][..], &["IMM2"], &["IMM1", "IMM2"]] {
        let flags: Vec<&str> = ids.iter().flat_map(|id| ["--immutable-id", *id]).collect();
        let copies = run(&flags).await;
        assert_eq!(subjects(&copies), ["1", "1"], "{ids:?}");
        assert_eq!(copies.outcome.exit_code, 0, "{}", copies.stderr());
        assert_eq!(lines(&copies)[0]["immutableId"], Value::Null);
    }
    let missing = run(&["--immutable-id", "IMM5"]).await;
    assert_eq!(
        codes(&missing),
        ["SelectionUnmatched: 1", "RowsUnjoined: 1"]
    );
    let filtered = run(&["--subject-regex", "nothing"]).await;
    assert_eq!((lines(&filtered).len(), filtered.outcome.exit_code), (0, 0));

    for flags in [
        &["--item", "00200024"][..],
        &["--item", "00200024", "--entry", "Exchange/Items/a.msg"],
        &["--item", "00200024", "--entry", &one, "--entry", &two],
        &["--item", "canary", "--entry", &one],
    ] {
        let refused = run(flags).await;
        assert_eq!(refused.outcome.exit_code, 1);
        assert!(refused.stderr().contains("--item"), "{}", refused.stderr());
        assert!(!refused.stderr().contains("canary"));
    }
}

/// An Immutable ID finds every item that its row may be for, and a limit on
/// what is read of an item leaves it its row.
#[tokio::test]
async fn an_item_asked_for_is_found_when_its_row_cannot_be_told_or_it_is_too_large() {
    let harness = Harness::new().await;
    let large = mail(3, 3).with(0x1000, P::Unicode("Text ".repeat(20_000)));
    let inbox = Folder::new("Inbox")
        .message(mail(1, 1))
        .message(keyless(2))
        .message(large)
        .message(mail(4, 4));
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let rows = [
        orders(1, 1, 1),
        orders(1, 1, 2).replace("Orders", "Other"),
        orders(1, 9, 5).replace(&id(9), ""),
        orders(1, 3, 3),
        orders(1, 4, 4),
    ];
    let report = report(&harness, &rows);
    for (asked, subject, reason) in [
        ("IMM1", "Orders 1", "JoinAmbiguous: 1"),
        ("IMM5", "Draft 2", "JoinKeyMissing: 1"),
    ] {
        let flags = ["--report", &report, "--immutable-id", asked];
        let run = read(&harness, &[&zip], &flags).await;
        assert_eq!(all(&lines(&run), "subject"), [subject]);
        assert_eq!(codes(&run), [reason, "RowsUnjoined: 1"]);
    }
    let flags = ["--report", &report, "--immutable-id", "IMM3"];
    let flags = [&flags[..], &["--max-entry-bytes", "16KiB"]].concat();
    let run = read(&harness, &[&zip], &flags).await;
    let records = lines(&run);
    assert_eq!(all(&records, "error"), ["entryTooLarge"]);
    assert_eq!(all(&records, "immutableId"), ["IMM3"]);
    assert_eq!(codes(&run), ["ItemsFailed: 1"]);
}

#[tokio::test]
async fn read_counts_pst_items_whose_row_cannot_be_told() {
    let harness = Harness::new().await;
    let unreadable = mail(4, 4).with(0x1035, P::Long(1));
    let inbox = Folder::new("Inbox")
        .message(mail(1, 1))
        .message(mail(2, 2))
        .message(keyless(3))
        .message(unreadable);
    let pst = Pst::new(&[inbox]);
    let first = format!("{:08x}", pst.messages()[0]);
    let zip = part(&harness, &[(&file(1), pst.build())]);
    let rows = [orders(1, 1, 1), orders(1, 1, 2).replace("Orders", "Other")];
    let report = report(&harness, &rows);
    let run = read(&harness, &[&zip], &["--report", &report]).await;
    assert_eq!(all(&lines(&run), "joined"), [false, false, false, false]);
    assert_eq!(
        codes(&run),
        [
            "ItemsFailed: 1",
            "ItemsUnjoined: 1",
            "PstUnreadable: 1",
            "JoinAmbiguous: 1",
            "JoinKeyMissing: 1",
            "RowsUnjoined: 2",
        ]
    );
    // The copies counted may leave out the item that was not asked for.
    let flags = ["--report", &report, "--entry", &file(1), "--item", &first];
    let run = read(&harness, &[&zip], &flags).await;
    assert!(
        run.stderr().contains("of 1 PST item not asked for"),
        "{}",
        run.stderr()
    );
}

/// Every row of an item's Internet message ID says something of it.
#[tokio::test]
async fn read_matches_and_filters_by_every_row_of_a_message() {
    let harness = Harness::new().await;
    let inbox = Folder::new("Inbox").message(mail(1, 1)).message(mail(2, 2));
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let named =
        |copy: u32, name: &str| orders(1, 1, copy).replace("Orders,,", &format!("Orders,{name},"));
    let rows = [named(1, "Alpha"), named(2, "Beta"), orders(1, 2, 3)];
    let report = report(&harness, &rows);
    let run = read(&harness, &[&zip], &["--report", &report, "--match", "beta"]).await;
    assert_eq!(all(&lines(&run), "localMatch"), ["matched", "notMatched"]);
    assert_eq!(
        all(&lines(&run), "conversationName"),
        [&Value::Null, &Value::Null]
    );
}

/// The rows of one message are judged together, so that a missing copy is
/// counted when one of them has the ID and another the title asked for.
#[tokio::test]
async fn read_counts_a_missing_copy_that_two_rows_name_between_them() {
    let harness = Harness::new().await;
    let inbox = Folder::new("Inbox").message(mail(1, 1));
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let named =
        |copy: u32, name: &str| orders(1, 1, copy).replace("Orders,,", &format!("Orders,{name},"));
    let report = report(&harness, &[named(1, "Alpha"), named(2, "Beta")]);
    let flags = ["--immutable-id", "IMM1", "--subject-regex", "Beta"];
    let flags = [&["--report", &report], &flags[..]].concat();
    let run = read(&harness, &[&zip], &flags).await;
    assert_eq!(lines(&run).len(), 1);
    assert_eq!(codes(&run), ["RowsUnjoined: 1"]);
    // Both are missing.
    let other = Pst::new(&[Folder::new("Inbox").message(mail(2, 2))]);
    let zip = part(&harness, &[(&file(1), other.build())]);
    let run = read(&harness, &[&zip], &flags).await;
    assert_eq!(codes(&run), ["SelectionUnmatched: 1", "RowsUnjoined: 2"]);
    // Nor can the file be read.
    let zip = part(&harness, &[(&file(1), b"!BDN".to_vec())]);
    let run = read(&harness, &[&zip], &flags).await;
    let expected = [
        "SelectionUnmatched: 1",
        "PstUnreadable: 1",
        "RowsUnjoined: 2",
    ];
    assert_eq!(codes(&run), expected);
}

/// What an `--entry` names is a file that a part holds: not a folder with
/// such a name, nor one with no item.
#[tokio::test]
async fn read_takes_an_entry_for_a_pst_only_where_there_is_one() {
    let harness = Harness::new().await;
    let msg = items_zip(&[("Exchange/archive.pst/a.msg", mail(1, 1).build())]);
    let msg = write(&harness, ITEMS_PART, &msg);
    let skipped = row(
        &id(2),
        2,
        "Skipped",
        ITEMS_PART,
        "Exchange/archive.pst/b.msg",
    );
    let report = report(&harness, &[skipped.replace("Successful", "Skipped")]);
    let flags = ["--report", &report, "--entry", "Exchange/archive.pst"];
    let run = read(&harness, &[&msg], &flags).await;
    assert_eq!(lines(&run).len(), 0);
    assert_eq!(codes(&run), ["SelectionUnmatched: 1"]);

    let empty = Pst::new(&[Folder::new("Inbox")]);
    let zip = part(&harness, &[(&file(1), empty.build())]);
    let run = read(&harness, &[&zip], &["--entry", &file(1)]).await;
    assert_eq!(codes(&run), ["SelectionUnmatched: 1"]);

    // A row of the file as a whole is not of the one item asked for, and a
    // selected file may lie in a folder whose name is selected too.
    let folder = "Exchange/archive.pst";
    let inner = format!("{folder}/mail.pst");
    let pst = Pst::new(&[Folder::new("Inbox").message(mail(1, 1))]);
    let item = format!("{:08x}", pst.messages()[0]);
    let first = part(&harness, &[(folder, pst.build())]);
    let second = items_zip(&[(&inner, pst.build())]);
    let second = write(&harness, "PSTs.002.export.zip", &second);
    let rows = [
        row(&id(1), 1, "Orders", PART, folder),
        row(&id(1), 2, "Orders", "PSTs.002.export.zip", &inner),
        row(&id(3), 3, "Orders", "PSTs.002.export.zip", &inner),
        row(&id(4), 4, "Orders", PART, folder).replace("Successful", "Skipped"),
    ];
    let report = self::report(&harness, &rows);
    let flags = ["--report", &report, "--entry", folder, "--entry", &inner];
    let run = read(&harness, &[&first, &second], &flags).await;
    assert_eq!(codes(&run), ["ItemsNotExported: 1", "RowsUnjoined: 1"]);
    let flags = ["--report", &report, "--entry", folder, "--item", &item];
    let run = read(&harness, &[&first], &flags).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());

    // An item's number is its own in one file alone.
    let pst = Pst::new(&[Folder::new("Inbox").message(mail(1, 1))]);
    let item = format!("{:08x}", pst.messages()[0]);
    let zip = part(&harness, &[(&file(1), pst.build())]);
    let other = items_zip(&[(&file(1), pst.build())]);
    let other = write(&harness, "PSTs.002.export.zip", &other);
    let flags = ["--entry", &file(1), "--item", &item];
    let run = read(&harness, &[&zip, &other], &flags).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(
        run.stderr().contains("--item needs one .pst file"),
        "{}",
        run.stderr()
    );
}

#[tokio::test]
async fn read_survives_a_panic_and_stops_at_its_item_limit() {
    use std::sync::Arc;
    let harness = Harness::new().await;
    let inbox = (1..=3).fold(Folder::new("Inbox"), |folder, n| folder.message(mail(n, n)));
    let zip = part(&harness, &[(&file(1), Pst::new(&[inbox]).build())]);
    let fail = || -> ms_purview_cli::export::read::ItemHook {
        Arc::new(|index| assert_ne!(index, 1, "a synthetic failure"))
    };
    for on_the_reader in [true, false] {
        let run = harness
            .run_with(&["export", "read", &zip], |env, _| {
                let probe = &mut env.export_read_probe;
                match on_the_reader {
                    true => probe.reading_pst = Some(fail()),
                    false => probe.parsing = Some(fail()),
                }
            })
            .await;
        let records = lines(&run);
        assert_eq!(
            all(&records, "error"),
            [&Value::Null, &json!("pstItemUnreadable"), &Value::Null]
        );
        assert_eq!(codes(&run), ["ItemsFailed: 1"]);
    }
    for (flags, records) in [(&[][..], 2), (&["--thread-dedup"], 2)] {
        let run = harness
            .run_with(&[&["export", "read", &zip], flags].concat(), |env, _| {
                env.export_read_probe.max_items = Some(2);
            })
            .await;
        assert_eq!(lines(&run).len(), records);
        assert_eq!(codes(&run), ["TooManyItems: the"]);
        assert_eq!(run.outcome.exit_code, 4);
    }
    // How many items a file holds is known only once it is read.
    let run = harness
        .run_with(&["--json", "export", "read", &zip], |env, _| {
            env.export_read_probe.json_max_items = Some(2);
        })
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.stderr(), "");
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--force-buffer"));
}

/// The memory test of `docs/SPEC.md` section 4.12: 20,000 items of about
/// 300 KB, which share their blocks so that the file is small, are read with
/// a peak resident memory under 300 MB. Run it alone, as it measures the
/// largest child process of the whole test program:
/// `cargo test --release --test suite pst_memory_stays_under -- --ignored`.
#[cfg(unix)]
#[test]
#[ignore]
fn pst_memory_stays_under_300_mb_for_20000_items_of_300_kb() {
    let root = tempfile::tempdir().unwrap();
    let text = "Moving orders-api on Monday. ".repeat(5_200);
    let large = mail(0, 0).with(0x1000, P::Unicode(text));
    let inbox = (1..20_000).fold(Folder::new("Inbox").message(large), |folder, n| {
        folder.message(Message::note(&n.to_string()))
    });
    let mut pst = Pst::new(&[inbox]);
    let first = pst.messages()[0];
    let first = *pst.node_mut(first);
    for node in &mut pst.nodes {
        if node.nid & 0x1F == 4 {
            (node.data, node.sub) = (first.data, first.sub);
        }
    }
    let path = root.path().join(PART);
    std::fs::write(&path, items_zip(&[(&file(1), pst.build())])).unwrap();
    let run = std::process::Command::new(assert_cmd::cargo::cargo_bin!("purview"))
        .args(["export", "read"])
        .arg(&path)
        .env("PURVIEW_CONFIG_DIR", root.path().join("purview"))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("20000 items read, 0 with an error"),
        "{stderr}"
    );
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let got = unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    assert_eq!(got, 0);
    // Bytes on macOS, kibibytes elsewhere.
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let peak = usage.ru_maxrss as u64 * unit;
    eprintln!("peak resident memory: {} MB", peak / 1_000_000);
    assert!(peak < 300_000_000, "peak resident memory {peak} bytes");
}

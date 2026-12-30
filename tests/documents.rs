//! Documents in an export's items zips (`docs/SPEC.md` sections 3.5 and
//! 4.11, PR 7.2): `export index` and `export read` list them beside `.msg`
//! items and join them to their report rows, a user's own `.zip`, `.csv`
//! or `.pst` document no longer makes a part look like a report or a PST
//! export, and `export document` writes one out. Exports are written here
//! from synthetic entries and rows; nothing touches a network.

use crate::support;

use serde_json::Value;
use support::msggen::{items_zip, Message, Value as P};
use support::*;

const PART: &str = "Items.1.001.export.zip";
const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Conversation type,Recipient count,Workload,\
                      Has attachment,Location ID,Target path,Status,File name,File extension,\
                      Original path,SPO document link,Doc authors,Created,Last modified time,\
                      Native SHA 256";
const DRIVE: &str = "https://contoso-my.sharepoint.example/personal/alex_contoso_example";

/// A mail item with a text body.
fn note(subject: &str) -> Message {
    Message::note(subject).with(0x1000, P::Unicode(format!("About {subject}.")))
}

/// The entry of mail item `n`.
fn mail(n: u32) -> String {
    format!("Exchange/Items/{n:032x}.msg")
}

/// The entry of document `n`, with its extension.
fn document(n: u32, extension: &str) -> String {
    format!("SharePoint/Items/{n:032x}.{extension}")
}

/// A zip the user kept in their OneDrive: it holds what a report package
/// holds, which must not make the part look like one.
fn users_zip() -> Vec<u8> {
    items_zip(&[
        ("Items_0_2026-07-01.csv", b"a,b\n".to_vec()),
        ("Reports-old.zip", b"PK".to_vec()),
    ])
}

/// The items part: two mail items and five documents, a `.zip`, a `.csv`,
/// a `.pst` and a `.msg` among them, with a directory and an odd entry.
fn entries() -> Vec<(String, Vec<u8>)> {
    vec![
        (mail(1), note("Orders").build()),
        (
            document(2, "pdf"),
            b"%PDF-1.7 << /OpenAction 2 0 R >>".to_vec(),
        ),
        (document(3, "zip"), users_zip()),
        (document(4, "csv"), b"Location,Status\n".to_vec()),
        (document(5, "pst"), b"!BDN user's archive".to_vec()),
        (mail(6), note("Billing").build()),
        // A user's own `.msg` file is a document, never parsed as mail.
        (document(7, "msg"), note("Kept").build()),
        // Neither an item nor a document: it lies outside `SharePoint/`.
    ]
}

fn write(harness: &Harness, name: &str, entries: &[(String, Vec<u8>)]) -> String {
    let borrowed: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(name, body)| (name.as_str(), body.clone()))
        .collect();
    let path = harness.root.path().join(name);
    std::fs::write(&path, items_zip(&borrowed)).unwrap();
    path.to_string_lossy().into_owned()
}

fn mail_row(n: u32) -> String {
    format!(
        "<m{n}@contoso.example>,IMM{n},IPM.Note,2026-07-0{n} 08:00:00Z,alex@contoso.example,\
         Orders {n},,Mail,1,Exchange,False,L1,{PART}\\Exchange\\Items\\{n:032x}.msg,Successful,\
         ,,,,,,,\n"
    )
}

fn document_row(n: u32, extension: &str) -> String {
    let sha = format!("{n:064X}");
    format!(
        "<d{n}@contoso.example>,IMM{n},IPM.File,2026-07-0{n} 08:00:00Z,alex@contoso.example,\
         Plan {n}.{extension},,,,SharePoint,False,L2,\
         {PART}\\SharePoint\\Items\\{n:032x}.{extension},Successful,Plan {n}.{extension},\
         {extension},/personal/alex_contoso_example/Documents/Plan {n}.{extension},\
         {DRIVE}/Documents/Plan%20{n}.{extension}?web=1&$filter=CANARY{n}#frag,\"Alex Example;Sam Example\",\
         2026-06-0{n} 10:00:00Z,2026-06-1{n} 11:30:00Z,{sha}\n"
    )
}

fn report(harness: &Harness) -> String {
    let rows = [
        mail_row(1),
        document_row(2, "pdf"),
        document_row(3, "zip"),
        document_row(4, "csv"),
        document_row(5, "pst"),
        mail_row(6),
        document_row(7, "msg"),
    ];
    let items = format!("\u{feff}{HEADER}\n{}", rows.concat());
    let path = harness
        .root
        .path()
        .join("Reports-case-search-StartDirectExport-export.zip");
    std::fs::write(
        &path,
        items_zip(&[("Items_0_2026-07-01.csv", items.into_bytes())]),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

fn lines(run: &Run) -> Vec<Value> {
    run.stdout()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn export_index_lists_and_joins_documents_beside_mail() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &entries());
    let report = report(&harness);
    let run = harness
        .run(&["export", "index", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    let entries: Vec<&str> = records
        .iter()
        .map(|record| record["entry"].as_str().unwrap())
        .collect();
    assert_eq!(
        entries,
        [
            mail(1),
            document(2, "pdf"),
            document(3, "zip"),
            document(4, "csv"),
            document(5, "pst"),
            mail(6),
            document(7, "msg")
        ]
    );
    // A mail item's record is as before: no `document`.
    assert_eq!(records[0].get("document"), None);
    assert_eq!(records[0]["joined"], true);
    let zip_record = &records[2];
    assert_eq!(zip_record["joined"], true);
    assert_eq!(zip_record["class"], "IPM.File");
    assert_eq!(zip_record["workload"], "SharePoint");
    let fields = &zip_record["document"];
    assert_eq!(fields["fileName"], "Plan 3.zip");
    assert_eq!(fields["fileExtension"], "zip");
    assert_eq!(
        fields["originalPath"],
        "/personal/alex_contoso_example/Documents/Plan 3.zip"
    );
    // The link keeps its scheme, host and path only: no query, not even
    // one the output's own redaction would keep, and no fragment.
    assert_eq!(
        fields["documentLink"],
        format!("{DRIVE}/Documents/Plan%203.zip")
    );
    assert!(!run.stdout().contains("CANARY"), "{}", run.stdout());
    assert_eq!(fields["authors"], "Alex Example;Sam Example");
    assert_eq!(fields["created"], "2026-06-03T10:00:00Z");
    assert_eq!(fields["modified"], "2026-06-13T11:30:00Z");
    assert_eq!(fields["nativeSha256"], format!("{:064x}", 3));
    assert_eq!(
        run.stderr(),
        "export index: 7 entries listed (5 documents), 7 joined, 0 unjoined\n"
    );
}

#[tokio::test]
async fn export_index_gives_a_document_null_fields_without_a_report_and_wraps_them() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &entries());
    let run = harness.run(&["export", "index", &zip]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 7);
    let fields = records[1]["document"].as_object().unwrap();
    assert_eq!(fields.len(), 8);
    assert!(fields.values().all(Value::is_null), "{fields:?}");

    let report = report(&harness);
    let run = harness
        .run(&[
            "--json",
            "--wrap-untrusted",
            "export",
            "index",
            &zip,
            "--report",
            &report,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let fields = &run.json()["results"][1]["document"];
    for key in [
        "fileName",
        "fileExtension",
        "originalPath",
        "documentLink",
        "authors",
    ] {
        let text = fields[key].as_str().unwrap();
        assert!(text.starts_with("[UNTRUSTED:"), "{key}: {text}");
    }
    // Times and the hash are the tool's own forms, not tenant text.
    assert_eq!(fields["created"], "2026-06-02T10:00:00Z");
    assert_eq!(fields["nativeSha256"], format!("{:064x}", 2));
}

#[tokio::test]
async fn a_report_package_is_still_refused_and_a_users_pst_is_not_a_pst_export() {
    let harness = Harness::new().await;
    // A zip whose own entries are report files, or a zip that is not a
    // document's entry, is a report or a whole export package.
    for (name, refused) in [
        ("Items_0_2026-07-01.csv", b"a\n".to_vec()),
        ("Exchange/Items/Reports-old.zip", users_zip()),
        ("Reports-case-search-export.zip", users_zip()),
    ] {
        let mut part = entries();
        part.push((name.to_owned(), refused));
        let zip = write(&harness, "Items.1.002.export.zip", &part);
        for command in ["index", "read"] {
            let run = harness.run(&["--json", "export", command, &zip]).await;
            assert_eq!(run.outcome.exit_code, 1, "{name} {command}");
            let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
            assert!(message.contains("holds report files"), "{name}: {message}");
        }
    }

    // A part of documents alone, a user's `.pst` among them, is listed.
    let zip = write(
        &harness,
        "Items.1.003.export.zip",
        &[(document(5, "PST"), b"!BDN".to_vec())],
    );
    let run = harness.run(&["export", "index", &zip]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(lines(&run).len(), 1);
    // A PST export's own `.pst` beside it is opened, and `export read` refuses
    // the part: a user's `.msg` document does not make it one of `.msg` items.
    let zip = write(
        &harness,
        "Items.1.004.export.zip",
        &[
            (document(5, "pst"), b"!BDN".to_vec()),
            (document(7, "msg"), note("Kept").build()),
            ("Exchange/mailbox.001.pst".to_owned(), b"!BDN".to_vec()),
        ],
    );
    let run = harness.run(&["export", "index", &zip]).await;
    assert_eq!(run.outcome.exit_code, 4);
    assert_eq!(lines(&run).len(), 2);
    assert!(run
        .stderr()
        .contains("incomplete: PstUnreadable: 1 PST file"));
    let run = harness.run(&["--json", "export", "read", &zip]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "PstPart");
}

#[tokio::test]
async fn export_read_writes_document_records_with_metadata_only() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &entries());
    let report = report(&harness);
    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 7);
    assert_eq!(records[0]["subject"], "Orders");
    assert_eq!(records[0].get("document"), None);
    let pdf = &records[1];
    assert_eq!(pdf["entry"], document(2, "pdf"));
    assert_eq!(pdf["part"], PART);
    assert_eq!(pdf["joined"], true);
    assert_eq!(pdf["class"], "IPM.File");
    assert_eq!(pdf["workload"], "SharePoint");
    assert_eq!(pdf["date"], "2026-07-02T08:00:00Z");
    assert_eq!(pdf["exportStatus"], "Successful");
    assert_eq!(pdf["size"], 32);
    assert_eq!(pdf["error"], Value::Null);
    assert_eq!(pdf["document"]["fileName"], "Plan 2.pdf");
    assert!(!run.stdout().contains("CANARY"), "{}", run.stdout());
    // Nothing of the document is read: no body, subject or sender.
    for key in ["body", "subject", "from", "attachments"] {
        assert_eq!(pdf.get(key), None, "{key}");
    }
    assert_eq!(records[5]["subject"], "Billing");
    // A `.msg` file among the documents is a document, not mail.
    assert_eq!(records[6]["document"]["fileName"], "Plan 7.msg");
    assert_eq!(records[6].get("subject"), None);
    let stderr = run.stderr();
    assert!(
        stderr.starts_with(
            "export read: 2 items read, 0 with an error\n  documents: 5, each from the zip's directory and its report \
             row, not read;"
        ),
        "{stderr}"
    );
    assert!(stderr.contains("joined to the report: 7; with no report row: 0"));
    // The summary names no document's name.
    assert!(!stderr.contains("Plan"), "{stderr}");
}

#[tokio::test]
async fn export_read_selects_filters_and_marks_documents_and_never_drops_them_as_repeats() {
    let harness = Harness::new().await;
    // Two documents with one row each and the same name and times.
    let zip = write(
        &harness,
        PART,
        &[
            (document(2, "pdf"), b"%PDF-1.7".to_vec()),
            (document(3, "zip"), users_zip()),
            (mail(1), note("Orders").build()),
        ],
    );
    let report = report(&harness);
    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--entry",
            &document(3, "zip"),
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["entry"], document(3, "zip"));

    let run = harness
        .run(&[
            "export",
            "read",
            &zip,
            "--report",
            &report,
            "--workload",
            "SharePoint",
            "--thread-dedup",
            "--match",
            "plan",
        ])
        .await;
    // The report's other SharePoint rows pass the filter and are in no part.
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(run.stderr().contains(
        "incomplete: RowsUnjoined: 3 report rows have no entry: 3 not matched in their part"
    ));
    let records = lines(&run);
    assert_eq!(records.len(), 2, "{}", run.stdout());
    for record in &records {
        // No text was read, so no mark can be given; no copies either.
        assert_eq!(record["localMatch"], "unchecked");
        assert_eq!(record.get("copies"), None);
    }
    assert!(run.stderr().contains("left out by the filters: 2"));

    // An item read without a row is unjoined, a document too.
    let run = harness
        .run(&["export", "read", &zip, "--report", &mail_only(&harness)])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(
        run.stderr().contains(
            "incomplete: ItemsUnjoined: 2 entries have no row in the report: 0 items read and \
             2 listed"
        ),
        "{}",
        run.stderr()
    );
    // A document-only part with one unjoined document says so in its
    // outcome too.
    let only = write(
        &harness,
        "Items.1.009.export.zip",
        &[(document(2, "pdf"), b"%PDF-1.7".to_vec())],
    );
    let run = harness
        .run(&[
            "--json",
            "export",
            "read",
            &only,
            "--report",
            &mail_only(&harness),
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4);
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["message"],
        "1 entry has no row in the report: 0 items read and 1 listed"
    );
}

/// A report with mail item 1's row alone.
fn mail_only(harness: &Harness) -> String {
    let items = format!("{HEADER}\n{}", mail_row(1));
    let path = harness.root.path().join("Reports-mail-only.zip");
    std::fs::write(
        &path,
        items_zip(&[("Items_0_2026-07-01.csv", items.into_bytes())]),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

async fn document_run(harness: &Harness, zip: &str, entry: &str, out: &std::path::Path) -> Run {
    let out = out.to_string_lossy().into_owned();
    harness
        .run(&[
            "--json",
            "--wrap-untrusted",
            "export",
            "document",
            zip,
            "--entry",
            entry,
            "--out",
            &out,
        ])
        .await
}

#[tokio::test]
async fn export_document_writes_a_document_named_from_its_entry() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &entries());
    let out = harness.root.path().join("look here");
    std::fs::create_dir_all(&out).unwrap();
    let entry = document(3, "zip");
    let run = document_run(&harness, &zip, &entry, &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let written = out.join(format!("{:032x}.zip", 3));
    assert_eq!(std::fs::read(&written).unwrap(), users_zip());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&written).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let results = &run.json()["results"];
    assert_eq!(results["size"], users_zip().len());
    assert_eq!(results["path"], written.to_string_lossy().as_ref());
    assert_eq!(results["activeContent"], Value::Null);
    let shown = results["entry"].as_str().unwrap();
    assert!(shown.starts_with("[UNTRUSTED:"), "{shown}");
    assert!(run.stderr().contains("warning: this file comes from"));

    // A second run never replaces the file.
    let run = document_run(&harness, &zip, &entry, &out).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("the file for this document exists already"),
        "{message}"
    );
    assert!(!message.contains("look here"), "{message}");

    // A PDF's result names its active-content markers.
    let run = document_run(&harness, &zip, &document(2, "pdf"), &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["activeContent"][0], "/OpenAction");
    // A user's own `.pst` document is a document like any other.
    let run = document_run(&harness, &zip, &document(5, "pst"), &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(out.join(format!("{:032x}.pst", 5)).exists());
}

#[tokio::test]
async fn export_document_refuses_other_entries_a_pst_part_and_a_bad_out() {
    let harness = Harness::new().await;
    let zip = write(&harness, PART, &entries());
    let out = harness.root.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    // A mail item, an odd entry and a path that tries to leave --out are
    // refused before the zip is opened; none is repeated.
    for entry in [
        mail(1),
        "Exchange/Items/notes.tar.gz".to_owned(),
        "SharePoint/Items/".to_owned(),
        format!("../SharePoint/Items/{:032x}.pdf", 2),
    ] {
        let run = document_run(&harness, &zip, &entry, &out).await;
        assert_eq!(run.outcome.exit_code, 1, "{entry}");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message.contains("--entry must name a document"),
            "{message}"
        );
        assert!(!message.contains(&entry), "{message}");
    }
    // A document's name the zip does not hold.
    let run = document_run(&harness, &zip, &document(9, "pdf"), &out).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("has no entry with the name given"),
        "{message}"
    );
    // A part of a PST export that does not hold the document.
    let pst = write(
        &harness,
        "PSTs.001.export.zip",
        &[
            ("Exchange/mailbox.001.pst".to_owned(), b"!BDN".to_vec()),
            (document(2, "pdf"), b"%PDF-1.7".to_vec()),
        ],
    );
    let run = document_run(&harness, &pst, &document(3, "pdf"), &out).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "PstPart");
    // One that does hold it is a place for documents too.
    let run = document_run(&harness, &pst, &document(2, "pdf"), &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    std::fs::remove_file(out.join(format!("{:032x}.pdf", 2))).unwrap();
    // An entry larger than --max-entry-bytes.
    let out_text = out.to_string_lossy().into_owned();
    let run = harness
        .run(&[
            "--json",
            "export",
            "document",
            &zip,
            "--entry",
            &document(3, "zip"),
            "--out",
            &out_text,
            "--max-entry-bytes",
            "8",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("entryTooLarge"), "{message}");
    assert!(message.contains("raise --max-entry-bytes"), "{message}");
    // A missing --out, and one that is a link.
    let missing = out.join("not-there");
    let run = document_run(&harness, &zip, &document(2, "pdf"), &missing).await;
    assert_eq!(run.outcome.exit_code, 1);
    #[cfg(unix)]
    {
        let link = harness.root.path().join("linked");
        std::os::unix::fs::symlink(&out, &link).unwrap();
        let run = document_run(&harness, &zip, &document(2, "pdf"), &link).await;
        assert_eq!(run.outcome.exit_code, 1);
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains("not a file or a link"), "{message}");
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
}

/// The entry of document `n` with whatever follows its digits.
fn odd_document(n: u32, tail: &str) -> String {
    format!("SharePoint/Items/{n:032x}{tail}")
}

/// A report row for an odd document's entry.
fn odd_row(n: u32, tail: &str) -> String {
    format!(
        "<d{n}@contoso.example>,IMM{n},IPM.File,2026-07-0{n} 08:00:00Z,alex@contoso.example,\
         Kept {n},,,,SharePoint,False,L2,{PART}\\SharePoint\\Items\\{n:032x}{tail},Successful,\
         Kept {n},,,,,,,\n"
    )
}

/// Documents whose entries `export document` cannot name with their
/// extension: none, a dotted one holding what a report package and a PST
/// export hold, and one longer than 16 characters.
fn odd_tails() -> [(u32, String); 4] {
    [
        (2, String::new()),
        (3, ".old.zip".to_owned()),
        (4, ".bak.pst".to_owned()),
        (5, format!(".{}", "x".repeat(17))),
    ]
}

fn odd_part(harness: &Harness) -> (String, String) {
    let mut entries = vec![(mail(1), note("Orders").build())];
    let mut rows = vec![mail_row(1)];
    for (n, tail) in odd_tails() {
        let body = if tail == ".old.zip" {
            users_zip()
        } else {
            b"!BDN".to_vec()
        };
        entries.push((odd_document(n, &tail), body));
        rows.push(odd_row(n, &tail));
    }
    let zip = write(harness, PART, &entries);
    let items = format!("{HEADER}\n{}", rows.concat());
    let path = harness.root.path().join("Reports-odd.zip");
    std::fs::write(
        &path,
        items_zip(&[("Items_0_2026-07-01.csv", items.into_bytes())]),
    )
    .unwrap();
    (zip, path.to_string_lossy().into_owned())
}

#[tokio::test]
async fn documents_with_no_dotted_or_long_extensions_are_listed_joined_and_written() {
    let harness = Harness::new().await;
    let (zip, report) = odd_part(&harness);
    let run = harness
        .run(&["export", "index", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 5);
    for (record, (n, tail)) in records[1..].iter().zip(odd_tails()) {
        assert_eq!(record["entry"], odd_document(n, &tail));
        assert_eq!(record["joined"], true, "{record}");
        assert!(record["document"].is_object(), "{record}");
    }
    assert_eq!(
        run.stderr(),
        "export index: 5 entries listed (4 documents), 5 joined, 0 unjoined\n"
    );

    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 5);
    assert!(records[1..].iter().all(|record| record["joined"] == true));
    assert!(run.stderr().contains("documents: 4"), "{}", run.stderr());

    let out = harness.root.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    for (n, tail) in odd_tails() {
        let run = document_run(&harness, &zip, &odd_document(n, &tail), &out).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let results = &run.json()["results"];
        assert_eq!(results["extensionKept"], false, "{results}");
        let written = out.join(format!("{n:032x}"));
        assert_eq!(results["path"], written.to_string_lossy().as_ref());
        assert!(written.exists());
        assert!(
            run.stderr().contains("the file is named without one"),
            "{}",
            run.stderr()
        );
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 4);
}

#[tokio::test]
async fn export_document_marks_the_file_and_warns_about_kinds_that_act() {
    let harness = Harness::new().await;
    let entries = vec![
        (document(2, "LNK"), b"L\0\0\0".to_vec()),
        (document(3, "docx"), b"PK".to_vec()),
        (odd_document(4, ".old.url"), b"[InternetShortcut]".to_vec()),
        (document(6, "webloc"), b"bplist00\xd1\x01\x02".to_vec()),
        (document(7, "theme"), b"[Theme]\r\n".to_vec()),
    ];
    let zip = write(&harness, PART, &entries);
    let out = harness.root.path().join("out");
    std::fs::create_dir_all(&out).unwrap();

    // A shortcut is written with no extension, its bytes unchanged.
    let run = document_run(&harness, &zip, &document(2, "LNK"), &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let results = &run.json()["results"];
    assert_eq!(results["activeKind"], true);
    assert_eq!(results["extensionKept"], false);
    assert!(run.stderr().contains("can act when shown or opened"));
    assert!(run.stderr().contains(FOLDER_WARNING), "{}", run.stderr());
    assert!(!run.stderr().contains("the file is named without one"));
    assert!(results["caution"].as_str().unwrap().contains(".library-ms"));
    let written = out.join(format!("{:032x}", 2));
    assert_eq!(results["path"], written.to_string_lossy().as_ref());
    assert_eq!(std::fs::read(&written).unwrap(), b"L\0\0\0");
    if cfg!(any(windows, target_os = "macos")) {
        assert_eq!(results["originMark"]["set"], true, "{results}");
    } else {
        assert_eq!(results["originMark"], Value::Null);
    }
    #[cfg(target_os = "macos")]
    {
        assert_eq!(results["originMark"]["name"], "com.apple.quarantine");
        let shown = std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&written)
            .output()
            .unwrap();
        let value = String::from_utf8_lossy(&shown.stdout);
        assert!(value.starts_with("0081;"), "{value}");
        assert!(value.trim_end().ends_with(";purview;"), "{value}");
    }
    #[cfg(windows)]
    {
        assert_eq!(results["originMark"]["name"], "Zone.Identifier");
        let mut stream = written.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        let text = std::fs::read_to_string(stream).unwrap();
        assert_eq!(text, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = &written;

    // A plain kind has no such warning; the caution still names them.
    let run = document_run(&harness, &zip, &document(3, "docx"), &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["activeKind"], false);
    assert_eq!(run.json()["results"]["extensionKept"], true);
    assert!(!run.stderr().contains("can act when shown or opened"));
    assert!(!run.stderr().contains(FOLDER_WARNING));
    assert!(run.stderr().contains(".searchConnector-ms"));

    // The last extension counts even when the file is named without it,
    // and a Finder location and a theme act as a shortcut does.
    for (n, entry) in [
        (4, odd_document(4, ".old.url")),
        (6, document(6, "webloc")),
        (7, document(7, "theme")),
    ] {
        let run = document_run(&harness, &zip, &entry, &out).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let results = &run.json()["results"];
        assert_eq!(results["activeKind"], true, "{n}");
        assert_eq!(results["extensionKept"], false, "{n}");
        assert!(
            run.stderr().contains(FOLDER_WARNING),
            "{n}: {}",
            run.stderr()
        );
        let written = out.join(format!("{n:032x}"));
        assert_eq!(results["path"], written.to_string_lossy().as_ref());
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 5);

    // The last extension counts after a trailing dot too. Such an entry
    // has a zip of its own: on Windows a zip holding it is refused whole.
    let entry = odd_document(5, ".url.");
    let zip = write(
        &harness,
        "Items.2.001.export.zip",
        &[(entry.clone(), b"[InternetShortcut]".to_vec())],
    );
    let run = document_run(&harness, &zip, &entry, &out).await;
    #[cfg(windows)]
    assert_hostile(&run);
    #[cfg(not(windows))]
    {
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let results = &run.json()["results"];
        assert_eq!(results["activeKind"], true);
        assert_eq!(results["extensionKept"], false);
        assert!(run.stderr().contains(FOLDER_WARNING), "{}", run.stderr());
        let written = out.join(format!("{:032x}", 5));
        assert_eq!(results["path"], written.to_string_lossy().as_ref());
    }
}

/// On Windows the zip reader refuses an entry name that ends in a dot or a
/// space (`enclosed_name`, which Windows would change), so a zip holding
/// one is refused whole with `HostileZip` before any entry is read
/// (Observed in CI).
#[cfg(windows)]
fn assert_hostile(run: &Run) {
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(
        run.json()["error"]["code"],
        "HostileZip",
        "{}",
        run.stdout()
    );
}

#[tokio::test]
async fn an_entry_is_matched_exactly_as_given_and_never_trimmed() {
    let harness = Harness::new().await;
    let plain = odd_document(8, ".docx");
    let spaced = format!("{plain} ");
    // A zip without the spaced entry, on every platform: white space given
    // around the name is never trimmed away to reach it.
    let zip = write(&harness, PART, &[(plain.clone(), b"plain bytes".to_vec())]);
    let out = harness.root.path().join("padded");
    std::fs::create_dir_all(&out).unwrap();
    let run = document_run(&harness, &zip, &spaced, &out).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(run.stdout().contains("no entry with the name given"));
    let run = document_run(&harness, &zip, &format!(" {plain}"), &out).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(run.stdout().contains("--entry must name a document"));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    for padded in [spaced.clone(), format!(" {plain}")] {
        let run = harness
            .run(&["export", "read", &zip, "--entry", &padded])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        assert!(lines(&run).is_empty());
    }
    let run = document_run(&harness, &zip, &plain, &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());

    // Both entries in one zip: each name reaches its own entry. On Windows
    // the zip is refused whole.
    let zip = write(
        &harness,
        "Items.2.001.export.zip",
        &[
            (spaced.clone(), b"spaced bytes".to_vec()),
            (plain.clone(), b"plain bytes".to_vec()),
        ],
    );
    #[cfg(windows)]
    {
        let out = harness.root.path().join("refused");
        std::fs::create_dir_all(&out).unwrap();
        assert_hostile(&document_run(&harness, &zip, &plain, &out).await);
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    }
    #[cfg(not(windows))]
    {
        for (entry, folder, name, bytes) in [
            (
                &plain,
                "plain",
                format!("{:032x}.docx", 8),
                &b"plain bytes"[..],
            ),
            (
                &spaced,
                "spaced",
                format!("{:032x}", 8),
                &b"spaced bytes"[..],
            ),
        ] {
            let out = harness.root.path().join(folder);
            std::fs::create_dir_all(&out).unwrap();
            let run = document_run(&harness, &zip, entry, &out).await;
            assert_eq!(run.outcome.exit_code, 0, "{folder}: {}", run.stdout());
            assert_eq!(std::fs::read(out.join(&name)).unwrap(), bytes, "{folder}");
        }
        // export read selects the entry given, and only that one.
        for entry in [&spaced, &plain] {
            let run = harness
                .run(&["export", "read", &zip, "--entry", entry])
                .await;
            assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
            let records = lines(&run);
            assert_eq!(records.len(), 1, "{records:?}");
            assert_eq!(records[0]["entry"], entry.as_str());
        }
    }
}

/// What `export document` says of a shortcut written with no extension.
const FOLDER_WARNING: &str = "acts when a folder view merely shows it";

#[tokio::test]
async fn odd_document_entries_never_make_a_part_a_report_or_a_pst_export() {
    let harness = Harness::new().await;
    // Parts of documents alone, with no `.msg` item beside them.
    for (name, body) in [
        (odd_document(4, ".bak.pst"), b"!BDN".to_vec()),
        (odd_document(5, ".pst~"), b"!BDN".to_vec()),
        (odd_document(3, ".old.zip"), users_zip()),
        (odd_document(6, "-Items_0_2026-07-01.csv"), b"a\n".to_vec()),
        (odd_document(2, ""), b"!BDN".to_vec()),
    ] {
        let zip = write(&harness, "Items.1.005.export.zip", &[(name.clone(), body)]);
        for command in ["index", "read"] {
            let run = harness.run(&["--json", "export", command, &zip]).await;
            assert_eq!(
                run.outcome.exit_code,
                0,
                "{name} {command}: {}",
                run.stdout()
            );
        }
    }
}

/// Two friendly names that differ in a space at the end are two files, each
/// joined to its own row, and an unread item is shown by its place alone. On
/// Windows such a zip is refused, as the test above says.
#[cfg(not(windows))]
#[tokio::test]
async fn friendly_names_are_compared_whole_and_never_shown_on_stderr() {
    let harness = Harness::new().await;
    let entries = vec![
        ("SharePoint/Team/Plan.pdf".to_owned(), b"1".to_vec()),
        ("SharePoint/Team/Plan.pdf ".to_owned(), b"2".to_vec()),
        ("Exchange/alex/Canary subject.msg".to_owned(), b"x".to_vec()),
    ];
    let row = |entry: &str, title: &str| {
        format!(
            "<a@contoso.example>,,IPM.Note,2026-07-01 08:00:00Z,alex@contoso.example,{title},,Mail,\
             1,Exchange,False,L1,\"{PART}\\{}\",Successful,,,,,,,,\n",
            entry.replace('/', "\\")
        )
    };
    let rows = [
        row(&entries[1].0, "Second"),
        row(&entries[0].0, "First"),
        row(&entries[2].0, "Third"),
    ];
    let zip = write(&harness, PART, &entries);
    let report = harness.root.path().join("Reports-friendly.zip");
    let csv = format!("{HEADER}\n{}", rows.concat()).into_bytes();
    std::fs::write(&report, items_zip(&[("Items_0_2026-07-01.csv", csv)])).unwrap();
    let report = report.to_string_lossy().into_owned();
    let run = harness
        .run(&["export", "index", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let titles: Vec<Value> = lines(&run)
        .into_iter()
        .map(|record| record["title"].clone())
        .collect();
    assert_eq!(titles, ["First", "Second", "Third"]);
    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 4);
    assert!(
        run.stderr().contains("item 3 in part 1: cfbInvalid"),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("Canary"), "{}", run.stderr());
}

/// An export with friendly names: folder paths and readable names.
#[tokio::test]
async fn friendly_names_are_recognised_by_where_they_lie() {
    let harness = Harness::new().await;
    let entries = vec![
        ("Exchange/".to_owned(), Vec::new()),
        (
            "Exchange/alex/Inbox/Re- Orders.msg".to_owned(),
            note("Orders").build(),
        ),
        ("SharePoint/Team/Plan 2026.zip".to_owned(), users_zip()),
        ("SharePoint/Team/Kept.msg".to_owned(), note("Kept").build()),
        ("SharePoint/Team/old.pst".to_owned(), b"!BDN".to_vec()),
        (
            "SharePoint/Team/Items_0_2026-07-01.csv".to_owned(),
            b"a\n".to_vec(),
        ),
    ];
    let row = |entry: &str, class: &str| {
        format!(
            "<a@contoso.example>,,{class},2026-07-01 08:00:00Z,alex@contoso.example,Orders,,Mail,\
             1,Exchange,False,L1,{PART}\\{},Successful,,,,,,,,\n",
            entry.replace('/', "\\")
        )
    };
    let rows: String = entries[1..]
        .iter()
        .map(|(entry, _)| row(entry, "IPM.Note"))
        .collect();
    let zip = write(&harness, PART, &entries);
    let report = harness.root.path().join("Reports-friendly.zip");
    let csv = format!("{HEADER}\n{rows}").into_bytes();
    std::fs::write(&report, items_zip(&[("Items_0_2026-07-01.csv", csv)])).unwrap();
    let report = report.to_string_lossy().into_owned();
    for command in ["index", "read"] {
        let run = harness
            .run(&["export", command, &zip, "--report", &report])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let records = lines(&run);
        let kinds: Vec<&str> = records
            .iter()
            .map(|record| record["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["message", "document", "document", "document", "document"]
        );
        assert!(records.iter().all(|record| record["joined"] == true));
    }

    // Each document is written under a name of the tool's own.
    let out = harness.root.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    for (entry, body) in &entries[2..] {
        let run = document_run(&harness, &zip, entry, &out).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let path = run.json()["results"]["path"].as_str().unwrap().to_owned();
        let path = std::path::PathBuf::from(path);
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("document-"), "{name}");
        assert_eq!(&std::fs::read(&path).unwrap(), body);
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 4);
}

//! Items `export read` cannot read, and `export attachment`, which writes
//! one attachment out (`docs/SPEC.md` sections 3.5 and 4.11): the error
//! codes that say why an item has no body, the attachments' declared
//! types, the summary's list of unread items, and which attachments are
//! written. Items come from `support::msggen`; nothing touches a network.

mod support;

use ms_purview_cli::msg::body::Body;
use ms_purview_cli::msg::{attachment as read_attachment, parse_msg, AttachmentError};
use serde_json::Value;
use support::msggen::{attachment, items_zip, Message, Props, Value as P};
use support::*;

const HTML: u16 = 0x1013;
const RTF: u16 = 0x1009;
const ATTACH_METHOD: u16 = 0x3705;
const ATTACH_MIME_TAG: u16 = 0x370E;
const ATTACH_DATA: u16 = 0x3701;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR synthetic image bytes";

fn with_attachments(mut message: Message, attachments: Vec<Props>) -> Message {
    message.attachments = attachments;
    message
}

fn png() -> Props {
    attachment("0-weu-d10-0123abcd", PNG).with(ATTACH_MIME_TAG, P::Unicode("image/png".into()))
}

fn write_zip(harness: &Harness, name: &str, zip: Vec<u8>) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, zip).unwrap();
    path.to_string_lossy().into_owned()
}

fn lines(run: &Run) -> Vec<Value> {
    run.stdout()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn an_item_without_body_text_says_why() {
    let attached = with_attachments(Message::note("Image"), vec![png()]);
    assert_eq!(
        parse_msg(&attached.build()).unwrap().body,
        Body::AttachmentOnly
    );
    let empty_html = Message::note("Empty").with(HTML, P::Binary(b"<p> </p>".to_vec()));
    assert_eq!(parse_msg(&empty_html.build()).unwrap().body, Body::Empty);
    let empty_with_image = with_attachments(empty_html, vec![png()]);
    assert_eq!(
        parse_msg(&empty_with_image.build()).unwrap().body,
        Body::AttachmentOnly
    );
    assert_eq!(
        parse_msg(&Message::note("Nothing").build()).unwrap().body,
        Body::Missing
    );
    // Compressed RTF may hold the text, so it is named before the
    // attachments.
    let rtf = with_attachments(
        Message::note("Rich").with(RTF, P::Binary(vec![1, 2, 3, 4])),
        vec![png()],
    );
    assert_eq!(parse_msg(&rtf.build()).unwrap().body, Body::RtfOnly);
    let codes: Vec<&str> = [
        Body::AttachmentOnly,
        Body::Empty,
        Body::Missing,
        Body::RtfOnly,
    ]
    .iter()
    .map(|body| body.error().unwrap().0)
    .collect();
    assert_eq!(codes, ["attachmentOnly", "emptyBody", "noBody", "rtfOnly"]);
}

#[tokio::test]
async fn records_give_each_attachment_s_type_and_the_summary_lists_unread_items() {
    let harness = Harness::new().await;
    let embedded = Props::default()
        .with(0x3707, P::Unicode("Forwarded".into()))
        .with(ATTACH_METHOD, P::Long(5));
    let zip = items_zip(&[
        (
            "Exchange/Items/0000000000000000000000000000000a.msg",
            with_attachments(Message::note("Image"), vec![png(), embedded]).build(),
        ),
        (
            "Exchange/Items/0000000000000000000000000000000b.msg",
            Message::note("Nothing").build(),
        ),
    ]);
    let path = write_zip(&harness, "Items.1.001.export.zip", zip);
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records[0]["error"], "attachmentOnly");
    let attachments = &records[0]["attachments"];
    assert_eq!(attachments[0]["contentType"], "image/png");
    assert_eq!(attachments[0]["embedded"], false);
    assert_eq!(attachments[1]["contentType"], Value::Null);
    assert_eq!(attachments[1]["embedded"], true);
    assert_eq!(records[1]["error"], "noBody");
    let stderr = run.stderr();
    assert!(
        stderr.contains(
            "not read, so look at each or report it as unread before the export is removed: 2"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains(
            "item 1 (Exchange/Items/0000000000000000000000000000000a.msg) in part 1: \
             attachmentOnly, 2 attachments, IPM.Note, 2026-01-05T09:00:00Z"
        ),
        "{stderr}"
    );
    assert!(stderr.contains("item 2 (Exchange/Items/0000000000000000000000000000000b.msg) in part 1: noBody, no attachment"), "{stderr}");
    // The part's name embeds the export's name: it is not repeated.
    assert!(!stderr.contains("Items.1.001.export.zip:"), "{stderr}");
    assert!(stderr.contains("'purview export attachment"), "{stderr}");
    // The attachment's name is the sender's text: it is not in the summary.
    assert!(!stderr.contains("0-weu-d10"), "{stderr}");
}

#[tokio::test]
async fn the_summary_names_twenty_unread_items_and_counts_the_rest() {
    let harness = Harness::new().await;
    let entries: Vec<(String, Vec<u8>)> = (0..23)
        .map(|n| {
            (
                format!("Exchange/Items/{n:032x}.msg"),
                Message::note("Nothing").build(),
            )
        })
        .collect();
    let borrowed: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    let path = write_zip(&harness, "Items.1.001.export.zip", items_zip(&borrowed));
    let run = harness.run(&["export", "read", &path]).await;
    let stderr = run.stderr();
    assert_eq!(
        stderr.matches(": noBody, no attachment").count(),
        20,
        "{stderr}"
    );
    assert!(stderr.contains("    and 3 more"), "{stderr}");
    // No item has an attachment, so the command that writes one is not
    // offered.
    assert!(!stderr.contains("'purview export attachment"), "{stderr}");
}

#[test]
fn attachment_reads_the_content_by_index_and_refuses_what_is_not_a_file() {
    let embedded = Props::default()
        .with(0x3707, P::Unicode("Forwarded".into()))
        .with(ATTACH_METHOD, P::Long(5));
    let link = Props::default().with(0x3707, P::Unicode("Link".into()));
    let bytes = with_attachments(Message::note("Three"), vec![png(), embedded, link]).build();
    let first = read_attachment(&bytes, 0).unwrap();
    assert_eq!(first.data, PNG);
    assert_eq!(first.info.content_type.as_deref(), Some("image/png"));
    assert_eq!(read_attachment(&bytes, 1), Err(AttachmentError::Embedded));
    assert_eq!(read_attachment(&bytes, 2), Err(AttachmentError::NoData));
    assert_eq!(
        read_attachment(&bytes, 3),
        Err(AttachmentError::NoSuchAttachment(3))
    );
}

/// An items zip holding `message` as entry `…0a.msg`, its path, and a
/// fresh `--out` directory.
fn setup(harness: &Harness, message: Message) -> (String, std::path::PathBuf) {
    let zip = items_zip(&[(
        "Exchange/Items/0000000000000000000000000000000a.msg",
        message.build(),
    )]);
    let path = write_zip(harness, "Items.1.001.export.zip", zip);
    let out = harness.root.path().join("look here");
    std::fs::create_dir_all(&out).unwrap();
    (path, out)
}

const ENTRY: &str = "Exchange/Items/0000000000000000000000000000000a.msg";

#[tokio::test]
async fn export_attachment_writes_an_image_named_from_the_entry() {
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Image"), vec![png()]),
    );
    let out_text = out.to_string_lossy().into_owned();
    let args = [
        "--json",
        "--wrap-untrusted",
        "export",
        "attachment",
        &zip,
        "--entry",
        ENTRY,
        "--out",
        &out_text,
    ];
    let run = harness.run(&args).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let written = out.join("0000000000000000000000000000000a-attachment-0.png");
    assert_eq!(std::fs::read(&written).unwrap(), PNG);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&written).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let results = &run.json()["results"];
    assert_eq!(results["type"], "PNG image");
    assert_eq!(results["index"], 0);
    assert_eq!(results["size"], PNG.len());
    assert_eq!(results["path"], written.to_string_lossy().as_ref());
    // The sender's name for the file is wrapped, never used for the path.
    let name = results["attachmentName"].as_str().unwrap();
    assert!(name.starts_with("[UNTRUSTED:"), "{name}");
    assert!(name.contains("0-weu-d10-0123abcd"), "{name}");

    // A second run never replaces the file.
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("exists already in --out and is not replaced"),
        "{message}"
    );
    assert!(!message.contains("look here"), "{message}");
    assert_eq!(std::fs::read(&written).unwrap(), PNG);
}

#[tokio::test]
async fn export_attachment_writes_text_and_refuses_programs_and_unknown_kinds() {
    let text = attachment(
        "csp-report.json",
        b"{\"csp-report\": {\"blocked-uri\": \"inline\"}}\n",
    );
    let program = attachment("invoice.pdf", b"MZ\x90\0\x03\0\0\0 program bytes");
    let script = attachment("notes.txt", b"#!/bin/sh\necho hello\n");
    let office = attachment("plan.docx", b"PK\x03\x04 office bytes");
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Four"), vec![text, program, script, office]),
    );
    let out_text = out.to_string_lossy().into_owned();
    let run_index = |index: &'static str| {
        let zip = zip.clone();
        let out_text = out_text.clone();
        let harness = &harness;
        async move {
            harness
                .run(&[
                    "export",
                    "attachment",
                    &zip,
                    "--entry",
                    ENTRY,
                    "--index",
                    index,
                    "--out",
                    &out_text,
                ])
                .await
        }
    };
    let run = run_index("0").await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.stdout().contains("UTF-8 text"), "{}", run.stdout());
    assert!(out
        .join("0000000000000000000000000000000a-attachment-0.txt")
        .exists());
    for index in ["1", "2", "3"] {
        let run = run_index(index).await;
        assert_eq!(run.outcome.exit_code, 1, "{index}");
        assert!(
            run.stderr().contains("not an image, a PDF or plain text"),
            "{index}: {}",
            run.stderr()
        );
    }
    let written: Vec<_> = std::fs::read_dir(&out).unwrap().collect();
    assert_eq!(written.len(), 1, "only the text attachment is written");
}

#[tokio::test]
async fn export_attachment_needs_an_index_for_several_and_names_no_value() {
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Two"), vec![png(), png()]),
    );
    let out_text = out.to_string_lossy().into_owned();
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(
        run.stderr()
            .contains("the item has 2 attachments; choose one with --index, from 0 to 1"),
        "{}",
        run.stderr()
    );
    for (index, expected) in [
        (
            "2",
            "--index must be from 0 to 1: the item has 2 attachments",
        ),
        ("secret-value", "--index must be a whole number from 0"),
    ] {
        let run = harness
            .run(&[
                "export",
                "attachment",
                &zip,
                "--entry",
                ENTRY,
                "--index",
                index,
                "--out",
                &out_text,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        assert!(run.stderr().contains(expected), "{}", run.stderr());
        assert!(!run.stderr().contains("secret-value"), "{}", run.stderr());
    }
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            "Exchange/Items/secret-value.msg",
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(
        run.stderr()
            .contains("has no entry with the name given to --entry"),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("secret-value"), "{}", run.stderr());
}

#[tokio::test]
async fn export_attachment_refuses_an_out_that_is_missing_or_a_link() {
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Image"), vec![png()]),
    );
    let missing = out.join("not-there").to_string_lossy().into_owned();
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--out",
            &missing,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stderr().contains("does not exist"), "{}", run.stderr());
    #[cfg(unix)]
    {
        let link = harness.root.path().join("linked");
        std::os::unix::fs::symlink(&out, &link).unwrap();
        let link = link.to_string_lossy().into_owned();
        let run = harness
            .run(&[
                "export",
                "attachment",
                &zip,
                "--entry",
                ENTRY,
                "--out",
                &link,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        assert!(
            run.stderr().contains("not a file or a link"),
            "{}",
            run.stderr()
        );
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    }
}

#[tokio::test]
async fn export_attachment_says_when_there_is_nothing_to_write() {
    let harness = Harness::new().await;
    let embedded = Props::default()
        .with(0x3707, P::Unicode("Forwarded".into()))
        .with(ATTACH_METHOD, P::Long(5))
        .with(ATTACH_DATA, P::Binary(b"ignored".to_vec()));
    let cases = [
        (Message::note("None"), "the item has no attachment"),
        (
            with_attachments(Message::note("Embedded"), vec![embedded]),
            "an embedded message, not a file",
        ),
    ];
    for (message, expected) in cases {
        let (zip, out) = setup(&harness, message);
        let out_text = out.to_string_lossy().into_owned();
        let run = harness
            .run(&[
                "export",
                "attachment",
                &zip,
                "--entry",
                ENTRY,
                "--out",
                &out_text,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        assert!(run.stderr().contains(expected), "{}", run.stderr());
    }
}

#[tokio::test]
async fn every_file_written_carries_a_caution_and_a_pdf_names_its_scripts() {
    let pdf = attachment(
        "review.pdf",
        b"%PDF-1.7\n1 0 obj << /OpenAction << /S /JavaScript /JS (x) >> >>\n",
    );
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Two"), vec![png(), pdf]),
    );
    let out_text = out.to_string_lossy().into_owned();
    let run = harness
        .run(&[
            "--json",
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--index",
            "1",
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let results = &run.json()["results"];
    assert_eq!(results["type"], "PDF document");
    assert_eq!(
        results["activeContent"],
        serde_json::json!(["/JavaScript", "/JS", "/OpenAction"])
    );
    assert!(
        run.stderr().contains("warning: this file comes from"),
        "{}",
        run.stderr()
    );
    let caution = results["caution"].as_str().unwrap();
    assert!(caution.contains("look at it raw first"), "{caution}");
    assert!(
        caution.contains("it holds /JavaScript, /JS, /OpenAction"),
        "{caution}"
    );
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--index",
            "0",
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stderr()
            .contains("warning: this file comes from a colleague or an outside sender"),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("JavaScript"), "{}", run.stderr());
}

#[test]
fn an_empty_string_body_is_an_empty_body() {
    let empty_text = Message::note("Blank").with(0x1000, P::Unicode(String::new()));
    assert_eq!(parse_msg(&empty_text.build()).unwrap().body, Body::Empty);
    let empty_html = Message::note("Blank").with(HTML, P::Unicode(String::new()));
    assert_eq!(parse_msg(&empty_html.build()).unwrap().body, Body::Empty);
}

#[tokio::test]
async fn an_unreadable_item_or_odd_entry_is_listed_without_guesses_or_names() {
    let harness = Harness::new().await;
    let zip = items_zip(&[
        (
            "Exchange/Items/0000000000000000000000000000000a.msg",
            b"not a container".to_vec(),
        ),
        (
            "Exchange/Items/Brindlewick plan.msg",
            Message::note("Nothing").build(),
        ),
    ]);
    let path = write_zip(&harness, "Items.1.001.export.zip", zip);
    let run = harness.run(&["export", "read", &path]).await;
    let stderr = run.stderr();
    assert!(
        stderr.contains("item 1 (Exchange/Items/0000000000000000000000000000000a.msg) in part 1: cfbInvalid, attachment count unknown"),
        "{stderr}"
    );
    assert!(
        stderr.contains("item 2 in part 1: noBody, no attachment"),
        "{stderr}"
    );
    assert!(!stderr.contains("Brindlewick"), "{stderr}");
}

#[tokio::test]
async fn export_attachment_takes_a_negative_index_entry_spaces_and_an_entry_limit() {
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Image"), vec![png()]),
    );
    let out_text = out.to_string_lossy().into_owned();
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--index",
            "-1",
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(
        run.stderr()
            .contains("--index must be a whole number from 0"),
        "{}",
        run.stderr()
    );
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--max-entry-bytes",
            "1KiB",
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stderr().contains("entryTooLarge"), "{}", run.stderr());
    let spaced = format!("  {ENTRY} ");
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            &spaced,
            "--out",
            &out_text,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
}

#[tokio::test]
async fn parts_are_numbered_in_the_order_given_whatever_is_selected() {
    let harness = Harness::new().await;
    let first = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[(
            "Exchange/Items/00000000000000000000000000000001.msg",
            Message::note("Nothing").build(),
        )]),
    );
    let second = write_zip(
        &harness,
        "Items.1.002.export.zip",
        items_zip(&[(
            "Exchange/Items/00000000000000000000000000000002.msg",
            Message::note("Nothing").build(),
        )]),
    );
    let run = harness
        .run(&[
            "export",
            "read",
            &first,
            &second,
            "--entry",
            "Exchange/Items/00000000000000000000000000000002.msg",
        ])
        .await;
    let stderr = run.stderr();
    assert!(
        stderr.contains("(Exchange/Items/00000000000000000000000000000002.msg) in part 2:"),
        "{stderr}"
    );
}

#[tokio::test]
async fn a_copilot_conversation_left_out_is_counted_but_not_listed() {
    let harness = Harness::new().await;
    let copilot = with_attachments(
        Message::note("Copilot").with(
            0x001A,
            P::Unicode("IPM.SkypeTeams.Message.Copilot.BizChat".into()),
        ),
        vec![png()],
    );
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[(
            "Exchange/Items/0000000000000000000000000000000a.msg",
            copilot.build(),
        )]),
    );
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(lines(&run).is_empty());
    let stderr = run.stderr();
    assert!(stderr.contains("1 with an error"), "{stderr}");
    assert!(!stderr.contains("not read, so look at each"), "{stderr}");
    assert!(!stderr.contains("'purview export attachment"), "{stderr}");
}

//! Items `export read` cannot read, and `export attachment`, which writes
//! one attachment out (`docs/SPEC.md` sections 3.5 and 4.11): the error
//! codes that say why an item has no body, the attachments' declared
//! types, the summary's list of unread items, and how attachments of
//! every kind are written and named. Items come from `support::msggen`; nothing touches a network.

use crate::support;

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

/// One case of `export_attachment_writes_every_kind_and_warns`: the
/// attachment, the written file's suffix after `-attachment-<index>`, the
/// `type`, whether `activeKind` is set, and whether the extension was left
/// off because a folder view acts on the kind merely by showing it.
struct Case {
    attachment: Props,
    suffix: &'static str,
    kind: Option<&'static str>,
    active: bool,
    folder: bool,
}

fn case(attachment: Props, suffix: &'static str, kind: Option<&'static str>, active: bool) -> Case {
    Case {
        attachment,
        suffix,
        kind,
        active,
        folder: false,
    }
}

/// A shortcut, a theme or a search or library description whose bytes are not
/// recognised: written with no extension, flagged, and said so.
fn folder_case(attachment: Props) -> Case {
    Case {
        attachment,
        suffix: "",
        kind: None,
        active: true,
        folder: true,
    }
}

#[tokio::test]
async fn export_attachment_writes_every_kind_and_warns() {
    const OLE: &[u8] = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1 compound file bytes";
    let nameless = Props::default().with(ATTACH_DATA, P::Binary(b"\0\x01 opaque".to_vec()));
    let declared_program = Props::default()
        .with(ATTACH_DATA, P::Binary(b"MZ\x90\0 program bytes".to_vec()))
        .with(
            ATTACH_MIME_TAG,
            P::Unicode("Application/X-MSDownload; name=x".into()),
        );
    let cases = [
        // Text is written as .txt, whatever the name says.
        case(
            attachment(
                "csp-report.json",
                b"{\"csp-report\": {\"blocked-uri\": \"inline\"}}\n",
            ),
            ".txt",
            Some("UTF-8 text"),
            false,
        ),
        // A program named as a PDF keeps the name's extension and is not
        // flagged by it; the kind was not recognised.
        case(
            attachment("invoice.pdf", b"MZ\x90\0\x03\0\0\0 program bytes"),
            ".pdf",
            None,
            false,
        ),
        // A script is text: written as .txt.
        case(
            attachment("notes.txt", b"#!/bin/sh\necho hello\n"),
            ".txt",
            Some("UTF-8 text"),
            false,
        ),
        case(
            attachment("plan.docx", b"PK\x03\x04 office bytes"),
            ".docx",
            None,
            false,
        ),
        case(
            attachment("setup.EXE", b"MZ\x90\0 program bytes"),
            ".EXE",
            None,
            true,
        ),
        case(
            attachment("budget.docm", b"PK\x03\x04 macro bytes"),
            ".docm",
            None,
            true,
        ),
        // A binary shortcut is written with no extension.
        folder_case(attachment("Report.lnk", b"L\0\0\0\x01\x14\x02\0")),
        // A legacy Office file can hold macros.
        case(attachment("old-plan.doc", OLE), ".doc", None, true),
        // A shortcut whose bytes are text is written as .txt, and its own
        // extension still flags it.
        case(
            attachment("go.url", b"[InternetShortcut]\r\nIconIndex=0\r\n"),
            ".txt",
            Some("UTF-8 text"),
            true,
        ),
        // A web page whose bytes are text is written as .txt and flagged.
        case(
            attachment("statement.HTML", b"<html><body>x</body></html>\n"),
            ".txt",
            Some("UTF-8 text"),
            true,
        ),
        case(
            attachment("help.chm", b"ITSF\x03\0\0\0"),
            ".chm",
            None,
            true,
        ),
        // Windows would drop the trailing dot and space: no extension is
        // kept, and the own extension still flags.
        case(
            attachment("setup.exe. ", b"MZ\x90\0 program bytes"),
            "",
            None,
            true,
        ),
        // An extension outside the narrow rule is not kept, and still flags.
        folder_case(attachment("find.searchConnector-ms", OLE)),
        // A shortcut named with a trailing dot and space, and a binary
        // property list named as a Finder location, have no extension.
        folder_case(attachment("x.url. ", b"\0\x01 shortcut bytes")),
        // A theme pack is a cabinet file, not recognised by its bytes.
        folder_case(attachment("Dark.ThemePack", b"MSCF\0\0\0\0 cabinet bytes")),
        folder_case(attachment(
            "Places.WEBLOC",
            b"bplist00\xd1\x01\x02SURL\x08\x0b",
        )),
        // A script is written as .txt and flagged by its own extension.
        case(
            attachment("run.sh", b"#!/bin/sh\necho hello\n"),
            ".txt",
            Some("UTF-8 text"),
            true,
        ),
        // The last two have no name; the second is flagged by the type its
        // sender declared.
        case(nameless, "", None, false),
        case(declared_program, "", None, true),
    ];
    let attachments = cases.iter().map(|case| case.attachment.clone()).collect();
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(Message::note("Many"), attachments),
    );
    let out_text = out.to_string_lossy().into_owned();
    for (index, case) in cases.iter().enumerate() {
        let index_text = index.to_string();
        let run = harness
            .run(&[
                "--json",
                "--wrap-untrusted",
                "export",
                "attachment",
                &zip,
                "--entry",
                ENTRY,
                "--index",
                &index_text,
                "--out",
                &out_text,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{index}: {}", run.stdout());
        let results = &run.json()["results"];
        let written = out.join(format!(
            "0000000000000000000000000000000a-attachment-{index}{}",
            case.suffix
        ));
        assert_eq!(
            results["path"],
            written.to_string_lossy().as_ref(),
            "{index}"
        );
        assert_eq!(
            std::fs::read(&written).unwrap(),
            read_attachment(
                &with_attachments(Message::note("x"), vec![case.attachment.clone()]).build(),
                0
            )
            .unwrap()
            .data,
            "{index}"
        );
        assert_eq!(results["type"], serde_json::json!(case.kind), "{index}");
        // The last two cases have no name at all, which the result shows.
        if index + 2 >= cases.len() {
            assert_eq!(results["attachmentName"], Value::Null, "{results}");
        } else {
            assert!(results["attachmentName"].is_string(), "{index}");
        }
        assert_eq!(results["activeKind"], case.active, "{index}");
        assert_eq!(results["extensionKept"], !case.suffix.is_empty(), "{index}");
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(results["originMark"]["set"], true, "{index}: {results}");
        } else {
            assert_eq!(results["originMark"], Value::Null, "{index}");
        }
        let warnings: Vec<&str> = results["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|warning| warning.as_str().unwrap())
            .collect();
        let stderr = run.stderr();
        for warning in &warnings {
            assert!(stderr.contains(warning), "{index}: {stderr}");
        }
        assert_eq!(
            warnings
                .iter()
                .any(|w| w.contains("can act when shown or opened")),
            case.active,
            "{index}: {warnings:?}"
        );
        let folder_warning = "acts when a folder view merely shows it";
        assert_eq!(
            warnings.iter().any(|w| w.contains(folder_warning)),
            case.folder,
            "{index}: {warnings:?}"
        );
        let expected = match (case.kind, case.suffix) {
            _ if case.folder => Some(folder_warning),
            (Some(_), _) => None,
            (None, "") => Some("written with no extension"),
            (None, _) => Some("may not match its content"),
        };
        match expected {
            Some(text) => assert!(
                warnings.iter().any(|w| w.contains(text)),
                "{index}: {warnings:?}"
            ),
            None => assert!(
                warnings
                    .iter()
                    .all(|w| w.contains("can act when shown or opened")),
                "{index}: {warnings:?}"
            ),
        }
        // The sender's name is never repeated outside attachmentName.
        assert!(!stderr.contains("find."), "{index}: {stderr}");
        for name in ["Report", "Places", "WEBLOC", "x.url", "Dark", "ThemePack"] {
            assert!(!stderr.contains(name), "{index}: {stderr}");
        }
        assert!(results["caution"].as_str().unwrap().contains(".library-ms"));
    }
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), cases.len());
    let run = harness
        .run(&[
            "export",
            "attachment",
            &zip,
            "--entry",
            ENTRY,
            "--index",
            &(cases.len() - 1).to_string(),
            "--out",
            &harness.root.path().join("look here").to_string_lossy(),
        ])
        .await;
    // The file exists already: never replaced.
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
    assert!(run.stderr().contains("is not replaced"), "{}", run.stderr());
}

#[tokio::test]
async fn export_attachment_says_the_kind_is_not_recognised_in_the_human_line() {
    let harness = Harness::new().await;
    let (zip, out) = setup(
        &harness,
        with_attachments(
            Message::note("One"),
            vec![attachment("setup.exe", b"MZ\x90\0 program bytes")],
        ),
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
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stdout().contains("(kind not recognised, "),
        "{}",
        run.stdout()
    );
    assert!(out
        .join("0000000000000000000000000000000a-attachment-0.exe")
        .exists());
    let stderr = run.stderr();
    assert!(
        stderr.contains(
            "warning: this file, by its extension, the extension of its original name or its \
             declared type"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("warning: this file comes from a colleague or an outside sender"),
        "{stderr}"
    );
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
async fn export_attachment_refuses_a_negative_index_a_padded_entry_and_an_entry_limit() {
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
    // The entry is matched exactly as given: spaces are part of the name.
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
    assert!(
        run.stderr().contains("no entry with the name given"),
        "{}",
        run.stderr()
    );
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

/// `export attachment --json` on `zip` and `entry`, writing into `out`.
async fn attachment_run(harness: &Harness, zip: &str, entry: &str, out: &std::path::Path) -> Run {
    let out_text = out.to_string_lossy().into_owned();
    harness
        .run(&[
            "--json",
            "export",
            "attachment",
            zip,
            "--entry",
            entry,
            "--out",
            &out_text,
        ])
        .await
}

/// The refusal's code and message, checked to name no file and nothing
/// written.
fn pst_refusal(run: &Run, zip: &str, out: &std::path::Path) -> String {
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "PstPart", "{error}");
    let message = error["message"].as_str().unwrap().to_owned();
    assert!(!message.contains(zip), "{message}");
    assert_eq!(std::fs::read_dir(out).unwrap().count(), 0);
    message
}

#[tokio::test]
async fn export_attachment_refuses_a_part_of_a_pst_export_before_reading_an_entry() {
    let harness = Harness::new().await;
    let out = harness.root.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    // A part of `.pst` files, in any case.
    for (n, name) in ["Exchange/mailbox-alex.001.pst", "Exchange/ALEX.001.PST"]
        .into_iter()
        .enumerate()
    {
        let zip = write_zip(
            &harness,
            &format!("PSTs.00{n}.export.zip"),
            items_zip(&[(name, b"!BDN".to_vec())]),
        );
        let run = attachment_run(&harness, &zip, ENTRY, &out).await;
        let message = pst_refusal(&run, &zip, &out);
        assert!(message.contains("belongs to a PST export"), "{message}");
        assert!(message.contains("export attachment"), "{message}");
        assert!(message.contains("--format msg"), "{message}");
    }

    // The items part of a PST export holds no `.pst` file (Observed: a
    // Teams transcript); the manifest beside it lists the PST part.
    const CASE: &str = "00000000-0000-4000-8000-000000000001";
    const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
    let dir = harness.root.path().join("export");
    std::fs::create_dir_all(&dir).unwrap();
    let part = "Items.1.001.export.zip";
    let zip_path = dir.join(part);
    std::fs::write(
        &zip_path,
        items_zip(&[(
            "Exchange/alex@contoso.example/TeamsMessagesData/item.html",
            b"<html></html>".to_vec(),
        )]),
    )
    .unwrap();
    let size = std::fs::metadata(&zip_path).unwrap().len();
    let entry = |server: &str, size: u64| {
        serde_json::json!({
            "caseId": CASE,
            "operationId": OP,
            "action": "export",
            "serverFileName": server,
            "fileName": server,
            "size": size,
            "sha256": "00",
            "downloadedAt": "2026-07-01T09:00:00Z"
        })
    };
    let manifest = serde_json::json!({
        "version": 1,
        "files": [entry(part, size), entry("PSTs.001.export.zip", 10)],
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
    let zip = zip_path.to_string_lossy().into_owned();
    let run = attachment_run(&harness, &zip, ENTRY, &out).await;
    let message = pst_refusal(&run, &zip, &out);
    assert!(message.contains("belongs to a PST export"), "{message}");
}

#[tokio::test]
async fn export_attachment_refuses_a_pst_entry_in_any_zip() {
    let harness = Harness::new().await;
    // A zip with a `.msg` item is not a PST export's part, but its `.pst`
    // entry is still not read.
    let zip = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[
            (
                ENTRY,
                with_attachments(Message::note("Image"), vec![png()]).build(),
            ),
            ("Exchange/mailbox.001.PST", b"!BDN".to_vec()),
        ]),
    );
    let out = harness.root.path().join("out");
    std::fs::create_dir_all(&out).unwrap();
    // A trailing dot or space, now part of the name looked up, still
    // leaves a `.pst` refused.
    for entry in [
        "Exchange/mailbox.001.PST",
        "Exchange/absent.pst",
        "Exchange/mailbox.001.PST ",
        "Exchange/absent.pst.",
    ] {
        let run = attachment_run(&harness, &zip, entry, &out).await;
        let message = pst_refusal(&run, &zip, &out);
        assert!(
            message.contains("the entry given to --entry is a PST file"),
            "{message}"
        );
        assert!(!message.contains("mailbox"), "{message}");
    }
    // The `.msg` item beside it is read as before.
    let run = attachment_run(&harness, &zip, ENTRY, &out).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

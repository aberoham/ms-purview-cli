//! The `.msg` reader (`docs/SPEC.md` section 8.7) on `.msg` files made by
//! `msggen`, and `purview export read` in-process on zips of them. Every
//! value is synthetic.

use crate::support;

use ms_purview_cli::msg::body::Body;
use ms_purview_cli::msg::parse_msg;
use serde_json::Value;
use support::msggen::{
    attachment, embedded_message, items_zip, recipient, uncompressed_rtf, Message, Value as P,
};
use support::pstgen::{Folder, Pst};
use support::*;

const HTML: u16 = 0x1013;
const BODY: u16 = 0x1000;
const RTF: u16 = 0x1009;
const CODEPAGE: u16 = 0x3FDE;

fn html_note() -> Message {
    Message::note("Orders API cut-over").with(
        HTML,
        P::Binary(b"<html><body><p>Moving <b>orders-api</b> on Monday.</p></body></html>".to_vec()),
    )
}

#[test]
fn an_html_only_note_reads_with_its_headers_and_html_body() {
    let mut message = html_note();
    message
        .recipients
        .push(recipient("Kim Example", "kim@fabrikam.example", 2));
    message
        .recipients
        .push(recipient("Lee Example", "lee@contoso.example", 3));
    message
        .attachments
        .push(attachment("plan.xlsx", &[7_u8; 1234]));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.class.as_deref(), Some("IPM.Note"));
    assert_eq!(item.subject.as_deref(), Some("Orders API cut-over"));
    let from = item.from.unwrap();
    assert_eq!(from.name.as_deref(), Some("Alex Example"));
    assert_eq!(from.address.as_deref(), Some("alex@contoso.example"));
    assert_eq!(item.to.len(), 1);
    assert_eq!(item.to[0].address.as_deref(), Some("sam@contoso.example"));
    assert_eq!(item.cc[0].address.as_deref(), Some("kim@fabrikam.example"));
    assert_eq!(item.bcc[0].address.as_deref(), Some("lee@contoso.example"));
    assert_eq!(item.sent.unwrap().to_rfc3339(), "2026-01-05T09:00:00+00:00");
    assert_eq!(item.attachments[0].name.as_deref(), Some("plan.xlsx"));
    assert_eq!(item.attachments[0].size, Some(1234));
    assert_eq!(item.body, Body::Html("Moving orders-api on Monday.".into()));
}

#[test]
fn a_message_sent_on_behalf_is_from_the_mailbox_shown_and_sent_by_the_delegate() {
    // A delegate (`PidTagSender*`) sending for another mailbox
    // (`PidTagSentRepresenting*`), which has only its email address
    // (0x0065), no SMTP address property.
    let message = html_note()
        .without(0x5D02)
        .with(0x0042, P::Unicode("Robin Example".into()))
        .with(0x0065, P::Unicode("robin@contoso.example".into()))
        .with(0x0C1A, P::Unicode("Dana Example".into()))
        .with(0x5D01, P::Unicode("dana@contoso.example".into()));
    let item = parse_msg(&message.build()).unwrap();
    let from = item.from.unwrap();
    assert_eq!(from.name.as_deref(), Some("Robin Example"));
    assert_eq!(from.address.as_deref(), Some("robin@contoso.example"));
    let sender = item.sender.unwrap();
    assert_eq!(sender.name.as_deref(), Some("Dana Example"));
    assert_eq!(sender.address.as_deref(), Some("dana@contoso.example"));
}

#[test]
fn an_item_with_only_a_sender_is_from_the_sender() {
    let message = html_note().without(0x0042).without(0x5D02);
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.from, item.sender);
    assert_eq!(
        item.from.unwrap().address.as_deref(),
        Some("alex@contoso.example")
    );
}

#[test]
fn a_text_only_note_reads_its_text_body() {
    let message = Message::note("Plain").with(BODY, P::Unicode("Line one\r\nLine two".into()));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.body, Body::Text("Line one\nLine two".into()));
}

#[test]
fn an_rtf_only_note_has_no_body() {
    let message = Message::note("Rich").with(RTF, P::Binary(vec![1, 2, 3, 4]));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.body, Body::RtfOnly);
    assert_eq!(item.body.error().map(|(code, _)| code), Some("rtfOnly"));
}

/// An RTF body is read only for want of another, in both formats, and an
/// attached message's too.
#[tokio::test]
async fn an_rtf_body_gives_its_html_or_its_text() {
    let html = r#"{\rtf1\ansi\fromhtml1 {\*\htmltag64 <p>}Moving {\*\htmltag84 <a href="https://contoso.example/brindlewick">}orders{\*\htmltag92 </a>}{\*\htmltag72 </p>}}"#;
    let text = r#"{\rtf1\ansi Moving {\field{\*\fldinst HYPERLINK "https://contoso.example/brindlewick"}{\fldrslt orders}}\par\u8364?5}"#;
    let rich =
        |rtf: &str| Message::note("Rich").with(RTF, P::Binary(uncompressed_rtf(rtf.as_bytes())));
    let mut outer = Message::note("Outer").with(BODY, P::Unicode("Text".into()));
    outer.embedded.push((embedded_message("Rich"), rich(html)));
    let messages = [
        rich(html),
        rich(text),
        rich(text).with(BODY, P::Unicode("Plain".into())),
        rich(text).with(BODY, P::Unicode(" ".into())),
        rich(r"{\rtf1\ansi\par}"),
        outer,
    ];
    let harness = Harness::new().await;
    let write = |name: &str, bytes: Vec<u8>| {
        let path = harness.root.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    };
    let names: Vec<String> = (0..messages.len())
        .map(|n| format!("Exchange/{n}.msg"))
        .collect();
    let msgs: Vec<_> = names
        .iter()
        .zip(&messages)
        .map(|(name, message)| (name.as_str(), message.build()))
        .collect();
    let folder = messages
        .iter()
        .fold(Folder::new("Inbox"), |folder, message| {
            folder.message(message.clone())
        });
    let zips = [
        write("Items.1.001.zip", items_zip(&msgs)),
        write(
            "PSTs.001.zip",
            items_zip(&[("Exchange/a.pst", Pst::new(&[folder]).build())]),
        ),
    ];
    for zip in &zips {
        let run = harness
            .run(&["export", "read", zip, "--match", "brindlewick"])
            .await;
        let records = lines(&run);
        let of = |key: &str| -> Vec<Value> {
            records.iter().map(|record| record[key].clone()).collect()
        };
        let bodies = [
            "Moving orders",
            "Moving orders\n€5",
            "Plain",
            "Moving orders\n€5",
        ];
        assert_eq!(of("body")[..4], bodies);
        assert_eq!(of("bodySource")[..4], ["html", "rtf", "text", "rtf"]);
        assert_eq!(of("error")[3..5], [Value::Null, "emptyBody".into()]);
        // Where its links point is matched, as for any HTML body.
        assert_eq!(
            of("localMatch")[..4],
            ["matched", "matched", "notMatched", "matched"]
        );
        assert_eq!(
            records[5]["attachments"][0]["message"]["body"],
            "Moving orders"
        );
        assert_eq!(records[5]["matchCategory"], "attachedOnly");
        let run = harness
            .run(&["export", "read", zip, "--body", "html"])
            .await;
        assert!(lines(&run)[0]["body"]
            .as_str()
            .unwrap()
            .starts_with("<p>Moving <a "));
        assert_eq!(lines(&run)[1]["bodySource"], "rtf");
        let run = harness
            .run(&["export", "read", zip, "--body", "none"])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    }
}

#[test]
fn a_cp1252_html_body_decodes_with_the_internet_code_page() {
    let message = Message::note("Café")
        .with(HTML, P::Binary(b"<p>caf\xe9 \x805</p>".to_vec()))
        .with(CODEPAGE, P::Long(1252));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.body, Body::Html("café €5".into()));
}

#[test]
fn vml_leftovers_never_reach_the_body() {
    let html = "<html><head><style>v\\:* {behavior:url(#default#VML);}</style></head><body>\
                <!--[if gte vml 1]><v:shapedefaults v:ext=\"edit\"/><![endif]-->\
                <p>o\\:* {behavior:url(#default#VML);} Real text</p></body></html>";
    let message = Message::note("VML").with(HTML, P::Binary(html.as_bytes().to_vec()));
    let item = parse_msg(&message.build()).unwrap();
    let text = item.body.text().unwrap().to_owned();
    assert_eq!(text, "Real text");
}

#[test]
fn a_teams_system_message_without_a_body_is_unsupported_class() {
    let message = Message::note("").with(0x001A, P::Unicode("IPM.SkypeTeams.SystemMessage".into()));
    // The later class value wins: properties are written in order.
    let mut message = message;
    message.props.0.retain(|(id, value)| {
        !(*id == 0x001A && matches!(value, P::Unicode(class) if class == "IPM.Note"))
    });
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.body, Body::UnsupportedClass);
}

#[test]
fn an_8_bit_subject_decodes_with_the_message_code_page() {
    let mut message = Message::note("x");
    message.props.0.retain(|(id, _)| *id != 0x0037);
    let message = message
        .with(0x0037, P::String8(b"Gr\xfc\xdfe\0".to_vec()))
        .with(0x3FFD, P::Long(1252));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.subject.as_deref(), Some("Grüße"));
}

#[test]
fn bytes_that_are_not_a_container_are_cfb_invalid() {
    let error = parse_msg(b"PK\x03\x04 not a compound file").unwrap_err();
    assert_eq!(error.code(), "cfbInvalid");
}

/// The offsets of a container's directory entries (MS-CFB), for a container
/// small enough that the header lists every sector of its allocation table.
fn directory_entries(bytes: &[u8]) -> Vec<usize> {
    let long = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let size = 1 << bytes[30];
    let (mut sector, mut entries) = (long(48), Vec::new());
    while sector < 0xFFFF_FFFA {
        let start = (sector + 1) * size;
        entries.extend((start..start + size).step_by(128));
        let table = long(76 + 4 * (sector / (size / 4)));
        sector = long((table + 1) * size + 4 * (sector % (size / 4)));
    }
    entries.retain(|entry| bytes[entry + 66] != 0);
    entries
}

#[test]
fn a_broken_directory_link_is_an_error_and_not_a_message_with_parts_missing() {
    let mut message = html_note();
    message
        .attachments
        .push(attachment("plan.xlsx", &[7; 1234]));
    let bytes = message.build();
    assert!(parse_msg(&bytes).is_ok());
    let mut broken = 0;
    for entry in directory_entries(&bytes) {
        // The left sibling, the right one and the child.
        for link in [entry + 68, entry + 72, entry + 76] {
            if bytes[link..link + 4] == [0xFF; 4] {
                continue;
            }
            let mut bytes = bytes.clone();
            bytes[link..link + 4].copy_from_slice(&0xFFFF_FFFE_u32.to_le_bytes());
            let error = parse_msg(&bytes).unwrap_err();
            assert_eq!(error.code(), "cfbInvalid");
            broken += 1;
        }
    }
    assert!(broken > 10, "{broken}");
}

/// Two streams that start at the same sector, large ones and small ones,
/// which are kept apart: one would hold the other's bytes. The library's own
/// message names the streams, and is not repeated.
#[test]
fn streams_that_share_sectors_refuse_the_item() {
    for len in [9_000_u32, 1_003] {
        let mut message = html_note();
        for fill in [7, 8] {
            message
                .attachments
                .push(attachment("plan.xlsx", &vec![fill; len as usize]));
        }
        let mut bytes = message.build();
        assert!(parse_msg(&bytes).is_ok());
        // The two attachments' data are the only streams of that length.
        let data: Vec<usize> = directory_entries(&bytes)
            .into_iter()
            .filter(|entry| bytes[entry + 120..entry + 124] == len.to_le_bytes())
            .collect();
        assert_eq!(data.len(), 2);
        bytes.copy_within(data[0] + 116..data[0] + 120, data[1] + 116);
        let error = parse_msg(&bytes).unwrap_err();
        assert_eq!(error.code(), "cfbInvalid");
        assert_eq!(error.detail(), "not a compound file that can be read");
    }
}

/// Writes `zip` under the harness root and returns its path.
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

#[tokio::test]
async fn export_read_writes_one_json_line_per_msg_in_zip_order() {
    let harness = Harness::new().await;
    let zip = items_zip(&[
        ("Exchange/Items/aaaa.msg", html_note().build()),
        ("Exchange/Items/", Vec::new()),
        (
            "Exchange/Items/bbbb.msg",
            Message::note("Second")
                .with(BODY, P::Unicode("Text".into()))
                .build(),
        ),
    ]);
    let path = write_zip(&harness, "Items.1.001.export.zip", zip);
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 2);
    assert_eq!(records[0]["entry"], "Exchange/Items/aaaa.msg");
    assert_eq!(records[0]["part"], "Items.1.001.export.zip");
    assert_eq!(records[0]["bodySource"], "html");
    assert_eq!(records[0]["body"], "Moving orders-api on Monday.");
    assert_eq!(records[0]["from"]["address"], "alex@contoso.example");
    assert_eq!(records[0]["sent"], "2026-01-05T09:00:00Z");
    assert_eq!(records[0]["error"], Value::Null);
    assert_eq!(records[1]["subject"], "Second");
    assert_eq!(records[1]["bodySource"], "text");
    let stderr = run.stderr();
    assert!(stderr.contains("2 items read, 0 with an error"), "{stderr}");
    assert!(stderr.contains("1 empty folder not listed"), "{stderr}");
}

#[tokio::test]
async fn an_item_with_an_error_gets_a_record_and_the_run_exits_4() {
    let harness = Harness::new().await;
    let zip = items_zip(&[
        ("Exchange/Items/broken.msg", b"not a compound file".to_vec()),
        (
            "Exchange/Items/rtf.msg",
            Message::note("Rich").with(RTF, P::Binary(vec![1])).build(),
        ),
        ("Exchange/Items/good.msg", html_note().build()),
    ]);
    let path = write_zip(&harness, "Items.1.001.export.zip", zip);
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["error"], "cfbInvalid");
    assert_eq!(records[1]["error"], "rtfOnly");
    assert!(records[1]["errorDetail"]
        .as_str()
        .unwrap()
        .contains("compressed RTF"));
    assert_eq!(records[2]["error"], Value::Null);
}

#[tokio::test]
async fn an_entry_over_the_limit_is_entry_too_large_and_the_rest_are_read() {
    let harness = Harness::new().await;
    let mut big = html_note();
    big.attachments
        .push(attachment("big.bin", &vec![1_u8; 20_000]));
    let zip = items_zip(&[
        ("Exchange/Items/big.msg", big.build()),
        ("Exchange/Items/small.msg", html_note().build()),
    ]);
    let path = write_zip(&harness, "Items.1.001.export.zip", zip);
    let small = html_note().build().len();
    let limit = format!("{}", small + 100);
    let run = harness
        .run(&["export", "read", &path, "--max-entry-bytes", &limit])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records[0]["error"], "entryTooLarge");
    // Refused from the size the zip declares, before it is read.
    let detail = records[0]["errorDetail"].as_str().unwrap();
    assert!(detail.contains("declares"), "{detail}");
    assert_eq!(records[1]["error"], Value::Null);
}

#[tokio::test]
async fn a_long_body_is_cut_and_marked() {
    let harness = Harness::new().await;
    let message = Message::note("Long").with(BODY, P::Unicode("é".repeat(50)));
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", message.build())]),
    );
    let run = harness
        .run(&["export", "read", &path, "--max-body-chars", "10"])
        .await;
    let records = lines(&run);
    assert_eq!(records[0]["body"], "é".repeat(10));
    assert_eq!(records[0]["bodyTruncated"], true);
}

#[tokio::test]
async fn a_terminal_stdout_is_refused_before_anything_is_read() {
    let harness = Harness::new().await;
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", html_note().build())]),
    );
    let run = harness
        .run_with(&["export", "read", &path], |env, _| {
            env.stdout_is_terminal = true;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.stdout().is_empty());
    assert!(
        run.stderr().contains("does not write them to a terminal"),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("orders-api"));
}

#[tokio::test]
async fn json_gives_one_document_and_wrap_untrusted_marks_the_message() {
    let harness = Harness::new().await;
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", html_note().build())]),
    );
    let run = harness
        .run(&["export", "read", &path, "--json", "--wrap-untrusted"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    assert_eq!(document["count"], 1);
    let record = &document["results"][0];
    for key in ["subject", "body"] {
        let text = record[key].as_str().unwrap();
        assert!(text.starts_with("[UNTRUSTED:"), "{key}: {text}");
    }
    for key in ["from", "sender"] {
        assert!(
            record[key]["address"]
                .as_str()
                .unwrap()
                .starts_with("[UNTRUSTED:"),
            "{key}"
        );
    }
    assert!(document["untrustedNotice"].is_string());

    // JSON Lines: one marker for the run, the notice on stderr.
    let run = harness
        .run(&["export", "read", &path, "--wrap-untrusted"])
        .await;
    let records = lines(&run);
    assert!(records[0]["body"]
        .as_str()
        .unwrap()
        .starts_with("[UNTRUSTED:"));
    assert!(run.stderr().contains("SECURITY NOTICE"), "{}", run.stderr());
}

#[tokio::test]
async fn a_url_in_a_body_keeps_only_scheme_host_and_path() {
    let harness = Harness::new().await;
    // A plain query; one whose value is split from it by formatting; one
    // longer than the least conversion width; and words after a link.
    let long = "q".repeat(20_000);
    let html = format!(
        "<p>See https://portal.contoso.example/orders?token=abc123secret now</p>\
         <p>https://portal.contoso.example/b?ref=<b>boldsecret</b> done</p>\
         <p>https://portal.contoso.example/c?{long}</p>\
         <p>https://portal.contoso.example/d?x=1&nbsp;before&nbsp;Friday</p>"
    );
    let message = Message::note("Link").with(HTML, P::Binary(html.into_bytes()));
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", message.build())]),
    );
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let body = lines(&run)[0]["body"].as_str().unwrap().to_owned();
    for secret in ["abc123secret", "boldsecret", "qqqq"] {
        assert!(!body.contains(secret), "{secret}: {body}");
    }
    assert!(body.contains("portal.contoso.example/orders"), "{body}");
    assert!(body.contains("now") && body.contains("done"), "{body}");
    assert!(body.contains("before\u{a0}Friday"), "{body}");
}

#[tokio::test]
async fn a_body_that_is_one_url_or_struck_through_or_cut_loses_every_query() {
    let harness = Harness::new().await;
    let one = Message::note("One").with(
        HTML,
        P::Binary(b"<p>https://portal.contoso.example/a?downloadType=onlysecret</p>".to_vec()),
    );
    let struck = Message::note("Struck").with(
        HTML,
        P::Binary(b"<p><s>https://portal.contoso.example/a?ref=strucksecret</s> done</p>".to_vec()),
    );
    let tracking = "t".repeat(180);
    let cut = Message::note("Cut").with(
        HTML,
        P::Binary(
            format!("<p>See https://portal.contoso.example/a?{tracking} decision Friday</p>")
                .into_bytes(),
        ),
    );
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[
            ("Exchange/Items/a.msg", one.build()),
            ("Exchange/Items/b.msg", struck.build()),
            ("Exchange/Items/c.msg", cut.build()),
        ]),
    );
    let run = harness
        .run(&["export", "read", &path, "--max-body-chars", "100"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    for (record, secret) in records.iter().zip(["onlysecret", "strucksecret", "tttt"]) {
        let body = record["body"].as_str().unwrap();
        assert!(!body.contains(secret), "{secret}: {body}");
        assert!(body.contains("portal.contoso.example/a"), "{body}");
    }
    // The query is gone before the cap, so the words after it fit.
    assert!(records[2]["body"]
        .as_str()
        .unwrap()
        .ends_with("decision Friday"));
    assert_eq!(records[2]["bodyTruncated"], false);
}

#[tokio::test]
async fn a_text_body_that_is_one_url_is_redacted_once_and_stays_under_the_cap() {
    let harness = Harness::new().await;
    let url = "https://portal.contoso.example/a?downloadType=textsecret";
    let whole = Message::note("Whole").with(BODY, P::Unicode(url.into()));
    let cut = Message::note("Cut").with(BODY, P::Unicode(format!("Read ID:{url}")));
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[
            ("Exchange/Items/a.msg", whole.build()),
            ("Exchange/Items/b.msg", cut.build()),
        ]),
    );
    // 45 characters keep the first body whole and cut the second inside
    // its redacted URL.
    for json in [true, false] {
        let mut argv = vec!["export", "read", &path, "--max-body-chars", "45"];
        if json {
            argv.push("--json");
        }
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let records = if json {
            run.json()["results"].as_array().unwrap().clone()
        } else {
            lines(&run)
        };
        let first = records[0]["body"].as_str().unwrap();
        assert_eq!(first, "https://portal.contoso.example/a?REDACTED");
        let second = records[1]["body"].as_str().unwrap();
        assert_eq!(second, "Read ID:", "{second}");
        assert!(second.chars().count() <= 45);
    }
}

#[tokio::test]
async fn a_record_of_a_message_sent_on_behalf_keeps_from_and_sender_apart() {
    let harness = Harness::new().await;
    let message = html_note()
        .with(0x0042, P::Unicode("Robin Example".into()))
        .with(0x5D02, P::Unicode("robin@contoso.example".into()))
        .with(0x0C1A, P::Unicode("Dana Example".into()))
        .with(0x5D01, P::Unicode("dana@contoso.example".into()));
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", message.build())]),
    );
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let record = &lines(&run)[0];
    assert_eq!(record["from"]["address"], "robin@contoso.example");
    assert_eq!(record["sender"]["address"], "dana@contoso.example");
}

#[tokio::test]
async fn an_unknown_class_never_reaches_stderr_and_is_wrapped_in_the_record() {
    let harness = Harness::new().await;
    let mut message = html_note();
    message.props.0.retain(|(id, _)| *id != 0x001A);
    let message = message.with(
        0x001A,
        P::Unicode("IPM.Note.Custom-see-portal.contoso.example".into()),
    );
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", message.build())]),
    );
    let run = harness
        .run(&["export", "read", &path, "--wrap-untrusted"])
        .await;
    assert!(!run.stderr().contains("Custom"), "{}", run.stderr());
    assert!(run.stderr().contains("other: 1 read"), "{}", run.stderr());
    let records = lines(&run);
    assert!(records[0]["class"]
        .as_str()
        .unwrap()
        .starts_with("[UNTRUSTED:"));
}

#[tokio::test]
async fn json_with_wrap_untrusted_puts_its_one_notice_in_the_document() {
    let harness = Harness::new().await;
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        items_zip(&[("Exchange/Items/a.msg", html_note().build())]),
    );
    let run = harness
        .run(&["export", "read", &path, "--json", "--wrap-untrusted"])
        .await;
    assert!(
        !run.stderr().contains("SECURITY NOTICE"),
        "{}",
        run.stderr()
    );
    let document = run.json();
    let notice = document["untrustedNotice"].as_str().unwrap().to_owned();
    let subject = document["results"][0]["subject"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = subject
        .trim_start_matches("[UNTRUSTED:")
        .split(']')
        .next()
        .unwrap()
        .to_owned();
    assert!(notice.contains(&id), "{notice} / {subject}");
}

#[test]
fn a_resent_recipient_keeps_its_type() {
    let mut message = html_note();
    // MAPI_BCC with MAPI_SUBMITTED set, as on a resend.
    message
        .recipients
        .push(recipient("Lee Example", "lee@contoso.example", 0x8000_0003));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.bcc.len(), 1);
    assert_eq!(item.to.len(), 1);
}

#[test]
fn a_mac_roman_html_body_decodes() {
    let message = Message::note("Mac")
        .with(HTML, P::Binary(b"<p>caf\x8e</p>".to_vec()))
        .with(CODEPAGE, P::Long(10000));
    let item = parse_msg(&message.build()).unwrap();
    assert_eq!(item.body, Body::Html("café".into()));
}

#[tokio::test]
async fn an_entry_refused_for_its_compression_ratio_is_unreadable_not_too_large() {
    use std::io::Write;
    let harness = Harness::new().await;
    // 3 MiB of zeros deflates far beyond 1,000:1 and stays under the
    // default 64 MiB entry limit.
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer
            .start_file("Exchange/Items/bomb.msg", options)
            .unwrap();
        writer.write_all(&vec![0_u8; 3 << 20]).unwrap();
        writer.finish().unwrap();
    }
    let path = write_zip(&harness, "Items.1.001.export.zip", buffer.into_inner());
    let run = harness.run(&["export", "read", &path]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert_eq!(lines(&run)[0]["error"], "entryUnreadable");
}

/// `count` small notes named in zip order, every seventh from the fourth
/// not a container.
fn many_notes(count: usize) -> Vec<(String, Vec<u8>)> {
    let note = html_note().build();
    (0..count)
        .map(|n| {
            let bytes = if n % 7 == 3 {
                b"not a compound file".to_vec()
            } else {
                note.clone()
            };
            (format!("Exchange/Items/{n:032x}.msg"), bytes)
        })
        .collect()
}

fn zip_of(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let borrowed: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    items_zip(&borrowed)
}

/// Flow 12 of `docs/SPEC.md` section 8.5: the first item is slow and the
/// next 1,000 fast, and no more than `2 × jobs` items are ever admitted
/// and not yet written.
#[tokio::test]
async fn a_slow_first_item_stops_admission_at_twice_the_jobs() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let harness = Harness::new().await;
    let path = write_zip(
        &harness,
        "Items.1.001.export.zip",
        zip_of(&many_notes(1_001)),
    );
    let admitted = Arc::new(AtomicUsize::new(0));
    let written = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let read = Arc::new(AtomicUsize::new(0));
    let most_read = Arc::new(AtomicUsize::new(0));
    let while_slow = Arc::new(AtomicUsize::new(0));
    let others = Arc::new(AtomicUsize::new(0));
    let others_while_slow = Arc::new(AtomicUsize::new(0));
    let probe = ms_purview_cli::export::read::ReadProbe {
        admitted: Some({
            let (admitted, written, most) = (admitted.clone(), written.clone(), most.clone());
            Arc::new(move |_| {
                let now = admitted.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now - written.load(Ordering::SeqCst), Ordering::SeqCst);
            })
        }),
        read: Some({
            let (read, written, most_read) = (read.clone(), written.clone(), most_read.clone());
            Arc::new(move |_| {
                let now = read.fetch_add(1, Ordering::SeqCst) + 1;
                most_read.fetch_max(now - written.load(Ordering::SeqCst), Ordering::SeqCst);
            })
        }),
        parsing: Some({
            let (admitted, while_slow) = (admitted.clone(), while_slow.clone());
            let (others, others_while_slow) = (others.clone(), others_while_slow.clone());
            Arc::new(move |index| {
                if index != 0 {
                    others.fetch_add(1, Ordering::SeqCst);
                    return;
                }
                // Held until the window is full and the other worker has
                // parsed the items behind it, then a while longer, so that
                // an item admitted past the window would be seen.
                let deadline = Instant::now() + Duration::from_secs(10);
                while (admitted.load(Ordering::SeqCst) < 4 || others.load(Ordering::SeqCst) < 3)
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(200));
                while_slow.store(admitted.load(Ordering::SeqCst), Ordering::SeqCst);
                others_while_slow.store(others.load(Ordering::SeqCst), Ordering::SeqCst);
            })
        }),
        written: Some({
            let written = written.clone();
            Arc::new(move |_| {
                written.fetch_add(1, Ordering::SeqCst);
            })
        }),
        ..Default::default()
    };
    let run = harness
        .run_with(&["export", "read", &path, "--jobs", "2"], |env, _| {
            env.export_read_probe = probe;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert_eq!(while_slow.load(Ordering::SeqCst), 4);
    // The second worker parsed the three items behind the slow one.
    assert_eq!(others_while_slow.load(Ordering::SeqCst), 3);
    assert_eq!(most.load(Ordering::SeqCst), 4);
    // No item is read into memory before it holds its permit.
    assert_eq!(most_read.load(Ordering::SeqCst), 4);
    let records = lines(&run);
    assert_eq!(records.len(), 1_001);
    for (n, record) in records.iter().enumerate() {
        assert_eq!(record["entry"], format!("Exchange/Items/{n:032x}.msg"));
    }
    assert_eq!(written.load(Ordering::SeqCst), 1_001);
}

/// Output is the same, byte for byte, for every `--jobs`, over several
/// zips and with items that fail.
#[tokio::test]
async fn the_output_is_the_same_for_every_jobs_value() {
    let harness = Harness::new().await;
    let notes = many_notes(120);
    let mut skipped = notes[..40].to_vec();
    skipped.insert(5, ("Exchange/Items/".into(), Vec::new()));
    let first = write_zip(&harness, "Items.1.001.export.zip", zip_of(&skipped));
    let second = write_zip(&harness, "Items.1.002.export.zip", zip_of(&notes[40..]));
    let mut outputs = Vec::new();
    for jobs in ["1", "3", "8", "16"] {
        let run = harness
            .run(&["export", "read", &first, &second, "--jobs", jobs])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        outputs.push((run.stdout(), run.stderr()));
    }
    let records: Vec<Value> = outputs[0]
        .0
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 120);
    assert_eq!(records[40]["part"], "Items.1.002.export.zip");
    assert_eq!(records[3]["error"], "cfbInvalid");
    assert!(outputs[0].1.contains("1 empty folder not listed"));
    for output in &outputs[1..] {
        assert_eq!(output, &outputs[0]);
    }
}

#[tokio::test]
async fn a_panic_while_parsing_is_that_items_error_and_the_rest_are_read() {
    use std::sync::Arc;
    let harness = Harness::new().await;
    let path = write_zip(&harness, "Items.1.001.export.zip", zip_of(&many_notes(3)));
    let probe = ms_purview_cli::export::read::ReadProbe {
        parsing: Some(Arc::new(|index| {
            if index == 1 {
                panic!("a synthetic parser failure");
            }
        })),
        ..Default::default()
    };
    let run = harness
        .run_with(&["export", "read", &path], |env, _| {
            env.export_read_probe = probe;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["error"], Value::Null);
    assert_eq!(records[1]["error"], "cfbInvalid");
    assert_eq!(
        records[1]["entry"],
        format!("Exchange/Items/{:032x}.msg", 1)
    );
    assert!(records[1].get("subject").is_none());
    assert_eq!(records[2]["error"], Value::Null);
    assert!(!run.stderr().contains("synthetic"), "{}", run.stderr());
}

#[tokio::test]
async fn jobs_outside_one_to_sixteen_is_refused_before_any_zip_is_read() {
    let harness = Harness::new().await;
    let path = write_zip(&harness, "Items.1.001.export.zip", zip_of(&many_notes(1)));
    for jobs in ["0", "17", "543219", "-1", "", " ", "four"] {
        let run = harness
            .run(&["--json", "export", "read", &path, "--jobs", jobs])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{jobs:?}");
        let document: Value = serde_json::from_str(&run.stdout()).unwrap();
        assert_eq!(document["error"]["code"], "CommandFailed", "{jobs:?}");
        assert!(run.stderr().is_empty(), "{jobs:?}");
        // The value given is never repeated.
        if jobs.len() > 2 {
            assert!(!run.stdout().contains(jobs), "{jobs:?}");
        }
        if !jobs.trim().is_empty() {
            assert!(
                document["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("--jobs must be a whole number from 1 to 16"),
                "{jobs:?}"
            );
        }
    }
    let run = harness
        .run(&["export", "read", &path, "--jobs", "16"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
}

/// Every zip is opened before anything is written, so a later zip that
/// cannot be opened, or that is a report, leaves stdout empty and stderr to
/// the error alone.
#[tokio::test]
async fn a_later_zip_that_cannot_be_opened_fails_before_any_record() {
    let harness = Harness::new().await;
    let first = write_zip(&harness, "Items.1.001.export.zip", zip_of(&many_notes(30)));
    let missing = harness.root.path().join("Items.1.002.export.zip");
    let missing = missing.to_string_lossy().into_owned();
    let run = harness
        .run(&["export", "read", &first, &missing, "--jobs", "8"])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
    assert!(run.stdout().is_empty());
    assert!(
        run.stderr()
            .starts_with("Error: an items zip given cannot be read"),
        "{}",
        run.stderr()
    );
    let report = write_zip(
        &harness,
        "Reports-x.zip",
        items_zip(&[("Items_0_x.csv", b"Target path\n".to_vec())]),
    );
    let run = harness.run(&["export", "read", &first, &report]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
    assert!(run.stdout().is_empty());
    assert!(
        run.stderr().contains("holds report files"),
        "{}",
        run.stderr()
    );
}

/// The memory test of `docs/SPEC.md` section 8.7: 20,000 items of about
/// 300 KB over three items zips are read with a peak resident memory under
/// 300 MB. Ignored by default. Run it alone, as it measures the largest
/// child process of the whole test program:
/// `cargo test --release --test suite memory_stays_under -- --ignored`.
#[cfg(unix)]
#[test]
#[ignore]
fn memory_stays_under_300_mb_for_20000_items_of_300_kb() {
    use std::io::Write as _;
    let root = tempfile::tempdir().unwrap();
    let mut note = Message::note("Load").with(
        HTML,
        P::Binary(
            format!(
                "<html><body>{}</body></html>",
                "<p>Moving <b>orders-api</b> on Monday.</p>".repeat(50)
            )
            .into_bytes(),
        ),
    );
    let data: Vec<u8> = (0..300_000_u32).map(|n| (n * 7 % 251) as u8).collect();
    note.attachments.push(attachment("plan.bin", &data));
    let note = note.build();
    assert!(note.len() > 300_000);
    // One compressed entry, copied under each name without compressing
    // it again.
    let template = {
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("template.msg", options).unwrap();
        writer.write_all(&note).unwrap();
        writer.finish().unwrap();
        buffer.into_inner()
    };
    let mut template = zip::ZipArchive::new(std::io::Cursor::new(template)).unwrap();
    let mut zips = Vec::new();
    let mut n = 0_u32;
    for (part, count) in [(1, 6_667), (2, 6_667), (3, 6_666)] {
        let path = root.path().join(format!("Items.1.00{part}.export.zip"));
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for _ in 0..count {
            let entry = template.by_index_raw(0).unwrap();
            writer
                .raw_copy_file_rename(entry, format!("Exchange/Items/{n:032x}.msg"))
                .unwrap();
            n += 1;
        }
        writer.finish().unwrap();
        zips.push(path);
    }
    assert_eq!(n, 20_000);
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin!("purview"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("PURVIEW_") {
            command.env_remove(name);
        }
    }
    let run = command
        .args(["export", "read"])
        .args(&zips)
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
    // The largest resident set of any child waited for: this one.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) },
        0
    );
    let peak = usage.ru_maxrss as u64;
    // Bytes on macOS, kibibytes elsewhere.
    let peak = if cfg!(target_os = "macos") {
        peak
    } else {
        peak * 1024
    };
    eprintln!("peak resident memory: {} MB", peak / 1_000_000);
    assert!(peak < 300_000_000, "peak resident memory {peak} bytes");
}

/// A closed stdout ends the run with its error, whatever the threads were
/// doing, rather than hanging or panicking.
#[test]
fn a_closed_stdout_ends_the_run_with_its_error() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("Items.1.001.export.zip");
    // Far more than a pipe buffer, so that a write fails mid-run.
    std::fs::write(&path, zip_of(&many_notes(2_000))).unwrap();
    let (reader, pipe) = std::io::pipe().unwrap();
    drop(reader);
    let mut command = std::process::Command::new(assert_cmd::cargo::cargo_bin!("purview"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("PURVIEW_") {
            command.env_remove(name);
        }
    }
    let output = command
        .env("PURVIEW_CONFIG_DIR", root.path().join("purview"))
        .args(["export", "read", path.to_str().unwrap(), "--jobs", "8"])
        .stdout(pipe)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.starts_with("Error: could not write to standard output: "),
        "{stderr}"
    );
    assert!(!stderr.contains("export read:"), "{stderr}");
}

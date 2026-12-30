//! Teams transcripts (`docs/SPEC.md` section 4.13, PR 9.12): `export read`
//! gives each message of an HTML transcript, and `export index` lists the
//! file once. The HTML is written here in the form of Purview's template.

use crate::support;

use base64::Engine;
use serde_json::{json, Value};
use support::msggen::items_zip;
use support::*;

const PART: &str = "Items.1.001.export.zip";
const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Workload,Location ID,Target path,Status";
const ALEX: &str = "Alex Example &lt;alex@contoso.example&gt;";

fn entry(n: u32) -> String {
    format!("Exchange/Items/{n:032x}.html")
}

fn page(messages: &str) -> String {
    format!(
        "\u{feff}<html><head><style>.message__header {{ x: y }}</style><title></title></head>\
         <body dir=\"auto\">\r\n{messages}</body></html>"
    )
}

/// A message, its author and content as HTML.
fn message(author: &str, time: &str, content: &str, more: &str) -> String {
    format!(
        "<div id=\"1\" class=\"message message--chat\r\n  message--author\">\
         <h1 class=\"message__header\"><span class=\"message__author\">{author}</span>\
         <span class=\"message__date-item-wrapper\"><span class=\"message__date\">7/9/2026</span>\
         <span class=\"message__time\">{time}</span></span></h1>\
         <p class=\"message__recepient\">\r\n</p>\
         <div class=\"message__content\" dir=\"auto\">\
         <p class=\"message__content-paragraph\">{content}</p></div>{more}</div>\r\n"
    )
}

/// The metadata of a message: not JSON, since its quotes were decoded.
fn metadata(count: usize) -> String {
    let preview = json!({
        "Recipients": [{"Name": "Sam Example", "EmailAddress": "sam@contoso.example"}],
        "RecipientsCount": count,
    });
    let preview = json!(preview.to_string());
    format!(
        "<script type=\"application/json\"><![CDATA[{{\"Body\":\"<p class=\"x\">\",\
         \"RecipientsPreview\":{preview}}}]]></script>"
    )
}

const REACTIONS: &str = "<span><div class=\"message__reactions\"><div class=\"reaction\">\
    <span class=\"reaction__author\">Robin Example &lt;robin@contoso.example&gt;</span>\
    <span class=\"reaction__content\">+like</span><span class=\"reaction__date\">7/9/2026</span>\
    <span class=\"reaction__time\">8:09 AM</span></div></div></span>";
const FILE: &str = "<span>Attachment:</span><span>Plan.docx</span>\
    <p class=\"message__content-paragraph\"><span class=\"file__link\" id=\"f\">\
    https://contoso.example/Plan.docx?web=secret</span></p>";

fn card(value: &Value) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(value.to_string());
    format!("<uriobject type=\"SWIFT.1\"><swift b64=\"{encoded}\"></swift></uriobject>")
}

fn conversation() -> String {
    let first = message(
        ALEX,
        "8:07 AM",
        "Brindlewick &amp; <a href=\"https://contoso.example/tender\">more</a>",
        &(REACTIONS.to_owned() + &metadata(12)),
    );
    let edited = format!("Message edited: {ALEX}");
    let second = message(
        &edited,
        "12:30 PM",
        "Filed",
        &(FILE.to_owned() + &metadata(1)),
    );
    let shown = json!({"attachments": [{"content": {"body": [
        {"type": "TextBlock", "text": "Approve <now>"}]}}]});
    let third = message("Approvals", "1:00 PM", &card(&shown), "");
    page(&(first + &second + &third))
}

fn write(harness: &Harness, name: &str, entries: &[(&str, Vec<u8>)]) -> String {
    let path = harness.root.path().join(name);
    std::fs::write(&path, items_zip(entries)).unwrap();
    path.to_string_lossy().into_owned()
}

fn part(harness: &Harness, pages: &[String]) -> String {
    let names: Vec<String> = (1..).take(pages.len()).map(entry).collect();
    let entries: Vec<(&str, Vec<u8>)> = names
        .iter()
        .zip(pages)
        .map(|(name, page)| (name.as_str(), page.clone().into_bytes()))
        .collect();
    write(harness, PART, &entries)
}

fn report(harness: &Harness, files: u32) -> String {
    let rows: String = (1..=files)
        .map(|n| {
            format!(
                ",IMM{n},IPM.SkypeTeams.Message,2026-07-09 08:07:00Z,alex@contoso.example,\
                 Tender talk,General,Exchange,L1,{PART}\\Exchange\\Items\\{n:032x}.html,\
                 Successful\n"
            )
        })
        .collect();
    let items = format!("\u{feff}{HEADER}\n{rows}").into_bytes();
    let name = "Reports-case-search-StartDirectExport-export.zip";
    write(harness, name, &[("Items_0_2026-07-01.csv", items)])
}

fn lines(run: &Run) -> Vec<Value> {
    let lines = run.stdout();
    let lines = lines.lines();
    lines
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn each_message_of_a_transcript_is_a_record() {
    let harness = Harness::new().await;
    let zip = part(&harness, &[conversation()]);
    let report = report(&harness, 1);
    let run = harness
        .run(&["export", "read", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(
        stderr.contains("Teams transcripts: 3 messages in 1 file"),
        "{stderr}"
    );
    assert!(stderr.contains("joined to the report: 1;"), "{stderr}");
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    let first = &records[0];
    assert_eq!(first["kind"], "transcript");
    assert_eq!(first["entry"], entry(1));
    assert_eq!(
        (&first["position"], &first["messages"]),
        (&json!(1), &json!(3))
    );
    assert_eq!(first["joined"], true);
    assert_eq!(first["class"], "IPM.SkypeTeams.Message");
    assert_eq!(
        first["from"],
        json!({"name": "Alex Example", "address": "alex@contoso.example"})
    );
    assert_eq!(first["to"][0]["address"], "sam@contoso.example");
    assert_eq!(first["toCount"], 12);
    assert_eq!(first["sent"], "2026-07-09T08:07:00Z");
    assert_eq!(first["dateText"], "7/9/2026 8:07 AM");
    assert_eq!(first["body"], "Brindlewick & more");
    assert_eq!(first["messageLabel"], Value::Null);
    assert_eq!(
        first["reactions"],
        json!([{"name": "Robin Example", "address": "robin@contoso.example",
                "reaction": "+like", "dateText": "7/9/2026 8:09 AM"}])
    );
    let second = &records[1];
    assert_eq!(second["messageLabel"], "Message edited");
    assert_eq!(second["from"]["name"], "Alex Example");
    assert_eq!(second["sent"], "2026-07-09T12:30:00Z");
    assert_eq!(
        second["fileLinks"],
        json!([{"name": "Plan.docx", "url": "https://contoso.example/Plan.docx?REDACTED"}])
    );
    assert_eq!(second["error"], Value::Null, "{second}");
    assert_eq!(second["body"], "Filed");
    // A card is the content of a message from an app.
    assert_eq!(
        records[2]["from"],
        json!({"name": "Approvals", "address": null})
    );
    assert_eq!(records[2]["body"], "Approve <now>");

    let run = harness
        .run(&["export", "index", &zip, "--report", &report])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let records = lines(&run);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["kind"], "transcript");
    assert_eq!(records[0]["messages"], 3);
    assert_eq!(records[0]["fileNotUnderstood"], false);

    let run = harness
        .run(&["export", "read", &zip, "--wrap-untrusted"])
        .await;
    let first = &lines(&run)[0];
    for text in [
        &first["dateText"],
        &first["reactions"][0]["name"],
        &first["body"],
    ] {
        assert!(text.as_str().unwrap().contains("[UNTRUSTED:"), "{text}");
    }
}

#[tokio::test]
async fn the_messages_are_filtered_and_matched_one_by_one() {
    let harness = Harness::new().await;
    let picture = page(&message(ALEX, "2:00 PM", "<img src=\"x\">Look", ""));
    let zip = part(&harness, &[conversation(), picture]);
    let report = report(&harness, 2);
    let base = ["export", "read", &zip, "--report", &report];
    let run = harness
        .run(&[&base[..], &["--match", "tender", "--match", "robin"]].concat())
        .await;
    let records = lines(&run);
    // The title is the row's, which is the first message's.
    let fields = &records[0]["matchedFields"];
    for field in ["reactions", "body", "subject"] {
        assert!(
            fields.as_array().unwrap().contains(&json!(field)),
            "{fields}"
        );
    }
    let marks: Vec<&Value> = records.iter().map(|record| &record["localMatch"]).collect();
    // A file or a picture can hold what the text does not.
    assert_eq!(marks, ["matched", "unchecked", "notMatched", "matched"]);
    let run = harness
        .run(&[&base[..], &["--match", "nosuchword"]].concat())
        .await;
    assert_eq!(lines(&run)[3]["localMatch"], "unchecked");
    let run = harness
        .run(&[&base[..], &["--match", "plan.docx"]].concat())
        .await;
    assert_eq!(lines(&run)[1]["localMatch"], "matched");

    let run = harness
        .run(&[&base[..], &["--sender", "alex@contoso.example"]].concat())
        .await;
    let positions = |run: &Run| -> Vec<Value> {
        let records = lines(run);
        let positions = records.iter().map(|record| record["position"].clone());
        positions.collect()
    };
    // An app gives no address, so who sent the third is not known.
    assert_eq!(positions(&run), [json!(1), json!(2), json!(3), json!(1)]);
    // The title is the file's, so its messages are kept or left out together.
    for (pattern, count) in [("Tender", 4), ("General", 4), ("nosuchtitle", 0)] {
        let run = harness
            .run(&[&base[..], &["--subject-regex", pattern]].concat())
            .await;
        assert_eq!(lines(&run).len(), count, "{pattern}");
    }
    // Two messages with one row are not repeats.
    let run = harness
        .run(&[&base[..], &["--thread-dedup"]].concat())
        .await;
    assert_eq!(lines(&run).len(), 4);
    let one = entry(2);
    let run = harness.run(&[&base[..], &["--entry", &one]].concat()).await;
    assert_eq!(lines(&run).len(), 1);
    let whole = harness.run(&[&base[..], &["--jobs", "1"]].concat()).await;
    let many = harness.run(&[&base[..], &["--jobs", "8"]].concat()).await;
    assert_eq!(whole.stdout(), many.stdout());
}

/// A file that its row leaves out is not read, whatever is in it.
#[tokio::test]
async fn a_file_that_its_row_leaves_out_gives_no_error() {
    let harness = Harness::new().await;
    let odd = "<div class=\"message\"><h1 class=\"message__header\">Odd</h1>Text</div>";
    let mixed = page(&(message(ALEX, "8:07 AM", "Known", "") + odd + "Stray"));
    let zip = part(&harness, &[mixed]);
    let report = report(&harness, 1);
    let base = ["export", "read", &zip, "--report", &report];
    for (filter, count, code) in [
        (["--subject-regex", "nosuchtitle"], 0, 0),
        (["--class", "IPM.Note"], 0, 0),
        (["--workload", "SharePoint"], 0, 0),
        (["--subject-regex", "Tender"], 2, 4),
        // Who sent the one that cannot be read is not known.
        (["--sender", "sam@contoso.example"], 1, 4),
    ] {
        let run = harness.run(&[&base[..], &filter].concat()).await;
        assert_eq!(lines(&run).len(), count, "{filter:?}");
        assert_eq!(run.outcome.exit_code, code, "{filter:?}");
    }
}

/// Pictures in the file do not count towards what is read of it, and text is
/// never taken for one.
#[tokio::test]
async fn a_file_that_is_large_for_its_pictures_is_read() {
    let harness = Harness::new().await;
    let picture = "QUJD".repeat(3 * 1024 * 1024);
    let shown = format!("Before<img src=\"data:image/png;base64,{picture}\">After");
    let written = "&lt;img src=\"data:image/png;base64,QUJD\" \
                   <textarea><img src=\"data:image/png;base64,REVG\"></textarea>\
                   <img alt='src=\"data:image/png;base64,R0hJ\"' src=\"cid:x\">\
                   <img alt=a\u{a0}src=data:image/png;base64,SktM src=cid:x>\
                   <img alt=\u{a0}\"\"src=data:image/png;base64,TU5P src=cid:x>";
    let large =
        page(&(message(ALEX, "8:07 AM", &shown, "") + &message(ALEX, "8:08 AM", written, "")));
    let long = page(&message(
        ALEX,
        "8:07 AM",
        &"Text ".repeat(2 * 1024 * 1024),
        "",
    ));
    let zip = part(&harness, &[large, long]);
    let run = harness.run(&["export", "read", &zip]).await;
    let records = lines(&run);
    assert_eq!(records.len(), 3);
    let body = records[0]["body"].as_str().unwrap();
    assert!(body.contains("Before") && body.contains("After"), "{body}");
    let body = records[1]["body"].as_str().unwrap();
    for kept in [
        "base64,QUJD",
        "base64,REVG",
        "base64,R0hJ",
        "base64,SktM",
        "base64,TU5P",
    ] {
        assert!(body.contains(kept), "{kept}: {body}");
    }
    assert_eq!(records[2]["error"], "entryTooLarge");
    assert_eq!(run.outcome.exit_code, 4);
    let run = harness.run(&["export", "index", &zip]).await;
    let kinds: Vec<Value> = lines(&run).iter().map(|one| one["kind"].clone()).collect();
    assert_eq!(kinds, ["transcript", "notUnderstood"]);
}

/// What is not a transcript, or not all of one, is never passed over.
#[tokio::test]
async fn what_is_not_understood_makes_the_run_exit_4() {
    let harness = Harness::new().await;
    let known = message(ALEX, "8:07 AM", "Known", "");
    let odd = "<div class=\"message\"><h1 class=\"message__header\">Odd</h1>Text</div>";
    let shown = json!({"body": [{"type": "Image", "url": "https://contoso.example/x"},
        {"type": "Input.Text", "label": "Decision"}]});
    let swift = "<swift b64=\"bm90IGpzb24=\"></swift>";
    for (page, kinds, errors, code) in [
        (
            page("<p>message__header</p>"),
            "notUnderstood",
            0,
            "ContentNotUnderstood",
        ),
        (page(odd), "notUnderstood", 0, "ContentNotUnderstood"),
        (page(&(known.clone() + odd)), "transcript", 1, "ItemsFailed"),
        (
            page(&(known.clone() + "Stray")),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&(known.clone() + "<img src=x>")),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&(known.clone() + "<textarea>Aside</textarea>")),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        // A part of the template given twice.
        (
            page(&message(
                ALEX,
                "8:07 AM",
                "One</p></div><p class=\"message__recepient\">Sam Example</p><div><p>Two",
                "",
            )),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&message(
                ALEX,
                "8:07 AM",
                "One<div class=\"message__content\">Two</div>",
                "",
            )),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&message(
                ALEX,
                "8:07 AM",
                "<i class=\"message__cont&#101;nt\">Two</i>",
                "",
            )),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        // A link to a file inside another.
        (
            page(&message(
                ALEX,
                "8:07 AM",
                "One",
                "<p><span class=\"file__link\">https://contoso.example/a?x=1 \
                 <span class=\"file__link\">https://contoso.example/b</span></span></p>",
            )),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        // A comment that a browser ends sooner.
        (
            page(&(known.clone() + "<!--a---!>Shown<!--b-->")),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&(known.clone() + "<!--a--!>Shown<!--b-->")),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        // A card in the header, and recipients given twice.
        (
            page(&known.replace("</h1>", &(card(&shown) + "</h1>"))),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&message(
                "Alex",
                "8:07 AM",
                "Hello",
                &(metadata(3) + &metadata(3).replace("<script", "<script id=x")),
            )),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&(known.clone() + &card(&shown))),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            page(&message(ALEX, "8:07 AM", &format!("See {swift}"), "")),
            "transcript",
            0,
            "ContentNotUnderstood",
        ),
        (
            known.clone() + "<div class=\"message\">cut",
            "transcript",
            1,
            "ItemsFailed",
        ),
    ] {
        let zip = part(&harness, std::slice::from_ref(&page));
        let run = harness.run(&["export", "read", &zip]).await;
        assert_eq!(run.outcome.exit_code, 4, "{page}");
        assert!(run.stderr().contains(code), "{page}: {}", run.stderr());
        let records = lines(&run);
        assert!(
            records.iter().all(|record| record["kind"] == kinds),
            "{page}"
        );
        let failed = records
            .iter()
            .filter(|record| record["error"] == "transcriptUnreadable");
        assert_eq!(failed.count(), errors, "{page}");
        assert!(!run.stderr().contains("Known"), "{}", run.stderr());
        let whole = records[0]["fileNotUnderstood"] != true;
        assert!(
            !whole || code != "ContentNotUnderstood" || kinds != "transcript",
            "{page}"
        );
        if code == "ContentNotUnderstood" {
            let run = harness.run(&["export", "index", &zip]).await;
            assert_eq!(run.outcome.exit_code, 4, "{page}");
        }
    }
}

/// Words beside a part that is recognised stay in the body, a card is given
/// whole, and a filter never hides a message that could not be read.
#[tokio::test]
async fn nothing_beside_a_known_part_is_lost() {
    let harness = Harness::new().await;
    let shown = json!({"body": [{"type": "Image", "url": "https://contoso.example/x"},
        {"type": "Input.Text", "label": "Decision", "id": "form1"}]});
    let file = FILE.replace("</span></p>", "</span> Approved</p>");
    let reactions = REACTIONS.replace("</div></span>", "And one more</div></span>");
    let spaced = metadata(3).replace("\"RecipientsPreview\":", "\"RecipientsPreview\" : ");
    let first = message(
        "&#00000065;lex",
        "8:07 AM",
        &card(&shown),
        &(file + &reactions + &spaced),
    );
    let odd = "<div class=\"message\"><h1 class=\"message__header\">Odd</h1></div>";
    let zip = part(&harness, &[page(&(first + odd))]);
    let report = report(&harness, 1);
    let base = ["export", "read", &zip, "--report", &report];
    let run = harness
        .run(&[&base[..], &["--match", "nosuch"]].concat())
        .await;
    let record = &lines(&run)[0];
    let body = record["body"].as_str().unwrap();
    for text in ["Decision", "Approved", "And one more"] {
        assert!(body.contains(text), "{body}");
    }
    assert!(!body.contains("form1"), "{body}");
    assert_eq!(record["from"]["name"], "Alex");
    assert_eq!(record["toCount"], 3);
    assert_eq!(record["localMatch"], "unchecked");
    let run = harness
        .run(&[&base[..], &["--since", "2026-07-10"]].concat())
        .await;
    assert_eq!(run.outcome.exit_code, 4);
    let records = lines(&run);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["error"], "transcriptUnreadable");
}

/// Reading takes time in step with the file, whatever it holds.
#[tokio::test]
async fn hostile_transcripts_end() {
    let harness = Harness::new().await;
    let known = message(ALEX, "8:07 AM", "Known", "");
    let mut pages: Vec<String> = [
        "<textarea>",
        "<div class=\"message\">",
        "<span>",
        "</div>",
        "<a =\"",
        "<!--",
        "<script>",
        "<div class=\"message__header\">",
        "<swift b64=\"\">",
        "\"RecipientsPreview\":",
        "<i class=file__link>x</i>",
    ]
    .iter()
    .flat_map(|tag| {
        let many = tag.repeat(2_000_000 / tag.len());
        let inside = message(ALEX, "8:07 AM", &many, "");
        [page(&(known.clone() + &many)), page(&inside)]
    })
    .collect();
    // One long key of many values.
    let key = "a".repeat(1_000_000);
    let large = json!({ key: vec![0; 1_000_000] });
    pages.push(page(&message(ALEX, "8:07 AM", &card(&large), "")));
    let zip = part(&harness, &pages);
    let start = std::time::Instant::now();
    let run = harness.run(&["export", "read", &zip]).await;
    assert_eq!(run.outcome.exit_code, 4);
    assert!(lines(&run).len() >= pages.len());
    assert!(start.elapsed().as_secs() < 120, "{:?}", start.elapsed());
}

#[tokio::test]
async fn files_pictures_and_cards_leave_nothing_unsaid() {
    let harness = Harness::new().await;
    let link = |url: &str| format!("<span class=\"file__link\">{url}</span>");
    let spaced = "https://contoso.example/Shared Documents/Plan.docx?sig=canary-sig-0001";
    let files = format!(
        "<p>{}{}</p>",
        link(spaced),
        link("https://contoso.example/b")
    );
    let shown = json!({"body": [
        {"type": "TextBlock", "text": "https://contoso.example/contract", "maxLines": 2},
        {"type": "Input.Number", "label": "Amount", "value": 4200},
        {"type": "Action.OpenUrl", "title": "Open",
         "url": " HTTPS://contoso.example/Shared Documents/a?sig=canary-sig-0002"}]});
    let named = format!(
        "<span>Note{}</span><p>{}</p>",
        link(spaced),
        link("https://contoso.example/c")
    );
    let pages = [
        message(ALEX, "8:07 AM", "Two", &files),
        message(ALEX, "8:08 AM", "", &FILE.replace("8:07", "8:08")),
        message(ALEX, "8:09 AM", "<img src=\"x\">", ""),
        message(ALEX, "8:10 AM", &card(&shown), ""),
        message(ALEX, "8:11 AM", "Three", &named),
        message(ALEX, "8:12 AM", &format!("Four {}", link(spaced)), ""),
    ];
    let zip = part(&harness, &pages.map(|message| page(&message)));
    let run = harness
        .run(&["export", "read", &zip, "--match", "nosuchword"])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert!(!run.stdout().contains("canary-sig"), "{}", run.stdout());
    let records = lines(&run);
    let urls: Vec<&Value> = records[0]["fileLinks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| &file["url"])
        .collect();
    assert_eq!(
        urls,
        [
            "https://contoso.example/Shared Documents/Plan.docx?REDACTED",
            "https://contoso.example/b"
        ]
    );
    assert_eq!(records[0]["localMatch"], "unchecked");
    assert_eq!(records[1]["error"], "attachmentOnly", "{}", records[1]);
    assert_eq!(records[1]["hasPicture"], false);
    assert_eq!(records[2]["error"], "attachmentOnly", "{}", records[2]);
    assert_eq!(records[2]["hasPicture"], true);
    let body = records[3]["body"].as_str().unwrap();
    let words: Vec<&str> = body.split_whitespace().collect();
    assert_eq!(
        words,
        ["https://contoso.example/contract", "Amount", "4200", "Open"]
    );
}

#[tokio::test]
async fn an_author_without_an_address_is_not_filtered_away() {
    let harness = Harness::new().await;
    let named = |time| message("Alex Example", time, "Hello", "");
    let zip = part(&harness, &[page(&(named("8:07 AM") + &named("8:08 AM")))]);
    let report = report(&harness, 1);
    for (sender, count) in [("alex@contoso.example", 2), ("sam@contoso.example", 1)] {
        let run = harness
            .run(&[
                "export", "read", &zip, "--report", &report, "--sender", sender,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        // Who sent the second is not known.
        assert_eq!(lines(&run).len(), count, "{sender}");
    }
}

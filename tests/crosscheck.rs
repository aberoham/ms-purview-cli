//! Writes the synthetic items zip that the `msg-crosscheck` CI job reads
//! (`docs/SPEC.md` section 8.7): `msggen` items covering the body and
//! address cases, in one zip under `$PURVIEW_CROSSCHECK_DIR`. Ignored by
//! default; the job runs it with `--ignored`. Every value is synthetic.

mod support;

use std::path::PathBuf;

use support::msggen::{items_zip, recipient, Message, Value as P};

const HTML: u16 = 0x1013;
const BODY: u16 = 0x1000;
const RTF: u16 = 0x1009;
const CODEPAGE: u16 = 0x3FDE;
const CLASS: u16 = 0x001A;
const HEADERS: u16 = 0x007D;

/// Each item's entry name stem and its message.
fn items() -> Vec<(&'static str, Message)> {
    let html = |subject: &str, markup: &str| {
        Message::note(subject).with(HTML, P::Binary(markup.as_bytes().to_vec()))
    };
    let mut with_cc = html(
        "Orders API cut-over",
        "<html><body><p>Moving <b>orders-api</b> on Monday.</p></body></html>",
    );
    with_cc
        .recipients
        .push(recipient("Kim Example", "kim@fabrikam.example", 2));
    with_cc
        .recipients
        .push(recipient("Lee Example", "lee@contoso.example", 2));
    let teams = Message::note("").with(CLASS, P::Unicode("IPM.SkypeTeams.SystemMessage".into()));
    vec![
        ("html-with-cc", with_cc),
        (
            "text-only",
            Message::note("Plain status").with(BODY, P::Unicode("Line one\r\nLine two".into())),
        ),
        (
            "html-and-text",
            html("Both bodies", "<p>The <i>HTML</i> body wins.</p>")
                .with(BODY, P::Unicode("A different text body.".into())),
        ),
        (
            "cp1252",
            Message::note("Café")
                .with(HTML, P::Binary(b"<p>caf\xe9 \x805, \x9cuvre</p>".to_vec()))
                .with(CODEPAGE, P::Long(1252)),
        ),
        // A reply of one emoji: text, though no word.
        ("emoji-only", html("Re: Plan", "<p>\u{1F44D}</p>")),
        (
            "html-empty",
            html("Empty shell", "<html><body><p> </p></body></html>")
                .with(BODY, P::Unicode("Only the text body has words.".into())),
        ),
        (
            // No charset in the markup: only the code page says what it is.
            "cp1251",
            Message::note("Cyrillic")
                .with(HTML, P::Binary(b"<p>\xcf\xf0\xe8\xe2\xe5\xf2</p>".to_vec()))
                .with(CODEPAGE, P::Long(1251)),
        ),
        (
            "vml",
            html(
                "VML",
                "<html><head><style>v\\:* {behavior:url(#default#VML);}</style></head><body>\
                 <!--[if gte vml 1]><v:shapedefaults v:ext=\"edit\"/><![endif]-->\
                 <p>Real text</p></body></html>",
            ),
        ),
        (
            "on-behalf",
            html("For Robin", "<p>Sent for another mailbox.</p>")
                .with(
                    HEADERS,
                    P::Unicode(
                        "From: Robin Example <robin@contoso.example>\r\n\
                         Sender: Dana Example <dana@contoso.example>\r\n\
                         To: Sam Example <sam@contoso.example>\r\n\
                         Subject: For Robin\r\n\r\n"
                            .into(),
                    ),
                )
                .with(0x0042, P::Unicode("Robin Example".into()))
                .with(0x5D02, P::Unicode("robin@contoso.example".into()))
                .with(0x0C1A, P::Unicode("Dana Example".into()))
                .with(0x5D01, P::Unicode("dana@contoso.example".into())),
        ),
        ("8-bit", eight_bit()),
        (
            "rtf-plain",
            Message::note("Rich plain").with(
                RTF,
                P::Binary(uncompressed_rtf(
                    b"{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Arial;}}\\f0 Plain rich text.\\par}",
                )),
            ),
        ),
        ("teams-system", teams),
    ]
}

/// A message whose strings are all 8-bit in code page 1252, as an
/// older client writes them: a reader that decides from the other strings
/// that the file is Unicode would miss them.
fn eight_bit() -> Message {
    let mut message = Message::note("x");
    message
        .props
        .0
        .retain(|(_, value)| !matches!(value, P::Unicode(_)));
    for (id, text) in [
        (CLASS, &b"IPM.Note"[..]),
        (0x0037, b"Gr\xfc\xdfe aus K\xf6ln"),
        (0x0042, b"Alex Example"),
        (0x5D02, b"alex@contoso.example"),
        (0x0C1A, b"Alex Example"),
        (0x5D01, b"alex@contoso.example"),
        (BODY, b"Sch\xf6ne Gr\xfc\xdfe."),
    ] {
        message = message.with(id, P::String8(text.to_vec()));
    }
    message.recipients = vec![support::msggen::Props::default()
        .with(0x3001, P::String8(b"Sam Example".to_vec()))
        .with(0x39FE, P::String8(b"sam@contoso.example".to_vec()))
        .with(0x0C15, P::Long(1))];
    message.with(0x3FFD, P::Long(1252))
}

/// `rtf` as a compressed RTF stream of the uncompressed kind (MS-OXRTFCP
/// 2.1.3.1: `COMPTYPE` "MELA", the data stored as it is).
fn uncompressed_rtf(rtf: &[u8]) -> Vec<u8> {
    let mut stream = Vec::new();
    stream.extend_from_slice(&(rtf.len() as u32 + 12).to_le_bytes());
    stream.extend_from_slice(&(rtf.len() as u32).to_le_bytes());
    stream.extend_from_slice(b"MELA");
    stream.extend_from_slice(&[0; 4]);
    stream.extend_from_slice(rtf);
    stream
}

#[test]
#[ignore = "writes the msg-crosscheck CI fixture; run with --ignored"]
fn write_the_crosscheck_items_zip() {
    let dir = PathBuf::from(
        std::env::var_os("PURVIEW_CROSSCHECK_DIR").expect("set PURVIEW_CROSSCHECK_DIR"),
    );
    std::fs::create_dir_all(&dir).unwrap();
    let built: Vec<(String, Vec<u8>)> = items()
        .into_iter()
        .map(|(stem, message)| (format!("Exchange/Items/{stem}.msg"), message.build()))
        .collect();
    let entries: Vec<(&str, Vec<u8>)> = built
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.clone()))
        .collect();
    std::fs::write(dir.join("Items.1.001.zip"), items_zip(&entries)).unwrap();
}

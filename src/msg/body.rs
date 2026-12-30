//! Body selection (`docs/SPEC.md` section 4.11): the HTML body, decoded
//! with the item's code page, cleaned and converted to text; else the
//! plain-text body; else, for an item with neither, whose compressed RTF
//! body `rtf` reads, the reason there is no body.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use encoding_rs::Encoding;
use html2text::{Comment, Document, Element, Handle, RcDom};
use markup5ever::interface::{ElementFlags, NodeOrText, TreeSink};
use markup5ever::{local_name, ns, Attribute, QualName};
use regex::Regex;
use unicode_width::UnicodeWidthChar;

/// The least width the HTML is converted at. The width used is also more
/// than the HTML's length, so that no word, and so no URL, is ever broken
/// across lines: the URL redaction that runs on the text afterwards then
/// sees each URL whole. `html2text` 0.17 lays text out to the width given
/// and pads no line to it (`pad_block_width` is off, and raw mode draws no
/// table borders), so a large width costs nothing for short lines (Derived
/// from its source).
const TEXT_WIDTH: usize = 10_000;

/// The longest that HTML is parsed for; ordinary HTML of the largest size
/// read takes a second or two.
const MAX_PARSE: Duration = Duration::from_secs(30);

/// The HTML property as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Html {
    /// Binary, in the item's code page (Observed: every exported mail item).
    Bytes(Vec<u8>),
    /// A UTF-16 string property.
    Text(String),
}

/// The body an item gives.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Body {
    /// From `PidTagHtml`, as text.
    Html(String),
    /// From `PidTagHtml`, decoded but not converted (`--body html`).
    HtmlSource(String),
    /// Not read (`--body none`).
    NotRead,
    /// From `PidTagBody`.
    Text(String),
    /// From `PidTagRtfCompressed`, whose RTF was not made from HTML.
    Rtf(String),
    /// Only a `PidTagRtfCompressed` that cannot be read.
    RtfOnly,
    /// A Teams system message with no body (Observed: `extract-msg` fails on
    /// these too).
    UnsupportedClass,
    /// An HTML body that could not be converted, and no plain-text body.
    Unconvertible,
    /// An HTML or plain-text body that holds no text, and no attachment
    /// (Observed: a 136-byte HTML body in an export).
    Empty,
    /// No body text, and one or more attachments, which hold the content
    /// (Observed: Teams posts of an image or a file).
    AttachmentOnly,
    /// A Teams transcript's message with no text, but with a file's link or a
    /// picture.
    LinkOnly,
    /// No body property at all, and no attachment.
    #[default]
    Missing,
}

impl Body {
    /// `bodySource`: `html`, `text` or `rtf`, else `None`.
    pub fn source(&self) -> Option<&'static str> {
        match self {
            Self::Html(_) | Self::HtmlSource(_) => Some("html"),
            Self::Text(_) => Some("text"),
            Self::Rtf(_) => Some("rtf"),
            _ => None,
        }
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Html(text) | Self::HtmlSource(text) | Self::Text(text) | Self::Rtf(text) => {
                Some(text)
            }
            _ => None,
        }
    }

    /// `error` and `errorDetail` for an item without a body.
    pub fn error(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::RtfOnly => Some((
                "rtfOnly",
                "the text may be in the compressed RTF body, which could not be decoded",
            )),
            Self::AttachmentOnly => Some((
                "attachmentOnly",
                "no body text; the content is in the attachments, which 'purview export \
                 attachment' writes out",
            )),
            Self::LinkOnly => Some((
                "attachmentOnly",
                "no body text; the message holds a link to a file or a picture, which is not in \
                 this entry",
            )),
            Self::Empty => Some(("emptyBody", "the body holds no text")),
            Self::UnsupportedClass => {
                Some(("unsupportedClass", "a Teams system message with no body"))
            }
            Self::Missing => Some(("noBody", "the item has no body property")),
            Self::Unconvertible => Some(("bodyDecode", "the HTML body could not be converted")),
            Self::Html(_) | Self::HtmlSource(_) | Self::Text(_) | Self::Rtf(_) | Self::NotRead => {
                None
            }
        }
    }
}

/// The HTML body decoded: a binary value in `internet_codepage`, a string
/// as it is.
pub fn decode_html(html: Html, internet_codepage: Option<u32>) -> String {
    match html {
        Html::Bytes(bytes) => match Encoding::for_bom(&bytes) {
            Some((encoding, _)) => encoding.decode(&bytes).0.into_owned(),
            None => decode_codepage(&bytes, internet_codepage),
        },
        Html::Text(text) => text,
    }
}

/// Chooses the body: HTML converted to text, else plain text, else the
/// reason there is none. An HTML body that gives no text falls back to the
/// plain-text one.
pub fn select(
    html: Option<Html>,
    text: Option<String>,
    rtf: bool,
    internet_codepage: Option<u32>,
    class: Option<&str>,
    body_present: bool,
) -> Body {
    // A body property that exists but reads as nothing (an empty or NUL
    // string) is still a body: the item is `Empty`, not `Missing`.
    let had_body = body_present || html.is_some() || text.is_some();
    if let Some(html) = html {
        let source = decode_html(html, internet_codepage);
        match html_to_text(&source) {
            Some(converted) if !converted.trim().is_empty() => return Body::Html(converted),
            Some(_) => {}
            None => {
                // The plain-text body, when there is one, still serves.
                if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
                    return Body::Text(text.replace("\r\n", "\n"));
                }
                return Body::Unconvertible;
            }
        }
    }
    if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
        return Body::Text(text.replace("\r\n", "\n"));
    }
    if class.is_some_and(|class| {
        class
            .to_ascii_lowercase()
            .starts_with("ipm.skypeteams.systemmessage")
    }) {
        return Body::UnsupportedClass;
    }
    if rtf {
        return Body::RtfOnly;
    }
    if had_body {
        return Body::Empty;
    }
    Body::Missing
}

/// `bytes` in Windows code page `codepage` (default UTF-8), with invalid
/// sequences replaced. A code page this table does not know is read as
/// UTF-8. No byte-order mark is looked for: in most code pages its bytes are
/// letters.
pub fn decode_codepage(bytes: &[u8], codepage: Option<u32>) -> String {
    let dos = match codepage {
        Some(437) => CP437,
        Some(850) => CP850,
        _ => {
            let encoding = codepage.and_then(encoding_for);
            let encoding = encoding.unwrap_or(encoding_rs::UTF_8);
            let (text, _) = encoding.decode_without_bom_handling(bytes);
            return text.into_owned();
        }
    };
    let upper: Vec<char> = dos.chars().collect();
    let decoded = bytes.iter().map(|&byte| match byte.checked_sub(0x80) {
        Some(at) => upper[usize::from(at)],
        None => char::from(byte),
    });
    decoded.collect()
}

/// The upper half of code page 437, which `encoding_rs` does not have.
const CP437: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜ¢£¥₧ƒáíóúñÑªº¿⌐¬½¼¡«»░▒▓│┤╡╢╖╕╣║╗╝╜╛┐└┴┬├─┼╞╟╚╔╩╦╠═╬╧╨╤╥╙╘╒╓╫╪┘┌█▄▌▐▀αßΓπΣσµτΦΘΩδ∞φε∩≡±≥≤⌠⌡÷≈°∙·√ⁿ²■\u{a0}";
/// The upper half of code page 850, which `encoding_rs` does not have.
const CP850: &str = "ÇüéâäàåçêëèïîìÄÅÉæÆôöòûùÿÖÜø£Ø×ƒáíóúñÑªº¿®¬½¼¡«»░▒▓│┤ÁÂÀ©╣║╗╝¢¥┐└┴┬├─┼ãÃ╚╔╩╦╠═╬¤ðÐÊËÈıÍÎÏ┘┌█▄¦Ì▀ÓßÔÒõÕµþÞÚÛÙýÝ¯´\u{ad}±‗¾¶§÷¸°¨·¹³²■\u{a0}";

/// The `encoding_rs` encoding of a Windows code page identifier
/// (Docs: Microsoft's code page identifiers).
fn encoding_for(codepage: u32) -> Option<&'static Encoding> {
    let label = match codepage {
        65001 => "utf-8",
        10000 => "macintosh",
        10007 => "x-mac-cyrillic",
        1200 => "utf-16le",
        1201 => "utf-16be",
        20127 | 1252 | 28591 => "windows-1252",
        1250 => "windows-1250",
        1251 => "windows-1251",
        1253 => "windows-1253",
        1254 => "windows-1254",
        1255 => "windows-1255",
        1256 => "windows-1256",
        1257 => "windows-1257",
        1258 => "windows-1258",
        874 => "windows-874",
        866 => "ibm866",
        932 => "shift_jis",
        936 => "gbk",
        949 => "euc-kr",
        950 => "big5",
        20866 => "koi8-r",
        21866 => "koi8-u",
        50220..=50222 => "iso-2022-jp",
        51932 => "euc-jp",
        54936 => "gb18030",
        28592 => "iso-8859-2",
        28593 => "iso-8859-3",
        28594 => "iso-8859-4",
        28595 => "iso-8859-5",
        28596 => "iso-8859-6",
        28597 => "iso-8859-7",
        28598 => "iso-8859-8",
        28599 => "windows-1254",
        28603 => "iso-8859-13",
        28605 => "iso-8859-15",
        _ => return None,
    };
    Encoding::for_label(label.as_bytes())
}

/// Elements removed with their content before conversion: `<head>`,
/// `<style>` and `<script>`. Office's conditional comments need nothing:
/// a hidden one (`<!--[if mso]>…<![endif]-->`) is one HTML comment, which
/// the parser drops, and the markers of a downlevel-revealed one
/// (`<!--[if !mso]><!-->`, `<![if …]>`) are comments around text that is
/// kept.
fn without_hidden(html: &str) -> Cow<'_, str> {
    static START: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)<(head|style|script)(?:\s[^>]*)?>").expect("a valid pattern")
    });
    static ENDS: LazyLock<[(&str, Regex); 3]> = LazyLock::new(|| {
        ["head", "style", "script"].map(|name| {
            let end = Regex::new(&format!(r"(?i)</{name}\s*>")).expect("a valid pattern");
            (name, end)
        })
    });
    // Those that no end tag follows any more, which are not looked for again.
    let mut unended = [false; 3];
    let mut shown = String::new();
    let (mut from, mut at) = (0, 0);
    while let Some(start) = START.captures_at(html, at) {
        let whole = start.get(0).map_or(at..at, |tag| tag.range());
        at = whole.end;
        let named = |(name, _): &(&str, Regex)| start[1].eq_ignore_ascii_case(name);
        let Some(kind) = ENDS.iter().position(named).filter(|kind| !unended[*kind]) else {
            continue;
        };
        match ENDS[kind].1.find_at(html, at) {
            Some(end) => {
                shown.push_str(&html[from..whole.start]);
                (from, at) = (end.end(), end.end());
            }
            None => unended[kind] = true,
        }
    }
    if from == 0 {
        return html.into();
    }
    shown.push_str(&html[from..]);
    shown.into()
}

/// Style rules for VML and Office namespaces that naive tag stripping
/// leaves behind as text: rules that set `behavior` (Observed for `v\:*`;
/// Assumption for the others, which share its origin). Ordinary CSS, such
/// as a `.shape` rule quoted in a message, is kept.
static VML_STYLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:[vowx]\\:\*|\.shape)\s*\{\s*behavior\s*:[^}]*\}").expect("a valid pattern")
});

/// A comment, as a browser ends one (Docs: the HTML standard, "comment
/// state"): `--!>` does too, and `<!-->` is whole.
const COMMENT: &str = r"<!--(?:-?>|.*?(?:--!?>|\z))";

/// A horizontal rule, which `html2text` 0.17 drops; it is kept as `---`.
static HR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<hr\b[^>]*>").expect("a valid pattern"));

/// The HTML as plain text: cleaned, converted with no markers and no
/// link footnotes, then with VML leftovers and trailing spaces removed.
/// `None` when it cannot be converted, including a panic in the converter.
/// The targets of the links in `html`: each `href` attribute's value
/// outside comments, in the order the markup gives them, with character
/// references (`&#101;`, `&amp;`) and percent escapes decoded, so that
/// `/r&#101;newal` reads as `/renewal`. The text `html_to_text` makes never
/// shows them, so local matching reads them here; they are never output.
pub fn link_targets(html: &str) -> Vec<String> {
    static COMMENTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("(?s){COMMENT}")).expect("a valid pattern"));
    static HREF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)[\s"'/]href\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'>]+))"#)
            .expect("a valid pattern")
    });
    let html = COMMENTS.replace_all(html, " ");
    HREF.captures_iter(&html)
        .filter_map(|captures| {
            captures
                .get(1)
                .or_else(|| captures.get(2))
                .or_else(|| captures.get(3))
        })
        .map(|target| percent_decoded(&references_decoded(target.as_str())))
        .filter(|target| !target.trim().is_empty())
        .collect()
}

/// `text` with its character references decoded as HTML decodes them in
/// an attribute: numeric ones, and every named one in HTML's table, with or
/// without its `;` where HTML allows that. In an attribute, a reference
/// without its `;` that `=` or a letter or digit follows is left as it is,
/// so `?a=1&amp=2` and `&quota=5` keep their names. Anything else is kept.
fn references_decoded(text: &str) -> String {
    use markup5ever::data::NAMED_ENTITIES;
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)&(?:#x0*([0-9a-f]{1,6});?|#0*([0-9]{1,7});?|([a-z][a-z0-9]{0,31};?))")
            .expect("a valid pattern")
    });
    REFERENCE
        .replace_all(text, |captures: &regex::Captures<'_>| {
            let code = captures
                .get(1)
                .and_then(|hex| u32::from_str_radix(hex.as_str(), 16).ok())
                .or_else(|| captures.get(2).and_then(|dec| dec.as_str().parse().ok()));
            if let Some(code) = code {
                return char::from_u32(code).unwrap_or(' ').to_string();
            }
            let name = captures.get(3).map_or("", |name| name.as_str());
            let end = captures.get(0).map_or(0, |whole| whole.end());
            let followed = text[end..]
                .chars()
                .next()
                .is_some_and(|next| next == '=' || next.is_ascii_alphanumeric());
            if !name.ends_with(';') && followed {
                return captures[0].to_owned();
            }
            match NAMED_ENTITIES.get(name) {
                Some(&(first, second)) if first != 0 => [first, second]
                    .into_iter()
                    .filter(|code| *code != 0)
                    .filter_map(char::from_u32)
                    .collect(),
                _ => captures[0].to_owned(),
            }
        })
        .into_owned()
}

/// `text` with each `%XX` escape decoded, read as UTF-8 with any byte that
/// is not replaced.
pub(super) fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |byte: u8| (byte as char).to_digit(16);
        match (bytes[at], bytes.get(at + 1), bytes.get(at + 2)) {
            (b'%', Some(&high), Some(&low)) if hex(high).is_some() && hex(low).is_some() => {
                out.push((hex(high).unwrap_or(0) * 16 + hex(low).unwrap_or(0)) as u8);
                at += 3;
            }
            (byte, _, _) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// What a tag has after its name. A `>` in a quoted value does not end the tag.
const ATTRIBUTES: &str = r#"(?:=\s*(?:"[^"]*"|'[^']*')|[^>])*"#;

/// Whether HTML shows no text, or none that can be read, so that a body in
/// another form is read.
pub(crate) fn shows_nothing(html: &str) -> bool {
    html_to_text(html).is_none_or(|text| text.is_empty())
}

/// The text between the tags of `html`, with nothing in their place.
pub(crate) fn plain_text(html: &str) -> String {
    static MARKUP: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = format!(r"(?s){COMMENT}|</?[A-Za-z!]{ATTRIBUTES}>");
        Regex::new(&pattern).expect("a valid pattern")
    });
    references_decoded(&MARKUP.replace_all(html, ""))
}

/// `html` with what its parser would do again for each element taken out:
/// every tag that is left open costs a step at each end tag after it, and
/// every formatting tag left open is opened again in each paragraph. `None`
/// with more tags open at once than any message has.
pub(crate) fn without_open_tags(html: &str) -> Option<Cow<'_, str>> {
    const MAX_OPEN: usize = 8192;
    const MAX_FORMATS: usize = 64;
    static TAG: LazyLock<Regex> = LazyLock::new(|| {
        let pattern = format!(
            r"(?si){COMMENT}|<textarea\b.*?(?:</textarea|\z)|<(/?)([A-Za-z][^\s/>]*){ATTRIBUTES}>"
        );
        Regex::new(&pattern).expect("a valid pattern")
    });
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| {
        let names = "b|big|code|em|font|i|nobr|s|small|strike|strong|tt|u";
        Regex::new(&format!(r"(?i)</?(?:{names})(?:[\s/]{ATTRIBUTES})?>")).expect("a valid pattern")
    });
    // The elements with no end tag, or whose end is often left out: another
    // of the kind ends them.
    const ENDED: &[&str] = &[
        "area", "base", "br", "caption", "col", "colgroup", "dd", "dt", "embed", "hr", "img",
        "input", "li", "link", "meta", "option", "p", "param", "source", "tbody", "td", "tfoot",
        "th", "thead", "tr", "track", "wbr",
    ];
    const FORMATS: &[&str] = &[
        "b", "big", "code", "em", "font", "i", "nobr", "s", "small", "strike", "strong", "tt", "u",
    ];
    let mut open: HashMap<String, usize> = HashMap::new();
    let (mut all, mut formats, mut most_formats) = (0_usize, 0_usize, 0_usize);
    const CELLS: &[&str] = &["table", "td", "th", "tr"];
    for tag in TAG.captures_iter(html) {
        let Some(name) = tag.get(2) else { continue };
        let name = name.as_str().to_ascii_lowercase();
        let format = usize::from(FORMATS.contains(&&*name));
        // What is left open in a cell ends with it. Formatting is counted on,
        // since it is opened again after.
        if CELLS.contains(&&*name) {
            open.retain(|name, _| FORMATS.contains(&&**name));
            all = 0;
        }
        // One that ends itself does so in a drawing, and as Office writes
        // it; where it does not, `Timed` bounds what it costs.
        if ENDED.contains(&&*name) || tag[0].ends_with("/>") && format == 0 {
            continue;
        }
        if tag[1].is_empty() {
            *open.entry(name).or_default() += 1;
            all += 1 - format;
            formats += format;
            most_formats = most_formats.max(formats);
            if all > MAX_OPEN {
                return None;
            }
        } else if let Some(count) = open.get_mut(&name).filter(|count| **count > 0) {
            *count -= 1;
            all -= 1 - format;
            formats -= format;
        }
    }
    Some(match most_formats > MAX_FORMATS {
        true => FORMAT.replace_all(html, ""),
        false => html.into(),
    })
}

/// HTML as its parser reads it, up to a time: whatever a sender writes to
/// make each tag cost more than the one before, reading it ends.
struct Timed<'a> {
    html: &'a [u8],
    until: Instant,
}

impl std::io::Read for Timed<'_> {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        if !self.html.is_empty() && Instant::now() > self.until {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.html.read(into)
    }
}

fn element_name(node: &Handle) -> &str {
    match &node.data {
        Element { name, .. } => &name.local,
        _ => "",
    }
}

/// The tables of a page that the converter would need too much memory for:
/// it keeps a width for each column in every row.
fn wide_tables(page: &RcDom) -> HashSet<*const u8> {
    /// The widths kept for all the tables of a page.
    const MAX_WIDTHS: usize = 4 << 20;
    #[derive(Default)]
    struct Table {
        rows: usize,
        most_cells: usize,
        /// The most rows a cell spans: the converter adds what is missing.
        most_spanned: usize,
        /// Cells that span others, each of which can add columns.
        spans: usize,
    }
    let mut tables: Vec<(*const u8, Table)> = Vec::new();
    let mut nodes = vec![(page.document.clone(), None)];
    while let Some((node, mut table)) = nodes.pop() {
        match element_name(&node) {
            "table" => {
                table = Some(tables.len());
                tables.push((address(&node), Table::default()));
            }
            "tr" => {
                if let Some((_, table)) = table.and_then(|table: usize| tables.get_mut(table)) {
                    table.rows += 1;
                    table.most_cells = table.most_cells.max(node.children.borrow().len());
                }
            }
            "td" | "th" => {
                if let (Some(table), Element { attrs, .. }) = (table, &node.data) {
                    let spans = |name: &str| name == "colspan" || name == "rowspan";
                    let attrs = attrs.borrow();
                    let rows = attrs.iter().find(|attr| &*attr.name.local == "rowspan");
                    let rows = rows.and_then(|attr| attr.value.trim().parse().ok());
                    let spans = attrs.iter().any(|attr| spans(&attr.name.local));
                    let table = &mut tables[table].1;
                    table.spans += usize::from(spans);
                    table.most_spanned = table.most_spanned.max(rows.unwrap_or(0));
                }
            }
            _ => {}
        }
        nodes.extend(
            node.children
                .borrow()
                .iter()
                .map(|node| (node.clone(), table)),
        );
    }
    let mut widths = 0_usize;
    let mut wide = |table: &Table| {
        let columns = table.most_cells + 2 * table.spans;
        let needed = table.rows.saturating_add(table.most_spanned);
        let needed = widths.saturating_add(needed.saturating_mul(columns));
        let fits = needed <= MAX_WIDTHS;
        widths = if fits { needed } else { widths };
        !fits
    };
    let tables = tables.into_iter().filter(|(_, table)| wide(table));
    tables.map(|(address, _)| address).collect()
}

fn address(node: &Handle) -> *const u8 {
    std::rc::Rc::as_ptr(node).cast()
}

fn block(page: &RcDom, name: markup5ever::LocalName, children: Vec<Handle>) -> Handle {
    let name = QualName::new(None, ns!(html), name);
    let block = page.create_element(name, Vec::new(), ElementFlags::default());
    block.children.replace(children);
    block
}

/// Moves what the converter would drop with its text to where it is shown:
/// a table's caption goes before the table and its footer into its body, and
/// what a numbered or definition list holds outside its items goes into the
/// item before, or the first one.
fn keep_all_text(page: &RcDom, node: &mut Handle) {
    let items: &[&str] = match element_name(node) {
        "ol" => &["li"],
        "dl" => &["dt", "dd"],
        "table" => {
            let parts = node.children.take();
            let named = |name| move |part: &Handle| element_name(part) == name;
            let (captions, mut parts): (Vec<_>, Vec<_>) =
                parts.into_iter().partition(named("caption"));
            for part in parts.iter_mut().filter(|part| named("tfoot")(part)) {
                *part = block(page, local_name!("tbody"), part.children.take());
            }
            node.children.replace(parts);
            if !captions.is_empty() {
                let captions = captions.iter().map(|caption| caption.children.take());
                let mut shown: Vec<_> = captions
                    .map(|caption| block(page, local_name!("div"), caption))
                    .collect();
                shown.push(node.clone());
                *node = block(page, local_name!("div"), shown);
            }
            return;
        }
        _ => return,
    };
    let is_item = |child: &Handle| items.contains(&element_name(child));
    let children = node.children.take();
    if !children.iter().any(is_item) {
        *node = block(page, local_name!("div"), children);
        return;
    }
    let mut kept: Vec<Handle> = Vec::new();
    let mut loose = Vec::new();
    for child in children {
        if !is_item(&child) {
            loose.push(child);
            continue;
        }
        let between = std::mem::take(&mut loose);
        if !between.is_empty() {
            let between = block(page, local_name!("div"), between);
            match kept.last() {
                Some(item) => item.children.borrow_mut().push(between),
                None => child.children.borrow_mut().insert(0, between),
            }
        }
        kept.push(child);
    }
    if let (Some(item), false) = (kept.last(), loose.is_empty()) {
        let after = block(page, local_name!("div"), loose);
        item.children.borrow_mut().push(after);
    }
    node.children.replace(kept);
}

/// Most line breaks in a row, with nothing shown between them, that a page
/// keeps. The converter looks past those that a block starts with again for
/// each block in it.
const MAX_BLANK: usize = 100;

/// Most of what shows as nothing, but is no plain line break, that a page keeps
/// in a row: lines of a non-breaking space, and what a link can go to.
const MAX_FAINT: usize = 1_000;

/// A character that the converter leaves out, but not what holds it.
const UNSEEN: &str = "\u{200b}";

/// What a page has had since the last text that shows.
#[derive(Default)]
struct Since {
    /// Line breaks, since the last non-breaking space too.
    blank: usize,
    breaks: usize,
    /// Elements that a link can go to.
    targets: usize,
    /// The element whose content is looked at, and the one that a space was
    /// put in last for the breaks taken out of it.
    parent: usize,
    apart: usize,
}

impl Since {
    fn line_break(&mut self) {
        self.blank += 1;
        self.breaks += 1;
    }

    /// What to put for a line break that is taken out: one space for all of an
    /// element, since a link that shows nothing goes with the space in it.
    fn separator(&mut self) -> &'static str {
        let apart = std::mem::replace(&mut self.apart, self.parent);
        if apart == self.parent {
            ""
        } else {
            " "
        }
    }

    /// A character that takes no room is not one that shows, since the
    /// converter leaves some of them out. It leaves out some non-breaking
    /// spaces too, so those keep only so many lines.
    fn character(&mut self, c: char) {
        if c == '\u{a0}' && self.breaks <= MAX_FAINT {
            self.blank = 0;
        } else if !c.is_whitespace() && c.width().is_some_and(|width| width > 0) {
            *self = Self {
                parent: self.parent,
                ..Self::default()
            };
        }
    }
}

/// `text` with a space for each run of line breaks that comes after
/// `MAX_BLANK` others, those `since` text that shows included; `None` when it
/// keeps them all. They are line breaks of the page only `as_written`, in a
/// `pre`.
fn fewer_breaks(text: &str, as_written: bool, since: &mut Since) -> Option<String> {
    let mut kept = String::new();
    // What is copied to `kept` ends here.
    let mut copied = 0;
    for (at, c) in text.char_indices() {
        if c == '\n' && as_written {
            since.line_break();
            if since.blank > MAX_BLANK {
                kept.push_str(&text[copied..at]);
                kept.push_str(since.separator());
                copied = at + 1;
            }
        } else {
            since.character(c);
        }
    }
    kept.push_str(&text[copied..]);
    (copied > 0).then_some(kept)
}

/// The text of a text node, whose type `html2text` keeps to itself: `None` for
/// an element, a comment or the page.
fn node_text(page: &RcDom, node: &Handle) -> Option<String> {
    if matches!(&node.data, Element { .. } | Comment { .. } | Document) {
        return None;
    }
    // Text in a style is written as it is. Elsewhere the serialiser looks at
    // the rest of the text again for each character that it could escape.
    let style = block(page, local_name!("style"), vec![node.clone()]);
    let mut text = Vec::new();
    let _ = style.serialize(&mut text);
    let text = String::from_utf8_lossy(&text);
    let text = text.strip_prefix("<style>")?.strip_suffix("</style>")?;
    Some(text.to_owned())
}

/// A text node, or an element that shows nothing for no text.
fn text_node(page: &RcDom, text: &str) -> Handle {
    let holder = block(page, local_name!("span"), Vec::new());
    page.append(&holder, NodeOrText::AppendText(text.into()));
    let text = holder.children.borrow().first().cloned();
    text.unwrap_or(holder)
}

/// Bounds the text that the converter writes for an image, in place of what it
/// holds: its `alt`, if it has a `src`.
fn bound_image(image: &Handle, as_written: bool, since: &mut Since) {
    let Element { attrs, .. } = &image.data else {
        return;
    };
    let mut attrs = attrs.borrow_mut();
    let given = |name: &str| {
        let mut named = attrs.iter().enumerate();
        named.find(|(_, attr)| &*attr.name.local == name && !attr.value.is_empty())
    };
    let alt = given("src").and(given("alt")).map(|(at, _)| at);
    if let Some(alt) = alt.map(|at| &mut attrs[at]) {
        if let Some(fewer) = fewer_breaks(&alt.value, as_written, since) {
            alt.value = fewer.as_str().into();
        }
    }
}

/// Bounds the text that the converter writes for an inline drawing: the last
/// of the titles that it starts with.
fn bound_drawing(page: &RcDom, drawing: &Handle, as_written: bool, since: &mut Since) {
    let children = drawing.children.borrow();
    let elements = children
        .iter()
        .filter(|child| !element_name(child).is_empty());
    let Some(title) = elements
        .take_while(|child| element_name(child) == "title")
        .last()
    else {
        return;
    };
    let text: String = title
        .children
        .borrow()
        .iter()
        .filter_map(|child| node_text(page, child))
        .collect();
    if let Some(fewer) = fewer_breaks(&text, as_written, since) {
        title.children.replace(vec![text_node(page, &fewer)]);
    }
}

/// Bounds what the converter looks at again for each block after it: makes a
/// space of the line breaks of a page past `MAX_BLANK` in a row, and takes away
/// what a link can go to past `MAX_FAINT`. It changes nothing else.
fn bound_blank_lines(page: &RcDom) {
    /// What the converter passes over with all it holds.
    const HIDDEN: [&str; 6] = ["head", "hr", "link", "meta", "script", "style"];
    /// What the converter never drops a line break in.
    const PLAIN: [&str; 16] = [
        "b", "big", "center", "code", "del", "div", "em", "font", "i", "ins", "p", "s", "small",
        "span", "strong", "u",
    ];
    let mut since = Since::default();
    // Whether each item of a list has a line yet.
    let mut lines: Vec<bool> = Vec::new();
    // Each with its parent and its index there, last first, to be seen in the
    // page's order, with the item of a list that its first line is the first
    // of, and whether it is in a `pre`.
    let mut nodes = vec![(page.document.clone(), None, None, false)];
    while let Some((node, parent, mut item, mut as_written)) = nodes.pop() {
        since.parent = parent
            .as_ref()
            .map_or(0, |(parent, _)| address(parent) as usize);
        if let Some(text) = node_text(page, &node) {
            let fewer = fewer_breaks(&text, as_written, &mut since);
            let fewer = fewer.map(|text| text_node(page, &text));
            if let (Some((parent, at)), Some(fewer)) = (parent, fewer) {
                let parent: Handle = parent;
                parent.children.borrow_mut()[at] = fewer;
            }
            continue;
        }
        if let Element { name, attrs, .. } = &node.data {
            let target = |attr: &Attribute| ["id", "name"].contains(&&*attr.name.local);
            since.targets += usize::from(attrs.borrow().iter().any(target));
            // Line breaks are bounded as such.
            if since.targets > MAX_FAINT && &*name.local != "br" {
                attrs.borrow_mut().retain(|attr| !target(attr));
                if node.children.borrow().is_empty() {
                    node.children.replace(vec![text_node(page, UNSEEN)]);
                }
            }
            let html = name.ns == ns!(html);
            match &*name.local {
                hidden if html && HIDDEN.contains(&hidden) => continue,
                "img" if html => {
                    bound_image(&node, as_written, &mut since);
                    continue;
                }
                "svg" if name.ns == ns!(svg) => {
                    bound_drawing(page, &node, as_written, &mut since);
                    continue;
                }
                "br" if html => {
                    let line = item.and_then(|item: usize| lines.get_mut(item));
                    let first = line.is_some_and(|line| !std::mem::replace(line, true));
                    // The item's mark or number is on its first line.
                    since.blank = if first { 0 } else { since.blank };
                    since.line_break();
                    if let (Some((parent, at)), true) = (&parent, since.blank > MAX_BLANK) {
                        let parent: &Handle = parent;
                        let gone = text_node(page, since.separator());
                        parent.children.borrow_mut()[*at] = gone;
                    }
                    continue;
                }
                "li" => {
                    let list = parent.as_ref().map(|(parent, _)| element_name(parent));
                    item = matches!(list, Some("ol" | "ul")).then_some(lines.len());
                    lines.extend(item.map(|_| false));
                    as_written &= item.is_none();
                }
                plain if html && PLAIN.contains(&plain) => {}
                other => {
                    item = None;
                    as_written = match other {
                        "pre" => true,
                        // Laid out apart, where line breaks are as elsewhere.
                        "blockquote" | "dd" | "td" | "th" => false,
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => false,
                        _ => as_written,
                    };
                }
            }
        }
        let children = node.children.borrow().clone();
        let children = children.into_iter().enumerate().rev();
        nodes.extend(
            children.map(|(at, child)| (child, Some((node.clone(), at)), item, as_written)),
        );
    }
}

/// Makes plain blocks of what the converter would need the square of the
/// HTML's size for: tables that are too wide for their length, and quotes,
/// lists, headings and tables more than `MAX_QUOTES` deep, since it starts
/// each line with a mark for every one it is in, or copies it out of each cell.
/// A link loses its target and an image its source, which the converter copies
/// to each of its lines. Text more than `MAX_STYLES` styles deep has no more of
/// them, since the converter copies them all to each of its characters and
/// writes nothing for one.
///
/// With `flat`, every table: the converter panics on some spans (Observed).
fn bound_layout(page: &RcDom, flat: bool) {
    const MAX_QUOTES: usize = 64;
    const MAX_STYLES: usize = 8;
    const STYLES: [&str; 11] = [
        "a", "b", "code", "del", "em", "i", "ins", "s", "strike", "strong", "sup",
    ];
    const LISTS: [&str; 3] = ["ol", "ul", "dl"];
    const ITEMS: [&str; 3] = ["li", "dt", "dd"];
    const OTHERS: [&str; 7] = ["blockquote", "h1", "h2", "h3", "h4", "h5", "h6"];
    const TABLE: [&str; 8] = [
        "table", "caption", "thead", "tbody", "tfoot", "tr", "td", "th",
    ];
    let wide = wide_tables(page);
    let mut nodes = vec![(page.document.clone(), 0, 0, false, false)];
    while let Some((node, depth, styles, in_list, in_wide)) = nodes.pop() {
        for child in node.children.borrow_mut().iter_mut() {
            keep_all_text(page, child);
            if let Element { attrs, .. } = &child.data {
                for attribute in attrs.borrow_mut().iter_mut() {
                    // It stays a link, which the converter lays out as one.
                    let source = &*attribute.name.local == "src" && !attribute.value.is_empty();
                    if &*attribute.name.local == "href" || source {
                        attribute.value = "#".into();
                    }
                }
            }
            let name = element_name(child);
            let item = ITEMS.contains(&name);
            let lists = LISTS.contains(&name);
            let deeper = name == "table";
            let styles = styles + usize::from(STYLES.contains(&name));
            // Raised text is marked as such.
            let most = if name == "sup" {
                MAX_QUOTES
            } else {
                MAX_STYLES
            };
            let unstyled = styles > most && STYLES.contains(&name);
            let marks = item || lists || OTHERS.contains(&name);
            let in_wide = match name {
                "table" => flat || in_wide || depth >= MAX_QUOTES || wide.contains(&address(child)),
                _ => in_wide,
            };
            // A list shows its items alone, so they stay items.
            let plain = marks && depth >= MAX_QUOTES && !(item && in_list)
                || in_wide && TABLE.contains(&name);
            if plain {
                *child = block(page, local_name!("div"), child.children.take());
            } else if unstyled {
                let mut inside = child.children.take();
                inside.push(text_node(page, UNSEEN));
                *child = block(page, local_name!("span"), inside);
            }
            nodes.push((
                child.clone(),
                depth + usize::from(marks || deeper),
                styles,
                lists && !plain,
                in_wide,
            ));
        }
    }
}

pub fn html_to_text(html: &str) -> Option<String> {
    let cleaned = without_hidden(html);
    let cleaned = without_open_tags(&cleaned)?;
    let cleaned = VML_STYLE.replace_all(&cleaned, "");
    let cleaned = HR.replace_all(&cleaned, "<p>---</p>");
    let cleaned = cleaned.into_owned();
    let width = TEXT_WIDTH.max(cleaned.len().saturating_add(1));
    let convert = |flat| {
        crate::panics::caught(std::panic::AssertUnwindSafe(|| {
            // Raw mode lays a table out as one column with a line per cell, and
            // draws no borders, so a table is never wider or longer than its
            // text (Derived from `html2text` 0.17's source and output).
            // The rich decorator writes nothing around a link, emphasis or
            // code, where the plain one writes a link as `[text]` and the
            // bracket runs on to a URL, hiding its host from the redaction.
            // Its annotations are dropped by `string_from_read`. The link's
            // target is never shown.
            let config = html2text::config::rich()
                .raw_mode(true)
                // Struck-through text stays plain: a combining stroke after each
                // character would hide a URL from the redaction after.
                .unicode_strikeout(false)
                .allow_width_overflow();
            let page = config.parse_html(Timed {
                html: cleaned.as_bytes(),
                until: Instant::now() + MAX_PARSE,
            })?;
            bound_layout(&page, flat);
            bound_blank_lines(&page);
            let tree = config.dom_to_render_tree(&page)?;
            drop(page);
            config.render_to_string(tree, width)
        }))
        .ok()
    };
    // A table that the converter panics on is read as plain blocks.
    let text = convert(false).or_else(|| convert(true))?.ok()?;
    let text = VML_STYLE.replace_all(&text, "");
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    Some(lines.join("\n").trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_the_converter_leaves_out_is_kept() {
        for html in [
            "<table><caption>Kept</caption><tbody><tr><td>x</td></tr></tbody></table>",
            "<table><tr><td>x</td></tr><tfoot class=f><tr><td>Kept</td></tr></tfoot></table>",
            "<ol>Kept<li>x</li></ol>",
            "<ol><p>Kept</p><li>x</li></ol>",
            "<dl>Kept<dt>x</dt></dl>",
            "<dl><div><dt>x</dt><dd>Kept</dd></div></dl>",
            "x<!--a--!>Kept<!--b-->",
            "x<!-->Kept<!--b-->",
            "<ol><li>x</li><!--gap-->Kept</ol>",
            "<ol a=\">x'\" b='><li>x</li>'>Kept</ol>x",
            "x<span title=\"<caption \">Kept</span>",
            "x<span title=\"<tfoot \">Kept</span>",
            "<p>Kept</p><table><tfoot><tr><td>x</td><td colspan=2 rowspan=2>B</td></tr></tfoot></table>",
        ] {
            let text = html_to_text(html).unwrap();
            assert!(
                text.contains("Kept") && text.contains('x'),
                "{html}: {text}"
            );
            assert!(plain_text(html).contains("Kept"), "{html}");
        }
        assert_eq!(
            html_to_text("<ol>\n<li>a</li>\n<li>b</li></ol>").unwrap(),
            "1. a\n2. b"
        );
    }

    #[test]
    fn text_after_very_many_blank_lines_is_kept() {
        for gap in ["<br>", "<p><br></p>\n", "\n", "&#10;"] {
            let html = format!("<pre>One{}Two <b>three</b>", gap.repeat(1_000));
            let text = html_to_text(&html).unwrap();
            let words: Vec<&str> = text.split_whitespace().collect();
            assert_eq!(words, ["One", "Two", "three"], "{gap}");
        }
        let html = "Kept\n".repeat(1_000);
        assert_eq!(html_to_text(&html).unwrap().matches("Kept").count(), 1_000);
    }

    /// An image shows its alternative text, as the converter writes it.
    #[test]
    fn images_after_very_many_blank_lines_keep_their_text() {
        for gap in ["\n", "<br>"] {
            let image = |alt: &str| format!("{}<img src=\"cid:x\" alt=\"{alt}\">", gap.repeat(150));
            let html = format!("<div>{}{}</div>", image("Order"), image("cancelled"));
            let text = html_to_text(&html).unwrap();
            assert!(
                text.contains("Order") && text.contains("cancelled"),
                "{text}"
            );
        }
        let gap = "<br>".repeat(150);
        for (html, kept) in [
            ("<img src=' ' alt=Kept>", "Kept"),
            ("<svg><title>Kept</title></svg>", "Kept"),
            ("<ol><li></li><li>Kept</li></ol>", "2. Kept"),
            ("<ol><li><br></li><li>Kept</li></ol>", "1.\n2. Kept"),
            ("<svg><title></title><title>Kept</title></svg>", "Kept"),
            (
                "<ol><li><span><br></span></li><li>Kept</li></ol>",
                "1.\n2. Kept",
            ),
            (
                "<ol><li><p><b><br></b></p></li><li>Kept</li></ol>",
                "1.\n2. Kept",
            ),
            ("caf<b>e<br></b>&#x301;", "cafe\n\u{301}"),
            (
                "<i>&#x301;</i>&lt;&amp;lt;&nbsp;&gt;",
                "\u{301}<&lt;\u{a0}>",
            ),
        ] {
            let text = html_to_text(&format!("x{gap}{html}")).unwrap();
            assert!(text.contains(kept), "{html}: {text}");
        }
        // A link that shows nothing goes with its breaks, and what is after it
        // stays apart from what is before.
        for after in ["\nKept", "<br>Kept"] {
            let html = format!("<pre>x?q=1<a href=x>{gap}</a>{after}");
            let text = html_to_text(&html).unwrap();
            assert_eq!(text.split_whitespace().last(), Some("Kept"), "{text}");
        }
        let bold = format!("{}One<br>two", "<b><i>".repeat(100));
        assert_eq!(html_to_text(&bold).unwrap(), "One\ntwo");
        for style in ["<a name=x></a>", "<b></b>", "<i><span id=x></span></i>"] {
            let html = format!("{}One<div>{style}</div>two", "<b><i>".repeat(5));
            assert!(html_to_text(&html).unwrap().starts_with("One\n"), "{style}");
        }
        let raised = format!("{}x<sup>2</sup>", "<b><i>".repeat(10));
        assert_eq!(html_to_text(&raised).unwrap(), "x²");
        // What a link can go to keeps what holds it.
        let quote = "x<blockquote><a name=x></a></blockquote>y";
        assert_eq!(html_to_text(quote).unwrap().lines().count(), 4);
        let link = "x?q=1<a href=x><br id=y></a>Kept";
        assert!(html_to_text(link).unwrap().contains("\nKept"));
        let rows = "<tr id=r><td>Item</td></tr>".repeat(1_500);
        let html = format!("One<div><span id=x></span></div>two<table>{rows}</table>");
        assert!(html_to_text(&html).unwrap().starts_with("One\n"));
        let targets = "<span id=x></span>".repeat(1_500);
        for (html, start) in [
            ("One{}<div><span id=x></span></div>two", "One\n"),
            ("x?q=1{}<a href=x><br id=x></a>two", "x?q=1\n"),
        ] {
            let text = html_to_text(&html.replace("{}", &targets)).unwrap();
            assert!(text.starts_with(start) && text.ends_with("two"), "{text}");
        }
        for part in ["<br>", "\n", "<br>\n"] {
            let html = format!("<pre>x{}Kept", part.repeat(10_000));
            let text = html_to_text(&html).unwrap();
            assert!(text.contains("Kept") && text.len() < 200, "{part}");
        }
        // Line breaks that are laid out as one space are not lines.
        let html = format!("Thanks{}<br>From: Alex", "\n".repeat(1_000));
        assert_eq!(html_to_text(&html).unwrap(), "Thanks\nFrom: Alex");
        for (start, text) in [
            ("<blockquote>", "> Thanks\n> From: Alex"),
            ("<ul><li>", "* Thanks\n  From: Alex"),
            ("<table><tr><td>", "Thanks\nFrom: Alex"),
        ] {
            let html = format!("<pre>{start}{html}");
            assert_eq!(html_to_text(&html).unwrap(), text);
        }
        for name in [
            "b", "code", "del", "div", "em", "font", "ins", "s", "small", "u",
        ] {
            let item = format!("<ol><li><{name}><br></{name}></li><li>Kept</li></ol>");
            let text = html_to_text(&format!("x{gap}{item}")).unwrap();
            assert!(text.contains("1.\n2. Kept"), "{item}: {text}");
        }
        // Digits alone are raised, and others are marked.
        let raised = |gap: &str| html_to_text(&format!("x{gap}<sup>\n123</sup>")).unwrap();
        assert_eq!(raised(&gap).contains("123"), raised("").contains("123"));
        // The converter writes a line of a non-breaking space as it is.
        let html = format!("Intro{}Kept", "&nbsp;<br>".repeat(1_000));
        assert_eq!(html_to_text(&html).unwrap().lines().count(), 1_001);
        let breaks = "&#10;".repeat(150);
        let html =
            format!("<pre>x{breaks}&#100;one &lt;&amp;lt;<img src=x alt='{breaks}&#100;one'>");
        let text = html_to_text(&html).unwrap();
        assert_eq!(text.matches("done").count(), 2, "{text}");
        assert!(text.contains("done <&lt;"), "{text}");
        assert_eq!(text.matches('\n').count(), 2 * MAX_BLANK, "{text}");
    }

    /// The two sizes a hostile body is read at: this many times smaller than
    /// in full.
    const SMALL: usize = LARGE * STEP;
    const LARGE: usize = 3;
    const STEP: usize = 8;

    /// Checks that the time to read a body grows with its size, and not with
    /// the square of it. `large` is `STEP` times as large as `small`, so it
    /// takes about `STEP` times as long, or `STEP` times `STEP`: the limit
    /// lies between. A limit in seconds would fail on a slow machine. The
    /// least time of each is compared, since a busy machine only adds to it,
    /// and both must be converted or both refused, or the times are of
    /// different work.
    fn assert_read_in_step(small: &str, large: &str) {
        let start: String = large.chars().take(60).collect();
        let converted = html_to_text(small).is_some();
        let time = |html: &str| {
            let started = Instant::now();
            assert_eq!(html_to_text(html).is_some(), converted, "{start}");
            started.elapsed()
        };
        let short = (0..3).map(|_| time(small)).min().unwrap();
        let mut long = Duration::MAX;
        for _ in 0..6 {
            long = long.min(time(large));
            if long < short * 3 * STEP as u32 {
                return;
            }
        }
        panic!("{start}: {short:?}, then {long:?}");
    }

    /// Bodies that a converter could need the square of their size for, each
    /// `part` times smaller than in full.
    fn hostile_bodies(part: usize) -> Vec<String> {
        let long = format!(
            "<a href=\"{}\">{}</a>",
            "x".repeat(300_000 / part),
            "x<br>".repeat(100_000 / part)
        );
        let deep = "<table><tr><td>".repeat(5_000 / part) + &"x<br>".repeat(100_000 / part);
        let loose = format!(
            "<ol>{}{}",
            "<br>".repeat(50_000 / part),
            "<p>x</p>".repeat(50_000 / part)
        );
        let lines = format!(
            "<pre>{}{}",
            "\n".repeat(50_000 / part),
            "<p>x</p>".repeat(50_000 / part)
        );
        // Images that show nothing do not start the count again.
        let after = "<p>x</p>".repeat(50_000 / part);
        let blank = [
            "<br><img src=x><img alt=x>",
            "<br><img src=x alt='&#8203;'>",
            "<br>&#8203;",
            "<br>&#8205;",
            "<br>&nbsp;",
            "<br><svg>x</svg>",
            "<img src=x alt='&#10;'>",
            "<ol><li><br></li></ol>",
            "<ol><li>\n</li></ol>",
            "<blockquote>\n</blockquote>",
            "<h1><pre>\n</pre></h1>",
            "<ol><li><a><br></a></li></ol><br>",
            "<br><svg><g/><title>x</title></svg>",
            "<br><a href=x><img src=x alt='&nbsp;'></a>",
            "<br><a href=x>&nbsp;</a>",
            "<br><a href=x><svg><title>&nbsp;</title></svg></a>",
            "<ol><li><code><br></code></li></ol>",
            "<span id=x></span>",
            "<a name=x></a>",
            "<ol><li><a href=x><br></a></li></ol><br>",
            "<br><math><script>x</script></math>",
            "<math><script>&#10;</script></math>",
        ]
        .map(|tags| format!("<pre>{}{after}", tags.repeat(50_000 / part)));
        // More than are read, at both sizes.
        let unended = format!("<pre>{}{after}", "<br><script>x".repeat(240_000 / part));
        let source = "s".repeat(300_000 / part);
        let image = format!(
            "<img src=\"{source}\" alt=\"{}\">",
            "b ".repeat(100_000 / part)
        );
        let breaks = "&NewLine;".repeat(50_000 / part);
        let inside = format!("<pre><img src=x alt='{breaks}X'>{after}");
        let group = |shown: &str| format!("<p>{}</p>{shown}", "<br>".repeat(100));
        let group = |shown: &str| group(shown).repeat(1_500 / part) + &after;
        let image = [image, group("<img src=x alt='&nbsp;'>"), group("&nbsp;")];
        let signs = format!("<pre>{}", "£".repeat(2_000_000 / part));
        // As deep at both sizes, since the parser itself needs more for each
        // level, and with enough text that the depth is a small part of it.
        let styled = |text: String| format!("{}<pre>{text}", "<ins><b><a href=x>".repeat(700));
        let raised = "<sup>".repeat(2_000 / part);
        let nested = "<ins>".repeat(2_400 / part);
        let styles = [
            format!("{nested}<pre>{}", "x\n".repeat(400_000 / part)),
            format!("<pre>{raised}{}X", "\t\n".repeat(400_000 / part)),
            styled("\t\n".repeat(400_000 / part)),
            styled("x\n".repeat(400_000 / part)),
            styled(format!(
                "<img src=x alt='{}'>",
                "x\n".repeat(400_000 / part)
            )),
        ];
        let shown = [long, deep, loose, lines, inside, signs, unended];
        let bodies = shown.into_iter().chain(styles).chain(image).chain(blank);
        bodies.collect()
    }

    #[test]
    fn long_links_and_loose_lines_are_read_in_time() {
        for (small, large) in hostile_bodies(SMALL).iter().zip(&hostile_bodies(LARGE)) {
            assert_read_in_step(small, large);
        }
    }

    #[test]
    fn many_odd_lists_and_tables_are_read_in_time() {
        // The second four leave more open than is read, at both sizes.
        for (full, tags) in [
            (1_000_000, "<ol a=\">x'\" b='>"),
            (1_000_000, "<table><caption>a"),
            (
                1_000_000,
                "<table><tfoot><tr><td rowspan=2 colspan=2>a</table>",
            ),
            (1_000_000, "<table><caption>a</caption><tr><td>a"),
            (3_000_000, "<ol>a"),
            (3_000_000, "<ol>a<li>b"),
            (3_000_000, "<dl><dt>a<dl>"),
            (3_000_000, "<ol><br>"),
        ] {
            let body = |part: usize| tags.repeat(full / tags.len() / part);
            assert_read_in_step(&body(SMALL), &body(LARGE));
        }
    }

    #[test]
    fn rows_spanned_past_a_tables_end_are_bounded() {
        let table = |part: usize| {
            let cells = (2..30_000 / part).map(|rows| format!("<td rowspan={rows}>x</td>"));
            format!("<table><tr>{}</tr></table>", cells.collect::<String>())
        };
        let text = html_to_text(&table(LARGE)).unwrap();
        assert_eq!(text.matches('x').count(), 9_998);
        assert_read_in_step(&table(SMALL), &table(LARGE));
    }

    #[test]
    fn link_targets_are_decoded_and_comments_left_out() {
        let html = r#"<p><a href="/r&#101;newal">open</a> <a HREF='/a&amp;b%2Dc'>x</a>
            <!-- href="/decoy" --> <area href=/plain&#x41;>
            <a href="">empty</a> <a title="href=/attr">t</a></p>"#;
        // An attribute value that reads as `href=` is taken too: it can only
        // add a match, which is the safe direction.
        assert_eq!(
            link_targets(html),
            ["/renewal", "/a&b-c", "/plainA", "/attr"]
        );
        // An unclosed comment hides the rest; a bad escape is kept.
        assert_eq!(link_targets(r#"<!-- <a href="/x">"#), Vec::<String>::new());
        assert_eq!(link_targets(r#"<a href="/%zz&nosuch;">"#), ["/%zz&nosuch;"]);
        assert_eq!(
            link_targets(r#"<a href="/caf&eacute;-&Eacute;t&eacute&#233">"#),
            ["/café-Étéé"]
        );
        // Query names that begin like a reference keep their names.
        assert_eq!(
            link_targets(r#"<a href="/r?id=1&quota=5&amp=1&gtm=2&amplitude=3&amp;x=4">"#),
            ["/r?id=1&quota=5&amp=1&gtm=2&amplitude=3&x=4"]
        );
    }

    /// Text that a sender nests has no more marks for it than its size allows,
    /// and a list whose items are never ended keeps a line for each.
    #[test]
    fn deep_nesting_does_not_multiply_the_text() {
        for tag in [
            "blockquote",
            "ul><li",
            "ol><li",
            "dl><dd",
            "dd><section",
            "h1><section",
        ] {
            let html = format!("<{tag}>x<br>").repeat(3000);
            let text = html_to_text(&html).unwrap();
            assert_eq!(text.matches('x').count(), 3000, "{tag}");
            assert!(text.len() < 64 * html.len(), "{tag}: {}", text.len());
        }
        // Formatting left open is opened again in every paragraph.
        let open: String = (0..2000).map(|n| format!("<b id={n}>")).collect();
        let text = html_to_text(&(open + &"<p>x</p>".repeat(20_000))).unwrap();
        assert_eq!(text.matches('x').count(), 20_000);
        assert_eq!(html_to_text(&"<x>".repeat(9000)), None);
        assert_eq!(
            html_to_text(&"<o:p/>x<br>".repeat(9000)).unwrap().len(),
            17_999
        );
        // What is in a comment or a quoted value is not a tag.
        for tag in [
            "<!--</blockquote>-->",
            "",
            "<i title='> </blockquote>'></i>",
        ] {
            let html = format!("<blockquote>{tag}").repeat(3000) + &"x<br>".repeat(3000);
            let text = html_to_text(&html).unwrap();
            assert!(text.len() < 70 * 3000 * 2, "{tag}: {}", text.len());
        }
        let drawn = format!("<p>Kept</p><svg>{}</svg>", "<path/>".repeat(9000));
        assert_eq!(html_to_text(&drawn).unwrap(), "Kept");
        assert_eq!(
            html_to_text(&"<!--<x>-->a".repeat(9000)).unwrap().len(),
            9000
        );
        let lists = format!("<ol>{}</ol><ol><li>needle</li></ol>", "<li>x".repeat(63));
        assert!(html_to_text(&lists).unwrap().contains("1. needle"));
        let cells = "<tr><td><font size=2><span>x</td></tr>".repeat(9000);
        let text = html_to_text(&format!("<table>{cells}</table>")).unwrap();
        assert_eq!(text.matches('x').count(), 9000);
        let heads = "<head><style></style>".repeat(400_000);
        assert_eq!(html_to_text(&(heads + "x")), None);
        let typed = format!("<textarea>{}needle</textarea>", "<b>".repeat(70));
        assert!(html_to_text(&typed).unwrap().contains("<b>needle"));
        // A table keeps its text, one line for each cell, however wide.
        let bodies = "<tbody><tr><td>x</td></tr>".repeat(9000);
        let rows = "<tr><td>x</td></tr>".repeat(30_000);
        for table in [
            format!("<table>{bodies}</table>"),
            format!(
                "<table><tr>{}</tr>{rows}</table>",
                "<td>x</td>".repeat(30_000)
            ),
            format!(
                "<table>{}</table>",
                "<tr><td rowspan=9999>x</td></tr>".repeat(30_000)
            ),
        ] {
            let text = html_to_text(&table).unwrap();
            assert_eq!(text.matches('x').count(), table.matches(">x<").count());
        }
        let list: String = (0..200).map(|item| format!("<li>item{item}")).collect();
        let text = html_to_text(&format!("<ul>{list}</ul>")).unwrap();
        let lines: Vec<&str> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(lines.len(), 200, "{text}");
        assert!(shows_nothing("<p>&nbsp;<!-- a --></p><style>p {}</style>"));
        assert!(shows_nothing("<p title=\"1 > 0\"></p>"));
        assert!(!shows_nothing("<p>a</p>"));
        assert!(!shows_nothing("<img src=\"cid:x\" alt=\"Brindlewick\">"));
    }

    #[test]
    fn html_is_preferred_and_cleaned() {
        let html = "<html><head><style>v\\:* {behavior:url(#default#VML);}\
                    p {margin:0}</style><title>t</title></head><body>\
                    <!--[if gte mso 9]><xml><o:shapedefaults/></xml><![endif]-->\
                    <p>Hello <b>there</b></p><p>Second line</p></body></html>";
        let body = select(
            Some(Html::Bytes(html.as_bytes().to_vec())),
            Some("plain".into()),
            true,
            Some(65001),
            Some("IPM.Note"),
            true,
        );
        let Body::Html(text) = body else {
            panic!("{body:?}")
        };
        assert!(text.contains("Hello there"), "{text}");
        assert!(text.contains("Second line"), "{text}");
        assert!(!text.contains("behavior"), "{text}");
        assert!(!text.contains("shapedefaults"), "{text}");
        assert!(!text.contains("margin"), "{text}");
    }

    #[test]
    fn vml_style_text_outside_a_style_element_is_removed() {
        let html = "<body><p>v\\:* {behavior:url(#default#VML);} o\\:* \
                    {behavior:url(#default#VML);} .shape {behavior:url(#default#VML);}\
                    Body text</p></body>";
        let text = html_to_text(html).unwrap();
        assert_eq!(text, "Body text");
    }

    #[test]
    fn entity_encoded_vml_style_text_is_removed_after_conversion() {
        // `v\:*` written with an entity only becomes the leftover once the
        // HTML is decoded.
        let text = html_to_text("<p>v&#92;:* {behavior:url(#default#VML);} Body text</p>").unwrap();
        assert_eq!(text, "Body text");
    }

    #[test]
    fn a_downlevel_revealed_conditional_keeps_its_text() {
        let html = "<p>before</p><!--[if !mso]><!--><p>visible to all</p><!--<![endif]-->\
                    <!--[if !mso]><!-- --><p>spaced opener</p><!--<![endif]-->\
                    <p>between</p><![if !vml]><p>bare marker</p><![endif]>\
                    <!--[if gte mso 9]><p>hidden</p><![endif]--><p>after</p>";
        let text = html_to_text(html).unwrap();
        for kept in [
            "before",
            "visible to all",
            "spaced opener",
            "between",
            "bare marker",
            "after",
        ] {
            assert!(text.contains(kept), "{kept}: {text}");
        }
        assert!(!text.contains("hidden"), "{text}");
    }

    #[test]
    fn outlook_s_reply_divider_is_kept() {
        let divider = "_".repeat(32);
        let text = html_to_text(&format!("<p>reply</p><p>{divider}</p><p>quoted</p>")).unwrap();
        assert!(text.lines().any(|line| line == divider), "{text}");
    }

    #[test]
    fn ordinary_css_quoted_in_a_message_is_kept() {
        let text = html_to_text("<p>.shape { color: red; }</p>").unwrap();
        assert_eq!(text, ".shape { color: red; }");
    }

    #[test]
    fn a_url_longer_than_the_least_width_stays_on_one_line() {
        // A URL broken across lines would escape the redaction that runs on
        // the text afterwards.
        let url = format!("https://portal.contoso.example/a?{}", "q".repeat(20_000));
        let text = html_to_text(&format!("<p>See {url} now</p>")).unwrap();
        assert_eq!(text.lines().count(), 1, "{}", text.len());
        assert!(text.contains(&url), "{}", text.len());
    }

    #[test]
    fn struck_through_text_has_no_combining_strokes() {
        let text =
            html_to_text("<p><s>https://portal.contoso.example/a?x=1</s> <del>gone</del></p>")
                .unwrap();
        assert_eq!(text, "https://portal.contoso.example/a?x=1 gone");
    }

    #[test]
    fn a_link_is_its_text_with_no_brackets() {
        let text = html_to_text(
            "<p>See <a href=\"https://portal.contoso.example\">https://portal.contoso.example</a> \
             and <A HREF='https://portal.contoso.example/a?x=1'>the portal</A>.</p>",
        )
        .unwrap();
        assert_eq!(text, "See https://portal.contoso.example and the portal.");
        // `>` inside a quoted attribute does not end the tag.
        let text = html_to_text(
            "<p><a title=\"Score > target\" href=\"https://portal.contoso.example/a>b?x=1\">\
             Report</a> <a title='a > b' href=x>Two</a></p>",
        )
        .unwrap();
        assert_eq!(text, "Report Two");
        // A `/` after the tag name is a separator too.
        let text = html_to_text(
            "<p><a/href=\"https://portal.contoso.example\">https://portal.contoso.example</a></p>",
        )
        .unwrap();
        assert_eq!(text, "https://portal.contoso.example");
    }

    #[test]
    fn an_element_named_like_head_is_not_removed() {
        // A forwarded message can hold a second document's `<head>` later.
        let text = html_to_text(
            "<p><head-line>kept</head-line></p><p>middle</p><head><title>t</title></head>\
             <p>after</p>",
        )
        .unwrap();
        for kept in ["kept", "middle", "after"] {
            assert!(text.contains(kept), "{kept}: {text}");
        }
    }

    #[test]
    fn text_after_a_link_is_kept() {
        let text =
            html_to_text("<p>https://portal.contoso.example/a?x=1&nbsp;before&nbsp;Friday</p>")
                .unwrap();
        assert!(text.ends_with("before\u{a0}Friday"), "{text}");
    }

    #[test]
    fn huge_table_spans_cost_nothing_in_raw_mode() {
        let html = "<table><tr><td colspan=\"4000000000\" rowspan=99999999>a</td></tr></table>";
        let text = html_to_text(html).unwrap();
        assert_eq!(text, "a");
    }

    #[test]
    fn span_attributes_written_as_text_are_kept() {
        let text = html_to_text("<p>Explain colspan=120 in this note.</p>").unwrap();
        assert_eq!(text, "Explain colspan=120 in this note.");
    }

    #[test]
    fn a_cp1252_html_body_decodes() {
        // "café – €5" in windows-1252.
        let bytes = b"<p>caf\xe9 \x96 \x805</p>".to_vec();
        let body = select(
            Some(Html::Bytes(bytes)),
            None,
            false,
            Some(1252),
            None,
            true,
        );
        assert_eq!(body, Body::Html("café – €5".into()));
    }

    #[test]
    fn a_table_is_its_cells_and_a_rule_is_short() {
        // No border is drawn: a rule as wide as a cell, at this width a
        // whole paragraph, would repeat for every row.
        let paragraph = "word ".repeat(400);
        let text = html_to_text(&format!(
            "<p>above</p><table><tr><td>{paragraph}</td></tr><tr><td>two</td></tr></table>\
             <hr><p>below</p>"
        ))
        .unwrap();
        assert!(
            text.lines()
                .filter(|line| !line.contains("word"))
                .all(|line| line.chars().count() < 20),
            "{text}"
        );
        assert!(text.contains("above") && text.contains("below"), "{text}");
        // The <hr> is kept, short; the table draws no rule.
        assert_eq!(
            text.lines().filter(|line| *line == "---").count(),
            1,
            "{text}"
        );
        assert!(text.contains("two"), "{text}");
        assert!(!text.contains('─') && !text.contains('│'), "{text}");
    }

    #[test]
    fn a_long_line_is_not_wrapped() {
        let words = "word ".repeat(1_500);
        let text = html_to_text(&format!("<p>{words}</p>")).unwrap();
        assert_eq!(text.lines().count(), 1, "{}", text.len());
    }

    #[test]
    fn text_then_rtf_then_nothing() {
        assert_eq!(
            select(None, Some("a\r\nb".into()), true, None, None, true),
            Body::Text("a\nb".into())
        );
        assert_eq!(select(None, None, true, None, None, false), Body::RtfOnly);
        assert_eq!(select(None, None, false, None, None, false), Body::Missing);
        // A body property that reads as nothing is an empty body.
        assert_eq!(select(None, None, false, None, None, true), Body::Empty);
        assert_eq!(
            select(
                None,
                None,
                false,
                None,
                Some("IPM.SkypeTeams.SystemMessage"),
                false
            ),
            Body::UnsupportedClass
        );
        // An HTML body with no text falls back to the plain one.
        assert_eq!(
            select(
                Some(Html::Text("<html><head></head></html>".into())),
                Some("plain".into()),
                false,
                None,
                None,
                true
            ),
            Body::Text("plain".into())
        );
    }

    #[test]
    fn an_unknown_code_page_reads_as_utf8() {
        assert_eq!(decode_codepage("é".as_bytes(), Some(99_999)), "é");
        assert_eq!(decode_codepage(b"\xe9", Some(28591)), "é");
    }
}

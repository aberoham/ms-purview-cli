//! Teams transcripts (`docs/SPEC.md` section 4.13): an export's HTML file of
//! one or more messages of one conversation, as Purview's template writes it
//! (Observed).
//!
//! The file is untrusted, and a message's own HTML is its sender's. It is
//! read in one pass over its tags, never run, and nothing it links to is
//! fetched. A message's body is the part of its container that nothing here
//! recognises, so that what is not known is shown and not lost.

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;

use super::join::is_document_entry;
use crate::msg::body::{plain_text, Body};
use crate::msg::{Bodies, Mailbox, MsgItem, ParseOptions};

/// The largest HTML file read. Pictures in the file can fill most of it: some
/// observed are above 8 MiB, with under 1 MiB of anything else.
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The most of a file, as UTF-8, that is read beside its pictures.
const MAX_TEXT: usize = 8 * 1024 * 1024;

/// Reads a file. One above `MAX_TEXT` is read without the data of its
/// pictures, of which a record says only that there are some.
pub fn read(bytes: Vec<u8>) -> Result<Option<Transcript>, (&'static str, String)> {
    crate::panics::caught(|| {
        let (html, _, _) = encoding_rs::UTF_8.decode(&bytes);
        if html.len() <= MAX_TEXT {
            return Ok(parse(&html));
        }
        let kept = without_pictures(&html).ok_or_else(|| {
            let detail = format!("the file holds more than {MAX_TEXT} bytes beside its pictures");
            ("entryTooLarge", detail)
        })?;
        Ok(parse(&kept))
    })
    .unwrap_or_else(|_| Err(("entryUnreadable", "the file could not be read".to_owned())))
}

/// The page without the pictures that its images hold in their own address.
/// Only an address is cut, never what the page shows. `None` when more than
/// `MAX_TEXT` is left.
fn without_pictures(html: &str) -> Option<String> {
    let mut kept = String::new();
    let mut from = 0;
    let mut keep = |part: &str| {
        let fits = kept.len() + part.len() <= MAX_TEXT;
        fits.then(|| kept.push_str(part))
    };
    for tag in Scan::new(html).filter(|tag| tag.starts && tag.name == "img") {
        let address = attribute(&html[tag.start..tag.end], "src").unwrap_or_default();
        let picture = address
            .get(..11)
            .filter(|start| start.eq_ignore_ascii_case("data:image/"))
            .and_then(|_| address.split_once(','))
            .map(|(_, picture)| picture);
        if let Some(picture) = picture {
            // The picture is a part of `html`.
            let start = picture.as_ptr() as usize - html.as_ptr() as usize;
            keep(&html[from..start])?;
            from = start + picture.len();
        }
    }
    keep(&html[from..])?;
    Some(kept)
}

/// Whether an entry can be a transcript: an HTML file that is not a document.
pub fn is_html_entry(name: &str) -> bool {
    let tail = name.len().checked_sub(5).and_then(|at| name.get(at..));
    tail.is_some_and(|tail| tail.eq_ignore_ascii_case(".html")) && !is_document_entry(name)
}

/// The messages of one file, in its order.
#[derive(Debug, Default)]
pub struct Transcript {
    /// `None` for one that does not have the form known.
    pub messages: Vec<Option<Box<Message>>>,
    /// Whether the file has text or a picture outside its messages, or a
    /// card in one that cannot be read.
    pub stray: bool,
}

/// One message, its body as the file's HTML.
#[derive(Debug, Clone, Default)]
pub struct Message {
    item: MsgItem,
    html: String,
    pub chat: Chat,
}

/// What a transcript says of a message beside what every item has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Chat {
    /// What the template writes before the author, such as `Message edited`.
    pub label: Option<String>,
    /// The date and time as written.
    pub date_text: String,
    /// How many recipients the file says there are; it can list fewer.
    pub to_count: Option<u64>,
    pub reactions: Vec<Reaction>,
    pub files: Vec<FileLink>,
    /// Whether it shows a picture.
    pub pictures: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reaction {
    pub by: Mailbox,
    pub reaction: String,
    pub date_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileLink {
    pub name: Option<String>,
    pub url: String,
}

impl Message {
    pub fn sent(&self) -> Option<DateTime<Utc>> {
        self.item.sent
    }

    pub fn from_address(&self) -> Option<&str> {
        self.item.from.as_ref()?.address.as_deref()
    }

    /// The message as an item of class `class`, its body as `options` ask.
    pub fn finish(self, class: Option<String>, options: ParseOptions) -> (MsgItem, Chat) {
        let mut item = self.item;
        item.class = class;
        let bodies = Bodies {
            html: Some(self.html),
            text: None,
            rtf: None,
            has_rtf: false,
            present: true,
        };
        bodies.choose(options, &mut item);
        if self.chat.pictures || !self.chat.files.is_empty() {
            for body in std::iter::once(&mut item.body).chain(item.match_body.as_mut()) {
                if matches!(body, Body::Empty | Body::Missing) {
                    *body = Body::LinkOnly;
                }
            }
        }
        (item, self.chat)
    }
}

/// Reads a page; `None` when it holds no message of the form known.
fn parse(html: &str) -> Option<Transcript> {
    // Most HTML files of an export are fragments of messages.
    if !html.contains("message__header") {
        return None;
    }
    let page = Page::new(html);
    let mut read = Transcript {
        stray: page.cut_short,
        ..Transcript::default()
    };
    let (mut at, mut text, mut title) = (0, 0, false);
    while let Some(tag) = page.tags.get(at) {
        read.stray |= page.shows(text..tag.start);
        text = tag.end;
        let inside = tag.close.filter(|_| page.has_class(at, "message"));
        if page.has_class(at, "message") {
            let message = tag.close.and_then(|close| page.message(at, close));
            read.stray |= message.as_ref().is_some_and(|(_, whole)| !whole);
            read.messages
                .push(message.map(|(message, _)| Box::new(message)));
        }
        read.stray |= ["img", "swift"].contains(&&*tag.name);
        // Its text is in the tag. The page's own title is not a message's.
        if tag.starts && HIDING.contains(&&*tag.name) {
            read.stray |= title || tag.name != "title";
            title = true;
        }
        if let Some(close) = inside {
            at = close;
            text = page.tags[close].end;
        }
        at += 1;
    }
    read.stray |= page.shows(text..html.len());
    read.messages.iter().any(Option::is_some).then_some(read)
}

/// The elements that hold text and no tags, whatever is in them, so that a
/// sender's `</div>` in one ends nothing.
const HIDING: [&str; 6] = ["iframe", "noembed", "noframes", "textarea", "title", "xmp"];

/// A tag of the page.
struct Tag<'a> {
    /// In lower case; an end tag's too.
    name: Cow<'a, str>,
    start: usize,
    end: usize,
    /// Whether it starts an element, and the tag that ends that element.
    starts: bool,
    close: Option<usize>,
}

/// The page's tags. A comment is one, and so is an element that holds no
/// tags (a script, a style or one of `HIDING`), up to its end tag.
struct Page<'a> {
    html: &'a str,
    tags: Vec<Tag<'a>>,
    /// Whether it ends inside a tag.
    cut_short: bool,
}

/// The page's tags in order, in one pass.
struct Scan<'a> {
    html: &'a str,
    from: usize,
    /// Whether the page ended inside a tag.
    cut_short: bool,
}

impl<'a> Scan<'a> {
    fn new(html: &'a str) -> Self {
        Self {
            html,
            from: 0,
            cut_short: false,
        }
    }
}

impl<'a> Iterator for Scan<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Tag<'a>> {
        let html = self.html;
        let bytes = html.as_bytes();
        while let Some(start) = html[self.from..].find('<').map(|at| self.from + at) {
            let rest = &html[start..];
            let starts = bytes.get(start + 1).is_some_and(u8::is_ascii_alphabetic);
            let ends = bytes.get(start + 1) == Some(&b'/');
            let end = match rest {
                _ if rest.starts_with("<!--") => comment_end(rest),
                _ if starts => tag_end(rest.as_bytes()),
                _ if ends || rest.starts_with("<!") || rest.starts_with("<?") => {
                    rest.find('>').map(|at| at + 1)
                }
                // A `<` that is text.
                _ => {
                    self.from = start + 1;
                    continue;
                }
            };
            let Some(mut end) = end.map(|end| start + end) else {
                self.cut_short = true;
                self.from = html.len();
                return None;
            };
            let name = match (starts, ends) {
                (true, _) => &rest[1..],
                (_, true) => &rest[2..],
                _ => "",
            };
            let stop = name.find(|c: char| c.is_whitespace() || c == '/' || c == '>');
            let name = Cow::Borrowed(&name[..stop.unwrap_or(name.len())]);
            let name = match name.bytes().any(|byte| byte.is_ascii_uppercase()) {
                true => Cow::Owned(name.to_ascii_lowercase()),
                false => name,
            };
            if starts && holds_no_tags(&name) {
                // Its content goes with it, up to its end tag.
                end = raw_end(html, end, &name);
            }
            self.from = end;
            return Some(Tag {
                name,
                start,
                end,
                starts,
                close: None,
            });
        }
        None
    }
}

/// Whether an element's content is text, whatever is in it.
fn holds_no_tags(name: &str) -> bool {
    ["script", "style"].contains(&name) || HIDING.contains(&name)
}

impl<'a> Page<'a> {
    fn new(html: &'a str) -> Self {
        let mut tags: Vec<Tag<'a>> = Vec::new();
        let mut open: HashMap<Cow<'a, str>, Vec<u32>> = HashMap::new();
        let mut scan = Scan::new(html);
        for tag in &mut scan {
            let index = tags.len();
            if tag.starts && !holds_no_tags(&tag.name) {
                open.entry(tag.name.clone()).or_default().push(index as u32);
            } else if tag.starts {
                // Its end tag is a part of it.
            } else if let Some(start) = open.get_mut(&tag.name).and_then(Vec::pop) {
                tags[start as usize].close = Some(index);
            }
            tags.push(tag);
        }
        let cut_short = scan.cut_short;
        Self {
            html,
            tags,
            cut_short,
        }
    }

    /// Whether the page shows text at `range`, which holds no tag.
    fn shows(&self, range: Range<usize>) -> bool {
        !plain_text(&self.html[range]).trim().is_empty()
    }

    fn has_class(&self, tag: usize, class: &str) -> bool {
        let tag = &self.tags[tag];
        if !tag.starts {
            return false;
        }
        let source = &self.html[tag.start..tag.end];
        // A tag that holds its element's text ends before it.
        let source = tag_end(source.as_bytes()).map_or(source, |end| &source[..end]);
        let Some(classes) = attribute(source, "class") else {
            return false;
        };
        let classes = match classes.contains('&') {
            true => plain_text(classes),
            false => classes.to_owned(),
        };
        let mut classes = classes.split_whitespace();
        classes.any(|given| given == class)
    }

    /// The elements of class `class` between two tags, none inside another,
    /// each by its tags.
    fn find(&self, (first, last): (usize, usize), class: &str) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        let mut at = first;
        while at <= last {
            match self.tags[at].close {
                Some(close) if close <= last && self.has_class(at, class) => {
                    found.push((at, close));
                    at = close;
                }
                _ => {}
            }
            at += 1;
        }
        found
    }

    /// The text of the first element of class `class` between two tags.
    fn text_of(&self, within: (usize, usize), class: &str) -> Option<String> {
        let (start, close) = *self.find(within, class).first()?;
        Some(self.text(start, close))
    }

    /// An element's text, by its tags, on one line.
    fn text(&self, start: usize, close: usize) -> String {
        let html = &self.html[self.tags[start].end..self.tags[close].start];
        let text = plain_text(html);
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Whether an element shows these texts and nothing more, so that no
    /// word is lost with it.
    fn shows_only(&self, (start, close): (usize, usize), texts: &[&str]) -> bool {
        let bare = |text: &str| text.split_whitespace().collect::<String>();
        bare(&self.text(start, close)) == texts.iter().map(|text| bare(text)).collect::<String>()
    }

    /// The message in the container that starts and ends at these tags, and
    /// whether all of it could be read.
    fn message(&self, container: usize, end: usize) -> Option<(Message, bool)> {
        let mut message = Message::default();
        const PARTS: [&str; 3] = ["message__header", "message__recepient", "message__content"];
        let (mut has_header, mut has_recipients, mut has_content) = (false, false, false);
        let mut preview = Vec::new();
        let mut previews = 0;
        // The spans just before, which name a file when its link follows.
        let mut spans: Vec<(Range<usize>, String)> = Vec::new();
        // What is not the message's own text.
        let mut known: Vec<Range<usize>> = Vec::new();
        let mut whole_cards = true;
        let mut cards = Vec::new();
        for tag in &self.tags[container + 1..end] {
            let source = &self.html[tag.start..tag.end];
            message.chat.pictures |= tag.starts && tag.name == "img";
            // One whose text a reader of the page does not see.
            let unseen = tag.starts && HIDING.contains(&&*tag.name);
            whole_cards &= !unseen || ["textarea", "title"].contains(&&*tag.name);
            if tag.starts && tag.name == "swift" {
                let text = attribute(source, "b64").and_then(card);
                whole_cards &= text.is_some();
                let (text, pictures) = text.unwrap_or_default();
                message.chat.pictures |= pictures;
                cards.push((tag.start..tag.end, text));
            }
        }
        // The template has each of these once, so one of two can be markup
        // that the sender wrote. The second stays in the body.
        let within = container + 1..end;
        let count = |class| {
            within
                .clone()
                .filter(|at| self.has_class(*at, class))
                .count()
        };
        whole_cards &= PARTS.iter().all(|class| count(class) < 2);
        let links = count("file__link");
        let mut at = container + 1;
        while at < end {
            let tag = &self.tags[at];
            let close = tag.close.filter(|close| *close < end);
            let within = (at, close.unwrap_or(at));
            let whole = tag.start..self.tags[within.1].end;
            let is_span = tag.name == "span" && close.is_some();
            if tag.name == "script" {
                let source = &self.html[whole.clone()];
                previews += source.matches(PREVIEW).count();
                preview.extend(recipients_preview(source));
                known.push(whole.clone());
            } else if self.has_class(at, "message__header") && !has_header {
                has_header = true;
                let author = self.text_of(within, "message__author")?;
                (message.chat.label, message.item.from) = author_of(&author);
                message.chat.date_text = self.date_of(within, "message")?;
                if self.shows_only(within, &[&author, &message.chat.date_text]) {
                    known.push(whole.clone());
                }
            } else if self.has_class(at, "message__recepient") && !has_recipients {
                has_recipients = true;
                let to = close.map(|close| self.text(at, close)).unwrap_or_default();
                let to = to.split(';').filter(|to| !to.trim().is_empty());
                message.item.to = to.map(mailbox_of).collect();
                known.push(whole.clone());
            } else if self.has_class(at, "message__content") && !has_content {
                has_content = true;
                spans.clear();
            } else if let [_, ..] = &self.find(within, "message__reactions")[..] {
                let mut shown = Vec::new();
                for reaction in self.find(within, "reaction") {
                    let text = |class| self.text_of(reaction, class).unwrap_or_default();
                    let by = text("reaction__author");
                    let what = text("reaction__content");
                    let date = self.date_of(reaction, "reaction").unwrap_or_default();
                    message.chat.reactions.push(Reaction {
                        by: mailbox_of(&by),
                        reaction: what.clone(),
                        date_text: date.clone(),
                    });
                    shown.extend([by, what, date]);
                }
                let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
                if self.shows_only(within, &shown) {
                    known.push(whole.clone());
                }
            } else if let links @ [first, ..] = &self.find(within, "file__link")[..] {
                let mut name = spans.pop().map(|(range, name)| {
                    known.push(range);
                    name
                });
                if let Some((range, _)) = spans.pop().filter(|(_, label)| label == "Attachment:") {
                    known.push(range);
                }
                let url = |link: &(usize, usize)| self.text(link.0, link.1);
                if links.len() == 1 && self.shows_only(within, &[&url(first)]) {
                    known.push(whole.clone());
                } else {
                    // Its address goes out as a file's, never as text, whose
                    // redaction ends an address at a space.
                    known.extend(
                        links
                            .iter()
                            .map(|link| self.tags[link.0].start..self.tags[link.1].end),
                    );
                }
                message.chat.files.extend(links.iter().map(|link| FileLink {
                    name: name.take(),
                    url: url(link),
                }));
            }
            // A link's own text is never a file's name.
            let names = is_span && self.find(within, "file__link").is_empty();
            if names && known.last().is_none_or(|known| known.start != tag.start) {
                spans.push((whole, self.text(at, within.1)));
            } else if tag.starts {
                spans.clear();
            }
            at = within.1 + 1;
        }
        if !has_header {
            return None;
        }
        // One anywhere else, such as in the message's own text: its address
        // still goes out as a file's alone.
        // None of these is in another, so only the last one that starts before
        // a link can hold it.
        known.sort_by_key(|known| known.start);
        let parts = known.len();
        for link in self.find((container + 1, end), "file__link") {
            let range = self.tags[link.0].start..self.tags[link.1].end;
            let before = known[..parts].partition_point(|known| known.start <= range.start);
            let holder = before.checked_sub(1).map(|at| &known[at]);
            if holder.is_none_or(|known| known.end < range.end) {
                whole_cards = false;
                message.chat.files.push(FileLink {
                    name: None,
                    url: self.text(link.0, link.1),
                });
                known.push(range);
            }
        }
        // One inside another.
        whole_cards &= links == message.chat.files.len();
        let known = known.into_iter().map(|range| (range, String::new()));
        let mut changed: Vec<_> = known.chain(cards).collect();
        changed.sort_by_key(|(range, _)| range.start);
        let mut from = self.tags[container].end;
        for (range, instead) in changed {
            if range.start < from {
                // A card in what is left out is lost with it.
                whole_cards = false;
            } else {
                message.html.push_str(&self.html[from..range.start]);
                message.html.push_str(&instead);
                from = range.end;
            }
        }
        message
            .html
            .push_str(&self.html[from..self.tags[end].start]);
        message.item.sent = date(&message.chat.date_text);
        // Twice, one of them can be text that someone wrote, such as a topic,
        // so that neither is believed, and the file says so when it matters.
        whole_cards &=
            previews == 0 || previews == 1 && preview.len() == 1 || !message.item.to.is_empty();
        if let [(to, count)] = &mut preview[..] {
            message.chat.to_count = *count;
            if message.item.to.is_empty() {
                message.item.to = std::mem::take(to);
            }
        }
        Some((message, whole_cards))
    }

    /// The date and time that the template writes with these classes.
    fn date_of(&self, within: (usize, usize), prefix: &str) -> Option<String> {
        let date = self.text_of(within, &format!("{prefix}__date"))?;
        let time = self.text_of(within, &format!("{prefix}__time"))?;
        Some(format!("{date} {time}").trim().to_owned())
    }
}

/// The text of an app's card, as HTML: a card is JSON in the Base64 of an
/// attribute (Observed); and whether it has a picture. `None` when it cannot
/// be read or shows nothing.
fn card(encoded: &str) -> Option<(String, bool)> {
    // What a card's fields say of how it looks or works; the text of every
    // other is what it shows (Docs: the Adaptive Card and Office 365
    // connector card schemas), or is not known, and is given.
    const FORM: [&str; 25] = [
        "$schema",
        "actionStyle",
        "associatedInputs",
        "backgroundColor",
        "color",
        "contentType",
        "fontType",
        "height",
        "horizontalAlignment",
        "iconUrl",
        "id",
        "layout",
        "maxLines",
        "method",
        "minHeight",
        "msteams",
        "size",
        "spacing",
        "style",
        "themeColor",
        "type",
        "verb",
        "verticalContentAlignment",
        "weight",
        "width",
    ];
    const PICTURES: [&str; 5] = [
        "activityImage",
        "backgroundImage",
        "heroImage",
        "image",
        "images",
    ];
    let is_target = |key: &str| {
        let key = key.to_ascii_lowercase();
        PICTURES.iter().any(|name| name.eq_ignore_ascii_case(&key))
            || ["href", "target", "uri", "url"]
                .iter()
                .any(|end| key.ends_with(end))
    };
    let is_address = |text: &str| {
        let (scheme, _) = text.trim_start().split_once("://").unwrap_or_default();
        ["http", "https"]
            .iter()
            .any(|web| scheme.eq_ignore_ascii_case(web))
    };
    let encoded: String = encoded.split_whitespace().collect();
    let bytes = STANDARD.decode(encoded).ok()?;
    let card: Value = serde_json::from_slice(&bytes).ok()?;
    let mut html = String::new();
    let (mut found, mut pictures) = (false, false);
    let mut left = vec![("", &card)];
    while let Some((key, value)) = left.pop() {
        pictures |= PICTURES.contains(&key) && !value.is_null();
        match value {
            Value::String(kind) if key == "type" => pictures |= kind == "Image",
            Value::String(_) | Value::Number(_) if FORM.contains(&key) => {}
            // What a link or a picture leads to; an address under another key
            // is text that the card shows.
            Value::String(text) if is_address(text) && is_target(key) => {
                let url = escaped(&text.trim().replace(char::is_whitespace, "%20"));
                html.push_str(&format!("<a href=\"{url}\"></a>"));
            }
            Value::Number(number) => {
                found = true;
                html.push_str(&format!("<p>{number}</p>"));
            }
            Value::Bool(set) if ["text", "title", "value"].contains(&key) => {
                found = true;
                html.push_str(&format!("<p>{set}</p>"));
            }
            Value::String(text) if !text.trim().is_empty() => {
                found = true;
                let text = escaped(text).replace('\n', "<br>");
                html.push_str(&format!("<p>{text}</p>"));
            }
            Value::Array(values) => {
                left.extend(values.iter().rev().map(|value| (key, value)));
            }
            Value::Object(fields) => {
                let fields = fields.iter().rev();
                left.extend(fields.map(|(key, value)| (key.as_str(), value)));
            }
            _ => {}
        }
    }
    (found || pictures).then_some((html, pictures))
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;")
}

/// Where the comment that `html` starts with ends, as a browser ends one:
/// `--!>` does too, and `<!-->` is whole.
fn comment_end(html: &str) -> Option<usize> {
    let bytes = html.as_bytes();
    let ends = html.match_indices('>').map(|(at, _)| at);
    let ends = ends.filter(|end| {
        let inside = bytes.get(4..*end).unwrap_or_default();
        *end == 4 || inside == b"-" || inside.ends_with(b"--") || inside.ends_with(b"--!")
    });
    ends.map(|end| end + 1).next()
}

/// Where the tag that `html` starts with ends. A `>` in a quoted value does
/// not end it.
fn tag_end(html: &[u8]) -> Option<usize> {
    let mut at = 1;
    loop {
        match *html.get(at)? {
            b'>' => return Some(at + 1),
            b'=' => {
                at += 1;
                while html.get(at).is_some_and(u8::is_ascii_whitespace) {
                    at += 1;
                }
                if let Some(quote @ (b'"' | b'\'')) = html.get(at) {
                    at += 2 + html[at + 1..].iter().position(|byte| byte == quote)?;
                }
            }
            _ => at += 1,
        }
    }
}

/// Where the script or style that starts before `from` ends, its end tag
/// included; the end of the page without one.
fn raw_end(html: &str, from: usize, name: &str) -> usize {
    let bytes = html.as_bytes();
    let mut at = from;
    while let Some(found) = html[at..].find("</").map(|found| at + found) {
        let tail = &bytes[found + 2..];
        if tail
            .get(..name.len())
            .is_some_and(|given| given.eq_ignore_ascii_case(name.as_bytes()))
            && tail
                .get(name.len())
                .is_none_or(|next| next.is_ascii_whitespace() || b"/>".contains(next))
        {
            let end = html[found..].find('>');
            return end.map_or(html.len(), |end| found + end + 1);
        }
        at = found + 2;
    }
    html.len()
}

/// The value of attribute `name` in a start tag's source.
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag.get(1..tag.len() - 1)?;
    loop {
        let (before, after) = rest.split_once('=')?;
        let given = before
            .split_ascii_whitespace()
            .next_back()
            .unwrap_or_default();
        let after = after.trim_ascii_start();
        let (value, next) = match after.chars().next() {
            Some(quote @ ('"' | '\'')) => after[1..].split_once(quote)?,
            _ => after
                .split_once(|c: char| c.is_ascii_whitespace())
                .unwrap_or((after, "")),
        };
        if given.eq_ignore_ascii_case(name) {
            return Some(value);
        }
        rest = next;
    }
}

/// What stands before the author's name, and the author.
fn author_of(text: &str) -> (Option<String>, Option<Mailbox>) {
    let (label, author) = match text.split_once(": ") {
        Some((label, author)) if label.starts_with("Message ") => (Some(label.to_owned()), author),
        _ => (None, text),
    };
    (
        label,
        (!author.trim().is_empty()).then(|| mailbox_of(author)),
    )
}

/// `Name <address>`, or a name alone.
fn mailbox_of(text: &str) -> Mailbox {
    let text = text.trim();
    let named = text
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'))
        .filter(|(_, address)| address.contains('@'));
    let given = |text: &str| Some(text.trim().to_owned()).filter(|text| !text.is_empty());
    match named {
        Some((name, address)) => Mailbox {
            name: given(name),
            address: given(address),
        },
        None => Mailbox {
            name: given(text),
            address: None,
        },
    }
}

/// The dates are month first, in UTC (Derived: they match the `Date` of the
/// file's report row to the minute).
fn date(text: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(text, "%m/%d/%Y %I:%M %p")
        .ok()
        .map(|time| time.and_utc())
}

const PREVIEW: &str = "\"RecipientsPreview\"";

/// The recipients in a message's metadata, a script of nearly-JSON that
/// Purview writes with its quotes decoded (Observed), so that only this key
/// is read of it; and how many it says there are.
fn recipients_preview(script: &str) -> Vec<(Vec<Mailbox>, Option<u64>)> {
    let parse = |(at, _): (usize, &str)| {
        // A key of its own follows another's value.
        script[..at].trim_end().strip_suffix(',')?;
        let value = script[at + PREVIEW.len()..]
            .trim_start()
            .strip_prefix(':')?;
        let mut values = serde_json::Deserializer::from_str(value).into_iter();
        let text: String = values.next()?.ok()?;
        let preview: Value = serde_json::from_str(&text).ok()?;
        let text = |value: &Value| {
            let text = value.as_str().map(str::trim);
            text.filter(|text| !text.is_empty()).map(str::to_owned)
        };
        let recipients = preview["Recipients"].as_array()?;
        let recipients = recipients.iter().map(|recipient| Mailbox {
            name: text(&recipient["Name"]),
            address: text(&recipient["EmailAddress"]),
        });
        Some((recipients.collect(), preview["RecipientsCount"].as_u64()))
    };
    let mut found = script.match_indices(PREVIEW);
    match (found.next(), found.next()) {
        (Some(one), None) => parse(one).into_iter().collect(),
        _ => Vec::new(),
    }
}

//! Reading Outlook `.msg` files (`docs/SPEC.md` sections 4.11 and 7.7):
//! the Compound File Binary container (`cfbread`), the MAPI properties of
//! MS-OXMSG (`props`) and the body selection (`body`). Everything here is
//! pure: it reads bytes already in memory and touches no file or network.

pub mod body;
pub mod cfbread;
pub mod props;
pub mod rtf;

use chrono::{DateTime, Utc};
use sha2::{Digest as _, Sha256};

use body::Body;
use cfbread::Container;
use props::{Header, Props};
use rtf::Rtf;

/// One `.msg` item, as read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsgItem {
    pub class: Option<String>,
    pub subject: Option<String>,
    pub conversation_topic: Option<String>,
    pub internet_message_id: Option<String>,
    /// The mailbox the message is from, as its recipients see it
    /// (`PidTagSentRepresenting*`); the sender when the item has none.
    pub from: Option<Mailbox>,
    /// The mailbox that sent it (`PidTagSender*`), which differs from
    /// `from` when a delegate sent on another's behalf. Graph's `from` and
    /// `sender` are the same pair.
    pub sender: Option<Mailbox>,
    pub to: Vec<Mailbox>,
    pub cc: Vec<Mailbox>,
    pub bcc: Vec<Mailbox>,
    pub sent: Option<DateTime<Utc>>,
    pub received: Option<DateTime<Utc>>,
    pub attachments: Vec<AttachmentInfo>,
    /// The body chosen, or why there is none.
    pub body: Body,
    /// `PidTagTransportMessageHeaders`, read only when asked for.
    pub headers: Option<String>,
    /// With `ParseOptions::match_text`, the body `BodyWanted::Text` gives,
    /// when `body` is another: the text that local matching reads.
    pub match_body: Option<Body>,
    /// With `ParseOptions::match_text`, the targets of the HTML body's
    /// links, which its text leaves out.
    pub link_targets: Vec<String>,
    /// With `ParseOptions::digest`, a digest of the bodies as the message
    /// holds them; `None` when one could not be read whole.
    pub bodies: Option<[u8; 32]>,
}

/// What `parse_msg_with` reads beyond the headers and addresses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ParseOptions {
    pub body: BodyWanted,
    /// Read the transport headers.
    pub headers: bool,
    /// Also read what local matching needs: the text body whatever `body`
    /// is, and the HTML body's link targets.
    pub match_text: bool,
    /// Read all that `MsgItem::digest` needs, attachments' content too, and
    /// choose no body.
    pub digest: bool,
}

impl ParseOptions {
    /// Those of `MsgItem::digest`.
    pub const DIGEST: Self = Self {
        body: BodyWanted::Html,
        headers: false,
        match_text: true,
        digest: true,
    };

    /// Whether the HTML body is read.
    pub(crate) fn wants_html(&self) -> bool {
        self.body != BodyWanted::None || self.match_text
    }

    /// Whether the plain-text body is needed beside `html`.
    /// With an RTF body too, HTML that shows nothing is as good as none.
    pub(crate) fn wants_text(&self, html: Option<&str>, has_rtf: bool) -> bool {
        if self.digest {
            return true;
        }
        let blank = |html: &str| is_blank(html) || has_rtf && body::shows_nothing(html);
        match self.body {
            BodyWanted::Text => true,
            BodyWanted::Html => self.match_text || html.is_none_or(blank),
            BodyWanted::None => self.match_text,
        }
    }

    /// Whether the RTF body is needed, which is when no other holds text.
    pub(crate) fn wants_rtf(&self, html: Option<&str>, text: Option<&str>, has_rtf: bool) -> bool {
        if self.digest {
            return has_rtf;
        }
        has_rtf
            && self.wants_html()
            && text.is_none_or(is_blank)
            && html.is_none_or(body::shows_nothing)
    }
}

pub(crate) fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// The body `--body` asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BodyWanted {
    /// The HTML converted to text, else the plain text (`docs/SPEC.md`
    /// section 4.11, "Body selection").
    #[default]
    Text,
    /// The HTML decoded but not converted; else as `Text`.
    Html,
    /// No body: none is read, and none is missing.
    None,
}

/// The bodies of a message as read, the HTML decoded.
pub(crate) struct Bodies {
    pub html: Option<String>,
    pub text: Option<String>,
    /// The compressed RTF body, when neither of the others holds text.
    pub rtf: Option<Vec<u8>>,
    /// Whether the message has one.
    pub has_rtf: bool,
    /// Whether it has an HTML or plain-text body property at all.
    pub present: bool,
}

impl Bodies {
    /// Sets `item`'s body, and what matching reads, as `options` ask. The
    /// item's class must be set.
    pub(crate) fn choose(self, options: ParseOptions, item: &mut MsgItem) {
        if options.digest {
            let mut digest = Digest::default();
            digest.text(self.html.as_deref());
            digest.text(self.text.as_deref());
            digest.bytes(self.rtf.as_deref());
            let read = |rtf: &Vec<u8>| rtf::read(rtf).is_some();
            digest.whole &= self.has_rtf == self.rtf.as_ref().is_some_and(read);
            item.bodies = digest.finish();
            return;
        }
        let Self {
            mut html,
            text,
            rtf,
            has_rtf: mut unread_rtf,
            mut present,
        } = self;
        let mut rich = None;
        let mut rich_links = Vec::new();
        if let Some(read) = rtf.as_deref().and_then(rtf::read) {
            unread_rtf = false;
            present = true;
            match read {
                Rtf::Html(source) => html = Some(source),
                // A picture can be a link, with no text.
                Rtf::Text { text, links } => {
                    rich_links = links;
                    if !is_blank(&text) {
                        html = None;
                        rich = Some(text);
                    }
                }
            }
        }
        let class = item.class.as_deref();
        let select = |html: Option<&String>| {
            if let Some(text) = &rich {
                return Body::Rtf(text.clone());
            }
            let html = html.cloned().map(body::Html::Text);
            body::select(html, text.clone(), unread_rtf, None, class, present)
        };
        let mut link_targets = Vec::new();
        if options.match_text {
            link_targets = html.as_deref().map(body::link_targets).unwrap_or_default();
            link_targets.append(&mut rich_links);
        }
        // The HTML as sent, for `--body html`, when it holds more than white
        // space; else that mode falls back to the text body.
        let source = html
            .as_ref()
            .filter(|html| options.body == BodyWanted::Html && !html.trim().is_empty())
            .cloned();
        let text_body = || options.match_text.then(|| select(html.as_ref()));
        let (body, match_body) = match (options.body, source) {
            (BodyWanted::None, _) => (Body::NotRead, text_body()),
            (BodyWanted::Text, _) => (select(html.as_ref()), None),
            (BodyWanted::Html, Some(source)) => (Body::HtmlSource(source), text_body()),
            // With no HTML at all, the fallback is the text body itself,
            // which matching reads from `body`.
            (BodyWanted::Html, None) if html.is_none() => (select(None), None),
            (BodyWanted::Html, None) => (select(None), text_body()),
        };
        item.body = body;
        item.match_body = match_body;
        item.link_targets = link_targets;
    }
}

/// A digest of the parts of a message, each with its length, so that no two
/// lists of parts read as one.
struct Digest {
    hash: Sha256,
    /// Whether every part could be read as it is.
    whole: bool,
}

impl Default for Digest {
    fn default() -> Self {
        Self {
            hash: Sha256::new(),
            whole: true,
        }
    }
}

impl Digest {
    fn bytes(&mut self, part: Option<&[u8]>) {
        self.hash.update([u8::from(part.is_some())]);
        if let Some(part) = part {
            self.hash.update((part.len() as u64).to_le_bytes());
            self.hash.update(part);
        }
    }

    fn text(&mut self, part: Option<&str>) {
        // It stands for bytes that could not be decoded, which can differ.
        let lossy = |part: &str| part.contains(char::REPLACEMENT_CHARACTER);
        self.whole &= !part.is_some_and(lossy);
        self.bytes(part.map(str::as_bytes));
    }

    /// A digest of a part, without which the whole has none.
    fn part(&mut self, part: Option<[u8; 32]>) {
        self.whole &= part.is_some();
        self.bytes(part.as_ref().map(|part| &part[..]));
    }

    fn finish(self) -> Option<[u8; 32]> {
        self.whole.then(|| self.hash.finalize().into())
    }
}

impl MsgItem {
    /// A digest of the message, the same only for two copies that hold the
    /// same: its ID, class, people, subject, time sent, bodies and
    /// attachments with their content, at every level. The time received
    /// and the transport headers are each mailbox's own and are left out. `None` when some of it could
    /// not be read whole. The item must be read with `ParseOptions::DIGEST`.
    pub fn digest(&self) -> Option<[u8; 32]> {
        let mut digest = Digest::default();
        for text in [
            &self.class,
            &self.internet_message_id,
            &self.subject,
            &self.conversation_topic,
        ] {
            digest.text(text.as_deref());
        }
        let sent = self.sent.map(|sent| sent.to_rfc3339());
        digest.text(sent.as_deref());
        let (from, sender) = (self.from.as_slice(), self.sender.as_slice());
        for people in [from, sender, &self.to, &self.cc, &self.bcc] {
            digest.bytes(Some(&(people.len() as u64).to_le_bytes()));
            for person in people {
                digest.text(person.name.as_deref());
                digest.text(person.address.as_deref());
            }
        }
        digest.part(self.bodies);
        digest.bytes(Some(&(self.attachments.len() as u64).to_le_bytes()));
        for attachment in &self.attachments {
            digest.text(attachment.name.as_deref());
            digest.text(attachment.content_type.as_deref());
            digest.bytes(Some(&[u8::from(attachment.embedded)]));
            digest.part(match attachment.message.as_deref() {
                Some(Attached::Read(message)) => message.digest(),
                Some(Attached::Unread { .. }) => None,
                None => attachment.content,
            });
        }
        digest.finish()
    }

    /// Adds a recipient of type `kind`: MAPI_TO 1, MAPI_CC 2, MAPI_BCC 3
    /// (Docs: MS-OXOMSG), with the MAPI_SUBMITTED flag (0x80000000) of a
    /// resend masked off; a missing or other type is listed as To.
    pub(crate) fn add_recipient(&mut self, kind: Option<u32>, mailbox: Mailbox) {
        match kind.map(|kind| kind & 0x0FFF_FFFF) {
            Some(2) => self.cc.push(mailbox),
            Some(3) => self.bcc.push(mailbox),
            _ => self.to.push(mailbox),
        }
    }

    /// An item whose body holds no text, or has none, and that has
    /// attachments, keeps its content in them.
    pub(crate) fn mark_attachment_only(&mut self) {
        if self.attachments.is_empty() {
            return;
        }
        for body in std::iter::once(&mut self.body).chain(self.match_body.as_mut()) {
            if matches!(body, Body::Empty | Body::Missing) {
                *body = Body::AttachmentOnly;
            }
        }
    }
}

/// A sender or recipient: display name and address, either of which may be
/// missing. The address is SMTP when the item has one, else whatever
/// address type it records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mailbox {
    pub name: Option<String>,
    pub address: Option<String>,
}

/// An attachment's name, size and declared content type, and the message
/// when it is one; a file's content is not read here (`attachment` reads
/// one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub name: Option<String>,
    pub size: Option<u64>,
    /// `PidTagAttachMimeTag`, as the sender's client declared it.
    pub content_type: Option<String>,
    /// An embedded message (`PidTagAttachMethod` 5) rather than a file.
    pub embedded: bool,
    /// The embedded message, when `embedded`.
    pub message: Option<Box<Attached>>,
    /// With `ParseOptions::digest`, the SHA-256 of a file's content.
    pub content: Option<[u8; 32]>,
}

/// A message attached to another, or why it was not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attached {
    Read(Box<MsgItem>),
    Unread {
        code: &'static str,
        detail: &'static str,
    },
}

/// How many messages deep one inside another are read.
pub const ATTACHED_LEVELS: usize = 8;

impl Attached {
    pub(crate) const TOO_DEEP: Self = Self::Unread {
        code: "attachedTooDeep",
        detail: "more than eight messages, one attached to another",
    };
}

/// One attachment's content, as `attachment` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentData {
    pub info: AttachmentInfo,
    pub data: Vec<u8>,
}

/// Why `attachment` gives no content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentError {
    /// The item cannot be read.
    Msg(MsgError),
    /// The message has no attachment at that index; holds how many it has.
    NoSuchAttachment(usize),
    /// The path leads through a file, which has no attachments.
    NotAMessage,
    /// An embedded message, which is not a file to write.
    Embedded,
    /// The attachment has no data stream (a link, say).
    NoData,
}

/// Why an item could not be read at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgError {
    /// The bytes are not a Compound File Binary container that can be read.
    CfbInvalid(String),
}

impl MsgError {
    /// The record's `error` code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::CfbInvalid(_) => "cfbInvalid",
        }
    }

    /// The record's `errorDetail`.
    pub fn detail(&self) -> &str {
        match self {
            Self::CfbInvalid(detail) => detail,
        }
    }
}

/// Property ids read (MS-OXPROPS), here and by `crate::pst`.
pub(crate) mod id {
    pub const MESSAGE_CLASS: u16 = 0x001A;
    pub const SUBJECT: u16 = 0x0037;
    pub const CLIENT_SUBMIT_TIME: u16 = 0x0039;
    pub const CONVERSATION_TOPIC: u16 = 0x0070;
    pub const TRANSPORT_MESSAGE_HEADERS: u16 = 0x007D;
    pub const SENT_REPRESENTING_NAME: u16 = 0x0042;
    pub const SENT_REPRESENTING_EMAIL_ADDRESS: u16 = 0x0065;
    pub const SENDER_NAME: u16 = 0x0C1A;
    pub const SENDER_EMAIL_ADDRESS: u16 = 0x0C1F;
    pub const RECIPIENT_TYPE: u16 = 0x0C15;
    pub const MESSAGE_DELIVERY_TIME: u16 = 0x0E06;
    pub const MESSAGE_SIZE: u16 = 0x0E08;
    pub const ATTACH_SIZE: u16 = 0x0E20;
    pub const BODY: u16 = 0x1000;
    pub const RTF_COMPRESSED: u16 = 0x1009;
    pub const HTML: u16 = 0x1013;
    pub const INTERNET_MESSAGE_ID: u16 = 0x1035;
    pub const DISPLAY_NAME: u16 = 0x3001;
    pub const EMAIL_ADDRESS: u16 = 0x3003;
    pub const ATTACH_DATA: u16 = 0x3701;
    pub const ATTACH_FILENAME: u16 = 0x3704;
    pub const ATTACH_METHOD: u16 = 0x3705;
    pub const ATTACH_LONG_FILENAME: u16 = 0x3707;
    pub const ATTACH_MIME_TAG: u16 = 0x370E;
    pub const SMTP_ADDRESS: u16 = 0x39FE;
    pub const INTERNET_CODEPAGE: u16 = 0x3FDE;
    pub const MESSAGE_CODEPAGE: u16 = 0x3FFD;
    pub const SENDER_SMTP_ADDRESS: u16 = 0x5D01;
    pub const SENT_REPRESENTING_SMTP_ADDRESS: u16 = 0x5D02;
}

/// The mailbox of a display name and an address property, SMTP first
/// (MS-OXPROPS), or `None` when the item has neither.
fn mailbox(message: &mut Props<'_, '_>, name: u16, smtp: u16, address: u16) -> Option<Mailbox> {
    let name = message.string(name);
    let address = message.string(smtp).or_else(|| message.string(address));
    (name.is_some() || address.is_some()).then_some(Mailbox { name, address })
}

/// Reads one `.msg` from memory, with its body as text.
pub fn parse_msg(bytes: &[u8]) -> Result<MsgItem, MsgError> {
    parse_msg_with(bytes, ParseOptions::default())
}

/// Reads one `.msg` from memory, as `options` ask.
pub fn parse_msg_with(bytes: &[u8], options: ParseOptions) -> Result<MsgItem, MsgError> {
    read_message(&mut Container::open(bytes)?, "", options, 0, None)
}

/// The path of `name` in `storage`, "" for the root.
fn within(storage: &str, name: &str) -> String {
    match storage {
        "" => name.to_owned(),
        _ => format!("{storage}/{name}"),
    }
}

/// The message in `storage`: the item itself ("", level 0) or, below it,
/// one attached to another.
fn read_message(
    container: &mut Container<'_>,
    storage: &str,
    options: ParseOptions,
    level: usize,
    outer_codepage: Option<u32>,
) -> Result<MsgItem, MsgError> {
    let header = match level {
        0 => Header::Message,
        _ => Header::Attached,
    };
    let mut message = Props::open(container, storage, header)?;
    // The code page of 8-bit strings in the message (Docs: MS-OXMSG
    // 2.1.2); windows-1252 when absent.
    // An attached message without one has that of the message it is in.
    let string_codepage = message.long(id::MESSAGE_CODEPAGE).or(outer_codepage);
    message.set_string_codepage(string_codepage);
    let class = message.string(id::MESSAGE_CLASS);
    let sender = mailbox(
        &mut message,
        id::SENDER_NAME,
        id::SENDER_SMTP_ADDRESS,
        id::SENDER_EMAIL_ADDRESS,
    );
    let from = mailbox(
        &mut message,
        id::SENT_REPRESENTING_NAME,
        id::SENT_REPRESENTING_SMTP_ADDRESS,
        id::SENT_REPRESENTING_EMAIL_ADDRESS,
    )
    .or_else(|| sender.clone());
    let internet_codepage = message.long(id::INTERNET_CODEPAGE);
    // Each body stream is read at most once, and only when a body made
    // from it may be wanted, as without matching: every read counts against
    // the container's budget of twice the item's size, and a stream that
    // cannot be read fails the item. The HTML is decoded once.
    let html = options
        .wants_html()
        .then(|| message.html(id::HTML))
        .flatten()
        .map(|html| body::decode_html(html, internet_codepage));
    let has_rtf = message.exists(id::RTF_COMPRESSED);
    let text = options
        .wants_text(html.as_deref(), has_rtf)
        .then(|| message.string(id::BODY))
        .flatten();
    let wants_rtf = options.wants_rtf(html.as_deref(), text.as_deref(), has_rtf);
    let mut bodies = Bodies {
        html,
        text,
        rtf: None,
        has_rtf,
        present: message.exists(id::BODY) || message.exists(id::HTML),
    };
    let headers = options
        .headers
        .then(|| message.string(id::TRANSPORT_MESSAGE_HEADERS))
        .flatten();
    let mut item = MsgItem {
        subject: message.string(id::SUBJECT),
        conversation_topic: message.string(id::CONVERSATION_TOPIC),
        internet_message_id: message.string(id::INTERNET_MESSAGE_ID),
        from,
        sender,
        sent: message.time(id::CLIENT_SUBMIT_TIME),
        received: message.time(id::MESSAGE_DELIVERY_TIME),
        headers,
        class,
        ..MsgItem::default()
    };
    let mut whole = !options.digest || message.whole();
    let counts = message.counts;
    drop(message);

    for name in container.children(storage, "__recip_version1.0_#") {
        let mut recipient = Props::open(container, &within(storage, &name), Header::Recipient)?;
        recipient.set_string_codepage(string_codepage);
        let mailbox = Mailbox {
            name: recipient.string(id::DISPLAY_NAME),
            address: recipient
                .string(id::SMTP_ADDRESS)
                .or_else(|| recipient.string(id::EMAIL_ADDRESS)),
        };
        item.add_recipient(recipient.long(id::RECIPIENT_TYPE), mailbox);
        whole &= !options.digest || recipient.whole();
    }
    let attachments: Vec<String> = container
        .children(storage, ATTACHMENT_PREFIX)
        .iter()
        .map(|name| within(storage, name))
        .collect();
    for attachment in &attachments {
        let mut info = attachment_info(container, attachment, string_codepage)?;
        if options.digest {
            whole &= Props::open(container, attachment, Header::Attachment)?.whole();
        }
        if options.digest && !info.embedded {
            let data = container.stream(attachment, ATTACHMENT_DATA);
            info.content = data.map(|data| Sha256::digest(data).into());
        }
        item.attachments.push(info);
    }
    if container.unreadable() {
        return Err(MsgError::CfbInvalid(
            "a property stream of the item could not be read in full".into(),
        ));
    }
    // After all else, so that one that takes what is left of the item's
    // budget costs only itself.
    if wants_rtf {
        let mut message = Props::open(container, storage, header)?;
        bodies.rtf = message.optional_binary(id::RTF_COMPRESSED);
    }
    bodies.choose(options, &mut item);
    let held = [
        item.to.len() + item.cc.len() + item.bcc.len(),
        attachments.len(),
    ];
    whole &= counts.is_none_or(|counts| held == counts.map(|count| count as usize));
    if !whole {
        item.bodies = None;
    }
    // Last, so that a message that cannot be read, or that takes what is
    // left of the item's budget, costs nothing of the one that holds it.
    let attached = item.attachments.iter_mut().zip(&attachments);
    for (info, attachment) in attached.filter(|(info, _)| info.embedded) {
        info.message = Some(Box::new(read_attached(
            container,
            attachment,
            options,
            level,
            string_codepage,
        )));
    }
    item.mark_attachment_only();
    Ok(item)
}

/// The message that the attachment in `storage` holds, `level` messages
/// below the item.
fn read_attached(
    container: &mut Container<'_>,
    storage: &str,
    options: ParseOptions,
    level: usize,
    codepage: Option<u32>,
) -> Attached {
    if level >= ATTACHED_LEVELS {
        return Attached::TOO_DEEP;
    }
    let storage = within(storage, ATTACHED_MESSAGE);
    let unread = |detail| Attached::Unread {
        code: "cfbInvalid",
        detail,
    };
    if !container.has_storage(&storage) {
        return unread("the attached message is not in the item");
    }
    let options = ParseOptions {
        headers: false,
        ..options
    };
    match read_message(container, &storage, options, level + 1, codepage) {
        Ok(message) => Attached::Read(Box::new(message)),
        Err(MsgError::CfbInvalid(_)) => {
            container.forgive();
            unread("the attached message could not be read in full")
        }
    }
}

/// The prefix of an attachment's storage; `children` sorts them, so the
/// index of an attachment is the same here and in `attachment`.
const ATTACHMENT_PREFIX: &str = "__attach_version1.0_#";

/// The data stream of an attachment by value (`PidTagAttachDataBinary`).
const ATTACHMENT_DATA: &str = "__substg1.0_37010102";

/// The storage of an attached message in its attachment's (Docs: MS-OXMSG
/// 2.2.2.1), `PidTagAttachDataObject`.
const ATTACHED_MESSAGE: &str = "__substg1.0_3701000D";

/// One attachment's properties, from its storage.
fn attachment_info(
    container: &mut Container<'_>,
    storage: &str,
    string_codepage: Option<u32>,
) -> Result<AttachmentInfo, MsgError> {
    let mut attachment = Props::open(container, storage, Header::Attachment)?;
    attachment.set_string_codepage(string_codepage);
    let mut info = AttachmentInfo {
        name: attachment
            .string(id::ATTACH_LONG_FILENAME)
            .or_else(|| attachment.string(id::ATTACH_FILENAME)),
        size: attachment.long(id::ATTACH_SIZE).map(u64::from),
        content_type: attachment.string(id::ATTACH_MIME_TAG),
        // ATTACH_EMBEDDED_MSG (Docs: MS-OXCMSG 2.2.2.9).
        embedded: attachment.long(id::ATTACH_METHOD) == Some(5),
        message: None,
        content: None,
    };
    drop(attachment);
    // Exported attachments carry no PidTagAttachSize (Observed), so the
    // length of the data stream stands in for it.
    if info.size.is_none() {
        info.size = container.stream_len(storage, ATTACHMENT_DATA);
    }
    Ok(info)
}

/// The storages of the attachments of the message at `path`: an
/// attachment's index, then an index in the message it is, and so on; and
/// the code page of its 8-bit strings.
fn attachments_at(
    container: &mut Container<'_>,
    path: &[usize],
) -> Result<(Vec<String>, Option<u32>), AttachmentError> {
    let unreadable = || {
        let detail = "the item could not be read in full";
        AttachmentError::Msg(MsgError::CfbInvalid(detail.into()))
    };
    let codepage = |container: &mut Container<'_>, message: &str, header| {
        let message = Props::open(container, message, header).map_err(AttachmentError::Msg)?;
        Ok::<_, AttachmentError>(message.long(id::MESSAGE_CODEPAGE))
    };
    let mut string_codepage = codepage(container, "", Header::Message)?;
    let mut message = String::new();
    let mut found = container.children("", ATTACHMENT_PREFIX);
    for index in path {
        if container.unreadable() {
            return Err(unreadable());
        }
        let name = found
            .get(*index)
            .ok_or(AttachmentError::NoSuchAttachment(found.len()))?;
        let storage = within(&message, name);
        let method = Props::open(container, &storage, Header::Attachment)
            .map_err(AttachmentError::Msg)?
            .long(id::ATTACH_METHOD);
        if container.unreadable() {
            return Err(unreadable());
        }
        message = within(&storage, ATTACHED_MESSAGE);
        if method != Some(5) || !container.has_storage(&message) {
            return Err(AttachmentError::NotAMessage);
        }
        found = container.children(&message, ATTACHMENT_PREFIX);
        string_codepage = codepage(container, &message, Header::Attached)?.or(string_codepage);
    }
    if container.unreadable() {
        return Err(unreadable());
    }
    let found = found.iter().map(|name| within(&message, name)).collect();
    Ok((found, string_codepage))
}

/// How many attachments the message at `path` in one `.msg` has, without
/// reading any of them; the item itself is at `[]`.
pub fn attachment_count(bytes: &[u8], path: &[usize]) -> Result<usize, AttachmentError> {
    let mut container = Container::open(bytes).map_err(AttachmentError::Msg)?;
    Ok(attachments_at(&mut container, path)?.0.len())
}

/// Reads attachment `index` (in the order `parse_msg` lists them) of the
/// message at `path` in one `.msg` from memory, with its content.
pub fn attachment(
    bytes: &[u8],
    path: &[usize],
    index: usize,
) -> Result<AttachmentData, AttachmentError> {
    let mut container = Container::open(bytes).map_err(AttachmentError::Msg)?;
    let (storages, string_codepage) = attachments_at(&mut container, path)?;
    let Some(storage) = storages.get(index) else {
        return Err(AttachmentError::NoSuchAttachment(storages.len()));
    };
    let info =
        attachment_info(&mut container, storage, string_codepage).map_err(AttachmentError::Msg)?;
    if container.unreadable() {
        return Err(AttachmentError::Msg(MsgError::CfbInvalid(
            "the attachment's properties could not be read in full".into(),
        )));
    }
    if info.embedded {
        return Err(AttachmentError::Embedded);
    }
    let data = container.stream(storage, ATTACHMENT_DATA);
    if container.unreadable() {
        return Err(AttachmentError::Msg(MsgError::CfbInvalid(
            "the attachment's data could not be read in full".into(),
        )));
    }
    let data = data.ok_or(AttachmentError::NoData)?;
    Ok(AttachmentData { info, data })
}

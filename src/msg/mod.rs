//! Reading Outlook `.msg` files (`docs/SPEC.md` sections 4.11 and 7.7):
//! the Compound File Binary container (`cfbread`), the MAPI properties of
//! MS-OXMSG (`props`) and the body selection (`body`). Everything here is
//! pure: it reads bytes already in memory and touches no file or network.

pub mod body;
pub mod cfbread;
pub mod props;

use chrono::{DateTime, Utc};

use body::Body;
use cfbread::Container;
use props::{Header, Props};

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

/// A sender or recipient: display name and address, either of which may be
/// missing. The address is SMTP when the item has one, else whatever
/// address type it records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mailbox {
    pub name: Option<String>,
    pub address: Option<String>,
}

/// An attachment's name, size and declared content type; its content is
/// not read here (`attachment` reads one).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentInfo {
    pub name: Option<String>,
    pub size: Option<u64>,
    /// `PidTagAttachMimeTag`, as the sender's client declared it.
    pub content_type: Option<String>,
    /// An embedded message (`PidTagAttachMethod` 5) rather than a file.
    pub embedded: bool,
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
    /// The item has no attachment at that index; holds how many it has.
    NoSuchAttachment(usize),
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

/// Property ids read (MS-OXPROPS).
mod id {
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
    pub const ATTACH_SIZE: u16 = 0x0E20;
    pub const BODY: u16 = 0x1000;
    pub const RTF_COMPRESSED: u16 = 0x1009;
    pub const HTML: u16 = 0x1013;
    pub const INTERNET_MESSAGE_ID: u16 = 0x1035;
    pub const DISPLAY_NAME: u16 = 0x3001;
    pub const EMAIL_ADDRESS: u16 = 0x3003;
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
    let mut container = Container::open(bytes)?;
    let mut message = Props::open(&mut container, "", Header::Message)?;
    // The code page of 8-bit strings in the message (Docs: MS-OXMSG
    // 2.1.2); windows-1252 when absent.
    let string_codepage = message.long(id::MESSAGE_CODEPAGE);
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
    // Each body stream is read once, whatever is made of it: every read
    // counts against the container's budget of twice the item's size.
    let streams = (options.body != BodyWanted::None || options.match_text).then(|| Streams {
        html: message.html(id::HTML),
        text: message.string(id::BODY),
        rtf: message.exists(id::RTF_COMPRESSED),
        present: message.exists(id::BODY) || message.exists(id::HTML),
        internet_codepage,
        class: class.clone(),
    });
    let body = match &streams {
        Some(streams) if options.body != BodyWanted::None => streams.body(options.body),
        _ => Body::NotRead,
    };
    let match_body = streams
        .as_ref()
        .filter(|_| options.match_text && options.body != BodyWanted::Text)
        .map(|streams| streams.body(BodyWanted::Text));
    let link_targets = match &streams {
        Some(Streams {
            html: Some(html), ..
        }) if options.match_text => {
            body::link_targets(&body::decode_html(html.clone(), internet_codepage))
        }
        _ => Vec::new(),
    };
    drop(streams);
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
        body,
        headers,
        match_body,
        link_targets,
        class,
        ..MsgItem::default()
    };
    drop(message);

    for storage in container.children("", "__recip_version1.0_#") {
        let mut recipient = Props::open(&mut container, &storage, Header::Recipient)?;
        recipient.set_string_codepage(string_codepage);
        let mailbox = Mailbox {
            name: recipient.string(id::DISPLAY_NAME),
            address: recipient
                .string(id::SMTP_ADDRESS)
                .or_else(|| recipient.string(id::EMAIL_ADDRESS)),
        };
        // MAPI_TO 1, MAPI_CC 2, MAPI_BCC 3 (Docs: MS-OXOMSG), with the
        // MAPI_SUBMITTED flag (0x80000000) of a resend masked off; a missing
        // or other type is listed as To.
        match recipient
            .long(id::RECIPIENT_TYPE)
            .map(|kind| kind & 0x0FFF_FFFF)
        {
            Some(2) => item.cc.push(mailbox),
            Some(3) => item.bcc.push(mailbox),
            _ => item.to.push(mailbox),
        }
    }
    for storage in container.children("", ATTACHMENT_PREFIX) {
        let info = attachment_info(&mut container, &storage, string_codepage)?;
        item.attachments.push(info);
    }
    if container.unreadable() {
        return Err(MsgError::CfbInvalid(
            "a property stream of the item could not be read in full".into(),
        ));
    }
    // An item whose body holds no text, or has none, and that has
    // attachments, keeps its content in them.
    if !item.attachments.is_empty() {
        for body in std::iter::once(&mut item.body).chain(item.match_body.as_mut()) {
            if matches!(body, Body::Empty | Body::Missing) {
                *body = Body::AttachmentOnly;
            }
        }
    }
    Ok(item)
}

/// The body streams of a message, read once.
struct Streams {
    html: Option<body::Html>,
    text: Option<String>,
    rtf: bool,
    present: bool,
    internet_codepage: Option<u32>,
    class: Option<String>,
}

impl Streams {
    /// The body `wanted` (not `BodyWanted::None`), or why there is none
    /// (`docs/SPEC.md` section 4.11, "Body selection").
    fn body(&self, wanted: BodyWanted) -> Body {
        // An HTML body with no text is passed over, as `select` does.
        let source = match (wanted, &self.html) {
            (BodyWanted::Html, Some(html)) => {
                Some(body::decode_html(html.clone(), self.internet_codepage))
                    .filter(|source| !source.trim().is_empty())
            }
            _ => None,
        };
        match source {
            Some(source) => Body::HtmlSource(source),
            None => body::select(
                self.html.clone().filter(|_| wanted != BodyWanted::Html),
                self.text.clone(),
                self.rtf,
                self.internet_codepage,
                self.class.as_deref(),
                self.present,
            ),
        }
    }
}

/// The prefix of an attachment's storage; `children` sorts them, so the
/// index of an attachment is the same here and in `attachment`.
const ATTACHMENT_PREFIX: &str = "__attach_version1.0_#";

/// The data stream of an attachment by value (`PidTagAttachDataBinary`).
const ATTACHMENT_DATA: &str = "__substg1.0_37010102";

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
    };
    drop(attachment);
    // Exported attachments carry no PidTagAttachSize (Observed), so the
    // length of the data stream stands in for it.
    if info.size.is_none() {
        info.size = container.stream_len(storage, ATTACHMENT_DATA);
    }
    Ok(info)
}

/// How many attachments one `.msg` has, without reading any of them.
pub fn attachment_count(bytes: &[u8]) -> Result<usize, MsgError> {
    let container = Container::open(bytes)?;
    Ok(container.children("", ATTACHMENT_PREFIX).len())
}

/// Reads attachment `index` (in the order `parse_msg` lists them) of one
/// `.msg` from memory, with its content.
pub fn attachment(bytes: &[u8], index: usize) -> Result<AttachmentData, AttachmentError> {
    let mut container = Container::open(bytes).map_err(AttachmentError::Msg)?;
    let message = Props::open(&mut container, "", Header::Message).map_err(AttachmentError::Msg)?;
    let string_codepage = message.long(id::MESSAGE_CODEPAGE);
    drop(message);
    let storages = container.children("", ATTACHMENT_PREFIX);
    let Some(storage) = storages.get(index) else {
        return Err(AttachmentError::NoSuchAttachment(storages.len()));
    };
    let info =
        attachment_info(&mut container, storage, string_codepage).map_err(AttachmentError::Msg)?;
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

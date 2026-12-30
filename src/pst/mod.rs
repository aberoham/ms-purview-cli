//! Reading Personal Storage Table files, the `.pst` files of a PST export
//! (`docs/SPEC.md` section 4.12; MS-PST revision 11.2, Docs): the node
//! database (`ndb`), the property and table layer (`ltp`) and, here, the
//! folders, messages, recipients and attachments. It only reads, and reads
//! only Unicode files, which are what Purview writes (Observed).
//!
//! A file is hostile until shown otherwise. Every walk ends, because levels
//! must fall and nothing is visited twice, and every byte is charged to a
//! budget before it is read: the walk's, in proportion to the file, or the
//! item's own. What cannot be read is an error or a count, never a gap.

mod crypt;
mod ltp;
mod ndb;

use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{Read, Seek};
use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::msg::body::{decode_html, Html};
use crate::msg::{
    self, id, Attached, AttachmentData, AttachmentInfo, BodyWanted, Mailbox, MsgItem, ParseOptions,
    ATTACHED_LEVELS,
};
pub use crypt::Crypt;
use ltp::{Properties, Table};
use ndb::{Budget, Ndb, Node, SubNodes};

/// Why something in a `.pst` could not be read. The texts are fixed: none
/// holds anything from the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PstError {
    /// The bytes are damaged, or are not what the format allows.
    Unreadable(&'static str),
    /// A kind of file this reader does not read.
    Unsupported(&'static str),
    /// More bytes than the budget allows.
    TooLarge,
    /// The file could not be read from disk.
    Io(std::io::ErrorKind),
}

/// The most folders and items one `.pst` may list, and the deepest folder.
/// The largest file measured held a few thousand items, seven folders deep
/// (Observed).
pub const MAX_FOLDERS: usize = 100_000;
pub const MAX_ITEMS: usize = 5_000_000;
const MAX_DEPTH: usize = 64;

/// The kinds of node, the low five bits of a node's id.
const FOLDER: u32 = 0x02;
const SEARCH_FOLDER: u32 = 0x03;
const MESSAGE: u32 = 0x04;
const ATTACHMENT: u32 = 0x05;
const HIDDEN_MESSAGE: u32 = 0x08;
const HIERARCHY_TABLE: u32 = 0x0D;
const CONTENTS_TABLE: u32 = 0x0E;
const ASSOCIATED_TABLE: u32 = 0x0F;
const ATTACHMENT_TABLE: u32 = 0x11;
const RECIPIENT_TABLE: u32 = 0x12;
/// The root folder.
const ROOT_FOLDER: u32 = 0x122;

fn kind(nid: u32) -> u32 {
    nid & 0x1F
}

/// The node of the same object with another kind.
fn sibling(nid: u32, kind: u32) -> u32 {
    (nid & !0x1F) | kind
}

/// One item as its folder's table lists it; its content is not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub nid: u32,
    /// Its folder's path from the root, `/` between names; `None` for an
    /// item no folder that could be read lists.
    pub folder: Option<Arc<str>>,
    pub class: Option<Arc<str>>,
    pub size: Option<u32>,
    pub delivered: Option<DateTime<Utc>>,
}

impl PstError {
    /// Whether the file cannot be walked further, rather than one folder of
    /// it being damaged.
    fn ends_the_walk(self) -> bool {
        matches!(self, Self::Io(_) | Self::TooLarge)
    }
}

/// Every item of a `.pst`, and what stood in the way of a complete list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Folders depth first, each folder's items before its sub-folders',
    /// in the order the tables hold them; then the items in no folder.
    pub items: Vec<Listed>,
    /// Folders whose name or tables could not be read in full. Their items
    /// are at the end of `items`, with no folder.
    pub folders_unread: usize,
    /// Rows of folders that name an item listed already, which is one item
    /// however many rows it has, or something that is not an item.
    pub rows_skipped: usize,
    /// Items kept out of sight by the program that made them, such as a
    /// folder's settings; they are counted and not listed.
    pub hidden: usize,
}

/// A message's properties, read and owned, before its body is chosen.
#[derive(Debug, Clone, Default)]
pub struct RawItem {
    item: MsgItem,
    html: Option<Html>,
    text: Option<String>,
    rtf: Option<Vec<u8>>,
    has_rtf: bool,
    has_body: bool,
    codepage: Option<u32>,
    /// The messages attached to it, each by its place in `item`'s
    /// attachments.
    attached: Vec<(usize, Result<Box<RawItem>, Attached>)>,
}

/// What an attachment takes of the item's budget beside what is read of it:
/// about what its record does.
const ATTACHMENT_COST: u64 = 512;

impl RawItem {
    /// The item, with the body `options` ask for: the slow part, which needs
    /// no file. `options` must be those the item was read with.
    pub fn finish(self, options: ParseOptions) -> MsgItem {
        let html = self.html.map(|html| decode_html(html, self.codepage));
        let bodies = msg::Bodies {
            html,
            text: self.text,
            rtf: self.rtf,
            has_rtf: self.has_rtf,
            present: self.has_body,
        };
        let mut item = self.item;
        bodies.choose(options, &mut item);
        for (index, attached) in self.attached {
            let attached = attached.map_or_else(
                |unread| unread,
                |raw| Attached::Read(Box::new((*raw).finish(options))),
            );
            item.attachments[index].message = Some(Box::new(attached));
        }
        item.mark_attachment_only();
        item
    }
}

/// Why an attachment gives no content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentError {
    Pst(PstError),
    /// The message has no attachment at that index; holds how many it has.
    NoSuchAttachment(usize),
    /// The path leads through a file, which has no attachments.
    NotAMessage,
    /// An attached message, which is an item and not a file.
    Embedded,
    /// No data: a link to a file, say.
    NoData,
}

impl From<PstError> for AttachmentError {
    fn from(error: PstError) -> Self {
        Self::Pst(error)
    }
}

/// An open `.pst`.
pub struct Pst<R> {
    ndb: Ndb<R>,
    len: u64,
}

impl<R: Read + Seek> Pst<R> {
    /// Opens a file of `len` bytes, checking its header alone.
    pub fn open(input: R, len: u64) -> Result<Self, PstError> {
        Ok(Self {
            ndb: Ndb::open(input, len)?,
            len,
        })
    }

    /// Lists every item, reading no message. A folder that cannot be read
    /// does not end the walk: every item in the file is found from the
    /// file's own index too.
    pub fn list(&mut self) -> Result<Listing, PstError> {
        // An honest file's folders and tables are part of it, and no block
        // of them is read more than a few times.
        let budget = &mut Budget::new(self.len.saturating_mul(4).saturating_add(16 << 20));
        let mut listing = Listing::default();
        let mut classes: HashSet<Arc<str>> = HashSet::new();
        let mut listed = HashSet::new();
        let mut associated: HashSet<u32> = HashSet::new();
        let mut seen = HashSet::from([ROOT_FOLDER]);
        let mut left: Vec<(u32, Option<Arc<str>>, usize)> = vec![(ROOT_FOLDER, None, 0)];
        while let Some((nid, parent, depth)) = left.pop() {
            let path = match self.folder_path(nid, parent.as_deref(), budget) {
                Ok(path) => path,
                Err(error) if error.ends_the_walk() => return Err(error),
                Err(_) => {
                    listing.folders_unread += 1;
                    continue;
                }
            };
            let mut whole = true;
            let room = MAX_ITEMS - listing.items.len();
            match self.contents(nid, &path, room, &mut classes, &mut listed, budget) {
                Ok((items, skipped)) => {
                    listing.items.extend(items);
                    listing.rows_skipped += skipped;
                }
                Err(error) if error.ends_the_walk() => return Err(error),
                Err(_) => whole = false,
            }
            match self.associated(nid, budget) {
                Ok(ids) => associated.extend(ids),
                Err(error) if error.ends_the_walk() => return Err(error),
                Err(_) => whole = false,
            }
            match self.children(nid, budget) {
                Ok(children) => {
                    let mut next = Vec::new();
                    for child in children {
                        if kind(child) == SEARCH_FOLDER {
                            continue;
                        }
                        if kind(child) != FOLDER
                            || depth + 1 > MAX_DEPTH
                            || seen.len() >= MAX_FOLDERS
                            || !seen.insert(child)
                        {
                            whole = false;
                            continue;
                        }
                        next.push((child, Some(path.clone()), depth + 1));
                    }
                    left.extend(next.into_iter().rev());
                }
                Err(error) if error.ends_the_walk() => return Err(error),
                Err(_) => whole = false,
            }
            listing.folders_unread += usize::from(!whole);
        }
        // Every message in the file, in id order, that no folder gave, and
        // every folder that no folder led to.
        let mut loose = Vec::new();
        let (hidden, unread) = (&mut listing.hidden, &mut listing.folders_unread);
        let mut nodes = 0_usize;
        self.ndb.every_node(|nid| match kind(nid) {
            MESSAGE if !listed.contains(&nid) => {
                nodes += 1;
                if nodes <= MAX_ITEMS {
                    loose.push(nid);
                }
            }
            HIDDEN_MESSAGE => {
                associated.remove(&nid);
                *hidden += 1;
            }
            FOLDER if !seen.contains(&nid) => *unread += 1,
            _ => {}
        })?;
        // Those a folder lists and the file does not hold.
        *hidden += associated.len();
        if listing.items.len() + nodes > MAX_ITEMS {
            return Err(PstError::TooLarge);
        }
        listing.items.extend(loose.into_iter().map(|nid| Listed {
            nid,
            folder: None,
            class: None,
            size: None,
            delivered: None,
        }));
        Ok(listing)
    }

    /// The path of folder `nid` in `parent`. The root's own name is left
    /// out, so a folder at the top is just its name.
    fn folder_path(
        &mut self,
        nid: u32,
        parent: Option<&str>,
        budget: &mut Budget,
    ) -> Result<Arc<str>, PstError> {
        let node = self.node(nid)?;
        if nid == ROOT_FOLDER {
            return Ok("".into());
        }
        let mut folder = Properties::open(&mut self.ndb, node, budget)?;
        let name = folder.string(&mut self.ndb, id::DISPLAY_NAME, budget)?;
        // Every folder has a name (MS-PST 2.4.4.1.1); a path without it
        // would name another folder.
        let name = name.ok_or(PstError::Unreadable("a folder has no name"))?;
        let parent = parent.unwrap_or_default();
        // A deep chain of long names is charged for the text it makes.
        budget.charge((parent.len() + name.len()) as u64)?;
        Ok(if parent.is_empty() {
            name.into()
        } else {
            format!("{parent}/{name}").into()
        })
    }

    fn node(&mut self, nid: u32) -> Result<Node, PstError> {
        let node = self.ndb.node(nid)?;
        node.ok_or(PstError::Unreadable("a node is not in the file's index"))
    }

    fn children(&mut self, nid: u32, budget: &mut Budget) -> Result<Vec<u32>, PstError> {
        let node = self.node(sibling(nid, HIERARCHY_TABLE))?;
        Table::open(&mut self.ndb, node, budget)?.checked_ids(&mut self.ndb, budget)
    }

    /// The hidden items the folder's other table lists, such as its rules and
    /// views; none when it has no such table.
    fn associated(&mut self, nid: u32, budget: &mut Budget) -> Result<Vec<u32>, PstError> {
        match self.ndb.node(sibling(nid, ASSOCIATED_TABLE))? {
            Some(node) => {
                Table::open(&mut self.ndb, node, budget)?.checked_ids(&mut self.ndb, budget)
            }
            None => Ok(Vec::new()),
        }
    }

    /// The items the folder's table lists, all of them or none, and how many
    /// of its rows name an item listed already, or something that is not an
    /// item; more than `room` rows are `TooLarge`.
    fn contents(
        &mut self,
        nid: u32,
        path: &Arc<str>,
        room: usize,
        classes: &mut HashSet<Arc<str>>,
        listed: &mut HashSet<u32>,
        budget: &mut Budget,
    ) -> Result<(Vec<Listed>, usize), PstError> {
        let node = self.node(sibling(nid, CONTENTS_TABLE))?;
        let mut table = Table::open(&mut self.ndb, node, budget)?;
        let ids = table.ids().to_vec();
        if ids.len() > room {
            return Err(PstError::TooLarge);
        }
        budget.charge((ids.len() * size_of::<Listed>()) as u64)?;
        let mut items = Vec::with_capacity(ids.len());
        let mut skipped = 0;
        let mut own = HashSet::with_capacity(ids.len());
        for (index, nid) in ids.into_iter().enumerate() {
            if kind(nid) != MESSAGE || listed.contains(&nid) || !own.insert(nid) {
                skipped += 1;
                continue;
            }
            let row = table.row(&mut self.ndb, index, budget)?;
            let class = table.string(&mut self.ndb, &row, id::MESSAGE_CLASS, budget)?;
            let class = class.map(|class| match classes.get(class.as_str()) {
                Some(known) => known.clone(),
                None => {
                    let class: Arc<str> = class.into();
                    classes.insert(class.clone());
                    class
                }
            });
            items.push(Listed {
                nid,
                folder: Some(path.clone()),
                class,
                size: table.long(&row, id::MESSAGE_SIZE),
                delivered: table.time(&row, id::MESSAGE_DELIVERY_TIME),
            });
        }
        listed.extend(own);
        Ok((items, skipped))
    }

    /// Item `nid`'s Internet message ID, reading nothing else of it.
    pub fn message_id(&mut self, nid: u32, max: u64) -> Result<Option<String>, PstError> {
        let budget = &mut Budget::new(max);
        let node = self.node(nid)?;
        let mut message = Properties::open(&mut self.ndb, node, budget)?;
        message.set_codepage(message.long(id::MESSAGE_CODEPAGE));
        message.string(&mut self.ndb, id::INTERNET_MESSAGE_ID, budget)
    }

    /// Reads item `nid`, or the message attached to it at `path`: an
    /// attachment's index, then an index in that message, and so on. At most
    /// `max` bytes are read.
    pub fn item(
        &mut self,
        nid: u32,
        path: &[usize],
        options: ParseOptions,
        max: u64,
    ) -> Result<RawItem, AttachmentError> {
        let budget = &mut Budget::new(max);
        let (node, codepage) = self.message_at(nid, path, budget)?;
        Ok(self.message(node, options, (path.len(), codepage), budget)?)
    }

    /// How many attachments the message at `path` in item `nid` has.
    pub fn attachment_count(
        &mut self,
        nid: u32,
        path: &[usize],
        max: u64,
    ) -> Result<usize, AttachmentError> {
        let budget = &mut Budget::new(max);
        let (node, _) = self.message_at(nid, path, budget)?;
        let message = Properties::open(&mut self.ndb, node, budget)?;
        Ok(self.attachments(&message.sub, budget)?.len())
    }

    /// One attachment's content: the last index of `path`, in the message
    /// the indexes before it lead to.
    pub fn attachment(
        &mut self,
        nid: u32,
        path: &[usize],
        index: usize,
        max: u64,
    ) -> Result<AttachmentData, AttachmentError> {
        let budget = &mut Budget::new(max);
        let (node, mut codepage) = self.message_at(nid, path, budget)?;
        let (mut attachment, info) = self.attachment_at(node, index, &mut codepage, budget)?;
        if info.embedded {
            return Err(AttachmentError::Embedded);
        }
        let data = attachment.binary(&mut self.ndb, id::ATTACH_DATA, budget)?;
        let data = data.ok_or(AttachmentError::NoData)?;
        Ok(AttachmentData { info, data })
    }

    /// The message at `path`, and the code page of the one that holds it.
    fn message_at(
        &mut self,
        nid: u32,
        path: &[usize],
        budget: &mut Budget,
    ) -> Result<(Node, Option<u32>), AttachmentError> {
        if kind(nid) != MESSAGE {
            return Err(PstError::Unreadable("the number is not an item's").into());
        }
        let mut node = self.node(nid)?;
        let mut codepage = None;
        for index in path {
            let (mut attachment, info) = self.attachment_at(node, *index, &mut codepage, budget)?;
            if !info.embedded {
                return Err(AttachmentError::NotAMessage);
            }
            let inner = attachment.object(&mut self.ndb, id::ATTACH_DATA, budget)?;
            node = inner.ok_or(AttachmentError::NotAMessage)?;
        }
        Ok((node, codepage))
    }

    fn attachment_at(
        &mut self,
        message: Node,
        index: usize,
        codepage: &mut Option<u32>,
        budget: &mut Budget,
    ) -> Result<(Properties, AttachmentInfo), AttachmentError> {
        let message = Properties::open(&mut self.ndb, message, budget)?;
        *codepage = message.long(id::MESSAGE_CODEPAGE).or(*codepage);
        let nodes = self.attachments(&message.sub, budget)?;
        let node = nodes
            .get(index)
            .ok_or(AttachmentError::NoSuchAttachment(nodes.len()))?;
        let mut info = AttachmentInfo::default();
        let attachment = self.attachment_info(*node, *codepage, &mut info, budget)?;
        Ok((attachment, info))
    }

    /// A message's attachments, in the order its table lists them, then any
    /// the table leaves out.
    fn attachments(&mut self, sub: &SubNodes, budget: &mut Budget) -> Result<Vec<Node>, PstError> {
        let mut ids = match only(sub, ATTACHMENT_TABLE)? {
            Some(node) => {
                let table = Table::open(&mut self.ndb, node, budget)?;
                table.checked_ids(&mut self.ndb, budget)?
            }
            None => Vec::new(),
        };
        let mut seen: HashSet<u32> = ids.iter().copied().collect();
        if seen.len() != ids.len() {
            return Err(PstError::Unreadable("an item lists an attachment twice"));
        }
        ids.extend(
            sub.keys()
                .copied()
                .filter(|nid| kind(*nid) == ATTACHMENT && seen.insert(*nid)),
        );
        ids.iter()
            .map(|nid| sub.get(nid).copied())
            .collect::<Option<_>>()
            .ok_or(PstError::Unreadable("an attachment's data is missing"))
    }

    /// Fills `info` as far as the attachment at `node` can be read.
    fn attachment_info(
        &mut self,
        node: Node,
        codepage: Option<u32>,
        info: &mut AttachmentInfo,
        budget: &mut Budget,
    ) -> Result<Properties, PstError> {
        let ndb = &mut self.ndb;
        let mut attachment = Properties::open(ndb, node, budget)?;
        attachment.set_codepage(codepage);
        info.embedded = attachment.long(id::ATTACH_METHOD) == Some(5);
        info.name = match attachment.string(ndb, id::ATTACH_LONG_FILENAME, budget)? {
            Some(name) => Some(name),
            None => attachment.string(ndb, id::ATTACH_FILENAME, budget)?,
        };
        info.content_type = attachment.string(ndb, id::ATTACH_MIME_TAG, budget)?;
        // The size property counts the attachment's properties too, so the
        // data's own length comes first, as for a `.msg`.
        info.size = match attachment.len_of(ndb, id::ATTACH_DATA, budget)? {
            Some(size) => Some(size),
            None => attachment.long(id::ATTACH_SIZE).map(u64::from),
        };
        Ok(attachment)
    }

    /// The message at `node`, `level` messages below the item, in one with
    /// the code page `outer`, which is its own when it gives none.
    fn message(
        &mut self,
        node: Node,
        options: ParseOptions,
        (level, outer): (usize, Option<u32>),
        budget: &mut Budget,
    ) -> Result<RawItem, PstError> {
        let ndb = &mut self.ndb;
        let mut message = Properties::open(ndb, node, budget)?;
        let codepage = message.long(id::MESSAGE_CODEPAGE).or(outer);
        message.set_codepage(codepage);
        let lost = PstError::Unreadable("a property is an error in place of a value");
        if options.digest && !message.whole() {
            return Err(lost);
        }
        let sender = mailbox(
            ndb,
            &mut message,
            [
                id::SENDER_NAME,
                id::SENDER_SMTP_ADDRESS,
                id::SENDER_EMAIL_ADDRESS,
            ],
            budget,
        )?;
        let from = mailbox(
            ndb,
            &mut message,
            [
                id::SENT_REPRESENTING_NAME,
                id::SENT_REPRESENTING_SMTP_ADDRESS,
                id::SENT_REPRESENTING_EMAIL_ADDRESS,
            ],
            budget,
        )?
        .or_else(|| sender.clone());
        let mut raw = RawItem {
            has_rtf: message.exists(id::RTF_COMPRESSED),
            has_body: message.exists(id::BODY) || message.exists(id::HTML),
            codepage: message.long(id::INTERNET_CODEPAGE),
            ..RawItem::default()
        };
        if options.wants_html() {
            raw.html = message.html(ndb, id::HTML, budget)?;
        }
        // Text that will not be used is not read, so it cannot fail the item.
        // Whether HTML is blank shows only once it is decoded.
        let decoded = match raw.html.take() {
            Some(html) if options.body == BodyWanted::Html => Some(decode_html(html, raw.codepage)),
            html => {
                raw.html = html;
                None
            }
        };
        let wanted = options.wants_text(decoded.as_deref(), raw.has_rtf);
        if let Some(decoded) = decoded {
            raw.html = Some(Html::Text(decoded));
        }
        if wanted {
            raw.text = message.string(ndb, id::BODY, budget)?;
        }
        raw.item = MsgItem {
            class: message.string(ndb, id::MESSAGE_CLASS, budget)?,
            subject: message
                .string(ndb, id::SUBJECT, budget)?
                .and_then(without_prefix_mark),
            conversation_topic: message.string(ndb, id::CONVERSATION_TOPIC, budget)?,
            internet_message_id: message.string(ndb, id::INTERNET_MESSAGE_ID, budget)?,
            from,
            sender,
            sent: message.time(ndb, id::CLIENT_SUBMIT_TIME, budget)?,
            received: message.time(ndb, id::MESSAGE_DELIVERY_TIME, budget)?,
            ..MsgItem::default()
        };
        if options.headers {
            raw.item.headers = message.string(ndb, id::TRANSPORT_MESSAGE_HEADERS, budget)?;
        }
        if let Some(node) = only(&message.sub, RECIPIENT_TABLE)? {
            let mut table = Table::open(ndb, node, budget)?;
            table.set_codepage(codepage);
            if options.digest && !table.whole() {
                return Err(lost);
            }
            for index in 0..table.ids().len() {
                budget.charge(size_of::<Mailbox>() as u64)?;
                let row = table.row(ndb, index, budget)?;
                let name = table.string(ndb, &row, id::DISPLAY_NAME, budget)?;
                let address = match table.string(ndb, &row, id::SMTP_ADDRESS, budget)? {
                    Some(address) => Some(address),
                    None => table.string(ndb, &row, id::EMAIL_ADDRESS, budget)?,
                };
                let kind = table.long(&row, id::RECIPIENT_TYPE);
                raw.item.add_recipient(kind, Mailbox { name, address });
            }
        }
        let mut embedded = Vec::new();
        let nodes = self.attachments(&message.sub, budget)?;
        budget.charge(ATTACHMENT_COST.saturating_mul(nodes.len() as u64))?;
        for (index, node) in nodes.into_iter().enumerate() {
            let mut info = AttachmentInfo::default();
            match self.attachment_info(node, codepage, &mut info, budget) {
                Ok(attachment) if options.digest && !attachment.whole() => return Err(lost),
                Ok(attachment) if info.embedded => embedded.push((index, attachment)),
                Ok(mut attachment) if options.digest => {
                    let data = attachment.binary(&mut self.ndb, id::ATTACH_DATA, budget);
                    let data = data.ok().flatten();
                    info.content = data.map(|data| Sha256::digest(data).into());
                }
                Ok(_) => {}
                // What was read of it is kept, and the rest of the item is
                // still read.
                Err(error) => raw.attached.push((index, Err(unread(error)))),
            }
            raw.item.attachments.push(info);
        }
        // After the rest, so that a message that cannot be read, or that takes
        // what is left of the item's budget, costs nothing of the one that
        // holds it.
        for (index, attachment) in embedded {
            let attached = self.attached(attachment, options, (level, codepage), budget);
            raw.attached.push((index, attached));
        }
        if options.wants_rtf(None, raw.text.as_deref(), raw.has_rtf) {
            let html = raw.html.take().map(|html| decode_html(html, raw.codepage));
            if options.wants_rtf(html.as_deref(), None, true) {
                // One that cannot be read is `rtfOnly`, as one that cannot be
                // decoded is. What it cost is spent, so that it is read
                // after all else.
                let rtf = message.binary(&mut self.ndb, id::RTF_COMPRESSED, budget);
                raw.rtf = match rtf {
                    Err(PstError::Io(error)) => return Err(PstError::Io(error)),
                    rtf => rtf.unwrap_or_default(),
                };
            }
            raw.html = html.map(Html::Text);
        }
        Ok(raw)
    }

    /// The message that `attachment` holds, `level` messages below the item.
    fn attached(
        &mut self,
        mut attachment: Properties,
        options: ParseOptions,
        (level, codepage): (usize, Option<u32>),
        budget: &mut Budget,
    ) -> Result<Box<RawItem>, Attached> {
        if level >= ATTACHED_LEVELS {
            return Err(Attached::TOO_DEEP);
        }
        let options = ParseOptions {
            headers: false,
            ..options
        };
        let read = attachment
            .object(&mut self.ndb, id::ATTACH_DATA, budget)
            .and_then(|node| {
                let node = node.ok_or(PstError::Unreadable("the attached message has no data"))?;
                self.message(node, options, (level + 1, codepage), budget)
            });
        read.map(Box::new).map_err(unread)
    }
}

/// Why an attachment, or the message it holds, was not read.
fn unread(error: PstError) -> Attached {
    let (code, detail) = match error {
        PstError::TooLarge => (
            "entryTooLarge",
            "the item is larger than --max-entry-bytes with what is attached",
        ),
        PstError::Unreadable(detail) | PstError::Unsupported(detail) => {
            ("pstItemUnreadable", detail)
        }
        PstError::Io(_) => ("pstItemUnreadable", "the file could not be read from disk"),
    };
    Attached::Unread { code, detail }
}

/// The one sub-node of `kind`, which names a message's table of recipients
/// or of attachments (MS-PST 2.4.5); two would leave one unread.
fn only(sub: &SubNodes, wanted: u32) -> Result<Option<Node>, PstError> {
    let mut found = sub.iter().filter(|(nid, _)| kind(**nid) == wanted);
    match (found.next(), found.next()) {
        (found, None) => Ok(found.map(|(_, node)| *node)),
        _ => Err(PstError::Unreadable("an item has two tables of one kind")),
    }
}

/// The mailbox of a name, an SMTP address and an address of any type.
fn mailbox<R: Read + Seek>(
    ndb: &mut Ndb<R>,
    message: &mut Properties,
    [name, smtp, address]: [u16; 3],
    budget: &mut Budget,
) -> Result<Option<Mailbox>, PstError> {
    let name = message.string(ndb, name, budget)?;
    let address = match message.string(ndb, smtp, budget)? {
        Some(address) => Some(address),
        None => message.string(ndb, address, budget)?,
    };
    Ok((name.is_some() || address.is_some()).then_some(Mailbox { name, address }))
}

/// A subject without the mark that gives the length of its prefix (MS-PST
/// 2.5.3.1.1.1): a character 1, then the length as a character.
fn without_prefix_mark(subject: String) -> Option<String> {
    let mut rest = subject.chars();
    if rest.next() != Some('\u{1}') {
        return Some(subject);
    }
    rest.next();
    let rest = rest.as_str();
    (!rest.is_empty()).then(|| rest.to_owned())
}

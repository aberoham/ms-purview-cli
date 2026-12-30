//! The `.pst` reader (`src/pst/`) on files `pstgen` writes: what a good
//! file gives, and that a damaged or hostile one ends in an error or a
//! count, never a panic, a hang or a silent gap.

use std::io::Cursor;
use std::time::{Duration, Instant};

use ms_purview_cli::msg::body::Body;
use ms_purview_cli::msg::{Attached, BodyWanted, MsgItem, ParseOptions};
use ms_purview_cli::pst::{AttachmentError, Listing, Pst, PstError};

use crate::support::msggen::{attachment, embedded_message, recipient, Message, Value};
use crate::support::pstgen::{sign_header, sign_page, Crypt, Folder, Pst as File};

const MAX: u64 = 64 << 20;

fn open(bytes: Vec<u8>) -> Result<Pst<Cursor<Vec<u8>>>, PstError> {
    let len = bytes.len() as u64;
    Pst::open(Cursor::new(bytes), len)
}

fn list(file: &File) -> (Pst<Cursor<Vec<u8>>>, Listing) {
    let mut pst = open(file.build()).unwrap();
    let listing = pst.list().unwrap();
    (pst, listing)
}

fn read(pst: &mut Pst<Cursor<Vec<u8>>>, nid: u32) -> Result<MsgItem, AttachmentError> {
    let options = ParseOptions {
        headers: true,
        ..ParseOptions::default()
    };
    Ok(pst.item(nid, &[], options, MAX)?.finish(options))
}

fn note(subject: &str) -> Message {
    Message::note(subject)
        .with(0x1000, Value::Unicode(format!("Text of {subject}")))
        .with(
            0x1035,
            Value::Unicode(format!("<{subject}@contoso.example>")),
        )
}

/// One folder of one message, the usual start of a damaged file.
fn one(message: Message) -> (File, u32) {
    let file = File::new(&[Folder::new("Inbox").message(message)]);
    let nid = file.messages()[0];
    (file, nid)
}

fn unreadable<T: std::fmt::Debug>(result: Result<T, AttachmentError>) {
    match result {
        Err(AttachmentError::Pst(PstError::Unreadable(_))) => {}
        other => panic!("not an unreadable item: {other:?}"),
    }
}

#[test]
fn a_message_reads_with_its_people_dates_body_and_attachments() {
    let mut message = note("Rebates")
        .with(0x007D, Value::Unicode("X-Test: 1\r\n".into()))
        .with(0x0070, Value::Unicode("Rebates".into()));
    message.recipients = vec![
        recipient("Sam Example", "sam@contoso.example", 1),
        recipient("Kim Example", "kim@fabrikam.example", 2),
        recipient("Lee Example", "lee@contoso.example", 3),
    ];
    // One value in the heap, one in a node of a single block, one in a tree.
    let sizes = [10, 5_000, 40_000];
    message.attachments = sizes
        .iter()
        .map(|size| attachment(&format!("{size}.bin"), &vec![7; *size]))
        .collect();
    for crypt in [Crypt::None, Crypt::Permute, Crypt::Cyclic] {
        let (file, nid) = one(message.clone());
        let (mut pst, listing) = list(&file.crypt(crypt));
        assert_eq!((listing.folders_unread, listing.hidden), (0, 0));
        let listed = &listing.items[0];
        assert_eq!(listed.nid, nid);
        assert_eq!(listed.folder.as_deref(), Some("Inbox"));
        assert_eq!(listed.class.as_deref(), Some("IPM.Note"));
        assert_eq!(listed.delivered.unwrap().timestamp(), 1_767_603_601);
        let id = pst.message_id(nid, MAX).unwrap();
        assert_eq!(id.as_deref(), Some("<Rebates@contoso.example>"));
        let item = read(&mut pst, nid).unwrap();
        assert_eq!(item.internet_message_id, id);
        assert_eq!(item.subject.as_deref(), Some("Rebates"));
        assert_eq!(item.conversation_topic.as_deref(), Some("Rebates"));
        assert_eq!(item.headers.as_deref(), Some("X-Test: 1\r\n"));
        assert_eq!(item.body, Body::Text("Text of Rebates".into()));
        assert_eq!(item.sent.unwrap().timestamp(), 1_767_603_600);
        let address = |of: &[ms_purview_cli::msg::Mailbox]| of[0].address.clone().unwrap();
        assert_eq!(address(&item.to), "sam@contoso.example");
        assert_eq!(address(&item.cc), "kim@fabrikam.example");
        assert_eq!(address(&item.bcc), "lee@contoso.example");
        for (index, size) in sizes.iter().enumerate() {
            assert_eq!(item.attachments[index].size, Some(*size as u64));
            let data = pst.attachment(nid, &[], index, MAX).unwrap();
            assert_eq!(data.data, vec![7; *size]);
            assert_eq!(data.info, item.attachments[index]);
        }
        assert_eq!(
            pst.attachment(nid, &[], 3, MAX),
            Err(AttachmentError::NoSuchAttachment(3))
        );
    }
}

#[test]
fn a_message_of_neither_recipients_nor_attachments_reads() {
    let mut message = note("Draft");
    message.recipients.clear();
    let (file, nid) = one(message);
    let item = read(&mut list(&file).0, nid).unwrap();
    assert!(item.to.is_empty() && item.attachments.is_empty());
}

#[test]
fn an_attached_message_reads_and_so_does_what_it_holds() {
    let mut inner = note("Inner");
    inner.attachments.push(attachment("deep.txt", b"deep"));
    inner
        .embedded
        .push((embedded_message("Deeper"), note("Deeper")));
    let mut outer = note("Outer");
    outer.embedded.push((embedded_message("Inner"), inner));
    let (file, nid) = one(outer);
    let (mut pst, listing) = list(&file);
    // An attached message is part of its item, not one of its own.
    assert_eq!(listing.items.len(), 1);
    assert!(read(&mut pst, nid).unwrap().attachments[0].embedded);
    let options = ParseOptions::default();
    let mut subject = |path: &[usize]| {
        let item = pst.item(nid, path, options, MAX)?;
        Ok(item.finish(options).subject.unwrap())
    };
    assert_eq!(subject(&[0]), Ok("Inner".to_owned()));
    assert_eq!(subject(&[0, 1]), Ok("Deeper".to_owned()));
    assert_eq!(subject(&[0, 0]), Err(AttachmentError::NotAMessage));
    assert_eq!(pst.attachment(nid, &[0], 0, MAX).unwrap().data, b"deep");
    assert_eq!(
        pst.attachment(nid, &[], 0, MAX),
        Err(AttachmentError::Embedded)
    );
}

#[test]
fn bodies_are_chosen_as_for_a_msg() {
    let html = |codepage, bytes: &[u8]| {
        note("Html")
            .with(0x1013, Value::Binary(bytes.to_vec()))
            .with(0x3FDE, Value::Long(codepage))
    };
    let mut file_only = note("File").without(0x1000);
    file_only.attachments.push(attachment("a.txt", b"a"));
    let cases = [
        (
            html(65001, "<p>caf\u{e9}</p>".as_bytes()),
            Body::Html("caf\u{e9}".into()),
        ),
        (
            html(1252, b"<p>caf\xe9</p>"),
            Body::Html("caf\u{e9}".into()),
        ),
        (
            note("Rtf")
                .without(0x1000)
                .with(0x1009, Value::Binary(vec![1; 20])),
            Body::RtfOnly,
        ),
        (note("None").without(0x1000), Body::Missing),
        (file_only, Body::AttachmentOnly),
    ];
    for (message, body) in cases {
        // The same message as a `.msg` gives the same item.
        let msg = ms_purview_cli::msg::parse_msg(&message.build()).unwrap();
        let (file, nid) = one(message);
        let mut pst = list(&file).0;
        let item = read(&mut pst, nid).unwrap();
        assert_eq!(item.body, body);
        assert_eq!(item, msg);
        let options = ParseOptions {
            body: BodyWanted::None,
            ..ParseOptions::default()
        };
        let item = pst.item(nid, &[], options, MAX).unwrap().finish(options);
        assert_eq!(item.body, Body::NotRead);
    }
}

#[test]
fn text_that_will_not_be_used_cannot_fail_an_item() {
    let html = |html: &str| {
        note("One")
            .with(0x1000, Value::Unicode("x".repeat(200_000)))
            .with(0x1013, Value::Binary(html.as_bytes().to_vec()))
    };
    let options = ParseOptions {
        body: BodyWanted::Html,
        ..ParseOptions::default()
    };
    let max = 100_000;
    let (file, nid) = one(html("<p>Body</p>"));
    let raw = list(&file).0.item(nid, &[], options, max).unwrap();
    assert!(matches!(raw.finish(options).body, Body::HtmlSource(_)));
    // Blank HTML gives way to the text, which is then needed: here white
    // space, then a no-break space.
    for blank in [&b" \r\n"[..], b"\xC2\xA0"] {
        let message = note("One").with(0x1013, Value::Binary(blank.to_vec()));
        let (file, nid) = one(message);
        let raw = list(&file).0.item(nid, &[], options, max).unwrap();
        assert_eq!(raw.finish(options).body, Body::Text("Text of One".into()));
    }
}

/// A value of another kind than its property has is not taken for a missing
/// one.
#[test]
fn a_property_of_the_wrong_kind_is_an_error_on_its_item() {
    for id in [0x1000, 0x1013, 0x0070, 0x0039] {
        let (file, nid) = one(note("One").with(id, Value::Long(1)));
        let mut pst = open(file.build()).unwrap();
        unreadable(read(&mut pst, nid));
    }
}

/// An index page that gives a page's first key wrongly sends a search past
/// the nodes before it.
#[test]
fn an_index_that_a_search_cannot_follow_is_refused() {
    let mut folder = Folder::new("Inbox");
    for n in 0..200 {
        folder = folder.message(note(&n.to_string()));
    }
    let mut file = File::new(&[folder]).build();
    let root = u64::from_le_bytes(file[224..232].try_into().unwrap()) as usize;
    assert_eq!(file[root + 491], 1, "the index has two levels");
    let first = u64::from_le_bytes(file[root + 24..root + 32].try_into().unwrap());
    for wrong in [first - 1, first + 1] {
        file[root + 24..root + 32].copy_from_slice(&wrong.to_le_bytes());
        sign_page(&mut file, root);
        let listed = open(file.clone()).unwrap().list();
        assert!(
            matches!(listed, Err(PstError::Unreadable(_))) == (wrong > first),
            "{wrong}"
        );
    }
}

/// An item two folders list is one item, and the second folder's others are
/// still listed in it.
#[test]
fn a_repeated_row_costs_a_folder_nothing_else() {
    let mut file = File::new(&[
        Folder::new("First").message(note("One")),
        Folder::new("Second").message(note("Two")),
    ]);
    let ids = file.messages();
    let folders = file.nodes.iter().map(|node| node.nid);
    let second = folders.filter(|nid| nid & 0x1F == 2).max().unwrap();
    file.replace_table((second & !0x1F) | 0x0E, &ids, &ids);
    let listing = list(&file).1;
    assert_eq!((listing.rows_skipped, listing.folders_unread), (1, 0));
    let found: Vec<_> = listing.items.iter().map(|item| item.nid).collect();
    assert_eq!(found, ids);
    assert_eq!(listing.items[1].folder.as_deref(), Some("Second"));
}

#[test]
fn a_subject_loses_the_mark_of_its_prefix() {
    let (file, nid) = one(note("x").with(0x0037, Value::Unicode("\u{1}\u{5}RE: Rebates".into())));
    let item = read(&mut list(&file).0, nid).unwrap();
    assert_eq!(item.subject.as_deref(), Some("RE: Rebates"));
}

#[test]
fn folders_and_items_are_listed_in_the_file_s_order() {
    // Enough items for tables of several blocks and index pages of three
    // levels.
    let mut inbox = Folder::new("Inbox");
    for index in 0..700 {
        inbox = inbox.message(note(&format!("Item {index}")));
    }
    let file = File::new(&[
        inbox.folder(Folder::new("Projects").message(note("Nested"))),
        Folder::new("Sent-Items").message(note("Sent")),
    ]);
    let (mut pst, listing) = list(&file);
    let nids: Vec<u32> = listing.items.iter().map(|item| item.nid).collect();
    assert_eq!(nids, file.messages());
    assert_eq!(listing.items[699].folder.as_deref(), Some("Inbox"));
    assert_eq!(listing.items[700].folder.as_deref(), Some("Inbox/Projects"));
    assert_eq!(listing.items[701].folder.as_deref(), Some("Sent-Items"));
    let item = read(&mut pst, nids[650]).unwrap();
    assert_eq!(item.subject.as_deref(), Some("Item 650"));
}

#[test]
fn a_message_no_folder_lists_is_still_listed() {
    let mut file = File::new(&[Folder::new("Inbox")
        .message(note("One"))
        .message(note("Two"))]);
    let nids = file.messages();
    // The folder's table of contents is gone.
    file.nodes
        .retain(|node| node.nid & 0x1F != 0x0E || node.nid == 0x12E);
    let (mut pst, listing) = list(&file);
    assert_eq!(listing.folders_unread, 1);
    let found: Vec<_> = listing
        .items
        .iter()
        .map(|item| (item.nid, &item.folder))
        .collect();
    assert_eq!(found, [(nids[0], &None), (nids[1], &None)]);
    assert_eq!(
        read(&mut pst, nids[1]).unwrap().subject.as_deref(),
        Some("Two")
    );
}

#[test]
fn a_hidden_item_is_counted() {
    let (mut file, nid) = one(note("One"));
    let mut hidden = *file.node_mut(nid);
    hidden.nid = 0x9_0008;
    file.nodes.push(hidden);
    let listing = list(&file).1;
    assert_eq!((listing.items.len(), listing.hidden), (1, 1));
    // It is not one that can be asked for.
    let read = list(&file).0.attachment_count(0x9_0008, &[], MAX);
    assert!(matches!(
        read,
        Err(AttachmentError::Pst(PstError::Unreadable(_)))
    ));
}

#[test]
fn a_file_of_another_kind_is_refused() {
    let good = one(note("One")).0.build();
    let with = |at: usize, byte: u8| {
        let mut file = good.clone();
        file[at] = byte;
        sign_header(&mut file);
        open(file).err()
    };
    for (at, byte) in [(10, 14), (10, 15), (10, 36), (10, 37), (513, 0x10)] {
        assert!(
            matches!(with(at, byte), Some(PstError::Unsupported(_))),
            "byte {at} = {byte}"
        );
    }
    assert!(matches!(with(0, b'?'), Some(PstError::Unreadable(_))));
    // A changed header no longer matches its checksum.
    let mut file = good.clone();
    file[200] ^= 1;
    assert!(matches!(open(file).err(), Some(PstError::Unreadable(_))));
    for len in [0, 3, 563, good.len() - 1] {
        let short = open(good[..len].to_vec());
        assert!(
            matches!(short.err(), Some(PstError::Unreadable(_))),
            "{len} bytes"
        );
    }
}

/// The root page of the node index: its place in the file.
fn node_root(file: &[u8]) -> usize {
    u64::from_le_bytes(file[224..232].try_into().unwrap()) as usize
}

#[test]
fn an_index_page_that_is_its_own_child_ends_the_walk() {
    let mut many = Folder::new("Inbox");
    for index in 0..40 {
        many = many.message(note(&index.to_string()));
    }
    let mut file = File::new(&[many]).build();
    let root = node_root(&file);
    assert_eq!(file[root + 491], 1, "the index has two levels");
    let itself = [
        file[root + 504..root + 512].to_vec(),
        (root as u64).to_le_bytes().to_vec(),
    ];
    file[root + 8..root + 24].copy_from_slice(&itself.concat());
    sign_page(&mut file, root);
    let result = open(file).unwrap().list();
    assert!(matches!(result, Err(PstError::Unreadable(_))));
}

#[test]
fn an_index_page_with_a_wrong_checksum_is_refused() {
    let mut file = one(note("One")).0.build();
    let root = node_root(&file);
    file[root + 9] ^= 1;
    let result = open(file).unwrap().list();
    assert!(matches!(result, Err(PstError::Unreadable(_))));
}

/// A message whose attachment is a tree of blocks that `tree` builds from
/// the ids of the attachment's own blocks.
fn with_tree(tree: impl FnOnce(&mut File, u64, Vec<u64>) -> u64) -> (File, u32) {
    let mut message = note("Tree");
    message
        .attachments
        .push(attachment("big.bin", &vec![7; 20_000]));
    let (mut file, nid) = one(message);
    let is_tree = |data: &[u8]| data[..2] == [1, 1] && data[4..8] == 20_000_u32.to_le_bytes();
    let block = file
        .blocks
        .iter()
        .find(|block| is_tree(&block.data))
        .unwrap();
    let (old, ids) = (block.bid, block.data[8..].as_chunks::<8>().0);
    let ids = ids.iter().map(|id| u64::from_le_bytes(*id)).collect();
    let new = tree(&mut file, old, ids);
    // The attachment's sub-node now names the new tree.
    for block in &mut file.blocks {
        if block.data[..2] == [2, 0] {
            for at in (16..block.data.len()).step_by(24) {
                if block.data[at..at + 8] == old.to_le_bytes() {
                    block.data[at..at + 8].copy_from_slice(&new.to_le_bytes());
                }
            }
        }
    }
    (file, nid)
}

#[test]
fn a_tree_of_blocks_that_repeats_or_lies_is_refused() {
    let refused = |tree: fn(&mut File, u64, Vec<u64>) -> u64| {
        let (file, nid) = with_tree(tree);
        unreadable(list(&file).0.attachment(nid, &[], 0, MAX));
    };
    // One block many times over, which would multiply a small file.
    refused(|file, _, ids| file.add_tree(1, 1000 * 8176, &[ids[0]; 1000]));
    // The same tree twice, on two branches.
    refused(|file, old, _| file.add_tree(2, 40_000, &[old, old]));
    // A tree that lists itself.
    refused(|file, _, _| {
        let tree = file.add_tree(2, 20_000, &[0]);
        file.block_mut(tree)[8..16].copy_from_slice(&tree.to_le_bytes());
        tree
    });
    // Levels that do not fall, and one too many.
    refused(|file, old, _| file.add_tree(1, 20_000, &[old]));
    refused(|file, old, _| file.add_tree(3, 20_000, &[old]));
    // A size that is not the blocks', which the item itself finds too, so
    // that no wrong size is reported.
    let (file, nid) = with_tree(|file, _, ids| file.add_tree(1, 19_999, &ids));
    let item = read(&mut list(&file).0, nid).unwrap();
    assert_eq!(item.attachments[0].name.as_deref(), Some("big.bin"));
    let unread = item.attachments[0].message.as_deref();
    assert!(
        matches!(unread, Some(Attached::Unread { .. })),
        "{unread:?}"
    );
    refused(|file, _, ids| file.add_tree(1, 19_999, &ids));
    refused(|file, _, ids| file.add_tree(1, 20_001, &ids));
    refused(|file, _, ids| file.add_tree(1, u32::MAX as usize, &ids));
    // A block that is not in the file.
    refused(|file, _, _| file.add_tree(1, 8, &[0xFFFF_FFF0]));
    // The same tree again, written twice, is still read.
    let (file, nid) = with_tree(|file, _, ids| file.add_tree(1, 20_000, &ids));
    let data = list(&file).0.attachment(nid, &[], 0, MAX).unwrap();
    assert_eq!(data.data.len(), 20_000);
}

/// The item's own text is kept when its budget ends at an attachment, and
/// its attachments are counted against the budget before any is read.
#[test]
fn a_budget_that_ends_at_an_attachment_costs_only_that_attachment() {
    let mut message = note("Outer").with(0x1000, Value::Unicode("Text".into()));
    message
        .embedded
        .push((embedded_message("Inner"), note("Inner")));
    let (file, nid) = one(message);
    let mut pst = list(&file).0;
    let mut kept = 0;
    for max in (0..16_384).step_by(128) {
        let Ok(raw) = pst.item(nid, &[], ParseOptions::default(), max) else {
            assert_eq!(kept, 0, "{max}");
            continue;
        };
        let item = raw.finish(ParseOptions::default());
        assert_eq!(item.body, Body::Text("Text".into()));
        match item.attachments[0].message.as_deref() {
            Some(Attached::Unread { code, .. }) => {
                assert_eq!(*code, "entryTooLarge");
                kept += 1;
            }
            Some(Attached::Read(_)) => break,
            None => panic!("{max}"),
        }
    }
    assert!(kept > 5, "{kept}");
}

#[test]
fn an_item_past_its_budget_is_not_read() {
    let mut message = note("Big");
    message
        .attachments
        .push(attachment("big.bin", &vec![7; 3_000_000]));
    let (file, nid) = one(message);
    let mut pst = list(&file).0;
    let options = ParseOptions::default();
    let limit = 1_000_000;
    // The attachment's data is not part of reading the item.
    assert!(pst.item(nid, &[], options, limit).is_ok());
    let too_large = AttachmentError::Pst(PstError::TooLarge);
    assert_eq!(pst.attachment(nid, &[], 0, limit), Err(too_large));
    assert_eq!(pst.item(nid, &[], options, 100).err(), Some(too_large));
    assert_eq!(pst.message_id(nid, 100), Err(PstError::TooLarge));
}

/// Changes the first heap found in `node`'s data.
fn damage_heap(file: &mut File, nid: u32, damage: impl FnOnce(&mut Vec<u8>)) {
    let data = file.node_mut(nid).data;
    damage(file.block_mut(data));
}

/// Where heap item `index`, from 1, starts in a heap's first block.
fn item_at(heap: &[u8], index: usize) -> usize {
    let u16_at = |at: usize| usize::from(u16::from_le_bytes([heap[at], heap[at + 1]]));
    u16_at(u16_at(0) + 4 + (index - 1) * 2)
}

/// The index of the heap item a heap's header names as its root.
fn root_item(heap: &[u8]) -> usize {
    usize::from(u16::from_le_bytes([heap[4], heap[5]])) >> 5
}

#[test]
fn a_damaged_heap_is_an_error_and_not_a_short_list() {
    let refused = |damage: fn(&mut Vec<u8>)| {
        let (mut file, nid) = one(note("One"));
        damage_heap(&mut file, nid, damage);
        let (mut pst, listing) = list(&file);
        assert_eq!(listing.items.len(), 1, "the folder still lists it");
        unreadable(read(&mut pst, nid));
    };
    // The kind of heap, and an empty node.
    refused(|heap| heap[2] = 0);
    refused(|heap| heap[3] = 0x7C);
    refused(Vec::clear);
    // The page map outside the block, and items that end before they start.
    refused(|heap| heap[..2].copy_from_slice(&0xFFFF_u16.to_le_bytes()));
    refused(|heap| {
        let map = usize::from(u16::from_le_bytes([heap[0], heap[1]]));
        heap[map + 4..].fill(0xFF);
    });
    // A property tree of more levels than it has, and records cut short.
    refused(|heap| {
        let at = item_at(heap, root_item(heap));
        heap[at + 3] = 1;
    });
    refused(|heap| {
        let at = item_at(heap, root_item(heap));
        heap[at + 2] = 7;
    });
}

#[test]
fn a_damaged_table_is_counted_and_its_items_still_listed() {
    // The ends of a table's cell groups: 0 and 4 leave no room for the row's
    // id, and the others run backwards or past the row.
    for ends in [[0, 0, 0, 0], [4, 4, 4, 5], [40, 8, 8, 9], [8, 8, 8, 0xFFFF]] {
        let (mut file, nid) = one(note("One"));
        let folder = file.nodes.iter().map(|node| node.nid);
        let table = folder.filter(|nid| nid & 0x1F == 0x0E).max().unwrap();
        damage_heap(&mut file, table, |heap| {
            let at = item_at(heap, root_item(heap)) + 2;
            for (index, end) in ends.iter().enumerate() {
                let end = (*end as u16).to_le_bytes();
                heap[at + index * 2..at + index * 2 + 2].copy_from_slice(&end);
            }
        });
        let (mut pst, listing) = list(&file);
        assert_eq!(listing.folders_unread, 1);
        assert_eq!(listing.items.len(), 1);
        assert_eq!(listing.items[0].folder, None);
        assert!(read(&mut pst, nid).is_ok());
    }
}

#[test]
fn a_folder_that_contains_itself_is_walked_once() {
    let mut file = File::new(&[Folder::new("Loop").message(note("One"))]);
    let folder = file.nodes.iter().map(|node| node.nid);
    let folder = folder.filter(|nid| nid & 0x1F == 2).max().unwrap();
    // The folder's table of sub-folders becomes its parent's, which lists it.
    let parent = *file.node_mut(0x12D);
    let own = file.node_mut((folder & !0x1F) | 0x0D);
    (own.data, own.sub) = (parent.data, parent.sub);
    let listing = list(&file).1;
    assert_eq!((listing.items.len(), listing.folders_unread), (1, 1));
}

#[test]
fn a_table_whose_rows_and_index_disagree_is_not_read_as_whole() {
    let (good, _) = one(note("One"));
    let children = 0x12D;
    let folder = good
        .nodes
        .iter()
        .map(|node| node.nid)
        .find(|nid| nid & 0x1F == 2 && *nid != 0x122)
        .unwrap();
    for (rows, indexed) in [
        // A row the index leaves out, and an indexed row that is not there.
        (vec![folder, 0x9002], vec![folder]),
        (vec![], vec![folder]),
        // Nothing at all, though the file holds the folder.
        (vec![], vec![]),
        (vec![folder], vec![folder, 0x9002]),
        // A row under another id.
        (vec![0x9002], vec![folder]),
    ] {
        let mut file = good.clone();
        file.replace_table(children, &rows, &indexed);
        let listing = list(&file).1;
        // The item is still found, with no folder. The folder that no other
        // led to counts, and so does its parent when its table is damaged.
        let unread = 1 + usize::from(rows != indexed);
        assert_eq!(
            (listing.items.len(), listing.folders_unread),
            (1, unread),
            "{rows:X?} {indexed:X?}"
        );
        assert_eq!(listing.items[0].folder, None);
    }
    let mut file = good.clone();
    file.replace_table(children, &[folder], &[folder]);
    assert_eq!(list(&file).1, list(&good).1);
}

/// Replaces the 8-byte id `from` by `to` in every sub-node tree.
fn rename_sub_node(file: &mut File, from: u64, to: u64) {
    let trees = file.blocks.iter_mut().filter(|block| block.bid & 2 != 0);
    let mut renamed = 0;
    for tree in trees.filter(|block| block.data[..2] == [2, 0]) {
        for entry in tree.data[8..].as_chunks_mut::<24>().0 {
            if entry[..8] == from.to_le_bytes() {
                entry[..8].copy_from_slice(&to.to_le_bytes());
                renamed += 1;
            }
        }
    }
    assert!(renamed > 0);
}

#[test]
fn a_message_s_tables_are_found_by_their_kind_and_never_two() {
    let mut message = note("One");
    message.attachments.push(attachment("a.bin", &[7; 9]));
    let (good, nid) = one(message);
    let whole = read(&mut list(&good).0, nid).unwrap();
    assert_eq!((whole.to.len(), whole.attachments.len()), (1, 1));
    let mut file = good.clone();
    rename_sub_node(&mut file, 0x692, 0x6B2);
    assert_eq!(read(&mut list(&file).0, nid).unwrap(), whole);
    // Two tables of recipients: nothing says which is the message's.
    let mut file = good.clone();
    rename_sub_node(&mut file, 0x671, 0x6B2);
    unreadable(read(&mut list(&file).0, nid));
}

#[test]
fn a_file_that_lists_two_messages_under_one_id_is_refused() {
    let mut file = File::new(&[Folder::new("Inbox")
        .message(note("One"))
        .message(note("Two"))]);
    let ids = file.messages();
    file.node_mut(ids[1]).nid = ids[0];
    let mut pst = open(file.build()).unwrap();
    assert!(matches!(pst.list(), Err(PstError::Unreadable(_))));
}

#[test]
fn a_sub_node_tree_that_names_nothing_is_refused() {
    let (mut file, nid) = one(note("One"));
    let sub = file.node_mut(nid).sub;
    file.block_mut(sub)[2..4].copy_from_slice(&[0, 0]);
    unreadable(read(&mut list(&file).0, nid));
}

#[test]
fn a_file_that_gives_two_places_for_one_block_is_refused() {
    let mut file = one(note("One")).0;
    let copy = file.blocks[0].clone();
    file.blocks.push(copy);
    let mut pst = open(file.build()).unwrap();
    assert!(matches!(pst.list(), Err(PstError::Unreadable(_))));
}

#[test]
fn hidden_items_are_counted_whether_or_not_the_file_holds_them() {
    let mut file = one(note("One")).0;
    let folder = file.nodes.iter().map(|node| node.nid);
    let folder = folder.filter(|nid| nid & 0x1F == 2).max().unwrap();
    let mut table = *file.node_mut((folder & !0x1F) | 0x0E);
    table.nid = (folder & !0x1F) | 0x0F;
    file.nodes.push(table);
    file.replace_table(table.nid, &[0x8008, 0x8028], &[0x8008, 0x8028]);
    let mut held = *file.node_mut(0x122);
    held.nid = 0x8008;
    file.nodes.push(held);
    let listing = list(&file).1;
    assert_eq!((listing.hidden, listing.folders_unread), (2, 0));
}

#[test]
fn a_property_tree_whose_root_is_its_own_header_is_refused() {
    let (mut file, nid) = one(note("One"));
    let data = file.node_mut(nid).data;
    let block = file.block_mut(data);
    let root = u32::from_le_bytes(block[4..8].try_into().unwrap());
    let at = block
        .windows(4)
        .position(|bytes| bytes == [0xB5, 2, 6, 0])
        .unwrap();
    block[at + 4..at + 8].copy_from_slice(&root.to_le_bytes());
    unreadable(read(&mut list(&file).0, nid));
}

#[test]
fn a_folder_with_no_name_is_counted_and_its_items_kept() {
    let file = File::new(&[Folder::new("").message(note("One"))]);
    let listing = list(&file).1;
    assert_eq!((listing.items.len(), listing.folders_unread), (1, 1));
    assert_eq!(listing.items[0].folder, None);
}

#[test]
fn the_message_id_is_the_same_alone_and_in_the_item() {
    let message = Message::note("One")
        .with(0x3FFD, Value::Long(65001))
        .with(0x1035, Value::String8("<é@contoso.example>".into()));
    let (file, nid) = one(message);
    let mut pst = list(&file).0;
    let id = pst.message_id(nid, MAX).unwrap();
    assert_eq!(id.as_deref(), Some("<é@contoso.example>"));
    assert_eq!(read(&mut pst, nid).unwrap().internet_message_id, id);
}

#[test]
fn an_item_missing_from_the_file_is_listed_and_unreadable() {
    let (mut file, nid) = one(note("One"));
    file.nodes.retain(|node| node.nid != nid);
    let (mut pst, listing) = list(&file);
    assert_eq!(listing.items.len(), 1);
    unreadable(read(&mut pst, nid));
}

/// Bytes spread over every block, up to some 400 in each, changed in turn,
/// then written with checksums that match: the walk and each item must end,
/// whatever they find. A hang would show as a test that never ends.
#[test]
fn changed_bytes_do_not_panic_or_hang() {
    let mut message = note("Fuzz").with(0x1013, Value::Binary(b"<p>x</p>".to_vec()));
    message
        .attachments
        .push(attachment("a.bin", &vec![7; 9_000]));
    message.embedded.push((embedded_message("In"), note("In")));
    let good = File::new(&[Folder::new("Inbox").message(message)]).crypt(Crypt::None);
    let start = Instant::now();
    let mut seed = 0x2545_F491_4F6C_DD1D_u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut tried = 0_u32;
    for block in 0..good.blocks.len() {
        // A block of plain data has nothing to follow; a few bytes do.
        let len = good.blocks[block].data.len();
        let step = (len / 400).max(1);
        for at in (0..len).step_by(step) {
            let mut file = good.clone();
            let byte = match random() % 4 {
                0 => 0,
                1 => 0xFF,
                _ => random() as u8,
            };
            // Always another value than the one there.
            let old = file.blocks[block].data[at];
            file.blocks[block].data[at] = if byte == old { !old } else { byte };
            let Ok(mut pst) = open(file.build()) else {
                continue;
            };
            tried += 1;
            let Ok(listing) = pst.list() else { continue };
            assert!(listing.items.len() < 1000);
            for item in &listing.items {
                let _ = read(&mut pst, item.nid);
                let _ = pst.message_id(item.nid, MAX);
                let _ = pst.item(item.nid, &[1], ParseOptions::default(), MAX);
                let _ = pst.attachment(item.nid, &[], 0, MAX);
            }
        }
    }
    assert!(tried > 1000, "{tried} files were read");
    assert!(start.elapsed() < Duration::from_secs(120));
}

#[test]
fn a_file_cut_short_at_many_places_never_panics() {
    let good = one(note("One")).0.build();
    for len in (0..good.len()).step_by(97) {
        // The header is made to agree, so that the walk is what fails.
        let mut file = good[..len].to_vec();
        if len >= 564 {
            file[184..192].copy_from_slice(&(len as u64).to_le_bytes());
            sign_header(&mut file);
        }
        if let Ok(mut pst) = open(file) {
            assert!(pst.list().is_err(), "{len} bytes");
        }
    }
}

#[test]
fn a_reader_can_move_between_threads() {
    fn assert_send<T: Send>() {}
    assert_send::<Pst<std::fs::File>>();
    assert_send::<ms_purview_cli::pst::RawItem>();
}

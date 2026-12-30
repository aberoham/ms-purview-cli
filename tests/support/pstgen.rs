//! `pstgen`: synthetic Unicode `.pst` files for tests (`docs/SPEC.md`
//! section 4.12), written from MS-PST: the header, the node and block
//! B-trees, data and sub-node trees, heaps, property contexts and tables.
//! Only synthetic `contoso.example` data goes in. The allocation maps are
//! left out, which readers of a finished file do not need. `Edit` makes the
//! damaged files a correct writer never does.

use super::msggen::{Message, Props, Value};

const BLOCK_DATA: usize = 8176;
/// The most bytes one heap item holds; a longer value gets its own node.
const HEAP_ITEM: usize = 3580;

/// The root folder's node.
const ROOT: u32 = 0x122;

/// How blocks are encoded: none, permute or cyclic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crypt {
    None = 0,
    Permute = 1,
    Cyclic = 2,
}

/// A folder: its name, messages and sub-folders.
#[derive(Debug, Clone, Default)]
pub struct Folder {
    pub name: String,
    pub messages: Vec<Message>,
    pub folders: Vec<Folder>,
}

impl Folder {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn message(mut self, message: Message) -> Self {
        self.messages.push(message);
        self
    }

    pub fn folder(mut self, folder: Folder) -> Self {
        self.folders.push(folder);
        self
    }
}

/// A block or node as written, for a test that damages one.
#[derive(Debug, Clone)]
pub struct Block {
    pub bid: u64,
    /// The block's bytes before encoding.
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct Node {
    pub nid: u32,
    pub data: u64,
    pub sub: u64,
}

/// A file before its pages are laid out.
#[derive(Debug, Clone)]
pub struct Pst {
    pub crypt: Crypt,
    pub blocks: Vec<Block>,
    pub nodes: Vec<Node>,
    /// Each folder's and message's node, with the folder that holds it.
    parents: Vec<(u32, u32)>,
    next_bid: u64,
    next_index: u32,
}

fn hid(block: usize, index: usize) -> u32 {
    ((block as u32) << 16) | ((index as u32) << 5)
}

/// A heap being written: its items by block.
struct Heap {
    kind: u8,
    blocks: Vec<Vec<Vec<u8>>>,
}

impl Heap {
    fn new(kind: u8) -> Self {
        Self {
            kind,
            blocks: vec![Vec::new()],
        }
    }

    /// Adds an item, in a new block when the last is full, and gives its id.
    fn add(&mut self, item: Vec<u8>) -> u32 {
        assert!(item.len() <= HEAP_ITEM);
        // The longest header a block may have, the page map and its padding.
        let used =
            |items: &[Vec<u8>]| 66 + 6 + items.iter().map(|item| item.len() + 2).sum::<usize>();
        if used(self.blocks.last().unwrap()) + item.len() + 2 > BLOCK_DATA {
            self.blocks.push(Vec::new());
        }
        let block = self.blocks.len() - 1;
        self.blocks[block].push(item);
        hid(block, self.blocks[block].len())
    }

    fn build(self, root: u32) -> Vec<Vec<u8>> {
        let mut built = Vec::new();
        for (at, items) in self.blocks.into_iter().enumerate() {
            let header = match at {
                0 => 12,
                at if at % 128 == 8 => 66,
                _ => 2,
            };
            let mut block = vec![0_u8; header];
            if at == 0 {
                block[2] = 0xEC;
                block[3] = self.kind;
                block[4..8].copy_from_slice(&root.to_le_bytes());
            }
            let mut places = vec![block.len() as u16];
            for item in &items {
                block.extend_from_slice(item);
                places.push(block.len() as u16);
            }
            if block.len() % 2 == 1 {
                block.push(0);
            }
            let map = block.len() as u16;
            block[..2].copy_from_slice(&map.to_le_bytes());
            block.extend_from_slice(&(items.len() as u16).to_le_bytes());
            block.extend_from_slice(&[0; 2]);
            for place in places {
                block.extend_from_slice(&place.to_le_bytes());
            }
            built.push(block);
        }
        built
    }

    /// A tree of fixed-size records, already sorted, and its header's id.
    fn tree(&mut self, key: u8, value: u8, records: &[Vec<u8>]) -> u32 {
        let mut level = 0;
        let mut entries: Vec<Vec<u8>> = records.to_vec();
        let mut root = 0;
        while !entries.is_empty() {
            let each = HEAP_ITEM / entries[0].len();
            let items: Vec<(Vec<u8>, u32)> = entries
                .chunks(each)
                .map(|chunk| {
                    let first = chunk[0][..usize::from(key)].to_vec();
                    (first, self.add(chunk.concat()))
                })
                .collect();
            if items.len() == 1 {
                root = items[0].1;
                break;
            }
            level += 1;
            entries = items
                .into_iter()
                .map(|(mut first, id)| {
                    first.extend_from_slice(&id.to_le_bytes());
                    first
                })
                .collect();
        }
        let mut header = vec![0xB5, key, value, level];
        header.extend_from_slice(&root.to_le_bytes());
        self.add(header)
    }
}

/// A property's type and bytes; a fixed value of four bytes or fewer is
/// written in place.
fn encoded(value: &Value) -> (u16, Vec<u8>, bool) {
    match value {
        Value::Unicode(text) => (
            0x001F,
            text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            false,
        ),
        Value::String8(bytes) => (0x001E, bytes.clone(), false),
        Value::Binary(bytes) => (0x0102, bytes.clone(), false),
        Value::Long(number) => (0x0003, number.to_le_bytes().to_vec(), true),
        Value::Time(seconds) => {
            let ticks = ((*seconds + 11_644_473_600) as u64) * 10_000_000;
            (0x0040, ticks.to_le_bytes().to_vec(), false)
        }
    }
}

/// A table's column: its property id and type.
type Column = (u16, u16);

const RECIPIENT_COLUMNS: [Column; 4] = [
    (0x0C15, 0x0003),
    (0x3001, 0x001F),
    (0x3003, 0x001F),
    (0x39FE, 0x001F),
];
const CONTENTS_COLUMNS: [Column; 4] = [
    (0x001A, 0x001F),
    (0x0037, 0x001F),
    (0x0E06, 0x0040),
    (0x0E08, 0x0003),
];

impl Pst {
    /// A file with `folders` below the root, encoded as Purview writes it.
    pub fn new(folders: &[Folder]) -> Self {
        let mut pst = Self {
            crypt: Crypt::Permute,
            blocks: Vec::new(),
            nodes: Vec::new(),
            parents: vec![(ROOT, ROOT)],
            next_bid: 4,
            next_index: 0x400,
        };
        let root = Folder {
            folders: folders.to_vec(),
            ..Folder::default()
        };
        let store = Props::default()
            .with(0x3001, Value::Unicode("Export".into()))
            .with(0x0FF9, Value::Binary(vec![0x55; 16]));
        let store = pst.properties(0x21, &store, Vec::new(), None);
        pst.nodes.push(store);
        pst.folder(ROOT, &root);
        pst
    }

    pub fn crypt(mut self, crypt: Crypt) -> Self {
        self.crypt = crypt;
        self
    }

    /// The nodes of messages, in the order they were written.
    pub fn messages(&self) -> Vec<u32> {
        let is_message = |nid: &u32| nid & 0x1F == 4;
        self.nodes
            .iter()
            .map(|node| node.nid)
            .filter(is_message)
            .collect()
    }

    pub fn node_mut(&mut self, nid: u32) -> &mut Node {
        self.nodes.iter_mut().find(|node| node.nid == nid).unwrap()
    }

    /// The block `bid`, to damage.
    pub fn block_mut(&mut self, bid: u64) -> &mut Vec<u8> {
        let block = self.blocks.iter_mut().find(|block| block.bid == bid);
        &mut block.unwrap().data
    }

    /// Adds a block of data, or of a tree when `internal`.
    pub fn add_block(&mut self, data: Vec<u8>, internal: bool) -> u64 {
        assert!(data.len() <= BLOCK_DATA);
        let bid = self.next_bid | if internal { 2 } else { 0 };
        self.next_bid += 4;
        self.blocks.push(Block { bid, data });
        bid
    }

    /// Adds data already split into blocks, with the tree it needs.
    fn blocks_of(&mut self, parts: Vec<Vec<u8>>) -> u64 {
        let total: usize = parts.iter().map(Vec::len).sum();
        let ids: Vec<u64> = parts
            .into_iter()
            .map(|part| self.add_block(part, false))
            .collect();
        match ids.len() {
            0 => 0,
            1 => ids[0],
            count if count <= 1021 => self.add_tree(1, total, &ids),
            _ => {
                let middle: Vec<u64> = ids
                    .chunks(1021)
                    .map(|chunk| {
                        let size = if chunk.contains(ids.last().unwrap()) {
                            total - (ids.len() - chunk.len()) * BLOCK_DATA
                        } else {
                            chunk.len() * BLOCK_DATA
                        };
                        self.add_tree(1, size, chunk)
                    })
                    .collect();
                self.add_tree(2, total, &middle)
            }
        }
    }

    pub fn add_tree(&mut self, level: u8, total: usize, ids: &[u64]) -> u64 {
        let mut data = vec![1, level];
        data.extend_from_slice(&(ids.len() as u16).to_le_bytes());
        data.extend_from_slice(&(total as u32).to_le_bytes());
        ids.iter()
            .for_each(|id| data.extend_from_slice(&id.to_le_bytes()));
        self.add_block(data, true)
    }

    pub fn add_data(&mut self, data: &[u8]) -> u64 {
        self.blocks_of(data.chunks(BLOCK_DATA).map(<[u8]>::to_vec).collect())
    }

    /// Adds a sub-node tree, of two levels when one block is too small.
    pub fn add_sub_nodes(&mut self, mut nodes: Vec<Node>) -> u64 {
        if nodes.is_empty() {
            return 0;
        }
        nodes.sort_by_key(|node| node.nid);
        let leaves: Vec<(u32, u64)> = nodes
            .chunks(340)
            .map(|chunk| {
                let mut data = vec![2, 0];
                data.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
                data.extend_from_slice(&[0; 4]);
                for node in chunk {
                    data.extend_from_slice(&u64::from(node.nid).to_le_bytes());
                    data.extend_from_slice(&node.data.to_le_bytes());
                    data.extend_from_slice(&node.sub.to_le_bytes());
                }
                (chunk[0].nid, self.add_block(data, true))
            })
            .collect();
        if leaves.len() == 1 {
            return leaves[0].1;
        }
        let mut data = vec![2, 1];
        data.extend_from_slice(&(leaves.len() as u16).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        for (nid, bid) in leaves {
            data.extend_from_slice(&u64::from(nid).to_le_bytes());
            data.extend_from_slice(&bid.to_le_bytes());
        }
        self.add_block(data, true)
    }

    fn index(&mut self) -> u32 {
        self.next_index += 1;
        self.next_index
    }

    /// Puts a value in the heap, or in a new sub-node when it is long.
    fn place(&mut self, heap: &mut Heap, sub: &mut Vec<Node>, bytes: Vec<u8>) -> u32 {
        if bytes.is_empty() {
            0
        } else if bytes.len() <= HEAP_ITEM {
            heap.add(bytes)
        } else {
            let nid = (self.index() << 5) | 0x1F;
            let data = self.add_data(&bytes);
            sub.push(Node { nid, data, sub: 0 });
            nid
        }
    }

    /// An object's properties and sub-nodes, as the node `nid`. `object` is
    /// the sub-node that property 0x3701 names, for an attached message.
    fn properties(
        &mut self,
        nid: u32,
        props: &Props,
        mut sub: Vec<Node>,
        object: Option<u32>,
    ) -> Node {
        let mut heap = Heap::new(0xBC);
        let mut records = Vec::new();
        let mut add = |id: u16, kind: u16, at: u32| {
            let mut record = id.to_le_bytes().to_vec();
            record.extend_from_slice(&kind.to_le_bytes());
            record.extend_from_slice(&at.to_le_bytes());
            records.push(record);
        };
        for (id, value) in &props.0 {
            let (kind, bytes, inline) = encoded(value);
            let at = if inline {
                u32::from_le_bytes(bytes.try_into().unwrap())
            } else {
                self.place(&mut heap, &mut sub, bytes)
            };
            add(*id, kind, at);
        }
        if let Some(object) = object {
            let mut bytes = object.to_le_bytes().to_vec();
            bytes.extend_from_slice(&[0; 4]);
            add(0x3701, 0x000D, heap.add(bytes));
        }
        records.sort_by_key(|record| u16::from_le_bytes([record[0], record[1]]));
        let root = heap.tree(2, 6, &records);
        let data = self.blocks_of(heap.build(root));
        let sub = self.add_sub_nodes(sub);
        Node { nid, data, sub }
    }

    /// A table of `rows`, each an id and its properties.
    fn table(&mut self, nid: u32, columns: &[Column], rows: &[(u32, &Props)]) -> Node {
        let ids: Vec<u32> = rows.iter().map(|(id, _)| *id).collect();
        self.table_with(nid, columns, rows, &ids)
    }

    /// Replaces the table `nid` by one of `rows` with no cells, whose index
    /// names the rows `indexed` instead.
    pub fn replace_table(&mut self, nid: u32, rows: &[u32], indexed: &[u32]) {
        let empty = Props::default();
        let rows: Vec<(u32, &Props)> = rows.iter().map(|id| (*id, &empty)).collect();
        let node = self.table_with(nid, &[], &rows, indexed);
        *self.node_mut(nid) = node;
    }

    fn table_with(
        &mut self,
        nid: u32,
        columns: &[Column],
        rows: &[(u32, &Props)],
        indexed: &[u32],
    ) -> Node {
        let mut heap = Heap::new(0x7C);
        let mut sub = Vec::new();
        // The id and version, then wide cells, then the rest, then the bits.
        let mut layout: Vec<(u16, u16, usize, usize)> = vec![(0x67F2, 3, 0, 4), (0x67F3, 3, 4, 4)];
        let mut at = 8;
        for wide in [true, false] {
            for (id, kind) in columns.iter().filter(|(_, kind)| (*kind == 0x40) == wide) {
                let size = if wide { 8 } else { 4 };
                layout.push((*id, *kind, at, size));
                at += size;
            }
        }
        let bits_at = at;
        let row_size = bits_at + layout.len().div_ceil(8);
        let mut matrix: Vec<Vec<u8>> = Vec::new();
        for (row_id, props) in rows {
            let mut row = vec![0_u8; row_size];
            row[..4].copy_from_slice(&row_id.to_le_bytes());
            row[bits_at] |= 0xC0;
            for (bit, (id, kind, at, size)) in layout.iter().enumerate().skip(2) {
                let Some((_, value)) = props.0.iter().find(|(have, _)| have == id) else {
                    continue;
                };
                let (found, bytes, _) = encoded(value);
                assert_eq!(found, *kind, "a table's column has one type");
                let cell = match kind {
                    0x03 | 0x40 => bytes,
                    _ => {
                        let at = self.place(&mut heap, &mut sub, bytes);
                        at.to_le_bytes().to_vec()
                    }
                };
                row[*at..at + size].copy_from_slice(&cell);
                row[bits_at + bit / 8] |= 0x80 >> (bit % 8);
            }
            matrix.push(row);
        }
        let mut index: Vec<Vec<u8>> = indexed
            .iter()
            .enumerate()
            .map(|(place, id)| [id.to_le_bytes(), (place as u32).to_le_bytes()].concat())
            .collect();
        index.sort_by_key(|record| u32::from_le_bytes(record[..4].try_into().unwrap()));
        let index = heap.tree(4, 4, &index);
        let matrix_at = if matrix.is_empty() {
            0
        } else if matrix.len() * row_size <= HEAP_ITEM {
            heap.add(matrix.concat())
        } else {
            let nid = (self.index() << 5) | 0x1F;
            // Every block but the last is full, its end unused.
            let each = BLOCK_DATA / row_size;
            let count = matrix.len().div_ceil(each);
            let parts = matrix.chunks(each).enumerate().map(|(at, rows)| {
                let mut part = rows.concat();
                if at + 1 < count {
                    part.resize(BLOCK_DATA, 0xEE);
                }
                part
            });
            let parts = parts.collect();
            let data = self.blocks_of(parts);
            sub.push(Node { nid, data, sub: 0 });
            nid
        };
        let mut info = vec![0x7C, layout.len() as u8];
        for end in [bits_at, bits_at, bits_at, row_size] {
            info.extend_from_slice(&(end as u16).to_le_bytes());
        }
        info.extend_from_slice(&index.to_le_bytes());
        info.extend_from_slice(&matrix_at.to_le_bytes());
        info.extend_from_slice(&[0; 4]);
        let mut described: Vec<_> = layout.iter().enumerate().collect();
        described.sort_by_key(|(_, (id, ..))| *id);
        for (bit, (id, kind, at, size)) in described {
            info.extend_from_slice(&kind.to_le_bytes());
            info.extend_from_slice(&id.to_le_bytes());
            info.extend_from_slice(&(*at as u16).to_le_bytes());
            info.extend_from_slice(&[*size as u8, bit as u8]);
        }
        let root = heap.add(info);
        let data = self.blocks_of(heap.build(root));
        let sub = self.add_sub_nodes(sub);
        Node { nid, data, sub }
    }

    /// A message as the node `nid`. One with neither recipients nor
    /// attachments has no tables, as Purview writes it (Observed).
    fn message(&mut self, nid: u32, message: &Message) -> Node {
        let mut sub = Vec::new();
        if !message.recipients.is_empty() {
            let rows: Vec<(u32, &Props)> = (1..).zip(&message.recipients).collect();
            sub.push(self.table(0x692, &RECIPIENT_COLUMNS, &rows));
        }
        let attached = message
            .embedded
            .iter()
            .map(|(props, inner)| (props, Some(inner)));
        let files = message.attachments.iter().map(|props| (props, None));
        let mut ids = Vec::new();
        for (props, inner) in files.chain(attached) {
            let nid = (self.index() << 5) | 5;
            let node = match inner {
                Some(inner) => {
                    let object = (self.index() << 5) | 4;
                    let inner = self.message(object, inner);
                    self.properties(nid, props, vec![inner], Some(object))
                }
                None => self.properties(nid, props, Vec::new(), None),
            };
            sub.push(node);
            ids.push(nid);
        }
        if !ids.is_empty() {
            let none = Props::default();
            let rows: Vec<(u32, &Props)> = ids.iter().map(|nid| (*nid, &none)).collect();
            sub.push(self.table(0x671, &[], &rows));
        }
        self.properties(nid, &message.props, sub, None)
    }

    fn folder(&mut self, nid: u32, folder: &Folder) {
        let name = Props::default().with(0x3001, Value::Unicode(folder.name.clone()));
        let node = self.properties(nid, &name, Vec::new(), None);
        self.nodes.push(node);
        let messages: Vec<(u32, &Props)> = folder
            .messages
            .iter()
            .map(|message| ((self.index() << 5) | 4, &message.props))
            .collect();
        let table = self.table((nid & !0x1F) | 0x0E, &CONTENTS_COLUMNS, &messages);
        self.nodes.push(table);
        for ((held, _), message) in messages.iter().zip(&folder.messages) {
            let node = self.message(*held, message);
            self.nodes.push(node);
            self.parents.push((*held, nid));
        }
        let none = Props::default();
        let folders: Vec<(u32, &Props)> = folder
            .folders
            .iter()
            .map(|_| ((self.index() << 5) | 2, &none))
            .collect();
        let table = self.table((nid & !0x1F) | 0x0D, &[], &folders);
        self.nodes.push(table);
        for ((held, _), folder) in folders.iter().zip(&folder.folders) {
            self.parents.push((*held, nid));
            self.folder(*held, folder);
        }
    }

    /// The file's bytes.
    pub fn build(&self) -> Vec<u8> {
        let mut file = vec![0_u8; 0x4400];
        let mut leaves = Vec::new();
        for block in &self.blocks {
            file.resize(file.len().next_multiple_of(64), 0);
            let at = file.len() as u64;
            let mut data = block.data.clone();
            if block.bid & 2 == 0 {
                encode(self.crypt, &mut data, block.bid as u32);
            }
            let size = data.len();
            let sum = crc(&data);
            data.resize((size + 16).next_multiple_of(64) - 16, 0);
            data.extend_from_slice(&(size as u16).to_le_bytes());
            data.extend_from_slice(&signature(at, block.bid).to_le_bytes());
            data.extend_from_slice(&sum.to_le_bytes());
            data.extend_from_slice(&block.bid.to_le_bytes());
            file.extend_from_slice(&data);
            let mut entry = block.bid.to_le_bytes().to_vec();
            entry.extend_from_slice(&at.to_le_bytes());
            entry.extend_from_slice(&(size as u16).to_le_bytes());
            entry.extend_from_slice(&[2, 0, 0, 0, 0, 0]);
            leaves.push(entry);
        }
        file.resize(file.len().next_multiple_of(512), 0);
        leaves.sort_by_key(|entry| u64::from_le_bytes(entry[..8].try_into().unwrap()));
        let mut page_id = 0x1_0000;
        let blocks = tree_pages(&mut file, 0x80, leaves, &mut page_id);
        let mut nodes = self.nodes.clone();
        nodes.sort_by_key(|node| node.nid);
        let leaves = nodes
            .iter()
            .map(|node| {
                let mut entry = u64::from(node.nid).to_le_bytes().to_vec();
                entry.extend_from_slice(&node.data.to_le_bytes());
                entry.extend_from_slice(&node.sub.to_le_bytes());
                let holds = |(held, _): &&(u32, u32)| *held == node.nid;
                let parent = self.parents.iter().find(holds).map_or(0, |found| found.1);
                entry.extend_from_slice(&u64::from(parent).to_le_bytes());
                entry
            })
            .collect();
        let nodes = tree_pages(&mut file, 0x81, leaves, &mut page_id);
        let len = file.len() as u64;
        file[..4].copy_from_slice(b"!BDN");
        file[8..10].copy_from_slice(b"SM");
        file[10..12].copy_from_slice(&23_u16.to_le_bytes());
        file[12..14].copy_from_slice(&19_u16.to_le_bytes());
        file[14..16].copy_from_slice(&[1, 1]);
        file[184..192].copy_from_slice(&len.to_le_bytes());
        for (at, (bid, place)) in [(216, nodes), (232, blocks)] {
            file[at..at + 8].copy_from_slice(&bid.to_le_bytes());
            file[at + 8..at + 16].copy_from_slice(&place.to_le_bytes());
        }
        file[512] = 0x80;
        file[513] = self.crypt as u8;
        sign_header(&mut file);
        file
    }
}

/// Writes the header's two checksums again, after a change to it.
pub fn sign_header(file: &mut [u8]) {
    let part = crc(&file[8..479]);
    file[4..8].copy_from_slice(&part.to_le_bytes());
    let full = crc(&file[8..524]);
    file[524..528].copy_from_slice(&full.to_le_bytes());
}

/// Writes page trailer and checksum again, after a change to the page at
/// `at`.
pub fn sign_page(file: &mut [u8], at: usize) {
    let sum = crc(&file[at..at + 496]);
    file[at + 500..at + 504].copy_from_slice(&sum.to_le_bytes());
}

/// Writes a B-tree's pages, and gives the root's id and place.
fn tree_pages(
    file: &mut Vec<u8>,
    kind: u8,
    mut entries: Vec<Vec<u8>>,
    page_id: &mut u64,
) -> (u64, u64) {
    let mut level = 0;
    loop {
        let size = entries.first().map_or(24, Vec::len);
        let mut parents = Vec::new();
        let chunks: Vec<Vec<Vec<u8>>> = if entries.is_empty() {
            vec![Vec::new()]
        } else {
            entries.chunks(488 / size).map(<[_]>::to_vec).collect()
        };
        for chunk in &chunks {
            let (at, bid) = (file.len() as u64, *page_id);
            *page_id += 4;
            let mut page = chunk.concat();
            page.resize(488, 0);
            page.extend_from_slice(&[chunk.len() as u8, (488 / size) as u8, size as u8, level]);
            page.extend_from_slice(&[0; 4]);
            page.extend_from_slice(&[kind, kind]);
            page.extend_from_slice(&signature(at, bid).to_le_bytes());
            page.extend_from_slice(&crc(&page[..496]).to_le_bytes());
            page.extend_from_slice(&bid.to_le_bytes());
            file.extend_from_slice(&page);
            let mut parent = chunk
                .first()
                .map_or(vec![0; 8], |entry| entry[..8].to_vec());
            parent.extend_from_slice(&bid.to_le_bytes());
            parent.extend_from_slice(&at.to_le_bytes());
            parents.push(parent);
        }
        if let [root] = parents.as_slice() {
            let part = |at: usize| u64::from_le_bytes(root[at..at + 8].try_into().unwrap());
            return (part(8), part(16));
        }
        entries = parents;
        level += 1;
    }
}

/// The checksum of MS-PST 5.3, a bit at a time.
fn crc(data: &[u8]) -> u32 {
    data.iter().fold(0, |value, byte| {
        (0..8).fold(value ^ u32::from(*byte), |value, _| {
            (value >> 1) ^ if value & 1 == 1 { 0xEDB8_8320 } else { 0 }
        })
    })
}

fn signature(at: u64, bid: u64) -> u16 {
    let mixed = (at ^ bid) as u32;
    (mixed >> 16) as u16 ^ mixed as u16
}

/// Encodes a block's data. The permutation is found from the reader's own
/// decoding, which libpff's reading of a real export confirms (Observed).
fn encode(crypt: Crypt, data: &mut [u8], bid: u32) {
    use ms_purview_cli::pst::Crypt as Reader;
    match crypt {
        Crypt::None => {}
        Crypt::Permute => {
            let mut plain: Vec<u8> = (0..=255).collect();
            Reader::Permute.decode(&mut plain, 0);
            let mut table = [0_u8; 256];
            (0..=255_u8).for_each(|at| table[usize::from(plain[usize::from(at)])] = at);
            data.iter_mut()
                .for_each(|byte| *byte = table[usize::from(*byte)]);
        }
        // Its own inverse.
        Crypt::Cyclic => Reader::Cyclic.decode(data, u64::from(bid)),
    }
}

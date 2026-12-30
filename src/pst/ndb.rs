//! The node database layer (MS-PST 2.2, Docs): the header, the node and
//! block B-trees, blocks, data trees and sub-node trees.
//!
//! The file is an outside sender's and a colleague's data and is read as
//! hostile. Every page and block must lie inside the file and pass its
//! checksum, signature and id; every tree's level must fall by exactly one
//! at each step; no block may be used twice within one tree; and every byte
//! read is charged to a `Budget` first.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use super::crypt::{crc, signature, Crypt};
use super::PstError;

const PAGE: usize = 512;
/// A page's entries and their counts, before its trailer.
const PAGE_BODY: usize = 496;
/// The bytes of a page's entries.
const PAGE_ENTRIES: usize = 488;
/// The most data one block holds: 8,192 bytes less the trailer.
pub const BLOCK_DATA: usize = 8176;
const TRAILER: usize = 16;
/// The deepest B-tree read. Seven levels of the least full pages a writer
/// makes hold more nodes than a file of any size read here.
const MAX_LEVEL: u8 = 8;
/// The B-tree pages and blocks kept, 2 MiB of each; when either is full it
/// is emptied.
const CACHED_PAGES: usize = 4096;
const CACHED_BLOCKS: usize = 256;
/// What finding a block in the file's index is charged: a page. It can take
/// one page a level, and the same whether or not they are in the cache, so
/// that what an item costs does not depend on what was read before it.
const LOOKUP: u64 = PAGE as u64;
const BLOCK_TREE: u8 = 0x80;
const NODE_TREE: u8 = 0x81;

pub(super) fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

pub(super) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

pub(super) fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// The bytes a read may still take.
#[derive(Debug, Clone, Copy)]
pub struct Budget(u64);

impl Budget {
    pub fn new(bytes: u64) -> Self {
        Self(bytes)
    }

    /// Takes `bytes`, before they are read or allocated. Once they are more
    /// than is left nothing is, so that what follows does not depend on how
    /// the charge was divided, which a block kept in memory changes.
    pub fn charge(&mut self, bytes: u64) -> Result<(), PstError> {
        let left = self.0.checked_sub(bytes);
        self.0 = left.unwrap_or(0);
        left.map(drop).ok_or(PstError::TooLarge)
    }
}

/// Where a page is, and its id.
#[derive(Debug, Clone, Copy)]
struct Bref {
    bid: u64,
    at: u64,
}

/// A node: its data and its sub-nodes, each a block id or 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Node {
    pub data: u64,
    pub sub: u64,
}

/// The data blocks of one node, in order, and the bytes they hold in all.
#[derive(Debug, Clone, Default)]
pub struct DataTree {
    pub blocks: Vec<u64>,
    pub total: u64,
}

/// A node's sub-nodes, by node id.
pub type SubNodes = BTreeMap<u32, Node>;

pub struct Ndb<R> {
    input: R,
    len: u64,
    crypt: Crypt,
    nodes: Bref,
    blocks: Bref,
    pages: HashMap<u64, Arc<[u8]>>,
    data: HashMap<u64, Arc<[u8]>>,
}

/// Whether a block holds a tree's structure rather than data.
fn is_internal(bid: u64) -> bool {
    bid & 2 != 0
}

/// A block id without its lowest bit, which readers ignore (Docs).
fn plain(bid: u64) -> u64 {
    bid & !1
}

impl<R: Read + Seek> Ndb<R> {
    /// Checks the header of a file of `len` bytes.
    pub fn open(mut input: R, len: u64) -> Result<Self, PstError> {
        const HEADER: usize = 564;
        let bad = PstError::Unreadable("the file has no PST header that can be read");
        let mut header = [0_u8; HEADER];
        input.seek(SeekFrom::Start(0)).map_err(|_| bad)?;
        input.read_exact(&mut header).map_err(|_| bad)?;
        if header[..4] != *b"!BDN" || header[8..10] != *b"SM" {
            return Err(bad);
        }
        let u16_of = |at| u16_at(&header, at).unwrap_or_default();
        let u32_of = |at| u32_at(&header, at).unwrap_or_default();
        let u64_of = |at| u64_at(&header, at).unwrap_or_default();
        // The version comes first: an ANSI file's header has another layout.
        match u16_of(10) {
            23 => {}
            14 | 15 => {
                return Err(PstError::Unsupported(
                    "an ANSI PST, of Outlook 2002 or before",
                ));
            }
            _ => return Err(PstError::Unsupported("a PST or OST version not read here")),
        }
        if u32_of(4) != crc(&header[8..479]) || u32_of(524) != crc(&header[8..524]) {
            return Err(PstError::Unreadable("the header's checksum does not match"));
        }
        let crypt = match header[513] {
            0 => Crypt::None,
            1 => Crypt::Permute,
            2 => Crypt::Cyclic,
            _ => return Err(PstError::Unsupported("an encryption not read here")),
        };
        if u64_of(184) > len {
            return Err(PstError::Unreadable(
                "the file is shorter than its header says",
            ));
        }
        Ok(Self {
            input,
            len,
            crypt,
            nodes: Bref {
                bid: u64_of(216),
                at: u64_of(224),
            },
            blocks: Bref {
                bid: u64_of(232),
                at: u64_of(240),
            },
            pages: HashMap::new(),
            data: HashMap::new(),
        })
    }

    fn read(&mut self, at: u64, size: usize) -> Result<Vec<u8>, PstError> {
        let end = at.checked_add(size as u64);
        if at == 0 || end.is_none_or(|end| end > self.len) {
            return Err(PstError::Unreadable(
                "a part of the PST lies outside the file",
            ));
        }
        let mut bytes = vec![0_u8; size];
        self.input
            .seek(SeekFrom::Start(at))
            .and_then(|_| self.input.read_exact(&mut bytes))
            .map_err(|error| PstError::Io(error.kind()))?;
        Ok(bytes)
    }

    /// A B-tree page, checked: its kind, id, signature and checksum.
    fn page(&mut self, from: Bref, kind: u8) -> Result<Arc<[u8]>, PstError> {
        if let Some(page) = self.pages.get(&from.at) {
            // A page is cached under its place; its kind and id must still
            // be the ones asked for.
            if page[496] == kind && u64_at(page, 504) == Some(from.bid) {
                return Ok(page.clone());
            }
            return Err(PstError::Unreadable(
                "an index page is not the one expected",
            ));
        }
        let page = self.read(from.at, PAGE)?;
        if page[496] != kind || page[497] != kind || u64_at(&page, 504) != Some(from.bid) {
            return Err(PstError::Unreadable(
                "an index page is not the one expected",
            ));
        }
        if u32_at(&page, 500) != Some(crc(&page[..PAGE_BODY]))
            || u16_at(&page, 498) != Some(signature(from.at, from.bid))
        {
            return Err(PstError::Unreadable(
                "an index page's checksum does not match",
            ));
        }
        let page: Arc<[u8]> = page.into();
        if self.pages.len() >= CACHED_PAGES {
            self.pages.clear();
        }
        self.pages.insert(from.at, page.clone());
        Ok(page)
    }

    /// A page's entries and level: `size` bytes used of each entry, the
    /// level one less than its parent's.
    fn entries(
        page: &[u8],
        parent: Option<u8>,
        leaf: usize,
    ) -> Result<(u8, usize, usize), PstError> {
        let (count, each, level) = (usize::from(page[488]), usize::from(page[490]), page[491]);
        let fits = match parent {
            None => level <= MAX_LEVEL,
            Some(parent) => parent.checked_sub(1) == Some(level),
        };
        if !fits {
            return Err(PstError::Unreadable("an index page is at the wrong level"));
        }
        let least = if level == 0 { leaf } else { 24 };
        if each < least || count * each > PAGE_ENTRIES {
            return Err(PstError::Unreadable("an index page's entries do not fit"));
        }
        Ok((level, count, each))
    }

    /// The leaf entry of `key` in the tree from `root`: its first `N` bytes.
    fn find<const N: usize>(
        &mut self,
        root: Bref,
        kind: u8,
        key: u64,
    ) -> Result<Option<[u8; N]>, PstError> {
        let (mut from, mut parent) = (root, None);
        // The level falls at each step, so this ends.
        loop {
            let page = self.page(from, kind)?;
            let (level, count, each) = Self::entries(&page, parent, N)?;
            let mask = if kind == BLOCK_TREE { !1 } else { u64::MAX };
            // The last entry whose key is not past the one wanted.
            let (mut low, mut high) = (0, count);
            while low < high {
                let middle = (low + high) / 2;
                if u64_at(&page, middle * each).unwrap_or(u64::MAX) & mask <= key {
                    low = middle + 1;
                } else {
                    high = middle;
                }
            }
            let Some(at) = low.checked_sub(1).map(|index| index * each) else {
                return Ok(None);
            };
            if level == 0 {
                let entry = page[at..at + N].try_into().expect("N bytes");
                let found = u64_at(&page, at).unwrap_or_default() & mask;
                return Ok((found == key).then_some(entry));
            }
            from = Bref {
                bid: u64_at(&page, at + 8).unwrap_or_default(),
                at: u64_at(&page, at + 16).unwrap_or_default(),
            };
            parent = Some(level);
        }
    }

    /// The node `nid` of the file.
    pub fn node(&mut self, nid: u32) -> Result<Option<Node>, PstError> {
        let entry = self.find::<32>(self.nodes, NODE_TREE, u64::from(nid))?;
        Ok(entry.map(|entry| Node {
            data: u64_at(&entry, 8).unwrap_or_default(),
            sub: u64_at(&entry, 16).unwrap_or_default(),
        }))
    }

    /// Calls `each` with the id of every node of the file, in order, once
    /// both indexes are known to give each node and each block once.
    pub fn every_node(&mut self, mut each: impl FnMut(u32)) -> Result<(), PstError> {
        self.every_key(self.blocks, BLOCK_TREE, |_| {})?;
        // A node's key is its id, in 8 bytes.
        self.every_key(self.nodes, NODE_TREE, |key| each(key as u32))
    }

    /// Calls `each` with every key of the tree from `root`, in order. The
    /// keys must rise from first to last, so none is there twice, and a page
    /// met twice ends the walk at once. Each must lie between the keys its
    /// parents give for its page, or `find` would miss it.
    fn every_key(
        &mut self,
        root: Bref,
        kind: u8,
        mut each: impl FnMut(u64),
    ) -> Result<(), PstError> {
        let (leaf, mask) = match kind {
            BLOCK_TREE => (24, !1),
            _ => (32, u64::MAX),
        };
        let out_of_order = PstError::Unreadable("an index is out of order");
        let mut last = None;
        let mut left = vec![(root, None, (0, u64::MAX))];
        while let Some((from, parent, (least, below))) = left.pop() {
            let page = self.page(from, kind)?;
            let (level, count, size) = Self::entries(&page, parent, leaf)?;
            if count == 0 && parent.is_some() {
                return Err(PstError::Unreadable("an index page is empty"));
            }
            if level > 0 {
                let mut below = below;
                for index in (0..count).rev() {
                    let first = u64_at(&page, index * size).unwrap_or_default() & mask;
                    if first < least || first >= below {
                        return Err(out_of_order);
                    }
                    let child = Bref {
                        bid: u64_at(&page, index * size + 8).unwrap_or_default(),
                        at: u64_at(&page, index * size + 16).unwrap_or_default(),
                    };
                    left.push((child, Some(level), (first, below)));
                    below = first;
                }
                continue;
            }
            for at in (0..count).map(|index| index * size) {
                let key = u64_at(&page, at).unwrap_or_default() & mask;
                let known = kind == BLOCK_TREE || u32::try_from(key).is_ok();
                if last.is_some_and(|last| key <= last) || key < least || key >= below || !known {
                    return Err(out_of_order);
                }
                last = Some(key);
                each(key);
            }
        }
        Ok(())
    }

    /// Where block `bid` is and its size, from the file's index.
    fn place(&mut self, bid: u64, budget: &mut Budget) -> Result<(u64, usize), PstError> {
        budget.charge(LOOKUP)?;
        let entry = self
            .find::<24>(self.blocks, BLOCK_TREE, plain(bid))?
            .ok_or(PstError::Unreadable("a block is not in the file's index"))?;
        let at = u64_at(&entry, 8).unwrap_or_default();
        let size = usize::from(u16_at(&entry, 16).unwrap_or_default());
        if size > BLOCK_DATA {
            return Err(PstError::Unreadable(
                "a block is larger than a block can be",
            ));
        }
        if at.saturating_add((size + TRAILER) as u64) > self.len {
            return Err(PstError::Unreadable(
                "a part of the PST lies outside the file",
            ));
        }
        Ok((at, size))
    }

    /// The size of block `bid`, without reading it.
    pub fn size(&mut self, bid: u64, budget: &mut Budget) -> Result<usize, PstError> {
        Ok(self.place(bid, budget)?.1)
    }

    /// The bytes of block `bid`, checked and decoded, charged the same from
    /// the cache.
    pub fn block(&mut self, bid: u64, budget: &mut Budget) -> Result<Arc<[u8]>, PstError> {
        let bid = plain(bid);
        if let Some(data) = self.data.get(&bid) {
            budget.charge(LOOKUP + data.len() as u64)?;
            return Ok(data.clone());
        }
        let (at, size) = self.place(bid, budget)?;
        budget.charge(size as u64)?;
        let whole = (size + TRAILER).next_multiple_of(64);
        let mut bytes = self.read(at, whole)?;
        let trailer = whole - TRAILER;
        let stored = u64_at(&bytes, trailer + 8).unwrap_or_default();
        if u16_at(&bytes, trailer).map(usize::from) != Some(size)
            || plain(stored) != bid
            || u16_at(&bytes, trailer + 2) != Some(signature(at, stored))
            || u32_at(&bytes, trailer + 4) != Some(crc(&bytes[..size]))
        {
            return Err(PstError::Unreadable("a block's checksum does not match"));
        }
        bytes.truncate(size);
        if !is_internal(bid) {
            self.crypt.decode(&mut bytes, stored);
        }
        let data: Arc<[u8]> = bytes.into();
        if self.data.len() >= CACHED_BLOCKS {
            self.data.clear();
        }
        self.data.insert(bid, data.clone());
        Ok(data)
    }

    /// The ids in a tree block of `kind` at `level`, each `size` bytes
    /// apart from offset 8.
    fn tree_block(block: &[u8], kind: u8, level: u8, size: usize) -> Result<usize, PstError> {
        let count = usize::from(u16_at(block, 2).unwrap_or_default());
        // A tree that names nothing would hide what it should name.
        if count == 0
            || block.first() != Some(&kind)
            || block.get(1) != Some(&level)
            || block.len() < 8 + count * size
        {
            return Err(PstError::Unreadable("a block tree is malformed"));
        }
        Ok(count)
    }

    /// The data blocks of `bid`, which is one block of data or the root of a
    /// tree of them. The tree's own blocks are charged to `budget`; no block
    /// of data is read, and their sizes in the file's index must add up to
    /// the size the tree declares.
    pub fn tree(&mut self, bid: u64, budget: &mut Budget) -> Result<DataTree, PstError> {
        if plain(bid) == 0 {
            return Ok(DataTree::default());
        }
        if !is_internal(bid) {
            return Ok(DataTree {
                blocks: vec![bid],
                total: self.size(bid, budget)? as u64,
            });
        }
        let root = self.block(bid, budget)?;
        let total = u64::from(u32_at(&root, 4).unwrap_or_default());
        let mut seen = HashSet::from([plain(bid)]);
        let mut blocks = Vec::new();
        let level = root.get(1).copied().unwrap_or_default();
        let count = match level {
            1 | 2 => Self::tree_block(&root, 1, level, 8)?,
            _ => return Err(PstError::Unreadable("a block tree is malformed")),
        };
        for index in 0..count {
            let child = u64_at(&root, 8 + index * 8).unwrap_or_default();
            if level == 1 {
                blocks.push(child);
                continue;
            }
            if !is_internal(child) || !seen.insert(plain(child)) {
                return Err(PstError::Unreadable("a block tree uses a block twice"));
            }
            let middle = self.block(child, budget)?;
            let inner = Self::tree_block(&middle, 1, 1, 8)?;
            blocks.extend((0..inner).filter_map(|at| u64_at(&middle, 8 + at * 8)));
        }
        if blocks
            .iter()
            .any(|block| is_internal(*block) || !seen.insert(plain(*block)))
        {
            return Err(PstError::Unreadable("a block tree uses a block twice"));
        }
        let mut sum = 0;
        for block in &blocks {
            sum += self.size(*block, budget)? as u64;
        }
        if sum != total {
            return Err(PstError::Unreadable("a block tree declares the wrong size"));
        }
        Ok(DataTree { blocks, total })
    }

    /// The whole of the data of `bid`, in one piece.
    pub fn whole(&mut self, bid: u64, budget: &mut Budget) -> Result<Vec<u8>, PstError> {
        let tree = self.tree(bid, budget)?;
        let mut whole = Vec::new();
        for block in &tree.blocks {
            whole.extend_from_slice(&self.block(*block, budget)?);
            if whole.len() as u64 > tree.total {
                break;
            }
        }
        if whole.len() as u64 != tree.total {
            return Err(PstError::Unreadable("a block tree declares the wrong size"));
        }
        Ok(whole)
    }

    /// The sub-nodes listed by the tree at `bid`, 0 for none.
    pub fn sub_nodes(&mut self, bid: u64, budget: &mut Budget) -> Result<SubNodes, PstError> {
        let mut nodes = SubNodes::new();
        if plain(bid) == 0 {
            return Ok(nodes);
        }
        let root = self.block(bid, budget)?;
        let mut leaves = Vec::new();
        match root.get(1).copied() {
            Some(0) => leaves.push(root),
            Some(1) => {
                let mut seen = HashSet::from([plain(bid)]);
                for index in 0..Self::tree_block(&root, 2, 1, 16)? {
                    let child = u64_at(&root, 8 + index * 16 + 8).unwrap_or_default();
                    if !seen.insert(plain(child)) {
                        return Err(PstError::Unreadable("a sub-node tree uses a block twice"));
                    }
                    leaves.push(self.block(child, budget)?);
                }
            }
            _ => return Err(PstError::Unreadable("a sub-node tree is malformed")),
        }
        for leaf in leaves {
            for at in (0..Self::tree_block(&leaf, 2, 0, 24)?).map(|index| 8 + index * 24) {
                let node = Node {
                    data: u64_at(&leaf, at + 8).unwrap_or_default(),
                    sub: u64_at(&leaf, at + 16).unwrap_or_default(),
                };
                if nodes
                    .insert(u32_at(&leaf, at).unwrap_or_default(), node)
                    .is_some()
                {
                    return Err(PstError::Unreadable("a sub-node is listed twice"));
                }
            }
        }
        Ok(nodes)
    }
}

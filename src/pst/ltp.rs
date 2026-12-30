//! Lists, tables and properties (MS-PST 2.3, Docs): the heap in a node, the
//! B-tree in a heap, property contexts and table contexts.
//!
//! Every offset is checked before it is used, a record that cannot be read
//! is an error and never the end of a list, and every heap item given out is
//! charged to the budget, so that items that overlap cannot multiply.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek};
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::ndb::{u16_at, u32_at, u64_at, Budget, DataTree, Ndb, Node, SubNodes, BLOCK_DATA};
use super::PstError;
use crate::msg::body::{decode_codepage, Html};
use crate::msg::props::{filetime, utf16le};

const HEAP: u8 = 0xEC;
const TREE: u8 = 0xB5;
const PROPERTIES: u8 = 0xBC;
const TABLE: u8 = 0x7C;
/// The deepest tree in a heap; three levels hold more than a heap can.
const MAX_LEVELS: u8 = 8;
/// The most records of one tree, such as a table's rows: with their ids and
/// places, some 100 MiB.
const MAX_RECORDS: usize = 5_000_000;
/// The heap blocks kept for one node.
const HEAP_BLOCKS: usize = 64;

/// A property with no value, and one that could not be had when the file was
/// written.
const PT_NULL: u16 = 0x0001;
const PT_ERROR: u16 = 0x000A;
const PT_SHORT: u16 = 0x0002;
const PT_LONG: u16 = 0x0003;
const PT_BOOLEAN: u16 = 0x000B;
const PT_OBJECT: u16 = 0x000D;
const PT_STRING8: u16 = 0x001E;
const PT_UNICODE: u16 = 0x001F;
const PT_SYSTIME: u16 = 0x0040;
const PT_BINARY: u16 = 0x0102;

const fn bad(what: &'static str) -> PstError {
    PstError::Unreadable(what)
}

/// A heap in a node's data: items named by a block and an index in it.
struct Heap {
    tree: DataTree,
    /// What the heap holds: `PROPERTIES` or `TABLE`.
    kind: u8,
    root: u32,
    loaded: HashMap<usize, Arc<[u8]>>,
}

impl Heap {
    fn open<R: Read + Seek>(
        ndb: &mut Ndb<R>,
        data: u64,
        kind: u8,
        budget: &mut Budget,
    ) -> Result<Self, PstError> {
        let mut heap = Self {
            tree: ndb.tree(data, budget)?,
            kind,
            root: 0,
            loaded: HashMap::new(),
        };
        let first = heap.block(ndb, 0, budget)?;
        if first.get(2) != Some(&HEAP) || first.get(3) != Some(&heap.kind) {
            return Err(bad("a node does not hold the kind of data expected"));
        }
        heap.root = u32_at(&first, 4).unwrap_or_default();
        Ok(heap)
    }

    fn block<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        index: usize,
        budget: &mut Budget,
    ) -> Result<Arc<[u8]>, PstError> {
        if let Some(block) = self.loaded.get(&index) {
            return Ok(block.clone());
        }
        let bid = *self
            .tree
            .blocks
            .get(index)
            .ok_or(bad("a heap item is outside its heap"))?;
        let block = ndb.block(bid, budget)?;
        if self.loaded.len() >= HEAP_BLOCKS {
            self.loaded.clear();
        }
        self.loaded.insert(index, block.clone());
        Ok(block)
    }

    /// Where item `hid` is: its block, and the bytes in it.
    fn place<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        hid: u32,
        budget: &mut Budget,
    ) -> Result<(Arc<[u8]>, std::ops::Range<usize>), PstError> {
        let outside = bad("a heap item is outside its heap");
        let index = ((hid >> 5) & 0x7FF) as usize;
        if hid & 0x1F != 0 || index == 0 {
            return Err(outside);
        }
        let block = self.block(ndb, (hid >> 16) as usize, budget)?;
        let map = usize::from(u16_at(&block, 0).ok_or(outside)?);
        let count = usize::from(u16_at(&block, map).ok_or(outside)?);
        if index > count {
            return Err(outside);
        }
        let start = usize::from(u16_at(&block, map + 4 + (index - 1) * 2).ok_or(outside)?);
        let end = usize::from(u16_at(&block, map + 4 + index * 2).ok_or(outside)?);
        if start > end || end > map {
            return Err(outside);
        }
        Ok((block, start..end))
    }

    fn item<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        hid: u32,
        budget: &mut Budget,
    ) -> Result<Vec<u8>, PstError> {
        let (block, range) = self.place(ndb, hid, budget)?;
        budget.charge(range.len() as u64)?;
        Ok(block[range].to_vec())
    }

    /// The records of the tree whose header is `hid`, end to end and in key
    /// order: keys of `key` bytes, each followed by `value` bytes.
    fn records<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        hid: u32,
        key: u8,
        value: u8,
        budget: &mut Budget,
    ) -> Result<Vec<u8>, PstError> {
        let malformed = bad("a tree in a heap is malformed");
        let header = self.item(ndb, hid, budget)?;
        let levels = *header.get(3).ok_or(malformed)?;
        if header[..3] != [TREE, key, value] || levels > MAX_LEVELS {
            return Err(malformed);
        }
        let root = u32_at(&header, 4).ok_or(malformed)?;
        let mut records = Vec::new();
        if root == 0 {
            return Ok(records);
        }
        // The header is not one of the tree's own items.
        let mut seen = HashSet::from([hid]);
        if !seen.insert(root) {
            return Err(malformed);
        }
        let mut left = vec![(root, levels)];
        while let Some((hid, level)) = left.pop() {
            let item = self.item(ndb, hid, budget)?;
            let size = usize::from(key) + if level == 0 { usize::from(value) } else { 4 };
            if item.is_empty() || !item.len().is_multiple_of(size) {
                return Err(malformed);
            }
            if level == 0 {
                if (records.len() + item.len()) / size > MAX_RECORDS {
                    return Err(PstError::TooLarge);
                }
                records.extend_from_slice(&item);
                continue;
            }
            for entry in item.chunks_exact(size).rev() {
                let child = u32_at(entry, usize::from(key)).ok_or(malformed)?;
                if !seen.insert(child) {
                    return Err(malformed);
                }
                left.push((child, level - 1));
            }
        }
        Ok(records)
    }
}

/// A value too large for its record: in the heap, or a sub-node of its own.
fn value<R: Read + Seek>(
    ndb: &mut Ndb<R>,
    heap: &mut Heap,
    sub: &SubNodes,
    id: u32,
    budget: &mut Budget,
) -> Result<Vec<u8>, PstError> {
    match id {
        0 => Ok(Vec::new()),
        hid if hid & 0x1F == 0 => heap.item(ndb, hid, budget),
        nid => {
            let node = sub.get(&nid).ok_or(bad("a property's data is missing"))?;
            ndb.whole(node.data, budget)
        }
    }
}

/// A string value as text: no trailing NUL, and `None` when empty. Half a
/// UTF-16 unit means that some of the text is lost.
fn text(kind: u16, bytes: &[u8], codepage: Option<u32>) -> Result<Option<String>, PstError> {
    let text = match kind {
        PT_UNICODE if bytes.len().is_multiple_of(2) => utf16le(bytes),
        PT_UNICODE => return Err(bad("a string's size is not a whole number of characters")),
        PT_STRING8 => decode_codepage(bytes, codepage.or(Some(1252))),
        _ => return Ok(None),
    };
    let text = text.trim_end_matches('\0');
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

/// The properties of one object, each read when asked for.
pub struct Properties {
    heap: Heap,
    /// The object's sub-nodes: its large values, and its tables and
    /// attachments.
    pub sub: SubNodes,
    entries: BTreeMap<u16, (u16, u32)>,
    codepage: Option<u32>,
}

impl Properties {
    pub fn open<R: Read + Seek>(
        ndb: &mut Ndb<R>,
        node: Node,
        budget: &mut Budget,
    ) -> Result<Self, PstError> {
        let mut heap = Heap::open(ndb, node.data, PROPERTIES, budget)?;
        let records = heap.records(ndb, heap.root, 2, 6, budget)?;
        let mut entries = BTreeMap::new();
        for record in records.as_chunks::<8>().0 {
            let id = u16::from_le_bytes([record[0], record[1]]);
            let kind = u16::from_le_bytes([record[2], record[3]]);
            let at = u32::from_le_bytes([record[4], record[5], record[6], record[7]]);
            if entries.insert(id, (kind, at)).is_some() {
                return Err(bad("a property is listed twice"));
            }
        }
        Ok(Self {
            heap,
            sub: ndb.sub_nodes(node.sub, budget)?,
            entries,
            codepage: None,
        })
    }

    /// The code page of 8-bit strings.
    pub fn set_codepage(&mut self, codepage: Option<u32>) {
        self.codepage = codepage;
    }

    /// Whether no property is an error in place of a value.
    pub fn whole(&self) -> bool {
        self.entries.values().all(|(kind, _)| *kind != PT_ERROR)
    }

    pub fn exists(&self, id: u16) -> bool {
        self.entries.contains_key(&id)
    }

    /// The value of `id` when it is of one of `kinds`; one of any other kind
    /// is an error, since its value would be lost.
    fn bytes<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        kinds: &[u16],
        budget: &mut Budget,
    ) -> Result<Option<(u16, Vec<u8>)>, PstError> {
        match self.entries.get(&id) {
            Some((kind, at)) if kinds.contains(kind) => {
                let bytes = value(ndb, &mut self.heap, &self.sub, *at, budget)?;
                Ok(Some((*kind, bytes)))
            }
            None | Some((PT_NULL | PT_ERROR, _)) => Ok(None),
            Some(_) => Err(bad("a property is not of the kind it should be")),
        }
    }

    pub fn string<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<String>, PstError> {
        let found = self.bytes(ndb, id, &[PT_UNICODE, PT_STRING8], budget)?;
        match found {
            Some((kind, bytes)) => text(kind, &bytes, self.codepage),
            None => Ok(None),
        }
    }

    pub fn binary<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<Vec<u8>>, PstError> {
        Ok(self
            .bytes(ndb, id, &[PT_BINARY], budget)?
            .map(|(_, bytes)| bytes))
    }

    pub fn html<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<Html>, PstError> {
        match self.entries.get(&id) {
            Some((PT_BINARY, _)) => Ok(self.binary(ndb, id, budget)?.map(Html::Bytes)),
            _ => Ok(self.string(ndb, id, budget)?.map(Html::Text)),
        }
    }

    pub fn long(&self, id: u16) -> Option<u32> {
        match self.entries.get(&id) {
            Some((PT_LONG, value)) => Some(*value),
            _ => None,
        }
    }

    pub fn time<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<DateTime<Utc>>, PstError> {
        let found = self.bytes(ndb, id, &[PT_SYSTIME], budget)?;
        let Some((_, bytes)) = found else {
            return Ok(None);
        };
        let ticks = <[u8; 8]>::try_from(bytes).map_err(|_| bad("a time is not 8 bytes"))?;
        Ok(filetime(u64::from_le_bytes(ticks)))
    }

    /// The node an object property names, such as an attached message.
    pub fn object<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<Node>, PstError> {
        let Some((_, bytes)) = self.bytes(ndb, id, &[PT_OBJECT], budget)? else {
            return Ok(None);
        };
        let nid = u32_at(&bytes, 0).ok_or(bad("an object property is malformed"))?;
        let node = self.sub.get(&nid);
        Ok(Some(*node.ok_or(bad("a property's data is missing"))?))
    }

    /// The length of a binary value, without reading it.
    pub fn len_of<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<u64>, PstError> {
        let Some((PT_BINARY, at)) = self.entries.get(&id).copied() else {
            return Ok(None);
        };
        Ok(Some(match at {
            0 => 0,
            hid if hid & 0x1F == 0 => self.heap.place(ndb, hid, budget)?.1.len() as u64,
            nid => {
                let node = self.sub.get(&nid);
                let node = *node.ok_or(bad("a property's data is missing"))?;
                ndb.tree(node.data, budget)?.total
            }
        }))
    }
}

#[derive(Debug, Clone, Copy)]
struct Column {
    kind: u16,
    at: usize,
    size: usize,
    bit: usize,
}

/// Where a table's rows are.
enum Rows {
    None,
    Heap(Vec<u8>),
    Tree(DataTree),
}

/// A table, whose cells are read when asked for.
pub struct Table {
    heap: Heap,
    sub: SubNodes,
    columns: BTreeMap<u16, Column>,
    row_size: usize,
    /// Where the bits that say which cells exist start in a row.
    bits_at: usize,
    rows: Rows,
    /// Each row's id, in the order the rows are stored.
    ids: Vec<u32>,
    /// The block of rows read last, by its index in the tree.
    current: Option<(usize, Arc<[u8]>)>,
    codepage: Option<u32>,
}

/// One row's bytes.
pub struct Row(Vec<u8>);

impl Table {
    /// Whether no column holds errors in place of values.
    pub fn whole(&self) -> bool {
        self.columns.values().all(|column| column.kind != PT_ERROR)
    }

    pub fn open<R: Read + Seek>(
        ndb: &mut Ndb<R>,
        node: Node,
        budget: &mut Budget,
    ) -> Result<Self, PstError> {
        let malformed = bad("a table is malformed");
        let mut heap = Heap::open(ndb, node.data, TABLE, budget)?;
        let sub = ndb.sub_nodes(node.sub, budget)?;
        let info = heap.item(ndb, heap.root, budget)?;
        let count = usize::from(*info.get(1).ok_or(malformed)?);
        if info[0] != TABLE || info.len() < 22 + count * 8 {
            return Err(malformed);
        }
        let ends: Vec<usize> = (0..4)
            .map(|index| usize::from(u16_at(&info, 2 + index * 2).unwrap_or_default()))
            .collect();
        let (bits_at, row_size) = (ends[2], ends[3]);
        // A row starts with its id and version, 8 bytes.
        if ends[0] < 8
            || !ends.is_sorted()
            || row_size > BLOCK_DATA
            || (row_size - bits_at) * 8 < count
        {
            return Err(malformed);
        }
        let mut columns = BTreeMap::new();
        for column in info[22..22 + count * 8].as_chunks::<8>().0 {
            let kind = u16::from_le_bytes([column[0], column[1]]);
            let id = u16::from_le_bytes([column[2], column[3]]);
            let column = Column {
                kind,
                at: usize::from(u16::from_le_bytes([column[4], column[5]])),
                size: usize::from(column[6]),
                bit: usize::from(column[7]),
            };
            // A cell holds the value itself, or the id of a longer one.
            let size = match kind {
                PT_SYSTIME => 8,
                PT_SHORT => 2,
                PT_BOOLEAN => 1,
                PT_LONG | PT_STRING8 | PT_UNICODE | PT_BINARY => 4,
                _ => column.size,
            };
            if column.size != size
                || column.at + column.size > bits_at
                || column.bit >= (row_size - bits_at) * 8
                || columns.insert(id, column).is_some()
            {
                return Err(malformed);
            }
        }
        // The row index gives each row's id and place; places that skip or
        // repeat would hide a row.
        let index = u32_at(&info, 10).unwrap_or_default();
        let records = heap.records(ndb, index, 4, 4, budget)?;
        let mut order: Vec<(u32, u32)> = records
            .as_chunks::<8>()
            .0
            .iter()
            .map(|record| {
                let id = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
                let place = u32::from_le_bytes([record[4], record[5], record[6], record[7]]);
                (place, id)
            })
            .collect();
        order.sort_unstable();
        if (0_u32..).zip(&order).any(|(at, (place, _))| at != *place) {
            return Err(malformed);
        }
        let rows = match u32_at(&info, 14).unwrap_or_default() {
            0 if order.is_empty() => Rows::None,
            0 => return Err(malformed),
            hid if hid & 0x1F == 0 => Rows::Heap(heap.item(ndb, hid, budget)?),
            nid => {
                let node = sub.get(&nid).ok_or(malformed)?;
                Rows::Tree(ndb.tree(node.data, budget)?)
            }
        };
        // Rows that the index leaves out would be lost without a word.
        let (count, each) = (order.len(), BLOCK_DATA / row_size);
        let whole = match &rows {
            Rows::None => true,
            Rows::Heap(bytes) => Some(bytes.len()) == count.checked_mul(row_size),
            Rows::Tree(tree) => {
                let full = tree.blocks.len().saturating_sub(1);
                let last = tree
                    .blocks
                    .last()
                    .map_or(Ok(0), |last| ndb.size(*last, budget))?;
                full * each + last / row_size == count
            }
        };
        if !whole {
            return Err(bad("a table's rows are not those its index names"));
        }
        Ok(Self {
            heap,
            sub,
            columns,
            row_size,
            bits_at,
            rows,
            ids: order.into_iter().map(|(_, id)| id).collect(),
            current: None,
            codepage: None,
        })
    }

    /// The code page of 8-bit strings.
    pub fn set_codepage(&mut self, codepage: Option<u32>) {
        self.codepage = codepage;
    }

    /// Each row's id, in the order the rows are stored.
    pub fn ids(&self) -> &[u32] {
        &self.ids
    }

    /// The ids of a table whose cells are not needed, once each row has been
    /// read and is the one its id names.
    pub fn checked_ids<R: Read + Seek>(
        mut self,
        ndb: &mut Ndb<R>,
        budget: &mut Budget,
    ) -> Result<Vec<u32>, PstError> {
        for index in 0..self.ids.len() {
            self.row(ndb, index, budget)?;
        }
        Ok(self.ids)
    }

    /// Row `index`, whose own id must be the index's.
    pub fn row<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        index: usize,
        budget: &mut Budget,
    ) -> Result<Row, PstError> {
        let missing = bad("a table's row is missing");
        let id = *self.ids.get(index).ok_or(missing)?;
        // No row crosses from one block to the next.
        let each = BLOCK_DATA / self.row_size;
        let bytes = match &self.rows {
            Rows::None => None,
            Rows::Heap(rows) => rows
                .get(index * self.row_size..(index + 1) * self.row_size)
                .map(<[u8]>::to_vec),
            Rows::Tree(tree) => {
                // The rows of a block come one after another, so it is read,
                // and charged, once.
                let part = index / each;
                let block = match &self.current {
                    Some((at, block)) if *at == part => block.clone(),
                    _ => {
                        let bid = *tree.blocks.get(part).ok_or(missing)?;
                        let block = ndb.block(bid, budget)?;
                        self.current = Some((part, block.clone()));
                        block
                    }
                };
                let at = (index % each) * self.row_size;
                block.get(at..at + self.row_size).map(<[u8]>::to_vec)
            }
        };
        let row = bytes.ok_or(missing)?;
        if u32_at(&row, 0) != Some(id) {
            return Err(bad("a table's row is not the one its index names"));
        }
        Ok(Row(row))
    }

    /// A cell's type and bytes, when the row has it.
    fn cell<'r>(&self, row: &'r Row, id: u16) -> Option<(u16, &'r [u8])> {
        let column = self.columns.get(&id)?;
        let bits = row.0.get(self.bits_at + column.bit / 8)?;
        if bits & (0x80 >> (column.bit % 8)) == 0 {
            return None;
        }
        let bytes = row.0.get(column.at..column.at + column.size)?;
        Some((column.kind, bytes))
    }

    pub fn string<R: Read + Seek>(
        &mut self,
        ndb: &mut Ndb<R>,
        row: &Row,
        id: u16,
        budget: &mut Budget,
    ) -> Result<Option<String>, PstError> {
        match self.cell(row, id) {
            Some((kind @ (PT_UNICODE | PT_STRING8), cell)) => {
                let at = u32_at(cell, 0).ok_or(bad("a table is malformed"))?;
                let bytes = value(ndb, &mut self.heap, &self.sub, at, budget)?;
                text(kind, &bytes, self.codepage)
            }
            None | Some((PT_NULL | PT_ERROR, _)) => Ok(None),
            Some(_) => Err(bad("a table's cell is not of the kind it should be")),
        }
    }

    pub fn long(&self, row: &Row, id: u16) -> Option<u32> {
        match self.cell(row, id)? {
            (PT_LONG, cell) => u32_at(cell, 0),
            (PT_SHORT, cell) => u16_at(cell, 0).map(u32::from),
            (PT_BOOLEAN, cell) => cell.first().map(|value| u32::from(*value != 0)),
            _ => None,
        }
    }

    pub fn time(&self, row: &Row, id: u16) -> Option<DateTime<Utc>> {
        match self.cell(row, id)? {
            (PT_SYSTIME, cell) => u64_at(cell, 0).and_then(filetime),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_a_character_is_an_error_and_not_lost() {
        assert!(text(PT_UNICODE, &[0x41, 0, 0x42], None).is_err());
        assert_eq!(text(PT_UNICODE, &[0x41, 0], None).unwrap().unwrap(), "A");
        assert_eq!(text(PT_UNICODE, &[], None).unwrap(), None);
    }
}

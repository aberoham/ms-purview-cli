//! The `.pst` files of an export (`docs/SPEC.md` section 4.12): each one
//! listed, and its items joined to the report's rows by Internet message
//! ID. An item has no path of its own, so a row says only which `.pst` its
//! item is in, and the rows and items of one ID in one `.pst` are taken
//! together.

use std::collections::HashMap;
use std::io::{Read, Seek};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::pst::{Listed, Pst, PstError};
use crate::report::items::ItemRow;
use crate::zipread::ZipReader;

/// The digest of an Internet message ID, which can be of any length.
type Key = [u8; 32];

fn key_of(id: &str) -> Option<Key> {
    let id = id.trim();
    (!id.is_empty()).then(|| Sha256::digest(id.as_bytes()).into())
}

/// The report's rows for one `.pst`.
#[derive(Debug, Clone, Default)]
pub struct PstRows {
    keyed: HashMap<Key, Vec<ItemRow>>,
    /// The keys in the report's order, so that a run's counts and records
    /// never depend on the map's.
    order: Vec<Key>,
    /// Rows with no Internet message ID, which join nothing.
    keyless: Vec<ItemRow>,
}

impl PstRows {
    pub fn add(&mut self, row: ItemRow) {
        let id = row.item.internet_message_id.as_deref();
        let Some(key) = id.and_then(key_of) else {
            self.keyless.push(row);
            return;
        };
        let rows = self.keyed.entry(key).or_insert_with(|| {
            self.order.push(key);
            Vec::new()
        });
        rows.push(row);
    }

    /// Every row, in the report's order for each ID.
    pub fn rows(&self) -> impl Iterator<Item = &ItemRow> {
        let keyed = self.order.iter().filter_map(|key| self.keyed.get(key));
        keyed.flatten().chain(&self.keyless)
    }

    /// Every row, those of one message together.
    pub fn all(mut self) -> Vec<RowsLeft> {
        let mut left = Vec::new();
        for key in &self.order {
            let rows = self.keyed.remove(key).unwrap_or_default();
            match ItemRow::merged(&rows) {
                Some(_) => left.push(RowsLeft {
                    count: rows.len(),
                    rows: rows.into(),
                }),
                None => left.extend(rows.into_iter().map(RowsLeft::one)),
            }
        }
        left.extend(self.keyless.into_iter().map(RowsLeft::one));
        left
    }
}

/// Rows of one ID of which `count` have no item. Which of them it is cannot
/// be told.
#[derive(Debug, Clone)]
pub struct RowsLeft {
    pub rows: Arc<[ItemRow]>,
    pub count: usize,
}

impl RowsLeft {
    fn one(row: ItemRow) -> Self {
        Self {
            rows: Arc::from([row]),
            count: 1,
        }
    }
}

/// What a `.pst` gave of an item's Internet message ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKey {
    Read(Key),
    Missing,
    /// It could not be read.
    Unreadable,
    /// Reading it would pass the item's byte budget.
    TooLarge,
}

/// The rows of one ID that agree, as one row.
struct Agreed {
    rows: Arc<[ItemRow]>,
    /// The fields the rows share; `None` when they are not the same message.
    shown: Option<ItemRow>,
}

/// An item's place in the report.
pub enum Joined<'a> {
    /// The rows of its ID, all of which select it; the row to show; and how
    /// many items of the `.pst` have the ID.
    Rows {
        rows: &'a Arc<[ItemRow]>,
        shown: Box<ItemRow>,
        copies: usize,
    },
    NoRow,
    /// Its ID's rows, which differ, so none can be given to it.
    Ambiguous(&'a [ItemRow]),
    /// It has no ID; any of the scan's `keyless` rows may be its own.
    NoKey,
    /// Its ID could not be read, so `copies` may leave it out.
    Unreadable,
    TooLarge,
}

/// One `.pst`, listed.
pub struct Scan {
    pub items: Vec<Listed>,
    /// Each item's ID, when there is a report.
    keys: Vec<ItemKey>,
    copies: HashMap<Key, usize>,
    keyed: HashMap<Key, Agreed>,
    order: Vec<Key>,
    /// The file's rows with no ID.
    pub keyless: Vec<ItemRow>,
}

impl Scan {
    /// Lists `pst`, and with the report's rows for it reads each item's ID,
    /// at most `max` bytes for each. The rows are taken only once nothing
    /// more is read, so that a file that fails leaves them.
    fn read<R: Read + Seek>(
        pst: &mut Pst<R>,
        rows: &mut Option<PstRows>,
        max: u64,
        faults: &mut Faults,
    ) -> Result<Self, PstError> {
        let listing = pst.list()?;
        faults.folders += listing.folders_unread;
        faults.hidden += listing.hidden;
        faults.repeated += listing.rows_skipped;
        let mut scan = Self {
            items: listing.items,
            keys: Vec::new(),
            copies: HashMap::new(),
            keyed: HashMap::new(),
            order: Vec::new(),
            keyless: Vec::new(),
        };
        if rows.is_none() {
            return Ok(scan);
        }
        scan.keys.reserve_exact(scan.items.len());
        for item in &scan.items {
            let key = match pst.message_id(item.nid, max) {
                Ok(id) => id.as_deref().and_then(key_of),
                Err(PstError::TooLarge) => {
                    scan.keys.push(ItemKey::TooLarge);
                    continue;
                }
                Err(_) => {
                    scan.keys.push(ItemKey::Unreadable);
                    continue;
                }
            };
            scan.keys.push(key.map_or(ItemKey::Missing, ItemKey::Read));
            if let Some(key) = key {
                *scan.copies.entry(key).or_default() += 1;
            }
        }
        let agreed = |rows: Vec<ItemRow>| Agreed {
            shown: ItemRow::merged(&rows),
            rows: rows.into(),
        };
        let rows = rows.take().unwrap_or_default();
        scan.keyed = rows
            .keyed
            .into_iter()
            .map(|(key, rows)| (key, agreed(rows)))
            .collect();
        scan.order = rows.order;
        scan.keyless = rows.keyless;
        Ok(scan)
    }

    /// The report's rows for item `at`; `None` when there is no report.
    pub fn joined(&self, at: usize) -> Option<Joined<'_>> {
        let key = match self.keys.get(at)? {
            ItemKey::Read(key) => key,
            ItemKey::Missing => return Some(Joined::NoKey),
            ItemKey::Unreadable => return Some(Joined::Unreadable),
            ItemKey::TooLarge => return Some(Joined::TooLarge),
        };
        let Some(agreed) = self.keyed.get(key) else {
            return Some(Joined::NoRow);
        };
        let Some(mut shown) = agreed.shown.clone() else {
            return Some(Joined::Ambiguous(&agreed.rows));
        };
        let copies = self.copies.get(key).copied().unwrap_or(1);
        if copies > 1 {
            // Each names one copy, and which copy this is cannot be told.
            shown.item.immutable_id = None;
            shown.location = None;
        }
        Some(Joined::Rows {
            rows: &agreed.rows,
            shown: Box::new(shown),
            copies,
        })
    }

    /// The rows that no item joins, in the report's order: those past the
    /// items of their ID, those of an ID whose rows differ, and those with
    /// none.
    pub fn left(mut self) -> Vec<RowsLeft> {
        let mut left = Vec::new();
        for key in &self.order {
            let Some(agreed) = self.keyed.remove(key) else {
                continue;
            };
            if agreed.shown.is_none() {
                left.extend(agreed.rows.iter().cloned().map(RowsLeft::one));
                continue;
            }
            let items = self.copies.get(key).copied().unwrap_or(0);
            let count = agreed.rows.len().saturating_sub(items);
            if count > 0 {
                left.push(RowsLeft {
                    rows: agreed.rows,
                    count,
                });
            }
        }
        left.extend(self.keyless.into_iter().map(RowsLeft::one));
        left
    }
}

/// What stood in the way of a whole list of every `.pst`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Faults {
    /// Files not read, by why.
    compressed: usize,
    unsupported: usize,
    unreadable: usize,
    too_large: usize,
    folders: usize,
    hidden: usize,
    repeated: usize,
    /// Items listed whose Internet message ID could not be read.
    items: usize,
    /// The file being read: its part's number, in the order given, and its
    /// place among the part's `.pst` files, both from 1.
    at: (usize, usize),
    /// The first files not read, by `at`.
    unread: Vec<(usize, usize)>,
}

/// The reason names at most this many files not read.
const UNREAD_SHOWN: usize = 20;

impl Faults {
    fn add(&mut self, other: &Self) {
        self.folders += other.folders;
        self.hidden += other.hidden;
        self.repeated += other.repeated;
    }

    /// Counts an item whose Internet message ID could not be read.
    pub fn item(&mut self) {
        self.items += 1;
    }

    /// The file read next is the `file`th `.pst` of the `part`th part given.
    pub fn file(&mut self, part: usize, file: usize) {
        self.at = (part, file);
    }

    fn note(&mut self, error: PstError) {
        self.not_read(match error {
            PstError::Unsupported(_) => |faults| &mut faults.unsupported,
            PstError::TooLarge => |faults| &mut faults.too_large,
            PstError::Unreadable(_) | PstError::Io(_) => |faults| &mut faults.unreadable,
        });
    }

    fn not_read(&mut self, count: fn(&mut Self) -> &mut usize) {
        *count(self) += 1;
        if self.unread.len() < UNREAD_SHOWN {
            self.unread.push(self.at);
        }
    }

    /// The message of the exit-4 reason `PstUnreadable`, with counts only.
    pub fn reason(&self) -> Option<String> {
        let files = self.compressed + self.unsupported + self.unreadable + self.too_large;
        let mut parts = Vec::new();
        if files > 0 {
            let causes: Vec<String> = [
                (self.unreadable, "damaged"),
                (self.unsupported, "of a kind this tool does not read"),
                (self.compressed, "compressed in the zip"),
                (self.too_large, "too large to list"),
            ]
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(count, cause)| format!("{count} {cause}"))
            .collect();
            let noun = if files == 1 { "file" } else { "files" };
            // A file's name holds a mailbox's address, so its place names it.
            let places: Vec<String> = self
                .unread
                .iter()
                .map(|(part, file)| format!("PST file {file} of part {part}"))
                .collect();
            let more = files - places.len();
            parts.push(format!(
                "{files} PST {noun} not read ({}): {}{}",
                causes.join(", "),
                places.join(", "),
                match more {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                }
            ));
        }
        for (count, one, many) in [
            (
                self.folders,
                "folder not read in full, whose items may be listed with no folder",
                "folders not read in full, whose items may be listed with no folder",
            ),
            (
                self.hidden,
                "hidden item not listed",
                "hidden items not listed",
            ),
            (
                self.repeated,
                "folder row that repeats an item or names none",
                "folder rows that repeat an item or name none",
            ),
            (
                self.items,
                "item whose Internet message ID could not be read, so keyCopies may leave it out",
                "items whose Internet message ID could not be read, so keyCopies may leave them out",
            ),
        ] {
            if count > 0 {
                parts.push(format!("{count} {}", if count == 1 { one } else { many }));
            }
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// Opens and lists the `.pst` at entry `index` of `zip`, then gives it and
/// its list to `each`. A file that cannot be read is a fault, and its rows
/// come back with the rest that no item joins; it never ends the run.
pub fn with_pst<T>(
    zip: &mut ZipReader,
    index: usize,
    mut rows: Option<PstRows>,
    max: u64,
    faults: &mut Faults,
    each: impl FnOnce(&mut Pst<crate::zipread::Window<'_>>, &Scan) -> T,
) -> (Option<T>, Vec<RowsLeft>) {
    let all = |rows: Option<PstRows>| rows.map(PstRows::all).unwrap_or_default();
    let window = match zip.window(index) {
        Ok(Some(window)) => window,
        Ok(None) => {
            faults.not_read(|faults| &mut faults.compressed);
            return (None, all(rows));
        }
        Err(_) => {
            faults.not_read(|faults| &mut faults.unreadable);
            return (None, all(rows));
        }
    };
    // The reader is written not to panic; if it does, the file is damaged
    // in a way it did not foresee, and the other files are still read.
    let mut found = Faults::default();
    let opened = catch_unwind(AssertUnwindSafe(|| {
        let size = window.size();
        let mut pst = Pst::open(window, size)?;
        let scan = Scan::read(&mut pst, &mut rows, max, &mut found)?;
        Ok::<_, PstError>((pst, scan))
    }));
    match opened {
        Ok(Ok((mut pst, scan))) => {
            faults.add(&found);
            let given = each(&mut pst, &scan);
            (Some(given), scan.left())
        }
        Ok(Err(error)) => {
            faults.note(error);
            (None, all(rows))
        }
        Err(_) => {
            faults.not_read(|faults| &mut faults.unreadable);
            (None, all(rows))
        }
    }
}

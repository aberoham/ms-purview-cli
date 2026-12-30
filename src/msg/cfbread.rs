//! The Compound File Binary container of a `.msg` (MS-CFB), through the
//! `cfb` crate, read from memory.

use std::io::{Cursor, Read};

use super::MsgError;

/// An open container over a `.msg` already in memory.
pub struct Container<'a> {
    file: cfb::CompoundFile<Cursor<&'a [u8]>>,
    /// The size of the `.msg`: no stream in it can hold more.
    len: u64,
    /// Whether a stream that exists could not be read, so the item is not
    /// read in full.
    unreadable: bool,
    /// Bytes every stream read may still take. A valid file stores each
    /// stream's data once, so the streams read cannot add up to more than
    /// its size, and are stopped at twice that. `cfb`'s strict mode refuses
    /// streams that share sectors before this; it still bounds what reading
    /// one stream more than once takes.
    budget: u64,
}

/// The diagnostic of a container that cannot be read. It is fixed: the
/// `cfb` crate's own messages can quote the item's first bytes or its
/// directory names.
const NOT_A_CONTAINER: &str = "not a compound file that can be read";

impl<'a> Container<'a> {
    pub fn open(bytes: &'a [u8]) -> Result<Self, MsgError> {
        check_header(bytes)?;
        // Strict refuses what breaks the format, harmless or not, and is used
        // because `open` reads past damage: with a broken link in the
        // directory or a sector table, an item can come out with parts missing
        // or changed and no error. What strict finds here refuses the item,
        // also when it is in a stream that is not needed; a stream that ends
        // before its length is found only when it is read.
        let file = cfb::CompoundFile::open_strict(Cursor::new(bytes))
            .map_err(|_| MsgError::CfbInvalid(NOT_A_CONTAINER.into()))?;
        Ok(Self {
            file,
            len: bytes.len() as u64,
            unreadable: false,
            budget: (bytes.len() as u64).saturating_mul(2),
        })
    }

    /// Whether a stream that exists could not be read.
    pub fn unreadable(&self) -> bool {
        self.unreadable
    }

    /// Lets the rest of the item be read after an attached message that
    /// could not be. What reading it took stays taken from the budget.
    pub fn forgive(&mut self) {
        self.unreadable = false;
    }

    /// Records that a stream that exists could not be read in full.
    pub fn mark_unreadable(&mut self) {
        self.unreadable = true;
    }

    /// The stream `name` inside `storage` ("" for the root), or `None` when
    /// it is absent. A stream that exists and cannot be read is `None` too,
    /// and marks the container unreadable.
    pub fn stream(&mut self, storage: &str, name: &str) -> Option<Vec<u8>> {
        // The item already fails; reading more would only cost memory.
        if self.unreadable {
            return None;
        }
        let path = path(storage, name);
        if !self.file.is_stream(&path) {
            return None;
        }
        if self.budget == 0 {
            self.unreadable = true;
            return None;
        }
        // One byte past what may be read shows the stream is longer.
        let allowed = self.len.min(self.budget);
        let mut bytes = Vec::new();
        let read = self
            .file
            .open_stream(&path)
            .and_then(|stream| stream.take(allowed + 1).read_to_end(&mut bytes));
        // What was read counts even when it is of no use, since the message
        // that holds this one goes on.
        self.budget = self.budget.saturating_sub(bytes.len() as u64);
        match read {
            Ok(_) if bytes.len() as u64 <= allowed => Some(bytes),
            // Unreadable, longer than the item, or past the budget.
            _ => {
                self.unreadable = true;
                None
            }
        }
    }

    /// The length of the stream `name` inside `storage`, from the
    /// container's directory, without reading it.
    pub fn stream_len(&self, storage: &str, name: &str) -> Option<u64> {
        // The item already fails; reading more would only cost memory.
        if self.unreadable {
            return None;
        }
        let path = path(storage, name);
        if !self.file.is_stream(&path) {
            return None;
        }
        self.file.entry(&path).ok().map(|entry| entry.len())
    }

    /// Whether the stream `name` inside `storage` exists.
    pub fn has_stream(&self, storage: &str, name: &str) -> bool {
        self.file.is_stream(path(storage, name))
    }

    /// Whether `storage` exists.
    pub fn has_storage(&self, storage: &str) -> bool {
        self.file.is_storage(path(storage, ""))
    }

    /// The names of the storages directly inside `storage` whose names
    /// start with `prefix`, sorted. In an attached message each takes the size
    /// of its directory entry from the budget, so that messages which share
    /// theirs cannot make the item larger than it is; past it the container
    /// is unreadable.
    pub fn children(&mut self, storage: &str, prefix: &str) -> Vec<String> {
        const ENTRY: u64 = 128;
        if self.unreadable {
            return Vec::new();
        }
        let Ok(entries) = self.file.read_storage(path(storage, "")) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for entry in entries {
            if !storage.is_empty() {
                let Some(left) = self.budget.checked_sub(ENTRY) else {
                    self.unreadable = true;
                    return Vec::new();
                };
                self.budget = left;
            }
            if entry.is_storage() && entry.name().starts_with(prefix) {
                names.push(entry.name().to_owned());
            }
        }
        names.sort();
        names
    }
}

/// The bytes a mini FAT may take in an item of any size that holds them.
const MINI_FAT_ALWAYS: u64 = 1 << 20;

/// The checks made on the header (MS-CFB 2.2) before `cfb` reads the
/// file: the signature, a sector size of 512 or 4,096 bytes, and counts of
/// FAT, DIFAT and mini FAT sectors that fit in the file. `cfb` 0.17 takes
/// no memory by these counts, nor by that of the directory's sectors, which
/// is not checked here: it builds its tables from sectors that are in the
/// file, each read once for a table, and only compares the counts (Derived
/// from its source).
///
/// The mini FAT has a second limit, `MINI_FAT_ALWAYS` or an eighth of the
/// file, because `cfb` keeps a map of its entries, which for one of 64 MiB
/// takes hundreds of MiB. An entry of 4 bytes stands for a sector of 64 bytes
/// in the file, so the entries in use take at most a sixteenth of it. A
/// writer can leave more sectors to the mini FAT than it uses, so a large
/// item that can be read could be refused here; none is known.
fn check_header(bytes: &[u8]) -> Result<(), MsgError> {
    const SIGNATURE: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
    let invalid = || MsgError::CfbInvalid(NOT_A_CONTAINER.into());
    if bytes.len() < 512 || bytes[..8] != SIGNATURE {
        return Err(invalid());
    }
    let u16_at = |at: usize| u64::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    let u32_at = |at: usize| {
        u64::from(u32::from_le_bytes([
            bytes[at],
            bytes[at + 1],
            bytes[at + 2],
            bytes[at + 3],
        ]))
    };
    let sector = match u16_at(0x1E) {
        9 => 512_u64,
        12 => 4_096,
        _ => return Err(invalid()),
    };
    let len = bytes.len() as u64;
    for count in [u32_at(0x2C), u32_at(0x40), u32_at(0x48)] {
        if count.saturating_mul(sector) > len {
            return Err(invalid());
        }
    }
    if u32_at(0x40).saturating_mul(sector) > MINI_FAT_ALWAYS.max(len / 8) {
        return Err(invalid());
    }
    Ok(())
}

/// `/<storage>/<name>`, with no empty segments.
fn path(storage: &str, name: &str) -> String {
    let mut path = String::from("/");
    for part in [storage, name] {
        if !part.is_empty() {
            if !path.ends_with('/') {
                path.push('/');
            }
            path.push_str(part);
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_join_without_empty_segments() {
        assert_eq!(path("", ""), "/");
        assert_eq!(
            path("", "__properties_version1.0"),
            "/__properties_version1.0"
        );
        assert_eq!(
            path("__recip_version1.0_#00000000", "__substg1.0_3001001F"),
            "/__recip_version1.0_#00000000/__substg1.0_3001001F"
        );
    }

    #[test]
    fn bytes_that_are_not_a_container_are_cfb_invalid() {
        let error = Container::open(b"not a compound file").err().unwrap();
        assert_eq!(error.code(), "cfbInvalid");
        // The diagnostic never quotes the item: a header that passes
        // `check_header` and that `cfb` refuses (version 0) gets the fixed
        // text, not `cfb`'s message.
        let mut bytes = vec![b'Q'; 600];
        bytes[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        bytes[0x1A..0x1C].copy_from_slice(&0_u16.to_le_bytes());
        bytes[0x1E..0x20].copy_from_slice(&9_u16.to_le_bytes());
        for at in [0x2C, 0x40, 0x48] {
            bytes[at..at + 4].copy_from_slice(&0_u32.to_le_bytes());
        }
        let error = Container::open(&bytes).err().unwrap();
        assert_eq!(error.detail(), NOT_A_CONTAINER);
    }

    /// A header of `len` bytes with the signature, `shift` as the sector
    /// shift and no FAT, DIFAT or mini FAT sectors.
    fn header(len: usize, shift: u16) -> Vec<u8> {
        let mut bytes = vec![0_u8; len];
        bytes[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        bytes[0x1E..0x20].copy_from_slice(&shift.to_le_bytes());
        bytes
    }

    #[test]
    fn check_header_accepts_both_sector_sizes_and_counts_that_fit() {
        assert!(check_header(&header(512, 9)).is_ok());
        assert!(check_header(&header(4_096, 12)).is_ok());
        // Two FAT sectors, one mini FAT and one DIFAT sector in 2,048 bytes.
        let mut bytes = header(2_048, 9);
        bytes[0x2C..0x30].copy_from_slice(&2_u32.to_le_bytes());
        bytes[0x40..0x44].copy_from_slice(&1_u32.to_le_bytes());
        bytes[0x48..0x4C].copy_from_slice(&1_u32.to_le_bytes());
        assert!(check_header(&bytes).is_ok());
    }

    #[test]
    fn check_header_refuses_counts_that_do_not_fit_and_other_sector_sizes() {
        for at in [0x2C, 0x40, 0x48] {
            let mut bytes = header(1_024, 9);
            bytes[at..at + 4].copy_from_slice(&3_u32.to_le_bytes());
            assert!(check_header(&bytes).is_err(), "{at:#x}");
        }
        assert!(check_header(&header(1_024, 10)).is_err());
        assert!(check_header(&header(511, 9)).is_err());
    }

    #[test]
    fn check_header_refuses_a_large_mini_fat_that_the_file_cannot_need() {
        const MIB: usize = 1 << 20;
        for (shift, sector) in [(9, 512), (12, 4_096)] {
            // An eighth of a large file, and 1 MiB of a smaller one.
            for (len, most) in [(16 * MIB, 2 * MIB), (2 * MIB, MIB)] {
                let mut bytes = header(len, shift);
                for (count, passes) in [(most / sector, true), (most / sector + 1, false)] {
                    bytes[0x40..0x44].copy_from_slice(&(count as u32).to_le_bytes());
                    assert_eq!(check_header(&bytes).is_ok(), passes, "{len} {count}");
                }
            }
        }
    }

    /// A container of 4,096-byte sectors with one stream of one byte, whose
    /// mini FAT has `sectors` sectors, all one chain.
    fn with_mini_fat(sectors: u32) -> Vec<u8> {
        const END: u32 = 0xFFFF_FFFE;
        const FREE: u32 = 0xFFFF_FFFF;
        let mut bytes = header(4_096, 12);
        bytes[0x18] = 0x3E;
        bytes[0x1A] = 4;
        bytes[0x1C..0x1E].copy_from_slice(&0xFFFE_u16.to_le_bytes());
        bytes[0x20] = 6;
        // One directory sector and one FAT sector; the directory is sector
        // 1; streams under 4,096 bytes are in the mini stream; the mini FAT
        // starts at sector 2; no DIFAT sectors, and the FAT is sector 0.
        let counts = [1, 1, 1, 0, 4_096, 2, sectors, END, 0, 0];
        for (at, value) in (0x28..).step_by(4).zip(counts) {
            bytes[at..at + 4].copy_from_slice(&u32::to_le_bytes(value));
        }
        bytes[0x50..0x200].fill(0xFF);
        let mut fat = vec![FREE; 1_024];
        fat[..2].copy_from_slice(&[0xFFFF_FFFD, END]);
        for sector in 2..sectors + 2 {
            let last = sector == sectors + 1;
            fat[sector as usize] = if last { END } else { sector + 1 };
        }
        bytes.extend(fat.iter().flat_map(|entry| entry.to_le_bytes()));
        let entries = sectors * 1_024;
        let mut directory = vec![0_u8; 4_096];
        for (at, (name, kind, child, start, len)) in [
            ("Root Entry", 5, 1, END, entries * 64),
            ("a", 2, FREE, 0, 1),
        ]
        .into_iter()
        .enumerate()
        {
            let entry = &mut directory[at * 128..][..128];
            for (at, unit) in name.encode_utf16().enumerate() {
                entry[2 * at..2 * at + 2].copy_from_slice(&unit.to_le_bytes());
            }
            entry[64] = 2 * (name.len() as u8 + 1);
            entry[66] = kind;
            entry[67] = 1;
            entry[68..76].fill(0xFF);
            entry[76..80].copy_from_slice(&child.to_le_bytes());
            entry[116..120].copy_from_slice(&start.to_le_bytes());
            entry[120..124].copy_from_slice(&len.to_le_bytes());
        }
        for entry in directory.chunks_mut(128).skip(2) {
            entry[68..80].fill(0xFF);
        }
        bytes.extend(directory);
        let chain = (1..entries).chain([END]);
        bytes.extend(chain.flat_map(|entry| entry.to_le_bytes()));
        bytes
    }

    #[test]
    fn a_container_that_cfb_accepts_is_refused_for_its_mini_fat() {
        for (sectors, passes) in [(256, true), (257, false)] {
            let bytes = with_mini_fat(sectors);
            let strict = cfb::CompoundFile::open_strict(Cursor::new(&bytes[..]));
            assert!(strict.is_ok(), "{:?}", strict.err());
            assert_eq!(Container::open(&bytes).is_ok(), passes, "{sectors}");
        }
    }

    #[test]
    fn a_header_listing_more_fat_sectors_than_fit_is_refused() {
        let mut bytes = vec![0_u8; 1_024];
        bytes[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        bytes[0x1E..0x20].copy_from_slice(&9_u16.to_le_bytes());
        bytes[0x2C..0x30].copy_from_slice(&1_000_000_u32.to_le_bytes());
        let error = Container::open(&bytes).err().unwrap();
        assert_eq!(error.code(), "cfbInvalid");
    }
}

//! Where a report's files are read from: a zip, or, for `purview parse`
//! alone, a folder that holds the files of an unzipped report.
//!
//! A folder is read under the limits of a report zip (`ZipLimits`), as far
//! as they apply to files that are not compressed:
//!
//! - the folder may hold at most `entries` directory entries of any kind
//!   (`limits.report_zip_entries`), counted as the listing is read, so a
//!   huge folder is refused before any file is opened;
//! - a file gives at most `entry_bytes`, and all files together at most
//!   `total_bytes`, both counted on bytes read;
//! - the per-record budget of `csvread` applies as it does in a zip;
//! - the ratio limit has no meaning, as nothing is decompressed.
//!
//! Only the folder's own regular files are read. A subfolder is not
//! entered, and no link is followed: an entry that is a link (on Windows,
//! any reparse point) or another kind of file is skipped, unless its name
//! is a report file's, which refuses the folder, so that a link cannot
//! stand in for a report file. The path given may itself be a link to a
//! folder, as the path of a zip may be a link to a zip.

use std::cell::Cell;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::error::{PurviewError, Result};
use crate::zipread::{matching, FolderLimitExceeded, ZipLimits, ZipReader};

use super::ReportLimits;

/// The files of one report.
pub(crate) enum Source {
    Zip(ZipReader),
    Folder(Folder),
}

/// Whether `path` is a folder, so that `parse` reads it as one.
pub fn is_folder(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

/// `folder` or `zip`, for a message about the path a command was given.
pub fn noun(path: &Path) -> &'static str {
    if is_folder(path) {
        "folder"
    } else {
        "zip"
    }
}

impl Source {
    /// The zip at `path`.
    pub fn zip(path: &Path, limits: ReportLimits) -> Result<Self> {
        Ok(Self::Zip(ZipReader::open(path, limits.zip)?))
    }

    /// The folder at `path` when it is one, else the zip there.
    pub fn zip_or_folder(path: &Path, limits: ReportLimits) -> Result<Self> {
        if is_folder(path) {
            Ok(Self::Folder(Folder::open(path, limits.zip)?))
        } else {
            Self::zip(path, limits)
        }
    }

    /// The file names: a zip's entry names in its order, a folder's file
    /// names sorted.
    pub fn names(&self) -> &[String] {
        match self {
            Self::Zip(zip) => zip.names(),
            Self::Folder(folder) => &folder.names,
        }
    }

    /// The first file `find_all` gives.
    pub fn find(&self, prefix: &str) -> Option<usize> {
        self.find_all(prefix).first().copied()
    }

    /// Every file whose name starts with `prefix` and ends with `.csv`,
    /// in the order of `names`.
    pub fn find_all(&self, prefix: &str) -> Vec<usize> {
        matching(self.names(), prefix)
    }

    /// Reads file `index` to its end through the limits, giving the
    /// reader to `read`.
    pub fn read_entry<T>(
        &mut self,
        index: usize,
        read: impl FnOnce(&mut dyn Read) -> Result<T>,
    ) -> Result<T> {
        match self {
            Self::Zip(zip) => zip.read_entry(index, read),
            Self::Folder(folder) => folder.read_entry(index, read),
        }
    }
}

/// A folder whose listing has been read and checked.
pub(crate) struct Folder {
    dir: PathBuf,
    /// Each regular file's name, as text for matching, sorted.
    names: Vec<String>,
    /// The same files' names as the listing gave them, for opening.
    os_names: Vec<OsString>,
    limits: ZipLimits,
    total: Rc<Cell<u64>>,
}

fn refused(reason: &str) -> PurviewError {
    PurviewError::ReportFolderRefused(reason.to_owned())
}

/// Whether `name` is one a report file has: any of the files `parse`
/// reads.
fn is_report_name(name: &str) -> bool {
    let one = [name.to_owned()];
    super::items_file_number(name).is_some()
        || ["Locations-", "Statistics-", "Summary-", "Settings-"]
            .iter()
            .any(|prefix| !matching(&one, prefix).is_empty())
}

impl Folder {
    fn open(path: &Path, limits: ZipLimits) -> Result<Self> {
        let mut files: Vec<(String, OsString)> = Vec::new();
        let mut seen = 0usize;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            seen += 1;
            if seen > limits.entries {
                // The limit may be configured, so it is not repeated.
                return Err(refused(
                    "it holds more entries than limits.report_zip_entries allows",
                ));
            }
            let os_name = entry.file_name();
            // A name that is not Unicode can still be a report file's:
            // its ASCII prefix and suffix are what is matched.
            let name = os_name.to_string_lossy().into_owned();
            // Read without following a link.
            let metadata = entry.metadata()?;
            let link = crate::config::is_link_like(&metadata);
            if metadata.is_file() && !link {
                files.push((name, os_name));
            } else if metadata.is_dir() && !link {
                // A subfolder is not read.
            } else if is_report_name(&name) {
                // The name is not repeated: it is the folder's own text.
                return Err(refused(
                    "a report file in it is a link or is not a regular file",
                ));
            }
        }
        files.sort();
        let (names, os_names) = files.into_iter().unzip();
        Ok(Self {
            dir: path.to_owned(),
            names,
            os_names,
            limits,
            total: Rc::new(Cell::new(0)),
        })
    }

    fn read_entry<T>(
        &mut self,
        index: usize,
        read: impl FnOnce(&mut dyn Read) -> Result<T>,
    ) -> Result<T> {
        let changed = || refused("a file in it changed while the folder was being read");
        let path = self.dir.join(self.os_names.get(index).ok_or_else(changed)?);
        // The file must still be the regular file the listing showed, and
        // the file opened must be that one, so that a link put in its
        // place between the two reads is not followed.
        let before = fs::symlink_metadata(&path).map_err(|_| changed())?;
        if !before.is_file() || crate::config::is_link_like(&before) {
            return Err(changed());
        }
        let file = File::open(&path).map_err(|_| changed())?;
        let after = file.metadata().map_err(|_| changed())?;
        if !after.is_file() || !same_file(&before, &after) {
            return Err(changed());
        }
        let mut counted = Counted {
            inner: file,
            read: 0,
            limits: self.limits,
            total: self.total.clone(),
        };
        read(&mut counted)
    }
}

/// Whether two metadata readings are of one file. Windows gives no stable
/// file identity to compare, so there the kinds alone are checked.
#[cfg(unix)]
fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == after.dev() && before.ino() == after.ino()
}

#[cfg(not(unix))]
fn same_file(_before: &fs::Metadata, _after: &fs::Metadata) -> bool {
    true
}

/// A file reader that counts the bytes it gives and fails past the limits.
struct Counted {
    inner: File,
    read: u64,
    limits: ZipLimits,
    total: Rc<Cell<u64>>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        let count_u64 = count as u64;
        self.read += count_u64;
        self.total.set(self.total.get() + count_u64);
        let refuse = |what: String| io::Error::other(FolderLimitExceeded(what));
        if self.read > self.limits.entry_bytes {
            return Err(refuse(format!(
                "a file in it holds more than {} bytes",
                self.limits.entry_bytes
            )));
        }
        if self.total.get() > self.limits.total_bytes {
            return Err(refuse(format!(
                "its files hold more than {} bytes",
                self.limits.total_bytes
            )));
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn limits() -> ReportLimits {
        ReportLimits::from_config(&BTreeMap::new()).unwrap()
    }

    fn text(source: &mut Source, index: usize) -> Result<String> {
        source.read_entry(index, |reader| {
            let mut text = String::new();
            reader
                .read_to_string(&mut text)
                .map_err(crate::zipread::read_error)?;
            Ok(text)
        })
    }

    #[test]
    fn a_folders_own_files_are_listed_sorted_and_read() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Summary-1.csv"), "s").unwrap();
        fs::write(dir.path().join("Locations-1.csv"), "l").unwrap();
        fs::create_dir(dir.path().join("Statistics-1.csv")).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub").join("Settings-1.csv"), "x").unwrap();
        let mut source = Source::zip_or_folder(dir.path(), limits()).unwrap();
        assert_eq!(source.names(), ["Locations-1.csv", "Summary-1.csv"]);
        assert_eq!(source.find("Statistics-"), None);
        assert_eq!(source.find("Settings-"), None);
        let index = source.find("Summary-").unwrap();
        assert_eq!(text(&mut source, index).unwrap(), "s");
    }

    #[test]
    fn too_many_entries_refuse_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        fs::create_dir(dir.path().join("c")).unwrap();
        let mut limits = limits();
        limits.zip.entries = 3;
        assert!(Source::zip_or_folder(dir.path(), limits).is_ok());
        limits.zip.entries = 2;
        let error = Source::zip_or_folder(dir.path(), limits).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused");
    }

    #[test]
    fn the_byte_limits_count_bytes_read() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Locations-1.csv"), "x".repeat(100)).unwrap();
        fs::write(dir.path().join("Summary-1.csv"), "x".repeat(100)).unwrap();
        let mut limits = limits();
        limits.zip.entry_bytes = 99;
        let mut source = Source::zip_or_folder(dir.path(), limits).unwrap();
        let error = text(&mut source, 0).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused", "{error}");

        limits.zip.entry_bytes = 100;
        limits.zip.total_bytes = 150;
        let mut source = Source::zip_or_folder(dir.path(), limits).unwrap();
        assert!(text(&mut source, 0).is_ok());
        let error = text(&mut source, 1).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused", "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_named_as_a_report_file_refuses_the_folder_and_another_is_skipped() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target.csv");
        fs::write(&target, "t").unwrap();

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Locations-1.csv"), "l").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("notes.csv")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("linked")).unwrap();
        let source = Source::zip_or_folder(dir.path(), limits()).unwrap();
        assert_eq!(source.names(), ["Locations-1.csv"]);

        for name in ["Summary-1.csv", "Items_0_x.CSV"] {
            let link = dir.path().join(name);
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let error = Source::zip_or_folder(dir.path(), limits()).err().unwrap();
            assert_eq!(error.metadata().0, "ReportFolderRefused");
            assert!(!error.to_string().contains("Summary"), "{error}");
            fs::remove_file(link).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_replaced_by_a_link_after_the_listing_is_not_followed() {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target.csv");
        fs::write(&target, "t").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Locations-1.csv");
        fs::write(&file, "l").unwrap();
        let mut source = Source::zip_or_folder(dir.path(), limits()).unwrap();
        fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&target, &file).unwrap();
        let error = text(&mut source, 0).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_is_read_as_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Locations-1.csv"), "l").unwrap();
        let holder = tempfile::tempdir().unwrap();
        let link = holder.path().join("report");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(is_folder(&link));
        let source = Source::zip_or_folder(&link, limits()).unwrap();
        assert_eq!(source.names(), ["Locations-1.csv"]);
    }
}

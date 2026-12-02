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
//! stand in for a report file. A path given that is itself a link to a
//! folder is refused too. Each file is opened only while it is still the
//! file the listing showed (on Unix, by device and inode).
//!
//! Where a report holds two files of one kind, the first by name is read,
//! from a zip as from a folder, so that both give the same output.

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

/// Whether `path` is a folder, or a link to one, so that `parse` treats
/// it as a folder and not as a zip.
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
            // No link is followed, the one given included. The path is
            // normalised first, so that a trailing separator cannot make
            // the check follow the link.
            let path = &crate::config::normalise(path);
            if crate::config::is_link_like(&fs::symlink_metadata(path)?) {
                return Err(refused("the path given is a link to a folder"));
            }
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

    /// Every file whose name (after the last `/`) starts with `prefix`
    /// and ends with `.csv`, in order of that name and then of the whole
    /// name: one order for a zip and for the folder of its files.
    pub fn find_all(&self, prefix: &str) -> Vec<usize> {
        let names = self.names();
        let mut found = matching(names, prefix);
        let base = |index: &usize| names[*index].rsplit('/').next().unwrap_or(&names[*index]);
        found.sort_by(|a, b| base(a).cmp(base(b)).then_with(|| names[*a].cmp(&names[*b])));
        found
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
    /// The same files' names as the listing gave them, for opening, and
    /// what the listing showed each to be.
    listed: Vec<(OsString, fs::Metadata)>,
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
        let mut files: Vec<(String, (OsString, fs::Metadata))> = Vec::new();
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
                files.push((name, (os_name, metadata)));
            } else if metadata.is_dir() && !link {
                // A subfolder is not read.
            } else if is_report_name(&name) {
                // The name is not repeated: it is the folder's own text.
                return Err(refused(
                    "a report file in it is a link or is not a regular file",
                ));
            }
        }
        files.sort_by(|a, b| (&a.0, &a.1 .0).cmp(&(&b.0, &b.1 .0)));
        let (names, listed) = files.into_iter().unzip();
        Ok(Self {
            dir: path.to_owned(),
            names,
            listed,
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
        let (os_name, listed) = self.listed.get(index).ok_or_else(changed)?;
        let path = self.dir.join(os_name);
        // The path must still hold the regular file the listing showed,
        // and the file opened must be that one, so that a link or another
        // file put in its place since is not read.
        // A file that is gone has changed; any other failure, such as a
        // file that may not be read, is the I/O error it is.
        let gone = |error: io::Error| match error.kind() {
            io::ErrorKind::NotFound => changed(),
            _ => PurviewError::Io(error),
        };
        let before = fs::symlink_metadata(&path).map_err(gone)?;
        if !before.is_file() || crate::config::is_link_like(&before) {
            return Err(changed());
        }
        let file = File::open(&path).map_err(gone)?;
        let after = file.metadata()?;
        if !after.is_file() || !same_file(listed, &before) || !same_file(listed, &after) {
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

/// Whether two metadata readings are of one file: on Unix by device and
/// inode. The standard library gives no such identity elsewhere, so there
/// the length and the modification time are compared, as `config` does.
#[cfg(unix)]
fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == after.dev() && before.ino() == after.ino()
}

#[cfg(not(unix))]
fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    before.len() == after.len()
        && matches!((before.modified(), after.modified()), (Ok(a), Ok(b)) if a == b)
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
    fn a_link_to_a_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Locations-1.csv"), "l").unwrap();
        let holder = tempfile::tempdir().unwrap();
        let link = holder.path().join("report");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        assert!(is_folder(&link));
        assert_eq!(noun(&link), "folder");
        let error = Source::zip_or_folder(&link, limits()).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused");
        // A trailing separator, as tab completion adds, changes nothing.
        for suffix in ["/", "/.", "//"] {
            let path = PathBuf::from(format!("{}{suffix}", link.display()));
            let error = Source::zip_or_folder(&path, limits()).err().unwrap();
            assert_eq!(error.metadata().0, "ReportFolderRefused", "{suffix}");
        }
        // The folder itself is read with one.
        let path = PathBuf::from(format!("{}/", dir.path().display()));
        assert!(Source::zip_or_folder(&path, limits()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_replaced_by_another_file_after_the_listing_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Locations-1.csv");
        fs::write(&file, "l").unwrap();
        let mut source = Source::zip_or_folder(dir.path(), limits()).unwrap();
        // A new file under the old name, made beside it so that it cannot
        // take the removed file's inode.
        let other = dir.path().join("other");
        fs::write(&other, "o").unwrap();
        fs::rename(&other, &file).unwrap();
        let error = text(&mut source, 0).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused");
    }

    /// The byte limits reach a folder's files through the CSV reader, as
    /// `ReportFolderRefused`.
    #[test]
    fn the_byte_limits_stop_a_csv_read_of_a_folder() {
        use crate::report::items::{self, Filters};
        use crate::report::ReportFiles;
        let dir = tempfile::tempdir().unwrap();
        let rows = "a@contoso.example,Succeeded\n".repeat(100);
        fs::write(
            dir.path().join("Locations-1.csv"),
            format!("Location,Status\n{rows}"),
        )
        .unwrap();
        fs::write(
            dir.path().join("Items_0_x.csv"),
            format!("File ID\n{}", "1\n".repeat(1000)),
        )
        .unwrap();
        let mut limits = limits();
        assert!(ReportFiles::read_any(dir.path(), limits).is_ok());
        limits.zip.entry_bytes = 64;
        let error = ReportFiles::read_any(dir.path(), limits).err().unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused", "{error}");
        let error = items::read_any(dir.path(), limits, &Filters::default(), |_| Ok(()))
            .err()
            .unwrap();
        assert_eq!(error.metadata().0, "ReportFolderRefused", "{error}");
    }

    /// A file that may not be read is an I/O error, not a changed folder.
    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_opened_is_an_io_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Locations-1.csv");
        fs::write(&file, "l").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
        // A privileged runner can read regardless of the mode.
        if File::open(&file).is_ok() {
            return;
        }
        let mut source = Source::zip_or_folder(dir.path(), limits()).unwrap();
        let error = text(&mut source, 0).err().unwrap();
        assert!(matches!(error, PurviewError::Io(_)), "{error}");
    }

    /// Only `parse` reads a folder: the readers of every other command
    /// take a zip, and a folder is an error for them.
    #[test]
    fn the_zip_readers_do_not_read_a_folder() {
        use crate::report::items::{self, Filters};
        use crate::report::{profile, EvidenceOf, ReportFiles};
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Locations-1.csv"), "Location,Status\n").unwrap();
        fs::write(dir.path().join("Items_0_x.csv"), "File ID\n").unwrap();
        let path = dir.path();
        assert!(ReportFiles::read_any(path, limits()).is_ok());
        assert!(Source::zip(path, limits()).is_err());
        assert!(ReportFiles::read(path, limits()).is_err());
        for action in [EvidenceOf::Estimate, EvidenceOf::Report] {
            assert!(ReportFiles::read_for(path, limits(), action).is_err());
        }
        let filters = Filters::default();
        assert!(items::read_any(path, limits(), &filters, |_| Ok(())).is_ok());
        assert!(items::read(path, limits(), &filters, |_| Ok(())).is_err());
        let profiled = |folders| {
            profile::read(
                path,
                folders,
                limits(),
                &filters,
                10,
                &profile::Identity::default(),
                profile::Options {
                    top: 5,
                    bucket: profile::Bucket::Day,
                    merge_local_part: false,
                },
            )
        };
        assert!(profiled(true).is_ok());
        assert!(profiled(false).is_err());
    }

    #[test]
    fn of_two_files_of_one_kind_the_first_by_name_is_found_in_a_zip_too() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in [("Summary-b.csv", "b"), ("Summary-a.csv", "a")] {
            writer.start_file(name, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
        let mut zip = Source::zip(&path, limits()).unwrap();
        assert_eq!(zip.names(), ["Summary-b.csv", "Summary-a.csv"]);
        let index = zip.find("Summary-").unwrap();
        assert_eq!(text(&mut zip, index).unwrap(), "a");
        assert_eq!(zip.find_all("Summary-").len(), 2);

        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("Summary-b.csv"), "b").unwrap();
        fs::write(folder.join("Summary-a.csv"), "a").unwrap();
        let mut folder = Source::zip_or_folder(&folder, limits()).unwrap();
        let index = folder.find("Summary-").unwrap();
        assert_eq!(text(&mut folder, index).unwrap(), "a");
    }
}

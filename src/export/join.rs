//! The export join of `docs/SPEC.md` section 4.8: an export's report has
//! one row per exported file, and each row's `Target path` names the
//! items zip part and the entry in it, as
//! `Items.1.001.<export name>.zip\Exchange\Items\<id>.msg` (Observed).
//! Documents lie below `SharePoint/` beside them (Observed). With friendly
//! names, both keep their folder path and a readable name (Observed).

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};

use sha2::{Digest, Sha256};

use crate::export::untrusted_file::{acts_when_shown_in_folder, last_extension};
use crate::report::items::ItemRow;

/// The `kind` of an entry whose content no reader reads.
pub const NOT_UNDERSTOOD: &str = "notUnderstood";
/// The `kind` of the record of a report row whose item Purview did not
/// export.
pub const NOT_EXPORTED: &str = "notExported";

/// Whether an entry is an item, a `.msg` in any case that is not a
/// document: `Exchange/Items/<32 hexadecimal digits>.msg`, or, in an export
/// with friendly names, the item's folder path and a name made from its
/// subject (both Observed). A `.msg` below `SharePoint/` is a file someone
/// kept there.
pub fn is_item_entry(name: &str) -> bool {
    let tail = name.len().checked_sub(4).and_then(|at| name.get(at..));
    tail.is_some_and(|tail| tail.eq_ignore_ascii_case(".msg")) && !is_document_entry(name)
}

/// The `kind` of the record of an entry that is not a folder: anything that
/// is neither a document nor an item is `NOT_UNDERSTOOD`.
pub fn kind(name: &str) -> &'static str {
    if is_document_entry(name) {
        "document"
    } else if is_item_entry(name) {
        "message"
    } else {
        NOT_UNDERSTOOD
    }
}

/// Whether an entry is a folder, which holds nothing: its name ends in `/`
/// and it is empty.
pub fn is_folder_entry(name: &str, size: u64) -> bool {
    name.ends_with('/') && size == 0
}

/// The longest extension `document_file_name` keeps. The observed
/// extensions had at most seven characters (`onetoc2`).
pub const DOCUMENT_EXTENSION_MAX: usize = 16;

/// Whether an entry is a document from OneDrive or SharePoint: any file
/// below `SharePoint/`. It is `SharePoint/Items/`, 32 hexadecimal digits and
/// the file's own extension (Observed, PR 7.0), or, in an export with
/// friendly names, the file's folder path and name (Observed). Where it lies
/// decides, since the rest is its owner's text: a person can keep a `.zip`,
/// a `.csv`, a `.msg` or a `.pst` there. A name ending in `/` is a directory.
pub fn is_document_entry(name: &str) -> bool {
    name.strip_prefix("SharePoint/")
        .is_some_and(|rest| !rest.is_empty() && !rest.ends_with('/'))
}

/// A document entry's 32 hexadecimal digits and what follows them, when it
/// has that form.
fn hashed_parts(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("SharePoint/Items/")?;
    let stem = rest.get(..32)?;
    let tail = &rest[32..];
    let hex = stem.bytes().all(|byte| byte.is_ascii_hexdigit());
    (hex && !tail.contains('/')).then_some((stem, tail))
}

/// The local file name `export document` gives a document entry, and
/// whether it kept the extension. The stem is the entry's 32 hexadecimal
/// digits, or `document-` and the first 32 of the SHA-256 of the whole entry
/// when it has a friendly name, so that nothing of the owner's name is used.
/// Two entries with the same digits and no extension kept share a name, and
/// the second is then refused, never written over the first. The extension is kept when it is 1 to
/// `DOCUMENT_EXTENSION_MAX` ASCII letters and digits and not a kind a folder
/// view acts on merely by showing it
/// (`untrusted_file::acts_when_shown_in_folder`); after the digits, it must
/// be all that follows them. `None` for an entry that is not a document's.
pub fn document_file_name(name: &str) -> Option<(String, bool)> {
    if !is_document_entry(name) {
        return None;
    }
    let (stem, extension) = match hashed_parts(name) {
        Some((stem, tail)) => (stem.to_owned(), tail.strip_prefix('.')),
        None => {
            // A name that starts with its one dot is all name.
            let extension = file_name(name)
                .rsplit_once('.')
                .filter(|(base, _)| !base.trim_matches('.').is_empty())
                .map(|(_, last)| last);
            (hashed_stem("document", name), extension)
        }
    };
    let kept = extension.filter(|extension| {
        (1..=DOCUMENT_EXTENSION_MAX).contains(&extension.len())
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && !acts_when_shown_in_folder(extension)
    });
    Some(match kept {
        Some(extension) => (format!("{stem}.{extension}"), true),
        None => (stem, false),
    })
}

/// `<prefix>-` and the first 32 hexadecimal digits of the SHA-256 of an
/// entry, for the local name of a file whose entry has a friendly name.
fn hashed_stem(prefix: &str, entry: &str) -> String {
    let digest = crate::download::hex(&Sha256::digest(entry.as_bytes()));
    format!("{prefix}-{}", &digest[..32])
}

/// The stem of the local names of an item's attachments: the item's 32
/// hexadecimal digits, or `item-` and 32 of the entry's SHA-256, since a
/// friendly name is made from the subject.
pub fn item_file_stem(entry: &str) -> String {
    let stem = entry
        .strip_prefix("Exchange/Items/")
        .and_then(|rest| rest.strip_suffix(".msg"))
        .filter(|stem| stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit()));
    stem.map_or_else(|| hashed_stem("item", entry), str::to_owned)
}

/// What follows an entry's last `/`.
fn file_name(name: &str) -> &str {
    name.rsplit('/').next().unwrap_or(name)
}

/// The extension a document entry gives, lower-cased: what follows the
/// last dot of its file name, after its digits when it has them, once
/// trailing dots and white space are trimmed as Windows trims a file name,
/// when there is one. For warnings only.
pub fn document_extension(name: &str) -> Option<String> {
    match hashed_parts(name) {
        Some((_, tail)) => last_extension(tail),
        None if is_document_entry(name) => last_extension(file_name(name)),
        None => None,
    }
}

/// Whether `part` is the name the service gives the part of a PST export
/// that holds its `.pst` files: `PSTs.001.<export name>.zip` (Observed).
pub fn is_pst_part_name(part: &str) -> bool {
    let lower = part.to_ascii_lowercase();
    lower
        .strip_prefix("psts.")
        .and_then(|rest| rest.strip_suffix(".zip"))
        .is_some_and(|middle| !middle.is_empty())
}

/// A `Target path` split into the part name (its first component) and the
/// entry, with `\` turned into `/`. The entry is kept as given: a friendly
/// name can end in a space. `None` when either is empty, or the path has no
/// `\`.
pub fn normalise_target_path(path: &str) -> Option<(String, String)> {
    let (part, entry) = path.trim_start().split_once('\\')?;
    let entry = entry.replace('\\', "/");
    (!part.is_empty() && !entry.is_empty()).then(|| (part.to_owned(), entry))
}

/// The rows of an export's report, by part and entry.
#[derive(Debug, Default, Clone)]
pub struct Join {
    /// Each with its place in the report.
    rows: HashMap<(String, String), (usize, ItemRow)>,
    /// Rows whose `Target path` is a repeat of an earlier row's; the first
    /// row is kept in `rows`, unless Purview did not export its item.
    repeated: Vec<(usize, ItemRow)>,
    /// Rows with no `Target path`, or one that `normalise_target_path`
    /// cannot split.
    unusable: Vec<(usize, ItemRow)>,
    /// The rows added.
    added: usize,
    /// Rows in a part of PST files (`is_pst_part_name`): the report is a
    /// PST export's.
    pub in_pst_part: usize,
}

/// What was left after every given part was listed. Each row left is counted
/// once.
#[derive(Debug, Default, Clone)]
pub struct Left {
    /// The rows whose items Purview did not export, in the report's order.
    pub not_exported: Vec<ItemRow>,
    /// Rows for a given part whose entry the part does not hold.
    pub unjoined: usize,
    /// Rows for a part that was not given.
    pub part_missing: usize,
    /// The distinct parts not given.
    pub parts_missing: usize,
    /// Rows that repeat an earlier row's `Target path`.
    pub repeated: usize,
    /// Rows without a `Target path` that can be read.
    pub unusable: usize,
}

impl Left {
    /// The exit-4 reasons for the rows with no entry, as codes and messages
    /// with counts only.
    pub fn reasons(&self) -> Vec<(&'static str, String)> {
        let plural = |count: usize, one: &'static str, many: &'static str| match count {
            1 => one,
            _ => many,
        };
        let mut reasons = Vec::new();
        let rows = self.unjoined + self.repeated + self.unusable;
        if rows > 0 {
            reasons.push((
                "RowsUnjoined",
                format!(
                    "{rows} report {} no entry: {} not in {} part, {} {} an earlier row's \
                     Target path, {} without a Target path that can be read",
                    plural(rows, "row has", "rows have"),
                    self.unjoined,
                    plural(self.unjoined, "its", "their"),
                    self.repeated,
                    plural(self.repeated, "repeats", "repeat"),
                    self.unusable
                ),
            ));
        }
        if self.part_missing > 0 {
            reasons.push((
                "PartMissing",
                format!(
                    "{} report {} in {} {} not given",
                    self.part_missing,
                    plural(self.part_missing, "row is", "rows are"),
                    self.parts_missing,
                    plural(self.parts_missing, "part", "parts")
                ),
            ));
        }
        reasons
    }
}

impl Join {
    pub fn add(&mut self, row: ItemRow) {
        let place = self.added;
        self.added += 1;
        let Some(key) = row.target_path.as_deref().and_then(normalise_target_path) else {
            self.unusable.push((place, row));
            return;
        };
        if is_pst_part_name(&key.0) {
            self.in_pst_part += 1;
        }
        match self.rows.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert((place, row));
            }
            // The entry is the item of the row that was exported.
            Entry::Occupied(mut slot) if slot.get().1.not_exported() && !row.not_exported() => {
                self.repeated.push(slot.insert((place, row)));
            }
            Entry::Occupied(_) => self.repeated.push((place, row)),
        }
    }

    /// The rows kept.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The row for `entry` of `part`, taken out of the join so that it is
    /// counted as joined.
    pub fn take(&mut self, part: &str, entry: &str) -> Option<ItemRow> {
        self.rows
            .remove(&(part.to_owned(), entry.to_owned()))
            .map(|(_, row)| row)
    }

    /// The rows not taken, against the parts that were given, of those that
    /// `wanted` says the run asked for. A row that Purview's own status says
    /// was not exported is only that, wherever its path would lie.
    pub fn left(self, parts: &BTreeSet<String>, wanted: impl Fn(&ItemRow) -> bool) -> Left {
        let mut left = Left::default();
        let mut missing: BTreeSet<&str> = BTreeSet::new();
        let mut not_exported = Vec::new();
        for ((part, _), (place, row)) in &self.rows {
            if !wanted(row) {
                continue;
            }
            if row.not_exported() {
                not_exported.push((*place, row.clone()));
            } else if parts.contains(part) {
                left.unjoined += 1;
            } else {
                left.part_missing += 1;
                missing.insert(part);
            }
        }
        left.parts_missing = missing.len();
        for (rows, count) in [
            (self.repeated, &mut left.repeated),
            (self.unusable, &mut left.unusable),
        ] {
            for (place, row) in rows.into_iter().filter(|(_, row)| wanted(row)) {
                if row.not_exported() {
                    not_exported.push((place, row));
                } else {
                    *count += 1;
                }
            }
        }
        not_exported.sort_unstable_by_key(|(place, _)| *place);
        left.not_exported = not_exported.into_iter().map(|(_, row)| row).collect();
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_of_pst_files_is_named_psts_then_more_then_zip() {
        assert!(is_pst_part_name("PSTs.001.export.zip"));
        assert!(is_pst_part_name("psts.001.EXPORT.ZIP"));
        assert!(!is_pst_part_name("PSTs.zip"));
        assert!(!is_pst_part_name("Items.1.001.export.zip"));
        assert!(!is_pst_part_name("PSTs.001.export.zip.part"));
    }

    #[test]
    fn target_paths_split_into_part_and_entry() {
        assert_eq!(
            normalise_target_path("Items.1.001.x.zip\\Exchange\\Items\\0a.msg"),
            Some(("Items.1.001.x.zip".into(), "Exchange/Items/0a.msg".into()))
        );
        assert_eq!(
            normalise_target_path("  P.zip\\E  "),
            Some(("P.zip".into(), "E  ".into()))
        );
        assert_eq!(normalise_target_path("Exchange/Items/0a.msg"), None);
        assert_eq!(normalise_target_path("\\Exchange\\Items\\0a.msg"), None);
        assert_eq!(normalise_target_path("P.zip\\"), None);
        assert_eq!(normalise_target_path(""), None);
    }

    #[test]
    fn a_document_is_any_file_below_sharepoint() {
        let hex = "0123456789abcdefABCDEF0123456789";
        for name in [
            format!("SharePoint/Items/{hex}.pdf"),
            format!("SharePoint/Items/{hex}"),
            format!("SharePoint/Items/{hex}.old.zip"),
            "SharePoint/Sites/Team/Plan 2026.xlsx".to_owned(),
            "SharePoint/Items/Items.1.001.export.zip".to_owned(),
            "SharePoint/a/mail.msg".to_owned(),
            "SharePoint/a/old.pst".to_owned(),
            "SharePoint/é".to_owned(),
        ] {
            assert!(is_document_entry(&name), "{name}");
            assert!(!is_item_entry(&name), "{name}");
            assert_eq!(kind(&name), "document");
        }
        for refused in [
            "SharePoint/",
            "SharePoint/Items/",
            "SharePoint",
            "SharePointer/a.pdf",
            "x/SharePoint/Items/a.pdf",
            "Exchange/SharePoint/a.pdf",
        ] {
            assert!(!is_document_entry(refused), "{refused}");
            assert_eq!(document_file_name(refused), None, "{refused}");
        }
    }

    #[test]
    fn a_friendly_document_gets_a_name_of_the_tool_s_own() {
        let name = |entry: &str| document_file_name(entry).unwrap();
        for dotted in [".CanaryProject", "..CanaryProject"] {
            let (file, kept) = name(&format!("SharePoint/Team/{dotted}"));
            assert!(!kept && !file.contains("Canary"), "{file}");
        }
        let (one, kept) = name("SharePoint/Team/Salaries 2026.old.XLSX");
        assert!(kept);
        assert!(one.starts_with("document-") && one.ends_with(".XLSX"));
        assert_eq!(one.len(), "document-".len() + 32 + ".XLSX".len());
        assert!(!one.contains("Salaries"));
        // Another folder's file of the same name is another file.
        assert_ne!(one, name("SharePoint/Other/Salaries 2026.old.XLSX").0);
        for dropped in [
            "a",
            "a.",
            "a.p f",
            "a.library-ms",
            "a.lnk",
            "a.url",
            "v1.2/a",
        ] {
            let (name, kept) = name(&format!("SharePoint/{dropped}"));
            assert!(!kept && !name.contains('.'), "{dropped}: {name}");
        }
        assert_eq!(
            document_extension("SharePoint/v1.2/setup.EXE. "),
            Some("exe".to_owned())
        );
        assert_eq!(document_extension("SharePoint/v1.2/setup"), None);
    }

    #[test]
    fn a_document_file_name_keeps_only_a_plain_extension() {
        let hex = "0123456789abcdef0123456789abcdef";
        let name = |tail: &str| document_file_name(&format!("SharePoint/Items/{hex}{tail}"));
        assert_eq!(name(".docx"), Some((format!("{hex}.docx"), true)));
        assert_eq!(
            name(&format!(".{}", "x".repeat(DOCUMENT_EXTENSION_MAX))),
            Some((
                format!("{hex}.{}", "x".repeat(DOCUMENT_EXTENSION_MAX)),
                true
            ))
        );
        for dropped in [
            "".to_owned(),
            ".".to_owned(),
            ".old.zip".to_owned(),
            ".library-ms".to_owned(),
            ".LNK".to_owned(),
            ".url".to_owned(),
            ".webloc".to_owned(),
            ".url. ".to_owned(),
            "~1".to_owned(),
            format!(".{}", "x".repeat(DOCUMENT_EXTENSION_MAX + 1)),
        ] {
            assert_eq!(name(&dropped), Some((hex.to_owned(), false)), "{dropped}");
        }
        assert_eq!(document_file_name("Exchange/Items/x.msg"), None);
        assert_eq!(
            document_extension(&format!("SharePoint/Items/{hex}.old.ZIP")),
            Some("zip".to_owned())
        );
        assert_eq!(document_extension(&format!("SharePoint/Items/{hex}")), None);
        assert_eq!(
            document_extension(&format!("SharePoint/Items/{hex}.url. ")),
            Some("url".to_owned())
        );
        assert_eq!(
            document_extension(&format!("SharePoint/Items/{hex}.lnk.")),
            Some("lnk".to_owned())
        );
    }

    #[test]
    fn an_attachment_s_file_never_has_the_item_s_friendly_name() {
        let hex = "0123456789abcdefABCDEF0123456789";
        assert_eq!(item_file_stem(&format!("Exchange/Items/{hex}.msg")), hex);
        let friendly = item_file_stem("Exchange/sam/Inbox/Confidential.msg");
        assert_eq!(friendly.len(), "item-".len() + 32);
        assert!(friendly.starts_with("item-"));
        assert_ne!(
            friendly,
            item_file_stem("Exchange/sam/Sent/Confidential.msg")
        );
    }

    #[test]
    fn an_item_is_a_msg_outside_sharepoint() {
        let hex = "0123456789abcdefABCDEF0123456789";
        for name in [
            format!("Exchange/Items/{hex}.msg"),
            format!("Exchange/Items/{hex}.MSG"),
            "Exchange/sam/Inbox/Re- Rebates.msg".to_owned(),
        ] {
            assert!(is_item_entry(&name), "{name}");
            assert_eq!(kind(&name), "message");
        }
        for name in [
            "Exchange/Items/",
            "Exchange/a.html",
            "msg",
            "é.ms",
            "a.msg/",
        ] {
            assert!(!is_item_entry(name), "{name}");
        }
    }
}

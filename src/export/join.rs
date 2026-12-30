//! The export join of `docs/SPEC.md` section 4.8: an export's report has
//! one row per exported file, and each row's `Target path` names the
//! items zip part and the entry in it, as
//! `Items.1.001.<export name>.zip\Exchange\Items\<id>.msg` (Observed).
//! Documents lie below `SharePoint/` beside them (Observed). With friendly
//! names, both keep their folder path and a readable name (Observed).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use sha2::{Digest, Sha256};

use crate::export::pst::{PstRows, RowsLeft};
use crate::export::untrusted_file::{acts_when_shown_in_folder, last_extension};
use crate::report::items::{is_copilot_class, ItemRow};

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

/// Whether an entry is a `.pst` file of the export, in any ASCII case: one
/// below `SharePoint/` is a file someone kept there.
pub fn is_pst_file(name: &str) -> bool {
    ends_in_pst(name) && !is_document_entry(name)
}

fn ends_in_pst(name: &str) -> bool {
    let tail = name.len().checked_sub(4).and_then(|at| name.get(at..));
    tail.is_some_and(|tail| tail.eq_ignore_ascii_case(".pst"))
}

/// What a run asks of a report row that no entry took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Wanted,
    /// Left out as a Copilot conversation.
    Copilot,
    /// Left out by a filter.
    Filtered,
    /// Not named by the run's selection.
    Unselected,
}

/// The rows of an export's report, by part and entry.
#[derive(Debug, Default, Clone)]
pub struct Join {
    rows: HashMap<(String, String), ItemRow>,
    /// The rows whose items Purview did not export, in the report's order.
    /// None joins: an entry one names is not shown to be the whole item.
    not_exported: Vec<ItemRow>,
    /// The entries that such rows name as Copilot conversations.
    copilot_failed: HashSet<(String, String)>,
    /// Rows whose `Target path` is a repeat of an earlier row's, which is
    /// kept, each with its part.
    repeated: Vec<(String, ItemRow)>,
    /// Rows with no `Target path`, or one that `normalise_target_path`
    /// cannot split.
    unusable: Vec<ItemRow>,
    /// The rows that lie in each `.pst` file of the parts given, by part and
    /// file.
    psts: BTreeMap<(String, String), PstRows>,
    /// Rows of the `.pst` files read that no item joined.
    psts_left: Vec<RowsLeft>,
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
    /// Rows for a given part that repeat an earlier row's `Target path`.
    pub repeated: usize,
    /// Rows without a `Target path` that can be read.
    pub unusable: usize,
    /// Rows the run left out, by why.
    pub copilot: usize,
    pub filtered: usize,
    pub unselected: usize,
}

impl Left {
    /// Counts `count` rows as `verdict` says, and says whether they count as
    /// left over.
    fn wants(&mut self, verdict: Verdict, count: usize) -> bool {
        match verdict {
            Verdict::Wanted => return true,
            Verdict::Copilot => self.copilot += count,
            Verdict::Filtered => self.filtered += count,
            Verdict::Unselected => self.unselected += count,
        }
        false
    }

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
                    "{rows} report {} no entry: {} not matched in {} part, {} {} an earlier row's \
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
    /// A join for zips that hold the `.pst` files `psts`, each by its part
    /// and entry. A row of any other file is a row with no entry.
    pub fn new(psts: impl IntoIterator<Item = (String, String)>) -> Self {
        let psts = psts.into_iter().map(|file| (file, PstRows::default()));
        Self {
            psts: psts.collect(),
            ..Self::default()
        }
    }

    /// The `.pst` file given that the entry at `key` lies in: a row's path
    /// goes on below the file, `Exchange/<mailbox>.001.pst/Inbox/<name>`
    /// (Observed). A path that ends at the file itself is a row of it too.
    fn pst_of(&self, (part, entry): &(String, String)) -> Option<(String, String)> {
        if self.psts.is_empty() {
            return None;
        }
        let folders = entry.match_indices('/').map(|(at, _)| &entry[..at]);
        folders.chain([entry.as_str()]).find_map(|file| {
            let file = (part.clone(), file.to_owned());
            self.psts.contains_key(&file).then_some(file)
        })
    }

    pub fn add(&mut self, row: ItemRow) {
        let key = row.target_path.as_deref().and_then(normalise_target_path);
        let part = key.as_ref().map(|(part, _)| part.as_str());
        self.in_pst_part += usize::from(part.is_some_and(is_pst_part_name));
        if row.not_exported() {
            if let (Some(key), true) =
                (key, row.item.class.as_deref().is_some_and(is_copilot_class))
            {
                self.copilot_failed.insert(key);
            }
            self.not_exported.push(row);
            return;
        }
        let Some(key) = key else {
            self.unusable.push(row);
            return;
        };
        if let Some(file) = self.pst_of(&key) {
            self.psts.entry(file).or_default().add(row);
            return;
        }
        if self.rows.contains_key(&key) {
            self.repeated.push((key.0, row));
            return;
        }
        self.rows.insert(key, row);
    }

    /// The rows whose items Purview did not export.
    pub fn not_exported(&self) -> &[ItemRow] {
        &self.not_exported
    }

    /// Whether a row that joins nothing, since Purview did not export its
    /// item, says that `entry` of `part` is a Copilot conversation: what is
    /// there of it can have its title as its name. The row is what is counted.
    pub fn is_failed_copilot(&self, part: &str, entry: &str) -> bool {
        let key = (part.to_owned(), entry.to_owned());
        self.copilot_failed.contains(&key)
    }

    /// The keys kept: paths, and `.pst` files.
    pub fn len(&self) -> usize {
        self.rows.len() + self.psts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The row for `entry` of `part`, taken out of the join so that it is
    /// counted as joined.
    pub fn take(&mut self, part: &str, entry: &str) -> Option<ItemRow> {
        self.rows.remove(&(part.to_owned(), entry.to_owned()))
    }

    /// The rows of the `.pst` file at `entry` of `part`, taken out of the
    /// join. `put_back` takes those that no item joins.
    pub fn take_pst(&mut self, part: &str, entry: &str) -> PstRows {
        let file = (part.to_owned(), entry.to_owned());
        self.psts.remove(&file).unwrap_or_default()
    }

    pub fn put_back(&mut self, rows: Vec<RowsLeft>) {
        self.psts_left.extend(rows);
    }

    /// The rows not taken, against the parts that were given, of those that
    /// `verdict` says the run asked for.
    pub fn left(
        self,
        parts: &BTreeSet<String>,
        mut verdict: impl FnMut(&ItemRow) -> Verdict,
    ) -> Left {
        let mut left = Left::default();
        let mut missing: BTreeSet<&str> = BTreeSet::new();
        let rows = self.rows.iter().map(|((part, _), row)| (part, row, false));
        let repeated = self.repeated.iter().map(|(part, row)| (part, row, true));
        for (part, row, repeat) in rows.chain(repeated) {
            if !left.wants(verdict(row), 1) {
                continue;
            }
            if !parts.contains(part) {
                left.part_missing += 1;
                missing.insert(part);
            } else if repeat {
                left.repeated += 1;
            } else {
                left.unjoined += 1;
            }
        }
        // The files that the run had no need to open.
        for row in self.psts.values().flat_map(PstRows::rows) {
            left.unjoined += usize::from(left.wants(verdict(row), 1));
        }
        for RowsLeft { rows, count } in &self.psts_left {
            if *count == rows.len() {
                for row in rows {
                    left.unjoined += usize::from(left.wants(verdict(row), 1));
                }
                continue;
            }
            // Which of the rows has no item cannot be told, so they count
            // when any of them is asked for.
            let mut verdicts: Vec<Verdict> = rows.iter().map(&mut verdict).collect();
            verdicts.sort_by_key(|verdict| *verdict != Verdict::Wanted);
            let first = verdicts.first().copied().unwrap_or(Verdict::Wanted);
            if left.wants(first, *count) {
                left.unjoined += count;
            }
        }
        left.parts_missing = missing.len();
        for row in &self.unusable {
            left.unusable += usize::from(left.wants(verdict(row), 1));
        }
        for row in self.not_exported {
            if left.wants(verdict(&row), 1) {
                left.not_exported.push(row);
            }
        }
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

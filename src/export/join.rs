//! The export join of `docs/SPEC.md` section 4.8: an export's report has
//! one row per exported file, and each row's `Target path` names the
//! items zip part and the entry in it, as
//! `Items.1.001.<export name>.zip\Exchange\Items\<id>.msg` (Observed).
//! Documents are entries `SharePoint/Items/<id>.<extension>` beside them
//! (Observed, PR 7.0).

use std::collections::{BTreeSet, HashMap};

use crate::export::untrusted_file::{acts_when_shown_in_folder, last_extension};
use crate::report::items::ItemRow;

/// The entry names an export's items zip holds for its items:
/// `Exchange/Items/` and 32 hexadecimal digits, `.msg` (Observed). Other
/// entries, such as directories, are counted and skipped.
pub fn is_item_entry(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("Exchange/Items/") else {
        return false;
    };
    let Some(stem) = rest.strip_suffix(".msg") else {
        return false;
    };
    stem.len() == 32 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The longest extension `document_file_name` keeps. The observed
/// extensions had at most seven characters (`onetoc2`).
pub const DOCUMENT_EXTENSION_MAX: usize = 16;

/// The entry names an export's items zip holds for documents from
/// OneDrive and SharePoint: `SharePoint/Items/`, 32 hexadecimal digits,
/// then, as observed, a dot and the file's original extension, in its
/// native format (Observed, PR 7.0). Whatever follows the digits is taken,
/// up to the end of the name, so long as it holds no `/`: a file with no
/// extension, a dotted one
/// (`.old.zip`) or an odd one is still a document, and its report row
/// joins it. The extension is the file owner's text; only
/// `document_file_name` decides what of it reaches a local file name.
pub fn is_document_entry(name: &str) -> bool {
    document_parts(name).is_some()
}

/// A document entry's 32 hexadecimal digits and what follows them.
fn document_parts(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("SharePoint/Items/")?;
    let stem = rest.get(..32)?;
    let tail = &rest[32..];
    let hex = stem.bytes().all(|byte| byte.is_ascii_hexdigit());
    (hex && !tail.contains('/')).then_some((stem, tail))
}

/// The local file name `export document` gives a document entry, and
/// whether it kept the extension: `<32 hex>.<extension>` when what follows
/// the digits is a dot and 1 to `DOCUMENT_EXTENSION_MAX` ASCII letters and
/// digits that are not a kind a folder view acts on merely by showing it
/// (`untrusted_file::acts_when_shown_in_folder`), else `<32 hex>` alone, so
/// that the name holds nothing the file's owner could shape beyond that.
/// `None` for an entry that is not a document's.
pub fn document_file_name(name: &str) -> Option<(String, bool)> {
    let (stem, tail) = document_parts(name)?;
    let kept = tail.strip_prefix('.').is_some_and(|extension| {
        (1..=DOCUMENT_EXTENSION_MAX).contains(&extension.len())
            && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            && !acts_when_shown_in_folder(extension)
    });
    Some(match kept {
        true => (format!("{stem}{tail}"), true),
        false => (stem.to_owned(), false),
    })
}

/// The extension a document entry gives, lower-cased: what follows the
/// last dot after its digits, once trailing dots and white space are
/// trimmed as Windows trims a file name, when there is one. For warnings
/// only.
pub fn document_extension(name: &str) -> Option<String> {
    let (_, tail) = document_parts(name)?;
    last_extension(tail)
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
/// entry, with `\` turned into `/`. `None` when either is empty, or the
/// path has no `\`.
pub fn normalise_target_path(path: &str) -> Option<(String, String)> {
    let (part, entry) = path.trim().split_once('\\')?;
    let entry = entry.replace('\\', "/");
    (!part.is_empty() && !entry.is_empty()).then(|| (part.to_owned(), entry))
}

/// The rows of an export's report, by part and entry.
#[derive(Debug, Default, Clone)]
pub struct Join {
    rows: HashMap<(String, String), ItemRow>,
    /// Rows whose `Target path` is a repeat of an earlier row's; the first
    /// row is kept.
    pub repeated: usize,
    /// Rows with no `Target path`, or one that `normalise_target_path`
    /// cannot split.
    pub unusable: usize,
    /// Rows in a part of PST files (`is_pst_part_name`): the report is a
    /// PST export's.
    pub in_pst_part: usize,
}

/// What was left after every given part was listed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Left {
    /// Rows for a given part whose entry the part does not hold.
    pub unjoined: usize,
    /// Rows for a part that was not given.
    pub part_missing: usize,
    /// The distinct parts not given.
    pub parts_missing: usize,
}

impl Join {
    pub fn add(&mut self, row: ItemRow) {
        let Some(key) = row.target_path.as_deref().and_then(normalise_target_path) else {
            self.unusable += 1;
            return;
        };
        if is_pst_part_name(&key.0) {
            self.in_pst_part += 1;
        }
        if self.rows.contains_key(&key) {
            self.repeated += 1;
            return;
        }
        self.rows.insert(key, row);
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
        self.rows.remove(&(part.to_owned(), entry.to_owned()))
    }

    /// Counts the rows not taken, against the parts that were given.
    pub fn left(&self, parts: &BTreeSet<String>) -> Left {
        let mut left = Left::default();
        let mut missing: BTreeSet<&str> = BTreeSet::new();
        for (part, _) in self.rows.keys() {
            if parts.contains(part) {
                left.unjoined += 1;
            } else {
                left.part_missing += 1;
                missing.insert(part);
            }
        }
        left.parts_missing = missing.len();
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
            Some(("P.zip".into(), "E".into()))
        );
        assert_eq!(normalise_target_path("Exchange/Items/0a.msg"), None);
        assert_eq!(normalise_target_path("\\Exchange\\Items\\0a.msg"), None);
        assert_eq!(normalise_target_path("P.zip\\"), None);
        assert_eq!(normalise_target_path(""), None);
    }

    #[test]
    fn document_entries_are_32_hex_digits_then_anything_without_a_slash() {
        let hex = "0123456789abcdefABCDEF0123456789";
        let long = "x".repeat(DOCUMENT_EXTENSION_MAX + 1);
        for tail in [
            ".pdf",
            ".onetoc2",
            ".ZIP",
            ".msg",
            ".pst",
            "",
            ".",
            ".tar.gz",
            ".old.zip",
            ".p f",
            ".library-ms",
            "~1",
            long.as_str(),
        ] {
            let name = format!("SharePoint/Items/{hex}{tail}");
            assert!(is_document_entry(&name), "{name}");
        }
        for refused in [
            format!("SharePoint/Items/{hex}.pdf/"),
            format!("SharePoint/Items/{hex}/x.pdf"),
            format!("SharePoint/Items/{}.pdf", &hex[1..]),
            format!("SharePoint/Items/{}g.pdf", &hex[1..]),
            format!("SharePoint/Other/{hex}.pdf"),
            format!("x/SharePoint/Items/{hex}.pdf"),
            format!("Exchange/Items/{hex}.msg"),
            "SharePoint/Items/".to_owned(),
            "SharePoint/Items/Items.1.001.export.zip".to_owned(),
            "SharePoint/Items/é123456789abcdef0123456789abcdef".to_owned(),
        ] {
            assert!(!is_document_entry(&refused), "{refused}");
        }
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
    fn item_entries_are_32_hex_digits_under_exchange_items() {
        let hex = "0123456789abcdefABCDEF0123456789";
        assert!(is_item_entry(&format!("Exchange/Items/{hex}.msg")));
        assert!(!is_item_entry(&format!("Exchange/Items/{hex}.MSG")));
        assert!(!is_item_entry(&format!("Exchange/Items/{hex}0.msg")));
        assert!(!is_item_entry(&format!("Exchange/Items/{}.msg", &hex[1..])));
        assert!(!is_item_entry(&format!(
            "Exchange/Items/{}g.msg",
            &hex[1..]
        )));
        assert!(!is_item_entry(&format!("Exchange/Other/{hex}.msg")));
        assert!(!is_item_entry(&format!("x/Exchange/Items/{hex}.msg")));
        assert!(!is_item_entry("Exchange/Items/"));
    }
}

//! The export join of `docs/SPEC.md` section 4.8: an export's report has
//! one row per exported file, and each row's `Target path` names the
//! items zip part and the entry in it, as
//! `Items.1.001.<export name>.zip\Exchange\Items\<id>.msg` (Observed).

use std::collections::{BTreeSet, HashMap};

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

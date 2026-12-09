//! `Locations-*.csv` and `Statistics-*.csv` (`docs/SPEC.md` section 4.8),
//! failed locations and the collection check.
//!
//! Columns (Observed):
//! - Locations: `DataSourceName`, `DataSourceType`, `Location`,
//!   `LocationId`, `LocationType`, `LocationSubType`, `Count`, `Size`,
//!   `Status`, `ErrorWarning`, `Query`. `Query` repeats the KQL on every
//!   row; only the first is kept.
//! - Statistics: `DataSourceName`, `DataSourceType`, `Location`,
//!   `LocationType`, `LocationSubType`, `StatType`, `StatName`,
//!   `OriginalStatName`, `Value`. A `StatType` of `Error` names a failed
//!   location, with the message in `StatName`.

use std::collections::BTreeMap;
use std::io::Read;

use serde::Serialize;

use super::csvread::{field, Table};
use crate::error::Result;

const LOCATION_COLUMNS: &[&str] = &[
    "Location",
    "LocationId",
    "LocationType",
    "LocationSubType",
    "Count",
    "Size",
    "Status",
    "ErrorWarning",
    "Query",
];

const STATISTICS_COLUMNS: &[&str] = &["Location", "LocationSubType", "StatType", "StatName"];

/// One row of `Locations-*.csv`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationRow {
    pub location: String,
    pub location_id: Option<String>,
    pub location_type: Option<String>,
    pub sub_type: Option<String>,
    /// Hits; `None` when the field is empty or not a whole number.
    pub count: Option<u64>,
    pub size: Option<u64>,
    pub status: Option<String>,
    pub error_warning: Option<String>,
}

impl LocationRow {
    /// The status of a location that was searched: `Succeeded`, the only
    /// status seen beside `Failed` (Observed).
    pub fn succeeded(&self) -> bool {
        self.status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("Succeeded"))
    }

    pub fn failed(&self) -> bool {
        self.status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("Failed"))
    }
}

/// What `Locations-*.csv` holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Locations {
    pub rows: Vec<LocationRow>,
    /// The first row's `Query`.
    pub query: Option<String>,
    /// Whether a later row gives another `Query` than the first.
    pub mixed_queries: bool,
    pub missing_columns: Vec<&'static str>,
    /// Rows whose `Count` or `Size` was not a whole number.
    pub unreadable_counts: usize,
    /// Rows with no `Location` or no `Status`, which cannot be shown to
    /// be searched in full.
    pub unusable_rows: usize,
}

/// A whole number such as `1024` or `1,024`.
fn number(text: Option<String>, unreadable: &mut bool) -> Option<u64> {
    let text = text?;
    match text.replace(',', "").parse() {
        Ok(value) => Some(value),
        Err(_) => {
            *unreadable = true;
            None
        }
    }
}

pub fn read_locations(input: impl Read, limit: u64) -> Result<Locations> {
    let mut table = Table::new(input, "Locations", limit)?;
    let (index, missing_columns) = table.index(LOCATION_COLUMNS);
    let mut locations = Locations {
        missing_columns,
        ..Locations::default()
    };
    while let Some(row) = table.next_row()? {
        let Some(location) = field(&row, index[0]) else {
            locations.unusable_rows += 1;
            continue;
        };
        if field(&row, index[6]).is_none() {
            locations.unusable_rows += 1;
        }
        match (&locations.query, field(&row, index[8])) {
            (None, query) => locations.query = query,
            (Some(first), Some(query)) if *first != query => locations.mixed_queries = true,
            _ => {}
        }
        let mut unreadable = false;
        let count = number(field(&row, index[4]), &mut unreadable);
        let size = number(field(&row, index[5]), &mut unreadable);
        if unreadable {
            locations.unreadable_counts += 1;
        }
        locations.rows.push(LocationRow {
            location,
            location_id: field(&row, index[1]),
            location_type: field(&row, index[2]),
            sub_type: field(&row, index[3]),
            count,
            size,
            status: field(&row, index[6]),
            error_warning: field(&row, index[7]),
        });
    }
    Ok(locations)
}

/// A location that was not searched in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedLocation {
    pub location: String,
    pub sub_type: Option<String>,
    /// `StatName` of a Statistics error, else `ErrorWarning` of the
    /// Locations row; `None` when neither has text.
    #[serde(rename = "failureMessage")]
    pub message: Option<String>,
    /// Where the failure was read: `locations`, `statistics` or both.
    pub sources: Vec<&'static str>,
}

/// The `StatType: Error` rows of `Statistics-*.csv`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatisticsErrors {
    pub errors: Vec<FailedLocation>,
    pub missing_columns: Vec<&'static str>,
    /// Rows with no `StatType`, or an error with no `Location`.
    pub unusable_rows: usize,
}

pub fn read_statistics_errors(input: impl Read, limit: u64) -> Result<StatisticsErrors> {
    let mut table = Table::new(input, "Statistics", limit)?;
    let (index, missing_columns) = table.index(STATISTICS_COLUMNS);
    let mut read = StatisticsErrors {
        missing_columns,
        ..StatisticsErrors::default()
    };
    while let Some(row) = table.next_row()? {
        let Some(kind) = field(&row, index[2]) else {
            read.unusable_rows += 1;
            continue;
        };
        if !kind.eq_ignore_ascii_case("Error") {
            continue;
        }
        let Some(location) = field(&row, index[0]) else {
            read.unusable_rows += 1;
            continue;
        };
        read.errors.push(FailedLocation {
            location,
            sub_type: field(&row, index[1]),
            message: field(&row, index[3]),
            sources: vec!["statistics"],
        });
    }
    Ok(read)
}

/// The union of `Status: Failed` locations and Statistics errors, keyed by
/// location and subtype, in the order first seen: Locations rows first.
pub fn failed_locations(
    locations: Option<&Locations>,
    statistics: Option<&[FailedLocation]>,
) -> Vec<FailedLocation> {
    let mut failed: Vec<FailedLocation> = Vec::new();
    let mut at: BTreeMap<(String, Option<String>), usize> = BTreeMap::new();
    for row in locations
        .into_iter()
        .flat_map(|l| &l.rows)
        .filter(|row| row.failed())
    {
        let key = (row.location.clone(), row.sub_type.clone());
        if at.contains_key(&key) {
            continue;
        }
        at.insert(key, failed.len());
        failed.push(FailedLocation {
            location: row.location.clone(),
            sub_type: row.sub_type.clone(),
            message: row.error_warning.clone(),
            sources: vec!["locations"],
        });
    }
    for error in statistics.into_iter().flatten() {
        let key = (error.location.clone(), error.sub_type.clone());
        match at.get(&key) {
            Some(&index) => {
                let entry = &mut failed[index];
                if !entry.sources.contains(&"statistics") {
                    entry.sources.push("statistics");
                }
                if error.message.is_some() {
                    entry.message = error.message.clone();
                }
            }
            None => {
                at.insert(key, failed.len());
                failed.push(error.clone());
            }
        }
    }
    failed
}

/// What several estimates of one query show for a location.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Coverage {
    /// A run records a failure for it, and no run shows it searched in
    /// full.
    Failed,
    /// No run records a failure for it and none shows it searched in
    /// full: it is in no run, or only in runs whose files cannot show a
    /// location searched in full.
    NotEstablished,
    /// At least one run shows it searched in full. For the entry of a
    /// failure that names no subtype, a run shows that only beside what
    /// the other runs name (`BySubType::whole_location_runs`).
    SearchedInFull,
}

impl Coverage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::NotEstablished => "notEstablished",
            Self::SearchedInFull => "searchedInFull",
        }
    }
}

/// One location across the runs given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationCoverage {
    pub location: String,
    pub sub_type: Option<String>,
    pub coverage: Coverage,
    /// Runs with a row for it whose status is `Succeeded`, no Statistics
    /// error for it, and both files read in full; for the entry of a
    /// failure that names no subtype, also the runs of
    /// `BySubType::whole_location_runs`.
    pub runs_searched_in_full: usize,
    /// Runs that record a failure for it, in either file.
    pub runs_failed: usize,
    /// The runs given.
    pub runs: usize,
    /// The message of the last run that failed and gave one.
    #[serde(rename = "failureMessage")]
    pub message: Option<String>,
}

/// One estimate's evidence, for `coverage`.
#[derive(Debug, Clone, Copy)]
pub struct RunEvidence<'a> {
    pub locations: Option<&'a Locations>,
    pub errors: Option<&'a [FailedLocation]>,
    /// Whether a row without a failure shows its location searched in
    /// full: the run's collection check could be made (both files read,
    /// with the columns it needs and no row it cannot read).
    pub checked: bool,
}

/// Each location of `runs`, keyed by location and subtype without regard
/// to case, with what the runs together show for it. Absence from a run's
/// failures is not evidence: a location is searched in full only where a
/// checked run has a row for it with the status `Succeeded`, the one
/// status seen on a location that did not fail (Observed); any other
/// status shows nothing. A failure that names no subtype counts against
/// every subtype of its location in that run, and a row with no subtype
/// is not searched in full when any subtype of its location failed. Such a
/// failure has an entry with no subtype, while the rows of the files read
/// in field use all had one (Observed, `docs/api-notes.md`), so no row of
/// a rerun is that entry's; `whole_location_runs` says which runs show it
/// searched in full, and there a run's credit depends on what the other
/// runs name. The order of the runs does not matter, except
/// for which spelling and which failure message are kept. Sorted by
/// coverage (failed first), then location and subtype.
pub fn coverage(runs: &[RunEvidence<'_>]) -> Vec<LocationCoverage> {
    type Key = (String, Option<String>);
    let key_of = |location: &str, sub_type: Option<&str>| -> Key {
        (location.to_lowercase(), sub_type.map(str::to_lowercase))
    };
    let mut found: BTreeMap<Key, LocationCoverage> = BTreeMap::new();
    let total = runs.len();
    let entry = |location: &str, sub_type: Option<&str>| LocationCoverage {
        location: location.to_owned(),
        sub_type: sub_type.map(str::to_owned),
        coverage: Coverage::NotEstablished,
        runs_searched_in_full: 0,
        runs_failed: 0,
        runs: total,
        message: None,
    };
    let mut by_sub_type = BySubType::default();
    for run in runs {
        let mut failed_here: std::collections::BTreeSet<Key> = Default::default();
        // Locations with a failure that names no subtype, and with any.
        let mut failed_whole: std::collections::BTreeSet<String> = Default::default();
        let mut failed_any: std::collections::BTreeSet<String> = Default::default();
        for failure in failed_locations(run.locations, run.errors) {
            let key = key_of(&failure.location, failure.sub_type.as_deref());
            let at = found
                .entry(key.clone())
                .or_insert_with(|| entry(&failure.location, failure.sub_type.as_deref()));
            // Two failures of one run that differ only in case are one.
            if failed_here.insert(key.clone()) {
                at.runs_failed += 1;
            }
            if failure.message.is_some() {
                at.message = failure.message;
            }
            failed_any.insert(key.0.clone());
            by_sub_type.failure(&key);
            if key.1.is_none() {
                failed_whole.insert(key.0);
            }
        }
        let mut full_here: std::collections::BTreeSet<Key> = Default::default();
        let mut listed = Listed::default();
        for row in run.locations.into_iter().flat_map(|l| &l.rows) {
            let key = key_of(&row.location, row.sub_type.as_deref());
            let part: Part = (
                key.1.clone(),
                row.location_id.as_deref().map(str::to_lowercase),
            );
            by_sub_type.row(&key.0, &part, failed_whole.contains(&key.0));
            if run.checked && !failed_any.contains(&key.0) {
                listed.row(&key.0, part, row.succeeded());
            }
            let at = found
                .entry(key.clone())
                .or_insert_with(|| entry(&row.location, row.sub_type.as_deref()));
            let full = run.checked
                && row.succeeded()
                && !failed_here.contains(&key)
                && !failed_whole.contains(&key.0)
                && !(key.1.is_none() && failed_any.contains(&key.0));
            // A location listed twice in one run counts once.
            if full && full_here.insert(key) {
                at.runs_searched_in_full += 1;
            }
        }
        by_sub_type.runs.push(listed);
    }
    for (key, location) in &mut found {
        if key.1.is_none() && location.runs_failed > 0 {
            location.runs_searched_in_full += by_sub_type.whole_location_runs(&key.0);
        }
    }
    let mut all: Vec<LocationCoverage> = found
        .into_values()
        .map(|mut location| {
            location.coverage = if location.runs_searched_in_full > 0 {
                Coverage::SearchedInFull
            } else if location.runs_failed > 0 {
                Coverage::Failed
            } else {
                Coverage::NotEstablished
            };
            location
        })
        .collect();
    sort_coverage(&mut all);
    all
}

/// One row of a location: its subtype and its `LocationId`, in lower
/// case. One address can have several rows of one subtype with different
/// ids (Observed, `docs/api-notes.md`).
type Part = (Option<String>, Option<String>);

/// One checked run's rows for the locations it records no failure for:
/// each location's parts, and whether every row had the status
/// `Succeeded`.
#[derive(Default)]
struct Listed(BTreeMap<String, (std::collections::BTreeSet<Part>, bool)>);

impl Listed {
    fn row(&mut self, location: &str, part: Part, succeeded: bool) {
        let at = self
            .0
            .entry(location.to_owned())
            .or_insert_with(|| (Default::default(), true));
        at.0.insert(part);
        at.1 &= succeeded;
    }
}

/// What the runs say of each location by subtype, for the entry that a
/// failure naming no subtype leaves.
#[derive(Default)]
struct BySubType {
    /// Every row with a subtype that any run lists for a location.
    rows: BTreeMap<String, std::collections::BTreeSet<Part>>,
    /// Every subtype that a failure of any run names for a location.
    failed: BTreeMap<String, std::collections::BTreeSet<String>>,
    /// The locations that a run lists by subtype while it records a
    /// failure naming no subtype for them: what failed is then known by
    /// its rows.
    listed_when_failed: std::collections::BTreeSet<String>,
    /// The locations that such a run lists in a row with no subtype: that
    /// row says nothing of what the location is made of.
    plain_when_failed: std::collections::BTreeSet<String>,
    runs: Vec<Listed>,
}

impl BySubType {
    fn failure(&mut self, key: &(String, Option<String>)) {
        if let Some(sub_type) = &key.1 {
            self.failed
                .entry(key.0.clone())
                .or_default()
                .insert(sub_type.clone());
        }
    }

    fn row(&mut self, location: &str, part: &Part, failed_whole: bool) {
        if failed_whole {
            let seen = match part.0 {
                Some(_) => &mut self.listed_when_failed,
                None => &mut self.plain_when_failed,
            };
            seen.insert(location.to_owned());
        }
        if part.0.is_some() {
            self.rows
                .entry(location.to_owned())
                .or_default()
                .insert(part.clone());
        }
    }

    /// The runs that show the whole of `location` searched in full without
    /// a row for the location itself: a checked run that records no
    /// failure for the location, lists it by subtype only, every row
    /// `Succeeded`, and has every row (subtype and `LocationId`) that any
    /// run lists for it and a row of every subtype that a failure names.
    /// A run cannot say which rows a location has, so those named across
    /// all the runs stand for them (Assumption): a run that lists fewer
    /// shows nothing, and a further run that names one more takes away
    /// what an earlier run showed. Where no run that failed the location
    /// lists a row with a subtype for it, or one lists a row without,
    /// nothing says what failed, and no run counts. A
    /// run with a row that has no subtype is left to that row.
    fn whole_location_runs(&self, location: &str) -> usize {
        if !self.listed_when_failed.contains(location) || self.plain_when_failed.contains(location)
        {
            return 0;
        }
        let rows = self.rows.get(location);
        let failed = self.failed.get(location);
        self.runs
            .iter()
            .filter_map(|run| run.0.get(location))
            .filter(|(parts, all_succeeded)| {
                *all_succeeded
                    && parts.iter().all(|part| part.0.is_some())
                    && rows.is_none_or(|rows| rows.is_subset(parts))
                    && failed.is_none_or(|failed| {
                        failed.iter().all(|sub_type| {
                            parts.iter().any(|part| part.0.as_ref() == Some(sub_type))
                        })
                    })
            })
            .count()
    }
}

/// Sorts by coverage (failed first), then location and subtype.
pub fn sort_coverage(all: &mut [LocationCoverage]) {
    all.sort_by(|a, b| {
        (a.coverage, &a.location, &a.sub_type).cmp(&(b.coverage, &b.location, &b.sub_type))
    });
}

/// Whether every location was searched (`docs/SPEC.md` section 3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collection {
    /// The evidence was read and no location failed.
    Complete,
    /// At least one location failed.
    Incomplete { failed: usize },
    /// The evidence was not read, or a file it needs is missing.
    Unchecked,
}

impl Collection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Incomplete { .. } => "incomplete",
            Self::Unchecked => "unchecked",
        }
    }
}

/// Sorts locations by hits, most first; ties by location, then subtype.
pub fn by_hits(rows: &mut [LocationRow]) {
    rows.sort_by(|a, b| {
        b.count
            .unwrap_or(0)
            .cmp(&a.count.unwrap_or(0))
            .then_with(|| a.location.cmp(&b.location))
            .then_with(|| a.sub_type.cmp(&b.sub_type))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCATIONS: &str = "\u{feff}DataSourceName,DataSourceType,Location,LocationId,LocationType,LocationSubType,Count,Size,Status,ErrorWarning,Query\n\
        Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,\"2,048\",Succeeded,,\"\"\"orders-api\"\"\"\n\
        Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,ArchiveMailBox,0,0,Succeeded,,\"\"\"orders-api\"\"\"\n\
        Exchange,Mailbox,sam@contoso.example,id-2,Mailbox,PrimaryMailBox,,,Failed,Search timed out,\"\"\"orders-api\"\"\"\n\
        Exchange,Mailbox,lee@contoso.example,id-3,Mailbox,PrimaryMailBox,x,1,Succeeded,,\n";

    const STATISTICS: &str = "\u{feff}DataSourceName,DataSourceType,Location,LocationType,LocationSubType,StatType,StatName,OriginalStatName,Value\n\
        Exchange,Mailbox,sam@contoso.example,Mailbox,PrimaryMailBox,Error,OperationCanceledException,x,0\n\
        Exchange,Mailbox,kim@contoso.example,Mailbox,SystemMailbox,Error,OperationCanceledException,x,0\n\
        Exchange,Mailbox,alex@contoso.example,Mailbox,PrimaryMailBox,Hits,Count,x,12\n";

    #[test]
    fn locations_are_read_with_counts_and_the_first_query() {
        let locations = read_locations(LOCATIONS.as_bytes(), 1 << 20).unwrap();
        assert_eq!(locations.rows.len(), 4);
        assert_eq!(locations.rows[0].count, Some(12));
        assert_eq!(locations.rows[0].size, Some(2048));
        assert_eq!(locations.rows[2].count, None);
        assert!(locations.rows[2].failed());
        assert_eq!(locations.query.as_deref(), Some("\"orders-api\""));
        assert_eq!(locations.unreadable_counts, 1);
        assert!(locations.missing_columns.is_empty());
    }

    #[test]
    fn a_row_of_empty_fields_is_unusable() {
        let text = format!("{}\n,,,,,,,,,,\n", LOCATIONS.lines().next().unwrap());
        assert_eq!(
            read_locations(text.as_bytes(), 1 << 20)
                .unwrap()
                .unusable_rows,
            1
        );
        let text = format!("{}\n,,,,,,,,\n", STATISTICS.lines().next().unwrap());
        assert_eq!(
            read_statistics_errors(text.as_bytes(), 1 << 20)
                .unwrap()
                .unusable_rows,
            1
        );
    }

    #[test]
    fn a_missing_column_is_named() {
        let locations = read_locations("Location,Count\na,1\n".as_bytes(), 1 << 20).unwrap();
        assert!(locations.missing_columns.contains(&"Status"));
        assert!(!locations.missing_columns.contains(&"Count"));
        assert_eq!(locations.rows[0].count, Some(1));
    }

    #[test]
    fn failures_are_the_union_of_both_files() {
        let locations = read_locations(LOCATIONS.as_bytes(), 1 << 20).unwrap();
        let read = read_statistics_errors(STATISTICS.as_bytes(), 1 << 20).unwrap();
        assert!(read.missing_columns.is_empty());
        let errors = read.errors;
        assert_eq!(errors.len(), 2);
        let failed = failed_locations(Some(&locations), Some(&errors));
        assert_eq!(failed.len(), 2, "{failed:?}");
        assert_eq!(failed[0].location, "sam@contoso.example");
        assert_eq!(failed[0].sources, vec!["locations", "statistics"]);
        assert_eq!(
            failed[0].message.as_deref(),
            Some("OperationCanceledException")
        );
        assert_eq!(failed[1].location, "kim@contoso.example");
        assert_eq!(failed[1].sub_type.as_deref(), Some("SystemMailbox"));
        assert_eq!(failed_locations(Some(&locations), None).len(), 1);
        assert_eq!(failed_locations(None, Some(&errors)).len(), 2);
    }

    #[test]
    fn coverage_needs_a_row_that_did_not_fail_in_a_checked_run() {
        let row = |location: &str, status: Option<&str>| LocationRow {
            location: location.into(),
            location_id: None,
            location_type: None,
            sub_type: Some("PrimaryMailBox".into()),
            count: Some(0),
            size: Some(0),
            status: status.map(str::to_owned),
            error_warning: None,
        };
        let first = Locations {
            rows: vec![
                row("alex@contoso.example", Some("Failed")),
                row("blake@contoso.example", Some("Failed")),
                row("casey@contoso.example", Some("Succeeded")),
                row("drew@contoso.example", None),
            ],
            ..Locations::default()
        };
        let second = Locations {
            rows: vec![
                row("alex@contoso.example", Some("Succeeded")),
                row("blake@contoso.example", Some("Succeeded")),
                row("casey@contoso.example", Some("Succeeded")),
            ],
            ..Locations::default()
        };
        // The second run's Statistics file has an error for blake.
        let errors = [FailedLocation {
            location: "blake@contoso.example".into(),
            sub_type: Some("PrimaryMailBox".into()),
            message: Some("OperationCanceledException".into()),
            sources: vec!["statistics"],
        }];
        let runs = [
            RunEvidence {
                locations: Some(&first),
                errors: Some(&[]),
                checked: true,
            },
            RunEvidence {
                locations: Some(&second),
                errors: Some(&errors),
                checked: true,
            },
        ];
        let found = coverage(&runs);
        let of = |location: &str| found.iter().find(|l| l.location == location).unwrap();
        assert_eq!(
            of("alex@contoso.example").coverage,
            Coverage::SearchedInFull
        );
        assert_eq!(of("alex@contoso.example").runs_failed, 1);
        assert_eq!(of("blake@contoso.example").coverage, Coverage::Failed);
        assert_eq!(of("blake@contoso.example").runs_failed, 2);
        assert_eq!(
            of("blake@contoso.example").message.as_deref(),
            Some("OperationCanceledException")
        );
        assert_eq!(of("casey@contoso.example").runs_searched_in_full, 2);
        assert_eq!(
            of("drew@contoso.example").coverage,
            Coverage::NotEstablished
        );
        assert_eq!(found[0].location, "blake@contoso.example");
        // A run whose files could not be checked shows nothing searched in
        // full, in either order.
        let unchecked = [
            RunEvidence {
                locations: Some(&second),
                errors: None,
                checked: false,
            },
            RunEvidence {
                locations: Some(&first),
                errors: Some(&[]),
                checked: true,
            },
        ];
        let found = coverage(&unchecked);
        let of = |location: &str| found.iter().find(|l| l.location == location).unwrap();
        assert_eq!(of("alex@contoso.example").coverage, Coverage::Failed);
        assert_eq!(of("casey@contoso.example").runs_searched_in_full, 1);
    }

    #[test]
    fn coverage_joins_by_case_and_a_failure_without_a_subtype_covers_the_location() {
        let row = |location: &str, sub_type: &str, status: &str| LocationRow {
            location: location.into(),
            location_id: None,
            location_type: None,
            sub_type: Some(sub_type.into()),
            count: Some(0),
            size: Some(0),
            status: Some(status.into()),
            error_warning: None,
        };
        // Alex succeeds twice in one run, in two spellings; Blake has a
        // row that succeeded and a Statistics error with no subtype;
        // Casey has one row that failed and one that did not.
        let locations = Locations {
            rows: vec![
                row("alex@contoso.example", "PrimaryMailBox", "Succeeded"),
                row("Alex@Contoso.Example", "primarymailbox", "Succeeded"),
                row("blake@contoso.example", "PrimaryMailBox", "Succeeded"),
                row("casey@contoso.example", "PrimaryMailBox", "Failed"),
                row("casey@contoso.example", "PrimaryMailBox", "Succeeded"),
                // A status that is neither: it shows nothing.
                row("drew@contoso.example", "PrimaryMailBox", "Partial"),
            ],
            ..Locations::default()
        };
        let errors = [
            FailedLocation {
                location: "Blake@contoso.example".into(),
                sub_type: None,
                message: None,
                sources: vec!["statistics"],
            },
            FailedLocation {
                location: "ALEX@contoso.example".into(),
                sub_type: Some("ArchiveMailBox".into()),
                message: None,
                sources: vec!["statistics"],
            },
        ];
        let found = coverage(&[RunEvidence {
            locations: Some(&locations),
            errors: Some(&errors),
            checked: true,
        }]);
        let of = |location: &str, sub_type: Option<&str>| {
            found
                .iter()
                .find(|l| {
                    l.location.eq_ignore_ascii_case(location)
                        && l.sub_type.as_deref().map(str::to_lowercase)
                            == sub_type.map(str::to_lowercase)
                })
                .unwrap()
        };
        let alex = of("alex@contoso.example", Some("PrimaryMailBox"));
        assert_eq!(alex.runs_searched_in_full, 1);
        assert_eq!(alex.coverage, Coverage::SearchedInFull);
        assert_eq!(
            of("alex@contoso.example", Some("ArchiveMailBox")).coverage,
            Coverage::Failed
        );
        let blake = of("blake@contoso.example", Some("PrimaryMailBox"));
        assert_eq!(blake.coverage, Coverage::NotEstablished);
        assert_eq!(of("blake@contoso.example", None).coverage, Coverage::Failed);
        let casey = of("casey@contoso.example", Some("PrimaryMailBox"));
        assert_eq!((casey.runs_failed, casey.runs_searched_in_full), (1, 0));
        assert_eq!(
            of("drew@contoso.example", Some("PrimaryMailBox")).coverage,
            Coverage::NotEstablished
        );
        assert_eq!(found.len(), 6);
    }

    #[test]
    fn a_failure_without_a_subtype_is_cleared_only_by_a_run_that_lists_every_subtype() {
        let row = |sub_type: Option<&str>, status: &str| LocationRow {
            location: "alex@contoso.example".into(),
            location_id: None,
            location_type: None,
            sub_type: sub_type.map(str::to_owned),
            count: Some(0),
            size: Some(0),
            status: Some(status.into()),
            error_warning: None,
        };
        let rows = |rows: Vec<LocationRow>| Locations {
            rows,
            ..Locations::default()
        };
        let whole = [FailedLocation {
            location: "Alex@contoso.example".into(),
            sub_type: None,
            message: None,
            sources: vec!["statistics"],
        }];
        let archive = [FailedLocation {
            location: "alex@contoso.example".into(),
            sub_type: Some("ArchiveMailBox".into()),
            message: None,
            sources: vec!["statistics"],
        }];
        let failed = rows(vec![row(Some("PrimaryMailBox"), "Succeeded")]);
        let both = rows(vec![
            row(Some("primarymailbox"), "Succeeded"),
            row(Some("ArchiveMailBox"), "Succeeded"),
        ]);
        let primary = rows(vec![row(Some("PrimaryMailBox"), "Succeeded")]);
        let one_pending = rows(vec![
            row(Some("PrimaryMailBox"), "Succeeded"),
            row(Some("ArchiveMailBox"), "Pending"),
        ]);
        let first = RunEvidence {
            locations: Some(&failed),
            errors: Some(&whole),
            checked: true,
        };
        let clean = |locations| RunEvidence {
            locations: Some(locations),
            errors: Some(&[]),
            checked: true,
        };
        let whole_entry = |runs: &[RunEvidence<'_>]| {
            let found = coverage(runs);
            let entry = found.iter().find(|l| l.sub_type.is_none()).unwrap();
            (entry.coverage, entry.runs_searched_in_full)
        };
        // The archive is named only by the run that lists both subtypes:
        // that run covers the whole mailbox, in either order of the runs.
        assert_eq!(
            whole_entry(&[first, clean(&both)]),
            (Coverage::SearchedInFull, 1)
        );
        assert_eq!(
            whole_entry(&[clean(&both), first]),
            (Coverage::SearchedInFull, 1)
        );
        // The failing run's own rows never count, and a run that lists the
        // one subtype the runs name does.
        assert_eq!(whole_entry(&[first]), (Coverage::Failed, 0));
        assert_eq!(
            whole_entry(&[first, clean(&primary)]),
            (Coverage::SearchedInFull, 1)
        );
        // A run that lists fewer subtypes than the runs name, one with a
        // row that did not succeed, one that records a failure for a
        // subtype, and one that could not be checked show nothing.
        assert_eq!(
            whole_entry(&[first, clean(&primary), clean(&one_pending)]),
            (Coverage::Failed, 0)
        );
        // Where the run that failed lists no row for the location, nothing
        // says what failed, and a rerun's own rows cannot stand for it.
        let nothing = rows(vec![]);
        let unlisted = RunEvidence {
            locations: Some(&nothing),
            errors: Some(&whole),
            checked: true,
        };
        assert_eq!(
            whole_entry(&[unlisted, clean(&both)]),
            (Coverage::Failed, 0)
        );
        // Nor where the run that failed lists the location in a row with
        // no subtype, alone or beside its rows by subtype.
        let plain_failed = rows(vec![row(None, "Failed")]);
        let failed_plain = |locations| RunEvidence {
            locations: Some(locations),
            errors: Some(&[]),
            checked: true,
        };
        assert_eq!(
            whole_entry(&[failed_plain(&plain_failed), clean(&both)]),
            (Coverage::Failed, 0)
        );
        let plain_and_primary = rows(vec![
            row(None, "Failed"),
            row(Some("PrimaryMailBox"), "Succeeded"),
        ]);
        assert_eq!(
            whole_entry(&[failed_plain(&plain_and_primary), clean(&both)]),
            (Coverage::Failed, 0)
        );
        // Two rows of one subtype with different ids are two rows: a
        // rerun that lists one of them shows nothing.
        let with_id = |id: &str| LocationRow {
            location_id: Some(id.into()),
            ..row(Some("PrimaryMailBox"), "Succeeded")
        };
        let two_ids = rows(vec![with_id("id-1"), with_id("id-2")]);
        let one_id = rows(vec![with_id("ID-1")]);
        let failed_two = RunEvidence {
            locations: Some(&two_ids),
            errors: Some(&whole),
            checked: true,
        };
        assert_eq!(
            whole_entry(&[failed_two, clean(&one_id)]),
            (Coverage::Failed, 0)
        );
        assert_eq!(
            whole_entry(&[failed_two, clean(&one_id), clean(&two_ids)]),
            (Coverage::SearchedInFull, 1)
        );
        // Two rows of one subtype must both succeed, and so must a row
        // with no subtype beside them.
        let one_of_two = rows(vec![
            row(Some("PrimaryMailBox"), "Succeeded"),
            row(Some("PrimaryMailBox"), "Pending"),
        ]);
        assert_eq!(
            whole_entry(&[first, clean(&one_of_two)]),
            (Coverage::Failed, 0)
        );
        let plain_pending = rows(vec![
            row(None, "Pending"),
            row(Some("PrimaryMailBox"), "Succeeded"),
        ]);
        assert_eq!(
            whole_entry(&[first, clean(&plain_pending)]),
            (Coverage::Failed, 0)
        );
        // A clean run that does not list the location shows nothing.
        let other = rows(vec![LocationRow {
            location: "blake@contoso.example".into(),
            ..row(Some("PrimaryMailBox"), "Succeeded")
        }]);
        let found = coverage(&[first, clean(&other)]);
        let alex = found
            .iter()
            .find(|l| {
                l.sub_type.is_none() && l.location.eq_ignore_ascii_case("alex@contoso.example")
            })
            .unwrap();
        assert_eq!(alex.coverage, Coverage::Failed);
        // An entry with no subtype that no run failed is left as it was:
        // the rule is for the entry a failure leaves.
        assert_eq!(
            whole_entry(&[clean(&plain_pending), clean(&primary)]),
            (Coverage::NotEstablished, 0)
        );
        // A subtype named only by a failure, in no row, counts among the
        // subtypes a run must list.
        let archive_only_failed = RunEvidence {
            locations: Some(&primary),
            errors: Some(&archive),
            checked: true,
        };
        assert_eq!(
            whole_entry(&[first, archive_only_failed, clean(&primary)]),
            (Coverage::Failed, 0)
        );
        let failed_archive = RunEvidence {
            locations: Some(&both),
            errors: Some(&archive),
            checked: true,
        };
        assert_eq!(whole_entry(&[first, failed_archive]), (Coverage::Failed, 0));
        let unchecked = RunEvidence {
            locations: Some(&both),
            errors: Some(&[]),
            checked: false,
        };
        assert_eq!(whole_entry(&[first, unchecked]), (Coverage::Failed, 0));
        // A row with no subtype answers for itself, and is counted once.
        let plain = rows(vec![
            row(None, "Succeeded"),
            row(Some("PrimaryMailBox"), "Succeeded"),
        ]);
        assert_eq!(
            whole_entry(&[first, clean(&plain)]),
            (Coverage::SearchedInFull, 1)
        );
    }

    #[test]
    fn locations_sort_by_hits_then_name_then_subtype() {
        let mut rows = read_locations(LOCATIONS.as_bytes(), 1 << 20).unwrap().rows;
        by_hits(&mut rows);
        let order: Vec<(&str, Option<&str>)> = rows
            .iter()
            .map(|row| (row.location.as_str(), row.sub_type.as_deref()))
            .collect();
        assert_eq!(
            order,
            [
                ("alex@contoso.example", Some("PrimaryMailBox")),
                ("alex@contoso.example", Some("ArchiveMailBox")),
                ("lee@contoso.example", Some("PrimaryMailBox")),
                ("sam@contoso.example", Some("PrimaryMailBox")),
            ]
        );
    }
}

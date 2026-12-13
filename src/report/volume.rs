//! The volume warning of `estimate`: `volume` in `config.json`
//! (`docs/SPEC.md` section 6.9).
//!
//! An estimate whose counts pass a limit is reported, on stderr and as
//! `volume` in the result, so that a person decides before a report or an
//! export collects it. The defaults, and their evidence:
//!
//! - `warn_hits`, 5,000 estimated items: the working threshold that a team
//!   running subject access requests reported on issue #15 (Assumption for
//!   other tenants).
//! - `warn_hits_per_location`, 1,000 hits in one location: one mailbox
//!   holding that many hits usually means the query matches a person's
//!   own name or address (Assumption).
//! - `warn_location_share`, 50 percent, and `warn_location_share_min_hits`,
//!   100: one location holding more than half of the hits of two or more
//!   locations, once they total at least 100, is warned about whatever its
//!   count. In field use `warn_hits_per_location` fired for a requester's
//!   own mailbox searched by their name and for busy shared mailboxes
//!   (Observed, #15); a fixed count misses the same pattern in a modest
//!   search. Both numbers are Assumptions. On a search over named
//!   sources the hits are summed by source first, one source alone is
//!   not checked (`ShareOver`, #132), and the largest must also pass
//!   halfway between an even split and every hit, since each person in a
//!   chat holds a copy of it (Observed in field use; the halfway point is
//!   an Assumption).
//! - `max_export_size`, 10 GiB of `indexedItemsSize`: the size threshold
//!   of the same report. An export held items on the order of gigabytes
//!   for a few thousand items (Observed), and, with Teams context on,
//!   between four and about fifty times the estimated count (Observed, two
//!   runs), so an export can be several times larger than this size.
//! - `export_items_per_estimated_item`, 10: `export create` downloads its
//!   items parts only when the export's report lists at most this many
//!   items per item the latest estimate counted. With Teams context on,
//!   one export held about four times the estimated count and another
//!   about fifty-two times (Observed, two runs); ten lets the first through
//!   and stops the second, whose approval was given on the estimate.
//! - `size_factor_teams_context`, 4: `report` and `export create` multiply
//!   the estimate's size by this before comparing it with
//!   `max_export_size` when Teams context is on and the query can match
//!   Teams items (Assumption). Its basis is
//!   field use: one export with Teams context on held about four times its
//!   estimated item count (Observed, two runs: the other held about
//!   fifty-two times), a count ratio used as a size factor. `estimate` does not
//!   know the export settings and compares the size unscaled. The tool
//!   never asks for cloud attachments (`additionalOptions` holds only
//!   `teamsAndYammerConversations` and `includeReport`), so no factor for
//!   them exists; exports with cloud attachments on came out 1.2 to 2.5
//!   times their estimated size in field use (Observed by a user, #15).

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::estimate::Locations;
use crate::error::{PurviewError, Result};

pub const DEFAULT_WARN_HITS: u64 = 5_000;
pub const DEFAULT_WARN_HITS_PER_LOCATION: u64 = 1_000;
pub const DEFAULT_WARN_LOCATION_SHARE: u64 = 50;
pub const DEFAULT_WARN_LOCATION_SHARE_MIN_HITS: u64 = 100;
pub const DEFAULT_MAX_EXPORT_SIZE: u64 = 10 << 30;
pub const DEFAULT_EXPORT_ITEMS_PER_ESTIMATED_ITEM: u64 = 10;
/// In thousandths: 4.
pub const DEFAULT_SIZE_FACTOR_TEAMS_CONTEXT: u64 = 4_000;
/// The values a size factor may take, in thousandths: 1 to 100.
const FACTOR_RANGE: std::ops::RangeInclusive<u64> = 1_000..=100_000;

/// The limits, from `config.json`'s `volume`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeLimits {
    pub warn_hits: u64,
    pub warn_hits_per_location: u64,
    /// A percentage, 1 to 100: one location with more than this share of
    /// the hits is warned about.
    pub warn_location_share: u64,
    /// The hits the locations must total, at least, for the share to be
    /// checked.
    pub warn_location_share_min_hits: u64,
    pub max_export_size: u64,
    pub export_items_per_estimated_item: u64,
    /// What the estimate's size is multiplied by, with Teams context on and
    /// a query that can match Teams items,
    /// before `report` and `export create` compare it with
    /// `max_export_size`; in thousandths, so that the limits stay `Eq`.
    pub size_factor_teams_context: u64,
}

impl Default for VolumeLimits {
    fn default() -> Self {
        Self {
            warn_hits: DEFAULT_WARN_HITS,
            warn_hits_per_location: DEFAULT_WARN_HITS_PER_LOCATION,
            warn_location_share: DEFAULT_WARN_LOCATION_SHARE,
            warn_location_share_min_hits: DEFAULT_WARN_LOCATION_SHARE_MIN_HITS,
            max_export_size: DEFAULT_MAX_EXPORT_SIZE,
            export_items_per_estimated_item: DEFAULT_EXPORT_ITEMS_PER_ESTIMATED_ITEM,
            size_factor_teams_context: DEFAULT_SIZE_FACTOR_TEAMS_CONTEXT,
        }
    }
}

impl VolumeLimits {
    /// Reads `volume`. A missing or `null` object or key keeps the
    /// default; any other value of the wrong type is an error, which names
    /// the key and never repeats the value.
    pub fn from_config(extra: &BTreeMap<String, Value>) -> Result<Self> {
        Self::read(extra, VolumeUse::All)
    }

    /// Reads the keys `used` needs, under the rules of `from_config`; the
    /// others keep their defaults and are not checked.
    pub fn read(extra: &BTreeMap<String, Value>, used: VolumeUse) -> Result<Self> {
        if used == VolumeUse::None {
            return Ok(Self::default());
        }
        let volume = match extra.get("volume") {
            None | Some(Value::Null) => return Ok(Self::default()),
            Some(Value::Object(volume)) => volume,
            Some(_) => {
                return Err(PurviewError::message(
                    "config.json: volume must be an object",
                ))
            }
        };
        let get = |key: &str| volume.get(key).filter(|value| !value.is_null());
        let count = |key: &str, default: u64| -> Result<u64> {
            match get(key) {
                None => Ok(default),
                Some(value) => value.as_u64().filter(|count| *count > 0).ok_or_else(|| {
                    PurviewError::message(format!(
                        "config.json: volume.{key} must be a positive whole number"
                    ))
                }),
            }
        };
        let max_export_size = match get("max_export_size") {
            None => DEFAULT_MAX_EXPORT_SIZE,
            Some(value) => value
                .as_str()
                .and_then(crate::download::parse_size)
                .ok_or_else(|| {
                    PurviewError::message(
                        "config.json: volume.max_export_size must be a size such as 10GiB",
                    )
                })?,
        };
        // A factor is a number from 1 to 100 with at most three decimal
        // places, kept in thousandths. A finer value is refused rather than
        // rounded, so that rounding cannot let a size pass the limit.
        let factor = |key: &str, default: u64| -> Result<u64> {
            match get(key) {
                None => Ok(default),
                Some(value) => value
                    .as_number()
                    .and_then(thousandths)
                    .filter(|factor| FACTOR_RANGE.contains(factor))
                    .ok_or_else(|| {
                        PurviewError::message(format!(
                            "config.json: volume.{key} must be a number from 1 to 100 with at \
                             most three decimal places"
                        ))
                    }),
            }
        };
        match used {
            VolumeUse::ExportSize => {
                return Ok(Self {
                    max_export_size,
                    size_factor_teams_context: factor(
                        "size_factor_teams_context",
                        DEFAULT_SIZE_FACTOR_TEAMS_CONTEXT,
                    )?,
                    ..Self::default()
                })
            }
            VolumeUse::Export => {
                return Ok(Self {
                    max_export_size,
                    size_factor_teams_context: factor(
                        "size_factor_teams_context",
                        DEFAULT_SIZE_FACTOR_TEAMS_CONTEXT,
                    )?,
                    export_items_per_estimated_item: count(
                        "export_items_per_estimated_item",
                        DEFAULT_EXPORT_ITEMS_PER_ESTIMATED_ITEM,
                    )?,
                    ..Self::default()
                })
            }
            VolumeUse::None | VolumeUse::All => {}
        }
        Ok(Self {
            warn_hits: count("warn_hits", DEFAULT_WARN_HITS)?,
            warn_hits_per_location: count(
                "warn_hits_per_location",
                DEFAULT_WARN_HITS_PER_LOCATION,
            )?,
            warn_location_share: match count("warn_location_share", DEFAULT_WARN_LOCATION_SHARE)? {
                share if share <= 100 => share,
                _ => {
                    return Err(PurviewError::message(
                        "config.json: volume.warn_location_share must be a whole number from 1 \
                         to 100",
                    ))
                }
            },
            warn_location_share_min_hits: count(
                "warn_location_share_min_hits",
                DEFAULT_WARN_LOCATION_SHARE_MIN_HITS,
            )?,
            max_export_size,
            ..Self::default()
        })
    }
}

/// Which `volume` keys a write command reads, so that a bad value stops
/// only the commands that use it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VolumeUse {
    None,
    /// `max_export_size` and `size_factor_teams_context`: `report`, and
    /// `export create` when the ratio sets no limit.
    ExportSize,
    /// `max_export_size`, `size_factor_teams_context` and
    /// `export_items_per_estimated_item`: `export create`.
    Export,
    /// Every key `estimate` reads: all but `export_items_per_estimated_item`
    /// and `size_factor_teams_context`.
    All,
}

/// One limit that the estimate passed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Over {
    /// The key under `volume`.
    pub setting: &'static str,
    /// The estimate's value: items, the largest location's hits, or bytes.
    pub value: u64,
    pub limit: u64,
    /// For `warn_hits_per_location`, how many locations passed it.
    pub locations: Option<usize>,
    /// For `warn_location_share`, whose `value` is the share in tenths of a
    /// percent, rounded up so that it shows above the limit: the location,
    /// its hits, and the hits of every location.
    pub share: Option<Share>,
}

/// The location that holds more than `warn_location_share` of the hits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// Tenant text: it goes in `result.volume`, never in a stderr line.
    pub location: String,
    pub hits: u64,
    pub total: u64,
    /// The locations with a count; by source, the distinct labels among
    /// them.
    pub of: usize,
    /// The hits were summed by source: `location` is the label that the
    /// source's locations share.
    pub by_source: bool,
    /// Some location's hits are not known, so `total` is of the hits
    /// counted and the true share may be smaller.
    pub partial: bool,
}

/// What the share check compares (#132).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareOver {
    /// Each row of the Locations file: a search over every mailbox.
    Locations,
    /// The rows summed by their `Location` label, for a search over this
    /// many named sources, a person's OneDrive not counted apart from the
    /// person. The primary and system locations of a named mailbox carry
    /// its address, and on a search over every mailbox so do a mailbox's
    /// archive rows (Observed, `docs/api-notes.md` PR 7.1 and #132), so a
    /// mailbox's locations are one source. That every row of a site or a
    /// OneDrive carries one label is an Assumption. With one source the
    /// check is skipped: that source holds every hit.
    Sources(usize),
}

/// What the volume check found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Volume {
    pub limits: Option<VolumeLimits>,
    pub over: Vec<Over>,
    /// The keys that could not be checked in full, for want of a count.
    /// A limit can be both passed and unchecked: some locations' hits
    /// passed it, and others' could not be read.
    pub unchecked: Vec<&'static str>,
}

impl Volume {
    /// Checks the estimate's item count and size, and the hits of each
    /// row of `Locations-*.csv` when the zip was read. `all_searched` is
    /// the collection check's answer (`Collection::Complete`): without it,
    /// some location's hits are not known (a failed location, in either
    /// file, a row with no location, or a second file that was not read).
    pub fn check(
        limits: VolumeLimits,
        items: Option<u64>,
        size: Option<u64>,
        locations: Option<&Locations>,
        all_searched: bool,
    ) -> Self {
        let mut volume = Self::items(limits, items);
        volume.check_locations(locations, all_searched, ShareOver::Locations);
        volume.check_size(size);
        volume
    }

    /// `check` for a search over `sources` named sources: the share is
    /// compared by source (`ShareOver::Sources`).
    pub fn check_named(
        limits: VolumeLimits,
        counts: (Option<u64>, Option<u64>),
        locations: Option<&Locations>,
        all_searched: bool,
        sources: usize,
    ) -> Self {
        let mut volume = Self::items(limits, counts.0);
        volume.check_locations(locations, all_searched, ShareOver::Sources(sources));
        volume.check_size(counts.1);
        volume
    }

    /// The check of the estimate's item count.
    fn items(limits: VolumeLimits, items: Option<u64>) -> Self {
        let mut volume = Self {
            limits: Some(limits),
            ..Self::default()
        };
        match items {
            Some(items) if items > limits.warn_hits => volume.over.push(Over {
                setting: "warn_hits",
                value: items,
                limit: limits.warn_hits,
                locations: None,
                share: None,
            }),
            Some(_) => {}
            None => volume.unchecked.push("warn_hits"),
        }
        volume
    }

    /// The check of the estimate's size.
    fn check_size(&mut self, size: Option<u64>) {
        let limits = self.limits.unwrap_or_default();
        let volume = self;
        match size {
            Some(size) if size > limits.max_export_size => volume.over.push(Over {
                setting: "max_export_size",
                value: size,
                limit: limits.max_export_size,
                locations: None,
                share: None,
            }),
            Some(_) => {}
            None => volume.unchecked.push("max_export_size"),
        }
    }

    /// The checks of the hits per location and of the share.
    fn check_locations(
        &mut self,
        locations: Option<&Locations>,
        all_searched: bool,
        share_over: ShareOver,
    ) {
        let limits = self.limits.unwrap_or_default();
        let (over, unchecked) = (&mut self.over, &mut self.unchecked);
        let skipped = matches!(share_over, ShareOver::Sources(sources) if sources < 2);
        match locations {
            Some(locations) => {
                let passed: Vec<u64> = locations
                    .rows
                    .iter()
                    .filter_map(|row| row.count)
                    .filter(|count| *count > limits.warn_hits_per_location)
                    .collect();
                if let Some(largest) = passed.iter().max() {
                    over.push(Over {
                        setting: "warn_hits_per_location",
                        value: *largest,
                        limit: limits.warn_hits_per_location,
                        locations: Some(passed.len()),
                        share: None,
                    });
                }
                // A location whose hits are not known may pass the limit
                // unseen.
                let partial = !all_searched
                    || locations.missing_columns.contains(&"Count")
                    || locations.rows.iter().any(|row| row.count.is_none());
                if partial {
                    unchecked.push("warn_hits_per_location");
                }
                // Without every location's hits the share is of the hits
                // counted: still warned about, as the hits per location
                // are, and unchecked, since the true total may be larger.
                let share = share_over_limit(limits, locations, partial, share_over);
                if !skipped && (partial || matches!(share, Shared::TooLarge)) {
                    unchecked.push("warn_location_share");
                }
                if let Shared::Over(share) = share {
                    over.push(*share);
                }
            }
            None => {
                unchecked.push("warn_hits_per_location");
                if !skipped {
                    unchecked.push("warn_location_share");
                }
            }
        }
    }

    pub fn exceeded(&self) -> bool {
        !self.over.is_empty()
    }

    /// `volume` in the estimate's result.
    pub fn to_json(&self) -> Value {
        let limits = self.limits.unwrap_or_default();
        json!({
            "exceeded": self.exceeded(),
            "limits": {
                "warn_hits": limits.warn_hits,
                "warn_hits_per_location": limits.warn_hits_per_location,
                "warn_location_share": limits.warn_location_share,
                "warn_location_share_min_hits": limits.warn_location_share_min_hits,
                "max_export_size": limits.max_export_size,
            },
            "over": self.over.iter().map(|over| {
                let mut entry = json!({
                    "setting": format!("volume.{}", over.setting),
                    "value": over.value,
                    "limit": over.limit,
                });
                if over.share.is_some() {
                    // A percentage with one decimal place.
                    entry["value"] = json!(over.value as f64 / 10.0);
                }
                if let Some(locations) = over.locations {
                    entry["locations"] = json!(locations);
                }
                if let Some(share) = &over.share {
                    entry["location"] = json!(share.location);
                    entry["hits"] = json!(share.hits);
                    entry["totalHits"] = json!(share.total);
                    entry["locations"] = json!(share.of);
                    entry["allCounted"] = json!(!share.partial);
                    entry["shareOf"] = json!(if share.by_source { "source" } else { "location" });
                }
                entry
            }).collect::<Vec<_>>(),
            "unchecked": self.unchecked.iter().map(|key| format!("volume.{key}")).collect::<Vec<_>>(),
        })
    }

    /// The stderr lines: one per limit passed, then what to do. Empty when
    /// no limit was passed.
    pub fn warnings(&self) -> Vec<String> {
        if self.over.is_empty() {
            return Vec::new();
        }
        let mut lines: Vec<String> = self
            .over
            .iter()
            .map(|over| match over.setting {
                "warn_hits" => format!(
                    "warning: VOLUME: the estimate found {} items, more than volume.warn_hits ({})",
                    grouped(over.value),
                    grouped(over.limit)
                ),
                "warn_hits_per_location" => {
                    let locations = over.locations.unwrap_or(1);
                    format!(
                        "warning: VOLUME: {locations} location{} more than \
                         volume.warn_hits_per_location ({}) hits; the largest has {}",
                        if locations == 1 { " has" } else { "s have" },
                        grouped(over.limit),
                        grouped(over.value)
                    )
                }
                "warn_location_share" => {
                    let share = over.share.as_ref();
                    let counted = if share.is_some_and(|share| share.partial) {
                        " counted (some locations' hits are not known, so the true share may be \
                         smaller)"
                    } else {
                        ""
                    };
                    let (holder, among) = if share.is_some_and(|share| share.by_source) {
                        ("the locations of one source hold", "sources with a count")
                    } else {
                        ("one location holds", "locations")
                    };
                    // By source no one row shows the sum, so only the
                    // result names it.
                    let names = if share.is_some_and(|share| share.by_source) {
                        "result.volume under --json names the source"
                    } else {
                        "'purview parse locations' on the estimate's zip, or result.volume \
                         under --json, names it"
                    };
                    let even = match share {
                        Some(share) if share.by_source => {
                            let (tenths, exact) = even_split_tenths(share.of);
                            format!(
                                " and more than halfway between an even split and every hit \
                                 ({}{}%)",
                                if exact { "" } else { "about " },
                                tenths_text(tenths)
                            )
                        }
                        _ => String::new(),
                    };
                    format!(
                        "warning: VOLUME: {holder} {} of the {} hits of {} {among} \
                         ({}%){counted}, more than volume.warn_location_share ({}%){even}; \
                         {names}",
                        grouped(share.map_or(0, |share| share.hits)),
                        grouped(share.map_or(0, |share| share.total)),
                        share.map_or(0, |share| share.of),
                        tenths_text(over.value),
                        over.limit
                    )
                }
                _ => {
                    let (value, limit) = size_texts(over.value, over.limit);
                    format!(
                        "warning: VOLUME: the estimate's indexed size is {value}, more than \
                         volume.max_export_size ({limit}); with Teams context an export can be \
                         several times larger"
                    )
                }
            })
            .collect();
        lines.push(
            "warning: VOLUME: a report or export of this search would be hard to work with; \
             narrow the query, or confirm the scope with whoever asked for it, before going \
             further. The limits are under volume in config.json"
                .into(),
        );
        lines
    }
}

/// The share check over the rows with a count, when there are two or
/// more and their hits total at least `warn_location_share_min_hits`. The
/// largest passes it with more than that percentage of the total; of two
/// equal largest, the first is named. `partial` says some location's hits
/// are not known, so the total is of the hits counted. By source, the
/// rows are first summed by their label, compared without regard to case,
/// and "two or more" is of labels; a search over one source is skipped,
/// and the largest must also pass halfway between an even split and every
/// hit (`over_even_split`).
fn share_over_limit(
    limits: VolumeLimits,
    locations: &Locations,
    partial: bool,
    share_over: ShareOver,
) -> Shared {
    let rows = locations
        .rows
        .iter()
        .filter_map(|row| Some((row.location.as_str(), row.count?)));
    let by_source = matches!(share_over, ShareOver::Sources(_));
    let counted: Vec<(&str, u64)> = match share_over {
        ShareOver::Locations => rows.collect(),
        ShareOver::Sources(sources) if sources < 2 => return Shared::Within,
        ShareOver::Sources(_) => {
            let mut sums: Vec<(&str, u128)> = Vec::new();
            let mut at: BTreeMap<String, usize> = BTreeMap::new();
            for (label, count) in rows {
                let index = *at.entry(label.to_lowercase()).or_insert_with(|| {
                    sums.push((label, 0));
                    sums.len() - 1
                });
                sums[index].1 += u128::from(count);
            }
            if sums.len() < 2 {
                return Shared::Within;
            }
            let mut summed = Vec::with_capacity(sums.len());
            for (label, sum) in sums {
                let Ok(sum) = u64::try_from(sum) else {
                    return Shared::TooLarge;
                };
                summed.push((label, sum));
            }
            summed
        }
    };
    if counted.len() < 2 {
        return Shared::Within;
    }
    let total: u128 = counted.iter().map(|(_, count)| u128::from(*count)).sum();
    let Ok(total) = u64::try_from(total) else {
        return Shared::TooLarge;
    };
    if total < limits.warn_location_share_min_hits {
        return Shared::Within;
    }
    let Some((location, hits)) =
        counted
            .iter()
            .copied()
            .reduce(|best, row| if row.1 > best.1 { row } else { best })
    else {
        return Shared::Within;
    };
    let (hits_wide, total_wide) = (u128::from(hits), u128::from(total));
    // More than the share, not equal to it, compared exactly.
    if hits_wide * 100 <= u128::from(limits.warn_location_share) * total_wide {
        return Shared::Within;
    }
    // By source, an even split is the expected shape: every person in a
    // chat holds a copy of each message in it, so named people searched
    // for their conversations each hold about an even share (Observed,
    // in field use). The share must also pass halfway between an even split and
    // every hit: 75% of two sources, 66.7% of three, 55% of ten. That is
    // always more than half, so under the default setting of 50% it is
    // the bound that applies by source (Assumption).
    if by_source && !over_even_split(hits_wide, total_wide, counted.len()) {
        return Shared::Within;
    }
    // Tenths of a percent, rounded up: 51 of 101 hits shows as 50.5%.
    let tenths = (hits_wide * 1000).div_ceil(total_wide);
    Shared::Over(Box::new(Over {
        setting: "warn_location_share",
        value: u64::try_from(tenths).unwrap_or(1000),
        limit: limits.warn_location_share,
        locations: None,
        share: Some(Share {
            location: location.to_owned(),
            hits,
            total,
            of: counted.len(),
            partial,
            by_source,
        }),
    }))
}

/// Whether `hits` of `total` is more than halfway between an even split
/// of `of` sources and every hit: `hits / total > (of + 1) / (2 × of)`,
/// compared exactly.
fn over_even_split(hits: u128, total: u128, of: usize) -> bool {
    let of = of as u128;
    hits * 2 * of > (of + 1) * total
}

/// Halfway between an even split of `of` sources and every hit, in
/// tenths of a percent rounded to the nearest, and whether that is exact:
/// `(750, true)` for two sources, `(667, false)` for three. A share shown
/// as 66.7% can pass a bound shown as about 66.7%.
fn even_split_tenths(of: usize) -> (u64, bool) {
    let of = of.max(1) as u64;
    (
        ((of + 1) * 1000 + of) / (2 * of),
        ((of + 1) * 1000).is_multiple_of(2 * of),
    )
}

/// What the share check found.
enum Shared {
    Over(Box<Over>),
    Within,
    /// The total cannot be reported as a count: unchecked.
    TooLarge,
}

/// Tenths of a percent as text: `505` as `50.5`.
fn tenths_text(tenths: u64) -> String {
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// `12345` as `12,345`.
pub(crate) fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Bytes in the largest binary unit that keeps one or more whole units,
/// with one decimal place.
/// A size and its limit as text, in bytes when rounding would show them
/// alike.
pub(crate) fn size_texts(value: u64, limit: u64) -> (String, String) {
    let (shown, limit_shown) = (size_text(value), size_text(limit));
    if shown == limit_shown && value != limit {
        return (
            format!("{} bytes", grouped(value)),
            format!("{} bytes", grouped(limit)),
        );
    }
    (shown, limit_shown)
}

/// `number` in thousandths, exactly, or `None` when it is negative, has
/// more than three decimal places or is too large. Precision is decided
/// from the number's decimal text, never with a float tolerance, so that
/// `1.0000000005` is refused rather than read as 1. Without serde_json's
/// `arbitrary_precision` the text is the shortest form of the parsed
/// `f64`, so digits past what an `f64` holds are already gone (Derived).
fn thousandths(number: &serde_json::Number) -> Option<u64> {
    if let Some(whole) = number.as_u64() {
        return whole.checked_mul(1000);
    }
    let text = number.to_string();
    let (mantissa, exponent) = match text.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i32>().ok()?),
        None => (text.as_str(), 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let fraction = fraction.trim_end_matches('0');
    let digits = format!("{whole}{fraction}");
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // The value is `digits` × 10^(exponent − decimals); in thousandths,
    // × 10^(exponent − decimals + 3), which must not be a division.
    let shift = exponent
        .checked_add(3)?
        .checked_sub(i32::try_from(fraction.len()).ok()?)?;
    let digits: u128 = digits.parse().ok()?;
    let value = if shift >= 0 {
        digits.checked_mul(10u128.checked_pow(u32::try_from(shift).ok()?)?)?
    } else {
        let divisor = 10u128.checked_pow(shift.unsigned_abs())?;
        digits.is_multiple_of(divisor).then_some(digits / divisor)?
    };
    u64::try_from(value).ok()
}

/// A factor kept in thousandths, as text: `4`, `2.5`, `1.125`.
pub(crate) fn factor_text(thousandths: u64) -> String {
    let (whole, fraction) = (thousandths / 1000, thousandths % 1000);
    if fraction == 0 {
        return whole.to_string();
    }
    format!("{whole}.{fraction:03}")
        .trim_end_matches('0')
        .to_owned()
}

/// `bytes` times a factor kept in thousandths, rounded up, in `u128` so
/// that the comparison with a limit never saturates.
pub(crate) fn scaled_exact(bytes: u64, thousandths: u64) -> u128 {
    (u128::from(bytes) * u128::from(thousandths)).div_ceil(1000)
}

/// `scaled_exact` narrowed for display and JSON: `u64::MAX` past it.
pub(crate) fn scaled(bytes: u64, thousandths: u64) -> u64 {
    u64::try_from(scaled_exact(bytes, thousandths)).unwrap_or(u64::MAX)
}

pub(crate) fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1 << 10 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::estimate::LocationRow;

    fn row(count: Option<u64>) -> LocationRow {
        LocationRow {
            location: "alex@contoso.example".into(),
            location_id: None,
            location_type: None,
            sub_type: None,
            count,
            size: None,
            status: Some("Succeeded".into()),
            error_warning: None,
        }
    }

    fn config(value: Value) -> BTreeMap<String, Value> {
        BTreeMap::from([("volume".to_owned(), value)])
    }

    #[test]
    fn defaults_apply_when_volume_or_a_key_is_missing_or_null() {
        let defaults = VolumeLimits::default();
        assert_eq!(
            VolumeLimits::from_config(&BTreeMap::new()).unwrap(),
            defaults
        );
        assert_eq!(
            VolumeLimits::from_config(&config(Value::Null)).unwrap(),
            defaults
        );
        assert_eq!(
            VolumeLimits::from_config(&config(json!({"warn_hits": null}))).unwrap(),
            defaults
        );
        assert_eq!(defaults.max_export_size, 10 * 1024 * 1024 * 1024);
    }

    #[test]
    fn values_are_read_and_bad_ones_refused_without_repeating_them() {
        let limits = VolumeLimits::from_config(&config(json!({
            "warn_hits": 200,
            "warn_hits_per_location": 50,
            "max_export_size": "2GiB",
        })))
        .unwrap();
        assert_eq!(
            limits,
            VolumeLimits {
                warn_hits: 200,
                warn_hits_per_location: 50,
                max_export_size: 2 << 30,
                export_items_per_estimated_item: 10,
                ..VolumeLimits::default()
            }
        );
        for (bad, key) in [
            (json!({"warn_hits": 0}), "volume.warn_hits"),
            (json!({"warn_hits": "secret-value"}), "volume.warn_hits"),
            (
                json!({"warn_hits_per_location": 1.5}),
                "volume.warn_hits_per_location",
            ),
            (
                json!({"max_export_size": "secret-value"}),
                "volume.max_export_size",
            ),
            (json!({"max_export_size": 10}), "volume.max_export_size"),
            (json!("secret-value"), "volume must be an object"),
        ] {
            let message = VolumeLimits::from_config(&config(bad))
                .unwrap_err()
                .to_string();
            assert!(message.contains(key), "{message}");
            assert!(!message.contains("secret-value"), "{message}");
        }
    }

    #[test]
    fn only_export_create_reads_the_export_ratio() {
        let set = config(json!({"export_items_per_estimated_item": 3}));
        assert_eq!(
            VolumeLimits::read(&set, VolumeUse::Export)
                .unwrap()
                .export_items_per_estimated_item,
            3
        );
        let bad = config(json!({"export_items_per_estimated_item": "secret-value"}));
        let message = VolumeLimits::read(&bad, VolumeUse::Export)
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("volume.export_items_per_estimated_item"),
            "{message}"
        );
        assert!(!message.contains("secret-value"), "{message}");
        for zero in [json!(0), json!(-1), json!(2.5)] {
            let zero = config(json!({ "export_items_per_estimated_item": zero }));
            assert!(VolumeLimits::read(&zero, VolumeUse::Export).is_err());
        }
        // A bad value does not stop the commands that do not use it.
        for used in [VolumeUse::None, VolumeUse::ExportSize, VolumeUse::All] {
            assert_eq!(
                VolumeLimits::read(&bad, used)
                    .unwrap()
                    .export_items_per_estimated_item,
                DEFAULT_EXPORT_ITEMS_PER_ESTIMATED_ITEM
            );
        }
    }

    #[test]
    fn only_report_and_export_create_read_the_size_factor() {
        let set = config(json!({"size_factor_teams_context": 2.5}));
        for used in [VolumeUse::ExportSize, VolumeUse::Export] {
            assert_eq!(
                VolumeLimits::read(&set, used)
                    .unwrap()
                    .size_factor_teams_context,
                2_500
            );
        }
        let whole = config(json!({"size_factor_teams_context": 1}));
        assert_eq!(
            VolumeLimits::read(&whole, VolumeUse::ExportSize)
                .unwrap()
                .size_factor_teams_context,
            1_000
        );
        let top = config(json!({"size_factor_teams_context": 100}));
        assert!(VolumeLimits::read(&top, VolumeUse::ExportSize).is_ok());
        // Three decimal places are kept exactly; a fourth is refused.
        for (value, kept) in [
            (json!(2.555), 2_555),
            (json!(1.001), 1_001),
            (json!(99.999), 99_999),
        ] {
            let set = config(json!({ "size_factor_teams_context": value }));
            assert_eq!(
                VolumeLimits::read(&set, VolumeUse::ExportSize)
                    .unwrap()
                    .size_factor_teams_context,
                kept
            );
        }
        // Exponent forms count when they resolve to three decimal places.
        for (text, kept) in [
            ("4.0", 4_000),
            ("2.5e0", 2_500),
            ("25e-1", 2_500),
            ("1.25E1", 12_500),
        ] {
            let value: Value = serde_json::from_str(text).unwrap();
            let set = config(json!({ "size_factor_teams_context": value }));
            assert_eq!(
                VolumeLimits::read(&set, VolumeUse::ExportSize)
                    .unwrap()
                    .size_factor_teams_context,
                kept,
                "{text}"
            );
        }
        for bad in [
            serde_json::from_str::<Value>("1.0000000005").unwrap(),
            serde_json::from_str::<Value>("2.5000001").unwrap(),
            serde_json::from_str::<Value>("2.5555e0").unwrap(),
            json!(2.5004),
            json!(1.0001),
            json!(0.99),
            json!(0),
            json!(-4),
            json!(100.5),
            json!("secret-value"),
            json!(true),
        ] {
            let bad = config(json!({ "size_factor_teams_context": bad }));
            for used in [VolumeUse::ExportSize, VolumeUse::Export] {
                let message = VolumeLimits::read(&bad, used).unwrap_err().to_string();
                assert!(
                    message.contains(
                        "volume.size_factor_teams_context must be a number from 1 to 100"
                    ),
                    "{message}"
                );
                assert!(
                    message.contains("at most three decimal places"),
                    "{message}"
                );
                assert!(!message.contains("secret-value"), "{message}");
            }
            // A bad factor does not stop estimate.
            for used in [VolumeUse::None, VolumeUse::All] {
                assert_eq!(
                    VolumeLimits::read(&bad, used)
                        .unwrap()
                        .size_factor_teams_context,
                    DEFAULT_SIZE_FACTOR_TEAMS_CONTEXT
                );
            }
        }
    }

    #[test]
    fn a_factor_scales_a_size_rounding_up_and_reads_as_a_number() {
        assert_eq!(scaled(3, 2_500), 8);
        assert_eq!(scaled(10, 1_000), 10);
        assert_eq!(scaled(u64::MAX, 4_000), u64::MAX);
        assert_eq!(scaled_exact(u64::MAX, 4_000), u128::from(u64::MAX) * 4);
        assert_eq!(factor_text(4_000), "4");
        assert_eq!(factor_text(2_500), "2.5");
        assert_eq!(factor_text(1_125), "1.125");
        assert_eq!(factor_text(1_010), "1.01");
    }

    #[test]
    fn each_limit_is_passed_only_above_it() {
        let limits = VolumeLimits {
            warn_hits: 10,
            warn_hits_per_location: 5,
            max_export_size: 100,
            export_items_per_estimated_item: 10,
            ..VolumeLimits::default()
        };
        let at = Locations {
            rows: vec![row(Some(5)), row(None)],
            ..Locations::default()
        };
        let quiet = Volume::check(limits, Some(10), Some(100), Some(&at), true);
        assert!(!quiet.exceeded());
        // The row without a count leaves the per-location checks unchecked.
        assert_eq!(
            quiet.unchecked,
            vec!["warn_hits_per_location", "warn_location_share"]
        );
        assert!(quiet.warnings().is_empty());
        let counted = Locations {
            rows: vec![row(Some(5))],
            ..Locations::default()
        };
        let quiet = Volume::check(limits, Some(10), Some(100), Some(&counted), true);
        assert!(quiet.unchecked.is_empty());

        let above = Locations {
            rows: vec![row(Some(6)), row(Some(9)), row(Some(2))],
            ..Locations::default()
        };
        let loud = Volume::check(limits, Some(11), Some(101), Some(&above), true);
        assert!(loud.exceeded());
        assert_eq!(
            loud.over,
            vec![
                Over {
                    setting: "warn_hits",
                    value: 11,
                    limit: 10,
                    locations: None,
                    share: None,
                },
                Over {
                    setting: "warn_hits_per_location",
                    value: 9,
                    limit: 5,
                    locations: Some(2),
                    share: None,
                },
                Over {
                    setting: "max_export_size",
                    value: 101,
                    limit: 100,
                    locations: None,
                    share: None,
                },
            ]
        );
        let warnings = loud.warnings();
        assert_eq!(warnings.len(), 4);
        assert!(
            warnings[1].contains("2 locations have more than"),
            "{}",
            warnings[1]
        );
        assert!(warnings[3].contains("narrow the query"));
        let value = loud.to_json();
        assert_eq!(value["exceeded"], true);
        assert_eq!(value["over"][1]["setting"], "volume.warn_hits_per_location");
        assert_eq!(value["over"][1]["locations"], 2);
        assert!(value["over"][0].get("locations").is_none());
    }

    #[test]
    fn missing_counts_are_unchecked_not_passed() {
        let volume = Volume::check(VolumeLimits::default(), None, None, None, true);
        assert!(!volume.exceeded());
        assert_eq!(
            volume.to_json()["unchecked"],
            json!([
                "volume.warn_hits",
                "volume.warn_hits_per_location",
                "volume.warn_location_share",
                "volume.max_export_size"
            ])
        );
    }

    #[test]
    fn locations_whose_hits_are_not_all_known_are_unchecked_but_still_passed() {
        let limits = VolumeLimits {
            warn_hits: 100,
            warn_hits_per_location: 5,
            max_export_size: 100,
            export_items_per_estimated_item: 10,
            ..VolumeLimits::default()
        };
        let one_over = || Locations {
            rows: vec![row(Some(9))],
            ..Locations::default()
        };
        let cases: [(Locations, bool); 3] = [
            // The collection is not complete.
            (one_over(), false),
            (
                Locations {
                    missing_columns: vec!["Count"],
                    ..one_over()
                },
                true,
            ),
            (
                Locations {
                    rows: vec![row(Some(9)), row(None)],
                    ..Locations::default()
                },
                true,
            ),
        ];
        for (locations, all_searched) in cases {
            let volume = Volume::check(limits, Some(1), Some(1), Some(&locations), all_searched);
            assert_eq!(
                volume.unchecked,
                vec!["warn_hits_per_location", "warn_location_share"],
                "{locations:?}"
            );
            assert_eq!(volume.over.len(), 1);
            assert!(volume.warnings()[0].contains("1 location has more than"));
        }
    }

    fn named(location: &str, count: u64) -> LocationRow {
        LocationRow {
            location: location.into(),
            ..row(Some(count))
        }
    }

    #[test]
    fn one_location_with_more_than_the_share_is_named_in_json_only() {
        let limits = VolumeLimits::default();
        let locations = Locations {
            rows: vec![
                named("a@contoso.example", 20),
                named("b@contoso.example", 61),
                named("c@contoso.example", 19),
            ],
            ..Locations::default()
        };
        let volume = Volume::check(limits, Some(100), Some(1), Some(&locations), true);
        assert!(volume.exceeded());
        assert!(volume.unchecked.is_empty());
        let warnings = volume.warnings();
        assert!(
            warnings[0].contains(
                "one location holds 61 of the 100 hits of 3 locations (61.0%), more than \
                 volume.warn_location_share (50%)"
            ),
            "{}",
            warnings[0]
        );
        assert!(warnings.iter().all(|line| !line.contains("contoso")));
        let over = &volume.to_json()["over"][0];
        assert_eq!(over["setting"], "volume.warn_location_share");
        assert_eq!(over["value"], 61.0);
        assert_eq!(over["limit"], 50);
        assert_eq!(over["location"], "b@contoso.example");
        assert_eq!(over["hits"], 61);
        assert_eq!(over["totalHits"], 100);
        assert_eq!(over["locations"], 3);
    }

    #[test]
    fn the_share_needs_more_than_the_limit_two_locations_and_the_floor() {
        let limits = VolumeLimits::default();
        let check = |rows: Vec<LocationRow>| {
            let locations = Locations {
                rows,
                ..Locations::default()
            };
            Volume::check(limits, Some(1), Some(1), Some(&locations), true)
        };
        // Exactly half is not more than half.
        assert!(!check(vec![named("a", 50), named("b", 50)]).exceeded());
        // One location searched: it holds every hit by definition.
        assert!(!check(vec![named("a", 500)]).exceeded());
        // Under the floor of 100 hits in all.
        assert!(!check(vec![named("a", 90), named("b", 9)]).exceeded());
        // At the floor.
        assert!(check(vec![named("a", 91), named("b", 9)]).exceeded());
        // A row without a count: the share is of the hits counted, still
        // warned about, said to be partial, and unchecked.
        let unknown = check(vec![named("a", 91), named("b", 9), row(None)]);
        assert!(unknown.exceeded());
        assert!(unknown.unchecked.contains(&"warn_location_share"));
        let line = &unknown.warnings()[0];
        assert!(
            line.contains("(91.0%) counted (some locations' hits are not known"),
            "{line}"
        );
        assert_eq!(unknown.to_json()["over"][0]["allCounted"], false);
        // So does a collection that is not complete, every row counted.
        let locations = Locations {
            rows: vec![named("a", 91), named("b", 9)],
            ..Locations::default()
        };
        let partial = Volume::check(limits, Some(1), Some(1), Some(&locations), false);
        assert!(partial.exceeded());
        assert!(partial.unchecked.contains(&"warn_location_share"));
        // Every count known: no "counted", and allCounted.
        let whole = check(vec![named("a", 91), named("b", 9)]);
        assert!(!whole.warnings()[0].contains("counted"));
        assert_eq!(whole.to_json()["over"][0]["allCounted"], true);
        assert!(whole.unchecked.is_empty());
        // Just over half is shown above the limit, rounded up.
        let just = check(vec![named("a", 51), named("b", 50)]);
        assert!(just.exceeded());
        assert!(just.warnings()[0].contains("51 of the 101 hits of 2 locations (50.5%)"));
        assert_eq!(just.to_json()["over"][0]["value"], 50.5);
        // A total past u64 is unchecked.
        let huge = check(vec![named("a", u64::MAX), named("b", 1)]);
        assert!(!huge
            .over
            .iter()
            .any(|over| over.setting == "warn_location_share"));
        assert!(huge.unchecked.contains(&"warn_location_share"));
    }

    #[test]
    fn by_source_the_share_sums_the_rows_of_one_label() {
        let limits = VolumeLimits::default();
        let check = |rows: Vec<LocationRow>, sources: usize| {
            let locations = Locations {
                rows,
                ..Locations::default()
            };
            Volume::check_named(limits, (Some(1), Some(1)), Some(&locations), true, sources)
        };
        let person = || {
            vec![
                named("a@contoso.example", 90),
                named("A@contoso.example", 10),
            ]
        };
        // One source holds every hit by definition, whatever its rows say.
        let one = check(person(), 1);
        assert!(!one.exceeded());
        assert!(one.unchecked.is_empty());
        // Two sources, and the rows carry one label: one source's rows.
        assert!(!check(person(), 2).exceeded());
        // No row is over half; the first label's two rows together hold
        // 76 of 100, more than the 75% halfway between an even split of
        // two sources and every hit.
        let mut rows = vec![
            named("a@contoso.example", 40),
            named("b@contoso.example", 24),
        ];
        rows.push(named("A@CONTOSO.example", 36));
        let two = check(rows.clone(), 2);
        let share = two.over[0].share.as_ref().unwrap();
        assert_eq!(
            (share.location.as_str(), share.hits, share.total, share.of),
            ("a@contoso.example", 76, 100, 2)
        );
        assert!(share.by_source);
        assert!(two.warnings()[0].contains("halfway between an even split and every hit (75.0%)"));
        // The same rows by location: the largest row has 40 of 100.
        let locations = Locations {
            rows,
            ..Locations::default()
        };
        assert!(!Volume::check(limits, Some(1), Some(1), Some(&locations), true).exceeded());
        // A search over every mailbox names no halfway point.
        let wide = Locations {
            rows: vec![
                named("a@contoso.example", 80),
                named("b@contoso.example", 20),
            ],
            ..Locations::default()
        };
        let wide = Volume::check(limits, Some(1), Some(1), Some(&wide), true);
        assert!(!wide.warnings()[0].contains("halfway"));
        // Two people's conversations: each holds a copy of every message
        // (Observed, in field use), so a near-even split is expected and
        // not warned about, nor is exactly 75%.
        let pair = |a, b| vec![named("a@contoso.example", a), named("b@contoso.example", b)];
        assert!(!check(pair(52, 48), 2).exceeded());
        assert!(!check(pair(75, 25), 2).exceeded());
        assert!(check(pair(76, 24), 2).exceeded());
        // Three sources: halfway is two thirds, compared exactly.
        let three = |a| {
            vec![
                named("a@contoso.example", a),
                named("b@contoso.example", (300 - a) / 2),
                named("c@contoso.example", (300 - a) / 2),
            ]
        };
        assert!(!check(three(200), 3).exceeded());
        let over = check(three(202), 3);
        assert!(over.exceeded());
        assert!(over.warnings()[0].contains("(about 66.7%)"));
        // 669 of 1,003 is 66.6999%: over two thirds, though both show as
        // 66.7%, and 668 of 1,002 is exactly two thirds.
        let rows = |a, b| {
            vec![
                named("a@contoso.example", a),
                named("b@contoso.example", b),
                named("c@contoso.example", b),
            ]
        };
        assert!(check(rows(669, 167), 3).exceeded());
        assert!(!check(rows(668, 167), 3).exceeded());
        // Six sources round down: 583.3 tenths is shown as about 58.3%.
        assert_eq!(even_split_tenths(6), (583, false));
        assert_eq!(even_split_tenths(2), (750, true));
        // A setting above halfway still applies by source: 80% of two.
        let strict = VolumeLimits {
            warn_location_share: 80,
            ..limits
        };
        let strict_check = |a: u64, b: u64| {
            let locations = Locations {
                rows: pair(a, b),
                ..Locations::default()
            };
            Volume::check_named(strict, (Some(1), Some(1)), Some(&locations), true, 2)
        };
        assert!(!strict_check(80, 20).exceeded());
        assert!(strict_check(81, 19).exceeded());
        // Ten sources: halfway is 55%, above the default setting of 50%.
        let mut ten = vec![named("a@contoso.example", 55)];
        ten.extend((0..9).map(|n| named(&format!("p{n}@contoso.example"), 5)));
        assert!(!check(ten.clone(), 10).exceeded());
        ten[0] = named("a@contoso.example", 56);
        assert!(check(ten, 10).exceeded());
        // A source's sum past u64 is unchecked, and so is a missing file,
        // except over one source, where there is no check to make.
        let huge = check(vec![named("a", u64::MAX), named("a", 1), named("b", 1)], 2);
        assert!(!huge
            .over
            .iter()
            .any(|over| over.setting == "warn_location_share"));
        assert!(huge.unchecked.contains(&"warn_location_share"));
        // One label holds every hit, however many: nothing to compare.
        let lone = check(vec![named("a", u64::MAX), named("a", 1)], 2);
        assert!(!lone.unchecked.contains(&"warn_location_share"));
        // A row without a count: by source the share is of the hits
        // counted and unchecked, and over one source it is still skipped.
        let partial = |sources| {
            let mut rows = vec![named("a", 60), named("a", 31), named("b", 9)];
            rows.push(row(None));
            check(rows, sources)
        };
        let two = partial(2);
        assert!(two.warnings()[0].contains(
            "the locations of one source hold 91 of the 100 hits of 2 sources with a count (91.0%) \
             counted"
        ));
        assert_eq!(two.to_json()["over"][0]["allCounted"], false);
        assert_eq!(
            two.unchecked,
            vec!["warn_hits_per_location", "warn_location_share"]
        );
        let one = partial(1);
        assert!(!one.exceeded());
        assert_eq!(one.unchecked, vec!["warn_hits_per_location"]);
        let absent =
            |sources| Volume::check_named(limits, (Some(1), Some(1)), None, false, sources);
        assert_eq!(
            absent(2).unchecked,
            vec!["warn_hits_per_location", "warn_location_share"]
        );
        assert_eq!(absent(1).unchecked, vec!["warn_hits_per_location"]);
    }

    #[test]
    fn the_share_settings_are_read_and_checked() {
        let limits = VolumeLimits::from_config(&config(json!({
            "warn_location_share": 80,
            "warn_location_share_min_hits": 10,
        })))
        .unwrap();
        assert_eq!(limits.warn_location_share, 80);
        assert_eq!(limits.warn_location_share_min_hits, 10);
        for bad in [json!(0), json!(101), json!(50.5), json!("secret-value")] {
            let message = VolumeLimits::from_config(&config(json!({"warn_location_share": bad})))
                .unwrap_err()
                .to_string();
            assert!(message.contains("volume.warn_location_share"), "{message}");
            assert!(!message.contains("secret-value"), "{message}");
        }
        assert!(
            VolumeLimits::from_config(&config(json!({"warn_location_share_min_hits": 0}))).is_err()
        );
        // report and export create do not read them.
        let bad = config(json!({"warn_location_share": 500}));
        assert!(VolumeLimits::read(&bad, VolumeUse::Export).is_ok());
    }

    #[test]
    fn a_size_just_over_the_limit_is_shown_in_bytes() {
        let limits = VolumeLimits::default();
        let volume = Volume::check(limits, None, Some((10 << 30) + 1), None, true);
        let line = &volume.warnings()[0];
        assert!(
            line.contains(
                "is 10,737,418,241 bytes, more than volume.max_export_size (10,737,418,240 bytes)"
            ),
            "{line}"
        );
        let volume = Volume::check(limits, None, Some(12 << 30), None, true);
        assert!(volume.warnings()[0]
            .contains("is 12.0 GiB, more than volume.max_export_size (10.0 GiB)"));
    }

    #[test]
    fn numbers_are_shown_grouped_and_sizes_in_binary_units() {
        assert_eq!(grouped(5), "5");
        assert_eq!(grouped(1_000), "1,000");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(size_text(512), "512 B");
        assert_eq!(size_text(10 << 30), "10.0 GiB");
        assert_eq!(size_text(1536), "1.5 KiB");
    }
}

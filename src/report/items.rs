//! The item report reader of `docs/SPEC.md` section 4.8, "Items and
//! deduplication": the `Items_N_*.csv` files of an item report zip, read
//! in order of `N` one record at a time, the rows that pass the filters,
//! and their aggregation into unique items.
//!
//! An item report has one row per copy of an item in each mailbox, 162
//! columns and no body text (Observed). Only the columns below are read,
//! by name.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::csvread::{byte_field, raw_field, Table};
use super::source::Source;
use super::{Kind, ReportLimits};
use crate::error::{PurviewError, Result};

/// `--max-unique` by default.
pub const DEFAULT_MAX_UNIQUE: usize = 2_000_000;

/// The columns read, by their header names (Observed). The last two,
/// `EXPORT_COLUMNS`, are read for `export index` and are not reported
/// missing from an item report.
pub const COLUMNS: [&str; 14] = [
    "Internet message ID",
    "Immutable ID",
    "Item class",
    "Date",
    "Sender",
    "Subject/Title",
    "Conversation name",
    "Conversation type",
    "Recipient count",
    "Workload",
    "Has attachment",
    "Location ID",
    "Target path",
    "Status",
];

/// The columns of `COLUMNS` that only an export's report needs.
pub const EXPORT_COLUMNS: [&str; 2] = ["Target path", "Status"];

/// The columns of a document's fields, read for `export index` and
/// `export read`. The names are Observed in the header of an export's item
/// report in field use of v0.7.1; their values for documents were not seen
/// there. PR 7.0's report of OneDrive documents filled the file name,
/// extension, path, link, authors, times and hash (Observed). A mail report
/// has the same columns, so they are never reported missing: a report
/// without them gives documents `null` fields.
const DOCUMENT_COLUMNS: [&str; 9] = [
    "File name",
    "File extension",
    "Original path",
    "SPO document link",
    "Doc authors",
    "Created",
    "Last modified time",
    "Native SHA 256",
    "Doc date created",
];

/// Why Purview did not export a row's item, on a row whose `Status` is not
/// `Successful` (Observed). Never reported missing.
const ERROR_COLUMN: [&str; 1] = ["Error detail"];

/// The index of each of `COLUMNS` in one file.
#[derive(Debug, Clone, Copy)]
struct Columns {
    internet_message_id: Option<usize>,
    immutable_id: Option<usize>,
    class: Option<usize>,
    date: Option<usize>,
    sender: Option<usize>,
    subject: Option<usize>,
    conversation_name: Option<usize>,
    conversation_type: Option<usize>,
    recipient_count: Option<usize>,
    workload: Option<usize>,
    has_attachment: Option<usize>,
    location_id: Option<usize>,
    target_path: Option<usize>,
    status: Option<usize>,
    error: Option<usize>,
    /// The indexes of `DOCUMENT_COLUMNS`.
    document: [Option<usize>; 9],
}

impl Columns {
    fn of(indexes: &[Option<usize>], error: Option<usize>, document: &[Option<usize>]) -> Self {
        Self {
            internet_message_id: indexes[0],
            immutable_id: indexes[1],
            class: indexes[2],
            date: indexes[3],
            sender: indexes[4],
            subject: indexes[5],
            conversation_name: indexes[6],
            conversation_type: indexes[7],
            recipient_count: indexes[8],
            workload: indexes[9],
            has_attachment: indexes[10],
            location_id: indexes[11],
            target_path: indexes[12],
            status: indexes[13],
            error,
            document: std::array::from_fn(|at| document[at]),
        }
    }
}

/// The fields of one row that a unique item keeps (`docs/SPEC.md` section
/// 7.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlimItem {
    pub class: Option<String>,
    pub date: Option<DateTime<Utc>>,
    pub sender: Option<String>,
    /// `Subject/Title`, or `Conversation name` when that is empty, as for
    /// Teams messages (Observed).
    pub title: Option<String>,
    /// `Conversation name`, which names a Teams chat or channel (Observed).
    pub conversation_name: Option<String>,
    pub conversation_type: Option<String>,
    pub recipient_count: Option<u32>,
    pub workload: Option<String>,
    pub has_attachment: Option<bool>,
    pub internet_message_id: Option<String>,
    pub immutable_id: Option<String>,
}

/// What a unique item is keyed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KeyKind {
    InternetMessageId,
    ImmutableId,
    /// A SHA-256 of `Item class`, `Date`, `Sender`, `Subject/Title` and
    /// `Conversation name` (`hash_key`), for a row with neither id.
    Hash,
}

impl KeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InternetMessageId => "internetMessageId",
            Self::ImmutableId => "immutableId",
            Self::Hash => "hash",
        }
    }
}

/// One row, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemRow {
    pub item: SlimItem,
    pub key: String,
    pub kind: KeyKind,
    /// `Location ID`: the mailbox this copy is in.
    pub location: Option<String>,
    /// `Subject/Title` and `Conversation name` as given, for the subject
    /// filter.
    subject: Option<String>,
    conversation_name: Option<String>,
    /// A `Date` was given and could not be read.
    pub date_unreadable: bool,
    /// `Target path`: where an export put the item (`docs/SPEC.md`
    /// section 4.8, "Export join").
    pub target_path: Option<String>,
    /// `Status`: `Successful`, or `Skipped` or `Retrieval error` for an item
    /// Purview did not export (Observed).
    pub status: Option<String>,
    /// `Error detail`: why it did not.
    pub export_error: Option<String>,
    /// The document columns, which a document's row fills.
    pub document: DocumentFields,
}

/// A document's fields from its report row (`DOCUMENT_COLUMNS`), each
/// `None` when the column is missing or empty.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocumentFields {
    /// `File name`: the name the file's owner gave it.
    pub file_name: Option<String>,
    /// `File extension`, as the report gives it.
    pub file_extension: Option<String>,
    /// `Original path`: where the file was.
    pub original_path: Option<String>,
    /// `SPO document link`: the file's address in SharePoint or OneDrive,
    /// with no query or fragment (`link_without_query`).
    pub document_link: Option<String>,
    /// `Doc authors`, as the report gives them.
    pub authors: Option<String>,
    /// `Doc date created` when it is not empty, else `Created`, and `Last
    /// modified time`, each when it reads as a date. The header has both
    /// creation columns and which a document's row fills is not known; the
    /// document's own date is preferred (Assumption).
    pub created: Option<DateTime<Utc>>,
    pub modified: Option<DateTime<Utc>>,
    /// `Native SHA 256`, lower-cased, when it is 64 hexadecimal digits.
    pub native_sha256: Option<String>,
}

/// A document's link as a record gives it: scheme, host and path, with any
/// user information, query and fragment removed, as every URL in free text
/// is shown. The output's own redaction would keep the query options it
/// keeps for Graph's links. A value that is not one web address is kept
/// as given, and its URLs are redacted as free text on output.
fn link_without_query(link: &str) -> String {
    match url::Url::parse(link) {
        Ok(mut parsed) if matches!(parsed.scheme(), "http" | "https") => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        _ => link.to_owned(),
    }
}

impl DocumentFields {
    fn read(record: &csv::ByteRecord, columns: &[Option<usize>; 9]) -> Self {
        let get = |at: usize| byte_field(record, columns[at]);
        let sha = get(7)
            .filter(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .map(|text| text.to_ascii_lowercase());
        Self {
            file_name: get(0),
            file_extension: get(1),
            original_path: get(2),
            document_link: get(3).map(|link| link_without_query(&link)),
            authors: get(4),
            created: get(8).or_else(|| get(5)).as_deref().and_then(parse_date),
            modified: get(6).as_deref().and_then(parse_date),
            native_sha256: sha,
        }
    }

    /// The fields as a record's `document`; every key is there, `null`
    /// when the row has no value. `fileName`, `fileExtension`,
    /// `originalPath`, `documentLink` and `authors` are tenant text, in
    /// `output::UNTRUSTED_KEYS`.
    pub fn record(&self) -> Value {
        let time = |time: &Option<DateTime<Utc>>| {
            time.map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
        };
        json!({
            "fileName": self.file_name,
            "fileExtension": self.file_extension,
            "originalPath": self.original_path,
            "documentLink": self.document_link,
            "authors": self.authors,
            "created": time(&self.created),
            "modified": time(&self.modified),
            "nativeSha256": self.native_sha256,
        })
    }

    /// `record` for a document with no row: every key `null`.
    pub fn empty_record() -> Value {
        Self::default().record()
    }
}

impl ItemRow {
    fn read(record: &csv::ByteRecord, columns: &Columns) -> Self {
        let get = |index| byte_field(record, index);
        let class = get(columns.class);
        let date_text = get(columns.date);
        let date = date_text.as_deref().and_then(parse_date);
        let sender = get(columns.sender);
        let subject = get(columns.subject);
        let conversation_name = get(columns.conversation_name);
        let internet_message_id = get(columns.internet_message_id);
        let immutable_id = get(columns.immutable_id);
        let (key, kind) = if let Some(id) = &internet_message_id {
            (id.clone(), KeyKind::InternetMessageId)
        } else if let Some(id) = &immutable_id {
            (id.clone(), KeyKind::ImmutableId)
        } else {
            (
                hash_key(&[&class, &date_text, &sender, &subject, &conversation_name]),
                KeyKind::Hash,
            )
        };
        let item = SlimItem {
            class,
            date,
            sender,
            title: subject.clone().or_else(|| conversation_name.clone()),
            conversation_name: conversation_name.clone(),
            conversation_type: get(columns.conversation_type),
            recipient_count: get(columns.recipient_count).and_then(|text| text.parse().ok()),
            workload: get(columns.workload),
            has_attachment: get(columns.has_attachment).and_then(|text| {
                if text.eq_ignore_ascii_case("true") {
                    Some(true)
                } else if text.eq_ignore_ascii_case("false") {
                    Some(false)
                } else {
                    None
                }
            }),
            internet_message_id,
            immutable_id,
        };
        Self {
            item,
            key,
            kind,
            location: get(columns.location_id),
            subject,
            conversation_name,
            date_unreadable: date_text.is_some() && date.is_none(),
            target_path: raw_field(record, columns.target_path),
            status: get(columns.status),
            export_error: get(columns.error),
            document: DocumentFields::read(record, &columns.document),
        }
    }

    /// The rows of one message's copies as one row: a field on which they
    /// differ is `None`. `None` when they are not the same message, which
    /// shows in the class, sender, date or title.
    pub fn merged(rows: &[Self]) -> Option<Self> {
        let (first, rest) = rows.split_first()?;
        let mut merged = first.clone();
        for row in rest {
            let (into, item) = (&mut merged.item, &row.item);
            if (&into.class, &into.sender, into.date, &into.title)
                != (&item.class, &item.sender, item.date, &item.title)
                // Two dates that cannot be read are not shown to be one.
                || first.date_unreadable
                || row.date_unreadable
            {
                return None;
            }
            fn keep<T: PartialEq>(into: &mut Option<T>, other: &Option<T>) {
                if into != other {
                    *into = None;
                }
            }
            keep(&mut into.conversation_name, &item.conversation_name);
            keep(&mut into.conversation_type, &item.conversation_type);
            keep(&mut into.recipient_count, &item.recipient_count);
            keep(&mut into.workload, &item.workload);
            keep(&mut into.has_attachment, &item.has_attachment);
            keep(&mut into.immutable_id, &item.immutable_id);
            keep(&mut merged.location, &row.location);
            keep(&mut merged.target_path, &row.target_path);
            keep(&mut merged.status, &row.status);
            keep(&mut merged.export_error, &row.export_error);
        }
        Some(merged)
    }

    /// Whether the report says that Purview did not export the item.
    pub fn not_exported(&self) -> bool {
        self.status
            .as_deref()
            .is_some_and(|status| !status.eq_ignore_ascii_case("Successful"))
    }

    /// The row as an `--all-rows` record.
    pub fn record(&self) -> Value {
        let mut record = item_record(&self.key, self.kind, &self.item);
        record["locationId"] = json!(self.location);
        record
    }
}

/// The SHA-256, in hex, of the fields as a compact JSON array of strings,
/// an empty field as `""`: unlike joined text, no field's content can move
/// into the next (`docs/SPEC.md` section 4.8).
fn hash_key(fields: &[&Option<String>]) -> String {
    let fields: Vec<&str> = fields
        .iter()
        .map(|field| field.as_deref().unwrap_or_default())
        .collect();
    let bytes = serde_json::to_vec(&fields).expect("strings serialise");
    crate::download::hex(&Sha256::digest(&bytes))
}

/// `Date` as written in item reports, `2024-06-03 08:15:00Z` (format
/// Observed), or RFC 3339.
fn parse_date(text: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%SZ")
        .map(|time| time.and_utc())
        .ok()
        .or_else(|| {
            DateTime::parse_from_rfc3339(text)
                .ok()
                .map(|time| time.with_timezone(&Utc))
        })
}

/// A sender's address, lowercased: the text between `<` and `>` of
/// `Name <addr>`, else the whole text. A list of addresses separated by
/// `;` is kept whole, so that `is_address_list` sees it, whatever form
/// its last entry has.
pub fn sender_address(sender: &str) -> String {
    let text = sender.trim();
    let inner = match (text.rfind('<'), text.ends_with('>')) {
        (Some(start), true) if !text.contains(';') => &text[start + 1..text.len() - 1],
        _ => text,
    };
    inner.trim().to_lowercase()
}

/// Whether an item class is a Microsoft 365 Copilot conversation, such as
/// `IPM.SkypeTeams.Message.Copilot.BizChat`: a person's prompt and Copilot's
/// answer, stored with their Teams messages and found by a Teams search
/// (Observed, 29 November 2026). Compared ignoring case.
pub fn is_copilot_class(class: &str) -> bool {
    const PREFIX: &str = "ipm.skypeteams.message.copilot";
    // A report cell is trimmed when read; a `.msg` property is not.
    let class = class.trim();
    class.len() >= PREFIX.len()
        && class.is_char_boundary(PREFIX.len())
        && class[..PREFIX.len()].eq_ignore_ascii_case(PREFIX)
        && class[PREFIX.len()..]
            .chars()
            .next()
            .is_none_or(|next| next == '.')
}

/// Whether a sender's address, as `sender_address` gives it, is a Teams
/// thread id (`19:…@thread.v2`), which names a chat, not a person
/// (Observed).
pub fn is_thread_id(address: &str) -> bool {
    address.starts_with("19:")
}

/// Whether a sender's address, as `sender_address` gives it, is a list of
/// addresses separated by `;`, as Teams file items have, cut at 255
/// characters (Observed), which names no one sender.
pub fn is_address_list(address: &str) -> bool {
    address.contains(';')
}

/// The domain of a sender's address, or `None` when it has none, is a
/// Teams thread id (`19:…@thread.v2`) or is a list of addresses, which
/// name no person (Observed).
pub fn sender_domain(sender: &str) -> Option<String> {
    let address = sender_address(sender);
    if is_thread_id(&address) || is_address_list(&address) {
        return None;
    }
    address
        .rsplit_once('@')
        .map(|(_, domain)| domain.to_owned())
        .filter(|domain| !domain.is_empty())
}

/// The fields every record shares.
fn item_record(key: &str, kind: KeyKind, item: &SlimItem) -> Value {
    json!({
        "key": key,
        "keyKind": kind.as_str(),
        "class": item.class,
        "date": item.date.map(|date| date.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)),
        "sender": item.sender,
        "senderDomain": item.sender.as_deref().and_then(sender_domain),
        "recipientCount": item.recipient_count,
        "title": item.title,
        "conversationType": item.conversation_type,
        "workload": item.workload,
        "hasAttachment": item.has_attachment,
        "immutableId": item.immutable_id,
        "internetMessageId": item.internet_message_id,
    })
}

/// The filters of `parse items` (`docs/SPEC.md` section 3.5). Rows that
/// fail them are not counted as copies.
#[derive(Debug, Clone, Default)]
pub struct Filters {
    /// On `Date`, from the start of this day, UTC.
    pub since: Option<NaiveDate>,
    /// On `Date`, to the end of this day, UTC.
    pub until: Option<NaiveDate>,
    /// On `Subject/Title` or `Conversation name`.
    pub subject: Option<Regex>,
    /// A prefix of `Item class`, lowercased; compared ignoring case.
    pub class_prefix: Option<String>,
    /// Sender addresses as `sender_address` gives them; a row must match
    /// one.
    pub senders: Vec<String>,
    /// Sender addresses as `sender_address` gives them; a row matching one
    /// is left out.
    pub exclude_senders: Vec<String>,
    /// Sender domains, lowercased; a row's `sender_domain` must be one.
    /// A sender that names no person has no domain and never matches.
    pub sender_domains: Vec<String>,
    /// `Workload`, lowercased; compared ignoring case.
    pub workload: Option<String>,
    /// Whether Copilot conversations (`is_copilot_class`) are kept. They
    /// are left out by default, and counted apart, whatever the filters
    /// say; `is_empty` does not look at this.
    pub include_copilot: bool,
}

impl Filters {
    /// Whether no filter is set, so that every row matches.
    pub fn is_empty(&self) -> bool {
        self.since.is_none()
            && self.until.is_none()
            && self.subject.is_none()
            && self.class_prefix.is_none()
            && self.senders.is_empty()
            && self.exclude_senders.is_empty()
            && self.sender_domains.is_empty()
            && self.workload.is_none()
    }

    /// Whether `row` matches, or would if it had a date that can be read: an
    /// item is not left out for a date that nobody can check.
    pub fn may_match(&self, row: &ItemRow) -> bool {
        if row.item.date.is_some() || (self.since.is_none() && self.until.is_none()) {
            return self.matches(row);
        }
        let undated = Self {
            since: None,
            until: None,
            ..self.clone()
        };
        undated.matches(row)
    }

    /// The filters without those that ask for a sender, for an item whose
    /// sender is not known.
    pub fn for_any_sender(&self) -> Self {
        Self {
            senders: Default::default(),
            sender_domains: Default::default(),
            ..self.clone()
        }
    }

    /// The filters that every message of a file answers alike, from the file's
    /// one row: not those on who sent a message, or when.
    pub fn for_whole_file(&self) -> Self {
        Self {
            subject: self.subject.clone(),
            class_prefix: self.class_prefix.clone(),
            workload: self.workload.clone(),
            include_copilot: self.include_copilot,
            ..Self::default()
        }
    }

    pub fn matches(&self, row: &ItemRow) -> bool {
        let item = &row.item;
        if self.since.is_some() || self.until.is_some() {
            let Some(day) = item.date.map(|date| date.date_naive()) else {
                return false;
            };
            if self.since.is_some_and(|since| day < since)
                || self.until.is_some_and(|until| day > until)
            {
                return false;
            }
        }
        if let Some(pattern) = &self.subject {
            let hit = [&row.subject, &row.conversation_name]
                .iter()
                .any(|text| text.as_deref().is_some_and(|text| pattern.is_match(text)));
            if !hit {
                return false;
            }
        }
        if let Some(prefix) = &self.class_prefix {
            let hit = item
                .class
                .as_deref()
                .is_some_and(|class| class.to_lowercase().starts_with(prefix.as_str()));
            if !hit {
                return false;
            }
        }
        let address = item.sender.as_deref().map(sender_address);
        if !self.senders.is_empty()
            && !address
                .as_ref()
                .is_some_and(|address| self.senders.contains(address))
        {
            return false;
        }
        if address
            .as_ref()
            .is_some_and(|address| self.exclude_senders.contains(address))
        {
            return false;
        }
        if !self.sender_domains.is_empty()
            && !item
                .sender
                .as_deref()
                .and_then(sender_domain)
                .is_some_and(|domain| self.sender_domains.contains(&domain))
        {
            return false;
        }
        if let Some(workload) = &self.workload {
            if !item
                .workload
                .as_deref()
                .is_some_and(|value| value.to_lowercase() == *workload)
            {
                return false;
            }
        }
        true
    }
}

/// What a pass counted.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Tally {
    /// `Items_N_*.csv` files read.
    pub files: usize,
    pub rows: u64,
    /// Rows that passed the filters.
    pub matched: u64,
    /// Copilot rows left out, without `include_copilot`.
    pub copilot: u64,
    /// Matched rows keyed by hash.
    pub hash_rows: u64,
    /// Rows whose `Date` could not be read.
    pub unreadable_dates: u64,
    /// Columns missing from at least one file.
    pub missing_columns: BTreeSet<&'static str>,
    /// Columns of `EXPORT_COLUMNS` missing from at least one file.
    pub missing_export_columns: BTreeSet<&'static str>,
}

impl Tally {
    /// Adds what a pass over another report counted (#75).
    pub fn absorb(&mut self, other: Tally) {
        self.files += other.files;
        self.rows += other.rows;
        self.matched += other.matched;
        self.copilot += other.copilot;
        self.hash_rows += other.hash_rows;
        self.unreadable_dates += other.unreadable_dates;
        self.missing_columns.extend(other.missing_columns);
        self.missing_export_columns
            .extend(other.missing_export_columns);
    }
}

/// Reads every row of the item report zip at `path`, in order of the
/// files' `N` and then of the rows, giving each that passes `filters` to
/// `each`.
pub fn read(
    path: &Path,
    limits: ReportLimits,
    filters: &Filters,
    each: impl FnMut(ItemRow) -> Result<()>,
) -> Result<Tally> {
    read_source(Source::zip(path, limits)?, "zip", limits, filters, each)
}

/// As `read`, or the same files from the folder at `path` when it is one
/// (`source`), for `purview parse`.
pub fn read_any(
    path: &Path,
    limits: ReportLimits,
    filters: &Filters,
    each: impl FnMut(ItemRow) -> Result<()>,
) -> Result<Tally> {
    let noun = super::source::noun(path);
    read_source(
        Source::zip_or_folder(path, limits)?,
        noun,
        limits,
        filters,
        each,
    )
}

fn read_source(
    mut zip: Source,
    noun: &str,
    limits: ReportLimits,
    filters: &Filters,
    mut each: impl FnMut(ItemRow) -> Result<()>,
) -> Result<Tally> {
    if Kind::of(zip.names()) != Kind::ItemReport {
        return Err(PurviewError::NotAReportZip(format!(
            "the {noun} has no Items_N_*.csv or Items_N-*.csv, or is an export package, so it \
             is not an item report {noun}"
        )));
    }
    let files = item_files(zip.names()).ok_or_else(|| {
        PurviewError::NotAReportZip(format!(
            "the {noun} has two items files of one number N (Items_N_*.csv or \
             Items_N-*.csv), so the order of its rows is not known"
        ))
    })?;
    let mut tally = Tally::default();
    for index in files {
        zip.read_entry(index, |reader| {
            read_file(reader, limits, filters, &mut tally, &mut each)
        })?;
    }
    Ok(tally)
}

/// Reads one `Items_N_*.csv` file given on its own, not in a zip, as
/// `read` reads each of a zip's.
pub fn read_csv(
    path: &Path,
    limits: ReportLimits,
    filters: &Filters,
    mut each: impl FnMut(ItemRow) -> Result<()>,
) -> Result<Tally> {
    let mut file = std::fs::File::open(path)?;
    let mut tally = Tally::default();
    read_file(&mut file, limits, filters, &mut tally, &mut each)?;
    Ok(tally)
}

/// Reads the rows of one items file into `tally`, giving each that passes
/// `filters` to `each`.
fn read_file(
    reader: &mut dyn std::io::Read,
    limits: ReportLimits,
    filters: &Filters,
    tally: &mut Tally,
    each: &mut impl FnMut(ItemRow) -> Result<()>,
) -> Result<()> {
    tally.files += 1;
    let mut table = Table::new(reader, "Items", limits.record_bytes)?;
    let (indexes, missing) = table.index(&COLUMNS);
    for column in missing {
        if EXPORT_COLUMNS.contains(&column) {
            tally.missing_export_columns.insert(column);
        } else {
            tally.missing_columns.insert(column);
        }
    }
    // The document columns are never reported missing.
    let (document, _) = table.index(&DOCUMENT_COLUMNS);
    let (error, _) = table.index(&ERROR_COLUMN);
    let columns = Columns::of(&indexes, error[0], &document);
    let mut record = csv::ByteRecord::new();
    while table.next_record(&mut record)? {
        tally.rows += 1;
        let row = ItemRow::read(&record, &columns);
        if row.date_unreadable {
            tally.unreadable_dates += 1;
        }
        if !filters.include_copilot && row.item.class.as_deref().is_some_and(is_copilot_class) {
            tally.copilot += 1;
            continue;
        }
        if !filters.matches(&row) {
            continue;
        }
        tally.matched += 1;
        if row.kind == KeyKind::Hash {
            tally.hash_rows += 1;
        }
        each(row)?;
    }
    Ok(())
}

/// The indexes of the items entries (`Items_N_*.csv` or `Items_N-*.csv`),
/// by `N` as a number; `None` when two have one `N`, in either form, since
/// nothing then says which file's rows come first.
fn item_files(names: &[String]) -> Option<Vec<usize>> {
    // By the number's digits without leading zeros: shorter is smaller,
    // and digits of one length compare as text, at any length.
    let mut files: Vec<(usize, &str, usize)> = names
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let base = name.rsplit('/').next().unwrap_or(name);
            let digits = super::items_file_number(base)?.trim_start_matches('0');
            Some((digits.len(), digits, index))
        })
        .collect();
    files.sort();
    if files.windows(2).any(|pair| pair[0].1 == pair[1].1) {
        return None;
    }
    Some(files.into_iter().map(|(_, _, index)| index).collect())
}

/// One unique item: the first row's fields, the rows counted, and the
/// distinct locations they are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniqueAgg {
    pub first: SlimItem,
    pub kind: KeyKind,
    pub copies: u64,
    /// Interned `Location ID`s; sorted and distinct up to `distinct`, and
    /// after `finish`.
    locations: Vec<u32>,
    distinct: usize,
}

impl UniqueAgg {
    /// The number of distinct locations; exact after `Dedup::finish`.
    pub fn location_count(&self) -> usize {
        self.locations.len()
    }

    /// Adds a location, sorting and removing repeats whenever the list has
    /// doubled since the last time, so that the time spent stays
    /// proportional to the copies and the memory to twice the distinct
    /// locations.
    fn add_location(&mut self, location: u32) {
        self.locations.push(location);
        if self.locations.len() >= 2 * self.distinct.max(8) {
            self.compact();
        }
    }

    fn compact(&mut self) {
        self.locations.sort_unstable();
        self.locations.dedup();
        self.distinct = self.locations.len();
    }
}

/// The unique items of a pass, keyed as section 4.8 says.
#[derive(Debug)]
pub struct Dedup {
    /// By kind and key, so that an Internet message ID and an Immutable
    /// ID with the same text stay two items.
    items: HashMap<(KeyKind, Box<str>), UniqueAgg>,
    locations: HashMap<Box<str>, u32>,
    max_unique: usize,
    hash_keys: usize,
}

impl Dedup {
    pub fn new(max_unique: usize) -> Self {
        Self {
            items: HashMap::new(),
            locations: HashMap::new(),
            max_unique,
            hash_keys: 0,
        }
    }

    /// Unique items keyed by hash.
    pub fn hash_keys(&self) -> usize {
        self.hash_keys
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Unique items by what they are keyed by: Internet message ID,
    /// Immutable ID, hash. The last two are the weaker keys.
    pub fn by_kind(&self) -> [usize; 3] {
        let mut counts = [0usize; 3];
        for (kind, _) in self.items.keys() {
            counts[match kind {
                KeyKind::InternetMessageId => 0,
                KeyKind::ImmutableId => 1,
                KeyKind::Hash => 2,
            }] += 1;
        }
        counts
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Counts `row` as a copy of its item. A new item past `max_unique` is
    /// `TooManyUnique`.
    pub fn add(&mut self, row: ItemRow) -> Result<()> {
        let location = row
            .location
            .as_deref()
            .map(|id| self.intern(id))
            .transpose()?;
        let key = (row.kind, row.key.into_boxed_str());
        let agg = match self.items.get_mut(&key) {
            Some(agg) => agg,
            None => {
                if self.items.len() >= self.max_unique {
                    return Err(PurviewError::TooManyUnique(self.max_unique));
                }
                if row.kind == KeyKind::Hash {
                    self.hash_keys += 1;
                }
                self.items.entry(key).or_insert(UniqueAgg {
                    first: row.item,
                    kind: row.kind,
                    copies: 0,
                    locations: Vec::new(),
                    distinct: 0,
                })
            }
        };
        agg.copies = agg.copies.saturating_add(1);
        if let Some(location) = location {
            agg.add_location(location);
        }
        Ok(())
    }

    fn intern(&mut self, id: &str) -> Result<u32> {
        if let Some(index) = self.locations.get(id) {
            return Ok(*index);
        }
        // Past the index range, distinct locations would be counted as one.
        let index = u32::try_from(self.locations.len()).map_err(|_| {
            PurviewError::message("the report names more distinct locations than can be counted")
        })?;
        self.locations.insert(id.into(), index);
        Ok(index)
    }

    /// The unique items, by date (items without one last), then key.
    pub fn finish(self) -> Vec<(Box<str>, UniqueAgg)> {
        let mut items: Vec<(Box<str>, UniqueAgg)> = self
            .items
            .into_iter()
            .map(|((_, key), mut agg)| {
                agg.compact();
                (key, agg)
            })
            .collect();
        items.sort_by(|(a_key, a), (b_key, b)| {
            (a.first.date.is_none(), a.first.date, a_key, a.kind).cmp(&(
                b.first.date.is_none(),
                b.first.date,
                b_key,
                b.kind,
            ))
        });
        items
    }
}

/// A unique item as a record.
pub fn unique_record(key: &str, agg: &UniqueAgg) -> Value {
    let mut record = item_record(key, agg.kind, &agg.first);
    record["copies"] = json!(agg.copies);
    record["locations"] = json!(agg.location_count());
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,\
                          Subject/Title,Conversation name,Conversation type,Recipient count,\
                          Workload,Has attachment,Location ID";

    fn rows(text: &str) -> Vec<ItemRow> {
        let mut table = Table::new(
            text.as_bytes(),
            "Items",
            super::super::csvread::DEFAULT_RECORD_BYTES,
        )
        .unwrap();
        let (indexes, _) = table.index(&COLUMNS);
        let (document, _) = table.index(&DOCUMENT_COLUMNS);
        let columns = Columns::of(&indexes, None, &document);
        let mut record = csv::ByteRecord::new();
        let mut out = Vec::new();
        while table.next_record(&mut record).unwrap() {
            out.push(ItemRow::read(&record, &columns));
        }
        out
    }

    fn one(line: &str) -> ItemRow {
        rows(&format!("{HEADER}\n{line}\n")).remove(0)
    }

    #[test]
    fn a_document_link_keeps_scheme_host_and_path_only() {
        assert_eq!(
            link_without_query("https://user:pw@contoso.sharepoint.example/a%20b.docx?$filter=x#f"),
            "https://contoso.sharepoint.example/a%20b.docx"
        );
        assert_eq!(link_without_query("not a link ?x=1"), "not a link ?x=1");
        assert_eq!(
            link_without_query("ftp://contoso.example/a?b"),
            "ftp://contoso.example/a?b"
        );
    }

    #[test]
    fn created_prefers_doc_date_created_and_falls_back_to_created() {
        let text = "Item class,Created,Doc date created\n\
                    IPM.File,2026-07-01 08:00:00Z,2026-05-01 09:30:00Z\n\
                    IPM.File,2026-07-02 08:00:00Z,\n\
                    IPM.File,,\n";
        let rows = rows(text);
        let created = |at: usize| rows[at].document.record()["created"].clone();
        assert_eq!(created(0), json!("2026-05-01T09:30:00Z"));
        assert_eq!(created(1), json!("2026-07-02T08:00:00Z"));
        assert_eq!(created(2), Value::Null);
    }

    #[test]
    fn a_document_row_gives_its_document_fields() {
        let sha = "AB".repeat(32);
        let text = format!(
            "Item class,Workload,File name,File extension,Original path,SPO document link,\
             Doc authors,Created,Last modified time,Native SHA 256\n\
             IPM.File,SharePoint,Plan.docx,docx,/personal/alex/Documents/Plan.docx,\
             https://contoso-my.sharepoint.example/personal/alex_contoso_example/Plan.docx,Alex Example,\
             2026-07-01 08:15:00Z,not a date,{sha}\n\
             IPM.File,SharePoint,,,,,,,,abc\n"
        );
        let rows = rows(&text);
        let document = &rows[0].document;
        assert_eq!(document.file_name.as_deref(), Some("Plan.docx"));
        assert_eq!(document.file_extension.as_deref(), Some("docx"));
        assert_eq!(
            document.original_path.as_deref(),
            Some("/personal/alex/Documents/Plan.docx")
        );
        assert_eq!(document.authors.as_deref(), Some("Alex Example"));
        assert_eq!(document.record()["created"], json!("2026-07-01T08:15:00Z"));
        // A time that does not read as a date is null, as `date` is.
        assert_eq!(document.record()["modified"], Value::Null);
        assert_eq!(
            document.native_sha256.as_deref(),
            Some(&*sha.to_lowercase())
        );
        // A hash that is not 64 hexadecimal digits is not kept.
        assert_eq!(rows[1].document, DocumentFields::default());
        assert_eq!(rows[1].document.record(), DocumentFields::empty_record());
        // A mail report without the columns reads as before.
        assert_eq!(
            one("<m1@contoso.example>,IMM1,IPM.Note,,,S,,,1,Exchange,True,L1").document,
            DocumentFields::default()
        );
    }

    #[test]
    fn the_key_prefers_the_internet_message_id_then_the_immutable_id_then_a_hash() {
        let row = one("<m1@contoso.example>,IMM1,IPM.Note,2026-07-01 08:15:00Z,a@contoso.example,S,,,1,Exchange,True,L1");
        assert_eq!(row.key, "<m1@contoso.example>");
        assert_eq!(row.kind, KeyKind::InternetMessageId);
        let row =
            one(",IMM1,IPM.Note,2026-07-01 08:15:00Z,a@contoso.example,S,,,1,Exchange,True,L1");
        assert_eq!(row.key, "IMM1");
        assert_eq!(row.kind, KeyKind::ImmutableId);
        let row = one(",,IPM.Note,2026-07-01 08:15:00Z,a@contoso.example,S,C,,1,Exchange,True,L1");
        assert_eq!(row.kind, KeyKind::Hash);
        let expected = crate::download::hex(&Sha256::digest(
            br#"["IPM.Note","2026-07-01 08:15:00Z","a@contoso.example","S","C"]"#,
        ));
        assert_eq!(row.key, expected);
        // A separator inside a field cannot make two items one.
        let a = one(",,IPM.Note,2026-07-01 08:15:00Z,a@contoso.example,A|B,C,,1,Exchange,True,L1");
        let b = one(",,IPM.Note,2026-07-01 08:15:00Z,a@contoso.example,A,B|C,,1,Exchange,True,L1");
        assert_ne!(a.key, b.key);
    }

    #[test]
    fn fields_are_read_and_teams_messages_take_their_conversation_name() {
        let row = one(",IMM2,IPM.SkypeTeams.Message,2026-07-02 09:00:00Z,\"Alex <ALEX@Contoso.example>\",,Orders chat,Group,3,Exchange,false,L2");
        let item = &row.item;
        assert_eq!(item.title.as_deref(), Some("Orders chat"));
        assert_eq!(item.recipient_count, Some(3));
        assert_eq!(item.has_attachment, Some(false));
        assert_eq!(item.conversation_type.as_deref(), Some("Group"));
        assert_eq!(item.date.unwrap().to_rfc3339(), "2026-07-02T09:00:00+00:00");
        assert_eq!(row.location.as_deref(), Some("L2"));
        let record = row.record();
        assert_eq!(record["senderDomain"], "contoso.example");
        assert_eq!(record["date"], "2026-07-02T09:00:00Z");
        assert_eq!(record["locationId"], "L2");
    }

    #[test]
    fn fractions_of_a_second_are_kept() {
        let row =
            one(",IMM5,IPM.Note,2026-07-02T09:00:00.5Z,a@contoso.example,S,,,1,Exchange,True,L1");
        assert_eq!(row.record()["date"], "2026-07-02T09:00:00.500Z");
    }

    #[test]
    fn an_unreadable_date_is_none_and_counted() {
        let row = one(",IMM3,IPM.Note,yesterday,a@contoso.example,S,,,x,Exchange,maybe,L1");
        assert!(row.item.date.is_none());
        assert!(row.date_unreadable);
        assert_eq!(row.item.recipient_count, None);
        assert_eq!(row.item.has_attachment, None);
    }

    #[test]
    fn sender_addresses_and_domains() {
        assert_eq!(
            sender_address("Alex <ALEX@Contoso.example>"),
            "alex@contoso.example"
        );
        assert_eq!(sender_address(" b@fabrikam.example "), "b@fabrikam.example");
        assert_eq!(
            sender_domain("b@fabrikam.example").as_deref(),
            Some("fabrikam.example")
        );
        assert_eq!(sender_domain("19:abc@thread.v2"), None);
        assert_eq!(sender_domain("Alex Example"), None);
        // A list of addresses, as Teams file items have (Observed).
        assert_eq!(sender_domain("a@contoso.example; b@fabrik"), None);
        assert_eq!(
            sender_domain("Alex <alex@contoso.example>; Bea <bea@fabrikam.example>"),
            None
        );
    }

    fn filtered(filters: &Filters) -> Vec<String> {
        rows(&format!(
            "{HEADER}\n\
             <m1@contoso.example>,,IPM.Note,2026-07-01 00:00:00Z,a@contoso.example,Orders,,,1,Exchange,True,L1\n\
             <m2@contoso.example>,,IPM.Note.SMIME,2026-07-02 23:59:59Z,Bea <b@fabrikam.example>,Invoices,,,1,Exchange,True,L1\n\
             ,IMM3,IPM.SkypeTeams.Message,2026-07-03 12:00:00Z,19:x@thread.v2,,Orders chat,Group,2,Exchange,False,L2\n\
             ,IMM4,IPM.Note,,c@contoso.example,Orders,,,1,SharePoint,False,L3\n"
        ))
        .into_iter()
        .filter(|row| filters.matches(row))
        .map(|row| row.key)
        .collect()
    }

    #[test]
    fn date_filters_are_inclusive_days_and_drop_rows_without_a_date() {
        let day = |text| NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap();
        let filters = Filters {
            since: Some(day("2026-07-01")),
            until: Some(day("2026-07-02")),
            ..Filters::default()
        };
        assert_eq!(
            filtered(&filters),
            vec!["<m1@contoso.example>", "<m2@contoso.example>"]
        );
        let filters = Filters {
            since: Some(day("2026-07-03")),
            ..Filters::default()
        };
        assert_eq!(filtered(&filters), vec!["IMM3"]);
    }

    #[test]
    fn the_subject_filter_reads_the_subject_or_the_conversation_name() {
        let filters = Filters {
            subject: Some(Regex::new("^Orders").unwrap()),
            ..Filters::default()
        };
        assert_eq!(
            filtered(&filters),
            vec!["<m1@contoso.example>", "IMM3", "IMM4"]
        );
    }

    #[test]
    fn case_is_ignored_beyond_ascii() {
        let row = one(",IMM9,IPM.Équipe,,a@contoso.example,S,,,1,Équipe,True,L1");
        let filters = Filters {
            class_prefix: Some("ipm.équipe".into()),
            workload: Some("équipe".into()),
            ..Filters::default()
        };
        assert!(filters.matches(&row));
    }

    #[test]
    fn copilot_classes_are_told_by_their_prefix_ignoring_case() {
        for (class, copilot) in [
            ("IPM.SkypeTeams.Message.Copilot.BizChat", true),
            ("ipm.skypeteams.message.copilot.excel", true),
            ("IPM.SkypeTeams.Message.Copilot", true),
            ("IPM.SkypeTeams.Message", false),
            ("IPM.SkypeTeams.Message.CopilotX", false),
            // As long as the prefix, or longer with a dot where it ends.
            ("IPM.SkypeTeams.Message.Xxxxxxx", false),
            ("IPM.SkypeTeams.Message.Xxxxxxx.BizChat", false),
            ("IPM.Note", false),
            ("", false),
            (" IPM.SkypeTeams.Message.Copilot.BizChat ", true),
        ] {
            assert_eq!(is_copilot_class(class), copilot, "{class}");
        }
    }

    #[test]
    fn class_sender_and_workload_filters() {
        let filters = Filters {
            class_prefix: Some("ipm.note".into()),
            ..Filters::default()
        };
        assert_eq!(
            filtered(&filters),
            vec!["<m1@contoso.example>", "<m2@contoso.example>", "IMM4"]
        );
        let filters = Filters {
            senders: vec!["b@fabrikam.example".into()],
            ..Filters::default()
        };
        assert_eq!(filtered(&filters), vec!["<m2@contoso.example>"]);
        let filters = Filters {
            exclude_senders: vec!["a@contoso.example".into(), "c@contoso.example".into()],
            ..Filters::default()
        };
        assert_eq!(filtered(&filters), vec!["<m2@contoso.example>", "IMM3"]);
        let filters = Filters {
            workload: Some("sharepoint".into()),
            ..Filters::default()
        };
        assert_eq!(filtered(&filters), vec!["IMM4"]);
    }

    #[test]
    fn the_sender_domain_filter_matches_the_domain_and_never_a_thread() {
        let filters = Filters {
            sender_domains: vec!["contoso.example".into()],
            ..Filters::default()
        };
        assert_eq!(filtered(&filters), vec!["<m1@contoso.example>", "IMM4"]);
        let filters = Filters {
            sender_domains: vec!["fabrikam.example".into(), "thread.v2".into()],
            ..Filters::default()
        };
        // `Name <addr>` gives the address's domain; a thread id has none.
        assert_eq!(filtered(&filters), vec!["<m2@contoso.example>"]);
        let row = one(",IMM9,IPM.Note,,A@CONTOSO.EXAMPLE,S,,,1,Exchange,True,L1");
        let filters = Filters {
            sender_domains: vec!["contoso.example".into()],
            ..Filters::default()
        };
        assert!(filters.matches(&row));
        let row =
            one(",IMM9,IPM.Note,,a@contoso.example; b@contoso.example,S,,,1,Exchange,True,L1");
        assert!(!filters.matches(&row));
    }

    #[test]
    fn the_subject_filter_reads_a_teams_rows_title() {
        let row = one(
            ",IMM9,IPM.SkypeTeams.Message,,19:x@thread.v2,Orders go live today,,Group,1,Exchange,False,L1",
        );
        let filters = Filters {
            subject: Some(Regex::new("go live").unwrap()),
            ..Filters::default()
        };
        assert!(filters.matches(&row));
    }

    #[test]
    fn copies_and_distinct_locations_are_counted_per_item() {
        let all = rows(&format!(
            "{HEADER}\n\
             <m1@contoso.example>,,IPM.Note,2026-07-02 08:00:00Z,a@contoso.example,S,,,1,Exchange,True,L1\n\
             <m1@contoso.example>,,IPM.Note,2026-07-02 08:00:00Z,a@contoso.example,S,,,1,Exchange,True,L2\n\
             <m1@contoso.example>,,IPM.Note,2026-07-02 08:00:00Z,a@contoso.example,S,,,1,Exchange,True,L1\n\
             ,,IPM.Note,2026-07-01 08:00:00Z,a@contoso.example,T,,,1,Exchange,True,\n"
        ));
        let mut dedup = Dedup::new(10);
        for row in all {
            dedup.add(row).unwrap();
        }
        assert_eq!(dedup.hash_keys(), 1);
        let items = dedup.finish();
        assert_eq!(items.len(), 2);
        // By date: the hash-keyed item of 1 July first.
        assert_eq!(items[0].1.kind, KeyKind::Hash);
        assert_eq!(items[0].1.copies, 1);
        assert_eq!(items[0].1.location_count(), 0);
        assert_eq!(&*items[1].0, "<m1@contoso.example>");
        assert_eq!(items[1].1.copies, 3);
        assert_eq!(items[1].1.location_count(), 2);
        let record = unique_record(&items[1].0, &items[1].1);
        assert_eq!(record["copies"], 3);
        assert_eq!(record["locations"], 2);
    }

    #[test]
    fn many_locations_in_any_order_are_counted_once_each() {
        let mut dedup = Dedup::new(10);
        let mut text = format!("{HEADER}\n");
        for round in 0..3 {
            for n in 0..100 {
                let n = if round == 1 { 99 - n } else { n };
                text.push_str(&format!(
                    ",IMM1,IPM.Note,,a@contoso.example,S,,,1,Exchange,True,L{n}\n"
                ));
            }
        }
        for row in rows(&text) {
            dedup.add(row).unwrap();
        }
        let items = dedup.finish();
        assert_eq!(items[0].1.copies, 300);
        assert_eq!(items[0].1.location_count(), 100);
    }

    #[test]
    fn the_same_text_as_two_kinds_of_key_is_two_items() {
        let mut dedup = Dedup::new(10);
        for row in rows(&format!(
            "{HEADER}\nSAME,,IPM.Note,,a@contoso.example,S,,,1,Exchange,True,L1\n\
             ,SAME,IPM.Note,,a@contoso.example,T,,,1,Exchange,True,L2\n"
        )) {
            dedup.add(row).unwrap();
        }
        let items = dedup.finish();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].1.kind, KeyKind::InternetMessageId);
        assert_eq!(items[1].1.kind, KeyKind::ImmutableId);
    }

    #[test]
    fn a_new_item_past_max_unique_is_refused_and_a_copy_is_not() {
        let all = rows(&format!(
            "{HEADER}\n\
             ,IMM1,IPM.Note,,a@contoso.example,S,,,1,Exchange,True,L1\n\
             ,IMM1,IPM.Note,,a@contoso.example,S,,,1,Exchange,True,L2\n\
             ,IMM2,IPM.Note,,a@contoso.example,S,,,1,Exchange,True,L1\n"
        ));
        let mut dedup = Dedup::new(1);
        let mut all = all.into_iter();
        dedup.add(all.next().unwrap()).unwrap();
        dedup.add(all.next().unwrap()).unwrap();
        let error = dedup.add(all.next().unwrap()).unwrap_err();
        assert_eq!(error.metadata().0, "TooManyUnique");
    }

    #[test]
    fn item_files_are_ordered_by_their_number() {
        let names: Vec<String> = [
            "Items_10_2026.csv",
            "Locations-1.csv",
            "Items_2_2026.csv",
            "x/Items_0_2026.CSV",
            "Items_a_2026.csv",
            "Items_100000000000000000000_2026.csv",
            "Items_20000000000000000000_2026.csv",
            "Items_003_2026.csv",
        ]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
        assert_eq!(item_files(&names), Some(vec![3, 2, 7, 0, 6, 5]));
    }

    #[test]
    fn item_files_of_an_add_are_ordered_and_repeats_refused() {
        let of = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
            item_files(&names)
        };
        assert_eq!(
            of(&["Items_10-2026.csv", "Items_2-2026.CSV", "Items_1_2026.csv"]),
            Some(vec![2, 1, 0])
        );
        assert_eq!(of(&["Items_1-a.csv", "Items_1_a.csv"]), None);
        assert_eq!(of(&["Items_1-a.csv", "Items_1-b.csv"]), None);
        assert_eq!(of(&["Items_1_a.csv", "x/Items_01_b.csv"]), None);
        assert_eq!(of(&["Items_1-a.csv", "Items_1.csv"]), Some(vec![0]));
    }
}

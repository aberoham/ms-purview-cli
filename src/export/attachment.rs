//! `export attachment` (`docs/SPEC.md` sections 3.5 and 4.12): one attachment
//! of one item, a `.msg` or an item of a `.pst` file, in an export's zip,
//! or of a message attached to it, written into a directory the person names, so that an item `export read` could not read (`attachmentOnly`,
//! say) can be looked at. Local: no sign-in and no network.
//!
//! Every kind is written, with no refusal by kind (the maintainer's
//! decision of 15 December 2026): attachments are images, PDFs, Office
//! files, archives and, from outside senders, programs. The file is named
//! from the entry or, for a PST item, whose file's name can hold a mailbox's
//! address, the place of its file and its id, and the index, never from the attachment's own name: its
//! extension is that of a kind `kind_of` recognises from the bytes (an
//! image, a PDF or plain text), else the last extension of the
//! attachment's name when it is 1 to 16 ASCII letters and digits, as
//! `export document` names a file, else none (`extensionKept: false`). A
//! name whose extension is a shortcut's, a theme's or a search or library
//! description's (`untrusted_file::acts_when_shown_in_folder`) gives none
//! either, since a folder view acts on those merely by showing them. It
//! is created new, never replacing a file, and marked as coming from
//! elsewhere where the platform has a marker
//! (`untrusted_file::mark_origin`); a marker that cannot be set is a
//! warning, never a failure. No kind is safe to open as such, so every
//! result says to look at the file raw before anything opens it, names the
//! kinds that act when shown or opened, flags a file whose written or own
//! extension is one of them (`activeKind`), and for a PDF names the
//! active-content markers found in it.

use std::io::Write;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::commands::Produced;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::export::index::{unreadable_zip, Parts};
use crate::export::join::{is_pst_file, item_file_stem};
use crate::export::untrusted_file::{
    self, acts_when_shown, acts_when_shown_in_folder, last_extension, mark_origin,
    origin_mark_warning, type_acts_when_opened, ACTIVE_KIND_WARNING, FOLDER_KIND_WARNING,
};
use crate::msg::{self, AttachmentData};
use crate::output::{sanitize, OutputFormat, OutputOptions};
use crate::pst::{self, Pst, PstError};
use crate::zipread::{ZipLimits, ZipReader, EXPORT_ZIP_ENTRIES, MAX_RATIO};

/// What `export attachment` was asked for, checked.
#[derive(Debug, Clone)]
pub struct AttachmentRequest {
    pub zip: PathBuf,
    /// The `.msg` or `.pst` entry, as `export read` gives it in `entry`.
    pub entry: String,
    /// The item of a `.pst` entry, and of no other.
    pub item: Option<u32>,
    /// The attachment's index in the record's `attachments`, after that of
    /// each message, attached one to another, that holds it; empty only when
    /// the item has one attachment.
    pub index: Vec<usize>,
    pub out: PathBuf,
    pub max_entry_bytes: u64,
}

/// A kind of content recognised by its leading bytes, which gives the
/// written file its extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Png,
    Jpeg,
    Gif,
    Bmp,
    Webp,
    Tiff,
    Pdf,
    Text,
}

impl Kind {
    fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Webp => "webp",
            Self::Tiff => "tiff",
            Self::Pdf => "pdf",
            Self::Text => "txt",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG image",
            Self::Jpeg => "JPEG image",
            Self::Gif => "GIF image",
            Self::Bmp => "BMP image",
            Self::Webp => "WebP image",
            Self::Tiff => "TIFF image",
            Self::Pdf => "PDF document",
            Self::Text => "UTF-8 text",
        }
    }
}

/// The PDF names that mark active content: script, actions run on opening
/// or on a form, launching a program, and embedded files (Docs: ISO
/// 32000-1, sections 12.6 and 7.11.4).
const PDF_ACTIVE: [&str; 7] = [
    "/JavaScript",
    "/JS",
    "/OpenAction",
    "/AA",
    "/Launch",
    "/EmbeddedFile",
    "/EmbeddedFiles",
];

/// The active-content markers found in a PDF's bytes as written. Markers
/// inside compressed object streams are not seen, so an empty list proves
/// nothing.
pub(crate) fn pdf_markers(data: &[u8]) -> Vec<&'static str> {
    PDF_ACTIVE
        .iter()
        .copied()
        .filter(|marker| {
            let marker = marker.as_bytes();
            data.windows(marker.len()).enumerate().any(|(at, window)| {
                // A name ends at white space, a delimiter or the end of the
                // data (ISO 32000-1, section 7.3.5), so `/JS` is not found
                // inside `/JSON` or `/JS_config`.
                window == marker
                    && data.get(at + marker.len()).is_none_or(|next| {
                        next.is_ascii_whitespace() || b"()<>[]{}/%\0".contains(next)
                    })
            })
        })
        .collect()
}

/// What the person or agent is told about the file written.
fn caution(pdf: bool, markers: &[&str]) -> String {
    untrusted_file::caution("a colleague or an outside sender", pdf, markers)
}

/// The longest extension taken from an attachment's name, as for a
/// document's entry (`join::document_file_name`).
const NAME_EXTENSION_MAX: usize = 16;

/// The extension of the file written, and the attachment's own extension.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Extensions {
    /// From the kind found, else from the name when it passes the narrow
    /// rule and is not a folder kind, else `None`.
    written: Option<String>,
    /// What follows the last dot of the attachment's name, lower-cased,
    /// after trailing dots and white space, which Windows drops from a
    /// file name; for warnings only.
    own: Option<String>,
    /// Whether the file has no extension because the extension it would
    /// have, or the attachment's own, is a kind a folder view acts on
    /// merely by showing it.
    folder_kind: bool,
}

impl Extensions {
    fn of(kind: Option<Kind>, name: Option<&str>) -> Self {
        // The written extension comes from the name as given, so that
        // `setup.exe. ` gets none; the trimmed name serves only `own`.
        let from_name = name
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, extension)| extension)
            .filter(|extension| {
                (1..=NAME_EXTENSION_MAX).contains(&extension.len())
                    && extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
            });
        let own = name.and_then(last_extension);
        let candidate = match kind {
            Some(kind) => Some(kind.extension()),
            None => from_name,
        };
        // A recognised kind's extension is never a folder kind, so text
        // named `.url` is still written as `.txt`.
        let folder_kind = match candidate {
            Some(extension) => acts_when_shown_in_folder(extension),
            None => own.as_deref().is_some_and(acts_when_shown_in_folder),
        };
        let written = candidate.filter(|_| !folder_kind).map(str::to_owned);
        Self {
            written,
            own,
            folder_kind,
        }
    }

    /// Whether either extension is a kind that acts when shown or opened.
    fn active(&self) -> bool {
        [&self.written, &self.own]
            .into_iter()
            .flatten()
            .any(|extension| acts_when_shown(extension))
    }
}

/// The kind of `data`, from its leading bytes, or `None` for anything
/// else: executables, scripts, archives and office files among them.
/// Text is UTF-8 with no control character but tab, line feed, carriage
/// return and form feed, script source starting `#!` included, so that a
/// script is written as `.txt`.
fn kind_of(data: &[u8]) -> Option<Kind> {
    let starts = |magic: &[u8]| data.starts_with(magic);
    if starts(b"\x89PNG\r\n\x1a\n") {
        return Some(Kind::Png);
    }
    if starts(b"\xff\xd8\xff") {
        return Some(Kind::Jpeg);
    }
    if starts(b"GIF87a") || starts(b"GIF89a") {
        return Some(Kind::Gif);
    }
    // `BM`, then at offset 14 the size of a known bitmap information
    // header (12, 40, 52, 56, 108 or 124 bytes), so that text starting
    // "BM" is not taken for an image.
    if starts(b"BM") && data.len() >= 18 {
        let header = u32::from_le_bytes([data[14], data[15], data[16], data[17]]);
        if matches!(header, 12 | 40 | 52 | 56 | 108 | 124) {
            return Some(Kind::Bmp);
        }
    }
    if data.len() >= 12 && starts(b"RIFF") && &data[8..12] == b"WEBP" {
        return Some(Kind::Webp);
    }
    if starts(b"II*\0") || starts(b"MM\0*") {
        return Some(Kind::Tiff);
    }
    if starts(b"%PDF-") {
        return Some(Kind::Pdf);
    }
    let text = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let printable = std::str::from_utf8(text).is_ok_and(|text| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r' | '\x0c'))
    });
    printable.then_some(Kind::Text)
}

pub fn run(env: &mut Env, output: &OutputOptions, request: &AttachmentRequest) -> Result<Produced> {
    let out = checked_out(&request.out)?;
    let mut parts = Parts::default();
    let Found {
        stem,
        index,
        attachment,
    } = read_attachment(request, &mut parts)?;
    let kind = kind_of(&attachment.data);
    let extensions = Extensions::of(kind, attachment.info.name.as_deref());
    // Joined by hyphens, since what follows a dot reads as an extension.
    let joined = path_text(&index, "-");
    let file_name = match &extensions.written {
        Some(extension) => format!("{stem}-attachment-{joined}.{extension}"),
        None => format!("{stem}-attachment-{joined}"),
    };
    let path = out.join(file_name);
    write_new(&path, &attachment.data, "attachment")?;
    let origin_mark = mark_origin(&path);
    let sha256 = hex(&Sha256::digest(&attachment.data));
    let pdf = kind == Some(Kind::Pdf);
    let markers = if pdf {
        pdf_markers(&attachment.data)
    } else {
        Vec::new()
    };
    let caution = caution(pdf, &markers);
    let active_kind = extensions.active()
        || attachment
            .info
            .content_type
            .as_deref()
            .is_some_and(type_acts_when_opened);
    let warnings = warnings(kind, &extensions, active_kind, &origin_mark);
    let label = kind.map(Kind::label);
    let result = json!({
        "entry": request.entry,
        "item": request.item.map(|item| format!("{item:08x}")),
        "index": match index[..] {
            [index] => json!(index),
            _ => json!(path_text(&index, ".")),
        },
        "attachmentName": attachment.info.name,
        "declaredType": attachment.info.content_type,
        "type": label,
        "size": attachment.data.len(),
        "sha256": sha256,
        "path": path.to_string_lossy(),
        "extensionKept": extensions.written.is_some(),
        "originMark": origin_mark,
        "activeKind": active_kind,
        "activeContent": pdf.then_some(&markers),
        "caution": caution,
        "warnings": warnings,
    });
    // Written on success only: a failure under --json leaves stderr empty.
    for warning in parts.warnings() {
        let _ = writeln!(env.stderr, "warning: {warning}");
    }
    for warning in &warnings {
        let _ = writeln!(env.stderr, "warning: {warning}");
    }
    let _ = writeln!(env.stderr, "warning: {caution}");
    if output.format == OutputFormat::Json {
        return Ok(Produced::success(Some(output.untrusted_json_value(
            result,
            1,
            &env.redactor,
        )?)));
    }
    let shown = sanitize(&path.to_string_lossy());
    writeln!(
        env.stdout,
        "wrote {shown} ({}, {} bytes, SHA-256 {sha256})",
        label.unwrap_or("kind not recognised"),
        attachment.data.len()
    )?;
    Ok(Produced::success(None))
}

/// The warnings of a file written: fixed text, since the attachment's name
/// and extension are the sender's and are not repeated.
fn warnings(
    kind: Option<Kind>,
    extensions: &Extensions,
    active_kind: bool,
    origin_mark: &serde_json::Value,
) -> Vec<String> {
    let mut warnings = Vec::new();
    match (kind, &extensions.written) {
        _ if extensions.folder_kind => warnings.push(FOLDER_KIND_WARNING.to_owned()),
        (Some(_), _) => {}
        (None, Some(_)) => warnings.push(
            "the attachment's kind was not recognised from its bytes, so the file has the \
             extension of the attachment's own name, which may not match its content"
                .to_owned(),
        ),
        (None, None) => warnings.push(
            "the attachment's kind was not recognised from its bytes and its name has no \
             extension of 1 to 16 letters and digits, so the file is written with no extension"
                .to_owned(),
        ),
    }
    if active_kind {
        warnings.push(ACTIVE_KIND_WARNING.to_owned());
    }
    warnings.extend(origin_mark_warning(origin_mark));
    warnings
}

/// A path of indexes, as `--index` takes it when `separator` is a dot.
fn path_text(path: &[usize], separator: &str) -> String {
    let path: Vec<String> = path.iter().map(usize::to_string).collect();
    path.join(separator)
}

/// The attachment read.
struct Found {
    /// The start of the local file's name.
    stem: String,
    index: Vec<usize>,
    attachment: AttachmentData,
}

/// Why an attachment gives no content, in either format.
enum Refused {
    /// The item cannot be read, and why.
    Item(String),
    /// The message has no attachment at that index; holds how many it has.
    NoSuchAttachment(usize),
    NotAMessage,
    Embedded,
    NoData,
}

impl From<msg::AttachmentError> for Refused {
    fn from(error: msg::AttachmentError) -> Self {
        use msg::AttachmentError as Error;
        match error {
            Error::Msg(error) => Self::Item(format!(
                "the item cannot be read as a .msg ({})",
                error.code()
            )),
            Error::NoSuchAttachment(count) => Self::NoSuchAttachment(count),
            Error::NotAMessage => Self::NotAMessage,
            Error::Embedded => Self::Embedded,
            Error::NoData => Self::NoData,
        }
    }
}

impl From<pst::AttachmentError> for Refused {
    fn from(error: pst::AttachmentError) -> Self {
        use pst::AttachmentError as Error;
        match error {
            Error::Pst(error) => Self::Item(match error {
                PstError::Unreadable(why) | PstError::Unsupported(why) => {
                    format!("the item cannot be read from the PST file: {why}")
                }
                PstError::TooLarge => "the item is larger than --max-entry-bytes allows".to_owned(),
                PstError::Io(kind) => format!("the PST file cannot be read: {kind}"),
            }),
            Error::NoSuchAttachment(count) => Self::NoSuchAttachment(count),
            Error::NotAMessage => Self::NotAMessage,
            Error::Embedded => Self::Embedded,
            Error::NoData => Self::NoData,
        }
    }
}

impl From<PstError> for Refused {
    fn from(error: PstError) -> Self {
        pst::AttachmentError::Pst(error).into()
    }
}

impl Refused {
    /// The command's error, for the attachment at `index` asked for.
    fn error(self, index: &[usize]) -> PurviewError {
        PurviewError::message(match self {
            Self::Item(message) => message,
            Self::NoSuchAttachment(0) => match index.len() {
                0 | 1 => "the item has no attachment; open the file the entry names to look at it"
                    .to_owned(),
                _ => "--index leads to a message with no attachment".to_owned(),
            },
            Self::NoSuchAttachment(count) => {
                let last = count - 1;
                let has = format!(
                    "has {count} attachment{}",
                    if count == 1 { "" } else { "s" }
                );
                match index.len() {
                    0 | 1 => format!("--index must be from 0 to {last}: the item {has}"),
                    _ => format!(
                        "a number in --index is too high: the message it is for {has}, so it \
                         must be from 0 to {last}"
                    ),
                }
            }
            Self::NotAMessage => "--index leads through an attachment that is a file, or a \
                                  message that is not in the item, and has no attachments of its \
                                  own"
            .to_owned(),
            Self::Embedded if index.len() > msg::ATTACHED_LEVELS => {
                "the attachment is a message, not a file, and deeper than is read".to_owned()
            }
            Self::Embedded => format!(
                "the attachment is a message, not a file: export read gives its text, in the \
                 attachment's message; name one of its own attachments with --index {}.<N>",
                path_text(index, ".")
            ),
            Self::NoData => {
                "the attachment holds no data (it may be a link to a file elsewhere)".to_owned()
            }
        })
    }
}

/// The index to read: the one asked for, or the item's one attachment.
fn chosen(asked: &[usize], count: impl FnOnce() -> Result<usize>) -> Result<Vec<usize>> {
    if !asked.is_empty() {
        return Ok(asked.to_vec());
    }
    match count()? {
        0 => Err(Refused::NoSuchAttachment(0).error(asked)),
        1 => Ok(vec![0]),
        count => Err(PurviewError::message(format!(
            "the item has {count} attachments; choose one with --index, from 0 to {}, in the \
             order export read lists them",
            count - 1
        ))),
    }
}

/// Reads the attachment asked for from its entry.
fn read_attachment(request: &AttachmentRequest, parts: &mut Parts) -> Result<Found> {
    let limits = ZipLimits {
        entries: EXPORT_ZIP_ENTRIES as usize,
        entry_bytes: request.max_entry_bytes,
        total_bytes: u64::MAX,
        ratio: MAX_RATIO,
    };
    let (file, part, _) = parts.open(&request.zip)?;
    let mut zip = ZipReader::from_file(file, limits).map_err(|error| match error {
        PurviewError::Io(io) => unreadable_zip(io),
        other => other,
    })?;
    // The entry is matched exactly, as `export read` writes it; it is not
    // repeated in a message, since it is a name from the zip.
    let Some(at) = zip.names().iter().position(|name| *name == request.entry) else {
        return Err(PurviewError::message(
            "the items zip has no entry with the name given to --entry; 'purview export index' \
             lists its entries",
        ));
    };
    if let Some(item) = request.item {
        let before = &zip.names()[..=at];
        let position = before.iter().filter(|name| is_pst_file(name)).count();
        let stem = format!("pst-{}-{position}-{item:08x}", part_number(&part));
        return pst_attachment(&mut zip, at, item, stem, request);
    }
    let bytes = crate::export::read::read_entry_bytes(&mut zip, at, request.max_entry_bytes)
        .map_err(|(code, _)| {
            PurviewError::message(format!("the entry could not be read from the zip ({code})"))
        })?;
    // As for an item of a PST file below: the reader is written not to
    // panic, and if it does the item is damaged in a way it did not foresee.
    let read = crate::panics::caught(AssertUnwindSafe(|| {
        let refused = |error| Refused::from(error).error(&request.index);
        let index = chosen(&request.index, || {
            msg::attachment_count(&bytes, &[]).map_err(refused)
        })?;
        let (last, path) = index.split_last().expect("an index is never empty");
        let attachment = msg::attachment(&bytes, path, *last)
            .map_err(|error| Refused::from(error).error(&index))?;
        Ok((index, attachment))
    }));
    let (index, attachment) = read.unwrap_or_else(|_| {
        Err(PurviewError::message(
            "the item could not be read: its reader stopped on it",
        ))
    })?;
    Ok(Found {
        stem: item_file_stem(&request.entry),
        index,
        attachment,
    })
}

/// The attachment of item `nid` of the `.pst` file at entry `at`, which is
/// read in place.
fn pst_attachment(
    zip: &mut ZipReader,
    at: usize,
    nid: u32,
    stem: String,
    request: &AttachmentRequest,
) -> Result<Found> {
    let max = request.max_entry_bytes;
    let window = zip.window(at)?.ok_or_else(|| {
        PurviewError::message("the PST file is compressed in the zip, which is not read")
    })?;
    // The reader is written not to panic; if it does, the file is damaged in
    // a way it did not foresee.
    let read = crate::panics::caught(AssertUnwindSafe(|| {
        let size = window.size();
        let refused = |error: PstError| Refused::from(error).error(&request.index);
        let mut pst = Pst::open(window, size).map_err(refused)?;
        let index = chosen(&request.index, || {
            let count = pst.attachment_count(nid, &[], max);
            count.map_err(|error| Refused::from(error).error(&request.index))
        })?;
        let (last, path) = index.split_last().expect("an index is never empty");
        let attachment = pst
            .attachment(nid, path, *last, max)
            .map_err(|error| Refused::from(error).error(&index))?;
        Ok(Found {
            stem,
            index,
            attachment,
        })
    }));
    read.unwrap_or_else(|_| {
        Err(PurviewError::message(
            "the item cannot be read from the PST file: the reader failed on it",
        ))
    })
}

/// The number in a part's name, `PSTs.001.…`, or `000`: never any other part
/// of the name, which holds the export's.
fn part_number(part: &str) -> &str {
    let number = part
        .get(..5)
        .filter(|start| start.eq_ignore_ascii_case("PSTs."))
        .and_then(|_| part[5..].split('.').next());
    number
        .filter(|number| {
            (1..=9).contains(&number.len()) && number.bytes().all(|byte| byte.is_ascii_digit())
        })
        .unwrap_or("000")
}

/// `--out` made absolute: an existing directory, not a link (on Windows,
/// not any reparse point).
pub(crate) fn checked_out(out: &Path) -> Result<PathBuf> {
    let out = std::path::absolute(crate::config::normalise(out))?;
    match crate::config::check_dir_kind(&out) {
        Ok(Some(_)) => Ok(out),
        Ok(None) => Err(PurviewError::message(
            "--out names a directory that does not exist; create it first, in the data directory",
        )),
        Err(_) => Err(PurviewError::message(
            "--out must name a directory, not a file or a link",
        )),
    }
}

/// Writes `data` to a new file at `path`, mode 0600 on Unix; on Windows it
/// takes the permissions of its directory, as `config.rs` relies on the
/// profile directory's default ACL;
/// an existing file is an error and is left as it is.
pub(crate) fn write_new(path: &Path, data: &[u8], what: &str) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            // The path is not repeated: it holds --out.
            PurviewError::message(format!(
                "the file for this {what} exists already in --out and is not replaced; move it \
                 away first, or give another --out"
            ))
        } else {
            error.into()
        }
    })?;
    let written = file.write_all(data).and_then(|()| file.sync_all());
    if let Err(error) = written {
        drop(file);
        // A part-written file is not left to look like the attachment.
        let _ = std::fs::remove_file(path);
        return Err(error.into());
    }
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_s_active_content_markers_are_named() {
        let pdf = b"%PDF-1.7\n1 0 obj << /OpenAction 2 0 R /AA << >> >>\n\
                    2 0 obj << /S /JavaScript /JS (app.alert(1)) >>\n/JSON /Launchpad";
        assert_eq!(
            pdf_markers(pdf),
            ["/JavaScript", "/JS", "/OpenAction", "/AA"]
        );
        assert!(pdf_markers(b"%PDF-1.7 plain text page").is_empty());
        assert_eq!(pdf_markers(b"%PDF-1.7 << /JS_config 1 >> /JS"), ["/JS"]);
        assert_eq!(pdf_markers(b"%PDF-1.7 <</Launch<<>>>>"), ["/Launch"]);
        assert_eq!(
            pdf_markers(b"%PDF-1.7 << /Names << /EmbeddedFiles 3 0 R >> >>"),
            ["/EmbeddedFiles"]
        );
        assert!(caution(true, &[]).contains("which proves nothing"));
        assert!(caution(true, &["/JS"]).contains("it holds /JS"));
        assert!(caution(false, &[]).contains("look at it raw first"));
        assert!(caution(false, &[]).contains("an outside sender"));
        assert!(caution(false, &[]).contains(".library-ms"));
        assert!(!caution(false, &[]).contains("JavaScript"));
    }

    fn extensions(kind: Option<Kind>, name: Option<&str>) -> (Option<String>, Option<String>) {
        let found = Extensions::of(kind, name);
        (found.written, found.own)
    }

    fn some(text: &str) -> Option<String> {
        Some(text.to_owned())
    }

    #[test]
    fn the_extension_comes_from_the_kind_then_a_narrow_name_then_nothing() {
        // A recognised kind decides, whatever the name says.
        assert_eq!(
            extensions(Some(Kind::Text), Some("shortcut.URL")),
            (some("txt"), some("url"))
        );
        assert_eq!(extensions(Some(Kind::Png), None), (some("png"), None));
        // Else the name's last extension, as given, when it is 1 to 16
        // ASCII letters and digits.
        assert_eq!(
            extensions(None, Some("plan.v2.DOCX")),
            (some("DOCX"), some("docx"))
        );
        // Trailing dots and white space, which Windows drops, leave the
        // file with no extension but still give the own extension.
        assert_eq!(extensions(None, Some("setup.exe. ")), (None, some("exe")));
        assert_eq!(extensions(None, Some("setup.exe.")), (None, some("exe")));
        assert!(Extensions::of(None, Some("setup.exe. ")).active());
        let long = "a".repeat(17);
        for (name, own) in [
            ("search.searchConnector-ms", some("searchconnector-ms")),
            ("x.library-ms", some("library-ms")),
            ("a/b.c d", some("c d")),
            ("README", None),
            ("trailing.", None),
            ("", None),
            ("dotted.é", some("é")),
        ] {
            assert_eq!(extensions(None, Some(name)), (None, own), "{name}");
        }
        assert_eq!(
            extensions(None, Some(&format!("x.{long}"))),
            (None, Some(long))
        );
        assert_eq!(
            extensions(None, Some(&format!("x.{}", "a".repeat(16)))).0,
            Some("a".repeat(16))
        );
        assert_eq!(extensions(None, None), (None, None));
    }

    #[test]
    fn a_folder_kind_is_written_with_no_extension_and_says_so() {
        for name in [
            "Report.lnk",
            "Report.LNK",
            "go.url",
            "x.url. ",
            "places.webloc",
            "a.inetloc",
            "s.scf",
            "x.library-ms",
            "find.searchConnector-ms",
            "app.desktop",
            "Dark.ThemePack",
            "t.theme",
            "d.deskthemepack",
            "old.pif",
            "site.website",
            "q.search-ms",
        ] {
            let found = Extensions::of(None, Some(name));
            assert_eq!(found.written, None, "{name}");
            assert!(found.folder_kind, "{name}");
            assert!(found.active(), "{name}");
            let shown = warnings(None, &found, true, &serde_json::Value::Null);
            assert_eq!(shown, [FOLDER_KIND_WARNING, ACTIVE_KIND_WARNING], "{name}");
        }
        // A recognised kind's extension is kept: text named `.url` is `.txt`,
        // still flagged by its own extension, with no folder-kind warning.
        let text = Extensions::of(Some(Kind::Text), Some("go.url"));
        assert_eq!(text.written.as_deref(), Some("txt"));
        assert!(!text.folder_kind && text.active());
        assert!(!Extensions::of(None, Some("plan.docx")).folder_kind);
        assert!(!Extensions::of(None, None).folder_kind);
    }

    #[test]
    fn a_kind_that_acts_is_flagged_by_either_extension() {
        assert!(Extensions::of(Some(Kind::Text), Some("go.url")).active());
        assert!(Extensions::of(None, Some("x.library-ms")).active());
        assert!(Extensions::of(None, Some("run.EXE")).active());
        assert!(!Extensions::of(None, Some("plan.docx")).active());
        assert!(!Extensions::of(Some(Kind::Pdf), Some("doc.pdf")).active());
        assert!(!Extensions::of(None, None).active());
    }

    #[test]
    fn warnings_are_fixed_text() {
        let unmarked = serde_json::json!({"name": "x", "set": false, "error": "permission denied"});
        let from_name = Extensions::of(None, Some("secret-name.exe"));
        let all = warnings(None, &from_name, true, &unmarked);
        assert_eq!(all.len(), 3, "{all:?}");
        assert!(all[0].contains("may not match its content"));
        assert_eq!(all[1], ACTIVE_KIND_WARNING);
        assert!(all[2].contains("(permission denied)"));
        assert!(all
            .iter()
            .all(|w| !w.contains("secret") && !w.contains("exe")));
        let none = Extensions::of(None, None);
        assert!(warnings(None, &none, false, &serde_json::Value::Null)[0]
            .contains("written with no extension"));
        let png = Extensions::of(Some(Kind::Png), Some("a.png"));
        assert!(warnings(Some(Kind::Png), &png, false, &serde_json::Value::Null).is_empty());
    }

    #[test]
    fn kinds_are_recognised_from_their_leading_bytes() {
        assert_eq!(kind_of(b"\x89PNG\r\n\x1a\nrest"), Some(Kind::Png));
        assert_eq!(kind_of(b"\xff\xd8\xff\xe0"), Some(Kind::Jpeg));
        assert_eq!(kind_of(b"GIF89a.."), Some(Kind::Gif));
        assert_eq!(kind_of(b"RIFF\0\0\0\0WEBPVP8 "), Some(Kind::Webp));
        assert_eq!(kind_of(b"%PDF-1.7"), Some(Kind::Pdf));
        assert_eq!(kind_of(b"\xef\xbb\xbfplain text\r\n"), Some(Kind::Text));
        assert_eq!(kind_of("csp-report: été\n".as_bytes()), Some(Kind::Text));
        let mut bitmap = b"BM".to_vec();
        bitmap.extend([0; 12]);
        bitmap.extend(40u32.to_le_bytes());
        assert_eq!(kind_of(&bitmap), Some(Kind::Bmp));
        assert_eq!(
            kind_of(b"BMW quarterly figures, all regions"),
            Some(Kind::Text)
        );
        assert_eq!(kind_of(b"#!/bin/sh\necho hello\n"), Some(Kind::Text));
        for unrecognised in [
            &b"MZ\x90\0"[..],
            b"\x7fELF\x02",
            b"\xcf\xfa\xed\xfe",
            b"\xca\xfe\xba\xbe",
            b"PK\x03\x04",
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1",
            b"text with a NUL\0",
            b"\x1b[31m escape",
            b"",
        ] {
            assert_eq!(kind_of(unrecognised), None, "{unrecognised:?}");
        }
    }
}

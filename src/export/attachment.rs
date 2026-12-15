//! `export attachment` (`docs/SPEC.md` section 3.5): one attachment of one
//! `.msg` in an export's items zip, written into a directory the person
//! names, so that an item `export read` could not read (`attachmentOnly`,
//! say) can be looked at. Local: no sign-in and no network.
//!
//! Only the image formats, PDF and plain text that `kind_of` recognises
//! from the bytes themselves are written; programs, scripts, archives and
//! office files are refused. None of these kinds is safe to open as such:
//! an image or text can still carry an exploit for a parser, and a PDF can
//! carry JavaScript, actions run on opening and embedded files. Every
//! result therefore says to look at the file raw before any viewer opens
//! it, and a PDF's result names the active-content markers found in it.
//! The attachment's own name decides nothing: the file is named from the
//! entry and the index, with the extension of the kind found, and an
//! existing file is never replaced. A part of a PST export, and an
//! `--entry` that names a `.pst` file, are refused before any entry is
//! read (`PstPart`).

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::commands::Produced;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::msg::{AttachmentError, MsgError};
use crate::output::{sanitize, OutputFormat, OutputOptions};
use crate::zipread::{ZipLimits, ZipReader, EXPORT_ZIP_ENTRIES, MAX_RATIO};

/// What `export attachment` was asked for, checked.
#[derive(Debug, Clone)]
pub struct AttachmentRequest {
    pub zip: PathBuf,
    /// The `.msg` entry, as `export read` gives it in `entry`.
    pub entry: String,
    /// The attachment's index in the record's `attachments`; needed when
    /// the item has more than one.
    pub index: Option<usize>,
    pub out: PathBuf,
    pub max_entry_bytes: u64,
}

/// A kind of content that is written, by its leading bytes.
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

/// The kind of `data`, from its leading bytes, or `None` for anything
/// else: executables, scripts, archives and office files among them.
/// Text is UTF-8 with no control character but tab, line feed, carriage
/// return and form feed; a script starting `#!` is not text here.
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
fn caution(kind: Kind, markers: &[&str]) -> String {
    let base = "this file comes from a colleague or an outside sender and is untrusted: look at \
                it raw first (such as 'file', 'xxd | head' or 'strings'), open it only in a \
                viewer you trust, never run or forward it, and remove it with the export";
    if kind != Kind::Pdf {
        return format!("{base}.");
    }
    let found = if markers.is_empty() {
        "no active-content marker was found in its uncompressed bytes, which proves nothing"
            .to_owned()
    } else {
        format!("it holds {}", markers.join(", "))
    };
    format!(
        "{base}. A PDF can run JavaScript, act on opening and carry embedded files ({found}): \
         prefer its text through a converter such as 'pdftotext', or a viewer with JavaScript \
         off"
    )
}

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
            && !text.starts_with("#!")
            && text
                .chars()
                .all(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r' | '\x0c'))
    });
    printable.then_some(Kind::Text)
}

pub fn run(env: &mut Env, output: &OutputOptions, request: &AttachmentRequest) -> Result<Produced> {
    let out = checked_out(&request.out)?;
    let limits = ZipLimits {
        entries: EXPORT_ZIP_ENTRIES as usize,
        entry_bytes: request.max_entry_bytes,
        total_bytes: u64::MAX,
        ratio: MAX_RATIO,
    };
    // A `.pst` entry is refused in any zip, a mixed one included, before
    // the zip is read.
    if crate::export::index::is_pst_entry(&request.entry) {
        return Err(crate::export::index::pst_entry());
    }
    // Opened as `export index` and `export read` open a part, so that the
    // `manifest.json` beside it can show a part of a PST export.
    let mut parts = crate::export::index::Parts::default();
    let (file, _part, in_pst_export) = parts.open(&request.zip)?;
    let mut zip = ZipReader::from_file(file, limits).map_err(|error| match error {
        PurviewError::Io(io) => crate::export::index::unreadable_zip(io),
        other => other,
    })?;
    crate::export::index::refuse_pst_part(zip.names(), in_pst_export)?;
    // The entry is matched exactly, as `export read` writes it; it is not
    // repeated in a message, since it is a name from the zip.
    let Some(at) = zip.names().iter().position(|name| *name == request.entry) else {
        return Err(PurviewError::message(
            "the items zip has no entry with the name given to --entry; 'purview export index' \
             lists its entries",
        ));
    };
    let bytes = crate::export::read::read_entry_bytes(&mut zip, at, request.max_entry_bytes)
        .map_err(|(code, _)| {
            PurviewError::message(format!("the entry could not be read from the zip ({code})"))
        })?;
    let count = crate::msg::attachment_count(&bytes).map_err(msg_error)?;
    let index = match (request.index, count) {
        (_, 0) => {
            return Err(PurviewError::message(
                "the item has no attachment; open the .msg the entry names to look at it",
            ))
        }
        (Some(index), _) => index,
        (None, 1) => 0,
        (None, count) => {
            return Err(PurviewError::message(format!(
                "the item has {count} attachments; choose one with --index, from 0 to {}, in \
                 the order export read lists them",
                count - 1
            )))
        }
    };
    let attachment = crate::msg::attachment(&bytes, index).map_err(|error| match error {
        AttachmentError::Msg(error) => msg_error(error),
        AttachmentError::NoSuchAttachment(count) => PurviewError::message(format!(
            "--index must be from 0 to {}: the item has {count} attachment{}",
            count.saturating_sub(1),
            if count == 1 { "" } else { "s" }
        )),
        AttachmentError::Embedded => PurviewError::message(
            "the attachment is an embedded message, not a file; open the .msg the entry names \
             in a mail client to read it",
        ),
        AttachmentError::NoData => PurviewError::message(
            "the attachment holds no data (it may be a link to a file elsewhere)",
        ),
    })?;
    let Some(kind) = kind_of(&attachment.data) else {
        return Err(PurviewError::message(
            "the attachment is not an image, a PDF or plain text, so it is not written: it could \
             be a program, a script or a document with macros. Open the .msg the entry names in \
             a mail client on a machine meant for that",
        ));
    };
    let stem = Path::new(&request.entry)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| stem.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or("item");
    let path = out.join(format!("{stem}-attachment-{index}.{}", kind.extension()));
    write_new(&path, &attachment.data, "attachment")?;
    let sha256 = hex(&Sha256::digest(&attachment.data));
    let markers = if kind == Kind::Pdf {
        pdf_markers(&attachment.data)
    } else {
        Vec::new()
    };
    let caution = caution(kind, &markers);
    let result = json!({
        "entry": request.entry,
        "index": index,
        "attachmentName": attachment.info.name,
        "declaredType": attachment.info.content_type,
        "type": kind.label(),
        "size": attachment.data.len(),
        "sha256": sha256,
        "path": path.to_string_lossy(),
        "activeContent": (kind == Kind::Pdf).then_some(&markers),
        "caution": caution,
    });
    // Written on success only: a failure under --json leaves stderr empty.
    for warning in parts.warnings() {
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
        kind.label(),
        attachment.data.len()
    )?;
    Ok(Produced::success(None))
}

fn msg_error(error: MsgError) -> PurviewError {
    PurviewError::message(format!(
        "the item cannot be read as a .msg ({})",
        error.code()
    ))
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
                 away first"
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
        assert!(caution(Kind::Pdf, &[]).contains("which proves nothing"));
        assert!(caution(Kind::Pdf, &["/JS"]).contains("it holds /JS"));
        assert!(caution(Kind::Png, &[]).contains("look at it raw first"));
        assert!(!caution(Kind::Png, &[]).contains("JavaScript"));
    }

    #[test]
    fn only_viewable_kinds_are_recognised() {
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
        for refused in [
            &b"MZ\x90\0"[..],
            b"\x7fELF\x02",
            b"\xcf\xfa\xed\xfe",
            b"\xca\xfe\xba\xbe",
            b"#!/bin/sh\nrm -rf",
            b"PK\x03\x04",
            b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1",
            b"text with a NUL\0",
            b"\x1b[31m escape",
            b"",
        ] {
            assert_eq!(kind_of(refused), None, "{refused:?}");
        }
    }
}

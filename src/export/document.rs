//! `export document` (`docs/SPEC.md` section 3.5): one document of an
//! export's items zip, written into a directory the person names, so that
//! a file from OneDrive or SharePoint that `export read` lists by its
//! metadata alone can be looked at. Local: no sign-in and no network.
//!
//! Only an entry that `join::is_document_entry` takes is written, a file
//! below `SharePoint/`. The file is named by `join::document_file_name`,
//! never from the document's own name in the report or the entry: the
//! entry's 32 hexadecimal digits, or `document-` and 32 digits of the
//! entry's SHA-256 when it has a friendly name, then the extension when it
//! is 1 to 16 ASCII letters and digits and not a shortcut's, a theme's or a
//! search or library
//! description's (`untrusted_file::acts_when_shown_in_folder`), which a
//! folder view acts on merely by showing them, else no extension,
//! which the result says (`extensionKept`). It is created new in an existing directory that is
//! not a link, with mode 0600 on Unix and, on Windows, the permissions
//! `--out` gives it; an existing file is never replaced. Its bytes are
//! written as the export holds them, whatever they are: documents are
//! Office files, PDFs and archives, and a OneDrive can hold programs too.
//! The file is marked as coming from elsewhere where the platform has a
//! marker (`untrusted_file::mark_origin`); a marker that cannot be set is a
//! warning, never a failure. The result says to look at the file raw
//! before anything opens it, names the kinds that act when shown or
//! opened, warns when the entry's extension is one of them, and for a PDF
//! names the active-content markers found in it, as `export attachment`
//! does. A part of a PST export is refused (`PstPart`) before any
//! entry is read.

use std::io::Write;
use std::path::PathBuf;

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::commands::Produced;
use crate::env::Env;
use crate::error::{PurviewError, Result};
use crate::export::attachment::{checked_out, hex, pdf_markers, write_new};
use crate::export::join::{document_extension, document_file_name};
use crate::export::untrusted_file::{
    self, acts_when_shown, acts_when_shown_in_folder, mark_origin, origin_mark_warning,
    ACTIVE_KIND_WARNING, FOLDER_KIND_WARNING,
};
use crate::output::{sanitize, OutputFormat, OutputOptions};
use crate::zipread::{ZipLimits, ZipReader, EXPORT_ZIP_ENTRIES, MAX_RATIO};

/// What `export document` was asked for, checked.
#[derive(Debug, Clone)]
pub struct DocumentRequest {
    pub zip: PathBuf,
    /// The document's entry, as `export index` and `export read` give it.
    pub entry: String,
    pub out: PathBuf,
    pub max_entry_bytes: u64,
}

/// What the person or agent is told about the file written.
fn caution(pdf: bool, markers: &[&str]) -> String {
    untrusted_file::caution("a colleague's OneDrive or a SharePoint site", pdf, markers)
}

pub fn run(env: &mut Env, output: &OutputOptions, request: &DocumentRequest) -> Result<Produced> {
    // The entry is checked first, so that nothing is opened for an entry
    // that could not be written. It is not repeated: it is a name from
    // the zip.
    let Some((name, extension_kept)) = document_file_name(&request.entry) else {
        return Err(PurviewError::message(
            "--entry must name a document, a file below SharePoint/, as export index lists it; \
             'purview export attachment' writes an attachment of an item",
        ));
    };
    let out = checked_out(&request.out)?;
    let limits = ZipLimits {
        entries: EXPORT_ZIP_ENTRIES as usize,
        entry_bytes: request.max_entry_bytes,
        total_bytes: u64::MAX,
        ratio: MAX_RATIO,
    };
    // Opened as `export index` and `export read` open a part, so that the
    // `manifest.json` beside it can show a part of a PST export.
    let mut parts = crate::export::index::Parts::default();
    let (file, _part, in_pst_export) = parts.open(&request.zip)?;
    let mut zip = ZipReader::from_file(file, limits).map_err(|error| match error {
        PurviewError::Io(io) => crate::export::index::unreadable_zip(io),
        other => other,
    })?;
    // A PST export keeps its documents in an items part, so a part is refused
    // as one of PST files only when it does not hold the document.
    let Some(at) = zip.names().iter().position(|name| *name == request.entry) else {
        crate::export::index::refuse_pst_part(zip.names(), in_pst_export)?;
        return Err(PurviewError::message(
            "the items zip has no entry with the name given to --entry; 'purview export index' \
             lists its entries",
        ));
    };
    let bytes = crate::export::read::read_entry_bytes(&mut zip, at, request.max_entry_bytes)
        .map_err(|(code, _)| {
            let hint = if code == "entryTooLarge" {
                "; raise --max-entry-bytes to write it"
            } else {
                ""
            };
            PurviewError::message(format!(
                "the entry could not be read from the zip ({code}){hint}"
            ))
        })?;
    let path = out.join(&name);
    write_new(&path, &bytes, "document")?;
    let origin_mark = mark_origin(&path);
    let sha256 = hex(&Sha256::digest(&bytes));
    let pdf = bytes.starts_with(b"%PDF-");
    let markers = if pdf { pdf_markers(&bytes) } else { Vec::new() };
    let caution = caution(pdf, &markers);
    let extension = document_extension(&request.entry);
    let active_kind = extension.as_deref().is_some_and(acts_when_shown);
    let folder_kind = extension.as_deref().is_some_and(acts_when_shown_in_folder);
    let mut warnings = Vec::new();
    if folder_kind {
        warnings.push(FOLDER_KIND_WARNING.to_owned());
    } else if !extension_kept {
        warnings.push(
            "the entry's extension is not 1 to 16 letters and digits, so the file is named \
             without one"
                .to_owned(),
        );
    }
    if active_kind {
        warnings.push(ACTIVE_KIND_WARNING.to_owned());
    }
    warnings.extend(origin_mark_warning(&origin_mark));
    let result = json!({
        "entry": request.entry,
        "size": bytes.len(),
        "sha256": sha256,
        "path": path.to_string_lossy(),
        "extensionKept": extension_kept,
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
        "wrote {shown} ({} bytes, SHA-256 {sha256})",
        bytes.len()
    )?;
    Ok(Produced::success(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caution_names_a_pdf_s_markers() {
        assert!(caution(false, &[]).contains("look at it raw first"));
        assert!(!caution(false, &[]).contains("JavaScript"));
        assert!(caution(false, &[]).contains(".library-ms"));
        assert!(caution(true, &[]).contains("which proves nothing"));
        assert!(caution(true, &["/JS"]).contains("it holds /JS"));
    }
}

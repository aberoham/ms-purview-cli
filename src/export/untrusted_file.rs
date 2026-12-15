//! Marking a file written out of an export as coming from elsewhere, and
//! warning about kinds that act when shown or opened, with the caution
//! that every such file carries. `export document` and `export attachment`
//! share them.
//!
//! The origin marker is what a browser leaves on a download, so that the
//! operating system treats the file as untrusted when it is opened: on
//! Windows a `Zone.Identifier` alternate data stream with `ZoneId=3`, the
//! Internet zone, which Office Protected View, macro blocking and
//! SmartScreen read (Assumption); on macOS the `com.apple.quarantine` extended
//! attribute, which Gatekeeper and Launch Services read (Assumption). Linux has
//! no common marker, so nothing is set there. A marker that cannot be set
//! is reported and never undoes the file.
//!
//! Shortcuts, themes and search or library descriptions act when a folder
//! view merely shows them, which the marker does not stop, so both commands
//! write a file of those kinds (`acts_when_shown_in_folder`) with no
//! extension and say so (`FOLDER_KIND_WARNING`).

use std::path::Path;

use serde_json::{json, Value};

/// The extensions of kinds that can act when opened, beside the shortcuts,
/// themes and search or library descriptions of `FOLDER_KINDS`, which act
/// when a folder view merely shows them: scripts, programs, disk images and
/// Office files that can hold macros, and the web pages, help files,
/// OneNote files, Office add-ins, databases, remote desktop and registry
/// files and web queries that render or run code when opened. Lower case,
/// without the dot.
const ACTIVE_KINDS: &[&str] = &[
    // Scripts and HTML applications.
    "hta",
    "js",
    "jse",
    "vbs",
    "vbe",
    "wsf",
    "wsh",
    "ps1",
    "bat",
    "cmd",
    "command",
    "tool",
    "sh",
    "bash",
    "zsh",
    "psm1",
    "psd1",
    "py",
    "pyw",
    "pl",
    "rb",
    "applescript",
    "scpt",
    // Registry files, which merge into the registry when opened, and
    // remote desktop files, which connect where they say.
    "reg",
    "rdp",
    // Programs, installers and containers that hold them.
    "exe",
    "com",
    "scr",
    "cpl",
    "msi",
    "msix",
    "appx",
    "dll",
    "jar",
    "app",
    "pkg",
    "dmg",
    "iso",
    "img",
    "vhd",
    "vhdx",
    "cab",
    "diagcab",
    "msp",
    "mst",
    // Office files that can hold macros: the legacy binary formats, which
    // have no separate macro-enabled extension, the macro-enabled Open XML
    // ones, and Publisher and Access files.
    "doc",
    "dot",
    "xls",
    "xlt",
    "ppt",
    "pot",
    "pps",
    "pub",
    "mdb",
    "mde",
    "accdb",
    "accde",
    "docm",
    "dotm",
    "xlsm",
    "xlsb",
    "xltm",
    "xlam",
    "pptm",
    "potm",
    "ppam",
    "ppa",
    "ppsm",
    "sldm",
    // Web pages and help files, which render and can run script when
    // opened.
    "html",
    "htm",
    "mht",
    "mhtml",
    "xhtml",
    "svg",
    "chm",
    // OneNote files, which can embed files that run when clicked.
    "one",
    "onepkg",
    // Office add-ins, which run code when loaded, and web queries, which
    // fetch content into Excel.
    "xll",
    "xla",
    "wll",
    "iqy",
];

/// The extensions of shortcuts, themes and search or library descriptions,
/// which a folder view reads merely to show them: Windows Explorer
/// resolves a `.lnk`'s or `.pif`'s icon path, or the icon file a `.url`,
/// `.website` or `.scf` names, on display, and reads the wallpaper and
/// brand image paths of a `.theme`, `.themepack` or `.deskthemepack` to
/// draw its thumbnail (Docs: CVE-2024-21320 and CVE-2024-38030), either of
/// which can send an authentication attempt to another computer with no
/// click (Assumption for all but the themes); Finder reads a `.webloc` or
/// `.inetloc` the same way (Assumption). The origin marker does not stop
/// it, so a file of these kinds is written with no extension. Lower case,
/// without the dot.
const FOLDER_KINDS: &[&str] = &[
    // Shortcuts.
    "lnk",
    "pif",
    "url",
    "website",
    "scf",
    "desktop",
    "webloc",
    "inetloc",
    // Search and library descriptions.
    "library-ms",
    "searchconnector-ms",
    "search-ms",
    // Themes, whose thumbnails read the images they name.
    "theme",
    "themepack",
    "deskthemepack",
];

/// The warning for a file written with no extension because its extension
/// is one of `FOLDER_KINDS`. Fixed text: the extension is the sender's or
/// the file owner's and is not repeated.
pub const FOLDER_KIND_WARNING: &str =
    "the file is written with no extension: by its extension it is a shortcut, a theme or a \
     search or library description, a kind that acts when a folder view merely shows it, even \
     before anything opens it";

/// The caution every written file carries about these kinds.
pub const ACTIVE_KINDS_TEXT: &str =
    "some kinds act when a file browser merely shows them or when they are opened: shortcuts, \
     themes and search or library files (.url, .lnk, .scf, .theme, .library-ms, \
     .searchConnector-ms), \
     scripts and HTML applications (.hta, .js, .ps1, .sh, .py), programs, installers and disk \
     images (.exe, .msi, .cab, .iso), Office files that can hold macros (.doc, .xls, .docm, \
     .xlsm, .mdb), registry and remote desktop files (.reg, .rdp), and web pages, help files, \
     OneNote files, Office add-ins and web queries (.html, .svg, .chm, .one, .xll, .iqy), so \
     do not browse the folder in Explorer or Finder, and open nothing by double-clicking";

/// The warning for a file whose extension, the extension of the name it
/// had in the export, or the type its sender declared is one of those
/// kinds. Fixed text: these are the file owner's or the sender's and are
/// not repeated.
pub const ACTIVE_KIND_WARNING: &str =
    "this file, by its extension, the extension of its original name or its declared type, is \
     one of the kinds that can act when shown or opened: inspect it only from a terminal";

/// The declared (MIME) types of programs, installers, shortcuts, HTML
/// applications, scripts and macro-enabled add-ins, lower case.
const ACTIVE_TYPES: &[&str] = &[
    "application/x-msdownload",
    "application/x-msdos-program",
    "application/x-ms-shortcut",
    "application/x-ms-installer",
    "application/x-msi",
    "application/hta",
    "application/x-sh",
    "application/javascript",
    "text/javascript",
    "application/x-python-code",
    "application/vnd.ms-excel.addin.macroenabled.12",
];

/// Whether a declared type, in any case and with any parameters after `;`
/// ignored, is one of the types that act when opened.
pub fn type_acts_when_opened(declared: &str) -> bool {
    let essence = declared.split(';').next().unwrap_or_default().trim();
    ACTIVE_TYPES
        .iter()
        .any(|kind| kind.eq_ignore_ascii_case(essence))
}

/// The caution a file written out of an export carries: look at it raw,
/// the kinds that act when shown or opened and, for a PDF, the
/// active-content markers found in its bytes. `from` says where the file
/// came from, such as "a colleague or an outside sender".
pub fn caution(from: &str, pdf: bool, markers: &[&str]) -> String {
    let base = format!(
        "this file comes from {from} and is untrusted: look at it raw first (such as 'file', \
         'xxd | head' or 'strings'), open it only in a viewer you trust with macros and scripts \
         off, never run or forward it, and remove it with the export. Also, {ACTIVE_KINDS_TEXT}"
    );
    if !pdf {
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

/// The warning for a file whose origin marker could not be set, from the
/// result's `originMark`; `None` when it was set or the platform has none.
pub fn origin_mark_warning(origin_mark: &Value) -> Option<String> {
    (origin_mark["set"] == false).then(|| {
        format!(
            "the file was written but could not be marked as coming from elsewhere ({}): \
             Protected View, macro blocking and Gatekeeper may not apply to it",
            origin_mark["error"].as_str().unwrap_or("unknown")
        )
    })
}

/// Whether `extension`, without its dot, in any case, is one of the kinds
/// that can act when shown or opened.
pub fn acts_when_shown(extension: &str) -> bool {
    acts_when_shown_in_folder(extension)
        || ACTIVE_KINDS
            .iter()
            .any(|kind| kind.eq_ignore_ascii_case(extension))
}

/// Whether `extension`, without its dot, in any case and with trailing
/// dots and white space trimmed, as Windows trims a file name, is one of
/// the kinds a folder view acts on merely by showing them
/// (`FOLDER_KINDS`). A file of these kinds is written with no extension.
pub fn acts_when_shown_in_folder(extension: &str) -> bool {
    let extension = trim_name_end(extension);
    FOLDER_KINDS
        .iter()
        .any(|kind| kind.eq_ignore_ascii_case(extension))
}

/// `name` without the trailing dots and white space that Windows drops
/// from a file name.
pub fn trim_name_end(name: &str) -> &str {
    name.trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

/// The last extension of `name`, lower-cased, after trailing dots and
/// white space are trimmed: what follows the last dot, when that is not
/// empty. For warnings and the folder-kind check, never for a file name.
pub fn last_extension(name: &str) -> Option<String> {
    let (_, extension) = trim_name_end(name).rsplit_once('.')?;
    (!extension.is_empty()).then(|| extension.to_ascii_lowercase())
}

/// The marker this platform sets, by name, or `None` where there is none.
pub fn origin_mark_name() -> Option<&'static str> {
    if cfg!(windows) {
        Some("Zone.Identifier")
    } else if cfg!(target_os = "macos") {
        Some("com.apple.quarantine")
    } else {
        None
    }
}

/// Marks the new file at `path` as coming from elsewhere, and says what was
/// done as the result's `originMark`: `null` where the platform has no
/// marker, else `{"name", "set"}`, with `error` (the kind of failure, no
/// path) when it could not be set.
pub fn mark_origin(path: &Path) -> Value {
    let Some(name) = origin_mark_name() else {
        return Value::Null;
    };
    match set_origin_mark(path) {
        Ok(()) => json!({"name": name, "set": true}),
        Err(error) => json!({"name": name, "set": false, "error": error.kind().to_string()}),
    }
}

#[cfg(windows)]
fn set_origin_mark(path: &Path) -> std::io::Result<()> {
    // The stream is named after the file, `<file>:Zone.Identifier`; the
    // file was created new by this run, so the stream is new too.
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

#[cfg(target_os = "macos")]
fn set_origin_mark(path: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    // Flags 0081, the time in hexadecimal, and the agent's name, as a
    // download from a command-line client is marked.
    let value = format!("0081;{seconds:x};purview;");
    let path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let name = c"com.apple.quarantine";
    // SAFETY: both strings are NUL-terminated and outlive the call, and the
    // value's pointer and length describe one live buffer.
    let result = unsafe {
        libc::setxattr(
            path.as_ptr(),
            name.as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn set_origin_mark(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_that_act_are_known_in_any_case() {
        for kind in [
            "URL",
            "lnk",
            "library-ms",
            "searchConnector-ms",
            "hta",
            "js",
            "exe",
            "xlsm",
        ] {
            assert!(acts_when_shown(kind), "{kind}");
        }
    }

    #[test]
    fn folder_kinds_are_known_in_any_case_after_trimming_and_also_act() {
        for kind in FOLDER_KINDS {
            assert!(acts_when_shown_in_folder(kind), "{kind}");
            assert!(acts_when_shown(kind), "{kind}");
        }
        for kind in [
            "LNK",
            "Url",
            "url. ",
            "lnk..",
            "webloc \t",
            "searchConnector-ms",
            "INETLOC",
            "PIF",
            "Website",
            "search-MS",
            "Theme",
            "ThemePack",
            "deskthemepack.",
        ] {
            assert!(acts_when_shown_in_folder(kind), "{kind:?}");
        }
        for plain in [
            "txt",
            "exe",
            "html",
            "lnk2",
            "ur",
            "",
            ".",
            "desktop.ini",
            "themes",
            "web",
        ] {
            assert!(!acts_when_shown_in_folder(plain), "{plain:?}");
        }
        // The warning names the kinds generically, never an extension.
        assert!(!FOLDER_KIND_WARNING.contains(".lnk"));
        assert_eq!(FOLDER_KINDS.len(), 14);
    }

    #[test]
    fn the_last_extension_is_taken_after_trimming() {
        assert_eq!(last_extension("x.url. "), Some("url".to_owned()));
        assert_eq!(last_extension("x.old.LNK"), Some("lnk".to_owned()));
        assert_eq!(last_extension("x.lnk."), Some("lnk".to_owned()));
        assert_eq!(last_extension("x"), None);
        assert_eq!(last_extension("x. "), None);
        assert_eq!(last_extension(""), None);
    }

    #[test]
    fn web_pages_help_files_onenote_add_ins_and_web_queries_act() {
        for kind in [
            "html", "HTM", "mht", "mhtml", "xhtml", "SVG", "chm", "one", "onepkg", "xll", "xla",
            "xlam", "ppam", "iqy", "wll", "ppa", "XLSB",
        ] {
            assert!(acts_when_shown(kind), "{kind}");
        }
        for plain in ["htmlx", "on", "xl", "svgz"] {
            assert!(!acts_when_shown(plain), "{plain}");
        }
        assert!(ACTIVE_KINDS_TEXT.contains(".chm"));
    }

    #[test]
    fn legacy_office_databases_installers_and_scripts_act() {
        for kind in [
            "doc", "DOT", "xls", "xlt", "ppt", "pot", "pps", "pub", "mdb", "accdb", "accde", "mde",
            "rdp", "reg", "cab", "diagcab", "msp", "mst", "py", "pyw", "pl", "rb", "sh", "bash",
            "zsh", "command", "tool", "ps1", "psm1", "psd1",
        ] {
            assert!(acts_when_shown(kind), "{kind}");
        }
        for plain in ["docx", "xlsx", "pptx", "csv", "rtf", "pdf"] {
            assert!(!acts_when_shown(plain), "{plain}");
        }
    }

    #[test]
    fn declared_types_that_act_are_known_in_any_case_with_parameters() {
        for declared in [
            "application/x-msdownload",
            "Application/X-MSDownload; name=\"a\"",
            " application/hta ",
            "text/javascript;charset=utf-8",
            "application/vnd.ms-excel.addin.macroEnabled.12",
            "application/x-python-code",
        ] {
            assert!(type_acts_when_opened(declared), "{declared}");
        }
        for plain in [
            "application/pdf",
            "image/png",
            "text/plain",
            "",
            "application/x-msdownloads",
            "x-sh",
        ] {
            assert!(!type_acts_when_opened(plain), "{plain}");
        }
        for plain in ["pdf", "docx", "xlsx", "txt", "zip", "", "ex"] {
            assert!(!acts_when_shown(plain), "{plain}");
        }
    }

    #[test]
    fn the_origin_mark_is_set_on_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("0123.docx");
        std::fs::write(&path, b"x").unwrap();
        let mark = mark_origin(&path);
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(mark["set"], true, "{mark}");
        } else {
            assert_eq!(mark, Value::Null);
        }
        #[cfg(windows)]
        {
            let mut stream = path.as_os_str().to_owned();
            stream.push(":Zone.Identifier");
            let text = std::fs::read_to_string(stream).unwrap();
            assert!(
                text.contains("[ZoneTransfer]") && text.contains("ZoneId=3"),
                "{text}"
            );
        }
        #[cfg(target_os = "macos")]
        {
            let output = std::process::Command::new("/usr/bin/xattr")
                .args(["-p", "com.apple.quarantine"])
                .arg(&path)
                .output()
                .unwrap();
            let value = String::from_utf8_lossy(&output.stdout);
            assert!(value.starts_with("0081;"), "{value}");
            assert!(value.trim_end().ends_with(";purview;"), "{value}");
        }
    }

    #[test]
    fn a_mark_that_cannot_be_set_is_reported_not_fatal() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent");
        let mark = mark_origin(&missing);
        if cfg!(target_os = "macos") {
            assert_eq!(mark["set"], false, "{mark}");
            assert!(mark["error"].is_string(), "{mark}");
        }
    }
}

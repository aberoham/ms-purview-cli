//! Marking a file written out of an export as coming from elsewhere, and
//! warning about kinds that act when shown or opened. `export document`
//! uses both; they are kept here so that `export attachment` can share
//! them.
//!
//! The origin marker is what a browser leaves on a download, so that the
//! operating system treats the file as untrusted when it is opened: on
//! Windows a `Zone.Identifier` alternate data stream with `ZoneId=3`, the
//! Internet zone, which Office Protected View, macro blocking and
//! SmartScreen read (Assumption); on macOS the `com.apple.quarantine` extended
//! attribute, which Gatekeeper and Launch Services read (Assumption). Linux has
//! no common marker, so nothing is set there. A marker that cannot be set
//! is reported and never undoes the file.

use std::path::Path;

use serde_json::{json, Value};

/// The extensions of kinds that can act when merely shown in a file
/// browser, or when opened: shortcuts and search or library descriptions
/// that a folder view resolves, scripts, programs, disk images and
/// macro-enabled Office files. Lower case, without the dot.
const ACTIVE_KINDS: &[&str] = &[
    // Shortcuts and descriptions a file browser reads to show them.
    "url",
    "lnk",
    "scf",
    "library-ms",
    "searchconnector-ms",
    "desktop",
    "webloc",
    "inetloc",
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
    "sh",
    "applescript",
    "scpt",
    // Programs, installers and containers that hold them.
    "exe",
    "com",
    "scr",
    "pif",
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
    // Office files that can hold macros.
    "docm",
    "dotm",
    "xlsm",
    "xltm",
    "xlam",
    "pptm",
    "potm",
    "ppam",
    "ppsm",
    "sldm",
];

/// The caution every written file carries about these kinds.
pub const ACTIVE_KINDS_TEXT: &str =
    "some kinds act when a file browser merely shows them or when they are opened: shortcuts \
     and search or library files (.url, .lnk, .scf, .library-ms, .searchConnector-ms), \
     scripts and HTML applications (.hta, .js), programs and disk images (.exe, .iso) and \
     macro-enabled Office files (.docm, .xlsm), so do not browse the folder in Explorer or \
     Finder, and open nothing by double-clicking";

/// The warning for a file whose extension is one of those kinds. Fixed
/// text: the extension is the file owner's and is not repeated.
pub const ACTIVE_KIND_WARNING: &str =
    "this file's extension is one of the kinds that can act when shown or opened: inspect it \
     only from a terminal";

/// Whether `extension`, without its dot, in any case, is one of the kinds
/// that can act when shown or opened.
pub fn acts_when_shown(extension: &str) -> bool {
    ACTIVE_KINDS
        .iter()
        .any(|kind| kind.eq_ignore_ascii_case(extension))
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

//! Keeps `docs/purview.1` in step with the Clap tree: every flag the page
//! names with `Fl` is one the binary accepts, every flag the binary accepts,
//! apart from hidden ones, appears in the page, and each command's SYNOPSIS
//! line lists exactly that command's own flags.

use std::collections::{BTreeMap, BTreeSet};

fn clap_flags(command: &clap::Command, out: &mut BTreeSet<String>) {
    for arg in command.get_arguments() {
        if arg.is_hide_set() {
            continue;
        }
        if let Some(long) = arg.get_long() {
            out.insert(format!("--{long}"));
        }
        if let Some(short) = arg.get_short() {
            out.insert(format!("-{short}"));
        }
    }
    for sub in command.get_subcommands() {
        clap_flags(sub, out);
    }
}

/// The flags in the page: the argument after each `Fl` macro, which mdoc
/// prints with one leading dash, so `Fl -term` is `--term`.
fn page_flags(page: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in page.lines().filter(|line| line.starts_with('.')) {
        let words: Vec<&str> = line.split_whitespace().collect();
        for pair in words.windows(2) {
            let (first, second) = (pair[0].trim_start_matches('.'), pair[1]);
            // `Fl` followed by a macro such as `Ns` prints a bare dash.
            let is_macro = second.len() == 2
                && second.starts_with(|c: char| c.is_ascii_uppercase())
                && second.ends_with(|c: char| c.is_ascii_lowercase());
            if first != "Fl" || is_macro {
                continue;
            }
            let name: String = second
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
                .collect();
            if !name.is_empty() {
                out.insert(format!("-{name}"));
            }
        }
    }
    out
}

#[test]
fn the_man_page_names_exactly_the_flags_the_binary_accepts() {
    let page = page();
    // `build` adds the `--help` and `--version` arguments Clap generates.
    let mut command = ms_purview_cli::cli::command();
    command.build();
    let mut built = BTreeSet::new();
    clap_flags(&command, &mut built);
    let documented = page_flags(&page);
    let unknown: Vec<_> = documented.difference(&built).collect();
    let missing: Vec<_> = built.difference(&documented).collect();
    assert!(
        unknown.is_empty(),
        "the page names flags the binary lacks: {unknown:?}"
    );
    assert!(
        missing.is_empty(),
        "the page omits flags the binary has: {missing:?}"
    );
}

/// The page with LF line endings: a Windows checkout may have CRLF.
fn page() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/docs/purview.1"))
        .expect("docs/purview.1 is readable")
        .replace("\r\n", "\n")
}

/// Each leaf command's path, such as `case close`, with the flags it takes
/// itself: global options and Clap's `--help` are left out, because the
/// synopsis lines do not repeat them.
fn clap_commands(
    command: &clap::Command,
    path: &str,
    out: &mut BTreeMap<String, BTreeSet<String>>,
) {
    if command.has_subcommands() {
        for sub in command
            .get_subcommands()
            .filter(|sub| sub.get_name() != "help")
        {
            let path = format!("{path} {}", sub.get_name()).trim().to_owned();
            clap_commands(sub, &path, out);
        }
        return;
    }
    let flags = command
        .get_arguments()
        .filter(|arg| !arg.is_hide_set() && !arg.is_global_set())
        .filter(|arg| arg.get_id() != "help" && arg.get_id() != "version")
        .flat_map(|arg| {
            let long = arg.get_long().map(|long| format!("--{long}"));
            let short = arg.get_short().map(|short| format!("-{short}"));
            long.into_iter().chain(short)
        })
        .collect();
    out.insert(path.to_owned(), flags);
}

/// The SYNOPSIS section split at each `.Nm`: the words of the block's first
/// `.Cm` line are the command path, and its `Fl` arguments are its flags.
fn synopsis_commands(page: &str) -> BTreeMap<String, BTreeSet<String>> {
    let start = page
        .find(".Sh SYNOPSIS\n")
        .expect("the page has a SYNOPSIS");
    let rest = &page[start + ".Sh SYNOPSIS\n".len()..];
    let end = rest.find("\n.Sh ").unwrap_or(rest.len());
    let mut out = BTreeMap::new();
    for block in rest[..end]
        .split(".Nm\n")
        .filter(|block| !block.trim().is_empty())
    {
        let path = block
            .lines()
            .find_map(|line| line.strip_prefix(".Cm "))
            .expect("each synopsis names its command with .Cm")
            .to_owned();
        let flags = page_flags(block);
        assert!(
            out.insert(path.clone(), flags).is_none(),
            "the synopsis lists `{path}` twice"
        );
    }
    out
}

#[test]
fn each_synopsis_lists_exactly_its_commands_flags() {
    let mut command = ms_purview_cli::cli::command();
    command.build();
    let mut built = BTreeMap::new();
    clap_commands(&command, "", &mut built);
    let documented = synopsis_commands(&page());
    let built_paths: BTreeSet<_> = built.keys().collect();
    let documented_paths: BTreeSet<_> = documented.keys().collect();
    assert_eq!(
        documented_paths, built_paths,
        "the synopsis lists other commands"
    );
    for (path, flags) in &built {
        assert_eq!(&documented[path], flags, "the synopsis of `{path}` differs");
    }
}

//! The integration tests, one module per file, built as one program: Cargo
//! runs test programs one after another, but the tests of one program at the
//! same time. `cargo test --test suite reads::` runs those of `reads.rs`.
//!
//! `Cargo.toml` turns off Cargo's own discovery of test files, so a new file
//! runs only once it is listed here, or given a `[[test]]` entry there.
//! `every_test_file_is_built` fails on one that is neither.

mod support;

mod accounts;
mod actions;
mod attachments;
mod cli;
mod closes;
mod coverage;
mod creates;
mod documents;
mod downloads;
mod exports;
mod flows;
mod graph;
mod hold_releases;
mod hold_writes;
mod holds;
mod indexes;
mod items;
mod joins;
mod kql;
mod matches;
mod msgs;
mod profiles;
mod pst_exports;
mod psts;
mod reads;
mod records;
mod replays;
mod reports;
mod review_set_exports;
mod review_set_writes;
mod review_sets;
mod several;
mod sources;
mod transcripts;
mod write_allow_list;
mod writes;

/// Each file in `tests/` is built exactly once: as a module above, in a
/// plain `mod` line with no attribute that could leave it out on some
/// platform, or as a plain `[[test]]` program in `Cargo.toml`.
#[test]
fn every_test_file_is_built() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let (list, _) = include_str!("suite.rs").split_once("\n/// Each").unwrap();
    let mut built: Vec<String> = list
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty() && !line.starts_with("//!"))
        .map(|line| {
            line.strip_prefix("mod ")
                .and_then(|line| line.strip_suffix(';'))
                .unwrap_or_else(|| panic!("not a plain `mod` line: {line}"))
                .to_owned()
        })
        .filter(|name| name != "support")
        .collect();
    let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    // A name and a path only: any other key could turn the program off.
    let mut lines = manifest.lines();
    while lines.any(|line| line.trim() == "[[test]]") {
        let entry: Vec<&str> = lines.by_ref().take_while(|line| !line.is_empty()).collect();
        let name = entry
            .first()
            .and_then(|line| line.strip_prefix("name = \""))
            .and_then(|line| line.strip_suffix('"'))
            .unwrap_or_default();
        let plain = [
            format!("name = \"{name}\""),
            format!("path = \"tests/{name}.rs\""),
        ];
        assert_eq!(entry, plain, "a [[test]] entry has a name and a path only");
        built.push(name.to_owned());
    }
    built.sort();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root.join("tests")).unwrap() {
        let path = entry.unwrap().path();
        assert!(
            !path.join("main.rs").exists(),
            "{} is never run: Cargo does not look for test programs here",
            path.display()
        );
        if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path.file_stem().unwrap().to_str().unwrap().to_owned());
        }
    }
    files.sort();
    assert_eq!(
        built, files,
        "left: built, right: the files in tests/; list a new file in tests/suite.rs"
    );
}

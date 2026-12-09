//! `purview parse coverage`: several estimates of one query, on zips the
//! test writes. Local: no host is reachable.

use std::io::Write;
use std::path::{Path, PathBuf};

use ms_purview_cli::cli::execute_with;
use ms_purview_cli::env::Env;
use serde_json::Value;

const LOCATIONS: &str = "DataSourceName,DataSourceType,Location,LocationId,LocationType,\
LocationSubType,Count,Size,Status,ErrorWarning,Query";
const STATISTICS: &str = "DataSourceName,DataSourceType,Location,LocationType,LocationSubType,\
StatType,StatName,OriginalStatName,Value";

/// A Locations row: a mailbox, its subtype and its status, for `query`.
fn row(location: &str, sub_type: &str, status: &str, query: &str) -> String {
    format!("Exchange,Mailbox,{location},1,Mailbox,{sub_type},0,0,{status},,{query}\r\n")
}

/// A Statistics error row for a mailbox.
fn error(location: &str, sub_type: &str) -> String {
    format!(
        "Exchange,Mailbox,{location},Mailbox,{sub_type},Error,OperationCanceledException,,1\r\n"
    )
}

/// An estimate zip named `name` in `dir`: Locations rows, and Statistics
/// rows unless `statistics` is `None`.
fn estimate(
    dir: &Path,
    name: &str,
    locations: &[String],
    statistics: Option<&[String]>,
) -> PathBuf {
    let path = dir.join(name);
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    writer
        .start_file("Locations-2026-01-05_09-00-00.csv", options)
        .unwrap();
    writer
        .write_all(format!("{LOCATIONS}\r\n{}", locations.concat()).as_bytes())
        .unwrap();
    if let Some(statistics) = statistics {
        writer
            .start_file("Statistics-2026-01-05_09-00-00.csv", options)
            .unwrap();
        writer
            .write_all(format!("{STATISTICS}\r\n{}", statistics.concat()).as_bytes())
            .unwrap();
    }
    writer.finish().unwrap();
    path
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
    document: Option<Value>,
}

impl Run {
    fn results(&self) -> &Vec<Value> {
        self.document.as_ref().expect("a JSON document")["results"]
            .as_array()
            .unwrap()
    }

    fn of(&self, location: &str) -> &Value {
        self.results()
            .iter()
            .find(|entry| entry["location"] == location)
            .unwrap_or_else(|| panic!("{location} is not in {:?}", self.document))
    }
}

async fn run(dir: &Path, args: &[&str]) -> Run {
    let (mut env, captured) = Env::in_memory();
    env.config_dir = Some(dir.join("config"));
    let mut argv = vec!["purview", "parse", "coverage"];
    argv.extend_from_slice(args);
    let outcome = execute_with(env, argv).await;
    Run {
        code: outcome.exit_code,
        stdout: captured.stdout.text(),
        stderr: captured.stderr.text(),
        document: outcome.stdout_value,
    }
}

const ALEX: &str = "alex@contoso.example";
const BLAKE: &str = "blake@contoso.example";
const CASEY: &str = "casey@contoso.example";
const PRIMARY: &str = "PrimaryMailBox";

/// Two runs of one query: alex failed in the first and was searched in
/// the second; blake failed in both, the second time only in Statistics;
/// casey never failed.
fn two_runs(dir: &Path) -> (PathBuf, PathBuf) {
    let first = estimate(
        dir,
        "first.zip",
        &[
            row(ALEX, PRIMARY, "Failed", "q"),
            row(BLAKE, PRIMARY, "Failed", "q"),
            row(CASEY, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let second = estimate(
        dir,
        "second.zip",
        &[
            row(ALEX, PRIMARY, "Succeeded", "q"),
            row(BLAKE, PRIMARY, "Succeeded", "q"),
            row(CASEY, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[error(BLAKE, PRIMARY)]),
    );
    (first, second)
}

#[tokio::test]
async fn a_failure_a_later_run_covered_is_told_from_one_no_run_covered() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = two_runs(dir.path());
    let args = [
        first.to_str().unwrap(),
        "--also",
        second.to_str().unwrap(),
        "--json",
    ];
    let found = run(dir.path(), &args).await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert_eq!(found.document.as_ref().unwrap()["count"], 2);
    let blake = found.of(BLAKE);
    assert_eq!(blake["coverage"], "failed");
    assert_eq!(blake["runsFailed"], 2);
    assert_eq!(blake["runsSearchedInFull"], 0);
    assert_eq!(blake["runs"], 2);
    assert_eq!(blake["failureMessage"], "OperationCanceledException");
    assert_eq!(blake["subType"], PRIMARY);
    let alex = found.of(ALEX);
    assert_eq!(alex["coverage"], "searchedInFull");
    assert_eq!(alex["runsFailed"], 1);
    assert_eq!(alex["runsSearchedInFull"], 1);
    // The location no run covered comes first.
    assert_eq!(found.results()[0]["location"], BLAKE);
    // The order of the runs does not change what is found.
    let reversed = [args[2], "--also", args[0], "--json"];
    let again = run(dir.path(), &reversed).await;
    assert_eq!(again.of(BLAKE)["coverage"], "failed");
    assert_eq!(again.of(ALEX)["coverage"], "searchedInFull");
}

#[tokio::test]
async fn all_lists_every_location_and_a_table_ends_with_the_counts() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = two_runs(dir.path());
    let paths = [first.to_str().unwrap(), "--also", second.to_str().unwrap()];
    let found = run(
        dir.path(),
        &[paths[0], paths[1], paths[2], "--all", "--json"],
    )
    .await;
    assert_eq!(found.results().len(), 3);
    assert_eq!(found.of(CASEY)["runsSearchedInFull"], 2);
    let table = run(dir.path(), &paths).await;
    assert_eq!(table.code, 0, "{}", table.stderr);
    assert!(table.stdout.starts_with("LOCATION"), "{}", table.stdout);
    assert!(!table.stdout.contains(CASEY), "{}", table.stdout);
    assert!(
        table.stderr.contains(
            "2 runs of one query: 2 locations failed in at least one, and 1 of them have no \
             run that shows them searched in full"
        ),
        "{}",
        table.stderr
    );
}

#[tokio::test]
async fn a_named_mailbox_is_shown_and_one_no_run_lists_is_not_established() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = two_runs(dir.path());
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            second.to_str().unwrap(),
            "--mailbox",
            "Casey@Contoso.Example",
            "--mailbox",
            "drew@contoso.example",
            "--mailbox",
            "DREW@contoso.example",
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert_eq!(found.results().len(), 4);
    assert_eq!(found.of(CASEY)["coverage"], "searchedInFull");
    let drew = found.of("drew@contoso.example");
    assert_eq!(drew["coverage"], "notEstablished");
    assert_eq!(drew["subType"], Value::Null);
    assert_eq!(drew["runsFailed"], 0);
    // Failed, then not established, then searched in full.
    let order: Vec<&str> = found
        .results()
        .iter()
        .map(|entry| entry["coverage"].as_str().unwrap())
        .collect();
    assert_eq!(
        order,
        [
            "failed",
            "notEstablished",
            "searchedInFull",
            "searchedInFull"
        ]
    );
}

#[tokio::test]
async fn a_run_that_cannot_be_checked_counts_only_its_failures() {
    let dir = tempfile::tempdir().unwrap();
    let first = estimate(
        dir.path(),
        "first.zip",
        &[row(ALEX, PRIMARY, "Failed", "q")],
        Some(&[]),
    );
    // No Status column value: the row cannot show alex searched in full.
    let second = estimate(
        dir.path(),
        "second.zip",
        &[
            format!("Exchange,Mailbox,{ALEX},1,Mailbox,{PRIMARY},0,0,,,q\r\n"),
            row(BLAKE, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            second.to_str().unwrap(),
            "--all",
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert_eq!(found.of(ALEX)["coverage"], "failed");
    assert_eq!(found.of(BLAKE)["coverage"], "notEstablished");
    assert!(
        found
            .stderr
            .contains("warning: run 2 cannot show a location searched in full"),
        "{}",
        found.stderr
    );
}

#[tokio::test]
async fn runs_of_different_queries_and_zips_that_are_not_estimates_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let first = estimate(
        dir.path(),
        "first.zip",
        &[row(ALEX, PRIMARY, "Failed", "orders")],
        Some(&[]),
    );
    let other = estimate(
        dir.path(),
        "other.zip",
        &[row(ALEX, PRIMARY, "Succeeded", "invoices")],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            other.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 1);
    let message = found.document.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.contains("run 1 and run 2 are estimates of different queries"),
        "{message}"
    );
    assert!(
        !message.contains("orders") && !message.contains("invoices"),
        "{message}"
    );
    assert!(!message.contains("first.zip"), "{message}");
    // A zip with no Statistics file is not an estimate.
    let report = estimate(
        dir.path(),
        "report.zip",
        &[row(ALEX, PRIMARY, "Succeeded", "orders")],
        None,
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            report.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 1);
    let error = &found.document.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "NotAReportZip");
    assert!(
        error["message"].as_str().unwrap().contains("run 2"),
        "{error}"
    );
    // A path that cannot be read names the run, never the path.
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            dir.path().join("missing.zip").to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 1);
    let message = found.document.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("run 2"), "{message}");
    assert!(!message.contains("missing.zip"), "{message}");
}

#[tokio::test]
async fn one_run_alone_and_blank_values_are_handled_before_anything_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = two_runs(dir.path());
    // One run is allowed: its failures, none covered.
    let found = run(dir.path(), &[first.to_str().unwrap(), "--json"]).await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert_eq!(found.results().len(), 2);
    assert_eq!(found.of(ALEX)["coverage"], "failed");
    for args in [
        vec![first.to_str().unwrap(), "--mailbox", " ", "--json"],
        vec![first.to_str().unwrap(), "--also", "", "--json"],
    ] {
        let found = run(dir.path(), &args).await;
        assert_eq!(found.code, 1, "{args:?}");
    }
}

#[tokio::test]
async fn a_run_of_two_queries_is_refused_and_a_failure_leaves_stderr_empty() {
    let dir = tempfile::tempdir().unwrap();
    // The first run warns (a row with no status); the second is refused.
    let first = estimate(
        dir.path(),
        "first.zip",
        &[format!(
            "Exchange,Mailbox,{ALEX},1,Mailbox,{PRIMARY},0,0,,,q\r\n"
        )],
        Some(&[]),
    );
    let mixed = estimate(
        dir.path(),
        "mixed.zip",
        &[
            row(ALEX, PRIMARY, "Succeeded", "q"),
            row(BLAKE, PRIMARY, "Succeeded", "other"),
        ],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            mixed.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 1);
    let message = found.document.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.contains("run 2 holds rows of more than one query"),
        "{message}"
    );
    assert!(found.stderr.is_empty(), "{}", found.stderr);
    // The same first run with a good second: its warnings name the run.
    let second = estimate(
        dir.path(),
        "second.zip",
        &[row(ALEX, PRIMARY, "Succeeded", "q")],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            second.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert!(
        found
            .stderr
            .contains("warning: run 1: 1 Locations or Statistics rows"),
        "{}",
        found.stderr
    );
}

#[tokio::test]
async fn a_failure_absent_from_a_clean_run_stays_failed_and_another_status_shows_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let first = estimate(
        dir.path(),
        "first.zip",
        &[
            row(ALEX, PRIMARY, "Failed", "q"),
            row(BLAKE, PRIMARY, "Failed", "q"),
            row(BLAKE, "ArchiveMailBox", "Succeeded", "q"),
        ],
        Some(&[]),
    );
    // The second run has no failure. It does not list alex at all, and
    // gives blake's primary mailbox a status that is not Succeeded.
    let second = estimate(
        dir.path(),
        "second.zip",
        &[
            row(BLAKE, PRIMARY, "PartiallySucceeded", "q"),
            row(CASEY, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            second.to_str().unwrap(),
            "--mailbox",
            BLAKE,
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert_eq!(found.of(ALEX)["coverage"], "failed");
    // Both of blake's subtypes are shown: one failed, one searched.
    let blake: Vec<(&str, &str)> = found
        .results()
        .iter()
        .filter(|entry| entry["location"] == BLAKE)
        .map(|entry| {
            (
                entry["subType"].as_str().unwrap(),
                entry["coverage"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        blake,
        [(PRIMARY, "failed"), ("ArchiveMailBox", "searchedInFull")]
    );
    assert_eq!(found.results().len(), 3);
}

/// An estimate zip as `estimate` writes, with a Summary file that names
/// the case and the search.
fn estimate_of(dir: &Path, name: &str, case: &str, search: &str, locations: &[String]) -> PathBuf {
    let summary = format!("Case Name,{case},\r\nSearch Name,{search},\r\n");
    with_summary(dir, name, &summary, locations)
}

/// An estimate zip with no failure and the Summary file `summary`.
fn with_summary(dir: &Path, name: &str, summary: &str, locations: &[String]) -> PathBuf {
    let path = dir.join(name);
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default();
    let files = [
        (
            "Locations-2026-01-05_09-00-00.csv",
            format!("{LOCATIONS}\r\n{}", locations.concat()),
        ),
        (
            "Statistics-2026-01-05_09-00-00.csv",
            format!("{STATISTICS}\r\n"),
        ),
        ("Summary-2026-01-05_09-00-00.csv", summary.to_owned()),
    ];
    for (entry, text) in files {
        writer.start_file(entry, options).unwrap();
        writer.write_all(text.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    path
}

#[tokio::test]
async fn runs_with_no_failure_say_that_every_location_was_searched_in_full() {
    let dir = tempfile::tempdir().unwrap();
    let rows = [
        row(ALEX, PRIMARY, "Succeeded", "q"),
        row(ALEX, "ArchiveMailBox", "Succeeded", "q"),
    ];
    let first = estimate_of(dir.path(), "first.zip", "Orders", "Alex", &rows);
    let second = estimate_of(dir.path(), "second.zip", "Orders", "Alex", &rows);
    let paths = [first.to_str().unwrap(), "--also", second.to_str().unwrap()];
    let found = run(dir.path(), &[paths[0], paths[1], paths[2], "--json"]).await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert_eq!(found.stderr, "");
    let document = found.document.as_ref().unwrap();
    assert_eq!(document["count"], 0);
    assert_eq!(document["allSearchedInFull"], true);
    assert_eq!(document["locationsListed"], 2);
    assert_eq!(document["sameSearchVerified"], true);
    let table = run(dir.path(), &paths).await;
    assert!(
        table.stderr.contains(
            "2 runs of one query: no location is recorded as failed in any; every one of the 2 locations \
             listed was searched in full in at least one run"
        ),
        "{}",
        table.stderr
    );
    // The list alone has nowhere to carry the statement.
    let only = run(dir.path(), &[paths[0], "--json", "--results-only"]).await;
    assert_eq!(only.document, Some(serde_json::json!([])));
    // A mailbox that no run lists is not shown searched in full.
    let named = run(dir.path(), &[paths[0], "--mailbox", BLAKE, "--json"]).await;
    assert_eq!(named.document.as_ref().unwrap()["allSearchedInFull"], false);
    let named = run(dir.path(), &[paths[0], "--mailbox", BLAKE]).await;
    assert!(
        named.stderr.contains(
            "each of the 2 locations listed was searched in full in at least one run; 1 of \
             the mailboxes named are in no run, so they are not shown searched in full"
        ),
        "{}",
        named.stderr
    );
}

#[tokio::test]
async fn all_searched_in_full_needs_every_location_shown_so_by_some_run() {
    let dir = tempfile::tempdir().unwrap();
    // A failure that a second run covered: every location is still shown
    // searched in full.
    let first = estimate_of(
        dir.path(),
        "first.zip",
        "Orders",
        "Alex",
        &[row(ALEX, PRIMARY, "Failed", "q")],
    );
    let second = estimate_of(
        dir.path(),
        "second.zip",
        "Orders",
        "Alex",
        &[row(ALEX, PRIMARY, "Succeeded", "q")],
    );
    let paths = [first.to_str().unwrap(), "--also", second.to_str().unwrap()];
    let covered = run(dir.path(), &[paths[0], paths[1], paths[2], "--json"]).await;
    let document = covered.document.as_ref().unwrap();
    assert_eq!(document["count"], 1);
    assert_eq!(document["allSearchedInFull"], true);
    let alone = run(dir.path(), &[paths[0], "--json"]).await;
    assert_eq!(alone.document.as_ref().unwrap()["allSearchedInFull"], false);
    // No failure is not enough: a run with a row it cannot read cannot
    // show a location searched in full, and neither can a status that is
    // not Succeeded or a run that lists nothing.
    let unchecked = estimate(
        dir.path(),
        "unchecked.zip",
        &[
            format!("Exchange,Mailbox,,1,Mailbox,{PRIMARY},0,0,Succeeded,,q\r\n"),
            row(ALEX, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let other_status = estimate(
        dir.path(),
        "status.zip",
        &[row(ALEX, PRIMARY, "Pending", "q")],
        Some(&[]),
    );
    let empty = estimate(dir.path(), "empty.zip", &[], Some(&[]));
    for path in [&unchecked, &other_status, &empty] {
        let found = run(dir.path(), &[path.to_str().unwrap(), "--json"]).await;
        let document = found.document.as_ref().unwrap();
        assert_eq!(document["count"], 0, "{path:?}");
        assert_eq!(document["allSearchedInFull"], false, "{path:?}");
    }
    for (path, line) in [
        (
            &other_status,
            "1 runs of one query: no location is recorded as failed in any; 1 of the 1 \
             locations listed have no run that shows them searched in full (--all lists each)",
        ),
        (
            &empty,
            "1 runs of one query: no location is recorded as failed in any; no run lists a \
             location, so none is shown searched in full",
        ),
    ] {
        let table = run(dir.path(), &[path.to_str().unwrap()]).await;
        assert!(table.stderr.contains(line), "{}", table.stderr);
    }
}

#[tokio::test]
async fn estimates_of_two_searches_with_one_query_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mailbox = [row(ALEX, PRIMARY, "Succeeded", "q")];
    let first = estimate_of(dir.path(), "first.zip", "Orders", "Alex mailbox", &mailbox);
    let refused = |found: &Run, earlier: usize, later: usize, kind: &str| {
        assert_eq!(found.code, 1);
        assert_eq!(found.stderr, "");
        let message = found.document.as_ref().unwrap()["error"]["message"]
            .as_str()
            .unwrap();
        assert_eq!(
            message,
            format!(
                "run {earlier} and run {later} are estimates of different searches (their \
                 Summary files give different {kind} names), so their locations cannot be \
                 compared; if they are of one search that was renamed, or whose case was, \
                 add --allow-renamed"
            )
        );
    };
    for (case, search, kind) in [
        ("Orders", "Alex and OneDrive", "search"),
        ("Returns", "Alex mailbox", "case"),
    ] {
        let other = estimate_of(dir.path(), "other.zip", case, search, &mailbox);
        let paths = [first.to_str().unwrap(), "--also", other.to_str().unwrap()];
        let found = run(dir.path(), &[paths[0], paths[1], paths[2], "--json"]).await;
        refused(&found, 1, 2, kind);
    }
    // Each name is compared with the first run that gives it: a run with
    // no Summary, or with a case name and no search name, hides nothing.
    let bare = estimate(dir.path(), "bare.zip", &mailbox, Some(&[]));
    let other = estimate_of(dir.path(), "other.zip", "Returns", "Alex mailbox", &mailbox);
    let found = run(
        dir.path(),
        &[
            bare.to_str().unwrap(),
            "--also",
            first.to_str().unwrap(),
            "--also",
            other.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    refused(&found, 2, 3, "case");
    let case_only = with_summary(dir.path(), "case.zip", "Case Name,Returns,\r\n", &mailbox);
    let found = run(
        dir.path(),
        &[
            case_only.to_str().unwrap(),
            "--also",
            first.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    refused(&found, 1, 2, "case");
}

#[tokio::test]
async fn runs_that_list_different_locations_or_name_no_search_are_warned_about() {
    let dir = tempfile::tempdir().unwrap();
    let first = estimate_of(
        dir.path(),
        "first.zip",
        "Orders",
        "Alex",
        &[
            row(ALEX, PRIMARY, "Succeeded", "q"),
            row(BLAKE, PRIMARY, "Succeeded", "q"),
        ],
    );
    // Run 2 gives no search name, lacks blake, and adds casey and a second
    // spelling of alex, which is the same location.
    let second = estimate(
        dir.path(),
        "second.zip",
        &[
            row("ALEX@contoso.example", "primarymailbox", "Succeeded", "q"),
            row(CASEY, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            second.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert!(
        found.stderr.contains(
            "warning: run 2 does not give its search's name, so it could not be checked to be \
             an estimate of the same search as the others"
        ),
        "{}",
        found.stderr
    );
    assert!(
        found.stderr.contains(
            "warning: run 2 has 1 locations that run 1 does not, and lacks 1 that run 1 has"
        ),
        "{}",
        found.stderr
    );
    for name in [ALEX, BLAKE, CASEY] {
        assert!(!found.stderr.contains(name), "{}", found.stderr);
    }
    let document = found.document.as_ref().unwrap();
    assert_eq!(document["locationsListed"], 3);
    // Run 2 gave no search name, so the runs were not shown to be of one
    // search.
    assert_eq!(document["sameSearchVerified"], false);
    // Nor are they when a run gives the search's name and not its case's.
    let rows = [row(ALEX, PRIMARY, "Succeeded", "q")];
    let no_case = with_summary(dir.path(), "nocase.zip", "Search Name,Alex,\r\n", &rows);
    let whole = estimate_of(dir.path(), "whole.zip", "Orders", "Alex", &rows);
    let found = run(
        dir.path(),
        &[
            no_case.to_str().unwrap(),
            "--also",
            whole.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    let document = found.document.as_ref().unwrap();
    assert_eq!(document["allSearchedInFull"], true);
    assert_eq!(document["sameSearchVerified"], false);
    // One run alone has nothing to be compared with.
    let alone = run(dir.path(), &[second.to_str().unwrap(), "--json"]).await;
    assert_eq!(alone.stderr, "");
    assert_eq!(alone.document.as_ref().unwrap()["sameSearchVerified"], true);
    // A failure with no Locations row that the rerun lists, under another
    // subtype, is no difference between the runs.
    let failed = estimate(
        dir.path(),
        "failed.zip",
        &[row(ALEX, PRIMARY, "Succeeded", "q")],
        Some(&[error(BLAKE, "")]),
    );
    let rerun = estimate(
        dir.path(),
        "rerun.zip",
        &[
            row(ALEX, PRIMARY, "Succeeded", "q"),
            row(BLAKE, PRIMARY, "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let found = run(
        dir.path(),
        &[
            failed.to_str().unwrap(),
            "--also",
            rerun.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert!(
        !found.stderr.contains("locations that run 1"),
        "{}",
        found.stderr
    );
}

#[tokio::test]
async fn a_rerun_that_lists_every_subtype_clears_a_failure_that_names_none() {
    let dir = tempfile::tempdir().unwrap();
    // The first run fails the whole of Alex's mailbox, naming no subtype.
    let first = estimate(
        dir.path(),
        "first.zip",
        &[
            row(ALEX, PRIMARY, "Succeeded", "q"),
            row(ALEX, "ArchiveMailBox", "Succeeded", "q"),
        ],
        Some(&[error(ALEX, "")]),
    );
    let both = estimate(
        dir.path(),
        "both.zip",
        &[
            row(ALEX, PRIMARY, "Succeeded", "q"),
            row(ALEX, "ArchiveMailBox", "Succeeded", "q"),
        ],
        Some(&[]),
    );
    let primary_only = estimate(
        dir.path(),
        "primary.zip",
        &[row(ALEX, PRIMARY, "Succeeded", "q")],
        Some(&[]),
    );
    let alone = run(dir.path(), &[first.to_str().unwrap(), "--json"]).await;
    assert_eq!(alone.document.as_ref().unwrap()["allSearchedInFull"], false);
    // A rerun that lists both subtypes as Succeeded shows the whole
    // mailbox searched in full.
    let args = [
        first.to_str().unwrap(),
        "--also",
        both.to_str().unwrap(),
        "--json",
    ];
    let covered = run(dir.path(), &args).await;
    let document = covered.document.as_ref().unwrap();
    assert_eq!(document["allSearchedInFull"], true, "{document}");
    let whole = covered
        .results()
        .iter()
        .find(|entry| entry["subType"].is_null())
        .unwrap();
    assert_eq!(whole["coverage"], "searchedInFull");
    assert_eq!(
        (&whole["runsFailed"], &whole["runsSearchedInFull"]),
        (&1.into(), &1.into())
    );
    // A rerun that lists only one of the subtypes the runs name does not.
    let args = [
        first.to_str().unwrap(),
        "--also",
        primary_only.to_str().unwrap(),
        "--json",
    ];
    let partial = run(dir.path(), &args).await;
    let document = partial.document.as_ref().unwrap();
    assert_eq!(document["allSearchedInFull"], false, "{document}");
    // When the run that failed lists no row for the mailbox, nothing says
    // what failed, and no rerun clears it.
    let unlisted = estimate(dir.path(), "unlisted.zip", &[], Some(&[error(ALEX, "")]));
    let args = [
        unlisted.to_str().unwrap(),
        "--also",
        both.to_str().unwrap(),
        "--json",
    ];
    let unknown = run(dir.path(), &args).await;
    let document = unknown.document.as_ref().unwrap();
    assert_eq!(document["allSearchedInFull"], false, "{document}");
}

#[tokio::test]
async fn allow_renamed_reads_runs_whose_names_differ_and_says_they_are_unverified() {
    let dir = tempfile::tempdir().unwrap();
    let failed = [row(ALEX, PRIMARY, "Failed", "q")];
    let covered = [row(ALEX, PRIMARY, "Succeeded", "q")];
    let first = estimate_of(dir.path(), "first.zip", "Orders", "Alex mailbox", &failed);
    let renamed = estimate_of(dir.path(), "renamed.zip", "Returns", "Alex", &covered);
    let again = estimate_of(dir.path(), "again.zip", "Returns", "Alex", &covered);
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            renamed.to_str().unwrap(),
            "--also",
            again.to_str().unwrap(),
            "--allow-renamed",
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stdout);
    let document = found.document.as_ref().unwrap();
    assert_eq!(document["allSearchedInFull"], true);
    assert_eq!(document["sameSearchVerified"], false);
    // One warning for each kind of name, naming every run that differs
    // by position only.
    assert_eq!(
        found.stderr,
        "warning: the runs give 2 different search names (run 1's is not that of run 2, 3); \
         --allow-renamed reads them as estimates of one search, which their files cannot show\n\
         warning: the runs give 2 different case names (run 1's is not that of run 2, 3); \
         --allow-renamed reads them as estimates of one search, which their files cannot show\n"
    );
    assert!(!found.stderr.contains("Orders") && !found.stderr.contains("Returns"));
    // The flag changes nothing for runs whose names agree, and it does
    // not cover runs of different queries.
    let same = estimate_of(dir.path(), "same.zip", "Orders", "Alex mailbox", &covered);
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            same.to_str().unwrap(),
            "--allow-renamed",
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stdout);
    assert_eq!(found.stderr, "");
    assert_eq!(found.document.as_ref().unwrap()["sameSearchVerified"], true);
    // A third name among the runs is counted, and its run named.
    let third = estimate_of(dir.path(), "third.zip", "Refunds", "Alex", &covered);
    let paths = [&first, &renamed, &third].map(|path| path.to_str().unwrap().to_owned());
    let found = run(
        dir.path(),
        &[
            &paths[0],
            "--also",
            &paths[1],
            "--also",
            &paths[2],
            "--allow-renamed",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stderr);
    assert!(
        found.stderr.contains(
            "warning: the runs give 3 different case names (run 1's is not that of run 2, 3)"
        ),
        "{}",
        found.stderr
    );
    // Without --json the last line says what the envelope's key says.
    assert!(
        found.stderr.trim_end().ends_with(
            "was searched in full in at least one run; the runs were not shown to be \
             estimates of one search"
        ),
        "{}",
        found.stderr
    );
    // --results-only prints the list alone; the warnings still say it.
    let found = run(
        dir.path(),
        &[
            &paths[0],
            "--also",
            &paths[1],
            "--allow-renamed",
            "--json",
            "--results-only",
        ],
    )
    .await;
    assert_eq!(found.code, 0, "{}", found.stdout);
    assert!(found.document.as_ref().unwrap().is_array());
    assert!(
        found.stderr.contains("--allow-renamed reads them"),
        "{}",
        found.stderr
    );
    let other_query = estimate_of(
        dir.path(),
        "query.zip",
        "Returns",
        "Alex",
        &[row(ALEX, PRIMARY, "Succeeded", "other")],
    );
    let found = run(
        dir.path(),
        &[
            first.to_str().unwrap(),
            "--also",
            other_query.to_str().unwrap(),
            "--allow-renamed",
            "--json",
        ],
    )
    .await;
    assert_eq!(found.code, 1);
    assert!(
        found.stdout.contains("different queries"),
        "{}",
        found.stdout
    );
}

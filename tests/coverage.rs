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

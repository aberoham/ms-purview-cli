//! `purview export index` in-process on items zips and export reports
//! written here from synthetic entries and rows. The command is local, so
//! every `Env` keeps the unreachable hosts of `Env::in_memory()`: a network
//! call would fail it.

use std::io::Write;
use std::path::{Path, PathBuf};

use ms_purview_cli::cli::execute_with;
use ms_purview_cli::env::Env;
use serde_json::Value;

const HEADER: &str = "Internet message ID,Immutable ID,Item class,Date,Sender,Subject/Title,\
                      Conversation name,Conversation type,Recipient count,Workload,\
                      Has attachment,Location ID,Target path,Status";

/// The part name the tests' report rows mostly name.
const PART: &str = "Items.1.001.export_2026_07_01_0900Z.zip";
/// A second part.
const PART_2: &str = "Items.1.002.export_2026_07_01_0900Z.zip";

/// The entry name of item `n`: 32 hexadecimal digits.
fn entry(n: u32) -> String {
    format!("Exchange/Items/{n:032x}.msg")
}

/// The `Target path` of item `n` in `part`, as the report writes it.
fn target(part: &str, n: u32) -> String {
    format!("{part}\\Exchange\\Items\\{n:032x}.msg")
}

/// One report row for item `n`.
fn row(n: u32, target: &str) -> String {
    format!(
        "<m{n}@contoso.example>,IMM{n},IPM.Note,2026-07-0{n} 08:00:00Z,\
         \"Alex <alex@contoso.example>\",Orders {n},,Mail,{},Exchange,False,\
         00000000-0000-4000-8000-{n:012},{target},Successful\n",
        n + 2
    )
}

/// Writes a zip of `entries` (name, body) at `path`; a name ending in `/`
/// is a directory.
fn zip_at(path: &Path, entries: &[(String, Vec<u8>)]) -> PathBuf {
    let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, body) in entries {
        if name.ends_with('/') {
            writer.add_directory(name.as_str(), options).unwrap();
            continue;
        }
        writer.start_file(name.as_str(), options).unwrap();
        writer.write_all(body).unwrap();
    }
    writer.finish().unwrap();
    path.to_path_buf()
}

/// An items zip at `dir/name` holding items `items`, each `n * 100`
/// bytes, with the two directory entries an export has.
fn items_zip(dir: &Path, name: &str, items: &[u32]) -> PathBuf {
    let mut entries = vec![
        ("Exchange/".to_owned(), Vec::new()),
        ("Exchange/Items/".to_owned(), Vec::new()),
    ];
    for n in items {
        entries.push((entry(*n), vec![b'x'; *n as usize * 100]));
    }
    zip_at(&dir.join(name), &entries)
}

/// An export's report zip whose items file holds `rows`.
fn report_zip(dir: &Path, rows: &[String]) -> PathBuf {
    let items = format!("\u{feff}{HEADER}\n{}", rows.concat());
    zip_at(
        &dir.join("Reports-case-search-StartDirectExport-export-2026-07-01.zip"),
        &[
            ("Items_0_2026-07-01.csv".to_owned(), items.into_bytes()),
            (
                "Locations-1.csv".to_owned(),
                b"Location,Status\nalex@contoso.example,Succeeded\n".to_vec(),
            ),
        ],
    )
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
    document: Option<Value>,
}

impl Run {
    /// The JSON Lines records on stdout.
    fn records(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

async fn run(dir: &Path, args: &[&str]) -> Run {
    let (mut env, captured) = Env::in_memory();
    env.config_dir = Some(dir.join("config"));
    let mut argv = vec!["purview"];
    argv.extend_from_slice(args);
    let outcome = execute_with(env, argv).await;
    Run {
        code: outcome.exit_code,
        stdout: captured.stdout.text(),
        stderr: captured.stderr.text(),
        document: outcome.stdout_value,
    }
}

fn with_config(dir: &Path, config: &str) {
    let dir = dir.join("config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), config).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            dir.join("config.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
}

/// The compressed size the zip's directory gives `name`.
fn compressed_size(zip: &Path, name: &str) -> u64 {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
    let size = archive.by_name(name).unwrap().compressed_size();
    size
}

fn path(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The row fields every record carries, `null` when it has no row.
const ROW_FIELDS: [&str; 15] = [
    "key",
    "keyKind",
    "class",
    "date",
    "sender",
    "senderDomain",
    "recipientCount",
    "title",
    "conversationType",
    "workload",
    "hasAttachment",
    "immutableId",
    "internetMessageId",
    "locationId",
    "exportStatus",
];

#[tokio::test]
async fn without_a_report_every_entry_is_listed_with_joined_null() {
    // Flow 13 of docs/SPEC.md section 8.5.
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1, 2, 3]);
    let run = run(dir.path(), &["export", "index", path(&zip)]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let records = run.records();
    assert_eq!(records.len(), 3, "{}", run.stdout);
    for (record, n) in records.iter().zip([1_u64, 2, 3]) {
        assert_eq!(record["entry"], entry(n as u32));
        assert_eq!(record["part"], PART);
        assert_eq!(record["size"], n * 100);
        assert_eq!(
            record["compressedSize"],
            compressed_size(&zip, &entry(n as u32))
        );
        assert_ne!(record["compressedSize"], record["size"]);
        assert_eq!(record.get("joined"), Some(&Value::Null), "{record}");
        for key in ROW_FIELDS {
            assert_eq!(record.get(key), Some(&Value::Null), "{key}: {record}");
        }
    }
    assert_eq!(
        run.stderr,
        "export index: 3 entries listed; 2 empty folders not listed\n  no --report: \
         nothing shows whether the export is complete\n"
    );
}

#[tokio::test]
async fn with_a_report_each_entry_gets_its_rows_fields() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1, 2]);
    let report = report_zip(
        dir.path(),
        &[row(2, &target(PART, 2)), row(1, &target(PART, 1))],
    );
    let run = run(
        dir.path(),
        &["export", "index", path(&zip), "--report", path(&report)],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let records = run.records();
    assert_eq!(records.len(), 2);
    let first = &records[0];
    assert_eq!(first["entry"], entry(1));
    assert_eq!(first["joined"], true);
    assert_eq!(first["key"], "<m1@contoso.example>");
    assert_eq!(first["keyKind"], "internetMessageId");
    assert_eq!(first["class"], "IPM.Note");
    assert_eq!(first["date"], "2026-07-01T08:00:00Z");
    assert_eq!(first["sender"], "Alex <alex@contoso.example>");
    assert_eq!(first["senderDomain"], "contoso.example");
    assert_eq!(first["title"], "Orders 1");
    assert_eq!(first["workload"], "Exchange");
    assert_eq!(first["hasAttachment"], false);
    assert_eq!(first["recipientCount"], 3);
    assert_eq!(first["internetMessageId"], "<m1@contoso.example>");
    assert_eq!(first["immutableId"], "IMM1");
    assert_eq!(first["conversationType"], "Mail");
    assert_eq!(first["locationId"], "00000000-0000-4000-8000-000000000001");
    assert_eq!(first["exportStatus"], "Successful");
    assert_eq!(records[1]["key"], "<m2@contoso.example>");
    assert_eq!(
        run.stderr,
        "export index: 2 entries listed, 2 joined, 0 unjoined; 2 empty folders not listed\n"
    );
}

#[tokio::test]
async fn unjoined_entries_and_rows_and_missing_parts_exit_4_with_their_counts() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1, 2, 3]);
    let report = report_zip(
        dir.path(),
        &[
            // Item 1 joins; its repeat does not.
            row(1, &target(PART, 1)),
            row(1, &target(PART, 1)).replace("Orders 1", "Later"),
            // Items 2 and 3 have no row; item 4 has a row and no entry.
            row(4, &target(PART, 4)),
            // Two rows in a part not given, and one with no Target path.
            row(5, &target(PART_2, 5)),
            row(6, &target(PART_2, 6)),
            row(7, ""),
        ],
    );
    let args = ["export", "index", path(&zip), "--report", path(&report)];
    let run = run(dir.path(), &args).await;
    assert_eq!(run.code, 4, "{}", run.stderr);
    let records = run.records();
    assert_eq!(records.len(), 3, "stdout holds only records");
    let joined: Vec<&Value> = records.iter().map(|record| &record["joined"]).collect();
    assert_eq!(joined, [&Value::Bool(true), &false.into(), &false.into()]);
    assert!(records[1]["key"].is_null());
    assert_eq!(records[0]["title"], "Orders 1", "the first row is kept");
    assert_eq!(
        run.stderr,
        "export index: 3 entries listed, 1 joined, 2 unjoined; 2 empty folders not listed\n\
         incomplete: EntriesUnjoined: 2 entries have no row in the report\n\
         incomplete: RowsUnjoined: 3 report rows have no entry: 1 not matched in its part, 1 repeats \
         an earlier row's Target path, 1 without a Target path that can be read\n\
         incomplete: PartMissing: 2 report rows are in 1 part not given\n"
    );

    // --json gives the whole envelope with the outcome, even under
    // --results-only.
    let mut json_args = vec!["--json", "--results-only"];
    json_args.extend_from_slice(&args);
    let json = self::run(dir.path(), &json_args).await;
    assert_eq!(json.code, 4);
    let document = json.document.unwrap();
    assert_eq!(document["count"], 3);
    assert_eq!(document["results"].as_array().unwrap().len(), 3);
    assert_eq!(document["outcome"]["code"], "Incomplete");
    let codes: Vec<&str> = document["outcome"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|reason| reason["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["EntriesUnjoined", "RowsUnjoined", "PartMissing"]);
}

#[tokio::test]
async fn a_complete_json_run_honours_results_only() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1]);
    let report = report_zip(dir.path(), &[row(1, &target(PART, 1))]);
    let run = run(
        dir.path(),
        &[
            "--json",
            "--results-only",
            "export",
            "index",
            path(&zip),
            "--report",
            path(&report),
        ],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let document = run.document.unwrap();
    assert_eq!(document.as_array().unwrap().len(), 1, "{document}");
    assert_eq!(document[0]["joined"], true);
}

#[tokio::test]
async fn several_parts_join_by_the_server_names_in_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    // The second part was saved under another name, which the manifest
    // maps to the name the service gave it.
    let first = items_zip(dir.path(), PART, &[1]);
    // Both parts hold item 1, each with its own row.
    let second = items_zip(dir.path(), "renamed.zip", &[1]);
    let size = std::fs::metadata(&second).unwrap().len();
    manifest(dir.path(), "renamed.zip", PART_2, size);
    let report = report_zip(
        dir.path(),
        &[
            row(1, &target(PART_2, 1)).replace("Orders 1", "Second part"),
            row(1, &target(PART, 1)),
        ],
    );
    let run = run(
        dir.path(),
        &[
            "export",
            "index",
            path(&first),
            path(&second),
            "--report",
            path(&report),
        ],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let records = run.records();
    assert_eq!(records[1]["part"], PART_2);
    assert!(records.iter().all(|record| record["joined"] == true));
    assert_eq!(records[0]["title"], "Orders 1");
    assert_eq!(records[1]["title"], "Second part");

    // Two files with one part name are refused before anything is
    // written.
    std::fs::create_dir(dir.path().join("copy")).unwrap();
    let copy = items_zip(&dir.path().join("copy"), PART, &[3]);
    let twice = self::run(
        dir.path(),
        &["--json", "export", "index", path(&first), path(&copy)],
    )
    .await;
    assert_eq!(twice.code, 1);
    assert!(twice.document.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("same part name"));
}

#[tokio::test]
async fn a_report_given_as_its_items_csv_joins_the_same_way() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1]);
    let csv = dir.path().join("Items_0_2026-07-01.csv");
    std::fs::write(
        &csv,
        format!("\u{feff}{HEADER}\n{}", row(1, &target(PART, 1))),
    )
    .unwrap();
    let run = run(
        dir.path(),
        &["export", "index", path(&zip), "--report", path(&csv)],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    // The same record as from the report zip holding that file.
    let report = report_zip(dir.path(), &[row(1, &target(PART, 1))]);
    let from_zip = self::run(
        dir.path(),
        &["export", "index", path(&zip), "--report", path(&report)],
    )
    .await;
    assert_eq!(run.records(), from_zip.records());
    assert_eq!(run.records()[0]["exportStatus"], "Successful");
}

#[tokio::test]
async fn an_item_report_without_target_path_and_a_report_given_as_items_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1]);
    // An item report's rows have no Target path column here.
    let item_report = zip_at(
        &dir.path().join("item-report.zip"),
        &[(
            "Items_0_2026.csv".to_owned(),
            b"Internet message ID,Item class\n<m1@contoso.example>,IPM.Note\n".to_vec(),
        )],
    );
    let run = run(
        dir.path(),
        &[
            "--json",
            "export",
            "index",
            path(&zip),
            "--report",
            path(&item_report),
        ],
    )
    .await;
    assert_eq!(run.code, 1);
    let error = &run.document.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "NotAReportZip", "{error}");

    let report = report_zip(dir.path(), &[row(1, &target(PART, 1))]);
    let swapped = self::run(dir.path(), &["--json", "export", "index", path(&report)]).await;
    assert_eq!(swapped.code, 1);
    assert!(swapped.document.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--report"));
}

#[tokio::test]
async fn bad_flags_and_limits_are_refused_without_repeating_values() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1, 2, 3]);
    let zip = path(&zip);
    // The flags are refused before config.json, which cannot be read, is.
    with_config(dir.path(), "not json");
    for (args, wanted) in [
        (vec!["--json", "export", "index", ""], "<ITEMS_ZIP>"),
        (vec!["--json", "export", "index", "  "], "<ITEMS_ZIP>"),
        (
            vec!["--json", "export", "index", zip, "--report", " "],
            "--report",
        ),
        (
            vec!["--json", "export", "index", zip, "--report", ""],
            "--report",
        ),
        (
            vec!["--json", "export", "index", zip, "--jsonl"],
            "--jsonl and --json",
        ),
    ] {
        let run = run(dir.path(), &args).await;
        assert_eq!(run.code, 1, "{args:?}");
        let message = run.document.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(message.contains(wanted), "{message}");
    }
    let plain = run(dir.path(), &["export", "index", zip, "--force-buffer"]).await;
    assert_eq!(plain.code, 1);
    assert!(plain.stderr.contains("--force-buffer goes with --json"));
    let rows = run(dir.path(), &["--plain", "export", "index", zip]).await;
    assert_eq!(rows.code, 1);
    assert!(rows.stdout.is_empty());
    assert!(rows.stderr.contains("--plain"), "{}", rows.stderr);

    // limits.export_zip_entries caps the entries, counted with the
    // directories.
    with_config(dir.path(), r#"{"limits": {"export_zip_entries": 4}}"#);
    let capped = run(dir.path(), &["--json", "export", "index", zip]).await;
    assert_eq!(capped.code, 1);
    let error = capped.document.unwrap()["error"].clone();
    assert_eq!(error["code"], "HostileZip");
    assert!(!error["message"].as_str().unwrap().contains('4'), "{error}");
    with_config(dir.path(), r#"{"limits": {"export_zip_entries": 5}}"#);
    let fits = run(dir.path(), &["export", "index", zip]).await;
    assert_eq!(fits.code, 0, "{}", fits.stderr);
    with_config(dir.path(), r#"{"limits": {"export_zip_entries": "many"}}"#);
    let bad = run(dir.path(), &["--json", "export", "index", zip]).await;
    assert_eq!(bad.code, 1);
    let message = bad.document.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.contains("limits.export_zip_entries"), "{message}");
    assert!(!message.contains("many"), "{message}");
}

#[tokio::test]
async fn a_part_that_cannot_be_read_stops_the_run_before_any_record() {
    let dir = tempfile::tempdir().unwrap();
    let good = items_zip(dir.path(), PART, &[1]);
    let bad = dir.path().join(PART_2);
    std::fs::write(&bad, b"not a zip").unwrap();
    let run = run(dir.path(), &["export", "index", path(&good), path(&bad)]).await;
    assert_eq!(run.code, 1);
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert!(run.stderr.starts_with("Error: "), "{}", run.stderr);
}

#[tokio::test]
async fn wrap_untrusted_wraps_row_text_and_the_part() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1]);
    let report = report_zip(dir.path(), &[row(1, &target(PART, 1))]);
    let run = run(
        dir.path(),
        &[
            "--wrap-untrusted",
            "export",
            "index",
            path(&zip),
            "--report",
            path(&report),
        ],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stderr.contains("UNTRUSTED"), "{}", run.stderr);
    let record = &run.records()[0];
    for key in ["sender", "title", "part", "entry", "exportStatus", "key"] {
        assert!(
            record[key].as_str().unwrap().starts_with("[UNTRUSTED:"),
            "{key}: {record}"
        );
    }
    assert_eq!(record["size"], 100);
}

/// A manifest beside the zips listing `file_name` as `server_name`, at
/// `size` bytes.
fn manifest(dir: &Path, file_name: &str, server_name: &str, size: u64) {
    let manifest = serde_json::json!({
        "version": 1,
        "files": [{
            "caseId": "00000000-0000-4000-8000-000000000001",
            "operationId": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001",
            "action": "export",
            "serverFileName": server_name,
            "fileName": file_name,
            "size": size,
            "sha256": "00",
            "downloadedAt": "2026-07-01T09:00:00Z"
        }]
    });
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

// Unix only: on Windows, files are compared by their canonical paths,
// which differ between hard links (an open item).
#[cfg(unix)]
#[tokio::test]
async fn a_part_given_under_another_name_for_the_same_file_keeps_its_server_name() {
    let dir = tempfile::tempdir().unwrap();
    let saved = items_zip(dir.path(), "saved.zip", &[1]);
    let size = std::fs::metadata(&saved).unwrap().len();
    manifest(dir.path(), "saved.zip", PART, size);
    // A second name for the file, as another case of its name reaches it
    // on a case-insensitive file system.
    let alias = dir.path().join("alias.zip");
    std::fs::hard_link(&saved, &alias).unwrap();
    let report = report_zip(dir.path(), &[row(1, &target(PART, 1))]);
    let run = run(
        dir.path(),
        &["export", "index", path(&alias), "--report", path(&report)],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.records()[0]["part"], PART);

    // The same file under both names is one part given twice.
    let twice = self::run(
        dir.path(),
        &["--json", "export", "index", path(&saved), path(&alias)],
    )
    .await;
    assert_eq!(twice.code, 1);
    assert!(twice.document.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("given twice"));
}

#[tokio::test]
async fn a_manifest_entry_of_another_size_is_not_trusted() {
    // As a replacement whose rename failed would leave it.
    let dir = tempfile::tempdir().unwrap();
    let saved = items_zip(dir.path(), "saved.zip", &[1]);
    manifest(dir.path(), "saved.zip", PART, 1);
    let run = run(dir.path(), &["export", "index", path(&saved)]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.records()[0]["part"], "saved.zip");
    assert!(
        run.stderr.starts_with(
            "warning: a manifest.json entry for an items zip records another size than the \
             file has"
        ),
        "{}",
        run.stderr
    );
}

#[tokio::test]
async fn warnings_wait_until_every_input_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1]);
    std::fs::write(dir.path().join("manifest.json"), "not a manifest").unwrap();
    // The report fails after every zip has been opened and named.
    let missing = dir.path().join("missing.zip");
    let run = run(
        dir.path(),
        &[
            "--json",
            "export",
            "index",
            path(&zip),
            "--report",
            path(&missing),
        ],
    )
    .await;
    assert_eq!(run.code, 1);
    assert_eq!(run.stderr, "", "a --json failure writes nothing to stderr");

    let fine = self::run(dir.path(), &["export", "index", path(&zip)]).await;
    assert_eq!(fine.code, 0);
    assert!(fine
        .stderr
        .starts_with("warning: a manifest.json beside an items zip could not be read"));
}

#[tokio::test]
async fn a_whole_export_package_is_refused_as_an_items_zip() {
    let dir = tempfile::tempdir().unwrap();
    // A report's items file, a nested zip, and each report CSV, alone.
    for (n, (name, body)) in [
        ("Items_1_a.csv", b"Target path\n".to_vec()),
        ("Items_1-a.csv", b"Target path\n".to_vec()),
        (PART, b"PK".to_vec()),
        ("Locations-1.csv", b"Location\n".to_vec()),
        ("ITEMS_2_b.CSV", b"Target path\n".to_vec()),
        ("Statistics-1.csv", b"StatType\n".to_vec()),
        ("Summary-1.csv", b"Key,Value\n".to_vec()),
        ("Settings-1.csv", b"Setting Name,Value\n".to_vec()),
    ]
    .into_iter()
    .enumerate()
    {
        let package = zip_at(
            &dir.path().join(format!("package{n}.zip")),
            &[(name.to_owned(), body), (entry(1), b"x".to_vec())],
        );
        let run = run(dir.path(), &["--json", "export", "index", path(&package)]).await;
        assert_eq!(run.code, 1, "{name}");
        assert!(run.document.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("whole export package"));
    }
}

#[tokio::test]
async fn a_pst_that_cannot_be_read_is_a_reason_that_names_no_file() {
    let dir = tempfile::tempdir().unwrap();
    // A `.pst` entry, after a directory entry or alone, in any case.
    for (n, entries) in [
        vec![
            ("Exchange/".to_owned(), Vec::new()),
            ("Exchange/mailbox.pst".to_owned(), b"x".to_vec()),
        ],
        vec![("Exchange/MAILBOX.PST".to_owned(), b"x".to_vec())],
    ]
    .into_iter()
    .enumerate()
    {
        let part = zip_at(&dir.path().join(format!("pst{n}.zip")), &entries);
        let run = run(dir.path(), &["--json", "export", "index", path(&part)]).await;
        assert_eq!(run.code, 4, "{n}");
        let reasons = &run.document.unwrap()["outcome"]["reasons"];
        assert_eq!(reasons.as_array().unwrap().len(), 1, "{reasons}");
        assert_eq!(reasons[0]["code"], "PstUnreadable", "{n}");
        assert!(
            !run.stderr.to_lowercase().contains("mailbox"),
            "{}",
            run.stderr
        );
    }
}

#[tokio::test]
async fn a_zip_with_msg_items_or_without_pst_files_is_not_refused_as_pst() {
    let dir = tempfile::tempdir().unwrap();
    // A `.msg` item beside a `.pst` file is listed, and so is a zip with
    // neither, even when a file starts with the PST signature: that file is
    // not understood.
    for (n, (entries, code)) in [
        (
            vec![
                (entry(1), b"x".to_vec()),
                ("Exchange/mailbox.pst".to_owned(), b"!BDN".to_vec()),
            ],
            "PstUnreadable",
        ),
        (
            vec![("Exchange/mailbox".to_owned(), b"!BDN".to_vec())],
            "ContentNotUnderstood",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let part = zip_at(&dir.path().join(format!("other{n}.zip")), &entries);
        let run = run(dir.path(), &["--json", "export", "index", path(&part)]).await;
        assert_eq!(run.code, 4, "{n}: {}", run.stderr);
        let reasons = &run.document.unwrap()["outcome"]["reasons"];
        assert_eq!(reasons.as_array().unwrap().len(), 1, "{reasons}");
        assert_eq!(reasons[0]["code"], code);
    }
}

/// The manifest of export files, each `(case, operation, file name,
/// server name, size)`.
fn manifest_of(dir: &Path, files: &[(&str, &str, &str, &str, u64)]) {
    let files: Vec<Value> = files
        .iter()
        .map(|(case, operation, file_name, server_name, size)| {
            serde_json::json!({
                "caseId": case,
                "operationId": operation,
                "action": "export",
                "serverFileName": server_name,
                "fileName": file_name,
                "size": size,
                "sha256": "00",
                "downloadedAt": "2026-07-01T09:00:00Z"
            })
        })
        .collect();
    let manifest = serde_json::json!({"version": 1, "files": files});
    std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
}

/// `export index` and `export read` on `args`, under `--json`: each exit
/// code and error code, and whether stderr was empty.
async fn both(dir: &Path, args: &[&str]) -> Vec<(i32, Value, bool)> {
    let mut outcomes = Vec::new();
    for command in ["index", "read"] {
        let mut argv = vec!["--json", "export", command];
        argv.extend_from_slice(args);
        let out = run(dir, &argv).await;
        let code = out
            .document
            .as_ref()
            .map(|document| document["error"]["code"].clone())
            .unwrap_or(Value::Null);
        outcomes.push((out.code, code, out.stderr.is_empty()));
    }
    outcomes
}

/// The items part of a PST export holds no `.pst` file (Observed: a Teams
/// transcript), so it is known by the part of PST files that its manifest
/// lists beside it, for the same case and operation. Whatever says so, the
/// part is read like any other and its content reported as not understood.
#[tokio::test]
async fn the_items_part_of_a_pst_export_is_read_whatever_its_manifest_or_report() {
    const CASE: &str = "00000000-0000-4000-8000-000000000001";
    const OTHER_CASE: &str = "00000000-0000-4000-8000-000000000002";
    const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
    const PST_PART: &str = "PSTs.001.export_2026_07_01_0900Z.zip";
    let read = [(4, Value::Null, false), (4, Value::Null, false)];
    let transcript = (
        "Exchange/alex@contoso.example/TeamsMessagesData/item.html".to_owned(),
        b"<html></html>".to_vec(),
    );
    let dir = tempfile::tempdir().unwrap();
    let part = zip_at(&dir.path().join(PART), std::slice::from_ref(&transcript));
    let size = std::fs::metadata(&part).unwrap().len();
    manifest_of(
        dir.path(),
        &[
            (CASE, OP, PART, PART, size),
            (CASE, OP, PST_PART, PST_PART, 10),
        ],
    );
    assert_eq!(both(dir.path(), &[path(&part)]).await, read);

    // A part of PST files of another case, with the same operation id,
    // does not count.
    manifest_of(
        dir.path(),
        &[
            (CASE, OP, PART, PART, size),
            (OTHER_CASE, OP, PST_PART, PST_PART, 10),
        ],
    );
    for (code, _, _) in both(dir.path(), &[path(&part)]).await {
        assert_eq!(code, 4);
    }

    // A part of PST files of another operation of the same case does not
    // count either.
    manifest_of(
        dir.path(),
        &[
            (CASE, OP, PART, PART, size),
            (
                CASE,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002",
                PST_PART,
                PST_PART,
                10,
            ),
        ],
    );
    for (code, _, _) in both(dir.path(), &[path(&part)]).await {
        assert_eq!(code, 4);
    }

    // A part with `.msg` items is never refused for the manifest beside it
    // (its synthetic items do not parse in `export read`, which exits 4).
    let msgs = tempfile::tempdir().unwrap();
    let part_of_msgs = items_zip(msgs.path(), PART, &[1]);
    let size = std::fs::metadata(&part_of_msgs).unwrap().len();
    manifest_of(
        msgs.path(),
        &[
            (CASE, OP, PART, PART, size),
            (CASE, OP, PST_PART, PST_PART, 10),
        ],
    );
    for (code, error, _) in both(msgs.path(), &[path(&part_of_msgs)]).await {
        assert_ne!(code, 1);
        assert_ne!(error, Value::from("PstPart"));
    }

    // Without a manifest, the report's rows in the part of PST files tell.
    let alone = tempfile::tempdir().unwrap();
    let part = zip_at(&alone.path().join(PART), std::slice::from_ref(&transcript));
    let pst_row = row(
        1,
        // The mailbox file is `<address>.001.pst`, joined here so that the
        // public-data lint does not read `.001.pst` as part of a domain.
        &format!(
            "{PST_PART}\\Exchange\\alex@contoso.example{}\\Inbox\\Orders 1",
            ".001.pst"
        ),
    );
    let report = report_zip(alone.path(), &[pst_row]);
    assert_eq!(
        both(alone.path(), &[path(&part), "--report", path(&report)]).await,
        read
    );
    // Given alone, it cannot be told from another part with no items.
    let out = run(alone.path(), &["--json", "export", "index", path(&part)]).await;
    assert_eq!(out.code, 4, "{}", out.stderr);
}

#[tokio::test]
async fn columns_missing_from_the_report_are_named_in_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1]);
    let csv = dir.path().join("Items_0_x.csv");
    std::fs::write(&csv, format!("Target path\n{}\n", target(PART, 1))).unwrap();
    let run = run(
        dir.path(),
        &["export", "index", path(&zip), "--report", path(&csv)],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.records()[0]["joined"], true);
    assert!(
        run.stderr.starts_with(
            "warning: columns missing from the report's Items files: \
             Conversation name, "
        ),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains(", Internet message ID, "),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains(", Status\n"), "{}", run.stderr);
}

#[tokio::test]
async fn a_report_in_several_items_files_is_read_in_order_of_their_number() {
    let dir = tempfile::tempdir().unwrap();
    let zip = items_zip(dir.path(), PART, &[1, 2]);
    // Items_10 sorts before Items_2 as text; Items_2 is read first, so its
    // row for item 1 is the one kept.
    let file = |rows: &[String]| format!("\u{feff}{HEADER}\n{}", rows.concat()).into_bytes();
    let report = zip_at(
        &dir.path().join("Reports-x.zip"),
        &[
            (
                "Items_10_b.csv".to_owned(),
                file(&[
                    row(1, &target(PART, 1)).replace("Orders 1", "Later"),
                    row(2, &target(PART, 2)),
                ]),
            ),
            (
                "Items_2_a.csv".to_owned(),
                file(&[row(1, &target(PART, 1))]),
            ),
        ],
    );
    let run = run(
        dir.path(),
        &["export", "index", path(&zip), "--report", path(&report)],
    )
    .await;
    assert_eq!(run.code, 4, "{}", run.stderr);
    let records = run.records();
    assert_eq!(records[0]["title"], "Orders 1");
    assert_eq!(records[1]["joined"], true);
    assert!(
        run.stderr.contains("1 repeats an earlier row's"),
        "{}",
        run.stderr
    );
}

#[cfg(unix)]
#[tokio::test]
async fn a_link_to_a_part_reads_the_manifest_beside_the_part_and_counts_as_that_part() {
    let dir = tempfile::tempdir().unwrap();
    let saved = items_zip(dir.path(), "saved.zip", &[1]);
    let size = std::fs::metadata(&saved).unwrap().len();
    manifest(dir.path(), "saved.zip", PART, size);
    std::fs::create_dir(dir.path().join("elsewhere")).unwrap();
    let link = dir.path().join("elsewhere").join("link.zip");
    std::os::unix::fs::symlink(&saved, &link).unwrap();
    let run = run(dir.path(), &["export", "index", path(&link)]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.records()[0]["part"], PART);

    let twice = self::run(
        dir.path(),
        &["--json", "export", "index", path(&saved), path(&link)],
    )
    .await;
    assert_eq!(twice.code, 1);
    assert!(twice.document.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("given twice"));
}

#[tokio::test]
async fn json_past_the_record_cap_is_refused_before_any_warning() {
    let dir = tempfile::tempdir().unwrap();
    let names: Vec<(String, Vec<u8>)> = (0..10_001).map(|n| (entry(n), Vec::new())).collect();
    let zip = zip_at(&dir.path().join(PART), &names);
    // A report missing columns, whose warning must not be written.
    let csv = dir.path().join("Items_0_x.csv");
    std::fs::write(&csv, format!("Target path\n{}\n", target(PART, 1))).unwrap();
    let args = [
        "--json",
        "export",
        "index",
        path(&zip),
        "--report",
        path(&csv),
    ];
    let run = run(dir.path(), &args).await;
    assert_eq!(run.code, 1);
    assert_eq!(run.stderr, "");
    assert!(run.document.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("--force-buffer"));
    let mut forced = args.to_vec();
    forced.push("--force-buffer");
    let forced = self::run(dir.path(), &forced).await;
    assert_eq!(forced.code, 4, "every entry but one is unjoined");
    assert_eq!(forced.document.unwrap()["count"], 10_001);
}

// Windows only: there a name in another case reaches the same file.
#[cfg(windows)]
#[tokio::test]
async fn a_part_given_in_another_case_keeps_its_server_name() {
    let dir = tempfile::tempdir().unwrap();
    let saved = items_zip(dir.path(), "saved.zip", &[1]);
    let size = std::fs::metadata(&saved).unwrap().len();
    manifest(dir.path(), "saved.zip", PART, size);
    let other_case = dir.path().join("SAVED.ZIP");
    let run = run(dir.path(), &["export", "index", path(&other_case)]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.records()[0]["part"], PART);
}

#[tokio::test]
async fn a_csv_that_is_not_an_items_file_is_listed_not_refused() {
    let dir = tempfile::tempdir().unwrap();
    let zip = zip_at(
        &dir.path().join(PART),
        &[
            ("Items_notes.csv".to_owned(), b"x\n".to_vec()),
            (entry(1), b"x".to_vec()),
        ],
    );
    let run = run(dir.path(), &["export", "index", path(&zip)]).await;
    assert_eq!(run.code, 4, "{}", run.stderr);
    assert_eq!(
        run.stderr,
        "export index: 2 entries listed (1 not understood)\n  no --report: nothing shows whether \
         the export is complete\n  no --report: an entry not understood can be a Copilot \
         conversation, listed by its name\nincomplete: ContentNotUnderstood: 1 entry holds content that \
         this tool does not read, so look at it: its kind is notUnderstood\n"
    );
}

#[tokio::test]
async fn the_pst_refusal_names_the_readers_and_export_create_format_msg() {
    let dir = tempfile::tempdir().unwrap();
    let part = zip_at(
        &dir.path().join("PSTs.001.export.zip"),
        &[("Exchange/mailbox.001.pst".to_owned(), b"!BDN".to_vec())],
    );
    for (command, entry) in [("attachment", "a.msg"), ("document", "SharePoint/a.pdf")] {
        let mut args = vec!["--json", "export", command, path(&part), "--entry", entry];
        args.extend(["--out", path(dir.path())]);
        if command == "attachment" {
            args.extend(["--index", "1"]);
        }
        let run = run(dir.path(), &args).await;
        assert_eq!(run.code, 1, "{command}");
        let error = &run.document.unwrap()["error"];
        assert_eq!(error["code"], "PstPart", "{command}");
        assert_eq!(
            error["message"],
            "the items zip given belongs to a PST export: export index and export read read its \
             items, and export attachment reads exports of .msg items only, as export document does \
             unless the zip holds the document asked for. Make one with purview export create --format msg, the default",
            "{command}"
        );
    }
}

#[tokio::test]
async fn an_uncompared_recovered_entry_does_not_name_the_part() {
    // Recorded by an earlier release without a check against the server.
    let dir = tempfile::tempdir().unwrap();
    let saved = items_zip(dir.path(), "saved.zip", &[1]);
    let size = std::fs::metadata(&saved).unwrap().len();
    manifest(dir.path(), "saved.zip", PART, size);
    let path_of = dir.path().join("manifest.json");
    let mut recorded: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path_of).unwrap()).unwrap();
    recorded["files"][0]["recovered"] = serde_json::json!(true);
    std::fs::write(&path_of, recorded.to_string()).unwrap();
    let run = run(dir.path(), &["export", "index", path(&saved)]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.records()[0]["part"], "saved.zip");
    assert!(
        run.stderr
            .contains("was recovered by an earlier release without a check against the server"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("download links are live") && run.stderr.contains("read as given"),
        "{}",
        run.stderr
    );
    // Compared, it names the part.
    recorded["files"][0]["compared"] = serde_json::json!(true);
    std::fs::write(&path_of, recorded.to_string()).unwrap();
    let run = self::run(dir.path(), &["export", "index", path(&saved)]).await;
    assert_eq!(run.records()[0]["part"], PART);
}

/// An entry not trusted to name the part, because an earlier release
/// recovered it without a check or its size differs, still ties the part
/// to its operation's part of PST files, which refuses nothing here.
#[tokio::test]
async fn an_untrusted_entry_does_not_refuse_the_items_part_of_a_pst_export() {
    const CASE: &str = "00000000-0000-4000-8000-000000000001";
    const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
    const PST_PART: &str = "PSTs.001.export_2026_07_01_0900Z.zip";
    let read = [(4, Value::Null, false), (4, Value::Null, false)];
    let transcript = (
        "Exchange/alex@contoso.example/TeamsMessagesData/item.html".to_owned(),
        b"<html></html>".to_vec(),
    );
    let dir = tempfile::tempdir().unwrap();
    let part = zip_at(&dir.path().join(PART), std::slice::from_ref(&transcript));
    let size = std::fs::metadata(&part).unwrap().len();
    for (recovered, recorded_size) in [(true, size), (false, size + 1)] {
        manifest_of(
            dir.path(),
            &[
                (CASE, OP, PART, PART, recorded_size),
                (CASE, OP, PST_PART, PST_PART, 10),
            ],
        );
        let path_of = dir.path().join("manifest.json");
        let mut recorded: Value =
            serde_json::from_slice(&std::fs::read(&path_of).unwrap()).unwrap();
        recorded["files"][0]["recovered"] = Value::from(recovered);
        std::fs::write(&path_of, recorded.to_string()).unwrap();
        let outcomes = both(dir.path(), &[path(&part)]).await;
        // The stderr warning about the entry comes with the refusal.
        let codes: Vec<(i32, Value)> = outcomes
            .into_iter()
            .map(|(code, error, _)| (code, error))
            .collect();
        let expected: Vec<(i32, Value)> = read.iter().map(|(c, e, _)| (*c, e.clone())).collect();
        assert_eq!(codes, expected, "recovered {recovered}");
    }
}

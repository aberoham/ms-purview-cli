//! `purview parse items` in-process on item report zips written here from
//! synthetic rows. The command is local, so every `Env` keeps the
//! unreachable hosts of `Env::in_memory()`: a network call would fail it.

use std::io::Write;
use std::path::{Path, PathBuf};

use ms_purview_cli::cli::execute_with;
use ms_purview_cli::env::Env;
use serde_json::Value;

const HEADER: &str = "File ID,Status,Internet message ID,Immutable ID,Item class,Date,Sender,\
                      Subject/Title,Conversation name,Conversation type,Recipient count,\
                      Workload,Has attachment,Location ID,Location sub type";

const LOCATIONS: &str = "DataSourceName,DataSourceType,Location,LocationId,LocationType,\
                         LocationSubType,Count,Size,Status,ErrorWarning,Query\n";

/// A location id of the synthetic form, `…0000000000NN`.
fn location(n: u32) -> String {
    assert!(n < 100, "synthetic ids end in two digits");
    format!("00000000-0000-4000-8000-{n:012}")
}

/// One CSV row: the columns a test varies, in header order.
#[allow(clippy::too_many_arguments)]
fn row(
    imid: &str,
    imm: &str,
    class: &str,
    date: &str,
    sender: &str,
    subject: &str,
    conversation: &str,
    loc: u32,
) -> String {
    format!(
        "1,Succeeded,{imid},{imm},{class},{date},\"{sender}\",\"{subject}\",\"{conversation}\",,1,Exchange,True,{},PrimaryMailBox\n",
        location(loc)
    )
}

/// Writes a zip with the given entries.
fn zip_of(dir: &Path, entries: &[(&str, String)]) -> PathBuf {
    let path = dir.join("report.zip");
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, body) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(body.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    path
}

/// A report in two Items files, numbered so that a text sort would read
/// them the wrong way round: item m1 in three rows over two mailboxes, m2
/// once, a Teams message by Immutable ID twice, and one row with no id.
fn report(dir: &Path) -> PathBuf {
    let first = format!(
        "\u{feff}{HEADER}\n{}{}{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "Alex <alex@contoso.example>",
            "Orders",
            "",
            1
        ),
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "Alex <alex@contoso.example>",
            "Orders",
            "",
            2
        ),
        row(
            "",
            "IMM3",
            "IPM.SkypeTeams.Message",
            "2026-07-03 12:00:00Z",
            "19:x@thread.v2",
            "",
            "Orders chat",
            1
        ),
    );
    let second = format!(
        "\u{feff}{HEADER}\n{}{}{}{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "Alex <alex@contoso.example>",
            "Orders",
            "",
            1
        ),
        row(
            "<m2@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-01 09:30:00Z",
            "bea@fabrikam.example",
            "Invoices",
            "",
            3
        ),
        row(
            "",
            "IMM3",
            "IPM.SkypeTeams.Message",
            "2026-07-03 12:00:00Z",
            "19:x@thread.v2",
            "",
            "Orders chat",
            2
        ),
        row(
            "",
            "",
            "IPM.Note",
            "2026-06-30 10:00:00Z",
            "carol@contoso.example",
            "No id",
            "",
            4
        ),
    );
    zip_of(
        dir,
        &[
            ("Items_10_2026-07-04.csv", second),
            ("Items_2_2026-07-04.csv", first),
            ("Locations-2026.csv", LOCATIONS.to_owned()),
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
    fn lines(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// `run`, for a test that has a variable of that name.
async fn run_with(dir: &Path, args: &[&str]) -> Run {
    run(dir, args).await
}

async fn run(dir: &Path, args: &[&str]) -> Run {
    let (mut env, captured) = Env::in_memory();
    // No config.json: the default limits.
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

#[tokio::test]
async fn unique_items_are_written_after_the_pass_by_date_with_copies_and_locations() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let run = run(dir.path(), &["parse", "items", zip.to_str().unwrap()]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let lines = run.lines();
    let keys: Vec<&str> = lines.iter().map(|l| l["key"].as_str().unwrap()).collect();
    assert_eq!(keys.len(), 4, "{keys:?}");
    // By date: the hash-keyed row of 30 June, m2, m1, then the Teams item.
    assert_eq!(lines[0]["keyKind"], "hash");
    assert_eq!(
        &keys[1..],
        ["<m2@contoso.example>", "<m1@contoso.example>", "IMM3"]
    );
    let m1 = &lines[2];
    assert_eq!(m1["copies"], 3);
    assert_eq!(m1["locations"], 2);
    assert_eq!(m1["keyKind"], "internetMessageId");
    assert_eq!(m1["sender"], "Alex <alex@contoso.example>");
    assert_eq!(m1["senderDomain"], "contoso.example");
    assert_eq!(m1["date"], "2026-07-02T08:00:00Z");
    assert_eq!(m1["title"], "Orders");
    assert_eq!(m1["hasAttachment"], true);
    assert_eq!(m1["recipientCount"], 1);
    let teams = &lines[3];
    assert_eq!(teams["keyKind"], "immutableId");
    assert_eq!(teams["title"], "Orders chat");
    assert_eq!(teams["senderDomain"], Value::Null);
    assert_eq!(teams["copies"], 2);
    for key in [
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
        "copies",
        "locations",
        "hasAttachment",
        "immutableId",
        "internetMessageId",
    ] {
        assert!(m1.get(key).is_some(), "{key}");
    }
    assert!(run.stderr.contains("7 rows read from 2 Items files, 7 matched the filters; 4 unique items (1 keyed by a hash"), "{}", run.stderr);
    assert!(
        run.stderr.contains("warning: 1 matched row had neither"),
        "{}",
        run.stderr
    );
    assert!(run.document.is_none());
}

/// A second report of the same case: m1 again in a third mailbox, the
/// Teams item again in a mailbox the first report already had, and one
/// new message.
fn second_report(dir: &Path) -> PathBuf {
    let sub = dir.join("second");
    std::fs::create_dir_all(&sub).unwrap();
    let rows = format!(
        "\u{feff}{HEADER}\n{}{}{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "Alex <alex@contoso.example>",
            "Orders",
            "",
            3
        ),
        row(
            "",
            "IMM3",
            "IPM.SkypeTeams.Message",
            "2026-07-03 12:00:00Z",
            "19:x@thread.v2",
            "",
            "Orders chat",
            1
        ),
        row(
            "<m9@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-09 08:00:00Z",
            "Sam <sam@contoso.example>",
            "Later",
            "",
            3
        ),
    );
    zip_of(
        &sub,
        &[
            ("Items_0_2026-07-10.csv", rows),
            ("Locations-2026-07-10.csv", LOCATIONS.to_owned()),
        ],
    )
}

/// Issue 75: --also reads further reports with the first as one set.
#[tokio::test]
async fn also_reads_several_reports_as_one_set() {
    let dir = tempfile::tempdir().unwrap();
    let first = report(dir.path());
    let second = second_report(dir.path());
    let (first, second) = (first.to_str().unwrap(), second.to_str().unwrap());
    let alone = run(dir.path(), &["parse", "items", first]).await;
    assert!(
        alone.stderr.contains(
            "  unique items by key: 2 by Internet message ID, 1 by Immutable ID, 1 by a hash \
             of their fields"
        ),
        "{}",
        alone.stderr
    );
    assert!(!alone.stderr.contains("reports read as one set"));

    let pooled = run(dir.path(), &["parse", "items", first, "--also", second]).await;
    assert_eq!(pooled.code, 0, "{}", pooled.stderr);
    let lines = pooled.lines();
    assert_eq!(lines.len(), 5);
    let by_key = |key: &str| {
        lines
            .iter()
            .find(|line| line["key"] == key)
            .unwrap_or_else(|| panic!("{key}"))
    };
    // Copies and locations are counted across both reports.
    let m1 = by_key("<m1@contoso.example>");
    let alone_m1 = alone
        .lines()
        .into_iter()
        .find(|line| line["key"] == "<m1@contoso.example>")
        .unwrap();
    assert_eq!(m1["copies"], alone_m1["copies"].as_u64().unwrap() + 1);
    assert_eq!(m1["locations"], alone_m1["locations"].as_u64().unwrap() + 1);
    assert_eq!(by_key("IMM3")["copies"], 3);
    assert_eq!(by_key("IMM3")["locations"], 2);
    assert_eq!(by_key("<m9@contoso.example>")["copies"], 1);
    // The records keep their shape.
    assert_eq!(
        m1.as_object().unwrap().keys().collect::<Vec<_>>(),
        alone_m1.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    assert!(
        pooled
            .stderr
            .contains("10 rows read from 3 Items files, 10 matched the filters; 5 unique items"),
        "{}",
        pooled.stderr
    );
    assert!(
        pooled.stderr.contains(
            "  2 reports read as one set: an item in more than one of them is one unique \
             item, with its copies and locations counted across all"
        ),
        "{}",
        pooled.stderr
    );
    assert!(
        pooled
            .stderr
            .contains("unique items by key: 3 by Internet message ID, 1 by Immutable ID, 1 by"),
        "{}",
        pooled.stderr
    );
    // The order given does not change the set.
    let swapped = run(dir.path(), &["parse", "items", second, "--also", first]).await;
    let keys = |run: &Run| {
        let mut keys: Vec<String> = run
            .lines()
            .iter()
            .map(|line| format!("{} {}", line["key"], line["copies"]))
            .collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(&swapped), keys(&pooled));

    // --all-rows writes every row of each report.
    let rows = run(
        dir.path(),
        &["parse", "items", first, "--also", second, "--all-rows"],
    )
    .await;
    assert_eq!(rows.lines().len(), 10);
    assert!(rows.stderr.contains("--all-rows writes every row of each"));
    assert!(!rows.stderr.contains("unique items by key"));

    // parse profile pools the same way.
    let profile = run(
        dir.path(),
        &["--json", "parse", "profile", first, "--also", second],
    )
    .await;
    assert_eq!(profile.code, 0, "{}", profile.stderr);
    let document = profile.document.clone().unwrap();
    let alone_profile = run(dir.path(), &["--json", "parse", "profile", first]).await;
    assert_ne!(document, alone_profile.document.unwrap());
    assert!(document["results"]
        .to_string()
        .contains("sam@contoso.example"));
    assert!(
        profile
            .stderr
            .contains("unique items by key: 3 by Internet message ID, 1 by Immutable ID, 1 by"),
        "{}",
        profile.stderr
    );
    assert!(
        profile.stderr.contains("5 unique items") && profile.stderr.contains("2 reports read"),
        "{}",
        profile.stderr
    );

    // A report that cannot be read is named by its flag's position, and a
    // blank value is refused; neither repeats a path.
    let missing = dir.path().join("missing.zip");
    let run_missing = run(
        dir.path(),
        &[
            "parse",
            "items",
            first,
            "--also",
            second,
            "--also",
            missing.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(run_missing.code, 1);
    assert!(run_missing.stdout.is_empty());
    assert!(
        run_missing
            .stderr
            .contains("of --also number 2 given cannot be read"),
        "{}",
        run_missing.stderr
    );
    assert!(!run_missing.stderr.contains("missing.zip"));
    // Under --all-rows the rows of the reports read before it stay.
    let partial = run(
        dir.path(),
        &[
            "parse",
            "items",
            first,
            "--also",
            missing.to_str().unwrap(),
            "--all-rows",
        ],
    )
    .await;
    assert_eq!(partial.code, 1);
    assert_eq!(partial.lines().len(), 7);
    // A report that is not an item report says which --also it was.
    let estimate = zip_of(
        &dir.path().join("second"),
        &[("Locations-2026-07-10.csv", LOCATIONS.to_owned())],
    );
    let wrong = run(
        dir.path(),
        &[
            "parse",
            "items",
            first,
            "--also",
            estimate.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(wrong.code, 1);
    assert!(
        wrong.stderr.starts_with("Error: --also number 1: "),
        "{}",
        wrong.stderr
    );
    // A file that is no zip keeps its code and says which --also it was.
    let text = dir.path().join("notes.zip");
    std::fs::write(&text, b"not a zip").unwrap();
    let hostile = run(
        dir.path(),
        &[
            "--json",
            "parse",
            "items",
            first,
            "--also",
            text.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(hostile.code, 1);
    let error = &hostile.document.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "HostileZip");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("--also number 1: "),
        "{error}"
    );
    let second = second_report(dir.path());
    // A folder of a report's files is read by --also as its zip is.
    let folder = unzipped(&second);
    let by_folder = run(
        dir.path(),
        &["parse", "items", first, "--also", folder.to_str().unwrap()],
    )
    .await;
    assert_eq!(by_folder.stdout, pooled.stdout);
    let second = second.to_str().unwrap();
    // --max-unique counts the set: each report alone is within 4.
    let over = run(
        dir.path(),
        &[
            "parse",
            "items",
            first,
            "--also",
            second,
            "--max-unique",
            "4",
        ],
    )
    .await;
    assert_eq!(over.code, 1);
    assert!(over.stdout.is_empty());
    assert!(over.stderr.contains("--max-unique"), "{}", over.stderr);
    // The same report twice doubles the copies and adds no item.
    let twice = run(dir.path(), &["parse", "items", first, "--also", first]).await;
    assert_eq!(twice.lines().len(), 4);
    let m1 = twice
        .lines()
        .into_iter()
        .find(|line| line["key"] == "<m1@contoso.example>")
        .unwrap();
    assert_eq!(m1["copies"], 6);
    assert_eq!(m1["locations"], 2);
    let blank = run(dir.path(), &["parse", "items", first, "--also", ""]).await;
    assert_eq!(blank.code, 1);
    assert!(blank.stderr.contains("a value is required"));
}

#[tokio::test]
async fn all_rows_writes_every_row_in_file_order() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let run = run(
        dir.path(),
        &["parse", "items", zip.to_str().unwrap(), "--all-rows"],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let lines = run.lines();
    assert_eq!(lines.len(), 7);
    // Items_2 before Items_10.
    assert_eq!(lines[2]["key"], "IMM3");
    assert_eq!(lines[4]["key"], "<m2@contoso.example>");
    assert_eq!(lines[0]["locationId"], location(1));
    assert!(lines[0].get("copies").is_none());
    assert!(run.stderr.contains("7 rows written"), "{}", run.stderr);
}

#[tokio::test]
async fn filters_apply_to_rows_before_they_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let zip = zip.to_str().unwrap();
    let keys = |run: &Run| -> Vec<String> {
        run.lines()
            .iter()
            .map(|l| l["key"].as_str().unwrap().to_owned())
            .collect()
    };
    let run1 = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip,
            "--since",
            "2026-07-02",
            "--until",
            "2026-07-02",
        ],
    )
    .await;
    assert_eq!(keys(&run1), ["<m1@contoso.example>"]);
    assert!(
        run1.stderr.contains("3 matched the filters"),
        "{}",
        run1.stderr
    );
    let run2 = run(
        dir.path(),
        &["parse", "items", zip, "--class", "ipm.skypeteams"],
    )
    .await;
    assert_eq!(keys(&run2), ["IMM3"]);
    let run3 = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip,
            "--sender",
            "ALEX@contoso.example",
            "--sender",
            "bea@fabrikam.example",
        ],
    )
    .await;
    assert_eq!(
        keys(&run3),
        ["<m2@contoso.example>", "<m1@contoso.example>"]
    );
    // A sender as the output shows it, name and all, matches too.
    let run3b = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip,
            "--exclude-sender",
            "Alex <ALEX@contoso.example>",
            "--class",
            "IPM.Note",
        ],
    )
    .await;
    let kept = keys(&run3b);
    assert_eq!(kept.len(), 2, "{kept:?}");
    assert!(
        kept.contains(&"<m2@contoso.example>".to_owned()),
        "{kept:?}"
    );
    assert!(
        !kept.contains(&"<m1@contoso.example>".to_owned()),
        "{kept:?}"
    );
    let run4 = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip,
            "--exclude-sender",
            "alex@contoso.example",
            "--subject-regex",
            "^Orders|Invoices",
        ],
    )
    .await;
    assert_eq!(keys(&run4), ["<m2@contoso.example>", "IMM3"]);
    let run5 = run(
        dir.path(),
        &["parse", "items", zip, "--workload", "sharepoint"],
    )
    .await;
    assert_eq!(run5.code, 0);
    assert!(run5.stdout.is_empty());
    let run6 = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip,
            "--sender-domain",
            " FABRIKAM.example ",
        ],
    )
    .await;
    assert_eq!(keys(&run6), ["<m2@contoso.example>"]);
}

#[tokio::test]
async fn bad_flags_are_refused_before_the_zip_is_read_and_never_repeated() {
    let dir = tempfile::tempdir().unwrap();
    // No zip exists: each refusal must come before it is opened.
    let zip = dir.path().join("missing.zip");
    let zip = zip.to_str().unwrap();
    for (args, needle) in [
        (vec!["--sender", " "], "--sender"),
        (vec!["--class", ""], "--class"),
        (
            vec!["--subject-regex", "(secret-pattern"],
            "--subject-regex",
        ),
        (
            vec!["--since", "2026-07-03", "--until", "2026-07-02"],
            "--since is after --until",
        ),
        (vec!["--max-unique", "0"], "--max-unique"),
        (vec!["--sender-domain", " "], "--sender-domain"),
        (
            vec!["--sender-domain", "secret-pattern@contoso.example"],
            "--sender-domain must be a domain",
        ),
        (
            vec!["--sender-domain", "secret-pattern"],
            "--sender-domain must be a domain",
        ),
        (
            vec!["--sender-domain", "secret-pattern.\u{7}example"],
            "--sender-domain must be a domain",
        ),
        (vec!["--jsonl"], "--jsonl and --json"),
    ] {
        let mut argv = vec!["--json", "parse", "items", zip];
        argv.extend(args.iter());
        let run = run(dir.path(), &argv).await;
        assert_eq!(run.code, 1, "{args:?}");
        let message = run.document.as_ref().unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(message.contains(needle), "{args:?}: {message}");
        assert!(!message.contains("secret-pattern"), "{message}");
        assert!(!message.contains("cannot be read"), "{args:?}: {message}");
    }
    // In JSON Lines mode the refusal goes to stderr, with stdout empty.
    let run = run(dir.path(), &["parse", "items", zip, "--force-buffer"]).await;
    assert_eq!(run.code, 1);
    assert!(run.stdout.is_empty());
    assert!(
        run.stderr.contains("--force-buffer goes with --json"),
        "{}",
        run.stderr
    );
    // There are no rows to print as tab-separated values, so --plain is
    // refused, not ignored.
    let rows = self::run(dir.path(), &["--plain", "parse", "items", zip]).await;
    assert_eq!(rows.code, 1);
    assert!(rows.stdout.is_empty());
    assert!(rows.stderr.contains("--plain"), "{}", rows.stderr);
    assert!(!rows.stderr.contains("cannot be read"), "{}", rows.stderr);
    assert!(rows.stderr.contains("--jsonl"), "{}", rows.stderr);

    // PURVIEW_PLAIN asks for the same and is refused the same way.
    let (mut env, captured) = Env::in_memory();
    env.config_dir = Some(dir.path().join("config"));
    env.vars.insert("PURVIEW_PLAIN".into(), "true".into());
    let outcome = execute_with(env, vec!["purview", "parse", "items", zip]).await;
    assert_eq!(outcome.exit_code, 1);
    assert!(captured.stdout.text().is_empty());
    assert!(captured.stderr.text().contains("PURVIEW_PLAIN"));
}

#[tokio::test]
async fn the_subject_pattern_is_used_as_given_with_its_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let run = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip.to_str().unwrap(),
            "--subject-regex",
            "^Orders ",
        ],
    )
    .await;
    let keys: Vec<Value> = run.lines().iter().map(|l| l["key"].clone()).collect();
    assert_eq!(keys, ["IMM3"]);
}

#[tokio::test]
async fn only_the_copies_that_pass_the_filters_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!(
        "{HEADER}\n{}{}{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "a@contoso.example",
            "S",
            "",
            1
        ),
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-05 08:00:00Z",
            "a@contoso.example",
            "S",
            "",
            2
        ),
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-05 08:00:00Z",
            "b@contoso.example",
            "S",
            "",
            3
        ),
    );
    let zip = zip_of(dir.path(), &[("Items_0_2026.csv", body)]);
    let run = run(
        dir.path(),
        &[
            "parse",
            "items",
            zip.to_str().unwrap(),
            "--since",
            "2026-07-05",
            "--exclude-sender",
            "b@contoso.example",
        ],
    )
    .await;
    let lines = run.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["copies"], 1);
    assert_eq!(lines[0]["locations"], 1);
    assert_eq!(lines[0]["date"], "2026-07-05T08:00:00Z");
}

/// A configuration directory holding `config`, private as the tool keeps
/// it.
fn with_config(dir: &Path, config: &str) {
    let dir = dir.join("config");
    std::fs::create_dir(&dir).unwrap();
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

#[tokio::test]
async fn a_failure_while_rows_stream_leaves_only_records_on_stdout() {
    let dir = tempfile::tempdir().unwrap();
    with_config(
        dir.path(),
        r#"{"limits": {"csv_max_record_bytes": "1KiB"}}"#,
    );
    let big = "x".repeat(4096);
    let body = format!(
        "{HEADER}\n{}{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "a@contoso.example",
            "S",
            "",
            1
        ),
        row(
            "<m2@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "a@contoso.example",
            &big,
            "",
            1
        ),
    );
    let zip = zip_of(dir.path(), &[("Items_0_2026.csv", body)]);
    let run = run(
        dir.path(),
        &["parse", "items", zip.to_str().unwrap(), "--all-rows"],
    )
    .await;
    assert_eq!(run.code, 1);
    assert_eq!(run.lines().len(), 1);
    assert!(run.document.is_none());
    assert!(run.stderr.contains("Error: "), "{}", run.stderr);
    assert!(!run.stderr.contains("xxxx"), "{}", run.stderr);
    // The record budget bounds a folder's files as it does a zip's.
    let folder = unzipped(&zip);
    let folder = folder.to_str().unwrap();
    let from_folder = run_with(dir.path(), &["parse", "items", folder, "--all-rows"]).await;
    assert_eq!(from_folder.code, 1);
    assert_eq!(from_folder.stdout, run.stdout);
    assert_eq!(from_folder.stderr, run.stderr);
    let json = run_with(dir.path(), &["--json", "parse", "items", folder]).await;
    assert_eq!(json.document.unwrap()["error"]["code"], "RecordTooLarge");
}

#[tokio::test]
async fn json_is_one_document() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let zip = zip.to_str().unwrap();
    let run1 = run(dir.path(), &["--json", "parse", "items", zip]).await;
    assert_eq!(run1.code, 0, "{}", run1.stderr);
    let document = run1.document.unwrap();
    assert_eq!(document["count"], 4);
    assert_eq!(document["results"][2]["copies"], 3);
    let run2 = run(dir.path(), &["parse", "items", zip, "--jsonl"]).await;
    assert!(run2.document.is_none());
    assert_eq!(run2.lines().len(), 4);
}

/// A report with `n` rows of distinct items, in one file.
fn wide(dir: &Path, n: usize) -> PathBuf {
    let mut body = format!("{HEADER}\n");
    for i in 0..n {
        body.push_str(&row(
            &format!("<m{i}@contoso.example>"),
            "",
            "IPM.Note",
            "2026-07-01 08:00:00Z",
            "alex@contoso.example",
            "S",
            "",
            (i % 50) as u32,
        ));
    }
    zip_of(dir, &[("Items_0_2026.csv", body)])
}

#[tokio::test]
async fn json_above_ten_thousand_records_needs_force_buffer() {
    let dir = tempfile::tempdir().unwrap();
    let zip = wide(dir.path(), 10_001);
    let zip = zip.to_str().unwrap();
    for extra in [&[][..], &["--all-rows"][..]] {
        let mut argv = vec!["--json", "parse", "items", zip];
        argv.extend_from_slice(extra);
        let refused = run(dir.path(), &argv).await;
        assert_eq!(refused.code, 1, "{extra:?}");
        assert!(refused.document.unwrap()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("--force-buffer"));
        argv.push("--force-buffer");
        let forced = run(dir.path(), &argv).await;
        assert_eq!(forced.code, 0, "{extra:?}: {}", forced.stderr);
        assert_eq!(forced.document.unwrap()["count"], 10_001);
    }
    // Past the limit the pass stops with the --json refusal, before
    // --max-unique is reached.
    let dir = tempfile::tempdir().unwrap();
    let zip = wide(dir.path(), 10_010);
    let early = run(
        dir.path(),
        &[
            "--json",
            "parse",
            "items",
            zip.to_str().unwrap(),
            "--max-unique",
            "10005",
        ],
    )
    .await;
    let message = early.document.unwrap()["error"].clone();
    assert_eq!(message["code"], "CommandFailed", "{message}");
    assert!(
        message["message"]
            .as_str()
            .unwrap()
            .contains("--force-buffer"),
        "{message}"
    );
    // Exactly at the limit is accepted.
    let dir = tempfile::tempdir().unwrap();
    let zip = wide(dir.path(), 10_000);
    let at = run(
        dir.path(),
        &["--json", "parse", "items", zip.to_str().unwrap()],
    )
    .await;
    assert_eq!(at.code, 0);
}

#[tokio::test]
async fn max_unique_stops_the_pass_with_nothing_on_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let zip = zip.to_str().unwrap();
    let run1 = run(dir.path(), &["parse", "items", zip, "--max-unique", "3"]).await;
    assert_eq!(run1.code, 1);
    assert!(run1.stdout.is_empty());
    assert!(run1.stderr.contains("--max-unique"), "{}", run1.stderr);
    let run2 = run(
        dir.path(),
        &["--json", "parse", "items", zip, "--max-unique", "3"],
    )
    .await;
    assert_eq!(run2.document.unwrap()["error"]["code"], "TooManyUnique");
    // Exactly the number of unique items is allowed.
    let run3 = run(dir.path(), &["parse", "items", zip, "--max-unique", "4"]).await;
    assert_eq!(run3.code, 0, "{}", run3.stderr);
    // --all-rows keeps no map, so the limit does not apply.
    let run4 = run(
        dir.path(),
        &["parse", "items", zip, "--max-unique", "1", "--all-rows"],
    )
    .await;
    assert_eq!(run4.code, 0, "{}", run4.stderr);
}

#[tokio::test]
async fn a_zip_that_is_not_an_item_report_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let zip = zip_of(
        dir.path(),
        &[
            ("Locations-1.csv", LOCATIONS.to_owned()),
            ("Statistics-1.csv", "x\n".to_owned()),
        ],
    );
    let run = run(
        dir.path(),
        &["--json", "parse", "items", zip.to_str().unwrap()],
    )
    .await;
    assert_eq!(run.code, 1);
    assert_eq!(run.document.unwrap()["error"]["code"], "NotAReportZip");
}

#[tokio::test]
async fn missing_id_columns_are_named_and_every_row_is_keyed_by_hash() {
    let dir = tempfile::tempdir().unwrap();
    let body = "Item class,Date,Sender,Subject/Title\n\
                IPM.Note,2026-07-01 08:00:00Z,a@contoso.example,One\n\
                IPM.Note,2026-07-01 08:00:00Z,a@contoso.example,One\n\
                IPM.Note,not a date,a@contoso.example,Two\n";
    let zip = zip_of(dir.path(), &[("Items_0_2026.csv", body.to_owned())]);
    let run = run(dir.path(), &["parse", "items", zip.to_str().unwrap()]).await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let lines = run.lines();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["copies"], 2);
    assert_eq!(lines[1]["date"], Value::Null);
    assert!(
        run.stderr
            .contains("columns missing from the report's Items files: "),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("Internet message ID"), "{}", run.stderr);
    // The columns only an export's report needs are never named missing.
    assert!(!run.stderr.contains("Target path"), "{}", run.stderr);
    assert!(!run.stderr.contains("Status"), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("1 row had a Date that could not be read"),
        "{}",
        run.stderr
    );
    // Field text never reaches the summary.
    assert!(!run.stderr.contains("a@contoso.example"), "{}", run.stderr);
}

#[tokio::test]
async fn wrap_untrusted_wraps_the_title_key_and_sender() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let run = run(
        dir.path(),
        &["--wrap-untrusted", "parse", "items", zip.to_str().unwrap()],
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.stderr);
    let m1 = &run.lines()[2];
    for key in [
        "title",
        "key",
        "sender",
        "senderDomain",
        "internetMessageId",
        "class",
    ] {
        assert!(
            m1[key].as_str().unwrap().starts_with("[UNTRUSTED:"),
            "{key}: {m1}"
        );
    }
    assert_eq!(m1["keyKind"], "internetMessageId");
}

/// The acceptance timing of `docs/SPEC.md` section 11: 200,000 rows in
/// under 10 seconds. Run it alone, as other tests would slow it:
/// `cargo test --release --test suite two_hundred_thousand -- --ignored`.
#[tokio::test]
#[ignore]
async fn two_hundred_thousand_rows_in_under_ten_seconds() {
    let dir = tempfile::tempdir().unwrap();
    // About 12 copies per unique item, over 3 files.
    let mut files = Vec::new();
    for part in 0..3 {
        let mut body = format!("{HEADER}\n");
        for i in (part..200_000).step_by(3) {
            let item = i / 12;
            body.push_str(&row(
                &format!("<m{item}@contoso.example>"),
                "",
                "IPM.Note",
                "2026-07-01 08:00:00Z",
                "alex@contoso.example",
                "Weekly orders report",
                "",
                (i % 100) as u32,
            ));
        }
        files.push((format!("Items_{part}_2026.csv"), body));
    }
    let entries: Vec<(&str, String)> = files.iter().map(|(n, b)| (n.as_str(), b.clone())).collect();
    let zip = zip_of(dir.path(), &entries);
    let started = std::time::Instant::now();
    let run = run(dir.path(), &["parse", "items", zip.to_str().unwrap()]).await;
    let elapsed = started.elapsed();
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.stdout.lines().count(), 200_000_usize.div_ceil(12));
    assert!(elapsed.as_secs_f64() < 10.0, "{elapsed:?}");
}

/// Copilot conversations (`IPM.SkypeTeams.Message.Copilot.*`) are left out
/// of `parse items` and `parse profile` and counted on stderr, and the
/// profile gives the count; `--include-copilot` keeps them.
#[tokio::test]
async fn copilot_rows_are_left_out_and_counted_unless_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let csv = format!(
        "\u{feff}{HEADER}\n{}{}{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "alex@contoso.example",
            "Orders",
            "",
            1
        ),
        row(
            "",
            "IMM2",
            "IPM.SkypeTeams.Message.Copilot.BizChat",
            "2026-07-03 12:00:00Z",
            "alex@contoso.example",
            "",
            "Copilot prompt words",
            1
        ),
        row(
            "",
            "IMM3",
            "ipm.skypeteams.message.copilot.excel",
            "2026-07-03 12:00:00Z",
            "alex@contoso.example",
            "",
            "More prompt words",
            2
        ),
    );
    let zip = zip_of(dir.path(), &[("Items_1_2026-07-04.csv", csv)]);
    let zip = zip.to_str().unwrap();
    let items = run(dir.path(), &["parse", "items", zip]).await;
    assert_eq!(items.code, 0, "{}", items.stderr);
    assert_eq!(items.lines().len(), 1);
    assert!(!items.stdout.contains("prompt words"));
    assert!(
        items
            .stderr
            .contains("Copilot conversations left out: 2 rows (parse items or parse profile"),
        "{}",
        items.stderr
    );
    let profile = run(dir.path(), &["--json", "parse", "profile", zip]).await;
    let results = &profile.document.as_ref().unwrap()["results"];
    assert_eq!(results["items"], 1);
    assert_eq!(results["copilotRowsLeftOut"], 2);
    assert!(!results["classes"].to_string().contains("Copilot"));

    let items = run(dir.path(), &["parse", "items", zip, "--include-copilot"]).await;
    assert_eq!(items.lines().len(), 3);
    assert!(!items.stderr.contains("Copilot"), "{}", items.stderr);
    let profile = run(
        dir.path(),
        &["--json", "parse", "profile", zip, "--include-copilot"],
    )
    .await;
    let results = &profile.document.as_ref().unwrap()["results"];
    assert_eq!(results["items"], 3);
    assert_eq!(results["copilotRowsLeftOut"], 0);
}

/// The entries of `zip`, written as files into a new folder beside it, as
/// unzipping the report would.
fn unzipped(zip: &Path) -> PathBuf {
    let folder = zip.parent().unwrap().join("unzipped");
    std::fs::create_dir(&folder).unwrap();
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        let mut file = std::fs::File::create(folder.join(entry.name().unwrap().as_ref())).unwrap();
        std::io::copy(&mut entry, &mut file).unwrap();
    }
    folder
}

/// An estimate's files: one location that succeeded and one that failed.
fn estimate(dir: &Path) -> PathBuf {
    zip_of(
        dir,
        &[
            (
                "Locations-2026-01-05_09-00-00.csv",
                format!(
                    "\u{feff}{LOCATIONS}Exchange,Mailbox,alex@contoso.example,1,Mailbox,\
                     PrimaryMailBox,12,2048,Succeeded,,q\nExchange,Mailbox,sam@contoso.example,\
                     2,Mailbox,ArchiveMailBox,0,0,Failed,Timed out,q\n"
                ),
            ),
            (
                "Statistics-2026-01-05_09-00-00.csv",
                "\u{feff}DataSourceName,DataSourceType,Location,LocationType,LocationSubType,\
                 StatType,StatName,OriginalStatName,Value\n"
                    .to_owned(),
            ),
            (
                "Summary-2026-01-05_09-00-00.csv",
                "\u{feff}LocationCount,2,x\n".to_owned(),
            ),
        ],
    )
}

#[tokio::test]
async fn a_folder_of_a_reports_files_is_read_as_its_zip_is() {
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    let folder = unzipped(&zip);
    // A subfolder is not read, whatever it holds.
    std::fs::create_dir(folder.join("more")).unwrap();
    std::fs::write(folder.join("more").join("Items_3_x.csv"), "not a report").unwrap();
    let (zip, folder) = (zip.to_str().unwrap(), folder.to_str().unwrap());
    for args in [
        &["parse", "items"][..],
        &["parse", "items", "--all-rows"],
        &["--json", "parse", "items"],
        &[
            "parse",
            "items",
            "--class",
            "IPM.Note",
            "--since",
            "2026-07-01",
        ],
        &["--json", "parse", "profile"],
        &["parse", "profile", "--top", "2"],
        &["--json", "parse", "locations"],
    ] {
        let mut from_zip = args.to_vec();
        from_zip.push(zip);
        let mut from_folder = args.to_vec();
        from_folder.push(folder);
        let (a, b) = (
            run(dir.path(), &from_zip).await,
            run(dir.path(), &from_folder).await,
        );
        assert_eq!(a.code, 0, "{args:?}: {}", a.stderr);
        assert_eq!(b.code, a.code, "{args:?}: {}", b.stderr);
        assert_eq!(b.stdout, a.stdout, "{args:?}");
        assert_eq!(b.document, a.document, "{args:?}");
        assert_eq!(b.stderr, a.stderr, "{args:?}");
    }
}

#[tokio::test]
async fn a_folder_of_an_estimates_files_is_read_as_its_zip_is() {
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    let folder = unzipped(&zip);
    let (zip, folder) = (zip.to_str().unwrap(), folder.to_str().unwrap());
    for args in [
        &["parse", "locations"][..],
        &["--json", "parse", "locations", "--with-hits"],
        &["parse", "failures"],
        &["--json", "parse", "failures"],
        &["parse", "summary"],
        &["--json", "parse", "summary"],
    ] {
        let mut from_zip = args.to_vec();
        from_zip.push(zip);
        let mut from_folder = args.to_vec();
        from_folder.push(folder);
        let (a, b) = (
            run(dir.path(), &from_zip).await,
            run(dir.path(), &from_folder).await,
        );
        assert_eq!(a.code, 0, "{args:?}: {}", a.stderr);
        assert_eq!(b.code, a.code, "{args:?}: {}", b.stderr);
        assert_eq!(b.stdout, a.stdout, "{args:?}");
        assert_eq!(b.document, a.document, "{args:?}");
        assert_eq!(b.stderr, a.stderr, "{args:?}");
    }
    // The estimate's folder is not an item report, and the message says
    // folder without naming it.
    let items = run(dir.path(), &["--json", "parse", "items", folder]).await;
    assert_eq!(items.code, 1);
    let error = &items.document.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "NotAReportZip");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with("the folder has no Items_N_"),
        "{message}"
    );
    assert!(!message.contains("unzipped"), "{message}");
}

/// Two files of one kind are a warning, and the first by name is read,
/// whatever the zip's order: the folder of the same files gives the same.
#[tokio::test]
async fn of_two_files_of_one_kind_the_zip_and_the_folder_read_the_same_one() {
    let dir = tempfile::tempdir().unwrap();
    let zip = zip_of(
        dir.path(),
        &[
            ("Summary-b.csv", "\u{feff}LocationCount,2,x\n".to_owned()),
            ("Summary-a.csv", "\u{feff}LocationCount,7,x\n".to_owned()),
        ],
    );
    let folder = unzipped(&zip);
    let from_zip = run(
        dir.path(),
        &["--json", "parse", "summary", zip.to_str().unwrap()],
    )
    .await;
    let from_folder = run(
        dir.path(),
        &["--json", "parse", "summary", folder.to_str().unwrap()],
    )
    .await;
    assert_eq!(from_zip.code, 0, "{}", from_zip.stderr);
    assert!(from_zip.stdout.contains('7'), "{}", from_zip.stdout);
    assert_eq!(from_folder.document, from_zip.document);
    assert!(from_zip
        .stderr
        .contains("warning: the zip holds more than one file"));
    assert!(from_folder
        .stderr
        .contains("warning: the folder holds more than one file"));
}

/// No link is followed, the path given included.
#[cfg(unix)]
#[tokio::test]
async fn a_link_to_a_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let folder = unzipped(&report(dir.path()));
    let link = dir.path().join("linked-report");
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    for command in ["items", "profile", "locations"] {
        let run = run(
            dir.path(),
            &["--json", "parse", command, link.to_str().unwrap()],
        )
        .await;
        assert_eq!(run.code, 1, "{command}");
        let error = &run.document.as_ref().unwrap()["error"];
        assert_eq!(error["code"], "ReportFolderRefused", "{command}");
        assert!(!error["message"].as_str().unwrap().contains("linked-report"));
    }
}

#[tokio::test]
async fn a_folder_with_more_entries_than_the_limit_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let folder = unzipped(&report(dir.path()));
    with_config(dir.path(), r#"{"limits": {"report_zip_entries": 3}}"#);
    let folder_text = folder.to_str().unwrap();
    // Three files: at the limit.
    let at = run(dir.path(), &["parse", "items", folder_text]).await;
    assert_eq!(at.code, 0, "{}", at.stderr);
    // A fourth entry of any kind, a subfolder here, is past it.
    std::fs::create_dir(folder.join("more")).unwrap();
    for command in ["items", "profile", "locations"] {
        let past = run(dir.path(), &["--json", "parse", command, folder_text]).await;
        assert_eq!(past.code, 1, "{command}");
        let error = &past.document.as_ref().unwrap()["error"];
        assert_eq!(error["code"], "ReportFolderRefused", "{command}");
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with("refusing the folder: "), "{message}");
        assert!(!message.contains("unzipped"), "{message}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_report_file_that_is_a_link_refuses_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let folder = unzipped(&report(dir.path()));
    let outside = dir.path().join("outside.csv");
    std::fs::write(&outside, format!("{HEADER}\n")).unwrap();
    // A link under another name is skipped.
    std::os::unix::fs::symlink(&outside, folder.join("notes.csv")).unwrap();
    let folder_text = folder.to_str().unwrap();
    let run_ok = run(dir.path(), &["parse", "items", folder_text]).await;
    assert_eq!(run_ok.code, 0, "{}", run_ok.stderr);
    assert!(
        run_ok.stderr.contains("from 2 Items files"),
        "{}",
        run_ok.stderr
    );

    std::os::unix::fs::symlink(&outside, folder.join("Items_3_x.csv")).unwrap();
    let refused = run(dir.path(), &["--json", "parse", "items", folder_text]).await;
    assert_eq!(refused.code, 1);
    let error = &refused.document.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "ReportFolderRefused");
    assert!(!error["message"].as_str().unwrap().contains("Items_3"));
}

#[tokio::test]
async fn an_empty_folder_and_a_missing_path_are_refused_without_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("empty-folder");
    std::fs::create_dir(&folder).unwrap();
    let empty = run(
        dir.path(),
        &["--json", "parse", "locations", folder.to_str().unwrap()],
    )
    .await;
    assert_eq!(empty.code, 1);
    let error = &empty.document.as_ref().unwrap()["error"];
    assert_eq!(error["code"], "NotAReportZip");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with("the folder has no Locations-"),
        "{message}"
    );
    assert!(!message.contains("empty-folder"), "{message}");

    let missing = dir.path().join("missing-path");
    let gone = run(
        dir.path(),
        &["--json", "parse", "locations", missing.to_str().unwrap()],
    )
    .await;
    assert_eq!(gone.code, 1);
    let message = gone.document.as_ref().unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.starts_with("the zip given cannot be read"),
        "{message}"
    );
    assert!(!message.contains("missing-path"), "{message}");
}

const CASE: &str = "00000000-0000-4000-8000-000000000001";
const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";

/// Runs with `<dir>/data` as the data directory.
async fn run_in_data(dir: &Path, args: &[&str]) -> Run {
    let (mut env, captured) = Env::in_memory();
    env.config_dir = Some(dir.join("config"));
    env.data_dir = Some(dir.join("data"));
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

/// Puts `zip` into the operation's download directory under `<dir>/data`
/// as `file`, with a manifest entry of `action` that names it `server`.
/// Returns the directory.
fn download_of(dir: &Path, zip: &Path, action: &str, server: &str, file: &str) -> PathBuf {
    let op_dir = dir.join("data").join("cases").join(CASE).join(OP);
    std::fs::create_dir_all(&op_dir).unwrap();
    std::fs::copy(zip, op_dir.join(file)).unwrap();
    let size = std::fs::metadata(zip).unwrap().len();
    let path = op_dir.join("manifest.json");
    let mut manifest: Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(_) => serde_json::json!({"version": 1, "files": []}),
    };
    manifest["files"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "caseId": CASE,
            "operationId": OP,
            "action": action,
            "serverFileName": server,
            "fileName": file,
            "size": size,
            "sha256": "0".repeat(64),
            "downloadedAt": "2026-01-05T09:00:00Z",
        }));
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    op_dir
}

fn error_code(run: &Run) -> String {
    let document: Value = serde_json::from_str(&run.stdout).unwrap();
    document["error"]["code"].as_str().unwrap().to_owned()
}

/// `parse <case> <op>` reads the operation's downloaded report, found
/// through the manifest, and gives what the zip's path gives.
#[tokio::test]
async fn a_case_and_operation_find_the_downloaded_report() {
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    download_of(dir.path(), &zip, "estimate", "Estimate.zip", "Estimate.zip");
    let zip = zip.to_string_lossy().into_owned();
    for command in ["locations", "failures", "summary"] {
        let by_path = run_in_data(dir.path(), &["--json", "parse", command, &zip]).await;
        let by_ids = run_in_data(dir.path(), &["--json", "parse", command, CASE, OP]).await;
        assert_eq!(by_ids.code, by_path.code, "{command}: {}", by_ids.stdout);
        assert_eq!(by_ids.stdout, by_path.stdout, "{command}");
    }
    // An entry of another operation in the same manifest is not this
    // operation's report, and the data directory may come from config.json.
    let other = dir.path().join("other.zip");
    std::fs::write(&other, b"another operation's file").unwrap();
    let op_dir = download_of(dir.path(), &other, "estimate", "Other.zip", "Other.zip");
    let manifest = std::fs::read_to_string(op_dir.join("manifest.json")).unwrap();
    let theirs = manifest.replacen(OP, "bbbbbbbbbbbbbbbbbbbbbbbbbbbb0002", 2);
    let last = theirs.rfind("bbbbbbbbbbbbbbbbbbbbbbbbbbbb0002").unwrap();
    let first = theirs.find("bbbbbbbbbbbbbbbbbbbbbbbbbbbb0002").unwrap();
    // Only the second entry is given the other id.
    let mut mixed = theirs.clone();
    mixed.replace_range(first..first + 32, OP);
    assert_ne!(first, last);
    std::fs::write(op_dir.join("manifest.json"), mixed).unwrap();
    let found = run_in_data(dir.path(), &["--json", "parse", "locations", CASE, OP]).await;
    assert_eq!(found.code, 0, "{}", found.stdout);
    let config = dir.path().join("config");
    std::fs::create_dir_all(&config).unwrap();
    let data = dir.path().join("data").to_string_lossy().into_owned();
    std::fs::write(
        config.join("config.json"),
        serde_json::json!({"defaults": {"data_dir": data}}).to_string(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            config.join("config.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let by_config = run(dir.path(), &["--json", "parse", "locations", CASE, OP]).await;
    assert_eq!(by_config.code, 0, "{}", by_config.stdout);
    assert_eq!(by_config.stdout, found.stdout);
    // The ids are read as the other commands read them.
    let upper = OP.to_uppercase();
    let run = run_in_data(dir.path(), &["--json", "parse", "locations", CASE, &upper]).await;
    assert_eq!(run.code, 0, "{}", run.stdout);

    // An item report, and an export, whose report is its Reports- file and
    // never an items part.
    let dir = tempfile::tempdir().unwrap();
    let zip = report(dir.path());
    download_of(
        dir.path(),
        &zip,
        "export",
        "Items.1.001.zip",
        "Items.1.001.zip",
    );
    download_of(dir.path(), &zip, "export", "Reports-x.zip", "Reports-x.zip");
    // An item report's own action.
    let reported = tempfile::tempdir().unwrap();
    download_of(reported.path(), &zip, "report", "Report.zip", "Report.zip");
    let run = run_in_data(reported.path(), &["--json", "parse", "items", CASE, OP]).await;
    assert_eq!(run.code, 0, "{}", run.stdout);
    let zip = zip.to_string_lossy().into_owned();
    for command in ["items", "profile"] {
        let by_path = run_in_data(dir.path(), &["--json", "parse", command, &zip]).await;
        let by_ids = run_in_data(dir.path(), &["--json", "parse", command, CASE, OP]).await;
        assert_eq!(by_path.code, 0, "{command}: {}", by_path.stdout);
        assert_eq!(by_ids.stdout, by_path.stdout, "{command}");
    }
}

/// Nothing downloaded, a file that is gone, changed or linked, and two
/// candidates are each `ReportNotDownloaded`; no message repeats an id or
/// names a file, and nothing is created.
#[tokio::test]
async fn a_report_that_is_not_downloaded_is_refused_without_guessing() {
    let dir = tempfile::tempdir().unwrap();
    let ids = ["--json", "parse", "locations", CASE, OP];
    let refused = |run: &Run| {
        assert_eq!(run.code, 1, "{}", run.stdout);
        assert!(run.stderr.is_empty(), "{}", run.stderr);
        assert!(!run.stdout.contains(CASE) && !run.stdout.contains(OP));
        assert!(!run.stdout.contains("Estimate"), "{}", run.stdout);
        error_code(run)
    };
    // No data directory at all.
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");
    assert!(run
        .stdout
        .contains("purview operation get <case> <op> --check"));
    assert!(!dir.path().join("data").exists());

    // Only an items part is downloaded.
    let zip = estimate(dir.path());
    let op_dir = download_of(
        dir.path(),
        &zip,
        "export",
        "Items.1.001.zip",
        "Items.1.001.zip",
    );
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");

    // The report is there: read. Then its size changes.
    download_of(dir.path(), &zip, "export", "Reports-x.zip", "Estimate.zip");
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(run.code, 0, "{}", run.stdout);
    std::fs::write(op_dir.join("Estimate.zip"), b"short").unwrap();
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");
    // The way back downloads the report alone, never the items parts.
    assert!(run.stdout.contains("operation get <case> <op> --check"));
    assert!(!run.stdout.contains("purview download"), "{}", run.stdout);

    // The file is gone.
    std::fs::remove_file(op_dir.join("Estimate.zip")).unwrap();
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");

    // A link in its place is not followed.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&zip, op_dir.join("Estimate.zip")).unwrap();
        let run = run_in_data(dir.path(), &ids).await;
        assert_eq!(refused(&run), "ReportNotDownloaded");
        std::fs::remove_file(op_dir.join("Estimate.zip")).unwrap();
    }

    // Of two files that could be the report, the first that reads as one
    // is read, as `operation get --check` chooses.
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    let other = dir.path().join("other.bin");
    std::fs::write(&other, b"not a zip").unwrap();
    download_of(dir.path(), &other, "estimate", "Notes.txt", "Notes.txt");
    let op_dir = download_of(dir.path(), &zip, "estimate", "Estimate.zip", "Estimate.zip");
    let path = zip.to_string_lossy().into_owned();
    let by_path = run_in_data(dir.path(), &["--json", "parse", "locations", &path]).await;
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(run.code, 0, "{}", run.stdout);
    assert_eq!(run.stdout, by_path.stdout);
    // A changed file beside the report does not stand in its way.
    std::fs::write(op_dir.join("Notes.txt"), b"changed since download").unwrap();
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(run.code, 0, "{}", run.stdout);
    std::fs::write(op_dir.join("Notes.txt"), b"not a zip").unwrap();
    // Neither reads as a report.
    let size = std::fs::metadata(&zip).unwrap().len() as usize;
    std::fs::write(op_dir.join("Estimate.zip"), vec![b'x'; size]).unwrap();
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");
    assert!(run.stdout.contains("more than one"), "{}", run.stdout);

    // A file recorded under another action is not a report.
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    let op_dir = download_of(
        dir.path(),
        &zip,
        "purgeData",
        "Estimate.zip",
        "Estimate.zip",
    );
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");

    // A manifest that cannot be used, and a linked directory, are refused
    // without the path, which holds both ids.
    std::fs::write(op_dir.join("manifest.json"), b"{").unwrap();
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");
    assert!(run.stdout.contains("manifest.json"), "{}", run.stdout);
    assert!(!run.stdout.contains("cases"), "{}", run.stdout);
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        let zip = estimate(dir.path());
        let op_dir = download_of(dir.path(), &zip, "estimate", "Estimate.zip", "Estimate.zip");
        let moved = dir.path().join("moved");
        std::fs::rename(&op_dir, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &op_dir).unwrap();
        let run = run_in_data(dir.path(), &ids).await;
        assert_eq!(refused(&run), "ReportNotDownloaded");
        assert!(run.stdout.contains("is a link"), "{}", run.stdout);
        assert!(!run.stdout.contains("moved"), "{}", run.stdout);
    }

    // A manifest entry cannot point outside its directory.
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    download_of(dir.path(), &zip, "estimate", "Estimate.zip", "kept.zip");
    let op_dir = dir.path().join("data").join("cases").join(CASE).join(OP);
    let manifest = std::fs::read_to_string(op_dir.join("manifest.json")).unwrap();
    std::fs::write(
        op_dir.join("manifest.json"),
        manifest.replace("\"kept.zip\"", "\"../../../../report.zip\""),
    )
    .unwrap();
    let run = run_in_data(dir.path(), &ids).await;
    assert_eq!(refused(&run), "ReportNotDownloaded");
}

/// With an operation, the first value must be a case id and the second an
/// operation id; neither is repeated, and nothing is read.
#[tokio::test]
async fn a_case_and_operation_must_be_ids() {
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    let zip = zip.to_string_lossy().into_owned();
    for (first, second) in [("Orders case", OP), (zip.as_str(), OP), (CASE, "not-an-op")] {
        let run = run_in_data(dir.path(), &["--json", "parse", "summary", first, second]).await;
        assert_eq!(run.code, 1, "{}", run.stdout);
        assert_eq!(error_code(&run), "CommandFailed");
        assert!(!run.stdout.contains("Orders case") && !run.stdout.contains("not-an-op"));
    }
    // A third value is Clap's error.
    let run = run_in_data(
        dir.path(),
        &["--json", "parse", "summary", CASE, OP, "more"],
    )
    .await;
    assert_eq!(run.code, 1);
}

/// An add to a review set's report, as the field's were shaped (Observed,
/// PR 10.2): items files named `Items_N-<date>.csv`, numbered so that a
/// text sort would read them the wrong way round, with Locations,
/// Settings and Summary files. The rows and the Settings are synthetic.
fn add_report(dir: &Path) -> PathBuf {
    let file = |rows: &[(&str, u32)]| {
        let mut text = format!("\u{feff}{HEADER}\n");
        for (id, loc) in rows {
            text.push_str(&row(
                id,
                "",
                "IPM.Note",
                "2026-07-02 08:00:00Z",
                "Alex <alex@contoso.example>",
                "Orders",
                "",
                *loc,
            ));
        }
        text
    };
    zip_of(
        dir,
        &[
            (
                "Items_10-2026-07-04.csv",
                file(&[("<m3@contoso.example>", 1)]),
            ),
            (
                "Items_1-2026-07-04.csv",
                file(&[("<m1@contoso.example>", 1), ("<m1@contoso.example>", 2)]),
            ),
            (
                "Items_2-2026-07-04.CSV",
                file(&[("<m2@contoso.example>", 3)]),
            ),
            (
                "Locations-2026-07-04.csv",
                format!(
                    "\u{feff}{LOCATIONS}Exchange,Mailbox,alex@contoso.example,1,Mailbox,\
                     PrimaryMailBox,3,2048,Succeeded,,q\n"
                ),
            ),
            (
                "Settings-2026-07-04.csv",
                "\u{feff}\"Setting Name\",\"Value\",\"Description\"\nSample,on,x\n".to_owned(),
            ),
            (
                "Summary-2026-07-04.csv",
                "\u{feff}LocationCount,1,x\n".to_owned(),
            ),
        ],
    )
}

/// `Items_N-*.csv` files are an item report's too, read in order of `N`,
/// from the zip and from a folder of its files alike, and the other
/// readers read the add's other files.
#[tokio::test]
async fn an_adds_report_is_read_as_an_item_report() {
    let dir = tempfile::tempdir().unwrap();
    let zip = add_report(dir.path());
    let rows = run(
        dir.path(),
        &["parse", "items", zip.to_str().unwrap(), "--all-rows"],
    )
    .await;
    assert_eq!(rows.code, 0, "{}", rows.stderr);
    let keys: Vec<Value> = rows
        .lines()
        .iter()
        .map(|line| line["key"].clone())
        .collect();
    assert_eq!(
        keys,
        [
            "<m1@contoso.example>",
            "<m1@contoso.example>",
            "<m2@contoso.example>",
            "<m3@contoso.example>"
        ]
    );
    let unique = run(dir.path(), &["parse", "items", zip.to_str().unwrap()]).await;
    assert_eq!(unique.code, 0, "{}", unique.stderr);
    assert_eq!(unique.lines()[0]["copies"], 2);
    let summary = run(
        dir.path(),
        &["--json", "parse", "summary", zip.to_str().unwrap()],
    )
    .await;
    assert_eq!(summary.code, 0, "{}", summary.stdout);
    let results = &summary.document.as_ref().unwrap()["results"];
    assert_eq!(results["settings"][0]["name"], "Sample", "{results}");
    let folder = unzipped(&zip);
    let (zip, folder) = (zip.to_str().unwrap(), folder.to_str().unwrap());
    for args in [
        &["parse", "items", "--all-rows"][..],
        &["--json", "parse", "items"],
        &["--json", "parse", "profile"],
        &["--json", "parse", "locations"],
        &["--json", "parse", "failures"],
        &["--json", "parse", "summary"],
    ] {
        let mut from_zip = args.to_vec();
        from_zip.push(zip);
        let mut from_folder = args.to_vec();
        from_folder.push(folder);
        let (a, b) = (
            run(dir.path(), &from_zip).await,
            run(dir.path(), &from_folder).await,
        );
        assert_eq!(a.code, 0, "{args:?}: {} {}", a.stdout, a.stderr);
        assert_eq!(b.code, a.code, "{args:?}: {}", b.stderr);
        assert_eq!(b.stdout, a.stdout, "{args:?}");
        assert_eq!(b.stderr, a.stderr, "{args:?}");
    }
}

/// Two items files of one `N`, in either form or both, leave the order of
/// the rows unknown: the zip is refused with fixed text that names no
/// file. Different numbers in the two forms are read.
#[tokio::test]
async fn two_items_files_of_one_number_are_refused() {
    let body = format!(
        "\u{feff}{HEADER}\n{}",
        row(
            "<m1@contoso.example>",
            "",
            "IPM.Note",
            "2026-07-02 08:00:00Z",
            "Alex <alex@contoso.example>",
            "Orders",
            "",
            1
        )
    );
    let canary = "CANARYfabrikam";
    for (names, refused) in [
        (
            [
                "Items_1_2026.csv".to_owned(),
                format!("Items_1-{canary}.csv"),
            ],
            true,
        ),
        (
            [
                "Items_1-2026.csv".to_owned(),
                format!("Items_01-{canary}.csv"),
            ],
            true,
        ),
        (
            [
                "Items_1_2026.csv".to_owned(),
                format!("Items_1_{canary}.csv"),
            ],
            true,
        ),
        (
            [
                "Items_1_2026.csv".to_owned(),
                format!("Items_2-{canary}.csv"),
            ],
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let zip = zip_of(
            dir.path(),
            &[(&names[0], body.clone()), (&names[1], body.clone())],
        );
        let zip = zip.to_str().unwrap();
        for args in [
            &["--json", "parse", "items"][..],
            &["--json", "parse", "profile"],
        ] {
            let mut args = args.to_vec();
            args.push(zip);
            let run = run(dir.path(), &args).await;
            if !refused {
                assert_eq!(run.code, 0, "{names:?}: {}", run.stdout);
                continue;
            }
            assert_eq!(run.code, 1, "{names:?}: {}", run.stdout);
            let error = &run.document.as_ref().unwrap()["error"];
            assert_eq!(error["code"], "NotAReportZip");
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .starts_with("the zip has two items files of one number N"),
                "{error}"
            );
            assert!(!run.stdout.contains(canary) && !run.stderr.contains(canary));
            assert!(!run.stdout.contains("2026.csv"), "{}", run.stdout);
        }
    }
}

/// A recovery recorded by an earlier release without a comparison with
/// the server's file is not the operation's report; one with
/// `compared: true` is.
#[tokio::test]
async fn an_uncompared_recovered_entry_is_not_the_downloaded_report() {
    let dir = tempfile::tempdir().unwrap();
    let zip = estimate(dir.path());
    let op_dir = download_of(dir.path(), &zip, "estimate", "Estimate.zip", "Estimate.zip");
    let path = op_dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["files"][0]["recovered"] = serde_json::json!(true);
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let refused = run_in_data(dir.path(), &["--json", "parse", "locations", CASE, OP]).await;
    assert_eq!(refused.code, 1, "{}", refused.stdout);
    let document: Value = serde_json::from_str(&refused.stdout).unwrap();
    let message = document["error"]["message"].as_str().unwrap();
    assert!(message.contains("without a check against the server"));
    assert!(message.contains("download links to be live"), "{message}");
    assert!(message.contains("read as given"), "{message}");
    manifest["files"][0]["compared"] = serde_json::json!(true);
    std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let found = run_in_data(dir.path(), &["--json", "parse", "locations", CASE, OP]).await;
    assert_eq!(found.code, 0, "{}", found.stdout);
}

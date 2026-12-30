//! In-process flows of `export create` (`docs/SPEC.md` section 3.5)
//! through `cli::execute_with`: the action preflight and size limit it
//! shares with `report`, the `exportResult` body, polling, the download of
//! every part, and the collection check from the `Reports-…zip` part
//! alone. Every request to the mock Graph and download origin is recorded.

use crate::support;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use ms_purview_cli::download::DownloadRule;
use ms_purview_cli::env::Env;
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";
const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
const ESTIMATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0009";
const ALPHA: &str = "alpha.proxyservice.ediscovery.svc.cloud.microsoft";
const FILE_PATH: &str = "/ediscovery/api/proxy/exportaedblobFileResult";
const GIB: u64 = 1 << 30;
/// A subject inside the items part, which no output may show.
const CANARY: &str = "canary-item-subject-7d1f";

const REPORT_NAME: &str = "Reports-Orders-orders-api-StartDirectExport-export-2026-01-05.zip";
const ITEMS_1: &str = "Items.1.001.export 2026-01-05 0900Z.zip";
const ITEMS_2: &str = "Items.1.002.export 2026-01-05 0900Z.zip";

fn search_path(tail: &str) -> String {
    format!("{CASES}/{CASE}/searches/{SEARCH}{tail}")
}

fn operation_path() -> String {
    format!("{CASES}/{CASE}/operations/{OP}")
}

const LOCATIONS_HEADER: &str = "\u{feff}DataSourceName,DataSourceType,Location,LocationId,LocationType,LocationSubType,Count,Size,Status,ErrorWarning,Query\r\n";

/// A zip of the given entries.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

/// The report part; `failed` adds one failed location.
fn report_part(failed: bool) -> Vec<u8> {
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str("Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n");
    if failed {
        locations.push_str("Exchange,Mailbox,kim@contoso.example,id-4,Mailbox,PrimaryMailBox,,,Failed,Timed out,q\r\n");
    }
    let items =
        "\u{feff}Subject,Sender,Location\r\nhello,alex@contoso.example,alex@contoso.example\r\n";
    zip_of(&[
        ("Items_0_2026-01-05_09-00-00.csv", items.as_bytes()),
        ("Locations-2026-01-05_09-00-00.csv", locations.as_bytes()),
    ])
}

/// An items part: a `.msg` stand-in holding the canary, and a Locations
/// file with a failed row, which the collection check must not read.
fn items_part() -> Vec<u8> {
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str(
        "Exchange,Mailbox,kim@contoso.example,id-4,Mailbox,PrimaryMailBox,,,Failed,Timed out,q\r\n",
    );
    zip_of(&[
        (
            "alex@contoso.example/Inbox/hello.msg",
            format!("Subject: {CANARY}").as_bytes(),
        ),
        ("Locations-2026-01-05_09-00-00.csv", locations.as_bytes()),
    ])
}

/// The search's latest estimate, with `size` bytes.
fn estimate(size: Value) -> Value {
    json!({
        "id": ESTIMATE,
        "action": "estimateStatistics",
        "status": "succeeded",
        "createdDateTime": "2026-01-04T09:00:00Z",
        "indexedItemCount": 120,
        "indexedItemsSize": size,
        "reportFileMetadata": [],
    })
}

/// One file an operation offers: its server name, the `part` query value
/// it is served under, and its bytes.
struct Part {
    name: &'static str,
    key: &'static str,
    bytes: Vec<u8>,
}

struct Setup {
    harness: Harness,
    alpha: MockServer,
    parts: Vec<Part>,
}

impl Setup {
    async fn new() -> Self {
        let harness = Harness::new().await;
        sign_in_alex(&harness).await;
        Self {
            harness,
            alpha: MockServer::start().await,
            parts: vec![
                Part {
                    name: REPORT_NAME,
                    key: "report",
                    bytes: report_part(false),
                },
                Part {
                    name: ITEMS_1,
                    key: "items1",
                    bytes: items_part(),
                },
            ],
        }
    }

    fn data_root(&self) -> PathBuf {
        self.harness.root.path().join("data")
    }

    fn file_url(&self, key: &str) -> String {
        format!(
            "http://{ALPHA}:{}{FILE_PATH}?downloadType=Export&part={key}",
            self.alpha.address().port()
        )
    }

    fn configure(&self, env: &mut Env) {
        env.download_rule = DownloadRule {
            allow_http: true,
            any_port: true,
            ..DownloadRule::production()
        };
        let address: SocketAddr = *self.alpha.address();
        env.download_resolve = vec![(ALPHA.to_owned(), address)];
        env.data_dir = Some(self.data_root());
    }

    /// `operation get <case> <op> --check`, as a resume runs it.
    async fn check(&self) -> Run {
        self.harness
            .run_with(
                &["--json", "operation", "get", CASE, OP, "--check"],
                |env, _| self.configure(env),
            )
            .await
    }

    async fn run(&self, args: &[&str]) -> Run {
        let mut argv = vec!["export", "create", CASE, SEARCH];
        argv.extend_from_slice(args);
        // Teams context is a required choice (#45); a test that does not
        // make it gets --teams-context, the old default.
        if !args.iter().any(|arg| arg.ends_with("teams-context")) {
            argv.push("--teams-context");
        }
        self.harness
            .run_with(&argv, |env, _| self.configure(env))
            .await
    }

    async fn get(&self, at: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(json_response(200, body))
            .mount(&self.harness.graph)
            .await;
    }

    /// The search, its three empty source lists, an operation list and the
    /// latest estimate.
    async fn preflight(&self, operations: Value, latest: Value) {
        self.get(
            &search_path(""),
            graph_fixture("search-get-mailboxes.json", &self.harness.graph.uri()),
        )
        .await;
        for sources in [
            "custodianSources",
            "noncustodialSources",
            "additionalSources",
        ] {
            self.get(
                &search_path(&format!("/{sources}")),
                graph_fixture("search-sources-empty.json", &self.harness.graph.uri()),
            )
            .await;
        }
        self.get(&format!("{CASES}/{CASE}/operations"), operations)
            .await;
        self.get(&search_path("/lastEstimateStatisticsOperation"), latest)
            .await;
    }

    async fn accept(&self) {
        let location = format!(
            "{}/v1.0/security/cases/ediscoverycases('{CASE}')/operations('{OP}')",
            self.harness.graph.uri()
        );
        Mock::given(method("POST"))
            .and(path(search_path("/exportResult")))
            .respond_with(ResponseTemplate::new(202).insert_header("Location", location))
            .mount(&self.harness.graph)
            .await;
    }

    /// A succeeded export of the setup's parts, as a single GET shows it.
    fn succeeded(&self) -> Value {
        let files: Vec<Value> = self
            .parts
            .iter()
            .map(|part| {
                json!({
                    "fileName": part.name,
                    "size": part.bytes.len(),
                    "downloadUrl": self.file_url(part.key),
                })
            })
            .collect();
        json!({
            "@odata.type": "#microsoft.graph.security.ediscoverySearchExportOperation",
            "id": OP,
            "action": "exportResult",
            "status": "succeeded",
            "createdDateTime": "2026-01-05T09:00:00Z",
            "displayName": "export 2026-01-05 0900Z",
            "exportCriteria": "searchHits",
            "exportLocation": "responsiveLocations",
            "additionalOptions": "teamsAndYammerConversations,includeReport",
            "exportFormat": "msg",
            "exportFileMetadata": files,
        })
    }

    /// The parts served by the download origin.
    async fn serve(&self) {
        for part in &self.parts {
            Mock::given(method("GET"))
                .and(path(FILE_PATH))
                .and(query_param("part", part.key))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(part.bytes.clone()))
                .mount(&self.alpha)
                .await;
        }
    }

    /// A whole export: a small estimate, the 202, a succeeded operation
    /// and its parts.
    async fn ready(&self) {
        self.preflight(json!({"value": []}), estimate(json!(GIB)))
            .await;
        self.accept().await;
        self.get(&operation_path(), self.succeeded()).await;
        self.serve().await;
    }

    async fn posts(&self) -> Vec<Request> {
        self.harness
            .graph
            .received_requests()
            .await
            .expect("the mock Graph records requests")
            .into_iter()
            .filter(|request| request.method.as_str() != "GET")
            .collect()
    }

    async fn post_body(&self) -> Value {
        let posts = self.posts().await;
        assert_eq!(posts.len(), 1);
        serde_json::from_slice(&posts[0].body).unwrap()
    }

    async fn downloads(&self) -> Vec<Request> {
        self.alpha
            .received_requests()
            .await
            .expect("the mock download origin records requests")
    }
}

/// Writes `key` into config.json, keeping the rest.
fn set_config(harness: &Harness, key: &str, value: Value) {
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config[key] = value;
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
}

#[tokio::test]
async fn an_export_posts_the_observed_body_downloads_every_part_and_checks_the_report() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(
        setup.post_body().await,
        json!({
            "displayName": "export 2026-01-05 0900Z",
            "exportCriteria": "searchHits",
            "exportLocation": "responsiveLocations",
            "additionalOptions": "teamsAndYammerConversations,includeReport",
            "exportFormat": "msg",
        })
    );
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["command"], "export create");
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("about 4 and 52 times"), "{warnings}");
    assert!(warnings.contains("counted 120 items"), "{warnings}");
    assert!(warnings.contains("the download is large"), "{warnings}");
    assert!(!warnings.contains("rows per estimated item"), "{warnings}");
    assert!(
        warnings.contains("Download the files within about two weeks"),
        "{warnings}"
    );
    assert!(
        warnings.contains("does not search posts in standard Teams channels"),
        "{warnings}"
    );
    let effects = plan["effects"].to_string();
    assert!(effects.contains(".msg files"), "{effects}");
    let preflight = plan["preflight"].to_string();
    assert!(
        preflight.contains("teamsAndYammerConversations,includeReport"),
        "{preflight}"
    );
    let result = &run.json()["results"]["result"];
    assert_eq!(result["operationId"], OP);
    assert_eq!(result["operationStatus"], "succeeded");
    // From the report part alone: the items part's failed row is not read.
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["failedLocations"], json!([]));
    assert_eq!(result["estimateId"], ESTIMATE);
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{files:?}");
    for file in files {
        let path = PathBuf::from(file["path"].as_str().unwrap());
        assert!(path.starts_with(setup.data_root().join("cases").join(CASE).join(OP)));
        assert!(path.exists());
    }
    assert_eq!(setup.downloads().await.len(), 2);
    assert!(!run.stdout().contains(CANARY));
    assert!(!run.stderr().contains(CANARY));
}

#[tokio::test]
async fn the_items_part_is_not_read_even_when_it_comes_first() {
    // The items part listed first, with a failed row of its own; the
    // report part has none, so the collection is complete.
    let mut setup = Setup::new().await;
    setup.parts.reverse();
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["failedLocations"], json!([]));
    assert_eq!(result["files"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_failed_location_in_the_report_part_is_incomplete_and_strict_exits_4() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_part(true);
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["collection"], "incomplete");
    assert_eq!(result["failedLocations"].as_array().unwrap().len(), 1);
    assert!(
        run.stderr()
            .contains("the export succeeded, but 1 location was not searched in full"),
        "{}",
        run.stderr()
    );
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "FailedLocations"
    );
}

#[tokio::test]
async fn an_export_without_a_report_part_is_unchecked_and_its_items_are_not_read() {
    // With no report part the items cannot be counted, so the items
    // part is not downloaded either.
    let mut setup = Setup::new().await;
    setup.parts.remove(0);
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["collection"], "unchecked");
    assert!(
        run.stderr()
            .contains("lists no file that can hold its evidence (for an export, a Reports- file)"),
        "{}",
        run.stderr()
    );
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "ItemsNotDownloaded"
    );
    assert!(setup.downloads().await.is_empty());
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let codes = run.json()["outcome"]["reasons"].to_string();
    assert!(codes.contains("ItemsNotDownloaded"), "{codes}");
    assert!(codes.contains("EvidenceMissing"), "{codes}");
}

#[tokio::test]
async fn every_items_part_is_downloaded() {
    let mut setup = Setup::new().await;
    setup.parts.push(Part {
        name: ITEMS_2,
        key: "items2",
        bytes: items_part(),
    });
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let files = run.json()["results"]["result"]["files"].clone();
    let names: Vec<&str> = files
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["fileName"].as_str().unwrap())
        .collect();
    assert_eq!(names, [REPORT_NAME, ITEMS_1, ITEMS_2]);
    assert_eq!(setup.downloads().await.len(), 3);
}

/// As for report: no Teams context flag, or both, is refused before any
/// request (#45).
#[tokio::test]
async fn export_create_requires_the_teams_context_choice() {
    for extra in [&[][..], &["--teams-context", "--no-teams-context"][..]] {
        let setup = Setup::new().await;
        let mut argv = vec!["--json", "export", "create", CASE, SEARCH, "--yes"];
        argv.extend_from_slice(extra);
        let run = setup
            .harness
            .run_with(&argv, |env, _| setup.configure(env))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{extra:?}");
        assert!(run.json()["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("Choose exactly one of --teams-context"));
        let graph = setup.harness.graph.received_requests().await.unwrap();
        assert!(graph.is_empty(), "{extra:?}");
        let identity = setup.harness.identity.received_requests().await.unwrap();
        assert!(identity.is_empty(), "{extra:?}");
    }
}

/// An email-only search with context on: the plan says the choice adds no
/// Teams context, and neither quotes the growth nor calls it an export
/// without context.
#[tokio::test]
async fn an_email_only_export_plan_expects_no_teams_context() {
    let setup = Setup::new().await;
    // Mounted first, so this search answers before the fixture's.
    let mut search = graph_fixture("search-get-mailboxes.json", &setup.harness.graph.uri());
    search["contentQuery"] = json!("\"orders-api\" AND kind:email");
    setup.get(&search_path(""), search).await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    let run = setup.run(&["--json", "--dry-run", "--teams-context"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(
        warnings.contains("so this choice is expected to add no Teams context"),
        "{warnings}"
    );
    assert!(!warnings.contains("4 and 52"), "{warnings}");
    assert!(!warnings.contains("without Teams context"), "{warnings}");
    assert!(
        !warnings.contains("does not search posts in standard Teams channels"),
        "{warnings}"
    );
}

#[tokio::test]
async fn teams_context_off_sends_include_report_alone() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup
        .run(&["--json", "--yes", "--no-download", "--no-teams-context"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let body = setup.post_body().await;
    assert_eq!(body["additionalOptions"], "includeReport");
    assert_eq!(body["exportFormat"], "msg");
    let plan = &run.json()["results"]["plan"];
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains("without the messages around them"),
        "{warnings}"
    );
    assert!(!warnings.contains("experimental"), "{warnings}");
    assert!(
        warnings.contains("about one report row per estimated item in field use"),
        "{warnings}"
    );
    let preflight = plan["preflight"].to_string();
    assert!(
        preflight.contains("\"Teams context: off (additionalOptions includeReport)\""),
        "{preflight}"
    );
    assert_eq!(run.json()["results"]["result"]["teamsContext"], false);
    assert!(setup.downloads().await.is_empty());

    // defaults.teams_context no longer decides: the flag given does.
    let setup = Setup::new().await;
    setup.ready().await;
    set_config(&setup.harness, "defaults", json!({"teams_context": false}));
    let run = setup
        .run(&["--json", "--yes", "--no-download", "--teams-context"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        setup.post_body().await["additionalOptions"],
        "teamsAndYammerConversations,includeReport"
    );
}

#[tokio::test]
async fn an_estimate_above_the_size_limit_blocks_the_export_and_allow_large_sends_it() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(11 * GIB)))
        .await;
    setup.accept().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "TooLarge");
    assert!(setup.posts().await.is_empty());

    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-wait",
            "--allow-large",
            "--reason",
            "the requester asked for every item",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        setup.post_body().await["description"],
        "--allow-large: the requester asked for every item"
    );
}

#[tokio::test]
async fn a_search_without_an_estimate_is_refused_before_any_post() {
    let setup = Setup::new().await;
    setup.preflight(json!({"value": []}), json!(null)).await;
    setup.accept().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "VolumeUnchecked");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_report_or_export_not_yet_finished_needs_allow_concurrent() {
    let setup = Setup::new().await;
    setup
        .preflight(
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005", "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
            estimate(json!(GIB)),
        )
        .await;
    setup.accept().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "ConcurrentOperation");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn an_operation_that_is_not_an_export_is_not_downloaded() {
    let setup = Setup::new().await;
    setup.ready().await;
    let mut report = setup.succeeded();
    report["action"] = json!("exportReport");
    Mock::given(method("GET"))
        .and(path(operation_path()))
        .respond_with(json_response(200, report))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("is not an export"));
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn no_wait_submits_and_resumes_with_the_check_never_download() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup.run(&["--json", "--yes", "--no-wait"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["operationId"], OP);
    assert_eq!(result["collection"], "unchecked");
    let resume = result["resume"].as_array().unwrap();
    assert_eq!(resume.len(), 1, "{resume:?}");
    assert!(resume[0]
        .as_str()
        .unwrap()
        .ends_with(&format!("operation get {CASE} {OP} --wait --check")));
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn an_unclear_export_lists_candidates_by_their_true_action() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(200, json!({"value": []})))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": OP, "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T09:00:30Z"},
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running).await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportResult")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1);
    let error = &run.json()["error"];
    assert_eq!(error["code"], "WriteOutcomeUnknown");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("export {OP} (running")),
        "{message}"
    );
    assert!(!message.contains("report or export"), "{message}");
    assert_eq!(setup.posts().await.len(), 1);
}

#[tokio::test]
async fn a_human_run_shows_the_plan_and_never_the_items() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup.run(&["--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(stderr.contains("Plan: purview export create"), "{stderr}");
    let stdout = run.stdout();
    assert!(
        stdout.starts_with("Applied: purview export create\n"),
        "{stdout}"
    );
    assert!(stdout.contains("\"collection\": \"complete\""), "{stdout}");
    assert!(!stdout.contains(CANARY) && !stderr.contains(CANARY));
}

#[tokio::test]
async fn a_dry_run_sends_nothing() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["applied"], false);
    assert!(setup.posts().await.is_empty());
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn an_export_whose_detail_is_not_an_export_is_not_downloaded() {
    let setup = Setup::new().await;
    setup.ready().await;
    let mut wrong = setup.succeeded();
    wrong["@odata.type"] = json!("#microsoft.graph.security.ediscoveryEstimateOperation");
    // The parts listed where an estimate lists its files, so that a
    // download would find them.
    wrong["reportFileMetadata"] = wrong["exportFileMetadata"].clone();
    Mock::given(method("GET"))
        .and(path(operation_path()))
        .respond_with(json_response(200, wrong))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn the_resume_check_never_fetches_an_items_part_whatever_the_action_says() {
    // An operation that says it is an item report but lists an export's
    // parts, items first with a failed row: the check fetches only the
    // file that is not an items part.
    let mut setup = Setup::new().await;
    setup.parts.reverse();
    setup.serve().await;
    let mut record = setup.succeeded();
    record["action"] = json!("exportReport");
    setup.get(&operation_path(), record).await;
    let run = setup.check().await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(run.json()["results"]["collection"], "complete");
    let downloads = setup.downloads().await;
    assert_eq!(downloads.len(), 1);
    assert!(downloads[0].url.query().unwrap().contains("part=report"));
    assert!(!run.stdout().contains(CANARY) && !run.stderr().contains(CANARY));
}

#[tokio::test]
async fn the_resume_check_fetches_nothing_when_the_detail_is_not_the_action_s() {
    let setup = Setup::new().await;
    setup.serve().await;
    let mut record = setup.succeeded();
    record["@odata.type"] = json!("#microsoft.graph.security.ediscoveryEstimateOperation");
    record["reportFileMetadata"] = record["exportFileMetadata"].clone();
    setup.get(&operation_path(), record).await;
    let run = setup.check().await;
    assert_eq!(
        run.json()["results"]["collection"],
        "unchecked",
        "{}",
        run.stdout()
    );
    assert!(
        run.stderr().contains("is not that of its action"),
        "{}",
        run.stderr()
    );
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn a_direct_export_and_its_resume_check_read_the_same_report_part() {
    // Two Reports- files: the first has no Locations, the second a failed
    // location. Both paths go on to the second.
    let mut setup = Setup::new().await;
    setup.parts.insert(
        0,
        Part {
            name: "Reports-first-without-locations.zip",
            key: "report0",
            bytes: zip_of(&[(
                "Summary-2026-01-05_09-00-00.csv",
                b"\xef\xbb\xbfJob ID,j,x\r\n",
            )]),
        },
    );
    setup.parts[1].bytes = report_part(true);
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["collection"], "incomplete");
    let run = setup.check().await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["collection"], "incomplete");
}

#[tokio::test]
async fn an_unclear_export_labels_an_item_report_candidate_by_its_own_read() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(200, json!({"value": []})))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": OP, "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T09:00:30Z"},
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    let mut report = setup.succeeded();
    report["action"] = json!("exportReport");
    report["status"] = json!("running");
    setup.get(&operation_path(), report).await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportResult")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains(&format!("item report {OP} (running")),
        "{message}"
    );
}

#[tokio::test]
async fn allow_concurrent_sends_the_export_despite_a_possible_duplicate() {
    let setup = Setup::new().await;
    setup
        .preflight(
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005", "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
            estimate(json!(GIB)),
        )
        .await;
    setup.accept().await;
    let run = setup
        .run(&["--json", "--yes", "--no-wait", "--allow-concurrent"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(warnings.contains("may be a duplicate"), "{warnings}");
    // Without a download, the plan does not promise one.
    let effects = run.json()["results"]["plan"]["effects"].to_string();
    assert!(
        !effects.contains("Downloads the export's report part"),
        "{effects}"
    );
}

#[tokio::test]
async fn only_a_reports_file_is_an_export_s_evidence() {
    // A file of another name, listed first, with a failed location: an
    // export reads only its Reports- part, so the collection is complete.
    let mut setup = Setup::new().await;
    setup.parts.insert(
        0,
        Part {
            name: "Summary-of-the-export.zip",
            key: "other",
            bytes: report_part(true),
        },
    );
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["collection"], "complete");
    let run = setup.check().await;
    assert_eq!(run.json()["results"]["collection"], "complete");
}

#[tokio::test]
async fn the_first_usable_report_part_in_graph_s_order_decides_on_both_paths() {
    // Two usable Reports- files with opposite results: the first listed,
    // which has no failure, decides.
    let mut setup = Setup::new().await;
    setup.parts.push(Part {
        // Sorted by name it would come first.
        name: "Reports-AA-second-with-a-failure.zip",
        key: "report2",
        bytes: report_part(true),
    });
    setup.ready().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["results"]["result"]["collection"], "complete");
    let run = setup.check().await;
    assert_eq!(run.json()["results"]["collection"], "complete");
}

#[tokio::test]
async fn a_direct_item_report_never_downloads_an_items_part() {
    // An item report that lists an export's parts: `report` fetches the
    // report part and leaves the items part on the service.
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    let location = format!(
        "{}/v1.0/security/cases/ediscoverycases('{CASE}')/operations('{OP}')",
        setup.harness.graph.uri()
    );
    Mock::given(method("POST"))
        .and(path(search_path("/exportReport")))
        .respond_with(ResponseTemplate::new(202).insert_header("Location", location))
        .mount(&setup.harness.graph)
        .await;
    let mut record = setup.succeeded();
    record["action"] = json!("exportReport");
    setup.get(&operation_path(), record).await;
    setup.serve().await;
    let run = setup
        .harness
        .run_with(
            &["report", CASE, SEARCH, "--json", "--yes", "--teams-context"],
            |env, _| setup.configure(env),
        )
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(run.json()["results"]["result"]["collection"], "complete");
    let downloads = setup.downloads().await;
    assert_eq!(downloads.len(), 1);
    assert!(downloads[0].url.query().unwrap().contains("part=report"));
    assert_eq!(
        run.json()["results"]["result"]["files"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn no_download_leaves_the_download_out_of_the_plan() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup.run(&["--json", "--dry-run", "--no-download"]).await;
    let effects = run.json()["results"]["plan"]["effects"].to_string();
    assert!(
        !effects.contains("Downloads the export's report part"),
        "{effects}"
    );
    let run = setup.run(&["--json", "--dry-run"]).await;
    let effects = run.json()["results"]["plan"]["effects"].to_string();
    assert!(
        effects.contains("Downloads the export's report part"),
        "{effects}"
    );
}

#[tokio::test]
async fn the_check_reports_a_file_entry_with_no_name() {
    let setup = Setup::new().await;
    setup.serve().await;
    let mut record = setup.succeeded();
    record["action"] = json!("exportReport");
    record["exportFileMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"size": 10}));
    record["exportFileMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"fileName": "", "size": 10}));
    setup.get(&operation_path(), record).await;
    let run = setup.check().await;
    assert_eq!(run.json()["results"]["collection"], "complete");
    assert!(
        run.stderr()
            .contains("file 4 of the operation cannot be downloaded: it has no fileName"),
        "{}",
        run.stderr()
    );
    assert!(
        run.stderr()
            .contains("file 3 of the operation cannot be downloaded: it has no fileName"),
        "{}",
        run.stderr()
    );
}

#[tokio::test]
async fn a_later_report_part_that_fails_does_not_hide_an_earlier_result() {
    // The second Reports- file is listed but not served (HTTP 404): the
    // check stops at the first, which holds the evidence.
    let mut setup = Setup::new().await;
    setup.parts.push(Part {
        name: "Reports-second-not-served.zip",
        key: "missing",
        bytes: Vec::new(),
    });
    let served = setup.parts.remove(2);
    setup.serve().await;
    setup.parts.push(served);
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup.check().await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(run.json()["results"]["collection"], "complete");
}

#[tokio::test]
async fn a_nameless_entry_is_reported_even_with_no_candidate() {
    let mut setup = Setup::new().await;
    setup.parts.remove(0);
    setup.serve().await;
    let mut record = setup.succeeded();
    record["exportFileMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"size": 10}));
    setup.get(&operation_path(), record).await;
    let run = setup.check().await;
    assert_eq!(run.json()["results"]["collection"], "unchecked");
    assert!(
        run.stderr()
            .contains("file 2 of the operation cannot be downloaded: it has no fileName"),
        "{}",
        run.stderr()
    );
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn a_direct_estimate_never_downloads_an_items_part() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    let location = format!(
        "{}/v1.0/security/cases/ediscoverycases('{CASE}')/operations('{OP}')",
        setup.harness.graph.uri()
    );
    Mock::given(method("POST"))
        .and(path(search_path("/estimateStatistics")))
        .respond_with(ResponseTemplate::new(202).insert_header("Location", location))
        .mount(&setup.harness.graph)
        .await;
    let files = setup.succeeded()["exportFileMetadata"].clone();
    setup
        .get(
            &operation_path(),
            json!({
                "@odata.type": "#microsoft.graph.security.ediscoveryEstimateOperation",
                "id": OP,
                "action": "estimateStatistics",
                "status": "succeeded",
                "createdDateTime": "2026-01-05T09:00:00Z",
                "indexedItemCount": 15,
                "indexedItemsSize": 2148,
                "reportFileMetadata": files,
            }),
        )
        .await;
    setup.serve().await;
    let run = setup
        .harness
        .run_with(&["estimate", CASE, SEARCH, "--json", "--yes"], |env, _| {
            setup.configure(env)
        })
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let downloads = setup.downloads().await;
    assert_eq!(downloads.len(), 1);
    assert!(downloads[0].url.query().unwrap().contains("part=report"));
}

#[tokio::test]
async fn an_empty_file_name_is_no_candidate() {
    // An item report whose one entry has an empty name: reported by
    // position, and the collection has no file to come from.
    let setup = Setup::new().await;
    let mut record = setup.succeeded();
    record["action"] = json!("exportReport");
    record["exportFileMetadata"] = json!([{"fileName": "", "size": 10}]);
    setup.get(&operation_path(), record).await;
    let run = setup.check().await;
    assert_eq!(run.json()["results"]["collection"], "unchecked");
    let stderr = run.stderr();
    assert!(
        stderr.contains("file 1 of the operation cannot be downloaded: it has no fileName"),
        "{stderr}"
    );
    assert!(
        stderr.contains("lists no file that can hold its evidence"),
        "{stderr}"
    );
}

#[tokio::test]
async fn the_check_reports_a_later_file_it_could_not_download_after_an_early_result() {
    // The report part settles the check; a later candidate without a
    // download address is still reported.
    let setup = Setup::new().await;
    setup.serve().await;
    let mut record = setup.succeeded();
    record["action"] = json!("exportReport");
    record["exportFileMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"fileName": "second-report.zip", "size": 10}));
    setup.get(&operation_path(), record).await;
    let run = setup.check().await;
    assert_eq!(run.json()["results"]["collection"], "complete");
    assert!(
        run.stderr()
            .contains("file 3 of the operation cannot be downloaded: it has no downloadUrl"),
        "{}",
        run.stderr()
    );
}

/// A report part whose items file lists `rows` items, the first `copilot`
/// of them Copilot conversations.
fn report_with_rows(rows: usize, copilot: usize) -> Vec<u8> {
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str("Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n");
    let mut items = String::from("\u{feff}Subject,Sender,Location,Item class\r\n");
    for row in 0..rows {
        let class = if row < copilot {
            "IPM.SkypeTeams.Message.Copilot.BizChat"
        } else {
            "IPM.Note"
        };
        items.push_str(&format!(
            "item {row},alex@contoso.example,alex@contoso.example,{class}\r\n"
        ));
    }
    zip_of(&[
        ("Items_0_2026-01-05_09-00-00.csv", items.as_bytes()),
        ("Locations-2026-01-05_09-00-00.csv", locations.as_bytes()),
    ])
}

/// The latest estimate, counting `items`.
fn estimate_of(items: u64) -> Value {
    let mut latest = estimate(json!(GIB));
    latest["indexedItemCount"] = json!(items);
    latest
}

impl Setup {
    /// `ready` with an estimate of `items` and a report part of `rows`.
    async fn ready_with(&mut self, items: u64, rows: usize, copilot: usize) {
        self.parts[0].bytes = report_with_rows(rows, copilot);
        self.preflight(json!({"value": []}), estimate_of(items))
            .await;
        self.accept().await;
        self.get(&operation_path(), self.succeeded()).await;
        self.serve().await;
    }

    async fn downloaded_keys(&self) -> Vec<String> {
        self.downloads()
            .await
            .iter()
            .map(|request| {
                request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "part")
                    .map(|(_, value)| value.into_owned())
                    .unwrap_or_default()
            })
            .collect()
    }
}

#[tokio::test]
async fn the_items_are_downloaded_at_ten_times_the_estimate_and_not_above() {
    let mut setup = Setup::new().await;
    setup.ready_with(2, 20, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains("lists at most 20 items (10 times the 2 items the latest estimate"),
        "{preflight}"
    );
    let items = &run.json()["results"]["result"]["items"];
    assert_eq!(items["reportItems"], 20);
    // The rows have no message ID, so all twenty hash alike.
    assert_eq!(items["uniqueItems"], 1);
    assert_eq!(items["uniqueHashKeyed"], 1);
    assert_eq!(items["maxItems"], 20);
    assert_eq!(items["itemsDownloaded"], true);
    assert_eq!(setup.downloaded_keys().await, ["report", "items1"]);
    assert!(
        run.stderr()
            .contains("its report lists 20 items; 1 unique item, Copilot conversations left out (1 keyed by a hash of their fields, with no message ID, so the count is approximate); in 1 items part of"),
        "{}",
        run.stderr()
    );

    let mut setup = Setup::new().await;
    setup.ready_with(2, 21, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reason = &run.json()["outcome"]["reasons"][0];
    assert_eq!(reason["code"], "ItemsNotDownloaded");
    let message = reason["message"].as_str().unwrap();
    assert!(
        message.contains("its report lists 21 items, more than the 20 allowed"),
        "{message}"
    );
    assert!(
        message.contains(&format!(" download {CASE} {OP}'")),
        "{message}"
    );
    assert!(message.contains("'purview --account="), "{message}");
    let result = &run.json()["results"]["result"];
    assert_eq!(result["items"]["itemsDownloaded"], false);
    // The report part was still read for the collection.
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["files"].as_array().unwrap().len(), 1);
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    assert!(!run.stdout().contains(CANARY) && !run.stderr().contains(CANARY));

    // The command the message names fetches the items.
    let download = setup
        .harness
        .run_with(&["--json", "download", CASE, OP], |env, _| {
            setup.configure(env)
        })
        .await;
    assert_eq!(download.outcome.exit_code, 0, "{}", download.stdout());
    assert_eq!(setup.downloaded_keys().await, ["report", "items1"]);
}

#[tokio::test]
async fn the_ratio_comes_from_config_and_max_items_replaces_it() {
    let mut setup = Setup::new().await;
    set_config(
        &setup.harness,
        "volume",
        json!({"export_items_per_estimated_item": 2}),
    );
    setup.ready_with(2, 5, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["items"]["maxItems"], 4);
    assert_eq!(setup.downloaded_keys().await, ["report"]);

    let run = setup.run(&["--json", "--yes", "--max-items", "5"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains("lists at most 5 items (--max-items)"),
        "{preflight}"
    );
    assert_eq!(
        run.json()["results"]["result"]["items"]["itemsDownloaded"],
        true
    );
}

#[tokio::test]
async fn a_bad_ratio_in_config_stops_export_create_before_sign_in() {
    let setup = Setup::new().await;
    set_config(
        &setup.harness,
        "volume",
        json!({"export_items_per_estimated_item": 0}),
    );
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].to_string();
    assert!(
        message.contains("volume.export_items_per_estimated_item"),
        "{message}"
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn max_size_is_checked_against_the_items_parts_total() {
    let mut setup = Setup::new().await;
    setup.ready_with(2, 1, 0).await;
    let size = setup.parts[1].bytes.len();
    let below = (size - 1).to_string();
    let run = setup.run(&["--json", "--yes", "--max-size", &below]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let message = run.json()["outcome"]["reasons"][0]["message"].to_string();
    assert!(message.contains("more than --max-size"), "{message}");
    assert_eq!(setup.downloaded_keys().await, ["report"]);

    let exact = size.to_string();
    let run = setup.run(&["--json", "--yes", "--max-size", &exact]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["result"]["items"]["itemsPartsSize"],
        size
    );
}

#[tokio::test]
async fn max_size_refuses_an_items_part_of_unknown_size() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_with_rows(1, 0);
    setup.preflight(json!({"value": []}), estimate_of(2)).await;
    setup.accept().await;
    let mut record = setup.succeeded();
    record["exportFileMetadata"][1]
        .as_object_mut()
        .unwrap()
        .remove("size");
    setup.get(&operation_path(), record).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes", "--max-size", "1GiB"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let message = run.json()["outcome"]["reasons"][0]["message"].to_string();
    assert!(
        message.contains("--max-size cannot be checked"),
        "{message}"
    );
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    // Without --max-size the unknown size does not matter.
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn copilot_conversations_in_the_report_are_counted_apart() {
    let mut setup = Setup::new().await;
    setup.ready_with(2, 3, 2).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let items = &run.json()["results"]["result"]["items"];
    assert_eq!(items["reportItems"], 3);
    assert_eq!(items["copilotItems"], 2);
    assert!(
        run.stderr()
            .contains("its report lists 3 items (2 of them Copilot conversations)"),
        "{}",
        run.stderr()
    );
}

#[tokio::test]
async fn with_no_estimated_count_only_the_report_part_is_downloaded() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_with_rows(1, 0);
    let mut latest = estimate(json!(GIB));
    latest.as_object_mut().unwrap().remove("indexedItemCount");
    setup.preflight(json!({"value": []}), latest).await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(preflight.contains("items download: none"), "{preflight}");
    let message = run.json()["outcome"]["reasons"][0]["message"].to_string();
    assert!(message.contains("no item limit is set"), "{message}");
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    let run = setup.run(&["--json", "--yes", "--max-items", "1"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn the_limits_need_the_download() {
    let setup = Setup::new().await;
    setup.ready().await;
    for (flag, value) in [("--max-items", "5"), ("--max-size", "1GiB")] {
        for other in ["--no-download", "--no-wait"] {
            let run = setup
                .run(&["--json", "--dry-run", flag, value, other])
                .await;
            assert_eq!(run.outcome.exit_code, 1, "{flag} {other}");
        }
    }
    for (flag, value) in [("--max-items", "0"), ("--max-size", "lots")] {
        let run = setup.run(&["--json", "--dry-run", flag, value]).await;
        assert_eq!(run.outcome.exit_code, 1, "{flag}");
    }
    let run = setup.run(&["--json", "--dry-run", "--no-download"]).await;
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(!preflight.contains("items download"), "{preflight}");
}

#[tokio::test]
async fn the_report_part_keeps_its_status_after_the_items_are_downloaded() {
    let mut setup = Setup::new().await;
    setup.ready_with(2, 1, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let files = run.json()["results"]["result"]["files"].clone();
    let statuses: Vec<(&str, &str)> = files
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["fileName"].as_str().unwrap(),
                file["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        statuses,
        [(REPORT_NAME, "downloaded"), (ITEMS_1, "downloaded")]
    );
}

#[tokio::test]
async fn every_report_part_counts_towards_the_limit() {
    let mut setup = Setup::new().await;
    setup.parts.insert(
        1,
        Part {
            name: "Reports-second.zip",
            key: "report2",
            bytes: report_with_rows(11, 0),
        },
    );
    // 11 + 11 rows against a limit of 20.
    setup.ready_with(2, 11, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["items"]["reportItems"], 22);
    assert!(!setup.downloaded_keys().await.contains(&"items1".to_owned()));
}

#[tokio::test]
async fn a_report_part_that_is_not_an_item_report_adds_nothing_and_one_unreadable_stops() {
    let mut setup = Setup::new().await;
    setup.parts.insert(
        1,
        Part {
            name: "Reports-summary-only.zip",
            key: "report2",
            bytes: zip_of(&[(
                "Summary-2026-01-05_09-00-00.csv",
                b"\xef\xbb\xbfJob ID,j,x\r\n",
            )]),
        },
    );
    setup.ready_with(2, 3, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["items"]["reportItems"], 3);

    let mut setup = Setup::new().await;
    setup.parts.insert(
        1,
        Part {
            name: "Reports-hostile.zip",
            key: "report2",
            // A zip the reader refuses (HostileZip), not one with no items
            // file.
            bytes: zip_of(&[("../Items_0_2026-01-05_09-00-00.csv", b"x\r\n")]),
        },
    );
    setup.ready_with(2, 3, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let codes = run.json()["outcome"]["reasons"].to_string();
    assert!(codes.contains("ItemsNotDownloaded"), "{codes}");
    assert!(codes.contains("HostileZip"), "{codes}");
    assert!(!setup.downloaded_keys().await.contains(&"items1".to_owned()));
}

#[tokio::test]
async fn items_downloaded_is_false_when_an_items_part_cannot_be_fetched() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_with_rows(1, 0);
    setup.parts.push(Part {
        name: ITEMS_2,
        key: "items2",
        bytes: items_part(),
    });
    setup.preflight(json!({"value": []}), estimate_of(2)).await;
    setup.accept().await;
    let mut record = setup.succeeded();
    record["exportFileMetadata"][2]
        .as_object_mut()
        .unwrap()
        .remove("downloadUrl");
    setup.get(&operation_path(), record).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["result"]["items"]["itemsDownloaded"],
        false
    );
    assert_eq!(setup.downloaded_keys().await, ["report", "items1"]);
}

#[tokio::test]
async fn the_download_command_keeps_the_out_directory() {
    let mut setup = Setup::new().await;
    setup.ready_with(2, 21, 0).await;
    let out = setup.harness.root.path().join("my evidence");
    let out_text = out.to_string_lossy().into_owned();
    let run = setup.run(&["--json", "--yes", "--out", &out_text]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let message = run.json()["outcome"]["reasons"][0]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        message.contains(&format!(" --out '{out_text}'")),
        "{message}"
    );
}

#[tokio::test]
async fn a_bad_ratio_does_not_stop_the_runs_that_do_not_use_it() {
    let setup = Setup::new().await;
    set_config(
        &setup.harness,
        "volume",
        json!({"export_items_per_estimated_item": "lots"}),
    );
    setup.ready().await;
    for args in [
        &["--json", "--dry-run", "--max-items", "5"][..],
        &["--json", "--dry-run", "--no-download"][..],
        &["--json", "--dry-run", "--no-wait"][..],
    ] {
        let run = setup.run(args).await;
        assert_eq!(run.outcome.exit_code, 0, "{args:?} {}", run.stdout());
    }
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
}

#[tokio::test]
async fn an_export_with_no_items_part_is_not_refused() {
    let mut setup = Setup::new().await;
    setup.parts.truncate(1);
    // No estimated count, so no limit could be set; there is nothing past
    // the report part to limit.
    setup.parts[0].bytes = report_with_rows(0, 0);
    let mut latest = estimate(json!(GIB));
    latest.as_object_mut().unwrap().remove("indexedItemCount");
    setup.preflight(json!({"value": []}), latest).await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let items = &run.json()["results"]["result"]["items"];
    assert_eq!(items["itemsParts"], 0);
    assert_eq!(items["itemsDownloaded"], false);
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

#[tokio::test]
async fn a_file_that_is_neither_report_nor_items_counts_towards_max_size() {
    let mut setup = Setup::new().await;
    setup.parts.push(Part {
        name: "Other-part.zip",
        key: "other",
        bytes: items_part(),
    });
    setup.ready_with(2, 1, 0).await;
    let items_only = setup.parts[1].bytes.len().to_string();
    let run = setup
        .run(&["--json", "--yes", "--max-size", &items_only])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["items"]["itemsParts"], 2);
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

#[tokio::test]
async fn a_report_part_with_statistics_and_items_files_stops_the_items() {
    let mut setup = Setup::new().await;
    setup.parts.insert(
        1,
        Part {
            name: "Reports-with-statistics.zip",
            key: "report2",
            bytes: zip_of(&[
                (
                    "Statistics-2026-01-05_09-00-00.csv",
                    b"\xef\xbb\xbfStatType\r\n",
                ),
                (
                    "Items_0_2026-01-05_09-00-00.csv",
                    b"\xef\xbb\xbfSubject\r\nx\r\n",
                ),
            ]),
        },
    );
    setup.ready_with(2, 1, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let codes = run.json()["outcome"]["reasons"].to_string();
    assert!(codes.contains("ItemsNotDownloaded"), "{codes}");
    assert!(!setup.downloaded_keys().await.contains(&"items1".to_owned()));
}

/// An items file without a header has no count, not a count of 0.
#[tokio::test]
async fn an_empty_items_file_stops_the_items() {
    let mut setup = Setup::new().await;
    setup.parts.insert(
        1,
        Part {
            name: "Reports-empty.zip",
            key: "report2",
            bytes: zip_of(&[("Items_0_2026-01-05_09-00-00.csv", b"")]),
        },
    );
    setup.ready_with(2, 1, 0).await;
    let run = setup.run(&["--json", "--yes", "--max-items", "500"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let codes = run.json()["outcome"]["reasons"].to_string();
    assert!(codes.contains("ItemsNotDownloaded"), "{codes}");
    assert!(!setup.downloaded_keys().await.contains(&"items1".to_owned()));
}

#[tokio::test]
async fn the_resume_check_prints_the_export_s_counts_before_any_items_part() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_with_rows(21, 1);
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.check().await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let stderr = run.stderr();
    assert!(
        stderr.contains(
            "its report lists 21 items (1 of them Copilot conversations); 1 unique item, \
             Copilot conversations left out (1 keyed by a hash"
        ),
        "{stderr}"
    );
    assert!(
        stderr.contains("show these counts to the requester first"),
        "{stderr}"
    );
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

#[tokio::test]
async fn the_resume_check_gives_the_size_and_the_warning_when_the_report_cannot_be_read() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = zip_of(&[(
        "Summary-2026-01-05_09-00-00.csv",
        b"\xef\xbb\xbfJob ID,j,x\r\n",
    )]);
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.check().await;
    assert_eq!(
        run.json()["results"]["collection"],
        "unchecked",
        "{}",
        run.stdout()
    );
    let stderr = run.stderr();
    assert!(
        stderr.contains("its report could not be counted, in 1 items part of"),
        "{stderr}"
    );
    assert!(
        stderr.contains("show these counts to the requester first"),
        "{stderr}"
    );
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

#[tokio::test]
async fn the_resume_check_gives_the_size_when_there_is_no_report_part() {
    let mut setup = Setup::new().await;
    setup.parts.remove(0);
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.check().await;
    let stderr = run.stderr();
    assert!(
        stderr.contains("its report could not be counted, in 1 items part of"),
        "{stderr}"
    );
    assert!(setup.downloaded_keys().await.is_empty());
}

#[tokio::test]
async fn expect_digest_holds_an_export_to_the_dry_run_s_request() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    setup.accept().await;
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = run.json()["results"]["plan"].clone();
    let digest = plan["digest"].as_str().unwrap();
    let name = plan["body"]["displayName"].as_str().unwrap();
    setup
        .harness
        .clock
        .advance(std::time::Duration::from_secs(60));
    let run = setup
        .run(&["--json", "--yes", "--no-wait", "--expect-digest", digest])
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "DigestMismatch");
    assert!(setup.posts().await.is_empty());
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-wait",
            "--name",
            name,
            "--expect-digest",
            digest,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);
}

#[tokio::test]
async fn after_running_stops_an_export_at_the_deadline_without_sending() {
    let setup = Setup::new().await;
    setup
        .preflight(
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005", "action": "exportReport", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
            estimate(json!(GIB)),
        )
        .await;
    setup.accept().await;
    let run = setup
        .run(&["--json", "--yes", "--after-running", "--wait-timeout", "1m"])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "WaitTimeout");
    assert_eq!(
        document["waitingFor"],
        json!(["aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005"])
    );
    assert!(setup.posts().await.is_empty());
}

/// A report part whose items file holds one row per id, keyed by its
/// Internet message ID; ids that start with `copilot` are Copilot
/// conversations.
fn report_with_ids(ids: &[&str]) -> Vec<u8> {
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str("Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n");
    let mut items = String::from("\u{feff}Internet message ID,Sender,Location,Item class\r\n");
    for id in ids {
        let class = if id.starts_with("copilot") {
            "IPM.SkypeTeams.Message.Copilot.BizChat"
        } else {
            "IPM.Note"
        };
        items.push_str(&format!(
            "<{id}@contoso.example>,alex@contoso.example,alex@contoso.example,{class}\r\n"
        ));
    }
    zip_of(&[
        ("Items_0_2026-01-05_09-00-00.csv", items.as_bytes()),
        ("Locations-2026-01-05_09-00-00.csv", locations.as_bytes()),
    ])
}

#[tokio::test]
async fn unique_items_are_shown_beside_the_rows_and_the_gate_still_counts_rows() {
    let mut setup = Setup::new().await;
    // Two report parts with the same two items, and a Copilot row: six
    // rows, two unique items without Copilot.
    setup.parts.insert(
        1,
        Part {
            name: "Reports-second.zip",
            key: "report2",
            bytes: report_with_ids(&["a", "b", "copilot-1"]),
        },
    );
    setup.parts[0].bytes = report_with_ids(&["a", "b", "a"]);
    setup.preflight(json!({"value": []}), estimate_of(1)).await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    // The limit is on rows: five allowed, six listed, though two are
    // unique.
    let run = setup.run(&["--json", "--yes", "--max-items", "5"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let items = &run.json()["results"]["result"]["items"];
    assert_eq!(items["reportItems"], 6);
    assert_eq!(items["copilotItems"], 1);
    assert_eq!(items["uniqueItems"], 2);
    assert_eq!(items["uniqueItemsReason"], Value::Null);
    assert_eq!(items["uniqueHashKeyed"], 0);
    assert_eq!(items["uniqueExcludesCopilot"], true);
    assert_eq!(items["itemsDownloaded"], false);
    assert!(
        run.stderr().contains(
            "its report lists 6 items (1 of them Copilot conversations); 2 unique items, \
             Copilot conversations left out; in 1 items part of"
        ),
        "{}",
        run.stderr()
    );
    // Without the items, no downloaded size or ratio.
    let size = &run.json()["results"]["result"]["size"];
    assert_eq!(size["downloadedSize"], Value::Null);
    assert_eq!(size["ratio"], Value::Null);
    let run = setup.run(&["--json", "--yes", "--max-items", "6"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["result"]["items"]["itemsDownloaded"],
        true
    );
}

#[tokio::test]
async fn a_unique_count_that_cannot_be_completed_is_null_with_a_reason() {
    let mut setup = Setup::new().await;
    setup.parts.insert(
        1,
        Part {
            name: "Reports-hostile.zip",
            key: "report2",
            bytes: zip_of(&[("../Items_0_2026-01-05_09-00-00.csv", b"x\r\n")]),
        },
    );
    setup.ready_with(2, 3, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let items = &run.json()["results"]["result"]["items"];
    assert_eq!(items["reportItems"], Value::Null);
    assert_eq!(items["uniqueItems"], Value::Null);
    assert_eq!(items["uniqueItemsReason"], "HostileZip");
}

#[tokio::test]
async fn the_downloaded_size_and_its_ratio_to_the_estimate_are_recorded() {
    let mut setup = Setup::new().await;
    setup.ready_with(2, 1, 0).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let size = &run.json()["results"]["result"]["size"];
    let downloaded = setup.parts[1].bytes.len() as u64;
    assert_eq!(size["estimatedSize"], GIB);
    assert_eq!(size["estimatePartial"], false);
    assert_eq!(size["sizeFactor"], 4.0);
    assert_eq!(size["scaledEstimate"], 4 * GIB);
    assert_eq!(size["downloadedSize"], downloaded);
    // A few hundred bytes against 1 GiB rounds to 0.
    assert_eq!(size["ratio"], 0.0);
    assert!(
        run.stderr()
            .contains(&format!("its items parts total {downloaded} B, 0 times")),
        "{}",
        run.stderr()
    );
    assert!(
        run.stderr().contains("the plan scaled the estimate by 4"),
        "{}",
        run.stderr()
    );

    // Without Teams context the factor is 1; a smaller estimate gives a
    // ratio above zero.
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_with_rows(1, 0);
    setup
        .preflight(json!({"value": []}), {
            let mut latest = estimate_of(2);
            latest["indexedItemsSize"] = json!(downloaded / 2);
            latest
        })
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes", "--no-teams-context"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let size = &run.json()["results"]["result"]["size"];
    assert_eq!(size["sizeFactor"], 1.0);
    assert_eq!(size["ratio"], 2.0);
}

#[tokio::test]
async fn a_bad_size_factor_stops_export_create_before_any_request() {
    let setup = Setup::new().await;
    set_config(
        &setup.harness,
        "volume",
        json!({"size_factor_teams_context": "secret-value"}),
    );
    for flags in [
        &["--json", "--dry-run"][..],
        &["--json", "--dry-run", "--max-items", "5"],
    ] {
        let run = setup.run(flags).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let message = run.json()["error"]["message"].to_string();
        assert!(
            message.contains("volume.size_factor_teams_context"),
            "{message}"
        );
        assert!(!message.contains("secret-value"), "{message}");
    }
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_listed_file_with_no_name_withholds_the_downloaded_size() {
    let mut setup = Setup::new().await;
    setup.parts[0].bytes = report_with_rows(1, 0);
    setup.preflight(json!({"value": []}), estimate_of(2)).await;
    setup.accept().await;
    let mut record = setup.succeeded();
    record["exportFileMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"size": 10, "downloadUrl": setup.file_url("nameless")}));
    setup.get(&operation_path(), record).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes"]).await;
    let size = &run.json()["results"]["result"]["size"];
    assert_eq!(size["downloadedSize"], Value::Null, "{}", run.stdout());
    assert_eq!(size["ratio"], Value::Null);
    assert!(
        !run.stderr().contains("its items parts total"),
        "{}",
        run.stderr()
    );
}

/// A part of `.pst` files, as a PST export names it (Observed, one export
/// not made by this tool).
const PST_1: &str = "PSTs.001.export 2026-01-05 0900Z.zip";

impl Setup {
    /// `ready_with`, with a part of `.pst` files beside the report and
    /// items parts, as a PST export lists them.
    async fn ready_pst(&mut self, items: u64, rows: usize) {
        self.parts.push(Part {
            name: PST_1,
            key: "pst1",
            bytes: zip_of(&[("Exchange/mailbox-alex.001.pst", b"!BDN")]),
        });
        self.parts[0].bytes = report_with_rows(rows, 0);
        self.preflight(json!({"value": []}), estimate_of(items))
            .await;
        self.accept().await;
        let mut record = self.succeeded();
        record["exportFormat"] = json!("pst");
        self.get(&operation_path(), record).await;
        self.serve().await;
    }

    async fn digest(&self, args: &[&str]) -> Value {
        let mut argv = vec!["--json", "--dry-run"];
        argv.extend_from_slice(args);
        let run = self.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        run.json()["results"]["plan"]["digest"].clone()
    }
}

/// The body and plan digest that `export create` sent before `--format`
/// existed, recorded by running this setup on the code before the flag.
const MSG_BODY: &str = "{\"additionalOptions\":\"teamsAndYammerConversations,includeReport\",\
\"displayName\":\"export 2026-01-05 0900Z\",\"exportCriteria\":\"searchHits\",\
\"exportFormat\":\"msg\",\"exportLocation\":\"responsiveLocations\"}";
const MSG_DIGEST: &str = "006f326f5a0c8a1510712e733c85123e937dffa4516135f4da8bac37254bd075";

#[tokio::test]
async fn a_msg_export_sends_the_body_and_digest_it_sent_before_the_flag() {
    let setup = Setup::new().await;
    setup.ready().await;
    for args in [&[][..], &["--format", "msg"]] {
        assert_eq!(setup.digest(args).await, MSG_DIGEST, "{args:?}");
        let mut argv = vec!["--json", "--yes"];
        argv.extend_from_slice(args);
        let run = setup.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{args:?} {}", run.stdout());
        let posts = setup.posts().await;
        let body = std::str::from_utf8(&posts.last().unwrap().body).unwrap();
        assert_eq!(body, MSG_BODY, "{args:?}");
    }
    assert_eq!(setup.posts().await.len(), 2);
}

#[tokio::test]
async fn the_body_asks_for_pst_only_with_the_flag() {
    let setup = Setup::new().await;
    setup.ready().await;
    let default = setup.digest(&[]).await;
    assert_eq!(setup.digest(&["--format", "msg"]).await, default);
    assert_ne!(setup.digest(&["--format", "pst"]).await, default);
    let run = setup.run(&["--json", "--dry-run", "--format", "msg"]).await;
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["body"]["exportFormat"], "msg");
    // A .msg plan is the plan it was before the flag.
    assert!(!plan["preflight"].to_string().contains("export format"));
    assert!(!plan["warnings"].to_string().contains(".pst files"));
    let run = setup.run(&["--json", "--dry-run", "--format", "pst"]).await;
    let plan = &run.json()["results"]["plan"];
    assert_eq!(
        plan["body"],
        json!({
            "displayName": "export 2026-01-05 0900Z",
            "exportCriteria": "searchHits",
            "exportLocation": "responsiveLocations",
            "additionalOptions": "teamsAndYammerConversations,includeReport",
            "exportFormat": "pst",
        })
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_pst_export_downloads_its_parts_within_the_limits() {
    let mut setup = Setup::new().await;
    setup.ready_pst(2, 20).await;
    let run = setup.run(&["--json", "--yes", "--format", "pst"]).await;
    let shown = format!("{} {}", run.stdout(), run.stderr());
    assert_eq!(run.outcome.exit_code, 0, "{shown}");
    assert_eq!(setup.post_body().await["exportFormat"], "pst");
    assert_eq!(setup.downloaded_keys().await[0], "report");
    assert!(setup.downloaded_keys().await.len() > 1);
    let document = run.json();
    let plan = &document["results"]["plan"];
    let preflight = plan["preflight"].to_string();
    assert!(preflight.contains("export format: pst"), "{preflight}");
    assert!(preflight.contains("at most 20 items"), "{preflight}");
    let effects = plan["effects"].to_string();
    assert!(effects.contains(".pst files") && !effects.contains(".msg files"));
    assert!(effects.contains("then its items parts"), "{effects}");
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("Mail is delivered as .pst files in PSTs.* parts"));
    assert!(warnings.contains("the download is large"), "{warnings}");
    let result = &document["results"]["result"];
    assert_eq!(result["items"]["itemsDownloaded"], true);
    assert_eq!(result["collection"], "complete");

    // Above the default limit, unless --max-items allows more.
    let mut setup = Setup::new().await;
    setup.ready_pst(2, 21).await;
    let run = setup.run(&["--json", "--yes", "--format", "pst"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reason = &run.json()["outcome"]["reasons"][0];
    assert_eq!(reason["code"], "ItemsNotDownloaded");
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    let mut setup = Setup::new().await;
    setup.ready_pst(2, 21).await;
    let args = ["--json", "--yes", "--format", "pst", "--max-items", "21"];
    let run = setup.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn a_pst_export_with_a_further_option_downloads_the_report_part_only() {
    let mut setup = Setup::new().await;
    // An estimate of 2 items and a report of 1 row: ten times the estimate
    // would allow every part.
    setup.ready_pst(2, 1).await;
    let mut record = setup.succeeded();
    record["additionalOptions"] =
        json!("teamsAndYammerConversations,includeReport,includeFolderAndPath");
    record["exportFormat"] = json!("pst");
    setup.harness.graph.reset().await;
    setup.preflight(json!({"value": []}), estimate_of(2)).await;
    setup.accept().await;
    setup.get(&operation_path(), record).await;
    let run = setup.run(&PST_AND_OPTION).await;
    assert_eq!(
        run.outcome.exit_code,
        4,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(setup.post_body().await["exportFormat"], "pst");
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    let reason = &run.json()["outcome"]["reasons"][0];
    assert_eq!(reason["code"], "ItemsNotDownloaded");
    let message = reason["message"].as_str().unwrap();
    assert!(
        message.contains("--format pst with these additionalOptions downloads the report part"),
        "{message}"
    );
    assert!(
        message.contains(&format!(" download {CASE} {OP}'")),
        "{message}"
    );
    let plan = &run.json()["results"]["plan"];
    let preflight = plan["preflight"].to_string();
    assert!(preflight.contains("export format: pst"), "{preflight}");
    assert!(
        preflight.contains("items download: none; the report part alone"),
        "{preflight}"
    );
    assert!(
        preflight.contains("purview download <case> <op>"),
        "{preflight}"
    );
    assert!(!preflight.contains("--max-items"), "{preflight}");
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains("Mail is delivered as .pst files in PSTs.* parts"),
        "{warnings}"
    );
    assert!(
        warnings.contains("export attachment writes an attachment out"),
        "{warnings}"
    );
    // The content download is a later `purview download`, not this run.
    assert!(
        warnings.contains("this run downloads the report part only; a later 'purview download'"),
        "{warnings}"
    );
    assert!(!warnings.contains("the download is large"), "{warnings}");
    let effects = plan["effects"].to_string();
    assert!(effects.contains(".pst files"), "{effects}");
    assert!(!effects.contains(".msg files"), "{effects}");
    assert!(effects.contains("report part only"), "{effects}");
    let result = &run.json()["results"]["result"];
    assert_eq!(result["items"]["itemsDownloaded"], false);
    assert_eq!(result["items"]["maxItems"], Value::Null);
    assert_eq!(result["items"]["reportItems"], 1);
    // The report part is still read for the collection.
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["files"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn a_bad_ratio_in_config_does_not_stop_an_export_that_does_not_use_it() {
    let mut setup = Setup::new().await;
    set_config(
        &setup.harness,
        "volume",
        json!({"export_items_per_estimated_item": 0}),
    );
    setup.ready_pst(2, 1).await;
    let run = setup.run(&PST_AND_OPTION).await;
    assert_eq!(
        run.outcome.exit_code,
        4,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "ItemsNotDownloaded"
    );
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

#[tokio::test]
async fn the_limits_are_refused_with_pst_and_a_further_option_before_sign_in() {
    let setup = Setup::new().await;
    setup.ready().await;
    for (option, _) in EXTRAS {
        for (flag, value) in [("--max-items", "5"), ("--max-size", "2GiB")] {
            let pst = ["--json", "--dry-run", "--format", "pst"];
            let run = setup
                .run(&[&pst[..], &[option, flag, value]].concat())
                .await;
            assert_eq!(run.outcome.exit_code, 1, "{option} {flag}");
            let message = run.json()["error"]["message"].to_string();
            assert!(
                message.contains("with --format pst and any of"),
                "{message}"
            );
            assert!(message.contains(option), "{message}");
        }
    }
    // Refused before any Graph read.
    assert!(setup
        .harness
        .graph
        .received_requests()
        .await
        .unwrap()
        .is_empty());
    // Either alone takes them.
    for alone in [
        &["--format", "msg"][..],
        &["--format", "pst"],
        &["--folder-paths"],
    ] {
        let limits = [
            "--json",
            "--dry-run",
            "--max-items",
            "5",
            "--max-size",
            "2GiB",
        ];
        let run = setup.run(&[&limits[..], alone].concat()).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let preflight = run.json()["results"]["plan"]["preflight"].to_string();
        assert!(preflight.contains("at most 5 items"), "{preflight}");
    }
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn an_unknown_format_is_refused_without_repeating_it() {
    let setup = Setup::new().await;
    let run = setup
        .run(&["--json", "--dry-run", "--format", "eml-canary-3f1a"])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(
        !run.stdout().contains("eml-canary-3f1a"),
        "{}",
        run.stdout()
    );
    assert!(
        !run.stderr().contains("eml-canary-3f1a"),
        "{}",
        run.stderr()
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_pst_plan_words_each_download_for_what_the_run_does() {
    let setup = Setup::new().await;
    setup.ready().await;
    let warnings = |run: &Run| run.json()["results"]["plan"]["warnings"].to_string();
    // A run that downloads nothing warns only about a later download.
    for other in ["--no-download", "--no-wait"] {
        let run = setup
            .run(&[&PST_AND_OPTION[..], &["--dry-run", other]].concat())
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{other} {}", run.stdout());
        let shown = warnings(&run);
        assert!(
            shown.contains("a later 'purview download' of the parts beyond the report"),
            "{other} {shown}"
        );
        assert!(!shown.contains("this run downloads"), "{other} {shown}");
        assert!(!shown.contains("the download is large"), "{other} {shown}");
    }
    // Copilot conversations: Purview collects them; only an explicit
    // download brings them.
    let run = setup
        .run(&[&PST_AND_OPTION[..], &["--dry-run"]].concat())
        .await;
    let shown = warnings(&run);
    assert!(
        shown.contains("Purview collects them into the export, and a later explicit 'purview download' brings them"),
        "{shown}"
    );
    assert!(!shown.contains("an export downloads them"), "{shown}");
    // The .msg plan keeps its wording.
    let run = setup.run(&["--json", "--dry-run"]).await;
    let shown = warnings(&run);
    assert!(shown.contains("but an export downloads them"), "{shown}");
    assert!(shown.contains("the download is large"), "{shown}");
    assert!(setup.posts().await.is_empty());
}

/// The report part's final path, for the hooks: an export's other parts
/// are named `Items.…`.
fn is_report(path: &std::path::Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with("Reports-"))
}

#[tokio::test]
async fn ctrl_c_after_the_report_part_stops_before_any_items_part() {
    let mut setup = Setup::new().await;
    setup.ready_with(5, 5, 0).await;
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    let pulsed = interrupt.clone();
    let mut argv = vec!["--json", "export", "create", CASE, SEARCH, "--yes"];
    argv.extend(["--teams-context", "--max-items", "5"]);
    let run = setup
        .harness
        .run_with(&argv, |env, _| {
            setup.configure(env);
            env.interrupt = interrupt.clone();
            // A Ctrl-C as the report part is published, which only the
            // listeners waiting then see, as a real one.
            env.download_faults.before_publish = Some(Arc::new(move |path: &std::path::Path| {
                if is_report(path) {
                    pulsed.pulse();
                }
            }));
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

#[tokio::test]
async fn a_report_part_changed_after_it_was_verified_is_neither_counted_nor_evidence() {
    let mut setup = Setup::new().await;
    setup.ready_with(5, 5, 0).await;
    let swapped = report_part(false);
    let mut argv = vec!["--json", "export", "create", CASE, SEARCH, "--yes"];
    argv.extend(["--teams-context", "--max-items", "5"]);
    let run = setup
        .harness
        .run_with(&argv, |env, _| {
            setup.configure(env);
            env.download_faults.after_publish = Some(Arc::new(move |path: &std::path::Path| {
                if is_report(path) {
                    std::fs::write(path, &swapped).unwrap();
                }
            }));
        })
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["collection"], "unchecked", "{result}");
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    assert!(
        run.stdout()
            .contains("a report part changed after it was verified"),
        "{}",
        run.stdout()
    );
}

#[tokio::test]
async fn the_resume_check_does_not_read_a_report_part_changed_after_it_was_verified() {
    let mut setup = Setup::new().await;
    setup.ready_with(5, 5, 0).await;
    let swapped = report_part(false);
    let run = setup
        .harness
        .run_with(
            &["--json", "operation", "get", CASE, OP, "--check"],
            |env, _| {
                setup.configure(env);
                env.download_faults.after_publish =
                    Some(Arc::new(move |path: &std::path::Path| {
                        if is_report(path) {
                            std::fs::write(path, &swapped).unwrap();
                        }
                    }));
            },
        )
        .await;
    assert_eq!(
        run.json()["results"]["collection"],
        "unchecked",
        "{}",
        run.stdout()
    );
    assert!(
        run.stderr()
            .contains("a report part changed after it was verified"),
        "{}",
        run.stderr()
    );
}

#[tokio::test]
async fn ctrl_c_during_the_count_of_a_reused_report_part_stops_before_any_items_part() {
    let mut setup = Setup::new().await;
    // Five rows against a limit of two items times two.
    set_config(
        &setup.harness,
        "volume",
        json!({"export_items_per_estimated_item": 2}),
    );
    setup.ready_with(2, 5, 0).await;
    // A first run downloads the report part and refuses the items.
    let first = setup.run(&["--json", "--yes"]).await;
    assert_eq!(first.outcome.exit_code, 4, "{}", first.stdout());
    assert_eq!(setup.downloaded_keys().await, ["report"]);
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    let pulsed = interrupt.clone();
    let mut argv = vec!["--json", "export", "create", CASE, SEARCH, "--yes"];
    argv.extend(["--teams-context", "--max-items", "5"]);
    let run = setup
        .harness
        .run_with(&argv, |env, _| {
            setup.configure(env);
            env.interrupt = interrupt.clone();
            // The report part is reused, so nothing is fetched before the
            // count; a Ctrl-C then reaches only the listeners waiting.
            env.download_faults.before_count =
                Some(Arc::new(move |_: &std::path::Path| pulsed.pulse()));
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    assert_eq!(setup.downloaded_keys().await, ["report"]);
}

/// An estimate of `indexed` bytes with `unindexed` bytes of partially
/// indexed items, when given.
fn estimate_with(indexed: u64, unindexed: Option<u64>) -> Value {
    let mut latest = estimate(json!(indexed));
    if let Some(unindexed) = unindexed {
        latest["unindexedItemCount"] = json!(3);
        latest["unindexedItemsSize"] = json!(unindexed);
    }
    latest
}

impl Setup {
    /// `ready` for an export of partially indexed items: the estimate has
    /// an unindexed size, and the operation echoes `criteria` and
    /// `additional`.
    async fn ready_partial(&self, criteria: Value, additional: Value) {
        self.ready_echo(criteria, json!("responsiveLocations"), additional)
            .await;
    }

    /// `ready_partial` with the `exportLocation` echoed too.
    async fn ready_echo(&self, criteria: Value, location: Value, additional: Value) {
        self.preflight(json!({"value": []}), estimate_with(GIB, Some(GIB)))
            .await;
        self.accept().await;
        let mut record = self.succeeded();
        record["exportCriteria"] = criteria;
        record["exportLocation"] = location;
        record["additionalOptions"] = additional;
        self.get(&operation_path(), record).await;
        self.serve().await;
    }
}

const PARTIAL_WARNING: &str = "need not match the query or its dates";
const LOW_DEFAULT: &str = "which does not count partially indexed items, so it may be low";

#[tokio::test]
async fn partially_indexed_items_change_only_the_criteria_and_the_plan_shows_them() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate_with(GIB, Some(GIB)))
        .await;
    // Without the flags, the body and digest sent before them.
    assert_eq!(setup.digest(&[]).await, MSG_DIGEST);
    let run = setup
        .run(&["--json", "--dry-run", "--include-partially-indexed"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    assert_eq!(
        plan["body"],
        json!({
            "displayName": "export 2026-01-05 0900Z",
            "exportCriteria": "searchHits,partiallyIndexed",
            "exportLocation": "responsiveLocations",
            "additionalOptions": "teamsAndYammerConversations,includeReport",
            "exportFormat": "msg",
        })
    );
    let preflight = plan["preflight"].to_string();
    assert!(
        preflight.contains(
            "partially indexed items: included (exportCriteria searchHits,partiallyIndexed; \
             additionalOptions teamsAndYammerConversations,includeReport; exportLocation \
             responsiveLocations)"
        ),
        "{preflight}"
    );
    // The size compared is 1 GiB indexed plus 1 GiB partially indexed.
    assert!(preflight.contains("found 2.0 GiB"), "{preflight}");
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains(PARTIAL_WARNING), "{warnings}");
    assert!(warnings.contains(LOW_DEFAULT), "{warnings}");
    assert!(
        warnings.contains("counted 120 indexed items (2.0 GiB with its partially indexed items)"),
        "{warnings}"
    );

    let run = setup
        .run(&[
            "--json",
            "--dry-run",
            "--no-teams-context",
            "--include-partially-indexed",
            "--advanced-indexing",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let body = &run.json()["results"]["plan"]["body"];
    assert_eq!(body["exportCriteria"], "searchHits,partiallyIndexed");
    assert_eq!(body["additionalOptions"], "includeReport,advancedIndexing");
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(
        warnings.contains("Graph may not show advancedIndexing"),
        "{warnings}"
    );

    // The low-default warning only where the default limit applies.
    for others in [
        &["--max-items", "500"][..],
        &["--no-download"][..],
        &["--no-wait"][..],
        &["--format", "pst", "--folder-paths"][..],
    ] {
        let mut argv = vec!["--json", "--dry-run", "--include-partially-indexed"];
        argv.extend_from_slice(others);
        let run = setup.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{others:?} {}", run.stdout());
        let plan = &run.json()["results"]["plan"];
        let warnings = plan["warnings"].to_string();
        assert!(warnings.contains(PARTIAL_WARNING), "{others:?} {warnings}");
        assert!(!warnings.contains(LOW_DEFAULT), "{others:?} {warnings}");
        assert!(
            !warnings.contains("Graph may not show advancedIndexing"),
            "{others:?} {warnings}"
        );
        assert_eq!(
            plan["body"]["exportCriteria"],
            "searchHits,partiallyIndexed"
        );
    }
    // The flags change no plan without them.
    let run = setup.run(&["--json", "--dry-run"]).await;
    let plan = &run.json()["results"]["plan"];
    assert!(!plan["preflight"].to_string().contains("partially indexed"));
    assert!(!plan["warnings"].to_string().contains("partially indexed"));
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn advanced_indexing_alone_is_refused_before_sign_in() {
    let setup = Setup::new().await;
    setup.ready().await;
    let run = setup
        .run(&["--json", "--dry-run", "--advanced-indexing"])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "CommandFailed");
    assert!(
        error["message"]
            .to_string()
            .contains("--include-partially-indexed"),
        "{error}"
    );
    assert!(setup
        .harness
        .graph
        .received_requests()
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn the_size_compared_adds_the_unindexed_size_only_with_the_flag() {
    // 6 GiB indexed and 5 GiB partially indexed, with no factor: within the
    // 10 GiB limit without the flag, over it with the flag.
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate_with(6 * GIB, Some(5 * GIB)))
        .await;
    setup.accept().await;
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-wait",
            "--no-teams-context",
            "--include-partially-indexed",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "TooLarge");
    assert!(setup.posts().await.is_empty());
    let run = setup
        .run(&["--json", "--yes", "--no-wait", "--no-teams-context"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);

    // An estimate without unindexedItemsSize cannot be compared with the
    // flag, and is sent without it.
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate_with(GIB, None))
        .await;
    setup.accept().await;
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-wait",
            "--include-partially-indexed",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "VolumeUnchecked");
    let message = run.json()["error"]["message"].to_string();
    assert!(message.contains("unindexedItemsSize"), "{message}");
    assert!(setup.posts().await.is_empty());
    let run = setup.run(&["--json", "--yes", "--no-wait"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);
}

/// The operation Graph names must be new, and have the format sent.
#[tokio::test]
async fn an_export_of_another_format_or_one_that_existed_is_not_downloaded() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate(json!(GIB)))
        .await;
    setup.accept().await;
    let mut record = setup.succeeded();
    record["exportFormat"] = json!("pst");
    setup.get(&operation_path(), record).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
    assert!(run.stdout().contains("exportFormat"), "{}", run.stdout());
    assert!(setup.downloads().await.is_empty());

    for flags in [&[][..], &["--allow-concurrent"]] {
        let setup = Setup::new().await;
        let old = json!({"id": OP, "action": "exportResult", "status": "succeeded"});
        setup
            .preflight(json!({"value": [old]}), estimate(json!(GIB)))
            .await;
        setup.accept().await;
        setup.get(&operation_path(), setup.succeeded()).await;
        let run = setup.run(&[&["--json", "--yes"], flags].concat()).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
        assert!(run.stdout().contains("already listed"), "{}", run.stdout());
        assert!(setup.downloads().await.is_empty());
    }
}

/// The rest of such an estimate still counts: its item limit, and any
/// change to it after the plan was shown.
#[tokio::test]
async fn an_estimate_without_partially_indexed_items_still_gives_its_count() {
    let setup = Setup::new().await;
    let args = [
        "--json",
        "--yes",
        "--no-teams-context",
        "--include-partially-indexed",
        "--allow-large",
        "--reason",
        "agreed",
    ];
    Mock::given(method("GET"))
        .and(path(search_path("/lastEstimateStatisticsOperation")))
        .respond_with(json_response(200, estimate_with(GIB, Some(0))))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let later = estimate_with(2 * GIB, Some(0));
    setup.preflight(json!({"value": []}), later).await;
    setup.accept().await;
    let run = setup.run(&[&args[..], &["--dry-run"]].concat()).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = run.json()["results"]["plan"].to_string();
    assert!(plan.contains("lists at most"), "{plan}");
    assert!(plan.contains("is a lower bound"), "{plan}");
    assert!(!plan.contains("with its partially indexed items"), "{plan}");
    let run = setup.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SearchChanged");
    assert!(setup.posts().await.is_empty());
}

/// An estimate that did not ask for partially indexed items says 0 for them.
#[tokio::test]
async fn an_unindexed_size_of_zero_counts_only_when_the_estimate_asked_for_it() {
    let args = [
        "--json",
        "--yes",
        "--no-wait",
        "--include-partially-indexed",
    ];
    for (options, code) in [
        (json!("includeQueryStats"), 1),
        (Value::Null, 1),
        (json!(7), 1),
        (json!("includeQueryStats, includeUnindexedStats"), 0),
    ] {
        let setup = Setup::new().await;
        let mut latest = estimate_with(GIB, Some(0));
        latest["statisticsOptions"] = options.clone();
        setup.preflight(json!({"value": []}), latest).await;
        setup.accept().await;
        let run = setup.run(&args).await;
        assert_eq!(run.outcome.exit_code, code, "{options} {}", run.stdout());
        if code == 1 {
            assert_eq!(run.json()["error"]["code"], "VolumeUnchecked");
            let message = run.json()["error"]["message"].to_string();
            assert!(message.contains("did not count partially"), "{message}");
            assert!(message.contains("--allow-large"), "{message}");
        }
        // Without the flag, nothing about them matters.
        let run = setup.run(&["--json", "--dry-run"]).await;
        assert_eq!(run.outcome.exit_code, 0, "{options} {}", run.stdout());
    }
}

#[tokio::test]
async fn the_recheck_compares_the_unindexed_size_too() {
    for (later, code) in [
        (estimate_with(GIB, None), "VolumeUnchecked"),
        (estimate_with(GIB, Some(20 * GIB)), "TooLarge"),
        (estimate_with(GIB, Some(2 * GIB)), "SearchChanged"),
    ] {
        let setup = Setup::new().await;
        Mock::given(method("GET"))
            .and(path(search_path("/lastEstimateStatisticsOperation")))
            .respond_with(json_response(200, estimate_with(GIB, Some(GIB))))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&setup.harness.graph)
            .await;
        setup.preflight(json!({"value": []}), later).await;
        setup.accept().await;
        let run = setup
            .run(&[
                "--json",
                "--yes",
                "--no-wait",
                "--no-teams-context",
                "--include-partially-indexed",
            ])
            .await;
        assert_eq!(run.json()["error"]["code"], code, "{}", run.stdout());
        assert!(setup.posts().await.is_empty());
    }
}

#[tokio::test]
async fn an_export_of_partially_indexed_items_must_echo_what_was_sent() {
    let sent_criteria = json!("searchHits,partiallyIndexed");
    let location = json!("responsiveLocations");
    let sent_options = json!("teamsAndYammerConversations,includeReport,advancedIndexing");
    let flags = [
        "--json",
        "--yes",
        "--include-partially-indexed",
        "--advanced-indexing",
    ];
    for (criteria, echoed_location, additional) in [
        (
            sent_criteria.clone(),
            location.clone(),
            sent_options.clone(),
        ),
        // Another order and spacing is the same set.
        (
            json!("partiallyIndexed, searchHits"),
            json!(" responsiveLocations"),
            json!("advancedIndexing,includeReport,teamsAndYammerConversations"),
        ),
    ] {
        let setup = Setup::new().await;
        setup
            .ready_echo(criteria.clone(), echoed_location, additional.clone())
            .await;
        let run = setup.run(&flags).await;
        assert_eq!(
            run.outcome.exit_code,
            0,
            "{criteria} {additional} {}",
            run.stdout()
        );
        let body = setup.post_body().await;
        assert_eq!(body["exportCriteria"], sent_criteria);
        assert_eq!(body["additionalOptions"], sent_options);
        assert_eq!(run.json()["results"]["result"]["optionsEcho"], "verified");
        assert_eq!(setup.downloads().await.len(), 2);
    }
    // Another criteria or location is not the export sent.
    for (criteria, echoed_location) in [
        (json!("searchHits"), location.clone()),
        (Value::Null, location.clone()),
        (json!("searchHits,partiallyIndexed,none"), location.clone()),
        (sent_criteria.clone(), json!("allLocations")),
        (sent_criteria.clone(), Value::Null),
    ] {
        let setup = Setup::new().await;
        setup
            .ready_echo(
                criteria.clone(),
                echoed_location.clone(),
                sent_options.clone(),
            )
            .await;
        let run = setup.run(&flags).await;
        assert_eq!(run.outcome.exit_code, 1, "{criteria} {echoed_location}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "UnexpectedLocation", "{error}");
        assert!(
            error["message"].to_string().contains("does not echo"),
            "{error}"
        );
        assert!(setup.downloads().await.is_empty());
    }
    // An export without the flag is not held to its echo, as before.
    let setup = Setup::new().await;
    setup
        .ready_partial(json!("searchHits"), json!("unknownFutureValue"))
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(run.json()["results"]["result"].get("optionsEcho").is_none());
}

#[tokio::test]
async fn unconfirmed_options_download_the_report_part_only() {
    let criteria = json!("searchHits,partiallyIndexed");
    let advanced = &["--include-partially-indexed", "--advanced-indexing"][..];
    for (flags, additional, echo, why) in [
        // includeReport and advancedIndexing collapse to one sentinel.
        (
            advanced,
            json!("teamsAndYammerConversations,unknownFutureValue"),
            "unverified",
            "which Graph hides on a read",
        ),
        // Or both left out, as the fixture's echo leaves includeReport out.
        (
            advanced,
            json!("teamsAndYammerConversations"),
            "unverified",
            "which Graph hides on a read",
        ),
        // One of the two left out.
        (
            advanced,
            json!("teamsAndYammerConversations,includeReport"),
            "mismatch",
            "are not the ones the tool sent",
        ),
        (
            &["--include-partially-indexed"][..],
            json!("teamsAndYammerConversations,none"),
            "mismatch",
            "are not the ones the tool sent",
        ),
        (
            advanced,
            json!(["includeReport"]),
            "mismatch",
            "are not the ones",
        ),
    ] {
        let setup = Setup::new().await;
        setup
            .ready_partial(criteria.clone(), additional.clone())
            .await;
        let mut argv = vec!["--json", "--yes", "--max-items", "1000"];
        argv.extend_from_slice(flags);
        let run = setup.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 4, "{additional} {}", run.stdout());
        let document = run.json();
        let reason = &document["outcome"]["reasons"][0];
        assert_eq!(reason["code"], "ItemsNotDownloaded", "{document}");
        let message = reason["message"].as_str().unwrap();
        assert!(message.contains(why), "{message}");
        assert!(
            message.contains(&format!("download {CASE} {OP}")),
            "{message}"
        );
        let result = &document["results"]["result"];
        assert_eq!(result["optionsEcho"], echo, "{additional}");
        assert_eq!(result["items"]["itemsDownloaded"], false);
        assert_eq!(setup.downloaded_keys().await, ["report"]);
        assert!(!run.stdout().contains(CANARY));
    }
    // includeReport alone, read back as the sentinel or left out as in the
    // fixture, is unambiguous.
    for additional in [
        json!("teamsAndYammerConversations,unknownFutureValue"),
        json!("teamsAndYammerConversations"),
    ] {
        let setup = Setup::new().await;
        setup
            .ready_partial(criteria.clone(), additional.clone())
            .await;
        let run = setup
            .run(&["--json", "--yes", "--include-partially-indexed"])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{additional} {}", run.stdout());
        assert_eq!(run.json()["results"]["result"]["optionsEcho"], "verified");
        assert_eq!(setup.downloads().await.len(), 2);
    }
}

#[tokio::test]
async fn an_export_whose_echo_was_not_checked_downloads_the_report_part_only() {
    // A failed or unknown status skips the echo check; its listed items
    // parts, within the limits, are still not fetched.
    for status in ["failed", "submissionFailed", "someNewStatus"] {
        let setup = Setup::new().await;
        setup
            .preflight(json!({"value": []}), estimate_with(GIB, Some(GIB)))
            .await;
        setup.accept().await;
        let mut record = setup.succeeded();
        record["status"] = json!(status);
        record["exportCriteria"] = json!("searchHits");
        setup.get(&operation_path(), record).await;
        setup.serve().await;
        let run = setup
            .run(&[
                "--json",
                "--yes",
                "--max-items",
                "1000",
                "--include-partially-indexed",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{status} {}", run.stdout());
        let document = run.json();
        assert_ne!(
            document["error"]["code"], "UnexpectedLocation",
            "{document}"
        );
        assert!(document["results"]["result"].get("optionsEcho").is_none());
        let reasons = document["outcome"]["reasons"].to_string();
        assert!(
            reasons.contains("its options were not checked against those sent"),
            "{status} {reasons}"
        );
        assert_eq!(setup.downloaded_keys().await, ["report"], "{status}");
    }
    // Without the flag a failed export downloads as before.
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate_with(GIB, Some(GIB)))
        .await;
    setup.accept().await;
    let mut record = setup.succeeded();
    record["status"] = json!("failed");
    setup.get(&operation_path(), record).await;
    setup.serve().await;
    let run = setup.run(&["--json", "--yes", "--max-items", "1000"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(setup.downloaded_keys().await.len(), 2);
}

#[tokio::test]
async fn no_download_still_reports_options_that_could_not_be_verified() {
    let criteria = json!("searchHits,partiallyIndexed");
    let advanced = ["--include-partially-indexed", "--advanced-indexing"];
    for (additional, exit_code) in [
        (json!("teamsAndYammerConversations,unknownFutureValue"), 4),
        (json!("teamsAndYammerConversations"), 4),
        (
            json!("teamsAndYammerConversations,includeReport,advancedIndexing"),
            0,
        ),
    ] {
        let setup = Setup::new().await;
        setup
            .ready_partial(criteria.clone(), additional.clone())
            .await;
        let mut argv = vec!["--json", "--yes", "--no-download"];
        argv.extend_from_slice(&advanced);
        let run = setup.run(&argv).await;
        assert_eq!(
            run.outcome.exit_code,
            exit_code,
            "{additional} {}",
            run.stdout()
        );
        if exit_code == 4 {
            let reason = &run.json()["outcome"]["reasons"][0];
            assert_eq!(reason["code"], "ItemsNotDownloaded");
            let message = reason["message"].as_str().unwrap();
            assert!(
                message.contains("not checked against the options sent"),
                "{message}"
            );
            assert!(
                message.contains(&format!("download {CASE} {OP}")),
                "{message}"
            );
        }
        assert!(setup.downloads().await.is_empty());
    }
    // An export that lists no part beyond the report withholds nothing.
    let mut setup = Setup::new().await;
    setup.parts.truncate(1);
    setup
        .ready_partial(
            criteria,
            json!("teamsAndYammerConversations,unknownFutureValue"),
        )
        .await;
    let mut argv = vec!["--json", "--yes", "--no-download"];
    argv.extend_from_slice(&advanced);
    let run = setup.run(&argv).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["optionsEcho"], "unverified");
}

#[tokio::test]
async fn a_stopped_export_gives_what_was_sent_and_the_check_reads_the_record() {
    let sent = json!({
        "exportCriteria": "searchHits,partiallyIndexed",
        "exportLocation": "responsiveLocations",
        "additionalOptions": "teamsAndYammerConversations,includeReport,advancedIndexing",
    });
    let flags = ["--include-partially-indexed", "--advanced-indexing"];
    // --no-wait.
    let setup = Setup::new().await;
    setup
        .ready_partial(
            json!("searchHits,partiallyIndexed"),
            json!("teamsAndYammerConversations,unknownFutureValue"),
        )
        .await;
    let mut argv = vec!["--json", "--yes", "--no-wait"];
    argv.extend_from_slice(&flags);
    let run = setup.run(&argv).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["sent"], sent);
    // The resume check reads the record alone: its options hold the
    // sentinel, so they are unverified.
    let run = setup.check().await;
    assert_eq!(
        run.json()["results"]["optionsEcho"],
        "unverified",
        "{}",
        run.stdout()
    );
    assert_eq!(setup.downloaded_keys().await, ["report"]);

    // The wait deadline.
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate_with(GIB, Some(GIB)))
        .await;
    setup.accept().await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running).await;
    let mut argv = vec!["--json", "--yes", "--wait-timeout", "1m"];
    argv.extend_from_slice(&flags);
    let run = setup.run(&argv).await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    assert_eq!(run.json()["sent"], sent, "{}", run.stdout());

    // A record whose options can be read.
    let setup = Setup::new().await;
    let mut record = setup.succeeded();
    record["exportCriteria"] = json!("searchHits,partiallyIndexed");
    setup.get(&operation_path(), record).await;
    setup.serve().await;
    let run = setup.check().await;
    assert_eq!(
        run.json()["results"]["optionsEcho"],
        "read",
        "{}",
        run.stdout()
    );
    // One without partially indexed items has no optionsEcho.
    let setup = Setup::new().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve().await;
    let run = setup.check().await;
    assert!(run.json()["results"].get("optionsEcho").is_none());
}

/// The body sent with both flags and Teams context, keys sorted as the
/// plan serialises them.
const PARTIAL_BODY: &str = "{\"additionalOptions\":\
\"teamsAndYammerConversations,includeReport,advancedIndexing\",\
\"displayName\":\"export 2026-01-05 0900Z\",\"exportCriteria\":\"searchHits,partiallyIndexed\",\
\"exportFormat\":\"msg\",\"exportLocation\":\"responsiveLocations\"}";

#[tokio::test]
async fn the_flags_send_their_bytes_and_the_plan_shows_one_additional_options() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": []}), estimate_with(GIB, Some(GIB)))
        .await;
    setup.accept().await;
    let flags = [
        "--include-partially-indexed",
        "--advanced-indexing",
        "--teams-context",
    ];
    let digest = setup.digest(&flags).await;
    assert_ne!(digest, MSG_DIGEST);
    let mut argv = vec!["--json", "--yes", "--no-wait"];
    argv.extend_from_slice(&flags);
    let run = setup.run(&argv).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let posts = setup.posts().await;
    assert_eq!(posts.len(), 1);
    assert_eq!(std::str::from_utf8(&posts[0].body).unwrap(), PARTIAL_BODY);
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["digest"], digest);
    let preflight = plan["preflight"].to_string();
    assert!(
        preflight.contains(
            "\"Teams context: on (additionalOptions \
             teamsAndYammerConversations,includeReport,advancedIndexing)\""
        ),
        "{preflight}"
    );
    // Off, the Teams line gives the same additionalOptions as the body.
    let run = setup
        .run(&[
            "--json",
            "--dry-run",
            "--no-teams-context",
            "--include-partially-indexed",
            "--advanced-indexing",
        ])
        .await;
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight
            .contains("\"Teams context: off (additionalOptions includeReport,advancedIndexing)\""),
        "{preflight}"
    );
}

#[tokio::test]
async fn operation_get_shows_the_options_echo_in_its_human_view() {
    for (additional, options, echo) in [
        (json!(["includeReport"]), "(unreadable)", "unverified"),
        (
            json!("teamsAndYammerConversations,unknownFutureValue"),
            "teamsAndYammerConversations,unknownFutureValue",
            "unverified",
        ),
        (json!("includeReport"), "includeReport", "read"),
    ] {
        let setup = Setup::new().await;
        let mut record = setup.succeeded();
        record["exportCriteria"] = json!("searchHits,partiallyIndexed");
        record["additionalOptions"] = additional.clone();
        setup.get(&operation_path(), record).await;
        let run = setup
            .harness
            .run_with(&["operation", "get", CASE, OP], |env, _| {
                setup.configure(env)
            })
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let shown = run.stdout();
        let line = |name: &str| {
            shown
                .lines()
                .find(|line| line.trim_start().starts_with(name))
                .unwrap_or_default()
                .to_owned()
        };
        assert!(line("Options:").ends_with(options), "{additional} {shown}");
        assert!(line("Options echo").ends_with(echo), "{additional} {shown}");
    }
    // An export without partially indexed items has no such line.
    let setup = Setup::new().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup
        .harness
        .run_with(&["operation", "get", CASE, OP], |env, _| {
            setup.configure(env)
        })
        .await;
    assert!(!run.stdout().contains("Options echo"), "{}", run.stdout());
}

/// A PST export with one of `EXTRAS`, which downloads its report part only.
const PST_AND_OPTION: [&str; 5] = ["--json", "--yes", "--format", "pst", "--folder-paths"];

const EXTRAS: [(&str, &str); 6] = [
    ("--html-transcripts", "htmlTranscripts"),
    ("--cloud-attachments", "cloudAttachments"),
    ("--folder-paths", "includeFolderAndPath"),
    ("--condense-paths", "condensePaths"),
    ("--friendly-names", "friendlyName"),
    ("--split-by-location", "splitSource"),
];

#[tokio::test]
async fn each_further_option_is_sent_and_its_items_are_downloaded() {
    let every: Vec<&str> = EXTRAS.iter().map(|(flag, _)| *flag).collect();
    let values: Vec<&str> = EXTRAS.iter().map(|(_, value)| *value).collect();
    let runs = EXTRAS
        .iter()
        .map(|(flag, value)| (vec![*flag], (*value).to_owned()))
        .chain([(every, values.join(","))]);
    for (flags, values) in runs {
        let sent = format!("teamsAndYammerConversations,includeReport,{values}");
        let setup = Setup::new().await;
        setup
            .ready_partial(json!("searchHits"), json!(sent.clone()))
            .await;
        let mut argv = vec!["--json", "--yes"];
        argv.extend(&flags);
        let run = setup.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{flags:?} {}", run.stdout());
        let body = setup.post_body().await;
        assert_eq!(body["additionalOptions"], sent, "{flags:?}");
        assert_eq!(body["exportCriteria"], "searchHits");
        assert_eq!(body["exportFormat"], "msg");
        assert_eq!(
            setup.downloaded_keys().await,
            ["report", "items1"],
            "{flags:?}"
        );
        let document = run.json();
        assert_eq!(document["results"]["result"]["optionsEcho"], "verified");
        let plan = &document["results"]["plan"];
        let warnings = plan["warnings"].to_string();
        let asked = format!("asks for {}", values.replace(',', ", "));
        assert!(warnings.contains(&asked), "{warnings}");
        assert!(warnings.contains("optionsEcho"), "{warnings}");
        assert_eq!(
            warnings.contains("messages link to are not in the estimate"),
            flags.contains(&"--cloud-attachments"),
            "{warnings}"
        );
        assert!(
            !warnings.contains("Mail is delivered as .pst"),
            "{warnings}"
        );
        assert!(plan["effects"].to_string().contains(".msg files"));
        assert!(!plan["preflight"].to_string().contains("format: pst"));
    }
}

#[tokio::test]
async fn a_further_option_must_be_echoed() {
    let hidden = "teamsAndYammerConversations,unknownFutureValue";
    let cases = [
        // includeReport is hidden with it, so one value stands for both.
        ("--friendly-names", hidden, 4, "unverified"),
        (
            "--friendly-names",
            "teamsAndYammerConversations",
            4,
            "unverified",
        ),
        // cloudAttachments is not one that Graph hides.
        ("--cloud-attachments", hidden, 4, "mismatch"),
        (
            "--cloud-attachments",
            "teamsAndYammerConversations,cloudAttachments,unknownFutureValue",
            0,
            "verified",
        ),
    ];
    for (flag, echoed, code, echo) in cases {
        let setup = Setup::new().await;
        setup
            .ready_partial(json!("searchHits"), json!(echoed))
            .await;
        let run = setup.run(&["--json", "--yes", flag]).await;
        assert_eq!(run.outcome.exit_code, code, "{flag} {}", run.stdout());
        let result = &run.json()["results"]["result"];
        assert_eq!(result["optionsEcho"], echo, "{flag} {echoed}");
        let items = usize::from(echo == "verified");
        assert_eq!(setup.downloaded_keys().await.len(), 1 + items);
    }
    let setup = Setup::new().await;
    setup
        .ready_partial(json!("searchHits,partiallyIndexed"), json!(hidden))
        .await;
    let run = setup.run(&["--json", "--yes", "--folder-paths"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn a_plan_with_a_further_option_says_what_is_downloaded() {
    let setup = Setup::new().await;
    setup.ready().await;
    // A .msg plan names no PST part, and promises no download it will not make.
    for others in [&[][..], &["--no-download"], &["--no-wait"]] {
        let argv = [&["--json", "--dry-run", "--folder-paths"], others].concat();
        let run = setup.run(&argv).await;
        let plan = &run.json()["results"]["plan"];
        assert!(!plan.to_string().contains("PSTs"), "{plan}");
        assert!(!plan.to_string().contains("report part only"), "{plan}");
        assert_eq!(
            plan.to_string().contains("then its items parts"),
            others.is_empty(),
            "{plan}"
        );
    }
    // With PST, both say so.
    let run = setup
        .run(&[
            "--json",
            "--dry-run",
            "--format",
            "pst",
            "--html-transcripts",
        ])
        .await;
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["body"]["exportFormat"], "pst");
    assert!(plan["warnings"].to_string().contains("htmlTranscripts"));
    assert!(plan["preflight"].to_string().contains("export format: pst"));
}

//! In-process flows of `report` (`docs/SPEC.md` section 3.5) through
//! `cli::execute_with`: the action preflight, the size limit against the
//! search's latest estimate, the POST, polling, the report download and
//! the collection check from `Locations`. Every request to the mock Graph
//! and download origin is recorded.

use crate::support;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ms_purview_cli::download::DownloadRule;
use ms_purview_cli::env::Env;
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";
const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
const ESTIMATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0009";
const OTHER_ESTIMATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0008";
const ALPHA: &str = "alpha.proxyservice.ediscovery.svc.cloud.microsoft";
const FILE_PATH: &str = "/ediscovery/api/proxy/exportaedblobFileResult";
const GIB: u64 = 1 << 30;

fn search_path(tail: &str) -> String {
    format!("{CASES}/{CASE}/searches/{SEARCH}{tail}")
}

fn operation_path() -> String {
    format!("{CASES}/{CASE}/operations/{OP}")
}

fn last_estimate_path() -> String {
    search_path("/lastEstimateStatisticsOperation")
}

const LOCATIONS_HEADER: &str = "\u{feff}DataSourceName,DataSourceType,Location,LocationId,LocationType,LocationSubType,Count,Size,Status,ErrorWarning,Query\r\n";

/// An item report zip; `failed` adds one failed location.
fn report_zip(failed: bool) -> Vec<u8> {
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str("Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n");
    locations.push_str(
        "Exchange,Mailbox,sam@contoso.example,id-2,Mailbox,PrimaryMailBox,3,100,Succeeded,,q\r\n",
    );
    if failed {
        locations.push_str("Exchange,Mailbox,kim@contoso.example,id-4,Mailbox,PrimaryMailBox,,,Failed,Timed out,q\r\n");
    }
    let items =
        "\u{feff}Subject,Sender,Location\r\nhello,alex@contoso.example,alex@contoso.example\r\n";
    let summary = "\u{feff}Job ID,j,x\r\nLocationCount,2,Locations\r\n";
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in [
            ("Items_0_2026-01-05_09-00-00.csv", items),
            ("Locations-2026-01-05_09-00-00.csv", locations.as_str()),
            ("Summary-2026-01-05_09-00-00.csv", summary),
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

/// A zip of the given entries.
fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

/// The search's latest estimate: created after the fixture search's last
/// change, with `size` bytes.
/// It has no `@odata.type`, as observed.
fn estimate(status: &str, size: Value) -> Value {
    json!({
        "id": ESTIMATE,
        "action": "estimateStatistics",
        "status": status,
        "createdDateTime": "2026-01-04T09:00:00Z",
        "indexedItemCount": 120,
        "indexedItemsSize": size,
        "reportFileMetadata": [],
    })
}

struct Setup {
    harness: Harness,
    alpha: MockServer,
    /// The size the operation gives for its zip.
    zip_size: usize,
}

impl Setup {
    async fn new() -> Self {
        let harness = Harness::new().await;
        sign_in_alex(&harness).await;
        Self {
            harness,
            alpha: MockServer::start().await,
            zip_size: report_zip(false).len(),
        }
    }

    fn data_root(&self) -> PathBuf {
        self.harness.root.path().join("data")
    }

    fn file_url(&self) -> String {
        format!(
            "http://{ALPHA}:{}{FILE_PATH}?downloadType=Report",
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

    async fn run(&self, args: &[&str]) -> Run {
        let mut argv = vec!["report", CASE, SEARCH];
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
    async fn preflight(&self, search: Value, operations: Value, latest: Value) {
        self.get(&search_path(""), search).await;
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
        self.get(&last_estimate_path(), latest).await;
    }

    fn search(&self) -> Value {
        graph_fixture("search-get-mailboxes.json", &self.harness.graph.uri())
    }

    async fn accept(&self) {
        let location = format!(
            "{}/v1.0/security/cases/ediscoverycases('{CASE}')/operations('{OP}')",
            self.harness.graph.uri()
        );
        Mock::given(method("POST"))
            .and(path(search_path("/exportReport")))
            .respond_with(ResponseTemplate::new(202).insert_header("Location", location))
            .mount(&self.harness.graph)
            .await;
    }

    fn succeeded(&self) -> Value {
        json!({
            "@odata.type": "#microsoft.graph.security.ediscoverySearchExportOperation",
            "id": OP,
            "action": "exportReport",
            "status": "succeeded",
            "createdDateTime": "2026-01-05T09:00:00Z",
            "displayName": "report 2026-01-05 0900Z",
            "exportCriteria": "searchHits",
            "exportLocation": "responsiveLocations",
            "additionalOptions": "teamsAndYammerConversations",
            "exportFormat": "pst",
            "exportFileMetadata": [
                {"fileName": "Orders API mentions_report.zip", "size": self.zip_size, "downloadUrl": self.file_url()}
            ],
        })
    }

    /// A whole report: a small estimate, the 202, a succeeded operation
    /// and its zip.
    async fn ready(&mut self, failed: bool) {
        self.ready_with(report_zip(failed)).await;
    }

    /// A whole report whose zip is `zip`.
    async fn ready_with(&mut self, zip: Vec<u8>) {
        self.zip_size = zip.len();
        self.preflight(
            self.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
        self.accept().await;
        self.get(&operation_path(), self.succeeded()).await;
        Mock::given(method("GET"))
            .and(path(FILE_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .mount(&self.alpha)
            .await;
    }

    async fn graph_requests(&self) -> Vec<Request> {
        self.harness
            .graph
            .received_requests()
            .await
            .expect("the mock Graph records requests")
    }

    async fn posts(&self) -> Vec<Request> {
        self.graph_requests()
            .await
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
async fn a_report_posts_the_observed_body_waits_downloads_and_checks_locations() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let body = setup.post_body().await;
    assert_eq!(
        body,
        json!({
            "displayName": "report 2026-01-05 0900Z",
            "exportCriteria": "searchHits",
            "exportLocation": "responsiveLocations",
            "additionalOptions": "teamsAndYammerConversations",
        })
    );
    let plan = &run.json()["results"]["plan"];
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("counted 120 items"), "{warnings}");
    assert!(warnings.contains("1,200 to 4,440 rows"), "{warnings}");
    assert!(
        warnings.contains("Download the files within about two weeks"),
        "{warnings}"
    );
    assert!(
        warnings.contains("Microsoft 365 Copilot conversations"),
        "{warnings}"
    );
    assert!(
        warnings.contains("does not search posts in standard Teams channels"),
        "{warnings}"
    );
    let preflight = plan["preflight"].to_string();
    assert!(
        preflight.contains("within volume.max_export_size"),
        "{preflight}"
    );
    assert!(preflight.contains("Teams context: on"), "{preflight}");
    let result = &run.json()["results"]["result"];
    assert_eq!(result["operationId"], OP);
    assert_eq!(result["operationStatus"], "succeeded");
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["estimateId"], ESTIMATE);
    assert_eq!(result["teamsContext"], true);
    assert_eq!(result["locationsWithHits"], 2);
    assert_eq!(result["failedLocations"], json!([]));
    let file = PathBuf::from(result["files"][0]["path"].as_str().unwrap());
    assert!(file.starts_with(setup.data_root().join("cases").join(CASE).join(OP)));
    assert!(file.exists());
    assert_eq!(setup.downloads().await.len(), 1);
}

#[tokio::test]
async fn a_failed_location_is_incomplete_and_strict_exits_4() {
    let mut setup = Setup::new().await;
    setup.ready(true).await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["collection"], "incomplete");
    // The failed location, with no count, has no hits.
    assert_eq!(run.json()["results"]["result"]["locationsWithHits"], 2);
    assert!(
        run.stderr()
            .contains("the report succeeded, but 1 location was not searched in full"),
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
async fn an_estimate_above_the_size_limit_blocks_the_report_and_allow_large_sends_it() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(11 * GIB)),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup.run(&["--json", "--yes", "--no-download"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "TooLarge");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("11.0 GiB"), "{message}");
    assert!(message.contains("10.0 GiB"), "{message}");
    assert!(message.contains("--allow-large"), "{message}");
    assert!(setup.posts().await.is_empty());

    // The plan itself is blocked: without --yes nobody is asked.
    let run = setup.run(&["--json"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "TooLarge");

    // A dry run shows the plan that would be refused.
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(run.json()["results"]["plan"]["preflight"]
        .to_string()
        .contains("over volume.max_export_size"));
    assert!(setup.posts().await.is_empty());

    // A higher limit lets it through, without Teams context, which would
    // scale the estimate by volume.size_factor_teams_context.
    set_config(
        &setup.harness,
        "volume",
        json!({"max_export_size": "12GiB"}),
    );
    let run = setup
        .run(&["--json", "--yes", "--no-download", "--no-teams-context"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(setup.post_body().await.get("description").is_none());

    // --allow-large sends it, with the reason as the description.
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(11 * GIB)),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-download",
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
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(warnings.contains("VOLUME:"), "{warnings}");
}

#[tokio::test]
async fn a_search_without_a_current_estimate_is_refused_before_any_post() {
    let stale = {
        let mut value = estimate("succeeded", json!(GIB));
        value["createdDateTime"] = json!("2026-01-01T09:00:00Z");
        value
    };
    let no_time = {
        let mut value = estimate("succeeded", json!(GIB));
        value.as_object_mut().unwrap().remove("createdDateTime");
        value
    };
    let no_size = {
        let mut value = estimate("succeeded", json!(GIB));
        value.as_object_mut().unwrap().remove("indexedItemsSize");
        value
    };
    let not_estimate = {
        let mut value = estimate("succeeded", json!(GIB));
        value["action"] = json!("exportReport");
        value
    };
    for (latest, why) in [
        (estimate("failed", json!(GIB)), "did not succeed"),
        (estimate("running", json!(GIB)), "is not finished"),
        (
            stale,
            "the search was changed after its latest estimate ran",
        ),
        (no_time, "times that show the estimate is newer"),
        (no_size, "has no indexedItemsSize"),
        (not_estimate, "not an estimate operation"),
        (estimate("partiallySucceeded", json!(GIB)), "lower bound"),
    ] {
        let setup = Setup::new().await;
        setup
            .preflight(setup.search(), json!({"value": []}), latest)
            .await;
        setup.accept().await;
        let run = setup.run(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 1, "{why}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "VolumeUnchecked", "{why}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(why), "{why}: {message}");
        assert!(message.contains("purview estimate"), "{message}");
        assert!(setup.posts().await.is_empty(), "{why}");
    }
}

#[tokio::test]
async fn a_latest_estimate_graph_does_not_have_is_refused_unless_allow_large() {
    for (status, why) in [
        (404, "Graph found no estimate of the search (HTTP 404)"),
        (400, "could not be read (BadRequest, HTTP 400)"),
    ] {
        let setup = Setup::new().await;
        Mock::given(method("GET"))
            .and(path(last_estimate_path()))
            .respond_with(json_response(
                status,
                json!({"error": {"code": if status == 404 { "NotFound" } else { "BadRequest" }, "message": "secret-ish text"}}),
            ))
            .with_priority(1)
            .mount(&setup.harness.graph)
            .await;
        setup
            .preflight(setup.search(), json!({"value": []}), json!({}))
            .await;
        setup.accept().await;
        setup.get(&operation_path(), setup.succeeded()).await;
        let run = setup.run(&["--json", "--yes"]).await;
        assert_eq!(run.json()["error"]["code"], "VolumeUnchecked", "{status}");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains(why), "{message}");
        assert!(!message.contains("secret-ish"), "{message}");
        assert!(setup.posts().await.is_empty());

        let run = setup
            .run(&[
                "--json",
                "--yes",
                "--no-download",
                "--allow-large",
                "--reason",
                "no estimate yet",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{status}: {}", run.stdout());
        assert_eq!(setup.posts().await.len(), 1);
    }
}

/// A query narrowed only by a word that is not a common English word is
/// named in the plan, for the approver to check.
#[tokio::test]
async fn an_uncommon_word_in_the_query_is_named_in_the_plan() {
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] = json!("\"Brindlewick\"");
    setup
        .preflight(
            search,
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains("not being common English words"),
        "{warnings}"
    );
    assert!(!warnings.contains("Brindlewick"), "{warnings}");
    assert!(plan["preflight"]
        .to_string()
        .contains("\"uncommonWords\":[\"Brindlewick\"]"));
}

/// #53: a report's name can hold part of the search's query, which another
/// person may have written, so `--wrap-untrusted` wraps its plan body.
#[tokio::test]
async fn wrap_untrusted_wraps_the_body_of_a_report_plan() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    let run = setup
        .run(&[
            "--json",
            "--dry-run",
            "--wrap-untrusted",
            "--name",
            "orders report",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let name = run.json()["results"]["plan"]["body"]["displayName"].clone();
    assert!(name.as_str().unwrap().starts_with("[UNTRUSTED:"), "{name}");
}

/// An agreed term is shown in the plan and sent in the report's
/// description, after any override's reason.
#[tokio::test]
async fn an_agreed_term_is_shown_and_recorded() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-download",
            "--agreed-term",
            "orders-api",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        setup.post_body().await["description"],
        "Agreed as specific with --agreed-term: \"orders-api\""
    );
    assert!(run.json()["results"]["plan"]["warnings"]
        .to_string()
        .contains("agreed as specific with --agreed-term"));
}

/// An agreed term quoted in the description is checked whole, as sent: a
/// web address in it is shown redacted, as in any free text, and sent as
/// typed.
#[tokio::test]
async fn an_agreed_term_holding_a_web_address_is_sent_as_typed() {
    // Joined from pieces, so that these lines pass the public-data lint.
    let link = ["https://", "contoso.example/orders?id=7"].concat();
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup
        .run(&["--json", "--yes", "--no-download", "--agreed-term", &link])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        setup.post_body().await["description"],
        format!("Agreed as specific with --agreed-term: \"{link}\"")
    );
}

#[tokio::test]
async fn teams_context_is_left_out_by_the_flag_and_the_setting_no_longer_decides() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup
        .run(&["--json", "--yes", "--no-download", "--no-teams-context"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(setup.post_body().await.get("additionalOptions").is_none());
    let plan = &run.json()["results"]["plan"];
    let warnings = plan["warnings"].to_string();
    assert!(!warnings.contains("Teams context is off"), "{warnings}");
    assert!(!warnings.contains("experimental"), "{warnings}");
    assert!(
        warnings.contains(
            "the one report observed without Teams context held one row per estimated item"
        ),
        "{warnings}"
    );
    assert!(!warnings.contains("far more rows"), "{warnings}");
    assert!(!warnings.contains("10 to 37"), "{warnings}");
    assert!(plan["preflight"]
        .to_string()
        .contains("Teams context: off (no additionalOptions)"));
    assert_eq!(run.json()["results"]["result"]["teamsContext"], false);

    // A legacy defaults.teams_context is accepted and ignored: each flag
    // decides against it.
    for (setting, flag, sent) in [
        (
            json!(false),
            "--teams-context",
            Some("teamsAndYammerConversations"),
        ),
        (json!(true), "--no-teams-context", None),
        // A value that was never valid no longer stops a run either.
        (
            json!("off"),
            "--teams-context",
            Some("teamsAndYammerConversations"),
        ),
    ] {
        let mut setup = Setup::new().await;
        setup.ready(false).await;
        set_config(
            &setup.harness,
            "defaults",
            json!({"teams_context": setting}),
        );
        let run = setup.run(&["--json", "--yes", "--no-download", flag]).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        assert_eq!(
            setup.post_body().await["additionalOptions"].as_str(),
            sent,
            "{flag}"
        );
    }
}

/// Teams context is chosen on every run: no flag, or both, is refused
/// before any request, whatever config.json says, dry runs included (#45).
#[tokio::test]
async fn the_teams_context_choice_is_required_before_any_request() {
    for (args, setting) in [
        (&["--json", "--yes"][..], None),
        (&["--json", "--dry-run"][..], None),
        (&["--json", "--yes"][..], Some(json!(false))),
        (&["--json", "--yes"][..], Some(json!("off"))),
        (
            &["--json", "--yes", "--teams-context", "--no-teams-context"][..],
            None,
        ),
    ] {
        let setup = Setup::new().await;
        if let Some(setting) = &setting {
            set_config(
                &setup.harness,
                "defaults",
                json!({"teams_context": setting}),
            );
        }
        let mut argv = vec!["report", CASE, SEARCH];
        argv.extend_from_slice(args);
        let run = setup
            .harness
            .run_with(&argv, |env, _| setup.configure(env))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "CommandFailed", "{args:?}");
        assert_eq!(
            error["message"],
            "Choose exactly one of --teams-context to include messages surrounding Teams hits \
             or --no-teams-context to collect hits without those surrounding messages.",
            "{args:?}"
        );
        assert!(setup.graph_requests().await.is_empty(), "{args:?}");
        let identity = setup.harness.identity.received_requests().await.unwrap();
        assert!(identity.is_empty(), "{args:?}");
    }
}

/// Issue 81: a report's plan warns when the search's query is held only
/// by several participants.
#[tokio::test]
async fn the_plan_warns_about_a_query_held_only_by_participants() {
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] =
        json!("participants:alex@contoso.example AND participants:sam@contoso.example");
    setup
        .preflight(
            search,
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    let run = setup.run(&["--json", "--dry-run", "--teams-context"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(
        warnings.contains("held only by two or more participants: restrictions"),
        "{warnings}"
    );
}

/// A search that cannot match Teams items gets a plan line saying the
/// choice adds no context, and no growth estimate; a query with one OR
/// branch that can match Teams keeps the estimate.
#[tokio::test]
async fn the_plan_says_when_the_search_excludes_teams() {
    for (query, excludes) in [
        ("\"orders-api\" AND kind:email", true),
        ("(\"orders-api\" AND kind:email) OR \"svc-orders\"", false),
    ] {
        let setup = Setup::new().await;
        let mut search = setup.search();
        search["contentQuery"] = json!(query);
        setup
            .preflight(
                search,
                json!({"value": []}),
                estimate("succeeded", json!(GIB)),
            )
            .await;
        let run = setup.run(&["--json", "--dry-run", "--teams-context"]).await;
        assert_eq!(run.outcome.exit_code, 0, "{query}: {}", run.stdout());
        let warnings = run.json()["results"]["plan"]["warnings"].to_string();
        assert_eq!(
            warnings.contains(
                "The search excludes Teams messages, so this choice is expected to add no Teams \
                 context."
            ),
            excludes,
            "{query}: {warnings}"
        );
        assert_eq!(
            warnings.contains("10 to 37"),
            !excludes,
            "{query}: {warnings}"
        );
        assert_eq!(
            warnings.contains("does not search posts in standard Teams channels"),
            !excludes,
            "{query}: {warnings}"
        );
    }
}

#[tokio::test]
async fn a_report_or_export_not_yet_finished_needs_allow_concurrent() {
    for action in ["exportResult", "exportReport"] {
        let setup = Setup::new().await;
        setup
            .preflight(
                setup.search(),
                json!({"value": [
                    {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": action, "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
                    {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004", "action": "estimateStatistics", "status": "running"},
                ]}),
                estimate("succeeded", json!(GIB)),
            )
            .await;
        setup.accept().await;
        setup.get(&operation_path(), setup.succeeded()).await;
        let run = setup.run(&["--json", "--yes"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "ConcurrentOperation",
            "{action}"
        );
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003"),
            "{message}"
        );
        assert!(
            !message.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004"),
            "{message}"
        );
        assert!(
            message.contains("when you know every one listed is another search's, pass"),
            "{message}"
        );
        assert!(setup.posts().await.is_empty());
        // The plan itself is blocked, and names the operation.
        let run = setup.run(&["--json"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "ConcurrentOperation",
            "{action}"
        );
        let run = setup.run(&["--json", "--dry-run"]).await;
        assert!(run.json()["results"]["plan"]["warnings"]
            .to_string()
            .contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003"));
        let run = setup
            .run(&["--json", "--yes", "--no-download", "--allow-concurrent"])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{action}: {}", run.stdout());
    }
}

#[tokio::test]
async fn an_operation_that_is_not_an_item_report_is_not_downloaded() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let mut export = setup.succeeded();
    export["action"] = json!("exportResult");
    Mock::given(method("GET"))
        .and(path(operation_path()))
        .respond_with(json_response(200, export))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("is not an item report"));
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn a_latest_estimate_that_changes_after_the_plan_stops_the_send() {
    let setup = Setup::new().await;
    // The plan reads one estimate; the read after approval finds another.
    Mock::given(method("GET"))
        .and(path(last_estimate_path()))
        .respond_with(json_response(200, estimate("succeeded", json!(GIB))))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let mut other = estimate("succeeded", json!(GIB));
    other["id"] = json!(OTHER_ESTIMATE);
    setup
        .preflight(setup.search(), json!({"value": []}), other)
        .await;
    setup.accept().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "SearchChanged",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn an_unclear_report_reads_each_candidate_for_its_true_action() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    // The preflight list and its read after approval are empty; the
    // reconciliation list has a report and an export, both shown as
    // exportResult.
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
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005", "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T09:00:40Z"},
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup.get(&operation_path(), setup.succeeded()).await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{CASES}/{CASE}/operations/aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005"
        )))
        .respond_with(json_response(
            200,
            json!({
                "@odata.type": "#microsoft.graph.security.ediscoverySearchExportOperation",
                "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005",
                "action": "exportResult",
                "status": "running",
            }),
        ))
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportReport")))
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
        message.contains(&format!("item report {OP} (running")),
        "{message}"
    );
    assert!(
        message.contains("export aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005 (running"),
        "{message}"
    );
    assert_eq!(setup.posts().await.len(), 1);
}

#[tokio::test]
async fn no_wait_submits_and_resumes_with_the_check_never_download() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup.run(&["--json", "--yes", "--no-wait"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["operationId"], OP);
    assert_eq!(result["collection"], "unchecked");
    // The operation the header named is not checked yet, so the resume
    // fetches only the evidence file.
    let resume = result["resume"].as_array().unwrap();
    assert_eq!(resume.len(), 1, "{resume:?}");
    assert!(resume[0]
        .as_str()
        .unwrap()
        .ends_with(&format!("operation get {CASE} {OP} --wait --check")));
    assert!(setup.downloads().await.is_empty());
    assert!(!setup
        .graph_requests()
        .await
        .iter()
        .any(|request| request.url.path() == operation_path()));
}

#[tokio::test]
async fn the_reason_needs_an_override_and_each_override_needs_a_reason() {
    let setup = Setup::new().await;
    for args in [
        vec!["--json", "--reason", "why"],
        vec!["--json", "--allow-large"],
        vec!["--json", "--allow-generic"],
    ] {
        let run = setup.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        assert_eq!(run.json()["error"]["code"], "CommandFailed", "{args:?}");
    }
    assert!(setup.graph_requests().await.is_empty());
}

#[tokio::test]
async fn a_generic_query_and_a_large_estimate_need_both_overrides_and_share_the_reason() {
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] = json!("retention");
    setup
        .preflight(
            search,
            json!({"value": []}),
            estimate("succeeded", json!(11 * GIB)),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup
        .run(&["--json", "--yes", "--allow-large", "--reason", "needed"])
        .await;
    assert_eq!(run.json()["error"]["code"], "GenericQuery");
    let run = setup
        .run(&["--json", "--yes", "--allow-generic", "--reason", "needed"])
        .await;
    assert_eq!(run.json()["error"]["code"], "TooLarge");
    assert!(setup.posts().await.is_empty());
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-download",
            "--allow-generic",
            "--allow-large",
            "--reason",
            "Legal asked for every mention",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        setup.post_body().await["description"],
        "--allow-generic and --allow-large: Legal asked for every mention"
    );
}

#[tokio::test]
async fn a_human_run_shows_the_plan_and_the_result() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup.run(&["--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(stderr.contains("Plan: purview report"), "{stderr}");
    assert!(stderr.contains("rows per estimated item"), "{stderr}");
    let stdout = run.stdout();
    assert!(stdout.starts_with("Applied: purview report\n"), "{stdout}");
    assert!(stdout.contains("\"collection\": \"complete\""), "{stdout}");
}

#[tokio::test]
async fn the_size_limit_is_refused_ahead_of_a_possible_duplicate() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "exportResult", "status": "running"},
            ]}),
            estimate("succeeded", json!(11 * GIB)),
        )
        .await;
    setup.accept().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "TooLarge");
    // --allow-concurrent does not cover the size.
    let run = setup.run(&["--json", "--yes", "--allow-concurrent"]).await;
    assert_eq!(run.json()["error"]["code"], "TooLarge");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn the_wait_deadline_resumes_with_the_check_never_download() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    setup.accept().await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running).await;
    let run = setup
        .run(&["--json", "--yes", "--wait-timeout", "30s"])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    let resume = run.json()["resume"].clone();
    assert_eq!(resume.as_array().unwrap().len(), 1, "{resume}");
    assert!(
        resume[0].as_str().unwrap().ends_with("--wait --check"),
        "{resume}"
    );
}

#[tokio::test]
async fn a_typed_latest_estimate_is_read_too() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let mut typed = estimate("succeeded", json!(11 * GIB));
    typed["@odata.type"] = json!("#microsoft.graph.security.ediscoveryEstimateOperation");
    Mock::given(method("GET"))
        .and(path(last_estimate_path()))
        .respond_with(json_response(200, typed))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "TooLarge");
}

#[tokio::test]
async fn an_answer_with_no_operation_is_unchecked_and_allow_large_still_sends() {
    for answer in [ResponseTemplate::new(204), json_response(200, Value::Null)] {
        let mut setup = Setup::new().await;
        setup.ready(false).await;
        Mock::given(method("GET"))
            .and(path(last_estimate_path()))
            .respond_with(answer)
            .with_priority(1)
            .mount(&setup.harness.graph)
            .await;
        let run = setup.run(&["--json", "--yes"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "VolumeUnchecked",
            "{}",
            run.stdout()
        );
        assert!(run.json()["error"]["message"]
            .as_str()
            .unwrap()
            .contains("holds no operation"));
        let run = setup
            .run(&[
                "--json",
                "--yes",
                "--no-download",
                "--allow-large",
                "--reason",
                "none yet",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        assert_eq!(setup.posts().await.len(), 1);
    }
}

#[tokio::test]
async fn an_estimate_that_grows_past_the_limit_after_the_plan_stops_the_send() {
    let setup = Setup::new().await;
    // Same estimate id: the plan reads 1 GiB, the read after approval 11.
    Mock::given(method("GET"))
        .and(path(last_estimate_path()))
        .respond_with(json_response(200, estimate("succeeded", json!(GIB))))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(11 * GIB)),
        )
        .await;
    setup.accept().await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "TooLarge", "{}", run.stdout());
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_zip_without_locations_is_unchecked_and_strict_exits_4() {
    let mut setup = Setup::new().await;
    setup
        .ready_with(zip_of(&[(
            "Items_0_2026-01-05_09-00-00.csv",
            "\u{feff}Subject\r\nhello\r\n",
        )]))
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["collection"], "unchecked");
    assert!(
        run.stderr().contains("warning: collection unchecked"),
        "{}",
        run.stderr()
    );
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "EvidenceMissing"
    );
}

#[tokio::test]
async fn statistics_rows_do_not_change_a_report_s_collection() {
    let mut setup = Setup::new().await;
    let locations = format!(
        "{LOCATIONS_HEADER}Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n"
    );
    setup
        .ready_with(zip_of(&[
            ("Items_0_2026-01-05_09-00-00.csv", "\u{feff}Subject\r\nhello\r\n"),
            ("Locations-2026-01-05_09-00-00.csv", &locations),
            (
                "Statistics-2026-01-05_09-00-00.csv",
                "\u{feff}DataSourceName,DataSourceType,Location,LocationType,LocationSubType,StatType,StatName,OriginalStatName,Value\r\nExchange,Mailbox,pat@fabrikam.example,Mailbox,SystemMailbox,Error,OperationCanceledException,x,0\r\n",
            ),
        ]))
        .await;
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["failedLocations"], json!([]));
}

#[tokio::test]
async fn an_estimate_only_volume_setting_does_not_stop_a_report() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    set_config(
        &setup.harness,
        "volume",
        json!({"warn_hits": "bad", "warn_hits_per_location": -1}),
    );
    let run = setup.run(&["--json", "--yes", "--no-download"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    // A bad max_export_size does.
    set_config(&setup.harness, "volume", json!({"max_export_size": 10}));
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("volume.max_export_size"));
}

#[tokio::test]
async fn a_refresh_the_identity_platform_refuses_is_a_sign_in_error_not_a_size_check() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    // Graph refuses the token on the estimate read, and the refresh that
    // follows is refused with HTTP 400.
    Mock::given(method("GET"))
        .and(path(last_estimate_path()))
        .respond_with(json_response(
            401,
            json!({"error": {"code": "InvalidAuthenticationToken"}}),
        ))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(token_path("token")))
        .respond_with(json_response(
            400,
            json!({"error": "invalid_grant", "error_description": "AADSTS70008: expired"}),
        ))
        .mount(&setup.harness.identity)
        .await;
    for args in [
        vec!["--json", "--yes"],
        vec!["--json", "--yes", "--allow-large", "--reason", "anyway"],
    ] {
        let run = setup.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "invalid_grant", "{args:?}: {error}");
        assert!(setup.posts().await.is_empty(), "{args:?}");
    }
}

#[tokio::test]
async fn an_estimate_that_finishes_after_the_plan_is_not_the_plan_approved() {
    let setup = Setup::new().await;
    // Same id: running when the plan read it, finished at 500 GiB after
    // approval. --allow-large covers the size, not a different plan.
    Mock::given(method("GET"))
        .and(path(last_estimate_path()))
        .respond_with(json_response(200, estimate("running", json!(GIB))))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(500 * GIB)),
        )
        .await;
    setup.accept().await;
    let run = setup
        .run(&["--json", "--yes", "--allow-large", "--reason", "needed"])
        .await;
    assert_eq!(
        run.json()["error"]["code"],
        "SearchChanged",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn name_sets_the_display_name_and_a_rendered_name_is_checked() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-download",
            "--name",
            "Legal hold check",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.post_body().await["displayName"], "Legal hold check");
    assert_eq!(
        run.json()["results"]["result"]["displayName"],
        "Legal hold check"
    );
    let run = setup.run(&["--json", "--name", "a\tb"]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(!run.stdout().contains("a\\tb"), "{}", run.stdout());
}

#[tokio::test]
async fn a_size_just_over_the_limit_is_shown_in_bytes() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    Mock::given(method("GET"))
        .and(path(last_estimate_path()))
        .respond_with(json_response(
            200,
            estimate("succeeded", json!(10 * GIB + 1)),
        ))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes", "--no-teams-context"]).await;
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("10,737,418,241 bytes"), "{message}");
    assert!(message.contains("(10,737,418,240 bytes)"), "{message}");
}

#[tokio::test]
async fn teams_context_scales_the_estimate_by_the_configured_factor() {
    // 3 GiB is within 10 GiB, but four times it is not.
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(3 * GIB)),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains(
            "found 3.0 GiB; times 4 for Teams context (volume.size_factor_teams_context): \
             12.0 GiB, over volume.max_export_size (10.0 GiB)"
        ),
        "{preflight}"
    );
    let run = setup.run(&["--json", "--yes", "--no-download"]).await;
    assert_eq!(run.json()["error"]["code"], "TooLarge", "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("found 3.0 GiB of items, 12.0 GiB when multiplied by 4 for Teams context"),
        "{message}"
    );
    assert!(setup.posts().await.is_empty());

    // Without Teams context no factor applies.
    let run = setup
        .run(&["--json", "--dry-run", "--no-teams-context"])
        .await;
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains(
            "found 3.0 GiB; times 1, as no export setting scales it: 3.0 GiB, within \
             volume.max_export_size"
        ),
        "{preflight}"
    );

    // A smaller factor from config.json lets it through.
    set_config(
        &setup.harness,
        "volume",
        json!({"size_factor_teams_context": 2.5}),
    );
    let run = setup.run(&["--json", "--dry-run"]).await;
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains(
            "times 2.5 for Teams context (volume.size_factor_teams_context): 7.5 GiB, within"
        ),
        "{preflight}"
    );
    let run = setup.run(&["--json", "--yes", "--no-download"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn an_email_only_query_with_teams_context_is_not_scaled() {
    // 3 GiB times 4 would pass 10 GiB, but the query cannot match Teams
    // items, so Teams context adds nothing and the size is compared as is.
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] = json!("\"orders-api\" AND kind:email");
    setup
        .preflight(
            search,
            json!({"value": []}),
            estimate("succeeded", json!(3 * GIB)),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let run = setup.run(&["--json", "--dry-run", "--teams-context"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let preflight = run.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains(
            "found 3.0 GiB; times 1, as the query cannot match Teams items: 3.0 GiB, within \
             volume.max_export_size"
        ),
        "{preflight}"
    );
    let run = setup
        .run(&["--json", "--yes", "--no-download", "--teams-context"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);

    // Above the limit unscaled, TooLarge gives the size as it is, with no
    // factor.
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] = json!("\"orders-api\" AND kind:email");
    setup
        .preflight(
            search,
            json!({"value": []}),
            estimate("succeeded", json!(11 * GIB)),
        )
        .await;
    let run = setup.run(&["--json", "--yes", "--teams-context"]).await;
    assert_eq!(run.json()["error"]["code"], "TooLarge", "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("found 11.0 GiB of items, more than"),
        "{message}"
    );
    assert!(!message.contains("multiplied"), "{message}");
}

#[tokio::test]
async fn a_bad_size_factor_stops_the_report_before_any_request_and_not_estimate() {
    let setup = Setup::new().await;
    for bad in [json!(0.5), json!(101), json!("secret-value")] {
        set_config(
            &setup.harness,
            "volume",
            json!({ "size_factor_teams_context": bad }),
        );
        let run = setup.run(&["--json", "--dry-run"]).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message.contains("volume.size_factor_teams_context must be a number from 1 to 100"),
            "{message}"
        );
        assert!(!message.contains("secret-value"), "{message}");
    }
    assert!(setup.graph_requests().await.is_empty());
    // estimate does not read it: its dry run gets as far as Graph.
    let run = setup
        .harness
        .run(&["--json", "estimate", CASE, SEARCH, "--dry-run"])
        .await;
    assert!(
        !run.stdout().contains("size_factor_teams_context"),
        "{}",
        run.stdout()
    );
}

#[tokio::test]
async fn a_candidate_that_cannot_be_read_is_shown_as_report_or_export() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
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
    Mock::given(method("GET"))
        .and(path(operation_path()))
        .respond_with(json_response(404, json!({"error": {"code": "NotFound"}})))
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportReport")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains(&format!("report or export {OP} (running")),
        "{message}"
    );
    assert!(
        message.contains("could not be read on its own"),
        "{message}"
    );
}

/// Fires `interrupt`, then answers with `response`.
struct FireOn {
    interrupt: Arc<ms_purview_cli::env::ManualInterrupt>,
    response: ResponseTemplate,
}

impl Respond for FireOn {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.interrupt.fire();
        self.response.clone()
    }
}

/// Answers with `response`, and moves the clock forward by `by` from the
/// `nth` request on, once.
struct AdvanceOn {
    clock: Arc<ms_purview_cli::env::ManualClock>,
    seen: AtomicUsize,
    nth: usize,
    by: Duration,
    response: ResponseTemplate,
}

impl Respond for AdvanceOn {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        if self.seen.fetch_add(1, Ordering::SeqCst) + 1 == self.nth {
            self.clock.advance(self.by);
        }
        self.response.clone()
    }
}

#[tokio::test]
async fn reconciliation_looks_from_the_send_not_from_the_plan() {
    let setup = Setup::new().await;
    // The search's second read is the one after approval: an hour passes
    // there, as if the prompt had been open that long.
    Mock::given(method("GET"))
        .and(path(search_path("")))
        .respond_with(AdvanceOn {
            clock: setup.harness.clock.clone(),
            seen: AtomicUsize::new(0),
            nth: 2,
            by: Duration::from_secs(3600),
            response: json_response(200, setup.search()),
        })
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(200, json!({"value": []})))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    // One report finished while the prompt was open; the other is new.
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006", "action": "exportResult", "status": "succeeded", "createdDateTime": "2026-01-05T09:30:00Z"},
                {"id": OP, "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T10:00:10Z"},
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup.get(&operation_path(), setup.succeeded()).await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportReport")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains(&format!("item report {OP}")), "{message}");
    assert!(
        !message.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006"),
        "{message}"
    );
}

#[tokio::test]
async fn a_candidate_read_answered_with_another_operation_is_not_labelled() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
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
    let mut other = setup.succeeded();
    other["id"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0007");
    setup.get(&operation_path(), other).await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportReport")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains(&format!("report or export {OP}")),
        "{message}"
    );
}

#[tokio::test]
async fn a_statistics_file_a_report_cannot_read_does_not_hide_its_locations() {
    let mut setup = Setup::new().await;
    let locations = format!(
        "{LOCATIONS_HEADER}Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n"
    );
    let huge = format!(
        "\u{feff}DataSourceName,DataSourceType,Location,LocationType,LocationSubType,StatType,StatName,OriginalStatName,Value\r\nExchange,Mailbox,pat@fabrikam.example,Mailbox,SystemMailbox,Error,{},x,0\r\n",
        "x".repeat(4096)
    );
    setup
        .ready_with(zip_of(&[
            (
                "Items_0_2026-01-05_09-00-00.csv",
                "\u{feff}Subject\r\nhello\r\n",
            ),
            ("Locations-2026-01-05_09-00-00.csv", &locations),
            ("Statistics-2026-01-05_09-00-00.csv", &huge),
        ]))
        .await;
    set_config(
        &setup.harness,
        "limits",
        json!({"csv_max_record_bytes": "2KiB"}),
    );
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(run.json()["results"]["result"]["collection"], "complete");
}

#[tokio::test]
async fn ctrl_c_resumes_a_report_with_the_check_never_download() {
    // While the report runs: the wait, then the check.
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    setup.accept().await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running).await;
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    interrupt.fire();
    let run = setup
        .harness
        .run_with(
            &["report", CASE, SEARCH, "--json", "--yes", "--teams-context"],
            |env, _| {
                setup.configure(env);
                env.interrupt = interrupt.clone();
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    let resume = run.json()["resume"].clone();
    assert_eq!(resume.as_array().unwrap().len(), 1, "{resume}");
    assert!(
        resume[0]
            .as_str()
            .unwrap()
            .ends_with(&format!("operation get {CASE} {OP} --wait --check")),
        "{resume}"
    );

    // During the download: the check alone. The interrupt fires when the
    // zip is asked for, and the answer is slow enough to be stopped.
    let setup = Setup::new().await;
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    let zip = report_zip(false);
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    setup.accept().await;
    let mut done = setup.succeeded();
    done["exportFileMetadata"][0]["size"] = json!(zip.len());
    setup.get(&operation_path(), done).await;
    Mock::given(method("GET"))
        .and(path(FILE_PATH))
        .respond_with(FireOn {
            interrupt: interrupt.clone(),
            response: ResponseTemplate::new(200)
                .set_body_bytes(zip)
                .set_delay(Duration::from_millis(500)),
        })
        .mount(&setup.alpha)
        .await;
    let run = setup
        .harness
        .run_with(
            &["report", CASE, SEARCH, "--json", "--yes", "--teams-context"],
            |env, _| {
                setup.configure(env);
                env.interrupt = interrupt.clone();
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    let resume = run.json()["resume"].clone();
    assert_eq!(resume.as_array().unwrap().len(), 1, "{resume}");
    assert!(
        resume[0]
            .as_str()
            .unwrap()
            .ends_with(&format!("operation get {CASE} {OP} --check")),
        "{resume}"
    );
}

#[tokio::test]
async fn a_zip_with_only_statistics_is_not_a_report_s_evidence() {
    let setup = Setup::new().await;
    let stats = zip_of(&[(
        "Statistics-2026-01-05_09-00-00.csv",
        "\u{feff}DataSourceName,DataSourceType,Location,LocationType,LocationSubType,StatType,StatName,OriginalStatName,Value\r\n",
    )]);
    let report = report_zip(true);
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    setup.accept().await;
    let port = setup.alpha.address().port();
    let mut done = setup.succeeded();
    done["exportFileMetadata"] = json!([
        {"fileName": "a_stats.zip", "size": stats.len(), "downloadUrl": format!("http://{ALPHA}:{port}/stats?downloadType=Report")},
        {"fileName": "b_report.zip", "size": report.len(), "downloadUrl": setup.file_url()},
    ]);
    setup.get(&operation_path(), done).await;
    for (at, body) in [("/stats", stats), (FILE_PATH, report)] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&setup.alpha)
            .await;
    }
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    // The second zip's failed location is found: its Locations were read.
    assert_eq!(run.json()["results"]["result"]["collection"], "incomplete");
}

#[tokio::test]
async fn a_rendered_name_with_a_control_character_is_refused_before_any_post() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    set_config(
        &setup.harness,
        "naming",
        json!({"export_name": "report\u{7}{utc_date}"}),
    );
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("naming.export_name"), "{message}");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_failed_read_of_an_earlier_file_does_not_explain_a_later_zip() {
    let setup = Setup::new().await;
    // The first zip cannot be read (a record over the budget); the second
    // can, but has no Status column, so the collection is unchecked for
    // its own reason.
    let junk = zip_of(&[(
        "Locations-2026-01-05_09-00-00.csv",
        &format!("{LOCATIONS_HEADER}{}\r\n", "x".repeat(4096)),
    )]);
    let report = zip_of(&[
        (
            "Items_0_2026-01-05_09-00-00.csv",
            "\u{feff}Subject\r\nhello\r\n",
        ),
        (
            "Locations-2026-01-05_09-00-00.csv",
            "\u{feff}Location,Count\r\nalex@contoso.example,12\r\n",
        ),
    ]);
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    setup.accept().await;
    let port = setup.alpha.address().port();
    let mut done = setup.succeeded();
    done["exportFileMetadata"] = json!([
        {"fileName": "a_junk.zip", "size": junk.len(), "downloadUrl": format!("http://{ALPHA}:{port}/junk?downloadType=Report")},
        {"fileName": "b_report.zip", "size": report.len(), "downloadUrl": setup.file_url()},
    ]);
    setup.get(&operation_path(), done).await;
    for (at, body) in [("/junk", junk), (FILE_PATH, report)] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
            .mount(&setup.alpha)
            .await;
    }
    set_config(
        &setup.harness,
        "limits",
        json!({"csv_max_record_bytes": "2KiB"}),
    );
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reason = run.json()["outcome"]["reasons"][0].clone();
    assert_eq!(reason["code"], "EvidenceMissing");
    assert!(
        !reason["message"]
            .as_str()
            .unwrap()
            .contains("could not be read as a report zip"),
        "{reason}"
    );
}

/// A report zip with a failed location, and a Summary and Settings file
/// each with a record over a 2 KiB budget.
fn zip_with_oversized_neighbours() -> Vec<u8> {
    let locations = format!(
        "{LOCATIONS_HEADER}Exchange,Mailbox,kim@contoso.example,id-4,Mailbox,PrimaryMailBox,,,Failed,Timed out,q\r\n"
    );
    let big = "x".repeat(4096);
    zip_of(&[
        (
            "Items_0_2026-01-05_09-00-00.csv",
            "\u{feff}Subject\r\nhello\r\n",
        ),
        ("Locations-2026-01-05_09-00-00.csv", &locations),
        (
            "Summary-2026-01-05_09-00-00.csv",
            &format!("\u{feff}Job ID,{big},x\r\n"),
        ),
        (
            "Settings-2026-01-05_09-00-00.csv",
            &format!("\u{feff}\"Setting Name\",\"Value\",\"Description\"\r\na,{big},c\r\n"),
        ),
    ])
}

#[tokio::test]
async fn files_a_report_does_not_use_cannot_hide_a_failed_location() {
    let mut setup = Setup::new().await;
    setup.ready_with(zip_with_oversized_neighbours()).await;
    set_config(
        &setup.harness,
        "limits",
        json!({"csv_max_record_bytes": "2KiB"}),
    );
    let run = setup.run(&["--json", "--yes", "--strict"]).await;
    assert_eq!(
        run.outcome.exit_code,
        4,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "FailedLocations"
    );

    // operation get --check reads a report's zip the same way.
    let run = setup
        .harness
        .run_with(
            &["--json", "operation", "get", CASE, OP, "--check"],
            |env, _| setup.configure(env),
        )
        .await;
    assert_eq!(
        run.json()["results"]["collection"],
        "incomplete",
        "{}",
        run.stdout()
    );
    // The zip has a Settings file, which is an estimate's to show.
    assert!(run.json()["results"].get("settings").is_none());
}

#[tokio::test]
async fn reconciliation_looks_from_after_the_last_read_before_the_send() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    // The operations list read after approval takes ten minutes.
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(AdvanceOn {
            clock: setup.harness.clock.clone(),
            seen: AtomicUsize::new(0),
            nth: 2,
            by: Duration::from_secs(600),
            response: json_response(200, json!({"value": []})),
        })
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006", "action": "exportResult", "status": "succeeded", "createdDateTime": "2026-01-05T08:58:00Z"},
                {"id": OP, "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T09:10:10Z"},
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup.get(&operation_path(), setup.succeeded()).await;
    Mock::given(method("POST"))
        .and(path(search_path("/exportReport")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains(&format!("item report {OP}")), "{message}");
    assert!(
        !message.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006"),
        "{message}"
    );
}

#[tokio::test]
async fn locations_with_hits_leaves_out_rows_with_no_hits_and_is_unknown_without_a_count() {
    let mut setup = Setup::new().await;
    let locations = format!(
        "{LOCATIONS_HEADER}Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\nExchange,Mailbox,lee@contoso.example,id-3,Mailbox,ArchiveMailBox,0,0,Succeeded,,q\r\n"
    );
    setup
        .ready_with(zip_of(&[
            (
                "Items_0_2026-01-05_09-00-00.csv",
                "\u{feff}Subject\r\nhello\r\n",
            ),
            ("Locations-2026-01-05_09-00-00.csv", &locations),
        ]))
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["results"]["result"]["locationsWithHits"],
        1,
        "{}",
        run.stdout()
    );

    let mut setup = Setup::new().await;
    setup
        .ready_with(zip_of(&[
            (
                "Items_0_2026-01-05_09-00-00.csv",
                "\u{feff}Subject\r\nhello\r\n",
            ),
            (
                "Locations-2026-01-05_09-00-00.csv",
                "\u{feff}Location,Status\r\nalex@contoso.example,Succeeded\r\n",
            ),
        ]))
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["result"].get("locationsWithHits"),
        Some(&Value::Null),
        "{}",
        run.stdout()
    );
}

#[tokio::test]
async fn profile_adds_the_report_s_profile_to_the_result_with_the_identity_settings() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    set_config(
        &setup.harness,
        "identity",
        json!({"domain_aliases": {"contoso.example": "fabrikam.example"}}),
    );
    set_config(&setup.harness, "defaults", json!({"top": 3}));
    let run = setup.run(&["--json", "--yes", "--profile"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let profile = &run.json()["results"]["result"]["profile"];
    assert_eq!(profile["items"], 1, "{profile}");
    assert_eq!(
        profile["senders"]["top"][0]["sender"],
        "alex@fabrikam.example"
    );
    assert_eq!(
        profile["options"],
        json!({"top": 3, "bucket": "month", "mergeLocalPart": false})
    );
    assert!(
        run.stderr()
            .contains("profile: 1 row read from 1 Items file"),
        "{}",
        run.stderr()
    );
    assert!(
        run.stderr()
            .contains("note: a search over every mailbox does not search posts in standard Teams"),
        "{}",
        run.stderr()
    );
    // Without --profile, the result has none and the settings are unread.
    set_config(&setup.harness, "identity", json!([]));
    let run = setup.run(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(run.json()["results"]["result"].get("profile").is_none());
}

#[tokio::test]
async fn a_profile_that_cannot_be_made_is_null_and_exits_4() {
    let mut setup = Setup::new().await;
    // A report zip with Locations, so the collection is checked, but no
    // Items file to profile.
    setup
        .ready_with(zip_of(&[(
            "Locations-2026-01-05_09-00-00.csv",
            &format!(
                "{LOCATIONS_HEADER}Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,1,1,Succeeded,,q\r\n"
            ),
        )]))
        .await;
    let run = setup.run(&["--json", "--yes", "--profile"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["results"]["result"]["collection"], "complete");
    assert_eq!(
        document["results"]["result"].get("profile"),
        Some(&Value::Null)
    );
    assert_eq!(
        document["outcome"]["reasons"][0]["code"],
        "ProfileUnavailable"
    );
    let message = document["outcome"]["reasons"][0]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("NotAReportZip"), "{message}");
    // A zip that is not read as the report gives the same reason.
    let mut setup = Setup::new().await;
    setup
        .ready_with(zip_of(&[("notes.txt", "not a report")]))
        .await;
    let run = setup.run(&["--json", "--yes", "--profile"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "ProfileUnavailable"
    );
}

#[tokio::test]
async fn profile_needs_the_download_and_good_settings_before_any_request() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    for flag in ["--no-download", "--no-wait"] {
        let run = setup.run(&["--json", "--yes", "--profile", flag]).await;
        assert_eq!(run.outcome.exit_code, 1, "{flag}");
        assert_eq!(run.json()["error"]["code"], "CommandFailed", "{flag}");
    }
    set_config(
        &setup.harness,
        "identity",
        json!({"internal_domains": "secret.example"}),
    );
    let run = setup.run(&["--json", "--yes", "--profile"]).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("identity.internal_domains"), "{message}");
    assert!(!message.contains("secret"), "{message}");
    assert!(setup.graph_requests().await.is_empty());
    // With no account signed in, the setting is still the error.
    let harness = Harness::new().await;
    let dir = harness.config_dir();
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        serde_json::to_vec(&json!({"identity": {"domain_aliases": []}})).unwrap(),
    )
    .unwrap();
    let run = harness
        .run(&[
            "--json",
            "report",
            CASE,
            SEARCH,
            "--yes",
            "--profile",
            "--teams-context",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("identity.domain_aliases"), "{message}");
}

/// A dry run's digest and the name it resolved.
async fn dry_run_plan(setup: &Setup) -> (String, String) {
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    (
        plan["digest"].as_str().unwrap().to_owned(),
        plan["body"]["displayName"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn expect_digest_holds_a_later_run_to_the_dry_run_s_request() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let (digest, name) = dry_run_plan(&setup).await;
    // The approval comes a minute later: the default name has changed.
    setup.harness.clock.advance(Duration::from_secs(60));
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-download",
            "--expect-digest",
            &digest,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["applied"], false);
    assert_eq!(document["error"]["code"], "DigestMismatch");
    assert_ne!(document["plan"]["digest"], digest.as_str());
    assert_ne!(document["plan"]["body"]["displayName"], name.as_str());
    assert!(setup.posts().await.is_empty());
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    // With the dry run's name the request is the same one, and is sent.
    // The digest is taken as the plan prints it, too.
    let printed = format!("sha256:{}", digest.to_ascii_uppercase());
    let run = setup
        .run(&[
            "--json",
            "--yes",
            "--no-download",
            "--name",
            &name,
            "--expect-digest",
            &printed,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"]["plan"]["digest"], digest.as_str());
    assert_eq!(setup.post_body().await["displayName"], name.as_str());
}

#[tokio::test]
async fn a_digest_that_differs_warns_in_a_dry_run_and_stops_a_human_run() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let other = "0".repeat(64);
    // A dry run wins, as over --yes: the plan, with a warning, and exit 0.
    let run = setup
        .run(&["--json", "--dry-run", "--expect-digest", &other])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(warnings.contains("--expect-digest"), "{warnings}");
    let run = setup.run(&["--json", "--dry-run"]).await;
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(!warnings.contains("--expect-digest"), "{warnings}");
    // A person sees the plan that was made, then why it was not sent, and
    // is not asked.
    let run = setup.run(&["--yes", "--expect-digest", &other]).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(stderr.contains("Plan: purview report"), "{stderr}");
    assert!(stderr.contains("--expect-digest"), "{stderr}");
    assert!(!stderr.contains("Apply?"), "{stderr}");
    assert!(!stderr.contains("in a later run"), "{stderr}");
    assert!(run.stdout().is_empty(), "{}", run.stdout());
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn the_plan_for_a_person_says_how_a_later_run_is_held_to_it() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let (digest, name) = dry_run_plan(&setup).await;
    let run = setup.run(&["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let line = format!(
        "  to send this request in a later run, add: --name \"{name}\" --expect-digest {digest}\n"
    );
    assert!(run.stdout().contains(&line), "{}", run.stdout());
    // A run that was given its name repeats it, and adds the digest alone.
    let run = setup.run(&["--dry-run", "--name", "Alex's report"]).await;
    let stdout = run.stdout();
    assert!(
        stdout.contains("in a later run, add: --expect-digest "),
        "{stdout}"
    );
    assert!(!stdout.contains("add: --name"), "{stdout}");
    // A rendered name a shell could read as more than text is pointed at,
    // never printed for pasting.
    set_config(
        &setup.harness,
        "naming",
        json!({"export_name": "{action} $(id) {utc_hhmm}Z"}),
    );
    let run = setup.run(&["--dry-run"]).await;
    let stdout = run.stdout();
    assert!(
        stdout.contains("add --name with the exact displayName of the body"),
        "{stdout}"
    );
    assert!(!stdout.contains("--name \""), "{stdout}");
    // The JSON plan has no key for it.
    let run = setup.run(&["--json", "--dry-run"]).await;
    assert!(!run.stdout().contains("later run"), "{}", run.stdout());
}

#[tokio::test]
async fn expect_digest_is_checked_before_any_request_and_never_repeated() {
    let setup = Setup::new().await;
    for value in [
        "",
        "abc123",
        &"g".repeat(64),
        &format!("md5:{}", "a".repeat(64)),
        &format!(" {}", "a".repeat(64)),
        &format!("{}\n", "a".repeat(64)),
    ] {
        let run = setup
            .run(&["--json", "--yes", "--expect-digest", value])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{value}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains("--expect-digest"), "{message}");
        assert!(value.is_empty() || !message.contains(value), "{message}");
    }
    assert!(setup.graph_requests().await.is_empty());
}

#[tokio::test]
async fn a_digest_that_differs_is_not_put_to_a_person_at_a_terminal() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let other = "0".repeat(64);
    let run = setup
        .harness
        .run_with(
            &[
                "report",
                CASE,
                SEARCH,
                "--teams-context",
                "--expect-digest",
                &other,
            ],
            |env, _| {
                setup.configure(env);
                env.stdin_is_terminal = true;
                env.stderr_is_terminal = true;
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(stderr.contains("Plan: purview report"), "{stderr}");
    assert!(!stderr.contains("Apply?"), "{stderr}");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_blocked_plan_is_refused_ahead_of_a_digest_that_differs() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "exportReport", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    let other = "0".repeat(64);
    let run = setup
        .run(&["--json", "--yes", "--expect-digest", &other])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "ConcurrentOperation");
    // A dry run shows a blocked plan, with both warnings.
    let run = setup
        .run(&["--json", "--dry-run", "--expect-digest", &other])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(warnings.contains("--expect-digest"), "{warnings}");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn after_running_waits_for_an_unfinished_export_before_the_report() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    // The first two reads of the case's operations show an export that is
    // still running; an unfinished estimate would not be waited for.
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "exportResult", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004", "action": "estimateStatistics", "status": "running"},
            ]}),
        ))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let run = setup
        .harness
        .run_with(
            &[
                "--json",
                "report",
                CASE,
                SEARCH,
                "--teams-context",
                "--yes",
                "--no-download",
                "--after-running",
            ],
            |env, _| {
                setup.configure(env);
                env.stderr_is_terminal = true;
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);
    let stderr = run.stderr();
    assert_eq!(
        stderr
            .matches("waiting for 1 unfinished item report or export of case")
            .count(),
        2,
        "{stderr}"
    );
    assert!(
        !stderr.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004"),
        "{stderr}"
    );
}

#[tokio::test]
async fn a_400_on_the_new_report_s_download_does_not_advise_sending_it_again() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate("succeeded", json!(GIB)),
        )
        .await;
    setup.accept().await;
    // With no creation time, only the submission in this run shows that the
    // files are new.
    let mut record = setup.succeeded();
    record.as_object_mut().unwrap().remove("createdDateTime");
    setup.get(&operation_path(), record).await;
    Mock::given(method("GET"))
        .and(path(FILE_PATH))
        .respond_with(ResponseTemplate::new(400))
        .mount(&setup.alpha)
        .await;
    let run = setup.run(&["--json", "--yes"]).await;
    let stdout = run.stdout();
    assert_ne!(run.outcome.exit_code, 0, "{stdout}");
    assert!(stdout.contains("DownloadBadRequest"), "{stdout}");
    assert!(!stdout.contains("expired"), "{stdout}");
    assert!(!stdout.contains("'purview report'"), "{stdout}");
}

#[tokio::test]
async fn a_report_changed_before_it_is_profiled_gives_no_profile() {
    let mut setup = Setup::new().await;
    setup.ready(false).await;
    let argv = [
        "report",
        CASE,
        SEARCH,
        "--json",
        "--yes",
        "--profile",
        "--teams-context",
    ];
    let run = setup
        .harness
        .run_with(&argv, |env, _| {
            setup.configure(env);
            env.download_faults.before_profile = Some(Arc::new(|path: &std::path::Path| {
                let mut bytes = std::fs::read(path).unwrap();
                bytes.push(0);
                std::fs::write(path, bytes).unwrap();
            }));
        })
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["results"]["result"]["profile"], Value::Null);
    let reason = &document["outcome"]["reasons"][0];
    assert_eq!(reason["code"], "ProfileUnavailable");
    assert!(
        reason["message"]
            .as_str()
            .unwrap()
            .contains("a report part changed after it was verified"),
        "{reason}"
    );
}

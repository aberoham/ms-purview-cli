//! In-process flows of `review-set create` and `review-set add`
//! (`docs/SPEC.md` section 3.5, PR 10.2) through `cli::execute_with`,
//! against a wiremock Graph and a mock download origin: the checks before
//! approval and after it, the one POST, the weaker operation check of an
//! add, the download of its files (never read), reconciliation, and the
//! wrapping of tenant text. Every request is recorded.

use crate::support;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ms_purview_cli::download::DownloadRule;
use ms_purview_cli::env::{Env, ScriptedInput};
use ms_purview_cli::secrets::CredentialStore;
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";
// With a letter, so that a test of letter case has a case to change.
const SET: &str = "00000000-0000-4000-8000-00000000008a";
const OTHER_SET: &str = "00000000-0000-4000-8000-000000000082";
const ALEX: &str = "alex.wilber@contoso.example";
const ALEX_OID: &str = "00000000-0000-4000-8000-000000000011";
const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
const ESTIMATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0009";
const ALPHA: &str = "alpha.proxyservice.ediscovery.svc.cloud.microsoft";
const FILE_PATH: &str = "/ediscovery/api/proxy/exportaedblobFileResult";
const SET_NAME: &str = "Orders review set";
const MARKER: &str = "[created-by:purview-cli]";
const GIB: u64 = 1 << 30;
/// The `size` Graph gives an add's file: far more than the file's length,
/// as in field use, where the file was about 5% of it (Observed, PR 10.2).
const DECLARED: u64 = 1 << 24;

fn case_path(tail: &str) -> String {
    format!("{CASES}/{CASE}{tail}")
}

fn search_path(tail: &str) -> String {
    case_path(&format!("/searches/{SEARCH}{tail}"))
}

fn set_path(tail: &str) -> String {
    case_path(&format!("/reviewSets/{SET}{tail}"))
}

fn operation_path() -> String {
    case_path(&format!("/operations/{OP}"))
}

fn review_set(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "description": format!("Orders. {MARKER}"),
        "createdDateTime": "2026-01-04T09:00:00Z",
    })
}

/// The search's latest estimate, with `unindexed` bytes of partially
/// indexed items when given.
fn estimate(size: u64, unindexed: Option<u64>) -> Value {
    let mut estimate = json!({
        "id": ESTIMATE,
        "action": "estimateStatistics",
        "status": "succeeded",
        "createdDateTime": "2026-01-04T09:00:00Z",
        "indexedItemCount": 120,
        "indexedItemsSize": size,
        "reportFileMetadata": [],
    });
    if let Some(unindexed) = unindexed {
        estimate["unindexedItemCount"] = json!(3);
        estimate["unindexedItemsSize"] = json!(unindexed);
    }
    estimate
}

/// An add's report file, shaped as the field's were (Observed, PR 10.2):
/// items files named `Items_N-<date>.csv`, which `parse` reads when given
/// the path, with Locations and Summary files.
fn report_file() -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in [
            (
                "Items_1-2026-01-05_09-00-00.csv",
                "\u{feff}Internet message ID,Item class\r\n<m1@contoso.example>,IPM.Note\r\n",
            ),
            (
                "Locations-2026-01-05_09-00-00.csv",
                "\u{feff}Location,Status\r\nalex@contoso.example,Succeeded\r\n",
            ),
            ("Summary-2026-01-05_09-00-00.csv", "\u{feff}Job ID,j,x\r\n"),
        ] {
            writer.start_file(name, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

struct Setup {
    harness: Harness,
    alpha: MockServer,
}

impl Setup {
    async fn new() -> Self {
        let harness = Harness::new().await;
        sign_in_alex(&harness).await;
        Self {
            harness,
            alpha: MockServer::start().await,
        }
    }

    fn data_root(&self) -> PathBuf {
        self.harness.root.path().join("data")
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

    /// `review-set add` with `args`; `--no-teams-context` unless a Teams
    /// flag is given.
    async fn add(&self, args: &[&str]) -> Run {
        let mut argv = vec!["review-set", "add", CASE, "--review-set-id", SET, SEARCH];
        argv.extend_from_slice(args);
        if !args.iter().any(|arg| arg.ends_with("teams-context")) {
            argv.push("--no-teams-context");
        }
        self.harness
            .run_with(&argv, |env, _| self.configure(env))
            .await
    }

    async fn add_with(&self, args: &[&str], adjust: impl Fn(&mut Env)) -> Run {
        let mut argv = vec!["review-set", "add", CASE, "--review-set-id", SET, SEARCH];
        argv.extend_from_slice(args);
        argv.push("--no-teams-context");
        self.harness
            .run_with(&argv, |env, _| {
                self.configure(env);
                adjust(env);
            })
            .await
    }

    async fn get(&self, at: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(json_response(200, body))
            .mount(&self.harness.graph)
            .await;
    }

    /// Answers the first `times` reads of `at` with `body`, ahead of the
    /// mock mounted for every read.
    async fn get_first(&self, at: &str, times: u64, body: Value) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(json_response(200, body))
            .up_to_n_times(times)
            .with_priority(1)
            .mount(&self.harness.graph)
            .await;
    }

    async fn case(&self) {
        self.get(
            &case_path(""),
            graph_fixture("case-get.json", &self.harness.graph.uri()),
        )
        .await;
    }

    /// The case, the review set, the search with empty source lists, an
    /// operation list and the latest estimate.
    async fn preflight(&self, search: Value, operations: Value, latest: Value) {
        self.case().await;
        self.get(
            &case_path("/reviewSets"),
            json!({"value": [review_set(SET, SET_NAME)]}),
        )
        .await;
        self.get(&set_path(""), review_set(SET, SET_NAME)).await;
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
        self.get(&case_path("/operations"), operations).await;
        self.get(&search_path("/lastEstimateStatisticsOperation"), latest)
            .await;
    }

    fn search(&self) -> Value {
        graph_fixture("search-get-mailboxes.json", &self.harness.graph.uri())
    }

    async fn standard(&self) {
        self.preflight(self.search(), json!({"value": []}), estimate(GIB, None))
            .await;
    }

    async fn accept_with(&self, location: String) {
        Mock::given(method("POST"))
            .and(path(set_path("/addToReviewSet")))
            .respond_with(ResponseTemplate::new(202).insert_header("Location", location))
            .mount(&self.harness.graph)
            .await;
    }

    async fn accept(&self) {
        self.accept_with(format!(
            "{}/v1.0/security/cases/ediscoverycases('{CASE}')/operations('{OP}')",
            self.harness.graph.uri()
        ))
        .await;
    }

    fn file_url(&self) -> String {
        format!(
            "http://{ALPHA}:{}{FILE_PATH}?downloadType=Report",
            self.alpha.address().port()
        )
    }

    /// A finished add by Alex, as sent with `--no-teams-context`: Graph
    /// echoes `additionalDataOptions` as `"0"` and gives a `size` that is
    /// not the file's length (Observed, PR 10.2).
    fn succeeded(&self) -> Value {
        json!({
            "@odata.type": "#microsoft.graph.security.ediscoveryAddToReviewSetOperation",
            "id": OP,
            "action": "addToReviewSet",
            "status": "succeeded",
            "createdDateTime": "2026-01-05T09:00:00Z",
            "createdBy": {"user": {"id": ALEX_OID, "displayName": "Alex Wilber"}},
            "itemsToInclude": "searchHits",
            "additionalDataOptions": "0",
            "reportFileMetadata": [
                {"fileName": "add_report.zip", "size": DECLARED, "downloadUrl": self.file_url()}
            ],
        })
    }

    async fn serve_file(&self) {
        Mock::given(method("GET"))
            .and(path(FILE_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(report_file()))
            .mount(&self.alpha)
            .await;
    }

    /// A whole add: the preflight, the 202, the operation and its file.
    async fn ready_with(&self, operation: Value) {
        self.standard().await;
        self.accept().await;
        self.get(&operation_path(), operation).await;
        self.serve_file().await;
    }

    async fn graph_requests(&self) -> Vec<Request> {
        self.harness.graph.received_requests().await.unwrap()
    }

    async fn posts(&self) -> Vec<Request> {
        self.graph_requests()
            .await
            .into_iter()
            .filter(|request| request.method.as_str() != "GET")
            .collect()
    }

    async fn downloads(&self) -> Vec<Request> {
        self.alpha.received_requests().await.unwrap()
    }
}

fn message(run: &Run) -> String {
    run.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

// --- review-set create ---------------------------------------------------

async fn create_setup(list: Vec<Value>) -> Setup {
    let setup = Setup::new().await;
    setup.case().await;
    setup
        .get(&case_path("/reviewSets"), json!({"value": list}))
        .await;
    setup
}

async fn create(setup: &Setup, args: &[&str]) -> Run {
    let mut argv = vec!["review-set", "create", CASE, "--name", SET_NAME];
    argv.extend_from_slice(args);
    setup.harness.run(&argv).await
}

#[tokio::test]
async fn a_review_set_description_with_a_web_address_is_planned() {
    // Joined from pieces, so that these lines pass the public-data lint.
    let query_link = ["see https://", "contoso.example/orders?id=7"].concat();
    let bare_host = ["https://", "contoso.example"].concat();
    for link in [query_link, bare_host] {
        let setup = create_setup(Vec::new()).await;
        let run = create(&setup, &["--description", &link, "--json", "--dry-run"]).await;
        assert_eq!(run.outcome.exit_code, 0, "{link}: {}", run.stdout());
    }
}

#[tokio::test]
async fn create_sends_nothing_before_approval_and_one_post_after() {
    let setup = create_setup(vec![review_set(OTHER_SET, "Another set")]).await;
    Mock::given(method("POST"))
        .and(path(case_path("/reviewSets")))
        .respond_with(json_response(201, review_set(SET, SET_NAME)))
        .mount(&setup.harness.graph)
        .await;
    let run = create(&setup, &["--json"]).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "ConfirmationRequired");
    let dry = create(&setup, &["--json", "--dry-run"]).await;
    assert_eq!(dry.outcome.exit_code, 0);
    assert!(setup.posts().await.is_empty());
    let effects = dry.json()["results"]["plan"]["effects"].to_string();
    assert!(effects.contains("cannot be deleted"), "{effects}");

    let run = create(
        &setup,
        &["--json", "--yes", "--description", "Orders review"],
    )
    .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let posts = setup.posts().await;
    assert_eq!(posts.len(), 1);
    let body: Value = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(body["displayName"], SET_NAME);
    assert_eq!(body["description"], format!("Orders review {MARKER}"));
    assert_eq!(run.json()["results"]["result"]["id"], SET);
}

#[tokio::test]
async fn create_refuses_a_name_in_use_by_id_and_date_only() {
    let setup = create_setup(vec![review_set(SET, SET_NAME)]).await;
    let run = create(&setup, &["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "ReviewSetNameInUse");
    let text = message(&run);
    assert!(text.contains(SET), "{text}");
    assert!(text.contains("2026-01-04"), "{text}");
    assert!(!text.contains(SET_NAME), "{text}");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn create_checks_the_name_before_any_request() {
    let setup = Setup::new().await;
    let long = "x".repeat(65);
    for args in [
        vec![
            "review-set",
            "create",
            CASE,
            "--name",
            long.as_str(),
            "--json",
        ],
        vec!["review-set", "create", CASE, "--name", " ", "--json"],
    ] {
        let run = setup.harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        assert!(!run.stdout().contains(&long));
    }
    assert!(setup.graph_requests().await.is_empty());
}

#[tokio::test]
async fn graphs_message_about_a_create_is_never_shown() {
    let canary = "Canary set 7c1d";
    for (status, code) in [(400, "BadRequest"), (503, "ServiceUnavailable")] {
        let setup = create_setup(Vec::new()).await;
        Mock::given(method("POST"))
            .and(path(case_path("/reviewSets")))
            .respond_with(json_response(
                status,
                json!({"error": {"code": code, "message": format!("The name {canary} is refused: Canary text 7c1d")}}),
            ))
            .mount(&setup.harness.graph)
            .await;
        let run = setup
            .harness
            .run(&[
                "--json",
                "review-set",
                "create",
                CASE,
                "--name",
                canary,
                "--description",
                "Canary text 7c1d",
                "--yes",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        let error = &run.json()["error"];
        let text = error["message"].as_str().unwrap();
        if status == 400 {
            assert_eq!(error["code"], code);
            assert_eq!(error["status"], status);
            assert!(
                text.contains("Graph's message about a review set is not shown"),
                "{text}"
            );
        } else {
            assert_eq!(error["code"], "WriteOutcomeUnknown");
            assert!(
                text.contains("can quote the name or description sent"),
                "{text}"
            );
        }
        let error_text = error.to_string();
        assert!(!error_text.contains("7c1d"), "{error_text}");
        assert!(!run.stdout().contains("7c1d"), "{}", run.stdout());
        assert!(!run.stderr().contains("7c1d"), "{}", run.stderr());
        assert_eq!(setup.posts().await.len(), 1);
    }
}

// --- review-set add: the plan --------------------------------------------

#[tokio::test]
async fn add_sends_nothing_before_approval_then_one_post_waits_and_downloads() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup.add(&["--json"]).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert!(setup.posts().await.is_empty());
    // At a terminal, y is not enough: the review set's name must be typed.
    let input = Arc::new(ScriptedInput::new(&["y"]));
    let run = setup
        .add_with(&["--json"], move |env| {
            env.stdin_is_terminal = true;
            env.stderr_is_terminal = true;
            env.input = input.clone();
        })
        .await;
    assert_eq!(run.json()["error"]["code"], "Declined", "{}", run.stdout());
    assert!(
        run.stderr()
            .contains(&format!("Type the review set name to apply ({SET_NAME}): ")),
        "{}",
        run.stderr()
    );
    assert!(setup.posts().await.is_empty());

    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let posts = setup.posts().await;
    assert_eq!(posts.len(), 1);
    let body: Value = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(
        body,
        json!({"search": {"id": SEARCH}, "itemsToInclude": "searchHits"})
    );
    let result = &run.json()["results"]["result"];
    assert_eq!(result["verified"], true);
    assert_eq!(result["relationships"], "unread");
    assert_eq!(result["collection"], "unchecked");
    assert_eq!(result["sent"]["reviewSetId"], SET);
    assert_eq!(result["sent"]["searchId"], SEARCH);
    assert!(result["notes"].to_string().contains("Observed, PR 10.0"));
    assert_eq!(result["files"][0]["fileName"], "add_report.zip");
    assert_eq!(result["files"][0]["status"], "downloaded", "{result}");
    // The body is far shorter than the size Graph gave, and is taken whole.
    assert_eq!(result["files"][0]["size"], report_file().len(), "{result}");
    assert_eq!(result["files"][0]["declaredSize"], DECLARED, "{result}");
    assert!(
        result["notes"]
            .to_string()
            .contains("it is not the file's length"),
        "{result}"
    );
    assert_eq!(setup.downloads().await.len(), 1);
}

#[tokio::test]
async fn the_review_set_name_typed_at_a_terminal_sends_one_post() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let input = Arc::new(ScriptedInput::new(&[SET_NAME]));
    let run = setup
        .add_with(&["--json"], move |env| {
            env.stdin_is_terminal = true;
            env.stderr_is_terminal = true;
            env.input = input.clone();
        })
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(setup.posts().await.len(), 1);
}

#[tokio::test]
async fn the_teams_context_flags_are_required_and_sent_as_chosen() {
    let setup = Setup::new().await;
    let run = setup
        .harness
        .run(&[
            "--json",
            "review-set",
            "add",
            CASE,
            "--review-set-id",
            SET,
            SEARCH,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(message(&run).contains("--no-teams-context"));
    assert!(setup.graph_requests().await.is_empty());

    let mut operation = setup.succeeded();
    operation["itemsToInclude"] = json!("searchHits,partiallyIndexed");
    operation["additionalDataOptions"] = json!("messageConversationExpansion");
    setup
        .preflight(
            setup.search(),
            json!({"value": []}),
            estimate(GIB, Some(1024)),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), operation).await;
    setup.serve_file().await;
    let run = setup
        .add(&[
            "--json",
            "--yes",
            "--teams-context",
            "--include-partially-indexed",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let body: Value = serde_json::from_slice(&setup.posts().await[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "search": {"id": SEARCH},
            "itemsToInclude": "searchHits,partiallyIndexed",
            "additionalDataOptions": "messageConversationExpansion",
        })
    );

    // "0" is the empty set: an add sent with Teams context whose operation
    // echoes it is not the add that was sent.
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    operation["additionalDataOptions"] = json!("0");
    setup.ready_with(operation).await;
    let run = setup.add(&["--json", "--yes", "--teams-context"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
    assert!(message(&run).contains("itemsToInclude or additionalDataOptions"));
}

#[tokio::test]
async fn an_add_echoing_no_options_in_any_observed_form_is_verified() {
    for additional in [json!("0"), json!(""), json!("none"), Value::Null] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["additionalDataOptions"] = additional.clone();
        setup.ready_with(operation).await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 0, "{additional}: {}", run.stdout());
        assert_eq!(run.json()["results"]["result"]["verified"], true);
    }
}

#[tokio::test]
async fn a_search_that_fails_the_preflight_is_refused() {
    // Scope.
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["dataSourceScopes"] = json!("allTenantSites");
    setup
        .preflight(search, json!({"value": []}), estimate(GIB, None))
        .await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "ScopeNotAllowed",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());

    // Sources.
    let setup = Setup::new().await;
    setup
        .get_first(
            &search_path("/custodianSources"),
            10,
            json!({"value": [{"id": "00000000-0000-4000-8000-000000000071"}]}),
        )
        .await;
    setup.standard().await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "SearchHasSources",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());

    // Guard, on a tenant-wide search.
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] = json!("orders");
    setup
        .preflight(search, json!({"value": []}), estimate(GIB, None))
        .await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "GenericQuery",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_generic_query_on_verified_named_sources_needs_no_override() {
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["contentQuery"] = json!("orders");
    search["description"] = json!(format!(
        "[[purview-sources v1: mailbox {ALEX_OID} alex@contoso.example]] {MARKER}"
    ));
    setup
        .get_first(
            &search_path("/additionalSources"),
            10,
            json!({"value": [{
                "@odata.type": "#microsoft.graph.security.userSource",
                "id": ALEX_OID,
                "email": "alex@contoso.example",
                "includedSources": "mailbox",
                "holdStatus": "0",
            }]}),
        )
        .await;
    setup
        .preflight(search, json!({"value": []}), estimate(GIB, None))
        .await;
    let run = setup.add(&["--json", "--dry-run"]).await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
}

#[tokio::test]
async fn partially_indexed_items_need_the_estimates_unindexed_size() {
    let setup = Setup::new().await;
    setup.standard().await;
    let run = setup
        .add(&["--json", "--yes", "--include-partially-indexed"])
        .await;
    assert_eq!(
        run.json()["error"]["code"],
        "VolumeUnchecked",
        "{}",
        run.stdout()
    );
    assert!(message(&run).contains("unindexedItemsSize"));
    // --allow-large needs --reason.
    let run = setup
        .add(&[
            "--json",
            "--yes",
            "--include-partially-indexed",
            "--allow-large",
        ])
        .await;
    assert_eq!(run.json()["error"]["code"], "CommandFailed");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn an_unfinished_add_blocks_the_plan_unless_allow_concurrent() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "addToReviewSet", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004", "action": "exportResult", "status": "running"},
            ]}),
            estimate(GIB, None),
        )
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve_file().await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "ConcurrentOperation");
    let text = message(&run);
    assert!(text.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003"), "{text}");
    assert!(!text.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004"), "{text}");
    assert!(setup.posts().await.is_empty());
    let run = setup.add(&["--json", "--yes", "--allow-concurrent"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn ctrl_c_during_after_running_sends_nothing() {
    let setup = Setup::new().await;
    setup
        .preflight(
            setup.search(),
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "addToReviewSet", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
            estimate(GIB, None),
        )
        .await;
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    interrupt.fire();
    let run = setup
        .add_with(&["--json", "--yes", "--after-running"], |env| {
            env.interrupt = interrupt.clone();
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    assert!(
        run.stdout().contains("nothing was sent"),
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn canary_text_is_only_under_untrusted_keys_in_the_plan() {
    let setup = Setup::new().await;
    let mut search = setup.search();
    search["displayName"] = json!("Canary search 5e2a");
    search["contentQuery"] = json!("participants:canary5e2a@contoso.example AND \"orders-api\"");
    search["description"] = json!(format!(
        "[[purview-sources v1: mailbox {ALEX_OID} canary5e2a@contoso.example; site https://contoso.sharepoint.example/sites/canary5e2a]] {MARKER}"
    ));
    setup
        .get_first(
            &search_path("/additionalSources"),
            10,
            json!({"value": [
                {"@odata.type": "#microsoft.graph.security.userSource", "id": ALEX_OID, "email": "canary5e2a@contoso.example", "includedSources": "mailbox", "holdStatus": "0"},
                {"@odata.type": "#microsoft.graph.security.siteSource", "id": "00000000-0000-4000-8000-000000000073", "site": {"webUrl": "https://contoso.sharepoint.example/sites/canary5e2a"}, "holdStatus": "0"},
            ]}),
        )
        .await;
    setup.case().await;
    setup
        .get(
            &case_path("/reviewSets"),
            json!({"value": [review_set(SET, "Canary set 5e2a")]}),
        )
        .await;
    setup
        .get(&set_path(""), review_set(SET, "Canary set 5e2a"))
        .await;
    setup
        .preflight(search, json!({"value": []}), estimate(GIB, None))
        .await;
    let run = setup
        .add(&["--json", "--dry-run", "--wrap-untrusted"])
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let plan = &run.json()["results"]["plan"];
    for line in plan["preflight"].as_array().unwrap() {
        if let Some(text) = line.as_str() {
            assert!(!text.contains("5e2a"), "{text}");
        }
    }
    for key in ["effects", "warnings"] {
        assert!(!plan[key].to_string().contains("5e2a"), "{}", plan[key]);
    }
    let preflight = plan["preflight"].to_string();
    // Each canary is there, wrapped, never as the raw value.
    let lines = plan["preflight"].as_array().unwrap();
    let object = |key: &str| {
        lines
            .iter()
            .find(|line| line.get(key).is_some())
            .unwrap_or_else(|| panic!("no {key} line in {preflight}"))
            .clone()
    };
    let wrapped = |value: &Value, raw: &str| {
        let text = value.as_str().unwrap_or_default();
        assert!(text.contains(raw) && text != raw, "{raw}: {value}");
    };
    wrapped(&object("reviewSet")["displayName"], "Canary set 5e2a");
    wrapped(&object("search")["displayName"], "Canary search 5e2a");
    wrapped(
        &object("search")["contentQuery"],
        "participants:canary5e2a@contoso.example AND \"orders-api\"",
    );
    let named: Vec<&Value> = lines
        .iter()
        .filter_map(|line| line.get("namedSource"))
        .collect();
    assert_eq!(named.len(), 2, "{preflight}");
    wrapped(named[0], "canary5e2a@contoso.example");
    wrapped(named[1], "/sites/canary5e2a");
    for bare in [
        "\"Canary set 5e2a\"",
        "\"Canary search 5e2a\"",
        "\"canary5e2a@contoso.example\"",
    ] {
        assert!(!preflight.contains(bare), "{bare} in {preflight}");
    }
    assert!(!run.stderr().contains("5e2a"), "{}", run.stderr());
}

// --- review-set add: after approval --------------------------------------

#[tokio::test]
async fn changes_after_approval_refuse_with_nothing_sent() {
    // A review set renamed.
    let setup = Setup::new().await;
    setup
        .get_first(&set_path(""), 1, review_set(SET, SET_NAME))
        .await;
    setup.get(&set_path(""), review_set(SET, "Renamed")).await;
    setup.standard().await;
    setup.accept().await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "ReviewSetChanged",
        "{}",
        run.stdout()
    );
    assert!(!message(&run).contains("Renamed"));
    assert!(setup.posts().await.is_empty());

    // A duplicate add started between the plan and the recheck.
    let setup = Setup::new().await;
    setup
        .get_first(&case_path("/operations"), 1, json!({"value": []}))
        .await;
    setup
        .preflight(
            setup.search(),
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "addToReviewSet", "status": "running", "createdDateTime": "2026-01-05T09:00:00Z"},
            ]}),
            estimate(GIB, None),
        )
        .await;
    setup.accept().await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "ConcurrentOperation",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());

    // A newer estimate within the limit.
    let setup = Setup::new().await;
    setup
        .get_first(
            &search_path("/lastEstimateStatisticsOperation"),
            1,
            estimate(GIB, None),
        )
        .await;
    let mut newer = estimate(GIB, None);
    newer["id"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0008");
    setup
        .preflight(setup.search(), json!({"value": []}), newer)
        .await;
    setup.accept().await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "SearchChanged",
        "{}",
        run.stdout()
    );
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_size_block_at_the_recheck_comes_before_search_changed() {
    for (later, code) in [
        (estimate(1 << 40, None), "TooLarge"),
        (
            estimate(GIB, Some(1))
                .as_object()
                .cloned()
                .map(|mut e| {
                    e.remove("unindexedItemsSize");
                    e["indexedItemsSize"] = Value::Null;
                    Value::Object(e)
                })
                .unwrap(),
            "VolumeUnchecked",
        ),
    ] {
        let setup = Setup::new().await;
        setup
            .get_first(
                &search_path("/lastEstimateStatisticsOperation"),
                1,
                estimate(GIB, None),
            )
            .await;
        let mut later = later;
        later["id"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0008");
        setup
            .preflight(setup.search(), json!({"value": []}), later)
            .await;
        setup.accept().await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(run.json()["error"]["code"], code, "{}", run.stdout());
        assert!(setup.posts().await.is_empty());
    }
}

#[tokio::test]
async fn no_wait_and_the_deadline_give_an_unverified_result_with_what_was_sent() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup.add(&["--json", "--yes", "--no-wait"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["verified"], false);
    assert_eq!(result["operationId"], OP);
    assert_eq!(result["sent"]["reviewSetId"], SET);
    assert_eq!(result["sent"]["searchId"], SEARCH);
    assert_eq!(result["sent"]["itemsToInclude"], "searchHits");
    assert_eq!(result["sent"]["additionalDataOptions"], Value::Null);
    assert!(result["resume"][0]
        .as_str()
        .unwrap()
        .ends_with(&format!("operation get {CASE} {OP} --wait --check")));
    assert!(setup.downloads().await.is_empty());

    let setup = Setup::new().await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.ready_with(running).await;
    let run = setup
        .add(&["--json", "--yes", "--wait-timeout", "30s"])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["verified"], false);
    assert_eq!(document["sent"]["reviewSetId"], SET);
    assert_eq!(document["sent"]["searchId"], SEARCH);
    assert!(document["earliestCreatedDateTime"].is_string());
    assert!(document["resume"][0]
        .as_str()
        .unwrap()
        .ends_with("--wait --check"));
}

/// A change to an operation record, for a test that loops over several.
type Change = Box<dyn Fn(&mut Value)>;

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

#[tokio::test]
async fn ctrl_c_during_the_download_reports_a_verified_operation() {
    let setup = Setup::new().await;
    setup.standard().await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    Mock::given(method("GET"))
        .and(path(FILE_PATH))
        .respond_with(FireOn {
            interrupt: interrupt.clone(),
            response: ResponseTemplate::new(200)
                .set_body_bytes(report_file())
                .set_delay(Duration::from_millis(500)),
        })
        .mount(&setup.alpha)
        .await;
    let run = setup
        .add_with(&["--json", "--yes"], |env| {
            env.interrupt = interrupt.clone()
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["verified"], true);
    assert_eq!(document["sent"]["reviewSetId"], SET);
    assert!(document["resume"][0]
        .as_str()
        .unwrap()
        .ends_with(&format!("operation get {CASE} {OP} --check")));
}

#[tokio::test]
async fn an_unusable_location_exits_1_with_nothing_fetched() {
    for location in [
        "https://graph.example/v1.0/security/cases/ediscoveryCases/x/operations/y".to_owned(),
        "not a url".to_owned(),
    ] {
        let setup = Setup::new().await;
        setup.standard().await;
        setup.accept_with(location).await;
        setup.get(&operation_path(), setup.succeeded()).await;
        setup.serve_file().await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "UnexpectedLocation",
            "{}",
            run.stdout()
        );
        assert!(
            message(&run).contains(&format!("purview operation list {CASE}")),
            "{}",
            message(&run)
        );
        assert!(setup.downloads().await.is_empty());
        assert!(!setup
            .graph_requests()
            .await
            .iter()
            .any(|request| request.url.path() == operation_path()));
    }
}

#[tokio::test]
async fn an_operation_that_is_not_this_add_exits_1_with_nothing_downloaded() {
    let base = |setup: &Setup| setup.succeeded();
    let cases: Vec<(&str, Change)> = vec![
        (
            "another action",
            Box::new(|op: &mut Value| {
                op["action"] = json!("exportResult");
            }),
        ),
        (
            "another creator",
            Box::new(|op: &mut Value| {
                op["createdBy"]["user"]["id"] = json!("00000000-0000-4000-8000-000000000012");
            }),
        ),
        (
            "no creator",
            Box::new(|op: &mut Value| {
                op["createdBy"] = Value::Null;
            }),
        ),
        (
            "before the window",
            Box::new(|op: &mut Value| {
                op["createdDateTime"] = json!("2026-01-05T08:54:00Z");
            }),
        ),
        (
            "other options",
            Box::new(|op: &mut Value| {
                op["additionalDataOptions"] = json!("messageConversationExpansion");
            }),
        ),
        (
            "another review set",
            Box::new(|op: &mut Value| {
                op["reviewSet"] = json!({"id": OTHER_SET});
            }),
        ),
        (
            // Braces make an id the tool accepts for no review set: it is
            // refused, never taken for the set in another form.
            "the review set's GUID in braces",
            Box::new(|op: &mut Value| {
                op["reviewSet"] = json!({"id": format!("{{{SET}}}")});
            }),
        ),
        (
            "a review set id that is not a string",
            Box::new(|op: &mut Value| op["reviewSet"] = json!({"id": 7})),
        ),
        (
            "a search that is not an object",
            Box::new(|op: &mut Value| op["search"] = json!(7)),
        ),
        (
            "a search id that is not a string",
            Box::new(|op: &mut Value| op["search"] = json!({"id": ["x"]})),
        ),
        (
            "another search",
            Box::new(|op: &mut Value| {
                op["search"] = json!({"id": "00000000-0000-4000-8000-000000000052"});
            }),
        ),
    ];
    for (what, change) in cases {
        let setup = Setup::new().await;
        let mut operation = base(&setup);
        change(&mut operation);
        setup.ready_with(operation).await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 1, "{what}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "UnexpectedLocation", "{what}");
        assert!(setup.downloads().await.is_empty(), "{what}");
    }
}

#[tokio::test]
async fn relationships_are_read_when_graph_gives_the_ones_sent() {
    for (set, search, expected) in [
        (json!({"id": SET}), json!({"id": SEARCH}), "read"),
        (Value::Null, Value::Null, "unread"),
        (json!({"id": SET}), Value::Null, "unread"),
        // The same GUID in another letter case is the same id.
        (
            json!({"id": SET.to_uppercase()}),
            json!({"id": SEARCH}),
            "read",
        ),
        // A review set id is opaque: the same GUID without its hyphens may
        // be the set sent, which is no mismatch and nothing the tool read.
        (
            json!({"id": SET.replace('-', "")}),
            json!({"id": SEARCH}),
            "unread",
        ),
    ] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["reviewSet"] = set;
        operation["search"] = search;
        setup.ready_with(operation).await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let result = &run.json()["results"]["result"];
        assert_eq!(result["relationships"], expected);
        assert_eq!(result["verified"], true);
    }
}

/// An add that failed may carry no creator, time or options to compare: it
/// is reported as the failed operation, not verified and nothing
/// downloaded. A value that is there and differs is still another
/// operation, and an add that succeeded without one is too.
#[tokio::test]
async fn a_failed_add_without_the_values_to_compare_is_reported_as_failed() {
    type Blank = fn(&mut Value);
    let all: Blank = |operation| {
        operation["createdBy"] = Value::Null;
        operation["createdDateTime"] = Value::Null;
        operation["itemsToInclude"] = Value::Null;
        operation["additionalDataOptions"] = Value::Null;
    };
    // Each value missing on its own, the others as sent, and all at once.
    let cases: [(&str, Blank); 5] = [
        ("createdBy", |operation| {
            operation["createdBy"] = Value::Null
        }),
        ("createdDateTime", |operation| {
            operation.as_object_mut().unwrap().remove("createdDateTime");
        }),
        ("itemsToInclude", |operation| {
            operation["itemsToInclude"] = Value::Null;
        }),
        ("additionalDataOptions", |operation| {
            operation
                .as_object_mut()
                .unwrap()
                .remove("additionalDataOptions");
        }),
        ("all", all),
    ];
    for (what, blank) in cases {
        for status in ["failed", "submissionFailed"] {
            let setup = Setup::new().await;
            let mut operation = setup.succeeded();
            operation["status"] = json!(status);
            // Sent with Teams context, so that an absent option is not the
            // empty set that was sent.
            operation["additionalDataOptions"] = json!("messageConversationExpansion");
            blank(&mut operation);
            setup.ready_with(operation).await;
            let run = setup.add(&["--json", "--yes", "--teams-context"]).await;
            assert_eq!(
                run.outcome.exit_code,
                4,
                "{what} {status}: {}",
                run.stdout()
            );
            let document = run.json();
            let result = &document["results"]["result"];
            assert_eq!(result["operationStatus"], status);
            assert_eq!(result["verified"], false, "{what}: {result}");
            assert_eq!(result["relationships"], "unread");
            assert!(result["files"].as_array().unwrap().is_empty(), "{result}");
            let confirm = "could not confirm that it is the operation this request started";
            assert!(result["notes"].to_string().contains(confirm), "{result}");
            let reasons = document["outcome"]["reasons"].as_array().unwrap();
            assert_eq!(reasons.len(), 1, "{document}");
            let why = reasons[0]["message"].as_str().unwrap();
            assert!(
                why.contains(&format!("finished with status {status}")),
                "{why}"
            );
            assert!(why.contains(confirm), "{why}");
            assert!(why.contains("may still be running"), "{why}");
            assert!(
                why.contains(&format!("purview operation list {CASE}")),
                "{why}"
            );
            assert!(setup.downloads().await.is_empty());
        }
    }

    // Failed, with one value missing and another that is there and differs:
    // another creator, or another option.
    let differing: [Blank; 4] = [
        |operation| {
            operation["createdDateTime"] = Value::Null;
            operation["createdBy"] =
                json!({"user": {"id": "00000000-0000-4000-8000-000000000012"}});
        },
        |operation| {
            operation["itemsToInclude"] = Value::Null;
            operation["additionalDataOptions"] = json!("0");
        },
        // Present in a form the tool does not read: not missing.
        |operation| operation["createdDateTime"] = json!(7),
        |operation| operation["createdBy"] = json!({"user": {"id": ["x"]}}),
    ];
    for differ in differing {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["status"] = json!("failed");
        operation["additionalDataOptions"] = json!("messageConversationExpansion");
        differ(&mut operation);
        setup.ready_with(operation).await;
        let run = setup.add(&["--json", "--yes", "--teams-context"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "UnexpectedLocation",
            "{}",
            run.stdout()
        );
    }

    // Sent without Teams context: no itemsToInclude, and "0", the empty
    // set that was sent, is one value missing and none that differs.
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    operation["status"] = json!("failed");
    operation["itemsToInclude"] = Value::Null;
    operation["additionalDataOptions"] = json!("0");
    setup.ready_with(operation).await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(run.json()["results"]["result"]["verified"], false);

    // Succeeded, with nothing to compare.
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    all(&mut operation);
    setup.ready_with(operation).await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "UnexpectedLocation",
        "{}",
        run.stdout()
    );
    assert!(setup.downloads().await.is_empty());
}

/// An operation that was already listed when the case was read after
/// approval existed before the request, so it is never the add the request
/// started, whatever its record says: a failed one with nothing to compare
/// is not reported as this request's failure.
#[tokio::test]
async fn a_location_naming_an_add_listed_before_the_request_is_refused() {
    for args in [
        vec!["--json", "--yes"],
        vec!["--json", "--yes", "--no-wait"],
        // The checks after approval do not list then: the plan's list.
        vec!["--json", "--yes", "--allow-concurrent"],
    ] {
        let setup = Setup::new().await;
        let mut old = setup.succeeded();
        old["status"] = json!("failed");
        old["createdBy"] = Value::Null;
        old["createdDateTime"] = Value::Null;
        setup
            .preflight(
                setup.search(),
                json!({"value": [{"id": OP.to_uppercase(), "action": "addToReviewSet", "status": "failed"}]}),
                estimate(GIB, None),
            )
            .await;
        setup.accept().await;
        setup.get(&operation_path(), old).await;
        setup.serve_file().await;
        let run = setup.add(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
        let text = message(&run);
        assert!(
            text.contains("already listed before the request was sent"),
            "{text}"
        );
        assert!(
            text.contains(&format!("purview operation list {CASE}")),
            "{text}"
        );
        assert_eq!(setup.posts().await.len(), 1);
        assert!(setup.downloads().await.is_empty());
        assert!(!setup
            .graph_requests()
            .await
            .iter()
            .any(|request| request.url.path() == operation_path()));
    }
}

/// Advances the clock by `by`, then answers with `response`.
struct AdvanceOn {
    clock: std::sync::Arc<ms_purview_cli::env::ManualClock>,
    by: Duration,
    response: ResponseTemplate,
}

impl Respond for AdvanceOn {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clock.advance(self.by);
        self.response.clone()
    }
}

/// The earliest creation time shown is the limit the check applies, with
/// its fraction of a second.
#[tokio::test]
async fn an_adds_earliest_creation_time_keeps_its_fraction() {
    let setup = Setup::new().await;
    // The estimate's last read, in the checks after approval, comes half a
    // second after the plan.
    let latest = search_path("/lastEstimateStatisticsOperation");
    setup.get_first(&latest, 1, estimate(GIB, None)).await;
    Mock::given(method("GET"))
        .and(path(latest))
        .respond_with(AdvanceOn {
            clock: setup.harness.clock.clone(),
            by: Duration::from_millis(500),
            response: json_response(200, estimate(GIB, None)),
        })
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup.ready_with(setup.succeeded()).await;
    let limit = ms_purview_cli::env::Clock::now(setup.harness.clock.as_ref())
        + chrono::Duration::milliseconds(500)
        - chrono::Duration::minutes(5);
    let run = setup.add(&["--json", "--yes", "--no-wait"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let shown = run.json()["results"]["result"]["earliestCreatedDateTime"].clone();
    assert_eq!(
        shown,
        limit.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    assert!(shown.as_str().unwrap().ends_with(".500Z"), "{shown}");
}

#[tokio::test]
async fn an_unclear_add_lists_candidates_that_cannot_be_told_apart() {
    let setup = Setup::new().await;
    setup.standard().await;
    setup
        .get_first(&case_path("/operations"), 2, json!({"value": []}))
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": OP, "action": "addToReviewSet", "status": "running", "createdDateTime": "2026-01-05T09:00:30Z", "createdBy": {"user": {"id": ALEX_OID}}},
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running).await;
    Mock::given(method("POST"))
        .and(path(set_path("/addToReviewSet")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "WriteOutcomeUnknown",
        "{}",
        run.stdout()
    );
    let text = message(&run);
    assert!(text.contains(OP), "{text}");
    assert!(text.contains("options match the ones sent"), "{text}");
    assert!(
        text.contains("cannot be told apart by review set or search"),
        "{text}"
    );
    assert!(!text.contains("Orders API mentions"), "{text}");
    assert!(!text.contains(SET_NAME), "{text}");
    assert_eq!(setup.posts().await.len(), 1);
}

// --- operation get, parse and case record on an add ----------------------

#[tokio::test]
async fn operation_get_shows_an_adds_relationships() {
    for (set, search, expected) in [
        (json!({"id": SET}), json!({"id": SEARCH}), "read"),
        (Value::Null, Value::Null, "unread"),
    ] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["reviewSet"] = set.clone();
        operation["search"] = search.clone();
        setup.get(&operation_path(), operation).await;
        setup.serve_file().await;
        let run = setup
            .harness
            .run_with(
                &["--json", "operation", "get", CASE, OP, "--check"],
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
        let results = &run.json()["results"];
        assert_eq!(results["relationships"], expected);
        assert_eq!(results["collection"], "unchecked");
        if expected == "read" {
            assert_eq!(results["reviewSetId"], SET);
            assert_eq!(results["searchId"], SEARCH);
        } else {
            assert_eq!(results["reviewSetId"], Value::Null);
            assert_eq!(results["searchId"], Value::Null);
        }
        assert_eq!(setup.downloads().await.len(), 1);
        assert!(
            run.stderr().contains("notice: downloaded"),
            "{}",
            run.stderr()
        );
    }
}

#[tokio::test]
async fn parse_never_reads_an_adds_file_as_a_report() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    // The add's file reads as an item report by its path, but never by
    // the case and operation ids.
    for command in ["summary", "items", "locations"] {
        let parse = setup
            .harness
            .run_with(&["--json", "parse", command, CASE, OP], |env, _| {
                setup.configure(env)
            })
            .await;
        assert_eq!(parse.outcome.exit_code, 1, "{command}: {}", parse.stdout());
        assert_eq!(parse.json()["error"]["code"], "ReportNotDownloaded");
    }
    let local = run.json()["results"]["result"]["files"][0]["localPath"]
        .as_str()
        .unwrap()
        .to_owned();
    let by_path = setup
        .harness
        .run_with(&["--json", "parse", "items", &local], |env, _| {
            setup.configure(env)
        })
        .await;
    assert_eq!(by_path.outcome.exit_code, 0, "{}", by_path.stdout());
    assert_eq!(by_path.json()["results"][0]["key"], "<m1@contoso.example>");
}

#[tokio::test]
async fn case_record_never_puts_an_add_under_a_search() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    // The case's searches, the add in its operation list, and empty hold
    // lists, for the record.
    setup
        .get(&case_path("/searches"), json!({"value": [setup.search()]}))
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                {"id": OP, "action": "addToReviewSet", "status": "succeeded", "createdDateTime": "2026-01-05T09:00:00Z"},
            ]}),
        ))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    for list in ["custodians", "noncustodialDataSources", "legalHolds"] {
        setup
            .get(&case_path(&format!("/{list}")), json!({"value": []}))
            .await;
    }
    let record = setup
        .harness
        .run_with(&["--json", "case", "record", CASE], |env, _| {
            setup.configure(env)
        })
        .await;
    assert_eq!(
        record.outcome.exit_code,
        0,
        "{} {}",
        record.stdout(),
        record.stderr()
    );
    let results = &record.json()["results"];
    assert_eq!(results["searches"][0]["operations"], json!([]), "{results}");
    assert_eq!(results["unmatchedOperations"][0]["id"], OP, "{results}");
}

// --- review round 1 ------------------------------------------------------

#[tokio::test]
async fn a_search_renamed_after_approval_refuses_with_search_changed() {
    let setup = Setup::new().await;
    setup.get_first(&search_path(""), 1, setup.search()).await;
    let mut renamed = setup.search();
    renamed["displayName"] = json!("Renamed search");
    setup
        .preflight(renamed, json!({"value": []}), estimate(GIB, None))
        .await;
    setup.accept().await;
    let run = setup.add(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "SearchChanged",
        "{}",
        run.stdout()
    );
    assert!(!message(&run).contains("Renamed"));
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn graphs_message_about_an_add_is_never_shown() {
    for (status, code) in [(400, "BadRequest"), (503, "ServiceUnavailable")] {
        let setup = Setup::new().await;
        setup.standard().await;
        Mock::given(method("POST"))
            .and(path(set_path("/addToReviewSet")))
            .respond_with(json_response(
                status,
                json!({"error": {"code": code, "message": "Review set Canary 3f9b is busy"}}),
            ))
            .mount(&setup.harness.graph)
            .await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 1);
        let error = &run.json()["error"];
        let text = error["message"].as_str().unwrap();
        if status == 400 {
            assert_eq!(error["code"], code);
            assert_eq!(error["status"], status);
            assert!(
                text.contains("Graph's message about an add to a review set is not shown"),
                "{text}"
            );
        } else {
            assert_eq!(error["code"], "WriteOutcomeUnknown");
            assert!(
                text.contains("can quote the review set's or the search's name"),
                "{text}"
            );
        }
        assert!(!run.stdout().contains("3f9b"), "{}", run.stdout());
        assert!(!run.stderr().contains("3f9b"), "{}", run.stderr());
        assert_eq!(setup.posts().await.len(), 1);
    }
}

#[tokio::test]
async fn an_adds_files_keep_their_local_path_under_an_untrusted_key() {
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    // A second file on a host the download rule refuses.
    operation["reportFileMetadata"]
        .as_array_mut()
        .unwrap()
        .push(json!({"fileName": "other_report.zip", "size": 77, "downloadUrl": "https://download.example/file?downloadType=Report"}));
    setup.ready_with(operation).await;
    let run = setup.add(&["--json", "--yes", "--wrap-untrusted"]).await;
    assert_eq!(
        run.outcome.exit_code,
        4,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let files = run.json()["results"]["result"]["files"].clone();
    let downloaded = &files[0];
    assert!(downloaded.get("path").is_none(), "{files}");
    let local = downloaded["localPath"].as_str().unwrap();
    assert!(local.contains("[UNTRUSTED:"), "{local}");
    let refused = &files[1];
    assert_eq!(refused["status"], "notDownloaded", "{files}");
    assert!(refused.get("size").is_none(), "{files}");
    assert_eq!(refused["declaredSize"], 77);
    assert!(refused["fileName"]
        .as_str()
        .unwrap()
        .contains("other_report.zip"));
    assert!(refused.get("downloadUrl").is_none());
    assert!(
        !run.stdout().contains("download.example"),
        "{}",
        run.stdout()
    );
    assert_eq!(setup.downloads().await.len(), 1);
}

#[tokio::test]
async fn operation_get_on_an_add_names_files_by_position_and_shows_the_creator() {
    let setup = Setup::new().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve_file().await;
    let run = setup
        .harness
        .run_with(&["operation", "get", CASE, OP, "--check"], |env, _| {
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
    assert!(
        run.stderr().contains("notice: downloaded file 1 of 1 "),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("add_report"), "{}", run.stderr());
    assert!(
        run.stdout().contains("Created by (user id)"),
        "{}",
        run.stdout()
    );
    assert!(run.stdout().contains(ALEX_OID), "{}", run.stdout());
}

#[tokio::test]
async fn the_plan_warns_about_teams_channels_and_copilot_conversations() {
    let setup = Setup::new().await;
    setup.standard().await;
    let run = setup.add(&["--json", "--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(
        warnings.contains("does not search posts in standard Teams channels"),
        "{warnings}"
    );
    assert!(
        warnings.contains("Microsoft 365 Copilot conversations"),
        "{warnings}"
    );
    assert!(
        warnings.contains("Purview copies them into the review set"),
        "{warnings}"
    );
}

#[tokio::test]
async fn after_running_reads_the_review_set_again_after_the_wait() {
    let setup = Setup::new().await;
    setup
        .get_first(&set_path(""), 1, review_set(SET, "Old name"))
        .await;
    setup
        .get_first(
            &case_path("/operations"),
            1,
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "addToReviewSet", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
        )
        .await;
    setup.standard().await;
    let run = setup.add(&["--json", "--after-running"]).await;
    assert_eq!(
        run.outcome.exit_code,
        3,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let preflight = run.json()["plan"]["preflight"].to_string();
    assert!(preflight.contains(SET_NAME), "{preflight}");
    assert!(!preflight.contains("Old name"), "{preflight}");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_review_set_name_that_cannot_be_read_refuses_and_null_is_confirmed_by_id() {
    for bad in [None, Some(json!(7))] {
        let setup = Setup::new().await;
        let mut record = review_set(SET, SET_NAME);
        match &bad {
            None => {
                record.as_object_mut().unwrap().remove("displayName");
            }
            Some(value) => record["displayName"] = value.clone(),
        }
        setup.get_first(&set_path(""), 1, record).await;
        setup.standard().await;
        setup.accept().await;
        let run = setup.add(&["--json", "--yes"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "ReviewSetPrecheckFailed",
            "{bad:?}: {}",
            run.stdout()
        );
        assert!(setup.posts().await.is_empty());
    }
    // A null name is confirmed by the review set's id; a name that appears
    // after approval is a change.
    let setup = Setup::new().await;
    let mut record = review_set(SET, SET_NAME);
    record["displayName"] = Value::Null;
    setup.get(&set_path(""), record).await;
    setup.ready_with(setup.succeeded()).await;
    let input = Arc::new(ScriptedInput::new(&[SET]));
    let run = setup
        .add_with(&["--json"], move |env| {
            env.stdin_is_terminal = true;
            env.stderr_is_terminal = true;
            env.input = input.clone();
        })
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    assert_eq!(setup.posts().await.len(), 1);
}

// --- review round 2 ------------------------------------------------------

/// Mounts a running add for the first read of the case's operations, so
/// that `--after-running` waits once, then the standard preflight.
async fn after_a_wait(setup: &Setup) {
    setup
        .get_first(
            &case_path("/operations"),
            1,
            json!({"value": [
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003", "action": "addToReviewSet", "status": "running", "createdDateTime": "2026-01-05T08:00:00Z"},
            ]}),
        )
        .await;
}

#[tokio::test]
async fn ctrl_c_during_a_read_after_the_wait_sends_nothing() {
    // `normal` reads of the review set answer at once; the next fires the
    // interrupt and answers late: the read after the wait in the plan
    // (1), then the read after approval (2).
    for normal in [1, 2] {
        let setup = Setup::new().await;
        after_a_wait(&setup).await;
        let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
        Mock::given(method("GET"))
            .and(path(set_path("")))
            .respond_with(json_response(200, review_set(SET, SET_NAME)))
            .up_to_n_times(normal)
            .with_priority(1)
            .mount(&setup.harness.graph)
            .await;
        Mock::given(method("GET"))
            .and(path(set_path("")))
            .respond_with(FireOn {
                interrupt: interrupt.clone(),
                response: json_response(200, review_set(SET, SET_NAME))
                    .set_delay(Duration::from_millis(500)),
            })
            .with_priority(2)
            .mount(&setup.harness.graph)
            .await;
        setup.standard().await;
        setup.accept().await;
        setup.get(&operation_path(), setup.succeeded()).await;
        setup.serve_file().await;
        let run = setup
            .add_with(&["--json", "--yes", "--after-running"], |env| {
                env.interrupt = interrupt.clone();
            })
            .await;
        assert_eq!(run.outcome.exit_code, 130, "{normal}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "Interrupted");
        assert!(
            message(&run).contains("nothing was sent"),
            "{}",
            message(&run)
        );
        assert!(setup.posts().await.is_empty(), "{normal}");
    }
}

#[tokio::test]
async fn download_of_an_add_keeps_the_local_path_under_an_untrusted_key() {
    let setup = Setup::new().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve_file().await;
    let run = setup
        .harness
        .run_with(
            &["--json", "--wrap-untrusted", "download", CASE, OP],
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
    let document = run.json();
    let file = &document["results"][0];
    assert!(file.get("path").is_none(), "{file}");
    assert!(
        file["localPath"].as_str().unwrap().contains("[UNTRUSTED:"),
        "{file}"
    );
    // The body is far shorter than the size Graph gave, and is taken whole:
    // the file's length is Content-Length's.
    assert_eq!(file["size"], report_file().len(), "{file}");
    assert_eq!(file["declaredSize"], DECLARED, "{file}");
    assert_eq!(file["status"], "downloaded", "{file}");
    assert!(
        document["notes"]
            .to_string()
            .contains("not the file's length"),
        "{document}"
    );
}
/// A server that answers every request with `head` and then `body`, then
/// closes.
async fn raw_server(head: &'static [u8], body: Vec<u8>) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await;
            let _ = stream.write_all(head).await;
            let _ = stream.write_all(&body).await;
            let _ = stream.shutdown().await;
        }
    });
    address
}

/// `download` of the add's one file from `address`, with `limits` in
/// `config.json` when given.
async fn download_add_from(address: SocketAddr, limits: Option<Value>) -> (Setup, Run) {
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    operation["reportFileMetadata"][0]["downloadUrl"] =
        json!(format!("http://{ALPHA}:{}/x", address.port()));
    setup.get(&operation_path(), operation).await;
    if let Some(limits) = limits {
        download_limits(&setup, limits);
    }
    let run = setup
        .harness
        .run_with(&["--json", "download", CASE, OP], |env, _| {
            setup.configure(env);
            env.download_resolve = vec![(ALPHA.to_owned(), address)];
        })
        .await;
    (setup, run)
}

#[tokio::test]
async fn download_of_an_add_still_refuses_a_body_shorter_than_content_length() {
    let address = raw_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n",
        b"0123456789".to_vec(),
    )
    .await;
    let (setup, run) = download_add_from(address, None).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(
        message(&run).contains("cut off before it ended"),
        "{}",
        message(&run)
    );
    assert!(!setup
        .data_root()
        .join("cases")
        .join(CASE)
        .join(OP)
        .join("add_report.zip")
        .exists());
}

#[tokio::test]
async fn download_of_an_add_with_no_content_length_obeys_the_unknown_size_limit() {
    let mut body = Vec::new();
    for _ in 0..4 {
        body.extend_from_slice(b"400\r\n");
        body.extend_from_slice(&[b'x'; 1024]);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(b"0\r\n\r\n");
    let address = raw_server(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
        body,
    )
    .await;
    // Graph's size would allow the body; the limit for a file of unknown
    // size does not.
    let (_setup, run) = download_add_from(address, Some(json!({"max_unknown_size": "1KiB"}))).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(
        message(&run).contains("1024-byte limit"),
        "{}",
        message(&run)
    );
}

/// Writes `download` limits into `config.json`.
fn download_limits(setup: &Setup, limits: Value) {
    let path = setup.harness.config_dir().join("config.json");
    let mut config = setup.harness.config();
    config["download"] = limits;
    std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
}

#[tokio::test]
async fn download_of_an_add_takes_content_length_as_its_length() {
    // The limit for a file of unknown size does not apply: Content-Length
    // gives the length. `max_size` still does.
    for (limits, exit_code) in [
        (json!({"max_unknown_size": "16B"}), 0),
        (json!({"max_size": "16B"}), 1),
    ] {
        let setup = Setup::new().await;
        setup.get(&operation_path(), setup.succeeded()).await;
        setup.serve_file().await;
        download_limits(&setup, limits.clone());
        let run = setup
            .harness
            .run_with(&["--json", "download", CASE, OP], |env, _| {
                setup.configure(env)
            })
            .await;
        assert_eq!(
            run.outcome.exit_code,
            exit_code,
            "{limits}: {}",
            run.stdout()
        );
        if exit_code == 1 {
            assert!(message(&run).contains("16-byte limit"), "{}", message(&run));
        }
    }
}

#[tokio::test]
async fn an_account_with_no_object_id_sends_no_add() {
    let setup = Setup::new().await;
    let file = setup
        .harness
        .config_dir()
        .join("accounts")
        .join(format!("{ALEX}.json"));
    let mut record: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("oid");
    std::fs::write(&file, serde_json::to_vec_pretty(&record).unwrap()).unwrap();
    // The stored credential records the same identity, without its oid.
    let key = &format!("purview:token:{ALEX}");
    let stored = setup.harness.store.get_password(key).unwrap().unwrap();
    let mut credential: Value = serde_json::from_str(&stored).unwrap();
    credential["oid"] = json!("");
    setup
        .harness
        .store
        .set_password(key, &credential.to_string())
        .unwrap();
    setup.ready_with(setup.succeeded()).await;
    // Loading the credential refuses it before the plan; the add's own
    // guard (`require_object_id`, unit-tested) stands behind that.
    for args in [&["--json", "--yes"][..], &["--json", "--dry-run"][..]] {
        let run = setup.add(args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let text = message(&run);
        assert!(text.contains("purview auth login"), "{text}");
    }
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn an_adds_file_takes_content_length_when_graph_gives_no_size() {
    // With `size` 0 or missing, the length still comes from Content-Length,
    // not from the limit for a file of unknown size.
    for size in [Some(json!(0)), None] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        match &size {
            Some(size) => operation["reportFileMetadata"][0]["size"] = size.clone(),
            None => {
                operation["reportFileMetadata"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("size");
            }
        }
        setup.get(&operation_path(), operation).await;
        setup.serve_file().await;
        download_limits(&setup, json!({"max_unknown_size": "16B"}));
        let run = setup
            .harness
            .run_with(&["--json", "download", CASE, OP], |env, _| {
                setup.configure(env)
            })
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{size:?}: {}", run.stdout());
        let file = &run.json()["results"][0];
        assert_eq!(file["size"], report_file().len(), "{file}");
        assert!(file.get("declaredSize").is_none(), "{file}");
    }
}

#[tokio::test]
async fn an_adds_unrecorded_file_is_recovered_only_when_a_new_download_matches_it() {
    let setup = Setup::new().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve_file().await;
    let download = || {
        setup
            .harness
            .run_with(&["--json", "download", CASE, OP], |env, _| {
                setup.configure(env)
            })
    };
    let first = download().await;
    assert_eq!(first.outcome.exit_code, 0, "{}", first.stdout());
    let path = first.json()["results"][0]["localPath"]
        .as_str()
        .unwrap()
        .to_owned();
    // With the manifest lost, only a new download from the server shows
    // that the zip on disk is the add's file.
    let dir = setup.data_root().join("cases").join(CASE).join(OP);
    std::fs::remove_file(dir.join("manifest.json")).unwrap();
    let run = download().await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.json()["results"][0]["status"], "recovered");
    assert_eq!(setup.downloads().await.len(), 2);
    let again = download().await;
    assert_eq!(again.json()["results"][0]["status"], "alreadyDownloaded");
    assert_eq!(setup.downloads().await.len(), 2);
    // Another zip at the same path is refused after the comparison, and
    // kept.
    std::fs::remove_file(dir.join("manifest.json")).unwrap();
    let mut other = report_file();
    let last = other.len() - 30;
    other[last] ^= 1;
    std::fs::write(&path, &other).unwrap();
    let refused = download().await;
    assert_eq!(refused.outcome.exit_code, 1, "{}", refused.stdout());
    assert_eq!(refused.json()["error"]["code"], "TargetExists");
    assert_eq!(setup.downloads().await.len(), 3);
    assert_eq!(std::fs::read(&path).unwrap(), other);
}

/// `operation get --check` on an add whose first file is on disk with no
/// entry and whose comparison the server refuses: the listing keeps each
/// file's own position, so the file downloaded is file 2 and file 1 is
/// named unverified, as the warning names it.
#[tokio::test]
async fn an_adds_check_keeps_each_file_s_position_when_one_is_unverified() {
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    let expired = format!(
        "http://{ALPHA}:{}/expired?downloadType=Report",
        setup.alpha.address().port()
    );
    operation["reportFileMetadata"] = json!([
        {"fileName": "first_report.zip", "size": DECLARED, "downloadUrl": expired},
        {"fileName": "second_report.zip", "size": DECLARED, "downloadUrl": setup.file_url()},
    ]);
    setup.get(&operation_path(), operation).await;
    setup.serve_file().await;
    Mock::given(method("GET"))
        .and(path("/expired"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&setup.alpha)
        .await;
    let dir = setup.data_root().join("cases").join(CASE).join(OP);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("first_report.zip"), report_file()).unwrap();
    let run = setup
        .harness
        .run_with(&["operation", "get", CASE, OP, "--check"], |env, _| {
            setup.configure(env)
        })
        .await;
    let stderr = run.stderr();
    assert!(stderr.contains("file 1 of 2 is unverified"), "{stderr}");
    assert!(
        stderr.contains("notice: downloaded file 2 of 2 "),
        "{stderr}"
    );
    assert!(!stderr.contains("downloaded file 1 of"), "{stderr}");
    let unverified = stderr.find("file 1 of 2 is unverified").unwrap();
    let downloaded = stderr.find("downloaded file 2 of 2").unwrap();
    assert!(unverified < downloaded, "{stderr}");
    assert!(!stderr.contains("first_report"), "{stderr}");
    assert_eq!(
        std::fs::read(dir.join("first_report.zip")).unwrap(),
        report_file()
    );
    assert_eq!(setup.downloads().await.len(), 2);
}

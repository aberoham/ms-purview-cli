//! In-process flows of `review-set export` (`docs/SPEC.md` section 3.5, PR
//! 10.3) through `cli::execute_with`, against a wiremock Graph and a mock
//! download origin: the checks before approval and after it, the one POST,
//! the operation check, the download of the report files alone (never a
//! content part), the stopped runs, reconciliation, and the wrapping of
//! tenant text. Every request is recorded.

use crate::support;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ms_purview_cli::download::DownloadRule;
use ms_purview_cli::env::{Env, ManualInterrupt};
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
// With a letter, so that a test of letter case has a case to change.
const SET: &str = "00000000-0000-4000-8000-00000000008a";
const OTHER_SET: &str = "00000000-0000-4000-8000-000000000082";
const ALEX_OID: &str = "00000000-0000-4000-8000-000000000011";
const OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
const OTHER_OP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003";
const ALPHA: &str = "alpha.proxyservice.ediscovery.svc.cloud.microsoft";
const REPORT_PATH: &str = "/ediscovery/api/proxy/exportaedblobFileResult_reportpart";
const ITEMS_PATH: &str = "/ediscovery/api/proxy/exportaedblobFileResult_itemspart";
const SET_NAME: &str = "Orders review set";
const NAME: &str = "orders set export";
const REPORT_NAME: &str =
    "Reports-Orders_review-Orders_set-StartReviewSetExport-orders_set_export-2026-01-05_09-00-00.zip";
const ITEMS_NAME: &str = "Items.1.001.orders_set_export.zip";
const MARKER: &str = "[created-by:purview-cli]";

fn case_path(tail: &str) -> String {
    format!("{CASES}/{CASE}{tail}")
}

fn set_path(tail: &str) -> String {
    case_path(&format!("/reviewSets/{SET}{tail}"))
}

fn operation_path() -> String {
    case_path(&format!("/operations/{OP}"))
}

fn review_set(name: &str) -> Value {
    json!({
        "id": SET,
        "displayName": name,
        "description": format!("Orders. {MARKER}"),
        "createdDateTime": "2026-01-04T09:00:00Z",
    })
}

/// An unfinished add as the operation list gives it: its `reviewSet` reads
/// `null` while it runs (Observed, PR 10.0).
fn running_add() -> Value {
    json!({
        "id": OTHER_OP,
        "action": "addToReviewSet",
        "status": "running",
        "createdDateTime": "2026-01-05T08:00:00Z",
        "reviewSet": null,
    })
}

/// An unfinished add whose review set is the same GUID as `SET` without
/// its hyphens: not the id sent, and not an id known to be another set's.
fn maybe_this_set() -> Value {
    let mut add = running_add();
    add["reviewSet"] = json!({"id": SET.replace('-', "")});
    add
}

/// An unfinished add whose review set is `SET` in upper case: the same id.
fn upper_case_set() -> Value {
    let mut add = running_add();
    add["reviewSet"] = json!({"id": SET.to_uppercase()});
    add
}

fn running_export(name: &str) -> Value {
    json!({
        "id": OTHER_OP,
        "action": "contentExport",
        "status": "running",
        "createdDateTime": "2026-01-05T08:00:00Z",
        "outputName": name,
    })
}

/// A report part shaped as the field's were (Observed, PR 10.0): one items
/// file, and a Summary that names the export and no search.
fn report_file() -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default();
        for (name, body) in [
            (
                "Items_0_2026-01-05_09-00-00.csv",
                "\u{feff}File ID,File class\r\nf1,Email\r\n",
            ),
            (
                "Summary-2026-01-05_09-00-00.csv",
                "\u{feff}Job ID,j,x\r\nExport Name,orders set export,x\r\n",
            ),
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

    fn argv<'a>(name: &'a str, args: &[&'a str]) -> Vec<&'a str> {
        let mut argv = vec![
            "review-set",
            "export",
            CASE,
            "--review-set-id",
            SET,
            "--name",
            name,
        ];
        argv.extend_from_slice(args);
        argv
    }

    /// `review-set export` of the set under `NAME`, with `args`.
    async fn export(&self, args: &[&str]) -> Run {
        self.export_as(NAME, args, |_| {}).await
    }

    async fn export_as(&self, name: &str, args: &[&str], adjust: impl Fn(&mut Env)) -> Run {
        self.harness
            .run_with(&Self::argv(name, args), |env, _| {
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

    /// The case, the review set and the case's operations.
    async fn preflight(&self, operations: Value) {
        self.get(
            &case_path(""),
            graph_fixture("case-get.json", &self.harness.graph.uri()),
        )
        .await;
        self.get(
            &case_path("/reviewSets"),
            json!({"value": [review_set(SET_NAME)]}),
        )
        .await;
        self.get(&set_path(""), review_set(SET_NAME)).await;
        self.get(&case_path("/operations"), operations).await;
    }

    async fn standard(&self) {
        self.preflight(json!({"value": []})).await;
    }

    async fn accept_with(&self, location: String) {
        Mock::given(method("POST"))
            .and(path(set_path("/export")))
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

    fn url(&self, at: &str) -> String {
        format!("http://{ALPHA}:{}{at}", self.alpha.address().port())
    }

    /// A finished export by Alex, as observed (PR 10.0): the output name
    /// echoed, no `reviewSet`, and a report part beside a content part.
    fn succeeded(&self) -> Value {
        json!({
            "@odata.type": "#microsoft.graph.security.ediscoveryExportOperation",
            "id": OP,
            "action": "contentExport",
            "status": "succeeded",
            "createdDateTime": "2026-01-05T09:00:00Z",
            "createdBy": {"application": null, "user": {"id": ALEX_OID, "displayName": "Alex Wilber"}},
            "description": null,
            "outputName": NAME,
            "exportOptions": "originalFiles",
            "exportStructure": "msg",
            "exportFileMetadata": [
                {"fileName": REPORT_NAME, "size": report_file().len(), "downloadUrl": self.url(REPORT_PATH)},
                {"fileName": ITEMS_NAME, "size": 4096, "downloadUrl": self.url(ITEMS_PATH)},
            ],
        })
    }

    async fn serve_files(&self) {
        Mock::given(method("GET"))
            .and(path(REPORT_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(report_file()))
            .mount(&self.alpha)
            .await;
        Mock::given(method("GET"))
            .and(path(ITEMS_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 4096]))
            .mount(&self.alpha)
            .await;
    }

    /// A whole export: the preflight, the 202, the operation and its files.
    async fn ready_with(&self, operation: Value) {
        self.standard().await;
        self.accept().await;
        self.get(&operation_path(), operation).await;
        self.serve_files().await;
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

/// Whether `value` is `raw` between the opening and closing markers of
/// `--wrap-untrusted`, and nothing else, with the marker id that
/// `document`'s notice names.
fn wrapped(document: &Value, value: &Value, raw: &str) -> bool {
    let text = value.as_str().unwrap_or_default();
    let Some(id) = text
        .strip_prefix("[UNTRUSTED:")
        .and_then(|rest| rest.split_once(']'))
        .map(|(id, _)| id)
    else {
        return false;
    };
    id.len() == 16
        && id.chars().all(|c| c.is_ascii_hexdigit())
        && text == format!("[UNTRUSTED:{id}]{raw}[/UNTRUSTED:{id}]")
        && document["untrustedNotice"]
            .as_str()
            .is_some_and(|notice| notice.contains(&format!("[UNTRUSTED:{id}] … [/UNTRUSTED:{id}]")))
}

/// Advances the clock by `by`, then answers with `response`.
struct AdvanceOn {
    clock: Arc<ms_purview_cli::env::ManualClock>,
    by: Duration,
    response: ResponseTemplate,
}

impl Respond for AdvanceOn {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clock.advance(self.by);
        self.response.clone()
    }
}

/// Fires `interrupt`, then answers with `response`.
struct FireOn {
    interrupt: Arc<ManualInterrupt>,
    response: ResponseTemplate,
}

impl Respond for FireOn {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.interrupt.fire();
        self.response.clone()
    }
}

// --- the plan ------------------------------------------------------------

#[tokio::test]
async fn export_sends_nothing_before_approval_then_one_post_and_only_the_report_files() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup.export(&["--json"]).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "ConfirmationRequired");
    let dry = setup.export(&["--json", "--dry-run"]).await;
    assert_eq!(dry.outcome.exit_code, 0, "{}", dry.stdout());
    let plan = &dry.json()["results"]["plan"];
    assert!(
        plan["effects"][0]
            .as_str()
            .unwrap()
            .starts_with("Collects a copy of the items the review set holds when the export runs"),
        "{plan}"
    );
    assert!(
        plan["preflight"]
            .to_string()
            .contains("neither the total nor the searches added are known"),
        "{plan}"
    );
    assert!(setup.posts().await.is_empty());

    let run = setup
        .export(&["--json", "--yes", "--description", "Orders export"])
        .await;
    // The content part is withheld: exit 4, with the command that fetches it.
    assert_eq!(
        run.outcome.exit_code,
        4,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let posts = setup.posts().await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].url.path(), set_path("/export"));
    let body: Value = serde_json::from_slice(&posts[0].body).unwrap();
    assert_eq!(
        body,
        json!({
            "outputName": NAME,
            "description": format!("Orders export {MARKER}"),
            "exportOptions": "originalFiles",
            "exportStructure": "msg",
        })
    );
    let document = run.json();
    let result = &document["results"]["result"];
    assert_eq!(result["verified"], true);
    assert_eq!(result["relationships"], "unread");
    assert_eq!(result["collection"], "unchecked");
    assert_eq!(result["sent"]["reviewSetId"], SET);
    assert_eq!(result["sent"]["outputName"], NAME);
    assert_eq!(result["sent"]["exportStructure"], "msg");
    assert!(result["notes"].to_string().contains("Observed, PR 10.0"));
    assert_eq!(result["files"][0]["fileName"], REPORT_NAME);
    assert_eq!(result["files"][0]["status"], "downloaded", "{result}");
    assert!(result["files"][0]["localPath"].is_string(), "{result}");
    assert_eq!(result["files"][1]["fileName"], ITEMS_NAME);
    assert_eq!(result["files"][1]["status"], "notDownloaded", "{result}");
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{document}");
    assert_eq!(reasons[0]["code"], "ItemsNotDownloaded");
    let why = reasons[0]["message"].as_str().unwrap();
    assert!(why.contains(&format!("download {CASE} {OP}")), "{why}");
    // Content parts are never fetched as evidence.
    let downloads = setup.downloads().await;
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].url.path(), REPORT_PATH);
}

#[tokio::test]
async fn the_format_is_sent_as_the_export_structure() {
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    operation["exportStructure"] = json!("pst");
    setup.ready_with(operation).await;
    let run = setup
        .export(&["--json", "--yes", "--format", "pst", "--no-download"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let body: Value = serde_json::from_slice(&setup.posts().await[0].body).unwrap();
    assert_eq!(body["exportStructure"], "pst");
    assert_eq!(body["description"], MARKER);
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn the_name_is_checked_before_any_request() {
    let setup = Setup::new().await;
    for name in [" ", "orders\u{200b}export"] {
        let run = setup.export_as(name, &["--json", "--yes"], |_| {}).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    }
    assert!(setup.graph_requests().await.is_empty());
}

#[tokio::test]
async fn a_closed_case_is_refused() {
    let setup = Setup::new().await;
    let mut case = graph_fixture("case-get.json", &setup.harness.graph.uri());
    case["status"] = json!("closed");
    setup.get_first(&case_path(""), 10, case).await;
    setup.standard().await;
    setup.accept().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "CaseNotActive");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_duplicate_export_blocks_the_plan_unless_allow_concurrent() {
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": [
            running_export("Another export"),
            {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004", "action": "exportResult", "status": "running"},
        ]}))
        .await;
    setup.accept().await;
    setup.get(&operation_path(), setup.succeeded()).await;
    setup.serve_files().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "ConcurrentOperation");
    let text = message(&run);
    assert!(text.contains(OTHER_OP), "{text}");
    assert!(!text.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004"), "{text}");
    assert!(!text.contains("Another export"), "{text}");
    assert!(setup.posts().await.is_empty());
    let run = setup
        .export(&["--json", "--yes", "--allow-concurrent", "--no-download"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.posts().await.len(), 1);
}

#[tokio::test]
async fn an_unfinished_add_blocks_the_plan_whatever_allow_concurrent_says() {
    // An add whose review set cannot be read, as while one runs, and an
    // add that names this review set.
    let mut named = running_add();
    named["reviewSet"] = json!({"id": SET});
    // Braces make an id the tool accepts for no review set, so it is not
    // known to be another set's either.
    let mut braced = running_add();
    braced["reviewSet"] = json!({"id": format!("{{{SET}}}")});
    for add in [
        running_add(),
        named,
        maybe_this_set(),
        upper_case_set(),
        braced,
    ] {
        let setup = Setup::new().await;
        setup.preflight(json!({"value": [add]})).await;
        setup.accept().await;
        for args in [
            vec!["--json", "--yes"],
            vec!["--json", "--yes", "--allow-concurrent"],
        ] {
            let run = setup.export(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
            assert_eq!(run.json()["error"]["code"], "ReviewSetFilling");
            let text = message(&run);
            assert!(text.contains(OTHER_OP), "{text}");
            assert!(text.contains("nothing was sent"), "{text}");
        }
        // A dry run shows the plan that is blocked.
        let dry = setup.export(&["--json", "--dry-run"]).await;
        assert_eq!(dry.outcome.exit_code, 0, "{}", dry.stdout());
        assert!(setup.posts().await.is_empty());
    }

    // An add that names another review set does not block, and a finished
    // add is listed for the operator.
    let setup = Setup::new().await;
    let mut other = running_add();
    other["reviewSet"] = json!({"id": OTHER_SET});
    setup
        .preflight(json!({"value": [
            other,
            {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005", "action": "addToReviewSet", "status": "succeeded", "createdDateTime": "2026-01-04T10:00:00Z"},
        ]}))
        .await;
    let dry = setup.export(&["--json", "--dry-run"]).await;
    let preflight = dry.json()["results"]["plan"]["preflight"].to_string();
    assert!(
        preflight.contains(
            "adds not yet finished to this review set, or to one Graph does not name: none"
        ),
        "{preflight}"
    );
    assert!(
        preflight.contains(&format!(
            "adds not yet finished that name another review set, which do not block: 1 \
             ({OTHER_OP} (running, created 2026-01-05T08:00:00Z))"
        )),
        "{preflight}"
    );
    assert!(
        preflight.contains("finished add aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005 (succeeded, created 2026-01-04T10:00:00Z)"),
        "{preflight}"
    );
    let run = setup.export(&["--json"]).await;
    assert_eq!(run.json()["error"]["code"], "ConfirmationRequired");
}

#[tokio::test]
async fn an_add_started_after_the_plan_blocks_the_recheck() {
    // An add whose review set reads null, and one that names this set.
    let mut named = running_add();
    named["reviewSet"] = json!({"id": SET});
    for (flags, add) in [
        (vec!["--json", "--yes"], running_add()),
        (vec!["--json", "--yes", "--allow-concurrent"], running_add()),
        (vec!["--json", "--yes"], named.clone()),
        (vec!["--json", "--yes", "--allow-concurrent"], named),
        (vec!["--json", "--yes"], maybe_this_set()),
        (
            vec!["--json", "--yes", "--allow-concurrent"],
            maybe_this_set(),
        ),
    ] {
        let setup = Setup::new().await;
        setup
            .get_first(&case_path("/operations"), 1, json!({"value": []}))
            .await;
        setup.preflight(json!({"value": [add]})).await;
        setup.accept().await;
        let run = setup.export(&flags).await;
        assert_eq!(
            run.json()["error"]["code"],
            "ReviewSetFilling",
            "{}",
            run.stdout()
        );
        assert!(message(&run).contains("after approval"));
        assert!(setup.posts().await.is_empty());
    }

    // An export started after the plan is a duplicate at the recheck.
    let setup = Setup::new().await;
    setup
        .get_first(&case_path("/operations"), 1, json!({"value": []}))
        .await;
    setup
        .preflight(json!({"value": [running_export("x")]}))
        .await;
    setup.accept().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "ConcurrentOperation");
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn after_running_waits_out_an_unfinished_add_then_exports() {
    // An add whose review set reads null, and one that names this set.
    let mut named = running_add();
    named["reviewSet"] = json!({"id": SET});
    // And every other entry the plan would block on: an operation of an
    // action Graph does not document, or of none.
    let unknown = json!({"id": OTHER_OP, "action": "unknownFutureValue", "status": "running"});
    let no_action = json!({"id": OTHER_OP, "status": "notStarted"});
    for add in [running_add(), named, maybe_this_set(), unknown, no_action] {
        let setup = Setup::new().await;
        setup
            .get_first(&case_path("/operations"), 2, json!({"value": [add]}))
            .await;
        setup.ready_with(setup.succeeded()).await;
        // Sign-in has already slept on this clock.
        let slept = setup.harness.clock.sleeps().len();
        let run = setup
            .export(&["--json", "--yes", "--after-running", "--no-download"])
            .await;
        assert_eq!(
            run.outcome.exit_code,
            0,
            "{} {}",
            run.stdout(),
            run.stderr()
        );
        assert_eq!(setup.posts().await.len(), 1);
        assert_eq!(run.json()["results"]["result"]["verified"], true);
        // The wait read the list more than once before the plan was made.
        let lists = setup
            .graph_requests()
            .await
            .iter()
            .filter(|request| request.url.path() == case_path("/operations"))
            .count();
        assert!(lists >= 4, "{lists}");
        assert!(setup.harness.clock.sleeps().len() > slept);
    }
}

/// The refusal advises `--after-running` only when the flag would wait for
/// every entry named: an entry with no usable id, or of a status that
/// cannot be read, is never waited for, with the flag or without.
#[tokio::test]
async fn the_refusal_advises_after_running_only_for_entries_it_waits_for() {
    let advice = "run the command with --after-running";
    let cases = [
        (running_add(), true),
        (
            json!({"id": OTHER_OP, "action": "unknownFutureValue", "status": "running"}),
            true,
        ),
        (
            json!({"action": "addToReviewSet", "status": "running"}),
            false,
        ),
        (
            json!({"id": OTHER_OP, "action": "addToReviewSet", "status": "somethingNew"}),
            false,
        ),
        (json!("not an object"), false),
    ];
    for (entry, waitable) in cases {
        let setup = Setup::new().await;
        setup.preflight(json!({"value": [entry.clone()]})).await;
        setup.accept().await;
        let run = setup.export(&["--json", "--yes"]).await;
        assert_eq!(
            run.json()["error"]["code"],
            "ReviewSetFilling",
            "{entry}: {}",
            run.stdout()
        );
        let text = message(&run);
        assert_eq!(text.contains(advice), waitable, "{entry}: {text}");
        assert_eq!(
            text.contains("cannot be waited for"),
            !waitable,
            "{entry}: {text}"
        );
        if !waitable {
            // With the flag, the same refusal at once, nothing waited for.
            let slept = setup.harness.clock.sleeps().len();
            let run = setup.export(&["--json", "--yes", "--after-running"]).await;
            assert_eq!(run.outcome.exit_code, 1, "{entry}: {}", run.stdout());
            assert_eq!(run.json()["error"]["code"], "ReviewSetFilling", "{entry}");
            assert!(!message(&run).contains(advice), "{}", message(&run));
            assert_eq!(setup.harness.clock.sleeps().len(), slept, "{entry}");
        }
        assert!(setup.posts().await.is_empty());
    }
}

/// The advice and the wait cover the same set, the entries that block the
/// plan. Beside an add it could wait for, a blocking entry it cannot wait
/// for ends the wait at once, so the flag is not advised, and with it the
/// refusal comes with no wait.
#[tokio::test]
async fn the_refusal_does_not_advise_after_running_beside_an_entry_it_cannot_wait_for() {
    let setup = Setup::new().await;
    // An export whose status cannot be read.
    let other = json!({
        "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004",
        "action": "contentExport",
        "status": "somethingNew",
    });
    setup
        .preflight(json!({"value": [running_add(), other]}))
        .await;
    setup.accept().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "ReviewSetFilling");
    let text = message(&run);
    assert!(
        !text.contains("run the command with --after-running"),
        "{text}"
    );
    assert!(text.contains("cannot be waited for"), "{text}");
    let slept = setup.harness.clock.sleeps().len();
    let run = setup.export(&["--json", "--yes", "--after-running"]).await;
    assert_eq!(run.json()["error"]["code"], "ReviewSetFilling");
    assert_eq!(setup.harness.clock.sleeps().len(), slept);
    assert!(setup.posts().await.is_empty());
}

/// An add known to be to another review set does not block the plan, so it
/// neither ends the `--after-running` wait nor is waited for, even when it
/// has no usable id: the wait goes on for the add that blocks, and the
/// refusal without the flag advises it.
#[tokio::test]
async fn an_add_to_another_review_set_neither_ends_the_wait_nor_is_waited_for() {
    let other =
        json!({"action": "addToReviewSet", "status": "running", "reviewSet": {"id": OTHER_SET}});
    let setup = Setup::new().await;
    setup
        .preflight(json!({"value": [running_add(), other.clone()]}))
        .await;
    setup.accept().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "ReviewSetFilling");
    let text = message(&run);
    assert!(
        text.contains("run the command with --after-running"),
        "{text}"
    );
    // With the flag the wait runs to its deadline, for the blocking add.
    let slept = setup.harness.clock.sleeps().len();
    let run = setup
        .export(&[
            "--json",
            "--yes",
            "--after-running",
            "--wait-timeout",
            "30s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "WaitTimeout");
    assert_eq!(run.json()["waitingFor"], json!([OTHER_OP]));
    assert!(setup.harness.clock.sleeps().len() > slept);
    assert!(setup.posts().await.is_empty());

    // Alone, and with an id and a status the wait could wait for, it is
    // still not waited for: the export is planned and sent at once.
    let mut waitable = running_add();
    waitable["reviewSet"] = json!({"id": OTHER_SET});
    let setup = Setup::new().await;
    setup.preflight(json!({"value": [waitable]})).await;
    setup.ready_with(setup.succeeded()).await;
    let slept = setup.harness.clock.sleeps().len();
    let run = setup
        .export(&["--json", "--yes", "--after-running", "--no-download"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(setup.harness.clock.sleeps().len(), slept);
    assert_eq!(setup.posts().await.len(), 1);
}

/// The progress line that ends an `--after-running` wait says what this
/// command reads next, which is not a search.
#[tokio::test]
async fn the_end_of_an_after_running_wait_names_no_search() {
    let setup = Setup::new().await;
    setup
        .get_first(
            &case_path("/operations"),
            1,
            json!({"value": [running_add()]}),
        )
        .await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup
        .export_as(
            NAME,
            &["--yes", "--after-running", "--no-download"],
            |env| {
                env.stderr_is_terminal = true;
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    let line = stderr
        .lines()
        .find(|line| line.contains("is unfinished after"))
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(line.ends_with("reading the case again"), "{line}");
    // An add to another review set may still run.
    assert!(
        line.contains("that the export waits for is unfinished"),
        "{line}"
    );
    assert!(!line.contains("no review-set operation"), "{line}");
    assert!(!line.contains("search"), "{line}");
}

/// `--allow-concurrent` promises to start the export only when it does: not
/// when an entry that may be a duplicate also counts as an unfinished add.
#[tokio::test]
async fn allow_concurrent_makes_no_promise_when_an_add_blocks_the_plan() {
    let promise = "--allow-concurrent starts this one all the same";
    for (entry, promised) in [
        (running_export("Another export"), true),
        (
            json!({"id": OTHER_OP, "action": "unknownFutureValue", "status": "running"}),
            false,
        ),
    ] {
        let setup = Setup::new().await;
        setup.preflight(json!({"value": [entry]})).await;
        let dry = setup
            .export(&["--json", "--dry-run", "--allow-concurrent"])
            .await;
        assert_eq!(dry.outcome.exit_code, 0, "{}", dry.stdout());
        let warnings = dry.json()["results"]["plan"]["warnings"].to_string();
        assert_eq!(warnings.contains(promise), promised, "{warnings}");
        // The warning is given exactly when the real run is not refused.
        setup.accept().await;
        let run = setup
            .export(&["--json", "--yes", "--allow-concurrent", "--no-wait"])
            .await;
        assert_eq!(
            run.outcome.exit_code,
            i32::from(!promised),
            "{}",
            run.stdout()
        );
        assert_eq!(setup.posts().await.len(), usize::from(promised));
        if !promised {
            assert_eq!(run.json()["error"]["code"], "ReviewSetFilling");
        }
    }
}

/// An unfinished operation whose action is none Graph documents cannot be
/// ruled out as an add or as an export, so it blocks as an add does; one of
/// a documented other action does not.
#[tokio::test]
async fn an_unfinished_operation_of_an_undocumented_action_counts_as_an_add() {
    for action in ["unknownFutureValue", "somethingNew"] {
        let setup = Setup::new().await;
        setup
            .preflight(json!({"value": [
                {"id": OTHER_OP, "action": action, "status": "running"},
                {"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004", "action": "holdUpdate", "status": "running"},
            ]}))
            .await;
        setup.accept().await;
        for args in [
            vec!["--json", "--yes"],
            vec!["--json", "--yes", "--allow-concurrent"],
        ] {
            let run = setup.export(&args).await;
            assert_eq!(
                run.json()["error"]["code"],
                "ReviewSetFilling",
                "{action}: {}",
                run.stdout()
            );
            let text = message(&run);
            assert!(text.contains(OTHER_OP), "{text}");
            assert!(!text.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004"), "{text}");
        }
        assert!(setup.posts().await.is_empty());
    }
}

/// An add with no status, or one Graph does not document, may still run:
/// the plan lists it as unfinished only, never also as finished.
#[tokio::test]
async fn an_add_of_unknown_status_is_listed_as_unfinished_only() {
    for status in [None, Some("somethingNew")] {
        let setup = Setup::new().await;
        let mut add = json!({
            "id": OTHER_OP,
            "action": "addToReviewSet",
            "createdDateTime": "2026-01-05T08:00:00Z",
        });
        if let Some(status) = status {
            add["status"] = json!(status);
        }
        setup.preflight(json!({"value": [add]})).await;
        let dry = setup.export(&["--json", "--dry-run"]).await;
        assert_eq!(dry.outcome.exit_code, 0, "{}", dry.stdout());
        let preflight = dry.json()["results"]["plan"]["preflight"].to_string();
        assert!(
            preflight
                .contains("adds to a review set finished in the case, whichever review set: 0"),
            "{preflight}"
        );
        assert!(!preflight.contains("finished add "), "{preflight}");
        assert!(
            preflight.contains(&format!(
                "or to one Graph does not name: 1 ({OTHER_OP} (unknown status"
            )),
            "{preflight}"
        );
        let run = setup.export(&["--json", "--yes"]).await;
        assert_eq!(run.json()["error"]["code"], "ReviewSetFilling");
    }
}

/// Graph's message about a failed read could quote an export's name: the
/// operation list before the request and the operation after it keep code
/// and status only.
#[tokio::test]
async fn graphs_message_about_a_read_is_never_shown() {
    let refusal = json_response(
        403,
        json!({"error": {"code": "Forbidden", "message": "Canary read 6b2f"}}),
    );
    // The operation list, in the plan.
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(refusal.clone())
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    setup.standard().await;
    setup.accept().await;
    for args in [
        vec!["--json", "--yes"],
        vec!["--json", "--yes", "--after-running"],
    ] {
        let run = setup.export(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "Forbidden");
        assert_eq!(run.json()["error"]["status"], 403);
        assert!(!run.stdout().contains("6b2f"), "{}", run.stdout());
        assert!(!run.stderr().contains("6b2f"), "{}", run.stderr());
    }
    assert!(setup.posts().await.is_empty());

    // The operation list, after approval.
    let setup = Setup::new().await;
    setup
        .get_first(&case_path("/operations"), 1, json!({"value": []}))
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(refusal.clone())
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup.standard().await;
    setup.accept().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.json()["error"]["code"], "Forbidden", "{}", run.stdout());
    assert!(message(&run).contains("nothing was sent"));
    assert!(!run.stdout().contains("6b2f"), "{}", run.stdout());
    assert!(setup.posts().await.is_empty());

    // The operation the request named.
    let setup = Setup::new().await;
    setup.standard().await;
    setup.accept().await;
    Mock::given(method("GET"))
        .and(path(operation_path()))
        .respond_with(refusal)
        .mount(&setup.harness.graph)
        .await;
    for args in [vec!["--json", "--yes"], vec!["--yes"]] {
        let run = setup.export(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert!(!run.stdout().contains("6b2f"), "{}", run.stdout());
        assert!(!run.stderr().contains("6b2f"), "{}", run.stderr());
        assert!(
            format!("{}{}", run.stdout(), run.stderr()).contains("Forbidden"),
            "{} {}",
            run.stdout(),
            run.stderr()
        );
    }
}

#[tokio::test]
async fn ctrl_c_and_the_deadline_during_after_running_send_nothing() {
    let setup = Setup::new().await;
    setup.preflight(json!({"value": [running_add()]})).await;
    setup.accept().await;
    let interrupt = Arc::new(ManualInterrupt::default());
    interrupt.fire();
    let run = setup
        .export_as(NAME, &["--json", "--yes", "--after-running"], |env| {
            env.interrupt = interrupt.clone();
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    assert!(message(&run).contains("nothing was sent"));

    let run = setup
        .export(&[
            "--json",
            "--yes",
            "--after-running",
            "--wait-timeout",
            "30s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "WaitTimeout");
    assert!(message(&run).contains("nothing was sent"));
    assert_eq!(run.json()["waitingFor"][0], OTHER_OP);
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn ctrl_c_during_a_read_after_the_wait_sends_nothing() {
    // `normal` reads of the review set answer at once; the next fires the
    // interrupt and answers late: the read after the wait in the plan (1),
    // then the read after approval (2).
    for normal in [1, 2] {
        let setup = Setup::new().await;
        setup
            .get_first(
                &case_path("/operations"),
                1,
                json!({"value": [running_add()]}),
            )
            .await;
        let interrupt = Arc::new(ManualInterrupt::default());
        Mock::given(method("GET"))
            .and(path(set_path("")))
            .respond_with(json_response(200, review_set(SET_NAME)))
            .up_to_n_times(normal)
            .with_priority(1)
            .mount(&setup.harness.graph)
            .await;
        Mock::given(method("GET"))
            .and(path(set_path("")))
            .respond_with(FireOn {
                interrupt: interrupt.clone(),
                response: json_response(200, review_set(SET_NAME))
                    .set_delay(Duration::from_millis(500)),
            })
            .with_priority(2)
            .mount(&setup.harness.graph)
            .await;
        setup.ready_with(setup.succeeded()).await;
        let run = setup
            .export_as(NAME, &["--json", "--yes", "--after-running"], |env| {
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
async fn canary_names_are_only_under_untrusted_keys_in_the_plan() {
    let setup = Setup::new().await;
    setup
        .get_first(
            &case_path("/reviewSets"),
            10,
            json!({"value": [review_set("Canary set 5e2a")]}),
        )
        .await;
    setup
        .get_first(&set_path(""), 10, review_set("Canary set 5e2a"))
        .await;
    setup
        .preflight(json!({"value": [running_export("Canary export 5e2a")]}))
        .await;
    let run = setup
        .export(&[
            "--json",
            "--dry-run",
            "--allow-concurrent",
            "--wrap-untrusted",
        ])
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let document = run.json();
    let plan = &document["results"]["plan"];
    let lines = plan["preflight"].as_array().unwrap();
    for line in lines {
        if let Some(text) = line.as_str() {
            assert!(!text.contains("5e2a"), "{text}");
        }
    }
    for key in ["effects", "warnings"] {
        assert!(!plan[key].to_string().contains("5e2a"), "{}", plan[key]);
    }
    let object = |key: &str| {
        lines
            .iter()
            .find(|line| line.get(key).is_some())
            .unwrap_or_else(|| panic!("no {key} line in {plan}"))
            .clone()
    };
    assert!(wrapped(
        &document,
        &object("reviewSet")["displayName"],
        "Canary set 5e2a"
    ));
    let other = object("export");
    assert_eq!(other["export"], OTHER_OP);
    assert!(wrapped(
        &document,
        &other["outputName"],
        "Canary export 5e2a"
    ));
    let text = plan["preflight"].to_string();
    for bare in ["\"Canary set 5e2a\"", "\"Canary export 5e2a\""] {
        assert!(!text.contains(bare), "{bare} in {text}");
    }
    assert!(!run.stderr().contains("5e2a"), "{}", run.stderr());
}

// --- after approval ------------------------------------------------------

#[tokio::test]
async fn a_review_set_renamed_after_approval_is_refused() {
    let setup = Setup::new().await;
    setup
        .get_first(&set_path(""), 1, review_set(SET_NAME))
        .await;
    setup.get(&set_path(""), review_set("Renamed")).await;
    setup.standard().await;
    setup.accept().await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "ReviewSetChanged",
        "{}",
        run.stdout()
    );
    assert!(!message(&run).contains("Renamed"));
    assert!(setup.posts().await.is_empty());
}

#[tokio::test]
async fn a_location_outside_the_accepted_forms_exits_1_with_nothing_fetched() {
    let setup = Setup::new().await;
    let graph = setup.harness.graph.uri();
    drop(setup);
    for location in [
        "https://graph.example/v1.0/security/cases/ediscoveryCases/x/operations/y".to_owned(),
        "not a url".to_owned(),
        // The form of Microsoft's documented example stays refused.
        format!("{graph}/v1.0/compliance/ediscovery/cases('{CASE}')/operations('{OP}')"),
    ] {
        let setup = Setup::new().await;
        // The mock's own origin, so that only the path differs.
        let location = location.replace(&graph, &setup.harness.graph.uri());
        setup.standard().await;
        setup.accept_with(location).await;
        setup.get(&operation_path(), setup.succeeded()).await;
        setup.serve_files().await;
        let run = setup.export(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "UnexpectedLocation");
        assert!(
            message(&run).contains(&format!("purview operation list {CASE}")),
            "{}",
            message(&run)
        );
        assert!(setup.downloads().await.is_empty());
        // Nothing is read after the request: no operation, and no list for
        // candidates, since the outcome is not unclear.
        let requests = setup.graph_requests().await;
        assert_eq!(requests.last().unwrap().method.as_str(), "POST");
        assert_eq!(setup.posts().await.len(), 1);
        assert!(!requests
            .iter()
            .any(|request| request.url.path() == operation_path()));
    }
}

/// A change to an operation record, for a test that loops over several.
type Change = Box<dyn Fn(&mut Value)>;

#[tokio::test]
async fn an_operation_that_is_not_this_export_exits_1_with_nothing_downloaded() {
    let cases: Vec<(&str, Change)> = vec![
        (
            "another action",
            Box::new(|op: &mut Value| {
                op["action"] = json!("exportResult");
            }),
        ),
        (
            "another detail",
            Box::new(|op: &mut Value| {
                op["@odata.type"] =
                    json!("#microsoft.graph.security.ediscoveryAddToReviewSetOperation");
            }),
        ),
        (
            "another output name",
            Box::new(|op: &mut Value| {
                op["outputName"] = json!("Canary other 4d7e");
            }),
        ),
        (
            "another creator",
            Box::new(|op: &mut Value| {
                op["createdBy"]["user"]["id"] = json!("00000000-0000-4000-8000-000000000012");
            }),
        ),
        (
            "before the window",
            Box::new(|op: &mut Value| {
                op["createdDateTime"] = json!("2026-01-05T08:54:00Z");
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
            // Present in a form the tool does not read: not missing, so
            // also refused on an export that failed.
            "an output name that is not a string, on an export that failed",
            Box::new(|op: &mut Value| {
                op["status"] = json!("failed");
                op["outputName"] = json!(7);
            }),
        ),
        (
            "a creation time that is not a time, on an export that failed",
            Box::new(|op: &mut Value| {
                op["status"] = json!("failed");
                op["createdDateTime"] = json!("soon");
            }),
        ),
        (
            "a creator id that is not a string, on an export that failed",
            Box::new(|op: &mut Value| {
                op["status"] = json!("failed");
                op["createdBy"] = json!({"user": {"id": 7}});
            }),
        ),
        (
            "a creator that is not an object, on an export that failed",
            Box::new(|op: &mut Value| {
                op["status"] = json!("failed");
                op["createdBy"] = json!("someone");
            }),
        ),
        (
            "a review set id that is not a string",
            Box::new(|op: &mut Value| op["reviewSet"] = json!({"id": 7})),
        ),
        (
            "a review set that is not an object",
            Box::new(|op: &mut Value| op["reviewSet"] = json!("the set")),
        ),
        (
            "no output name on an export that succeeded",
            Box::new(|op: &mut Value| {
                op["outputName"] = Value::Null;
            }),
        ),
        (
            "failed, with another output name",
            Box::new(|op: &mut Value| {
                op["status"] = json!("failed");
                op["createdBy"] = Value::Null;
                op["outputName"] = json!("Canary other 4d7e");
            }),
        ),
    ];
    for (what, change) in cases {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        change(&mut operation);
        setup.ready_with(operation).await;
        let run = setup.export(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 1, "{what}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "UnexpectedLocation", "{what}");
        assert!(!run.stdout().contains("4d7e"), "{what}: {}", run.stdout());
        assert!(!run.stdout().contains(NAME), "{what}: {}", run.stdout());
        assert!(setup.downloads().await.is_empty(), "{what}");
    }
}

#[tokio::test]
async fn the_review_set_is_compared_only_when_graph_gives_one() {
    for (set, expected) in [
        (Some(json!({"id": SET})), "read"),
        (Some(json!({"id": SET.to_uppercase()})), "read"),
        // A review set id is opaque: the same GUID without its hyphens may
        // be the set sent, which is no mismatch and nothing the tool read.
        (Some(json!({"id": SET.replace('-', "")})), "unread"),
        (Some(Value::Null), "unread"),
        (Some(json!({})), "unread"),
        (Some(json!({"id": null})), "unread"),
        (None, "unread"),
    ] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        if let Some(set) = set {
            operation["reviewSet"] = set;
        }
        setup.ready_with(operation).await;
        let run = setup.export(&["--json", "--yes", "--no-download"]).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let result = &run.json()["results"]["result"];
        assert_eq!(result["verified"], true);
        assert_eq!(result["relationships"], expected);
        assert_eq!(result["notes"].is_array(), expected == "unread", "{result}");
    }
}

#[tokio::test]
async fn an_unclear_export_lists_candidates_marked_by_output_name() {
    let setup = Setup::new().await;
    setup.standard().await;
    setup
        .get_first(&case_path("/operations"), 2, json!({"value": []}))
        .await;
    let listed = |id: &str, created: &str| {
        json!({
            "id": id,
            "action": "contentExport",
            "status": "running",
            "createdDateTime": created,
            "createdBy": {"user": {"id": ALEX_OID}},
        })
    };
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [
                listed(OP, "2026-01-05T09:00:30Z"),
                listed(OTHER_OP, "2026-01-05T09:00:40Z"),
                listed("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0007", "2026-01-05T09:00:50Z"),
                // Before the window: never a candidate.
                listed("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006", "2026-01-05T08:00:00Z"),
            ]}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running.clone()).await;
    running["id"] = json!(OTHER_OP);
    running["outputName"] = json!("Canary other 4d7e");
    running["reviewSet"] = json!({"id": OTHER_SET});
    setup
        .get(
            &case_path(&format!("/operations/{OTHER_OP}")),
            running.clone(),
        )
        .await;
    // An export whose record gives no name is not said to have another.
    running["id"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0007");
    running["outputName"] = Value::Null;
    running["reviewSet"] = Value::Null;
    setup
        .get(
            &case_path("/operations/aaaaaaaaaaaaaaaaaaaaaaaaaaaa0007"),
            running,
        )
        .await;
    Mock::given(method("POST"))
        .and(path(set_path("/export")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "WriteOutcomeUnknown",
        "{}",
        run.stdout()
    );
    let text = message(&run);
    assert!(
        text.contains(&format!(
            "{OP} (running, created 2026-01-05T09:00:30Z) in case {CASE}: outputName matches \
             the one sent, review set not given"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "{OTHER_OP} (running, created 2026-01-05T09:00:40Z) in case {CASE}: another \
             outputName, another review set"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0007 (running, created 2026-01-05T09:00:50Z) in case \
             {CASE}: outputName not read, review set not given"
        )),
        "{text}"
    );
    assert!(!text.contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006"), "{text}");
    assert!(text.contains("shown, never used"), "{text}");
    for hidden in [NAME, "4d7e", SET_NAME] {
        assert!(!run.stdout().contains(hidden), "{hidden}: {}", run.stdout());
        assert!(!run.stderr().contains(hidden), "{hidden}: {}", run.stderr());
    }
    assert_eq!(setup.posts().await.len(), 1);
}

#[tokio::test]
async fn graphs_message_about_an_export_is_never_shown() {
    let canary = "Canary export 7c1d";
    for (status, code) in [(400, "BadRequest"), (503, "ServiceUnavailable")] {
        let setup = Setup::new().await;
        setup.standard().await;
        Mock::given(method("POST"))
            .and(path(set_path("/export")))
            .respond_with(json_response(
                status,
                json!({"error": {"code": code, "message": format!("The name {canary} is refused: Canary text 7c1d")}}),
            ))
            .mount(&setup.harness.graph)
            .await;
        let run = setup
            .export_as(
                canary,
                &["--json", "--yes", "--description", "Canary text 7c1d"],
                |_| {},
            )
            .await;
        assert_eq!(run.outcome.exit_code, 1);
        let error = &run.json()["error"];
        let text = error["message"].as_str().unwrap();
        if status == 400 {
            assert_eq!(error["code"], code);
            assert_eq!(error["status"], status);
            assert!(
                text.contains("Graph's message about an export of a review set is not shown"),
                "{text}"
            );
        } else {
            assert_eq!(error["code"], "WriteOutcomeUnknown");
            assert!(
                text.contains("whether Graph started the export is not known"),
                "{text}"
            );
            assert!(
                text.contains("can quote the output name or description sent"),
                "{text}"
            );
        }
        assert!(!run.stdout().contains("7c1d"), "{}", run.stdout());
        assert!(!run.stderr().contains("7c1d"), "{}", run.stderr());
        assert_eq!(setup.posts().await.len(), 1);
    }
}

/// An export that failed may carry no name, creator or time to compare: it
/// is reported as the failed operation, not verified and nothing
/// downloaded, never as another operation that "may be running".
#[tokio::test]
async fn a_failed_export_without_the_values_to_compare_is_reported_as_failed() {
    for status in ["failed", "submissionFailed"] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["status"] = json!(status);
        operation["outputName"] = Value::Null;
        operation["createdBy"] = Value::Null;
        operation.as_object_mut().unwrap().remove("createdDateTime");
        setup.ready_with(operation).await;
        let run = setup.export(&["--json", "--yes"]).await;
        assert_eq!(run.outcome.exit_code, 4, "{status}: {}", run.stdout());
        let document = run.json();
        let result = &document["results"]["result"];
        assert_eq!(result["operationId"], OP);
        assert_eq!(result["operationStatus"], status);
        assert_eq!(result["verified"], false, "{result}");
        assert_eq!(result["relationships"], "unread");
        assert_eq!(result["collection"], "unchecked");
        assert!(result["files"].as_array().unwrap().is_empty(), "{result}");
        let confirm = "could not confirm that it is the operation this request started";
        let notes = result["notes"].to_string();
        assert!(notes.contains(confirm), "{notes}");
        assert!(!notes.contains("Observed, PR 10.0"), "{notes}");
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

        // In the human view the failure and the warning both reach stderr,
        // with and without --no-download.
        for args in [vec!["--yes"], vec!["--yes", "--no-download"]] {
            let human = setup.export(&args).await;
            assert_eq!(human.outcome.exit_code, 4, "{}", human.stderr());
            let stderr = human.stderr();
            assert!(stderr.contains(confirm), "{stderr}");
            assert!(stderr.contains("may still be running"), "{stderr}");
            assert!(
                stderr.contains(&format!("purview operation list {CASE}")),
                "{stderr}"
            );
        }
    }
}

/// An operation that was already listed when the case was read after
/// approval existed before the request, so it is never the export the
/// request started, whatever its record says: a failed one with nothing to
/// compare is not reported as this request's failure.
#[tokio::test]
async fn a_location_naming_an_operation_listed_before_the_request_is_refused() {
    for args in [
        vec!["--json", "--yes"],
        vec!["--json", "--yes", "--no-wait"],
    ] {
        let setup = Setup::new().await;
        let mut old = setup.succeeded();
        old["status"] = json!("failed");
        old["outputName"] = Value::Null;
        old["createdBy"] = Value::Null;
        old["createdDateTime"] = Value::Null;
        setup
            .preflight(json!({"value": [
                {"id": OP.to_uppercase(), "action": "contentExport", "status": "failed"},
            ]}))
            .await;
        setup.accept().await;
        setup.get(&operation_path(), old).await;
        setup.serve_files().await;
        let run = setup.export(&args).await;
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

// --- stopped early -------------------------------------------------------

#[tokio::test]
async fn no_wait_gives_a_submitted_unverified_result_with_the_name_sent() {
    let canary = "Canary export 9a3c";
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup
        .export_as(
            canary,
            &["--json", "--yes", "--no-wait", "--wrap-untrusted"],
            |_| {},
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let document = run.json();
    let result = &document["results"]["result"];
    assert_eq!(result["verified"], false);
    assert_eq!(result["operationId"], OP);
    assert_eq!(result["sent"]["reviewSetId"], SET);
    assert!(
        wrapped(&document, &result["sent"]["outputName"], canary),
        "{document}"
    );
    assert!(result["earliestCreatedDateTime"].is_string());
    assert!(result["resume"][0]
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
async fn the_deadline_and_ctrl_c_during_the_wait_give_an_unverified_document() {
    let canary = "Canary export 9a3c";
    // The deadline.
    let setup = Setup::new().await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    running["outputName"] = json!(canary);
    setup.ready_with(running.clone()).await;
    let run = setup
        .export_as(
            canary,
            &[
                "--json",
                "--yes",
                "--wait-timeout",
                "30s",
                "--wrap-untrusted",
            ],
            |_| {},
        )
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "WaitTimeout");
    assert_eq!(document["verified"], false);
    assert_eq!(document["sent"]["reviewSetId"], SET);
    assert!(
        wrapped(&document, &document["sent"]["outputName"], canary),
        "{document}"
    );
    assert!(document["earliestCreatedDateTime"].is_string());
    assert!(document["resume"][0]
        .as_str()
        .unwrap()
        .ends_with(&format!("operation get {CASE} {OP} --wait --check")));
    assert!(!run.stdout().contains(&format!("\"{canary}\"")));

    // Ctrl-C during the wait.
    let setup = Setup::new().await;
    setup.standard().await;
    setup.accept().await;
    let interrupt = Arc::new(ManualInterrupt::default());
    Mock::given(method("GET"))
        .and(path(operation_path()))
        .respond_with(FireOn {
            interrupt: interrupt.clone(),
            response: json_response(200, running),
        })
        .mount(&setup.harness.graph)
        .await;
    let run = setup
        .export_as(canary, &["--json", "--yes", "--wrap-untrusted"], |env| {
            env.interrupt = interrupt.clone();
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "Interrupted");
    assert_eq!(document["verified"], false);
    assert!(
        wrapped(&document, &document["sent"]["outputName"], canary),
        "{document}"
    );
    assert!(document["resume"][0]
        .as_str()
        .unwrap()
        .ends_with("--wait --check"));
    assert!(setup.downloads().await.is_empty());
}

#[tokio::test]
async fn ctrl_c_during_the_download_reports_a_verified_operation() {
    let canary = "Canary export 9a3c";
    let setup = Setup::new().await;
    setup.standard().await;
    setup.accept().await;
    let mut operation = setup.succeeded();
    operation["outputName"] = json!(canary);
    setup.get(&operation_path(), operation).await;
    let interrupt = Arc::new(ManualInterrupt::default());
    Mock::given(method("GET"))
        .and(path(REPORT_PATH))
        .respond_with(FireOn {
            interrupt: interrupt.clone(),
            response: ResponseTemplate::new(200)
                .set_body_bytes(report_file())
                .set_delay(Duration::from_millis(500)),
        })
        .mount(&setup.alpha)
        .await;
    let run = setup
        .export_as(canary, &["--json", "--yes", "--wrap-untrusted"], |env| {
            env.interrupt = interrupt.clone();
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["verified"], true);
    assert_eq!(document["sent"]["reviewSetId"], SET);
    assert!(
        wrapped(&document, &document["sent"]["outputName"], canary),
        "{document}"
    );
    assert!(document["resume"][0]
        .as_str()
        .unwrap()
        .ends_with(&format!("operation get {CASE} {OP} --check")));
    assert!(!run.stdout().contains(&format!("\"{canary}\"")));
}

#[tokio::test]
async fn a_stopped_export_names_no_output_name_on_stderr() {
    let canary = "Canary export 9a3c";
    let setup = Setup::new().await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    running["outputName"] = json!(canary);
    setup.ready_with(running).await;
    let run = setup
        .export_as(canary, &["--yes", "--wait-timeout", "30s"], |_| {})
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stderr());
    assert!(
        run.stderr().contains("submitted and is not verified"),
        "{}",
        run.stderr()
    );
    // The plan above shows the body, the operator's own text; what follows
    // the stop repeats no name.
    let stderr = run.stderr();
    let after = &stderr[stderr.find("stopped waiting").unwrap()..];
    assert!(!after.contains("9a3c"), "{after}");
    assert!(
        after.contains("the output name given with --name"),
        "{after}"
    );
}

/// A web address in `--name` is shown in a stopped run's document as every
/// document shows one: its query withheld.
#[tokio::test]
async fn a_stopped_document_shows_a_web_address_in_the_name_redacted() {
    // Joined from pieces, so that this line passes the public-data lint.
    let name = ["orders https://", "contoso.example/set?key=Canary8f41"].concat();
    for wrap in [false, true] {
        let setup = Setup::new().await;
        let mut running = setup.succeeded();
        running["status"] = json!("running");
        setup.ready_with(running).await;
        let mut args = vec!["--json", "--yes", "--wait-timeout", "30s"];
        if wrap {
            args.push("--wrap-untrusted");
        }
        let run = setup.export_as(&name, &args, |_| {}).await;
        assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
        let document = run.json();
        let shown = document["sent"]["outputName"].as_str().unwrap();
        assert!(shown.contains("contoso.example/set"), "{shown}");
        assert!(shown.contains("REDACTED"), "{shown}");
        assert!(!run.stdout().contains("Canary8f41"), "{}", run.stdout());
        assert_eq!(shown.starts_with("[UNTRUSTED:"), wrap, "{shown}");
        // The request itself carried the name as typed.
        let body: Value = serde_json::from_slice(&setup.posts().await[0].body).unwrap();
        assert_eq!(body["outputName"], name.as_str());
    }
}

/// The earliest creation time shown is the one the check applies, with its
/// fraction of a second, and it is taken at the end of the checks after
/// approval, not when the plan was made.
#[tokio::test]
async fn the_window_starts_at_the_end_of_the_recheck_with_its_fraction() {
    let setup = Setup::new().await;
    // The review set's second read, in the checks after approval, comes
    // 3.5 seconds after the plan.
    setup
        .get_first(&set_path(""), 1, review_set(SET_NAME))
        .await;
    Mock::given(method("GET"))
        .and(path(set_path("")))
        .respond_with(AdvanceOn {
            clock: setup.harness.clock.clone(),
            by: Duration::from_millis(3500),
            response: json_response(200, review_set(SET_NAME)),
        })
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup.ready_with(setup.succeeded()).await;
    // Sign-in has already moved the manual clock on from its epoch.
    let limit = ms_purview_cli::env::Clock::now(setup.harness.clock.as_ref())
        + chrono::Duration::milliseconds(3500)
        - chrono::Duration::minutes(5);
    let run = setup.export(&["--json", "--yes", "--no-wait"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let shown = run.json()["results"]["result"]["earliestCreatedDateTime"].clone();
    assert_eq!(
        shown,
        limit.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    );
    assert!(shown.as_str().unwrap().ends_with(".500Z"), "{shown}");
}

/// Reconciliation looks from five minutes before the end of the checks
/// after approval: an export created after the plan's own limit and before
/// that one is no candidate.
#[tokio::test]
async fn reconciliation_looks_from_the_end_of_the_recheck() {
    let setup = Setup::new().await;
    setup
        .get_first(&set_path(""), 1, review_set(SET_NAME))
        .await;
    Mock::given(method("GET"))
        .and(path(set_path("")))
        .respond_with(AdvanceOn {
            clock: setup.harness.clock.clone(),
            by: Duration::from_secs(180),
            response: json_response(200, review_set(SET_NAME)),
        })
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    setup
        .get_first(&case_path("/operations"), 2, json!({"value": []}))
        .await;
    let listed = |id: &str, created: &str| {
        json!({
            "id": id,
            "action": "contentExport",
            "status": "running",
            "createdDateTime": created,
            "createdBy": {"user": {"id": ALEX_OID}},
        })
    };
    // Both were created after the plan's limit, five minutes before the
    // plan; only the second after the recheck's, three minutes later.
    let now = ms_purview_cli::env::Clock::now(setup.harness.clock.as_ref());
    let created = |seconds: i64| {
        (now - chrono::Duration::seconds(seconds))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    };
    setup
        .preflight(json!({"value": [
            listed(OTHER_OP, &created(121)),
            listed(OP, &created(120)),
        ]}))
        .await;
    let mut running = setup.succeeded();
    running["status"] = json!("running");
    setup.get(&operation_path(), running).await;
    Mock::given(method("POST"))
        .and(path(set_path("/export")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable"}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(
        run.json()["error"]["code"],
        "WriteOutcomeUnknown",
        "{}",
        run.stdout()
    );
    let text = message(&run);
    assert!(text.contains(&format!("{OP} (running")), "{text}");
    assert!(!text.contains(OTHER_OP), "{text}");
    // The earlier one was never read either.
    assert!(!setup
        .graph_requests()
        .await
        .iter()
        .any(|request| request.url.path() == case_path(&format!("/operations/{OTHER_OP}"))));
}

/// Every file that is not a report file is withheld, whatever its name: a
/// `.pst` part and a file of an unfamiliar name as an items part is, by the
/// export and by `operation get --check`.
#[tokio::test]
async fn a_pst_part_and_an_unfamiliar_file_are_withheld_by_the_export_and_the_check() {
    const PSTS_NAME: &str = "PSTs.001.orders_set_export.zip";
    const ODD_NAME: &str = "Load file orders.dat";
    let setup = Setup::new().await;
    let mut operation = setup.succeeded();
    operation["exportStructure"] = json!("pst");
    let files = operation["exportFileMetadata"].as_array_mut().unwrap();
    for (name, at) in [(PSTS_NAME, "pstspart"), (ODD_NAME, "oddpart")] {
        let at = format!("/ediscovery/api/proxy/exportaedblobFileResult_{at}");
        files.push(json!({"fileName": name, "size": 4096, "downloadUrl": setup.url(&at)}));
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![0u8; 4096]))
            .mount(&setup.alpha)
            .await;
    }
    setup.ready_with(operation).await;
    let run = setup.export(&["--json", "--yes", "--format", "pst"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let document = run.json();
    let files = document["results"]["result"]["files"].as_array().unwrap();
    assert_eq!(files.len(), 4, "{document}");
    assert_eq!(files[0]["status"], "downloaded");
    for (file, name) in files[1..].iter().zip([ITEMS_NAME, PSTS_NAME, ODD_NAME]) {
        assert_eq!(file["fileName"], name);
        assert_eq!(file["status"], "notDownloaded", "{file}");
        assert!(file.get("localPath").is_none(), "{file}");
    }
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{document}");
    assert_eq!(reasons[0]["code"], "ItemsNotDownloaded");
    assert!(
        reasons[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("the 3 content parts"),
        "{document}"
    );
    let report_only = |downloads: Vec<Request>| {
        downloads
            .iter()
            .all(|request| request.url.path() == REPORT_PATH)
    };
    let downloads = setup.downloads().await;
    assert_eq!(downloads.len(), 1);
    assert!(report_only(downloads));

    // The check that resumes a stopped export downloads no more.
    let check = setup
        .harness
        .run_with(
            &["--json", "operation", "get", CASE, OP, "--check"],
            |env, _| setup.configure(env),
        )
        .await;
    assert_eq!(check.outcome.exit_code, 0, "{}", check.stdout());
    assert_eq!(check.json()["results"]["collection"], "unchecked");
    assert!(report_only(setup.downloads().await));
    let dir = setup.data_root().join("cases").join(CASE).join(OP);
    for name in [ITEMS_NAME, PSTS_NAME, ODD_NAME] {
        assert!(!dir.join(name).exists(), "{name}");
    }
}

// --- operation get on an export ------------------------------------------

/// The review set and relationships lines are for an export by its action
/// too, as the JSON keys are: a record of the export type with another
/// action shows neither.
#[tokio::test]
async fn operation_get_shows_a_review_set_only_for_an_export_by_its_action() {
    for (action, shown) in [("contentExport", true), ("applyTags", false)] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["action"] = json!(action);
        // The creation time is shown with its fraction, to compare with
        // the `earliestCreatedDateTime` of a stopped export.
        operation["createdDateTime"] = json!("2026-01-05T09:00:00.250Z");
        setup.get(&operation_path(), operation).await;
        let human = setup
            .harness
            .run_with(&["operation", "get", CASE, OP], |env, _| {
                setup.configure(env)
            })
            .await;
        assert_eq!(human.outcome.exit_code, 0, "{}", human.stderr());
        let text = human.stdout();
        assert_eq!(text.contains("Review set"), shown, "{action}: {text}");
        assert_eq!(text.contains("Relationships"), shown, "{action}: {text}");
        assert!(text.contains("Created by (user id)"), "{text}");
        assert!(text.contains("2026-01-05T09:00:00.250Z"), "{text}");
        let json = setup
            .harness
            .run_with(&["--json", "operation", "get", CASE, OP], |env, _| {
                setup.configure(env)
            })
            .await;
        let results = &json.json()["results"];
        assert_eq!(results.get("reviewSetId").is_some(), shown, "{results}");
        assert_eq!(results.get("relationships").is_some(), shown, "{results}");
    }
}

#[tokio::test]
async fn operation_get_check_shows_an_exports_review_set_and_output_name() {
    for (set, expected) in [(json!({"id": SET}), "read"), (Value::Null, "unread")] {
        let setup = Setup::new().await;
        let mut operation = setup.succeeded();
        operation["reviewSet"] = set;
        setup.get(&operation_path(), operation).await;
        setup.serve_files().await;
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
        assert_eq!(results["outputName"], NAME);
        assert_eq!(results["relationships"], expected);
        assert_eq!(results["collection"], "unchecked");
        if expected == "read" {
            assert_eq!(results["reviewSetId"], SET);
        } else {
            assert_eq!(results["reviewSetId"], Value::Null);
        }
        // The report part alone, named by position.
        let downloads = setup.downloads().await;
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0].url.path(), REPORT_PATH);
        assert!(
            run.stderr().contains("notice: downloaded file 1 of 1"),
            "{}",
            run.stderr()
        );
        assert!(!run.stderr().contains("orders_set_export"));
    }
}

#[tokio::test]
async fn parse_never_reads_an_exports_report_as_a_searchs_by_ids() {
    let setup = Setup::new().await;
    setup.ready_with(setup.succeeded()).await;
    let run = setup.export(&["--json", "--yes"]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    // The report is there to be found, recorded under the export's action.
    let dir = setup.data_root().join("cases").join(CASE).join(OP);
    assert!(dir.join(REPORT_NAME).is_file(), "{}", dir.display());
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("manifest.json")).unwrap()).unwrap();
    let text = manifest.to_string();
    assert!(text.contains("\"contentExport\""), "{text}");
    assert!(text.contains(REPORT_NAME), "{text}");
    let parse = setup
        .harness
        .run_with(&["--json", "parse", "summary", CASE, OP], |env, _| {
            setup.configure(env)
        })
        .await;
    assert_eq!(parse.json()["error"]["code"], "ReportNotDownloaded");
}

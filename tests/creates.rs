//! In-process flows of `case create` and `search create` through
//! `cli::execute_with` (`docs/SPEC.md` section 8.5, flows 1, 2 and 7),
//! against a wiremock Graph and identity platform that record every
//! request, an in-memory credential store and a manual clock.

use crate::support;

use std::time::Duration;

use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, Request, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const NEW_CASE: &str = "00000000-0000-4000-8000-000000000041";
const NEW_SEARCH: &str = "00000000-0000-4000-8000-000000000061";
/// The default case name for `--topic "Orders review"` at the harness's
/// clock, 2026-01-05.
const CASE_NAME: &str = "Records research - Orders review 2026-01";
const CASE_DESCRIPTION: &str = "Requested by alex.wilber@contoso.example. Searches made by \
                                purview-cli, with no custodians or holds. [created-by:purview-cli]";
const QUERY: &str = "\"orders-api\" AND participants:alex@contoso.example";

fn searches_path() -> String {
    format!("{CASES}/{CASE}/searches")
}

async fn signed_in() -> Harness {
    let harness = Harness::new().await;
    sign_in_alex(&harness).await;
    harness
}

fn page(items: Vec<Value>) -> Value {
    json!({ "value": items })
}

fn case(id: &str, name: &str, status: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "status": status,
        "createdDateTime": "2025-06-15T09:00:00Z",
    })
}

fn search(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "contentQuery": "\"supplier-contract\"",
        "dataSourceScopes": "allTenantMailboxes",
        "createdDateTime": "2026-01-02T10:20:00Z",
    })
}

async fn mount_get(harness: &Harness, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(200, body))
        .mount(&harness.graph)
        .await;
}

/// A GET that answers `first` once, then `later`: a list before and after
/// a write.
async fn mount_get_then(harness: &Harness, at: &str, first: Value, later: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(200, first))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(200, later))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
}

async fn mount_post(harness: &Harness, at: &str, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(at))
        .respond_with(response)
        .mount(&harness.graph)
        .await;
}

fn created_case() -> ResponseTemplate {
    json_response(201, {
        let mut record = case(NEW_CASE, CASE_NAME, "active");
        record["description"] = json!(CASE_DESCRIPTION);
        record
    })
}

fn created_search(query: &str) -> ResponseTemplate {
    json_response(
        201,
        json!({
            "id": NEW_SEARCH,
            "displayName": "orders-api-mail",
            "contentQuery": query,
            "dataSourceScopes": "allTenantMailboxes",
        }),
    )
}

async fn graph_requests(harness: &Harness) -> Vec<Request> {
    harness
        .graph
        .received_requests()
        .await
        .expect("the mock Graph records requests")
}

/// The Graph requests that were not GETs.
async fn writes(harness: &Harness) -> Vec<Request> {
    graph_requests(harness)
        .await
        .into_iter()
        .filter(|request| request.method.as_str() != "GET")
        .collect()
}

fn case_create<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["case", "create", "--topic", "Orders review"];
    args.extend_from_slice(extra);
    args
}

fn search_create(extra: &[&'static str]) -> Vec<&'static str> {
    let mut args = vec![
        "search",
        "create",
        CASE,
        "--name",
        "orders-api-mail",
        "--term",
        "orders-api",
        "--participant",
        "alex@contoso.example",
    ];
    args.extend_from_slice(extra);
    args
}

/// Writes `naming` into config.json, keeping the rest.
fn set_naming(harness: &Harness, naming: Value) {
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config["naming"] = naming;
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
}

// Flow 1: case create.

#[tokio::test]
async fn case_create_with_yes_sends_the_planned_body_once() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        CASES,
        page(vec![case(
            CASE,
            "Records research - Orders review 2025-12",
            "active",
        )]),
    )
    .await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let posts = writes(&harness).await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].method.as_str(), "POST");
    assert_eq!(posts[0].url.path(), CASES);
    let expected =
        format!("{{\"description\":\"{CASE_DESCRIPTION}\",\"displayName\":\"{CASE_NAME}\"}}");
    assert_eq!(String::from_utf8_lossy(&posts[0].body), expected);
    let document = run.json();
    let results = &document["results"];
    assert_eq!(results["applied"], true);
    assert_eq!(results["plan"]["command"], "case create");
    assert_eq!(results["plan"]["path"], "/security/cases/ediscoveryCases");
    assert_eq!(results["plan"]["body"]["displayName"], CASE_NAME);
    assert_eq!(
        results["plan"]["digest"],
        sha256_hex(&format!(
            "POST\n/security/cases/ediscoveryCases\n{expected}"
        ))
    );
    assert_eq!(results["result"]["id"], NEW_CASE);
    assert_eq!(results["result"]["status"], "active");
    assert!(run.stderr().is_empty(), "{}", run.stderr());
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn case_create_without_yes_exits_3_and_sends_nothing() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--json"])).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "ConfirmationRequired");
    assert_eq!(document["plan"]["body"]["displayName"], CASE_NAME);
    assert_eq!(
        document["plan"]["preflight"][0],
        "cases listed: 0; none has this name"
    );
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn case_create_dry_run_plans_without_sending() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--dry-run", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let text = run.stdout();
    assert!(text.contains("Plan: purview case create"), "{text}");
    assert!(text.contains(CASE_NAME), "{text}");
    assert!(
        text.contains("Adds no custodians, data sources or holds."),
        "{text}"
    );
    assert!(text.ends_with("Dry run: nothing was sent.\n"), "{text}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_bad_volume_setting_does_not_stop_case_create() {
    let harness = signed_in().await;
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config["volume"] = json!({"warn_hits": "many"});
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    mount_get(&harness, CASES, page(vec![])).await;
    let run = harness.run(&case_create(&["--dry-run", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_bad_teams_context_setting_does_not_stop_case_create() {
    let harness = signed_in().await;
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config["defaults"] = json!({"teams_context": "off"});
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    mount_get(&harness, CASES, page(vec![])).await;
    let run = harness.run(&case_create(&["--dry-run", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_name_used_by_a_closed_case_is_refused_with_ids_not_the_name() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        CASES,
        page(vec![
            case(CASE, CASE_NAME, "closed"),
            case(NEW_CASE, "Another case", "active"),
        ]),
    )
    .await;
    mount_post(&harness, CASES, created_case()).await;
    for extra in [
        &["--json", "--yes"][..],
        &["--json", "--yes", "--reuse-existing"],
    ] {
        let run = harness.run(&case_create(extra)).await;
        assert_eq!(run.outcome.exit_code, 1, "{extra:?}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "CaseNameInUse", "{extra:?}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(&format!("{CASE} (closed")), "{message}");
        assert!(!message.contains("Orders review"), "{message}");
        assert!(!message.contains(NEW_CASE), "{message}");
    }
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn one_active_case_with_the_name_is_reused_only_when_asked() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![case(CASE, CASE_NAME, "active")])).await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert_eq!(run.json()["error"]["code"], "CaseNameInUse");
    assert!(message.contains("--reuse-existing"), "{message}");

    let run = harness
        .run(&case_create(&["--json", "--yes", "--reuse-existing"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(results["applied"], false);
    assert_eq!(results["reused"], true);
    assert_eq!(results["plan"], Value::Null);
    assert_eq!(results["result"]["id"], CASE);

    let run = harness.run(&case_create(&["--reuse-existing"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let record = serde_json::to_string_pretty(&case(CASE, CASE_NAME, "active")).unwrap();
    assert_eq!(
        run.stdout(),
        format!("Reused: case {CASE} is active and has the name; nothing was sent.\n{record}\n")
    );
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn two_cases_with_the_name_are_refused_even_with_reuse() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        CASES,
        page(vec![
            case(CASE, CASE_NAME, "active"),
            case(NEW_CASE, CASE_NAME, "active"),
        ]),
    )
    .await;
    let run = harness
        .run(&case_create(&["--json", "--yes", "--reuse-existing"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    let error = &run.json()["error"];
    assert_eq!(error["code"], "CaseNameInUse");
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with("2 cases"), "{message}");
    assert!(
        message.contains(CASE) && message.contains(NEW_CASE),
        "{message}"
    );
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_case_list_that_does_not_reach_its_last_page_refuses() {
    let harness = signed_in().await;
    let next = format!("{}{CASES}?$skiptoken=2", harness.graph.uri());
    Mock::given(method("GET"))
        .and(path(CASES))
        .and(wiremock::matchers::query_param("$skiptoken", "2"))
        .respond_with(json_response(
            500,
            json!({"error": {"code": "InternalServerError"}}),
        ))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    mount_get(
        &harness,
        CASES,
        json!({"value": [], "@odata.nextLink": next}),
    )
    .await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(writes(&harness).await.is_empty());
}

/// A paging link to another collection is refused: the name-in-use check
/// fails, and the other collection is never read.
#[tokio::test]
async fn a_case_list_paging_to_another_collection_refuses() {
    let harness = signed_in().await;
    let other = format!("{CASES}/{NEW_CASE}/searches");
    let next = format!("{}{other}?$skiptoken=2", harness.graph.uri());
    Mock::given(method("GET"))
        .and(path(other.as_str()))
        .respond_with(json_response(200, page(vec![])))
        .mount(&harness.graph)
        .await;
    mount_get(
        &harness,
        CASES,
        json!({"value": [], "@odata.nextLink": next}),
    )
    .await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
    let requests = harness.graph.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|r| r.url.path() == other),
        "the other collection was read"
    );
}

#[tokio::test]
async fn overrides_keep_the_marker_and_the_requester_is_used() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    let run = harness
        .run(&case_create(&["--json", "--requester", "Legal team"]))
        .await;
    assert_eq!(run.outcome.exit_code, 3);
    assert_eq!(
        run.json()["plan"]["body"]["description"],
        "Requested by Legal team. Searches made by purview-cli, with no custodians or holds. \
         [created-by:purview-cli]"
    );
    let run = harness
        .run(&case_create(&[
            "--json",
            "--name",
            "  Orders review  ",
            "--description",
            "For the orders audit",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 3);
    let body = &run.json()["plan"]["body"];
    assert_eq!(body["displayName"], "Orders review");
    assert_eq!(
        body["description"],
        "For the orders audit [created-by:purview-cli]"
    );
}

#[tokio::test]
async fn a_template_that_cannot_render_fails_before_any_request() {
    let harness = signed_in().await;
    set_naming(&harness, json!({"case_name": "Case {query_summary}"}));
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("naming.case_name"), "{message}");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn an_answer_that_differs_from_the_observed_one_is_a_warning() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(
        &harness,
        CASES,
        json_response(200, case(NEW_CASE, CASE_NAME, "closing")),
    )
    .await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(
        stderr.contains("HTTP 200, where 201 was observed"),
        "{stderr}"
    );
    assert!(stderr.contains("status is closing"), "{stderr}");
}

/// #53: with `--wrap-untrusted`, the text the command itself sent is left
/// unwrapped where the document repeats it, and wrapped where Graph's
/// answer differs from it.
#[tokio::test]
async fn wrap_untrusted_leaves_the_text_the_command_sent() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(&harness, CASES, created_case()).await;
    // A dry run: the plan's own body.
    let run = harness
        .run(&case_create(&["--json", "--dry-run", "--wrap-untrusted"]))
        .await;
    let document = run.json();
    assert_eq!(
        document["results"]["plan"]["body"]["displayName"],
        CASE_NAME
    );
    assert_eq!(
        document["results"]["plan"]["body"]["description"],
        CASE_DESCRIPTION
    );
    assert!(document.get("untrustedNotice").is_some());
    // A refused plan (exit 3) is the same.
    let run = harness
        .run(&case_create(&["--json", "--wrap-untrusted"]))
        .await;
    assert_eq!(run.outcome.exit_code, 3);
    assert_eq!(run.json()["plan"]["body"]["displayName"], CASE_NAME);
    // Applied: Graph's echo equals what was sent, so it is not wrapped.
    let run = harness
        .run(&case_create(&["--json", "--yes", "--wrap-untrusted"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    let results = &document["results"];
    assert_eq!(results["plan"]["body"]["displayName"], CASE_NAME);
    assert_eq!(results["result"]["displayName"], CASE_NAME);
    assert_eq!(results["result"]["description"], CASE_DESCRIPTION);
}

#[tokio::test]
async fn wrap_untrusted_leaves_the_query_search_create_sent() {
    let harness = ready_for_search(created_search("\"orders-api\"")).await;
    let run = harness
        .run(&search_create(&["--json", "--dry-run", "--wrap-untrusted"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    let body = &document["results"]["plan"]["body"];
    for key in ["displayName", "description", "contentQuery"] {
        let text = body[key].as_str().unwrap();
        assert!(!text.is_empty() && !text.contains("[UNTRUSTED:"), "{key}");
    }
    assert!(document.get("untrustedNotice").is_some());
    // Applied: an equal echo of the name is left, and a query that Graph
    // returns changed is wrapped.
    let run = harness
        .run(&search_create(&["--json", "--yes", "--wrap-untrusted"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let result = run.json()["results"]["result"].clone();
    assert_eq!(result["displayName"], "orders-api-mail");
    let query = result["contentQuery"].as_str().unwrap();
    assert!(query.starts_with("[UNTRUSTED:"), "{query}");
}

#[tokio::test]
async fn wrap_untrusted_wraps_an_echo_that_differs_from_the_text_sent() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    // Graph answers with another name, and with the name sent under
    // another key.
    let mut record = case(NEW_CASE, "Another name", "active");
    record["description"] = json!(CASE_NAME);
    mount_post(&harness, CASES, json_response(201, record)).await;
    let run = harness
        .run(&case_create(&["--json", "--yes", "--wrap-untrusted"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    let result = &document["results"]["result"];
    for key in ["displayName", "description"] {
        let text = result[key].as_str().unwrap();
        assert!(text.starts_with("[UNTRUSTED:"), "{key}: {text}");
    }
    assert_eq!(
        document["results"]["plan"]["body"]["displayName"],
        CASE_NAME
    );
}

/// A name that holds a web address is wrapped even when Graph's answer,
/// once redacted, prints as the name sent.
#[tokio::test]
async fn wrap_untrusted_wraps_a_sent_name_that_holds_a_web_address() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    let sent = "https://contoso.example/case";
    let record = case(NEW_CASE, "https://contoso.example/case#note", "active");
    mount_post(&harness, CASES, json_response(201, record)).await;
    let run = harness
        .run(&[
            "case",
            "create",
            "--topic",
            "Orders review",
            "--name",
            sent,
            "--json",
            "--yes",
            "--wrap-untrusted",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let document = run.json();
    for value in [
        &document["results"]["plan"]["body"]["displayName"],
        &document["results"]["result"]["displayName"],
    ] {
        assert!(
            value.as_str().unwrap().starts_with("[UNTRUSTED:"),
            "{value}"
        );
    }
}

// Flow 2: search create.

#[tokio::test]
async fn names_and_descriptions_a_plan_would_not_show_are_refused() {
    // Joined from pieces for the public-data lint.
    let token = ["ey", "Jcanary.def.ghi"].concat();
    let spaced = "canary\u{a0}orders".to_owned();
    let flagged: Vec<(Vec<&str>, &str)> = vec![
        (case_create(&["--name", token.as_str()]), "--name"),
        (
            case_create(&["--description", spaced.as_str()]),
            "--description",
        ),
        (
            vec![
                "search",
                "create",
                CASE,
                "--name",
                token.as_str(),
                "--term",
                "orders-api",
                "--participant",
                "alex@contoso.example",
            ],
            "--name",
        ),
        (
            vec![
                "search",
                "create",
                CASE,
                "--name",
                "n",
                "--description",
                spaced.as_str(),
                "--term",
                "orders-api",
                "--participant",
                "alex@contoso.example",
            ],
            "--description",
        ),
        (
            vec!["review-set", "create", CASE, "--name", token.as_str()],
            "--name",
        ),
    ];
    for (mut args, what) in flagged {
        let harness = signed_in().await;
        args.extend(["--json", "--yes"]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message.starts_with(&format!("{what} holds ")) && message.contains("which a plan"),
            "{args:?}: {message}"
        );
        assert!(!message.contains("canary"), "{message}");
        assert!(graph_requests(&harness).await.is_empty(), "{args:?}");
    }
    // Rendered from the naming templates, before any request.
    for (key, args) in [
        ("case_name", case_create(&["--json", "--yes"])),
        (
            "search_description",
            vec![
                "search",
                "create",
                CASE,
                "--name",
                "n",
                "--term",
                "orders-api",
                "--participant",
                "alex@contoso.example",
                "--json",
                "--yes",
            ],
        ),
    ] {
        let harness = signed_in().await;
        let mut naming = harness.config()["naming"].clone();
        if !naming.is_object() {
            naming = json!({});
        }
        naming[key] = json!(token);
        set_naming(&harness, naming);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{key}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains("which a plan"), "{message}");
        assert!(message.contains(&format!("naming.{key}")), "{message}");
        assert!(writes(&harness).await.is_empty(), "{key}");
    }
}

/// A description may hold a web address, which a plan shows redacted (its
/// query as `?REDACTED`, a host alone with `/`); the body sends it as
/// typed.
#[tokio::test]
async fn a_description_with_a_web_address_is_planned_and_sent_as_typed() {
    // Joined from pieces, so that these lines pass the public-data lint.
    let query_link = ["see https://", "contoso.example/orders?id=7"].concat();
    let bare_host = ["https://", "contoso.example"].concat();
    for link in [query_link, bare_host] {
        let harness = signed_in().await;
        mount_get(&harness, CASES, page(Vec::new())).await;
        let run = harness
            .run(&case_create(&[
                "--description",
                &link,
                "--json",
                "--dry-run",
            ]))
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{link}: {}", run.stdout());
        let body = &run.json()["results"]["plan"]["body"];
        assert!(body["description"]
            .as_str()
            .unwrap()
            .contains("contoso.example"));
        let harness = ready_for_search(created_search("\"orders-api\"")).await;
        let mut args = search_create(&["--json", "--dry-run"]);
        args.extend(["--description", link.as_str()]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{link}: {}", run.stdout());
    }
}

/// A token shape inside a link's query refuses, though the plan would
/// hide the query.
#[tokio::test]
async fn a_description_with_a_token_in_a_link_query_is_refused() {
    // Joined from pieces, so that this line passes the public-data lint.
    let link = [
        "see https://",
        "contoso.example/view?token=ey",
        "Jcanary.def.ghi",
    ]
    .concat();
    let harness = signed_in().await;
    let run = harness
        .run(&case_create(&["--description", &link, "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.starts_with("--description holds a word shaped like a token"),
        "{message}"
    );
    assert!(!message.contains("canary"), "{message}");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn search_create_refuses_a_query_a_plan_would_not_show_as_sent() {
    // A token-shaped word is shown redacted and a non-breaking space as a
    // plain space; joined from pieces for the public-data lint.
    for term in [
        ["ey", "Jcanary.def.ghi"].concat(),
        "canary\u{a0}orders".to_owned(),
    ] {
        let kql = format!("participants:alex@contoso.example AND \"{term}\"");
        for (flags, what) in [
            (
                vec!["--term", "orders-api", "--term", term.as_str()],
                "--term #2",
            ),
            (vec!["--kql", kql.as_str()], "--kql"),
        ] {
            let harness = signed_in().await;
            let mut args = vec!["--json", "--yes", "search", "create", CASE, "--name", "n"];
            args.extend(flags);
            if what != "--kql" {
                args.extend(["--participant", "alex@contoso.example"]);
            }
            let run = harness.run(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{what}: {}", run.stdout());
            let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
            assert!(
                message.starts_with(&format!("{what} holds ")) && message.contains("which a plan"),
                "{message}"
            );
            assert!(!message.contains("canary"), "{message}");
            assert!(graph_requests(&harness).await.is_empty());
        }
    }
}

#[tokio::test]
async fn a_guard_refusal_sends_no_request() {
    let harness = signed_in().await;
    let run = harness
        .run(&[
            "--json",
            "--yes",
            "search",
            "create",
            CASE,
            "--name",
            "n",
            "--term",
            "retention",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "GenericQuery");
    assert!(graph_requests(&harness).await.is_empty());
    assert!(harness
        .identity
        .received_requests()
        .await
        .expect("the mock identity platform records requests")
        .is_empty());
}

async fn ready_for_search(post: ResponseTemplate) -> Harness {
    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    mount_get(
        &harness,
        &searches_path(),
        page(vec![search(
            "00000000-0000-4000-8000-000000000051",
            "Other",
        )]),
    )
    .await;
    mount_post(&harness, &searches_path(), post).await;
    harness
}

#[tokio::test]
async fn search_create_sends_one_post_to_the_searches_path_only() {
    let harness = ready_for_search(created_search(QUERY)).await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    let requests = graph_requests(&harness).await;
    let writes: Vec<&Request> = requests
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].method.as_str(), "POST");
    assert_eq!(writes[0].url.path(), searches_path());
    for request in &requests {
        let at = request.url.path().to_ascii_lowercase();
        for part in ["custodian", "noncustodial", "legalhold", "sources"] {
            assert!(!at.contains(part), "{} {at}", request.method);
        }
    }
    let expected = format!(
        "{{\"contentQuery\":{},\"dataSourceScopes\":\"allTenantMailboxes\",\"description\":{},\
         \"displayName\":\"orders-api-mail\"}}",
        serde_json::to_string(QUERY).unwrap(),
        serde_json::to_string(&format!("{QUERY} [created-by:purview-cli]")).unwrap(),
    );
    assert_eq!(String::from_utf8_lossy(&writes[0].body), expected);
    let results = &run.json()["results"];
    assert_eq!(results["applied"], true);
    assert_eq!(results["result"]["id"], NEW_SEARCH);
    let preflight = &results["plan"]["preflight"];
    assert_eq!(preflight[0], format!("case {CASE}: active"));
    assert_eq!(preflight[2], "guard: the query is narrowed");
}

#[tokio::test]
async fn search_create_without_yes_exits_3_and_sends_nothing() {
    let harness = ready_for_search(created_search(QUERY)).await;
    let run = harness.run(&search_create(&["--json"])).await;
    assert_eq!(run.outcome.exit_code, 3);
    assert_eq!(run.json()["plan"]["body"]["contentQuery"], QUERY);
    assert!(writes(&harness).await.is_empty());
}

/// The digests of two ordinary queries, recorded before `--kql` was
/// trimmed and the query flags were checked as text sent: the checks must
/// leave the body of a query that was already valid byte for byte the same.
#[tokio::test]
async fn an_ordinary_query_keeps_its_digest() {
    let harness = ready_for_search(created_search(QUERY)).await;
    let run = harness
        .run(&search_create(&[
            "--json",
            "--dry-run",
            "--exclude-from",
            "sam@contoso.example",
            "--since",
            "2025-01-01",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["plan"]["digest"],
        "abfade2948873e402b6e911588fb99d41d56dadccb1c0772b721998bbb0f8830"
    );
    let run = harness
        .run(&[
            "--json",
            "--dry-run",
            "search",
            "create",
            CASE,
            "--name",
            "orders-api-mail",
            "--kql",
            QUERY,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["plan"]["digest"],
        "5cb3833743f3c140c01e20f5fc020c9cbea125bab1347b18da60ba61061fcec0"
    );
}

/// `search create --kql <query> --dry-run`, under `--json`.
fn kql_dry_run(query: &str) -> Vec<&str> {
    vec![
        "--json",
        "--dry-run",
        "search",
        "create",
        CASE,
        "--name",
        "orders-api-mail",
        "--kql",
        query,
    ]
}

#[tokio::test]
async fn a_padded_kql_is_trimmed_and_keeps_its_inner_line_breaks() {
    let harness = ready_for_search(created_search(QUERY)).await;
    let padded = format!(" \n\t{QUERY} \r\n");
    let run = harness.run(&kql_dry_run(&padded)).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["body"]["contentQuery"], QUERY);
    // The same body, so the same digest, as the query given unpadded.
    assert_eq!(
        plan["digest"],
        "5cb3833743f3c140c01e20f5fc020c9cbea125bab1347b18da60ba61061fcec0"
    );
    let multiline = "\"orders-api\" AND\n\tparticipants:alex@contoso.example";
    let run = harness
        .run(&kql_dry_run(&format!("\n {multiline}\n")))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(
        run.json()["results"]["plan"]["body"]["contentQuery"],
        multiline
    );
}

#[tokio::test]
async fn a_blank_kql_is_refused_before_sign_in() {
    let harness = signed_in().await;
    let run = harness.run(&kql_dry_run(" \n\t ")).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("--kql was given an empty value"),
        "{message}"
    );
    assert_eq!(run.stderr(), "");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn a_query_flag_with_a_hidden_character_is_refused_by_flag_and_position() {
    // Each value holds the canary, which no output may repeat. A character
    // at either end of an address was trimmed away by the query builder
    // before it was checked.
    const CANARY: &str = "canaryq7";
    let cases: [(&[&str], &str); 8] = [
        (
            &["--kql", "\"canaryq7\u{200B}\" AND subject:orders"],
            "--kql ",
        ),
        (
            &["--kql", "\"canaryq7\" AND\u{0007} subject:orders"],
            "--kql ",
        ),
        (
            &["--kql", "\"canaryq7\" AND subject:orders\u{2028}"],
            "--kql ",
        ),
        // The parser reads a line separator inside a phrase as part of it.
        (
            &["--kql", "\"canaryq7\u{2028}orders\" AND subject:orders"],
            "--kql ",
        ),
        (
            &["--term", "orders", "--term", "canaryq7\u{2028}"],
            "--term #2 ",
        ),
        (
            &[
                "--term",
                "orders",
                "--participant",
                "alex@contoso.example",
                "--participant",
                "canaryq7@contoso.example\t",
            ],
            "--participant #2 ",
        ),
        (
            &[
                "--term",
                "orders",
                "--exclude-from",
                "\u{200B}canaryq7@contoso.example",
            ],
            "--exclude-from #1 ",
        ),
        (
            &[
                "--term",
                "orders",
                "--exclude-from",
                "sam@contoso.example",
                "--exclude-from",
                "canaryq7@contoso.example\n",
            ],
            "--exclude-from #2 ",
        ),
    ];
    for (query, named) in cases {
        let harness = signed_in().await;
        let mut args = vec![
            "--json",
            "--yes",
            "search",
            "create",
            CASE,
            "--name",
            "orders-api-mail",
        ];
        args.extend_from_slice(query);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{named}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "CommandFailed", "{named}");
        let message = error["message"].as_str().unwrap().to_owned();
        assert!(message.starts_with(named), "{named}: {message}");
        assert!(message.contains("control or invisible"), "{message}");
        assert!(!run.stdout().contains(CANARY), "{named}");
        assert_eq!(run.stderr(), "", "{named}");
        assert!(graph_requests(&harness).await.is_empty(), "{named}");
        assert!(
            harness
                .identity
                .received_requests()
                .await
                .expect("the mock identity platform records requests")
                .is_empty(),
            "{named}"
        );
    }
}

#[tokio::test]
async fn a_search_name_in_use_is_refused() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    mount_get(
        &harness,
        &searches_path(),
        page(vec![search(
            "00000000-0000-4000-8000-000000000051",
            "orders-api-mail",
        )]),
    )
    .await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let error = &run.json()["error"];
    assert_eq!(error["code"], "SearchNameInUse");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("00000000-0000-4000-8000-000000000051"),
        "{message}"
    );
    assert!(!message.contains("orders-api-mail"), "{message}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_case_that_is_not_active_is_refused() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        case(CASE, "Closed case", "closed"),
    )
    .await;
    mount_get(&harness, &searches_path(), page(vec![])).await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "CaseNotActive");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_case_named_by_its_display_name_is_resolved_and_said_in_the_plan() {
    let harness = ready_for_search(created_search(QUERY)).await;
    mount_get(
        &harness,
        CASES,
        graph_fixture("cases-list.json", &harness.graph.uri()),
    )
    .await;
    let mut args = search_create(&["--json"]);
    args[2] = "Records research - Orders review";
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let plan = &run.json()["plan"];
    assert_eq!(
        plan["path"],
        format!("/security/cases/ediscoveryCases/{CASE}/searches")
    );
    // The match is in the plan's preflight, not on stderr.
    assert_eq!(
        plan["preflight"][0],
        format!("case {CASE}: active, matched by its display name")
    );
    assert_eq!(run.stderr(), "");
}

#[tokio::test]
async fn a_case_named_by_its_display_name_writes_no_notice_when_a_later_read_fails() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        CASES,
        graph_fixture("cases-list.json", &harness.graph.uri()),
    )
    .await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(searches_path()))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let mut args = search_create(&["--json", "--yes"]);
    args[2] = "Records research - Orders review";
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "Forbidden");
    assert_eq!(run.stderr(), "");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn an_override_records_its_reason_and_warns() {
    let harness = ready_for_search(created_search("retention")).await;
    let run = harness
        .run(&[
            "--json",
            "search",
            "create",
            CASE,
            "--name",
            "orders-api-mail",
            "--term",
            "retention",
            "--allow-generic",
            "--reason",
            "Legal asked for every mention",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let plan = &run.json()["plan"];
    assert_eq!(
        plan["body"]["description"],
        "\"retention\" [created-by:purview-cli] Guard overridden with --allow-generic: Legal \
         asked for every mention"
    );
    assert!(plan["warnings"][0]
        .as_str()
        .unwrap()
        .contains("--allow-generic overrides it"));
    assert_eq!(
        plan["preflight"][2],
        "guard: the query is not narrowed; overridden with --allow-generic"
    );
}

/// Issue 81: the plan warns when a Teams query is held only by several
/// participants, and not when a sender is required with them.
#[tokio::test]
async fn a_teams_search_held_only_by_participants_is_warned_about_in_the_plan() {
    let warned = |run: &Run| {
        run.json()["plan"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| {
                warning
                    .as_str()
                    .unwrap()
                    .contains("held only by two or more participants: restrictions")
            })
    };
    let pair = "participants:alex@contoso.example AND participants:sam@contoso.example AND \
                kind:microsoftteams";
    let with_sender = format!("{pair} AND from:alex@contoso.example");
    for (kql, expected) in [(pair, true), (with_sender.as_str(), false)] {
        let harness = ready_for_search(created_search("x")).await;
        let run = harness
            .run(&[
                "search",
                "create",
                CASE,
                "--name",
                "orders-api-mail",
                "--kql",
                kql,
                "--json",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
        assert_eq!(warned(&run), expected, "{}", run.stdout());
    }
}

/// A search with no `--until` keeps finding newer items, and the plan says
/// so; with `--until` it does not.
#[tokio::test]
async fn a_search_without_an_end_date_is_marked_open_ended_in_the_plan() {
    let open_ended = |run: &Run| {
        run.json()["plan"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("no end date"))
    };
    let harness = ready_for_search(created_search("x")).await;
    let run = harness.run(&search_create(&["--json"])).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert!(open_ended(&run), "{}", run.stdout());
    let harness = ready_for_search(created_search("x")).await;
    let run = harness
        .run(&search_create(&["--json", "--until", "2026-01-31"]))
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert!(!open_ended(&run), "{}", run.stdout());
}

/// A search that can match Teams messages warns that it finds Copilot
/// conversations; one restricted to email does not.
#[tokio::test]
async fn a_search_that_can_match_teams_warns_of_copilot_conversations() {
    let copilot = |run: &Run| {
        run.json()["plan"]["warnings"]
            .to_string()
            .contains("Microsoft 365 Copilot conversations")
    };
    let harness = ready_for_search(created_search("x")).await;
    let run = harness.run(&search_create(&["--json"])).await;
    assert!(copilot(&run), "{}", run.stdout());
    let harness = ready_for_search(created_search("x")).await;
    let run = harness
        .run(&search_create(&["--json", "--kind", "email"]))
        .await;
    assert!(!copilot(&run), "{}", run.stdout());
}

/// #34: `--exclude-copilot` and `--only-copilot` put the item class
/// restriction in the query, and the plan says what is asked for as an
/// effect and that it is not yet observed to take effect.
#[tokio::test]
async fn the_copilot_flags_show_in_the_plan_as_an_effect_and_a_warning() {
    for (flag, query, effect, warning) in [
        (
            "--exclude-copilot",
            "NOT itemclass:IPM.SkypeTeams.Message.Copilot*",
            "Asks Purview to leave out Microsoft 365 Copilot conversations",
            "asks Purview to leave out Microsoft 365 Copilot conversations",
        ),
        (
            "--only-copilot",
            "AND itemclass:IPM.SkypeTeams.Message.Copilot*",
            "Asks Purview for Microsoft 365 Copilot conversations only",
            "asks Purview for Microsoft 365 Copilot conversations only",
        ),
    ] {
        let harness = ready_for_search(created_search("x")).await;
        let run = harness.run(&search_create(&["--json", flag])).await;
        assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
        let plan = run.json()["plan"].clone();
        let sent = plan["body"]["contentQuery"].as_str().unwrap();
        assert!(sent.ends_with(query), "{sent}");
        let effects = plan["effects"].to_string();
        assert!(effects.contains(effect), "{effects}");
        assert!(
            effects.contains("not yet observed to take effect"),
            "{effects}"
        );
        let warnings = plan["warnings"].to_string();
        assert!(warnings.contains(warning), "{warnings}");
        assert!(
            warnings.contains("not yet observed to take effect"),
            "{warnings}"
        );
        // The usual warning, that a Teams search also finds them, gives
        // way to the one about the restriction.
        assert!(
            !warnings.contains("also finds Microsoft 365 Copilot"),
            "{warnings}"
        );
    }
    // An email search with --exclude-copilot still says what it sends, and
    // a raw query that contradicts itself says that it matches nothing.
    let harness = ready_for_search(created_search("x")).await;
    let run = harness
        .run(&search_create(&[
            "--json",
            "--kind",
            "email",
            "--exclude-copilot",
        ]))
        .await;
    let plan = run.json()["plan"].clone();
    assert!(plan["effects"]
        .to_string()
        .contains("Asks Purview to leave out"));
    assert!(plan["warnings"]
        .to_string()
        .contains("asks Purview to leave out"));
    let harness = ready_for_search(created_search("x")).await;
    let run = harness
        .run(&[
            "search",
            "create",
            CASE,
            "--name",
            "orders-api-mail",
            "--kql",
            "orders-api AND kind:email AND itemclass:IPM.SkypeTeams.Message.Copilot*",
            "--json",
        ])
        .await;
    let plan = run.json()["plan"].clone();
    assert!(
        plan["effects"]
            .to_string()
            .contains("Expected to match nothing"),
        "{plan}"
    );
    assert!(plan["warnings"]
        .to_string()
        .contains("expected to match nothing"));
    // A search without the flags has no such effect.
    let harness = ready_for_search(created_search("x")).await;
    let run = harness.run(&search_create(&["--json"])).await;
    assert!(!run.json()["plan"]["effects"]
        .to_string()
        .contains("Copilot"));
}

/// A search that can match Teams messages warns that standard channel posts
/// are not searched; one restricted to email does not.
#[tokio::test]
async fn a_search_that_can_match_teams_warns_of_unsearched_channel_posts() {
    let channels = |run: &Run| {
        run.json()["plan"]["warnings"]
            .to_string()
            .contains("does not search posts in standard Teams channels")
    };
    let harness = ready_for_search(created_search("x")).await;
    let run = harness.run(&search_create(&["--json"])).await;
    assert!(channels(&run), "{}", run.stdout());
    let harness = ready_for_search(created_search("x")).await;
    let run = harness
        .run(&search_create(&["--json", "--kind", "email"]))
        .await;
    assert!(!channels(&run), "{}", run.stdout());
}

/// A term that narrows only by not being a common English word is named in
/// the plan; an agreed term is shown and recorded in the description.
#[tokio::test]
async fn uncommon_and_agreed_terms_are_shown_in_the_plan() {
    let args = |extra: &[&'static str]| {
        let mut args = vec![
            "--json",
            "search",
            "create",
            CASE,
            "--name",
            "orders-api-mail",
        ];
        args.extend_from_slice(extra);
        args
    };
    let harness = ready_for_search(created_search("x")).await;
    let run = harness.run(&args(&["--term", "Brindlewick"])).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let warnings = run.json()["plan"]["warnings"].to_string();
    assert!(
        warnings.contains("not common English words: \\\"Brindlewick\\\""),
        "{warnings}"
    );

    let harness = ready_for_search(created_search("x")).await;
    let run = harness
        .run(&args(&[
            "--term",
            "Silver Lantern",
            "--agreed-term",
            "Silver Lantern",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let plan = &run.json()["plan"];
    assert!(plan["warnings"]
        .to_string()
        .contains("agreed as specific with --agreed-term"));
    assert!(!plan["warnings"].to_string().contains("not common English"));
    let description = plan["body"]["description"].as_str().unwrap();
    assert!(
        description.contains("Agreed as specific with --agreed-term: \"Silver Lantern\""),
        "{description}"
    );

    // An agreed term that guard.generic_terms overrides is reported as not
    // applied, and not recorded.
    let harness = ready_for_search(created_search("x")).await;
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config["guard"] = json!({"generic_terms": ["retention"]});
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let run = harness
        .run(&args(&[
            "--term",
            "retention",
            "--participant",
            "alex@contoso.example",
            "--agreed-term",
            "retention",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let plan = &run.json()["plan"];
    assert!(plan["warnings"]
        .to_string()
        .contains("not applied: --agreed-term"));
    assert!(!plan["warnings"].to_string().contains("agreed as specific"));
    assert!(!plan["body"]["description"]
        .as_str()
        .unwrap()
        .contains("Agreed as specific"));

    // Without the agreement the same phrase is refused.
    let harness = ready_for_search(created_search("x")).await;
    let run = harness.run(&args(&["--term", "Silver Lantern"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "GenericQuery");
}

#[tokio::test]
async fn an_echoed_query_that_differs_is_a_warning() {
    let harness = ready_for_search(created_search("\"orders-api\"")).await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(
        stderr.contains("has a contentQuery that differs from the one sent"),
        "{stderr}"
    );
    assert!(!stderr.contains("orders-api"), "{stderr}");
    assert!(!stderr.contains("dataSourceScopes"), "{stderr}");
}

// Flow 7: unclear outcomes.

fn unclear_answers() -> Vec<(&'static str, ResponseTemplate, &'static [&'static str])> {
    vec![
        (
            "timeout",
            created_case().set_delay(Duration::from_secs(3)),
            &["--timeout", "1"],
        ),
        (
            "503",
            json_response(503, fixture("../graph/error-503-retry-after-date.json"))
                .insert_header("Retry-After", "1"),
            &[],
        ),
        (
            "429",
            json_response(429, json!({"error": {"code": "TooManyRequests"}}))
                .insert_header("Retry-After", "1"),
            &[],
        ),
    ]
}

#[tokio::test]
async fn an_unclear_case_create_is_sent_once_and_lists_candidates() {
    for (label, answer, extra) in unclear_answers() {
        let harness = signed_in().await;
        mount_get_then(
            &harness,
            CASES,
            page(vec![]),
            page(vec![
                case(NEW_CASE, CASE_NAME, "active"),
                case(CASE, "Another case", "active"),
            ]),
        )
        .await;
        mount_post(&harness, CASES, answer).await;
        let mut args = vec!["--json", "--yes"];
        args.extend_from_slice(extra);
        args.extend(case_create(&[]));
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{label}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "WriteOutcomeUnknown", "{label}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains(&format!("case {NEW_CASE} (active")),
            "{label}: {message}"
        );
        assert!(!message.contains(CASE), "{label}: {message}");
        assert!(!message.contains("Orders review"), "{label}: {message}");
        assert_eq!(writes(&harness).await.len(), 1, "{label}");
        // The preflight list, then the reconciliation list.
        let gets = graph_requests(&harness)
            .await
            .iter()
            .filter(|request| request.method.as_str() == "GET")
            .count();
        assert_eq!(gets, 2, "{label}");
    }
}

#[tokio::test]
async fn an_unclear_search_create_is_sent_once_and_lists_candidates() {
    for (label, answer, extra) in unclear_answers() {
        let harness = signed_in().await;
        mount_get(
            &harness,
            &format!("{CASES}/{CASE}"),
            graph_fixture("case-get.json", &harness.graph.uri()),
        )
        .await;
        mount_get_then(
            &harness,
            &searches_path(),
            page(vec![]),
            page(vec![search(NEW_SEARCH, "orders-api-mail")]),
        )
        .await;
        mount_post(&harness, &searches_path(), answer).await;
        let mut args = vec!["--json", "--yes"];
        args.extend_from_slice(extra);
        args.extend(search_create(&[]));
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{label}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "WriteOutcomeUnknown", "{label}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains(&format!(
                "search {NEW_SEARCH} (created 2026-01-02) in case {CASE}"
            )),
            "{label}: {message}"
        );
        assert!(!message.contains("orders-api-mail"), "{label}: {message}");
        assert_eq!(writes(&harness).await.len(), 1, "{label}");
    }
}

#[tokio::test]
async fn an_unclear_outcome_with_nothing_listed_says_so() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(
        &harness,
        CASES,
        json_response(503, json!({"error": {"code": "ServiceUnavailable"}})),
    )
    .await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("No case with the name was listed"),
        "{message}"
    );
    assert!(
        message.contains("Check in the Purview portal whether it took effect"),
        "{message}"
    );
    assert!(!message.contains("It may have created"), "{message}");
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn an_answer_without_an_id_or_with_another_scope_is_a_warning() {
    let harness = ready_for_search(json_response(
        201,
        json!({
            "displayName": "orders-api-mail",
            "contentQuery": QUERY,
            "dataSourceScopes": "allTenantMailboxes,allTenantSites",
        }),
    ))
    .await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(
        stderr.contains("has a dataSourceScopes that differs from the one sent"),
        "{stderr}"
    );
    assert!(stderr.contains("no valid search id"), "{stderr}");
    assert!(!stderr.contains("contentQuery"), "{stderr}");
}

#[tokio::test]
async fn a_case_answer_without_an_id_is_a_warning() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(
        &harness,
        CASES,
        json_response(201, json!({"displayName": CASE_NAME, "status": "active"})),
    )
    .await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stderr().contains("no valid case id"),
        "{}",
        run.stderr()
    );
}

/// A list whose paging link repeats stops before its last page; the name
/// check cannot rely on it, so nothing is sent.
#[tokio::test]
async fn a_list_whose_paging_repeats_refuses_both_creates() {
    let harness = signed_in().await;
    let again = format!("{}{CASES}", harness.graph.uri());
    mount_get(
        &harness,
        CASES,
        json!({"value": [], "@odata.nextLink": again}),
    )
    .await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());

    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    let again = format!("{}{}", harness.graph.uri(), searches_path());
    mount_get(
        &harness,
        &searches_path(),
        json!({"value": [], "@odata.nextLink": again}),
    )
    .await;
    mount_post(&harness, &searches_path(), created_search(QUERY)).await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_case_read_that_answers_with_another_case_is_refused() {
    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        case(NEW_CASE, "Other case", "active"),
    )
    .await;
    mount_get(
        &harness,
        &format!("{CASES}/{NEW_CASE}/searches"),
        page(vec![]),
    )
    .await;
    mount_post(
        &harness,
        &format!("{CASES}/{NEW_CASE}/searches"),
        created_search(QUERY),
    )
    .await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
    // Only the read of the case was sent.
    assert_eq!(graph_requests(&harness).await.len(), 1);
}

#[tokio::test]
async fn an_entry_whose_name_cannot_be_read_refuses_the_name_check() {
    for entry in [
        json!({"id": CASE, "status": "active"}),
        json!({"id": CASE, "displayName": 7, "status": "active"}),
        json!("not an object"),
    ] {
        let harness = signed_in().await;
        mount_get(
            &harness,
            CASES,
            page(vec![case(NEW_CASE, CASE_NAME, "active"), entry.clone()]),
        )
        .await;
        mount_post(&harness, CASES, created_case()).await;
        let run = harness
            .run(&case_create(&["--json", "--yes", "--reuse-existing"]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{entry}");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains("cannot be read"), "{entry}: {message}");
        assert!(writes(&harness).await.is_empty(), "{entry}");
    }
    // A null name is no name, and is not in the way.
    let harness = signed_in().await;
    mount_get(
        &harness,
        CASES,
        page(vec![
            json!({"id": CASE, "displayName": null, "status": "active"}),
        ]),
    )
    .await;
    let run = harness.run(&case_create(&["--json"])).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());

    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    mount_get(
        &harness,
        &searches_path(),
        page(vec![json!({"id": NEW_SEARCH})]),
    )
    .await;
    mount_post(&harness, &searches_path(), created_search(QUERY)).await;
    let run = harness.run(&search_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_multiline_query_is_sent_as_given_and_summarised_on_one_line() {
    let harness = ready_for_search(created_search(QUERY)).await;
    let query = "\"orders-api\" AND\n\tparticipants:alex@contoso.example";
    let run = harness
        .run(&[
            "--json",
            "search",
            "create",
            CASE,
            "--name",
            "orders-api-mail",
            "--kql",
            query,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let body = &run.json()["plan"]["body"];
    assert_eq!(body["contentQuery"], query);
    assert_eq!(
        body["description"],
        "\"orders-api\" AND  participants:alex@contoso.example [created-by:purview-cli]"
    );
}

#[tokio::test]
async fn a_blank_marker_is_refused_before_any_request() {
    let harness = signed_in().await;
    set_naming(&harness, json!({"marker": " "}));
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("naming.marker must not be blank"),
        "{message}"
    );
    assert!(graph_requests(&harness).await.is_empty());
}

/// Reconciliation keeps what earlier pages showed when a later page fails,
/// and does not repeat the failure's message.
#[tokio::test]
async fn reconciliation_keeps_candidates_from_pages_before_a_failure() {
    let harness = signed_in().await;
    let next = format!("{}{CASES}?$skiptoken=2", harness.graph.uri());
    Mock::given(method("GET"))
        .and(path(CASES))
        .and(wiremock::matchers::query_param("$skiptoken", "2"))
        .respond_with(json_response(
            400,
            json!({"error": {"code": "BadRequest", "message": "reflected canary-name-0091"}}),
        ))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    mount_get_then(
        &harness,
        CASES,
        page(vec![]),
        json!({"value": [case(NEW_CASE, CASE_NAME, "active")], "@odata.nextLink": next}),
    )
    .await;
    mount_post(
        &harness,
        CASES,
        json_response(503, json!({"error": {"code": "ServiceUnavailable"}})),
    )
    .await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains(&format!("It may have created: case {NEW_CASE} (active")),
        "{message}"
    );
    assert!(
        message
            .contains("stopped before its last page, at a read that failed (BadRequest, HTTP 400)"),
        "{message}"
    );
    assert!(!message.contains("canary-name-0091"), "{message}");
    assert_eq!(writes(&harness).await.len(), 1);
}

/// SPEC 6.2: a dry run that starts with an expired token refreshes once
/// and sends no Graph write, for each create command.
#[tokio::test]
async fn a_dry_run_with_an_expired_token_refreshes_once_for_each_create() {
    for search in [false, true] {
        let harness = ready_for_search(created_search(QUERY)).await;
        mount_get(&harness, CASES, page(vec![])).await;
        mount_post(&harness, CASES, created_case()).await;
        let scope = harness.stored(ALEX).unwrap()["graph"]["scope"]
            .as_str()
            .unwrap()
            .to_owned();
        Mock::given(method("POST"))
            .and(path(token_path("token")))
            .respond_with(json_response(
                200,
                token("canary-graph-access-0002", "canary-refresh-0002", &scope),
            ))
            .mount(&harness.identity)
            .await;
        harness.clock.advance(Duration::from_secs(5 * 3600));
        let args = if search {
            search_create(&["--json", "--dry-run"])
        } else {
            case_create(&["--json", "--dry-run"])
        };
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{search}: {}", run.stdout());
        let refreshes = harness
            .identity
            .received_requests()
            .await
            .expect("the mock identity platform records requests");
        assert_eq!(refreshes.len(), 1, "{search}");
        assert!(writes(&harness).await.is_empty(), "{search}");
    }
}

// agy round-1 fixes.

#[tokio::test]
async fn a_reconciliation_whose_first_read_fails_says_the_check_failed() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(CASES))
        .respond_with(json_response(200, page(vec![])))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(CASES))
        .respond_with(json_response(
            400,
            json!({"error": {"code": "BadRequest", "message": "x"}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    mount_post(
        &harness,
        CASES,
        json_response(503, json!({"error": {"code": "ServiceUnavailable"}})),
    )
    .await;
    let run = harness.run(&case_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains("The check for what it may have created failed (BadRequest, HTTP 400)"),
        "{message}"
    );
    assert!(
        !message.contains("No case with the name was listed"),
        "{message}"
    );
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_case_named_by_name_next_to_an_unreadable_entry_is_refused() {
    let harness = ready_for_search(created_search(QUERY)).await;
    mount_get(
        &harness,
        CASES,
        page(vec![
            case(CASE, "Orders review", "active"),
            json!({"id": NEW_CASE, "status": "active"}),
        ]),
    )
    .await;
    let mut args = search_create(&["--json", "--yes"]);
    args[2] = "Orders review";
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("cannot be read"));
    assert!(writes(&harness).await.is_empty());
}

/// SPEC 8.5 item 10 for the creates: a success and an unclear outcome,
/// with --trace and --verbose, leave no token anywhere.
#[tokio::test]
async fn traced_and_verbose_creates_leave_no_tokens() {
    let harness = signed_in().await;
    mount_get_then(
        &harness,
        CASES,
        page(vec![]),
        page(vec![case(NEW_CASE, CASE_NAME, "active")]),
    )
    .await;
    mount_post(&harness, CASES, created_case()).await;
    let trace = harness.root.path().join("trace");
    // The argument helpers take static text; a test may leak one path.
    let trace: &'static str = Box::leak(trace.to_str().unwrap().to_owned().into_boxed_str());
    let run = harness
        .run(&case_create(&[
            "--json",
            "--yes",
            "--verbose",
            "--trace",
            trace,
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    harness.assert_no_canaries(&run);

    let harness = signed_in().await;
    mount_get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    mount_get_then(
        &harness,
        &searches_path(),
        page(vec![]),
        page(vec![search(NEW_SEARCH, "orders-api-mail")]),
    )
    .await;
    mount_post(
        &harness,
        &searches_path(),
        json_response(503, json!({"error": {"code": "ServiceUnavailable"}})),
    )
    .await;
    let trace = harness.root.path().join("trace");
    // The argument helpers take static text; a test may leak one path.
    let trace: &'static str = Box::leak(trace.to_str().unwrap().to_owned().into_boxed_str());
    let run = harness
        .run(&search_create(&[
            "--json",
            "--yes",
            "--verbose",
            "--trace",
            trace,
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "WriteOutcomeUnknown");
    assert!(std::fs::read_dir(harness.root.path().join("trace"))
        .unwrap()
        .next()
        .is_some());
    harness.assert_no_canaries(&run);
}

#[tokio::test]
async fn reuse_works_with_dry_run_results_only_and_wrap_untrusted() {
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![case(CASE, CASE_NAME, "active")])).await;
    let run = harness
        .run(&case_create(&["--json", "--dry-run", "--reuse-existing"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0);
    assert_eq!(run.json()["results"]["reused"], true);
    let run = harness
        .run(&case_create(&[
            "--json",
            "--results-only",
            "--reuse-existing",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0);
    assert_eq!(run.json()["reused"], true);
    assert_eq!(run.json()["result"]["id"], CASE);
    let run = harness
        .run(&case_create(&[
            "--json",
            "--wrap-untrusted",
            "--reuse-existing",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0);
    let document = run.json();
    assert!(document["results"]["result"]["displayName"]
        .as_str()
        .unwrap()
        .starts_with("[UNTRUSTED:"));
    assert!(document.get("untrustedNotice").is_some());
    assert!(writes(&harness).await.is_empty());
}

const TEAM_ID: &str = "00000000-0000-4000-8000-000000000073";
const TEAM_MAIL: &str = "orders@contoso.example";

#[tokio::test]
async fn team_by_id_or_mail_plans_mailbox_sources_and_redacts_directory_urls() {
    for key in [TEAM_ID, TEAM_MAIL] {
        let harness = ready_for_search(created_search(QUERY)).await;
        let team = graph_fixture("team.json", &harness.graph.uri());
        let select = wiremock::matchers::query_param(
            "$select",
            "id,mail,displayName,groupTypes,resourceProvisioningOptions",
        );
        let (lookup, response) = if key == TEAM_MAIL {
            (
                Mock::given(path("/v1.0/groups")).and(wiremock::matchers::query_param(
                    "$filter",
                    format!("mail eq '{key}'"),
                )),
                page(vec![json!({"mail":"other@contoso.example"}), team]),
            )
        } else {
            (Mock::given(path(format!("/v1.0/groups/{key}"))), team)
        };
        lookup
            .and(method("GET"))
            .and(select)
            .respond_with(json_response(200, response))
            .expect(1)
            .mount(&harness.graph)
            .await;
        let person_id = "00000000-0000-4000-8000-000000000074";
        let person = "sam@contoso.example";
        let trace = harness.root.path().join("team-trace");
        let mut args = search_create(&["--team", key, "--json", "--verbose", "--dry-run"]);
        if key == TEAM_MAIL {
            mount_get(
                &harness,
                "/v1.0/users",
                page(vec![json!({"id":person_id,"mail":person})]),
            )
            .await;
            args.extend(["--person", person]);
        } else {
            args.extend(["--site", "https://contoso.sharepoint.example/sites/orders"]);
        }
        args.extend(["--trace", trace.to_str().unwrap()]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let plan = &run.json()["results"]["plan"];
        let description = plan["body"]["description"].as_str().unwrap();
        assert!(description.contains(&format!("team {TEAM_ID} {TEAM_MAIL}")));
        // Each source is an object of the preflight, its address under
        // `namedSource`; no effect, and no plain line, repeats one.
        let preflight = plan["preflight"].as_array().unwrap();
        assert!(preflight
            .contains(&json!({"source": "team #1", "id": TEAM_ID, "namedSource": TEAM_MAIL})));
        let plain: Vec<&str> = plan["effects"]
            .as_array()
            .unwrap()
            .iter()
            .chain(preflight)
            .filter_map(Value::as_str)
            .collect();
        assert!(
            plain
                .iter()
                .all(|line| !line.contains('@') && !line.contains("https://")),
            "{plain:?}"
        );
        if key != TEAM_MAIL {
            assert!(preflight.contains(&json!({
                "source": "site #1",
                "namedSource": "https://contoso.sharepoint.example/sites/orders",
            })));
        }
        let team_index = if key == TEAM_MAIL {
            assert!(description.contains(&format!("mailbox {person_id} {person}; team")));
            assert!(preflight.contains(
                &json!({"source": "mailbox #1", "id": person_id, "namedSource": person})
            ));
            2
        } else {
            1
        };
        let body = &plan["requests"][team_index]["body"];
        assert_eq!(body["includedSources"], "mailbox");
        assert_eq!(body["email"], TEAM_MAIL);
        assert!(body["@odata.type"]
            .as_str()
            .unwrap()
            .ends_with(".userSource"));
        assert!(!run.stderr().contains(TEAM_ID) && !run.stderr().contains("orders@"));
        let mut group_urls = Vec::new();
        for file in std::fs::read_dir(trace).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            let record: Value = serde_json::from_slice(&bytes).unwrap();
            let url = record["request"]["url"].as_str().unwrap();
            assert!(!url.contains(TEAM_ID) && !url.contains("orders"));
            if url.contains("/groups") {
                group_urls.push(url.to_owned());
            }
        }
        assert_eq!(group_urls.len(), 1);
        assert!(group_urls[0].contains("REDACTED"));
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn team_lookup_refuses_unverified_groups_by_position_only() {
    for (status, field, value, why) in [
        (200, "groupTypes", json!([]), "Microsoft 365 group"),
        (200, "resourceProvisioningOptions", json!([]), "not a team"),
        (200, "id", json!("bad"), "no valid id"),
        (200, "mail", Value::Null, "no valid mail"),
        (404, "", Value::Null, "matches no group"),
        (403, "", Value::Null, "GroupMember.Read.All"),
    ] {
        let harness = ready_for_search(created_search(QUERY)).await;
        let mut team = graph_fixture("team.json", &harness.graph.uri());
        team[field] = value;
        let body = if status == 200 {
            team
        } else {
            json!({"error":{"code":TEAM_MAIL,"message":TEAM_ID}})
        };
        Mock::given(path(format!("/v1.0/groups/{TEAM_ID}")))
            .respond_with(json_response(status, body))
            .mount(&harness.graph)
            .await;
        let run = harness
            .run(&search_create(&["--team", TEAM_ID, "--yes", "--json"]))
            .await;
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused");
        let msg = error["message"].as_str().unwrap();
        assert!(msg.contains("--team #1") && msg.contains(why), "{msg}");
        assert!(!msg.contains(TEAM_ID) && !msg.contains(TEAM_MAIL) && !msg.contains("Orders team"));
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn team_address_must_match_one_row_and_two_keys_cannot_name_one_group() {
    for (rows, repeat, why) in [
        (0, false, "matches no group"),
        (2, false, "more than one group"),
        (1, true, "--team #1 name the same group"),
    ] {
        let harness = ready_for_search(created_search(QUERY)).await;
        let team = graph_fixture("team.json", &harness.graph.uri());
        mount_get(&harness, "/v1.0/groups", page(vec![team.clone(); rows])).await;
        mount_get(&harness, &format!("/v1.0/groups/{TEAM_ID}"), team).await;
        let mut args = search_create(&["--team", TEAM_MAIL, "--yes", "--json"]);
        if repeat {
            args.extend(["--team", TEAM_ID]);
        }
        let run = harness.run(&args).await;
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused");
        assert!(error["message"].as_str().unwrap().contains(why));
        assert!(!error.to_string().contains(TEAM_MAIL) && !error.to_string().contains(TEAM_ID));
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn a_refused_create_cannot_repeat_the_team_list_in_its_diagnostic() {
    let harness = ready_for_search(json_response(
        400,
        json!({"error":{
            "code":"BadRequest","message":format!("description contains team {TEAM_ID} {TEAM_MAIL}")
        }}),
    ))
    .await;
    mount_get(
        &harness,
        &format!("/v1.0/groups/{TEAM_ID}"),
        graph_fixture("team.json", &harness.graph.uri()),
    )
    .await;
    let run = harness
        .run(&search_create(&["--team", TEAM_ID, "--yes", "--json"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "BadRequest");
    assert!(!run.stdout().contains(TEAM_ID) && !run.stdout().contains(TEAM_MAIL));
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn expect_digest_holds_case_create_to_the_planned_request() {
    let other = "0".repeat(64);
    let harness = signed_in().await;
    mount_get(&harness, CASES, page(vec![])).await;
    mount_post(&harness, CASES, created_case()).await;
    let run = harness
        .run(&case_create(&[
            "--json",
            "--yes",
            "--expect-digest",
            &other,
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "DigestMismatch");
    assert!(writes(&harness).await.is_empty());
    // The plan it refused is the one a run with its digest sends.
    let digest = document["plan"]["digest"].as_str().unwrap().to_owned();
    let run = harness
        .run(&case_create(&[
            "--json",
            "--yes",
            "--expect-digest",
            &digest,
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_bad_expect_digest_is_refused_before_sign_in() {
    // No account is signed in: the digest's error comes first.
    let harness = Harness::new().await;
    let run = harness
        .run(&case_create(&["--json", "--yes", "--expect-digest", "abc"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("--expect-digest"), "{message}");
    assert!(!message.contains("abc"), "{message}");
    assert!(graph_requests(&harness).await.is_empty());
}

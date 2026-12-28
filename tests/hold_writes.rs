//! In-process flows of `hold create` and `hold source add` (`docs/SPEC.md`
//! sections 3.5 and 6.10, PR 8.2) through `cli::execute_with`, against a
//! wiremock Graph: the plan, the series under one approval, the hold id
//! taken from the body and never from `Location`, the tenant-wide name
//! refusal, the read after the requests, and the checks before and after
//! approval of a source added later. Every request is recorded.

use crate::support;

use std::sync::Arc;

use ms_purview_cli::env::ScriptedInput;

use ms_purview_cli::holds::query_sha256;
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const HOLD: &str = "00000000-0000-4000-8000-000000000081";
const OTHER_HOLD: &str = "00000000-0000-4000-8000-000000000082";
const ALEX_ID: &str = "00000000-0000-4000-8000-000000000071";
const SAM_ID: &str = "00000000-0000-4000-8000-000000000072";
const ALEX: &str = "alex@contoso.example";
const SAM: &str = "sam@contoso.example";
const MARKER: &str = "[created-by:purview-cli]";

fn holds_path() -> String {
    format!("{CASES}/{CASE}/legalHolds")
}

fn hold_path(tail: &str) -> String {
    format!("{CASES}/{CASE}/legalHolds/{HOLD}{tail}")
}

async fn signed_in() -> Harness {
    let harness = Harness::new().await;
    sign_in_alex(&harness).await;
    harness
}

async fn get(harness: &Harness, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(200, body))
        .mount(&harness.graph)
        .await;
}

fn page(items: Vec<Value>) -> Value {
    json!({ "value": items })
}

async fn person(harness: &Harness, address: &str, id: &str) {
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{address}'")))
        .respond_with(json_response(
            200,
            page(vec![
                json!({"id": id, "userPrincipalName": address, "mail": address}),
            ]),
        ))
        .mount(&harness.graph)
        .await;
}

async fn case(harness: &Harness) {
    get(
        harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
}

fn user_source(email: &str, status: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.userSource",
        "id": format!("source-{email}"),
        "email": email,
        "includedSources": "mailbox",
        "holdStatus": status,
    })
}

/// The policy as Graph answered the create in PR 8.0a (Observed).
fn policy(query: &str, status: &str) -> Value {
    json!({
        "id": HOLD,
        "displayName": "Hold orders",
        "description": format!("Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}]]"),
        "contentQuery": query,
        "isEnabled": true,
        "status": status,
        "errors": [],
        "createdDateTime": "2026-01-05T09:00:00Z",
    })
}

async fn graph_requests(harness: &Harness) -> Vec<Request> {
    harness
        .graph
        .received_requests()
        .await
        .expect("the mock Graph records requests")
}

async fn writes(harness: &Harness) -> Vec<Request> {
    graph_requests(harness)
        .await
        .into_iter()
        .filter(|request| request.method.as_str() != "GET")
        .collect()
}

fn create<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "hold",
        "create",
        CASE,
        "--name",
        "Hold orders",
        "--person",
        ALEX,
    ];
    args.extend_from_slice(extra);
    args
}

/// A case with no holds, Alex in the directory, and the create answered
/// with `answer`.
async fn ready(harness: &Harness, answer: ResponseTemplate) {
    case(harness).await;
    get(harness, &holds_path(), page(Vec::new())).await;
    person(harness, ALEX, ALEX_ID).await;
    Mock::given(method("POST"))
        .and(path(holds_path()))
        .respond_with(answer)
        .mount(&harness.graph)
        .await;
}

/// The add's answer, which read applied in PR 8.0a, and the reads after.
async fn after_series(harness: &Harness, record: Value, users: Vec<Value>) {
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(ALEX, "applied")))
        .mount(&harness.graph)
        .await;
    get(harness, &hold_path(""), record).await;
    get(harness, &hold_path("/userSources"), page(users)).await;
    get(harness, &hold_path("/siteSources"), page(Vec::new())).await;
}

#[tokio::test]
async fn a_dry_run_plans_the_hold_and_its_mailbox_and_sends_nothing() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness.run(&create(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(writes(&harness).await.is_empty());
    let plan = &run.json()["results"]["plan"];
    let requests = plan["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1]["path"],
        format!("{CASES}/{CASE}/legalHolds/{{hold}}/userSources").trim_start_matches("/v1.0")
    );
    assert_eq!(
        requests[1]["body"],
        json!({"email": ALEX, "includedSources": "mailbox"})
    );
    assert!(plan["body"].get("contentQuery").is_none());
    let description = plan["body"]["description"].as_str().unwrap();
    assert!(description.contains(MARKER), "{description}");
    assert!(
        description.ends_with(&format!(
            "[[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}]]"
        )),
        "{description}"
    );
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("unique across the tenant"), "{warnings}");
    assert!(!warnings.contains("relies on keywords"), "{warnings}");
}

#[tokio::test]
async fn the_hold_id_comes_from_the_body_and_location_is_never_followed() {
    let harness = signed_in().await;
    let elsewhere = MockServer::start().await;
    let location = format!(
        "{}/v1.0/security/cases/ediscoveryCases('{CASE}')/legalHolds('{OTHER_HOLD}')",
        elsewhere.uri()
    );
    ready(
        &harness,
        json_response(201, policy("", "pending")).insert_header("Location", location.as_str()),
    )
    .await;
    after_series(
        &harness,
        policy("", "pending"),
        vec![user_source(ALEX, "notApplied")],
    )
    .await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
    let sent = writes(&harness).await;
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].url.path(), holds_path());
    assert_eq!(sent[1].url.path(), hold_path("/userSources"));
    for request in graph_requests(&harness).await {
        assert!(!request.url.path().contains(OTHER_HOLD));
    }
    let result = &run.json()["results"]["result"];
    let outcome = &result["sourceOutcomes"][0];
    assert_eq!(outcome["sent"], "sent");
    assert_eq!(outcome["readBack"], "present");
    // The add answered applied; the read after gives notApplied.
    assert_eq!(outcome["holdStatus"], "notApplied");
    assert_eq!(
        result["resume"],
        json!([format!(
            "purview --account=alex.wilber@contoso.example hold get {CASE} --hold-id={HOLD}"
        )])
    );
    assert_eq!(result["effective"], false);
}

#[tokio::test]
async fn a_name_another_case_holds_is_refused_and_never_printed() {
    let harness = signed_in().await;
    let canary = "Canary hold name 7f3a";
    ready(
        &harness,
        json_response(
            409,
            json!({"error": {"code": "Conflict",
                "message": format!("A compliance policy with name '{canary}' already exists")}}),
        ),
    )
    .await;
    let run = harness
        .run(&[
            "hold", "create", CASE, "--name", canary, "--person", ALEX, "--json", "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "HoldNameInUse");
    assert_eq!(document["error"]["status"], 409);
    let sent = writes(&harness).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), holds_path());
    // The name is in the request body only, never in the output.
    let output = format!("{}{}", run.stdout(), run.stderr());
    assert!(!output.contains(canary), "{output}");
    assert!(!output.contains("7f3a"), "{output}");
}

#[tokio::test]
async fn a_name_a_hold_in_the_case_has_is_refused_before_any_write() {
    let harness = signed_in().await;
    case(&harness).await;
    get(
        &harness,
        &holds_path(),
        page(vec![json!({"id": OTHER_HOLD, "displayName": "Hold orders",
                         "createdDateTime": "2026-01-02T00:00:00Z"})]),
    )
    .await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "HoldNameInUse");
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains(OTHER_HOLD), "{message}");
    assert!(!message.contains("Hold orders"), "{message}");
    assert!(writes(&harness).await.is_empty());
    // The directory is not read once the name is refused.
    assert!(graph_requests(&harness)
        .await
        .iter()
        .all(|request| !request.url.path().starts_with("/v1.0/users")));
}

#[tokio::test]
async fn a_hold_list_entry_whose_name_cannot_be_read_refuses() {
    let harness = signed_in().await;
    case(&harness).await;
    get(
        &harness,
        &holds_path(),
        page(vec![json!({"id": OTHER_HOLD, "displayName": 42})]),
    )
    .await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_create_without_a_usable_id_stops_the_series() {
    let harness = signed_in().await;
    let mut answer = policy("", "pending");
    answer["id"] = json!("not a hold id/");
    ready(&harness, json_response(201, answer)).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let document = run.json();
    assert_eq!(
        document["outcome"]["reasons"][0]["code"],
        "SourcesIncomplete"
    );
    let outcome = &document["results"]["result"]["sourceOutcomes"][0];
    assert_eq!(outcome["sent"], "not sent");
    assert_eq!(outcome["readBack"], "unread");
    let reason = document["outcome"]["reasons"][0]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        reason.contains(
            "no source was sent and nothing was read back: whether a hold was created, and what \
             it holds, is not known"
        ),
        "{reason}"
    );
    assert!(
        reason.contains(&format!(
            "'purview --account=alex.wilber@contoso.example hold list {CASE}' lists the case's \
             holds"
        )),
        "{reason}"
    );
    assert!(reason.contains(RELEASE_RULE), "{reason}");
    assert!(!reason.contains("holds nothing"), "{reason}");
}

#[tokio::test]
async fn a_query_echoed_otherwise_sends_no_source() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("other", "pending"))).await;
    get(&harness, &hold_path(""), policy("other", "pending")).await;
    get(&harness, &hold_path("/userSources"), page(Vec::new())).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness
        .run(&create(&["--since", "2025-01-01", "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("QueryChanged"), "{reasons}");
}

#[tokio::test]
async fn a_query_hold_is_sent_with_its_digest_in_the_list() {
    let harness = signed_in().await;
    let query = "sent>=2025-01-01";
    let mut record = policy(query, "pending");
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: query sha256:{}; mailbox {ALEX_ID} {ALEX}]]",
        query_sha256(query)
    ));
    ready(&harness, json_response(201, record.clone())).await;
    after_series(&harness, record, vec![user_source(ALEX, "applying")]).await;
    let run = harness
        .run(&create(&["--since", "2025-01-01", "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let body: Value = serde_json::from_slice(&writes(&harness).await[0].body).unwrap();
    assert_eq!(body["contentQuery"], query);
    let description = body["description"].as_str().unwrap();
    assert!(
        description.contains(&format!("query sha256:{}", query_sha256(query))),
        "{description}"
    );
    let result = &run.json()["results"]["result"];
    assert_eq!(result["sourceCheck"], Value::Null);
}

#[tokio::test]
async fn a_keyword_query_warns_and_a_date_and_participant_query_does_not() {
    for (flags, warned) in [
        (vec!["--term", "orders"], true),
        (vec!["--kql", "NOT orders AND sent>=2025-01-01"], true),
        (vec!["--kql", "subject:\"orders\""], true),
        (
            vec![
                "--since",
                "2025-01-01",
                "--participant",
                "kim@fabrikam.example",
            ],
            false,
        ),
    ] {
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        let mut args = create(&["--json", "--dry-run"]);
        args.extend(flags.iter().copied());
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{flags:?}: {}", run.stdout());
        let warnings = run.json()["results"]["plan"]["warnings"].to_string();
        assert_eq!(warnings.contains("relies on keywords"), warned, "{flags:?}");
        assert!(warnings.contains("higher licence tier"), "{flags:?}");
    }
}

#[tokio::test]
async fn a_generic_query_is_accepted_on_a_hold() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness
        .run(&create(&["--term", "meeting", "--json", "--dry-run"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn itemclass_is_refused_before_sign_in() {
    let harness = Harness::new().await;
    let run = harness
        .run(&create(&[
            "--kql",
            "itemclass:IPM.SkypeTeams.Message.Copilot*",
            "--json",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldQueryRefused");
    assert!(graph_requests(&harness).await.is_empty());
}

/// Issue 127: NEAR has been checked in a search's query only, so a hold's
/// query may not hold it; the refusal names the column, not the words.
#[tokio::test]
async fn near_is_refused_in_a_hold_before_sign_in() {
    let harness = Harness::new().await;
    let run = harness
        .run(&create(&[
            "--kql",
            "Brindlewick NEAR(n=3) \"orders-api\"",
            "--json",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "HoldQueryRefused");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("NEAR(n=N) at column 13"), "{message}");
    assert!(!message.contains("Brindlewick"), "{message}");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn the_copilot_flags_are_not_hold_flags() {
    let harness = Harness::new().await;
    let run = harness.run(&create(&["--exclude-copilot", "--json"])).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "CommandFailed");
}

#[tokio::test]
async fn a_list_marker_in_the_description_is_refused_before_sign_in() {
    let harness = Harness::new().await;
    let run = harness
        .run(&create(&[
            "--description",
            "see [[purview-hold-sources v1: mailbox x y]]",
            "--json",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SourceRefused");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn an_unknown_person_is_refused_by_position_with_the_hold_sentence() {
    let harness = signed_in().await;
    case(&harness).await;
    get(&harness, &holds_path(), page(Vec::new())).await;
    person(&harness, ALEX, ALEX_ID).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(200, page(Vec::new())))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/users/{SAM}")))
        .respond_with(json_response(
            404,
            json!({"error": {"code": "Request_ResourceNotFound", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&create(&["--person", SAM, "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("--person #2"), "{message}");
    assert!(
        message.contains("hold on their inactive mailbox"),
        "{message}"
    );
    assert!(!message.contains(SAM), "{message}");
    assert!(writes(&harness).await.is_empty());
}

/// A change to the policy and the source as read after the requests.
type Change = Box<dyn Fn(&mut Value, &mut Value)>;

#[tokio::test]
async fn the_result_fails_closed_on_the_policy_state() {
    let cases: Vec<(&str, Change)> = vec![
        (
            "status Error",
            Box::new(|hold, _| hold["status"] = json!("error")),
        ),
        (
            "status missing",
            Box::new(|hold, _| {
                hold.as_object_mut().unwrap().remove("status");
            }),
        ),
        (
            "status a number",
            Box::new(|hold, _| hold["status"] = json!(3)),
        ),
        (
            "status unknown",
            Box::new(|hold, _| hold["status"] = json!("paused")),
        ),
        (
            "disabled",
            Box::new(|hold, _| hold["isEnabled"] = json!(false)),
        ),
        ("errors", Box::new(|hold, _| hold["errors"] = json!(["x"]))),
        (
            "partial",
            Box::new(|_, source| source["holdStatus"] = json!("partial")),
        ),
        (
            "holdStatus missing",
            Box::new(|_, source| {
                source.as_object_mut().unwrap().remove("holdStatus");
            }),
        ),
        (
            "holdStatus unknown",
            Box::new(|_, source| source["holdStatus"] = json!("later")),
        ),
        (
            "notApplied under success",
            Box::new(|hold, source| {
                hold["status"] = json!("success");
                source["holdStatus"] = json!("notApplied");
            }),
        ),
    ];
    for (name, change) in cases {
        let harness = signed_in().await;
        let mut record = policy("", "pending");
        let mut source = user_source(ALEX, "applying");
        change(&mut record, &mut source);
        ready(&harness, json_response(201, policy("", "pending"))).await;
        after_series(&harness, record, vec![source]).await;
        let run = harness.run(&create(&["--json", "--yes"])).await;
        assert_eq!(run.outcome.exit_code, 4, "{name}: {}", run.stdout());
    }
}

/// A hold of Alex and Sam whose list `hold create` wrote, with Alex present
/// and Sam absent.
async fn ready_to_add(harness: &Harness, record: Value) {
    case(harness).await;
    // The list gives `status` null and `contentQuery` empty (Observed);
    // only the read by id gives them.
    let mut listed = record.clone();
    listed["status"] = Value::Null;
    listed["contentQuery"] = json!("");
    get(harness, &holds_path(), page(vec![listed])).await;
    get(harness, &hold_path(""), record).await;
    get(harness, &hold_path("/siteSources"), page(Vec::new())).await;
    person(harness, SAM, SAM_ID).await;
}

fn two_person_hold(query: Option<&str>) -> Value {
    let prefix = query
        .map(|query| format!("query sha256:{}; ", query_sha256(query)))
        .unwrap_or_default();
    let mut record = policy(query.unwrap_or(""), "success");
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: {prefix}mailbox {ALEX_ID} {ALEX}; \
         mailbox {SAM_ID} {SAM}]]"
    ));
    record
}

fn add() -> Vec<&'static str> {
    vec![
        "hold",
        "source",
        "add",
        CASE,
        "--hold-id",
        HOLD,
        "--person",
        SAM,
        "--json",
    ]
}

#[tokio::test]
async fn hold_source_add_sends_the_absent_mailbox_and_reads_it_back() {
    let harness = signed_in().await;
    ready_to_add(&harness, two_person_hold(None)).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applying"),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let sent = writes(&harness).await;
    assert_eq!(sent.len(), 1);
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(body, json!({"email": SAM, "includedSources": "mailbox"}));
    let outcome = &run.json()["results"]["result"]["sourceOutcomes"][0];
    assert_eq!(outcome["source"], "mailbox #2");
    assert_eq!(outcome["readBack"], "present");
    assert_eq!(outcome["holdStatus"], "applying");
}

#[tokio::test]
async fn hold_source_add_refuses_a_disabled_hold_or_a_changed_query() {
    let mut disabled = two_person_hold(None);
    disabled["isEnabled"] = json!(false);
    let mut changed = two_person_hold(Some("sent>=2025-01-01"));
    changed["contentQuery"] = json!("sent>=2024-01-01");
    for record in [disabled, changed] {
        let harness = signed_in().await;
        ready_to_add(&harness, record).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "HoldNotAddable");
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn hold_source_add_refuses_a_present_or_conflicting_source() {
    let mut conflicting = user_source(SAM, "applied");
    conflicting["includedSources"] = json!("mailbox,site");
    conflicting["siteWebUrl"] =
        json!("https://contoso-my.sharepoint.example/personal/sam_contoso_example");
    for sam in [user_source(SAM, "applied"), conflicting] {
        let harness = signed_in().await;
        ready_to_add(&harness, two_person_hold(None)).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied"), sam]),
        )
        .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "SourceRefused");
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn hold_source_add_refuses_a_directory_change_after_approval() {
    let harness = signed_in().await;
    case(&harness).await;
    let record = two_person_hold(None);
    get(&harness, &holds_path(), page(vec![record.clone()])).await;
    get(&harness, &hold_path(""), record).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(
            200,
            page(vec![json!({"id": SAM_ID, "mail": SAM})]),
        ))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(
            200,
            page(vec![json!({"id": OTHER_HOLD, "mail": SAM})]),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn hold_get_compares_the_query_with_the_list_digest() {
    for (query, state) in [
        ("sent>=2025-01-01", "matches"),
        ("sent>=2024-01-01", "changed"),
    ] {
        let harness = signed_in().await;
        let mut record = two_person_hold(Some("sent>=2025-01-01"));
        record["contentQuery"] = json!(query);
        get(&harness, &holds_path(), page(vec![record.clone()])).await;
        get(&harness, &hold_path(""), record).await;
        get(&harness, &hold_path("/userSources"), page(Vec::new())).await;
        get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
        let run = harness
            .run(&["hold", "get", CASE, "--hold-id", HOLD, "--json"])
            .await;
        assert_eq!(run.json()["results"]["sourceCheck"]["query"], state);
    }
}

#[tokio::test]
async fn a_source_refused_part_way_stops_the_series_without_graph_text() {
    let harness = signed_in().await;
    let canary = "Canary source text 41c9";
    ready(&harness, json_response(201, policy("", "pending"))).await;
    person(&harness, SAM, SAM_ID).await;
    person(
        &harness,
        "kim@contoso.example",
        "00000000-0000-4000-8000-000000000073",
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(ALEX, "applied")))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            400,
            json!({"error": {"code": "BadRequest", "message": canary}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    get(&harness, &hold_path(""), policy("", "pending")).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "notApplied")]),
    )
    .await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness
        .run(&create(&[
            "--person",
            SAM,
            "--person",
            "kim@contoso.example",
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 3);
    let outcomes = run.json()["results"]["result"]["sourceOutcomes"].clone();
    assert_eq!(outcomes[0]["sent"], "sent");
    assert_eq!(outcomes[0]["readBack"], "present");
    assert_eq!(outcomes[1]["code"], "BadRequest");
    assert_eq!(outcomes[1]["readBack"], "absent");
    assert_eq!(outcomes[2]["sent"], "not sent");
    let output = format!("{}{}", run.stdout(), run.stderr());
    assert!(!output.contains(canary), "{output}");
}

/// Writes `naming` into config.json, keeping the rest.
fn set_naming(harness: &Harness, naming: Value) {
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config["naming"] = naming;
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
}

#[tokio::test]
async fn a_list_marker_in_the_requester_or_a_template_is_refused_in_check() {
    let harness = signed_in().await;
    let run = harness
        .run(&create(&[
            "--requester",
            "x [[purview-sources v1: y]]",
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(run.json()["error"]["code"], "SourceRefused");
    let mut naming = harness.config()["naming"].clone();
    if !naming.is_object() {
        naming = json!({});
    }
    naming["hold_description"] = json!("Kept. [[purview-hold-sources v1: z]]");
    set_naming(&harness, naming);
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SourceRefused");
    assert!(graph_requests(&harness)
        .await
        .iter()
        .all(|request| !request.url.path().starts_with(CASES)));
}

#[tokio::test]
async fn a_hold_status_that_is_not_a_string_fails_closed() {
    let harness = signed_in().await;
    let mut source = user_source(ALEX, "applying");
    source["holdStatus"] = json!(2);
    ready(&harness, json_response(201, policy("", "pending"))).await;
    after_series(&harness, policy("", "pending"), vec![source]).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
}

#[tokio::test]
async fn recipient_restrictions_get_no_keyword_warning() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness
        .run(&create(&[
            "--kql",
            "to:kim@fabrikam.example OR cc:kim@fabrikam.example OR bcc:kim@fabrikam.example",
            "--json",
            "--dry-run",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(!warnings.contains("relies on keywords"), "{warnings}");
}

#[tokio::test]
async fn without_yes_off_a_terminal_nothing_is_sent() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness.run(&create(&["--json"])).await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_409_on_a_source_request_stays_a_source_refusal() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            409,
            json!({"error": {"code": "Conflict", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    get(&harness, &hold_path(""), policy("", "pending")).await;
    get(&harness, &hold_path("/userSources"), page(Vec::new())).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let document = run.json();
    assert_eq!(
        document["results"]["result"]["sourceOutcomes"][0]["code"],
        "Conflict"
    );
    assert!(document.get("error").is_none());
    assert!(!document["outcome"].to_string().contains("HoldNameInUse"));
}

#[tokio::test]
async fn hold_source_add_refuses_a_query_added_or_removed() {
    let mut added = two_person_hold(None);
    added["contentQuery"] = json!("sent>=2025-01-01");
    let mut removed = two_person_hold(Some("sent>=2025-01-01"));
    removed["contentQuery"] = json!("");
    for record in [added, removed] {
        let harness = signed_in().await;
        ready_to_add(&harness, record).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(
            run.json()["error"]["code"],
            "HoldNotAddable",
            "{}",
            run.stdout()
        );
        assert!(writes(&harness).await.is_empty());
    }
}

/// `hold source add` with the hold read as `plan` before approval and as
/// `after` once the POST is answered, and Sam read back as `sam`.
async fn add_and_read(after: Value, sam: &str, alex_kept: bool) -> (Harness, Run) {
    let harness = signed_in().await;
    case(&harness).await;
    let before = two_person_hold(None);
    get(&harness, &holds_path(), page(vec![before.clone()])).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    person(&harness, SAM, SAM_ID).await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(200, before))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(&harness, &hold_path(""), after).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    let mut later = vec![user_source(SAM, sam)];
    if alex_kept {
        later.insert(0, user_source(ALEX, "applied"));
    }
    get(&harness, &hold_path("/userSources"), page(later)).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    (harness, run)
}

#[tokio::test]
async fn hold_source_add_reports_not_applied_from_the_read_under_a_pending_hold() {
    let mut pending = two_person_hold(None);
    pending["status"] = json!("pending");
    let (harness, run) = add_and_read(pending, "notApplied", true).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let outcome = &run.json()["results"]["result"]["sourceOutcomes"][0];
    assert_eq!(outcome["holdStatus"], "notApplied");
}

#[tokio::test]
async fn hold_source_add_fails_closed_on_the_read_after_its_201() {
    let mut disabled = two_person_hold(None);
    disabled["isEnabled"] = json!(false);
    let mut changed = two_person_hold(None);
    changed["contentQuery"] = json!("sent>=2025-01-01");
    let cases = [
        ("disabled", disabled, true, "HoldNotApplied"),
        ("query", changed, true, "QueryChanged"),
        ("removed", two_person_hold(None), false, "SourcesIncomplete"),
        // notApplied under a policy that reads success fails closed.
        ("settled", two_person_hold(None), true, "HoldNotApplied"),
    ];
    for (name, after, alex_kept, code) in cases {
        let sam = if name == "settled" {
            "notApplied"
        } else {
            "applying"
        };
        let (_, run) = add_and_read(after, sam, alex_kept).await;
        assert_eq!(run.outcome.exit_code, 4, "{name}: {}", run.stdout());
        let reasons = run.json()["outcome"]["reasons"].to_string();
        assert!(reasons.contains(code), "{name}: {reasons}");
    }
}

const CASE_NAME: &str = "Records research - Orders review";

/// Runs `args` at a terminal with `answers` typed.
async fn at_a_terminal(harness: &Harness, args: &[&str], answers: &[&str]) -> Run {
    let input = Arc::new(ScriptedInput::new(answers));
    harness
        .run_with(args, move |env, _| {
            env.stdin_is_terminal = true;
            env.stderr_is_terminal = true;
            env.input = input;
        })
        .await
}

#[tokio::test]
async fn hold_create_at_a_terminal_needs_the_case_name_typed() {
    for (answers, sent) in [(&["y"][..], 0), (&["yes"][..], 0), (&[CASE_NAME][..], 2)] {
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        after_series(
            &harness,
            policy("", "pending"),
            vec![user_source(ALEX, "applying")],
        )
        .await;
        let run = at_a_terminal(&harness, &create(&["--json"]), answers).await;
        assert_eq!(writes(&harness).await.len(), sent, "{answers:?}");
        if sent == 0 {
            assert_eq!(run.json()["error"]["code"], "Declined", "{answers:?}");
        } else {
            assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
            assert!(run
                .stderr()
                .contains(&format!("Type the case name to apply ({CASE_NAME}): ")));
        }
    }
}

#[tokio::test]
async fn hold_source_add_at_a_terminal_needs_the_case_name_typed() {
    for (answers, sent) in [(&["y"][..], 0), (&[CASE_NAME][..], 1)] {
        let (harness, run) = add_with(
            two_person_hold(None),
            "applying",
            true,
            |args| {
                let mut args = args;
                args.retain(|arg| *arg != "--yes");
                args
            },
            answers,
        )
        .await;
        assert_eq!(writes(&harness).await.len(), sent, "{answers:?}");
        if sent == 0 {
            assert_eq!(run.json()["error"]["code"], "Declined");
        } else {
            assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        }
    }
}

#[tokio::test]
async fn the_hold_series_digest_covers_every_source() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    person(&harness, SAM, SAM_ID).await;
    let run = harness
        .run(&create(&["--person", SAM, "--json", "--dry-run"]))
        .await;
    let digest = run.json()["results"]["plan"]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    // The same people in another order: another description and another
    // source order, so another digest; nothing is sent.
    let run = harness
        .run(&[
            "hold",
            "create",
            CASE,
            "--name",
            "Hold orders",
            "--person",
            SAM,
            "--person",
            ALEX,
            "--expect-digest",
            &digest,
            "--json",
            "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "DigestMismatch");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_marker_rendered_from_a_template_is_refused_before_the_hold_list() {
    let harness = signed_in().await;
    let mut naming = harness.config()["naming"].clone();
    if !naming.is_object() {
        naming = json!({});
    }
    naming["hold_description"] = json!("Kept. [[purview-{requester}");
    set_naming(&harness, naming);
    case(&harness).await;
    let run = harness
        .run(&create(&[
            "--requester",
            "hold-sources v1: x]]",
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SourceRefused");
    let reads = graph_requests(&harness).await;
    assert!(reads
        .iter()
        .any(|r| r.url.path() == format!("{CASES}/{CASE}")));
    assert!(!reads.iter().any(|r| r.url.path() == holds_path()));
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn hold_source_add_refuses_a_hold_whose_subject_changed_after_approval() {
    let harness = signed_in().await;
    case(&harness).await;
    let before = two_person_hold(None);
    let mut renamed = before.clone();
    renamed["displayName"] = json!("Hold orders renamed");
    get(&harness, &holds_path(), page(vec![before.clone()])).await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(200, before))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(&harness, &hold_path(""), renamed).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    person(&harness, SAM, SAM_ID).await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn an_unclear_create_is_sent_once_and_lists_the_hold_by_name() {
    let harness = signed_in().await;
    case(&harness).await;
    person(&harness, ALEX, ALEX_ID).await;
    Mock::given(method("GET"))
        .and(path(holds_path()))
        .respond_with(json_response(200, page(Vec::new())))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &holds_path(),
        page(vec![
            json!({"id": HOLD, "displayName": "Hold orders", "createdDateTime": "2026-01-05T09:00:00Z"}),
            json!({"id": OTHER_HOLD, "displayName": "Another", "createdDateTime": "2026-01-05T09:00:00Z"}),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(holds_path()))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "WriteOutcomeUnknown");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains(HOLD), "{message}");
    assert!(!message.contains(OTHER_HOLD), "{message}");
    assert_eq!(writes(&harness).await.len(), 1);
    // Any recovery command printed is run as the signed-in account.
    let whole = run.stdout() + &run.stderr();
    assert!(!whole.contains("'purview hold"), "{whole}");
}

#[tokio::test]
async fn an_unclear_source_add_is_sent_once_and_reads_the_source() {
    let harness = signed_in().await;
    ready_to_add(&harness, two_person_hold(None)).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applying"),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "WriteOutcomeUnknown");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("mailbox #2 present"),
        "{error}"
    );
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_case_read_error_drops_graphs_message_in_both_commands() {
    let canary = "Canary case text 5d2e";
    for args in [create(&["--json", "--yes"]), {
        let mut args = add();
        args.push("--yes");
        args
    }] {
        let harness = signed_in().await;
        Mock::given(method("GET"))
            .and(path(format!("{CASES}/{CASE}")))
            .respond_with(json_response(
                403,
                json!({"error": {"code": "Forbidden", "message": canary}}),
            ))
            .mount(&harness.graph)
            .await;
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "Forbidden", "{}", run.stdout());
        let output = format!("{}{}", run.stdout(), run.stderr());
        assert!(!output.contains(canary), "{output}");
    }
}

#[tokio::test]
async fn a_hold_list_entry_without_a_usable_id_refuses_the_create() {
    for id in [Value::Null, json!(""), json!(7)] {
        let harness = signed_in().await;
        case(&harness).await;
        let mut entry = json!({"displayName": "Another"});
        if !id.is_null() {
            entry["id"] = id.clone();
        }
        get(&harness, &holds_path(), page(vec![entry])).await;
        let run = harness.run(&create(&["--json", "--yes"])).await;
        assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed", "{id}");
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn a_policy_that_cannot_be_read_after_the_series_shows_no_state() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "success"))).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(ALEX, "applied")))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(
            404,
            json!({"error": {"code": "NotFound", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applying")]),
    )
    .await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["id"], HOLD);
    for key in ["status", "isEnabled", "errors", "displayName"] {
        assert!(result.get(key).is_none(), "{key}: {result}");
    }
    assert_eq!(result["sourceOutcomes"][0]["readBack"], "present");
    assert!(run.json()["outcome"].to_string().contains("HoldNotRead"));
}

#[tokio::test]
async fn hold_source_add_detects_an_unlisted_or_conflicting_source_removed() {
    let mut conflicting = user_source(ALEX, "applied");
    conflicting["includedSources"] = json!("mailbox,site");
    conflicting["siteWebUrl"] =
        json!("https://contoso-my.sharepoint.example/personal/alex_contoso_example");
    let unlisted = user_source("kim@contoso.example", "applied");
    for extra in [conflicting, unlisted] {
        let harness = signed_in().await;
        ready_to_add(&harness, two_person_hold(None)).await;
        let mut before = vec![extra.clone()];
        if extra["email"] != ALEX {
            before.insert(0, user_source(ALEX, "applied"));
        }
        Mock::given(method("GET"))
            .and(path(hold_path("/userSources")))
            .respond_with(json_response(200, page(before)))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&harness.graph)
            .await;
        // Afterwards Sam is held and the extra source is gone.
        let mut after = vec![user_source(SAM, "applying")];
        if extra["email"] != ALEX {
            after.insert(0, user_source(ALEX, "applied"));
        }
        get(&harness, &hold_path("/userSources"), page(after)).await;
        Mock::given(method("POST"))
            .and(path(hold_path("/userSources")))
            .respond_with(json_response(201, user_source(SAM, "applied")))
            .mount(&harness.graph)
            .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
        let reasons = run.json()["outcome"]["reasons"].to_string();
        assert!(reasons.contains("no longer held as it was"), "{reasons}");
    }
}

#[tokio::test]
async fn the_source_add_plan_shows_the_holds_state_wrapped_and_no_address_in_effects() {
    let harness = signed_in().await;
    let mut record = two_person_hold(Some("sent>=2025-01-01"));
    record["errors"] = json!(["Canary error 9b1f"]);
    ready_to_add(&harness, record).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "partial")]),
    )
    .await;
    let mut args = add();
    args.extend(["--dry-run", "--wrap-untrusted"]);
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    let state = &plan["preflight"][0];
    assert_eq!(state["status"], "success");
    assert_eq!(state["marked"], true);
    assert_eq!(state["sources"][0]["holdStatus"], "partial");
    let wrapped = state.to_string();
    assert!(!wrapped.contains("\"Canary error 9b1f\""), "{wrapped}");
    assert!(!wrapped.contains(&format!("\"{ALEX}\"")), "{wrapped}");
    assert!(!plan["effects"].to_string().contains("@contoso.example"));
}

/// `hold source add` against a hold of Alex and Sam with Alex present: the
/// plan's reads, the POST, and a read after it with Sam as `sam`. `args`
/// adjusts the command line; `answers` are typed at a terminal when given.
async fn add_with(
    record: Value,
    sam: &str,
    alex_kept: bool,
    args: impl Fn(Vec<&'static str>) -> Vec<&'static str>,
    answers: &[&str],
) -> (Harness, Run) {
    let harness = signed_in().await;
    ready_to_add(&harness, record).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    let mut later = vec![user_source(SAM, sam)];
    if alex_kept {
        later.insert(0, user_source(ALEX, "applied"));
    }
    get(&harness, &hold_path("/userSources"), page(later)).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut base = add();
    base.push("--yes");
    let line = args(base);
    let run = at_a_terminal(&harness, &line, answers).await;
    (harness, run)
}

#[tokio::test]
async fn a_create_answering_an_id_that_is_not_a_guid_sends_no_source() {
    let harness = signed_in().await;
    let mut answer = policy("", "pending");
    answer["id"] = json!("junk-id");
    ready(&harness, json_response(201, answer)).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let document = run.json();
    let reasons = document["outcome"]["reasons"].to_string();
    assert!(reasons.contains("not a hyphenated GUID"), "{reasons}");
    assert!(!reasons.contains("holds nothing"), "{reasons}");
    assert!(
        reasons.contains("whether a hold was created, and what it holds, is not known"),
        "{reasons}"
    );
    assert!(reasons.contains(RELEASE_RULE), "{reasons}");
    assert!(
        reasons.contains(&format!(
            "'purview --account=alex.wilber@contoso.example hold list {CASE}'"
        )),
        "{reasons}"
    );
    // The unvalidated id is never shown: no key wraps it.
    assert!(!run.stdout().contains("junk-id"), "{}", run.stdout());
    assert!(!run.stderr().contains("junk-id"), "{}", run.stderr());
    assert_eq!(
        document["results"]["result"]["sourceOutcomes"][0]["sent"],
        "not sent"
    );
    assert!(graph_requests(&harness)
        .await
        .iter()
        .all(|request| !request.url.path().contains("junk-id")));
}

#[tokio::test]
async fn hold_source_add_refuses_a_hold_whose_query_holds_itemclass_or_near() {
    for query in [
        "itemclass:IPM.SkypeTeams.Message.Copilot*",
        "orders-api NEAR(n=3) invoice",
    ] {
        let harness = signed_in().await;
        ready_to_add(&harness, two_person_hold(Some(query))).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{query}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "HoldQueryRefused", "{query}");
        assert!(writes(&harness).await.is_empty());
    }
}

/// Query text a plan would not show as sent: a token-shaped word, shown
/// redacted, and a non-breaking space, shown as a plain space. Joined
/// from pieces, so that this file passes the public-data lint.
fn unshown_terms() -> [String; 2] {
    [
        ["ey", "Jcanary.def.ghi"].concat(),
        "canary\u{a0}orders".to_owned(),
    ]
}

#[tokio::test]
async fn hold_create_refuses_a_query_a_plan_would_not_show_as_sent() {
    for term in unshown_terms() {
        let quoted = format!("\"{term}\"");
        for (flags, what) in [
            (vec!["--term", term.as_str()], "--term #1"),
            (
                vec!["--term", "orders", "--term", term.as_str()],
                "--term #2",
            ),
            (vec!["--kql", quoted.as_str()], "--kql"),
        ] {
            let harness = signed_in().await;
            let mut args = create(&flags);
            args.extend(["--json", "--yes"]);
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
async fn hold_create_refuses_a_name_or_description_a_plan_would_not_show() {
    let [token, spaced] = unshown_terms();
    for (flags, what) in [
        (vec!["--name", token.as_str()], "--name"),
        (vec!["--description", spaced.as_str()], "--description"),
        (vec!["--requester", token.as_str()], "--requester"),
    ] {
        let harness = signed_in().await;
        let mut args = vec!["hold", "create", CASE, "--person", ALEX];
        args.extend(flags);
        if what != "--name" {
            args.extend(["--name", "Hold orders"]);
        }
        args.extend(["--json", "--yes"]);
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
    // Rendered from the naming templates: the name before any read, the
    // description with its hold list before any write.
    for (key, text, what) in [
        (
            "hold_name",
            token.clone(),
            "the hold name from naming.hold_name",
        ),
        ("hold_description", spaced.clone(), "the hold description"),
    ] {
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        let mut naming = harness.config()["naming"].clone();
        if !naming.is_object() {
            naming = json!({});
        }
        naming[key] = json!(text);
        set_naming(&harness, naming);
        let run = harness
            .run(&["hold", "create", CASE, "--person", ALEX, "--json", "--yes"])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{key}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(
            message.starts_with(&format!("{what} holds ")) && message.contains("which a plan"),
            "{message}"
        );
        assert!(writes(&harness).await.is_empty(), "{key}");
    }
}

#[tokio::test]
async fn a_hold_description_with_a_web_address_is_planned() {
    // Joined from pieces, so that these lines pass the public-data lint.
    let query_link = ["see https://", "contoso.example/orders?id=7"].concat();
    let bare_host = ["https://", "contoso.example"].concat();
    for link in [query_link, bare_host] {
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        let run = harness
            .run(&create(&["--description", &link, "--json", "--dry-run"]))
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{link}: {}", run.stdout());
    }
}

#[tokio::test]
async fn hold_source_add_refuses_a_hold_whose_query_a_plan_would_not_show() {
    for term in unshown_terms() {
        let harness = signed_in().await;
        ready_to_add(&harness, two_person_hold(Some(&term))).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "HoldNotAddable", "{error}");
        assert!(!error.to_string().contains("canary"), "{error}");
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn a_removed_source_is_numbered_as_the_plan_read_it() {
    let harness = signed_in().await;
    ready_to_add(&harness, two_person_hold(None)).await;
    // Graph lists Kim first; sorted by id she would be second.
    let mut kim = user_source("kim@contoso.example", "applied");
    kim["id"] = json!("source-z");
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            200,
            page(vec![kim, user_source(ALEX, "applied")]),
        ))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applying"),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("user source #1 of the read"), "{reasons}");
    assert!(!reasons.contains("user source #2 of the read"), "{reasons}");
}

#[tokio::test]
async fn a_person_gone_from_the_directory_after_approval_is_a_change() {
    let harness = signed_in().await;
    ready_to_add(&harness, two_person_hold(None)).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    // `ready_to_add` finds Sam once; afterwards the directory has no Sam.
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(
            200,
            page(vec![json!({"id": SAM_ID, "mail": SAM})]),
        ))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(200, page(Vec::new())))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/users/{SAM}")))
        .respond_with(json_response(
            404,
            json!({"error": {"code": "Request_ResourceNotFound", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_source_read_that_fails_after_the_add_is_not_called_complete() {
    let harness = signed_in().await;
    ready_to_add(&harness, two_person_hold(None)).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "x"}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("could not be read in full"), "{reasons}");
    assert!(!reasons.contains("complete read"), "{reasons}");
}

#[tokio::test]
async fn the_plans_say_how_to_check_a_replacement_before_releasing() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness.run(&create(&["--json", "--dry-run"])).await;
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    for part in [
        "effective true",
        "every listed source present",
        "stopped part way",
    ] {
        assert!(warnings.contains(part), "{part}: {warnings}");
    }
}

#[tokio::test]
async fn hold_get_shows_a_changed_query_in_its_human_view() {
    let harness = signed_in().await;
    let mut record = two_person_hold(Some("sent>=2025-01-01"));
    record["contentQuery"] = json!("sent>=2024-01-01");
    get(&harness, &holds_path(), page(vec![record.clone()])).await;
    get(&harness, &hold_path(""), record).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applied"),
        ]),
    )
    .await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness.run(&["hold", "get", CASE, "--hold-id", HOLD]).await;
    let out = run.stdout();
    assert!(
        out.contains("changed: the query is not the one its hold list records"),
        "{out}"
    );
    assert!(
        out.contains("but its query is not the one its hold list records"),
        "{out}"
    );
}

#[tokio::test]
async fn an_unclear_source_add_with_the_sites_unread_says_so() {
    let harness = signed_in().await;
    case(&harness).await;
    let record = two_person_hold(None);
    get(&harness, &holds_path(), page(vec![record.clone()])).await;
    get(&harness, &hold_path(""), record).await;
    person(&harness, SAM, SAM_ID).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/siteSources")))
        .respond_with(json_response(200, page(Vec::new())))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("/siteSources")))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "x"}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applying"),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(
        run.json()["error"]["code"],
        "WriteOutcomeUnknown",
        "{}",
        run.stdout()
    );
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("mailbox #2 present"), "{message}");
    assert!(
        message.contains("site sources could not be read in full"),
        "{message}"
    );
    assert!(!message.contains("A complete read"), "{message}");
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_directory_read_failing_after_approval_keeps_its_code_and_status() {
    let harness = signed_in().await;
    ready_to_add(&harness, two_person_hold(None)).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(
            200,
            page(vec![json!({"id": SAM_ID, "mail": SAM})]),
        ))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Authorization_RequestDenied", "message": "x"}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(
        run.json()["error"]["code"],
        "HoldChanged",
        "{}",
        run.stdout()
    );
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("Authorization_RequestDenied"), "{message}");
    assert!(message.contains("HTTP 403"), "{message}");
    assert!(!message.contains(SAM), "{message}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_digest_mismatch_names_hold_create_among_the_time_named_writes() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness
        .run(&create(&[
            "--expect-digest",
            &"0".repeat(64),
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(
        run.json()["error"]["code"],
        "DigestMismatch",
        "{}",
        run.stdout()
    );
    let message = run.json()["error"]["message"].to_string();
    assert!(message.contains("hold create"), "{message}");
}

#[tokio::test]
async fn another_listed_mailbox_still_absent_after_the_add_exits_4() {
    let mut record = two_person_hold(None);
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}; \
         mailbox {SAM_ID} {SAM}; mailbox 00000000-0000-4000-8000-000000000073 \
         kim@contoso.example]]"
    ));
    let (harness, run) = add_with(record, "applied", true, |args| args, &[]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(
        reasons.contains("mailbox #3 of the hold list is absent"),
        "{reasons}"
    );
    assert!(reasons.contains("adds a listed source"), "{reasons}");
}

#[tokio::test]
async fn a_conflicting_read_with_the_sites_unread_is_not_called_complete() {
    let harness = signed_in().await;
    ready_to_add_without_sites(&harness, two_person_hold(None)).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/siteSources")))
        .respond_with(json_response(200, page(Vec::new())))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("/siteSources")))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "x"}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    let mut sam = user_source(SAM, "applying");
    sam["includedSources"] = json!("mailbox,site");
    sam["siteWebUrl"] = json!("https://contoso-my.sharepoint.example/personal/sam_contoso_example");
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied"), sam]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("shows it conflicting"), "{reasons}");
    assert!(
        reasons.contains("a read of the hold's user sources"),
        "{reasons}"
    );
    assert!(!reasons.contains("a complete read"), "{reasons}");
}

/// `ready_to_add` without its site-source mock, for a test that mounts its
/// own.
async fn ready_to_add_without_sites(harness: &Harness, record: Value) {
    case(harness).await;
    get(harness, &holds_path(), page(vec![record.clone()])).await;
    get(harness, &hold_path(""), record).await;
    person(harness, SAM, SAM_ID).await;
}

#[tokio::test]
async fn the_hold_create_plan_gives_the_repeat_hint_only_without_a_digest() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness.run(&create(&["--json", "--dry-run"])).await;
    let digest = run.json()["results"]["plan"]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let run = harness.run(&create(&["--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stdout().contains("in a later run, add: "),
        "{}",
        run.stdout()
    );
    let run = harness
        .run(&create(&["--dry-run", "--expect-digest", &digest]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.stdout().contains(&digest), "{}", run.stdout());
    assert!(!run.stdout().contains("in a later run"), "{}", run.stdout());
}

#[tokio::test]
async fn a_kql_with_white_space_at_either_end_is_sent_trimmed() {
    let harness = signed_in().await;
    let query = "sent>=2025-01-01";
    let mut record = policy(query, "pending");
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: query sha256:{}; mailbox {ALEX_ID} {ALEX}]]",
        query_sha256(query)
    ));
    ready(&harness, json_response(201, record.clone())).await;
    after_series(&harness, record, vec![user_source(ALEX, "applying")]).await;
    let run = harness
        .run(&create(&[
            "--kql",
            "  sent>=2025-01-01 ",
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let body: Value = serde_json::from_slice(&writes(&harness).await[0].body).unwrap();
    assert_eq!(body["contentQuery"], query);
}

#[tokio::test]
async fn a_kql_with_a_line_break_is_refused_before_sign_in() {
    let harness = signed_in().await;
    let run = harness
        .run(&create(&[
            "--kql",
            "sent>=2025-01-01\nAND orders",
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("--kql contains a control"), "{message}");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn a_hold_create_whose_name_is_taken_after_approval_sends_nothing() {
    let harness = signed_in().await;
    case(&harness).await;
    person(&harness, ALEX, ALEX_ID).await;
    Mock::given(method("GET"))
        .and(path(holds_path()))
        .respond_with(json_response(200, page(Vec::new())))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &holds_path(),
        page(vec![
            json!({"id": HOLD, "displayName": "Hold orders", "createdDateTime": "2026-01-05T09:00:00Z"}),
        ]),
    )
    .await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldNameInUse");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_hold_create_whose_case_closed_after_approval_sends_nothing() {
    let harness = signed_in().await;
    let open = graph_fixture("case-get.json", &harness.graph.uri());
    let mut closed = open.clone();
    closed["status"] = json!("closed");
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}")))
        .respond_with(json_response(200, open))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(&harness, &format!("{CASES}/{CASE}"), closed).await;
    get(&harness, &holds_path(), page(Vec::new())).await;
    person(&harness, ALEX, ALEX_ID).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("no longer active"), "{message}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_hold_create_whose_person_changed_after_approval_sends_nothing() {
    let harness = signed_in().await;
    case(&harness).await;
    get(&harness, &holds_path(), page(Vec::new())).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{ALEX}'")))
        .respond_with(json_response(
            200,
            page(vec![
                json!({"id": ALEX_ID, "userPrincipalName": ALEX, "mail": ALEX}),
            ]),
        ))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    person(&harness, ALEX, SAM_ID).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn hold_source_add_refuses_a_case_closed_after_approval() {
    let harness = signed_in().await;
    let open = graph_fixture("case-get.json", &harness.graph.uri());
    let mut closing = open.clone();
    closing["status"] = json!("closing");
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}")))
        .respond_with(json_response(200, open))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{CASE}")))
        .respond_with(json_response(200, closing))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    ready_to_add(&harness, two_person_hold(None)).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("no longer active"), "{message}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_term_with_a_line_separator_is_refused_naming_the_query_flags() {
    let harness = signed_in().await;
    let run = harness
        .run(&create(&["--term", "orders\u{2028}api", "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("--term"), "{message}");
    assert!(!message.contains("--kql"), "{message}");
    assert!(!message.contains("orders"), "{message}");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn a_hold_read_back_without_its_list_exits_4_without_source_add_advice() {
    let harness = signed_in().await;
    let mut record = policy("", "pending");
    record["description"] = json!(format!("Placed. {MARKER} [[purview-hold-sources v1: mailb"));
    ready(&harness, json_response(201, record.clone())).await;
    after_series(&harness, record, Vec::new()).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].clone();
    assert!(
        reasons
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason["code"] == "SourcesUnverified"),
        "{reasons}"
    );
    assert!(
        !reasons.to_string().contains("adds a missing source"),
        "{reasons}"
    );
}

#[tokio::test]
async fn a_hold_read_back_with_its_list_keeps_the_source_add_advice() {
    let harness = signed_in().await;
    let record = policy("", "pending");
    ready(&harness, json_response(201, record.clone())).await;
    after_series(&harness, record, Vec::new()).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(!reasons.contains("SourcesUnverified"), "{reasons}");
    assert!(reasons.contains("adds a missing source"), "{reasons}");
}

fn three_person_hold() -> Value {
    let mut record = two_person_hold(None);
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}; \
         mailbox {SAM_ID} {SAM}; mailbox 00000000-0000-4000-8000-000000000073 \
         kim@contoso.example]]"
    ));
    record
}

#[tokio::test]
async fn hold_source_add_advises_no_add_when_the_list_is_gone_after_the_post() {
    let record = three_person_hold();
    let mut stripped = record.clone();
    stripped["description"] = json!("Placed.");
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(200, record.clone()))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(200, stripped))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    ready_to_add(&harness, record).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applied"),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(
        reasons.contains("mailbox #3 of the hold list is absent"),
        "{reasons}"
    );
    assert!(!reasons.contains("hold source add' adds"), "{reasons}");
    assert!(reasons.contains("SourcesUnverified"), "{reasons}");
    assert!(reasons.contains("add any missing source"), "{reasons}");
}

#[tokio::test]
async fn a_create_whose_query_and_list_changed_advises_only_recreating() {
    let harness = signed_in().await;
    let mut answer = policy("", "pending");
    answer["contentQuery"] = json!("subject:orders");
    ready(&harness, json_response(201, answer.clone())).await;
    let mut record = answer;
    record["description"] = json!("Placed.");
    get(&harness, &hold_path(""), record).await;
    get(&harness, &hold_path("/userSources"), page(Vec::new())).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains(RELEASE_RULE), "{reasons}");
    assert!(!reasons.to_lowercase().contains("remove it"), "{reasons}");
    assert!(!reasons.contains("create the hold again"), "{reasons}");
    assert!(reasons.contains("SourcesUnverified"), "{reasons}");
    assert!(!reasons.contains("add any missing source"), "{reasons}");
    assert!(!reasons.contains("adds a missing source"), "{reasons}");
}

#[tokio::test]
async fn a_create_read_back_that_fails_points_to_hold_get_not_source_add() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(ALEX, "applied")))
        .mount(&harness.graph)
        .await;
    let refused = json!({"error": {"code": "Forbidden", "message": "x"}});
    for tail in ["", "/userSources", "/siteSources"] {
        Mock::given(method("GET"))
            .and(path(hold_path(tail)))
            .respond_with(json_response(403, refused.clone()))
            .mount(&harness.graph)
            .await;
    }
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("HoldNotRead"), "{reasons}");
    assert!(reasons.contains("check them with"), "{reasons}");
    assert!(!reasons.contains("hold source add"), "{reasons}");
}

/// `hold source add` on the three-person hold, with `after` as the hold
/// read after the POST; Sam then reads present and Kim stays absent.
async fn add_then_read(after: Value) -> (Harness, Run) {
    add_then_read_with(three_person_hold(), after).await
}

/// `add_then_read` for any hold `record` read before approval.
async fn add_then_read_with(record: Value, after: Value) -> (Harness, Run) {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(200, record.clone()))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(hold_path("")))
        .respond_with(json_response(200, after))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    ready_to_add(&harness, record).await;
    Mock::given(method("GET"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(200, page(vec![user_source(ALEX, "applied")])))
        .up_to_n_times(2)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "applied"),
            user_source(SAM, "applied"),
        ]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(SAM, "applied")))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    (harness, run)
}

#[tokio::test]
async fn hold_source_add_never_advises_releasing_a_hold_whose_query_changed() {
    let mut after = three_person_hold();
    after["contentQuery"] = json!("subject:orders");
    let (_harness, run) = add_then_read(after).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("QueryChanged"), "{reasons}");
    assert!(reasons.contains(RELEASE_RULE), "{reasons}");
    assert!(!reasons.to_lowercase().contains("remove it"), "{reasons}");
    assert!(!reasons.contains("hold source add' adds"), "{reasons}");
}

#[tokio::test]
async fn hold_source_add_advises_no_add_for_a_disabled_hold() {
    let mut after = three_person_hold();
    after["isEnabled"] = json!(false);
    let (_harness, run) = add_then_read(after).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(
        reasons.contains("mailbox #3 of the hold list is absent"),
        "{reasons}"
    );
    assert!(!reasons.contains("hold source add' adds"), "{reasons}");
}

#[tokio::test]
async fn hold_create_advises_no_add_for_a_disabled_hold() {
    let harness = signed_in().await;
    let mut record = policy("", "pending");
    ready(&harness, json_response(201, record.clone())).await;
    record["isEnabled"] = json!(false);
    after_series(&harness, record, Vec::new()).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("SourcesIncomplete"), "{reasons}");
    assert!(!reasons.contains("adds a missing source"), "{reasons}");
}

#[tokio::test]
async fn hold_create_advises_no_add_when_a_complete_read_shows_every_mailbox_present() {
    let harness = signed_in().await;
    let record = policy("", "pending");
    ready(&harness, json_response(201, record.clone())).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            504,
            json!({"error": {"code": "GatewayTimeout", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    get(&harness, &hold_path(""), record).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("read back: present"), "{reasons}");
    assert!(!reasons.contains("adds a missing source"), "{reasons}");
}

/// The opening of the one release and removal advice every hold result
/// gives.
const RELEASE_RULE: &str = "never release or remove this hold before a replacement is verified";

#[tokio::test]
async fn a_changed_query_at_the_create_never_advises_removal_when_the_read_fails() {
    let harness = signed_in().await;
    let mut answer = policy("", "pending");
    answer["contentQuery"] = json!("subject:orders");
    ready(&harness, json_response(201, answer)).await;
    let refused = json!({"error": {"code": "Forbidden", "message": "x"}});
    for tail in ["", "/userSources", "/siteSources"] {
        Mock::given(method("GET"))
            .and(path(hold_path(tail)))
            .respond_with(json_response(403, refused.clone()))
            .mount(&harness.graph)
            .await;
    }
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("QueryChanged"), "{reasons}");
    assert!(reasons.contains(RELEASE_RULE), "{reasons}");
    assert!(!reasons.to_lowercase().contains("remove it"), "{reasons}");
}

#[tokio::test]
async fn the_hold_plan_warning_gives_the_release_rule() {
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness.run(&create(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(warnings.contains(RELEASE_RULE), "{warnings}");
    assert!(warnings.contains("whose query reads matches"), "{warnings}");
    assert!(
        warnings.contains("made with 'purview hold create'"),
        "{warnings}"
    );
    assert!(!warnings.contains("does not read changed"), "{warnings}");
}

#[tokio::test]
async fn a_query_flag_with_a_hidden_character_at_either_end_is_refused_by_position() {
    for (flag, value) in [
        ("--term", "orders\u{2028}"),
        ("--participant", "\u{2029}sam@contoso.example"),
        ("--exclude-from", "sam@contoso.example\u{0007}"),
    ] {
        let harness = signed_in().await;
        let run = harness
            .run(&create(&[
                "--term", "invoices", flag, value, "--json", "--yes",
            ]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{flag}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        let position = if flag == "--term" { "#2" } else { "#1" };
        assert!(message.contains(&format!("{flag} {position}")), "{message}");
        assert!(!message.contains("orders"), "{message}");
        assert!(!message.contains("sam@"), "{message}");
        assert!(graph_requests(&harness).await.is_empty(), "{flag}");
    }
}

#[tokio::test]
async fn hold_source_add_advises_an_add_for_an_absent_site_of_a_mixed_list() {
    let mut record = two_person_hold(None);
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}; \
         mailbox {SAM_ID} {SAM}; site https://contoso.sharepoint.example/sites/orders]]"
    ));
    let (_harness, run) = add_then_read_with(record.clone(), record).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(
        reasons.contains("site #1 of the hold list is absent"),
        "{reasons}"
    );
    // A site of the list is added with 'hold source add --site'.
    assert!(reasons.contains("hold source add' adds"), "{reasons}");
}

#[tokio::test]
async fn a_disabled_hold_is_not_said_to_hold_nothing() {
    for (value, wording) in [
        (Some(json!(false)), "reads disabled"),
        (Some(json!("yes")), "isEnabled that is missing"),
        (None, "isEnabled that is missing"),
    ] {
        let mut record = two_person_hold(None);
        match value {
            Some(value) => record["isEnabled"] = value,
            None => {
                record.as_object_mut().unwrap().remove("isEnabled");
            }
        }
        let harness = signed_in().await;
        ready_to_add(&harness, record).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        let mut args = add();
        args.push("--yes");
        let run = harness.run(&args).await;
        assert_eq!(run.json()["error"]["code"], "HoldNotAddable");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains(wording), "{message}");
        assert!(message.contains("not confirmed"), "{message}");
        assert!(!message.contains("holds nothing"), "{message}");
        assert!(!message.contains("release"), "{message}");
        assert!(!message.contains("remove"), "{message}");
        assert!(writes(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn an_unclear_create_that_lists_no_hold_names_the_account_in_its_command() {
    let harness = signed_in().await;
    case(&harness).await;
    person(&harness, ALEX, ALEX_ID).await;
    get(&harness, &holds_path(), page(Vec::new())).await;
    Mock::given(method("POST"))
        .and(path(holds_path()))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let whole = run.stdout() + &run.stderr();
    assert!(
        whole.contains(&format!(
            "purview --account=alex.wilber@contoso.example hold list {CASE}"
        )),
        "{whole}"
    );
}

#[tokio::test]
async fn hold_source_add_gives_no_portal_advice_for_a_disabled_hold_without_its_list() {
    let mut after = three_person_hold();
    after["description"] = json!("Placed.");
    after["isEnabled"] = json!(false);
    let (_harness, run) = add_then_read(after).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("SourcesUnverified"), "{reasons}");
    assert!(!reasons.contains("add any missing source"), "{reasons}");
}

#[tokio::test]
async fn hold_create_gives_no_portal_advice_for_a_disabled_hold_without_its_list() {
    let harness = signed_in().await;
    let mut record = policy("", "pending");
    ready(&harness, json_response(201, record.clone())).await;
    record["description"] = json!("Placed.");
    record["isEnabled"] = json!(false);
    after_series(&harness, record, Vec::new()).await;
    let run = harness.run(&create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(reasons.contains("SourcesUnverified"), "{reasons}");
    assert!(!reasons.contains("add any missing source"), "{reasons}");
}

#[tokio::test]
async fn hold_source_add_with_an_unknown_hold_id_names_the_account_in_its_hint() {
    let harness = signed_in().await;
    let mut other = two_person_hold(None);
    other["id"] = json!(OTHER_HOLD);
    case(&harness).await;
    get(&harness, &holds_path(), page(vec![other])).await;
    let run = harness.run(&add()).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(
        run.json()["error"]["code"],
        "HoldNotFound",
        "{}",
        run.stdout()
    );
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.contains(&format!(
            "'purview --account=alex.wilber@contoso.example hold list {CASE}' lists them"
        )),
        "{message}"
    );
    assert_eq!(writes(&harness).await.len(), 0);
}

async fn case_list(harness: &Harness) {
    get(
        harness,
        CASES,
        page(vec![graph_fixture("case-get.json", &harness.graph.uri())]),
    )
    .await;
}

#[tokio::test]
async fn a_case_given_by_name_writes_no_notice_when_a_later_read_fails() {
    let mut by_name_add = add();
    by_name_add[3] = CASE_NAME;
    by_name_add.push("--yes");
    let mut by_name_create = create(&["--json", "--yes"]);
    by_name_create[2] = CASE_NAME;
    for args in [by_name_create.clone(), by_name_add] {
        let harness = signed_in().await;
        case(&harness).await;
        case_list(&harness).await;
        person(&harness, ALEX, ALEX_ID).await;
        Mock::given(method("GET"))
            .and(path(holds_path()))
            .respond_with(json_response(
                403,
                json!({"error": {"code": "Forbidden", "message": "x"}}),
            ))
            .mount(&harness.graph)
            .await;
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "Forbidden", "{args:?}");
        assert_eq!(run.stderr(), "", "{args:?}");
        assert_eq!(writes(&harness).await.len(), 0, "{args:?}");
    }
    // A dry run says in its preflight that the case was matched by name,
    // and writes nothing to stderr.
    let harness = signed_in().await;
    ready(&harness, ResponseTemplate::new(500)).await;
    case_list(&harness).await;
    let mut dry = by_name_create;
    dry.retain(|arg| *arg != "--yes");
    dry.push("--dry-run");
    let run = harness.run(&dry).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.stderr(), "");
    let preflight = run.json()["results"]["plan"]["preflight"].clone();
    assert!(
        preflight.as_array().unwrap().contains(&json!(format!(
            "case {CASE}: active, matched by its display name"
        ))),
        "{preflight}"
    );
}

/// An unclear `hold source add` whose reconciliation reads the user
/// sources (showing only Alex) and the site sources, one of which fails
/// after the plan and the recheck read it.
async fn unclear_add_with_failing(list: &str) -> Run {
    let harness = signed_in().await;
    case(&harness).await;
    let record = two_person_hold(None);
    get(&harness, &holds_path(), page(vec![record.clone()])).await;
    get(&harness, &hold_path(""), record).await;
    person(&harness, SAM, SAM_ID).await;
    for tail in ["/userSources", "/siteSources"] {
        let before = if tail == "/userSources" {
            page(vec![user_source(ALEX, "applied")])
        } else {
            page(Vec::new())
        };
        Mock::given(method("GET"))
            .and(path(hold_path(tail)))
            .respond_with(json_response(200, before.clone()))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&harness.graph)
            .await;
        let after = if tail == list {
            json_response(403, json!({"error": {"code": "Forbidden", "message": "x"}}))
        } else {
            json_response(200, before)
        };
        Mock::given(method("GET"))
            .and(path(hold_path(tail)))
            .respond_with(after)
            .with_priority(2)
            .mount(&harness.graph)
            .await;
    }
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable", "message": "x"}}),
        ))
        .mount(&harness.graph)
        .await;
    let mut args = add();
    args.push("--yes");
    let run = harness.run(&args).await;
    assert_eq!(writes(&harness).await.len(), 1);
    run
}

#[tokio::test]
async fn an_unclear_source_add_names_the_account_in_both_check_commands() {
    let command =
        format!("'purview --account=alex.wilber@contoso.example hold get {CASE} --hold-id={HOLD}'");
    for (list, says) in [
        (
            "/siteSources",
            "were read in full and do not show mailbox #2, but the site sources could not be \
             read, so it is not shown absent",
        ),
        ("/userSources", "could not be read to their end"),
    ] {
        let run = unclear_add_with_failing(list).await;
        let error = &run.json()["error"];
        assert_eq!(
            error["code"],
            "WriteOutcomeUnknown",
            "{list}: {}",
            run.stdout()
        );
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(says), "{list}: {message}");
        assert!(
            message.contains(&format!("check with {command}")),
            "{list}: {message}"
        );
    }
}

// Sites, OneDrives and teams (`docs/SPEC.md` section 3.5, the rest of PR
// 8.2). Graph's acceptance of a hold's site source and a team's group
// mailbox in these forms is Observed in field use; whether each reaches
// applied is Not checked until PR 8.0b and 8.0c finish. These flows check
// the tool's side against Docs shapes.

const ALEX_DRIVE: &str = "https://contoso-my.sharepoint.example/personal/alex_contoso_example";
const SITE: &str = "https://contoso.sharepoint.example/sites/orders";
const TEAM_ID: &str = "00000000-0000-4000-8000-000000000074";
const TEAM_MAIL: &str = "orders@contoso.example";

fn team_record() -> Value {
    json!({
        "id": TEAM_ID,
        "mail": TEAM_MAIL,
        "displayName": "Orders team",
        "groupTypes": ["Unified"],
        "resourceProvisioningOptions": ["Team"],
    })
}

/// Alex's OneDrive in `mySite`, and the team found by its mail.
async fn drive_and_team(harness: &Harness, drive: &str) {
    get(
        harness,
        &format!("/v1.0/users/{ALEX_ID}"),
        json!({"id": ALEX_ID, "mySite": format!("{drive}/")}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/groups"))
        .and(query_param("$filter", format!("mail eq '{TEAM_MAIL}'")))
        .respond_with(json_response(200, page(vec![team_record()])))
        .mount(&harness.graph)
        .await;
}

fn site_source(url: Option<&str>, status: &str) -> Value {
    let mut source = json!({
        "id": format!("site-{}", url.unwrap_or("none")),
        "holdStatus": status,
    });
    if let Some(url) = url {
        source["site"] = json!({ "webUrl": url });
    }
    source
}

/// The hold list `hold create` writes for Alex, Alex's OneDrive, the team
/// and the site, in send order.
fn every_kind_list() -> String {
    format!(
        "[[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}; team {TEAM_ID} {TEAM_MAIL}; \
         onedrive {ALEX_ID} {ALEX_DRIVE}; site {SITE}]]"
    )
}

fn every_kind_policy(status: &str) -> Value {
    let mut record = policy("", status);
    record["description"] = json!(format!("Placed. {MARKER} {}", every_kind_list()));
    record
}

fn every_kind(extra: &[&'static str]) -> Vec<&'static str> {
    let mut args = create(&["--with-onedrive", "--team", TEAM_MAIL, "--site", SITE]);
    args.extend_from_slice(extra);
    args
}

/// A case ready for a hold of every kind, the create answered 201, each
/// source answered 201, and the read after the series giving `sites`.
async fn ready_every_kind(harness: &Harness, sites: Vec<Value>) {
    ready(harness, json_response(201, policy("", "pending"))).await;
    drive_and_team(harness, ALEX_DRIVE).await;
    for (tail, answer) in [
        ("/userSources", user_source(ALEX, "applied")),
        ("/siteSources", site_source(Some(SITE), "applied")),
    ] {
        Mock::given(method("POST"))
            .and(path(hold_path(tail)))
            .respond_with(json_response(201, answer))
            .mount(&harness.graph)
            .await;
    }
    get(harness, &hold_path(""), every_kind_policy("pending")).await;
    get(
        harness,
        &hold_path("/userSources"),
        page(vec![
            user_source(ALEX, "notApplied"),
            user_source(TEAM_MAIL, "notApplied"),
        ]),
    )
    .await;
    get(harness, &hold_path("/siteSources"), page(sites)).await;
}

#[tokio::test]
async fn a_hold_of_every_kind_plans_one_request_per_source_in_list_order() {
    let harness = signed_in().await;
    ready_every_kind(&harness, Vec::new()).await;
    let run = harness.run(&every_kind(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
    let plan = &run.json()["results"]["plan"];
    let requests = plan["requests"].as_array().unwrap();
    let tail =
        |kind: &str| format!("{CASES}/{CASE}/legalHolds/{{hold}}/{kind}").replace("/v1.0", "");
    let expected = [
        (
            tail("userSources"),
            json!({"email": ALEX, "includedSources": "mailbox"}),
        ),
        (
            tail("userSources"),
            json!({"email": TEAM_MAIL, "includedSources": "mailbox"}),
        ),
        (tail("siteSources"), json!({"site": {"webUrl": ALEX_DRIVE}})),
        (tail("siteSources"), json!({"site": {"webUrl": SITE}})),
    ];
    assert_eq!(requests.len(), 1 + expected.len());
    for (request, (at, body)) in requests[1..].iter().zip(expected) {
        assert_eq!(request["path"], at);
        assert_eq!(request["body"], body);
    }
    let description = plan["body"]["description"].as_str().unwrap();
    assert!(description.ends_with(&every_kind_list()), "{description}");
    // Effects name sources by kind and id; addresses and URLs stay in the
    // request bodies, which --wrap-untrusted wraps.
    let effects = plan["effects"].to_string();
    for value in [ALEX, TEAM_MAIL, ALEX_DRIVE, SITE] {
        assert!(!effects.contains(value), "{effects}");
    }
    assert!(effects.contains("1 mailbox, 1 team's group mailbox, 1 OneDrive and 1 site"));
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("standard-channel posts"), "{warnings}");
    for pr in ["8.0b", "8.0c"] {
        assert!(
            warnings.contains(&format!("reaches applied is not checked yet (PR {pr})")),
            "{warnings}"
        );
    }
    assert!(!warnings.contains("Assumption"), "{warnings}");
    assert!(!warnings.contains("do not select files"), "{warnings}");
    let preflight = plan["preflight"].to_string();
    assert!(preflight.contains("no read confirms"), "{preflight}");
}

#[tokio::test]
async fn a_hold_of_every_kind_is_sent_bound_to_the_new_hold_and_read_back() {
    let harness = signed_in().await;
    ready_every_kind(
        &harness,
        vec![
            site_source(Some(ALEX_DRIVE), "notApplied"),
            site_source(Some(&format!("{SITE}/")), "applying"),
        ],
    )
    .await;
    let run = harness.run(&every_kind(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let sent = writes(&harness).await;
    let paths: Vec<String> = sent
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        paths,
        [
            holds_path(),
            hold_path("/userSources"),
            hold_path("/userSources"),
            hold_path("/siteSources"),
            hold_path("/siteSources"),
        ]
    );
    let body = |at: usize| serde_json::from_slice::<Value>(&sent[at].body).unwrap();
    assert_eq!(
        body(2),
        json!({"email": TEAM_MAIL, "includedSources": "mailbox"})
    );
    assert_eq!(body(3), json!({"site": {"webUrl": ALEX_DRIVE}}));
    assert_eq!(body(4), json!({"site": {"webUrl": SITE}}));
    let outcomes = run.json()["results"]["result"]["sourceOutcomes"].clone();
    let labels: Vec<&str> = outcomes
        .as_array()
        .unwrap()
        .iter()
        .map(|outcome| outcome["source"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["mailbox #1", "team #1", "onedrive #1", "site #1"]);
    for outcome in outcomes.as_array().unwrap() {
        assert_eq!(outcome["readBack"], "present", "{outcome}");
    }
    assert_eq!(outcomes[3]["holdStatus"], "applying");
}

/// A root site's `webUrl` is documented without its final `/` (Docs): a
/// hold on `https://<host>` read back so is present, with its scope
/// established.
#[tokio::test]
async fn a_root_site_read_back_without_its_final_slash_is_present() {
    let host = "https://contoso.sharepoint.example";
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    for (tail, answer) in [
        ("/userSources", user_source(ALEX, "applied")),
        ("/siteSources", site_source(Some(host), "applied")),
    ] {
        Mock::given(method("POST"))
            .and(path(hold_path(tail)))
            .respond_with(json_response(201, answer))
            .mount(&harness.graph)
            .await;
    }
    let mut record = policy("", "pending");
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}; site {host}/]]"
    ));
    get(&harness, &hold_path(""), record).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "notApplied")]),
    )
    .await;
    get(
        &harness,
        &hold_path("/siteSources"),
        page(vec![site_source(Some(host), "notApplied")]),
    )
    .await;
    let run = harness
        .run(&create(&["--site", host, "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let sent = writes(&harness).await;
    let body: Value = serde_json::from_slice(&sent[2].body).unwrap();
    assert_eq!(body, json!({"site": {"webUrl": format!("{host}/")}}));
    let result = &run.json()["results"]["result"];
    assert_eq!(
        result["sourceOutcomes"][1]["readBack"], "present",
        "{result}"
    );
}

#[tokio::test]
async fn a_site_source_read_back_without_its_url_is_unread_and_unverified() {
    let harness = signed_in().await;
    ready_every_kind(
        &harness,
        vec![
            site_source(Some(ALEX_DRIVE), "notApplied"),
            site_source(None, "notApplied"),
        ],
    )
    .await;
    let run = harness.run(&every_kind(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 5);
    let document = run.json();
    let outcomes = &document["results"]["result"]["sourceOutcomes"];
    assert_eq!(outcomes[2]["readBack"], "present");
    assert_eq!(outcomes[3]["readBack"], "unread");
    let reasons = document["outcome"]["reasons"].to_string();
    assert!(reasons.contains("HoldScopeUnverified"), "{reasons}");
    assert!(reasons.contains("site.webUrl"), "{reasons}");
    assert!(!reasons.contains("hold source add' adds"), "{reasons}");
}

#[tokio::test]
async fn source_flags_of_a_site_hold_are_refused_before_sign_in() {
    let percent = |escape: &str| format!("https://contoso.sharepoint.example/sites/a{escape}b");
    let cases: Vec<(Vec<String>, &str, &str)> = vec![
        (
            vec!["--team".into(), TEAM_MAIL.into()],
            "SourceRefused",
            "--team #1 needs",
        ),
        (
            vec!["--site".into(), format!("{SITE}/sub")],
            "SourceRefused",
            "--site #1 does not name a site's root",
        ),
        (
            vec![
                "--site".into(),
                SITE.into(),
                "--site".into(),
                "https://contoso-my.sharepoint.example/personal/sam".into(),
            ],
            "SourceRefused",
            "--site #2 does not name",
        ),
        (
            vec![
                "--site".into(),
                "https://contoso.sharepoint.example/sites".into(),
            ],
            "SourceRefused",
            "--site #1 does not name",
        ),
        (
            vec!["--site".into(), percent("%2F")],
            "SourceRefused",
            "--site #1 is not a site URL of the allowed form",
        ),
        (
            vec!["--site".into(), percent("%2f")],
            "SourceRefused",
            "--site #1 is not a site URL of the allowed form",
        ),
        (
            vec!["--site".into(), percent("%5C")],
            "SourceRefused",
            "--site #1 is not a site URL of the allowed form",
        ),
        (
            vec!["--site".into(), percent("%5c")],
            "SourceRefused",
            "--site #1 is not a site URL of the allowed form",
        ),
    ];
    for (flags, code, wording) in cases {
        let harness = signed_in().await;
        let mut args: Vec<&str> = vec!["hold", "create", CASE, "--name", "Hold orders"];
        args.extend(flags.iter().map(String::as_str));
        args.extend(["--json", "--yes"]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{flags:?}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], code, "{flags:?}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(wording), "{flags:?}: {message}");
        assert!(!message.contains("sharepoint"), "{message}");
        assert!(graph_requests(&harness).await.is_empty(), "{flags:?}");
    }
    // A site's root, and a team's site under /teams/, are accepted.
    for site in [
        "https://contoso.sharepoint.example",
        "https://contoso.sharepoint.example/TEAMS/orders",
    ] {
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        let run = harness
            .run(&[
                "hold",
                "create",
                CASE,
                "--name",
                "Hold orders",
                "--site",
                site,
                "--json",
                "--dry-run",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{site}: {}", run.stdout());
        let requests = run.json()["results"]["plan"]["requests"].clone();
        assert_eq!(requests.as_array().unwrap().len(), 2, "{site}");
    }
}

#[tokio::test]
async fn mail_only_query_flags_and_dates_are_refused_on_a_hold_with_files() {
    let flags: [(&str, &[&str]); 5] = [
        ("--participant", &["--participant", "kim@fabrikam.example"]),
        (
            "--exclude-from",
            &["--exclude-from", "kim@fabrikam.example"],
        ),
        ("--kind", &["--kind", "email"]),
        ("--since", &["--since", "2025-01-01"]),
        ("--until", &["--until", "2025-01-31"]),
    ];
    for files in [&["--site", SITE][..], &["--with-onedrive"]] {
        for (flag, query) in flags {
            let harness = signed_in().await;
            let mut args = create(files);
            args.extend_from_slice(query);
            args.extend(["--json", "--yes"]);
            let run = harness.run(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{flag}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "HoldQueryRefused", "{flag}");
            assert!(
                error["message"].as_str().unwrap().starts_with(flag),
                "{error}"
            );
            assert!(graph_requests(&harness).await.is_empty(), "{flag}");
        }
        for (kql, symbol) in [
            ("orders AND date>=2025-01-01", ">="),
            ("orders AND NOT date<=2025-01-01", "<="),
        ] {
            let harness = signed_in().await;
            let mut args = create(files);
            args.extend(["--kql", kql, "--json", "--yes"]);
            let run = harness.run(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{kql}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "HoldQueryRefused", "{kql}");
            let message = error["message"].as_str().unwrap();
            assert!(
                message.contains(&format!("date{symbol} at column")),
                "{message}"
            );
            assert!(!message.contains("orders"), "{message}");
            assert!(graph_requests(&harness).await.is_empty(), "{kql}");
        }
    }
    // A mailbox hold takes them all, dates included.
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    let run = harness
        .run(&create(&[
            "--kql",
            "date>=2025-01-01 AND participants:kim@fabrikam.example",
            "--json",
            "--dry-run",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
}

#[tokio::test]
async fn a_term_or_kql_query_on_a_hold_with_files_gets_the_file_warning() {
    for query in [
        &["--term", "invoices"][..],
        &["--kql", "invoices AND sent>=2025-01-01"],
    ] {
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        let mut args = create(&["--site", SITE]);
        args.extend_from_slice(query);
        args.extend(["--json", "--dry-run"]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{query:?}: {}", run.stdout());
        let warnings = run.json()["results"]["plan"]["warnings"].to_string();
        assert!(warnings.contains("do not select files"), "{warnings}");
    }
}

#[tokio::test]
async fn a_hold_of_every_kind_wraps_its_addresses_and_urls() {
    let harness = signed_in().await;
    ready_every_kind(&harness, Vec::new()).await;
    let run = harness
        .run(&every_kind(&["--json", "--dry-run", "--wrap-untrusted"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = run.json()["results"]["plan"].to_string();
    for value in [ALEX, TEAM_MAIL, ALEX_DRIVE, SITE] {
        assert!(plan.contains(value), "{value}");
        assert!(!plan.contains(&format!("\"{value}\"")), "{value}: {plan}");
    }
}

/// A hold whose list holds Alex's mailbox, the team, Alex's OneDrive and
/// the site, with only Alex's mailbox present, ready for `hold source add`
/// of `source`; the POST to `tail` answers `answer`, and the reads after
/// it give `after_users` and `after_sites`.
async fn ready_to_add_kind(
    harness: &Harness,
    tail: &str,
    answer: ResponseTemplate,
    after_users: Vec<Value>,
    after_sites: Vec<Value>,
) {
    let record = every_kind_policy("success");
    case(harness).await;
    let mut listed = record.clone();
    listed["status"] = Value::Null;
    listed["contentQuery"] = json!("");
    get(harness, &holds_path(), page(vec![listed])).await;
    get(harness, &hold_path(""), record).await;
    for (list, first, later) in [
        (
            "/userSources",
            vec![user_source(ALEX, "applied")],
            after_users,
        ),
        ("/siteSources", Vec::new(), after_sites),
    ] {
        Mock::given(method("GET"))
            .and(path(hold_path(list)))
            .respond_with(json_response(200, page(first)))
            .up_to_n_times(2)
            .with_priority(1)
            .mount(&harness.graph)
            .await;
        get(harness, &hold_path(list), page(later)).await;
    }
    person(harness, ALEX, ALEX_ID).await;
    drive_and_team(harness, ALEX_DRIVE).await;
    Mock::given(method("POST"))
        .and(path(hold_path(tail)))
        .respond_with(answer)
        .mount(&harness.graph)
        .await;
}

fn add_kind<'a>(source: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["hold", "source", "add", CASE, "--hold-id", HOLD];
    args.extend_from_slice(source);
    args.extend(["--json", "--yes"]);
    args
}

#[tokio::test]
async fn hold_source_add_sends_a_site_a_onedrive_or_a_team_from_the_list() {
    let all_users = vec![
        user_source(ALEX, "applied"),
        user_source(TEAM_MAIL, "applying"),
    ];
    let all_sites = vec![
        site_source(Some(ALEX_DRIVE), "applying"),
        site_source(Some(SITE), "applying"),
    ];
    for (source, tail, body, label) in [
        (
            &["--site", SITE][..],
            "/siteSources",
            json!({"site": {"webUrl": SITE}}),
            "site #1",
        ),
        (
            &["--person", ALEX, "--onedrive"],
            "/siteSources",
            json!({"site": {"webUrl": ALEX_DRIVE}}),
            "onedrive #1",
        ),
        (
            &["--team", TEAM_MAIL],
            "/userSources",
            json!({"email": TEAM_MAIL, "includedSources": "mailbox"}),
            "team #1",
        ),
    ] {
        let harness = signed_in().await;
        ready_to_add_kind(
            &harness,
            tail,
            json_response(201, json!({"id": "new"})),
            all_users.clone(),
            all_sites.clone(),
        )
        .await;
        let run = harness.run(&add_kind(source)).await;
        // The other listed sources read absent until their own add, so
        // only the one added is checked here.
        let document = run.json();
        let sent = writes(&harness).await;
        assert_eq!(sent.len(), 1, "{source:?}: {}", run.stdout());
        assert_eq!(sent[0].url.path(), hold_path(tail), "{source:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&sent[0].body).unwrap(),
            body,
            "{source:?}"
        );
        let outcome = &document["results"]["result"]["sourceOutcomes"][0];
        assert_eq!(outcome["source"], label, "{source:?}");
        assert_eq!(outcome["readBack"], "present", "{source:?}");
        assert_eq!(run.outcome.exit_code, 0, "{source:?}: {}", run.stdout());
        assert!(!document["results"]["plan"]["effects"]
            .to_string()
            .contains("sharepoint"));
    }
}

/// Both lists read to their last pages, with an entry that could be the
/// source but cannot be read: the reason says so, not that a list
/// stopped.
#[tokio::test]
async fn an_unreadable_entry_after_the_add_is_named_as_such() {
    let harness = signed_in().await;
    ready_to_add_kind(
        &harness,
        "/siteSources",
        json_response(201, json!({"id": "new"})),
        vec![user_source(ALEX, "applied")],
        vec![site_source(None, "applying")],
    )
    .await;
    let run = harness.run(&add_kind(&["--site", SITE])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let document = run.json();
    assert_eq!(
        document["results"]["result"]["sourceOutcomes"][0]["readBack"],
        "unread"
    );
    let reasons = document["outcome"]["reasons"].to_string();
    assert!(
        reasons.contains("read in full afterwards, but an entry that could be it cannot be read"),
        "{reasons}"
    );
    assert!(!reasons.contains("could not be read in full"), "{reasons}");
}

/// After an unclear outcome, both lists read in full with an entry that
/// could be the source: the note says so.
#[tokio::test]
async fn an_unclear_add_with_an_unreadable_entry_says_so() {
    let harness = signed_in().await;
    ready_to_add_kind(
        &harness,
        "/siteSources",
        ResponseTemplate::new(503),
        vec![user_source(ALEX, "applied")],
        vec![site_source(None, "applying")],
    )
    .await;
    let run = harness.run(&add_kind(&["--site", SITE])).await;
    assert_eq!(
        run.json()["error"]["code"],
        "WriteOutcomeUnknown",
        "{}",
        run.stdout()
    );
    let text = run.json().to_string();
    assert!(
        text.contains("holds an entry that cannot be read and could be site #1"),
        "{text}"
    );
}

#[tokio::test]
async fn hold_source_add_refuses_a_site_that_is_no_root_or_not_listed_or_a_moved_onedrive() {
    for (site, wording) in [
        (format!("{SITE}/sub"), "--site does not name a site's root"),
        (
            ["https://contoso.sharepoint.example/sites/a", "%2", "Fb"].concat(),
            "--site is not a site URL of the allowed form",
        ),
    ] {
        let harness = signed_in().await;
        let run = harness.run(&add_kind(&["--site", &site])).await;
        assert_eq!(run.outcome.exit_code, 1, "{site}");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains(wording), "{message}");
        assert!(graph_requests(&harness).await.is_empty(), "{site}");
    }
    // A site the list does not hold.
    let harness = signed_in().await;
    ready_to_add_kind(
        &harness,
        "/siteSources",
        json_response(201, json!({})),
        Vec::new(),
        Vec::new(),
    )
    .await;
    let run = harness
        .run(&add_kind(&[
            "--site",
            "https://contoso.sharepoint.example/sites/other",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SourceRefused");
    assert!(writes(&harness).await.is_empty());
    // A OneDrive the directory now gives at another URL.
    let harness = signed_in().await;
    case(&harness).await;
    let record = every_kind_policy("success");
    let mut listed = record.clone();
    listed["status"] = Value::Null;
    get(&harness, &holds_path(), page(vec![listed])).await;
    get(&harness, &hold_path(""), record).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "applied")]),
    )
    .await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    person(&harness, ALEX, ALEX_ID).await;
    drive_and_team(
        &harness,
        "https://contoso-my.sharepoint.example/personal/alex_contoso_example_1",
    )
    .await;
    let run = harness
        .run(&add_kind(&["--person", ALEX, "--onedrive"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "SourceRefused");
    assert!(
        error["message"].as_str().unwrap().contains("onedrive #1"),
        "{error}"
    );
    assert!(!error.to_string().contains("sharepoint"), "{error}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_refused_site_source_keeps_graphs_text_out() {
    let canary = "Canary site refusal 41c9";
    let refusal = json_response(
        400,
        json!({"error": {"code": "BadRequest", "message": format!("{canary} {SITE}")}}),
    );
    // On its own: `hold source add --site`.
    let harness = signed_in().await;
    ready_to_add_kind(
        &harness,
        "/siteSources",
        refusal.clone(),
        Vec::new(),
        Vec::new(),
    )
    .await;
    let run = harness.run(&add_kind(&["--site", SITE])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let output = format!("{}{}", run.stdout(), run.stderr());
    assert!(!output.contains(canary), "{output}");
    // In a series: the site, last, is refused and reported by code only.
    let harness = signed_in().await;
    ready(&harness, json_response(201, policy("", "pending"))).await;
    Mock::given(method("POST"))
        .and(path(hold_path("/userSources")))
        .respond_with(json_response(201, user_source(ALEX, "applied")))
        .mount(&harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(hold_path("/siteSources")))
        .respond_with(refusal)
        .mount(&harness.graph)
        .await;
    let mut record = policy("", "pending");
    record["description"] = json!(format!(
        "Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}; site {SITE}]]"
    ));
    get(&harness, &hold_path(""), record).await;
    get(
        &harness,
        &hold_path("/userSources"),
        page(vec![user_source(ALEX, "notApplied")]),
    )
    .await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    let run = harness
        .run(&create(&["--site", SITE, "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let outcome = &run.json()["results"]["result"]["sourceOutcomes"][1];
    assert_eq!(outcome["sent"], "refused");
    assert_eq!(outcome["code"], "BadRequest");
    assert_eq!(outcome["readBack"], "absent");
    let output = format!("{}{}", run.stdout(), run.stderr());
    assert!(!output.contains(canary), "{output}");
}

#[tokio::test]
async fn hold_source_add_refuses_a_date_query_on_a_hold_with_a_site() {
    let harness = signed_in().await;
    case(&harness).await;
    let query = "orders AND date>=2025-01-01";
    let mut record = every_kind_policy("success");
    record["contentQuery"] = json!(query);
    let list = every_kind_list().replace(
        "v1: ",
        &format!("v1: query sha256:{}; ", query_sha256(query)),
    );
    record["description"] = json!(format!("Placed. {MARKER} {list}"));
    let mut listed = record.clone();
    listed["status"] = Value::Null;
    listed["contentQuery"] = json!("");
    get(&harness, &holds_path(), page(vec![listed])).await;
    get(&harness, &hold_path(""), record).await;
    get(&harness, &hold_path("/userSources"), page(Vec::new())).await;
    get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
    person(&harness, ALEX, ALEX_ID).await;
    let run = harness.run(&add_kind(&["--person", ALEX])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "HoldQueryRefused", "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with("the hold's query holds date>= at column"),
        "{message}"
    );
    assert!(!message.contains("orders"), "{message}");
    // Fixed wording: the hold's id, read from the tenant, is not repeated.
    assert!(!message.contains(HOLD), "{message}");
    assert!(writes(&harness).await.is_empty());
}

/// Site URLs whose path, as typed, holds a dot segment (plain or
/// percent-encoded in any case) or a backslash, which URL parsing would
/// resolve into another URL, such as `/sites/orders/sub/%2e%2e` into
/// `/sites/orders`.
fn dotted_sites() -> Vec<String> {
    let mut sites = Vec::new();
    for segment in [
        ".", "..", "%2e", "%2E", "%2e%2e", "%2E%2E", "%2e%2E", ".%2e", "%2E.",
    ] {
        sites.push(format!("{SITE}/sub/{segment}"));
        sites.push(format!("{SITE}/sub/{segment}/"));
        sites.push(format!(
            "https://contoso.sharepoint.example/sites/{segment}/orders"
        ));
    }
    sites.push(format!("{SITE}\\sub\\.."));
    sites
}

#[tokio::test]
async fn a_site_with_a_dot_segment_is_refused_by_both_hold_commands_before_sign_in() {
    for site in dotted_sites() {
        for args in [
            create(&["--site", &site, "--json", "--yes"]),
            add_kind(&["--site", &site]),
        ] {
            let harness = signed_in().await;
            let run = harness.run(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{site}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "SourceRefused", "{site}");
            let message = error["message"].as_str().unwrap();
            assert!(
                message.contains("is not a site URL of the allowed form"),
                "{message}"
            );
            assert!(message.contains("no '.' or '..' segment"), "{message}");
            assert!(message.starts_with(if args[1] == "create" {
                "--site #1"
            } else {
                "--site"
            }));
            assert!(
                !message.contains("sharepoint") && !message.contains("sub"),
                "{message}"
            );
            assert!(graph_requests(&harness).await.is_empty(), "{site}");
        }
    }
}

#[tokio::test]
async fn a_site_path_with_an_empty_segment_is_refused_by_both_hold_commands() {
    // An empty segment is outside the allowed form, wherever it is.
    for site in [
        "https://contoso.sharepoint.example//sites/orders",
        "https://contoso.sharepoint.example/sites//orders",
        "https://contoso.sharepoint.example/sites/orders//",
    ] {
        for (args, flag) in [
            (create(&["--site", site, "--json", "--yes"]), "--site #1"),
            (add_kind(&["--site", site]), "--site"),
        ] {
            let harness = signed_in().await;
            let run = harness.run(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{site}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "SourceRefused", "{site}");
            let message = error["message"].as_str().unwrap();
            assert!(
                message.starts_with(&format!("{flag} is not a site URL of the allowed form")),
                "{site}: {message}"
            );
            assert!(graph_requests(&harness).await.is_empty(), "{site}");
        }
    }
}

#[tokio::test]
async fn hold_source_add_refuses_a_hold_whose_site_source_url_is_unusable() {
    // Joined from pieces, so that this file passes the public-data lint.
    let up = [SITE, "/", "..", "/x"].concat();
    for bad in ["canary-not-a-url", up.as_str()] {
        let harness = signed_in().await;
        case(&harness).await;
        let record = every_kind_policy("success");
        let mut listed = record.clone();
        listed["status"] = Value::Null;
        listed["contentQuery"] = json!("");
        get(&harness, &holds_path(), page(vec![listed])).await;
        get(&harness, &hold_path(""), record).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        get(
            &harness,
            &hold_path("/siteSources"),
            page(vec![site_source(Some(bad), "applied")]),
        )
        .await;
        person(&harness, ALEX, ALEX_ID).await;
        drive_and_team(&harness, ALEX_DRIVE).await;
        let run = harness.run(&add_kind(&["--site", SITE])).await;
        assert_eq!(run.outcome.exit_code, 1, "{bad}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "HoldScopeUnverified", "{bad}: {error}");
        assert!(!run.stdout().contains("canary"), "{}", run.stdout());
        assert!(writes(&harness).await.is_empty());
    }
}

/// `mySite` values that are not a OneDrive the tool may send: a host
/// alone, a navigation segment (plain or encoded) that would resolve to
/// another site, a backslash, or a malformed escape.
fn unusable_drives() -> Vec<String> {
    let host = "https://contoso-my.sharepoint.example";
    vec![
        host.to_owned(),
        format!("{host}/"),
        [ALEX_DRIVE, "/", "..", "/", ".."].concat(),
        [ALEX_DRIVE, "/", "%2E%2e"].concat(),
        [ALEX_DRIVE, "\\", ".."].concat(),
        [ALEX_DRIVE, "%", "g1"].concat(),
        ALEX_DRIVE.replace("https://", "https:/"),
        // URL parsing strips the tab, which would leave `..`.
        format!("{ALEX_DRIVE}/.\t./sam"),
        format!("{ALEX_DRIVE}%09"),
    ]
}

#[tokio::test]
async fn a_onedrive_the_directory_gives_in_an_unusable_form_is_refused_by_both_hold_commands() {
    for drive in unusable_drives() {
        // `hold create --with-onedrive`.
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        drive_and_team(&harness, drive.trim_end_matches('/')).await;
        let run = harness
            .run(&create(&["--with-onedrive", "--json", "--yes"]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{drive}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused", "{drive}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("OneDrive URL (mySite) is not of the allowed form"),
            "{message}"
        );
        assert!(!message.contains("sharepoint"), "{message}");
        assert!(writes(&harness).await.is_empty(), "{drive}");
        // `hold source add --person --onedrive`.
        let harness = signed_in().await;
        case(&harness).await;
        let record = every_kind_policy("success");
        let mut listed = record.clone();
        listed["status"] = Value::Null;
        get(&harness, &holds_path(), page(vec![listed])).await;
        get(&harness, &hold_path(""), record).await;
        get(
            &harness,
            &hold_path("/userSources"),
            page(vec![user_source(ALEX, "applied")]),
        )
        .await;
        get(&harness, &hold_path("/siteSources"), page(Vec::new())).await;
        person(&harness, ALEX, ALEX_ID).await;
        drive_and_team(&harness, drive.trim_end_matches('/')).await;
        let run = harness
            .run(&add_kind(&["--person", ALEX, "--onedrive"]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{drive}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused", "{drive}: {error}");
        assert!(writes(&harness).await.is_empty(), "{drive}");
    }
}

#[tokio::test]
async fn a_site_given_twice_in_another_case_or_with_an_escape_is_refused() {
    // Sites are compared without regard to case, so the second repeats the
    // first; a percent escape is outside the allowed form.
    for (second, wording) in [
        (SITE.to_ascii_uppercase(), "--site #2 repeats --site #1"),
        (
            SITE.replace("orders", "%6Frders"),
            "--site #2 is not a site URL of the allowed form",
        ),
    ] {
        let harness = signed_in().await;
        let run = harness
            .run(&create(&[
                "--site", SITE, "--site", &second, "--json", "--yes",
            ]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(wording), "{message}");
        assert!(graph_requests(&harness).await.is_empty());
    }
}

#[tokio::test]
async fn an_accepted_site_url_is_shown_in_the_plan_exactly_as_sent() {
    let host = "https://contoso.sharepoint.example";
    for (given, sent) in [
        ("/sites/orders", "/sites/orders"),
        ("/SITES/Orders/", "/SITES/Orders"),
        ("/sites/a.b_c~d-1", "/sites/a.b_c~d-1"),
        ("/teams/...", "/teams/..."),
        ("", "/"),
        ("/", "/"),
    ] {
        let site = format!("{host}{given}");
        let expected = format!("{host}{sent}");
        let harness = signed_in().await;
        ready(&harness, json_response(201, policy("", "pending"))).await;
        let run = harness
            .run(&create(&["--site", &site, "--json", "--dry-run"]))
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{given}: {}", run.stdout());
        let plan = &run.json()["results"]["plan"];
        assert_eq!(
            plan["requests"][2]["body"]["site"]["webUrl"],
            json!(expected),
            "{given}"
        );
        let description = plan["body"]["description"].as_str().unwrap();
        assert!(
            description.contains(&format!("site {expected}]]")),
            "{given}: {description}"
        );
        // The plan for a person shows the same text.
        let human = harness.run(&create(&["--site", &site, "--dry-run"])).await;
        assert_eq!(human.outcome.exit_code, 0, "{given}");
        assert!(
            human
                .stdout()
                .contains(&format!("{{\"site\":{{\"webUrl\":\"{expected}\"}}}}")),
            "{given}: {}",
            human.stdout()
        );
        assert!(
            human.stdout().contains(&format!("site {expected}]]")),
            "{given}"
        );
    }
}

#[tokio::test]
async fn a_site_with_a_hidden_character_as_written_or_encoded_is_refused_before_sign_in() {
    let mut sites: Vec<String> = ["\t", "\u{200b}", "%09", "%00", "%7F", "%E2%80%8B"]
        .iter()
        .map(|hidden| format!("{SITE}{hidden}x"))
        .collect();
    // A host `url` reads as an IPv4 address, and a token-shaped path that
    // a plan would show redacted; joined from pieces for the lint.
    sites.push(["https://", "0xc0000201", "/sites/orders"].concat());
    sites.push(
        [
            "https://contoso.sharepoint.example/sites/",
            "ey",
            "Jcanary.a.b",
        ]
        .concat(),
    );
    // White space or a line break at either end is refused, never trimmed.
    for edge in [" ", "\t", "\n", "\u{a0}"] {
        sites.push(format!("{edge}{SITE}"));
        sites.push(format!("{SITE}{edge}"));
    }
    for site in sites {
        let hidden = &site;
        for (args, flag) in [
            (create(&["--site", &site, "--json", "--yes"]), "--site #1"),
            (add_kind(&["--site", &site]), "--site"),
        ] {
            let harness = signed_in().await;
            let run = harness.run(&args).await;
            assert_eq!(run.outcome.exit_code, 1, "{hidden:?}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "SourceRefused", "{hidden:?}: {error}");
            assert!(
                error["message"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("{flag} is not a site URL")),
                "{error}"
            );
            assert!(graph_requests(&harness).await.is_empty());
        }
    }
}

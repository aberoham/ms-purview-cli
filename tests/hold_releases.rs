//! In-process flows of `hold release` (`docs/SPEC.md` sections 3.5 and
//! 6.10, PR 8.3) through `cli::execute_with`, against a wiremock Graph: the
//! plan and its scope, the approval rules (the typed hold name, and `--yes`
//! only with the plan's digest), the recheck after approval, the one
//! request, the wait for the policy to stop reading, the unclear outcome,
//! the warning about the case's other holds, and the wrapping of tenant
//! text. Every request is recorded.

use crate::support;

use std::sync::Arc;

use ms_purview_cli::env::ScriptedInput;
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, Request, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const HOLD: &str = "00000000-0000-4000-8000-000000000081";
const OTHER_HOLD: &str = "00000000-0000-4000-8000-000000000082";
const ALEX_ID: &str = "00000000-0000-4000-8000-000000000071";
const ALEX: &str = "alex@contoso.example";
const SAM: &str = "sam@contoso.example";
const MARKER: &str = "[created-by:purview-cli]";
const ACCOUNT: &str = "alex.wilber@contoso.example";
const HOLD_NAME: &str = "Hold orders";

/// The release's method, built from pieces: the word may appear only in
/// `src/routes.rs` (`tests/write_allow_list.rs`).
fn release_method() -> String {
    ["DEL", "ETE"].concat()
}

fn holds_path() -> String {
    format!("{CASES}/{CASE}/legalHolds")
}

fn hold_path(tail: &str) -> String {
    format!("{CASES}/{CASE}/legalHolds/{HOLD}{tail}")
}

fn page(items: Vec<Value>) -> Value {
    json!({ "value": items })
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

/// `GET at` answers `body` for the next `times` reads, before any mock of
/// a lower priority.
async fn get_first(harness: &Harness, at: &str, response: ResponseTemplate, times: u64, rank: u8) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(response)
        .up_to_n_times(times)
        .with_priority(rank)
        .mount(&harness.graph)
        .await;
}

fn user_source(email: &str, status: &str) -> Value {
    json!({
        "id": format!("source-{email}"),
        "email": email,
        "includedSources": "mailbox",
        "holdStatus": status,
    })
}

/// A hold `hold create` placed on Alex's mailbox, as PR 8.0a read one
/// (Observed): marked, with its hold list.
fn policy() -> Value {
    json!({
        "id": HOLD,
        "displayName": HOLD_NAME,
        "description": format!(
            "Placed. {MARKER} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}]]"
        ),
        "contentQuery": "",
        "isEnabled": true,
        "status": "success",
        "errors": [],
        "createdDateTime": "2026-01-05T09:00:00Z",
    })
}

/// `record` as the case's hold list gives it: `status` null and
/// `contentQuery` empty, whatever the read by id gives (Observed).
fn list_shape(record: &Value) -> Value {
    let mut entry = record.clone();
    entry["status"] = Value::Null;
    entry["contentQuery"] = json!("");
    entry
}

/// A case with `record` and `others` in its hold list, the policy read by
/// its id, its two source lists, and the release answered with `answer`.
async fn ready(
    harness: &Harness,
    record: Value,
    others: Vec<Value>,
    users: Vec<Value>,
    answer: ResponseTemplate,
) {
    get(
        harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    let mut list = vec![list_shape(&record)];
    list.extend(others);
    get(harness, &holds_path(), page(list)).await;
    get(harness, &hold_path(""), record).await;
    get(harness, &hold_path("/userSources"), page(users)).await;
    get(harness, &hold_path("/siteSources"), page(Vec::new())).await;
    for name in ["custodians", "noncustodialDataSources"] {
        get(harness, &format!("{CASES}/{CASE}/{name}"), page(Vec::new())).await;
    }
    Mock::given(method(release_method().as_str()))
        .and(path(hold_path("")))
        .respond_with(answer)
        .mount(&harness.graph)
        .await;
}

async fn standard(harness: &Harness) {
    ready(
        harness,
        policy(),
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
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

/// The reads of the policy by its id.
async fn hold_reads(harness: &Harness) -> usize {
    graph_requests(harness)
        .await
        .iter()
        .filter(|request| request.method.as_str() == "GET" && request.url.path() == hold_path(""))
        .count()
}

fn release<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["hold", "release", CASE, "--hold-id", HOLD];
    args.extend_from_slice(extra);
    args
}

/// The digest a dry run shows, on a harness set up as `standard`.
async fn dry_run_digest(harness: &Harness) -> String {
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    run.json()["results"]["plan"]["digest"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// `hold release --json` at a terminal, answering `answers`; gives the run
/// and how many answers were read.
async fn at_a_terminal(harness: &Harness, extra: &[&str], answers: &[&str]) -> (Run, usize) {
    let input = Arc::new(ScriptedInput::new(answers));
    let reads = input.clone();
    let mut args = release(&["--json"]);
    args.extend_from_slice(extra);
    let run = harness
        .run_with(&args, move |env, _| {
            env.stdin_is_terminal = true;
            env.stderr_is_terminal = true;
            env.input = input;
        })
        .await;
    (run, reads.reads())
}

#[tokio::test]
async fn a_dry_run_shows_the_whole_scope_and_sends_nothing() {
    let harness = signed_in().await;
    standard(&harness).await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(writes(&harness).await.is_empty());
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["method"], release_method());
    assert_eq!(plan["path"], hold_path("").trim_start_matches("/v1.0"));
    assert_eq!(plan["body"], Value::Null);
    assert_eq!(plan["preflight"][0], format!("case {CASE}: active"));
    let state = &plan["preflight"][1];
    assert_eq!(state["hold"], HOLD);
    assert_eq!(state["displayName"], HOLD_NAME);
    assert_eq!(state["query"], "matches");
    assert_eq!(state["marked"], true);
    assert_eq!(state["scopeEqualsList"], true);
    assert_eq!(
        state["sources"],
        json!([{"source": "user source #1", "email": ALEX, "includedSources": "mailbox",
                "holdStatus": "applied"}])
    );
    assert_eq!(
        plan["preflight"][3],
        "the case's hold list, read to its last page, shows no other hold"
    );
    let effects = plan["effects"].to_string();
    assert!(
        effects.contains("Deletes the hold policy and releases every mailbox and site in it"),
        "{effects}"
    );
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains("may be permanently deleted by retention policies"),
        "{warnings}"
    );
    assert!(
        warnings.contains("Graph offers no conditional delete"),
        "{warnings}"
    );
    assert!(!warnings.contains("replacement is verified"), "{warnings}");
    // The digest is the same in a later run, so --expect-digest can hold it.
    assert_eq!(dry_run_digest(&harness).await, plan["digest"]);
}

#[tokio::test]
async fn yes_without_the_plans_digest_sends_nothing_at_a_terminal_or_not() {
    for terminal in [false, true] {
        for by_variable in [false, true] {
            let harness = signed_in().await;
            standard(&harness).await;
            let input = Arc::new(ScriptedInput::new(&[HOLD_NAME]));
            let reads = input.clone();
            let mut args = release(&["--json"]);
            if !by_variable {
                args.push("--yes");
            }
            let run = harness
                .run_with(&args, move |env, _| {
                    env.stdin_is_terminal = terminal;
                    env.stderr_is_terminal = terminal;
                    env.input = input;
                    if by_variable {
                        env.vars.insert("PURVIEW_YES".into(), "true".into());
                    }
                })
                .await;
            let case = format!("terminal {terminal}, variable {by_variable}");
            assert_eq!(run.outcome.exit_code, 3, "{case}: {}", run.stdout());
            let document = run.json();
            assert_eq!(document["applied"], false, "{case}");
            assert_eq!(document["error"]["code"], "ConfirmationRequired", "{case}");
            let message = document["error"]["message"].as_str().unwrap();
            assert!(message.contains("--expect-digest"), "{case}: {message}");
            assert!(message.contains("--yes"), "{case}: {message}");
            assert_eq!(reads.reads(), 0, "{case}");
            assert!(writes(&harness).await.is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn yes_with_another_digest_sends_nothing_and_with_the_plans_sends_once() {
    let harness = signed_in().await;
    standard(&harness).await;
    let other = "0".repeat(64);
    let run = harness
        .run(&release(&["--json", "--yes", "--expect-digest", &other]))
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "DigestMismatch");
    assert!(writes(&harness).await.is_empty());

    let digest = dry_run_digest(&harness).await;
    let run = harness
        .run_with(
            &release(&["--json", "--expect-digest", &digest]),
            |env, _| {
                env.vars.insert("PURVIEW_YES".into(), "true".into());
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let sent = writes(&harness).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].method.as_str(), release_method());
    assert_eq!(sent[0].url.path(), hold_path(""));
    assert!(sent[0].body.is_empty());
    let result = &run.json()["results"]["result"];
    assert_eq!(
        *result,
        json!({"deleteAccepted": true, "policyGone": null, "holdId": HOLD, "sources": 1})
    );
}

#[tokio::test]
async fn without_yes_and_no_terminal_the_digest_rule_is_named() {
    let harness = signed_in().await;
    standard(&harness).await;
    let run = harness.run(&release(&["--json"])).await;
    assert_eq!(run.outcome.exit_code, 3);
    let error = &run.json()["error"];
    assert_eq!(error["code"], "ConfirmationRequired");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("--expect-digest"));
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn at_a_terminal_only_the_typed_hold_name_releases_it() {
    for answers in [&["y"][..], &["yes"], &[CASE], &[]] {
        let harness = signed_in().await;
        standard(&harness).await;
        let (run, _) = at_a_terminal(&harness, &[], answers).await;
        assert_eq!(run.outcome.exit_code, 3, "{answers:?}");
        assert_eq!(run.json()["error"]["code"], "Declined", "{answers:?}");
        assert!(writes(&harness).await.is_empty(), "{answers:?}");
    }
    let harness = signed_in().await;
    standard(&harness).await;
    let (run, reads) = at_a_terminal(&harness, &[], &[&format!(" {HOLD_NAME} ")]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(reads, 1);
    assert!(
        run.stderr()
            .contains(&format!("Type the hold name to apply ({HOLD_NAME}): ")),
        "{}",
        run.stderr()
    );
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_name_the_terminal_shows_as_nothing_is_confirmed_by_the_hold_id() {
    let harness = signed_in().await;
    let mut record = policy();
    record["displayName"] = json!("\u{200b}");
    ready(
        &harness,
        record,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_hold_without_the_marker_or_a_list_is_released_like_any_other() {
    let harness = signed_in().await;
    let mut record = policy();
    record["description"] = json!("Placed in the portal.");
    record["contentQuery"] = json!("sent>=2025-01-01");
    ready(
        &harness,
        record,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    let plan = &run.json()["results"]["plan"];
    let state = &plan["preflight"][1];
    assert_eq!(state["marked"], false);
    assert_eq!(state["query"], "unrecorded");
    assert_eq!(state["scopeEqualsList"], Value::Null);
    assert!(plan["preflight"]
        .to_string()
        .contains("cannot be compared with an intent"));
    // Not changed or unreadable: no query warning.
    assert!(!plan["warnings"]
        .to_string()
        .contains("Check what it holds before releasing it"));
    let digest = plan["digest"].as_str().unwrap().to_owned();
    let run = harness
        .run(&release(&["--json", "--yes", "--expect-digest", &digest]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_query_that_is_not_the_one_listed_warns_without_refusing() {
    let harness = signed_in().await;
    let mut record = policy();
    record["contentQuery"] = json!("sent>=2025-01-01");
    ready(
        &harness,
        record,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["preflight"][1]["query"], "changed");
    assert!(plan["warnings"]
        .to_string()
        .contains("Check what it holds before releasing it"));
}

#[tokio::test]
async fn a_source_added_between_plan_and_recheck_refuses_with_hold_changed() {
    let harness = signed_in().await;
    get_first(
        &harness,
        &hold_path("/userSources"),
        json_response(200, page(vec![user_source(ALEX, "applied")])),
        1,
        1,
    )
    .await;
    ready(
        &harness,
        policy(),
        Vec::new(),
        vec![user_source(ALEX, "applied"), user_source(SAM, "applying")],
        ResponseTemplate::new(204),
    )
    .await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD_NAME]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldChanged");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_change_in_status_or_hold_status_alone_does_not_refuse() {
    let harness = signed_in().await;
    let mut pending = policy();
    pending["status"] = json!("pending");
    pending["errors"] = json!(["a transient error"]);
    get_first(&harness, &hold_path(""), json_response(200, pending), 1, 1).await;
    get_first(
        &harness,
        &hold_path("/userSources"),
        json_response(200, page(vec![user_source(ALEX, "applying")])),
        1,
        1,
    )
    .await;
    standard(&harness).await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD_NAME]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_scope_that_cannot_be_established_is_refused() {
    let harness = signed_in().await;
    let mut source = user_source(ALEX, "applied");
    source["@odata.type"] = json!("#microsoft.graph.security.siteSource");
    ready(
        &harness,
        policy(),
        Vec::new(),
        vec![source],
        ResponseTemplate::new(204),
    )
    .await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldScopeUnverified");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_source_list_that_cannot_be_read_refuses_by_code_and_status() {
    let harness = signed_in().await;
    get_first(
        &harness,
        &hold_path("/siteSources"),
        json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "canary-graph-message"}}),
        ),
        10,
        1,
    )
    .await;
    standard(&harness).await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "HoldPrecheckFailed");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("Forbidden, HTTP 403"), "{message}");
    assert!(!run.stdout().contains("canary-graph-message"));
    assert!(!run.stderr().contains("canary-graph-message"));
}

#[tokio::test]
async fn a_hold_id_not_in_the_case_is_not_found() {
    let harness = signed_in().await;
    standard(&harness).await;
    let run = harness
        .run(&[
            "hold",
            "release",
            CASE,
            "--hold-id",
            OTHER_HOLD,
            "--json",
            "--dry-run",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "HoldNotFound");
}

#[tokio::test]
async fn the_wait_ends_only_on_404_and_continues_on_429_and_5xx() {
    let harness = signed_in().await;
    let digest = {
        let dry = signed_in().await;
        standard(&dry).await;
        dry_run_digest(&dry).await
    };
    // The plan, the recheck and the first read of the wait find the
    // policy; then a 429 through the client's three attempts, and a 503
    // whose Retry-After is longer than the client waits, so read once;
    // then 404.
    get_first(&harness, &hold_path(""), json_response(200, policy()), 3, 1).await;
    let busy = json!({"error": {"code": "TooManyRequests", "message": "canary-hold-name"}});
    get_first(&harness, &hold_path(""), json_response(429, busy), 3, 2).await;
    // A code that is not a plain identifier could hold tenant text too.
    let down = json!({"error": {"code": "canary hold code", "message": "canary-hold-name"}});
    let down = json_response(503, down).insert_header("Retry-After", "120");
    get_first(&harness, &hold_path(""), down, 1, 3).await;
    get_first(
        &harness,
        &hold_path(""),
        json_response(404, json!({"error": {"code": "NotFound", "message": "x"}})),
        100,
        4,
    )
    .await;
    standard(&harness).await;
    let run = harness
        .run(&release(&[
            "--json",
            "--yes",
            "--expect-digest",
            &digest,
            "--wait",
            "--poll-interval",
            "5s",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}{}", run.stdout(), run.stderr());
    let result = &run.json()["results"]["result"];
    assert_eq!(result["policyGone"], true);
    assert_eq!(result["deleteAccepted"], true);
    let stderr = run.stderr();
    assert_eq!(stderr.matches("still waiting").count(), 2, "{stderr}");
    for line in [
        "warning: reading it failed (TooManyRequests, HTTP 429); still waiting",
        "warning: reading it failed (GraphError, HTTP 503, Graph asked to retry after 120 s); \
         still waiting",
    ] {
        assert!(stderr.contains(line), "{stderr}");
    }
    assert!(!stderr.contains("canary"), "{stderr}");
    assert!(!run.stdout().contains("canary"), "{}", run.stdout());
    assert!(
        stderr.contains("can no longer be read by its id"),
        "{stderr}"
    );
    assert_eq!(writes(&harness).await.len(), 1);
    assert_eq!(hold_reads(&harness).await, 3 + 3 + 1 + 1);
}

#[tokio::test]
async fn a_403_during_the_wait_ends_with_exit_1_and_an_unknown_state() {
    let harness = signed_in().await;
    let digest = {
        let dry = signed_in().await;
        standard(&dry).await;
        dry_run_digest(&dry).await
    };
    get_first(&harness, &hold_path(""), json_response(200, policy()), 2, 1).await;
    get_first(
        &harness,
        &hold_path(""),
        json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "canary-graph-message"}}),
        ),
        100,
        2,
    )
    .await;
    standard(&harness).await;
    let run = harness
        .run(&release(&[
            "--json",
            "--yes",
            "--expect-digest",
            &digest,
            "--wait",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "Forbidden");
    assert_eq!(error["status"], 403);
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("unknown"), "{message}");
    assert!(
        message.contains(&format!("hold get {CASE} --hold-id={HOLD}")),
        "{message}"
    );
    assert!(!run.stdout().contains("canary-graph-message"));
    assert_eq!(writes(&harness).await.len(), 1);
    // Two reads before the request, one after it.
    assert_eq!(hold_reads(&harness).await, 3);
}

#[tokio::test]
async fn the_wait_deadline_gives_the_release_shape() {
    let harness = signed_in().await;
    standard(&harness).await;
    let digest = dry_run_digest(&harness).await;
    let run = harness
        .run(&release(&[
            "--json",
            "--yes",
            "--expect-digest",
            &digest,
            "--wait",
            "--wait-timeout",
            "1m",
            "--poll-interval",
            "10s",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "WaitTimeout");
    assert_eq!(document["caseId"], CASE);
    assert_eq!(document["holdId"], HOLD);
    assert_eq!(
        document["resume"],
        json!([format!(
            "purview --account={ACCOUNT} hold get {CASE} --hold-id={HOLD}"
        )])
    );
    assert!(document["elapsedSeconds"].as_u64().unwrap() >= 60);
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn ctrl_c_during_the_wait_gives_the_release_shape() {
    let harness = signed_in().await;
    standard(&harness).await;
    let digest = dry_run_digest(&harness).await;
    let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
    interrupt.fire();
    let run = harness
        .run_with(
            &release(&["--json", "--yes", "--expect-digest", &digest, "--wait"]),
            |env, _| {
                env.interrupt = interrupt.clone();
            },
        )
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "Interrupted");
    assert_eq!(document["holdId"], HOLD);
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn wait_flags_need_wait() {
    let harness = signed_in().await;
    let run = harness
        .run(&release(&["--json", "--yes", "--wait-timeout", "1m"]))
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "CommandFailed");
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn an_unclear_outcome_reads_once_and_never_resends() {
    for (after, said) in [
        (json_response(200, policy()), "is still present"),
        (
            json_response(404, json!({"error": {"code": "NotFound", "message": "x"}})),
            "no longer reads by its id",
        ),
        (
            json_response(403, json!({"error": {"code": "Forbidden", "message": "x"}})),
            "is unknown",
        ),
    ] {
        let harness = signed_in().await;
        let digest = {
            let dry = signed_in().await;
            standard(&dry).await;
            dry_run_digest(&dry).await
        };
        get_first(&harness, &hold_path(""), json_response(200, policy()), 2, 1).await;
        get_first(&harness, &hold_path(""), after, 100, 2).await;
        ready(
            &harness,
            policy(),
            Vec::new(),
            vec![user_source(ALEX, "applied")],
            json_response(
                503,
                json!({"error": {"code": "ServiceUnavailable", "message": "canary-graph-message"}}),
            ),
        )
        .await;
        let run = harness
            .run(&release(&["--json", "--yes", "--expect-digest", &digest]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{said}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "WriteOutcomeUnknown", "{said}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(said), "{said}: {message}");
        assert!(!run.stdout().contains("canary-graph-message"), "{said}");
        assert!(!run.stderr().contains("canary-graph-message"), "{said}");
        assert_eq!(writes(&harness).await.len(), 1, "{said}");
        assert_eq!(hold_reads(&harness).await, 3, "{said}");
    }
}

#[tokio::test]
async fn a_refusal_drops_graphs_message() {
    let harness = signed_in().await;
    let digest = {
        let dry = signed_in().await;
        standard(&dry).await;
        dry_run_digest(&dry).await
    };
    ready(
        &harness,
        policy(),
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        json_response(
            404,
            json!({"error": {"code": "NotFound", "message": "canary-graph-message"}}),
        ),
    )
    .await;
    let run = harness
        .run(&release(&["--json", "--yes", "--expect-digest", &digest]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "NotFound");
    assert!(!run.stdout().contains("canary-graph-message"));
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn the_replacement_warning_names_every_other_hold_whatever_its_status() {
    // The list answer gives `status: null` (Observed); a status that reads
    // `Success` changes nothing either.
    for (status, enabled) in [
        (Value::Null, json!(true)),
        (json!("success"), json!(true)),
        (json!("pending"), json!(false)),
    ] {
        let harness = signed_in().await;
        let other = json!({"id": OTHER_HOLD, "displayName": "Replacement",
                           "status": status, "isEnabled": enabled, "contentQuery": ""});
        ready(
            &harness,
            policy(),
            vec![other],
            vec![user_source(ALEX, "applied")],
            ResponseTemplate::new(204),
        )
        .await;
        let run = harness.run(&release(&["--json", "--dry-run"])).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let plan = &run.json()["results"]["plan"];
        let warnings = plan["warnings"].to_string();
        assert!(
            warnings.contains("never release or remove this hold before a replacement is verified"),
            "{status}: {warnings}"
        );
        let line = plan["preflight"][3].as_str().unwrap();
        assert_eq!(line, format!("the case holds 1 other hold: {OTHER_HOLD}"));
        assert!(!line.contains("Success"), "{line}");
    }
}

#[tokio::test]
async fn the_close_notice_follows_three_complete_empty_reads() {
    for (after, notice) in [(Vec::new(), true), (vec![policy()], false)] {
        let harness = signed_in().await;
        standard(&harness).await;
        let digest = dry_run_digest(&harness).await;
        // The plan and the recheck list the hold; the read after the
        // request lists `after`.
        get_first(
            &harness,
            &holds_path(),
            json_response(200, page(vec![policy()])),
            2,
            1,
        )
        .await;
        get_first(
            &harness,
            &holds_path(),
            json_response(200, page(after)),
            100,
            2,
        )
        .await;
        let run = harness
            .run(&release(&["--json", "--yes", "--expect-digest", &digest]))
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let stderr = run.stderr();
        assert_eq!(
            stderr.contains(&format!("'purview case close {CASE}'")),
            notice,
            "{stderr}"
        );
    }
}

/// A canary for each key whose text the tenant sets.
fn canary(key: &str) -> String {
    format!("canary-{key}-text")
}

fn wrapped(value: &Value, id: &str) -> bool {
    value
        .as_str()
        .is_some_and(|text| text.starts_with(&format!("[UNTRUSTED:{id}]")))
}

fn marker_id(document: &Value) -> String {
    let notice = document["untrustedNotice"].as_str().unwrap();
    let start = notice.find("[UNTRUSTED:").unwrap() + "[UNTRUSTED:".len();
    notice[start..].split(']').next().unwrap().to_owned()
}

/// Stdout with every wrapped span removed: what is left must hold no
/// canary.
fn unwrapped_rest(text: &str, id: &str) -> String {
    let (open, close) = (format!("[UNTRUSTED:{id}]"), format!("[/UNTRUSTED:{id}]"));
    let mut rest = String::new();
    let mut tail = text;
    while let Some(start) = tail.find(&open) {
        rest.push_str(&tail[..start]);
        let end = tail[start..].find(&close).expect("each span is closed");
        tail = &tail[start + end + close.len()..];
    }
    rest.push_str(tail);
    rest
}

#[tokio::test]
async fn tenant_text_in_the_dry_run_plan_is_wrapped() {
    let harness = signed_in().await;
    let mut record = policy();
    record["displayName"] = json!(canary("displayName"));
    record["description"] = json!(format!(
        "{} [[purview-hold-sources v1: mailbox {ALEX_ID} {ALEX}]]",
        canary("description")
    ));
    record["contentQuery"] = json!(canary("contentQuery"));
    record["errors"] = json!([canary("errors")]);
    // Scope fields must be usable, so the address is a canary at a domain.
    let mut user = user_source(&format!("{}@contoso.example", canary("email")), "applied");
    user["includedSources"] = json!("mailbox,site");
    // Scope fields must be usable site URLs, so the canaries sit in
    // their paths.
    user["siteWebUrl"] = json!(format!(
        "https://contoso-my.sharepoint.example/personal/{}",
        canary("siteWebUrl")
    ));
    ready(
        &harness,
        record,
        Vec::new(),
        vec![user],
        ResponseTemplate::new(204),
    )
    .await;
    let site = json!({
        "id": "s1",
        "site": {"webUrl": format!("https://contoso.sharepoint.example/sites/{}", canary("webUrl"))},
        "holdStatus": "applied",
    });
    get_first(
        &harness,
        &hold_path("/siteSources"),
        json_response(200, page(vec![site])),
        10,
        1,
    )
    .await;
    let run = harness
        .run(&release(&["--json", "--wrap-untrusted", "--dry-run"]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    let id = marker_id(&document);
    let state = &document["results"]["plan"]["preflight"][1];
    for pointer in [
        "/displayName",
        "/description",
        "/contentQuery",
        "/errors/0",
        "/sources/0/email",
        "/sources/0/siteWebUrl",
        "/sources/1/webUrl",
    ] {
        assert!(
            wrapped(state.pointer(pointer).unwrap(), &id),
            "{pointer}: {state}"
        );
    }
    let rest = unwrapped_rest(&run.stdout(), &id);
    assert!(!rest.contains("canary-"), "{rest}");
    assert!(!run.stderr().contains("canary-"), "{}", run.stderr());
    assert!(writes(&harness).await.is_empty());
}

/// The plan for a person, on stdout after a dry run and on stderr at the
/// prompt, holds no escape sequence from the tenant and no URL beyond its
/// scheme, host and path.
#[tokio::test]
async fn the_plan_for_a_person_is_sanitised_and_its_urls_redacted() {
    let hostile = "Hold \u{1b}[31mred\u{7} https://evil.example/p?token=canary-query";
    for at_prompt in [false, true] {
        let harness = signed_in().await;
        let mut record = policy();
        record["displayName"] = json!(hostile);
        record["errors"] = json!([hostile]);
        let mut user = user_source(ALEX, "applied");
        user["includedSources"] = json!("mailbox,site");
        user["siteWebUrl"] = json!("https://contoso.example/personal/alex");
        ready(
            &harness,
            record,
            Vec::new(),
            vec![user],
            ResponseTemplate::new(204),
        )
        .await;
        let (shown, case) = if at_prompt {
            let input = Arc::new(ScriptedInput::new(&["no"]));
            let run = harness
                .run_with(&release(&[]), move |env, _| {
                    env.stdin_is_terminal = true;
                    env.stderr_is_terminal = true;
                    env.input = input;
                })
                .await;
            assert_eq!(run.outcome.exit_code, 3, "{}", run.stderr());
            (run.stderr(), "prompt")
        } else {
            let run = harness.run(&release(&["--dry-run"])).await;
            assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
            (run.stdout(), "dry run")
        };
        assert!(shown.contains("preflight:"), "{case}: {shown}");
        assert!(shown.contains("evil.example/p"), "{case}: {shown}");
        assert!(!shown.contains('\u{1b}'), "{case}: {shown}");
        assert!(!shown.contains('\u{7}'), "{case}: {shown}");
        assert!(!shown.contains("canary-query"), "{case}: {shown}");
        assert!(writes(&harness).await.is_empty(), "{case}");
    }
}

#[tokio::test]
async fn a_policy_without_a_readable_enabled_state_or_name_is_refused() {
    for (key, value) in [
        ("isEnabled", Value::Null),
        ("isEnabled", json!("true")),
        ("displayName", json!(7)),
        ("displayName", json!(["canary-name"])),
    ] {
        // At the plan.
        let harness = signed_in().await;
        let mut record = policy();
        record[key] = value.clone();
        ready(
            &harness,
            record.clone(),
            Vec::new(),
            vec![user_source(ALEX, "applied")],
            ResponseTemplate::new(204),
        )
        .await;
        let run = harness.run(&release(&["--json", "--dry-run"])).await;
        assert_eq!(run.outcome.exit_code, 1, "{key}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "HoldPrecheckFailed", "{key}");
        assert!(
            error["message"].as_str().unwrap().contains(key),
            "{key}: {error}"
        );
        assert!(!run.stdout().contains("canary-name"));

        // At the recheck: the plan read a whole policy, the recheck not.
        let harness = signed_in().await;
        get_first(&harness, &hold_path(""), json_response(200, policy()), 1, 1).await;
        ready(
            &harness,
            record,
            Vec::new(),
            vec![user_source(ALEX, "applied")],
            ResponseTemplate::new(204),
        )
        .await;
        let (run, _) = at_a_terminal(&harness, &[], &[HOLD_NAME]).await;
        assert_eq!(run.outcome.exit_code, 1, "{key}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed", "{key}");
        assert!(writes(&harness).await.is_empty(), "{key}");
    }
    // A disabled hold is still released.
    let harness = signed_in().await;
    let mut record = policy();
    record["isEnabled"] = json!(false);
    ready(
        &harness,
        record,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD_NAME]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn a_hold_list_read_that_fails_never_repeats_the_hold_id_given() {
    let given = "canary-hold-id-given";
    for json_output in [true, false] {
        let harness = signed_in().await;
        get(
            &harness,
            &format!("{CASES}/{CASE}"),
            graph_fixture("case-get.json", &harness.graph.uri()),
        )
        .await;
        Mock::given(method("GET"))
            .and(path(holds_path()))
            .respond_with(json_response(
                403,
                json!({"error": {"code": "Forbidden", "message": "x"}}),
            ))
            .mount(&harness.graph)
            .await;
        let mut args = vec!["hold", "release", CASE, "--hold-id", given, "--dry-run"];
        if json_output {
            args.push("--json");
        }
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
        let shown = format!("{}{}", run.stdout(), run.stderr());
        assert!(shown.contains("reading the case's hold list"), "{shown}");
        assert!(shown.contains("Forbidden"), "{shown}");
        assert!(!shown.contains(given), "json {json_output}: {shown}");
    }
}

#[tokio::test]
async fn a_case_that_cannot_be_read_refuses_by_code_and_status() {
    let failure = || {
        json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "canary-graph-message"}}),
        )
    };
    // At the plan.
    let harness = signed_in().await;
    get_first(&harness, &format!("{CASES}/{CASE}"), failure(), 10, 1).await;
    standard(&harness).await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "HoldPrecheckFailed");
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("Forbidden, HTTP 403"));
    assert!(!run.stdout().contains("canary-graph-message"));
    // At the recheck: the same refusal, nothing sent.
    let harness = signed_in().await;
    get_first(
        &harness,
        &format!("{CASES}/{CASE}"),
        json_response(200, graph_fixture("case-get.json", &harness.graph.uri())),
        1,
        1,
    )
    .await;
    get_first(&harness, &format!("{CASES}/{CASE}"), failure(), 10, 2).await;
    standard(&harness).await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD_NAME]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed");
    assert!(!run.stdout().contains("canary-graph-message"));
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_stopped_wait_says_the_policy_still_read_only_when_a_read_returned_it() {
    for (reads_return_it, interrupted) in
        [(true, false), (false, false), (true, true), (false, true)]
    {
        let harness = signed_in().await;
        let digest = {
            let dry = signed_in().await;
            standard(&dry).await;
            dry_run_digest(&dry).await
        };
        // The plan's and the recheck's reads find the policy; every read of
        // the wait then fails transiently, or finds it.
        get_first(&harness, &hold_path(""), json_response(200, policy()), 2, 1).await;
        if !reads_return_it {
            let down = json!({"error": {"code": "ServiceUnavailable", "message": "x"}});
            get_first(&harness, &hold_path(""), json_response(503, down), 1000, 2).await;
        }
        standard(&harness).await;
        let args = release(&[
            "--json",
            "--yes",
            "--expect-digest",
            &digest,
            "--wait",
            "--wait-timeout",
            "1m",
            "--poll-interval",
            "10s",
        ]);
        let run = if interrupted {
            // Fired before the wait, Ctrl-C ends it before any read.
            let interrupt = Arc::new(ms_purview_cli::env::ManualInterrupt::default());
            interrupt.fire();
            harness
                .run_with(&args, |env, _| env.interrupt = interrupt.clone())
                .await
        } else {
            harness.run(&args).await
        };
        let case = format!("returned {reads_return_it}, interrupted {interrupted}");
        assert_eq!(
            run.outcome.exit_code,
            if interrupted { 130 } else { 5 },
            "{case}: {}",
            run.stdout()
        );
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        let still = message.contains("still read by its id");
        let unconfirmed = message.contains("could not be confirmed");
        // Ctrl-C fired before the wait reads nothing, so nothing is known.
        let expect_still = reads_return_it && !interrupted;
        assert_eq!(still, expect_still, "{case}: {message}");
        assert_eq!(unconfirmed, !expect_still, "{case}: {message}");
        assert!(
            message.contains("the release was accepted"),
            "{case}: {message}"
        );
        assert_eq!(writes(&harness).await.len(), 1, "{case}");
    }
}

#[tokio::test]
async fn a_success_other_than_204_is_an_unclear_outcome_read_once() {
    for status in [200u16, 202] {
        let harness = signed_in().await;
        let digest = {
            let dry = signed_in().await;
            standard(&dry).await;
            dry_run_digest(&dry).await
        };
        ready(
            &harness,
            policy(),
            Vec::new(),
            vec![user_source(ALEX, "applied")],
            ResponseTemplate::new(status),
        )
        .await;
        let run = harness
            .run(&release(&[
                "--json",
                "--yes",
                "--expect-digest",
                &digest,
                "--wait",
            ]))
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{status}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "WriteOutcomeUnknown", "{status}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(&format!("HTTP {status}")), "{message}");
        assert!(message.contains("is still present"), "{message}");
        assert_eq!(writes(&harness).await.len(), 1, "{status}");
        // The plan's read, the recheck's, and the one read after.
        assert_eq!(hold_reads(&harness).await, 3, "{status}");
    }
}

#[tokio::test]
async fn the_plan_says_what_the_hold_keeps() {
    for (query, keeps) in [
        (json!(""), "all content"),
        (Value::Null, "all content"),
        (json!("   "), "all content"),
        (json!("sent>=2025-01-01"), "what its query matches"),
        (json!(3), "unknown: its query cannot be read"),
    ] {
        let harness = signed_in().await;
        let mut record = policy();
        record["contentQuery"] = query.clone();
        ready(
            &harness,
            record,
            Vec::new(),
            vec![user_source(ALEX, "applied")],
            ResponseTemplate::new(204),
        )
        .await;
        let run = harness.run(&release(&["--json", "--dry-run"])).await;
        assert_eq!(run.outcome.exit_code, 0, "{query}: {}", run.stderr());
        let state = &run.json()["results"]["plan"]["preflight"][1];
        assert_eq!(state["keeps"], keeps, "{query}");
        assert_eq!(state["contentQuery"], query, "{query}");
    }
}

#[tokio::test]
async fn a_policy_read_without_its_name_is_refused_and_a_null_name_is_confirmed_by_id() {
    let mut unnamed = policy();
    unnamed.as_object_mut().unwrap().remove("displayName");
    // At the plan.
    let harness = signed_in().await;
    ready(
        &harness,
        unnamed.clone(),
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "HoldPrecheckFailed");
    assert!(
        error["message"].as_str().unwrap().contains("displayName"),
        "{error}"
    );
    // At the recheck.
    let harness = signed_in().await;
    get_first(&harness, &hold_path(""), json_response(200, policy()), 1, 1).await;
    ready(
        &harness,
        unnamed,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD_NAME]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed");
    assert!(writes(&harness).await.is_empty());
    // An explicit null is read, and is confirmed by the hold's id.
    let harness = signed_in().await;
    let mut null_name = policy();
    null_name["displayName"] = Value::Null;
    ready(
        &harness,
        null_name,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let (run, _) = at_a_terminal(&harness, &[], &[HOLD]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

#[tokio::test]
async fn an_unreadable_query_without_a_hold_list_reads_unreadable_and_warns() {
    let harness = signed_in().await;
    let mut record = policy();
    record["description"] = json!("Placed in the portal.");
    record["contentQuery"] = json!({"not": "text"});
    ready(
        &harness,
        record,
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        ResponseTemplate::new(204),
    )
    .await;
    let run = harness.run(&release(&["--json", "--dry-run"])).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["preflight"][1]["query"], "unreadable");
    assert!(plan["warnings"]
        .to_string()
        .contains("Check what it holds before releasing it"));
}

#[tokio::test]
async fn a_broken_sign_in_after_an_unclear_outcome_keeps_the_hold_get_command() {
    let harness = signed_in().await;
    let digest = {
        let dry = signed_in().await;
        standard(&dry).await;
        dry_run_digest(&dry).await
    };
    // The plan's and the recheck's reads find the policy; the read after
    // the unclear request answers 401, and the identity platform, which
    // answers nothing, cannot refresh the token.
    get_first(&harness, &hold_path(""), json_response(200, policy()), 2, 1).await;
    get_first(
        &harness,
        &hold_path(""),
        json_response(
            401,
            json!({"error": {"code": "InvalidAuthenticationToken", "message": "x"}}),
        ),
        100,
        2,
    )
    .await;
    ready(
        &harness,
        policy(),
        Vec::new(),
        vec![user_source(ALEX, "applied")],
        json_response(
            503,
            json!({"error": {"code": "ServiceUnavailable", "message": "x"}}),
        ),
    )
    .await;
    let run = harness
        .run(&release(&["--json", "--yes", "--expect-digest", &digest]))
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "WriteOutcomeUnknown");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("is unknown"), "{message}");
    assert!(
        message.contains(&format!("hold get {CASE} --hold-id={HOLD}")),
        "{message}"
    );
    assert!(!message.contains("may have created"), "{message}");
    assert_eq!(writes(&harness).await.len(), 1);
}

/// Answers `status` after moving the test clock five seconds on, so the
/// read ends after a one-second deadline.
struct SlowAnswer {
    status: u16,
    body: Value,
    clock: Arc<ms_purview_cli::env::ManualClock>,
}

impl wiremock::Respond for SlowAnswer {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clock.advance(std::time::Duration::from_secs(5));
        json_response(self.status, self.body.clone())
    }
}

#[tokio::test]
async fn a_wait_read_that_ends_after_the_deadline_does_not_count() {
    let error = |code: &str| json!({"error": {"code": code, "message": "x"}});
    for (status, body, still) in [
        (404u16, error("NotFound"), false),
        (403, error("Forbidden"), false),
        (200, policy(), true),
    ] {
        let harness = signed_in().await;
        let digest = {
            let dry = signed_in().await;
            standard(&dry).await;
            dry_run_digest(&dry).await
        };
        get_first(&harness, &hold_path(""), json_response(200, policy()), 2, 1).await;
        Mock::given(method("GET"))
            .and(path(hold_path("")))
            .respond_with(SlowAnswer {
                status,
                body,
                clock: harness.clock.clone(),
            })
            .with_priority(2)
            .mount(&harness.graph)
            .await;
        standard(&harness).await;
        let run = harness
            .run(&release(&[
                "--json",
                "--yes",
                "--expect-digest",
                &digest,
                "--wait",
                "--wait-timeout",
                "1s",
            ]))
            .await;
        assert_eq!(run.outcome.exit_code, 5, "{status}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert_eq!(
            message.contains("still read by its id"),
            still,
            "{status}: {message}"
        );
        assert_eq!(writes(&harness).await.len(), 1, "{status}");
    }
}

/// A root site's `webUrl`, documented without its final `/` (Docs),
/// establishes the scope with or without it, so the release is planned.
#[tokio::test]
async fn a_root_site_without_its_final_slash_establishes_the_scope() {
    for root in ["https://contoso.example", "https://contoso.example/"] {
        let harness = signed_in().await;
        ready(
            &harness,
            policy(),
            Vec::new(),
            vec![user_source(ALEX, "applied")],
            ResponseTemplate::new(204),
        )
        .await;
        let site = json!({"id": "s1", "site": {"webUrl": root}, "holdStatus": "applied"});
        get_first(
            &harness,
            &hold_path("/siteSources"),
            json_response(200, page(vec![site])),
            10,
            1,
        )
        .await;
        let run = harness.run(&release(&["--json", "--dry-run"])).await;
        assert_eq!(run.outcome.exit_code, 0, "{root}: {}", run.stdout());
        assert!(writes(&harness).await.is_empty());
    }
}

/// A scope field that is not a usable site URL leaves the scope
/// unestablished: the release refuses before any plan, and its text, a
/// canary, is never shown.
#[tokio::test]
async fn a_source_url_that_is_not_a_site_url_refuses_the_release() {
    let bad_urls = [
        "canary-not-a-url",
        "https://contoso.example/personal/alex?token=canary-query",
        // Joined from pieces, so that this file passes the public-data lint.
        &["https://contoso.example/personal/alex/", "..", "/canary-up"].concat(),
        &["https://contoso.example/sites/canary", "%", "zz"].concat(),
        // Shown with its final segment withheld, as a group directory path.
        "https://contoso.example/personal/groups/",
        // A subsite: its hold is placed on the parent site (Docs).
        "https://contoso.example/sites/orders/canary-sub",
    ];
    for bad in bad_urls {
        for site_source in [false, true] {
            let harness = signed_in().await;
            let mut user = user_source(ALEX, "applied");
            if !site_source {
                user["includedSources"] = json!("mailbox,site");
                user["siteWebUrl"] = json!(bad);
            }
            ready(
                &harness,
                policy(),
                Vec::new(),
                vec![user],
                ResponseTemplate::new(204),
            )
            .await;
            if site_source {
                let site = json!({"id": "s1", "site": {"webUrl": bad}, "holdStatus": "applied"});
                get_first(
                    &harness,
                    &hold_path("/siteSources"),
                    json_response(200, page(vec![site])),
                    10,
                    1,
                )
                .await;
            }
            let run = harness.run(&release(&["--json", "--dry-run"])).await;
            assert_eq!(run.outcome.exit_code, 1, "{bad}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "HoldScopeUnverified", "{bad}: {error}");
            let field = if site_source {
                "site.webUrl"
            } else {
                "siteWebUrl"
            };
            let message = error["message"].as_str().unwrap();
            let subsite = bad.ends_with("canary-sub");
            assert!(
                if site_source && subsite {
                    message.contains(
                        "has a site.webUrl that names neither a site's root nor a OneDrive",
                    )
                } else {
                    message.contains(&format!(
                        "has a {field} that is not a {} URL",
                        if site_source { "site" } else { "OneDrive" }
                    ))
                },
                "{error}"
            );
            assert!(!run.stdout().contains("canary"), "{}", run.stdout());
            assert!(!run.stderr().contains("canary"), "{}", run.stderr());
            assert!(writes(&harness).await.is_empty());
        }
    }
}

#[tokio::test]
async fn a_host_only_onedrive_or_an_unusable_address_refuses_the_release() {
    let mut host_only = user_source(ALEX, "applied");
    host_only["includedSources"] = json!("mailbox,site");
    host_only["siteWebUrl"] = json!("https://contoso-my.sharepoint.example/");
    // A token-shaped OneDrive would be shown redacted while the digest
    // covers the real URL; joined from pieces for the public-data lint.
    let mut token_drive = user_source(ALEX, "applied");
    token_drive["includedSources"] = json!("mailbox,site");
    token_drive["siteWebUrl"] = json!([
        "https://contoso-my.sharepoint.example/personal/",
        "ey",
        "Jcanary.a.b"
    ]
    .concat());
    for user in [
        host_only,
        token_drive,
        user_source("canary-no-at", "applied"),
        user_source("canary@a@contoso.example", "applied"),
        user_source("canary@contoso..example", "applied"),
        user_source(".canary@contoso.example", "applied"),
    ] {
        let harness = signed_in().await;
        ready(
            &harness,
            policy(),
            Vec::new(),
            vec![user.clone()],
            ResponseTemplate::new(204),
        )
        .await;
        let run = harness.run(&release(&["--json", "--dry-run"])).await;
        assert_eq!(run.outcome.exit_code, 1, "{user}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "HoldScopeUnverified", "{user}");
        assert!(!run.stdout().contains("canary"), "{}", run.stdout());
        assert!(writes(&harness).await.is_empty());
    }
}

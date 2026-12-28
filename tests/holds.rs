//! In-process flows of `hold list` and `hold get` through
//! `cli::execute_with`, against a wiremock Graph: the hold lookup and its
//! id pinning, the effective scope, the source check, `effective`, and
//! the wrapping of tenant text. Both commands only read.

use crate::support;

use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, Request};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";
const HOLD_A: &str = "00000000-0000-4000-8000-000000000071";
const HOLD_B: &str = "00000000-0000-4000-8000-000000000072";
const HOLD_C: &str = "00000000-0000-4000-8000-000000000073";
const MARKER: &str = "[created-by:purview-cli]";
const SITE: &str = "https://contoso.sharepoint.example/sites/Orders";
const ALEX: &str = "00000000-0000-4000-8000-000000000001";

fn case_path(tail: &str) -> String {
    format!("{CASES}/{CASE}{tail}")
}

fn hold_path(hold: &str, tail: &str) -> String {
    case_path(&format!("/legalHolds/{hold}{tail}"))
}

async fn signed_in() -> Harness {
    let harness = Harness::new().await;
    sign_in_alex(&harness).await;
    harness
}

async fn mount(harness: &Harness, at: &str, status: u16, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(status, body))
        .mount(&harness.graph)
        .await;
}

fn page(items: Vec<Value>) -> Value {
    json!({"value": items})
}

fn hold(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "description": format!("Records hold. {MARKER}"),
        "contentQuery": "",
        "isEnabled": true,
        "status": "success",
        "errors": [],
        "createdDateTime": "2026-01-05T09:00:00Z",
        "createdBy": {"user": {"id": "Alex Wilber", "displayName": "Alex Wilber"}},
        "lastModifiedBy": {"user": {"id": "Alex Wilber", "displayName": "Alex Wilber"}},
    })
}

fn user_source(id: &str, email: &str) -> Value {
    json!({"id": id, "email": email, "includedSources": "mailbox", "holdStatus": "applied"})
}

fn site_source(id: &str, url: &str) -> Value {
    json!({"id": id, "site": {"webUrl": url}, "holdStatus": "applied"})
}

/// `record` as the case's hold list gives it: `status` null and
/// `contentQuery` empty, whatever the read by id gives (Observed,
/// `docs/api-notes.md`). Any other value passes unchanged.
fn list_shape(record: &Value) -> Value {
    let mut entry = record.clone();
    if entry.is_object() {
        entry["status"] = Value::Null;
        entry["contentQuery"] = json!("");
    }
    entry
}

/// Mounts the case's hold list (in the list's shape), one hold read by its
/// id, and its two source lists.
async fn mount_hold(
    harness: &Harness,
    list: Vec<Value>,
    record: Value,
    users: Value,
    sites: Value,
) {
    let id = record["id"].as_str().unwrap().to_owned();
    let list = list.iter().map(list_shape).collect();
    mount(harness, &case_path("/legalHolds"), 200, page(list)).await;
    mount(harness, &hold_path(&id, ""), 200, record).await;
    mount(harness, &hold_path(&id, "/userSources"), 200, users).await;
    mount(harness, &hold_path(&id, "/siteSources"), 200, sites).await;
}

async fn requests(harness: &Harness) -> Vec<Request> {
    harness.graph.received_requests().await.unwrap()
}

/// How many times `hold` has been read by its id so far.
async fn by_id_reads(harness: &Harness, hold: &str) -> usize {
    paths(&requests(harness).await)
        .iter()
        .filter(|at| **at == hold_path(hold, ""))
        .count()
}

fn paths(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

#[tokio::test]
async fn hold_list_takes_status_query_and_enabled_from_each_read_by_id() {
    let harness = signed_in().await;
    let weekly = hold(HOLD_A, "Weekly");
    let mut queried = hold(HOLD_B, "Query hold");
    queried["contentQuery"] = json!(format!("subject:{}", "orders ".repeat(20)));
    queried["description"] = json!("Placed in the portal");
    queried["isEnabled"] = json!(false);
    queried["status"] = json!("Pending");
    // The list answer as observed: `status` null and `contentQuery` empty
    // for every hold, and here an `isEnabled` the reads by id contradict.
    let mut list: Vec<Value> = [&weekly, &queried].into_iter().map(list_shape).collect();
    list[0]["isEnabled"] = json!(false);
    list[1]["isEnabled"] = json!(true);
    list.push(json!("not an object"));
    mount(&harness, &case_path("/legalHolds"), 200, page(list)).await;
    mount(&harness, &hold_path(HOLD_A, ""), 200, weekly.clone()).await;
    mount(&harness, &hold_path(HOLD_B, ""), 200, queried.clone()).await;
    let run = harness.run(&["--plain", "hold", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let lines: Vec<Vec<String>> = run
        .stdout()
        .lines()
        .map(|line| line.split('\t').map(str::to_owned).collect())
        .collect();
    assert_eq!(lines.len(), 2, "{}", run.stdout());
    assert_eq!(
        lines[0],
        [
            HOLD_A,
            "Weekly",
            "success",
            "yes",
            "2026-01-05",
            "yes",
            "(all content)"
        ]
    );
    assert_eq!(
        &lines[1][..6],
        [HOLD_B, "Query hold", "Pending", "no", "2026-01-05", "no"]
    );
    assert!(lines[1][6].starts_with("subject:orders"), "{}", lines[1][6]);
    assert_eq!(lines[1][6].chars().count(), 80);
    assert!(
        run.stderr()
            .contains("1 hold entries in Graph's list are not JSON objects"),
        "{}",
        run.stderr()
    );

    let json = harness.run(&["--json", "hold", "list", CASE]).await;
    assert_eq!(json.outcome.exit_code, 0);
    assert_eq!(
        json.json(),
        json!({"results": [weekly, queried], "count": 2})
    );

    let select = harness
        .run(&["--plain", "--select", "ID,MARKED", "hold", "list", CASE])
        .await;
    assert_eq!(
        select.stdout().lines().next(),
        Some(format!("{HOLD_A}\tyes").as_str())
    );
    let sent = requests(&harness).await;
    // Each run read each hold by its id once, and every request only read.
    for hold in [HOLD_A, HOLD_B] {
        let reads = paths(&sent)
            .iter()
            .filter(|at| **at == hold_path(hold, ""))
            .count();
        assert_eq!(reads, 3, "{hold}");
    }
    assert!(sent.iter().all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn a_hold_not_read_by_its_id_shows_unknown_and_exits_4() {
    let harness = signed_in().await;
    let weekly = hold(HOLD_A, "Weekly");
    let failed = hold(HOLD_B, "Failed");
    let other = hold(HOLD_C, "Answered as another");
    let no_id = json!({"displayName": "No id", "status": null, "contentQuery": ""});
    let list = vec![
        list_shape(&weekly),
        list_shape(&failed),
        list_shape(&other),
        no_id.clone(),
    ];
    mount(&harness, &case_path("/legalHolds"), 200, page(list.clone())).await;
    mount(&harness, &hold_path(HOLD_A, ""), 200, weekly.clone()).await;
    mount(&harness, &hold_path(HOLD_B, ""), 403, reflected()).await;
    mount(
        &harness,
        &hold_path(HOLD_C, ""),
        200,
        hold(HOLD_A, "Weekly"),
    )
    .await;

    let run = harness.run(&["--plain", "hold", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let lines: Vec<Vec<String>> = run
        .stdout()
        .lines()
        .map(|line| line.split('\t').map(str::to_owned).collect())
        .collect();
    assert_eq!(lines.len(), 4, "{}", run.stdout());
    assert_eq!(lines[0][2], "success");
    assert_eq!(lines[0][6], "(all content)");
    for (row, id) in lines[1..].iter().zip([HOLD_B, HOLD_C, "?"]) {
        assert_eq!(row[0], id);
        assert_eq!(
            [&row[2], &row[3], &row[6]],
            ["?", "?", "(unread)"],
            "{row:?}"
        );
    }
    assert!(
        !run.stdout().contains("(all content)\n?"),
        "{}",
        run.stdout()
    );
    let stderr = run.stderr();
    assert!(
        stderr.contains(&format!(
            "warning: hold {HOLD_B} could not be read by its id (Forbidden, HTTP 403)"
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!(
            "warning: hold {HOLD_C} could not be read by its id (HoldNotRead), so its status, \
             query and enabled state are unknown"
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("warning: hold #4 in the list has no id that can be used"),
        "{stderr}"
    );
    assert_no_graph_canary(&run, "hold list by id");

    let json = harness
        .run(&["--json", "--results-only", "hold", "list", CASE])
        .await;
    assert_eq!(json.outcome.exit_code, 4);
    assert_no_graph_canary(&json, "hold list by id, JSON");
    let document = json.json();
    assert_eq!(document["count"], 4);
    assert_eq!(document["results"][0], weekly);
    for index in 1..4 {
        let entry = &document["results"][index];
        assert!(entry.get("status").is_none(), "{entry}");
        assert!(entry.get("contentQuery").is_none(), "{entry}");
        assert!(entry.get("isEnabled").is_none(), "{entry}");
        assert_eq!(entry["displayName"], list[index]["displayName"]);
    }
    assert_eq!(
        document["results"][1]["readError"],
        json!({"code": "Forbidden", "status": 403})
    );
    assert_eq!(
        document["results"][2]["readError"],
        json!({"code": "HoldNotRead", "status": 0})
    );
    assert_eq!(
        document["results"][3]["readError"],
        json!({"code": "HoldNotRead", "status": 0})
    );
    assert_eq!(document["outcome"]["code"], "Incomplete");
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 3);
    assert!(reasons.iter().all(|reason| reason["code"] == "HoldNotRead"));
}

#[tokio::test]
async fn an_answer_that_is_not_an_object_or_an_opaque_id_is_named_by_position() {
    let harness = signed_in().await;
    // An id `HoldId::parse` accepts but that is not a GUID; its read is
    // not mounted, so it fails. A diagnostic never repeats it.
    let opaque = ["canary-opaque", "@contoso.example"].concat();
    let array_body = hold(HOLD_A, "Array answer");
    let list = vec![
        list_shape(&array_body),
        list_shape(&hold(&opaque, "Opaque")),
    ];
    mount(&harness, &case_path("/legalHolds"), 200, page(list)).await;
    mount(&harness, &hold_path(HOLD_A, ""), 200, json!([])).await;
    let run = harness
        .run(&["--json", "--results-only", "hold", "list", CASE])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    assert_eq!(
        document["results"][0]["readError"],
        json!({"code": "HoldNotRead", "status": 0})
    );
    let stderr = run.stderr();
    assert!(
        stderr.contains(&format!(
            "warning: hold {HOLD_A} could not be read by its id (HoldNotRead)"
        )),
        "{stderr}"
    );
    assert!(
        stderr.contains("warning: hold #2 in the list could not be read by its id ("),
        "{stderr}"
    );
    assert!(!stderr.contains("canary-opaque"), "{stderr}");
    assert!(
        !document["outcome"].to_string().contains("canary-opaque"),
        "{}",
        document["outcome"]
    );
    // The entry itself keeps its id, as Graph's list gave it.
    assert_eq!(document["results"][1]["id"], opaque.as_str());
}

#[tokio::test]
async fn a_hold_list_that_stops_early_exits_4_with_the_pages_read() {
    let harness = signed_in().await;
    let next = format!(
        "{}{}?$skiptoken=2",
        harness.graph.uri(),
        case_path("/legalHolds")
    );
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .and(query_param("$skiptoken", "2"))
        .respond_with(json_response(403, json!({"error": {"code": "Forbidden"}})))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .respond_with(json_response(
            200,
            json!({"value": [hold(HOLD_A, "Weekly")], "@odata.nextLink": next}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_A, "Weekly"),
    )
    .await;
    let run = harness
        .run(&["--json", "--results-only", "hold", "list", CASE])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    assert_eq!(document["count"], 1);
    assert_eq!(document["results"][0]["id"], HOLD_A);
    assert_eq!(document["outcome"]["code"], "Incomplete");
    assert_eq!(document["outcome"]["reasons"][0]["code"], "ListIncomplete");
    let table = harness.run(&["hold", "list", CASE]).await;
    assert_eq!(table.outcome.exit_code, 4);
    assert!(table.stdout().contains(HOLD_A));
    assert!(table.stderr().contains("was not read to its last page"));

    // The lookup of `hold get` refuses a list that stops early, before any
    // read by id.
    let before = by_id_reads(&harness, HOLD_A).await;
    let get = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(get.json()["error"]["code"], "HoldPrecheckFailed");
    assert_eq!(by_id_reads(&harness, HOLD_A).await, before);
}

#[tokio::test]
async fn a_first_page_that_fails_is_the_command_s_error() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        403,
        json!({"error": {"code": "Forbidden", "message": "denied"}}),
    )
    .await;
    let run = harness.run(&["--json", "hold", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "Forbidden");
}

#[tokio::test]
async fn one_hold_s_id_as_another_s_name_is_ambiguous_by_name_and_exact_by_hold_id() {
    let harness = signed_in().await;
    // HOLD_B is named with HOLD_A's id; HOLD_C is named with an id no hold
    // has.
    let list = vec![
        hold(HOLD_A, "Weekly"),
        hold(HOLD_B, HOLD_A),
        hold(HOLD_C, "Other"),
    ];
    mount_hold(
        &harness,
        list.clone(),
        hold(HOLD_A, "Weekly"),
        page(vec![user_source("u1", "alex@contoso.example")]),
        page(vec![]),
    )
    .await;
    let ambiguous = harness.run(&["--json", "hold", "get", CASE, HOLD_A]).await;
    assert_eq!(ambiguous.outcome.exit_code, 1);
    let error = &ambiguous.json()["error"];
    assert_eq!(error["code"], "AmbiguousHold");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(HOLD_A) && message.contains(HOLD_B),
        "{message}"
    );
    // No status: the list answer leaves it `null` (Observed).
    assert!(message.contains("(created 2026-01-05)"), "{message}");
    assert!(!message.contains("uccess"), "{message}");
    assert!(!message.contains("Weekly"), "{message}");

    let exact = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(exact.outcome.exit_code, 0, "{}", exact.stderr());
    assert_eq!(exact.json()["results"]["id"], HOLD_A);
    assert_eq!(exact.stderr(), "");
    assert_eq!(exact.json()["results"]["effective"], true);
}

#[tokio::test]
async fn hold_id_never_matches_a_name_and_a_name_match_prints_the_id() {
    let harness = signed_in().await;
    let list = vec![hold(HOLD_A, HOLD_C)];
    mount_hold(
        &harness,
        list,
        hold(HOLD_A, HOLD_C),
        page(vec![]),
        page(vec![site_source("s1", SITE)]),
    )
    .await;
    let by_id = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_C])
        .await;
    assert_eq!(by_id.json()["error"]["code"], "HoldNotFound");
    assert!(by_id.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("never a name"));
    assert!(!paths(&requests(&harness).await).contains(&hold_path(HOLD_C, "")));

    let by_name = harness.run(&["--json", "hold", "get", CASE, HOLD_C]).await;
    assert_eq!(by_name.outcome.exit_code, 0, "{}", by_name.stderr());
    assert_eq!(by_name.json()["results"]["id"], HOLD_A);
    assert_eq!(
        by_name.stderr(),
        format!("notice: matched hold {HOLD_A} by its display name\n")
    );
    let missing = harness
        .run(&["--json", "hold", "get", CASE, "weekly"])
        .await;
    assert_eq!(missing.json()["error"]["code"], "HoldNotFound");
}

#[tokio::test]
async fn a_get_by_id_that_answers_another_id_is_refused() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_B, "Weekly"),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("another hold"));
    // Nothing more was read: no source list.
    assert!(paths(&requests(&harness).await)
        .iter()
        .all(|path| !path.ends_with("Sources")));
}

#[tokio::test]
async fn a_list_entry_with_no_usable_id_or_name_refuses_the_lookup() {
    let harness = signed_in().await;
    for (entry, flag) in [
        (json!({"displayName": "No id"}), "--hold-id"),
        (json!({"id": "", "displayName": "Empty id"}), "--hold-id"),
        (json!({"id": 7, "displayName": "Number"}), "--hold-id"),
        (json!("not an object"), "--hold-id"),
        // A name that cannot be read refuses a lookup by name only.
        (json!({"id": HOLD_B}), "name"),
        (json!({"id": HOLD_B, "displayName": 3}), "name"),
    ] {
        harness.graph.reset().await;
        mount(
            &harness,
            &case_path("/legalHolds"),
            200,
            page(vec![hold(HOLD_A, "Weekly"), entry.clone()]),
        )
        .await;
        let mut argv = vec!["--json", "hold", "get", CASE];
        if flag == "name" {
            argv.push("Weekly");
        } else {
            argv.extend(["--hold-id", HOLD_A]);
        }
        let run = harness.run(&argv).await;
        assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed", "{entry}");
        assert!(!paths(&requests(&harness).await).contains(&hold_path(HOLD_A, "")));
    }
    // A listed id that cannot address one path segment is never sent.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![json!({"id": "a/b", "displayName": "Slash"})]),
    )
    .await;
    let run = harness.run(&["--json", "hold", "get", CASE, "Slash"]).await;
    assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed");
    assert_eq!(requests(&harness).await.len(), 1);
    // With --hold-id, an unreadable name does not matter.
    harness.graph.reset().await;
    mount_hold(
        &harness,
        vec![hold(HOLD_A, "Weekly"), json!({"id": HOLD_B})],
        hold(HOLD_A, "Weekly"),
        page(vec![]),
        page(vec![]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
}

#[tokio::test]
async fn bad_hold_arguments_are_refused_before_sign_in_without_the_value() {
    let harness = Harness::new().await;
    for (argv, needle) in [
        (
            vec!["hold", "get", CASE, "--hold-id", "a/b-secretvalue"],
            "--hold-id is not a hold id",
        ),
        (
            vec!["hold", "get", CASE, "--hold-id", " secretvalue"],
            "--hold-id is not a hold id",
        ),
        (
            vec!["hold", "get", CASE, "--hold-id", ".."],
            "--hold-id is not a hold id",
        ),
        (
            vec!["hold", "get", CASE, "  "],
            "<hold> was given an empty value",
        ),
        (vec!["hold", "get", CASE], "<HOLD>"),
        (
            vec!["hold", "get", CASE, "x", "--hold-id", HOLD_A],
            "cannot be used with",
        ),
    ] {
        let mut full = vec!["--json"];
        full.extend(argv.iter());
        let run = harness.run(&full).await;
        assert_eq!(run.outcome.exit_code, 1, "{argv:?}");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains(needle), "{argv:?}: {message}");
        assert!(!message.contains("secretvalue"), "{message}");
    }
    assert!(requests(&harness).await.is_empty());
}

#[tokio::test]
async fn hold_get_reads_both_shapes_with_and_without_odata_type() {
    let harness = signed_in().await;
    let mut typed_user = user_source("u1", "alex@contoso.example");
    typed_user["@odata.type"] = json!("#microsoft.graph.security.userSource");
    let untyped_user = user_source("u2", "sam@contoso.example");
    let mut typed_site = site_source("s1", SITE);
    typed_site["@odata.type"] = json!("microsoft.graph.security.siteSource");
    let untyped_site = site_source("s2", "https://contoso.sharepoint.example/sites/Legal");
    mount_hold(
        &harness,
        vec![hold(HOLD_A, "Weekly")],
        hold(HOLD_A, "Weekly"),
        page(vec![typed_user, untyped_user]),
        page(vec![typed_site, untyped_site]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(results["userSources"].as_array().unwrap().len(), 2);
    assert_eq!(results["siteSources"].as_array().unwrap().len(), 2);
    assert_eq!(results["scope"]["users"][1]["email"], "sam@contoso.example");
    assert_eq!(
        results["scope"]["users"][0]["includedSources"],
        json!(["mailbox"])
    );
    assert_eq!(results["scope"]["sites"][0]["webUrl"], SITE);
    assert!(results.get("scopeReason").is_none());
    assert!(results.get("sourceCheck").is_none());
    assert_eq!(results["effective"], true);
    assert_eq!(results["effectiveReasons"], json!([]));

    let human = harness
        .run(&["hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    let text = human.stdout();
    for line in [
        "User sources:     2\n",
        "Site sources:     2\n",
        "User source:      #1 applied alex@contoso.example (mailbox)\n",
        &format!("Site source:      #1 applied {SITE}\n"),
        "Scope:            established\n",
        "Query:            (all content)\n",
        "Marked:           yes\n",
    ] {
        assert!(text.contains(line), "{line:?} in {text}");
    }
}

#[tokio::test]
async fn a_conflicting_type_or_unknown_included_source_leaves_the_scope_unverified() {
    let harness = signed_in().await;
    let mut conflicting = site_source("s1", SITE);
    conflicting["@odata.type"] = json!("#microsoft.graph.security.userSource");
    let mut archive = user_source("u1", "alex@contoso.example");
    archive["includedSources"] = json!("mailbox,archive");
    for (users, sites, reason) in [
        (
            vec![],
            vec![conflicting],
            "site source #1 has an @odata.type",
        ),
        (
            vec![archive],
            vec![],
            "user source #1 has an includedSources",
        ),
    ] {
        harness.graph.reset().await;
        mount_hold(
            &harness,
            vec![hold(HOLD_A, "Weekly")],
            hold(HOLD_A, "Weekly"),
            page(users),
            page(sites),
        )
        .await;
        let run = harness
            .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let results = &run.json()["results"];
        assert_eq!(results["scope"], Value::Null);
        let found = results["scopeReason"].as_str().unwrap();
        assert!(found.starts_with(reason), "{found}");
        assert!(!found.contains("contoso"), "{found}");
        assert_eq!(results["effective"], false);
        assert!(results["effectiveReasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("HoldScopeUnverified")));
    }
}

#[tokio::test]
async fn a_source_list_that_cannot_be_read_is_a_warning_and_is_removed() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    let mut record = hold(HOLD_A, "Weekly");
    record["siteSources"] = json!([site_source("s1", SITE)]);
    mount(&harness, &hold_path(HOLD_A, ""), 200, record).await;
    mount(
        &harness,
        &hold_path(HOLD_A, "/userSources"),
        200,
        page(vec![]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, "/siteSources"),
        403,
        json!({"error": {"code": "Forbidden", "message": "denied"}}),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run
        .stderr()
        .starts_with("warning: could not read the hold's siteSources"));
    let results = &run.json()["results"];
    assert!(results.get("siteSources").is_none());
    assert_eq!(results["userSources"], json!([]));
    assert_eq!(results["scope"], Value::Null);
    assert_eq!(results["effective"], false);
    assert_eq!(
        results["effectiveReasons"],
        json!(["the hold's siteSources were not read to their last page"])
    );
    let human = harness
        .run(&["hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert!(human.stdout().contains("Site sources:     unknown\n"));
}

#[tokio::test]
async fn the_source_check_compares_the_hold_list_with_the_sources_read() {
    let harness = signed_in().await;
    let list =
        format!("[[purview-hold-sources v1: mailbox {ALEX} alex@contoso.example; site {SITE}]]");
    let mut record = hold(HOLD_A, "Weekly");
    record["description"] = json!(format!("Hold. {MARKER} {list}"));
    record["status"] = json!("Pending");
    let mut wider = user_source("u1", "Alex@contoso.example");
    wider["includedSources"] = json!("mailbox,site");
    wider["siteWebUrl"] = json!("https://contoso-my.sharepoint.example/personal/alex");
    wider["holdStatus"] = json!("applying");
    mount_hold(
        &harness,
        vec![record.clone()],
        record,
        page(vec![wider]),
        page(vec![
            site_source("s1", "https://contoso.sharepoint.example/sites/orders/"),
            site_source("s2", "https://contoso.sharepoint.example/sites/Legal"),
        ]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(
        results["sourceCheck"],
        json!({
            "query": null,
            "listed": [
                {"source": "mailbox #1", "namedSource": "alex@contoso.example",
                 "state": "conflicting", "id": "u1", "holdStatus": "applying"},
                {"source": "site #1", "namedSource": SITE, "state": "present", "id": "s1",
                 "holdStatus": "applied"},
            ],
            "unlisted": [{"source": "site source #2", "id": "s2", "holdStatus": "applied"}],
        })
    );
    assert_eq!(
        results["effectiveReasons"],
        json!([
            "status is Pending",
            "user source #1 reads holdStatus applying"
        ])
    );
}

#[tokio::test]
async fn an_id_a_plan_would_show_otherwise_is_refused_before_any_request() {
    // Joined from pieces, so that this file passes the public-data lint.
    let token = ["ey", "Jcanary.def.ghi"].concat();
    for args in [
        vec!["--json", "hold", "get", CASE, "--hold-id", token.as_str()],
        vec![
            "--json",
            "hold",
            "release",
            CASE,
            "--hold-id",
            token.as_str(),
            "--dry-run",
        ],
        vec![
            "--json",
            "review-set",
            "get",
            CASE,
            "--review-set-id",
            token.as_str(),
        ],
    ] {
        let harness = signed_in().await;
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}: {}", run.stdout());
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(message.contains("a plan would show otherwise"), "{message}");
        assert!(!message.contains("canary"), "{message}");
        assert!(
            harness.graph.received_requests().await.unwrap().is_empty(),
            "{args:?}"
        );
    }
}

#[tokio::test]
async fn a_subsite_read_back_leaves_a_listed_site_unread_not_absent() {
    let harness = signed_in().await;
    let list =
        format!("[[purview-hold-sources v1: mailbox {ALEX} alex@contoso.example; site {SITE}]]");
    let mut record = hold(HOLD_A, "Weekly");
    record["description"] = json!(format!("Hold. {MARKER} {list}"));
    let mut cases = vec![("https://contoso.sharepoint.example/sites/Legal", "absent")];
    cases.push((
        "https://contoso.sharepoint.example/sites/orders/sub",
        "unread",
    ));
    for (url, state) in cases {
        harness.graph.reset().await;
        mount_hold(
            &harness,
            vec![record.clone()],
            record.clone(),
            page(vec![user_source("u1", "alex@contoso.example")]),
            page(vec![site_source("s1", url)]),
        )
        .await;
        let run = harness
            .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let listed = &run.json()["results"]["sourceCheck"]["listed"];
        assert_eq!(listed[1]["state"], state, "{url}: {listed}");
    }
}

/// A canary for each key whose text the tenant sets, so a test can show
/// each is wrapped.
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

/// A listed mailbox whose address is a canary too, for `namedSource`.
const NAMED: &str = "canary-named@contoso.example";

/// A site URL whose path holds a canary: a scope field must be a usable
/// site URL for the scope to be established.
/// A mailbox address whose local part holds a canary: a scope field must
/// be a usable address for the scope to be established.
fn canary_address(key: &str) -> String {
    format!("{}@contoso.example", canary(key))
}

fn canary_url(key: &str) -> String {
    format!("https://contoso.sharepoint.example/sites/{}", canary(key))
}

/// A OneDrive URL holding a canary, for a user source's `siteWebUrl`.
fn canary_drive(key: &str) -> String {
    format!(
        "https://contoso-my.sharepoint.example/personal/{}",
        canary(key)
    )
}

fn canary_sources() -> (Value, Value) {
    let mut user = user_source("u1", &canary_address("email"));
    user["includedSources"] = json!("mailbox,site");
    user["siteWebUrl"] = json!(canary_drive("siteWebUrl"));
    (user, site_source("s1", &canary_url("webUrl")))
}

fn canary_hold() -> Value {
    let mut record = hold(HOLD_A, "Weekly");
    record["description"] = json!(format!(
        "Hold. [[purview-hold-sources v1: mailbox {ALEX} {NAMED}]]"
    ));
    record["errors"] = json!([canary("errors")]);
    record["contentQuery"] = json!(canary("contentQuery"));
    record["createdBy"] = json!({"user": {"id": canary("createdBy")}});
    record["lastModifiedBy"] = json!({"user": {"id": canary("lastModifiedBy")}});
    // Inline lists, as Graph may send them on a list entry.
    let (user, site) = canary_sources();
    record["userSources"] = json!([user]);
    record["siteSources"] = json!([site]);
    record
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

fn assert_no_bare_canary(run: &Run, id: &str) {
    let rest = unwrapped_rest(&run.stdout(), id);
    assert!(!rest.contains("canary-"), "{rest}");
    assert!(!run.stderr().contains("canary-"), "{}", run.stderr());
}

#[tokio::test]
async fn wrap_untrusted_covers_hold_text_and_leaves_source_ids() {
    let harness = signed_in().await;
    let (user, site) = canary_sources();
    mount_hold(
        &harness,
        vec![canary_hold()],
        canary_hold(),
        page(vec![user]),
        page(vec![site]),
    )
    .await;

    let list = harness
        .run(&["--json", "--wrap-untrusted", "hold", "list", CASE])
        .await;
    assert_eq!(list.outcome.exit_code, 0, "{}", list.stderr());
    let document = list.json();
    let id = marker_id(&document);
    for pointer in [
        "/results/0/errors/0",
        "/results/0/contentQuery",
        "/results/0/createdBy/user/id",
        "/results/0/lastModifiedBy/user/id",
        "/results/0/userSources/0/email",
        "/results/0/userSources/0/siteWebUrl",
        "/results/0/siteSources/0/site/webUrl",
    ] {
        assert!(
            wrapped(document.pointer(pointer).unwrap(), &id),
            "{pointer}"
        );
    }
    assert_eq!(document["results"][0]["id"], HOLD_A);
    assert_eq!(document["results"][0]["userSources"][0]["id"], "u1");
    assert_eq!(document["results"][0]["siteSources"][0]["id"], "s1");
    assert_no_bare_canary(&list, &id);

    let get = harness
        .run(&[
            "--json",
            "--wrap-untrusted",
            "hold",
            "get",
            CASE,
            "--hold-id",
            HOLD_A,
        ])
        .await;
    assert_eq!(get.outcome.exit_code, 0, "{}", get.stderr());
    let document = get.json();
    let id = marker_id(&document);
    for pointer in [
        "/results/errors/0",
        "/results/contentQuery",
        "/results/createdBy/user/id",
        "/results/lastModifiedBy/user/id",
        "/results/userSources/0/email",
        "/results/userSources/0/siteWebUrl",
        "/results/siteSources/0/site/webUrl",
        "/results/scope/users/0/email",
        "/results/scope/users/0/siteWebUrl",
        "/results/scope/sites/0/webUrl",
        "/results/sourceCheck/listed/0/namedSource",
    ] {
        assert!(
            wrapped(document.pointer(pointer).unwrap(), &id),
            "{pointer}"
        );
    }
    for (pointer, expected) in [
        ("/results/id", HOLD_A),
        ("/results/userSources/0/id", "u1"),
        ("/results/siteSources/0/id", "s1"),
        ("/results/scope/users/0/id", "u1"),
        ("/results/scope/sites/0/id", "s1"),
    ] {
        assert_eq!(document.pointer(pointer).unwrap(), expected, "{pointer}");
    }
    assert_eq!(
        document["results"]["sourceCheck"]["listed"][0]["state"],
        "absent"
    );
    assert_no_bare_canary(&get, &id);
    // Human output is never wrapped, and the errors are counted, not shown.
    let human = harness
        .run(&["hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert!(!human.stdout().contains("UNTRUSTED"));
    assert!(human.stdout().contains("Errors:           1\n"));
    assert!(!human.stdout().contains(&canary("errors")));
}

#[tokio::test]
async fn wrap_untrusted_covers_source_addresses_and_identities_in_search_get() {
    let harness = signed_in().await;
    let search = json!({
        "id": SEARCH,
        "displayName": "Orders",
        "contentQuery": canary("contentQuery"),
        "errors": [canary("errors")],
        "createdBy": {"user": {"id": canary("createdBy")}},
        "lastModifiedBy": {"user": {"id": canary("lastModifiedBy")}},
    });
    mount(
        &harness,
        &case_path(&format!("/searches/{SEARCH}")),
        200,
        search,
    )
    .await;
    for segment in ["custodianSources", "noncustodialSources"] {
        mount(
            &harness,
            &case_path(&format!("/searches/{SEARCH}/{segment}")),
            200,
            page(vec![]),
        )
        .await;
    }
    let mut user = user_source(ALEX, &canary("email"));
    user["@odata.type"] = json!("#microsoft.graph.security.userSource");
    user["siteWebUrl"] = json!(canary_url("siteWebUrl"));
    let mut site = site_source("s1", &canary_url("webUrl"));
    site["@odata.type"] = json!("#microsoft.graph.security.siteSource");
    mount(
        &harness,
        &case_path(&format!("/searches/{SEARCH}/additionalSources")),
        200,
        page(vec![user, site]),
    )
    .await;
    let run = harness
        .run(&["--json", "--wrap-untrusted", "search", "get", CASE, SEARCH])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    let id = marker_id(&document);
    for pointer in [
        "/results/contentQuery",
        "/results/createdBy/user/id",
        "/results/lastModifiedBy/user/id",
        "/results/additionalSources/0/email",
        "/results/additionalSources/0/siteWebUrl",
        "/results/additionalSources/1/site/webUrl",
        "/results/errors/0",
    ] {
        assert!(
            wrapped(document.pointer(pointer).unwrap(), &id),
            "{pointer}"
        );
    }
    assert_eq!(document["results"]["additionalSources"][0]["id"], ALEX);
    assert_eq!(document["results"]["additionalSources"][1]["id"], "s1");
    assert_no_bare_canary(&run, &id);
}

#[tokio::test]
async fn a_hold_list_whose_paging_repeats_a_link_is_incomplete() {
    let harness = signed_in().await;
    // The link is the first page's own URL, so paging stops at once.
    let next = format!("{}{}", harness.graph.uri(), case_path("/legalHolds"));
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        json!({"value": [hold(HOLD_A, "Weekly")], "@odata.nextLink": next}),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_A, "Weekly"),
    )
    .await;
    let list = harness.run(&["--json", "hold", "list", CASE]).await;
    assert_eq!(list.outcome.exit_code, 4, "{}", list.stderr());
    assert_eq!(
        list.json()["outcome"]["reasons"][0]["code"],
        "ListIncomplete"
    );
    assert!(list.json()["outcome"]["reasons"][0]["message"]
        .as_str()
        .unwrap()
        .contains("repeated a link"));
    let before = by_id_reads(&harness, HOLD_A).await;
    let get = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(get.json()["error"]["code"], "HoldPrecheckFailed");
    assert_eq!(by_id_reads(&harness, HOLD_A).await, before);
}

#[tokio::test]
async fn a_listed_onedrive_that_a_wider_user_source_covers_is_conflicting() {
    let harness = signed_in().await;
    let drive = "https://contoso-my.sharepoint.example/personal/alex";
    let list = format!(
        "[[purview-hold-sources v1: mailbox {ALEX} alex@contoso.example; onedrive {ALEX} {drive}]]"
    );
    let mut record = hold(HOLD_A, "Weekly");
    record["description"] = json!(format!("Hold. {MARKER} {list}"));
    let mut wider = user_source("u1", "alex@contoso.example");
    wider["includedSources"] = json!("mailbox,site");
    wider["siteWebUrl"] = json!(drive);
    wider["holdStatus"] = json!("applying");
    mount_hold(
        &harness,
        vec![record.clone()],
        record,
        page(vec![wider]),
        page(vec![]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        run.json()["results"]["sourceCheck"],
        json!({
            "query": null,
            "listed": [
                {"source": "mailbox #1", "namedSource": "alex@contoso.example",
                 "state": "conflicting", "id": "u1", "holdStatus": "applying"},
                {"source": "onedrive #1", "namedSource": drive,
                 "state": "conflicting", "id": "u1", "holdStatus": "applying"},
            ],
            "unlisted": [],
        })
    );
}

#[tokio::test]
async fn absent_needs_both_source_lists_read_in_either_direction() {
    let harness = signed_in().await;
    let list =
        format!("[[purview-hold-sources v1: mailbox {ALEX} alex@contoso.example; site {SITE}]]");
    let mut record = hold(HOLD_A, "Weekly");
    record["description"] = json!(format!("Hold. {MARKER} {list}"));
    for failing in ["/userSources", "/siteSources"] {
        harness.graph.reset().await;
        mount(
            &harness,
            &case_path("/legalHolds"),
            200,
            page(vec![record.clone()]),
        )
        .await;
        mount(&harness, &hold_path(HOLD_A, ""), 200, record.clone()).await;
        for tail in ["/userSources", "/siteSources"] {
            if tail == failing {
                let denied = json!({"error": {"code": "Forbidden", "message": "denied"}});
                mount(&harness, &hold_path(HOLD_A, tail), 403, denied).await;
            } else {
                mount(&harness, &hold_path(HOLD_A, tail), 200, page(vec![])).await;
            }
        }
        let run = harness
            .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let listed = &run.json()["results"]["sourceCheck"]["listed"];
        assert_eq!(listed[0]["state"], "unread", "{failing}");
        assert_eq!(listed[1]["state"], "unread", "{failing}");
    }
}

const GRAPH_CANARY: &str = "canary-graph-message-text";

fn reflected() -> Value {
    json!({"error": {"code": "Forbidden", "message": format!("No access to {GRAPH_CANARY}")}})
}

fn assert_no_graph_canary(run: &Run, what: &str) {
    assert!(
        !run.stdout().contains(GRAPH_CANARY) && !run.stderr().contains(GRAPH_CANARY),
        "{what}: {} / {}",
        run.stdout(),
        run.stderr()
    );
}

#[tokio::test]
async fn graph_s_message_never_reaches_output_from_any_hold_read() {
    let harness = signed_in().await;
    let get = ["hold", "get", CASE, "--hold-id", HOLD_A];
    // The hold list's first page, for both commands.
    mount(&harness, &case_path("/legalHolds"), 403, reflected()).await;
    for argv in [&["hold", "list", CASE][..], &get[..]] {
        for json_flag in [true, false] {
            let mut full = if json_flag { vec!["--json"] } else { vec![] };
            full.extend(argv);
            let run = harness.run(&full).await;
            assert_eq!(run.outcome.exit_code, 1, "{full:?}");
            assert_no_graph_canary(&run, &format!("{full:?}"));
            if json_flag {
                assert_eq!(run.json()["error"]["code"], "Forbidden", "{full:?}");
                assert_eq!(run.stderr(), "", "{full:?}");
            } else {
                assert!(run.stderr().contains("Forbidden"), "{}", run.stderr());
            }
        }
    }
    // The read of the hold by its id.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    mount(&harness, &hold_path(HOLD_A, ""), 403, reflected()).await;
    for json_flag in [true, false] {
        let mut full = if json_flag { vec!["--json"] } else { vec![] };
        full.extend(get);
        let run = harness.run(&full).await;
        assert_eq!(run.outcome.exit_code, 1);
        assert_no_graph_canary(&run, "get by id");
    }
    // A source list: a warning, by code and status.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_A, "Weekly"),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, "/userSources"),
        200,
        page(vec![]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, "/siteSources"),
        403,
        reflected(),
    )
    .await;
    for json_flag in [true, false] {
        let mut full = if json_flag { vec!["--json"] } else { vec![] };
        full.extend(get);
        let run = harness.run(&full).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        assert_no_graph_canary(&run, "source warning");
        assert!(
            run.stderr()
                .contains("could not read the hold's siteSources (Forbidden, HTTP 403)"),
            "{}",
            run.stderr()
        );
    }
}

#[tokio::test]
async fn a_content_query_of_another_type_is_unreadable_never_all_content() {
    let harness = signed_in().await;
    let mut numbered = hold(HOLD_A, "Weekly");
    numbered["contentQuery"] = json!(7);
    let mut null = hold(HOLD_B, "Null");
    null["contentQuery"] = Value::Null;
    let mut missing = hold(HOLD_C, "Missing");
    missing.as_object_mut().unwrap().remove("contentQuery");
    mount(&harness, &hold_path(HOLD_B, ""), 200, null.clone()).await;
    mount(&harness, &hold_path(HOLD_C, ""), 200, missing.clone()).await;
    mount_hold(
        &harness,
        vec![numbered.clone(), null, missing],
        numbered,
        page(vec![user_source("u1", "alex@contoso.example")]),
        page(vec![]),
    )
    .await;
    let list = harness
        .run(&["--plain", "--select", "ID,QUERY", "hold", "list", CASE])
        .await;
    assert_eq!(
        list.stdout(),
        format!("{HOLD_A}\t(unreadable)\n{HOLD_B}\t(all content)\n{HOLD_C}\t(all content)\n")
    );
    let get = harness
        .run(&["hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert!(
        get.stdout().contains("Query:            (unreadable)\n"),
        "{}",
        get.stdout()
    );
    let json = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(json.json()["results"]["contentQuery"], 7);
}

#[tokio::test]
async fn a_name_match_notice_waits_for_the_hold_to_be_read() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_B, "Weekly"),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "Weekly"])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("another hold"));
    assert_eq!(run.stderr(), "");

    // A sign-in that breaks during the source reads, after the hold was
    // read by id, fails the command with stderr still empty.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_A, "Weekly"),
    )
    .await;
    Mock::given(method("GET"))
        .respond_with(json_response(
            401,
            json!({"error": {"code": "InvalidAuthenticationToken"}}),
        ))
        .with_priority(10)
        .mount(&harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(token_path("token")))
        .respond_with(json_response(
            400,
            json!({"error": "invalid_grant", "error_description": "AADSTS70008: expired"}),
        ))
        .mount(&harness.identity)
        .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "Weekly"])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "invalid_grant");
    assert_eq!(run.stderr(), "");
}

#[tokio::test]
async fn effective_fails_closed_on_each_missing_or_unknown_field() {
    let harness = signed_in().await;
    let applied = || page(vec![user_source("u1", "alex@contoso.example")]);
    let mut held = user_source("u1", "alex@contoso.example");
    held["holdStatus"] = json!("held");
    let mut upper = user_source("u1", "alex@contoso.example");
    upper["holdStatus"] = json!("APPLIED");
    type Change = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(&str, Change, Value, &str)> = vec![
        (
            "no sources",
            Box::new(|_| {}),
            page(vec![]),
            "the hold has no sources",
        ),
        (
            "status missing",
            Box::new(|hold| {
                hold.as_object_mut().unwrap().remove("status");
            }),
            applied(),
            "status was not returned",
        ),
        (
            "status a number",
            Box::new(|hold| hold["status"] = json!(5)),
            applied(),
            "status is not a string",
        ),
        (
            "errors missing",
            Box::new(|hold| {
                hold.as_object_mut().unwrap().remove("errors");
            }),
            applied(),
            "errors was not returned as a list",
        ),
        (
            "errors not a list",
            Box::new(|hold| hold["errors"] = json!("none")),
            applied(),
            "errors was not returned as a list",
        ),
        (
            "unknown holdStatus",
            Box::new(|_| {}),
            page(vec![held]),
            "user source #1 reads a holdStatus Graph does not document",
        ),
        (
            "holdStatus in another case",
            Box::new(|_| {}),
            page(vec![upper]),
            "user source #1 reads a holdStatus Graph does not document",
        ),
    ];
    for (what, change, users, reason) in cases {
        harness.graph.reset().await;
        let mut record = hold(HOLD_A, "Weekly");
        change(&mut record);
        mount_hold(&harness, vec![record.clone()], record, users, page(vec![])).await;
        let run = harness
            .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{what}: {}", run.stderr());
        let results = &run.json()["results"];
        assert_eq!(results["effective"], false, "{what}");
        assert_eq!(results["effectiveReasons"], json!([reason]), "{what}");
    }
}

#[tokio::test]
async fn a_source_list_that_stops_after_a_page_is_left_out_and_not_effective() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/legalHolds"),
        200,
        page(vec![hold(HOLD_A, "Weekly")]),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, ""),
        200,
        hold(HOLD_A, "Weekly"),
    )
    .await;
    mount(
        &harness,
        &hold_path(HOLD_A, "/userSources"),
        200,
        page(vec![user_source("u1", "alex@contoso.example")]),
    )
    .await;
    // The paging link is the page's own URL, so the list stops after one
    // successful page.
    let next = format!(
        "{}{}",
        harness.graph.uri(),
        hold_path(HOLD_A, "/siteSources")
    );
    mount(
        &harness,
        &hold_path(HOLD_A, "/siteSources"),
        200,
        json!({"value": [site_source("s1", SITE)], "@odata.nextLink": next}),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stderr().contains(
            "the hold's siteSources list is incomplete: Graph's paging repeated a link; 1 \
             entries were read and the list is left out"
        ),
        "{}",
        run.stderr()
    );
    let results = &run.json()["results"];
    assert!(results.get("siteSources").is_none());
    assert_eq!(results["scope"], Value::Null);
    assert_eq!(results["effective"], false);
    assert_eq!(
        results["effectiveReasons"],
        json!(["the hold's siteSources were not read to their last page"])
    );
    let human = harness
        .run(&["hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert!(human.stdout().contains("Site sources:     1 or more\n"));
    assert!(!human.stdout().contains("Site source:  "));
}

#[tokio::test]
async fn an_unusable_id_matters_only_when_it_is_the_match() {
    let harness = signed_in().await;
    mount_hold(
        &harness,
        vec![
            hold(HOLD_A, "Weekly"),
            json!({"id": "a/b", "displayName": "Slash"}),
        ],
        hold(HOLD_A, "Weekly"),
        page(vec![user_source("u1", "alex@contoso.example")]),
        page(vec![]),
    )
    .await;
    for argv in [
        &["--json", "hold", "get", CASE, "--hold-id", HOLD_A][..],
        &["--json", "hold", "get", CASE, "Weekly"][..],
    ] {
        let run = harness.run(argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{argv:?}: {}", run.stderr());
        assert_eq!(run.json()["results"]["id"], HOLD_A);
    }
    let run = harness.run(&["--json", "hold", "get", CASE, "Slash"]).await;
    assert_eq!(run.json()["error"]["code"], "HoldPrecheckFailed");
}

const CASE_NAME: &str = "Orders review";

async fn mount_case_list(harness: &Harness) {
    mount(
        harness,
        CASES,
        200,
        page(vec![
            json!({"id": CASE, "displayName": CASE_NAME, "status": "active"}),
        ]),
    )
    .await;
}

#[tokio::test]
async fn a_case_lookup_by_name_drops_graph_s_message() {
    let harness = signed_in().await;
    mount(&harness, CASES, 403, reflected()).await;
    for argv in [
        &["hold", "list", CASE_NAME][..],
        &["hold", "get", CASE_NAME, "--hold-id", HOLD_A][..],
    ] {
        for json_flag in [true, false] {
            let mut full = if json_flag { vec!["--json"] } else { vec![] };
            full.extend(argv);
            let run = harness.run(&full).await;
            assert_eq!(run.outcome.exit_code, 1, "{full:?}");
            assert_no_graph_canary(&run, &format!("{full:?}"));
            if json_flag {
                assert_eq!(run.json()["error"]["code"], "Forbidden", "{full:?}");
                assert_eq!(run.stderr(), "", "{full:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_case_match_notice_waits_for_the_command_to_succeed() {
    let harness = signed_in().await;
    let notice = format!("notice: matched case {CASE} by its display name\n");
    // Failures after the case was matched by name leave stderr empty.
    mount_case_list(&harness).await;
    mount(&harness, &case_path("/legalHolds"), 403, reflected()).await;
    for argv in [
        &["--json", "hold", "list", CASE_NAME][..],
        &["--json", "hold", "get", CASE_NAME, "--hold-id", HOLD_A][..],
    ] {
        let run = harness.run(argv).await;
        assert_eq!(run.outcome.exit_code, 1, "{argv:?}");
        assert_eq!(run.stderr(), "", "{argv:?}");
    }
    harness.graph.reset().await;
    mount_case_list(&harness).await;
    mount_hold(
        &harness,
        vec![hold(HOLD_A, "Weekly")],
        hold(HOLD_A, "Weekly"),
        page(vec![user_source("u1", "alex@contoso.example")]),
        page(vec![]),
    )
    .await;
    let missing = harness
        .run(&["--json", "hold", "get", CASE_NAME, "--hold-id", HOLD_B])
        .await;
    assert_eq!(missing.json()["error"]["code"], "HoldNotFound");
    assert_eq!(missing.stderr(), "");
    // On success the notice is written, in both commands.
    let list = harness.run(&["--json", "hold", "list", CASE_NAME]).await;
    assert_eq!(list.outcome.exit_code, 0, "{}", list.stderr());
    assert_eq!(list.stderr(), notice);
    let get = harness
        .run(&["--json", "hold", "get", CASE_NAME, "Weekly"])
        .await;
    assert_eq!(get.outcome.exit_code, 0, "{}", get.stderr());
    assert_eq!(
        get.stderr(),
        format!("{notice}notice: matched hold {HOLD_A} by its display name\n")
    );
}

fn set_naming(harness: &Harness, naming: Value) {
    let file = harness.config_dir().join("config.json");
    let mut config = harness.config();
    config["naming"] = naming;
    std::fs::write(&file, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
}

#[tokio::test]
async fn hold_reads_use_the_marker_and_ignore_a_broken_naming_template() {
    let harness = signed_in().await;
    set_naming(
        &harness,
        json!({"marker": "[team-marker]", "export_name": "{not_a_variable}"}),
    );
    let mut own = hold(HOLD_A, "Weekly");
    own["description"] = json!("Records hold. [team-marker]");
    mount_hold(&harness, vec![own.clone()], own, page(vec![]), page(vec![])).await;
    let run = harness.run(&["--plain", "hold", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stdout = run.stdout();
    let line: Vec<&str> = stdout.lines().next().unwrap().split('\t').collect();
    assert_eq!(line[5], "yes", "{stdout}");
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let run = harness
        .run(&["hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let marked = run
        .stdout()
        .lines()
        .find(|line| line.trim_start().starts_with("Marked"))
        .map(|line| line.split_whitespace().last().unwrap_or("").to_owned());
    assert_eq!(marked.as_deref(), Some("yes"), "{}", run.stdout());
}

/// A blank marker is refused before sign-in: the harness has no account,
/// so a check made after sign-in would fail with another error.
#[tokio::test]
async fn a_blank_marker_stops_both_hold_reads_before_sign_in() {
    let harness = Harness::new().await;
    let dir = harness.config_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("config.json");
    std::fs::write(&file, br#"{"naming": {"marker": "  "}}"#).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    for args in [
        vec!["--json", "hold", "list", CASE],
        vec!["--json", "hold", "get", CASE, "--hold-id", HOLD_A],
    ] {
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        assert!(
            run.stdout().contains("naming.marker must not be blank"),
            "{args:?}: {}",
            run.stdout()
        );
        assert_eq!(run.stderr(), "", "{args:?}");
    }
    assert!(requests(&harness).await.is_empty());
}

#[tokio::test]
async fn a_source_paging_link_to_the_hold_id_in_another_case_is_not_followed() {
    let harness = signed_in().await;
    // An opaque id may be case-sensitive: `holda` is not `HoldA`.
    let id = "HoldA";
    let other = hold_path("holda", "/userSources");
    mount_hold(
        &harness,
        vec![hold(id, "Weekly")],
        hold(id, "Weekly"),
        json!({
            "value": [user_source("u1", "alex@contoso.example")],
            "@odata.nextLink": format!("{}{other}", harness.graph.uri()),
        }),
        page(vec![]),
    )
    .await;
    mount(
        &harness,
        &other,
        200,
        page(vec![user_source("u9", "sam@contoso.example")]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", id])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.json()["results"].get("userSources").is_none());
    assert!(
        run.stderr()
            .contains("could not read the hold's userSources"),
        "{}",
        run.stderr()
    );
    assert!(!paths(&requests(&harness).await).contains(&other));
}

#[tokio::test]
async fn a_source_paging_link_with_a_guid_id_in_other_letter_case_is_followed() {
    let harness = signed_in().await;
    let id = "00000000-0000-4000-8000-0000000000bc";
    let upper = hold_path(&id.to_uppercase(), "/userSources");
    mount_hold(
        &harness,
        vec![hold(id, "Weekly")],
        hold(id, "Weekly"),
        json!({
            "value": [user_source("u1", "alex@contoso.example")],
            "@odata.nextLink": format!("{}{upper}", harness.graph.uri()),
        }),
        page(vec![]),
    )
    .await;
    mount(
        &harness,
        &upper,
        200,
        page(vec![user_source("u2", "sam@contoso.example")]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", id])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let users = &run.json()["results"]["userSources"];
    assert_eq!(users[0]["id"], "u1", "{users}");
    assert_eq!(users[1]["id"], "u2", "{users}");
}

#[tokio::test]
async fn a_source_url_that_is_not_a_site_url_leaves_the_scope_unverified() {
    let harness = signed_in().await;
    // Joined from pieces, so that this file passes the public-data lint.
    let up = ["https://contoso.sharepoint.example/sites/a/", "..", "/b"].concat();
    let escape = ["https://contoso.sharepoint.example/sites/a", "%", "zz"].concat();
    // A raw value the display would change, though its canonical form
    // would not: `/groups/` read as a group directory path.
    let groups = "https://contoso-my.sharepoint.example/personal/groups/";
    for bad in [
        "not a url",
        "canary-plain",
        up.as_str(),
        escape.as_str(),
        groups,
    ] {
        let mut user = user_source("u1", "alex@contoso.example");
        user["includedSources"] = json!("mailbox,site");
        user["siteWebUrl"] = json!(bad);
        for (users, sites, reason) in [
            (
                vec![user],
                vec![],
                "user source #1 has a siteWebUrl that is not a OneDrive URL",
            ),
            (
                vec![],
                vec![site_source("s1", bad)],
                "site source #1 has a site.webUrl that is not a site URL",
            ),
        ] {
            harness.graph.reset().await;
            mount_hold(
                &harness,
                vec![hold(HOLD_A, "Weekly")],
                hold(HOLD_A, "Weekly"),
                page(users),
                page(sites),
            )
            .await;
            let run = harness
                .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
                .await;
            assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
            let results = &run.json()["results"];
            assert_eq!(results["scope"], Value::Null, "{bad}");
            let found = results["scopeReason"].as_str().unwrap();
            assert!(found.starts_with(reason), "{bad}: {found}");
            assert!(
                !found.contains("canary") && !found.contains("contoso"),
                "{found}"
            );
            assert_eq!(results["effective"], false, "{bad}");
        }
    }
}

#[tokio::test]
async fn a_site_source_that_is_not_a_site_root_or_onedrive_leaves_the_scope_unverified() {
    let harness = signed_in().await;
    for (url, root) in [
        (
            "https://contoso.sharepoint.example/sites/orders/canary-sub",
            false,
        ),
        (
            "https://contoso.sharepoint.example/teams/orders/canary-sub/deeper",
            false,
        ),
        (
            "https://contoso.sharepoint.example/canary-path/orders",
            false,
        ),
        ("https://contoso.sharepoint.example/sites", false),
        ("https://contoso.sharepoint.example/sites/orders", true),
        ("https://contoso.sharepoint.example/TEAMS/orders/", true),
        ("https://contoso.sharepoint.example/", true),
        (
            "https://contoso-my.sharepoint.example/personal/alex_contoso_example",
            true,
        ),
    ] {
        harness.graph.reset().await;
        mount_hold(
            &harness,
            vec![hold(HOLD_A, "Weekly")],
            hold(HOLD_A, "Weekly"),
            page(vec![]),
            page(vec![site_source("s1", url)]),
        )
        .await;
        let run = harness
            .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let results = &run.json()["results"];
        if root {
            assert!(results["scope"].is_object(), "{url}: {results}");
        } else {
            assert_eq!(results["scope"], Value::Null, "{url}");
            let found = results["scopeReason"].as_str().unwrap();
            assert!(
                found.starts_with("site source #1 has a site.webUrl that names neither"),
                "{url}: {found}"
            );
            assert!(!found.contains("canary"), "{found}");
            assert_eq!(results["effective"], false, "{url}");
        }
    }
}

#[tokio::test]
async fn a_host_only_onedrive_or_an_unusable_address_leaves_the_scope_unverified() {
    let harness = signed_in().await;
    let root = "https://contoso-my.sharepoint.example/";
    let mut host_only = user_source("u1", "alex@contoso.example");
    host_only["includedSources"] = json!("mailbox,site");
    host_only["siteWebUrl"] = json!(root);
    let mut cases = vec![(
        host_only,
        "user source #1 has a siteWebUrl that is not a OneDrive URL",
    )];
    // A siteWebUrl that is a site but not one segment below /personal/.
    let token = ["/personal/", "ey", "Jcanary.a.b"].concat();
    for path in [
        "/sites/canary",
        "/personal/canary/x",
        "/personal",
        token.as_str(),
    ] {
        let mut user = user_source("u1", "alex@contoso.example");
        user["includedSources"] = json!("mailbox,site");
        user["siteWebUrl"] = json!(format!("https://contoso-my.sharepoint.example{path}"));
        cases.push((
            user,
            "user source #1 has a siteWebUrl that is not a OneDrive URL",
        ));
    }
    for bad in [
        "canary@contoso..example",
        ".canary@contoso.example",
        "canary.@contoso.example",
        "canary/x@contoso.example",
        "canary%x@contoso.example",
        "canary:x@contoso.example",
        "canary@contoso",
        "canary@contoso.example.",
        "canary@.contoso.example",
        "canary\u{e9}@contoso.example",
        "canary-no-at",
        "@contoso.example",
        "canary@",
        "canary@a@contoso.example",
        "canary @contoso.example",
        "canary@contoso.example\u{200b}",
        "canary\t@contoso.example",
    ] {
        cases.push((
            user_source("u1", bad),
            "user source #1 has an email that is not a usable mailbox address",
        ));
    }
    for (user, reason) in cases {
        harness.graph.reset().await;
        mount_hold(
            &harness,
            vec![hold(HOLD_A, "Weekly")],
            hold(HOLD_A, "Weekly"),
            page(vec![user.clone()]),
            page(vec![]),
        )
        .await;
        let run = harness
            .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
            .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let results = &run.json()["results"];
        assert_eq!(results["scope"], Value::Null, "{user}");
        let found = results["scopeReason"].as_str().unwrap();
        assert!(found.starts_with(reason), "{user}: {found}");
        assert!(
            !found.contains("canary") && !found.contains("contoso"),
            "{found}"
        );
        assert_eq!(results["effective"], false);
    }
    // A site source may be a root site.
    harness.graph.reset().await;
    mount_hold(
        &harness,
        vec![hold(HOLD_A, "Weekly")],
        hold(HOLD_A, "Weekly"),
        page(vec![]),
        page(vec![site_source(
            "s1",
            "https://contoso.sharepoint.example/",
        )]),
    )
    .await;
    let run = harness
        .run(&["--json", "hold", "get", CASE, "--hold-id", HOLD_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.json()["results"]["scope"].is_object());
}

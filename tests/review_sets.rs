//! In-process flows of `review-set list` and `review-set get` through
//! `cli::execute_with`, against a wiremock Graph: the lookup and its id
//! pinning, the saved queries, and the wrapping of tenant text. Both
//! commands only read.

use crate::support;

use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, Request};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const CASE_NAME: &str = "Orders review";
const SET_A: &str = "00000000-0000-4000-8000-000000000081";
const SET_B: &str = "00000000-0000-4000-8000-000000000082";
const SET_C: &str = "00000000-0000-4000-8000-000000000083";
const MARKER: &str = "[created-by:purview-cli]";

fn case_path(tail: &str) -> String {
    format!("{CASES}/{CASE}{tail}")
}

fn set_path(set: &str, tail: &str) -> String {
    case_path(&format!("/reviewSets/{set}{tail}"))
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

fn review_set(id: &str, name: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "description": format!("Orders review set. {MARKER}"),
        "createdDateTime": "2026-01-05T09:00:00Z",
        "createdBy": {"user": {"id": "Alex Wilber", "displayName": "Alex Wilber"}},
    })
}

fn saved_query(id: &str, name: &str, query: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "contentQuery": query,
        "createdDateTime": "2026-01-06T09:00:00Z",
        "createdBy": {"user": {"id": "Alex Wilber"}},
        "lastModifiedBy": {"user": {"id": "Alex Wilber"}},
        "lastModifiedDateTime": "2026-01-06T09:00:00Z",
    })
}

/// Mounts the case's review-set list, one review set read by its id, and
/// its saved queries.
async fn mount_set(harness: &Harness, list: Vec<Value>, record: Value, queries: Value) {
    let id = record["id"].as_str().unwrap().to_owned();
    mount(harness, &case_path("/reviewSets"), 200, page(list)).await;
    mount(harness, &set_path(&id, ""), 200, record).await;
    mount(harness, &set_path(&id, "/queries"), 200, queries).await;
}

async fn requests(harness: &Harness) -> Vec<Request> {
    harness.graph.received_requests().await.unwrap()
}

fn paths(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect()
}

#[tokio::test]
async fn review_set_list_shows_each_set_and_json_keeps_graph_s_records() {
    let harness = signed_in().await;
    let mut portal = review_set(SET_B, "Portal set");
    portal["description"] = json!("Made in the portal");
    let no_id = json!({"displayName": "No id"});
    let list = vec![
        review_set(SET_A, "Orders"),
        portal,
        no_id,
        json!("not an object"),
    ];
    mount(&harness, &case_path("/reviewSets"), 200, page(list.clone())).await;
    let run = harness.run(&["--plain", "review-set", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let lines: Vec<Vec<String>> = run
        .stdout()
        .lines()
        .map(|line| line.split('\t').map(str::to_owned).collect())
        .collect();
    assert_eq!(lines.len(), 3, "{}", run.stdout());
    assert_eq!(lines[0], [SET_A, "Orders", "2026-01-05", "yes"]);
    assert_eq!(lines[1], [SET_B, "Portal set", "2026-01-05", "no"]);
    assert_eq!(lines[2][0], "?");
    assert!(
        run.stderr()
            .contains("1 review set entries in Graph's list are not JSON objects"),
        "{}",
        run.stderr()
    );

    let json = harness.run(&["--json", "review-set", "list", CASE]).await;
    assert_eq!(json.outcome.exit_code, 0);
    assert_eq!(
        json.json(),
        json!({"results": list[..3].to_vec(), "count": 3})
    );
    let select = harness
        .run(&[
            "--plain",
            "--select",
            "ID,MARKED",
            "review-set",
            "list",
            CASE,
        ])
        .await;
    assert_eq!(
        select.stdout().lines().next(),
        Some(format!("{SET_A}\tyes").as_str())
    );
    assert!(requests(&harness)
        .await
        .iter()
        .all(|request| request.method.as_str() == "GET"));
}

#[tokio::test]
async fn a_review_set_list_that_stops_early_exits_4_with_the_pages_read() {
    let harness = signed_in().await;
    let next = format!(
        "{}{}?$skiptoken=2",
        harness.graph.uri(),
        case_path("/reviewSets")
    );
    Mock::given(method("GET"))
        .and(path(case_path("/reviewSets")))
        .and(query_param("$skiptoken", "2"))
        .respond_with(json_response(403, json!({"error": {"code": "Forbidden"}})))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/reviewSets")))
        .respond_with(json_response(
            200,
            json!({"value": [review_set(SET_A, "Orders")], "@odata.nextLink": next}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&["--json", "--results-only", "review-set", "list", CASE])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    assert_eq!(document["count"], 1);
    assert_eq!(document["results"][0]["id"], SET_A);
    assert_eq!(document["outcome"]["code"], "Incomplete");
    assert_eq!(document["outcome"]["reasons"][0]["code"], "ListIncomplete");
    let table = harness.run(&["review-set", "list", CASE]).await;
    assert_eq!(table.outcome.exit_code, 4);
    assert!(table.stdout().contains(SET_A));
    assert!(table.stderr().contains("was not read to its last page"));

    // The lookup of `review-set get` refuses a list that stops early.
    let get = harness
        .run(&[
            "--json",
            "review-set",
            "get",
            CASE,
            "--review-set-id",
            SET_A,
        ])
        .await;
    assert_eq!(get.json()["error"]["code"], "ReviewSetPrecheckFailed");
    assert!(!paths(&requests(&harness).await).contains(&set_path(SET_A, "")));
}

#[tokio::test]
async fn a_review_set_list_whose_paging_repeats_a_link_is_incomplete() {
    let harness = signed_in().await;
    let next = format!("{}{}", harness.graph.uri(), case_path("/reviewSets"));
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        json!({"value": [review_set(SET_A, "Orders")], "@odata.nextLink": next}),
    )
    .await;
    let run = harness.run(&["--json", "review-set", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    assert_eq!(
        run.json()["outcome"]["reasons"][0]["code"],
        "ListIncomplete"
    );
}

#[tokio::test]
async fn one_set_s_id_as_another_s_name_is_ambiguous_by_name_and_exact_by_id() {
    let harness = signed_in().await;
    // SET_B is named with SET_A's id.
    let list = vec![
        review_set(SET_A, "Orders"),
        review_set(SET_B, SET_A),
        review_set(SET_C, "Other"),
    ];
    mount_set(
        &harness,
        list,
        review_set(SET_A, "Orders"),
        page(vec![saved_query("q1", "Invoices", "subject:invoice")]),
    )
    .await;
    let ambiguous = harness
        .run(&["--json", "review-set", "get", CASE, SET_A])
        .await;
    assert_eq!(ambiguous.outcome.exit_code, 1);
    let error = &ambiguous.json()["error"];
    assert_eq!(error["code"], "AmbiguousReviewSet");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains(SET_A) && message.contains(SET_B),
        "{message}"
    );
    assert!(message.contains("created 2026-01-05"), "{message}");
    assert!(!message.contains("Orders"), "{message}");
    assert!(!message.contains(SET_C), "{message}");
    assert!(!paths(&requests(&harness).await).contains(&set_path(SET_A, "")));

    let exact = harness
        .run(&[
            "--json",
            "review-set",
            "get",
            CASE,
            "--review-set-id",
            SET_A,
        ])
        .await;
    assert_eq!(exact.outcome.exit_code, 0, "{}", exact.stderr());
    assert_eq!(exact.stderr(), "");
    let results = &exact.json()["results"];
    assert_eq!(results["id"], SET_A);
    assert_eq!(results["queries"][0]["id"], "q1");
    assert_eq!(results["queries"][0]["contentQuery"], "subject:invoice");
}

#[tokio::test]
async fn review_set_id_never_matches_a_name_and_a_name_match_prints_the_id() {
    let harness = signed_in().await;
    mount_set(
        &harness,
        vec![review_set(SET_A, SET_C)],
        review_set(SET_A, SET_C),
        page(vec![]),
    )
    .await;
    let by_id = harness
        .run(&[
            "--json",
            "review-set",
            "get",
            CASE,
            "--review-set-id",
            SET_C,
        ])
        .await;
    assert_eq!(by_id.json()["error"]["code"], "ReviewSetNotFound");
    assert!(by_id.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("never a name"));

    let by_name = harness
        .run(&["--json", "review-set", "get", CASE, SET_C])
        .await;
    assert_eq!(by_name.outcome.exit_code, 0, "{}", by_name.stderr());
    assert_eq!(by_name.json()["results"]["id"], SET_A);
    assert_eq!(by_name.json()["results"]["queries"], json!([]));
    assert_eq!(
        by_name.stderr(),
        format!("notice: matched review set {SET_A} by its display name\n")
    );
    let missing = harness
        .run(&["--json", "review-set", "get", CASE, "orders"])
        .await;
    assert_eq!(missing.json()["error"]["code"], "ReviewSetNotFound");
}

#[tokio::test]
async fn a_get_by_id_that_answers_another_id_is_refused() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        page(vec![review_set(SET_A, "Orders")]),
    )
    .await;
    mount(
        &harness,
        &set_path(SET_A, ""),
        200,
        review_set(SET_B, "Orders"),
    )
    .await;
    let run = harness
        .run(&[
            "--json",
            "review-set",
            "get",
            CASE,
            "--review-set-id",
            SET_A,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("another review set"));
    // Nothing more was read: no saved queries.
    assert!(paths(&requests(&harness).await)
        .iter()
        .all(|path| !path.ends_with("/queries")));
}

#[tokio::test]
async fn a_list_entry_with_no_usable_id_or_name_refuses_the_lookup() {
    let harness = signed_in().await;
    for (entry, by_name) in [
        (json!({"displayName": "No id"}), false),
        (json!({"id": "", "displayName": "Empty id"}), false),
        (json!({"id": 7, "displayName": "Number"}), false),
        (json!("not an object"), false),
        // A name that cannot be read refuses a lookup by name only.
        (json!({"id": SET_B}), true),
        (json!({"id": SET_B, "displayName": 3}), true),
    ] {
        harness.graph.reset().await;
        mount(
            &harness,
            &case_path("/reviewSets"),
            200,
            page(vec![review_set(SET_A, "Orders"), entry.clone()]),
        )
        .await;
        let mut argv = vec!["--json", "review-set", "get", CASE];
        if by_name {
            argv.push("Orders");
        } else {
            argv.extend(["--review-set-id", SET_A]);
        }
        let run = harness.run(&argv).await;
        assert_eq!(
            run.json()["error"]["code"],
            "ReviewSetPrecheckFailed",
            "{entry}"
        );
        assert!(!paths(&requests(&harness).await).contains(&set_path(SET_A, "")));
    }
    // A listed id that cannot address one path segment is never sent.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        page(vec![json!({"id": "a/b", "displayName": "Slash"})]),
    )
    .await;
    let run = harness
        .run(&["--json", "review-set", "get", CASE, "Slash"])
        .await;
    assert_eq!(run.json()["error"]["code"], "ReviewSetPrecheckFailed");
    assert_eq!(requests(&harness).await.len(), 1);
}

#[tokio::test]
async fn bad_review_set_arguments_are_refused_before_sign_in_without_the_value() {
    let harness = Harness::new().await;
    for (argv, needle) in [
        (
            vec![
                "review-set",
                "get",
                CASE,
                "--review-set-id",
                "a/b-secretvalue",
            ],
            "--review-set-id is not a review set id",
        ),
        (
            vec!["review-set", "get", CASE, "--review-set-id", " secretvalue"],
            "--review-set-id is not a review set id",
        ),
        (
            vec!["review-set", "get", CASE, "--review-set-id", ".."],
            "--review-set-id is not a review set id",
        ),
        (
            vec!["review-set", "get", CASE, "  "],
            "<review-set> was given an empty value",
        ),
        (vec!["review-set", "get", CASE], "<REVIEW_SET>"),
        (
            vec!["review-set", "get", CASE, "x", "--review-set-id", SET_A],
            "cannot be used with",
        ),
        (
            vec!["review-set", "list", " "],
            "<case> was given an empty value",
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
async fn a_queries_list_that_cannot_be_read_to_its_end_is_a_warning_and_is_removed() {
    let harness = signed_in().await;
    let mut record = review_set(SET_A, "Orders");
    // An inline list, as Graph may send one, never stands for the read.
    record["queries"] = json!([saved_query("q0", "Inline", "subject:inline")]);
    // Joined at run time: the public-data lint reads the key as an address.
    let context = ["queries", "@odata.context"].concat();
    record[&context] = json!("inline");
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        page(vec![review_set(SET_A, "Orders")]),
    )
    .await;
    mount(&harness, &set_path(SET_A, ""), 200, record.clone()).await;
    mount(
        &harness,
        &set_path(SET_A, "/queries"),
        403,
        json!({"error": {"code": "Forbidden", "message": "denied"}}),
    )
    .await;
    let get = ["review-set", "get", CASE, "--review-set-id", SET_A];
    let mut argv = vec!["--json"];
    argv.extend(get);
    let run = harness.run(&argv).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert!(results.get("queries").is_none(), "{results}");
    assert!(results.get(&context).is_none(), "{results}");
    assert!(
        run.stderr()
            .contains("could not read the review set's queries (Forbidden, HTTP 403)"),
        "{}",
        run.stderr()
    );
    let human = harness.run(&get).await;
    assert!(human.stdout().contains("Queries:"), "{}", human.stdout());
    assert!(human.stdout().contains("unknown"), "{}", human.stdout());
    assert!(!human.stdout().contains("Inline"), "{}", human.stdout());

    // A list that repeats its paging link stops early: left out too.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        page(vec![review_set(SET_A, "Orders")]),
    )
    .await;
    mount(&harness, &set_path(SET_A, ""), 200, record).await;
    let next = format!("{}{}", harness.graph.uri(), set_path(SET_A, "/queries"));
    mount(
        &harness,
        &set_path(SET_A, "/queries"),
        200,
        json!({"value": [saved_query("q1", "Invoices", "subject:invoice")], "@odata.nextLink": next}),
    )
    .await;
    let run = harness.run(&argv).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.json()["results"].get("queries").is_none());
    assert!(
        run.stderr().contains("queries list is incomplete"),
        "{}",
        run.stderr()
    );
}

#[tokio::test]
async fn review_set_get_shows_the_set_and_each_saved_query() {
    let harness = signed_in().await;
    let mut record = review_set(SET_A, "Orders");
    record["size"] = json!(2048);
    mount_set(
        &harness,
        vec![review_set(SET_A, "Orders")],
        record,
        page(vec![
            saved_query("q1", "Invoices", "subject:invoice"),
            saved_query("q2", "Refunds", "refund AND kind:email"),
        ]),
    )
    .await;
    let run = harness
        .run(&["review-set", "get", CASE, "--review-set-id", SET_A])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stdout = run.stdout();
    for needle in [
        SET_A,
        "Orders",
        "2048",
        "Queries:",
        "#1 Invoices: subject:invoice",
        "#2 Refunds: refund AND kind:email",
    ] {
        assert!(stdout.contains(needle), "{needle}: {stdout}");
    }
    let marked = stdout
        .lines()
        .find(|line| line.trim_start().starts_with("Marked"))
        .map(|line| line.split_whitespace().last().unwrap_or("").to_owned());
    assert_eq!(marked.as_deref(), Some("yes"), "{stdout}");
    assert!(requests(&harness)
        .await
        .iter()
        .all(|request| request.method.as_str() == "GET"));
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

fn assert_no_bare_canary(run: &Run, id: &str) {
    let rest = unwrapped_rest(&run.stdout(), id);
    assert!(!rest.contains("canary-"), "{rest}");
    assert!(!run.stderr().contains("canary-"), "{}", run.stderr());
}

/// A review set whose every tenant-set string is a canary. An export's
/// `outputName` appears only on an export operation, which `review-set get`
/// does not read until PR 10.0 shows its relationships; `tests/reads.rs`
/// covers it in `operation get` and `operation list`.
fn canary_set() -> Value {
    json!({
        "id": SET_A,
        "displayName": canary("displayName"),
        "description": canary("description"),
        "createdDateTime": "2026-01-05T09:00:00Z",
        "createdBy": {"user": {"id": canary("createdBy")}},
    })
}

fn canary_query() -> Value {
    json!({
        "id": "q1",
        "displayName": canary("queryName"),
        "contentQuery": canary("contentQuery"),
        "createdBy": {"user": {"id": canary("queryCreatedBy")}},
        "lastModifiedBy": {"user": {"id": canary("queryModifiedBy")}},
    })
}

#[tokio::test]
async fn wrap_untrusted_covers_set_and_query_text_and_leaves_ids() {
    let harness = signed_in().await;
    let name = canary("displayName");
    mount_set(
        &harness,
        vec![canary_set()],
        canary_set(),
        page(vec![canary_query()]),
    )
    .await;

    let list = harness
        .run(&["--json", "--wrap-untrusted", "review-set", "list", CASE])
        .await;
    assert_eq!(list.outcome.exit_code, 0, "{}", list.stderr());
    let document = list.json();
    let id = marker_id(&document);
    for pointer in [
        "/results/0/displayName",
        "/results/0/description",
        "/results/0/createdBy/user/id",
    ] {
        assert!(
            wrapped(document.pointer(pointer).unwrap(), &id),
            "{pointer}"
        );
    }
    assert_eq!(document["results"][0]["id"], SET_A);
    assert_no_bare_canary(&list, &id);

    // Found by its canary name, so the notice gives the id only.
    let get = harness
        .run(&[
            "--json",
            "--wrap-untrusted",
            "review-set",
            "get",
            CASE,
            &name,
        ])
        .await;
    assert_eq!(get.outcome.exit_code, 0, "{}", get.stderr());
    let document = get.json();
    let id = marker_id(&document);
    for pointer in [
        "/results/displayName",
        "/results/description",
        "/results/createdBy/user/id",
        "/results/queries/0/displayName",
        "/results/queries/0/contentQuery",
        "/results/queries/0/createdBy/user/id",
        "/results/queries/0/lastModifiedBy/user/id",
    ] {
        assert!(
            wrapped(document.pointer(pointer).unwrap(), &id),
            "{pointer}"
        );
    }
    assert_eq!(document["results"]["id"], SET_A);
    assert_eq!(document["results"]["queries"][0]["id"], "q1");
    assert_no_bare_canary(&get, &id);
    assert_eq!(
        get.stderr(),
        format!("notice: matched review set {SET_A} by its display name\n")
    );
    // Human output is never wrapped.
    let human = harness
        .run(&["review-set", "get", CASE, "--review-set-id", SET_A])
        .await;
    assert!(!human.stdout().contains("UNTRUSTED"));
    assert!(human.stdout().contains(&canary("contentQuery")));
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
async fn graph_s_message_never_reaches_output_from_any_review_set_read() {
    let harness = signed_in().await;
    let get = ["review-set", "get", CASE, "--review-set-id", SET_A];
    mount(&harness, &case_path("/reviewSets"), 403, reflected()).await;
    for argv in [&["review-set", "list", CASE][..], &get[..]] {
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
    // The read of the review set by its id.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        page(vec![review_set(SET_A, "Orders")]),
    )
    .await;
    mount(&harness, &set_path(SET_A, ""), 403, reflected()).await;
    for json_flag in [true, false] {
        let mut full = if json_flag { vec!["--json"] } else { vec![] };
        full.extend(get);
        let run = harness.run(&full).await;
        assert_eq!(run.outcome.exit_code, 1);
        assert_no_graph_canary(&run, "get by id");
    }
    // The saved queries: a warning, by code and status.
    harness.graph.reset().await;
    mount(
        &harness,
        &case_path("/reviewSets"),
        200,
        page(vec![review_set(SET_A, "Orders")]),
    )
    .await;
    mount(
        &harness,
        &set_path(SET_A, ""),
        200,
        review_set(SET_A, "Orders"),
    )
    .await;
    mount(&harness, &set_path(SET_A, "/queries"), 403, reflected()).await;
    for json_flag in [true, false] {
        let mut full = if json_flag { vec!["--json"] } else { vec![] };
        full.extend(get);
        let run = harness.run(&full).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        assert_no_graph_canary(&run, "queries warning");
    }
    // A case found by name.
    harness.graph.reset().await;
    mount(&harness, CASES, 403, reflected()).await;
    let run = harness
        .run(&["--json", "review-set", "list", CASE_NAME])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_no_graph_canary(&run, "case by name");
}

#[tokio::test]
async fn a_case_match_notice_waits_for_the_command_to_succeed() {
    let harness = signed_in().await;
    let notice = format!("notice: matched case {CASE} by its display name\n");
    let cases = page(vec![
        json!({"id": CASE, "displayName": CASE_NAME, "status": "active"}),
    ]);
    mount(&harness, CASES, 200, cases.clone()).await;
    mount(&harness, &case_path("/reviewSets"), 403, reflected()).await;
    for argv in [
        &["--json", "review-set", "list", CASE_NAME][..],
        &[
            "--json",
            "review-set",
            "get",
            CASE_NAME,
            "--review-set-id",
            SET_A,
        ][..],
    ] {
        let run = harness.run(argv).await;
        assert_eq!(run.outcome.exit_code, 1, "{argv:?}");
        assert_eq!(run.stderr(), "", "{argv:?}");
    }
    harness.graph.reset().await;
    mount(&harness, CASES, 200, cases).await;
    mount_set(
        &harness,
        vec![review_set(SET_A, "Orders")],
        review_set(SET_A, "Orders"),
        page(vec![]),
    )
    .await;
    let list = harness
        .run(&["--json", "review-set", "list", CASE_NAME])
        .await;
    assert_eq!(list.outcome.exit_code, 0, "{}", list.stderr());
    assert_eq!(list.stderr(), notice);
    let get = harness
        .run(&["--json", "review-set", "get", CASE_NAME, "Orders"])
        .await;
    assert_eq!(get.outcome.exit_code, 0, "{}", get.stderr());
    assert_eq!(
        get.stderr(),
        format!("{notice}notice: matched review set {SET_A} by its display name\n")
    );
}

/// A blank marker is refused before sign-in: the harness has no account,
/// so a check made after sign-in would fail with another error.
#[tokio::test]
async fn a_blank_marker_stops_both_review_set_reads_before_sign_in() {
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
        vec!["--json", "review-set", "list", CASE],
        vec![
            "--json",
            "review-set",
            "get",
            CASE,
            "--review-set-id",
            SET_A,
        ],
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
async fn a_queries_paging_link_with_the_id_in_other_letter_case_is_not_followed() {
    let harness = signed_in().await;
    // An opaque id may be case-sensitive: `seta` is not `SetA`.
    let id = "SetA";
    mount_set(
        &harness,
        vec![review_set(id, "Orders")],
        review_set(id, "Orders"),
        json!({
            "value": [saved_query("q1", "Invoices", "subject:invoice")],
            "@odata.nextLink": format!("{}{}", harness.graph.uri(), set_path("seta", "/queries")),
        }),
    )
    .await;
    mount(
        &harness,
        &set_path("seta", "/queries"),
        200,
        page(vec![saved_query("q9", "Other", "subject:other")]),
    )
    .await;
    let run = harness
        .run(&["--json", "review-set", "get", CASE, "--review-set-id", id])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.json()["results"].get("queries").is_none());
    assert!(
        run.stderr()
            .contains("could not read the review set's queries"),
        "{}",
        run.stderr()
    );
    assert!(!paths(&requests(&harness).await).contains(&set_path("seta", "/queries")));
}

#[tokio::test]
async fn a_content_search_case_gets_a_fixed_message_with_graph_s_code() {
    let harness = signed_in().await;
    let message =
        format!("Cannot support review set operations in the content search case {GRAPH_CANARY}");
    mount(
        &harness,
        &case_path("/reviewSets"),
        400,
        json!({"error": {"code": "BadRequest", "message": message}}),
    )
    .await;
    for argv in [
        &["review-set", "list", CASE][..],
        &["review-set", "get", CASE, "--review-set-id", SET_A][..],
    ] {
        let mut full = vec!["--json"];
        full.extend(argv);
        let run = harness.run(&full).await;
        assert_eq!(run.outcome.exit_code, 1, "{full:?}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "BadRequest", "{full:?}");
        assert_eq!(error["status"], 400, "{full:?}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("this case does not support review sets"),
            "{error}"
        );
        assert_no_graph_canary(&run, &format!("{full:?}"));
        let human = harness.run(argv).await;
        assert!(human.stderr().contains("does not support review sets"));
        assert_no_graph_canary(&human, "human");
    }
    // Another 400 keeps no message and gets no such text.
    harness.graph.reset().await;
    mount(&harness, &case_path("/reviewSets"), 400, reflected()).await;
    let run = harness.run(&["--json", "review-set", "list", CASE]).await;
    assert!(!run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("does not support review sets"));
    assert_no_graph_canary(&run, "other 400");
}

#[tokio::test]
async fn a_queries_paging_link_with_a_guid_id_in_other_letter_case_is_followed() {
    let harness = signed_in().await;
    let id = "00000000-0000-4000-8000-0000000000bc";
    let upper = set_path(&id.to_uppercase(), "/queries");
    mount_set(
        &harness,
        vec![review_set(id, "Orders")],
        review_set(id, "Orders"),
        json!({
            "value": [saved_query("q1", "Invoices", "subject:invoice")],
            "@odata.nextLink": format!("{}{upper}", harness.graph.uri()),
        }),
    )
    .await;
    mount(
        &harness,
        &upper,
        200,
        page(vec![saved_query("q2", "Refunds", "subject:refund")]),
    )
    .await;
    let run = harness
        .run(&["--json", "review-set", "get", CASE, "--review-set-id", id])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let queries = &run.json()["results"]["queries"];
    assert_eq!(queries[0]["id"], "q1", "{queries}");
    assert_eq!(queries[1]["id"], "q2", "{queries}");
    assert_eq!(run.stderr(), "");
}

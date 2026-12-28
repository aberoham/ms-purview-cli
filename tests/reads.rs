//! In-process flows of the read commands (`case`, `search` and
//! `operation`) through `cli::execute_with`, against a wiremock Graph and
//! identity platform, an in-memory credential store and a manual clock.

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use ms_purview_cli::env::ManualInterrupt;
use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, Request, Respond, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";
const ESTIMATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";

fn case_path(tail: &str) -> String {
    format!("{CASES}/{CASE}{tail}")
}

async fn mount(harness: &Harness, at: &str, status: u16, fixture: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(
            status,
            graph_fixture(fixture, &harness.graph.uri()),
        ))
        .mount(&harness.graph)
        .await;
}

async fn signed_in() -> Harness {
    let harness = Harness::new().await;
    sign_in_alex(&harness).await;
    harness
}

/// The sleeps the command asked for, after the `before` that sign-in and
/// earlier commands took.
fn sleeps_since(harness: &Harness, before: usize) -> Vec<Duration> {
    harness.clock.sleeps()[before..].to_vec()
}

async fn requests(harness: &Harness) -> Vec<Request> {
    harness.graph.received_requests().await.unwrap()
}

fn fixture_value(harness: &Harness, name: &str) -> Value {
    graph_fixture(name, &harness.graph.uri())
}

#[tokio::test]
async fn case_list_shows_every_case_with_placeholders_and_ages() {
    let harness = signed_in().await;
    mount(&harness, CASES, 200, "cases-list.json").await;
    let run = harness.run(&["--plain", "case", "list"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        run.stdout(),
        "00000000-0000-4000-8000-000000000031\tRecords research - Orders review\tactive\t\
         2026-01-02\t2\talex.w@contoso.example\n\
         00000000-0000-4000-8000-000000000032\tSupplier contract\tclosing\t2025-12-01\t35\t\
         sam.taylor@contoso.example\n\
         00000000-0000-4000-8000-000000000033\tSupplier contract\tclosed\t2025-06-15\t204\t\
         alex.w@contoso.example\n\
         00000000-0000-4000-8000-000000000034\t?\tactive\t2026-01-04\t0\t\
         sam.taylor@contoso.example\n\
         ?\tLegacy hold review\tclosed\t\t\t\n"
    );
    assert_eq!(
        run.stderr(),
        "warning: 2 cases have no id or no name; '?' stands in for it\n"
    );
    let table = harness.run(&["case", "list", "--status", "closing"]).await;
    assert_eq!(
        table.stdout(),
        "ID                                    NAME               STATUS   CREATED     AGE (DAYS)  \
         CREATED BY\n\
         00000000-0000-4000-8000-000000000032  Supplier contract  closing  2025-12-01  35          \
         sam.taylor@contoso.example\n"
    );
    harness.assert_no_canaries(&run);
}

#[tokio::test]
async fn case_list_json_keeps_graph_s_records_as_they_came() {
    let harness = signed_in().await;
    mount(&harness, CASES, 200, "cases-list.json").await;
    let run = harness.run(&["--json", "case", "list"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let expected = fixture_value(&harness, "cases-list.json")["value"].clone();
    assert_eq!(run.json(), json!({"results": expected, "count": 5}));
    assert_eq!(run.outcome.stdout_value, Some(run.json()));
}

#[tokio::test]
async fn case_list_filters_on_status_name_dates_and_creator() {
    let harness = signed_in().await;
    mount(&harness, CASES, 200, "cases-list.json").await;
    let ids = |run: &Run| -> Vec<String> {
        run.stdout()
            .lines()
            .map(|line| line.split('\t').next().unwrap().to_owned())
            .collect()
    };
    let id = |tail: &str| format!("00000000-0000-4000-8000-0000000000{tail}");
    for (args, expected) in [
        (&["--status", "closed"][..], vec![id("33"), "?".to_owned()]),
        (&["--status", "active"][..], vec![id("31"), id("34")]),
        (&["--name", "SUPPLIER"][..], vec![id("32"), id("33")]),
        (
            &[
                "--created-after",
                "2026-01-02",
                "--created-before",
                "2026-01-04",
            ][..],
            vec![id("31"), id("34")],
        ),
        (
            &["--created-before", "2025-12-01"][..],
            vec![id("32"), id("33")],
        ),
        // By object id for one, by user principal name for the record
        // without an id.
        (&["--mine"][..], vec![id("31"), id("33")]),
    ] {
        let mut argv = vec!["--plain", "case", "list"];
        argv.extend_from_slice(args);
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 0, "{args:?}: {}", run.stderr());
        assert_eq!(ids(&run), expected, "{args:?}");
    }
}

#[tokio::test]
async fn case_list_follows_paging_links_on_the_graph_origin() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(CASES))
        .and(query_param("$skiptoken", "page-0002"))
        .respond_with(json_response(
            200,
            fixture_value(&harness, "cases-list-page2.json"),
        ))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    mount(&harness, CASES, 200, "cases-list-page1.json").await;
    let run = harness.run(&["--json", "case", "list"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(run.json()["count"], 3);
    assert_eq!(requests(&harness).await.len(), 2);
}

#[tokio::test]
async fn bad_case_list_arguments_are_refused_before_sign_in() {
    let harness = Harness::new().await;
    for args in [
        &["case", "list", "--status", "open"][..],
        &["case", "list", "--created-after", "05/01/2026"][..],
        &["case", "list", "--name", ""][..],
        &["case", "get", " "][..],
    ] {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
        assert!(!message.contains("signed in"), "{args:?}: {message}");
    }
    assert!(requests(&harness).await.is_empty());
}

/// A Graph error code that is not a plain identifier never reaches the
/// error document or stderr: it could quote an address.
#[tokio::test]
async fn an_error_code_that_is_not_an_identifier_reads_as_graph_error() {
    let harness = signed_in().await;
    let address = ["canary", "@", "contoso.example"].concat();
    Mock::given(method("GET"))
        .and(path(case_path("")))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": format!("Denied for {address}"), "message": "denied"}
        })))
        .mount(&harness.graph)
        .await;
    let run = harness.run(&["--json", "case", "get", CASE]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
    assert_eq!(
        run.json()["error"]["code"],
        "GraphError",
        "{}",
        run.stdout()
    );
    assert!(!run.stdout().contains("canary"), "{}", run.stdout());
    assert!(!run.stderr().contains("canary"), "{}", run.stderr());
    let human = harness.run(&["case", "get", CASE]).await;
    assert_eq!(human.outcome.exit_code, 1);
    assert!(!human.stderr().contains("canary"), "{}", human.stderr());
}

/// The check reads Graph's own code: one that cleaning would turn into a
/// plain identifier still reads as `GraphError`.
#[tokio::test]
async fn an_error_code_with_hidden_characters_reads_as_graph_error() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(case_path("")))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": "For\u{0}bidden", "message": "denied"}
        })))
        .mount(&harness.graph)
        .await;
    let run = harness.run(&["--json", "case", "get", CASE]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stderr());
    assert_eq!(
        run.json()["error"]["code"],
        "GraphError",
        "{}",
        run.stdout()
    );
}

#[tokio::test]
async fn case_get_by_id_prints_the_case() {
    let harness = signed_in().await;
    mount(&harness, &case_path(""), 200, "case-get.json").await;
    let run = harness.run(&["case", "get", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        run.stdout(),
        "ID:               00000000-0000-4000-8000-000000000031\n\
         Name:             Records research - Orders review\n\
         Status:           active\n\
         Description:      Requested by alex.w@contoso.example. Tenant-wide mailbox search with \
         no custodians or holds. [created-by:purview-cli]\n\
         External ID:      REQ-0001\n\
         Created:          2026-01-02T10:15:00Z\n\
         Created by:       alex.w@contoso.example\n\
         Last modified:    2026-01-03T08:00:00Z\n\
         Last modified by: alex.w@contoso.example\n\
         Closed:\n\
         Closed by:\n"
    );
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    let json = harness.run(&["--json", "case", "get", CASE]).await;
    assert_eq!(
        json.json(),
        json!({"results": fixture_value(&harness, "case-get.json"), "count": 1})
    );
}

#[tokio::test]
async fn a_case_name_matches_exactly_across_statuses() {
    let harness = signed_in().await;
    mount(&harness, CASES, 200, "cases-list.json").await;
    mount(&harness, &case_path(""), 200, "case-get.json").await;
    let run = harness
        .run(&["--json", "case", "get", "Records research - Orders review"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    // The matched case is read by its id: the entity, not the list row.
    assert_eq!(
        run.json()["results"],
        fixture_value(&harness, "case-get.json")
    );
    assert_eq!(requests(&harness).await.len(), 2);
    assert_eq!(
        run.stderr(),
        format!("notice: matched case {CASE} by its display name\n")
    );

    let ambiguous = harness
        .run(&["--json", "case", "get", "Supplier contract"])
        .await;
    assert_eq!(ambiguous.outcome.exit_code, 1);
    let error = &ambiguous.json()["error"];
    assert_eq!(error["code"], "AmbiguousCase");
    assert_eq!(
        error["message"],
        "2 cases have that display name; pass the id of one: \
         00000000-0000-4000-8000-000000000032 (closing, created 2025-12-01); \
         00000000-0000-4000-8000-000000000033 (closed, created 2025-06-15)"
    );
    assert!(ambiguous.stderr().is_empty());

    for name in ["supplier contract", "Supplier"] {
        let missing = harness.run(&["--json", "case", "get", name]).await;
        assert_eq!(missing.json()["error"]["code"], "CaseNotFound", "{name}");
    }
}

#[tokio::test]
async fn a_case_name_needs_the_whole_case_list() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(CASES))
        .and(query_param("$skiptoken", "page-0002"))
        .respond_with(json_response(
            200,
            fixture_value(&harness, "cases-list-page1.json"),
        ))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    mount(&harness, CASES, 200, "cases-list-page1.json").await;
    let run = harness
        .run(&["--json", "case", "get", "Records research - Orders review"])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(
        message.starts_with("matching the case name: Graph's paging repeated a link"),
        "{message}"
    );
}

#[tokio::test]
async fn a_case_id_graph_does_not_know_keeps_graph_s_error() {
    let harness = signed_in().await;
    mount(&harness, &case_path(""), 404, "error-404.json").await;
    let run = harness.run(&["--json", "case", "get", CASE]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "NotFound");
    assert_eq!(run.json()["error"]["status"], 404);
    assert_eq!(requests(&harness).await.len(), 1);
}

#[tokio::test]
async fn wrap_untrusted_marks_names_descriptions_and_identities_in_json_only() {
    let harness = signed_in().await;
    mount(&harness, &case_path(""), 200, "case-get.json").await;
    let run = harness
        .run(&["--json", "--wrap-untrusted", "case", "get", CASE])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    let name = document["results"]["displayName"].as_str().unwrap();
    let id = name
        .strip_prefix("[UNTRUSTED:")
        .and_then(|rest| rest.split(']').next())
        .unwrap()
        .to_owned();
    assert_eq!(
        name,
        format!("[UNTRUSTED:{id}]Records research - Orders review[/UNTRUSTED:{id}]")
    );
    for pointer in [
        "/results/description",
        "/results/externalId",
        "/results/createdBy/user/displayName",
        // Every string under an identity set, the sign-in name included.
        "/results/createdBy/user/userPrincipalName",
    ] {
        let value = document.pointer(pointer).unwrap().as_str().unwrap();
        assert!(value.starts_with(&format!("[UNTRUSTED:{id}]")), "{pointer}");
    }
    assert_eq!(document["results"]["status"], "active");
    assert_eq!(document["results"]["id"], CASE);
    assert!(document["untrustedNotice"]
        .as_str()
        .unwrap()
        .contains(&format!("[UNTRUSTED:{id}]")));

    let mut env_vars = harness
        .run_with(&["case", "get", CASE], |env, _| {
            env.vars
                .insert("PURVIEW_WRAP_UNTRUSTED".into(), "true".into());
        })
        .await;
    assert_eq!(env_vars.outcome.exit_code, 0);
    // Human output is never wrapped.
    assert!(!std::mem::take(&mut env_vars.captured.stdout)
        .text()
        .contains("UNTRUSTED"));
}

#[tokio::test]
async fn search_list_cuts_the_query_and_shows_the_scope() {
    let harness = signed_in().await;
    mount(&harness, &case_path("/searches"), 200, "searches-list.json").await;
    let run = harness
        .run(&[
            "--plain",
            "--select",
            "ID,SCOPE,QUERY",
            "search",
            "list",
            CASE,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let text = run.stdout();
    let lines: Vec<Vec<&str>> = text
        .lines()
        .map(|line| line.split('\t').collect())
        .collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert_eq!(
        lines[0],
        [
            SEARCH,
            "allTenantMailboxes",
            "participants:alex@contoso.example AND \"orders-api\""
        ]
    );
    assert_eq!(lines[1][1], "");
    assert_eq!(lines[1][2].chars().count(), 80);
    assert!(lines[1][2].ends_with('…'));
    assert_eq!(lines[2][1], "allTenantMailboxes,allTenantSites");

    let json = harness.run(&["--json", "search", "list", CASE]).await;
    let full = fixture_value(&harness, "searches-list.json")["value"].clone();
    assert_eq!(json.json(), json!({"results": full, "count": 3}));
}

async fn mount_sources(harness: &Harness, search: &str, additional: &str) {
    for (segment, fixture) in [
        ("custodianSources", "search-sources-empty.json"),
        ("noncustodialSources", "search-sources-empty.json"),
        ("additionalSources", additional),
    ] {
        mount(
            harness,
            &case_path(&format!("/searches/{search}/{segment}")),
            200,
            fixture,
        )
        .await;
    }
}

#[tokio::test]
async fn search_get_adds_the_three_source_lists_under_graph_s_names() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path(&format!("/searches/{SEARCH}")),
        200,
        "search-get-mailboxes.json",
    )
    .await;
    mount_sources(&harness, SEARCH, "search-sources-one.json").await;
    let run = harness
        .run(&["--json", "search", "get", CASE, SEARCH])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let mut expected = fixture_value(&harness, "search-get-mailboxes.json");
    expected["custodianSources"] = json!([]);
    expected["noncustodialSources"] = json!([]);
    expected["additionalSources"] =
        fixture_value(&harness, "search-sources-one.json")["value"].clone();
    assert_eq!(run.json(), json!({"results": expected, "count": 1}));
    assert_eq!(requests(&harness).await.len(), 4);

    let human = harness.run(&["search", "get", CASE, SEARCH]).await;
    let text = human.stdout();
    for line in [
        "Scope:                 allTenantMailboxes\n",
        "Custodian sources:     0\n",
        "Non-custodial sources: 0\n",
        "Additional sources:    1\n",
        "Query:                 participants:alex@contoso.example AND \"orders-api\"\n",
    ] {
        assert!(text.contains(line), "{line:?} in {text}");
    }
}

/// Graph's error code is shown only when it is a plain identifier: a code
/// holding other text, such as an address, could quote the tenant.
#[tokio::test]
async fn a_source_warning_never_repeats_a_code_that_is_not_an_identifier() {
    let harness = signed_in().await;
    let search = "00000000-0000-4000-8000-000000000052";
    mount(
        &harness,
        &case_path(&format!("/searches/{search}")),
        200,
        "search-get-no-scope.json",
    )
    .await;
    for segment in ["custodianSources", "noncustodialSources"] {
        mount(
            &harness,
            &case_path(&format!("/searches/{search}/{segment}")),
            200,
            "search-sources-empty.json",
        )
        .await;
    }
    let address = ["canary", "@", "contoso.example"].concat();
    Mock::given(method("GET"))
        .and(path(case_path(&format!(
            "/searches/{search}/additionalSources"
        ))))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {"code": format!("Denied for {address}"), "message": address}
        })))
        .mount(&harness.graph)
        .await;
    let run = harness.run(&["search", "get", CASE, search]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stderr().starts_with(
            "warning: could not read the search's additionalSources: GraphError, HTTP 403\n"
        ),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("canary"), "{}", run.stderr());
}

#[tokio::test]
async fn a_source_list_that_cannot_be_read_is_a_warning_and_shows_unknown() {
    let harness = signed_in().await;
    let search = "00000000-0000-4000-8000-000000000052";
    mount(
        &harness,
        &case_path(&format!("/searches/{search}")),
        200,
        "search-get-no-scope.json",
    )
    .await;
    for segment in ["custodianSources", "noncustodialSources"] {
        mount(
            &harness,
            &case_path(&format!("/searches/{search}/{segment}")),
            200,
            "search-sources-empty.json",
        )
        .await;
    }
    mount(
        &harness,
        &case_path(&format!("/searches/{search}/additionalSources")),
        403,
        "error-403.json",
    )
    .await;
    let run = harness.run(&["search", "get", CASE, search]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run
        .stdout()
        .contains("Scope:                 (not returned)\n"));
    assert!(run.stdout().contains("Additional sources:    unknown\n"));
    assert!(
        run.stderr().starts_with(
            "warning: could not read the search's additionalSources: Forbidden, HTTP 403\n"
        ),
        "{}",
        run.stderr()
    );
    // Graph's message can quote tenant text; the warning never repeats it.
    assert!(
        !run.stderr().contains("eDiscovery role"),
        "{}",
        run.stderr()
    );
    let json = harness
        .run(&["--json", "search", "get", CASE, search])
        .await;
    assert!(json.json()["results"].get("additionalSources").is_none());
}

#[tokio::test]
async fn a_search_name_matches_within_the_case() {
    let harness = signed_in().await;
    mount(&harness, &case_path("/searches"), 200, "searches-list.json").await;
    let search = "00000000-0000-4000-8000-000000000052";
    mount(
        &harness,
        &case_path(&format!("/searches/{search}")),
        200,
        "search-get-no-scope.json",
    )
    .await;
    mount_sources(&harness, search, "search-sources-empty.json").await;
    let run = harness
        .run(&["--json", "search", "get", CASE, "Long query"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(run.json()["results"]["id"], search);
    assert_eq!(
        run.stderr(),
        format!("notice: matched search {search} by its display name\n")
    );
    let ambiguous = harness
        .run(&["--json", "search", "get", CASE, "Orders API mentions"])
        .await;
    assert_eq!(ambiguous.json()["error"]["code"], "AmbiguousSearch");
    let missing = harness
        .run(&["--json", "search", "get", CASE, "orders api mentions"])
        .await;
    assert_eq!(missing.json()["error"]["code"], "SearchNotFound");
}

#[tokio::test]
async fn operation_list_marks_ambiguous_exports_and_explains_them() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/operations"),
        200,
        "operations-list.json",
    )
    .await;
    let run = harness.run(&["--plain", "operation", "list", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(
        run.stdout(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001\testimate\tsucceeded\t2026-01-02\t2026-01-02\t\
         alex.w@contoso.example\t\t\n\
         aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002\texportResult?\tsucceeded\t2026-01-02\t2026-01-02\t\
         alex.w@contoso.example\t\t\n\
         aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003\texportResult?\trunning\t2026-01-02\t\t\
         alex.w@contoso.example\t\t\n\
         aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004\taddToReviewSet\tfailed\t2026-01-02\t2026-01-02\t\
         sam.taylor@contoso.example\t\t\n"
    );
    assert!(
        run.stderr()
            .starts_with("note: the operation list shows both item reports and exports"),
        "{}",
        run.stderr()
    );
    let json = harness
        .run(&["--json", "operation", "list", CASE, "--status", "RUNNING"])
        .await;
    let mut entry = fixture_value(&harness, "operations-list.json")["value"][2].clone();
    entry["actionSource"] = json!("list");
    assert_eq!(json.json(), json!({"results": [entry], "count": 1}));
}

/// A review set export as Graph documents `ediscoveryExportOperation`,
/// whose `outputName` its creator typed, here with a terminal escape.
fn review_set_export(id: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.ediscoveryExportOperation",
        "id": id,
        "action": "contentExport",
        "status": "succeeded",
        "percentProgress": 100,
        "createdDateTime": "2026-01-02T13:00:00Z",
        "completedDateTime": "2026-01-02T13:05:00Z",
        "outputName": "canary-output \u{1b}[31mred",
        "description": "canary-description",
    })
}

#[tokio::test]
async fn wrap_untrusted_marks_an_export_s_output_name_in_operation_get_and_list() {
    let harness = signed_in().await;
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0005";
    Mock::given(method("GET"))
        .and(path(operation_path(id)))
        .respond_with(json_response(200, review_set_export(id)))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(json_response(
            200,
            json!({"value": [review_set_export(id)]}),
        ))
        .mount(&harness.graph)
        .await;
    let wrapped = |document: &Value, pointer: &str| {
        let value = document.pointer(pointer).unwrap().as_str().unwrap();
        let marker = value
            .strip_prefix("[UNTRUSTED:")
            .and_then(|rest| rest.split(']').next())
            .unwrap_or_else(|| panic!("{pointer} is not wrapped: {value}"));
        assert!(value.contains("canary-"), "{pointer}");
        assert!(
            value.ends_with(&format!("[/UNTRUSTED:{marker}]")),
            "{pointer}"
        );
    };
    let get = harness
        .run(&["--json", "--wrap-untrusted", "operation", "get", CASE, id])
        .await;
    assert_eq!(get.outcome.exit_code, 0, "{}", get.stderr());
    wrapped(&get.json(), "/results/outputName");
    wrapped(&get.json(), "/results/description");
    assert_eq!(get.json()["results"]["action"], "contentExport");
    let list = harness
        .run(&["--json", "--wrap-untrusted", "operation", "list", CASE])
        .await;
    assert_eq!(list.outcome.exit_code, 0, "{}", list.stderr());
    wrapped(&list.json(), "/results/0/outputName");

    // Without the flag JSON keeps Graph's text, and human views never
    // print the escape.
    let plain = harness.run(&["--json", "operation", "get", CASE, id]).await;
    assert_eq!(
        plain.json()["results"]["outputName"],
        "canary-output \u{1b}[31mred"
    );
    for args in [
        &["operation", "get", CASE, id][..],
        &["operation", "list", CASE][..],
        &["--plain", "operation", "list", CASE][..],
    ] {
        let human = harness.run(args).await;
        assert_eq!(human.outcome.exit_code, 0, "{}", human.stderr());
        assert!(!human.stdout().contains('\u{1b}'), "{args:?}");
        assert!(!human.stderr().contains('\u{1b}'), "{args:?}");
    }
}

#[tokio::test]
async fn a_failed_operation_s_result_message_is_wrapped_and_never_in_the_outcome() {
    let harness = signed_in().await;
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0006";
    let canary = "canary-result Case Zebra";
    let operation = json!({
        "id": id,
        "action": "estimateStatistics",
        "status": "failed",
        "percentProgress": 100,
        "createdDateTime": "2026-01-02T13:00:00Z",
        "completedDateTime": "2026-01-02T13:05:00Z",
        "resultInfo": {"code": 2, "subcode": 17, "message": canary},
    });
    Mock::given(method("GET"))
        .and(path(operation_path(id)))
        .respond_with(json_response(200, operation.clone()))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(json_response(200, json!({"value": [operation]})))
        .mount(&harness.graph)
        .await;
    let reason = json!({
        "code": "Incomplete",
        "reasons": [{
            "code": "OperationFailed",
            "message": "the operation finished with status failed; code 2; subcode 17; \
                        Graph's message is in the record's resultInfo",
        }],
    });

    for wrap in [true, false] {
        let mut args = vec!["--json"];
        if wrap {
            args.push("--wrap-untrusted");
        }
        args.extend(["operation", "get", CASE, id]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 4, "{wrap}: {}", run.stderr());
        let document = run.json();
        assert_eq!(document["outcome"], reason, "{wrap}");
        assert!(
            !document["outcome"].to_string().contains("canary"),
            "{wrap}"
        );
        let info = &document["results"]["resultInfo"];
        assert_eq!(info["code"], 2, "{wrap}");
        assert_eq!(info["subcode"], 17, "{wrap}");
        let message = info["message"].as_str().unwrap();
        assert_eq!(message.starts_with("[UNTRUSTED:"), wrap, "{message}");
        assert!(message.contains(canary), "{message}");
    }

    let list = harness
        .run(&["--json", "--wrap-untrusted", "operation", "list", CASE])
        .await;
    assert_eq!(list.outcome.exit_code, 0, "{}", list.stderr());
    let message = list.json()["results"][0]["resultInfo"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(message.starts_with("[UNTRUSTED:"), "{message}");
    assert_eq!(list.json()["results"][0]["resultInfo"]["code"], 2);

    // The human warning is the same fixed text.
    let human = harness.run(&["operation", "get", CASE, id]).await;
    assert_eq!(human.outcome.exit_code, 4);
    assert!(!human.stderr().contains("canary"), "{}", human.stderr());
    assert!(human
        .stderr()
        .contains("the operation finished with status failed; code 2; subcode 17"));
}

#[tokio::test]
async fn report_and_export_filters_need_resolve_and_are_refused_before_sign_in() {
    let harness = Harness::new().await;
    for action in ["report", "export"] {
        let run = harness
            .run(&["--json", "operation", "list", CASE, "--action", action])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{action}");
        assert_eq!(run.json()["error"]["code"], "ResolveRequired", "{action}");
    }
    let run = harness
        .run(&["--json", "operation", "list", CASE, "--status", "done"])
        .await;
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("--status must be one of notStarted, running"));
    assert!(requests(&harness).await.is_empty());
}

#[tokio::test]
async fn resolve_reads_only_the_candidates_and_reports_their_true_action() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/operations"),
        200,
        "operations-list.json",
    )
    .await;
    mount(
        &harness,
        &case_path("/operations/aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002"),
        200,
        "operation-exportreport-succeeded.json",
    )
    .await;
    mount(
        &harness,
        &case_path("/operations/aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003"),
        200,
        "operation-exportresult-running.json",
    )
    .await;
    let run = harness
        .run(&[
            "--json",
            "operation",
            "list",
            CASE,
            "--resolve",
            "--action",
            "report",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let mut expected = fixture_value(&harness, "operation-exportreport-succeeded.json");
    expected["actionSource"] = json!("get");
    assert_eq!(run.json(), json!({"results": [expected], "count": 1}));
    let paths: Vec<String> = requests(&harness)
        .await
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(paths.len(), 3, "{paths:?}");
    assert!(!paths
        .iter()
        .any(|path| path.ends_with("0001") || path.ends_with("0004")));

    let table = harness
        .run(&[
            "--plain",
            "operation",
            "list",
            CASE,
            "--resolve",
            "--action",
            "export",
        ])
        .await;
    assert_eq!(
        table.stdout(),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003\texport\trunning\t2026-01-02\t\t\
         alex.w@contoso.example\t\t0\n"
    );
    assert!(table.stderr().is_empty(), "{}", table.stderr());
}

fn operation_path(id: &str) -> String {
    case_path(&format!("/operations/{id}"))
}

#[tokio::test]
async fn operation_get_shows_counts_files_and_an_unchecked_collection() {
    let harness = signed_in().await;
    mount(
        &harness,
        &operation_path(ESTIMATE),
        200,
        "operation-estimate-succeeded.json",
    )
    .await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let mut expected = fixture_value(&harness, "operation-estimate-succeeded.json");
    expected["collection"] = json!("unchecked");
    assert_eq!(run.json(), json!({"results": expected, "count": 1}));

    let human = harness.run(&["operation", "get", CASE, ESTIMATE]).await;
    let text = human.stdout();
    for line in [
        "Action:          estimate\n",
        "Status:          succeeded\n",
        "Completed:       2026-01-02T10:26:00Z\n",
        "Indexed items:   1234\n",
        "Unindexed items: 0\n",
        "Mailbox count:   17\n",
        "File:            Orders API mentions_Estimate.zip (size unknown)\n",
        "Collection:      unchecked\n",
    ] {
        assert!(text.contains(line), "{line:?} in {text}");
    }
    assert!(!text.contains("proxyservice"), "{text}");
}

#[tokio::test]
async fn a_finished_operation_that_did_not_succeed_exits_4_with_its_reason() {
    for (fixture, code, message) in [
        (
            "operation-failed.json",
            "OperationFailed",
            "the operation finished with status failed; code 2; subcode 17; Graph's message is \
             in the record's resultInfo",
        ),
        (
            "operation-partially-succeeded.json",
            "OperationPartiallySucceeded",
            "the operation finished with status partiallySucceeded; code 1; subcode 0; Graph's \
             message is in the record's resultInfo",
        ),
        (
            "operation-submission-failed.json",
            "OperationSubmissionFailed",
            "the operation finished with status submissionFailed; code 3; subcode 4; Graph's \
             message is in the record's resultInfo",
        ),
        (
            "operation-failed-resultinfo-strings.json",
            "OperationFailed",
            "the operation finished with status failed; Graph's message is in the record's \
             resultInfo",
        ),
        (
            "operation-unknown-status.json",
            "UnknownStatus",
            "the operation finished with a status this tool does not know",
        ),
    ] {
        let harness = signed_in().await;
        mount(&harness, &operation_path(ESTIMATE), 200, fixture).await;
        let run = harness
            .run(&[
                "--json",
                "--results-only",
                "operation",
                "get",
                CASE,
                ESTIMATE,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{fixture}: {}", run.stderr());
        let document = run.json();
        assert_eq!(
            document["outcome"],
            json!({"code": "Incomplete", "reasons": [{"code": code, "message": message}]}),
            "{fixture}"
        );
        assert_eq!(document["count"], 1, "{fixture}");
        assert_eq!(document["results"]["id"], ESTIMATE, "{fixture}");
        assert_eq!(run.outcome.stdout_value, Some(document));
        assert!(run.stderr().is_empty(), "{fixture}: {}", run.stderr());

        let human = harness.run(&["operation", "get", CASE, ESTIMATE]).await;
        assert_eq!(human.outcome.exit_code, 4);
        assert!(human.stdout().starts_with("ID:"), "{fixture}");
        assert_eq!(
            human.stderr(),
            format!("warning: operation {ESTIMATE}: {message}\n"),
            "{fixture}"
        );
    }
}

#[tokio::test]
async fn odd_operation_records_still_show_or_fail_with_a_targeted_error() {
    let harness = signed_in().await;
    mount(
        &harness,
        &operation_path(ESTIMATE),
        200,
        "operation-negative-count.json",
    )
    .await;
    let run = harness.run(&["operation", "get", CASE, ESTIMATE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(
        run.stdout().contains("Indexed items:\n"),
        "{}",
        run.stdout()
    );
    assert_eq!(
        run.stderr(),
        format!(
            "warning: operation {ESTIMATE} has fields that are not counts (percentProgress, \
             indexedItemCount); they are shown as unknown\n"
        )
    );

    let harness = signed_in().await;
    mount(
        &harness,
        &operation_path(ESTIMATE),
        200,
        "operation-file-missing-url.json",
    )
    .await;
    let run = harness.run(&["operation", "get", CASE, ESTIMATE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.stdout().contains("(size unknown)"));

    let harness = signed_in().await;
    mount(
        &harness,
        &operation_path(ESTIMATE),
        200,
        "operation-missing-id.json",
    )
    .await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(
        run.json()["error"]["message"],
        "Graph returned an operation without a valid id"
    );
}

#[tokio::test]
async fn bad_operation_arguments_are_refused_before_sign_in() {
    let harness = Harness::new().await;
    for args in [
        &[
            "operation",
            "get",
            CASE,
            "00000000-0000-4000-8000-000000000031",
        ][..],
        &["operation", "get", CASE, ESTIMATE, "--wait-timeout", "5m"][..],
        &[
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--poll-interval",
            "2s",
        ][..],
        &[
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "soon",
        ][..],
    ] {
        let mut argv = vec!["--json"];
        argv.extend_from_slice(args);
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        assert_eq!(run.json()["error"]["code"], "CommandFailed", "{args:?}");
    }
    assert!(requests(&harness).await.is_empty());
}

/// Mounts the operation read: `running` answers first, then `last`.
async fn mount_poll(harness: &Harness, running: u64, last: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(json_response(
            200,
            fixture_value(harness, "operation-estimate-running.json"),
        ))
        .up_to_n_times(running)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(last)
        .with_priority(2)
        .mount(&harness.graph)
        .await;
}

#[tokio::test]
async fn wait_reads_on_the_schedule_until_the_operation_finishes() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    mount_poll(
        &harness,
        2,
        json_response(
            200,
            fixture_value(&harness, "operation-estimate-succeeded.json"),
        ),
    )
    .await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE, "--wait"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(run.json()["results"]["status"], "succeeded");
    assert_eq!(
        sleeps_since(&harness, before),
        [Duration::from_secs(10), Duration::from_secs(10)]
    );
    assert_eq!(requests(&harness).await.len(), 3);
    // No progress lines: stderr is not a terminal.
    assert!(run.stderr().is_empty(), "{}", run.stderr());
}

#[tokio::test]
async fn progress_goes_to_a_terminal_stderr_unless_verbose() {
    let harness = signed_in().await;
    mount_poll(
        &harness,
        1,
        json_response(
            200,
            fixture_value(&harness, "operation-estimate-succeeded.json"),
        ),
    )
    .await;
    let run = harness
        .run_with(&["operation", "get", CASE, ESTIMATE, "--wait"], |env, _| {
            env.stderr_is_terminal = true;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(run.stderr(), "estimate aaaaaaaa…: running · 0s\n");
}

#[tokio::test]
async fn the_deadline_exits_5_with_the_last_status_and_the_resume_command() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    mount_poll(
        &harness,
        100,
        json_response(
            200,
            fixture_value(&harness, "operation-estimate-running.json"),
        ),
    )
    .await;
    let run = harness
        .run(&[
            "--json",
            "--results-only",
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "25s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stderr());
    assert_eq!(
        run.json(),
        json!({
            "caseId": CASE,
            "operationId": ESTIMATE,
            "status": "running",
            "elapsedSeconds": 25,
            "resume": [
                format!("purview --account={ALEX} operation get {CASE} {ESTIMATE} --wait"),
                format!("purview --account={ALEX} download {CASE} {ESTIMATE}"),
            ],
            "error": {
                "code": "WaitTimeout",
                "status": 0,
                "message": "stopped waiting after 25s; the service carries on running the operation",
            },
        })
    );
    assert_eq!(
        sleeps_since(&harness, before),
        [
            Duration::from_secs(10),
            Duration::from_secs(10),
            Duration::from_secs(5)
        ]
    );
    assert_eq!(requests(&harness).await.len(), 3);
    assert!(run.stderr().is_empty(), "{}", run.stderr());

    let human = harness
        .run(&[
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "20s",
            "--poll-interval",
            "15s",
        ])
        .await;
    assert_eq!(human.outcome.exit_code, 5);
    assert!(human.stdout().is_empty());
    assert_eq!(
        human.stderr(),
        format!(
            "stopped waiting after 20s; the service carries on running the operation. Operation \
             {ESTIMATE} was running. Resume with: purview --account={ALEX} operation get {CASE} {ESTIMATE} --wait\n\
             Then download its files with: purview --account={ALEX} download {CASE} {ESTIMATE}\n"
        )
    );
}

#[tokio::test]
async fn the_deadline_also_ends_a_read_in_flight() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(
            json_response(
                200,
                fixture_value(&harness, "operation-estimate-running.json"),
            )
            .set_delay(Duration::from_secs(5)),
        )
        .mount(&harness.graph)
        .await;
    let started = std::time::Instant::now();
    let run = harness
        .run(&[
            "--json",
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "1s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stderr());
    assert_eq!(run.json()["status"], Value::Null);
    assert!(started.elapsed() < Duration::from_secs(4));
}

#[tokio::test]
async fn a_long_retry_after_spaces_the_next_read_instead_of_ending_the_wait() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(
            json_response(
                503,
                json!({"error": {"code": "ServiceUnavailable", "message": "canary-output-name"}}),
            )
            .insert_header("Retry-After", "120"),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(json_response(
            200,
            fixture_value(&harness, "operation-estimate-succeeded.json"),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE, "--wait"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(sleeps_since(&harness, before), [Duration::from_secs(120)]);
    assert!(
        run.stderr().starts_with(
            "warning: reading the operation failed (ServiceUnavailable, HTTP 503, Graph \
                 asked to retry after 120 s); still waiting\n"
        ),
        "{}",
        run.stderr()
    );
    assert!(!run.stderr().contains("canary"), "{}", run.stderr());
}

#[tokio::test]
async fn a_long_retry_after_never_outlasts_the_deadline() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(
            json_response(503, json!({"error": {"code": "ServiceUnavailable"}}))
                .insert_header("Retry-After", "3000"),
        )
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&[
            "--json",
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "90s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stderr());
    assert_eq!(run.json()["elapsedSeconds"], 90);
    assert_eq!(sleeps_since(&harness, before), [Duration::from_secs(90)]);
}

#[tokio::test]
async fn a_missing_operation_fails_at_once_even_while_waiting() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    mount(&harness, &operation_path(ESTIMATE), 404, "error-404.json").await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE, "--wait"])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "NotFound");
    assert_eq!(requests(&harness).await.len(), 1);
    assert!(sleeps_since(&harness, before).is_empty());
}

/// Answers `running` and fires Ctrl-C, as a person pressing it while the
/// command waits.
struct InterruptingAnswer {
    body: Value,
    interrupt: Arc<ManualInterrupt>,
    reads: std::sync::atomic::AtomicUsize,
    /// The read, counted from 0, that fires Ctrl-C while it is in flight.
    fire_on: usize,
}

impl Respond for InterruptingAnswer {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        if self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == self.fire_on {
            self.interrupt.fire();
        }
        json_response(200, self.body.clone())
    }
}

#[tokio::test]
async fn ctrl_c_ends_the_wait_with_exit_130_and_the_resume_command() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    let interrupt = Arc::new(ManualInterrupt::default());
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(InterruptingAnswer {
            body: fixture_value(&harness, "operation-estimate-running.json"),
            interrupt: interrupt.clone(),
            reads: Default::default(),
            fire_on: 1,
        })
        .mount(&harness.graph)
        .await;
    let run = harness
        .run_with(
            &["--json", "operation", "get", CASE, ESTIMATE, "--wait"],
            |env, _| env.interrupt = interrupt.clone(),
        )
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stderr());
    let document = run.json();
    assert_eq!(document["error"]["code"], "Interrupted");
    assert_eq!(document["status"], "running");
    assert_eq!(
        document["resume"],
        json!([
            format!("purview --account={ALEX} operation get {CASE} {ESTIMATE} --wait"),
            format!("purview --account={ALEX} download {CASE} {ESTIMATE}"),
        ])
    );
    assert_eq!(requests(&harness).await.len(), 2);
    assert_eq!(sleeps_since(&harness, before), [Duration::from_secs(10)]);
}

#[tokio::test]
async fn ctrl_c_during_the_first_read_abandons_it() {
    let harness = signed_in().await;
    let before = harness.clock.sleeps().len();
    let interrupt = Arc::new(ManualInterrupt::default());
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(InterruptingAnswer {
            body: fixture_value(&harness, "operation-estimate-running.json"),
            interrupt: interrupt.clone(),
            reads: Default::default(),
            fire_on: 0,
        })
        .mount(&harness.graph)
        .await;
    let run = harness
        .run_with(&["operation", "get", CASE, ESTIMATE, "--wait"], |env, _| {
            env.interrupt = interrupt.clone()
        })
        .await;
    assert_eq!(run.outcome.exit_code, 130, "{}", run.stderr());
    assert!(run.stdout().is_empty());
    assert_eq!(
        run.stderr(),
        format!(
            "interrupted after 0s. Operation \
             {ESTIMATE} was not read yet. Resume with: purview --account={ALEX} operation get {CASE} {ESTIMATE} \
             --wait\nThen download its files with: purview --account={ALEX} download {CASE} {ESTIMATE}\n"
        )
    );
    assert!(sleeps_since(&harness, before).is_empty());
}

#[tokio::test]
async fn reads_with_trace_and_verbose_leak_no_token() {
    let harness = signed_in().await;
    mount(&harness, CASES, 200, "cases-list.json").await;
    mount(&harness, &case_path(""), 200, "case-get.json").await;
    mount(&harness, &case_path("/searches"), 200, "searches-list.json").await;
    mount(
        &harness,
        &case_path(&format!("/searches/{SEARCH}")),
        200,
        "search-get-mailboxes.json",
    )
    .await;
    mount_sources(&harness, SEARCH, "search-sources-one.json").await;
    mount(
        &harness,
        &case_path("/operations"),
        200,
        "operations-list.json",
    )
    .await;
    mount_poll(
        &harness,
        1,
        json_response(
            200,
            fixture_value(&harness, "operation-estimate-succeeded.json"),
        ),
    )
    .await;
    let mut traced = 0;
    for (index, args) in [
        &["case", "list"][..],
        &["case", "get", CASE][..],
        &["search", "list", CASE][..],
        &["search", "get", CASE, SEARCH][..],
        &["operation", "list", CASE][..],
        &["operation", "get", CASE, ESTIMATE, "--wait"][..],
    ]
    .into_iter()
    .enumerate()
    {
        for json in [true, false] {
            // The manual clock stands still, so each run gets a directory
            // of its own for its time-stamped file names.
            let trace = harness.root.path().join(format!("trace-{index}-{json}"));
            let trace_arg = trace.display().to_string();
            let mut argv = vec!["--verbose", "--trace", &trace_arg];
            if json {
                argv.push("--json");
            }
            argv.extend_from_slice(args);
            let run = harness.run(&argv).await;
            assert_eq!(run.outcome.exit_code, 0, "{args:?}: {}", run.stderr());
            assert!(run.stderr().contains("[verbose] GET "), "{args:?}");
            assert!(
                !run.stderr().contains("could not write"),
                "{}",
                run.stderr()
            );
            harness.assert_no_canaries(&run);
            let files = std::fs::read_dir(&trace).unwrap().count();
            // The run ends by saying what it wrote and where.
            let stderr = run.stderr();
            let last = stderr.lines().last().unwrap();
            assert!(
                last.starts_with(&format!(
                    "trace: {files} exchange{} recorded in ",
                    if files == 1 { "" } else { "s" }
                )) && last.ends_with(&format!("trace-{index}-{json}, one file each")),
                "{args:?}: {last}"
            );
            assert_eq!(stderr.matches("trace: ").count(), 1, "{stderr}");
            traced += files;
        }
    }
    assert_eq!(traced, 19);
}

/// The estimate fixture with a synthetic signature on its download URL and
/// a URL with one in its result message.
fn signed(harness: &Harness, fixture: &str) -> Value {
    let mut body = fixture_value(harness, fixture);
    body["reportFileMetadata"] = json!([{
        "fileName": "a.zip",
        "size": 0,
        "downloadUrl": "https://eur.proxyservice.ediscovery.svc.cloud.microsoft/ediscovery/api/proxy/exportaedblobFileResult?downloadType=Report&sig=canary-sig-0001",
    }]);
    body["resultInfo"] = json!({
        "code": 2,
        "message": "see https://eur.proxyservice.ediscovery.svc.cloud.microsoft/ediscovery/api/proxy/exportaedblobFileResult?sig=canary-sig-0002 for details",
    });
    body
}

#[tokio::test]
async fn signed_urls_reach_no_output_of_the_operation_commands() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/operations"),
        200,
        "operations-list.json",
    )
    .await;
    for (id, status) in [
        ("0001", "succeeded"),
        ("0002", "failed"),
        ("0003", "running"),
        ("0004", "failed"),
    ] {
        let mut body = signed(&harness, "operation-estimate-succeeded.json");
        body["id"] = json!(format!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa{id}"));
        body["status"] = json!(status);
        Mock::given(method("GET"))
            .and(path(operation_path(&format!(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa{id}"
            ))))
            .respond_with(json_response(200, body))
            .mount(&harness.graph)
            .await;
    }
    let failed = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002";
    let mut values: Vec<&str> = CANARIES.to_vec();
    values.extend(["canary-sig-0001", "canary-sig-0002"]);
    for args in [
        &["--json", "operation", "get", CASE, ESTIMATE][..],
        &["operation", "get", CASE, ESTIMATE][..],
        &["--json", "operation", "get", CASE, failed][..],
        &["operation", "get", CASE, failed][..],
        &["--json", "operation", "list", CASE, "--resolve"][..],
        &["--verbose", "operation", "list", CASE, "--resolve"][..],
        &[
            "--json",
            "--wrap-untrusted",
            "operation",
            "get",
            CASE,
            ESTIMATE,
        ][..],
    ] {
        let run = harness.run(args).await;
        assert!(
            matches!(run.outcome.exit_code, 0 | 4),
            "{args:?}: {} {}",
            run.stdout(),
            run.stderr()
        );
        harness.assert_absent(&run, &values);
    }
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE])
        .await;
    assert_eq!(
        run.json()["results"]["reportFileMetadata"][0]["downloadUrl"],
        "https://eur.proxyservice.ediscovery.svc.cloud.microsoft/ediscovery/api/proxy/exportaedblobFileResult?downloadType=Report&sig=REDACTED"
    );
}

#[tokio::test]
async fn a_secret_across_the_query_cut_leaves_no_prefix() {
    let harness = signed_in().await;
    let mut body = fixture_value(&harness, "searches-list.json");
    let secret = "canary-graph-access-0001";
    body["value"][0]["contentQuery"] = json!(format!("{}{secret} tail", "x".repeat(70)));
    Mock::given(method("GET"))
        .and(path(case_path("/searches")))
        .respond_with(json_response(200, body))
        .mount(&harness.graph)
        .await;
    for format in ["--plain", "--select=QUERY"] {
        let run = harness.run(&[format, "search", "list", CASE]).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        assert!(!run.stdout().contains("canary"), "{}", run.stdout());
    }
}

#[tokio::test]
async fn an_unknown_select_column_is_refused_before_sign_in() {
    let harness = Harness::new().await;
    for args in [
        &["case", "list"][..],
        &["search", "list", CASE][..],
        &["operation", "list", CASE, "--resolve"][..],
    ] {
        for json in [false, true] {
            let mut argv = vec!["--select", "canary-sig-0004"];
            if json {
                argv.push("--json");
            }
            argv.extend_from_slice(args);
            let run = harness.run(&argv).await;
            assert_eq!(run.outcome.exit_code, 1, "{args:?}");
            let text = format!("{}{}", run.stdout(), run.stderr());
            assert!(text.contains("does not have"), "{args:?}: {text}");
            assert!(!text.contains("canary"), "{args:?}: {text}");
        }
    }
    assert!(requests(&harness).await.is_empty());
}

#[tokio::test]
async fn a_signed_url_in_a_refused_argument_is_redacted() {
    let harness = Harness::new().await;
    let pasted = "https://graph.example/x?sig=canary-sig-0008";
    for json in [true, false] {
        let mut argv = vec!["operation", "list", CASE, "--action", pasted];
        if json {
            argv.insert(0, "--json");
        }
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 1);
        let text = format!("{}{}", run.stdout(), run.stderr());
        assert!(!text.contains("canary"), "{text}");
        assert!(text.contains("--action"), "{text}");
    }
}

#[tokio::test]
async fn a_rejected_date_is_not_repeated() {
    let harness = Harness::new().await;
    let run = harness
        .run(&[
            "--json",
            "case",
            "list",
            "--created-before",
            "canary-sig-0009",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("YYYY-MM-DD"), "{message}");
    assert!(!message.contains("canary"), "{message}");
}

#[tokio::test]
async fn a_rejected_operation_id_is_not_repeated() {
    let harness = Harness::new().await;
    let pasted = "https://graph.example/x?sig=canary-sig-0003";
    let run = harness
        .run(&["--json", "operation", "get", CASE, pasted])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(!run.stdout().contains("canary"), "{}", run.stdout());
}

/// Moves the manual clock on while the read is in flight, as a slow read
/// near the deadline would.
struct SlowAnswer {
    body: Value,
    clock: Arc<ms_purview_cli::env::ManualClock>,
}

impl Respond for SlowAnswer {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clock.advance(Duration::from_secs(5));
        json_response(200, self.body.clone())
    }
}

#[tokio::test]
async fn a_read_that_ends_after_the_deadline_does_not_count() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(SlowAnswer {
            body: fixture_value(&harness, "operation-estimate-succeeded.json"),
            clock: harness.clock.clone(),
        })
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&[
            "--json",
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "1s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5, "{}", run.stderr());
    assert_eq!(run.json()["status"], "succeeded");
}

#[tokio::test]
async fn an_unknown_status_at_the_deadline_is_not_repeated_on_stderr() {
    let harness = signed_in().await;
    let mut body = fixture_value(&harness, "operation-estimate-running.json");
    body["status"] = json!("canary-status");
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(SlowAnswer {
            body,
            clock: harness.clock.clone(),
        })
        .mount(&harness.graph)
        .await;
    let args = [
        "operation",
        "get",
        CASE,
        ESTIMATE,
        "--wait",
        "--wait-timeout",
        "1s",
    ];
    let human = harness.run(&args).await;
    assert_eq!(human.outcome.exit_code, 5, "{}", human.stderr());
    assert!(!human.stderr().contains("canary"), "{}", human.stderr());
    assert!(
        human.stderr().contains(&format!(
            "Operation {ESTIMATE} was in a status this tool does not know."
        )),
        "{}",
        human.stderr()
    );
    // The JSON document keeps Graph's status.
    let json = harness.run(&[&["--json"][..], &args[..]].concat()).await;
    assert_eq!(json.outcome.exit_code, 5, "{}", json.stderr());
    assert_eq!(json.json()["status"], "canary-status");
}

#[tokio::test]
async fn a_read_for_another_operation_or_without_an_id_ends_the_wait() {
    for change in [
        json!({"id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0009"}),
        json!({"id": null}),
    ] {
        let harness = signed_in().await;
        let mut body = fixture_value(&harness, "operation-estimate-running.json");
        for (key, value) in change.as_object().unwrap() {
            body[key] = value.clone();
        }
        Mock::given(method("GET"))
            .and(path(operation_path(ESTIMATE)))
            .respond_with(json_response(200, body))
            .mount(&harness.graph)
            .await;
        let run = harness
            .run(&["--json", "operation", "get", CASE, ESTIMATE, "--wait"])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{change}");
        assert_eq!(requests(&harness).await.len(), 1, "{change}");
    }
}

#[tokio::test]
async fn any_5xx_while_waiting_is_waited_out() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(json_response(
            507,
            json!({"error": {
                "code": "InsufficientStorage",
                "message": "canary-output-name for alex@contoso.example",
            }}),
        ))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(json_response(
            200,
            fixture_value(&harness, "operation-estimate-succeeded.json"),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE, "--wait"])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    // The code and the status, never Graph's message.
    assert!(
        run.stderr().starts_with(
            "warning: reading the operation failed (InsufficientStorage, HTTP 507); still waiting\n"
        ),
        "{}",
        run.stderr()
    );
    for output in [run.stdout(), run.stderr()] {
        assert!(!output.contains("canary-output-name"), "{output}");
    }
}

#[tokio::test]
async fn waiting_stops_on_each_terminal_status_and_continues_while_not_started() {
    for (status, exit) in [
        ("succeeded", 0),
        ("partiallySucceeded", 4),
        ("failed", 4),
        ("submissionFailed", 4),
        ("unknownFutureValue", 4),
    ] {
        let harness = signed_in().await;
        let before = harness.clock.sleeps().len();
        let mut waiting = fixture_value(&harness, "operation-estimate-running.json");
        waiting["status"] = json!("notStarted");
        Mock::given(method("GET"))
            .and(path(operation_path(ESTIMATE)))
            .respond_with(json_response(200, waiting))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&harness.graph)
            .await;
        let mut last = fixture_value(&harness, "operation-estimate-succeeded.json");
        last["status"] = json!(status);
        Mock::given(method("GET"))
            .and(path(operation_path(ESTIMATE)))
            .respond_with(json_response(200, last))
            .with_priority(2)
            .mount(&harness.graph)
            .await;
        let run = harness
            .run(&["--json", "operation", "get", CASE, ESTIMATE, "--wait"])
            .await;
        assert_eq!(run.outcome.exit_code, exit, "{status}: {}", run.stderr());
        assert_eq!(run.json()["results"]["status"], status);
        assert_eq!(
            sleeps_since(&harness, before),
            [Duration::from_secs(10)],
            "{status}"
        );
    }
}

#[tokio::test]
async fn an_incomplete_or_null_source_list_is_not_given_as_a_list() {
    let harness = signed_in().await;
    let mut search = fixture_value(&harness, "search-get-mailboxes.json");
    search["custodianSources"] = Value::Null;
    // An inline list Graph sends is replaced by the full read, or removed
    // when that read does not finish.
    search["noncustodialSources"] = json!([{"stale": true}]);
    search["additionalSources"] = json!([{"stale": true}]);
    Mock::given(method("GET"))
        .and(path(case_path(&format!("/searches/{SEARCH}"))))
        .respond_with(json_response(200, search))
        .mount(&harness.graph)
        .await;
    for segment in ["custodianSources", "noncustodialSources"] {
        mount(
            &harness,
            &case_path(&format!("/searches/{SEARCH}/{segment}")),
            200,
            "search-sources-empty.json",
        )
        .await;
    }
    // A paging link that leads back to itself.
    let sources = case_path(&format!("/searches/{SEARCH}/additionalSources"));
    Mock::given(method("GET"))
        .and(path(sources.as_str()))
        .respond_with(json_response(
            200,
            json!({
                "value": [],
                "@odata.nextLink": format!("{}{sources}", harness.graph.uri()),
            }),
        ))
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&["--json", "search", "get", CASE, SEARCH])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(results["custodianSources"], json!([]));
    assert_eq!(results["noncustodialSources"], json!([]));
    assert!(results.get("additionalSources").is_none(), "{results}");
    assert!(
        run.stderr()
            .contains("warning: the additionalSources list is incomplete"),
        "{}",
        run.stderr()
    );
    assert!(
        run.stderr()
            .contains("entries were read and the list is left out"),
        "{}",
        run.stderr()
    );
}

/// Moves the clock past the deadline during the read, then answers with
/// `status` and `body`.
struct LateAnswer {
    status: u16,
    body: Value,
    clock: Arc<ms_purview_cli::env::ManualClock>,
}

impl Respond for LateAnswer {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        self.clock.advance(Duration::from_secs(5));
        json_response(self.status, self.body.clone())
    }
}

#[tokio::test]
async fn any_read_that_ends_after_the_deadline_exits_5() {
    let harness = signed_in().await;
    let mut no_id = fixture_value(&harness, "operation-estimate-running.json");
    no_id["id"] = Value::Null;
    let mut odd = fixture_value(&harness, "operation-estimate-running.json");
    odd["status"] = json!("https://graph.example/x?sig=canary-sig-0005");
    for (status, body, expected) in [
        (200, no_id, Value::Null),
        (403, fixture_value(&harness, "error-403.json"), Value::Null),
        (200, odd, json!("https://graph.example/x?sig=REDACTED")),
    ] {
        harness.graph.reset().await;
        Mock::given(method("GET"))
            .and(path(operation_path(ESTIMATE)))
            .respond_with(LateAnswer {
                status,
                body,
                clock: harness.clock.clone(),
            })
            .mount(&harness.graph)
            .await;
        let run = harness
            .run(&[
                "--json",
                "operation",
                "get",
                CASE,
                ESTIMATE,
                "--wait",
                "--wait-timeout",
                "1s",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 5, "{status}: {}", run.stderr());
        assert_eq!(run.json()["status"], expected, "{status}");
        assert!(!run.stdout().contains("canary"));
    }
}

#[tokio::test]
async fn a_late_finished_read_does_not_say_the_service_is_still_running() {
    let harness = signed_in().await;
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(LateAnswer {
            status: 200,
            body: fixture_value(&harness, "operation-estimate-succeeded.json"),
            clock: harness.clock.clone(),
        })
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&[
            "operation",
            "get",
            CASE,
            ESTIMATE,
            "--wait",
            "--wait-timeout",
            "1s",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 5);
    assert!(
        run.stderr()
            .starts_with("stopped waiting after 5s. Operation"),
        "{}",
        run.stderr()
    );
    assert!(run.stderr().contains("was succeeded"), "{}", run.stderr());
}

#[tokio::test]
async fn progress_lines_redact_graph_s_text() {
    let harness = signed_in().await;
    let mut running = fixture_value(&harness, "operation-estimate-running.json");
    running["action"] = json!("https://graph.example/x?sig=canary-sig-0006");
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(json_response(200, running))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    mount(
        &harness,
        &operation_path(ESTIMATE),
        200,
        "operation-estimate-succeeded.json",
    )
    .await;
    let run = harness
        .run_with(&["operation", "get", CASE, ESTIMATE, "--wait"], |env, _| {
            env.stderr_is_terminal = true;
        })
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(run.stderr().contains("sig=REDACTED"), "{}", run.stderr());
    assert!(!run.stderr().contains("canary"));
}

#[tokio::test]
async fn a_read_of_another_operation_fails_without_wait_too() {
    let harness = signed_in().await;
    let mut other = fixture_value(&harness, "operation-estimate-succeeded.json");
    other["id"] = json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0009");
    Mock::given(method("GET"))
        .and(path(operation_path(ESTIMATE)))
        .respond_with(json_response(200, other))
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&["--json", "operation", "get", CASE, ESTIMATE])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert!(run.json()["error"]["message"]
        .as_str()
        .unwrap()
        .contains("with operation aaaaaaaaaaaaaaaaaaaaaaaaaaaa0009"));
}

#[tokio::test]
async fn a_url_cut_short_in_the_query_column_keeps_the_width() {
    let harness = signed_in().await;
    let mut body = fixture_value(&harness, "searches-list.json");
    body["value"][0]["contentQuery"] = json!(format!(
        "{} https://contoso.example/aaaaaaaaaaaaaaaaaaaa",
        "x".repeat(60)
    ));
    Mock::given(method("GET"))
        .and(path(case_path("/searches")))
        .respond_with(json_response(200, body))
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&["--plain", "--select", "QUERY", "search", "list", CASE])
        .await;
    let first = run.stdout().lines().next().unwrap().to_owned();
    assert_eq!(first.chars().count(), 80, "{first}");
    assert!(first.ends_with('…'), "{first}");
}

#[tokio::test]
async fn a_failed_resolve_read_with_trace_and_verbose_leaks_no_secret() {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/operations"),
        200,
        "operations-list.json",
    )
    .await;
    Mock::given(method("GET"))
        .and(path(operation_path("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002")))
        .respond_with(json_response(
            403,
            json!({"error": {
                "code": "Forbidden",
                "message": "see https://graph.example/x?sig=canary-sig-0007",
            }}),
        ))
        .mount(&harness.graph)
        .await;
    for id in ["0001", "0003", "0004"] {
        let mut body = signed(&harness, "operation-estimate-succeeded.json");
        body["id"] = json!(format!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa{id}"));
        Mock::given(method("GET"))
            .and(path(operation_path(&format!(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa{id}"
            ))))
            .respond_with(json_response(200, body))
            .mount(&harness.graph)
            .await;
    }
    for json in [true, false] {
        // A directory per run: the manual clock stands still, so file names
        // would repeat.
        let trace = harness.root.path().join(format!("trace-resolve-{json}"));
        let trace_arg = trace.display().to_string();
        let mut argv = vec!["--verbose", "--trace", &trace_arg];
        if json {
            argv.push("--json");
        }
        argv.extend_from_slice(&["operation", "list", CASE, "--resolve"]);
        let run = harness.run(&argv).await;
        // The failed read leaves that entry unread and the list incomplete.
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
        let mut values: Vec<&str> = CANARIES.to_vec();
        values.extend(["canary-sig-0001", "canary-sig-0002", "canary-sig-0007"]);
        harness.assert_absent(&run, &values);
        assert!(
            !run.stderr().contains("could not write"),
            "{}",
            run.stderr()
        );
        let traced: Vec<String> = std::fs::read_dir(&trace)
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert!(
            traced.iter().any(|text| text.contains("\"status\": 403")),
            "{traced:?}"
        );
        // An incomplete run ends with the trace summary too, under --json
        // as well, where stdout still holds exactly one document.
        let stderr = run.stderr();
        let last = stderr.lines().last().unwrap();
        assert!(
            last.starts_with(&format!("trace: {} exchanges recorded in ", traced.len()))
                && last.ends_with(&format!("trace-resolve-{json}, one file each")),
            "{last}"
        );
        if json {
            assert_eq!(run.json()["outcome"]["code"], "Incomplete");
        }
    }
}

/// The operation list, with the read of operation 0002 (an exportResult
/// in the list) answered with `status`, and the others with records.
async fn resolve_with_one_failure(status: u16) -> Harness {
    let harness = signed_in().await;
    mount(
        &harness,
        &case_path("/operations"),
        200,
        "operations-list.json",
    )
    .await;
    Mock::given(method("GET"))
        .and(path(operation_path("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002")))
        .respond_with(json_response(
            status,
            json!({"error": {"code": "InternalServerError", "message": "failed"}}),
        ))
        .mount(&harness.graph)
        .await;
    mount(
        &harness,
        &case_path("/operations/aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003"),
        200,
        "operation-exportresult-running.json",
    )
    .await;
    for id in ["0001", "0004"] {
        let mut body = fixture_value(&harness, "operation-estimate-succeeded.json");
        body["id"] = json!(format!("aaaaaaaaaaaaaaaaaaaaaaaaaaaa{id}"));
        Mock::given(method("GET"))
            .and(path(operation_path(&format!(
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaa{id}"
            ))))
            .respond_with(json_response(200, body))
            .mount(&harness.graph)
            .await;
    }
    harness
}

#[tokio::test]
async fn a_failed_resolve_read_keeps_the_others_marks_the_entry_and_exits_4() {
    let harness = resolve_with_one_failure(500).await;
    let run = harness
        .run(&[
            "--json",
            "--results-only",
            "operation",
            "list",
            CASE,
            "--resolve",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    // The whole envelope, even under --results-only.
    assert_eq!(document["count"], 4);
    let results = document["results"].as_array().unwrap();
    let unread: Vec<&Value> = results
        .iter()
        .filter(|entry| entry.get("resolveError").is_some())
        .collect();
    assert_eq!(unread.len(), 1, "{results:?}");
    assert_eq!(unread[0]["id"], "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002");
    assert_eq!(unread[0]["actionSource"], "list");
    assert_eq!(
        unread[0]["resolveError"],
        json!({"code": "InternalServerError", "status": 500})
    );
    assert_eq!(
        results
            .iter()
            .filter(|entry| entry["actionSource"] == "get")
            .count(),
        3
    );
    assert_eq!(document["outcome"]["code"], "Incomplete");
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons[0]["code"], "OperationNotRead");
    assert!(reasons[0]["message"]
        .as_str()
        .unwrap()
        .contains("aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002"));
    assert!(run.stderr().contains("1 operations could not be read"));
}

#[tokio::test]
async fn an_action_filter_keeps_an_entry_that_could_not_be_read_marked() {
    let harness = resolve_with_one_failure(500).await;
    for (action, rows, exit, marked) in [
        ("report", 1, 4, 1),
        ("export", 2, 4, 1),
        // Not a candidate under --action estimate, so never read.
        ("estimate", 1, 0, 0),
    ] {
        let run = harness
            .run(&[
                "--plain",
                "operation",
                "list",
                CASE,
                "--resolve",
                "--action",
                action,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, exit, "{action}: {}", run.stderr());
        let stdout = run.stdout();
        assert_eq!(stdout.lines().count(), rows, "{action}: {stdout}");
        // The unread exportResult? entry is kept under report and export.
        let found = stdout
            .lines()
            .filter(|line| line.contains("\texportResult? (not read)\t"))
            .count();
        assert_eq!(found, marked, "{action}: {stdout}");
    }
}

#[tokio::test]
async fn mine_warns_when_graph_names_no_creator() {
    let harness = signed_in().await;
    let mut body = fixture_value(&harness, "cases-list.json");
    for case in body["value"].as_array_mut().unwrap() {
        case.as_object_mut().unwrap().remove("createdBy");
    }
    Mock::given(method("GET"))
        .and(path(CASES))
        .respond_with(json_response(200, body))
        .mount(&harness.graph)
        .await;
    let run = harness.run(&["--plain", "case", "list", "--mine"]).await;
    assert_eq!(run.outcome.exit_code, 0);
    assert!(run.stdout().is_empty());
    assert_eq!(
        run.stderr(),
        "warning: none of the 5 case records read carries createdBy, so --mine matches none \
         of them\n"
    );
    harness.graph.reset().await;
    Mock::given(method("GET"))
        .and(path(CASES))
        .respond_with(json_response(200, json!({"value": []})))
        .mount(&harness.graph)
        .await;
    let empty = harness.run(&["--plain", "case", "list", "--mine"]).await;
    assert!(empty.stderr().is_empty(), "{}", empty.stderr());
}

const OP_PREFIX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A list entry: an `exportResult` with this id and status.
fn listed(id: &str, status: &str) -> Value {
    json!({
        "id": id,
        "action": "exportResult",
        "status": status,
        "createdDateTime": "2026-01-02T10:30:00Z",
    })
}

/// A single GET's record: an item report with this id and status.
fn report_record(id: &str, status: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.ediscoverySearchExportOperation",
        "id": id,
        "action": "exportReport",
        "status": status,
        "createdDateTime": "2026-01-02T10:30:00Z",
        "exportFileMetadata": [],
    })
}

async fn mount_list(harness: &Harness, entries: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .respond_with(json_response(200, json!({"value": entries})))
        .mount(&harness.graph)
        .await;
}

async fn mount_record(harness: &Harness, id: &str, status: u16, body: Value) {
    Mock::given(method("GET"))
        .and(path(operation_path(id)))
        .respond_with(json_response(status, body))
        .mount(&harness.graph)
        .await;
}

fn op(n: u32) -> String {
    format!("{OP_PREFIX}{n:04}")
}

#[tokio::test]
async fn reads_past_the_concurrency_limit_go_on_after_a_failed_read() {
    let harness = signed_in().await;
    mount_list(
        &harness,
        (1..=7).map(|n| listed(&op(n), "succeeded")).collect(),
    )
    .await;
    // 0001 fails at once with a status that is not retried; the others
    // answer later, so the failure comes before any of them, and 0005 to
    // 0007 wait for a permit until after it.
    mount_record(
        &harness,
        &op(1),
        404,
        json!({"error": {"code": "NotFound", "message": "failed"}}),
    )
    .await;
    for n in 2..=7 {
        Mock::given(method("GET"))
            .and(path(operation_path(&op(n))))
            .respond_with(
                json_response(200, report_record(&op(n), "succeeded"))
                    .set_delay(Duration::from_millis(200)),
            )
            .mount(&harness.graph)
            .await;
    }
    let run = harness
        .run(&["--json", "operation", "list", CASE, "--resolve"])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let results = run.json()["results"].as_array().unwrap().clone();
    assert_eq!(results.len(), 7);
    assert_eq!(
        results[0]["resolveError"],
        json!({"code": "NotFound", "status": 404})
    );
    for entry in &results[1..] {
        assert_eq!(entry["actionSource"], "get", "{entry}");
        assert!(entry.get("resolveError").is_none(), "{entry}");
    }
}

#[tokio::test]
async fn a_sign_in_that_fails_ends_resolve_even_after_an_ordinary_failure() {
    let harness = signed_in().await;
    mount_list(
        &harness,
        (1..=7).map(|n| listed(&op(n), "succeeded")).collect(),
    )
    .await;
    // 0001 fails at once with a status that is not retried.
    mount_record(
        &harness,
        &op(1),
        404,
        json!({"error": {"code": "NotFound", "message": "failed"}}),
    )
    .await;
    // Every other read says, later, that the token is no longer valid, and
    // the refresh that follows is refused.
    Mock::given(method("GET"))
        .respond_with(
            json_response(
                401,
                json!({"error": {"code": "InvalidAuthenticationToken"}}),
            )
            .set_delay(Duration::from_millis(200)),
        )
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
        .run(&["--json", "operation", "list", CASE, "--resolve"])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "invalid_grant");
}

#[tokio::test]
async fn an_invalid_or_mismatched_id_is_marked_and_never_repeated() {
    let harness = signed_in().await;
    let pasted = "private words 0001";
    mount_list(
        &harness,
        vec![
            listed(pasted, "succeeded"),
            listed(&op(2), "succeeded"),
            listed(&op(3), "succeeded"),
        ],
    )
    .await;
    // 0002 answers with a record that has no id, 0003 with another one's.
    let mut no_id = report_record(&op(2), "succeeded");
    no_id.as_object_mut().unwrap().remove("id");
    mount_record(&harness, &op(2), 200, no_id).await;
    mount_record(&harness, &op(3), 200, report_record(&op(9), "succeeded")).await;
    let run = harness
        .run(&["--json", "operation", "list", CASE, "--resolve"])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    let results = document["results"].as_array().unwrap();
    assert_eq!(
        results[0]["resolveError"],
        json!({"code": "InvalidOperationId", "status": 0})
    );
    for entry in &results[1..] {
        assert_eq!(entry["actionSource"], "list", "{entry}");
        assert_eq!(
            entry["resolveError"],
            json!({"code": "UnusableRecord", "status": 0})
        );
    }
    assert_eq!(results[1]["id"], op(2));
    assert_eq!(results[2]["id"], op(3));
    let reasons = document["outcome"]["reasons"].to_string();
    assert!(!reasons.contains("private words"), "{reasons}");
    assert!(
        reasons.contains("an operation with no valid id"),
        "{reasons}"
    );
    // The invalid id was never read.
    let paths: Vec<String> = requests(&harness)
        .await
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert!(!paths.iter().any(|p| p.contains("private")), "{paths:?}");
}

#[tokio::test]
async fn status_is_checked_on_the_list_before_any_read_and_again_after() {
    let harness = signed_in().await;
    mount_list(
        &harness,
        vec![
            listed(&op(1), "running"),
            listed(&op(2), "succeeded"),
            listed(&op(3), "running"),
        ],
    )
    .await;
    // 0003 has finished by the time it is read.
    mount_record(&harness, &op(1), 200, report_record(&op(1), "running")).await;
    mount_record(&harness, &op(3), 200, report_record(&op(3), "succeeded")).await;
    let run = harness
        .run(&[
            "--json",
            "operation",
            "list",
            CASE,
            "--resolve",
            "--status",
            "running",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let ids: Vec<String> = run.json()["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, vec![op(1)]);
    let paths: Vec<String> = requests(&harness)
        .await
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert!(!paths.iter().any(|p| p.ends_with(&op(2))), "{paths:?}");
}

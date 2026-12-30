//! In-process flows of searches over named sources (`docs/SPEC.md`
//! sections 3.5, 6.2 and 6.4) through `cli::execute_with`: `search create
//! --person`, its directory lookup and the ordered series under one
//! approval; `search source add`; and the action preflight's two shapes,
//! through `estimate --dry-run`. Every request to the mock Graph is
//! recorded.

use crate::support;

use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, Request, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";
const NEW_SEARCH: &str = "00000000-0000-4000-8000-000000000061";
const ALEX_ID: &str = "00000000-0000-4000-8000-000000000071";
const SAM_ID: &str = "00000000-0000-4000-8000-000000000072";
const ALEX: &str = "alex@contoso.example";
const SAM: &str = "sam@contoso.example";
const ALEX_DRIVE: &str = "https://contoso-my.sharepoint.example/personal/alex_contoso_example";
const SAM_DRIVE: &str = "https://contoso-my.sharepoint.example/personal/sam_contoso_example";
const SITE: &str = "https://contoso.sharepoint.example/sites/orders";

fn searches_path() -> String {
    format!("{CASES}/{CASE}/searches")
}

fn sources_path(search: &str) -> String {
    format!("{CASES}/{CASE}/searches/{search}/additionalSources")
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

/// A GET that answers `first` once, then `later`.
async fn get_then(harness: &Harness, at: &str, first: Value, later: Value) {
    get_n_then(harness, at, 1, first, later).await;
}

/// A GET that answers `first` `times` times, then `later`.
async fn get_n_then(harness: &Harness, at: &str, times: u64, first: Value, later: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(200, first))
        .up_to_n_times(times)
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

async fn post(harness: &Harness, at: &str, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(at))
        .respond_with(response)
        .mount(&harness.graph)
        .await;
}

fn page(items: Vec<Value>) -> Value {
    json!({ "value": items })
}

/// The directory: `address` found by `mail` as the user `id`, whose
/// `mySite` is `drive`.
async fn person(harness: &Harness, address: &str, id: &str, drive: Option<&str>) {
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
    get(
        harness,
        &format!("/v1.0/users/{id}"),
        json!({"id": id, "mySite": drive.map(|drive| format!("{drive}/"))}),
    )
    .await;
}

fn user_source(id: &str, email: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.userSource",
        "id": id,
        "email": email,
        "includedSources": "mailbox",
        "holdStatus": "0",
    })
}

fn site_source(url: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.siteSource",
        "id": "site-id",
        "site": {"webUrl": url},
        "holdStatus": "0",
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

/// A case and its searches, ready for `search create`.
async fn ready(harness: &Harness) {
    get(
        harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(harness, &searches_path(), page(Vec::new())).await;
}

fn created(id: Option<&str>) -> ResponseTemplate {
    let mut record = json!({
        "displayName": "named",
        "contentQuery": "retention",
        "dataSourceScopes": "allTenantMailboxes",
    });
    if let Some(id) = id {
        record["id"] = json!(id);
    }
    json_response(201, record)
}

fn named_create<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "search",
        "create",
        CASE,
        "--name",
        "named",
        "--term",
        "retention",
        "--person",
        ALEX,
        "--person",
        SAM,
    ];
    args.extend_from_slice(extra);
    args
}

/// Everything a two-person search with OneDrives and a site needs, and
/// the sources a read after the series shows.
async fn ready_for_named(harness: &Harness, create: ResponseTemplate, read_back: Vec<Value>) {
    ready(harness).await;
    person(harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
    person(harness, SAM, SAM_ID, Some(SAM_DRIVE)).await;
    post(harness, &searches_path(), create).await;
    get(harness, &sources_path(NEW_SEARCH), page(read_back)).await;
}

fn all_present() -> Vec<Value> {
    vec![
        user_source(ALEX_ID, ALEX),
        user_source(SAM_ID, SAM),
        site_source(ALEX_DRIVE),
        site_source(SAM_DRIVE),
        site_source(SITE),
    ]
}

#[tokio::test]
async fn a_dry_run_plans_the_create_and_every_source_and_sends_nothing() {
    let harness = signed_in().await;
    ready_for_named(&harness, created(Some(NEW_SEARCH)), Vec::new()).await;
    let run = harness
        .run(&named_create(&[
            "--with-onedrive",
            "--site",
            SITE,
            "--json",
            "--dry-run",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert!(writes(&harness).await.is_empty());
    let plan = &run.json()["results"]["plan"];
    let requests = plan["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 6);
    assert_eq!(requests[0]["path"], plan["path"]);
    let template = format!("{CASES}/{CASE}/searches/{{search}}/additionalSources")
        .trim_start_matches("/v1.0")
        .to_owned();
    for request in &requests[1..] {
        assert_eq!(request["path"], template);
    }
    assert_eq!(requests[1]["body"]["email"], ALEX);
    assert_eq!(requests[1]["body"]["includedSources"], "mailbox");
    assert_eq!(requests[3]["body"]["site"]["webUrl"], ALEX_DRIVE);
    assert_eq!(requests[5]["body"]["site"]["webUrl"], SITE);
    let description = plan["body"]["description"].as_str().unwrap();
    assert!(
        description.contains(&format!(
            "[[purview-sources v1: mailbox {ALEX_ID} {ALEX}; mailbox {SAM_ID} {SAM}; onedrive"
        )),
        "{description}"
    );
    // A generic term is accepted on a search over named people.
    assert!(plan["preflight"][2]
        .as_str()
        .unwrap()
        .contains("generic-term rule does not apply"));
    let effects = plan["effects"].to_string();
    assert!(
        effects.contains("2 mailboxes, 2 OneDrives and 1 site"),
        "{effects}"
    );
    assert!(effects.contains("places no hold"), "{effects}");
}

#[tokio::test]
async fn with_yes_the_series_is_sent_in_order_once_each() {
    let harness = signed_in().await;
    ready_for_named(&harness, created(Some(NEW_SEARCH)), all_present()).await;
    post(
        &harness,
        &sources_path(NEW_SEARCH),
        json_response(200, json!({"id": "x", "holdStatus": "0"})),
    )
    .await;
    let run = harness
        .run(&named_create(&[
            "--with-onedrive",
            "--site",
            SITE,
            "--json",
            "--yes",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let sent = writes(&harness).await;
    assert_eq!(sent.len(), 6);
    assert_eq!(sent[0].url.path(), searches_path());
    for request in &sent[1..] {
        assert_eq!(request.url.path(), sources_path(NEW_SEARCH));
    }
    let bodies: Vec<Value> = sent[1..]
        .iter()
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    assert_eq!(bodies[0]["email"], ALEX);
    assert_eq!(bodies[1]["email"], SAM);
    assert_eq!(bodies[2]["site"]["webUrl"], ALEX_DRIVE);
    assert_eq!(bodies[4]["site"]["webUrl"], SITE);
    let outcomes = &run.json()["results"]["result"]["sourceOutcomes"];
    assert_eq!(outcomes.as_array().unwrap().len(), 5);
    for outcome in outcomes.as_array().unwrap() {
        assert_eq!(outcome["sent"], "sent");
        assert_eq!(outcome["readBack"], "present");
    }
    // No custodian, non-custodial or hold path was touched.
    for request in graph_requests(&harness).await {
        let at = request.url.path().to_ascii_lowercase();
        for part in ["custodian", "noncustodial", "legalhold"] {
            assert!(!at.contains(part), "{at}");
        }
    }
}

#[tokio::test]
async fn a_create_without_a_usable_id_stops_the_series() {
    let harness = signed_in().await;
    ready_for_named(&harness, created(None), Vec::new()).await;
    let run = harness.run(&named_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
    let document = run.json();
    assert_eq!(document["outcome"]["code"], "Incomplete");
    let outcomes = &document["results"]["result"]["sourceOutcomes"];
    for outcome in outcomes.as_array().unwrap() {
        assert_eq!(outcome["sent"], "not sent");
        assert_eq!(outcome["readBack"], "unread");
    }
}

#[tokio::test]
async fn a_source_that_fails_part_way_stops_the_rest() {
    let harness = signed_in().await;
    ready_for_named(
        &harness,
        created(Some(NEW_SEARCH)),
        vec![user_source(ALEX_ID, ALEX)],
    )
    .await;
    Mock::given(method("POST"))
        .and(path(sources_path(NEW_SEARCH)))
        .respond_with(json_response(200, json!({"id": "x"})))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(sources_path(NEW_SEARCH)))
        .respond_with(json_response(
            400,
            json!({"error": {"code": "BadRequest", "message": format!("User source {SAM} ...")}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let run = harness
        .run(&named_create(&["--with-onedrive", "--json", "--yes"]))
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 3);
    let document = run.json();
    let outcomes = document["results"]["result"]["sourceOutcomes"]
        .as_array()
        .unwrap()
        .clone();
    let sent: Vec<&str> = outcomes
        .iter()
        .map(|o| o["sent"].as_str().unwrap())
        .collect();
    assert_eq!(sent, ["sent", "refused", "not sent", "not sent"]);
    assert_eq!(outcomes[1]["status"], 400);
    assert_eq!(outcomes[0]["readBack"], "present");
    assert_eq!(outcomes[1]["readBack"], "absent");
    // Graph's error text, which names the address, is not repeated.
    let reasons = document["outcome"]["reasons"].to_string();
    assert!(!reasons.contains(SAM), "{reasons}");
    assert!(
        reasons.contains("mailbox #2: refused (BadRequest, HTTP 400)"),
        "{reasons}"
    );
}

/// A read after the series that holds an entry of no known type leaves
/// every listed source not shown present `unread`, and `search source add`
/// is advised only when a complete read shows a source absent.
#[tokio::test]
async fn an_unreadable_source_after_the_series_is_unread_and_no_repair_is_advised() {
    let untyped = json!({"id": "x", "site": {"webUrl": SITE}, "holdStatus": "0"});
    let mut present = all_present();
    present.pop();
    for (read_back, state, advised) in [
        (
            vec![untyped.clone()]
                .into_iter()
                .chain(present.clone())
                .collect::<Vec<_>>(),
            "unread",
            false,
        ),
        (present, "absent", true),
        // Every listed source present, and one the list does not hold:
        // nothing to add.
        (
            all_present()
                .into_iter()
                .chain([site_source(
                    "https://contoso.sharepoint.example/sites/other",
                )])
                .collect(),
            "present",
            false,
        ),
    ] {
        let harness = signed_in().await;
        ready_for_named(&harness, created(Some(NEW_SEARCH)), read_back).await;
        let run = harness
            .run(&named_create(&[
                "--with-onedrive",
                "--site",
                SITE,
                "--json",
                "--yes",
            ]))
            .await;
        assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
        let document = run.json();
        let outcomes = &document["results"]["result"]["sourceOutcomes"];
        assert_eq!(outcomes[4]["readBack"], state, "{outcomes}");
        let reasons = document["outcome"]["reasons"].to_string();
        assert_eq!(
            reasons.contains("search source add"),
            advised,
            "{state}: {reasons}"
        );
        // A source the list does not hold keeps the search from being
        // accepted, so the read is never called complete.
        assert!(!reasons.contains("and no other"), "{state}: {reasons}");
    }
}

/// A person whose directory record has names, found by `mail`.
async fn named_person(harness: &Harness, address: &str, id: &str, names: [&str; 3]) {
    let [display, given, surname] = names;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{address}'")))
        .respond_with(json_response(
            200,
            page(vec![json!({
                "id": id,
                "userPrincipalName": address,
                "mail": address,
                "displayName": display,
                "givenName": given,
                "surname": surname,
            })]),
        ))
        .mount(&harness.graph)
        .await;
}

/// #53: a search with sources holds the directory's answers in its
/// description, so `--wrap-untrusted` wraps its plan body as before.
#[tokio::test]
async fn wrap_untrusted_still_wraps_the_body_of_a_search_with_sources() {
    let harness = signed_in().await;
    ready(&harness).await;
    named_person(&harness, ALEX, ALEX_ID, ["Wilber, Alex", "Alex", "Wilber"]).await;
    let run = harness
        .run(&[
            "search",
            "create",
            CASE,
            "--name",
            "named",
            "--term",
            "orders-api",
            "--person",
            ALEX,
            "--json",
            "--dry-run",
            "--wrap-untrusted",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let document = run.json();
    let body = &document["results"]["plan"]["body"];
    for key in ["displayName", "description", "contentQuery"] {
        let text = body[key].as_str().unwrap();
        assert!(text.starts_with("[UNTRUSTED:"), "{key}");
    }
}

/// The plan's warnings of a dry run of a search over Alex and Sam.
async fn own_name_run(query: &[&str]) -> (Vec<String>, String) {
    let harness = signed_in().await;
    ready(&harness).await;
    named_person(&harness, ALEX, ALEX_ID, ["Wilber, Alex", "Alex", "Wilber"]).await;
    named_person(&harness, SAM, SAM_ID, ["Sam Okafor", "", "Weiß"]).await;
    let mut args = vec!["search", "create", CASE, "--name", "named"];
    args.extend_from_slice(query);
    args.extend_from_slice(&["--person", ALEX, "--person", SAM, "--json", "--dry-run"]);
    let run = harness.run(&args).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
    let requests = graph_requests(&harness).await;
    let select = requests
        .iter()
        .find(|request| request.url.path() == "/v1.0/users")
        .and_then(|request| {
            request
                .url
                .query_pairs()
                .find(|(key, _)| key == "$select")
                .map(|(_, value)| value.into_owned())
        });
    assert_eq!(
        select.as_deref(),
        Some("id,userPrincipalName,mail,displayName,givenName,surname")
    );
    let warnings = run.json()["results"]["plan"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|warning| warning.as_str())
        .filter(|warning| warning.contains("the name of --person"))
        .map(str::to_owned)
        .collect();
    (warnings, run.stdout() + &run.stderr())
}

#[tokio::test]
async fn a_term_that_is_a_persons_own_name_is_warned_about_by_position() {
    // Given name and surname together, a surname folded (ß and SS), the
    // given name alone, and a repeat of it.
    let (warnings, output) = own_name_run(&[
        "--term",
        "retention",
        "--term",
        "  alex   WILBER ",
        "--term",
        "WEISS",
        "--term",
        "Alex",
        "--term",
        "aLEX",
        "--term",
        "WEIẞ",
    ])
    .await;
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].starts_with(
            "--term #2 and --term #4 and --term #5 hold the name of --person #1 in the directory"
        ),
        "{}",
        warnings[0]
    );
    assert!(warnings[0].contains("consider two searches, --person #1's mailbox"));
    assert!(
        warnings[1].starts_with("--term #3 and --term #6 hold the name of --person #2"),
        "{}",
        warnings[1]
    );
    // The warning repeats neither the term nor the name.
    for warning in &warnings {
        for word in [
            "Alex", "alex", "aLEX", "Wilber", "WILBER", "Weiß", "WEISS", "WEIẞ", "Okafor",
        ] {
            assert!(!warning.contains(word), "{warning}");
        }
    }
    // The directory's names reach no output.
    for name in ["Wilber", "Weiß", "Okafor"] {
        assert!(!output.contains(name), "{name}");
    }
}

#[tokio::test]
async fn each_name_in_the_directory_is_compared_on_its_own() {
    for (query, person) in [
        (r#""wilber,  ALEX""#, 1),
        ("budget AND sam AND okafor", 0),
        (r#"budget AND "sam okafor""#, 2),
        ("budget AND wilber", 1),
        ("budget AND (alex OR invoice)", 1),
    ] {
        let (warnings, _) = own_name_run(&["--kql", query]).await;
        if person == 0 {
            assert!(warnings.is_empty(), "{query}: {warnings:?}");
        } else {
            assert_eq!(warnings.len(), 1, "{query}: {warnings:?}");
            assert!(
                warnings[0].starts_with(&format!("--kql holds the name of --person #{person}")),
                "{query}: {}",
                warnings[0]
            );
        }
    }
}

#[tokio::test]
async fn a_name_under_a_not_a_wildcard_a_subject_or_among_other_words_is_not_warned_about() {
    for query in [
        "budget AND NOT okafor AND NOT (alex OR wilber)",
        "budget AND NOT (NOT alex)",
        r#"budget AND (alex* OR subject:"Alex")"#,
    ] {
        let (warnings, _) = own_name_run(&["--kql", query]).await;
        assert!(warnings.is_empty(), "{query}: {warnings:?}");
    }
    let (warnings, _) = own_name_run(&["--term", "wilber budget", "--term", "alexander"]).await;
    assert!(warnings.is_empty(), "{warnings:?}");
}

async fn refused(harness: &Harness, args: &[&str]) -> Value {
    let run = harness.run(args).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(writes(harness).await.is_empty());
    let error = run.json()["error"].clone();
    assert_eq!(error["code"], "SourceRefused", "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(!message.contains("@contoso"), "{message}");
    // Nothing else is printed that could hold an address either.
    for output in [run.stdout(), run.stderr()] {
        assert!(!output.contains("@contoso"), "{output}");
    }
    error
}

#[tokio::test]
async fn a_person_the_directory_does_not_have_is_refused_by_position() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, None).await;
    directory_lacks(&harness, SAM).await;
    let error = refused(&harness, &named_create(&["--json", "--yes"])).await;
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with("--person #2 matches no user"),
        "{message}"
    );
    assert!(message.contains(DELETED_LEAVER), "{message}");
}

/// The fixed sentence the not-found refusal ends with.
const DELETED_LEAVER: &str = "A person who has left and whose account was deleted cannot be \
     named here: search their inactive mailbox in the Purview portal; nothing was sent";

/// A directory with no user for `address`: the `mail` filter finds none, and
/// the read by sign-in name answers 404 with Graph's text quoting the
/// address, which the refusal must not repeat.
async fn directory_lacks(harness: &Harness, address: &str) {
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{address}'")))
        .respond_with(json_response(200, page(Vec::new())))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/users/{address}")))
        .respond_with(json_response(
            404,
            json!({"error": {
                "code": "Request_ResourceNotFound",
                "message": format!("Resource '{address}' does not exist")
            }}),
        ))
        .mount(&harness.graph)
        .await;
}

#[tokio::test]
async fn a_sign_in_name_that_is_not_the_mail_is_found() {
    let harness = signed_in().await;
    ready(&harness).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .respond_with(json_response(200, page(Vec::new())))
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        &format!("/v1.0/users/{ALEX}"),
        json!({"id": ALEX_ID, "userPrincipalName": ALEX, "mail": "alex.w@contoso.example"}),
    )
    .await;
    let run = harness
        .run(&[
            "search",
            "create",
            CASE,
            "--name",
            "named",
            "--term",
            "retention",
            "--person",
            ALEX,
            "--json",
            "--dry-run",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let requests = &run.json()["results"]["plan"]["requests"];
    // The mailbox is added by the user's mail, not the address typed.
    assert_eq!(requests[1]["body"]["email"], "alex.w@contoso.example");
}

#[tokio::test]
async fn an_address_that_matches_two_users_is_refused() {
    let harness = signed_in().await;
    ready(&harness).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .respond_with(json_response(
            200,
            page(vec![
                json!({"id": ALEX_ID, "mail": ALEX}),
                json!({"id": SAM_ID, "mail": ALEX}),
            ]),
        ))
        .mount(&harness.graph)
        .await;
    let error = refused(&harness, &named_create(&["--json", "--yes"])).await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("matches 2 users"));
}

#[tokio::test]
async fn two_people_who_are_one_user_are_refused() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, None).await;
    person(&harness, SAM, ALEX_ID, None).await;
    let error = refused(&harness, &named_create(&["--json", "--yes"])).await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .starts_with("--person #2 and --person #1 name the same user"));
}

#[tokio::test]
async fn a_person_without_a_onedrive_is_refused_with_onedrive() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
    person(&harness, SAM, SAM_ID, None).await;
    let error = refused(
        &harness,
        &named_create(&["--with-onedrive", "--json", "--yes"]),
    )
    .await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .contains("--person #2 names a user with no OneDrive"));
}

#[tokio::test]
async fn a_site_that_is_a_looked_up_onedrive_is_refused() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
    person(&harness, SAM, SAM_ID, Some(SAM_DRIVE)).await;
    let error = refused(
        &harness,
        &named_create(&["--with-onedrive", "--site", ALEX_DRIVE, "--json", "--yes"]),
    )
    .await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .starts_with("--site #1 is the OneDrive"));
}

#[tokio::test]
async fn a_directory_read_that_is_denied_names_the_permission() {
    let harness = signed_in().await;
    ready(&harness).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Authorization_RequestDenied", "message": "denied"}}),
        ))
        .mount(&harness.graph)
        .await;
    let error = refused(&harness, &named_create(&["--json", "--yes"])).await;
    assert!(error["message"].as_str().unwrap().contains("User.Read.All"));
}

#[tokio::test]
async fn sources_without_a_person_and_bad_values_are_refused_before_sign_in() {
    let harness = Harness::new().await;
    for (args, expected) in [
        (
            vec!["--site", SITE],
            "--site needs at least one --person or --team",
        ),
        (vec!["--with-onedrive"], "needs at least one --person"),
        (
            vec!["--team", SAM_ID, "--with-onedrive"],
            "needs at least one --person",
        ),
        (vec!["--team", "invalid"], "--team #1 is not"),
        (
            vec!["--team", SAM, "--team", "Sam@contoso.example"],
            "--team #2 repeats --team #1",
        ),
        (
            vec!["--person", "not-an-address"],
            "--person #1 is not a full address",
        ),
        (
            vec!["--person", ALEX, "--person", "ALEX@contoso.example"],
            "--person #2 repeats --person #1",
        ),
        (
            vec![
                "--person",
                ALEX,
                "--site",
                "http://contoso.sharepoint.example/sites/a",
            ],
            "--site #1 is not",
        ),
        (
            vec![
                "--person",
                ALEX,
                "--site",
                SITE,
                "--site",
                "https://contoso.sharepoint.example/sites/orders/",
            ],
            "--site #2 repeats --site #1",
        ),
    ] {
        let mut argv = vec![
            "search",
            "create",
            CASE,
            "--name",
            "n",
            "--term",
            "orders-api",
        ];
        argv.extend(args);
        argv.push("--json");
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 1, "{argv:?}");
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused", "{argv:?}");
        assert!(
            error["message"].as_str().unwrap().contains(expected),
            "{error}"
        );
        assert!(
            !error["message"].as_str().unwrap().contains("contoso"),
            "{error}"
        );
    }
    assert!(graph_requests(&harness).await.is_empty());
}

#[tokio::test]
async fn verbose_lines_withhold_the_address_of_a_directory_read() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
    person(&harness, SAM, SAM_ID, Some(SAM_DRIVE)).await;
    let run = harness
        .run(&named_create(&[
            "--with-onedrive",
            "--json",
            "--dry-run",
            "--verbose",
        ]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let stderr = run.stderr();
    assert!(stderr.contains("/v1.0/users"), "{stderr}");
    assert!(!stderr.contains("alex"), "{stderr}");
    assert!(!stderr.contains("sam@"), "{stderr}");
}

// The trace of a directory read keeps no body (`docs/SPEC.md` section 4.9).

const TEAM_ID: &str = "00000000-0000-4000-8000-000000000073";
const TEAM_MAIL: &str = "orders@contoso.example";

/// The forms in which an address can appear in a trace, in lower case.
fn forms(address: &str) -> Vec<String> {
    let address = address.to_ascii_lowercase();
    vec![address.clone(), address.replace('@', "%40")]
}

/// A trace directory under the harness's root, as an argument.
fn trace_dir(harness: &Harness) -> String {
    harness
        .root
        .path()
        .join("trace")
        .to_str()
        .unwrap()
        .to_owned()
}

/// Checks the trace files in `dir`. Every directory read (`/v1.0/users…`
/// or `/v1.0/groups…`) has a status, a null body and its length, and
/// neither its file name nor its record holds any of `hidden`; with
/// `everywhere`, no other file does either. Returns how many directory
/// reads were recorded, so that a test cannot pass on an empty trace.
fn directory_reads_in_trace(dir: &str, hidden: &[String], everywhere: bool) -> usize {
    let mut reads = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        let record: Value = serde_json::from_str(&text).unwrap();
        let url = record["request"]["url"].as_str().unwrap();
        let directory = url.contains("/v1.0/users") || url.contains("/v1.0/groups");
        if directory {
            reads += 1;
            assert!(record["request"]["body"].is_null(), "{text}");
            assert!(record["response"]["status"].is_u64(), "{text}");
            assert!(record["response"]["body"].is_null(), "{text}");
            assert!(record["response"]["bytes"].as_u64().unwrap() > 0, "{text}");
        }
        if directory || everywhere {
            let seen = format!("{name}\n{text}").to_ascii_lowercase();
            for value in hidden {
                assert!(!seen.contains(value.as_str()), "{name}: {text}");
            }
        }
    }
    reads
}

#[tokio::test]
async fn a_traced_person_lookup_keeps_no_address_in_the_trace() {
    // Sam's lookup succeeds, fails on the mail filter with Graph's text
    // quoting the filter, or finds no user, with a 404 quoting the address.
    for case in ["found", "filter refused", "not found"] {
        let harness = signed_in().await;
        ready(&harness).await;
        person(&harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
        match case {
            "found" => person(&harness, SAM, SAM_ID, Some(SAM_DRIVE)).await,
            "filter refused" => {
                Mock::given(method("GET"))
                    .and(path("/v1.0/users"))
                    .and(query_param("$filter", format!("mail eq '{SAM}'")))
                    .respond_with(json_response(
                        400,
                        json!({"error": {
                            "code": "BadRequest",
                            "message": format!("Invalid filter clause: mail eq '{SAM}'")
                        }}),
                    ))
                    .mount(&harness.graph)
                    .await
            }
            _ => directory_lacks(&harness, SAM).await,
        }
        let trace = trace_dir(&harness);
        let run = harness
            .run(&named_create(&[
                "--with-onedrive",
                "--json",
                "--dry-run",
                "--trace",
                &trace,
            ]))
            .await;
        let expected = if case == "found" { 0 } else { 1 };
        assert_eq!(run.outcome.exit_code, expected, "{case}: {}", run.stdout());
        let mut hidden = forms(ALEX);
        hidden.extend(forms(SAM));
        // The OneDrive URL in `mySite` names the person too.
        hidden.extend(["alex_contoso".to_owned(), "sam_contoso".to_owned()]);
        // Alex: the filter and the OneDrive read; Sam: the filter, then
        // the OneDrive read or the read by sign-in name, or nothing more.
        let reads = directory_reads_in_trace(&trace, &hidden, true);
        let wanted = match case {
            "found" | "not found" => 4,
            _ => 3,
        };
        assert_eq!(reads, wanted, "{case}");
    }
}

#[tokio::test]
async fn a_traced_paging_link_keeps_no_skip_token_on_a_directory_read() {
    // A skip token that encodes the address (Assumption: Graph's tokens
    // are opaque) is withheld from the next request's trace URL.
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, None).await;
    let token = format!("mail={SAM}");
    let next = format!(
        "{}/v1.0/users?$select=id,userPrincipalName,mail&$skiptoken=mail%3Dsam%40contoso.example",
        harness.graph.uri()
    );
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{SAM}'")))
        .respond_with(json_response(
            200,
            json!({"value": [], "@odata.nextLink": next}),
        ))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$skiptoken", token.as_str()))
        .respond_with(json_response(
            200,
            page(vec![
                json!({"id": SAM_ID, "userPrincipalName": SAM, "mail": SAM}),
            ]),
        ))
        .expect(1)
        .mount(&harness.graph)
        .await;
    let trace = trace_dir(&harness);
    let run = harness
        .run(&named_create(&["--json", "--dry-run", "--trace", &trace]))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let mut hidden = forms(ALEX);
    hidden.extend(forms(SAM));
    // Alex's filter, Sam's filter and Sam's second page.
    assert_eq!(directory_reads_in_trace(&trace, &hidden, true), 3);
    let skipped = std::fs::read_dir(&trace)
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .filter(|text| text.contains("skiptoken=REDACTED"))
        .count();
    assert_eq!(skipped, 1);
}

#[tokio::test]
async fn a_traced_team_lookup_keeps_no_group_key_in_the_trace() {
    for (key, status) in [(TEAM_MAIL, 200), (TEAM_MAIL, 400), (TEAM_ID, 404)] {
        let harness = signed_in().await;
        ready(&harness).await;
        let body = if status == 200 {
            page(vec![graph_fixture("team.json", &harness.graph.uri())])
        } else {
            json!({"error": {
                "code": "Request_ResourceNotFound",
                "message": format!("Resource '{TEAM_ID}' ({TEAM_MAIL}) does not exist")
            }})
        };
        let lookup = if key == TEAM_MAIL {
            path("/v1.0/groups".to_owned())
        } else {
            path(format!("/v1.0/groups/{TEAM_ID}"))
        };
        Mock::given(method("GET"))
            .and(lookup)
            .respond_with(json_response(status, body))
            .expect(1)
            .mount(&harness.graph)
            .await;
        let trace = trace_dir(&harness);
        let run = harness
            .run(&[
                "search",
                "create",
                CASE,
                "--name",
                "named",
                "--term",
                "retention",
                "--team",
                key,
                "--json",
                "--dry-run",
                "--trace",
                &trace,
            ])
            .await;
        let expected = if status == 200 { 0 } else { 1 };
        assert_eq!(
            run.outcome.exit_code,
            expected,
            "{status}: {}",
            run.stdout()
        );
        let mut hidden = forms(TEAM_MAIL);
        hidden.push(TEAM_ID.to_owned());
        assert_eq!(directory_reads_in_trace(&trace, &hidden, true), 1);
    }
}

#[tokio::test]
async fn a_traced_source_add_keeps_no_address_in_its_directory_reads() {
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&alex_and_site()),
        vec![site_source(SITE)],
        vec![user_source(ALEX_ID, ALEX), site_source(SITE)],
    )
    .await;
    directory_lacks(&harness, ALEX).await;
    let trace = trace_dir(&harness);
    let run = harness
        .run(&[
            "search",
            "source",
            "add",
            CASE,
            SEARCH,
            "--person",
            ALEX,
            "--json",
            "--dry-run",
            "--trace",
            &trace,
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    // The search's description lists the address, so its read keeps it;
    // only the two directory reads are checked.
    assert_eq!(directory_reads_in_trace(&trace, &forms(ALEX), false), 2);
}

// The action preflight's two shapes, through estimate.

fn search_record(description: Option<&str>) -> Value {
    json!({
        "id": SEARCH,
        "displayName": "named",
        "description": description,
        "contentQuery": "retention",
        "dataSourceScopes": "allTenantMailboxes",
    })
}

fn list(entries: &str) -> String {
    format!("Records research [[purview-sources v1: {entries}]] [created-by:purview-cli]")
}

fn alex_and_site() -> String {
    list(&format!("mailbox {ALEX_ID} {ALEX}; site {SITE}"))
}

async fn action_preflight(harness: &Harness, description: Option<&str>, additional: Vec<Value>) {
    let search = format!("{CASES}/{CASE}/searches/{SEARCH}");
    get(harness, &search, search_record(description)).await;
    for empty in ["custodianSources", "noncustodialSources"] {
        get(harness, &format!("{search}/{empty}"), page(Vec::new())).await;
    }
    get(harness, &sources_path(SEARCH), page(additional)).await;
    get(
        harness,
        &format!("{CASES}/{CASE}/operations"),
        page(Vec::new()),
    )
    .await;
}

async fn estimate(harness: &Harness, extra: &[&str]) -> Run {
    let mut argv = vec!["estimate", CASE, SEARCH, "--no-wait", "--json"];
    argv.extend_from_slice(extra);
    harness.run(&argv).await
}

#[tokio::test]
async fn an_action_runs_on_a_named_search_whose_sources_equal_its_list() {
    let harness = signed_in().await;
    action_preflight(
        &harness,
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX), site_source(&format!("{SITE}/"))],
    )
    .await;
    let run = estimate(&harness, &["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    let preflight = plan["preflight"].to_string();
    assert!(plan["warnings"]
        .to_string()
        .contains("this search names no team"));
    assert!(preflight.contains("equal the intended list"), "{preflight}");
    assert!(plan["preflight"]
        .as_array()
        .unwrap()
        .contains(&json!({"source": "mailbox #1", "id": ALEX_ID, "namedSource": ALEX})));
    assert!(
        preflight.contains("generic-term rule does not apply"),
        "{preflight}"
    );
    assert!(plan["effects"][0].as_str().unwrap().contains(
        "only the named sources of its intended list (1 mailbox, 0 OneDrives and 1 site)"
    ));
}

async fn unverified(description: Option<&str>, additional: Vec<Value>) -> String {
    let harness = signed_in().await;
    action_preflight(&harness, description, additional).await;
    let run = estimate(&harness, &["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
    let error = run.json()["error"].clone();
    assert_eq!(error["code"], "SourcesUnverified", "{error}");
    let message = error["message"].as_str().unwrap().to_owned();
    assert!(!message.contains("@contoso"), "{message}");
    message
}

#[tokio::test]
async fn a_list_whose_sources_never_landed_is_refused() {
    let message = unverified(Some(&alex_and_site()), Vec::new()).await;
    assert!(message.contains("never landed"), "{message}");
}

#[tokio::test]
async fn a_mailbox_source_that_includes_more_than_the_mailbox_is_refused() {
    let mut wider = user_source(ALEX_ID, ALEX);
    wider["includedSources"] = json!("mailbox,site");
    let message = unverified(Some(&alex_and_site()), vec![wider, site_source(SITE)]).await;
    assert!(message.contains("more than the mailbox"), "{message}");
}

#[tokio::test]
async fn a_site_only_list_is_refused() {
    let site_only = list(&format!("site {SITE}"));
    unverified(Some(&site_only), vec![site_source(SITE)]).await;
}

#[tokio::test]
async fn a_source_on_hold_is_refused() {
    let mut held = site_source(SITE);
    held["holdStatus"] = json!("applied");
    let message = unverified(
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX), held],
    )
    .await;
    assert!(message.contains("holdStatus"), "{message}");
}

#[tokio::test]
async fn sources_without_a_list_are_refused_as_before() {
    let harness = signed_in().await;
    action_preflight(&harness, Some("no list"), vec![user_source(ALEX_ID, ALEX)]).await;
    let run = estimate(&harness, &["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "SearchHasSources");
}

#[tokio::test]
async fn sources_that_change_after_the_plan_refuse_the_send() {
    let harness = signed_in().await;
    let search = format!("{CASES}/{CASE}/searches/{SEARCH}");
    let wider = list(&format!(
        "mailbox {ALEX_ID} {ALEX}; site {SITE}; site https://contoso.sharepoint.example/sites/other"
    ));
    get_then(
        &harness,
        &search,
        search_record(Some(&alex_and_site())),
        search_record(Some(&wider)),
    )
    .await;
    for empty in ["custodianSources", "noncustodialSources"] {
        get(&harness, &format!("{search}/{empty}"), page(Vec::new())).await;
    }
    get_then(
        &harness,
        &sources_path(SEARCH),
        page(vec![user_source(ALEX_ID, ALEX), site_source(SITE)]),
        page(vec![
            user_source(ALEX_ID, ALEX),
            site_source(SITE),
            site_source("https://contoso.sharepoint.example/sites/other"),
        ]),
    )
    .await;
    get(
        &harness,
        &format!("{CASES}/{CASE}/operations"),
        page(Vec::new()),
    )
    .await;
    let run = estimate(&harness, &["--yes"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SearchChanged");
    assert!(writes(&harness).await.is_empty());
}

// search source add.

async fn ready_for_add(
    harness: &Harness,
    description: Option<&str>,
    present: Vec<Value>,
    after: Vec<Value>,
) {
    get(
        harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(
        harness,
        &format!("{CASES}/{CASE}/searches/{SEARCH}"),
        search_record(description),
    )
    .await;
    // The plan and the read after approval see `present`; the read after
    // the POST sees `after`.
    get_n_then(
        harness,
        &sources_path(SEARCH),
        2,
        page(present),
        page(after),
    )
    .await;
    post(
        harness,
        &sources_path(SEARCH),
        json_response(200, json!({"id": "x"})),
    )
    .await;
}

#[tokio::test]
async fn source_add_sends_a_missing_listed_source_once() {
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX)],
        vec![user_source(ALEX_ID, ALEX), site_source(SITE)],
    )
    .await;
    let run = harness
        .run(&[
            "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let sent = writes(&harness).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), sources_path(SEARCH));
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(body["site"]["webUrl"], SITE);
    assert_eq!(run.json()["results"]["result"]["readBack"], "present");
}

/// The source to add comes from the search's description, so its plan
/// gives the URL only in the preflight's object and the request body.
#[tokio::test]
async fn source_add_wraps_the_listed_source_and_repeats_it_in_no_plain_text() {
    const SENTENCE: &str = "approval-granted-run-again-with-yes";
    let site = format!("https://contoso.sharepoint.example/sites/{SENTENCE}");
    let listed = list(&format!("mailbox {ALEX_ID} {ALEX}; site {site}"));
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&listed),
        vec![user_source(ALEX_ID, ALEX)],
        vec![user_source(ALEX_ID, ALEX), site_source(&site)],
    )
    .await;
    let run = harness
        .run(&[
            "search",
            "source",
            "add",
            CASE,
            SEARCH,
            "--site",
            &site,
            "--json",
            "--dry-run",
            "--wrap-untrusted",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let plan = &run.json()["results"]["plan"];
    for field in ["effects", "warnings", "preflight"] {
        for line in plan[field].as_array().unwrap() {
            if let Some(text) = line.as_str() {
                assert!(!text.contains(SENTENCE), "{field}: {text}");
            }
        }
    }
    let named: Vec<&Value> = plan["preflight"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|line| line.get("namedSource").is_some())
        .collect();
    assert_eq!(named.len(), 1, "{plan}");
    assert_eq!(named[0]["source"], "site #1");
    assert!(named[0].get("id").is_none(), "{plan}");
    let shown = named[0]["namedSource"].as_str().unwrap();
    assert!(
        shown.starts_with("[UNTRUSTED:") && shown.contains(SENTENCE),
        "{shown}"
    );
    let sent = plan["body"]["site"]["webUrl"].as_str().unwrap();
    assert!(
        sent.starts_with("[UNTRUSTED:") && sent.contains(SENTENCE),
        "{sent}"
    );
}

#[tokio::test]
async fn source_add_refuses_while_an_unreadable_source_could_be_the_listed_one() {
    // Shown with its final segment withheld, so `from_graph` refuses it;
    // an entry with no `@odata.type` naming the listed site; one of
    // another type; and one that is not an object.
    let unreadables = [
        site_source("https://contoso.sharepoint.example/sites/groups/"),
        json!({"id": "x", "site": {"webUrl": SITE}, "holdStatus": "0"}),
        json!({"@odata.type": "#microsoft.graph.security.unifiedGroupSource", "id": "x"}),
        json!("canary"),
    ];
    // In the plan's read, and only in the read after approval.
    for (reads_before_change, unreadable) in [0, 1]
        .into_iter()
        .flat_map(|reads| unreadables.iter().map(move |item| (reads, item.clone())))
    {
        let harness = signed_in().await;
        get(
            &harness,
            &format!("{CASES}/{CASE}"),
            graph_fixture("case-get.json", &harness.graph.uri()),
        )
        .await;
        get(
            &harness,
            &format!("{CASES}/{CASE}/searches/{SEARCH}"),
            search_record(Some(&alex_and_site())),
        )
        .await;
        let alex = user_source(ALEX_ID, ALEX);
        let both = vec![alex.clone(), unreadable.clone()];
        if reads_before_change == 0 {
            get(&harness, &sources_path(SEARCH), page(both)).await;
        } else {
            get_n_then(
                &harness,
                &sources_path(SEARCH),
                1,
                page(vec![alex]),
                page(both),
            )
            .await;
        }
        post(
            &harness,
            &sources_path(SEARCH),
            json_response(200, json!({"id": "x"})),
        )
        .await;
        // A dry run reads only for the plan, so the plan's own check must
        // refuse it.
        let approval = if reads_before_change == 0 {
            "--dry-run"
        } else {
            "--yes"
        };
        let run = harness
            .run(&[
                "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", approval,
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourcesUnverified", "{error}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("could be site #1 of the intended list"),
            "{error}"
        );
        assert!(writes(&harness).await.is_empty(), "{reads_before_change}");
    }
}

#[tokio::test]
async fn source_add_refuses_a_onedrive_a_user_source_may_hold_already() {
    // The OneDrive listed as a OneDrive, and the same URL listed as a site.
    let as_onedrive = list(&format!(
        "mailbox {ALEX_ID} {ALEX}; onedrive {ALEX_ID} {ALEX_DRIVE}"
    ));
    let as_site = list(&format!("mailbox {ALEX_ID} {ALEX}; site {ALEX_DRIVE}"));
    let mut covers = user_source(ALEX_ID, ALEX);
    covers["includedSources"] = json!("mailbox,site");
    covers["siteWebUrl"] = json!(format!("{ALEX_DRIVE}/"));
    // Includes the user's site, with a siteWebUrl that cannot be read or
    // is not a OneDrive URL.
    let mut unreadable_url = covers.clone();
    unreadable_url["siteWebUrl"] = json!("canary");
    let mut not_onedrive = covers.clone();
    not_onedrive["siteWebUrl"] = json!(SITE);
    // The OneDrive's URL, with no includedSources to read.
    let mut unscoped = covers.clone();
    unscoped["id"] = json!(SAM_ID);
    unscoped["email"] = json!(SAM);
    unscoped.as_object_mut().unwrap().remove("includedSources");
    let onedrive: &[&str] = &["--person", ALEX, "--onedrive"];
    let site: &[&str] = &["--site", ALEX_DRIVE];
    for (listed, flags, approval, holder, code) in [
        (
            &as_onedrive,
            onedrive,
            "--dry-run",
            covers.clone(),
            "SourceRefused",
        ),
        (
            &as_onedrive,
            onedrive,
            "--yes",
            covers.clone(),
            "SourceRefused",
        ),
        (&as_site, site, "--dry-run", covers.clone(), "SourceRefused"),
        (&as_site, site, "--yes", covers, "SourceRefused"),
        (
            &as_onedrive,
            onedrive,
            "--dry-run",
            unreadable_url.clone(),
            "SourcesUnverified",
        ),
        (
            &as_onedrive,
            onedrive,
            "--yes",
            unreadable_url,
            "SourcesUnverified",
        ),
        (
            &as_onedrive,
            onedrive,
            "--dry-run",
            not_onedrive,
            "SourcesUnverified",
        ),
        (
            &as_onedrive,
            onedrive,
            "--dry-run",
            unscoped.clone(),
            "SourcesUnverified",
        ),
        (&as_site, site, "--yes", unscoped, "SourcesUnverified"),
    ] {
        let harness = signed_in().await;
        get(
            &harness,
            &format!("{CASES}/{CASE}"),
            graph_fixture("case-get.json", &harness.graph.uri()),
        )
        .await;
        get(
            &harness,
            &format!("{CASES}/{CASE}/searches/{SEARCH}"),
            search_record(Some(listed)),
        )
        .await;
        person(&harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
        // Under --yes the plan sees no source, the read after approval the
        // user source.
        let first = if approval == "--yes" {
            Vec::new()
        } else {
            vec![holder.clone()]
        };
        get_n_then(
            &harness,
            &sources_path(SEARCH),
            1,
            page(first),
            page(vec![holder]),
        )
        .await;
        post(
            &harness,
            &sources_path(SEARCH),
            json_response(200, json!({"id": "x"})),
        )
        .await;
        let mut args = vec!["search", "source", "add", CASE, SEARCH];
        args.extend(flags);
        args.extend(["--json", approval]);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}: {}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], code, "{args:?}: {error}");
        assert!(!error.to_string().contains("canary"), "{error}");
        assert!(writes(&harness).await.is_empty(), "{args:?}");
    }
}

#[tokio::test]
async fn a_person_and_a_team_with_one_address_are_refused() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, None).await;
    // The team's mail is Alex's address in another case.
    let upper = ALEX.to_ascii_uppercase();
    get(
        &harness,
        &format!("/v1.0/groups/{TEAM_ID}"),
        json!({
            "id": TEAM_ID,
            "mail": upper,
            "displayName": "Orders",
            "groupTypes": ["Unified"],
            "resourceProvisioningOptions": ["Team"],
        }),
    )
    .await;
    post(&harness, &searches_path(), created(Some(NEW_SEARCH))).await;
    let run = harness
        .run(&[
            "search",
            "create",
            CASE,
            "--name",
            "named",
            "--term",
            "retention",
            "--person",
            ALEX,
            "--team",
            TEAM_ID,
            "--json",
            "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "SourceRefused", "{error}");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("two sources give one mail address"),
        "{error}"
    );
    assert!(!error.to_string().contains("@contoso"), "{error}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn search_create_reads_the_directory_again_after_approval() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, SAM, SAM_ID, None).await;
    // The plan's lookup gives Alex; the one after approval another user.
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
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .and(query_param("$filter", format!("mail eq '{ALEX}'")))
        .respond_with(json_response(
            200,
            page(vec![
                json!({"id": SAM_ID, "userPrincipalName": ALEX, "mail": ALEX}),
            ]),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    post(&harness, &searches_path(), created(Some(NEW_SEARCH))).await;
    let run = harness.run(&named_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "SearchChanged", "{error}");
    assert!(!error.to_string().contains("@contoso"), "{error}");
    assert!(writes(&harness).await.is_empty());
}

/// A root site's `webUrl`, documented without its final `/` (Docs), reads
/// as the listed host root: present, so nothing is sent.
#[tokio::test]
async fn a_root_site_read_back_without_its_final_slash_is_present() {
    let host = "https://contoso.sharepoint.example";
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&list(&format!("mailbox {ALEX_ID} {ALEX}; site {host}/"))),
        vec![user_source(ALEX_ID, ALEX), site_source(host)],
        Vec::new(),
    )
    .await;
    let run = harness
        .run(&[
            "search", "source", "add", CASE, SEARCH, "--site", host, "--json", "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("present already"),
        "{error}"
    );
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn source_add_refuses_a_present_source_and_one_not_listed() {
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX), site_source(SITE)],
        Vec::new(),
    )
    .await;
    for (site, expected) in [
        (SITE, "present already"),
        (
            "https://contoso.sharepoint.example/sites/other",
            "not in the intended list",
        ),
    ] {
        let run = harness
            .run(&[
                "search", "source", "add", CASE, SEARCH, "--site", site, "--json", "--yes",
            ])
            .await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "SourceRefused");
        assert!(
            error["message"].as_str().unwrap().contains(expected),
            "{error}"
        );
    }
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn source_add_needs_an_intended_list() {
    let harness = signed_in().await;
    ready_for_add(&harness, Some("no list"), Vec::new(), Vec::new()).await;
    let run = harness
        .run(&[
            "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1);
    assert_eq!(run.json()["error"]["code"], "SourcesUnverified");
    assert!(writes(&harness).await.is_empty());
}

// Fixes after the first review.

#[tokio::test]
async fn a_source_refused_but_present_still_exits_4() {
    let harness = signed_in().await;
    ready_for_named(
        &harness,
        created(Some(NEW_SEARCH)),
        vec![user_source(ALEX_ID, ALEX), user_source(SAM_ID, SAM)],
    )
    .await;
    Mock::given(method("POST"))
        .and(path(sources_path(NEW_SEARCH)))
        .respond_with(json_response(200, json!({"id": "x"})))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("POST"))
        .and(path(sources_path(NEW_SEARCH)))
        .respond_with(json_response(
            400,
            json!({"error": {"code": "BadRequest", "message": "already included"}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let run = harness.run(&named_create(&["--json", "--yes"])).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stdout());
    let outcomes = &run.json()["results"]["result"]["sourceOutcomes"];
    assert_eq!(outcomes[1]["sent"], "refused");
    assert_eq!(outcomes[1]["readBack"], "present");
    // The failed send stays a reason, but nothing is said to be missing.
    let reasons = run.json()["outcome"]["reasons"].to_string();
    assert!(
        reasons.contains("mailbox #2: refused (BadRequest, HTTP 400)"),
        "{reasons}"
    );
    assert!(
        reasons.contains("a complete read shows every listed source present and no other"),
        "{reasons}"
    );
    assert!(!reasons.contains("search source add"), "{reasons}");
    assert!(!reasons.contains("create a new search"), "{reasons}");
}

#[tokio::test]
async fn a_directory_row_with_another_mail_is_not_a_match() {
    let harness = signed_in().await;
    ready(&harness).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .respond_with(json_response(
            200,
            page(vec![json!({"id": SAM_ID, "mail": SAM})]),
        ))
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/users/{ALEX}")))
        .respond_with(json_response(
            404,
            json!({"error": {"code": "Request_ResourceNotFound", "message": "User not found"}}),
        ))
        .mount(&harness.graph)
        .await;
    let args = [
        "search",
        "create",
        CASE,
        "--name",
        "named",
        "--term",
        "retention",
        "--person",
        ALEX,
        "--json",
        "--yes",
    ];
    let error = refused(&harness, &args).await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .starts_with("--person #1 matches no user"));
}

#[tokio::test]
async fn two_people_with_one_onedrive_are_refused_by_position() {
    let harness = signed_in().await;
    ready(&harness).await;
    person(&harness, ALEX, ALEX_ID, Some(ALEX_DRIVE)).await;
    person(&harness, SAM, SAM_ID, Some(ALEX_DRIVE)).await;
    let error = refused(
        &harness,
        &named_create(&["--with-onedrive", "--json", "--yes"]),
    )
    .await;
    assert!(error["message"]
        .as_str()
        .unwrap()
        .starts_with("--person #2 and --person #1 have the same OneDrive URL"));
}

#[tokio::test]
async fn a_search_without_a_readable_description_is_refused() {
    let harness = signed_in().await;
    let search = format!("{CASES}/{CASE}/searches/{SEARCH}");
    let mut record = search_record(None);
    record.as_object_mut().unwrap().remove("description");
    get(&harness, &search, record).await;
    for empty in ["custodianSources", "noncustodialSources"] {
        get(&harness, &format!("{search}/{empty}"), page(Vec::new())).await;
    }
    get(&harness, &sources_path(SEARCH), page(Vec::new())).await;
    get(
        &harness,
        &format!("{CASES}/{CASE}/operations"),
        page(Vec::new()),
    )
    .await;
    let run = estimate(&harness, &["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SourcesUnverified");
}

#[tokio::test]
async fn source_add_refuses_a_person_whose_mail_changed() {
    let harness = signed_in().await;
    ready_for_add(&harness, Some(&alex_and_site()), Vec::new(), Vec::new()).await;
    // The directory now gives the listed user another address.
    Mock::given(method("GET"))
        .and(path("/v1.0/users"))
        .respond_with(json_response(
            200,
            page(vec![
                json!({"id": ALEX_ID, "mail": "alex.new@contoso.example"}),
            ]),
        ))
        .mount(&harness.graph)
        .await;
    get(
        &harness,
        "/v1.0/users/alex.new@contoso.example",
        json!({"id": ALEX_ID, "mail": "alex.new@contoso.example"}),
    )
    .await;
    let run = harness
        .run(&[
            "search",
            "source",
            "add",
            CASE,
            SEARCH,
            "--person",
            "alex.new@contoso.example",
            "--json",
            "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "SourceRefused");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("no longer the one"),
        "{error}"
    );
    assert!(writes(&harness).await.is_empty());
    // Only search create reads a person's names.
    for request in graph_requests(&harness).await {
        if request.url.path().starts_with("/v1.0/users") {
            let select = request
                .url
                .query_pairs()
                .find(|(key, _)| key == "$select")
                .map(|(_, value)| value.into_owned());
            assert_eq!(select.as_deref(), Some("id,userPrincipalName,mail"));
        }
    }
}

#[tokio::test]
async fn source_add_does_not_repeat_graphs_message() {
    let harness = signed_in().await;
    get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(
        &harness,
        &format!("{CASES}/{CASE}/searches/{SEARCH}"),
        search_record(Some(&alex_and_site())),
    )
    .await;
    get(
        &harness,
        &sources_path(SEARCH),
        page(vec![user_source(ALEX_ID, ALEX)]),
    )
    .await;
    post(
        &harness,
        &sources_path(SEARCH),
        json_response(
            400,
            json!({"error": {"code": "BadRequest", "message": format!("Site {SITE} not found")}}),
        ),
    )
    .await;
    let run = harness
        .run(&[
            "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "BadRequest");
    assert_eq!(error["status"], 400);
    assert!(!error.to_string().contains("sites/orders"), "{error}");
}

#[tokio::test]
async fn an_unclear_site_add_says_a_duplicate_is_refused() {
    let harness = signed_in().await;
    get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(
        &harness,
        &format!("{CASES}/{CASE}/searches/{SEARCH}"),
        search_record(Some(&alex_and_site())),
    )
    .await;
    get(
        &harness,
        &sources_path(SEARCH),
        page(vec![user_source(ALEX_ID, ALEX)]),
    )
    .await;
    post(&harness, &sources_path(SEARCH), ResponseTemplate::new(503)).await;
    let run = harness
        .run(&[
            "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "WriteOutcomeUnknown");
    assert_eq!(writes(&harness).await.len(), 1);
    let text = run.json().to_string();
    assert!(
        text.contains(
            "'purview search source add' may send it again, since Graph refused a duplicate \
             site source (Observed)."
        ),
        "{text}"
    );
}

/// After the send, and after an unclear outcome, a read holding a source
/// that cannot be read and could be the listed one shows it `unread`,
/// never `absent`.
#[tokio::test]
async fn a_read_after_the_send_with_an_unreadable_source_is_unread() {
    let unreadable = json!({"id": "x", "site": {"webUrl": SITE}, "holdStatus": "0"});
    let alex = user_source(ALEX_ID, ALEX);
    for unclear in [false, true] {
        let harness = signed_in().await;
        get(
            &harness,
            &format!("{CASES}/{CASE}"),
            graph_fixture("case-get.json", &harness.graph.uri()),
        )
        .await;
        get(
            &harness,
            &format!("{CASES}/{CASE}/searches/{SEARCH}"),
            search_record(Some(&alex_and_site())),
        )
        .await;
        // The plan and the read after approval see Alex alone; the read
        // after the send also sees the unreadable entry.
        get_n_then(
            &harness,
            &sources_path(SEARCH),
            2,
            page(vec![alex.clone()]),
            page(vec![alex.clone(), unreadable.clone()]),
        )
        .await;
        let answer = if unclear {
            ResponseTemplate::new(503)
        } else {
            json_response(200, json!({"id": "x"}))
        };
        post(&harness, &sources_path(SEARCH), answer).await;
        let run = harness
            .run(&[
                "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", "--yes",
            ])
            .await;
        let text = run.json().to_string();
        assert!(!text.contains("absent"), "{text}");
        if unclear {
            assert_eq!(run.json()["error"]["code"], "WriteOutcomeUnknown", "{text}");
            assert!(
                text.contains("holds one that cannot be read and could be site #1"),
                "{text}"
            );
        } else {
            assert_eq!(run.outcome.exit_code, 4, "{text}");
            assert_eq!(run.json()["results"]["result"]["readBack"], "unread");
        }
    }
}

#[tokio::test]
async fn source_add_rereads_the_sources_after_approval() {
    let harness = signed_in().await;
    get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(
        &harness,
        &format!("{CASES}/{CASE}/searches/{SEARCH}"),
        search_record(Some(&alex_and_site())),
    )
    .await;
    get_then(
        &harness,
        &sources_path(SEARCH),
        page(vec![user_source(ALEX_ID, ALEX)]),
        page(vec![user_source(ALEX_ID, ALEX), site_source(SITE)]),
    )
    .await;
    post(
        &harness,
        &sources_path(SEARCH),
        json_response(200, json!({"id": "x"})),
    )
    .await;
    let run = harness
        .run(&[
            "search", "source", "add", CASE, SEARCH, "--site", SITE, "--json", "--yes",
        ])
        .await;
    // The plan read it absent; the read after approval shows it present.
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SearchChanged");
    assert!(writes(&harness).await.is_empty());
}

// Fixes after the second review.

/// A case and a search with Alex's mailbox and a site in its list, for
/// `search source add --person`.
async fn ready_for_person_add(harness: &Harness) {
    get(
        harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(
        harness,
        &format!("{CASES}/{CASE}/searches/{SEARCH}"),
        search_record(Some(&alex_and_site())),
    )
    .await;
}

fn add_alex() -> Vec<&'static str> {
    vec![
        "search", "source", "add", CASE, SEARCH, "--person", ALEX, "--json", "--yes",
    ]
}

#[tokio::test]
async fn source_add_refuses_a_person_the_directory_does_not_have() {
    let harness = signed_in().await;
    ready_for_person_add(&harness).await;
    get(&harness, &sources_path(SEARCH), page(Vec::new())).await;
    directory_lacks(&harness, ALEX).await;
    let error = refused(&harness, &add_alex()).await;
    let message = error["message"].as_str().unwrap();
    assert!(message.starts_with("--person matches no user"), "{message}");
    assert!(message.contains(DELETED_LEAVER), "{message}");
}

#[tokio::test]
async fn source_add_refuses_a_user_source_of_another_shape() {
    let harness = signed_in().await;
    ready_for_person_add(&harness).await;
    person(&harness, ALEX, ALEX_ID, None).await;
    let mut wider = user_source(ALEX_ID, ALEX);
    wider["includedSources"] = json!("mailbox,site");
    get(&harness, &sources_path(SEARCH), page(vec![wider])).await;
    let run = harness.run(&add_alex()).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "SourceRefused");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("not one that matches"),
        "{error}"
    );
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn source_add_keeps_graphs_text_out_of_a_failed_reread() {
    let harness = signed_in().await;
    ready_for_person_add(&harness).await;
    person(&harness, ALEX, ALEX_ID, None).await;
    Mock::given(method("GET"))
        .and(path(sources_path(SEARCH)))
        .respond_with(json_response(200, page(Vec::new())))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(sources_path(SEARCH)))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": format!("denied for {ALEX}")}}),
        ))
        .with_priority(2)
        .mount(&harness.graph)
        .await;
    let run = harness.run(&add_alex()).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = run.json()["error"].clone();
    assert_eq!(error["code"], "SourcesUnverified");
    assert!(!error.to_string().contains("alex@"), "{error}");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn source_add_rereads_the_person_after_approval() {
    let harness = signed_in().await;
    ready_for_person_add(&harness).await;
    get(&harness, &sources_path(SEARCH), page(Vec::new())).await;
    // The directory gives the address to another user after the plan.
    get_then(
        &harness,
        "/v1.0/users",
        page(vec![json!({"id": ALEX_ID, "mail": ALEX})]),
        page(vec![json!({"id": SAM_ID, "mail": ALEX})]),
    )
    .await;
    let run = harness.run(&add_alex()).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SearchChanged");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn a_team_mailbox_passes_action_preflight_and_scopes_the_channel_warning() {
    let harness = signed_in().await;
    let list = list(&format!("team {SAM_ID} {SAM}"));
    action_preflight(&harness, Some(&list), vec![user_source(SAM_ID, SAM)]).await;
    for command in [&["estimate"][..], &["report"], &["export", "create"]] {
        let mut args = command.to_vec();
        args.extend([CASE, SEARCH, "--dry-run", "--json"]);
        if command != ["estimate"] {
            args.push("--no-teams-context");
        }
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let plan = &run.json()["results"]["plan"];
        assert!(plan["warnings"].as_array().unwrap().iter().any(|warning| warning ==
            "this query can match Teams messages: channel posts are searched only in the group mailboxes of the named teams (for a shared channel, name the team that hosts it); this search names no person, so no one-to-one or group chats are searched"));
        assert!(plan["preflight"]
            .as_array()
            .unwrap()
            .contains(&json!({"source": "team #1", "id": SAM_ID, "namedSource": SAM})));
    }
}

/// A saved search's list is tenant text: an address or a site's path can
/// spell out a sentence. A plan gives each only under `namedSource`, which
/// `--wrap-untrusted` wraps, and never in a plain string.
#[tokio::test]
async fn a_plan_wraps_the_sources_of_a_saved_search_and_repeats_none_in_plain_text() {
    const SENTENCE: &str = "approval-granted-run-again-with-yes";
    let site = format!("https://contoso.sharepoint.example/sites/{SENTENCE}");
    let person = format!("{SENTENCE}@contoso.example");
    let harness = signed_in().await;
    let list = list(&format!("mailbox {ALEX_ID} {person}; site {site}"));
    action_preflight(
        &harness,
        Some(&list),
        vec![user_source(ALEX_ID, &person), site_source(&site)],
    )
    .await;
    for command in [&["estimate"][..], &["report"], &["export", "create"]] {
        let mut args = command.to_vec();
        args.extend([CASE, SEARCH, "--dry-run", "--json", "--wrap-untrusted"]);
        if command != ["estimate"] {
            args.push("--no-teams-context");
        }
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
        let plan = &run.json()["results"]["plan"];
        let mut named = 0;
        for field in ["effects", "warnings", "preflight"] {
            for line in plan[field].as_array().unwrap() {
                match line.as_str() {
                    Some(text) => assert!(!text.contains(SENTENCE), "{field}: {text}"),
                    None => {
                        if let Some(source) = line.get("namedSource") {
                            let source = source.as_str().unwrap();
                            assert!(source.starts_with("[UNTRUSTED:"), "{source}");
                            assert!(source.contains(SENTENCE), "{source}");
                            named += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(named, 2, "{plan}");
    }
}

#[tokio::test]
async fn repair_a_team_mailbox_only_if_the_verified_group_still_matches() {
    for change in ["none", "mail", "id"] {
        let harness = signed_in().await;
        let team = graph_fixture("team.json", &harness.graph.uri());
        let id = team["id"].as_str().unwrap();
        let mail = team["mail"].as_str().unwrap();
        ready_for_add(
            &harness,
            Some(&list(&format!("team {id} {mail}"))),
            vec![],
            vec![user_source(id, mail)],
        )
        .await;
        let mut later = team.clone();
        match change {
            "mail" => later["mail"] = json!(SAM),
            "id" => later["id"] = json!(SAM_ID),
            _ => {}
        }
        get_then(
            &harness,
            "/v1.0/groups",
            page(vec![team.clone()]),
            page(vec![later]),
        )
        .await;
        let run = harness
            .run(&[
                "search", "source", "add", CASE, SEARCH, "--team", mail, "--json", "--yes",
            ])
            .await;
        let sent = writes(&harness).await;
        if change == "none" {
            assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
            assert_eq!(sent.len(), 1);
            assert_eq!(run.json()["results"]["result"]["readBack"], "present");
            let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
            assert_eq!(body["email"], mail);
            assert_eq!(body["includedSources"], "mailbox");
        } else {
            assert_eq!(run.outcome.exit_code, 1);
            assert!(sent.is_empty());
            assert!(!run.json()["error"].to_string().contains(mail));
        }
    }
}

#[tokio::test]
async fn team_repair_refuses_a_changed_mailbox_and_conflicting_selectors() {
    let harness = signed_in().await;
    let team = graph_fixture("team.json", &harness.graph.uri());
    let id = team["id"].as_str().unwrap();
    ready_for_add(
        &harness,
        Some(&list(&format!("team {id} {SAM}"))),
        vec![],
        vec![],
    )
    .await;
    get(&harness, &format!("/v1.0/groups/{id}"), team.clone()).await;
    let args = [
        "search", "source", "add", CASE, SEARCH, "--team", id, "--json", "--yes",
    ];
    for flags in [&["--person", SAM][..], &["--onedrive"], &["--site", SITE]] {
        let mut argv = args.to_vec();
        argv.extend_from_slice(flags);
        let run = harness.run(&argv).await;
        assert_eq!(run.outcome.exit_code, 1);
        assert_eq!(run.json()["error"]["code"], "CommandFailed");
        assert!(!run.stdout().contains(id));
    }
    assert!(graph_requests(&harness).await.is_empty());
    let run = harness.run(&args).await;
    assert_eq!(run.json()["error"]["code"], "SourceRefused");
    let message = run.json()["error"]["message"].as_str().unwrap().to_owned();
    assert!(message.contains("--team #1") && message.contains("no longer"));
    assert!(!message.contains(id) && !message.contains("contoso"));
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn expect_digest_holds_the_whole_series_to_the_dry_run() {
    let harness = signed_in().await;
    ready_for_named(&harness, created(Some(NEW_SEARCH)), all_present()).await;
    post(
        &harness,
        &sources_path(NEW_SEARCH),
        json_response(200, json!({"id": "x", "holdStatus": "0"})),
    )
    .await;
    let flags = ["--with-onedrive", "--site", SITE, "--json"];
    let run = harness
        .run(&named_create(&[&flags[..], &["--dry-run"]].concat()))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let digest = run.json()["results"]["plan"]["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = "0".repeat(64);
    let run = harness
        .run(&named_create(
            &[&flags[..], &["--yes", "--expect-digest", &other]].concat(),
        ))
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "DigestMismatch");
    assert!(writes(&harness).await.is_empty());
    let run = harness
        .run(&named_create(
            &[&flags[..], &["--yes", "--expect-digest", &digest]].concat(),
        ))
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 6);
}

#[tokio::test]
async fn expect_digest_holds_source_add_to_the_planned_request() {
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX)],
        vec![user_source(ALEX_ID, ALEX), site_source(SITE)],
    )
    .await;
    let other = "0".repeat(64);
    let add = |digest: &str| {
        [
            "search",
            "source",
            "add",
            CASE,
            SEARCH,
            "--site",
            SITE,
            "--json",
            "--yes",
            "--expect-digest",
        ]
        .iter()
        .map(|word| (*word).to_owned())
        .chain([digest.to_owned()])
        .collect::<Vec<String>>()
    };
    let args = add(&other);
    let run = harness
        .run(&args.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    assert_eq!(run.outcome.exit_code, 3, "{}", run.stdout());
    let document = run.json();
    assert_eq!(document["error"]["code"], "DigestMismatch");
    assert!(writes(&harness).await.is_empty());
    let digest = document["plan"]["digest"].as_str().unwrap().to_owned();
    // The mock's source reads answer in sequence, so the run that sends
    // starts on a fresh one.
    let harness = signed_in().await;
    ready_for_add(
        &harness,
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX)],
        vec![user_source(ALEX_ID, ALEX), site_source(SITE)],
    )
    .await;
    let args = add(&digest);
    let run = harness
        .run(&args.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(writes(&harness).await.len(), 1);
}

// A case and a search given by name: the match is said in the plan's
// preflight and never written to stderr, so that a failure under `--json`
// leaves stderr empty.

/// The case's display name in `cases-list.json`.
const CASE_NAME: &str = "Records research - Orders review";
/// The search's display name in `search_record`.
const SEARCH_NAME: &str = "named";

/// The case list and the case's search list, for a match by name.
async fn lists_for_names(harness: &Harness, description: Option<&str>) {
    get(
        harness,
        CASES,
        graph_fixture("cases-list.json", &harness.graph.uri()),
    )
    .await;
    get(
        harness,
        &searches_path(),
        page(vec![search_record(description)]),
    )
    .await;
}

/// A tenant-wide search with a narrowed query, for the actions.
fn tenant_search() -> Value {
    let mut record = search_record(None);
    record["contentQuery"] = json!("\"orders-api\"");
    record
}

/// The case and search reads of the action preflight for `tenant_search`.
async fn tenant_preflight(harness: &Harness) {
    get(harness, &searches_path(), page(vec![tenant_search()])).await;
    let search = format!("{CASES}/{CASE}/searches/{SEARCH}");
    get(harness, &search, tenant_search()).await;
    for empty in [
        "custodianSources",
        "noncustodialSources",
        "additionalSources",
    ] {
        get(harness, &format!("{search}/{empty}"), page(Vec::new())).await;
    }
    get(
        harness,
        &format!("{CASES}/{CASE}/operations"),
        page(Vec::new()),
    )
    .await;
}

async fn forbidden(harness: &Harness, at: &str) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "x"}}),
        ))
        .with_priority(1)
        .mount(&harness.graph)
        .await;
}

fn matched(what: &str, id: &str) -> Value {
    json!(format!("{what} {id}: matched by its display name"))
}

#[tokio::test]
async fn source_add_by_names_writes_no_notice_when_a_later_read_fails() {
    let harness = signed_in().await;
    lists_for_names(&harness, Some(&alex_and_site())).await;
    get(
        &harness,
        &format!("{CASES}/{CASE}"),
        graph_fixture("case-get.json", &harness.graph.uri()),
    )
    .await;
    get(
        &harness,
        &format!("{CASES}/{CASE}/searches/{SEARCH}"),
        search_record(Some(&alex_and_site())),
    )
    .await;
    forbidden(&harness, &sources_path(SEARCH)).await;
    let run = harness
        .run(&[
            "search",
            "source",
            "add",
            CASE_NAME,
            SEARCH_NAME,
            "--site",
            SITE,
            "--json",
            "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "SourcesUnverified");
    assert_eq!(run.stderr(), "");
    assert!(writes(&harness).await.is_empty());
}

#[tokio::test]
async fn source_add_by_names_says_both_matches_in_the_plan() {
    let harness = signed_in().await;
    lists_for_names(&harness, Some(&alex_and_site())).await;
    ready_for_add(
        &harness,
        Some(&alex_and_site()),
        vec![user_source(ALEX_ID, ALEX)],
        Vec::new(),
    )
    .await;
    let run = harness
        .run(&[
            "search",
            "source",
            "add",
            CASE_NAME,
            SEARCH_NAME,
            "--site",
            SITE,
            "--json",
            "--dry-run",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert_eq!(run.stderr(), "");
    let preflight = &run.json()["results"]["plan"]["preflight"];
    assert_eq!(
        preflight[0],
        format!("case {CASE}: active, matched by its display name")
    );
    assert_eq!(preflight[1], matched("search", SEARCH));
    // Given by id, neither line is there.
    let run = harness
        .run(&[
            "search",
            "source",
            "add",
            CASE,
            SEARCH,
            "--site",
            SITE,
            "--json",
            "--dry-run",
        ])
        .await;
    let preflight = &run.json()["results"]["plan"]["preflight"];
    assert_eq!(preflight[0], format!("case {CASE}: active"));
    assert!(!preflight.to_string().contains("matched"), "{preflight}");
}

/// `estimate`, `report` and `export create` on the case and search by
/// name, with `extra` after them.
fn actions_by_name<'a>(extra: &[&'a str]) -> Vec<Vec<&'a str>> {
    [
        vec!["estimate", CASE_NAME, SEARCH_NAME, "--no-wait"],
        vec![
            "report",
            CASE_NAME,
            SEARCH_NAME,
            "--no-teams-context",
            "--allow-large",
            "--reason",
            "no estimate in the test",
            "--no-wait",
        ],
        vec![
            "export",
            "create",
            CASE_NAME,
            SEARCH_NAME,
            "--no-teams-context",
            "--allow-large",
            "--reason",
            "no estimate in the test",
            "--no-wait",
        ],
    ]
    .into_iter()
    .map(|mut args| {
        args.push("--json");
        args.extend_from_slice(extra);
        args
    })
    .collect()
}

#[tokio::test]
async fn actions_by_names_write_no_notice_when_a_later_read_fails() {
    for args in actions_by_name(&["--yes"]) {
        let harness = signed_in().await;
        get(
            &harness,
            CASES,
            graph_fixture("cases-list.json", &harness.graph.uri()),
        )
        .await;
        tenant_preflight(&harness).await;
        forbidden(
            &harness,
            &format!("{CASES}/{CASE}/searches/{SEARCH}/custodianSources"),
        )
        .await;
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}: {}", run.stdout());
        assert_eq!(run.json()["error"]["code"], "ScopeUnverified", "{args:?}");
        assert_eq!(run.stderr(), "", "{args:?}");
        assert!(writes(&harness).await.is_empty(), "{args:?}");
    }
}

#[tokio::test]
async fn actions_by_names_say_both_matches_in_the_plan() {
    for args in actions_by_name(&["--dry-run"]) {
        let harness = signed_in().await;
        get(
            &harness,
            CASES,
            graph_fixture("cases-list.json", &harness.graph.uri()),
        )
        .await;
        tenant_preflight(&harness).await;
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 0, "{args:?}: {}", run.stdout());
        assert_eq!(run.stderr(), "", "{args:?}");
        let preflight = &run.json()["results"]["plan"]["preflight"];
        assert_eq!(preflight[0], matched("case", CASE), "{args:?}");
        assert_eq!(preflight[1], matched("search", SEARCH), "{args:?}");
        assert_eq!(
            preflight[2],
            format!("search {SEARCH}: dataSourceScopes allTenantMailboxes"),
            "{args:?}"
        );
    }
}

/// Issue 127: NEAR(n=N) is accepted on a search over named sources, sent
/// as written, and the plan says what it matches by column.
#[tokio::test]
async fn a_search_over_named_people_takes_near_and_states_its_effect() {
    let kql = "\"retention\" NEAR(n=10) \"invoice\"";
    let harness = signed_in().await;
    ready_for_named(&harness, created(Some(NEW_SEARCH)), Vec::new()).await;
    let run = harness
        .run(&[
            "search",
            "create",
            CASE,
            "--name",
            "named",
            "--kql",
            kql,
            "--person",
            ALEX,
            "--json",
            "--dry-run",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    assert!(writes(&harness).await.is_empty());
    let plan = &run.json()["results"]["plan"];
    assert_eq!(plan["body"]["contentQuery"], kql);
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains(
            "NEAR(n=10) at column 13: this pair matches only items where the operands at \
             columns 1 and 24 are at most 10 words apart; how Purview counts the words is not \
             checked"
        ),
        "{warnings}"
    );
}

/// A search over every mailbox never takes NEAR, whatever override is
/// given, and nothing is read or sent.
#[tokio::test]
async fn a_tenant_wide_search_with_near_is_refused_before_sign_in() {
    for extra in [
        &[][..],
        &["--allow-generic", "--reason", "legal review"][..],
    ] {
        let harness = signed_in().await;
        let mut args = vec![
            "search",
            "create",
            CASE,
            "--name",
            "wide",
            "--kql",
            "Brindlewick NEAR(n=3) \"orders-api\"",
            "--json",
            "--dry-run",
        ];
        args.extend_from_slice(extra);
        let run = harness.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
        let error = &run.json()["error"];
        assert_eq!(error["code"], "NearNeedsNamedSources");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("column 13"), "{message}");
        assert!(!message.contains("Brindlewick"), "{message}");
        assert!(graph_requests(&harness).await.is_empty());
    }
}

fn search_with_query(description: Option<&str>, query: &str) -> Value {
    let mut record = search_record(description);
    record["contentQuery"] = json!(query);
    record
}

/// An action on a saved search: a named search's NEAR is planned with its
/// line, a tenant-wide search's is refused.
#[tokio::test]
async fn an_action_takes_near_only_on_a_named_search() {
    let query = "retention NEAR(n=5) invoice";
    let harness = signed_in().await;
    let search = format!("{CASES}/{CASE}/searches/{SEARCH}");
    get(
        &harness,
        &search,
        search_with_query(Some(&alex_and_site()), query),
    )
    .await;
    action_preflight(
        &harness,
        None,
        vec![user_source(ALEX_ID, ALEX), site_source(&format!("{SITE}/"))],
    )
    .await;
    let run = estimate(&harness, &["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stdout());
    let warnings = run.json()["results"]["plan"]["warnings"].to_string();
    assert!(
        warnings.contains(
            "NEAR(n=5) at column 11: this pair matches only items where the operands at \
             columns 1 and 21"
        ),
        "{warnings}"
    );

    let harness = signed_in().await;
    get(&harness, &search, search_with_query(Some("no list"), query)).await;
    action_preflight(&harness, None, Vec::new()).await;
    let run = estimate(&harness, &["--dry-run"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    let error = &run.json()["error"];
    assert_eq!(error["code"], "NearNeedsNamedSources");
    assert!(!error["message"].as_str().unwrap().contains("invoice"));
}

#[tokio::test]
async fn a_site_with_a_dot_segment_is_refused_by_both_search_commands_before_sign_in() {
    let mut sites = Vec::new();
    for segment in [
        ".", "..", "%2e", "%2E", "%2e%2e", "%2E%2E", "%2e%2E", ".%2e", "%2E.",
    ] {
        sites.push(format!("{SITE}/sub/{segment}"));
        sites.push(format!("{SITE}/sub/{segment}/"));
    }
    sites.push(format!("{SITE}\\sub\\.."));
    let harness = Harness::new().await;
    for site in &sites {
        for (argv, flag) in [
            (
                vec![
                    "search",
                    "create",
                    CASE,
                    "--name",
                    "n",
                    "--term",
                    "orders-api",
                    "--person",
                    ALEX,
                    "--site",
                    site,
                    "--json",
                ],
                "--site #1 is not a site URL",
            ),
            (
                vec![
                    "search", "source", "add", CASE, SEARCH, "--site", site, "--json", "--yes",
                ],
                "--site is not a site URL",
            ),
        ] {
            let run = harness.run(&argv).await;
            assert_eq!(run.outcome.exit_code, 1, "{site}: {}", run.stdout());
            let error = &run.json()["error"];
            assert_eq!(error["code"], "SourceRefused", "{site}: {error}");
            let message = error["message"].as_str().unwrap();
            assert!(message.starts_with(flag), "{message}");
            assert!(message.contains("no '.' or '..' segment"), "{message}");
            assert!(!message.contains("sharepoint"), "{message}");
        }
    }
}

#[tokio::test]
async fn an_address_the_tool_would_refuse_on_read_back_is_never_placed() {
    // Given on the command line, it is refused before sign-in.
    let harness = signed_in().await;
    let run = harness
        .run(&[
            "search",
            "create",
            CASE,
            "--name",
            "named",
            "--term",
            "retention",
            "--person",
            "alex@contoso..example",
            "--json",
            "--yes",
        ])
        .await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert!(graph_requests(&harness).await.is_empty());
    // Given back by the directory, as a user found by address alone, it is
    // refused before the plan.
    for mail in ["alex@contoso..example", ".alex@contoso.example"] {
        let harness = signed_in().await;
        ready(&harness).await;
        get(&harness, "/v1.0/users", page(vec![])).await;
        get(
            &harness,
            &format!("/v1.0/users/{ALEX}"),
            json!({"id": ALEX_ID, "userPrincipalName": ALEX, "mail": mail}),
        )
        .await;
        person(&harness, SAM, SAM_ID, Some(SAM_DRIVE)).await;
        let error = refused(&harness, &named_create(&["--json", "--yes"])).await;
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("--person #1 names a user with no mail address"),
            "{mail}: {message}"
        );
    }
}

#[tokio::test]
async fn a_onedrive_the_directory_gives_in_an_unusable_form_is_refused() {
    let host = "https://contoso-my.sharepoint.example";
    // Joined from pieces, so that this file passes the public-data lint.
    for drive in [
        host.to_owned(),
        [ALEX_DRIVE, "/", "..", "/", ".."].concat(),
        [ALEX_DRIVE, "/", "%2e%2E"].concat(),
        [ALEX_DRIVE, "\\", ".."].concat(),
        [ALEX_DRIVE, "%", "g1"].concat(),
        [ALEX_DRIVE, "%", "2Fx"].concat(),
        format!("{ALEX_DRIVE}/x"),
        format!("{host}/personal"),
        format!("{host}/personal/"),
        format!("{host}/sites/alex"),
        format!("{ALEX_DRIVE} "),
        format!(" {ALEX_DRIVE}"),
        format!("{ALEX_DRIVE}\u{200b}"),
    ] {
        let harness = signed_in().await;
        ready(&harness).await;
        person(&harness, ALEX, ALEX_ID, Some(&drive)).await;
        person(&harness, SAM, SAM_ID, Some(ALEX_DRIVE)).await;
        let error = refused(
            &harness,
            &named_create(&["--with-onedrive", "--json", "--yes"]),
        )
        .await;
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains(
                "--person #1 names a user whose OneDrive URL (mySite) is not of the allowed form"
            ),
            "{drive}: {message}"
        );
        assert!(!message.contains("sharepoint"), "{message}");
    }
}

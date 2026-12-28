//! In-process flows of `case record` through `cli::execute_with`, against
//! a wiremock Graph, an in-memory credential store and a data directory
//! holding a hand-written `manifest.json` and an estimate zip built here.

use crate::support;

use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use support::*;
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, ResponseTemplate};

const CASES: &str = "/v1.0/security/cases/ediscoveryCases";
const CASE: &str = "00000000-0000-4000-8000-000000000031";
const CASE_NAME: &str = "Records research - Orders review";
const ORDERS: &str = "00000000-0000-4000-8000-000000000051";
const REFUNDS: &str = "00000000-0000-4000-8000-000000000052";
/// A search over one named person, with the intended list in its
/// description and the matching source.
const NAMED: &str = "00000000-0000-4000-8000-000000000053";
/// A search with a source but no intended list.
const UNLISTED: &str = "00000000-0000-4000-8000-000000000054";
const PERSON_ID: &str = "00000000-0000-4000-8000-000000000071";
const PERSON: &str = "alex@contoso.example";
/// An estimate of the orders search, downloaded.
const MATCHED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
/// An item report, not downloaded.
const NOT_DOWNLOADED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002";
/// An estimate downloaded whose Summary names a search not listed.
const OTHER_NAME: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0003";

fn case_path(tail: &str) -> String {
    format!("{CASES}/{CASE}{tail}")
}

fn identity() -> Value {
    json!({"user": {
        "displayName": "Alex Wilber",
        "userPrincipalName": "alex.w@contoso.example",
        "id": "00000000-0000-4000-8000-000000000011"
    }})
}

fn case_record() -> Value {
    json!({
        "id": CASE,
        "displayName": CASE_NAME,
        "description": "Requested by the legal team.",
        "status": "active",
        "createdDateTime": "2026-01-02T10:15:00Z",
        "createdBy": identity(),
    })
}

fn search(id: &str, name: &str, query: &str, description: &str) -> Value {
    json!({
        "id": id,
        "displayName": name,
        "description": description,
        "contentQuery": query,
        "dataSourceScopes": "allTenantMailboxes",
        "createdDateTime": "2026-01-02T10:20:00Z",
        "createdBy": identity(),
    })
}

fn searches() -> Vec<Value> {
    vec![
        search(
            ORDERS,
            "Orders mentions",
            "subject:orders",
            "Orders review.",
        ),
        search(
            REFUNDS,
            "Refunds",
            "subject:refunds AND kind:email",
            "Refund mail.",
        ),
        search(
            NAMED,
            "One person",
            "subject:orders",
            &format!(
                "Records research [[purview-sources v1: mailbox {PERSON_ID} {PERSON}]] \
                 [created-by:purview-cli]"
            ),
        ),
        search(
            UNLISTED,
            "Portal search",
            "subject:orders",
            "Made in the portal.",
        ),
    ]
}

fn user_source() -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.userSource",
        "id": PERSON_ID,
        "email": PERSON,
        "includedSources": "mailbox",
        "holdStatus": "0",
    })
}

fn list_entry(id: &str, action: &str, created: &str) -> Value {
    json!({
        "id": id,
        "action": action,
        "status": "succeeded",
        "createdDateTime": created,
        "createdBy": identity(),
    })
}

fn estimate_record(id: &str, created: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.ediscoveryEstimateOperation",
        "id": id,
        "action": "estimateStatistics",
        "status": "succeeded",
        "createdDateTime": created,
        "completedDateTime": created,
        "createdBy": identity(),
        "indexedItemCount": 15,
        "indexedItemsSize": 2148,
        "unindexedItemCount": 0,
        "unindexedItemsSize": 0,
        "mailboxCount": 3,
        "siteCount": 0,
        "reportFileMetadata": [],
    })
}

fn report_record(id: &str, created: &str) -> Value {
    json!({
        "@odata.type": "#microsoft.graph.security.ediscoverySearchExportOperation",
        "id": id,
        "action": "exportReport",
        "status": "succeeded",
        "createdDateTime": created,
        "completedDateTime": created,
        "createdBy": identity(),
        "displayName": "Orders report",
        "description": "Reason: scope check",
        "exportFileMetadata": [],
    })
}

fn page(items: Vec<Value>) -> Value {
    json!({ "value": items })
}

async fn get(harness: &Harness, at: &str, body: Value) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(json_response(200, body))
        .mount(&harness.graph)
        .await;
}

/// Every read the record makes, each answered in full, with the
/// operation list given by `operations`.
async fn mount_case(harness: &Harness, operations: Value) {
    mount_case_with(harness, page(searches()), operations).await;
}

/// `mount_case` with the search list given by `searches`.
async fn mount_case_with(harness: &Harness, searches: Value, operations: Value) {
    get(harness, &case_path(""), case_record()).await;
    get(harness, &case_path("/searches"), searches).await;
    for search in [NAMED, UNLISTED] {
        Mock::given(method("GET"))
            .and(path(case_path(&format!(
                "/searches/{search}/additionalSources"
            ))))
            .respond_with(json_response(200, page(vec![user_source()])))
            .with_priority(1)
            .mount(&harness.graph)
            .await;
    }
    Mock::given(method("GET"))
        .and(path_regex(
            r"/searches/[0-9a-f-]+/(custodianSources|noncustodialSources|additionalSources)$",
        ))
        .respond_with(json_response(200, page(vec![])))
        .mount(&harness.graph)
        .await;
    get(harness, &case_path("/operations"), operations).await;
    for (id, record) in [
        (MATCHED, estimate_record(MATCHED, "2026-01-02T10:21:00Z")),
        (
            NOT_DOWNLOADED,
            report_record(NOT_DOWNLOADED, "2026-01-02T10:30:00Z"),
        ),
        (
            OTHER_NAME,
            estimate_record(OTHER_NAME, "2026-01-02T10:40:00Z"),
        ),
    ] {
        get(harness, &case_path(&format!("/operations/{id}")), record).await;
    }
    for list in ["custodians", "noncustodialDataSources", "legalHolds"] {
        get(harness, &case_path(&format!("/{list}")), page(vec![])).await;
    }
}

fn operations() -> Vec<Value> {
    vec![
        list_entry(OTHER_NAME, "estimateStatistics", "2026-01-02T10:40:00Z"),
        list_entry(MATCHED, "estimateStatistics", "2026-01-02T10:21:00Z"),
        list_entry(NOT_DOWNLOADED, "exportResult", "2026-01-02T10:30:00Z"),
    ]
}

const LOCATIONS_HEADER: &str = "\u{feff}DataSourceName,DataSourceType,Location,LocationId,LocationType,LocationSubType,Count,Size,Status,ErrorWarning,Query\r\n";
const STATISTICS_HEADER: &str = "\u{feff}DataSourceName,DataSourceType,Location,LocationType,LocationSubType,StatType,StatName,OriginalStatName,Value\r\n";

/// An estimate zip whose Summary names `search` with `query` and gives
/// `job` as its Job ID; one of its three locations failed.
fn estimate_zip(search: &str, query: &str, job: &str) -> Vec<u8> {
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str(
        "Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n",
    );
    locations.push_str(
        "Exchange,Mailbox,sam@contoso.example,id-2,Mailbox,PrimaryMailBox,3,100,Succeeded,,q\r\n",
    );
    locations.push_str(
        "Exchange,Mailbox,kim@contoso.example,id-3,Mailbox,PrimaryMailBox,,,Failed,Timed out,q\r\n",
    );
    let summary = summary_csv(search, query, job);
    zip_of(&[
        ("Locations-2026-01-02_10-21-00.csv", locations.as_str()),
        ("Statistics-2026-01-02_10-21-00.csv", STATISTICS_HEADER),
        ("Summary-2026-01-02_10-21-00.csv", summary.as_str()),
    ])
}

/// A Summary file naming `search` with `query` and the Job ID `job`.
fn summary_csv(search: &str, query: &str, job: &str) -> String {
    format!(
        "\u{feff}Job ID,{job},x\r\nCase Name,{CASE_NAME},x\r\nSearch Name,{search},x\r\n\
         Query,{query},x\r\nLocationCount,3,Locations\r\n"
    )
}

/// A zip of the files given, by name and body.
fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in files {
            writer.start_file(*name, options).unwrap();
            writer.write_all(body.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }
    buffer.into_inner()
}

/// Puts `zip` into the operation's download directory with a manifest
/// entry that names it.
fn downloaded(root: &Path, op: &str, zip: &[u8]) {
    let dir = root.join("cases").join(CASE).join(op);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Estimate.zip"), zip).unwrap();
    let manifest = json!({"version": 1, "files": [{
        "caseId": CASE,
        "operationId": op,
        "action": "estimate",
        "serverFileName": "Estimate.zip",
        "fileName": "Estimate.zip",
        "size": zip.len(),
        "sha256": "0".repeat(64),
        "downloadedAt": "2026-01-02T10:27:00Z",
    }]});
    std::fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
}

struct Setup {
    harness: Harness,
}

impl Setup {
    async fn new() -> Self {
        let harness = Harness::new().await;
        sign_in_alex(&harness).await;
        let setup = Self { harness };
        downloaded(
            &setup.data_root(),
            MATCHED,
            &estimate_zip("Orders mentions", "subject:orders", MATCHED),
        );
        downloaded(
            &setup.data_root(),
            OTHER_NAME,
            &estimate_zip("Retired search", "subject:orders", OTHER_NAME),
        );
        setup
    }

    fn data_root(&self) -> PathBuf {
        self.harness.root.path().join("data")
    }

    async fn run(&self, args: &[&str]) -> Run {
        let root = self.data_root();
        self.harness
            .run_with(args, |env, _| env.data_dir = Some(root))
            .await
    }
}

#[tokio::test]
async fn the_json_record_matches_operations_through_their_downloaded_reports() {
    let setup = Setup::new().await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    assert_eq!(document["count"], 1);
    let results = &document["results"];
    let keys: Vec<&str> = results
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["case", "holds", "notes", "searches", "unmatchedOperations"]
    );
    assert_eq!(results["case"]["id"], CASE);

    let orders = &results["searches"][0];
    assert_eq!(orders["id"], ORDERS);
    assert_eq!(orders["contentQuery"], "subject:orders");
    assert_eq!(orders["excludesTeams"], false);
    assert_eq!(orders["intendedSourcesState"], "tenantWide");
    assert!(
        orders["teamsCoverage"]
            .as_str()
            .unwrap()
            .starts_with("one-to-one and group chats are searched, but"),
        "{}",
        orders["teamsCoverage"]
    );
    assert_eq!(orders["sources"]["additionalSources"]["count"], 0);
    assert_eq!(orders["sources"]["additionalSources"]["items"], json!([]));
    let matched = orders["operations"].as_array().unwrap();
    assert_eq!(matched.len(), 1);
    let estimate = &matched[0];
    assert_eq!(estimate["id"], MATCHED);
    assert_eq!(estimate["action"], "estimate");
    assert_eq!(estimate["estimate"]["indexedItemCount"], 15);
    let local = &estimate["local"];
    assert_eq!(local["state"], "read");
    assert_eq!(local["summary"]["searchName"], "Orders mentions");
    assert_eq!(local["locationCount"], 3);
    assert_eq!(local["locationsWithHits"], 2);
    assert_eq!(local["collection"], "incomplete");
    assert_eq!(
        local["failedLocations"][0]["location"],
        json!({"name": "kim@contoso.example", "subType": "PrimaryMailBox"})
    );

    let refunds = &results["searches"][1];
    assert_eq!(refunds["excludesTeams"], true);
    assert_eq!(
        refunds["teamsCoverage"],
        "none: the query leaves Teams messages out"
    );
    assert_eq!(refunds["operations"], json!([]));

    let named = &results["searches"][2];
    assert_eq!(named["intendedSourcesState"], "listed");
    assert_eq!(
        named["intendedSources"],
        json!([{"kind": "mailbox", "id": PERSON_ID, "namedSource": PERSON}])
    );
    assert_eq!(named["sourceDifferences"], json!([]));
    assert_eq!(named["sources"]["additionalSources"]["count"], 1);
    assert_eq!(
        named["sources"]["additionalSources"]["items"],
        json!([{"kind": "user", "namedSource": PERSON, "includedSources": "mailbox",
                "holdStatus": "0"}])
    );
    assert!(
        named["teamsCoverage"]
            .as_str()
            .unwrap()
            .starts_with("this search names no team"),
        "{}",
        named["teamsCoverage"]
    );
    // A source with no list in the description is not every mailbox, and
    // what it covers of Teams is not known.
    let unlisted = &results["searches"][3];
    assert_eq!(unlisted["intendedSourcesState"], "unlisted");
    assert!(unlisted.get("sourceDifferences").is_none());
    assert!(unlisted["teamsCoverage"]
        .as_str()
        .unwrap()
        .starts_with("unknown:"));

    let unmatched = results["unmatchedOperations"].as_array().unwrap();
    let reasons: Vec<(&str, &str, &str)> = unmatched
        .iter()
        .map(|op| {
            (
                op["id"].as_str().unwrap(),
                op["action"].as_str().unwrap(),
                op["unmatchedReason"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        reasons,
        [
            (NOT_DOWNLOADED, "report", "noLocalFiles"),
            (OTHER_NAME, "estimate", "noSearchWithName"),
        ]
    );
    assert_eq!(unmatched[0]["description"], "Reason: scope check");
    assert_eq!(
        unmatched[0]["local"]["checkCommand"],
        format!("purview operation get {CASE} {NOT_DOWNLOADED} --check")
    );
    assert_eq!(
        results["holds"],
        json!({"custodians": 0, "noncustodialDataSources": 0, "legalHolds": 0, "none": true})
    );
    assert_eq!(results["notes"].as_array().unwrap().len(), 4);
    assert!(run.stderr().is_empty(), "{}", run.stderr());
    setup.harness.assert_no_canaries(&run);
}

#[tokio::test]
async fn the_human_record_has_its_sections() {
    let setup = Setup::new().await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let text = run.stdout();
    for expected in [
        "Case ID:",
        "Holds:",
        "none (0 custodians, 0 non-custodial data sources, 0 legal holds)",
        "Search 1 of 4",
        "Named source: mailbox alex@contoso.example",
        "Named sources: unknown: no readable intended list",
        "Teams:         none: the query leaves Teams messages out",
        "Query:",
        "subject:orders",
        "incomplete (1 failed)",
        "failed: aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001: kim@contoso.example (PrimaryMailBox): Timed out",
        "Not matched to a search",
        "no report downloaded",
        "no listed search has the report's search name",
        "purview operation get 00000000-0000-4000-8000-000000000031 \
         aaaaaaaaaaaaaaaaaaaaaaaaaaaa0002 --check",
        "What this record cannot show",
    ] {
        assert!(text.contains(expected), "{expected:?} not in:\n{text}");
    }
    assert!(!text.contains("Incomplete"), "{text}");
}

#[tokio::test]
async fn markdown_is_a_document_with_escaped_tenant_text() {
    let setup = Setup::new().await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["case", "record", CASE, "--markdown"]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let text = run.stdout();
    assert!(
        text.starts_with("# Case record: Records research - Orders review\n\n- **Case ID:** `"),
        "{text}"
    );
    assert!(text.contains("\n## Search: Orders mentions\n"), "{text}");
    assert!(text.contains("- **Query:** ` subject:orders `"), "{text}");
    assert!(text.contains("| ID | ACTION | STATUS |"), "{text}");
    assert!(
        text.contains("\n## Operations not matched to a search\n"),
        "{text}"
    );
    assert!(
        text.contains("\n## What this record cannot show\n"),
        "{text}"
    );
    assert!(run.outcome.stdout_value.is_none());
}

#[tokio::test]
async fn markdown_with_json_or_select_is_refused_before_sign_in() {
    let setup = Setup::new().await;
    for args in [
        &["--json", "case", "record", CASE, "--markdown"][..],
        &["--plain", "case", "record", CASE, "--markdown"][..],
        &["--select", "ID", "case", "record", CASE][..],
    ] {
        let run = setup.run(args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
    }
    assert!(setup
        .harness
        .graph
        .received_requests()
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_case_name_resolves_to_its_id() {
    let setup = Setup::new().await;
    mount_case(&setup.harness, page(operations())).await;
    get(
        &setup.harness,
        CASES,
        page(vec![
            case_record(),
            json!({"id": "00000000-0000-4000-8000-000000000032", "displayName": "Other"}),
        ]),
    )
    .await;
    let run = setup.run(&["--json", "case", "record", CASE_NAME]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    assert_eq!(run.json()["results"]["case"]["id"], CASE);
    assert_eq!(
        run.stderr(),
        format!("notice: matched case {CASE} by its display name\n")
    );
}

#[tokio::test]
async fn a_list_whose_second_page_fails_exits_4_and_says_which() {
    let setup = Setup::new().await;
    let next = format!(
        "{}{}?$skiptoken=2",
        setup.harness.graph.uri(),
        case_path("/operations")
    );
    Mock::given(method("GET"))
        .and(path(case_path("/operations")))
        .and(query_param("$skiptoken", "2"))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": "no"}}),
        ))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let mut first = page(operations());
    first["@odata.nextLink"] = json!(next);
    mount_case(&setup.harness, first).await;
    let run = setup
        .run(&["--json", "--results-only", "case", "record", CASE])
        .await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    // The envelope is whole despite --results-only.
    assert_eq!(document["count"], 1);
    assert_eq!(document["outcome"]["code"], "Incomplete");
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons[0]["code"], "ListIncomplete");
    let message = reasons[0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("the operation list was not read to its last page"),
        "{message}"
    );
    assert!(message.contains("HTTP 403"), "{message}");
    // The first page's operations are still recorded.
    assert_eq!(
        document["results"]["searches"][0]["operations"][0]["id"],
        MATCHED
    );

    let human = setup.run(&["case", "record", CASE, "--markdown"]).await;
    assert_eq!(human.outcome.exit_code, 4);
    // Exit 4 is said on stderr too, so a record written to a file is not
    // taken for a complete one.
    assert!(
        human
            .stderr()
            .contains("warning: the operation list was not read to its last page"),
        "{}",
        human.stderr()
    );
    assert!(
        human.stdout().contains("\n## Incomplete\n"),
        "{}",
        human.stdout()
    );
    let human = setup.run(&["case", "record", CASE]).await;
    assert_eq!(human.outcome.exit_code, 4);
    assert!(
        human
            .stdout()
            .contains("\nIncomplete\n- the operation list was not read to its last page"),
        "{}",
        human.stdout()
    );
}

#[tokio::test]
async fn an_unread_hold_list_is_unknown_not_none() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let holds = &run.json()["results"]["holds"];
    assert_eq!(holds["legalHolds"], Value::Null);
    assert_eq!(holds["none"], Value::Null);
    let human = setup.run(&["case", "record", CASE]).await;
    assert!(
        human.stdout().contains(
            "unknown, a list was not read to its end (0 custodians, 0 non-custodial data \
                 sources, unknown legal holds)"
        ),
        "{}",
        human.stdout()
    );
}

#[tokio::test]
async fn an_operation_that_cannot_be_read_is_operation_not_read() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path(&format!("/operations/{NOT_DOWNLOADED}"))))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    assert_eq!(
        document["outcome"]["reasons"][0]["code"],
        "OperationNotRead"
    );
    let unmatched = &document["results"]["unmatchedOperations"][0];
    assert_eq!(unmatched["id"], NOT_DOWNLOADED);
    assert_eq!(unmatched["action"], "exportResult?");
    assert_eq!(unmatched["resolveError"]["status"], 404);
    let message = document["outcome"]["reasons"][0]["message"]
        .as_str()
        .unwrap();
    assert!(
        message.ends_with("so it may be an item report or an export"),
        "{message}"
    );
}

#[tokio::test]
async fn an_estimate_that_cannot_be_read_is_not_called_a_report() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path(&format!("/operations/{OTHER_NAME}"))))
        .respond_with(ResponseTemplate::new(404).set_body_json(json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let reason = &run.json()["outcome"]["reasons"][0];
    assert_eq!(reason["code"], "OperationNotRead");
    let message = reason["message"].as_str().unwrap();
    assert!(message.ends_with("(x, HTTP 404)"), "{message}");
    assert!(!message.contains("item report"), "{message}");
}

#[tokio::test]
async fn wrap_untrusted_wraps_tenant_text_and_not_the_notes() {
    let setup = Setup::new().await;
    // Joined at run time, so that the public-data lint does not read a URL.
    let site = ["https", "://contoso.example/sites/orders"].concat();
    mount_sources(
        &setup,
        UNLISTED,
        vec![json!({
            "@odata.type": "#microsoft.graph.security.siteSource",
            "id": "site-1",
            "site": {"webUrl": site},
            "holdStatus": "0",
        })],
    )
    .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup
        .run(&["--json", "--wrap-untrusted", "case", "record", CASE])
        .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let document = run.json();
    assert!(document["untrustedNotice"].is_string());
    let wrapped = |value: &Value| {
        let text = value.as_str().unwrap();
        text.starts_with("[UNTRUSTED:") && text.ends_with(']')
    };
    let results = &document["results"];
    let orders = &results["searches"][0];
    assert!(wrapped(&results["case"]["displayName"]));
    assert!(wrapped(&orders["displayName"]));
    assert!(wrapped(&orders["contentQuery"]));
    let local = &orders["operations"][0]["local"];
    assert!(wrapped(&local["summary"]["searchName"]));
    assert!(wrapped(&local["summary"]["query"]));
    assert!(wrapped(&local["failedLocations"][0]["location"]["name"]));
    assert!(wrapped(&local["failedLocations"][0]["location"]["subType"]));
    assert!(wrapped(&local["failedLocations"][0]["failureMessage"]));
    assert!(wrapped(&results["unmatchedOperations"][0]["description"]));
    let named = &results["searches"][2];
    assert!(wrapped(&named["intendedSources"][0]["namedSource"]));
    assert!(wrapped(
        &named["sources"]["additionalSources"]["items"][0]["namedSource"]
    ));
    let site = &results["searches"][3]["sources"]["additionalSources"]["items"][0];
    assert_eq!(site["kind"], "site");
    assert!(wrapped(&site["namedSource"]), "{site}");
    assert!(!wrapped(&results["notes"][0]));
    assert_eq!(orders["id"], ORDERS);
}

/// Runs the record over the searches given, with every list complete
/// unless a test mounts otherwise first, and returns the run.
async fn record_of(setup: &Setup, searches: Vec<Value>) -> Run {
    mount_case_with(&setup.harness, page(searches), page(operations())).await;
    setup.run(&["--json", "case", "record", CASE]).await
}

async fn mount_sources(setup: &Setup, search: &str, items: Vec<Value>) {
    Mock::given(method("GET"))
        .and(path(case_path(&format!(
            "/searches/{search}/additionalSources"
        ))))
        .respond_with(json_response(200, page(items)))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
}

#[tokio::test]
async fn a_team_only_search_searches_no_chats() {
    const TEAM: &str = "00000000-0000-4000-8000-000000000081";
    const TEAM_MAIL: &str = "orders-team@contoso.example";
    let setup = Setup::new().await;
    mount_sources(
        &setup,
        ORDERS,
        vec![json!({
            "@odata.type": "#microsoft.graph.security.userSource",
            "id": TEAM,
            "email": TEAM_MAIL,
            "includedSources": "mailbox",
            "holdStatus": "0",
        })],
    )
    .await;
    let description = format!("Team [[purview-sources v1: team {TEAM} {TEAM_MAIL}]]");
    let run = record_of(
        &setup,
        vec![search(
            ORDERS,
            "Orders mentions",
            "subject:orders",
            &description,
        )],
    )
    .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let orders = &run.json()["results"]["searches"][0];
    assert_eq!(orders["intendedSourcesState"], "listed");
    let teams = orders["teamsCoverage"].as_str().unwrap();
    assert!(
        teams.contains("no one-to-one or group chats are searched"),
        "{teams}"
    );
}

#[tokio::test]
async fn a_query_that_cannot_be_parsed_has_unknown_teams_coverage() {
    let setup = Setup::new().await;
    let run = record_of(
        &setup,
        vec![search(ORDERS, "Orders mentions", "(subject:orders", "x")],
    )
    .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let orders = &run.json()["results"]["searches"][0];
    assert_eq!(orders["excludesTeams"], Value::Null);
    assert_eq!(
        orders["teamsCoverage"],
        "unknown: the query cannot be parsed"
    );
}

#[tokio::test]
async fn a_search_without_a_readable_description_is_not_tenant_wide() {
    let setup = Setup::new().await;
    let mut absent = search(ORDERS, "Orders mentions", "subject:orders", "x");
    absent.as_object_mut().unwrap().remove("description");
    let mut number = search(REFUNDS, "Refunds", "subject:refunds", "x");
    number["description"] = json!(7);
    let mut null = search(
        "00000000-0000-4000-8000-000000000055",
        "Null",
        "subject:orders",
        "x",
    );
    null["description"] = Value::Null;
    let run = record_of(&setup, vec![absent, number, null]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let searches = &run.json()["results"]["searches"];
    assert_eq!(searches[0]["intendedSourcesState"], "unlisted");
    assert_eq!(searches[1]["intendedSourcesState"], "unlisted");
    assert!(searches[0]["teamsCoverage"]
        .as_str()
        .unwrap()
        .starts_with("unknown:"));
    // `null` is no description, so a search with no sources is
    // tenant-wide.
    assert_eq!(searches[2]["intendedSourcesState"], "tenantWide");
}

#[tokio::test]
async fn an_incomplete_search_list_matches_nothing_and_says_so() {
    let setup = Setup::new().await;
    let next = format!(
        "{}{}?$skiptoken=2",
        setup.harness.graph.uri(),
        case_path("/searches")
    );
    Mock::given(method("GET"))
        .and(path(case_path("/searches")))
        .and(query_param("$skiptoken", "2"))
        .respond_with(json_response(503, json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let mut first = page(searches());
    first["@odata.nextLink"] = json!(next);
    mount_case_with(&setup.harness, first, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(results["notes"].as_array().unwrap().len(), 5);
    assert_eq!(results["searches"][0]["operations"], json!([]));
    let reasons: Vec<&str> = results["unmatchedOperations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|op| op["id"] == MATCHED)
        .map(|op| op["unmatchedReason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["searchListIncomplete"]);
}

#[tokio::test]
async fn an_incomplete_source_list_is_unknown_not_tenant_wide() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path(&format!(
            "/searches/{ORDERS}/custodianSources"
        ))))
        .respond_with(json_response(403, json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let orders = &run.json()["results"]["searches"][0];
    assert_eq!(orders["sources"]["custodianSources"]["count"], Value::Null);
    assert_eq!(orders["sources"]["custodianSources"]["complete"], false);
    assert_eq!(orders["intendedSourcesState"], "unlisted");
    assert!(orders["teamsCoverage"]
        .as_str()
        .unwrap()
        .starts_with("unknown:"));
}

#[tokio::test]
async fn a_malformed_list_and_a_missing_source_are_shown() {
    let setup = Setup::new().await;
    mount_sources(&setup, REFUNDS, vec![]).await;
    let listed = format!("[[purview-sources v1: mailbox {PERSON_ID} {PERSON}]]");
    let run = record_of(
        &setup,
        vec![
            search(
                ORDERS,
                "Bad",
                "subject:orders",
                "[[purview-sources v1: nonsense",
            ),
            search(REFUNDS, "Missing", "subject:orders", &listed),
        ],
    )
    .await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let searches = &run.json()["results"]["searches"];
    assert_eq!(searches[0]["intendedSourcesState"], "malformed");
    assert_eq!(searches[1]["intendedSourcesState"], "listed");
    let differences = searches[1]["sourceDifferences"].as_array().unwrap();
    assert_eq!(differences.len(), 1, "{differences:?}");
    assert!(searches[1]["teamsCoverage"]
        .as_str()
        .unwrap()
        .starts_with("unknown:"));
}

#[tokio::test]
async fn holds_that_exist_are_not_none() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .respond_with(json_response(200, page(vec![json!({"id": "hold-1"})])))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let holds = &run.json()["results"]["holds"];
    assert_eq!(holds["legalHolds"], 1);
    assert_eq!(holds["none"], false);
}

#[tokio::test]
async fn an_unreadable_download_is_unusable_not_missing() {
    let setup = Setup::new().await;
    downloaded(&setup.data_root(), NOT_DOWNLOADED, b"not a zip");
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let unmatched = &run.json()["results"]["unmatchedOperations"][0];
    assert_eq!(unmatched["id"], NOT_DOWNLOADED);
    assert_eq!(unmatched["unmatchedReason"], "localFilesUnusable");
    assert_eq!(unmatched["local"]["state"], "unusable");
}

#[cfg(unix)]
#[tokio::test]
async fn a_download_directory_that_is_a_link_is_unusable_not_missing() {
    let setup = Setup::new().await;
    let elsewhere = setup.harness.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(
        &elsewhere,
        setup
            .data_root()
            .join("cases")
            .join(CASE)
            .join(NOT_DOWNLOADED),
    )
    .unwrap();
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let unmatched = &run.json()["results"]["unmatchedOperations"][0];
    assert_eq!(unmatched["unmatchedReason"], "localFilesUnusable");
}

#[tokio::test]
async fn a_broken_sign_in_exits_1() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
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
        .with_priority(1)
        .mount(&setup.harness.identity)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "invalid_grant");
}

#[tokio::test]
async fn graph_text_in_a_failed_case_read_is_not_repeated() {
    let setup = Setup::new().await;
    let canary = "canary-tenant-text-0001";
    Mock::given(method("GET"))
        .and(path(case_path("")))
        .respond_with(json_response(
            403,
            json!({"error": {"code": "Forbidden", "message": format!("no {canary}")}}),
        ))
        .mount(&setup.harness.graph)
        .await;
    for args in [
        &["--json", "case", "record", CASE][..],
        &["case", "record", CASE][..],
    ] {
        let run = setup.run(args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}");
        setup.harness.assert_absent(&run, &[canary]);
        assert!(
            run.stdout().contains("Forbidden") || run.stderr().contains("Forbidden"),
            "{}{}",
            run.stdout(),
            run.stderr()
        );
    }
}

#[tokio::test]
async fn tenant_text_is_escaped_in_markdown_and_sanitised_in_tables() {
    let setup = Setup::new().await;
    // Joined at run time, so that the public-data lint does not read a URL.
    let url = ["https", "://evil.example/x"].concat();
    let name = format!("Q*1* | `tick` {url} www.evil.example <b> [a](b)\u{7}end");
    let run = {
        mount_case_with(
            &setup.harness,
            page(vec![search(ORDERS, &name, "subject:orders", "x")]),
            page(operations()),
        )
        .await;
        setup.run(&["case", "record", CASE, "--markdown"]).await
    };
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let text = run.stdout();
    assert!(
        text.contains(
            "## Search: Q\\*1\\* \\| \\`tick\\` https\\://evil.example/x www\\.evil.example \
             &lt;b&gt; \\[a\\](b)"
        ),
        "{text}"
    );
    assert!(!text.contains('\u{7}'), "{text}");
    let human = setup.run(&["case", "record", CASE]).await;
    assert!(!human.stdout().contains('\u{7}'), "{}", human.stdout());
    assert!(
        human.stdout().contains("Q*1* | `tick`"),
        "{}",
        human.stdout()
    );
}

#[tokio::test]
async fn a_paging_link_to_another_collection_is_refused() {
    let setup = Setup::new().await;
    let other_case = "00000000-0000-4000-8000-000000000032";
    let next = format!(
        "{}{CASES}/{other_case}/searches?$skiptoken=2",
        setup.harness.graph.uri()
    );
    Mock::given(method("GET"))
        .and(path(format!("{CASES}/{other_case}/searches")))
        .respond_with(json_response(200, page(vec![])))
        .mount(&setup.harness.graph)
        .await;
    let mut first = page(searches());
    first["@odata.nextLink"] = json!(next);
    mount_case_with(&setup.harness, first, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(reasons[0]["code"], "ListIncomplete");
    let message = reasons[0]["message"].as_str().unwrap();
    assert!(
        message.starts_with("the search list was not read to its last page"),
        "{message}"
    );
    assert!(message.contains("a read failed"), "{message}");
    // The first page is kept; no match is claimed from it.
    let results = &document["results"];
    assert_eq!(results["searches"].as_array().unwrap().len(), 4);
    assert_eq!(results["searches"][0]["operations"], json!([]));
    let requests = setup.harness.graph.received_requests().await.unwrap();
    assert!(
        !requests.iter().any(|r| r.url.path().contains(other_case)),
        "the other case's searches were read"
    );
}

#[tokio::test]
async fn a_search_that_cannot_be_ruled_out_prevents_a_match() {
    let mut no_query = search(UNLISTED, "Orders mentions", "", "x");
    no_query.as_object_mut().unwrap().remove("contentQuery");
    let mut no_name = search(UNLISTED, "", "subject:orders", "x");
    no_name["displayName"] = json!(7);
    for other in [no_query, no_name] {
        let setup = Setup::new().await;
        let run = record_of(
            &setup,
            vec![
                search(ORDERS, "Orders mentions", "subject:orders", "x"),
                other,
            ],
        )
        .await;
        assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
        let results = &run.json()["results"];
        assert_eq!(results["searches"][0]["operations"], json!([]));
        let reason = results["unmatchedOperations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["id"] == MATCHED)
            .map(|op| op["unmatchedReason"].clone());
        assert_eq!(reason, Some(json!("searchNotRuledOut")));
    }
}

#[tokio::test]
async fn a_report_with_two_summaries_is_not_attributed() {
    let setup = Setup::new().await;
    let summary = summary_csv("Orders mentions", "subject:orders", MATCHED);
    let other = summary_csv("Refunds", "subject:refunds AND kind:email", MATCHED);
    downloaded(
        &setup.data_root(),
        MATCHED,
        &zip_of(&[
            ("Summary-2026-01-02_10-21-00.csv", summary.as_str()),
            ("Summary-2026-01-02_10-22-00.csv", other.as_str()),
        ]),
    );
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(results["searches"][0]["operations"], json!([]));
    let op = results["unmatchedOperations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == MATCHED)
        .cloned()
        .unwrap();
    assert_eq!(op["unmatchedReason"], "severalSummaries");
}

/// The `local` of the matched estimate when its zip holds the Summary of
/// the orders search and the Locations file given, if any.
async fn local_with_locations(locations: Option<&str>) -> Value {
    let setup = Setup::new().await;
    let summary = summary_csv("Orders mentions", "subject:orders", MATCHED);
    let mut files = vec![("Summary-2026-01-02_10-21-00.csv", summary.as_str())];
    if let Some(locations) = locations {
        files.push(("Locations-2026-01-02_10-21-00.csv", locations));
    }
    downloaded(&setup.data_root(), MATCHED, &zip_of(&files));
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    run.json()["results"]["searches"][0]["operations"][0]["local"].clone()
}

#[tokio::test]
async fn location_figures_are_unknown_when_the_report_cannot_give_them() {
    let local = local_with_locations(None).await;
    assert_eq!(local["state"], "read");
    assert_eq!(local["locationCount"], Value::Null);
    assert_eq!(local["locationsWithHits"], Value::Null);

    let no_count = "\u{feff}Location,LocationType,Status\r\n\
         alex@contoso.example,Mailbox,Succeeded\r\n";
    let local = local_with_locations(Some(no_count)).await;
    assert_eq!(local["locationCount"], 1);
    assert_eq!(local["locationsWithHits"], Value::Null);

    let no_location = "\u{feff}LocationType,Count,Status\r\nMailbox,4,Succeeded\r\n";
    let local = local_with_locations(Some(no_location)).await;
    assert_eq!(local["locationCount"], Value::Null);
    assert_eq!(local["locationsWithHits"], Value::Null);

    let mut blank = String::from(LOCATIONS_HEADER);
    blank.push_str(
        "Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n",
    );
    blank.push_str(
        "Exchange,Mailbox,sam@contoso.example,id-2,Mailbox,PrimaryMailBox,,,Succeeded,,q\r\n",
    );
    let local = local_with_locations(Some(&blank)).await;
    assert_eq!(local["locationCount"], 2);
    assert_eq!(local["locationsWithHits"], Value::Null);
}

#[tokio::test]
async fn a_case_read_answered_with_another_case_names_neither_id() {
    let setup = Setup::new().await;
    let other_case = "00000000-0000-4000-8000-000000000032";
    let mut record = case_record();
    record["id"] = json!(other_case);
    Mock::given(method("GET"))
        .and(path(case_path("")))
        .respond_with(json_response(200, record))
        .mount(&setup.harness.graph)
        .await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(
        run.json()["error"]["message"],
        "Graph answered the read of the case with another case; nothing more was read"
    );
    let output = format!("{}{}", run.stdout(), run.stderr());
    assert!(
        !output.contains(CASE) && !output.contains(other_case),
        "{output}"
    );
}

#[tokio::test]
async fn an_operation_not_finished_is_waited_for_by_its_check_command() {
    const RUNNING: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004";
    let setup = Setup::new().await;
    let mut entry = list_entry(RUNNING, "estimateStatistics", "2026-01-02T10:50:00Z");
    entry["status"] = json!("running");
    let mut record = estimate_record(RUNNING, "2026-01-02T10:50:00Z");
    record["status"] = json!("running");
    get(
        &setup.harness,
        &case_path(&format!("/operations/{RUNNING}")),
        record,
    )
    .await;
    mount_case(&setup.harness, page(vec![entry])).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let op = &run.json()["results"]["unmatchedOperations"][0];
    assert_eq!(op["id"], RUNNING);
    assert_eq!(
        op["local"]["checkCommand"],
        format!("purview operation get {CASE} {RUNNING} --wait --check")
    );
}

#[tokio::test]
async fn a_hold_list_with_entries_is_not_none_even_when_another_was_not_read() {
    let setup = Setup::new().await;
    Mock::given(method("GET"))
        .and(path(case_path("/custodians")))
        .respond_with(json_response(403, json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    let next = format!(
        "{}{}?$skiptoken=2",
        setup.harness.graph.uri(),
        case_path("/legalHolds")
    );
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .and(query_param("$skiptoken", "2"))
        .respond_with(json_response(503, json!({"error": {"code": "x"}})))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .respond_with(json_response(
            200,
            json!({"value": [{"id": "hold-1"}], "@odata.nextLink": next}),
        ))
        .with_priority(2)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let holds = &run.json()["results"]["holds"];
    assert_eq!(holds["custodians"], Value::Null);
    assert_eq!(holds["legalHolds"], Value::Null);
    assert_eq!(holds["none"], false);
}

#[tokio::test]
async fn name_resolution_does_not_follow_a_paging_link_to_another_collection() {
    let other_case = "00000000-0000-4000-8000-000000000032";
    let elsewhere = format!("{CASES}/{other_case}/searches");
    // A case name, then a search name, each found only on a page of
    // another collection.
    let runs: [(String, Value, Value, Vec<&str>); 2] = [
        (
            CASES.to_owned(),
            json!({"id": CASE, "displayName": CASE_NAME}),
            json!({"id": other_case, "displayName": "Other"}),
            vec!["--json", "case", "record", CASE_NAME],
        ),
        (
            case_path("/searches"),
            search(ORDERS, "Orders mentions", "subject:orders", "x"),
            search(REFUNDS, "Refunds", "subject:refunds", "x"),
            vec!["--json", "search", "get", CASE, "Orders mentions"],
        ),
    ];
    for (list, wanted, first, args) in runs {
        let setup = Setup::new().await;
        Mock::given(method("GET"))
            .and(path(&elsewhere))
            .respond_with(json_response(200, page(vec![wanted])))
            .mount(&setup.harness.graph)
            .await;
        let next = format!("{}{elsewhere}", setup.harness.graph.uri());
        get(
            &setup.harness,
            &list,
            json!({"value": [first], "@odata.nextLink": next}),
        )
        .await;
        mount_case(&setup.harness, page(operations())).await;
        let run = setup.run(&args).await;
        assert_eq!(run.outcome.exit_code, 1, "{args:?}: {}", run.stdout());
        let requests = setup.harness.graph.received_requests().await.unwrap();
        assert!(
            !requests.iter().any(|r| r.url.path() == elsewhere),
            "{args:?}: the other collection was read"
        );
    }
}

#[tokio::test]
async fn a_hold_on_a_page_whose_link_is_refused_is_still_a_hold() {
    let setup = Setup::new().await;
    let next = format!("{}/beta/legalHolds", setup.harness.graph.uri());
    Mock::given(method("GET"))
        .and(path(case_path("/legalHolds")))
        .respond_with(json_response(
            200,
            json!({"value": [{"id": "hold-1"}], "@odata.nextLink": next}),
        ))
        .with_priority(1)
        .mount(&setup.harness.graph)
        .await;
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 4, "{}", run.stderr());
    let document = run.json();
    assert_eq!(document["outcome"]["reasons"][0]["code"], "ListIncomplete");
    let holds = &document["results"]["holds"];
    assert_eq!(holds["legalHolds"], Value::Null);
    assert_eq!(holds["none"], false);
}

#[tokio::test]
async fn failed_rows_are_not_hits_and_a_missing_count_column_is_unknown() {
    let mut failed_hit = String::from(LOCATIONS_HEADER);
    failed_hit.push_str(
        "Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n",
    );
    failed_hit.push_str(
        "Exchange,Mailbox,sam@contoso.example,id-2,Mailbox,PrimaryMailBox,5,10,Failed,Timed out,q\r\n",
    );
    let local = local_with_locations(Some(&failed_hit)).await;
    assert_eq!(local["locationCount"], 2);
    assert_eq!(local["locationsWithHits"], 1);

    let only_failed = "\u{feff}Location,LocationType,Status\r\n\
         alex@contoso.example,Mailbox,Failed\r\n";
    let local = local_with_locations(Some(only_failed)).await;
    assert_eq!(local["locationCount"], 1);
    assert_eq!(local["locationsWithHits"], Value::Null);

    let no_rows = "\u{feff}Location,LocationType,Status\r\n";
    let local = local_with_locations(Some(no_rows)).await;
    assert_eq!(local["locationCount"], 0);
    assert_eq!(local["locationsWithHits"], Value::Null);

    // Without `Status` a failed row cannot be told apart.
    let no_status = "\u{feff}Location,LocationType,Count\r\n\
         alex@contoso.example,Mailbox,12\r\n";
    let local = local_with_locations(Some(no_status)).await;
    assert_eq!(local["locationCount"], 1);
    assert_eq!(local["locationsWithHits"], Value::Null);

    // A row with an empty `Location` is dropped, so neither figure is known.
    let dropped = "\u{feff}Location,LocationType,Count,Status\r\n\
         alex@contoso.example,Mailbox,12,Succeeded\r\n\
         ,Mailbox,3,Succeeded\r\n";
    let local = local_with_locations(Some(dropped)).await;
    assert_eq!(local["locationCount"], Value::Null);
    assert_eq!(local["locationsWithHits"], Value::Null);
}

/// A location that succeeded in Locations but has a Statistics error is a
/// failed location, and not a location with hits.
#[tokio::test]
async fn a_location_failed_in_statistics_is_not_a_hit() {
    let setup = Setup::new().await;
    let summary = summary_csv("Orders mentions", "subject:orders", MATCHED);
    let mut locations = String::from(LOCATIONS_HEADER);
    locations.push_str(
        "Exchange,Mailbox,alex@contoso.example,id-1,Mailbox,PrimaryMailBox,12,2048,Succeeded,,q\r\n",
    );
    locations.push_str(
        "Exchange,Mailbox,sam@contoso.example,id-2,Mailbox,PrimaryMailBox,5,10,Succeeded,,q\r\n",
    );
    let mut statistics = String::from(STATISTICS_HEADER);
    statistics.push_str(
        "Exchange,Mailbox,sam@contoso.example,Mailbox,PrimaryMailBox,Error,OperationCanceledException,,1\r\n",
    );
    downloaded(
        &setup.data_root(),
        MATCHED,
        &zip_of(&[
            ("Locations-2026-01-02_10-21-00.csv", locations.as_str()),
            ("Statistics-2026-01-02_10-21-00.csv", statistics.as_str()),
            ("Summary-2026-01-02_10-21-00.csv", summary.as_str()),
        ]),
    );
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let local = &run.json()["results"]["searches"][0]["operations"][0]["local"];
    assert_eq!(local["locationCount"], 2);
    assert_eq!(local["locationsWithHits"], 1, "{local}");
    assert_eq!(
        local["failedLocations"].as_array().map(Vec::len),
        Some(1),
        "{local}"
    );
}

#[tokio::test]
async fn a_summary_with_conflicting_values_is_not_attributed() {
    let setup = Setup::new().await;
    let summary = format!(
        "{}\r\nSearch Name,Refunds,x\r\n",
        summary_csv("Orders mentions", "subject:orders", MATCHED)
    );
    downloaded(
        &setup.data_root(),
        MATCHED,
        &zip_of(&[("Summary-2026-01-02_10-21-00.csv", summary.as_str())]),
    );
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    assert_eq!(run.outcome.exit_code, 0, "{}", run.stderr());
    let results = &run.json()["results"];
    assert_eq!(results["searches"][0]["operations"], json!([]));
    let reason = results["unmatchedOperations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| op["id"] == MATCHED)
        .map(|op| op["unmatchedReason"].clone());
    assert_eq!(reason, Some(json!("summaryConflict")));
}

/// A report recorded as recovered by an earlier release, without a
/// comparison with the server's file, is not used: the operation is
/// unmatched with its report unusable, and `--check` is the way on.
#[tokio::test]
async fn an_uncompared_recovered_report_is_unusable() {
    let setup = Setup::new().await;
    let manifest_path = setup
        .data_root()
        .join("cases")
        .join(CASE)
        .join(MATCHED)
        .join("manifest.json");
    let mut manifest: Value =
        serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
    manifest["files"][0]["recovered"] = json!(true);
    std::fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    mount_case(&setup.harness, page(operations())).await;
    let run = setup.run(&["--json", "case", "record", CASE]).await;
    let results = &run.json()["results"];
    assert_eq!(results["searches"][0]["operations"], json!([]));
    let unmatched = results["unmatchedOperations"].as_array().unwrap();
    let op = unmatched
        .iter()
        .find(|op| op["id"] == MATCHED)
        .expect("the operation is unmatched");
    assert_eq!(op["unmatchedReason"], "localFilesUnusable");
    assert_eq!(op["local"]["state"], "unusable");
    assert_eq!(
        op["local"]["checkCommand"],
        format!("purview operation get {CASE} {MATCHED} --check")
    );
}

//! Whole commands run against the exchange sequences of
//! `tests/fixtures/exchanges/` (`docs/SPEC.md` section 8.2): every request
//! in order, every body sent, and nothing else. The answers have the shapes
//! of real traces, so these catch what a mock written for one behaviour
//! leaves out.

use crate::support;

use serde_json::{json, Value};
use support::replay::Replay;
use support::Run;

const CASE: &str = "00000000-0000-4000-8000-000000000031";
const SEARCH: &str = "00000000-0000-4000-8000-000000000051";

fn result(run: &Run) -> Value {
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    run.json()["results"]["result"].clone()
}

#[tokio::test]
async fn an_estimate_replays() {
    let replay = Replay::new("estimate").await;
    let run = replay
        .run(&["estimate", CASE, SEARCH, "--json", "--yes"])
        .await;
    let result = result(&run);
    assert_eq!(result["operationStatus"], "succeeded");
    assert_eq!(result["collection"], "complete");
    assert_eq!(result["indexedItemCount"], 15);
    assert_eq!(result["locationsWithHits"], 2);
}

#[tokio::test]
async fn an_item_report_replays() {
    let replay = Replay::new("report").await;
    let run = replay
        .run(&[
            "report",
            CASE,
            SEARCH,
            "--name",
            "orders report",
            "--teams-context",
            "--json",
            "--yes",
        ])
        .await;
    let result = result(&run);
    assert_eq!(result["operationStatus"], "succeeded");
    assert_eq!(result["collection"], "complete");
}

#[tokio::test]
async fn an_export_replays_its_report_part_before_its_items_part() {
    let replay = Replay::new("export").await;
    let run = replay
        .run(&[
            "export",
            "create",
            CASE,
            SEARCH,
            "--name",
            "orders export",
            "--teams-context",
            "--json",
            "--yes",
        ])
        .await;
    let result = result(&run);
    assert_eq!(result["operationStatus"], "succeeded");
    assert_eq!(result["files"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_case_close_replays() {
    let replay = Replay::new("case-close").await;
    let run = replay
        .run(&["case", "close", CASE, "--json", "--yes"])
        .await;
    assert_eq!(result(&run)["status"], "closed");
}

/// On a later read of a hold in field use, every source read `applied` while
/// the policy still read `error` with a sync timeout (Observed). The hold is
/// not reported as effective.
#[tokio::test]
async fn a_hold_whose_sync_timed_out_replays_as_not_effective() {
    let replay = Replay::new("hold-get-sync-timeout").await;
    let hold = "00000000-0000-4000-8000-000000000061";
    let run = replay
        .run(&["hold", "get", CASE, "--hold-id", hold, "--json"])
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let result = &run.json()["results"];
    assert_eq!(result["status"], "error");
    assert_eq!(result["userSources"][0]["holdStatus"], "applied");
    assert_eq!(result["siteSources"][0]["holdStatus"], "applied");
    assert_eq!(result["effective"], false);
}

/// The plan to release that hold, with a mailbox, a team, a OneDrive and a
/// site in it: five reads, the hold's state in the preflight, and nothing
/// sent, which the replay checks by having no further exchange.
#[tokio::test]
async fn a_dry_run_of_a_release_replays_its_five_reads_and_sends_nothing() {
    let replay = Replay::new("hold-release-dry-run").await;
    let hold = "00000000-0000-4000-8000-000000000061";
    let run = replay
        .run(&[
            "hold",
            "release",
            CASE,
            "--hold-id",
            hold,
            "--dry-run",
            "--json",
        ])
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let results = &run.json()["results"];
    assert_eq!(results["applied"], false);
    assert_eq!(results.get("result"), Some(&Value::Null), "{results}");
    let plan = &results["plan"];
    // Built from pieces, as in `tests/hold_releases.rs`.
    assert_eq!(plan["method"], ["DEL", "ETE"].concat());
    assert_eq!(
        plan["path"],
        format!("/security/cases/ediscoveryCases/{CASE}/legalHolds/{hold}")
    );
    assert!(plan.get("body").is_none_or(Value::is_null), "{plan}");
    let digest = plan["digest"].as_str().unwrap();
    assert!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{digest}"
    );
    // The two warnings every release carries, and no other.
    assert_eq!(plan["warnings"].as_array().unwrap().len(), 2, "{plan}");
    let effects = plan["effects"].to_string();
    assert!(effects.contains("with its 4 sources"), "{effects}");

    let preflight = plan["preflight"].as_array().unwrap();
    let state = preflight.iter().find(|line| line.is_object()).unwrap();
    assert_eq!(state["hold"], hold);
    assert_eq!(state["displayName"], "Hold orders 2026-01-05 0900Z");
    assert_eq!(state["status"], "error");
    assert_eq!(state["isEnabled"], true);
    assert_eq!(state["keeps"], "all content");
    assert_eq!(state["query"], "matches");
    assert_eq!(state["scopeEqualsList"], true);
    assert_eq!(state["marked"], true);
    assert!(
        state["errors"][0]
            .as_str()
            .unwrap()
            .contains("PolicySyncTimeout"),
        "{state}"
    );
    assert_eq!(
        state["sources"],
        json!([
            {
                "email": "orders@contoso.example",
                "holdStatus": "applied",
                "includedSources": "mailbox",
                "siteWebUrl": null,
                "source": "user source #1"
            },
            {
                "email": "alex@contoso.example",
                "holdStatus": "applied",
                "includedSources": "mailbox",
                "siteWebUrl": null,
                "source": "user source #2"
            },
            {
                "holdStatus": "applied",
                "source": "site source #1",
                "webUrl": "https://contoso.example/personal/alex_contoso_example"
            },
            {
                "holdStatus": "applied",
                "source": "site source #2",
                "webUrl": "https://contoso.example/teams/orders"
            }
        ]),
        "{state}"
    );
    let lines = plan["preflight"].to_string();
    assert!(lines.contains("shows no other hold"), "{lines}");
}

#[tokio::test]
async fn a_finished_review_set_export_replays_with_its_name_and_files() {
    let replay = Replay::new("operation-get-review-set-export").await;
    let operation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004";
    let run = replay
        .run(&["operation", "get", CASE, operation, "--json"])
        .await;
    assert_eq!(
        run.outcome.exit_code,
        0,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let result = &run.json()["results"];
    assert_eq!(result["action"], "contentExport");
    assert_eq!(result["outputName"], "orders set export");
    assert_eq!(result["exportFileMetadata"].as_array().unwrap().len(), 3);

    let replay = Replay::new("operation-get-review-set-export").await;
    let run = replay.run(&["operation", "get", CASE, operation]).await;
    let text = run.stdout();
    for shown in [
        "orders set export",
        "originalFiles, fileInfo",
        "PSTs.001.orders_set_export.zip",
    ] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
}

/// The report part alone, with its path under a key `--wrap-untrusted`
/// wraps, since the file is named after the case, review set and export.
#[tokio::test]
async fn the_report_of_a_review_set_export_is_downloaded_by_name() {
    let replay = Replay::new("download-review-set-export-report").await;
    let operation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004";
    let name = "Reports-Orders_review-Orders_set-StartReviewSetExport-orders_set_export-\
                2026-01-05_11-00-00.zip";
    let run = replay
        .run(&[
            "download",
            CASE,
            operation,
            "--file",
            name,
            "--json",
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
    let files = document["results"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{document}");
    assert!(files[0].get("path").is_none(), "{document}");
    let path = files[0]["localPath"].as_str().unwrap();
    assert!(path.starts_with("[UNTRUSTED:"), "{path}");
    let saved = replay
        .data_root()
        .join("cases")
        .join(CASE)
        .join(operation)
        .join(name);
    assert!(saved.is_file(), "{}", saved.display());

    // Found by its ids it is never a search's report, and the advice is to
    // give the path.
    let parse = replay
        .run(&["parse", "summary", CASE, operation, "--json"])
        .await;
    let error = &parse.json()["error"];
    assert_eq!(error["code"], "ReportNotDownloaded");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("give its path"), "{message}");
    assert!(!message.contains("--check"), "{message}");
}

/// Graph's size of a review set export's file is its length (Observed), so a
/// file of another length is refused and not kept.
#[tokio::test]
async fn a_review_set_export_file_of_another_length_is_refused() {
    let flow = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/exchanges/download-review-set-export-report.json"),
    )
    .unwrap();
    let replay = Replay::from_text(&flow.replacen("\"size\": 0", "\"size\": 100000", 1)).await;
    let operation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004";
    let name = "Reports-Orders_review-Orders_set-StartReviewSetExport-orders_set_export-\
                2026-01-05_11-00-00.zip";
    let run = replay
        .run(&["download", CASE, operation, "--file", name, "--json"])
        .await;
    assert_ne!(run.outcome.exit_code, 0, "{}", run.stdout());
    let message = run.json()["error"]["message"].to_string();
    assert!(message.contains("100000"), "{message}");
    let dir = replay.data_root().join("cases").join(CASE).join(operation);
    assert!(!dir.join(name).exists());
}

/// Under a search export's action, its report would be recorded as a
/// search's: nothing is requested or written.
#[tokio::test]
async fn a_review_set_export_under_a_search_export_s_action_is_refused() {
    let flow = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/exchanges/operation-get-review-set-export.json"),
    )
    .unwrap();
    let replay = Replay::from_text(&flow.replace("contentExport", "exportResult")).await;
    let operation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0004";
    let run = replay.run(&["download", CASE, operation, "--json"]).await;
    assert_eq!(run.outcome.exit_code, 1, "{}", run.stdout());
    assert_eq!(run.json()["error"]["code"], "FileNotDownloadable");
    assert!(!replay.data_root().exists());
}

/// A whole export of a review set: the plan's four reads, the same four
/// after approval, the one request, the wait, and the report part alone.
/// The content part is never requested, which the replay checks by having
/// no exchange for it, and the run exits 4 for it.
#[tokio::test]
async fn a_review_set_export_replays_and_downloads_its_report_part_only() {
    let replay = Replay::new("review-set-export").await;
    let set = "00000000-0000-4000-8000-000000000081";
    let operation = "aaaaaaaaaaaaaaaaaaaaaaaaaaaa0001";
    let run = replay
        .run(&[
            "review-set",
            "export",
            CASE,
            "--review-set-id",
            set,
            "--name",
            "orders set export",
            "--json",
            "--yes",
        ])
        .await;
    assert_eq!(
        run.outcome.exit_code,
        4,
        "{} {}",
        run.stdout(),
        run.stderr()
    );
    let document = run.json();
    let result = &document["results"]["result"];
    assert_eq!(result["operationId"], operation);
    assert_eq!(result["operationStatus"], "succeeded");
    assert_eq!(result["verified"], true);
    assert_eq!(result["relationships"], "unread");
    assert_eq!(result["collection"], "unchecked");
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{result}");
    assert_eq!(files[0]["status"], "downloaded");
    assert_eq!(files[1]["status"], "notDownloaded");
    assert_eq!(files[1]["fileName"], "Items.1.001.orders_set_export.zip");
    let reasons = document["outcome"]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{document}");
    assert_eq!(reasons[0]["code"], "ItemsNotDownloaded");
    let saved = replay
        .data_root()
        .join("cases")
        .join(CASE)
        .join(operation)
        .join(
            "Reports-Orders_review-Orders_set-StartReviewSetExport-orders_set_export-\
             2026-01-05_09-00-00.zip",
        );
    assert!(saved.is_file(), "{}", saved.display());
}

/// A flow of one case read, with the given request and body.
fn one_exchange(request: Value) -> String {
    let mut entry = json!({
        "method": "GET",
        "url": format!("https://graph.microsoft.com/v1.0/security/cases/ediscoveryCases/{CASE}"),
        "status": 200,
        "body": {"id": CASE, "displayName": "Orders review", "status": "active"},
    });
    if !request.is_null() {
        entry["request"] = request;
    }
    json!({"bodies": {}, "exchanges": [entry]}).to_string()
}

#[tokio::test]
async fn the_replay_reports_a_request_that_is_not_the_next_one() {
    let replay = Replay::from_text(&one_exchange(Value::Null)).await;
    let run = replay
        .run_unfinished(&["search", "list", CASE, "--json"])
        .await;
    assert_ne!(run.outcome.exit_code, 0);
    let problems = replay.problems();
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems[0].starts_with("request 1: expected GET graph "),
        "{problems:?}"
    );
    assert!(problems[0].contains("/searches"), "{problems:?}");
    assert!(
        problems[1].starts_with("never requested: GET graph "),
        "{problems:?}"
    );
}

#[tokio::test]
async fn the_replay_reports_a_body_that_differs_and_a_request_too_many() {
    let replay = Replay::from_text(&one_exchange(json!({"expected": true}))).await;
    replay
        .run_unfinished(&["case", "get", CASE, "--json"])
        .await;
    let problems = replay.problems();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("expected the body"), "{problems:?}");

    replay
        .run_unfinished(&["case", "get", CASE, "--json"])
        .await;
    let problems = replay.problems();
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(
        problems[1].contains("expected no more requests"),
        "{problems:?}"
    );
}

/// The flow of `hold get`, whose last two exchanges are the source lists it
/// reads at the same time.
fn hold_get_flow() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/exchanges/hold-get-sync-timeout.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

const HOLD: &str = "00000000-0000-4000-8000-000000000061";

/// The two requests are sent here one after the other, so that the order in
/// which they arrive is not left to chance.
#[tokio::test]
async fn requests_sent_together_replay_in_either_order() {
    for (first, second) in [
        ("userSources", "siteSources"),
        ("siteSources", "userSources"),
    ] {
        let mut flow = hold_get_flow();
        let exchanges = flow["exchanges"].as_array_mut().unwrap();
        exchanges.drain(..exchanges.len() - 2);
        let replay = Replay::from_text(&flow.to_string()).await;
        for list in [first, second] {
            let url = format!(
                "{}/v1.0/security/cases/ediscoveryCases/{CASE}/legalHolds/{}/{list}",
                replay.harness.graph.uri(),
                HOLD
            );
            let answer = reqwest::get(url).await.unwrap();
            assert_eq!(answer.status(), 200, "{list} after {first}");
            let context = answer.json::<Value>().await.unwrap()["@odata.context"].to_string();
            assert!(context.contains(list), "{context}");
        }
        assert_eq!(replay.problems(), Vec::<String>::new());
    }
}

/// `together` reaches back to the exchange before it and no further.
#[tokio::test]
async fn a_request_sent_together_does_not_pass_one_that_is_not() {
    let mut flow = hold_get_flow();
    let exchanges = flow["exchanges"].as_array_mut().unwrap();
    // The hold list, the hold, and the site sources sent together with it.
    exchanges.remove(2);
    assert_eq!(exchanges.len(), 3);
    let replay = Replay::from_text(&flow.to_string()).await;
    let url = format!(
        "{}/v1.0/security/cases/ediscoveryCases/{CASE}/legalHolds/{}/siteSources",
        replay.harness.graph.uri(),
        HOLD
    );
    let answer = reqwest::get(url).await.unwrap();
    assert_eq!(answer.status(), 418);
    let problems = replay.problems();
    assert_eq!(problems.len(), 4, "{problems:?}");
    assert!(
        problems[0].starts_with("request 1: expected GET graph ")
            && problems[0].contains("/legalHolds, got ")
            && problems[0].ends_with("/siteSources"),
        "{problems:?}"
    );
}

//! Replays a sequence of exchanges from `tests/fixtures/exchanges/`
//! (`docs/SPEC.md` section 8.2). The mock Graph and the mock download
//! origin answer one shared script, in order: a request that is not the next
//! one expected, a body that differs from the script's, and an exchange that
//! is never requested each fail the test. Only requests that the command
//! sends at the same time, marked `together`, may come in any order.
//!
//! A flow file holds `bodies`, the answers used more than once, by name, and
//! `exchanges`, each with `method`, `url`, an optional `request` body,
//! `status`, optional `headers`, an answer (`body`, inline or the name of an
//! entry of `bodies`, or `zip`, a map of entry name to text), an optional
//! `repeat`, and an optional `together`, `true` when the command sends the
//! request at the same time as the one before it. The files are written by hand from the shapes of real traces,
//! with synthetic values only; `tests/scripts/trace-shape.py` compares the
//! two.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ms_purview_cli::download::DownloadRule;
use ms_purview_cli::env::Env;
use serde_json::Value;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

use super::{sign_in_alex, Harness, Run};

const GRAPH: &str = "https://graph.microsoft.com";
const DOWNLOAD_HOST: &str = "alpha.proxyservice.ediscovery.svc.cloud.microsoft";

struct Exchange {
    method: String,
    /// `graph` or `download`, then the path and query.
    target: String,
    request: Option<Value>,
    response: ResponseTemplate,
    /// Whether it may come before the exchange ahead of it.
    together: bool,
}

#[derive(Default)]
struct Script {
    waiting: VecDeque<Exchange>,
    answered: usize,
    problems: Vec<String>,
}

impl Script {
    /// The place in `waiting` of the exchange that `got` asks for, when it is
    /// the next one or one sent together with it.
    fn position(&self, got: &str) -> Option<usize> {
        self.waiting
            .iter()
            .enumerate()
            .take_while(|(at, exchange)| *at == 0 || exchange.together)
            .find(|(_, exchange)| format!("{} {}", exchange.method, exchange.target) == got)
            .map(|(at, _)| at)
    }
}

struct Player {
    origin: &'static str,
    script: Arc<Mutex<Script>>,
}

impl Respond for Player {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut script = self.script.lock().unwrap();
        let mut target = format!("{} {}", self.origin, request.url.path());
        if let Some(query) = request.url.query() {
            target.push('?');
            target.push_str(query);
        }
        let got = format!("{} {target}", request.method);
        let at = script.answered + 1;
        let Some(place) = script.position(&got) else {
            let expected = script.waiting.front().map_or_else(
                || "no more requests".to_owned(),
                |next| format!("{} {}", next.method, next.target),
            );
            script
                .problems
                .push(format!("request {at}: expected {expected}, got {got}"));
            // Not retried, unlike a 5xx.
            return ResponseTemplate::new(418);
        };
        let next = script.waiting.remove(place).unwrap();
        script.answered = at;
        let sent = if request.body.is_empty() {
            None
        } else {
            Some(
                serde_json::from_slice::<Value>(&request.body)
                    .unwrap_or_else(|_| Value::from("not JSON")),
            )
        };
        if sent != next.request {
            script.problems.push(format!(
                "request {at} ({got}): expected the body {:?}, got {sent:?}",
                next.request
            ));
        }
        next.response
    }
}

/// A signed-in harness whose Graph and download origin answer one flow.
pub struct Replay {
    pub harness: Harness,
    pub download: MockServer,
    script: Arc<Mutex<Script>>,
}

impl Replay {
    pub async fn new(flow: &str) -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/exchanges")
            .join(format!("{flow}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        Self::from_text(&text).await
    }

    pub async fn from_text(text: &str) -> Self {
        let harness = Harness::new().await;
        sign_in_alex(&harness).await;
        let download = MockServer::start().await;
        let text = text
            .replace(
                &format!("{GRAPH}/v1.0/"),
                &format!("{}/v1.0/", harness.graph.uri()),
            )
            .replace(
                &format!("https://{DOWNLOAD_HOST}/"),
                &format!("http://{DOWNLOAD_HOST}:{}/", download.address().port()),
            );
        let flow: Value = serde_json::from_str(&text).expect("the flow file is JSON");
        let script = Arc::new(Mutex::new(Script {
            waiting: exchanges(
                &flow,
                &harness.graph.uri(),
                &format!("http://{DOWNLOAD_HOST}:{}", download.address().port()),
            ),
            ..Script::default()
        }));
        for (server, origin) in [(&harness.graph, "graph"), (&download, "download")] {
            Mock::given(any())
                .respond_with(Player {
                    origin,
                    script: script.clone(),
                })
                .mount(server)
                .await;
        }
        Self {
            harness,
            download,
            script,
        }
    }

    pub fn data_root(&self) -> PathBuf {
        self.harness.root.path().join("data")
    }

    /// Runs a command without checking the script; `problems` says how it went.
    pub async fn run_unfinished(&self, args: &[&str]) -> Run {
        self.harness
            .run_with(args, |env: &mut Env, _| {
                env.download_rule = DownloadRule {
                    allow_http: true,
                    any_port: true,
                    ..DownloadRule::production()
                };
                env.download_resolve = vec![(DOWNLOAD_HOST.to_owned(), *self.download.address())];
                env.data_dir = Some(self.data_root());
            })
            .await
    }

    /// Runs a command that must use the whole script, in its order.
    pub async fn run(&self, args: &[&str]) -> Run {
        let run = self.run_unfinished(args).await;
        let problems = self.problems();
        assert!(
            problems.is_empty(),
            "{}\nstdout: {}\nstderr: {}",
            problems.join("\n"),
            run.stdout(),
            run.stderr()
        );
        self.harness.assert_no_canaries(&run);
        run
    }

    /// What differed from the script so far, exchanges never requested
    /// included.
    pub fn problems(&self) -> Vec<String> {
        let script = self.script.lock().unwrap();
        let mut problems = script.problems.clone();
        problems.extend(
            script
                .waiting
                .iter()
                .map(|left| format!("never requested: {} {}", left.method, left.target)),
        );
        problems
    }
}

fn exchanges(flow: &Value, graph: &str, download: &str) -> VecDeque<Exchange> {
    let mut script = VecDeque::new();
    for (at, entry) in flow["exchanges"]
        .as_array()
        .expect("exchanges is a list")
        .iter()
        .enumerate()
    {
        let url = entry["url"].as_str().expect("url is a string");
        let origin = if url.starts_with(&format!("{graph}/")) {
            "graph"
        } else if url.starts_with(&format!("{download}/")) {
            "download"
        } else {
            panic!("exchange {at} is on neither Graph nor the download host");
        };
        let parsed = url::Url::parse(url).expect("url is a URL");
        let mut target = format!("{origin} {}", parsed.path());
        if let Some(query) = parsed.query() {
            target.push('?');
            target.push_str(query);
        }
        let status = u16::try_from(entry["status"].as_u64().expect("status is a number")).unwrap();
        let mut response = ResponseTemplate::new(status);
        if let Some(zip) = entry.get("zip") {
            response = response.set_body_bytes(zip_of(zip));
        } else if let Some(body) = entry.get("body") {
            let body = match body.as_str() {
                Some(name) => flow["bodies"]
                    .get(name)
                    .unwrap_or_else(|| panic!("exchange {at} names no entry of bodies")),
                None => body,
            };
            response = response.set_body_json(body);
        }
        if let Some(headers) = entry.get("headers") {
            for (name, value) in headers.as_object().expect("headers is an object") {
                response = response.insert_header(name.as_str(), value.as_str().unwrap());
            }
        }
        for _ in 0..entry.get("repeat").map_or(1, |n| n.as_u64().unwrap()) {
            script.push_back(Exchange {
                method: entry["method"].as_str().unwrap().to_owned(),
                target: target.clone(),
                request: entry.get("request").cloned(),
                response: response.clone(),
                together: entry
                    .get("together")
                    .is_some_and(|value| value.as_bool().expect("together is true or false")),
            });
        }
    }
    script
}

/// A zip of entry name to text. Each text gets the byte-order mark that
/// Purview's report files start with (Observed).
fn zip_of(entries: &Value) -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(&mut buffer);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, text) in entries.as_object().expect("zip is an object") {
        writer.start_file(name.as_str(), options).unwrap();
        let text = format!("\u{feff}{}", text.as_str().unwrap());
        writer.write_all(text.as_bytes()).unwrap();
    }
    writer.finish().unwrap();
    buffer.into_inner()
}

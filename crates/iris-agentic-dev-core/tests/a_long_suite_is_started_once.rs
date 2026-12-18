//! #576: a suite that runs longer than the client's wait was started again every ~30 s.
//!
//! MECHANISM (measured here, not inferred from the report). Two independent re-sends, one after
//! the other, which is why the report saw four instances over ~120 s:
//!
//! 1. `execute_via_generator` retried the WHOLE PUT + compile + run cycle on any "error sending
//!    request". The request that RUNS the code is the third of those, and the shared client gives
//!    every request a 30 s total timeout, so a 40 s suite timed out client-side while IRIS kept
//!    running it, and the retry started it again. Three attempts, 30 s apart. The caller's
//!    `timeout: 600` never reached the transport.
//! 2. With IRIS_CONTAINER set, `docker exec` had its own hardcoded 30 s wait and its `Err` fell
//!    through to the HTTP leg, so the suite ran once more there (attempt 1 of the above).
//!
//! The assertion is a COUNT: how many times the run endpoint (`SELECT <proc>()`) is hit. Every
//! count is paired with a control that must give a different one, so a guard that refuses every
//! retry fails the pre-run-retry control.
//!
//! The delays are scaled down by giving the client a 1 s timeout instead of 30 s; the tool-level
//! cases at the bottom drive the real binary against the mock with the real 30 s client.

use std::time::Duration;

use iris_agentic_dev_core::iris::connection::{
    run_may_still_be_going, DiscoverySource, IrisConnection,
};
use wiremock::matchers::{body_string_contains, method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NS: &str = "USER";

fn conn(server: &MockServer) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

fn rows(s: &str) -> serde_json::Value {
    serde_json::json!({
        "status": {"errors": [], "summary": ""},
        "console": [],
        "result": {"content": [{"result": s, "m": "5"}]}
    })
}

/// PUT, compile and DELETE answer at once. The run query is mounted by each test.
async fn scaffold() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/IrisDevTmp\..*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/IrisDevTmp\..*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "result": {}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/atelier/v1/USER/action/compile"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": {"log": []}})),
        )
        .mount(&server)
        .await;
    server
}

/// The request that runs the code: `SELECT IrisDevTmp.Run<id>_Execute() AS result`.
async fn run_answers(server: &MockServer, resp: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/atelier/v1/USER/action/query"))
        .and(body_string_contains("_Execute()"))
        .respond_with(resp)
        .mount(server)
        .await;
}

async fn run_hits(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| {
            r.method.as_str() == "POST"
                && r.url.path().ends_with("/action/query")
                && String::from_utf8_lossy(&r.body).contains("_Execute()")
        })
        .count()
}

async fn puts(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() == "PUT")
        .count()
}

fn short_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .expect("client")
}

/// THE DEFECT. The run request outlasts the client's wait. It is sent once, and the failure says
/// the run may still be going — it is not an "error sending request" a caller reads as unreachable.
#[tokio::test]
async fn a_run_that_outlasts_the_client_is_sent_once() {
    let server = scaffold().await;
    run_answers(
        &server,
        ResponseTemplate::new(200)
            .set_body_json(rows("late"))
            .set_delay(Duration::from_secs(3)),
    )
    .await;
    let err = conn(&server)
        .execute_via_generator("write 1", NS, &short_client())
        .await
        .expect_err("the reply never arrives inside the client's wait");
    assert_eq!(
        run_hits(&server).await,
        1,
        "the run endpoint must be hit exactly once; each extra hit is the same suite started \
         again alongside the first. Error was: {err}"
    );
    assert_eq!(
        puts(&server).await,
        1,
        "the whole cycle must not be repeated either: {err}"
    );
    assert!(
        run_may_still_be_going(&err),
        "the failure must be typed as 'may still be going', not left as a transport error: {err}"
    );
    let text = err.to_string();
    assert!(
        text.contains("may still be running") && !text.contains("error sending request"),
        "the text must say so and carry no wording a caller would classify as unreachable: {text}"
    );
}

/// The caller's timeout reaches the transport: the same slow reply, a caller willing to wait.
#[tokio::test]
async fn the_callers_timeout_reaches_the_transport() {
    let server = scaffold().await;
    run_answers(
        &server,
        ResponseTemplate::new(200)
            .set_body_json(rows("done"))
            .set_delay(Duration::from_secs(3)),
    )
    .await;
    let out = conn(&server)
        .execute_via_generator_for(
            "write 1",
            NS,
            &short_client(),
            Some(Duration::from_secs(10)),
        )
        .await
        .expect("a caller that waits 10 s must get a reply that takes 3 s");
    assert_eq!(out, "done");
    assert_eq!(run_hits(&server).await, 1, "and it was asked once");
}

/// CONTROL. A failure BEFORE the code runs is still retried: the retry is safe there because
/// nothing has started. Without this a fix that simply deleted the retry would pass the tests above.
#[tokio::test]
async fn a_failure_before_the_run_is_still_retried() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/IrisDevTmp\..*"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/IrisDevTmp\..*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "result": {}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/atelier/v1/USER/action/compile"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": {"log": []}})),
        )
        .mount(&server)
        .await;
    run_answers(
        &server,
        ResponseTemplate::new(200).set_body_json(rows("ok")),
    )
    .await;
    let out = conn(&server)
        .execute_via_generator("write 1", NS, &short_client())
        .await
        .expect("a 503 on the PUT is transient and nothing has run yet");
    assert_eq!(out, "ok");
    assert_eq!(puts(&server).await, 2, "the PUT was retried once");
    assert_eq!(run_hits(&server).await, 1, "and the code ran once");
}

/// The docker leg has the same hole: its wait was a hardcoded 30 s and its `Err` fell through to
/// HTTP. A `docker` that never answers stands in for a container running a long suite.
#[tokio::test]
async fn a_docker_exec_that_gives_no_reply_is_typed_not_unavailable() {
    let _env = crate::process_env::env_snapshot();
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::TempDir::new().expect("tempdir");
    let fake = dir.path().join("docker");
    std::fs::write(&fake, "#!/bin/sh\nsleep 5\n").expect("write fake docker");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let old_path = std::env::var("PATH").unwrap_or_default();
    crate::process_env::set_env("PATH", format!("{}:{old_path}", dir.path().display()));
    crate::process_env::set_env("IRIS_CONTAINER", "wf576-fake");
    let server = MockServer::start().await;
    let started = std::time::Instant::now();
    let err = conn(&server)
        .execute_for("write 1", NS, Duration::from_secs(1))
        .await
        .expect_err("the fake docker never answers inside 1 s");
    let took = started.elapsed();
    crate::process_env::remove_env("IRIS_CONTAINER");
    crate::process_env::set_env("PATH", old_path);
    assert!(
        run_may_still_be_going(&err),
        "a docker exec with no reply must be typed so no caller falls through to HTTP: {err}"
    );
    assert!(
        took < Duration::from_secs(4),
        "the caller's 1 s wait must be honoured, not the old hardcoded 30 s: took {took:?}"
    );
}

// ── a refused connection never reached IRIS (M11) ─────────────────────────────────────────────

/// A hand-rolled Atelier that serves PUT, compile, DELETE and the run query normally, but CLOSES
/// ITS LISTENING SOCKET at the moment it answers the first compile, before the reply is written.
/// The client cannot send the run request until it has read that reply, so the run request's TCP
/// connect is REFUSED, deterministically. With `rebind` the socket comes back 50 ms later, inside
/// the generator's first 100 ms backoff, so a retry can succeed; without it the port stays dead.
///
/// wiremock cannot do this: it never stops listening. Returns the port and the counts of PUTs and
/// run requests that actually reached the server.
async fn refusing_server(
    rebind: bool,
) -> (
    u16,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let put_hits = std::sync::Arc::new(AtomicUsize::new(0));
    let run_hits = std::sync::Arc::new(AtomicUsize::new(0));
    let (p, r) = (put_hits.clone(), run_hits.clone());
    tokio::spawn(async move {
        let mut listener = Some(listener);
        let mut refused = false;
        loop {
            let Some(l) = listener.as_ref() else { return };
            let Ok((mut sock, _)) = l.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 4096];
            let (head_end, len) = loop {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break (0, usize::MAX);
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (i + 4, len);
                }
            };
            if len == usize::MAX {
                continue;
            }
            while buf.len() < head_end + len {
                let n = sock.read(&mut tmp).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let text = String::from_utf8_lossy(&buf).to_string();
            let first = text.lines().next().unwrap_or("").to_string();
            let body = text[head_end.min(text.len())..].to_string();
            let json = if first.starts_with("PUT") {
                p.fetch_add(1, Ordering::SeqCst);
                "{}".to_string()
            } else if first.contains("/action/compile") {
                r#"{"result":{"log":[]}}"#.to_string()
            } else if first.starts_with("POST") && body.contains("_Execute()") {
                r.fetch_add(1, Ordering::SeqCst);
                rows("ok").to_string()
            } else if first.contains("/action/query") {
                rows("x").to_string()
            } else {
                r#"{"status":{"errors":[],"summary":""},"result":{}}"#.to_string()
            };
            let closing = first.contains("/action/compile") && !refused;
            if closing {
                refused = true;
                drop(listener.take());
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                json.len()
            );
            let _ = sock.write_all(reply.as_bytes()).await;
            let _ = sock.shutdown().await;
            if closing {
                if !rebind {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
                for _ in 0..50 {
                    if let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                        listener = Some(l);
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
    });
    (port, put_hits, run_hits)
}

fn refusing_conn(port: u16) -> IrisConnection {
    IrisConnection::new(
        format!("http://127.0.0.1:{port}"),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

/// M11, first half. A connection the run request could not even open is a request that never
/// reached IRIS, so nothing was started and repeating it is safe. It is the one transport failure
/// on that request that must STAY retryable; typing it as "may still be running" would turn a
/// momentary refusal into an abandoned call.
#[tokio::test]
async fn a_refused_connection_on_the_run_request_is_still_retried() {
    use std::sync::atomic::Ordering;
    let (port, put_hits, run_hits) = refusing_server(true).await;
    let out = refusing_conn(port)
        .execute_via_generator("write 1", NS, &short_client())
        .await
        .expect("the first run request was refused, nothing had started, so the retry must run");
    assert_eq!(out, "ok");
    assert_eq!(
        put_hits.load(Ordering::SeqCst),
        2,
        "control: the whole PUT + compile + run cycle was repeated once, after the refusal"
    );
    assert_eq!(
        run_hits.load(Ordering::SeqCst),
        1,
        "the refused request never reached the server, so the code ran exactly once"
    );
}

/// M11, second half. When the refusal persists the failure is an unreachable IRIS, and must not be
/// reported as a run that may still be going: nothing was ever started, and saying otherwise
/// sends the caller off to look for work that does not exist.
#[tokio::test]
async fn a_persistently_refused_run_request_is_not_reported_as_possibly_running() {
    use std::sync::atomic::Ordering;
    let (port, _puts, run_hits) = refusing_server(false).await;
    let err = refusing_conn(port)
        .execute_via_generator("write 1", NS, &short_client())
        .await
        .expect_err("the port is dead after the first compile");
    assert_eq!(
        run_hits.load(Ordering::SeqCst),
        0,
        "control: the run request never reached the server, so this is the refused case: {err}"
    );
    assert!(
        !run_may_still_be_going(&err),
        "a refused connection never reached IRIS and must not be typed as a run that may still \
         be going: {err}"
    );
    let text = format!("{err:#}");
    assert!(
        !text.contains("may still be running"),
        "and must not say so in words either: {text}"
    );
}

// ── the tools, through the shipped binary and the real 30 s client ───────────────────────────

pub(crate) mod through_the_binary {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    pub(crate) fn bin() -> std::path::PathBuf {
        let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.pop();
        p.pop();
        p.push("target/debug/iris-interop-dev");
        assert!(
            p.exists(),
            "{} is missing - run `cargo build --workspace` first; this test must not pass \
             without exercising the binary",
            p.display()
        );
        p
    }

    /// Atelier root (namespace pre-flight), a quick answer for every other query, PUT/compile/
    /// DELETE, and the run request answering after `delay`.
    async fn server(delay: Duration) -> MockServer {
        server_with(delay, 200).await
    }

    /// [`server`], with the PUT of the scratch class answering `put_status`. A 401 there makes the
    /// HTTP leg fail with an error that is NOT a "may still be running", which is the only way a
    /// tool with a docker fallback reaches its docker leg.
    async fn server_with(delay: Duration, put_status: u16) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/atelier/?$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": []},
                "result": {"content": {"version": "IRIS for UNIX 2026.1", "api": 1,
                                       "namespaces": ["USER"]}}
            })))
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(put_status).set_body_json(serde_json::json!({})))
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": [], "summary": ""}, "result": {}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r"/action/compile"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"result": {"log": []}})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r"/action/query"))
            .and(body_string_contains("_Execute()"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(rows("slow output"))
                    .set_delay(delay),
            )
            .mount(&server)
            .await;
        // The dictionary lookup `iris_execute_method` makes before it runs anything.
        Mock::given(method("POST"))
            .and(path_regex(r"/action/query"))
            .and(body_string_contains("%Dictionary.CompiledMethod"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": [], "summary": ""},
                "console": [],
                "result": {"content": [{"ReturnType": "", "ClassMethod": true}]}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r"/action/query"))
            .respond_with(ResponseTemplate::new(200).set_body_json(rows("x")))
            .mount(&server)
            .await;
        server
    }

    /// One tools/call over MCP stdio; returns the parsed envelope.
    pub(crate) fn call(
        port: u16,
        tool: &str,
        args: serde_json::Value,
        wait: Duration,
    ) -> serde_json::Value {
        call_with_env(port, tool, args, wait, &[])
    }

    pub(crate) fn call_with_env(
        port: u16,
        tool: &str,
        args: serde_json::Value,
        wait: Duration,
        env: &[(String, String)],
    ) -> serde_json::Value {
        let mut cmd = Command::new(bin());
        cmd.args(["mcp"])
            .env("IRIS_HOST", "127.0.0.1")
            .env("IRIS_WEB_PORT", port.to_string())
            .env("IRIS_USERNAME", "_SYSTEM")
            .env("IRIS_PASSWORD", "SYS")
            .env("IRIS_NAMESPACE", NS)
            .env_remove("IRIS_CONTAINER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn iris-interop-dev mcp");
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf576","version":"0.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":args}}),
        ];
        let mut stdin = child.stdin.take().expect("stdin");
        let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
        for m in &msgs {
            stdin
                .write_all((m.to_string() + "\n").as_bytes())
                .expect("write");
        }
        stdin.flush().expect("flush");
        let deadline = std::time::Instant::now() + wait;
        let payload = loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if v.get("id").and_then(|i| i.as_i64()) == Some(2) {
                        break v;
                    }
                }
            }
            assert!(
                std::time::Instant::now() <= deadline,
                "{tool} did not answer within {wait:?}"
            );
        };
        let _ = child.kill();
        let _ = child.wait();
        let text = payload["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text block: {payload}"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
    }

    pub(crate) fn port(server: &MockServer) -> u16 {
        server.address().port()
    }

    /// #619: `iris_test` runs the suite as an IRIS job, so its requests are the job protocol, not
    /// one long `SELECT ..._Execute()`. This answers that protocol with a suite that runs for
    /// `run_for` after `Start`: the pre-run check (the generator's `_Execute()`), `Start`, `Poll`,
    /// `Collect` and `Stop`, the last answering `stop_status`.
    pub(crate) struct JobSim {
        started: std::sync::Mutex<Option<std::time::Instant>>,
        run_for: Duration,
        stop_status: u16,
        /// What the pre-run check answers; `None` is a clean pass.
        pub(crate) preflight: Option<String>,
        /// The `restore` report `Collect` carries.
        pub(crate) restore: String,
        /// Poll answers "died" instead of "done" when the run is over.
        pub(crate) dies: bool,
        /// Stop answers, but reports the job still alive.
        pub(crate) survives_stop: bool,
    }

    impl JobSim {
        pub(crate) fn new(run_for: Duration, stop_status: u16) -> Self {
            JobSim {
                started: std::sync::Mutex::new(None),
                run_for,
                stop_status,
                preflight: None,
                restore: String::new(),
                dies: false,
                survives_stop: false,
            }
        }
    }

    impl wiremock::Respond for JobSim {
        fn respond(&self, req: &wiremock::Request) -> ResponseTemplate {
            let body = String::from_utf8_lossy(&req.body);
            let row = |s: &str| ResponseTemplate::new(200).set_body_json(rows(s));
            if body.contains("_Execute()") {
                return row(self
                    .preflight
                    .as_deref()
                    .unwrap_or(r#"iid:{"mode":"","classes_known":true,"productions":[]}"#));
            }
            if body.contains("_Start(") {
                *self.started.lock().unwrap() = Some(std::time::Instant::now());
                return row("4242");
            }
            if body.contains("_Poll()") {
                let state = match *self.started.lock().unwrap() {
                    Some(t) if t.elapsed() < self.run_for => "running",
                    Some(_) if self.dies => "died",
                    Some(_) => "done",
                    None => "missing",
                };
                return row(state);
            }
            if body.contains("_Collect()") {
                return row(&format!(
                    "iid:{}",
                    serde_json::json!({"output": "slow output\n", "restore": self.restore,
                                       "state": if self.dies { "running" } else { "done" }})
                ));
            }
            if body.contains("_Stop()") {
                if self.stop_status != 200 {
                    return ResponseTemplate::new(self.stop_status);
                }
                return row(&format!(
                    "iid:{}",
                    serde_json::json!({"still_running": self.survives_stop,
                                       "output_tail": ["last line"], "events": [], "restore": ""})
                ));
            }
            row("x")
        }
    }

    pub(crate) async fn job_server(run_for: Duration, stop_status: u16) -> MockServer {
        sim_server(JobSim::new(run_for, stop_status)).await
    }

    pub(crate) async fn sim_server(sim: JobSim) -> MockServer {
        let server = server_with(Duration::ZERO, 200).await;
        Mock::given(method("POST"))
            .and(path_regex(r"/action/query"))
            .respond_with(sim)
            .with_priority(1)
            .mount(&server)
            .await;
        server
    }

    /// How many query requests carried `needle`.
    pub(crate) async fn hits(server: &MockServer, needle: &str) -> usize {
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| {
                r.url.path().ends_with("/action/query")
                    && String::from_utf8_lossy(&r.body).contains(needle)
            })
            .count()
    }

    /// The issue's repro: a suite that runs longer than the client's 30 s, with the caller asking
    /// to wait. #619: it runs as a job that is polled, so no request waits for it: one Start, many
    /// short polls, no Stop, and neither TIMEOUT nor IRIS_UNREACHABLE.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_test_waits_for_a_run_longer_than_thirty_seconds_and_starts_it_once() {
        let server = job_server(Duration::from_secs(33), 200).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_test",
                serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 60}),
                Duration::from_secs(90),
            )
        })
        .await
        .expect("join");
        assert_eq!(
            hits(&server, "_Start(").await,
            1,
            "the suite must be started once: {v}"
        );
        assert!(
            hits(&server, "_Collect()").await == 1,
            "control: the run must have been followed to its end, or the assertions below are about \
             a call that never waited: {v}"
        );
        assert!(
            hits(&server, "_Poll()").await > 10,
            "polled, not held open: {v}"
        );
        assert_eq!(
            hits(&server, "_Stop()").await,
            0,
            "a run that ended is not stopped: {v}"
        );
        assert_ne!(
            v["error_code"], "IRIS_UNREACHABLE",
            "a run IRIS was still executing is not an unreachable IRIS: {v}"
        );
        assert_ne!(
            v["error_code"], "TIMEOUT",
            "timeout=60 was passed and the run took 33 s, so the call must not give up: {v}"
        );
    }

    /// The caller's wait is shorter than the run. #619, the owner's choice: the run is STOPPED,
    /// once, and the answer says so — TIMEOUT, not running any more, with the last output lines.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_test_stops_a_run_that_outlasts_its_timeout_and_says_so() {
        let server = job_server(Duration::from_secs(8), 200).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_test",
                serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 2}),
                Duration::from_secs(40),
            )
        })
        .await
        .expect("join");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert_eq!(v["stopped"], true, "{v}");
        assert_eq!(v["run_may_still_be_going"], false, "{v}");
        assert_eq!(v["output_tail"], serde_json::json!(["last line"]), "{v}");
        assert!(
            !v["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("use iris_test"),
            "#619 part 2: iris_test's own hint does not send it to itself: {v}"
        );
        assert_eq!(hits(&server, "_Start(").await, 1, "one run: {v}");
        assert_eq!(hits(&server, "_Stop()").await, 1, "stopped once: {v}");
        assert_eq!(hits(&server, "_Collect()").await, 0, "{v}");
    }

    /// A stop that fails leaves the run possibly going, and the answer says THAT — the
    /// may-still-be-running text, never a claim that it was stopped. Stop is sent once: it acts.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_test_whose_stop_fails_says_the_run_may_still_be_going() {
        let server = job_server(Duration::from_secs(8), 500).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_test",
                serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 2}),
                Duration::from_secs(40),
            )
        })
        .await
        .expect("join");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert_eq!(v["run_may_still_be_going"], true, "{v}");
        assert!(v.get("stopped").is_none(), "{v}");
        assert!(
            v["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("STILL BE RUNNING"),
            "the TIMEOUT must say the run may still be going: {v}"
        );
        assert_eq!(hits(&server, "_Start(").await, 1, "{v}");
        assert_eq!(
            hits(&server, "_Stop()").await,
            1,
            "Stop is not retried: {v}"
        );
    }

    /// The sibling that shares the generator: iris_execute.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_gives_the_same_timeout_and_sends_once() {
        let server = server(Duration::from_secs(8)).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_execute",
                serde_json::json!({"code": "hang 8", "namespace": "USER", "timeout": 2}),
                Duration::from_secs(40),
            )
        })
        .await
        .expect("join");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert!(
            v["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("STILL BE RUNNING"),
            "{v}"
        );
        assert_eq!(run_hits(&server).await, 1, "{v}");
    }

    /// iris_execute with a 30 s default and a client of 30 s: the case where the two used to race.
    /// And iris_coverage, whose own `timeout` also never reached the transport.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_coverage_gives_a_timeout_that_names_the_monitor_and_sends_once() {
        let server = server(Duration::from_secs(8)).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_coverage",
                serde_json::json!({"test_spec": "Wf576.Tests.Slow", "routines": ["Wf576.Code.1"], "timeout": 2}),
                Duration::from_secs(40),
            )
        })
        .await
        .expect("join");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert!(
            v["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("STILL BE RUNNING"),
            "{v}"
        );
        assert_eq!(run_hits(&server).await, 1, "{v}");
    }

    /// A `docker` that records that it was called and never answers, first on the child's PATH.
    fn fake_docker() -> (Vec<(String, String)>, tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().expect("tempdir");
        let marker = dir.path().join("docker-was-called");
        let fake = dir.path().join("docker");
        std::fs::write(
            &fake,
            format!("#!/bin/sh\ntouch {}\nsleep 8\n", marker.display()),
        )
        .expect("write");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let path = format!(
            "{}:{}",
            dir.path().display(),
            std::env::var("PATH").unwrap_or_default()
        );
        (
            vec![
                ("PATH".to_string(), path),
                ("IRIS_CONTAINER".to_string(), "wf576-fake".to_string()),
            ],
            dir,
            marker,
        )
    }

    /// The docker leg: with IRIS_CONTAINER set, the suite is first sent to `docker exec`. When that
    /// gives no reply inside the caller's wait, falling through to HTTP starts a SECOND copy. So the
    /// count here is ZERO run requests: the only thing that may have been started is the one run
    /// inside the container.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_test_does_not_start_the_suite_over_http_after_a_docker_exec_with_no_reply() {
        // #619: the pre-run check goes over HTTP first, so the server must answer it; the run then
        // goes to docker. `_Start(` is the HTTP leg's run request now.
        let server = job_server(Duration::from_secs(8), 200).await;
        let p = port(&server);
        let (env, _guard, marker) = fake_docker();
        let v = tokio::task::spawn_blocking(move || {
            call_with_env(
                p,
                "iris_test",
                serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 2}),
                Duration::from_secs(40),
                &env,
            )
        })
        .await
        .expect("join");
        assert!(
            marker.exists(),
            "control: the docker leg must really have been tried, or a zero below means nothing: {v}"
        );
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert!(
            v["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("STILL BE RUNNING"),
            "{v}"
        );
        assert_eq!(
            hits(&server, "_Start(").await,
            0,
            "the HTTP leg must not run the suite a second time: {v}"
        );
        assert_eq!(
            hits(&server, "_Execute()").await,
            1,
            "control: the pre-run check went over HTTP, so this server was the one asked: {v}"
        );
    }

    /// Same for iris_execute, whose HTTP leg goes first and whose docker leg is the fallback: the
    /// HTTP leg's no-reply must not reach the docker leg.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_does_not_fall_through_to_docker_after_a_run_with_no_reply() {
        let server = server(Duration::from_secs(8)).await;
        let p = port(&server);
        let (env, _guard, marker) = fake_docker();
        let v = tokio::task::spawn_blocking(move || {
            call_with_env(
                p,
                "iris_execute",
                serde_json::json!({"code": "hang 8", "namespace": "USER", "timeout": 2}),
                Duration::from_secs(40),
                &env,
            )
        })
        .await
        .expect("join");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert_eq!(run_hits(&server).await, 1, "{v}");
        assert!(
            !marker.exists(),
            "the docker leg must not be tried after the run request may have started: {v}"
        );
    }

    /// THE DOCKER LEG OF iris_execute (M6). It is reached only when the HTTP leg fails with
    /// something that is not "may still be running" (here: the PUT is refused with a 401), and it
    /// is the LAST leg, so what it does with a docker session that gave no reply is the whole
    /// answer. The outer `timeout` and `execute_for`'s own wait are the same length, so before the
    /// outer wrapper was dropped the two raced and the typed arm below was reachable only when the
    /// inner one happened to win: disabling that arm changed nothing a test could see. Now the
    /// docker wait has ONE owner, and a typed `RunMayStillBeGoing` is the only way out of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_docker_leg_with_no_reply_is_a_timeout_that_says_it_may_still_be_running()
    {
        let server = server_with(Duration::from_secs(1), 401).await;
        let p = port(&server);
        let (env, _guard, marker) = fake_docker();
        let v = tokio::task::spawn_blocking(move || {
            call_with_env(
                p,
                "iris_execute",
                serde_json::json!({"code": "hang 8", "namespace": "USER", "timeout": 2}),
                Duration::from_secs(40),
                &env,
            )
        })
        .await
        .expect("join");
        assert!(
            marker.exists(),
            "control: the docker leg must really have been reached (the HTTP leg was refused), \
             or the answer below says nothing about it: {v}"
        );
        assert_eq!(
            v["error_code"], "TIMEOUT",
            "a docker session with no reply is a run that may still be going, not a failure: {v}"
        );
        assert!(says_may_still_be_running(&v), "{v}");
        assert_eq!(
            run_hits(&server).await,
            0,
            "the HTTP leg was refused at the PUT, so no run request may exist: {v}"
        );
    }

    /// #216 is a contract the TIMEOUT envelope already had: the hint names the `timeout` knob, says
    /// side effects are not rolled back, and warns that a blind resend is not idempotent. The new
    /// "may still be running" hint is passed in `extra`, which REPLACES the built-in one, so a
    /// hint that only said the new thing would silently drop all of that for iris_execute and
    /// iris_test, the two tools whose TIMEOUT the issue is about.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_may_still_be_running_timeout_keeps_the_hint_it_already_had() {
        let server = server(Duration::from_secs(8)).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_execute",
                serde_json::json!({"code": "hang 8", "namespace": "USER", "timeout": 2}),
                Duration::from_secs(40),
            )
        })
        .await
        .expect("join");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        let h = v["hint"].as_str().unwrap_or_default();
        assert!(h.contains("STILL BE RUNNING"), "the new half: {h}");
        assert!(
            h.contains("timeout=<seconds>"),
            "the #216 half: the knob must still be named: {h}"
        );
        assert!(
            h.contains("retry is not idempotent") && h.contains("not rolled back"),
            "the #216 half: the warnings must survive: {h}"
        );
    }

    /// iris_execute_method has no `timeout` knob, so it rides the client's 30 s: a method that
    /// takes longer used to be re-sent and then reported as EXECUTE_FAILED naming a transport error.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_method_sends_a_slow_method_once_and_says_it_may_still_be_running() {
        let server = server(Duration::from_secs(33)).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_execute_method",
                serde_json::json!({"class": "Wf576.Slow", "method": "Run", "namespace": "USER"}),
                Duration::from_secs(90),
            )
        })
        .await
        .expect("join");
        assert_eq!(run_hits(&server).await, 1, "{v}");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert!(
            v["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("STILL BE RUNNING"),
            "{v}"
        );
    }

    /// iris_execute's own `timeout` must reach the transport too: a caller asking for 60 s on a
    /// 33 s call used to get the client's 30 s, not its own.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_waits_as_long_as_the_caller_asked() {
        let server = server(Duration::from_secs(33)).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || {
            call(
                p,
                "iris_execute",
                serde_json::json!({"code": "hang 33", "namespace": "USER", "timeout": 60}),
                Duration::from_secs(90),
            )
        })
        .await
        .expect("join");
        assert_eq!(run_hits(&server).await, 1, "{v}");
        assert_eq!(v["success"], true, "{v}");
        assert_eq!(v["output"], "slow output", "{v}");
    }

    // ── a connection that breaks while the code runs (not a timeout) ───────────────────────────

    #[derive(Clone, Copy)]
    enum Break {
        /// Close the socket without answering the run request.
        NoReply,
        /// Promise a long body, send a few bytes, close.
        TruncatedBody,
    }

    /// A hand-rolled Atelier that answers everything normally except the run request, which it
    /// breaks. wiremock cannot reset a connection. Returns the port and the run-request counter.
    async fn breaking_server(mode: Break) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let h = h.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let (head_end, len) = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            break (i + 4, len);
                        }
                    };
                    while buf.len() < head_end + len {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let first = text.lines().next().unwrap_or("").to_string();
                    let body = text[head_end..].to_string();
                    let reply = |json: String| {
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                            json.len()
                        )
                    };
                    if first.starts_with("POST") && body.contains("_Execute()") {
                        h.fetch_add(1, Ordering::SeqCst);
                        if let Break::TruncatedBody = mode {
                            let _ = sock
                                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5000\r\nConnection: close\r\n\r\n{\"sta")
                                .await;
                        }
                        return; // dropping the socket closes it
                    }
                    let json = if first.starts_with("GET /api/atelier/ ") {
                        r#"{"status":{"errors":[]},"result":{"content":{"version":"IRIS for UNIX 2026.1","api":1,"namespaces":["USER"]}}}"#.to_string()
                    } else if first.contains("/action/query") {
                        rows("x").to_string()
                    } else if first.contains("/action/compile") {
                        r#"{"result":{"log":[]}}"#.to_string()
                    } else {
                        r#"{"status":{"errors":[],"summary":""},"result":{}}"#.to_string()
                    };
                    let _ = sock.write_all(reply(json).as_bytes()).await;
                });
            }
        });
        (port, hits)
    }

    async fn broken_call(
        mode: Break,
        tool: &'static str,
        args: serde_json::Value,
    ) -> (serde_json::Value, usize) {
        let (p, hits) = breaking_server(mode).await;
        let v = tokio::task::spawn_blocking(move || call(p, tool, args, Duration::from_secs(60)))
            .await
            .expect("join");
        (v, hits.load(std::sync::atomic::Ordering::SeqCst))
    }

    fn says_may_still_be_running(v: &serde_json::Value) -> bool {
        v["hint"]
            .as_str()
            .unwrap_or_default()
            .contains("STILL BE RUNNING")
    }

    /// The reply is lost while IRIS runs the code. The caller's timeout (60 s) has NOT expired, so
    /// nothing but the typed error can say "may still be running" here. One run, TIMEOUT, no
    /// IRIS_UNREACHABLE and no second copy via the docker leg.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_reports_a_dropped_connection_as_a_run_that_may_still_be_going() {
        for mode in [Break::NoReply, Break::TruncatedBody] {
            let (v, hits) = broken_call(
                mode,
                "iris_execute",
                serde_json::json!({"code": "hang 8", "namespace": "USER", "timeout": 60}),
            )
            .await;
            assert_eq!(hits, 1, "one run, never a second: {v}");
            assert_eq!(v["error_code"], "TIMEOUT", "{v}");
            assert!(says_may_still_be_running(&v), "{v}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_coverage_reports_a_dropped_connection_as_a_run_that_may_still_be_going() {
        let (v, hits) = broken_call(
            Break::NoReply,
            "iris_coverage",
            serde_json::json!({"test_spec": "Wf576.Tests.Slow", "routines": ["Wf576.Code.1"], "timeout": 60}),
        )
        .await;
        assert_eq!(hits, 1, "{v}");
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert!(says_may_still_be_running(&v), "{v}");
    }

    /// #625 on the docker leg: a SUCCESSFUL `iris_execute` answered by `docker exec` (the HTTP leg
    /// refused at the PUT) shows the once-per-session redirect, as the HTTP leg's success does. A
    /// mutation that passed no hint on this branch survived every other test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn iris_execute_success_on_the_docker_leg_shows_the_redirect_hint() {
        use std::os::unix::fs::PermissionsExt;
        let server = server_with(Duration::from_secs(0), 401).await;
        let p = port(&server);
        let dir = tempfile::TempDir::new().expect("tempdir");
        let marker = dir.path().join("docker-was-called");
        let fake = dir.path().join("docker");
        std::fs::write(
            &fake,
            format!(
                "#!/bin/sh\ntouch {}\ncat >/dev/null\nprintf '1\\n'\n",
                marker.display()
            ),
        )
        .expect("write");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let env = vec![
            (
                "PATH".to_string(),
                format!(
                    "{}:{}",
                    dir.path().display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            ("IRIS_CONTAINER".to_string(), "wf625-fake".to_string()),
        ];
        let v = tokio::task::spawn_blocking(move || {
            call_with_env(
                p,
                "iris_execute",
                serde_json::json!({"code": "write ##class(%Dictionary.CompiledClass).%ExistsId(\"X\")",
                                   "namespace": "USER"}),
                Duration::from_secs(40),
                &env,
            )
        })
        .await
        .expect("join");
        assert!(
            marker.exists(),
            "control: the docker leg must really have answered this call: {v}"
        );
        assert_eq!(
            v["method"], "docker",
            "control: answered by the docker leg: {v}"
        );
        assert_eq!(v["success"], true, "{v}");
        assert!(
            v["hint"].as_str().unwrap_or("").contains("docs_introspect"),
            "the first success in a session shows the %Dictionary redirect: {v}"
        );
    }
}

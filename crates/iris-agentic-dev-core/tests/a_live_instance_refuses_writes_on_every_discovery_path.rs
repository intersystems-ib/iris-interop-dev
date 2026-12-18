//! The write gate reads `^%SYS("SystemMode")` for EVERY connection discovery returns.
//!
//! It did not. `IrisConnection::probe` is the only caller of the SystemMode read, and the
//! commonest connection — `IRIS_HOST` over plain http with no `IRIS_WEB_PREFIX` — was built by the
//! Atelier fingerprint helper and returned without it, as were the localhost and docker scans. Its
//! mode stayed `Unknown`, `Unknown` asks only whether the NAMESPACE looks like production, and so a
//! LIVE instance took `iris_doc put` into `USER` (measured on iid-e2e, 2026-12-17). The scheme /
//! prefix branch beside it did call `probe()`, which is why #320's tests never saw it.
//!
//! These tests drive the binary against a mock IRIS on exactly that path and count what reaches
//! the server: a refused write sends nothing past the connect-time probe. Each refusal has a control on the same path in which
//! the same write goes through, so a test that refuses everything cannot pass.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const NS: &str = "USER";

fn bin() -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.pop();
    p.pop();
    p.push("target/debug/iris-interop-dev");
    assert!(
        p.exists(),
        "{} is missing - run `cargo build --workspace` first; this test must not pass without \
         exercising the binary",
        p.display()
    );
    p
}

/// What the mock answers to the SystemMode question.
#[derive(Clone, Copy)]
enum Mode {
    /// A row carrying this value.
    Value(&'static str),
    /// Zero rows and no error: how IRIS answers when the node is not set (measured).
    Unset,
    /// An SQL error: the read failed.
    Fails,
}

fn is_mode_query(r: &Request) -> bool {
    r.method.as_str() == "POST"
        && r.url.path().ends_with("/action/query")
        && String::from_utf8_lossy(&r.body).contains("SystemMode")
}

async fn iris(mode: Mode) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for UNIX (Ubuntu Server LTS for ARM64 Containers) 2026.1 (Build 228U)",
                                   "api": 8, "namespaces": ["%SYS", "USER"]}}
        })))
        .mount(&server)
        .await;
    let reply = match mode {
        Mode::Value(v) => serde_json::json!({"status": {"errors": []}, "console": [],
                                              "result": {"content": [{"Value": v}]}}),
        Mode::Unset => serde_json::json!({"status": {"errors": []}, "console": [],
                                           "result": {"content": []}}),
        Mode::Fails => {
            serde_json::json!({"status": {"errors": [{"error": "ERROR #5540: SQLCODE: -99 Privilege violation"}]},
                                           "console": [], "result": {}})
        }
    };
    Mock::given(is_mode_query)
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .with_priority(1)
        .mount(&server)
        .await;
    // A stored document, the way IRIS says so (#566: `result.status` empty).
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": "Wf320.Put.cls", "status": "", "ts": "2026-12-18 00:00:00.000"}
        })))
        .mount(&server)
        .await;
    server
}

/// One MCP session on the plain-http env-var path: `IRIS_HOST` + port, no scheme, no prefix.
fn call(port: u16, tool: &str, args: serde_json::Value) -> serde_json::Value {
    let mut child = Command::new(bin())
        .arg("mcp")
        .env("IRIS_HOST", "127.0.0.1")
        .env("IRIS_WEB_PORT", port.to_string())
        .env("IRIS_USERNAME", "_SYSTEM")
        .env("IRIS_PASSWORD", "SYS")
        .env("IRIS_NAMESPACE", NS)
        .env_remove("IRIS_CONTAINER")
        .env_remove("IRIS_SCHEME")
        .env_remove("IRIS_WEB_PREFIX")
        .env_remove("IRIS_ALLOW_PROD")
        .env_remove("IRIS_READ_ONLY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn iris-interop-dev mcp");
    let msgs = [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf320","version":"0.1"}}}),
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
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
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
            "{tool} did not answer"
        );
    };
    let _ = child.kill();
    let _ = child.wait();
    let text = payload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text block: {payload}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

async fn count(server: &MockServer, f: fn(&Request) -> bool) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| f(r))
        .count()
}

/// Anything past the connect-time probe (the Atelier root and the SystemMode question): a
/// request the write itself caused. `iris_doc put` first runs a source-control check, which sends
/// its own requests, so "reached IRIS" is counted here rather than only the document's PUT.
fn is_past_the_probe(r: &Request) -> bool {
    let root = r.method.as_str() == "GET" && r.url.path().trim_end_matches('/') == "/api/atelier";
    !root && !is_mode_query(r)
}

/// `iris_doc put` on the plain-http path, and what reached the server.
async fn put_with(mode: Mode) -> (serde_json::Value, usize, usize) {
    let server = iris(mode).await;
    let p = server.address().port();
    let v = tokio::task::spawn_blocking(move || {
        call(
            p,
            "iris_doc",
            serde_json::json!({"mode": "put", "name": "Wf320.Put.cls", "namespace": NS,
                               "content": "Class Wf320.Put\n{\n}\n", "compile": false}),
        )
    })
    .await
    .expect("join");
    let puts = count(&server, is_past_the_probe).await;
    let asked = count(&server, is_mode_query).await;
    (v, puts, asked)
}

async fn config_with(mode: Mode) -> serde_json::Value {
    let server = iris(mode).await;
    let p = server.address().port();
    tokio::task::spawn_blocking(move || call(p, "check_config", serde_json::json!({})))
        .await
        .expect("join")
}

/// THE property: a LIVE instance found on the plain-http path takes no write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_instance_on_plain_http_refuses_a_put() {
    let (v, puts, asked) = put_with(Mode::Value("LIVE")).await;
    assert!(asked >= 1, "SystemMode was never asked: {v}");
    assert_eq!(puts, 0, "the write reached a LIVE instance: {v}");
    assert_eq!(v["error_code"], "WRITE_GATED", "{v}");
    assert_eq!(v["system_mode"], "Live", "{v}");
}

/// The control on the same path: with no mode set, the same write gets past the gate. Without it, a
/// binary that refused every write would pass the test above.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_instance_with_no_mode_on_plain_http_lets_the_write_past_the_gate() {
    let (v, puts, asked) = put_with(Mode::Unset).await;
    assert!(asked >= 1, "SystemMode was never asked: {v}");
    assert!(puts >= 1, "the control write never got past the gate: {v}");
    assert_ne!(v["error_code"], "WRITE_GATED", "{v}");
}

/// FAILOVER is the other mode IRIS documents for a system that is not a development one (#622
/// refuses a TestProduction on both); the write gate now treats it as LIVE.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failover_instance_refuses_a_put() {
    let (v, puts, _) = put_with(Mode::Value("FAILOVER")).await;
    assert_eq!(puts, 0, "the write reached a FAILOVER instance: {v}");
    assert_eq!(v["error_code"], "WRITE_GATED", "{v}");
}

/// check_config says what was read, in all three outcomes: a value, nothing set, and a read that
/// failed. The last used to be indistinguishable from the second.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check_config_names_the_mode_it_read_and_a_mode_it_could_not() {
    let live = config_with(Mode::Value("LIVE")).await;
    assert_eq!(live["write_tools_enabled"], false, "{live}");
    let unset = config_with(Mode::Unset).await;
    assert_eq!(unset["write_tools_enabled"], true, "{unset}");
    let failed = config_with(Mode::Fails).await;
    let text = failed.to_string();
    assert!(
        text.contains("Unreadable"),
        "a failed SystemMode read must not look like an unset one: {failed}"
    );
    assert!(
        !unset.to_string().contains("Unreadable"),
        "control: an unset mode is not unreadable: {unset}"
    );
}

//! #598: a compile or a write that IRIS did not answer may still be running there. It is sent
//! once and reported as "may still be in progress", never sent again.
//!
//! Measured on IRIS 2026.1 before this change: `iris_compile` of a class whose objectgenerator took
//! 40 s answered `success: true, targets_compiled: 1` after 30.5 s, while the first compile was
//! still running. `send_with_retry` had resent it on the client timeout, and the resend's answer
//! was reported as the compile's.
//!
//! Each test counts the requests the mock received. The control that a refused CONNECTION is
//! still retried lives beside the rule, in `tools::concurrency::tests`.

use std::time::Duration;

use iris_agentic_dev_core::elicitation::{CheckoutCache, ElicitationStore};
use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::doc::{handle_iris_doc, IrisDocParams};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const NS: &str = "USER";
const DOC: &str = "Wf598.Slow.cls";

fn stored() -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(serde_json::json!({
        "status": {"errors": []}, "console": [],
        "result": {"name": DOC, "status": "", "ts": "2026-12-18 00:00:00.000", "content": []}
    }))
}

fn compiled() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "status": {"errors": []},
        "console": ["Compiling class Wf598.Slow", "Compilation finished successfully in 0.01s."],
        "result": {"content": []}
    }))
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

fn is_put(r: &Request) -> bool {
    r.method.as_str() == "PUT"
}

fn is_compile(r: &Request) -> bool {
    r.method.as_str() == "POST" && r.url.path().ends_with("/action/compile")
}

/// `iris_doc put` through the library with a client that waits `wait`, the SCM pre-check skipped
/// the way the sibling tests skip it (the document is marked as held).
async fn put(server: &MockServer, compile: bool, wait: Duration) -> serde_json::Value {
    let iris = IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    let client = reqwest::Client::builder().timeout(wait).build().unwrap();
    let store = ElicitationStore::new();
    let cache = CheckoutCache::new();
    cache.mark(NS, DOC);
    let p: IrisDocParams = serde_json::from_value(serde_json::json!({
        "mode": "put", "name": DOC, "namespace": NS, "compile": compile,
        "content": "Class Wf598.Slow Extends %RegisteredObject\n{\n}\n"
    }))
    .expect("params");
    let r = handle_iris_doc(&iris, &client, p, &store, &cache)
        .await
        .expect("the tool answers");
    let text = match &r.content[0] {
        rmcp::model::ContentBlock::Text(t) => t.text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

async fn base() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("HEAD"))
        .and(path_regex(r".*/doc/.*"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r".*/doc/.*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": DOC, "ts": "2026-12-18 00:00:00.000",
                       "content": ["Class Wf598.Slow Extends %RegisteredObject", "{", "}"]}
        })))
        .mount(&server)
        .await;
    server
}

/// A PUT IRIS did not answer may have been stored: one PUT, and a TIMEOUT that says so.
#[tokio::test]
async fn an_unanswered_put_is_sent_once_and_may_be_stored() {
    let server = base().await;
    Mock::given(method("PUT"))
        .respond_with(stored().set_delay(Duration::from_secs(3)))
        .mount(&server)
        .await;
    let v = put(&server, false, Duration::from_millis(500)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(v["error_code"], "TIMEOUT", "{v}");
    assert_eq!(v["run_may_still_be_going"], true, "{v}");
    assert_eq!(count(&server, is_put).await, 1, "{v}");
}

/// The document IS stored and its compile did not answer: one compile, and not `compiled: false`,
/// which would say the compile ran and failed.
#[tokio::test]
async fn an_unanswered_compile_after_a_put_is_sent_once_and_says_the_document_is_stored() {
    let server = base().await;
    Mock::given(method("PUT"))
        .respond_with(stored())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile.*"))
        .respond_with(compiled().set_delay(Duration::from_secs(3)))
        .mount(&server)
        .await;
    let v = put(&server, true, Duration::from_millis(500)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(v["error_code"], "TIMEOUT", "{v}");
    assert_eq!(v["stored"], true, "{v}");
    assert_eq!(v["run_may_still_be_going"], true, "{v}");
    // Unknown, said as unknown: present (every write outcome sets it) and neither true nor false.
    assert!(v.get("compiled").is_some_and(|c| c.is_null()), "{v}");
    assert_eq!(count(&server, is_compile).await, 1, "{v}");
}

/// The control for both: the same put answered in time compiles once and reports it.
#[tokio::test]
async fn an_answered_put_and_compile_report_success() {
    let server = base().await;
    Mock::given(method("PUT"))
        .respond_with(stored())
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile.*"))
        .respond_with(compiled())
        .mount(&server)
        .await;
    let v = put(&server, true, Duration::from_secs(5)).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(count(&server, is_compile).await, 1, "{v}");
}

/// `iris_compile` through the binary, whose client waits 30 s: the compile answers after 33 s.
/// Before #598 the timeout resent it at ~30 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn iris_compile_that_outlasts_the_client_is_sent_once() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for UNIX 2026.1", "api": 8,
                                   "namespaces": ["USER"]}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile.*"))
        .respond_with(compiled().set_delay(Duration::from_secs(33)))
        .mount(&server)
        .await;

    let mut bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    bin.pop();
    bin.pop();
    bin.push("target/debug/iris-interop-dev");
    assert!(
        bin.exists(),
        "{} is missing - run `cargo build --workspace` first",
        bin.display()
    );
    let port = server.address().port();
    let v = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(bin)
            .arg("mcp")
            .env("IRIS_HOST", "127.0.0.1")
            .env("IRIS_WEB_PORT", port.to_string())
            .env("IRIS_USERNAME", "_SYSTEM")
            .env("IRIS_PASSWORD", "SYS")
            .env("IRIS_NAMESPACE", NS)
            .env_remove("IRIS_CONTAINER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf598","version":"0.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iris_compile","arguments":{"target": DOC, "namespace": NS}}}),
        ];
        let mut stdin = child.stdin.take().expect("stdin");
        for m in &msgs {
            stdin
                .write_all((m.to_string() + "\n").as_bytes())
                .expect("write");
        }
        stdin.flush().expect("flush");
        let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        let reply = loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if v.get("id").and_then(|i| i.as_i64()) == Some(2) {
                        break v;
                    }
                }
            }
            assert!(std::time::Instant::now() <= deadline, "no reply");
        };
        let _ = child.kill();
        let _ = child.wait();
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text: {reply}"))
            .to_string();
        serde_json::from_str::<serde_json::Value>(&text).unwrap_or_else(|e| panic!("{e}: {text}"))
    })
    .await
    .expect("join");
    assert_eq!(v["error_code"], "TIMEOUT", "{v}");
    assert_eq!(v["run_may_still_be_going"], true, "{v}");
    assert_ne!(v["success"], true, "{v}");
    assert_eq!(count(&server, is_compile).await, 1, "{v}");
}

/// The production-class write that `iris_production_item` makes (`store_class_text`) follows the
/// same rule: no reply is "may still be in progress", not "did not reach IRIS", and it is sent once.
#[tokio::test]
async fn an_unanswered_production_class_write_says_it_may_be_stored() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .respond_with(stored().set_delay(Duration::from_secs(3)))
        .mount(&server)
        .await;
    let iris = IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(500))
        .build()
        .unwrap();
    let e = iris_agentic_dev_core::tools::production_xdata::store_class_text(
        &iris,
        &client,
        "Wf598.Production",
        NS,
        "Class Wf598.Production Extends Ens.Production\n{\n}\n",
    )
    .await
    .expect_err("nothing answered in time");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(e.contains("may still be in progress"), "{e}");
    assert!(!e.contains("did not reach IRIS"), "{e}");
    assert_eq!(count(&server, is_put).await, 1, "{e}");
}

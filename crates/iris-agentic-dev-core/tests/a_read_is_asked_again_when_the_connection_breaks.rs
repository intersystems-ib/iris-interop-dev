//! #599: a read that runs through the generator is asked again when the connection breaks, and
//! its failure no longer says the code "may still be running".
//!
//! #576 made the request that RUNS generated code a one-shot: once it is sent, a transport failure
//! is a `RunMayStillBeGoing` and is never repeated, because user code may have started. That is
//! right for code that writes or that the user wrote, and wrong for the pure reads that share the
//! path (dictionary, HL7 schema, production settings, lookups, admin reads, global reads), which
//! lost their retry and gained a message about code still running. The owner's decision: callers
//! declare themselves read-only and keep a bounded retry on a dropped connection; a read that runs
//! out of time is still not repeated.
//!
//! The connection is broken by a small proxy in front of a wiremock: it reads a run request in
//! full, then closes the socket without answering, for the first `drop_first` run requests. wiremock
//! cannot do this itself. Every count below is paired with the user-code control, which must give a
//! different count on the same server.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use iris_agentic_dev_core::iris::connection::{
    run_may_still_be_going, DiscoverySource, IrisConnection, ReadInterrupted,
};
use wiremock::matchers::{body_string_contains, method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NS: &str = "USER";

fn rows(s: &str) -> serde_json::Value {
    serde_json::json!({
        "status": {"errors": [], "summary": ""},
        "console": [],
        "result": {"content": [{"result": s, "m": "5"}]}
    })
}

/// Atelier root, PUT, compile, DELETE, the run request answering `ok`, every other query `x`.
async fn upstream() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for UNIX 2026.1", "api": 1,
                                   "namespaces": ["USER", "%SYS"]}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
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
        .and(path_regex(r"/action/compile"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": {"log": []}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .and(body_string_contains("_Execute()"))
        .respond_with(ResponseTemplate::new(200).set_body_json(rows("ok")))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(rows("x")))
        .mount(&server)
        .await;
    server
}

/// The proxy in front of [`upstream`]: its port, and the count of run requests that reached it
/// (dropped ones included).
struct Breaker {
    port: u16,
    runs: Arc<AtomicUsize>,
    _upstream: MockServer,
}

impl Breaker {
    fn runs(&self) -> usize {
        self.runs.load(Ordering::SeqCst)
    }
}

/// One request per connection, answered with `Connection: close`, so the client never reuses a
/// socket the proxy closed (which would itself look like a broken connection on a random request).
async fn breaking_proxy(drop_first: usize) -> Breaker {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let up = upstream().await;
    let base = up.uri();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let runs = Arc::new(AtomicUsize::new(0));
    let r = runs.clone();
    let forward = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .expect("client");
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let r = r.clone();
            let base = base.clone();
            let forward = forward.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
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
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let body = buf[head_end..head_end + len].to_vec();
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let verb = first.next().unwrap_or("GET").to_string();
                let target = first.next().unwrap_or("/").to_string();
                if verb == "POST" && String::from_utf8_lossy(&body).contains("_Execute()") {
                    let n = r.fetch_add(1, Ordering::SeqCst) + 1;
                    if n <= drop_first {
                        // The request arrived in full; the connection breaks before any reply.
                        let _ = sock.shutdown().await;
                        return;
                    }
                }
                let mut req = forward.request(
                    reqwest::Method::from_bytes(verb.as_bytes()).expect("verb"),
                    format!("{base}{target}"),
                );
                for line in head.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        let k = k.trim().to_lowercase();
                        if k == "authorization" || k == "content-type" {
                            req = req.header(k, v.trim());
                        }
                    }
                }
                let resp = req.body(body).send().await.expect("upstream answers");
                let status = resp.status().as_u16();
                let bytes = resp.bytes().await.expect("upstream body");
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.write_all(&bytes).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Breaker {
        port,
        runs,
        _upstream: up,
    }
}

fn conn(port: u16) -> IrisConnection {
    IrisConnection::new(
        format!("http://127.0.0.1:{port}"),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("client")
}

// ── the connection level ──────────────────────────────────────────────────────────────────────

/// THE DEFECT. A read whose run request lost its connection is asked again, and the second answer
/// is the answer.
#[tokio::test]
async fn a_read_whose_connection_breaks_is_asked_again() {
    let b = breaking_proxy(1).await;
    let out = conn(b.port)
        .execute_via_generator_read_only("write 1", NS, &client())
        .await
        .expect("the first run request broke, the second is answered");
    assert_eq!(out, "ok");
    assert_eq!(b.runs(), 2, "asked twice: once broken, once answered");
}

/// CONTROL, same server: user code is still sent once (#576), and still says it may be running.
/// Without it a proxy that never breaks anything would pass the test above.
#[tokio::test]
async fn user_code_whose_connection_breaks_is_not_sent_again() {
    let b = breaking_proxy(1).await;
    let err = conn(b.port)
        .execute_via_generator("write 1", NS, &client())
        .await
        .expect_err("the run request broke");
    assert_eq!(b.runs(), 1, "user code is never sent twice: {err}");
    assert!(run_may_still_be_going(&err), "{err}");
    assert!(err.to_string().contains("may still be running"), "{err}");
}

/// The retry is bounded, and the failure it ends in speaks about a read: typed, nothing about code
/// still running, and no wording a classifier would read as an unreachable IRIS (it was reached).
#[tokio::test]
async fn a_read_that_keeps_breaking_says_it_changed_nothing() {
    let b = breaking_proxy(usize::MAX).await;
    let err = conn(b.port)
        .execute_via_generator_read_only("write 1", NS, &client())
        .await
        .expect_err("every run request breaks");
    assert_eq!(b.runs(), 3, "three attempts in all, then it stops: {err}");
    let read = err
        .downcast_ref::<ReadInterrupted>()
        .unwrap_or_else(|| panic!("typed as a read that was interrupted: {err:#}"));
    assert!(read.connection_broke, "{err}");
    assert!(!run_may_still_be_going(&err), "{err}");
    let text = err.to_string();
    assert!(
        text.contains("read-only") && text.contains("changes nothing"),
        "{text}"
    );
    for word in [
        "may still be running",
        "error sending",
        "timed out",
        "connection reset",
    ] {
        assert!(!text.contains(word), "{word:?} in {text}");
    }
}

/// A read that ran out of time is NOT asked again: it would most likely run out again, and three
/// attempts would triple the wait. It still says it changed nothing.
#[tokio::test]
async fn a_read_that_runs_out_of_time_is_not_asked_again() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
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
        .and(path_regex(r"/action/compile"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": {"log": []}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .and(body_string_contains("_Execute()"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(rows("late"))
                .set_delay(Duration::from_secs(3)),
        )
        .mount(&server)
        .await;
    let short = reqwest::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .expect("client");
    let iris = IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    let err = iris
        .execute_via_generator_read_only("write 1", NS, &short)
        .await
        .expect_err("the reply comes after the client's wait");
    let runs = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| String::from_utf8_lossy(&r.body).contains("_Execute()"))
        .count();
    assert_eq!(runs, 1, "asked once: {err}");
    let read = err
        .downcast_ref::<ReadInterrupted>()
        .unwrap_or_else(|| panic!("typed as a read that was interrupted: {err:#}"));
    assert!(!read.connection_broke, "{err}");
    assert!(!run_may_still_be_going(&err), "{err}");
    let text = err.to_string();
    assert!(
        text.contains("changes nothing") && !text.contains("may still be running"),
        "{text}"
    );
}

// ── the callers: a read declares itself, a write does not ─────────────────────────────────────

/// An admin read (`SYS.Database:List`) is a declared read.
#[tokio::test]
async fn an_admin_read_is_asked_again() {
    let b = breaking_proxy(1).await;
    let iris = conn(b.port);
    let _ = iris_agentic_dev_core::tools::admin::admin_list_databases_impl(Some(&iris))
        .await
        .expect("the tool answers");
    assert_eq!(b.runs(), 2, "the broken read was asked again");
}

/// CONTROL: an admin write on the same server is sent once.
#[tokio::test]
async fn an_admin_write_is_not_sent_again() {
    let _env = crate::process_env::env_snapshot();
    crate::process_env::set_env("IRIS_ADMIN_TOOLS", "1");
    let b = breaking_proxy(1).await;
    let iris = conn(b.port);
    let _ = iris_agentic_dev_core::tools::admin::admin_create_user_impl(
        Some(&iris),
        "wf599",
        "Secret-599",
        None,
        None,
    )
    .await
    .expect("the tool answers");
    assert_eq!(b.runs(), 1, "a write is never sent twice");
}

/// A production item read (`list`) is a declared read.
#[tokio::test]
async fn a_production_item_list_is_asked_again() {
    let b = breaking_proxy(1).await;
    let iris = conn(b.port);
    let p: iris_agentic_dev_core::tools::interop::ProductionItemParams =
        serde_json::from_value(serde_json::json!({
            "action": "list", "production": "Wf599.Production", "namespace": NS
        }))
        .expect("params");
    let _ = iris_agentic_dev_core::tools::interop::interop_production_item_impl(Some(&iris), p)
        .await
        .expect("the tool answers");
    assert!(
        b.runs() >= 2,
        "the broken list was asked again (runs: {})",
        b.runs()
    );
}

// ── iris_global: one tool, both kinds ─────────────────────────────────────────────────────────

/// `iris_global` reads and writes through the same transport; only a read may be asked again.
fn global_call(port: u16, args: serde_json::Value) -> serde_json::Value {
    crate::a_long_suite_is_started_once::through_the_binary::call_with_env(
        port,
        "iris_global",
        args,
        Duration::from_secs(60),
        &[("IRIS_TOOLSET".to_string(), "routines".to_string())],
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_global_read_is_asked_again() {
    let b = breaking_proxy(1).await;
    let port = b.port;
    let v = tokio::task::spawn_blocking(move || {
        global_call(
            port,
            serde_json::json!({"action": "get", "global_name": "Wf599", "subscripts": ["a"],
                               "namespace": NS}),
        )
    })
    .await
    .expect("join");
    assert_eq!(b.runs(), 2, "the broken read was asked again: {v}");
    assert!(
        !v.to_string().contains("may still be running"),
        "a read never says code may still be running: {v}"
    );
}

/// CONTROL: a global write on the same server is sent once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_global_write_is_not_sent_again() {
    let b = breaking_proxy(1).await;
    let port = b.port;
    let v = tokio::task::spawn_blocking(move || {
        global_call(
            port,
            serde_json::json!({"action": "set", "global_name": "Wf599", "subscripts": ["a"],
                               "value": "1", "namespace": NS}),
        )
    })
    .await
    .expect("join");
    assert_eq!(b.runs(), 1, "a write is never sent twice: {v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap_or_default()
            .contains("may still be running"),
        "a write keeps the user-code wording: {v}"
    );
}

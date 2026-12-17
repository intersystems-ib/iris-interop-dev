//! #504: every request to IRIS carries `User-Agent: iris-interop-dev/<version> (<mode>[; <label>][;
//! <client>/<version>])`, so the Web Gateway log and `%request` can tell this server's traffic from
//! curl, VS Code or a person. Self-reported, not a security control (see `iris::user_agent`).
//!
//! Asserted on the REQUESTS a mock Atelier received: in-process for each client builder, and through
//! the shipped binary for the parts only the MCP server supplies (`mcp`, the label, the client).

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use wiremock::matchers::{any, method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const PREFIX: &str = concat!("iris-interop-dev/", env!("CARGO_PKG_VERSION"), " (");

fn ua(r: &Request) -> String {
    r.headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn describe(rs: &[Request]) -> Vec<String> {
    rs.iter()
        .map(|r| format!("{} {} [{}]", r.method, r.url.path(), ua(r)))
        .collect()
}

async fn mock() -> MockServer {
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
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "console": [], "result": {"content": []}
        })))
        .mount(&server)
        .await;
    server
}

/// Every Atelier client the connection builds (the shared one, the per-identity one, the startup
/// probe's) and the discovery probe send the product token. Four requests, four checks: a builder
/// that lost `.user_agent` sends reqwest's default, which is NO header at all.
#[tokio::test]
async fn every_client_builder_sends_the_product_token() {
    let server = mock().await;
    let root = format!("{}/api/atelier/", server.uri());
    let conn = IrisConnection::new(
        server.uri(),
        "USER",
        "ua-user",
        "pw",
        DiscoverySource::ExplicitFlag,
    );
    let store =
        std::sync::Arc::new(iris_agentic_dev_core::iris::csp_session::CspSessionStore::default());
    let clients = [
        ("http_client", IrisConnection::http_client().unwrap()),
        ("session_client", conn.session_client().unwrap()),
        ("probe_client", IrisConnection::probe_client(store).unwrap()),
    ];
    for (_, c) in &clients {
        c.get(&root).send().await.expect("the mock answers");
    }
    let port = server.address().port();
    let _ = iris_agentic_dev_core::iris::discovery::probe_atelier(
        "127.0.0.1",
        port,
        "ua-user",
        "pw",
        "USER",
        2000,
    )
    .await;

    let rs = server.received_requests().await.expect("recording on");
    assert!(
        rs.len() >= 4,
        "control: every client reached the mock: {:?}",
        describe(&rs)
    );
    for r in &rs {
        assert!(
            ua(r).starts_with(PREFIX),
            "a request without the User-Agent: {:?}",
            describe(&rs)
        );
    }
}

/// Through the shipped binary: `mcp` mode, `IRIS_AGENT_LABEL`, and the MCP client's own clientInfo,
/// which is only known after `initialize` — so the request the TOOL makes carries it, while the
/// startup probe before it cannot. That difference is the control that the client part comes from
/// the session and not from a constant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mcp_server_names_its_mode_label_and_client() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let mut bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    bin.pop();
    bin.pop();
    bin.push("target/debug/iris-interop-dev");
    assert!(
        bin.exists(),
        "{} is missing - run `cargo build --workspace` first",
        bin.display()
    );

    let server = mock().await;
    let port = server.address().port();
    let reply = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(bin)
            .arg("mcp")
            .env("IRIS_HOST", "127.0.0.1")
            .env("IRIS_WEB_PORT", port.to_string())
            .env("IRIS_USERNAME", "_SYSTEM")
            .env("IRIS_PASSWORD", "SYS")
            .env("IRIS_NAMESPACE", "USER")
            .env("IRIS_AGENT_LABEL", "night run; (x)")
            .env_remove("IRIS_CONTAINER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn iris-interop-dev mcp");
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"ua-probe","version":"9.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iris_query","arguments":{"query":"SELECT 1 AS one","namespace":"USER"}}}),
        ];
        let mut stdin = child.stdin.take().expect("stdin");
        for m in &msgs {
            stdin.write_all((m.to_string() + "\n").as_bytes()).expect("write");
        }
        stdin.flush().expect("flush");
        let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let reply = loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if v.get("id").and_then(|i| i.as_i64()) == Some(2) {
                        break v;
                    }
                }
            }
            assert!(std::time::Instant::now() <= deadline, "no tools/call reply");
        };
        let _ = child.kill();
        let _ = child.wait();
        reply
    })
    .await
    .expect("join");

    let rs = server.received_requests().await.expect("recording on");
    let full = format!("{PREFIX}mcp; night run x; ua-probe/9.1)");
    assert!(
        rs.iter()
            .all(|r| ua(r).starts_with(&format!("{PREFIX}mcp; night run x"))),
        "every request names the mode and the sanitised label: {:?}",
        describe(&rs)
    );
    let query: Vec<&Request> = rs
        .iter()
        .filter(|r| r.url.path().ends_with("/action/query"))
        .collect();
    assert!(
        !query.is_empty(),
        "control: the tool reached IRIS ({reply}): {:?}",
        describe(&rs)
    );
    assert!(
        query.iter().all(|r| ua(r) == full),
        "the tool's requests carry the client from clientInfo, expected {full:?}: {:?}",
        describe(&rs)
    );
}

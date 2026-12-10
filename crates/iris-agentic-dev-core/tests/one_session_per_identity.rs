//! A process holds one CSP session per identity, and ends them all when it exits (#438).
//!
//! The interop and admin handlers built a client per call, each with an empty jar, so each call
//! opened a session on `/api/atelier` that held a licence connection until the web application's
//! timeout (3600 s by default). With a licence that counts users, the 26th open connection of a
//! user costs a unit of its own. Every per-call client now shares the cookie store of its
//! connection's identity (server and user), and the process logs every recorded session out at
//! exit.
//!
//! The wiremock tests assert on REQUESTS: a later call carries the cookie an earlier one was given,
//! another user's call carries none, and the logout carries the cookie of the session it ends. The
//! live test counts sessions on a real instance (CI's e2e job).

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::iris::csp_session;
use iris_agentic_dev_core::tools::{admin, interop};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

// wiremock reuses its mock servers, port included, across tests, and a store is keyed by server and
// user. So each test has users and a session value of its own and asserts on its own value only:
// `logout_blocking` ends every store's sessions, other tests' stale ones included. The tests also
// take turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn conn(server: &MockServer, user: &str) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        "USER",
        user,
        "pw",
        DiscoverySource::ExplicitFlag,
    )
}

/// Every call answers 200 and opens the session `value`, the way IRIS does for a request with no
/// cookie; a logout answers 401, as IRIS does.
async fn mount_iris(server: &MockServer, value: &str) {
    let set_cookie =
        format!("CSPSESSIONID-SP-52773-UP-api-atelier-={value}; path=/api/atelier/; httpOnly;");
    Mock::given(method("GET"))
        .and(path("/api/atelier/"))
        .and(query_param("IRISLogout", "end"))
        .respond_with(ResponseTemplate::new(401))
        .mount(server)
        .await;
    Mock::given(wiremock::matchers::any())
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", set_cookie.as_str())
                .set_body_json(serde_json::json!({
                    "status": {"errors": []}, "console": [], "result": {"content": []}
                })),
        )
        .mount(server)
        .await;
}

fn cookie(r: &Request) -> String {
    r.headers
        .get("cookie")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

fn describe(rs: &[Request]) -> Vec<String> {
    rs.iter()
        .map(|r| format!("{} {} [{}]", r.method, r.url, cookie(r)))
        .collect()
}

fn is_logout(r: &Request) -> bool {
    r.url.query().is_some_and(|q| q.contains("IRISLogout=end"))
}

/// The calls, without the logouts.
fn calls(rs: &[Request]) -> Vec<&Request> {
    rs.iter().filter(|r| !is_logout(r)).collect()
}

#[tokio::test]
async fn admin_and_interop_calls_share_one_session() {
    let _g = SERIAL.lock().await;
    let server = MockServer::start().await;
    mount_iris(&server, "share1").await;
    let iris = conn(&server, "user-share");

    let _ = admin::admin_list_namespaces_impl(Some(&iris)).await;
    let _ = interop::ensure_interop_namespace(&iris, "USER").await;
    let _ = admin::admin_list_databases_impl(Some(&iris)).await;

    let rs = server.received_requests().await.expect("recording on");
    let cs = calls(&rs);
    assert!(cs.len() >= 3, "three calls at least: {:?}", describe(&rs));
    assert!(
        cookie(cs[0]).is_empty(),
        "control: the first call has no session yet: {:?}",
        describe(&rs)
    );
    assert!(
        cs[1..].iter().all(|r| cookie(r).contains("share1")),
        "every later call, admin or interop, must ride on the session the first one opened: {:?}",
        describe(&rs)
    );
}

/// IRIS reads `CSPSESSIONID` before the `Authorization` header, so a shared jar would run the
/// second user's call as the first user.
#[tokio::test]
async fn two_users_never_share_a_session() {
    let _g = SERIAL.lock().await;
    let server = MockServer::start().await;
    mount_iris(&server, "two1").await;
    let a = conn(&server, "user-a");
    let b = conn(&server, "user-b");

    let _ = admin::admin_list_namespaces_impl(Some(&a)).await;
    let _ = admin::admin_list_namespaces_impl(Some(&b)).await;
    let _ = admin::admin_list_namespaces_impl(Some(&a)).await;

    let rs = server.received_requests().await.expect("recording on");
    let cs = calls(&rs);
    assert_eq!(cs.len(), 3, "{:?}", describe(&rs));
    assert!(
        cookie(cs[2]).contains("two1"),
        "control: the first user's second call rides on its session: {:?}",
        describe(&rs)
    );
    assert!(
        cookie(cs[1]).is_empty(),
        "the second user must not be sent the first user's session: {:?}",
        describe(&rs)
    );
}

#[tokio::test]
async fn the_logout_at_exit_ends_the_session_with_its_cookie() {
    let _g = SERIAL.lock().await;
    let server = MockServer::start().await;
    mount_iris(&server, "logout1").await;
    let iris = conn(&server, "user-logout");
    let _ = admin::admin_list_namespaces_impl(Some(&iris)).await;

    // What `main` does once the command has returned.
    tokio::task::spawn_blocking(|| csp_session::logout_blocking(std::time::Duration::from_secs(5)))
        .await
        .unwrap();

    let rs = server.received_requests().await.expect("recording on");
    let mine: Vec<&Request> = rs
        .iter()
        .filter(|r| is_logout(r) && cookie(r).contains("logout1"))
        .collect();
    assert_eq!(
        mine.len(),
        1,
        "the session must be logged out once, with its own cookie (a logout without it ends \
         nothing): {:?}",
        describe(&rs)
    );
    assert_eq!(mine[0].url.path(), "/api/atelier/", "{:?}", describe(&rs));
    assert!(
        csp_session::store_for(&iris.base_url, &iris.username)
            .logout_urls()
            .is_empty(),
        "an ended session is not logged out twice"
    );
}

// ── live: count the sessions (CI's e2e job) ──────────────────────────────────────────────────

mod live {
    use serde_json::{json, Value};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

    fn require_iris() {
        assert!(
            !std::env::var("IRIS_HOST").unwrap_or_default().is_empty(),
            "IRIS_HOST is not set. This test is #[ignore]d precisely so it is skipped rather than \
             silently passing."
        );
    }

    fn iris_dev_bin() -> std::path::PathBuf {
        let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.pop();
        p.pop();
        p.push("target/debug/iris-interop-dev");
        assert!(
            p.exists(),
            "run `cargo build --workspace` first: {}",
            p.display()
        );
        p
    }

    struct Server {
        child: Child,
        stdin: Option<ChildStdin>,
        stdout: BufReader<ChildStdout>,
        id: u64,
    }

    impl Server {
        /// A server on the IRIS_* connection, with every tool, run from an empty workspace.
        fn start(workspace: &std::path::Path) -> Server {
            let mut child = Command::new(iris_dev_bin())
                .args(["mcp", "--workspace", workspace.to_str().unwrap()])
                .env("IRIS_TOOLSET", "baseline")
                .env_remove("IRIS_CONTAINER")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn the server");
            let stdin = child.stdin.take();
            let stdout = BufReader::new(child.stdout.take().unwrap());
            let mut s = Server {
                child,
                stdin,
                stdout,
                id: 0,
            };
            s.request(
                "initialize",
                json!({"protocolVersion": "2024-11-05",
                "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}),
            );
            s.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while !s.tool("check_config", json!({}))["connected"]
                .as_bool()
                .unwrap_or(false)
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the server never connected"
                );
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            s
        }

        fn send(&mut self, msg: Value) {
            let stdin = self.stdin.as_mut().unwrap();
            writeln!(stdin, "{msg}").unwrap();
            stdin.flush().unwrap();
        }

        fn request(&mut self, method: &str, params: Value) -> Value {
            self.id += 1;
            let id = self.id;
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
            loop {
                let mut line = String::new();
                assert!(
                    self.stdout.read_line(&mut line).unwrap() > 0,
                    "the server closed stdout"
                );
                let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                if v["id"] == json!(id) {
                    return v;
                }
            }
        }

        /// A tool's JSON payload.
        fn tool(&mut self, name: &str, args: Value) -> Value {
            let r = self.request("tools/call", json!({"name": name, "arguments": args}));
            let text = r["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("null")
                .to_string();
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        }

        /// The number of CSP sessions on the instance, counted through this server's own session.
        fn sessions(&mut self) -> i64 {
            let code = "new $namespace set $namespace=\"%SYS\" set n=0,s=\"\" \
                        for { set s=$order(^%cspSession(s)) quit:s=\"\"  set n=n+1 } write \"N=\",n";
            let out = self.tool("iris_execute", json!({"code": code}));
            let text = out["output"]
                .as_str()
                .unwrap_or_else(|| panic!("no output: {out}"));
            text.trim()
                .strip_prefix("N=")
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or_else(|| panic!("not a count: {text:?}"))
        }

        /// Close stdin, the way an MCP client stops its server, and wait for the exit.
        fn stop(mut self) {
            drop(self.stdin.take());
            let status = self.child.wait().unwrap();
            assert!(status.success(), "the server exited with {status}");
        }
    }

    /// `n` authenticated requests without a cookie, each through a client of its own: `n` new
    /// sessions, which [`end_sessions`] then ends.
    fn open_sessions(rt: &tokio::runtime::Runtime, n: usize) -> Vec<reqwest::Client> {
        let base = base_url();
        rt.block_on(async {
            let mut clients = Vec::new();
            for _ in 0..n {
                let c = reqwest::Client::builder()
                    .cookie_store(true)
                    .build()
                    .unwrap();
                c.get(format!("{base}/api/atelier/"))
                    .basic_auth(user(), Some(password()))
                    .send()
                    .await
                    .unwrap();
                clients.push(c);
            }
            clients
        })
    }

    fn end_sessions(rt: &tokio::runtime::Runtime, clients: Vec<reqwest::Client>) {
        let base = base_url();
        rt.block_on(async {
            for c in clients {
                let _ = c
                    .get(format!(
                        "{base}/api/atelier/?{}",
                        iris_agentic_dev_core::iris::csp_session::LOGOUT_QUERY
                    ))
                    .send()
                    .await;
            }
        });
    }

    fn base_url() -> String {
        let host = std::env::var("IRIS_HOST").unwrap();
        let port = std::env::var("IRIS_WEB_PORT").unwrap_or_else(|_| "52773".into());
        format!("http://{host}:{port}")
    }
    fn user() -> String {
        std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".into())
    }
    fn password() -> String {
        std::env::var("IRIS_PASSWORD").unwrap_or_else(|_| "SYS".into())
    }

    #[test]
    #[ignore = "requires live IRIS"]
    fn per_call_tools_hold_one_session_and_the_server_ends_its_sessions_on_exit() {
        require_iris();
        let ws = tempfile::tempdir().unwrap();
        let mut server = Server::start(ws.path());

        // Positive control: the counter sees new sessions. Without it, a count that never moved
        // would pass the assertions below.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let base = server.sessions();
        let extra = open_sessions(&rt, 3);
        let with_extra = server.sessions();
        end_sessions(&rt, extra);
        assert_eq!(
            with_extra - base,
            3,
            "the counter must see three new sessions"
        );

        let before = server.sessions();
        for _ in 0..5 {
            server.tool("iris_admin", json!({"action": "list_namespaces"}));
            server.tool("iris_interop_query", json!({"what": "queues"}));
        }
        let during = server.sessions();
        assert!(
            during - before <= 1,
            "ten per-call tool calls opened {} sessions; one identity holds one (#438)",
            during - before
        );
        server.stop();

        // Counted from a second server, whose own session replaces the first one's.
        let mut counter = Server::start(ws.path());
        let after = counter.sessions();
        counter.stop();
        assert!(
            after <= before,
            "the first server left sessions open after it exited: {before} before its calls, \
             {after} after its exit (#438)"
        );
    }
}

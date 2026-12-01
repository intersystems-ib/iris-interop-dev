//! A client that is done with IRIS ends its CSP session instead of leaving it to time out.
//!
//! With a licence that counts users, every open CSP session is a connection on the user's unit:
//! up to `$SYSTEM.License.MaxConnections()` (25) share it, and from the 26th the user takes one
//! unit per connection. `/api/atelier` sessions time out after 3600 s by default. `hook post-edit`
//! is a process per edit and left its session open, and so did the startup probe; measured on an
//! IRIS 2027.1 container with a 64-user key, each edit left three sessions, and about an hour of
//! edits took all 64 units. #43 made a long-lived client reuse ONE session; these are the clients
//! that do not live long enough to reuse it.
//!
//! What has to be true is about REQUESTS: the last one a short-lived client sends is
//! `IRISLogout=end`, and it carries the cookie of the session the earlier requests opened. A
//! logout without that cookie ends nothing, which is why each test asserts the cookie and not just
//! the URL.

use iris_agentic_dev_core::hook::{upload_compile_and_end_session, HookVerdict};
use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use wiremock::matchers::{method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const DOC: &str = "OM.API.Customer.cls";
const SRC: &str = "Class OM.API.Customer Extends %Persistent\n{\n}\n";
const SESSION: &str = "CSPSESSIONID-SP-52773-UP-api-atelier-=abc123";

fn conn(server: &MockServer) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

fn ok_envelope() -> serde_json::Value {
    serde_json::json!({"status": {"errors": []}, "console": [], "result": {}})
}

/// A 200 that opens a session, the way IRIS does on the first authenticated request.
fn opens_session(body: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header(
            "Set-Cookie",
            format!("{SESSION}; path=/api/atelier/; httpOnly;"),
        )
        .set_body_json(body)
}

/// IRIS's reply to a logout: 401, no body.
async fn mount_logout(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/atelier/"))
        .and(query_param("IRISLogout", "end"))
        .respond_with(ResponseTemplate::new(401))
        .mount(server)
        .await;
}

fn is_logout(r: &Request) -> bool {
    r.url.path() == "/api/atelier/"
        && r.url
            .query_pairs()
            .any(|(k, v)| k == "IRISLogout" && v == "end")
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

/// The logout is the LAST request, and it names the session the others opened.
fn assert_ends_its_session(rs: &[Request]) {
    let seen = describe(rs);
    let last = rs.last().unwrap_or_else(|| panic!("no request at all"));
    assert!(
        is_logout(last),
        "the last request must end the session (IRISLogout=end); requests: {seen:?}"
    );
    assert!(
        cookie(last).contains("abc123"),
        "the logout must carry the session's cookie, or it ends nothing; requests: {seen:?}"
    );
    assert_eq!(
        rs.iter().filter(|r| is_logout(r)).count(),
        1,
        "exactly one logout; requests: {seen:?}"
    );
}

#[tokio::test]
async fn the_hook_ends_its_session_after_a_clean_compile() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/.*"))
        .respond_with(opens_session(ok_envelope()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/atelier/v1/USER/action/compile"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope()))
        .mount(&server)
        .await;
    mount_logout(&server).await;

    let client = IrisConnection::http_client().expect("client");
    let v = upload_compile_and_end_session(&conn(&server), &client, DOC, SRC, "cuk").await;

    // The logout's 401 is IRIS's normal reply, and must not leak into the verdict.
    assert_eq!(v, HookVerdict::Compiled { doc: DOC.into() });
    let rs = server.received_requests().await.expect("recording on");
    assert_ends_its_session(&rs);
    assert!(
        rs.iter()
            .any(|r| r.url.path().ends_with("/action/compile") && cookie(r).contains("abc123")),
        "the compile must ride on the upload's session, not open a second one: {:?}",
        describe(&rs)
    );
}

/// Every verdict, not just the clean one: a refused upload returns early inside
/// `upload_and_compile`, and its session is open all the same.
#[tokio::test]
async fn the_hook_ends_its_session_when_the_upload_is_refused() {
    let server = MockServer::start().await;
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/.*"))
        .respond_with(opens_session(serde_json::json!({
            "status": {"errors": [{"error": "document is locked"}]},
            "console": [],
            "result": {}
        })))
        .mount(&server)
        .await;
    mount_logout(&server).await;

    let client = IrisConnection::http_client().expect("client");
    let v = upload_compile_and_end_session(&conn(&server), &client, DOC, SRC, "cuk").await;

    assert!(
        matches!(v, HookVerdict::CouldNotTell { .. }),
        "a refused upload is not a verdict about the file, got {v:?}"
    );
    let rs = server.received_requests().await.expect("recording on");
    assert_ends_its_session(&rs);
}

/// The startup probe asks two questions (the Atelier root, then SystemMode) on one session, and
/// ends it: the client it used is dropped when the probe returns.
#[tokio::test]
async fn the_probe_shares_one_session_and_ends_it() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/atelier/"))
        .and(|r: &Request| !is_logout(r))
        .respond_with(opens_session(serde_json::json!({
            "status": {"errors": []},
            "console": [],
            "result": {"content": {"version": "IRIS for UNIX 2027.1", "api": 8}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/atelier/v8/%25SYS/action/query$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "console": [],
            "result": {"content": [{"Value": "DEVELOPMENT"}]}
        })))
        .mount(&server)
        .await;
    mount_logout(&server).await;

    let mut c = conn(&server);
    c.probe().await;

    let rs = server.received_requests().await.expect("recording on");
    let seen = describe(&rs);
    assert_eq!(
        c.version.as_deref(),
        Some("IRIS for UNIX 2027.1"),
        "the probe must still read the root: {seen:?}"
    );
    let query = rs
        .iter()
        .find(|r| r.url.path().ends_with("/action/query"))
        .unwrap_or_else(|| panic!("the SystemMode question was never asked: {seen:?}"));
    assert!(
        cookie(query).contains("abc123"),
        "the probe's second request must reuse the session the first opened: {seen:?}"
    );
    assert_ends_its_session(&rs);
}

// ── the server's own calls ride on its session ───────────────────────────────────────────────
//
// The MCP server is long-lived and keeps ONE session on its shared client (#43). Two handlers
// built a client of their own to get a different timeout, and a fresh client has no cookie: each
// search, and each batch get, opened sessions that stayed until they timed out. The timeout is
// now set per request on the shared client, so these requests must carry its session cookie.

/// The shared client, with the session already open, as it is after the server's first call.
async fn client_with_session(server: &MockServer) -> reqwest::Client {
    Mock::given(method("GET"))
        .and(path("/session-opener/"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Set-Cookie", format!("{SESSION}; path=/; httpOnly;")),
        )
        .mount(server)
        .await;
    let client = IrisConnection::http_client().expect("client");
    client
        .get(format!("{}/session-opener/", server.uri()))
        .send()
        .await
        .expect("the mock answers");
    client
}

#[tokio::test]
async fn a_search_rides_on_the_servers_session() {
    use iris_agentic_dev_core::tools::log_store::LogStore;
    use iris_agentic_dev_core::tools::search::{handle_iris_search, SearchParams};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"/action/search$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [], "result": []
        })))
        .mount(&server)
        .await;
    let client = client_with_session(&server).await;
    let params: SearchParams = serde_json::from_value(serde_json::json!({
        "query": "Patient", "documents": ["*.cls"], "namespace": "USER"
    }))
    .expect("params");
    let store = std::sync::Arc::new(std::sync::Mutex::new(LogStore::new(50, 600)));
    handle_iris_search(&conn(&server), &client, params, store)
        .await
        .expect("the handler answers");

    let rs = server.received_requests().await.expect("recording on");
    let searches: Vec<&Request> = rs
        .iter()
        .filter(|r| r.url.path().ends_with("/action/search"))
        .collect();
    assert!(
        !searches.is_empty(),
        "no search was sent: {:?}",
        describe(&rs)
    );
    assert!(
        searches.iter().all(|r| cookie(r).contains("abc123")),
        "every search request must carry the server's session cookie: {:?}",
        describe(&rs)
    );
}

#[tokio::test]
async fn a_batch_get_rides_on_the_servers_session() {
    use iris_agentic_dev_core::elicitation::{CheckoutCache, ElicitationStore};
    use iris_agentic_dev_core::tools::doc::{handle_iris_doc, IrisDocParams};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"/doc/[^/]+$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": "A.cls", "content": ["Class A {}"]}
        })))
        .mount(&server)
        .await;
    let client = client_with_session(&server).await;
    let p: IrisDocParams = serde_json::from_value(serde_json::json!({
        "mode": "get", "names": ["A.cls", "B.cls"], "namespace": "USER"
    }))
    .expect("params");
    handle_iris_doc(
        &conn(&server),
        &client,
        p,
        &ElicitationStore::new(),
        &CheckoutCache::new(),
    )
    .await
    .expect("the handler answers");

    let rs = server.received_requests().await.expect("recording on");
    let gets: Vec<&Request> = rs
        .iter()
        .filter(|r| r.url.path().contains("/doc/"))
        .collect();
    assert_eq!(gets.len(), 2, "one get per name: {:?}", describe(&rs));
    assert!(
        gets.iter().all(|r| cookie(r).contains("abc123")),
        "every batch get must carry the server's session cookie: {:?}",
        describe(&rs)
    );
}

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
//! What has to be true is about REQUESTS: the last one a short-lived client sends is the logout
//! (`IRISLogout=end&CacheLogout=end`: Caché ignores the first, iris-legacy-kit#14), and it carries
//! the cookie of the session the earlier requests opened. A logout without that cookie ends
//! nothing, which is why each test asserts the cookie and not just the URL.
//!
//! The startup probe is not short-lived: its session becomes the server's (iris-legacy-kit#14), so
//! it hands the session over instead of ending it, unless the server already holds one.

use iris_agentic_dev_core::hook::{upload_compile_and_end_session, HookVerdict};
use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::iris::csp_session;
use reqwest::cookie::CookieStore;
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
    // `result.status: ""` is how a PUT says the document was stored; the hook reads it (#417).
    serde_json::json!({"status": {"errors": []}, "console": [], "result": {"status": ""}})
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

/// Caché ends a session only on `CacheLogout=end` (iris-legacy-kit#14).
fn ends_it_on_cache_too(r: &Request) -> bool {
    r.url
        .query_pairs()
        .any(|(k, v)| k == "CacheLogout" && v == "end")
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
        ends_it_on_cache_too(last),
        "the logout must end the session on Caché too (CacheLogout=end); requests: {seen:?}"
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

/// IRIS's answers to the probe's two questions (the Atelier root, then SystemMode); the root opens
/// the session `abc123`.
async fn mount_probe_answers(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/atelier/"))
        .and(|r: &Request| !is_logout(r))
        .respond_with(opens_session(serde_json::json!({
            "status": {"errors": []},
            "console": [],
            "result": {"content": {"version": "IRIS for UNIX 2027.1", "api": 8}}
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"^/api/atelier/v8/%25SYS/action/query$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "console": [],
            "result": {"content": [{"Value": "DEVELOPMENT"}]}
        })))
        .mount(server)
        .await;
    mount_logout(server).await;
}

/// wiremock reuses ports across tests, and the stores are process-wide: start from no session on
/// this server, cookie or record, in the shared store and in this identity's. Other tests open
/// theirs at `/` as well as at `/api/atelier/`.
fn no_session_recorded(server: &MockServer) {
    let root = format!("{}/api/atelier/", server.uri());
    let url = reqwest::Url::parse(&root).unwrap();
    let name = SESSION.split('=').next().unwrap();
    for store in [
        csp_session::shared_store(),
        csp_session::store_for(&server.uri(), "_SYSTEM"),
    ] {
        for path in ["/", "/api/atelier/"] {
            let gone =
                reqwest::header::HeaderValue::from_str(&format!("{name}=; path={path}; Max-Age=0"))
                    .unwrap();
            store.set_cookies(&mut std::iter::once(&gone), &url);
        }
    }
    csp_session::forget_everywhere(&root);
}

/// iris-legacy-kit#14: the probe asks its two questions on one session and hands it to the server,
/// which rides on it and ends it once, at exit. The probe used to end it and the server's first
/// call opened another: two sessions per server start, and on Caché, which ignored the logout,
/// both stayed for the web application's timeout.
#[tokio::test]
async fn the_probe_hands_its_session_to_the_server() {
    let server = MockServer::start().await;
    mount_probe_answers(&server).await;
    Mock::given(method("GET"))
        .and(path("/api/atelier/v8/USER/docnames/CLS"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_envelope()))
        .mount(&server)
        .await;
    no_session_recorded(&server);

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
    assert!(
        !rs.iter().any(is_logout),
        "the probe must not end the session the server goes on with: {seen:?}"
    );

    // The server's client (the shared store) rides on the probe's session.
    let client = IrisConnection::http_client().expect("client");
    client
        .get(format!("{}/api/atelier/v8/USER/docnames/CLS", server.uri()))
        .basic_auth("_SYSTEM", Some("SYS"))
        .send()
        .await
        .expect("the call");
    let rs = server.received_requests().await.expect("recording on");
    let call = rs.last().expect("the call was recorded");
    assert!(
        cookie(call).contains("abc123"),
        "the server's first call must ride on the probe's session, not open a second: {:?}",
        describe(&rs)
    );
    // ...and so do the interop and admin handlers (this identity's store).
    let root = format!("{}/api/atelier/", server.uri());
    let identity = csp_session::store_for(&c.base_url, &c.username);
    let sent = identity
        .cookies(&reqwest::Url::parse(&root).unwrap())
        .map(|h| h.to_str().unwrap_or_default().to_string())
        .unwrap_or_default();
    assert!(sent.contains("abc123"), "identity store sends {sent:?}");

    // At exit the session is ended once, though two stores hold it.
    tokio::task::spawn_blocking(|| csp_session::logout_blocking(std::time::Duration::from_secs(5)))
        .await
        .unwrap();
    let rs = server.received_requests().await.expect("recording on");
    let logouts: Vec<&Request> = rs
        .iter()
        .filter(|r| is_logout(r) && cookie(r).contains("abc123"))
        .collect();
    assert_eq!(
        logouts.len(),
        1,
        "one logout for the one session: {:?}",
        describe(&rs)
    );
    assert!(ends_it_on_cache_too(logouts[0]), "{:?}", describe(&rs));
    assert!(
        !identity.has_session_for(&root) && !csp_session::shared_store().has_session_for(&root),
        "both stores forget the session once it is ended"
    );
    no_session_recorded(&server);
}

/// A re-probe (after a config reload) finds the server holding a session already: it keeps that
/// one and ends its own, so the reload adds no session.
#[tokio::test]
async fn a_re_probe_ends_its_own_session_and_keeps_the_servers() {
    let server = MockServer::start().await;
    mount_probe_answers(&server).await;
    no_session_recorded(&server);
    let root = format!("{}/api/atelier/", server.uri());
    let root_url = reqwest::Url::parse(&root).unwrap();
    let c0 = conn(&server);
    let held = reqwest::header::HeaderValue::from_static(
        "CSPSESSIONID-SP-52773-UP-api-atelier-=held1; path=/api/atelier/; httpOnly;",
    );
    for store in [
        csp_session::shared_store(),
        csp_session::store_for(&c0.base_url, &c0.username),
    ] {
        store.set_cookies(&mut std::iter::once(&held), &root_url);
    }

    let mut c = conn(&server);
    c.probe().await;

    let rs = server.received_requests().await.expect("recording on");
    let seen = describe(&rs);
    let logouts: Vec<&Request> = rs.iter().filter(|r| is_logout(r)).collect();
    assert_eq!(logouts.len(), 1, "the probe ends its own session: {seen:?}");
    assert!(
        cookie(logouts[0]).contains("abc123") && !cookie(logouts[0]).contains("held1"),
        "with the probe's cookie, not the server's: {seen:?}"
    );
    assert!(ends_it_on_cache_too(logouts[0]), "{seen:?}");
    for store in [
        csp_session::shared_store(),
        csp_session::store_for(&c.base_url, &c.username),
    ] {
        assert!(
            store.has_session_for(&root),
            "the server's session is still recorded"
        );
        let sent = store
            .cookies(&root_url)
            .map(|h| h.to_str().unwrap_or_default().to_string())
            .unwrap_or_default();
        assert!(
            sent.contains("held1") && !sent.contains("abc123"),
            "the server goes on with its own session: {sent:?}"
        );
    }
    no_session_recorded(&server);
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

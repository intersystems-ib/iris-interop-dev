//! #582: when nothing configured a password, discovery connects as `_SYSTEM`/`SYS` and nothing said
//! so. A connection that worked only because the instance still had the default looked configured,
//! and a 401 on it read as "the configured password is wrong" when there was none.
//!
//! The steps of `discover_iris` that read `IRIS_PASSWORD` fall back to `SYS`; the connection now
//! carries `password_defaulted`, and `check_config` reports it with a `credentials_warning`.

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::iris::discovery::{
    discover_iris, password_was_defaulted, IrisDiscovery,
};
use iris_agentic_dev_core::tools::password_default_warning;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// An Atelier root that rejects every request, recording what was sent.
async fn rejecting_root() -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .respond_with(wiremock::ResponseTemplate::new(401))
        .mount(&server)
        .await;
    server
}

/// Discover through the `IRIS_HOST` step against `server`, with or without `IRIS_PASSWORD`.
async fn discover_env_step(
    server: &wiremock::MockServer,
    password: Option<&str>,
) -> IrisConnection {
    let _env = crate::process_env::env_snapshot();
    for v in [
        "IRIS_CONTAINER",
        "IRIS_USERNAME",
        "IRIS_WEB_PREFIX",
        "IRIS_SCHEME",
    ] {
        crate::process_env::remove_env(v);
    }
    crate::process_env::set_env("IRIS_HOST", server.address().ip().to_string());
    crate::process_env::set_env("IRIS_WEB_PORT", server.address().port().to_string());
    match password {
        Some(p) => crate::process_env::set_env("IRIS_PASSWORD", p),
        None => crate::process_env::remove_env("IRIS_PASSWORD"),
    }
    match discover_iris(None).await {
        IrisDiscovery::Found(c) => c,
        other => panic!("an IRIS_HOST target must be Found, not {other:?}"),
    }
}

#[tokio::test]
async fn the_env_step_marks_a_defaulted_password_and_only_then() {
    let _guard = ENV_LOCK.lock().await;
    let server = rejecting_root().await;

    let conn = discover_env_step(&server, None).await;
    assert!(
        matches!(conn.source, DiscoverySource::EnvVar),
        "{:?}",
        conn.source
    );
    assert_eq!(conn.password, "SYS", "the fallback this flag reports");
    assert!(
        conn.password_defaulted,
        "no IRIS_PASSWORD, so SYS was invented"
    );
    // The request really carried the default: _SYSTEM:SYS.
    let sent = server.received_requests().await.unwrap_or_default();
    assert!(
        sent.iter().any(
            |r| r.headers.get("authorization").and_then(|h| h.to_str().ok())
                == Some("Basic X1NZU1RFTTpTWVM=")
        ),
        "expected a request authenticated as _SYSTEM:SYS among {} received",
        sent.len()
    );
    assert_eq!(conn.probe_status, Some(401));
    let w = password_default_warning(conn.password_defaulted, conn.probe_status)
        .expect("a defaulted password carries a warning");
    assert!(w.contains("rejected"), "{w}");

    // CONTROL: the same step, the same server, with the password given.
    let conn = discover_env_step(&server, Some("secret")).await;
    assert!(!conn.password_defaulted, "IRIS_PASSWORD was set");
    assert_eq!(password_default_warning(false, conn.probe_status), None);
}

#[tokio::test]
async fn an_explicit_connection_is_never_marked() {
    let _guard = ENV_LOCK.lock().await;
    let _env = crate::process_env::env_snapshot();
    crate::process_env::remove_env("IRIS_PASSWORD");
    let explicit = IrisConnection::new(
        "http://127.0.0.1:9",
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    match discover_iris(Some(explicit)).await {
        IrisDiscovery::Found(c) => assert!(!c.password_defaulted),
        other => panic!("explicit must be Found, not {other:?}"),
    }
}

/// The rule per source. VS Code and `--host` refuse a missing password, so they never default.
#[test]
fn the_rule_covers_every_discovery_source() {
    let scan = DiscoverySource::LocalhostScan { port: 52773 };
    let docker = DiscoverySource::Docker {
        container_name: "c".into(),
    };
    for s in [&DiscoverySource::EnvVar, &scan, &docker] {
        assert!(password_was_defaulted(s, false), "{s:?}");
        assert!(!password_was_defaulted(s, true), "{s:?}");
    }
    for s in [
        &DiscoverySource::VsCodeSettings,
        &DiscoverySource::ExplicitFlag,
    ] {
        assert!(!password_was_defaulted(s, false), "{s:?}");
    }
}

/// An accepted default is still worth saying, in different words from a rejected one.
#[test]
fn the_warning_distinguishes_accepted_from_rejected() {
    let ok = password_default_warning(true, Some(200)).unwrap();
    let rejected = password_default_warning(true, Some(401)).unwrap();
    assert!(
        ok.contains("only works where the instance still has it"),
        "{ok}"
    );
    assert!(rejected.contains("rejected"), "{rejected}");
    assert_ne!(ok, rejected);
    assert_eq!(password_default_warning(false, Some(401)), None);
}

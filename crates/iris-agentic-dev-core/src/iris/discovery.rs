//! IRIS instance discovery cascade.
//!
//! Order of priority (highest to lowest):
//! 1. Explicit IrisConnection passed directly
//! 2. Env vars (IRIS_HOST + IRIS_WEB_PORT)
//! 3. IRIS_CONTAINER — named Docker container, web port resolved via bollard
//! 4. VS Code settings.json — `objectscript.conn`, resolving named servers through
//!    `intersystems.servers` (see `vscode_config.rs`)
//! 5. Localhost port scan (100ms timeout, parallel), env-var credentials
//! 6. Docker container scan via bollard
//!
//! Each step fails silently and falls through to the next.
//!
//! Steps 3 and 4 are both EXPLICIT configuration and both sit ahead of the blind scans
//! deliberately: they say which instance the user means, and a scan cannot tell one IRIS
//! on 52773 from another. #187 moved step 4 up from last, where it could not run on any
//! machine that had IRIS answering locally.
//!
//! Step 4 reads all THREE VS Code scopes and merges them, narrower winning, as VS Code
//! itself resolves a setting:
//!   user      `dirs::config_dir()/{Code, Code - Insiders, VSCodium}/User/settings.json`
//!   workspace the nearest `*.code-workspace` at or above the cwd (its `settings` block)
//!   folder    `./.vscode/settings.json`
//!
//! #187: merging is the whole point, not an optimisation. The real shape is SPLIT — a
//! multi-root workspace defines `intersystems.servers` once in the `.code-workspace`, and
//! each folder's `.vscode/settings.json` only references it by name. Every file alone
//! resolves to NotConfigured, so a reader that checks paths one at a time finds nothing no
//! matter how many paths it checks.
//!
//! OPERATOR SCOPE OVERRIDES EDITOR SCOPE. `$IRIS_PASSWORD` supplies a password VS Code does
//! not carry; `$IRIS_NAMESPACE` overrides the `ns` it does. The second is a guardrail, not a
//! convenience: a workshop pins `IRIS_NAMESPACE=DONOTUSE` to a read-only namespace so a write
//! that forgets to name its namespace fails AT ONCE rather than landing somewhere real.
//! Taking `ns` from the editor would hand back a namespace that WORKS and delete that
//! guardrail silently — measured at 95% of namespace-omitted calls failing loudly today,
//! which is the intended behaviour.
//!
//! REMAINING LIMIT, still #187: no OS-keychain reader, and unlikely to gain one — VS Code
//! keeps secrets in an encrypted store, not as per-server items an outside process can read.
//! `$IRIS_PASSWORD` is the supported way in; an absent password is reported by name rather
//! than replaced with `SYS`.

use crate::iris::connection::{DiscoverySource, IrisConnection};
use crate::iris::vscode_config::VsCodeResolution;
use std::time::Duration;

/// The ports we scan on localhost for IRIS web servers.
/// Includes 52773 (IRIS private web server), 80/8080/8443/443 (ISC Web Gateway container),
/// and legacy ports 41773/51773.
/// The blind localhost scan's population. `pub` so a test asserting "nothing was found" can
/// measure the SAME ports rather than a copied list: the copy in `ci.yml`'s comment already says
/// four ports, and `discover_iris_returns_none_when_nothing_found` passed for a year while a real
/// IRIS answered on one of them.
pub const IRIS_WEB_PORTS: &[u16] = &[52773, 80, 8080, 41773, 51773, 8443, 443];

// ── Discovery result types ────────────────────────────────────────────────────

/// Why a named-container probe failed.
#[derive(Debug)]
pub enum FailureMode {
    /// Port 52773 is not mapped to a host port.
    PortNotMapped,
    /// Container + port found; HTTP probe got no response (refused, timeout, empty).
    AtelierNotResponding { port: u16 },
    /// Container + port found; HTTP probe returned a non-200, non-401 status.
    AtelierHttpError { port: u16, status: u16 },
    /// Container + port found; HTTP probe returned 401 (message already emitted).
    AtelierAuth401 { port: u16 },
}

/// Return type of `discover_via_docker_named()`.
#[derive(Debug)]
pub enum DiscoveryResult {
    /// Probe succeeded — connection ready.
    Connected(IrisConnection),
    /// No container matched the name — cascade may continue.
    NotFound,
    /// Container found but probe failed — caller must stop cascade.
    FoundUnhealthy(FailureMode),
}

/// Return type of `discover_iris()`. Replaces `Result<Option<IrisConnection>>`.
#[derive(Debug)]
pub enum IrisDiscovery {
    /// Connection established.
    Found(IrisConnection),
    /// No IRIS found anywhere in the cascade.
    NotFound,
    /// A specific actionable message was already emitted — callers must not add noise.
    Explained,
}

/// The Atelier root fingerprint: does this descriptor belong to IRIS, and which api shape does it
/// speak?
///
/// #288: this decision existed twice, once in [`probe_atelier_with_client`] and once in
/// [`probe_atelier_for_container`], in byte-identical copies that could diverge silently. Measured
/// before the extraction: replacing the filter with `.filter(|_v| true)` in the first copy failed a
/// test, and the IDENTICAL change to the second changed nothing — the Docker path could stop
/// fingerprinting altogether with the suite green.
///
/// Only the part that is genuinely common lives here. What each caller does with `None` differs and
/// stays at the call site: the localhost probe returns `None`, the container probe reports
/// `FoundUnhealthy(AtelierNotResponding)`. So do the base_url, the `DiscoverySource` and the
/// superserver port.
///
/// The version must NAME IRIS. That is what makes this a fingerprint rather than a parse: any web
/// server can answer 200 on `/api/atelier/`, and adopting one that is not IRIS is how a probe claims
/// a connection it cannot use. `IrisConnection::probe` deliberately does NOT use this — see the note
/// there.
pub(crate) fn fingerprint_atelier_root(
    body: &serde_json::Value,
) -> Option<(String, crate::iris::connection::AtelierVersion)> {
    let content = &body["result"]["content"];
    let version = content["version"]
        .as_str()
        .filter(|v| v.to_uppercase().contains("IRIS"))
        .map(|v| v.to_string())?;
    Some((
        version,
        crate::iris::connection::AtelierVersion::from_api_level(content["api"].as_u64()),
    ))
}

/// Inner probe using a pre-built HTTP client. Avoids creating a new client per probe (Bug 24).
async fn probe_atelier_with_client(
    client: &reqwest::Client,
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    namespace: &str,
) -> Option<IrisConnection> {
    let base_url = format!("http://{}:{}", host, port);
    let resp = client
        .get(format!("{}/api/atelier/", base_url))
        .basic_auth(username, Some(password))
        .send()
        .await
        .ok()?;

    if resp.status().as_u16() == 401 {
        // #21: iris-community containers started without IRIS_PASSWORD have OS auth only.
        // Basic auth is rejected. Only suggest Docker restart if a container is configured.
        if std::env::var("IRIS_CONTAINER").is_ok() {
            tracing::warn!(
                "IRIS at {}:{} returned 401 — container may need IRIS_PASSWORD. \
                 Restart with: docker run -e IRIS_PASSWORD=SYS ...",
                host,
                port
            );
        } else {
            tracing::warn!(
                "IRIS at {}:{} returned 401 — check credentials. \
                 Verify IRIS_USERNAME/IRIS_PASSWORD or set username/password in .iris-agentic-dev.toml.",
                host,
                port
            );
        }
        return None;
    }
    if !resp.status().is_success() {
        return None;
    }

    let body: serde_json::Value = resp.json().await.ok()?;
    let (version, atelier_version) = fingerprint_atelier_root(&body)?;

    let mut conn = IrisConnection::new(
        base_url,
        namespace,
        username,
        password,
        DiscoverySource::LocalhostScan { port },
    );
    conn.version = Some(version);
    conn.atelier_version = atelier_version;
    Some(conn)
}

/// Probe a single host:port via Atelier REST. Returns Some(conn) if IRIS found.
pub async fn probe_atelier(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    namespace: &str,
    timeout_ms: u64,
) -> Option<IrisConnection> {
    // Bug 24: for the public API we still create a client here, but internal callers
    // (localhost scan, docker probe) reuse a shared client via probe_atelier_with_client.
    let client = crate::iris::user_agent::iris_client_builder()
        .timeout(Duration::from_millis(timeout_ms))
        .danger_accept_invalid_certs(crate::iris::connection::tls_checks_off())
        // #438: an authenticated probe opens a CSP session. In the process's shared store it is
        // recorded, reused by the clients that share it, and ended at exit.
        .cookie_provider(crate::iris::csp_session::shared_store())
        .build()
        .ok()?;
    probe_atelier_with_client(&client, host, port, username, password, namespace).await
}

/// Full discovery cascade. Returns `IrisDiscovery` — infallible.
///
/// #582: a connection found by a step that reads `IRIS_PASSWORD` is marked
/// `password_defaulted` when that variable is unset, because each of those steps then used `SYS`.
/// An explicit connection is never marked (`--host` refuses a missing password), and neither is
/// one from VS Code settings, whose reader reports an absent password instead of replacing it.
pub async fn discover_iris(explicit: Option<IrisConnection>) -> IrisDiscovery {
    let was_explicit = explicit.is_some();
    let mut found = discover_iris_cascade(explicit).await;
    if let IrisDiscovery::Found(ref mut conn) = found {
        // The write gate decides from `system_mode`, and only `probe()` reads it. Three steps of
        // the cascade return a connection that `probe()` never saw: plain-http `IRIS_HOST` (the
        // commonest configuration), the localhost scan and the docker scan. Their mode stayed
        // `Unknown`, so a LIVE instance took writes into any namespace not NAMED like production
        // (measured: `iris_doc put` into USER on a LIVE instance). One rule here covers every
        // step, including any added later: nothing leaves discovery unprobed.
        if conn.probe_reached.is_none() {
            conn.probe().await;
        }
        conn.password_defaulted = !was_explicit
            && password_was_defaulted(&conn.source, std::env::var_os("IRIS_PASSWORD").is_some());
    }
    found
}

/// Whether a connection discovered from `source` carries the built-in `SYS` password, given
/// whether `IRIS_PASSWORD` was set. A pure function so the rule is testable without a cascade.
pub fn password_was_defaulted(source: &DiscoverySource, env_password_set: bool) -> bool {
    match source {
        DiscoverySource::EnvVar
        | DiscoverySource::Docker { .. }
        | DiscoverySource::LocalhostScan { .. } => !env_password_set,
        DiscoverySource::VsCodeSettings | DiscoverySource::ExplicitFlag => false,
    }
}

async fn discover_iris_cascade(explicit: Option<IrisConnection>) -> IrisDiscovery {
    // 1. Explicit wins immediately — but probe for version + Atelier API level first
    if let Some(mut conn) = explicit {
        conn.probe().await;
        return IrisDiscovery::Found(conn);
    }

    // 2. Env vars
    // #517: a blank IRIS_HOST is unset. A plugin manifest's `${IRIS_HOST}` expands to "" when the
    // variable is not defined, and taking that as a host skipped the rest of discovery and spent
    // the probe timeout on a host with no name.
    if let Some(host) = std::env::var("IRIS_HOST")
        .ok()
        .filter(|h| !h.trim().is_empty())
    {
        let port = std::env::var("IRIS_WEB_PORT")
            .ok()
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(52773);
        let username = std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".to_string());
        let password = std::env::var("IRIS_PASSWORD").unwrap_or_else(|_| "SYS".to_string());
        let namespace = std::env::var("IRIS_NAMESPACE").unwrap_or_else(|_| "USER".to_string());
        let scheme = std::env::var("IRIS_SCHEME")
            .ok()
            .map(|s| s.trim_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http".to_string());
        let prefix = std::env::var("IRIS_WEB_PREFIX")
            .ok()
            .map(|p| p.trim_matches('/').to_string())
            .filter(|p| !p.is_empty());

        // When scheme or prefix is set, build base_url directly — probe_atelier
        // hardcodes http:// and doesn't support prefixes.
        if scheme != "http" || prefix.is_some() {
            let base_url = match &prefix {
                Some(p) => format!("{}://{}:{}/{}", scheme, host, port, p),
                None => format!("{}://{}:{}", scheme, host, port),
            };
            let mut conn = IrisConnection::new(
                base_url,
                namespace,
                username,
                password,
                DiscoverySource::EnvVar,
            );
            conn.probe().await;
            return IrisDiscovery::Found(conn);
        }

        if let Some(mut conn) =
            probe_atelier(&host, port, &username, &password, &namespace, 5000).await
        {
            conn.source = DiscoverySource::EnvVar;
            return IrisDiscovery::Found(conn);
        }

        // #410: IRIS_HOST NAMES a target, so a failed probe is not a reason to go looking
        // elsewhere — it is a reason to report that the named instance is down.
        //
        // Falling through used to be unreachable and therefore harmless: clap merged IRIS_HOST
        // into `--host`, so an env-configured server was built as an explicit seed above and
        // step 2 never ran. Now that the workspace file outranks IRIS_*, step 2 IS the live path
        // for the normal installation, and falling through cost two measured behaviours — a
        // configured-but-down instance produced NO connection, so a tool call came back as a
        // JSON-RPC protocol error instead of the standard envelope (#57), and there was no
        // connection left to re-probe later (#110).
        //
        // The scheme/prefix branch above already returns a connection whose probe failed. This
        // makes the two halves of step 2 agree rather than differ by whether a prefix was set.
        let mut conn = IrisConnection::new(
            format!("{}://{}:{}", scheme, host, port),
            namespace,
            username,
            password,
            DiscoverySource::EnvVar,
        );
        conn.probe().await;
        return IrisDiscovery::Found(conn);
    }

    // 3. IRIS_CONTAINER: resolve the named container's web port via Docker.
    // workspace_config sets this when container = "..." in .iris-dev.toml.
    // Must run before the generic localhost scan or another container on port 52773 wins.
    if let Ok(container_name) = std::env::var("IRIS_CONTAINER") {
        if !container_name.is_empty() {
            match discover_via_docker_named(&container_name).await {
                DiscoveryResult::Connected(conn) => return IrisDiscovery::Found(conn),
                DiscoveryResult::NotFound => {
                    tracing::warn!(
                        "Container '{}' not found in Docker — is it running? ('docker ps' to check)",
                        container_name
                    );
                    // Container not found — cascade continues to localhost scan
                }
                DiscoveryResult::FoundUnhealthy(mode) => {
                    // Container was found but probe failed — emit specific message, stop cascade.
                    emit_unhealthy_message(&container_name, mode);
                    return IrisDiscovery::Explained;
                }
            }
        }
    }

    // 4. VS Code settings.json — EXPLICIT configuration, so it runs before the blind
    // scans for exactly the reason step 3 does: a settings.json naming a server states
    // WHICH instance the user means, and a port scan cannot tell one IRIS on 52773 from
    // another. #187: this used to be step 6, last, which made it unreachable on any
    // machine where IRIS answered on localhost or in Docker — the code was present,
    // tested, and never executed.
    if let Some(conn) = discover_via_vscode_settings().await {
        return IrisDiscovery::Found(conn);
    }

    // 5. Localhost scan (parallel, 100ms each). Uses env var credentials.
    let username = std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".to_string());
    let password = std::env::var("IRIS_PASSWORD").unwrap_or_else(|_| "SYS".to_string());
    let namespace = std::env::var("IRIS_NAMESPACE").unwrap_or_else(|_| "USER".to_string());

    let scan_client = match crate::iris::user_agent::iris_client_builder()
        .timeout(Duration::from_millis(100))
        .danger_accept_invalid_certs(crate::iris::connection::tls_checks_off())
        // #438: an authenticated probe opens a CSP session. In the process's shared store it is
        // recorded, reused by the clients that share it, and ended at exit.
        .cookie_provider(crate::iris::csp_session::shared_store())
        .build()
    {
        Ok(c) => std::sync::Arc::new(c),
        Err(_) => return IrisDiscovery::NotFound,
    };

    let scan_tasks: Vec<_> = IRIS_WEB_PORTS
        .iter()
        .map(|&port| {
            let client = scan_client.clone();
            let u = username.clone();
            let p = password.clone();
            let ns = namespace.clone();
            tokio::spawn(async move {
                probe_atelier_with_client(&client, "localhost", port, &u, &p, &ns).await
            })
        })
        .collect();

    for task in scan_tasks {
        if let Ok(Some(conn)) = task.await {
            return IrisDiscovery::Found(conn);
        }
    }

    // 6. Docker scan via bollard
    if let Some(conn) = discover_via_docker().await {
        return IrisDiscovery::Found(conn);
    }

    IrisDiscovery::NotFound
}

/// Emit a mode-specific, actionable warning for a found-but-unhealthy container.
fn emit_unhealthy_message(container_name: &str, mode: FailureMode) {
    match mode {
        FailureMode::PortNotMapped => {
            tracing::warn!(
                "Container '{}' found but port 52773 is not mapped to a host port. \
                 Restart with: docker run -p <host_port>:52773 ... \
                 Note: iris_execute and iris_test still work via docker exec.",
                container_name
            );
        }
        FailureMode::AtelierNotResponding { port } => {
            tracing::warn!(
                "Container '{}' found at localhost:{} but Atelier REST API is not responding. \
                 Enterprise IRIS images (iris:, irishealth:) do not include the private web server \
                 — use iris-community or irishealth-community for local dev, or connect via \
                 IRIS_HOST+IRIS_WEB_PORT to an external Web Gateway. \
                 Note: iris_execute and iris_test still work via docker exec.",
                container_name,
                port
            );
        }
        FailureMode::AtelierHttpError { port, status } => {
            tracing::warn!(
                "Container '{}' found at localhost:{} but Atelier REST returned HTTP {}. \
                 Check IRIS logs: docker logs {}",
                container_name,
                port,
                status,
                container_name
            );
        }
        FailureMode::AtelierAuth401 { port: _ } => {
            // 401 warn was already emitted by probe_atelier_for_container with container name.
            // No second message needed.
        }
    }
}

/// Score a container name against a workspace basename (spec-025 scoring rules).
/// Returns a higher score for closer name matches to the workspace.
pub fn score_container_name(container_name: &str, workspace_basename: &str) -> u32 {
    if workspace_basename.is_empty() {
        return 0;
    }
    let cn = container_name.to_lowercase().replace('-', "_");
    let wb = workspace_basename.to_lowercase().replace('-', "_");

    let base = if cn == wb {
        100
    } else if cn.starts_with(&wb) {
        80
    } else if cn.contains(&wb) {
        60
    } else {
        0
    };

    if base == 0 {
        return 0;
    }

    let suffix_bonus = if cn.ends_with("-iris") || cn.ends_with("_iris") {
        10
    } else {
        0
    } + if cn.ends_with("-test") || cn.ends_with("_test") {
        5
    } else {
        0
    };

    base + suffix_bonus
}

/// Resolve a specific named container to its web port and probe it.
/// Used when IRIS_CONTAINER env var is set (e.g. from .iris-dev.toml).
/// Resolve a specific named container to its web port and probe it.
/// Returns a structured `DiscoveryResult` — never emits log messages itself.
async fn discover_via_docker_named(target: &str) -> DiscoveryResult {
    use bollard::query_parameters::ListContainersOptionsBuilder;
    use bollard::Docker;

    let docker = match Docker::connect_with_defaults() {
        Ok(d) => d,
        Err(_) => return DiscoveryResult::NotFound, // daemon unreachable; caller emits message
    };
    let containers = match tokio::time::timeout(
        Duration::from_secs(3),
        docker.list_containers(Some(
            ListContainersOptionsBuilder::default().all(false).build(),
        )),
    )
    .await
    {
        Ok(Ok(c)) => c,
        _ => return DiscoveryResult::NotFound, // timeout or Docker error
    };

    let username = std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".to_string());
    let password = std::env::var("IRIS_PASSWORD").unwrap_or_else(|_| "SYS".to_string());
    let namespace = std::env::var("IRIS_NAMESPACE").unwrap_or_else(|_| "USER".to_string());

    for container in containers {
        let name = container
            .names
            .and_then(|n| n.into_iter().next())
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_string();

        if name != target {
            continue;
        }

        // Container found — now check port mapping.
        let mut port_web: Option<u16> = None;
        let mut port_ss: Option<u16> = None;
        for port in container.ports.unwrap_or_default() {
            if port.private_port == 52773 {
                port_web = port.public_port;
            }
            if port.private_port == 1972 {
                port_ss = port.public_port;
            }
        }

        let web_port = match port_web {
            Some(p) => p,
            None => return DiscoveryResult::FoundUnhealthy(FailureMode::PortNotMapped),
        };

        // Port is mapped — probe Atelier REST.
        return probe_atelier_for_container(
            &name, web_port, &username, &password, &namespace, port_ss,
        )
        .await;
    }

    // No container matched the name.
    DiscoveryResult::NotFound
}

/// Probe Atelier REST for a named container. Returns a structured `DiscoveryResult`.
/// Emits the 401 WARN here (with container name) so the generic warn is never needed.
async fn probe_atelier_for_container(
    container_name: &str,
    port: u16,
    username: &str,
    password: &str,
    namespace: &str,
    port_ss: Option<u16>,
) -> DiscoveryResult {
    let client = match crate::iris::user_agent::iris_client_builder()
        .timeout(Duration::from_millis(2000))
        .danger_accept_invalid_certs(crate::iris::connection::tls_checks_off())
        // #438: an authenticated probe opens a CSP session. In the process's shared store it is
        // recorded, reused by the clients that share it, and ended at exit.
        .cookie_provider(crate::iris::csp_session::shared_store())
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return DiscoveryResult::FoundUnhealthy(FailureMode::AtelierNotResponding { port })
        }
    };

    let url = format!("http://localhost:{}/api/atelier/", port);
    let resp = match client
        .get(&url)
        .basic_auth(username, Some(password))
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => {
            return DiscoveryResult::FoundUnhealthy(FailureMode::AtelierNotResponding { port })
        }
    };

    let status = resp.status().as_u16();

    if status == 401 {
        tracing::warn!(
            "IRIS at localhost:{} returned 401 — container '{}' may need IRIS_PASSWORD. \
             Restart with: docker run -e IRIS_PASSWORD=SYS ...",
            port,
            container_name
        );
        return DiscoveryResult::FoundUnhealthy(FailureMode::AtelierAuth401 { port });
    }

    if !resp.status().is_success() {
        return DiscoveryResult::FoundUnhealthy(FailureMode::AtelierHttpError { port, status });
    }

    let body: serde_json::Value = match resp.json().await {
        Ok(b) => b,
        Err(_) => {
            return DiscoveryResult::FoundUnhealthy(FailureMode::AtelierNotResponding { port })
        }
    };

    let (version, atelier_version) = match fingerprint_atelier_root(&body) {
        Some(pair) => pair,
        None => return DiscoveryResult::FoundUnhealthy(FailureMode::AtelierNotResponding { port }),
    };

    let base_url = format!("http://localhost:{}", port);
    let mut conn = IrisConnection::new(
        base_url,
        namespace,
        username,
        password,
        DiscoverySource::Docker {
            container_name: container_name.to_string(),
        },
    );
    conn.version = Some(version);
    conn.atelier_version = atelier_version;
    conn.port_superserver = port_ss;
    DiscoveryResult::Connected(conn)
}

async fn discover_via_docker() -> Option<IrisConnection> {
    use bollard::query_parameters::ListContainersOptionsBuilder;
    use bollard::Docker;

    let workspace_basename = std::env::current_dir()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default();

    let docker = Docker::connect_with_defaults().ok()?;
    let containers = tokio::time::timeout(
        Duration::from_secs(3),
        docker.list_containers(Some(
            ListContainersOptionsBuilder::default().all(false).build(),
        )),
    )
    .await
    .ok()?
    .ok()?;

    let mut candidates: Vec<(u32, String, u16, Option<u16>)> = Vec::new();

    for container in containers {
        let image = container.image.as_deref().unwrap_or("");
        // Match IRIS containers and ISC Web Gateway containers (webgateway image).
        // The webgateway container proxies Atelier REST from its port 80/443 to iris:52773.
        let is_iris = image.contains("intersystems") || image.contains("iris");
        let is_webgateway = image.contains("webgateway");
        if !is_iris && !is_webgateway {
            continue;
        }

        let container_name = container
            .names
            .clone()
            .and_then(|n| n.into_iter().next())
            .unwrap_or_default()
            .trim_start_matches('/')
            .to_string();

        let mut port_web: Option<u16> = None;
        let mut port_superserver: Option<u16> = None;

        if let Some(ports) = container.ports {
            for port in &ports {
                // IRIS private web server port
                if port.private_port == 52773 {
                    port_web = port.public_port;
                }
                // ISC Web Gateway container: exposes port 80 (HTTP) or 443 (HTTPS)
                if is_webgateway
                    && port_web.is_none()
                    && (port.private_port == 80 || port.private_port == 443)
                {
                    port_web = port.public_port;
                }
                if port.private_port == 1972 {
                    port_superserver = port.public_port;
                }
            }
        }

        if let Some(web_port) = port_web {
            let score = score_container_name(&container_name, &workspace_basename);
            candidates.push((score, container_name, web_port, port_superserver));
        }
    }

    candidates.sort_by_key(|b| std::cmp::Reverse(b.0));

    // Bug 12: use IRIS_USERNAME/IRIS_PASSWORD env vars instead of hardcoded credentials.
    let username = std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".to_string());
    let password = std::env::var("IRIS_PASSWORD").unwrap_or_else(|_| "SYS".to_string());

    // Bug 24: create a single shared HTTP client for all docker probes.
    let probe_client = match crate::iris::user_agent::iris_client_builder()
        .timeout(Duration::from_millis(500))
        .danger_accept_invalid_certs(crate::iris::connection::tls_checks_off())
        // #438: an authenticated probe opens a CSP session. In the process's shared store it is
        // recorded, reused by the clients that share it, and ended at exit.
        .cookie_provider(crate::iris::csp_session::shared_store())
        .build()
    {
        Ok(c) => c,
        Err(_) => return None,
    };

    for (_score, container_name, web_port, port_ss) in candidates {
        if let Some(mut conn) = probe_atelier_with_client(
            &probe_client,
            "localhost",
            web_port,
            &username,
            &password,
            "USER",
        )
        .await
        {
            conn.source = DiscoverySource::Docker { container_name };
            conn.port_superserver = port_ss;
            return Some(conn);
        }
    }
    None
}

/// VS Code USER-scope settings paths — where Server Manager actually writes
/// `intersystems.servers`.
///
/// `dirs::config_dir()` is the correct root on all three platforms:
/// macOS `~/Library/Application Support`, Linux `~/.config`, Windows `%APPDATA%`.
fn vscode_user_settings_paths() -> Vec<std::path::PathBuf> {
    let Some(base) = dirs::config_dir() else {
        return Vec::new();
    };
    ["Code", "Code - Insiders", "VSCodium"]
        .iter()
        .map(|app| base.join(app).join("User").join("settings.json"))
        .collect()
}

/// Nearest `*.code-workspace` at or above `start`, which is where a multi-root workspace
/// defines its servers. #187: the workshop keeps `intersystems.servers` here and references
/// it by name from each folder's `.vscode/settings.json`, so a reader that never walks up
/// finds a name it cannot resolve. `workspace_config` already walks up for
/// `.iris-agentic-dev.toml`; this is the same move.
fn find_code_workspace(start: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut dir = Some(start);
    for _ in 0..12 {
        let d = dir?;
        let mut hits: Vec<_> = std::fs::read_dir(d)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "code-workspace"))
            .collect();
        if !hits.is_empty() {
            hits.sort(); // deterministic when a folder holds more than one
            return hits.into_iter().next();
        }
        dir = d.parent();
    }
    None
}

/// Resolve a connection from VS Code settings, merging user scope with the workspace.
///
/// #187: the real-world shape is SPLIT across two files. Server Manager writes the server
/// definition into user-scope settings; the workspace `.vscode/settings.json` only names it
/// (`"server": "workshop-iris"`). Each file alone resolves to `NotConfigured`, so this reads
/// both and overlays the workspace on user scope before resolving once. Adding the user path
/// as another candidate in a loop would have found nothing — that is the trap this shape sets.
///
/// A configured-but-passwordless entry returns `None` like an unconfigured one, but emits a
/// warning naming the file and the server first.
async fn discover_via_vscode_settings() -> Option<IrisConnection> {
    fn load(path: &std::path::Path) -> Option<crate::iris::vscode_config::VsCodeSettings> {
        if !path.exists() {
            return None;
        }
        match crate::iris::vscode_config::parse_vscode_settings(path) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!("Could not parse {}: {}", path.display(), e);
                None
            }
        }
    }

    // User scope is the BASE: the first VS Code flavour that has a settings file wins.
    let mut user = crate::iris::vscode_config::VsCodeSettings::default();
    let mut user_path = None;
    for path in vscode_user_settings_paths() {
        if let Some(s) = load(&path) {
            user = s;
            user_path = Some(path);
            break;
        }
    }

    // Middle scope: the nearest .code-workspace at or above the cwd, where a multi-root
    // workspace defines its servers.
    let cwd = std::env::current_dir().ok();
    let ws_file = cwd.as_deref().and_then(find_code_workspace);
    let multi_root = ws_file
        .as_deref()
        .and_then(
            |p| match crate::iris::vscode_config::parse_code_workspace(p) {
                Ok(s) => Some(s),
                Err(e) => {
                    tracing::warn!("Could not parse {}: {}", p.display(), e);
                    None
                }
            },
        )
        .unwrap_or_default();

    // Narrowest scope: this folder's .vscode/settings.json.
    let folder_path = cwd.map(|d| d.join(".vscode/settings.json"));
    let folder = folder_path.as_deref().and_then(load).unwrap_or_default();

    let named_in = folder_path.filter(|p| p.exists()).or(ws_file).or(user_path);

    match folder.overlay_on(multi_root.overlay_on(user)).resolve() {
        VsCodeResolution::Resolved(conn) => Some(conn),
        VsCodeResolution::NotConfigured => None,
        VsCodeResolution::MissingPassword { server } => {
            let what = match server.as_deref() {
                Some(name) => format!("server '{name}'"),
                None => "a connection".to_string(),
            };
            tracing::warn!(
                "VS Code settings configure {} but no password is available for it{}. Server \
                 Manager keeps the password in the OS keychain, which this binary cannot read — \
                 set IRIS_PASSWORD to supply it. Continuing discovery without this entry. \
                 (issue #187)",
                what,
                named_in
                    .map(|p| format!(" ({})", p.display()))
                    .unwrap_or_default()
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ANTI-DRIFT GUARD for the test below.
    ///
    /// That test returns early when `IRIS_DISCOVERY_TEST_CONTAINER` is unset, and a test that
    /// returns early reports `... ok`. The variable was set in NO workflow, so the guard for the
    /// bollard 0.21 migration never executed while reporting as a pass — measured in CI run
    /// 35502654196, where the test's own "Skipping: …" line sits directly above its `ok`.
    ///
    /// `#[ignore]` would at least have printed "ignored", which reads as absence of coverage. `ok`
    /// reads as coverage. #240 fixed ignored tests that ran in no job; this is the same failure one
    /// level in, and nothing was watching for it — so this watches.
    ///
    /// It fails rather than skips when the workflow cannot be read: a guard that opts out when it
    /// cannot check is the defect it exists to catch.
    #[test]
    fn ci_sets_the_variable_the_docker_discovery_guard_needs() {
        let ci =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml");
        let text = std::fs::read_to_string(&ci).unwrap_or_else(|e| {
            panic!(
                "cannot read {} ({e}) — this guard must not pass by being unable to look",
                ci.display()
            )
        });
        // The control: the file really is the CI workflow, so a match below means something.
        assert!(
            text.contains("e2e-tests"),
            "{} does not look like the CI workflow",
            ci.display()
        );
        assert!(
            text.contains("IRIS_DISCOVERY_TEST_CONTAINER:"),
            "the e2e job no longer sets IRIS_DISCOVERY_TEST_CONTAINER, so \
             discover_via_docker_named_finds_running_container is back to returning early and \
             reporting `ok` without exercising the bollard path it guards"
        );
    }

    /// Live guard for the bollard 0.21 migration (issue #23): the parts bollard
    /// touches are list_containers + name match + port map. Any running container
    /// named by IRIS_DISCOVERY_TEST_CONTAINER must NOT come back NotFound —
    /// Connected or FoundUnhealthy both prove the Docker API path works.
    #[tokio::test]
    #[ignore = "requires a running docker daemon and IRIS_DISCOVERY_TEST_CONTAINER"]
    async fn discover_via_docker_named_finds_running_container() {
        let target = match std::env::var("IRIS_DISCOVERY_TEST_CONTAINER") {
            Ok(t) if !t.is_empty() => t,
            _ => {
                eprintln!("Skipping: IRIS_DISCOVERY_TEST_CONTAINER not set");
                return;
            }
        };
        match discover_via_docker_named(&target).await {
            DiscoveryResult::NotFound => {
                panic!("bollard did not find running container '{target}'")
            }
            other => eprintln!("container '{target}' found: {other:?}"),
        }
    }
}

/// #288: the fingerprint had two byte-identical copies and only one was covered — the mutation that
/// killed a test in one changed nothing in the other. Now there is one, and these are its tests.
#[cfg(test)]
mod fingerprint_atelier_root_tests {
    use super::fingerprint_atelier_root;
    use crate::iris::connection::AtelierVersion;

    fn root(version: serde_json::Value, api: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"result": {"content": {"version": version, "api": api}}})
    }

    #[test]
    fn a_descriptor_naming_iris_is_adopted_with_its_api_shape() {
        let (v, a) = fingerprint_atelier_root(&root("IRIS for UNIX 2026.1".into(), 8.into()))
            .expect("names IRIS");
        assert_eq!(v, "IRIS for UNIX 2026.1");
        assert_eq!(a, AtelierVersion::V8);
    }

    /// The match is on the UPPERCASED version, so case is not part of the fingerprint.
    #[test]
    fn the_fingerprint_is_case_insensitive() {
        for v in ["iris for unix", "Iris", "InterSystems IRIS"] {
            assert!(
                fingerprint_atelier_root(&root(v.into(), 8.into())).is_some(),
                "{v:?} names IRIS"
            );
        }
    }

    /// The reason this is a fingerprint and not a parse: any web server can answer 200 on
    /// /api/atelier/, and adopting one that is not IRIS claims a connection that cannot be used.
    #[test]
    fn a_descriptor_that_does_not_name_iris_is_refused() {
        assert!(
            fingerprint_atelier_root(&root("Cache for Windows 2018.1".into(), 2.into())).is_none()
        );
        assert!(fingerprint_atelier_root(&root("nginx/1.25".into(), 8.into())).is_none());
    }

    /// Absent, null, or not a string — none of these name IRIS, and each arrives from a real server
    /// that answered 200 with something else.
    #[test]
    fn a_missing_or_non_string_version_is_refused() {
        assert!(
            fingerprint_atelier_root(&serde_json::json!({"result": {"content": {"api": 8}}}))
                .is_none()
        );
        assert!(fingerprint_atelier_root(&root(serde_json::Value::Null, 8.into())).is_none());
        assert!(fingerprint_atelier_root(&root(2026.into(), 8.into())).is_none());
        assert!(fingerprint_atelier_root(&serde_json::json!({})).is_none());
    }

    /// The api level rides along, including the silent-server default.
    #[test]
    fn the_api_shape_comes_from_the_same_descriptor() {
        let cases = [
            (8u64, AtelierVersion::V8),
            (2, AtelierVersion::V2),
            (1, AtelierVersion::V1),
        ];
        for (api, want) in cases {
            let (_, a) = fingerprint_atelier_root(&root("IRIS".into(), api.into())).expect("IRIS");
            assert_eq!(a, want, "api {api}");
        }
        let (_, a) = fingerprint_atelier_root(
            &serde_json::json!({"result": {"content": {"version": "IRIS"}}}),
        )
        .expect("IRIS with no api level");
        assert_eq!(
            a,
            AtelierVersion::V1,
            "a silent server gets the oldest shape"
        );
    }
}

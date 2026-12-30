use anyhow::Result;
use clap::Args;
use iris_agentic_dev_core::{
    iris::discovery::{discover_iris, IrisDiscovery},
    skills::SkillRegistry,
    tools::{ConfigWatcher, IrisTools, Toolset, ToolsetChoice},
};
use rmcp::{transport::stdio, ServiceExt};
use tokio::sync::watch;

/// Start the iris-dev MCP server (stdio transport by default).
///
/// REQUIREMENTS
///   IRIS must have the Atelier REST API enabled. Three ways to achieve this:
///
///   1. Community images (include private web server):
///      iris-community, irishealth-community → port 52773
///
///   2. Enterprise images + ISC Web Gateway container (recommended for production):
///      Use containers.intersystems.com/intersystems/webgateway alongside
///      intersystems/iris. The webgateway container exposes port 80/443 and
///      proxies Atelier REST. Set IRIS_WEB_PORT=<webgateway-host-port>.
///      iris-dev auto-detects webgateway containers in the Docker scan.
///
///   3. Enterprise images standalone: no private web server — requires option 2 above.
///
/// WEBGATEWAY SETUP GOTCHAS (verified 2026-05-03)
///   Three non-obvious bugs in fresh enterprise container + webgateway setups:
///   a) CSP.ini race: patch CSP.ini only after "Configuration_Initialized" appears in it
///   b) Missing credentials: add Username=_SYSTEM + Password=SYS to [LOCAL] in CSP.ini
///      (default tries CSPSystem which doesn't exist in fresh enterprise containers)
///   c) Wrong Apache directive: use "CSP On" in <Location />, not "SetHandler csp-handler-sa"
///   d) Expired password: run UnExpireUserPasswords("*") in %SYS on first start
///   See: https://github.com/intersystems-community/iris-dev/blob/master/light-skills/skills/iris-vscode-objectscript/SKILL.md
///
/// CONNECTION DISCOVERY (in priority order)
///   1. --host flag — an explicitly named target; the config file is not consulted
///   2. .iris-agentic-dev.toml in workspace (walks up from cwd)
///   3. IRIS_HOST / IRIS_WEB_PORT env vars
///   4. IRIS_CONTAINER env var → Docker named container lookup
///   5. VS Code settings.json (objectscript.conn)
///   6. Localhost port scan (52773, 41773, 51773, 8080)
///   7. Auto-scan running Docker containers
///
/// #410: IRIS_HOST used to be merged into the --host slot by clap and so sat at rank 1,
/// above the file — the opposite of what this list used to claim and of what the rest of
/// the tree documents. It is now rank 3, served by the discovery cascade's own env step.
#[derive(Args)]
pub struct McpCommand {
    /// Only `stdio` is served. #497: `--transport http` and `--port` were accepted and ignored, so
    /// a client waiting on a port got nothing; anything but stdio now refuses to start.
    #[arg(long, default_value = "stdio")]
    pub transport: String,
    #[arg(long)]
    pub port: Option<u16>,
    /// #410: deliberately NOT `env = "IRIS_HOST"`. This value is the flag that outranks
    /// `.iris-agentic-dev.toml`, so letting clap fill it from the environment put every
    /// IRIS_*-registered server above the file and made the file invisible until it was
    /// touched. IRIS_HOST is read by `discovery.rs` step 2, below the file.
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long, env = "IRIS_WEB_PORT")]
    pub web_port: Option<u16>,
    #[arg(long, env = "IRIS_WEB_PREFIX", default_value = "")]
    pub web_prefix: String,
    /// URL scheme: http or https (default: http)
    #[arg(long, env = "IRIS_SCHEME", default_value = "http")]
    pub scheme: String,
    #[arg(long, env = "IRIS_USERNAME")]
    pub username: Option<String>,
    /// `hide_env_values`: without it `mcp --help` prints `[env: IRIS_PASSWORD=<the password>]`.
    #[arg(long, env = "IRIS_PASSWORD", hide_env_values = true)]
    pub password: Option<String>,
    #[arg(long, env = "IRIS_NAMESPACE", default_value = "USER")]
    pub namespace: String,
    /// #498: never read by the server, so it refuses to start rather than ignore it. Since S5 the
    /// global `--server` (IRIS_SERVER) reaches it too: that one chooses a one-shot command's instance.
    #[arg(long)]
    pub server: Option<String>,
    /// #498: the `.iris-agentic-dev.toml` to use, as `--workspace <its folder>` would. It was
    /// ignored, so the cwd walk or auto-discovery connected somewhere else. A file that cannot be
    /// read or parsed refuses to start (#312).
    #[arg(long)]
    pub config: Option<String>,
    #[arg(long = "subscribe")]
    pub subscribe: Vec<String>,
    #[arg(long, default_value = ".")]
    pub workspace: String,
    /// Tool set to register. `interop` is this fork's DEFAULT: the production-focused profile.
    /// `routines` (#531) is for legacy ObjectScript — routines and globals, no production surface.
    /// `merged` and `nostub` drop the NOT_IMPLEMENTED stubs, `baseline` is everything the binary
    /// carries. `interop,routines` (#579) serves both keep-lists on one server, for a namespace
    /// with legacy code and a production; it reads globals and does not write them. Also read
    /// from the IRIS_TOOLSET env var.
    ///
    /// No counts here. The four this line used to carry were written once and never updated —
    /// `interop` read "31 interop-focused tools" while INTEROP_TOOLS held 36. `tools/list` on your
    /// own build is the only answer that cannot go stale, and `scripts/validate-tools.sh` prints
    /// the keep-list length on every run.
    #[arg(long, env = "IRIS_TOOLSET", default_value = DEFAULT_TOOLSET)]
    pub toolset: String,
}

impl McpCommand {
    /// #497/#498: refuse a flag this build would otherwise ignore, and turn `--config` into the
    /// workspace it names. Returns the workspace folder `--config` points at, if given.
    fn flags_problem(&self) -> Result<Option<String>> {
        if self.transport != "stdio" {
            anyhow::bail!(
                "--transport {} is not served by this build: only stdio is. Start the server with \
                 no --transport (stdio is the default).",
                self.transport
            );
        }
        if let Some(port) = self.port {
            anyhow::bail!(
                "--port {port} has no effect: this build serves stdio only, on no port. Remove \
                 --port."
            );
        }
        // S5: `--server` / IRIS_SERVER chooses the instance of a one-shot command. The server takes
        // the instance on each tool call, so a value here would be ignored: refuse it (#498).
        if let Some(name) = self.server.as_deref() {
            anyhow::bail!(
                "--server {name} (or IRIS_SERVER) chooses the instance of compile, hook and sync. The \
                 MCP server serves every instance of .iris-agentic-dev.toml and takes server=<name> \
                 on each tool call: start it without --server, and unset IRIS_SERVER."
            );
        }
        let Some(cfg) = self.config.as_deref() else {
            return Ok(None);
        };
        config_workspace(std::path::Path::new(cfg)).map(Some)
    }
}

/// #498: the folder of a `--config` file, after checking it is a workspace file this server will
/// actually load from there, and that the loader accepts it.
fn config_workspace(path: &std::path::Path) -> Result<String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name != ".iris-agentic-dev.toml" && name != ".iris-dev.toml" {
        anyhow::bail!(
            "--config {}: the file must be named .iris-agentic-dev.toml (it is read from its \
             folder). Rename it, or use --workspace <folder>.",
            path.display()
        );
    }
    if !path.is_file() {
        anyhow::bail!("--config {}: no such file", path.display());
    }
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let dir = dir.to_string_lossy().into_owned();
    // The loader every other path uses, so an unreadable or unparseable file, or one with no
    // password, is refused exactly as it would be from the cwd walk.
    match iris_agentic_dev_core::iris::workspace_config::load_workspace_config_with_path(Some(&dir))
    {
        Ok(Some(_)) => Ok(dir),
        Ok(None) => anyhow::bail!("--config {}: not found from {dir}", path.display()),
        Err(e) => anyhow::bail!("--config {}: {}", path.display(), e.message()),
    }
}

/// The profile served when nothing asks for one, as a string because that is what clap's
/// `default_value` takes. `the_clap_default_is_this_crates_default` pins it to `Toolset::default()`
/// so the two spellings of the default cannot drift apart.
const DEFAULT_TOOLSET: &str = "interop";

/// #541: what to tell an operator who named a profile this build does not have.
///
/// Extracted so it can be tested: the only thing that makes this refusal useful instead of
/// annoying is that it quotes the value back AND lists the real names, and a message is the kind
/// of thing that gets shortened later by someone who cannot see which half was load-bearing.
fn unrecognised_toolset(value: &str) -> String {
    format!(
        "--toolset (IRIS_TOOLSET) is `{value}`, which is not a profile this build has. \
         Valid profiles: {}. Nothing was started. An unrecognised name used to fall back to \
         `baseline`, which serves EVERY tool — so a typo silently gave you more than you asked \
         for, which is the opposite of choosing a profile. A comma-separated list of {} \
         serves them together, for example `interop,routines`.",
        Toolset::NAMES.join(", "),
        Toolset::COMBINABLE.join(", ")
    )
}

/// #579: what to tell an operator whose list names a profile that cannot combine.
fn not_combinable_toolset(value: &str, member: &str) -> String {
    format!(
        "--toolset (IRIS_TOOLSET) is `{value}`, and `{member}` cannot be combined: only the \
         keep-list profiles ({}) combine. `{member}` is not a keep-list: it serves most of what \
         the binary carries, so a list naming it would read as a narrowing it is not. Nothing was \
         started. Name `{member}` on its own, or list only {}.",
        Toolset::COMBINABLE.join(", "),
        Toolset::COMBINABLE.join(" and ")
    )
}

impl McpCommand {
    pub async fn run(mut self) -> Result<()> {
        // #504: requests to IRIS from this process say `(mcp; …)`, not `(cli)`.
        iris_agentic_dev_core::iris::user_agent::set_mode_mcp();
        if let Some(ws) = self.flags_problem()? {
            self.workspace = ws;
        }
        let toolset = match Toolset::parse(&self.toolset) {
            ToolsetChoice::Named(t) => t,
            // `IRIS_TOOLSET=` is "unset", not "nonsense" — the same reading the namespace
            // resolver gives a blank override.
            ToolsetChoice::Blank => Toolset::default(),
            ToolsetChoice::Unrecognised(v) => anyhow::bail!(unrecognised_toolset(&v)),
            ToolsetChoice::NotCombinable { value, member } => {
                anyhow::bail!(not_combinable_toolset(&value, &member))
            }
        };
        tracing::info!(
            "iris-agentic-dev mcp starting — toolset={}",
            toolset.as_str()
        );

        let explicit = if let Some(host) = self.host.clone() {
            use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
            let port = self.web_port.unwrap_or(52773);
            let prefix = self.web_prefix.trim_matches('/');
            let scheme = self.scheme.trim_matches('/');
            let base_url = if prefix.is_empty() {
                format!("{}://{}:{}", scheme, host, port)
            } else {
                format!("{}://{}:{}/{}", scheme, host, port, prefix)
            };
            let username = self.username.as_deref().unwrap_or("_SYSTEM");
            let password = iris_agentic_dev_core::iris::workspace_config::explicit_flag_password(
                self.password.as_deref(),
            )
            .map_err(anyhow::Error::msg)?;
            Some(IrisConnection::new(
                base_url,
                &self.namespace,
                username,
                &password,
                DiscoverySource::ExplicitFlag,
            ))
        } else {
            None
        };

        let (iris_tx, iris_rx) =
            watch::channel::<Option<iris_agentic_dev_core::iris::connection::IrisConnection>>(None);

        // Load .iris-agentic-dev.toml — takes precedence over env vars but not CLI flags (FR-006).
        // If --workspace was explicitly passed (not the default "."), warn when no config found.
        let ws_root =
            iris_agentic_dev_core::iris::workspace_config::workspace_root(Some(&self.workspace));
        if self.workspace != "." && !ws_root.join(".iris-agentic-dev.toml").exists() {
            tracing::warn!(
                "No .iris-agentic-dev.toml found at {} — falling back to auto-discovery. \
                 Set IRIS_HOST or IRIS_CONTAINER to connect directly.",
                ws_root.display()
            );
        }
        // _with_path returns the loaded config path so it can be recorded in
        // ConnectionState at startup (not just after hot-reload). Issue #21 / upstream #82.
        // #312: refuse to START rather than serve against a different instance. Every write tool in
        // this server would otherwise target whatever auto-discovery finds, while the user believes
        // the file they wrote is in effect. An explicit --host still bypasses the file entirely, so
        // this is not a dead end.
        // S5: a `mode = "operate"` file serves several instances, routed by each call's `server`. A
        // --host flag still outranks the file and gives one connection, as it always has. A bad
        // instance block refuses the start, as a bad flat file does (#312).
        let pool = if explicit.is_none() {
            iris_agentic_dev_core::iris::workspace_config::load_instances(Some(&self.workspace))
                .map_err(|e| anyhow::anyhow!("{}", e.message()))?
        } else {
            None
        };
        if pool.is_some() && std::env::var_os("IRIS_CONTAINER").is_some() {
            // The docker fallback reads this one variable for every call, so with several
            // instances it could run a command in a container the call did not name.
            tracing::warn!(
                "IRIS_CONTAINER is ignored: .iris-agentic-dev.toml has several IRIS instances, and \
                 the docker fallback cannot tell them apart. Each instance is reached over HTTP."
            );
            std::env::remove_var("IRIS_CONTAINER");
        }
        let (explicit, startup_config_path) = match &pool {
            Some((_, path)) => (None, Some(path.clone())),
            None => {
                iris_agentic_dev_core::iris::workspace_config::apply_workspace_config_with_path(
                    explicit,
                    Some(&self.workspace),
                    &self.namespace,
                )
                .map_err(|e| anyhow::anyhow!("{}", e.message()))?
            }
        };

        // #110: the same description a LATER re-probe must target. `discover_iris` consumes
        // its argument, and the CLI-flag / workspace-config connection is not reconstructible
        // from env vars — without this, a retry would silently probe somewhere else.
        let discovery_seed = explicit.clone();
        let pooled = pool.is_some();
        tokio::spawn(async move {
            if pooled {
                // The instances are probed by the pool itself; nothing to discover here.
                let _ = iris_tx.send(None);
                return;
            }
            let conn = match discover_iris(explicit).await {
                IrisDiscovery::Found(c) => {
                    tracing::info!(
                        "IRIS connected: {}/api/atelier/{} {}",
                        c.base_url,
                        c.atelier_version.version_str(),
                        c.version.as_deref().unwrap_or("?")
                    );
                    Some(c)
                }
                IrisDiscovery::NotFound => {
                    tracing::warn!("No IRIS connection — tools return IRIS_UNREACHABLE");
                    None
                }
                IrisDiscovery::Explained => {
                    // Specific actionable message already emitted — add no noise.
                    None
                }
            };
            let _ = iris_tx.send(conn);
        });

        let mut registry = SkillRegistry::new();
        for owner_repo in &self.subscribe {
            match registry.load_from_github(owner_repo).await {
                Ok(()) => tracing::info!("Subscribed to {}", owner_repo),
                Err(e) => tracing::warn!("Failed to subscribe to {}: {}", owner_repo, e),
            }
        }

        // Wait briefly for discovery — env-var discovery (single HTTP probe) completes in <500ms.
        // The cap keeps the `initialize` response inside the client's own timeout; it is NOT
        // a verdict on whether IRIS exists.
        //
        // #110: it used to behave like one. At 2 seconds, a machine under load (concurrent
        // `cargo clippy --all-targets` was enough, twice) misses the window, and because
        // nothing ever re-probed, `iris` stayed None for the entire session — every tool
        // answering IRIS_UNREACHABLE while `curl localhost:43080/api/atelier/` returned 200
        // the whole time. A room of laptops starting containers at once is exactly that load
        // profile, and it presents as "the MCP tools are broken".
        //
        // The fix is NOT a bigger number. Raising the default would only make `initialize`
        // block longer on a machine with no IRIS at all (measured: ~40 ms today, and the
        // SC-001 p50 gate is 100 ms) while still losing any probe slower than whatever the
        // new number is. The cap stays at 2s and becomes purely a client-timeout budget;
        // what changed is that missing it is no longer fatal — the discovery result is
        // adopted whenever it arrives, and `retry_discovery` in the core re-probes lazily
        // for the case where startup discovery genuinely failed. The override exists for
        // environments that would rather block than serve unconnected.
        let discovery_timeout_ms = std::env::var("IRIS_DISCOVERY_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(2000);
        let mut iris_rx_wait = iris_rx.clone();
        let settled = pooled
            || tokio::time::timeout(
                tokio::time::Duration::from_millis(discovery_timeout_ms),
                iris_rx_wait.wait_for(|v| v.is_some()),
            )
            .await
            .is_ok();
        let iris = iris_rx.borrow().clone();
        if !settled {
            tracing::warn!(
                timeout_ms = discovery_timeout_ms,
                "IRIS discovery did not finish within the startup window — serving now and \
                 adopting the connection when it arrives (set IRIS_DISCOVERY_TIMEOUT_MS to wait longer)"
            );
        }

        // On Windows, stdout opens in text mode which translates \n → \r\n.
        // MCP clients expect bare \n-terminated JSON lines — set stdout/stdin to binary mode.
        #[cfg(windows)]
        unsafe {
            extern "C" {
                fn _setmode(fd: i32, mode: i32) -> i32;
            }
            const O_BINARY: i32 = 0x8000;
            _setmode(0, O_BINARY); // stdin
            _setmode(1, O_BINARY); // stdout
        }

        // Build ConfigWatcher for .iris-agentic-dev.toml hot-reload (034-live-connection-reload).
        // When spawned from a launcher (e.g. Claude Desktop/Code) the CWD is often "/" —
        // fall back to $HOME so the watch path is usable without OBJECTSCRIPT_WORKSPACE
        // (issue #21, upstream 0c922ec).
        let config_root = if ws_root == std::path::Path::new("/") {
            std::env::var("HOME")
                .ok()
                .map(std::path::PathBuf::from)
                .unwrap_or(ws_root)
        } else {
            ws_root
        };
        let config_watcher = ConfigWatcher::new(config_root.join(".iris-agentic-dev.toml"));
        let mut tools = IrisTools::with_registry_and_toolset(
            iris,
            registry,
            toolset,
            config_watcher,
            startup_config_path,
        )?;
        if let Some((instances, path)) = pool {
            tracing::info!(
                instances = instances.len(),
                config = %path.display(),
                "serving several IRIS instances; each call names one with server="
            );
            tools = tools.with_instances(instances, Some(path));
            tools.start_instance_probes();
        }

        // #110: tell the tools what a re-probe should target, and that startup discovery is
        // still in flight when it is — so a tool called during the gap says "the probe has
        // not answered yet" instead of "set IRIS_HOST", which is advice for a different
        // problem and was the wrong advice in every reported case.
        tools.set_discovery_state(discovery_seed, !settled);
        if !settled {
            let state_tools = tools.connection.clone();
            let mut rx = iris_rx.clone();
            tokio::spawn(async move {
                let adopted = rx
                    .wait_for(|v| v.is_some())
                    .await
                    .ok()
                    .and_then(|v| v.clone());
                let mut st = state_tools.lock().unwrap();
                st.discovery_pending = false;
                match adopted {
                    Some(c) => {
                        tracing::info!(base_url = %c.base_url, "IRIS discovery completed after startup — connection adopted");
                        let seed = st.discovery_seed.clone();
                        let source = st.source.clone();
                        *st = iris_agentic_dev_core::tools::ConnectionState::from_iris(
                            c, source, None,
                        );
                        st.discovery_seed = seed;
                    }
                    None => tracing::warn!("IRIS discovery finished without a connection"),
                }
            });
        }

        // FR-007: periodically sweep expired elicitation entries.
        {
            // S5: each instance has its own stores; every one is swept on the same clock.
            let stores: Vec<_> = std::iter::once(tools.clone())
                .chain(tools.instance_views().into_iter().map(|(_, v)| v))
                .map(|t| (t.elicitation_store.clone(), t.kill_grants.clone()))
                .collect();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    for (store, grants) in &stores {
                        store.sweep();
                        // #532: the kill-grant store expires on the same clock and is swept by
                        // the same task, so there is one place that decides how often this happens.
                        grants.sweep();
                    }
                }
            });
        }

        let service = tools
            .serve(stdio())
            .await
            .inspect_err(|e| tracing::error!("MCP server error: {:?}", e))?;
        // #465: a SIGTERM used to end the process wherever it stood. Any generator future in
        // flight was dropped with its scratch class already compiled, and the DELETE went with it.
        // Returning here instead lets `main` shut the runtime down through its bounded
        // `shutdown_timeout`, which is the window a dropped `ScratchGuard` needs to get its
        // request out.
        // Both arms must have the same type, so the `?` is a statement inside a block rather
        // than the arm's value — `service.waiting()` resolves to a QuitReason we do not use.
        tokio::select! {
            r = service.waiting() => {
                r?;
            }
            _ = shutdown_signal() => tracing::info!("shutting down on signal"),
        }
        Ok(())
    }
}

/// Resolves when the process is asked to stop: SIGTERM (what a container runtime sends) or Ctrl-C.
///
/// On a platform without Unix signals only Ctrl-C is available, and that is not a degradation
/// worth hiding — a missing SIGTERM handler is reported rather than silently skipped, because the
/// consequence (a scratch class left compiled in the namespace) is invisible from here.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = tokio::signal::ctrl_c() => {}
                }
            }
            Err(e) => {
                tracing::warn!("no SIGTERM handler ({e}); watching Ctrl-C only");
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod toolset_cli_tests {
    use super::*;

    /// The default profile is spelled twice — once as clap's `default_value`, once as
    /// `Toolset::default()` for the blank case. This is the only thing stopping them drifting.
    /// #498: `--config` names a workspace file; a wrong name, a missing file and a file the
    /// loader refuses never start the server, and a good one gives its folder.
    #[test]
    fn config_names_a_workspace_file_the_loader_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("conn.toml");
        std::fs::write(&other, "namespace = \"USER\"\n").unwrap();
        let e = super::config_workspace(&other).unwrap_err().to_string();
        assert!(e.contains("must be named .iris-agentic-dev.toml"), "{e}");

        let missing = dir.path().join("nested").join(".iris-agentic-dev.toml");
        let e = super::config_workspace(&missing).unwrap_err().to_string();
        assert!(e.contains("no such file"), "{e}");

        let bad = dir.path().join(".iris-agentic-dev.toml");
        std::fs::write(&bad, "namespace = [unclosed\n").unwrap();
        assert!(
            super::config_workspace(&bad).is_err(),
            "unparseable is refused"
        );

        std::fs::write(&bad, "namespace = \"USER\"\n").unwrap();
        let ws = super::config_workspace(&bad).expect("a good file gives its folder");
        assert_eq!(std::path::Path::new(&ws), dir.path());
    }

    #[test]
    fn the_clap_default_is_this_crates_default() {
        assert_eq!(
            Toolset::parse(DEFAULT_TOOLSET),
            ToolsetChoice::Named(Toolset::default()),
            "clap's default_value must name the same profile Toolset::default() returns"
        );
        // The control: this would also pass if parse answered Named(default) for EVERYTHING,
        // which is the bug being fixed. A name that is not the default must not come back as it.
        assert_eq!(
            Toolset::parse("routines"),
            ToolsetChoice::Named(Toolset::Routines)
        );
        assert_ne!(Toolset::default(), Toolset::Routines);
    }

    /// The refusal has exactly two jobs: say what was typed, and say what would have worked.
    /// A message missing either one sends the operator back to the source.
    #[test]
    fn the_refusal_names_the_value_and_every_valid_profile() {
        let msg = unrecognised_toolset("routnes");
        assert!(msg.contains("routnes"), "must quote the value back: {msg}");
        for name in Toolset::NAMES {
            assert!(
                msg.contains(name),
                "every valid profile must be listed; {name} is missing from: {msg}"
            );
        }
        // It must also not read as a fallback having happened.
        assert!(
            msg.contains("Nothing was started"),
            "the refusal must say nothing started, or it reads as a warning: {msg}"
        );
        // #579: and that a list is accepted, or `interop,routines` is a value nobody is told of.
        assert!(
            msg.contains("interop,routines"),
            "the refusal must show the list form: {msg}"
        );
    }

    /// #579: a list naming a non-keep-list profile is refused, quoting the value and the member,
    /// and naming the profiles that do combine.
    #[test]
    fn a_list_naming_a_profile_that_cannot_combine_is_refused() {
        let value = "interop,Merged";
        let ToolsetChoice::NotCombinable { value: v, member } = Toolset::parse(value) else {
            panic!("{value} must be refused as not combinable");
        };
        let msg = not_combinable_toolset(&v, &member);
        for part in [value, "merged", "Nothing was started"]
            .iter()
            .chain(Toolset::COMBINABLE)
        {
            assert!(msg.contains(part), "{part} is missing from: {msg}");
        }
    }
}

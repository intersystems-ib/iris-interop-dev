//! Per-workspace IRIS connection config via `.iris-agentic-dev.toml`.
//!
//! Priority order: CLI flags > .iris-agentic-dev.toml > env vars > auto-discovery.

use crate::iris::connection::{DiscoverySource, IrisConnection};
use serde::Deserialize;
use std::path::PathBuf;

/// Parsed contents of `.iris-agentic-dev.toml`. All fields are optional.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct WorkspaceConfig {
    pub container: Option<String>,
    pub namespace: Option<String>,
    pub host: Option<String>,
    #[serde(alias = "port")]
    pub web_port: Option<u16>,
    /// URL path prefix for the IRIS web gateway, e.g. "irisaicore" when the
    /// Atelier API is served at http://host:port/irisaicore/api/atelier/...
    /// Corresponds to intersystems.servers[x].webServer.pathPrefix in VS Code settings.
    pub web_prefix: Option<String>,
    /// URL scheme: "http" or "https". Defaults to "http".
    /// Set to "https" for TLS-protected IRIS web gateways.
    pub scheme: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    /// When true, skip HTTP/Atelier REST and use docker exec exclusively.
    /// Use for containers without a web server (e.g. community IRIS with no web gateway).
    /// Requires IRIS_CONTAINER to be set or container= in config.
    #[serde(default)]
    pub docker_only: bool,
    /// The source-control mode for this connection: `client`, `server` or `none` (`files` and
    /// `ccr` accepted). Outranks IRIS_INTEROP_SCM and `.claude/iis-scm`. A key of this fork that
    /// upstream iris-agentic-dev ignores, so one file still serves both servers.
    pub source_control: Option<String>,
    /// S5: `"operate"` puts the `[instance.<name>]` blocks below in charge, as in upstream
    /// iris-agentic-dev. Absent or `"develop"`: the flat keys above describe the one connection.
    pub mode: Option<String>,
    /// S5: one block per IRIS instance, by name, read only under `mode = "operate"`. A BTreeMap so
    /// every listing (check_config, the `server` enum, error messages) comes out in one order.
    #[serde(default)]
    pub instance: std::collections::BTreeMap<String, InstanceConfig>,
}

/// S5: one `[instance.<name>]` block. The connection keys of the flat form, spelled as upstream
/// spells them (`port` and `web-port`, `web-prefix` accepted), plus this fork's `source_control`.
/// Keys upstream also reads here (`role`, `memory_home`, ...) are ignored.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct InstanceConfig {
    pub host: Option<String>,
    #[serde(alias = "port", alias = "web-port")]
    pub web_port: Option<u16>,
    #[serde(alias = "web-prefix")]
    pub web_prefix: Option<String>,
    pub scheme: Option<String>,
    pub namespace: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Refused in an instance block: the docker exec fallback reads one process-wide
    /// `IRIS_CONTAINER`, so with two instances it could run a command in the wrong one.
    pub container: Option<String>,
    #[serde(default)]
    pub docker_only: bool,
    pub source_control: Option<String>,
}

/// `IRIS_PASSWORD_LAB_1` for instance `lab-1`: the prefix, `_`, and the name upper-cased with every
/// character that cannot appear in an environment variable name turned into `_`.
pub fn instance_env_var(prefix: &str, name: &str) -> String {
    let suffix: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("{prefix}_{suffix}")
}

/// Whether `cfg` is a multi-instance file (`mode = "operate"`). An unknown `mode` and instance
/// blocks without `mode = "operate"` are refused rather than ignored: either way the file would
/// connect somewhere its author did not write down.
pub fn is_operate(cfg: &WorkspaceConfig) -> Result<bool, String> {
    match cfg.mode.as_deref().map(str::trim) {
        Some("operate") => {
            if cfg.instance.is_empty() {
                return Err(
                    "mode = \"operate\" but no [instance.<name>] block: add one block per IRIS \
                     instance, or remove the mode line"
                        .to_string(),
                );
            }
            Ok(true)
        }
        None | Some("develop") => {
            if !cfg.instance.is_empty() {
                return Err(format!(
                    "[instance.*] blocks ({}) without mode = \"operate\": they would be ignored. Add \
                     mode = \"operate\" at the top of the file, or remove the blocks",
                    instance_names(cfg)
                ));
            }
            Ok(false)
        }
        Some(other) => Err(format!(
            "mode = {other:?} is not a mode: use \"operate\" (several [instance.<name>] blocks) or \
             leave it out (one connection)"
        )),
    }
}

/// The instance names, comma-separated, in file order (sorted).
pub fn instance_names(cfg: &WorkspaceConfig) -> String {
    cfg.instance.keys().cloned().collect::<Vec<_>>().join(", ")
}

fn check_source_control(value: Option<&str>, where_: &str) -> Result<(), String> {
    match value {
        Some(v) => match crate::scm_mode::classify(Some(v), None) {
            (_, None) if !v.trim().is_empty() => Ok(()),
            _ => Err(format!(
                "{where_}source_control = {v:?} is not a source-control mode: use \"client\", \
                 \"server\" or \"none\""
            )),
        },
        None => Ok(()),
    }
}

/// The flat form of instance `name`: what every single-connection path (the hooks, `compile`,
/// `sync`) reads, so none of them needs to know about instances. Credentials not in the block come
/// from `IRIS_USERNAME_<NAME>` / `IRIS_PASSWORD_<NAME>`, then the shared `IRIS_USERNAME` /
/// `IRIS_PASSWORD`.
pub fn instance_as_flat(name: &str, inst: &InstanceConfig) -> Result<WorkspaceConfig, String> {
    let valid_name = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if !valid_name {
        return Err(format!(
            "[instance.{name:?}]: an instance name is letters, digits, '-' and '_'"
        ));
    }
    if inst.container.is_some() || inst.docker_only {
        return Err(format!(
            "[instance.{name}]: container and docker_only are not supported in an instance block — \
             the docker fallback reads one IRIS_CONTAINER for the whole server, so with several \
             instances it could run a command in the wrong one. Give the instance's host and web port"
        ));
    }
    if inst.host.as_deref().is_none_or(|h| h.trim().is_empty()) {
        return Err(format!(
            "[instance.{name}] has no host: every instance is reached over HTTP, so it needs host \
             (and web_port unless it is 52773)"
        ));
    }
    check_source_control(
        inst.source_control.as_deref(),
        &format!("[instance.{name}] "),
    )?;
    let var = |prefix: &str| std::env::var(instance_env_var(prefix, name)).ok();
    let password = inst.password.clone().or_else(|| var("IRIS_PASSWORD"));
    if password.is_none() && std::env::var_os("IRIS_PASSWORD").is_none() {
        return Err(format!(
            "[instance.{name}] has no password: set {} (or IRIS_PASSWORD, shared by every instance) \
             where the server or hook runs",
            instance_env_var("IRIS_PASSWORD", name)
        ));
    }
    Ok(WorkspaceConfig {
        host: inst.host.clone(),
        web_port: inst.web_port,
        web_prefix: inst.web_prefix.clone(),
        scheme: inst.scheme.clone(),
        namespace: inst.namespace.clone(),
        username: inst.username.clone().or_else(|| var("IRIS_USERNAME")),
        password,
        source_control: inst.source_control.clone(),
        ..WorkspaceConfig::default()
    })
}

/// The one connection a single-connection path uses. A flat file is returned as it is. A
/// multi-instance file gives the instance `server` names, or its only instance; with several and
/// no name it is refused, never mapped to a default. `server` set for a flat file is refused too:
/// a name nothing defines is a mistake, not a request to ignore it.
pub fn single_connection(
    cfg: WorkspaceConfig,
    server: Option<&str>,
) -> Result<WorkspaceConfig, String> {
    let server = server.map(str::trim).filter(|s| !s.is_empty());
    if !is_operate(&cfg)? {
        check_source_control(cfg.source_control.as_deref(), "")?;
        return match server {
            Some(s) => Err(format!(
                "server {s:?} was asked for (--server or IRIS_SERVER), but this file describes one \
                 connection and no [instance.<name>] blocks: leave the server out"
            )),
            None => Ok(cfg),
        };
    }
    let name = match server {
        Some(s) => s.to_string(),
        None if cfg.instance.len() == 1 => cfg.instance.keys().next().cloned().unwrap_or_default(),
        None => {
            return Err(format!(
                "this file has several IRIS instances ({}): name one with --server <name> or \
                 IRIS_SERVER",
                instance_names(&cfg)
            ))
        }
    };
    match cfg.instance.get(&name) {
        Some(inst) => instance_as_flat(&name, inst),
        None => Err(format!(
            "no instance named {name:?} in this file; its instances are: {}",
            instance_names(&cfg)
        )),
    }
}

/// The instances of a multi-instance file, by name, in file order.
pub type NamedConnections = Vec<(String, IrisConnection)>;

/// S5: every instance of a multi-instance file as a connection, by name, for the MCP server's
/// pool. `Ok(None)` for a flat file or no file. Any bad instance refuses the whole file, as a bad
/// flat file does (#312): serving the others would hide the one the user meant.
pub fn load_instances(
    workspace_path: Option<&str>,
) -> Result<Option<(NamedConnections, PathBuf)>, UnusableConfig> {
    let Some((cfg, path)) = read_config_file(workspace_path)? else {
        return Ok(None);
    };
    let bad = |detail: String| UnusableConfig {
        path: path.clone(),
        problem: ConfigProblem::Instances,
        detail,
    };
    if !is_operate(&cfg).map_err(bad)? {
        return Ok(None);
    }
    let mut out = Vec::new();
    for (name, inst) in &cfg.instance {
        let flat = instance_as_flat(name, inst).map_err(bad)?;
        let conn = workspace_config_to_connection(&flat, "USER")
            .ok_or_else(|| bad(format!("[instance.{name}] does not describe a connection")))?;
        out.push((name.clone(), conn));
    }
    Ok(Some((out, path)))
}

/// Which way a config file that EXISTS turned out to be unusable.
///
/// #312: these were both collapsed into the same `None` as "there is no config file", and the three
/// are not the same statement. Absent means "the defaults apply", which is legitimate and common.
/// The other two mean "the user wrote down where to connect and we ignored it".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigProblem {
    /// The file is there and could not be read — permissions, a dangling symlink, a directory.
    Unreadable,
    /// The file was read and is not valid TOML, or does not match `WorkspaceConfig`.
    Unparseable,
    /// The file names a target (`host` or `container`) and no `password`, and `IRIS_PASSWORD` is
    /// unset. #584: this used to connect with `SYS`, a credential nobody wrote down — #189 removed
    /// the same fallback from the VS Code reader.
    MissingPassword,
    /// S5: the `[instance.<name>]` blocks cannot be used — a bad block, an unknown name, or several
    /// instances and none chosen.
    Instances,
}

/// A config file exists at `path` and cannot be used.
///
/// #312: the reason this is an error rather than a fallback is specific. `.iris-agentic-dev.toml`
/// carries `host`, `namespace`, `container` and credentials, and it takes precedence over the
/// environment. Treating a typo in it as "no config" does not fall back to nothing — it falls back
/// to `IRIS_HOST`/auto-discovery, i.e. to **a different instance**, silently. The observable
/// consequence is a write landing in the wrong namespace, and nothing printed at the moment the
/// decision was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableConfig {
    pub path: PathBuf,
    pub problem: ConfigProblem,
    /// The underlying IO or TOML error, preserved — it names the line for a parse failure, and it is
    /// the only thing that says WHICH key is wrong.
    pub detail: String,
}

impl UnusableConfig {
    /// The text shown when a caller refuses to continue. Says what was found, why it is fatal, and
    /// the two ways out — including the explicit opt-out, so "abort" never becomes a dead end.
    pub fn message(&self) -> String {
        let what = match self.problem {
            ConfigProblem::Unreadable => "could not be read",
            ConfigProblem::Unparseable => "is not valid TOML",
            ConfigProblem::Instances => {
                return format!(
                    "{}: {} — refusing to continue.",
                    self.path.display(),
                    self.detail
                )
            }
            ConfigProblem::MissingPassword => {
                return format!(
                    "{} names an IRIS instance but no password — refusing to continue: {}\n\n\
                     Add `password = \"...\"` to the file, or set IRIS_PASSWORD where the server \
                     or hook runs. Without either, the connection used the default password SYS \
                     without saying so.",
                    self.path.display(),
                    self.detail
                )
            }
        };
        format!(
            "{} {} — refusing to continue: {}\n\n\
             This file takes precedence over IRIS_HOST and auto-discovery, so ignoring it would \
             silently connect somewhere else instead of where you wrote down. Fix the file, or \
             move it aside to fall back to the environment deliberately.",
            self.path.display(),
            what,
            self.detail
        )
    }
}

impl std::fmt::Display for UnusableConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for UnusableConfig {}

/// Resolve the workspace root path.
/// Priority: OBJECTSCRIPT_WORKSPACE env var > workspace_path arg > walk up from cwd.
///
/// When no explicit path is given, walks up from current_dir() looking for .iris-agentic-dev.toml
/// (git-style discovery). This ensures the config is found even when the MCP server is
/// launched from a parent directory (e.g. by an IDE that sets cwd to the home directory).
pub fn workspace_root(workspace_path: Option<&str>) -> PathBuf {
    if let Ok(ws) = std::env::var("OBJECTSCRIPT_WORKSPACE") {
        if !ws.is_empty() {
            return PathBuf::from(ws);
        }
    }
    if let Some(p) = workspace_path {
        if !p.is_empty() && p != "." {
            return PathBuf::from(p);
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    walk_up_for_config(&cwd, std::env::var("HOME").ok().as_deref())
}

/// The walk behind [`workspace_root`], from `cwd`: the nearest folder with
/// `.iris-agentic-dev.toml` (or the legacy `.iris-dev.toml`), else `cwd` itself.
///
/// #499: a launcher (Claude Desktop, Claude Code) can start the server with cwd `/`. The config
/// watcher already falls back to `$HOME` there (cmd/mcp.rs), but startup did not, so a
/// `~/.iris-agentic-dev.toml` was watched and never loaded until it changed. From `/`, with nothing
/// found, the root is now `$HOME`, the folder the watcher watches.
pub fn walk_up_for_config(cwd: &std::path::Path, home: Option<&str>) -> PathBuf {
    // Walk up from current directory looking for .iris-agentic-dev.toml
    // (fall back to legacy .iris-dev.toml for backward compatibility)
    let mut dir = cwd;
    let mut legacy_root: Option<PathBuf> = None;
    loop {
        if dir.join(".iris-agentic-dev.toml").exists() {
            return dir.to_path_buf();
        }
        if legacy_root.is_none() && dir.join(".iris-dev.toml").exists() {
            legacy_root = Some(dir.to_path_buf());
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break,
        }
    }
    // If no .iris-agentic-dev.toml found but legacy .iris-dev.toml exists, use that dir.
    legacy_root.unwrap_or_else(|| match home.filter(|h| !h.trim().is_empty()) {
        Some(h) if cwd == std::path::Path::new("/") => PathBuf::from(h),
        _ => cwd.to_path_buf(),
    })
}

/// The directory holding a workspace config file, when one was actually FOUND.
///
/// #549: [`workspace_root`] cannot answer this. It always returns a path — falling back to the
/// process cwd when the walk finds nothing — so its result does not distinguish "the project root
/// is here" from "nothing was found and this is where we happened to be standing". Code that
/// bounds writes to a project root needs that difference: a root which is really just cwd bounds
/// nothing, and `None` here lets the caller fall through to a candidate that knows what it is
/// naming instead of silently treating cwd as the project.
///
/// The two filenames are the same pair, in the same order, that
/// [`load_workspace_config_with_path`] accepts — one of them existing is exactly the condition
/// under which that function returns a config rather than `Ok(None)`.
pub fn located_config_root(workspace_path: Option<&str>) -> Option<PathBuf> {
    let root = workspace_root(workspace_path);
    if root.join(".iris-agentic-dev.toml").exists() || root.join(".iris-dev.toml").exists() {
        Some(root)
    } else {
        None
    }
}

/// Like [`load_workspace_config`] but also returns the path of the file that was loaded,
/// so callers can record it in `ConnectionState` at startup (issue #21, upstream #82).
///
/// S5: a multi-instance file comes back as the flat form of ONE instance — the one IRIS_SERVER
/// names (the CLI's `--server` sets it), or the only one — so every single-connection caller works
/// unchanged and none can fall through to the environment because it did not know about
/// instances. Several instances and no name is an error here, not a default.
pub fn load_workspace_config_with_path(
    workspace_path: Option<&str>,
) -> Result<Option<(WorkspaceConfig, std::path::PathBuf)>, UnusableConfig> {
    let Some((cfg, config_path)) = read_config_file(workspace_path)? else {
        return Ok(None);
    };
    let cfg =
        single_connection(cfg, std::env::var("IRIS_SERVER").ok().as_deref()).map_err(|detail| {
            UnusableConfig {
                path: config_path.clone(),
                problem: ConfigProblem::Instances,
                detail,
            }
        })?;
    // #584: checked here, in the one loader every path goes through — startup, hot-reload, the
    // hook, `compile` and `check_config` — so none of them can connect with a password nobody gave.
    if let Some(detail) = missing_password(&cfg, std::env::var("IRIS_PASSWORD").ok().as_deref()) {
        return Err(UnusableConfig {
            path: config_path,
            problem: ConfigProblem::MissingPassword,
            detail,
        });
    }
    Ok(Some((cfg, config_path)))
}

/// The file as written: found, read and parsed, nothing chosen or checked yet.
fn read_config_file(
    workspace_path: Option<&str>,
) -> Result<Option<(WorkspaceConfig, std::path::PathBuf)>, UnusableConfig> {
    let root = workspace_root(workspace_path);
    let config_path = if root.join(".iris-agentic-dev.toml").exists() {
        root.join(".iris-agentic-dev.toml")
    } else if root.join(".iris-dev.toml").exists() {
        root.join(".iris-dev.toml")
    } else {
        // Genuinely absent. The ONLY case where falling through to the environment is correct.
        return Ok(None);
    };

    // #312: this was `std::fs::read_to_string(&config_path).ok()?` followed by `Err(_) => None`.
    // Two failures, no log line of any kind, and both indistinguishable from "no config file" at
    // every call site. `load_workspace_config` below at least warned; this one was silent, which is
    // the shape a fix has to cover at BOTH layers rather than only where it was noticed.
    let contents = std::fs::read_to_string(&config_path).map_err(|e| UnusableConfig {
        path: config_path.clone(),
        problem: ConfigProblem::Unreadable,
        detail: e.to_string(),
    })?;
    let cfg = toml::from_str::<WorkspaceConfig>(&contents).map_err(|e| UnusableConfig {
        path: config_path.clone(),
        problem: ConfigProblem::Unparseable,
        detail: e.to_string(),
    })?;
    Ok(Some((cfg, config_path)))
}

/// Why a file that names a target cannot be used for want of a password, or `None` when it can.
///
/// A password comes from the file or from `IRIS_PASSWORD` (`env_password`). A file that names no
/// target chooses nothing, so the cascade below it answers with its own rules; a `docker_only`
/// file reaches IRIS through `docker exec` and never sends one.
pub fn missing_password(cfg: &WorkspaceConfig, env_password: Option<&str>) -> Option<String> {
    if cfg.password.is_some() || env_password.is_some() || cfg.docker_only {
        return None;
    }
    let target = match (&cfg.host, &cfg.container) {
        (Some(host), _) => format!("host = \"{host}\""),
        (None, Some(container)) => format!("container = \"{container}\""),
        (None, None) => return None,
    };
    Some(format!(
        "{target}, no `password` in the file, and IRIS_PASSWORD is not set"
    ))
}

/// The password for a connection named by `--host`: `--password`, which clap also fills from
/// `IRIS_PASSWORD`. #584: a missing one used to become `SYS`, the same invented credential
/// [`missing_password`] refuses for the connection file.
pub fn explicit_flag_password(password: Option<&str>) -> Result<String, String> {
    password.map(str::to_string).ok_or_else(|| {
        "--host names an IRIS instance but no password was given — refusing to continue. Pass \
         --password, or set IRIS_PASSWORD. Without either, the connection used the default \
         password SYS without saying so."
            .to_string()
    })
}

/// #410: which layer actually produced the live connection, and therefore what
/// `check_config` may name as its provenance.
///
/// The two paths that resolve a connection used to decide this separately, and they decided
/// it differently: startup reported the file's path whenever a file was *read*, and
/// hot-reload stamped `ConnectionSource::ConfigFile` unconditionally. Both are the same
/// mistake — **a file that was consulted is not necessarily the file that chose the
/// target** — and together they produced the measured defect: a bare `touch` of a file
/// holding only `web_port = 45080` reported `connection_source: config_file` for an
/// instance reached by a blind localhost scan, on a port named in neither the file nor the
/// environment, with both `check_config` warnings suppressed because a path *was* set.
///
/// Hence the third case, which neither path had: a file IS there, and it named nothing to
/// connect to.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigOrigin {
    /// A connection passed in from above — a real `--host` flag — outranked the file.
    ExplicitFlag,
    /// The file named a target (`host`, or a `container` for discovery to resolve), so the
    /// file IS this connection's provenance.
    ConfigFile(std::path::PathBuf),
    /// A file is present and parsed and named no target at all. Whatever connects next comes
    /// from BELOW the file in the cascade, and must not be attributed to the file.
    FileNamedNoTarget(std::path::PathBuf),
    /// No usable file at the workspace root.
    NoFile,
}

impl ConfigOrigin {
    /// The path `check_config` may report as `config_file` — `Some` only when the file is
    /// genuinely the provenance.
    ///
    /// `FileNamedNoTarget` deliberately answers `None`. Naming the file here is precisely what
    /// made a blind discovery look chosen, and it is also what silenced the warnings:
    /// [`ignored_config_path`] returns early on `config_file.is_some()`.
    pub fn provenance_path(&self) -> Option<&std::path::Path> {
        match self {
            Self::ConfigFile(p) => Some(p.as_path()),
            Self::ExplicitFlag | Self::FileNamedNoTarget(_) | Self::NoFile => None,
        }
    }

    /// Whether the live connection is the file's choice. Both stamping sites read this
    /// rather than `path.is_some()`, which is the distinction they used to lack.
    pub fn is_config_file(&self) -> bool {
        matches!(self, Self::ConfigFile(_))
    }
}

/// Does this file say WHICH instance to reach, as opposed to decorating one chosen elsewhere?
///
/// `host` and `container` are the only two keys that choose a target. `web_port`, `namespace`,
/// `scheme`, `web_prefix` and the credentials all describe a target picked by another layer —
/// which is why `web_port = 45080` alone leaves the cascade to answer, and why that answer must
/// not then be attributed to this file.
pub fn names_a_target(cfg: &WorkspaceConfig) -> bool {
    cfg.host.is_some() || cfg.container.is_some()
}

/// The ONE implementation of "flag, file, or neither", shared by startup and hot-reload.
pub fn resolve_connection(
    explicit: Option<IrisConnection>,
    workspace_path: Option<&str>,
    namespace: &str,
) -> Result<(Option<IrisConnection>, ConfigOrigin), UnusableConfig> {
    if explicit.is_some() {
        // A real --host flag outranks the file, so a broken file is not consulted and not fatal:
        // the deliberate escape hatch that gets you moving without editing the file.
        //
        // #410 narrowed what reaches this branch. It used to be reached by `IRIS_HOST` as well,
        // because clap merged the env var into the `--host` slot before the connection was built —
        // which inverted the precedence this tree documents in five places
        // (`CLI flags > .iris-agentic-dev.toml > env vars > auto-discovery`) for the *normal*
        // installation, where the server is registered with IRIS_* set. `IRIS_*` now enters below
        // the file, at step 2 of the discovery cascade, which already implemented it correctly and
        // was unreachable for exactly this reason.
        return Ok((explicit, ConfigOrigin::ExplicitFlag));
    }
    match load_workspace_config_with_path(workspace_path)? {
        Some((cfg, path)) => {
            let conn = workspace_config_to_connection(&cfg, namespace);
            let origin = if names_a_target(&cfg) {
                ConfigOrigin::ConfigFile(path)
            } else {
                ConfigOrigin::FileNamedNoTarget(path)
            };
            Ok((conn, origin))
        }
        None => Ok((None, ConfigOrigin::NoFile)),
    }
}

/// Like [`apply_workspace_config`] but also returns the path of the config file that is the
/// connection's PROVENANCE, so callers can record it in `ConnectionState` at startup rather
/// than only after the first hot-reload cycle.
///
/// #410: "loaded" and "provenance" are not the same question, and this used to answer the
/// first while its caller asked the second. A file naming only `web_port` is read, and
/// chooses nothing — see [`ConfigOrigin`].
pub fn apply_workspace_config_with_path(
    explicit: Option<IrisConnection>,
    workspace_path: Option<&str>,
    namespace: &str,
) -> Result<(Option<IrisConnection>, Option<std::path::PathBuf>), UnusableConfig> {
    let (conn, origin) = resolve_connection(explicit, workspace_path, namespace)?;
    Ok((conn, origin.provenance_path().map(|p| p.to_path_buf())))
}

/// #410: whether `check_config` should report a config file that exists but is not in use.
///
/// `Some(path)` = there is a real file at the watched path and the connection did not come
/// from it. Three conditions, and each one is a different reason to stay silent:
///
/// * `config_file` is `Some` — the file IS the source, nothing to report.
/// * the source is not explicit — that is the `fallback_warning` case, which already has its
///   own message; reporting both would say two different things about one connection.
/// * nothing exists at the watched path — then the watcher is simply waiting, and claiming a
///   file is being ignored would be a fabrication.
///
/// The existence check is deliberately a real filesystem read rather than a flag carried on
/// the connection: the file can be created *after* startup, and that is exactly the case that
/// becomes a silent retarget on the next tool call.
pub fn ignored_config_path(
    config_file: Option<&std::path::Path>,
    source_is_explicit: bool,
    watch_path: Option<&str>,
) -> Option<String> {
    if config_file.is_some() || !source_is_explicit {
        return None;
    }
    let p = watch_path?;
    std::path::Path::new(p).is_file().then(|| p.to_string())
}

/// #410: what `check_config` says when a workspace config file exists at the watched
/// path but is not the connection's source.
///
/// There are exactly TWO reasons that can be true now, they call for opposite advice, and
/// the first version of this message described only one of them:
///
/// * `flag_in_force` — a real `--host` was passed, which outranks the file at startup AND
///   on reload. An edit to the file will NOT be adopted, so the advice is "drop the flag
///   or delete the file".
/// * otherwise — the file is there and **named no instance to connect to**, so a lower
///   layer answered. Here an edit *will* be adopted: adding a `host` retargets the session
///   on the next tool call, namespace included. Telling this reader "a flag outranks the
///   file" would be false, and telling the flag reader "your edit will take over" was the
///   asymmetry #410 was filed about.
///
/// The original asymmetry — `IRIS_HOST` winning at startup while an edit to the file won
/// afterwards — no longer exists: `IRIS_*` now ranks below the file in both paths.
pub fn ignored_config_warning(path: &str, source: &str, flag_in_force: bool) -> String {
    if flag_in_force {
        format!(
            "A workspace config file exists at {path} but is NOT in use: this connection came \
             from {source}, and an explicit --host flag outranks the file everywhere — at \
             startup and on reload alike. Editing the file will NOT replace this connection. To \
             use the file instead, drop the --host flag; to keep the flag and remove the \
             ambiguity, delete the file."
        )
    } else {
        format!(
            "A workspace config file exists at {path} but is NOT in use: it names no instance to \
             connect to, so this connection came from {source} instead. Only `host` or \
             `container` choose a target — `web_port`, `namespace`, `scheme` and the credentials \
             decorate one chosen elsewhere. If that file is EDITED to add a `host` (or \
             `container`), the change IS picked up on the next tool call and WILL replace this \
             connection, including the namespace. To pin one target deterministically, give the \
             file a `host`, or delete the file and keep using {source}."
        )
    }
}

/// Load `.iris-agentic-dev.toml` from the resolved workspace root.
///
/// `Ok(None)` means the file does not exist — the defaults apply, which is legitimate.
/// `Err(UnusableConfig)` means a file IS there and could not be used; see [`UnusableConfig`] for why
/// that is not a fallback.
///
/// #312: this used to return `Option` and fold "unreadable" and "unparseable" into `None` alongside
/// "absent". It logged a `warn!` for the two failures, which was better than the silence in
/// [`load_workspace_config_with_path`] — but a warning does not stop the caller, and the caller then
/// connected somewhere else. Now delegates, so there is a single implementation of the decision.
pub fn load_workspace_config(
    workspace_path: Option<&str>,
) -> Result<Option<WorkspaceConfig>, UnusableConfig> {
    if workspace_root(workspace_path)
        .join(".iris-dev.toml")
        .exists()
        && !workspace_root(workspace_path)
            .join(".iris-agentic-dev.toml")
            .exists()
    {
        tracing::debug!(
            "Using legacy .iris-dev.toml (consider renaming to .iris-agentic-dev.toml)"
        );
    }
    match load_workspace_config_with_path(workspace_path) {
        Ok(Some((cfg, path))) => {
            tracing::debug!("Loaded {}", path.display());
            Ok(Some(cfg))
        }
        Ok(None) => Ok(None),
        Err(e) => {
            // Still logged, because the log is where an operator looks; but the caller is now told
            // too, and it is the caller that decides whether to keep running.
            tracing::error!("{}", e.message());
            Err(e)
        }
    }
}

/// Apply workspace config to set up the connection environment.
///
/// If `host` is specified: returns `Some(IrisConnection)` that will be passed directly
/// to `discover_iris()` as the explicit override.
///
/// If `container` is specified (but not host): sets `IRIS_CONTAINER` (and optionally
/// `IRIS_NAMESPACE`, `IRIS_USERNAME`, `IRIS_PASSWORD`) so the standard discovery cascade
/// picks up the container. Returns `None` to let discovery proceed normally.
///
/// If neither is specified: returns `None` — no connection info in the config.
pub fn workspace_config_to_connection(
    cfg: &WorkspaceConfig,
    namespace_default: &str,
) -> Option<IrisConnection> {
    let mut conn = flat_config_to_connection(cfg, namespace_default)?;
    // S5: the file's own source-control mode travels with the connection. The loaders have
    // already refused a value that is not a mode.
    conn.scm_override = cfg
        .source_control
        .as_deref()
        .map(|v| crate::scm_mode::classify(Some(v), None).0);
    Some(conn)
}

fn flat_config_to_connection(
    cfg: &WorkspaceConfig,
    namespace_default: &str,
) -> Option<IrisConnection> {
    // host + web_port → explicit HTTP/HTTPS connection (highest priority, no docker needed)
    if let Some(ref host) = cfg.host {
        let port = cfg.web_port.unwrap_or(52773);
        let scheme = cfg
            .scheme
            .clone()
            .or_else(|| std::env::var("IRIS_SCHEME").ok())
            .map(|s| s.trim_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "http".to_string());
        let prefix = cfg
            .web_prefix
            .clone()
            .or_else(|| std::env::var("IRIS_WEB_PREFIX").ok())
            .map(|p| p.trim_matches('/').to_string())
            .filter(|p| !p.is_empty());
        let base_url = match prefix {
            Some(p) => format!("{}://{}:{}/{}", scheme, host, port, p),
            None => format!("{}://{}:{}", scheme, host, port),
        };
        let namespace = cfg
            .namespace
            .clone()
            .or_else(|| std::env::var("IRIS_NAMESPACE").ok())
            .unwrap_or_else(|| namespace_default.to_string());
        let username = cfg
            .username
            .clone()
            .or_else(|| std::env::var("IRIS_USERNAME").ok())
            .unwrap_or_else(|| "_SYSTEM".to_string());
        let password = cfg
            .password
            .clone()
            .or_else(|| std::env::var("IRIS_PASSWORD").ok())
            // Not reached through the loaders: they refuse this file when both are missing
            // (#584, `missing_password`). Only a caller that skips the loader gets here.
            .unwrap_or_else(|| "SYS".to_string());
        // If container is also specified alongside host, update IRIS_CONTAINER so docker
        // exec tools (iris_execute fallback, iris_test, etc.) target the right container,
        // and use DiscoverySource::Docker so check_config exposes the container name
        // instead of reporting container: null (issue #21, upstream #89).
        if let Some(ref container) = cfg.container {
            std::env::set_var("IRIS_CONTAINER", container);
            return Some(IrisConnection::new(
                base_url,
                namespace,
                username,
                password,
                DiscoverySource::Docker {
                    container_name: container.clone(),
                },
            ));
        }
        return Some(IrisConnection::new(
            base_url,
            namespace,
            username,
            password,
            DiscoverySource::EnvVar,
        ));
    }

    // container → inject into env so discover_iris() docker step picks it up
    if let Some(ref container) = cfg.container {
        std::env::set_var("IRIS_CONTAINER", container);
        let ns = cfg
            .namespace
            .clone()
            .or_else(|| std::env::var("IRIS_NAMESPACE").ok())
            .unwrap_or_else(|| namespace_default.to_string());
        let username = cfg
            .username
            .clone()
            .or_else(|| std::env::var("IRIS_USERNAME").ok())
            .unwrap_or_else(|| "_SYSTEM".to_string());
        let password = cfg
            .password
            .clone()
            .or_else(|| std::env::var("IRIS_PASSWORD").ok())
            // Not reached through the loaders: they refuse this file when both are missing
            // (#584, `missing_password`). Only a caller that skips the loader gets here.
            .unwrap_or_else(|| "SYS".to_string());
        if let Some(ref ns_val) = cfg.namespace {
            std::env::set_var("IRIS_NAMESPACE", ns_val);
        }
        if let Some(ref user) = cfg.username {
            std::env::set_var("IRIS_USERNAME", user);
        }
        if let Some(ref pass) = cfg.password {
            std::env::set_var("IRIS_PASSWORD", pass);
        }
        if cfg.docker_only {
            // docker_only=true: skip HTTP entirely, use docker exec for all operations.
            // Return a connection with an unreachable URL — HTTP calls will fail fast,
            // triggering the docker exec fallback in iris_execute/iris_compile etc.
            return Some(IrisConnection::new(
                "http://127.0.0.1:1",
                ns,
                username,
                password,
                DiscoverySource::Docker {
                    container_name: container.clone(),
                },
            ));
        }
        return None; // discover_iris() will find the container via IRIS_CONTAINER
    }

    None
}

/// Apply workspace config to an existing explicit connection override.
///
/// If `explicit` is already set (from CLI flags), returns it unchanged.
/// Otherwise loads `.iris-agentic-dev.toml` from `workspace_path` and applies it:
/// - `host` config → returns `Some(IrisConnection)`
/// - `container` config → sets `IRIS_CONTAINER` env var, returns `None`
/// - no config / no relevant fields → returns `None`
pub fn apply_workspace_config(
    explicit: Option<IrisConnection>,
    workspace_path: Option<&str>,
    namespace: &str,
) -> Result<Option<IrisConnection>, UnusableConfig> {
    if explicit.is_some() {
        // See apply_workspace_config_with_path: an explicit flag outranks the file.
        return Ok(explicit);
    }
    match load_workspace_config(workspace_path)? {
        Some(cfg) => Ok(workspace_config_to_connection(&cfg, namespace)),
        None => Ok(None),
    }
}

/// Generate starter `.iris-agentic-dev.toml` content with inline comments.
/// Used by `iris-dev init` and `check_config`.
pub fn generate_toml_content(container: &str, namespace: &str) -> String {
    // #511: quoted by the toml crate, so a `"`, a backslash or a newline in a value cannot break
    // the file or add a key.
    let container = toml::Value::String(container.to_string()).to_string();
    let namespace = toml::Value::String(namespace.to_string()).to_string();
    format!(
        r#"# iris-agentic-dev workspace configuration
# Commit this file to share connection settings with your team.

# ── Native IRIS (no Docker) — Windows IIS or Linux Apache ──────────────────
# For IRIS installed directly on the host (not in Docker), uncomment and set:
# host = "localhost"
# web_port = 80       # IIS default (IRIS 2024.1+); use 52773 for pre-2024.1 Private Web Server
# web_prefix = ""     # URL path prefix, e.g. "iris" when Atelier is at /iris/api/atelier/
# namespace = "USER"
# scheme = "http"     # Use "https" for TLS-protected IRIS web gateways

# ── Docker container ────────────────────────────────────────────────────────
# For IRIS running in Docker, uncomment and set container name:
# NOTE: iris-agentic-dev requires the IRIS Atelier REST API. Three supported configurations:
#   1. Community images (iris-community, irishealth-community) — include private web server on port 52773
#   2. Enterprise + ISC Web Gateway container (intersystems/webgateway) — iris-agentic-dev auto-detects it
#   3. Enterprise standalone (intersystems/iris) — NOT supported, no Atelier REST available
#
# container = {container}

# Default IRIS namespace
namespace = {namespace}

# Credentials (optional)
# Use IRIS_USERNAME / IRIS_PASSWORD env vars instead of committing credentials.
# username = "_SYSTEM"
# password = "..."  # not recommended in committed files
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #499: from `/`, with no file found on the way up, the root is $HOME (where the watcher
    /// looks); from anywhere else it stays the folder the walk started in.
    #[test]
    fn from_the_filesystem_root_the_workspace_is_home() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path().to_str().unwrap();
        if !std::path::Path::new("/.iris-agentic-dev.toml").exists()
            && !std::path::Path::new("/.iris-dev.toml").exists()
        {
            assert_eq!(
                walk_up_for_config(std::path::Path::new("/"), Some(h)),
                home.path()
            );
            assert_eq!(
                walk_up_for_config(std::path::Path::new("/"), None),
                std::path::Path::new("/"),
                "no HOME: unchanged"
            );
        }
        let elsewhere = tempfile::tempdir().unwrap();
        assert_eq!(
            walk_up_for_config(elsewhere.path(), Some(h)),
            elsewhere.path()
        );
        std::fs::write(
            elsewhere.path().join(".iris-agentic-dev.toml"),
            "namespace = \"A\"\n",
        )
        .unwrap();
        let nested = elsewhere.path().join("sub");
        std::fs::create_dir(&nested).unwrap();
        assert_eq!(
            walk_up_for_config(&nested, Some(h)),
            elsewhere.path(),
            "control: the walk"
        );
    }

    /// #511: a value with a quote, a backslash or a newline round-trips instead of breaking the
    /// file or smuggling in a key.
    #[test]
    fn generated_toml_quotes_its_values() {
        let ns = "AP\"P\\X\nhost = \"evil\"";
        let text = generate_toml_content("c\"1", ns);
        let parsed: toml::Value = toml::from_str(&text).expect("the generated file parses");
        assert_eq!(parsed["namespace"].as_str(), Some(ns), "{text}");
        assert!(parsed.get("host").is_none(), "no smuggled key: {text}");
        let plain = generate_toml_content("iris", "USER");
        assert!(plain.contains("namespace = \"USER\""), "{plain}");
    }

    // ── S5: [instance.<name>] blocks ──────────────────────────────────────────

    fn parse(toml_text: &str) -> WorkspaceConfig {
        toml::from_str(toml_text).expect("test toml parses")
    }

    const TWO: &str = "mode = \"operate\"\n\
        [instance.a]\nhost = \"ha\"\nport = 1001\nnamespace = \"NA\"\npassword = \"pa\"\n\
        [instance.b]\nhost = \"hb\"\nweb-port = 1002\nnamespace = \"NB\"\npassword = \"pb\"\nsource_control = \"ccr\"\n";

    #[test]
    fn an_instance_variable_name_is_upper_case_with_underscores() {
        assert_eq!(
            instance_env_var("IRIS_PASSWORD", "lab-1.x"),
            "IRIS_PASSWORD_LAB_1_X"
        );
        assert_eq!(
            instance_env_var("IRIS_USERNAME", "his"),
            "IRIS_USERNAME_HIS"
        );
    }

    /// Several instances: the named one, or a refusal. Never the first one, never a default.
    #[test]
    fn a_single_connection_is_the_named_instance_or_a_refusal() {
        let b = single_connection(parse(TWO), Some("b")).expect("b is an instance");
        assert_eq!(b.host.as_deref(), Some("hb"));
        assert_eq!(b.web_port, Some(1002), "upstream's web-port spelling");
        assert_eq!(b.namespace.as_deref(), Some("NB"));
        assert_eq!(b.source_control.as_deref(), Some("ccr"));
        let a = single_connection(parse(TWO), Some(" a ")).expect("a, trimmed");
        assert_eq!(a.host.as_deref(), Some("ha"));
        assert_eq!(a.web_port, Some(1001), "upstream's port spelling");

        let none = single_connection(parse(TWO), None).unwrap_err();
        assert!(none.contains("a, b") && none.contains("--server"), "{none}");
        let blank = single_connection(parse(TWO), Some("  ")).unwrap_err();
        assert!(
            blank.contains("--server"),
            "a blank name is no name: {blank}"
        );
        let unknown = single_connection(parse(TWO), Some("c")).unwrap_err();
        assert!(
            unknown.contains("no instance named \"c\"") && unknown.contains("a, b"),
            "{unknown}"
        );

        let one = parse("mode = \"operate\"\n[instance.only]\nhost = \"h\"\npassword = \"p\"\n");
        assert_eq!(
            single_connection(one, None).unwrap().host.as_deref(),
            Some("h")
        );
    }

    #[test]
    fn a_flat_file_is_one_connection_and_refuses_a_name() {
        let flat = parse("host = \"h\"\nnamespace = \"N\"\n");
        assert_eq!(
            single_connection(flat.clone(), None)
                .unwrap()
                .host
                .as_deref(),
            Some("h")
        );
        let err = single_connection(flat, Some("a")).unwrap_err();
        assert!(err.contains("leave the server out"), "{err}");
        let typo = parse("host = \"h\"\nsource_control = \"svn\"\n");
        assert!(single_connection(typo, None)
            .unwrap_err()
            .contains("not a source-control mode"));
    }

    #[test]
    fn a_mode_and_blocks_that_disagree_are_refused() {
        assert!(is_operate(&parse("[instance.a]\nhost = \"h\"\n"))
            .unwrap_err()
            .contains("without mode"));
        assert!(is_operate(&parse("mode = \"operate\"\n"))
            .unwrap_err()
            .contains("no [instance"));
        assert!(is_operate(&parse("mode = \"fleet\"\n"))
            .unwrap_err()
            .contains("not a mode"));
        assert_eq!(
            is_operate(&parse("mode = \"develop\"\nhost = \"h\"\n")),
            Ok(false)
        );
        assert_eq!(is_operate(&parse(TWO)), Ok(true));
    }

    #[test]
    fn an_instance_block_must_be_reachable_over_http() {
        let inst = |t: &str| {
            parse(&format!("mode = \"operate\"\n[instance.a]\n{t}\n")).instance["a"].clone()
        };
        let err = |name: &str, t: &str| instance_as_flat(name, &inst(t)).unwrap_err();
        assert!(
            err("a", "host = \"h\"\npassword = \"p\"\ncontainer = \"iris\"").contains("container")
        );
        assert!(
            err("a", "host = \"h\"\npassword = \"p\"\ndocker_only = true").contains("docker_only")
        );
        assert!(err("a", "namespace = \"N\"\npassword = \"p\"").contains("no host"));
        assert!(err("a", "host = \"\"\npassword = \"p\"").contains("no host"));
        assert!(err(
            "a",
            "host = \"h\"\npassword = \"p\"\nsource_control = \"git\""
        )
        .contains("not a source-control mode"));
        assert!(err("a b", "host = \"h\"\npassword = \"p\"").contains("letters, digits"));
        // Control: the same block without the bad key is accepted.
        assert!(instance_as_flat("a", &inst("host = \"h\"\npassword = \"p\"")).is_ok());
    }

    /// Credentials not in the block: the instance's own variables, then the shared ones; with
    /// neither, the instance is refused and the message names the variable to set.
    #[test]
    fn instance_credentials_come_from_its_own_variables_first() {
        let name = "s5credtest";
        let pass_var = instance_env_var("IRIS_PASSWORD", name);
        let user_var = instance_env_var("IRIS_USERNAME", name);
        let saved: Vec<(&str, Option<String>)> = ["IRIS_PASSWORD", "IRIS_USERNAME"]
            .into_iter()
            .map(|v| (v, std::env::var(v).ok()))
            .collect();
        let inst = parse(&format!(
            "mode = \"operate\"\n[instance.{name}]\nhost = \"h\"\n"
        ))
        .instance[name]
            .clone();

        std::env::remove_var("IRIS_PASSWORD");
        std::env::remove_var(&pass_var);
        let err = instance_as_flat(name, &inst).unwrap_err();
        assert!(
            err.contains(&pass_var) && err.contains("IRIS_PASSWORD"),
            "{err}"
        );

        std::env::set_var("IRIS_PASSWORD", "shared");
        let flat = instance_as_flat(name, &inst).unwrap();
        assert_eq!(
            flat.password, None,
            "the shared password is applied downstream, as for a flat file"
        );

        std::env::set_var(&pass_var, "own");
        std::env::set_var(&user_var, "ownuser");
        let flat = instance_as_flat(name, &inst).unwrap();
        assert_eq!(flat.password.as_deref(), Some("own"));
        assert_eq!(flat.username.as_deref(), Some("ownuser"));
        let conn = workspace_config_to_connection(&flat, "USER").unwrap();
        assert_eq!(
            conn.password, "own",
            "the instance's own password outranks IRIS_PASSWORD"
        );

        std::env::remove_var(&pass_var);
        std::env::remove_var(&user_var);
        for (v, old) in saved {
            match old {
                Some(x) => std::env::set_var(v, x),
                None => std::env::remove_var(v),
            }
        }
    }

    #[test]
    fn a_connection_carries_its_own_source_control_mode() {
        let b = single_connection(parse(TWO), Some("b")).unwrap();
        let conn = workspace_config_to_connection(&b, "USER").unwrap();
        assert_eq!(
            conn.scm_override,
            Some(crate::scm_mode::ScmMode::Server),
            "ccr is server"
        );
        let a = single_connection(parse(TWO), Some("a")).unwrap();
        let conn = workspace_config_to_connection(&a, "USER").unwrap();
        assert_eq!(
            conn.scm_override, None,
            "no key: the process-wide setting decides"
        );
    }

    /// Every single-connection path (hook, compile, sync, hot-reload) reads through this loader:
    /// with several instances it takes the one IRIS_SERVER names, and refuses without one.
    #[test]
    fn the_loader_takes_the_instance_iris_server_names() {
        let saved = std::env::var("IRIS_SERVER").ok();
        load_in(Some(TWO), |root| {
            std::env::remove_var("IRIS_SERVER");
            let err = load_workspace_config(Some(root)).unwrap_err();
            assert_eq!(err.problem, ConfigProblem::Instances, "{err}");
            assert!(err.message().contains("a, b"), "{}", err.message());
            std::env::set_var("IRIS_SERVER", "b");
            let cfg = load_workspace_config(Some(root)).unwrap().unwrap();
            assert_eq!(cfg.host.as_deref(), Some("hb"));
            let listed = load_instances(Some(root)).unwrap().unwrap().0;
            let names: Vec<&str> = listed.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(
                names,
                ["a", "b"],
                "the pool ignores IRIS_SERVER and serves every instance"
            );
            assert_eq!(listed[1].1.namespace, "NB");
        });
        match saved {
            Some(v) => std::env::set_var("IRIS_SERVER", v),
            None => std::env::remove_var("IRIS_SERVER"),
        }
    }

    // ── #312: absent / unreadable / unparseable are three different answers ───

    /// Writes a config file into a temp dir and loads it through the real resolver.
    ///
    /// `OBJECTSCRIPT_WORKSPACE` outranks the `workspace_path` argument inside `workspace_root`, so it
    /// is removed for the duration — otherwise a developer with it set in their shell would have
    /// these tests silently read a different directory and pass for the wrong reason.
    fn load_in<T>(contents: Option<&str>, f: impl FnOnce(&str) -> T) -> T {
        let dir = tempfile::tempdir().expect("tempdir");
        if let Some(c) = contents {
            std::fs::write(dir.path().join(".iris-agentic-dev.toml"), c).expect("write config");
        }
        let prev = std::env::var("OBJECTSCRIPT_WORKSPACE").ok();
        std::env::remove_var("OBJECTSCRIPT_WORKSPACE");
        let out = f(dir.path().to_str().expect("utf8 tempdir"));
        if let Some(p) = prev {
            std::env::set_var("OBJECTSCRIPT_WORKSPACE", p);
        }
        out
    }

    /// No file at all is the ONE case where falling through to the environment is right.
    #[test]
    fn an_absent_config_is_ok_none_not_an_error() {
        load_in(None, |root| match load_workspace_config(Some(root)) {
            Ok(None) => {}
            other => panic!(
                "no config file must mean 'the defaults apply', not an error or a config; got \
                     {:?}",
                other.map(|o| o.map(|c| c.container))
            ),
        });
    }

    /// THE assertion for #312. Before it, this returned `None` — identical to "no config file" — and
    /// the caller then connected via IRIS_HOST/auto-discovery to a different instance.
    #[test]
    fn a_malformed_config_is_an_error_not_a_silent_fallback() {
        load_in(
            Some("container = \"missing-quote\nnamespace = APP\n"),
            |root| {
                let err = load_workspace_config(Some(root))
                    .expect_err("a config file that is not valid TOML must NOT read as absent");
                assert_eq!(err.problem, ConfigProblem::Unparseable);
                assert!(
                !err.detail.is_empty(),
                "the TOML error must survive — it names the line, and it is the only thing that \
                 says WHICH key is wrong"
            );
                assert!(
                    err.message().contains("refusing to continue"),
                    "the message must say the caller stops, not merely that something was odd: {}",
                    err.message()
                );
            },
        );
    }

    /// Written because a mutation SURVIVED: collapsing the unreadable branch back to `Ok(None)` —
    /// the original defect on that path — broke no test. `a_malformed_config_is_an_error_...` covers
    /// only the PARSE failure, so `ConfigProblem::Unreadable` had no coverage at all and could have
    /// been silently reverted.
    ///
    /// The file is created as a DIRECTORY rather than chmod'd: `.exists()` is true for a directory so
    /// the loader selects it, and `read_to_string` then fails with EISDIR on every platform this runs
    /// on. A permissions-based test would pass vacuously when the suite runs as root, which is
    /// exactly how CI containers run.
    #[test]
    fn an_unreadable_config_is_an_error_not_a_silent_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join(".iris-agentic-dev.toml"))
            .expect("create the config path as a directory");
        let prev = std::env::var("OBJECTSCRIPT_WORKSPACE").ok();
        std::env::remove_var("OBJECTSCRIPT_WORKSPACE");

        let root = dir.path().to_str().expect("utf8 tempdir");
        let err = load_workspace_config(Some(root))
            .expect_err("a config path that cannot be read must NOT read as absent");
        assert_eq!(
            err.problem,
            ConfigProblem::Unreadable,
            "must be classified as unreadable, not unparseable — the two want different fixes"
        );
        assert!(
            !err.detail.is_empty(),
            "the IO error must survive: it is what tells the user it is a directory, or a \
             permissions problem, or a dangling symlink"
        );

        // The silent sibling must agree (it was the one with no log line at all).
        assert!(
            load_workspace_config_with_path(Some(root)).is_err(),
            "load_workspace_config_with_path must reject an unreadable file too"
        );

        if let Some(p) = prev {
            std::env::set_var("OBJECTSCRIPT_WORKSPACE", p);
        }
    }

    /// A valid file still loads, or the test above could be satisfied by rejecting everything.
    #[test]
    fn a_valid_config_still_loads() {
        load_in(
            Some("container = \"my-iris\"\nnamespace = \"APP\"\npassword = \"test-pw\"\n"),
            |root| {
                let cfg = load_workspace_config(Some(root))
                    .expect("valid TOML must not error")
                    .expect("valid TOML must not read as absent");
                assert_eq!(cfg.container.as_deref(), Some("my-iris"));
                assert_eq!(cfg.namespace.as_deref(), Some("APP"));
            },
        );
    }

    /// The two loaders must agree. They had DIFFERENT behaviour before #312 — `load_workspace_config`
    /// logged a warning, `load_workspace_config_with_path` was completely silent — which is the
    /// same-defect-at-two-layers shape where fixing the one you noticed leaves the sibling looking
    /// more trustworthy than it is.
    #[test]
    fn both_loaders_agree_about_a_malformed_config() {
        load_in(Some("this is not toml = = =\n"), |root| {
            let plain = load_workspace_config(Some(root));
            let with_path = load_workspace_config_with_path(Some(root));
            assert!(plain.is_err(), "load_workspace_config must reject it");
            assert!(
                with_path.is_err(),
                "load_workspace_config_with_path must reject it too — it was the silent one"
            );
            assert_eq!(
                plain.unwrap_err().problem,
                with_path.unwrap_err().problem,
                "both loaders must classify the same file the same way"
            );
        });
    }

    /// An explicit connection outranks the file, so a broken file must not block someone who passed
    /// `--host`. This is the documented way out of the abort, and it needs to actually work.
    #[test]
    fn an_explicit_connection_bypasses_a_broken_config() {
        load_in(Some("nonsense = = =\n"), |root| {
            let explicit = IrisConnection::new(
                "http://localhost:52773".to_string(),
                "USER".to_string(),
                "_SYSTEM".to_string(),
                "SYS".to_string(),
                DiscoverySource::ExplicitFlag,
            );
            let got = apply_workspace_config(Some(explicit), Some(root), "USER");
            assert!(
                got.is_ok(),
                "an explicit --host must not be blocked by a file it does not consult"
            );
            assert!(
                got.unwrap().is_some(),
                "the explicit connection must survive"
            );
        });
    }

    // ── issue #21: config path threading + Docker source ─────────────────────
    #[test]
    fn apply_with_path_returns_loaded_path_and_none_when_explicit() {
        use crate::iris::connection::DiscoverySource;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".iris-agentic-dev.toml"),
            "host = \"path-host\"\nweb_port = 52773\npassword = \"test-pw\"\n",
        )
        .unwrap();
        let ws = dir.path().to_str().unwrap();

        let (conn, path) = apply_workspace_config_with_path(None, Some(ws), "USER")
            .expect("a valid config must not be an error (#312)");
        let conn = conn.expect("connection from config");
        assert!(conn.base_url.contains("path-host"));
        assert!(
            path.expect("config path")
                .ends_with(".iris-agentic-dev.toml"),
            "returned path must point at the loaded file"
        );

        // Explicit connection wins and returns no path.
        let explicit = IrisConnection::new(
            "http://explicit:52773",
            "USER",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        let (conn, path) = apply_workspace_config_with_path(Some(explicit), Some(ws), "USER")
            .expect("an explicit connection must not be an error (#312)");
        assert!(conn.unwrap().base_url.contains("explicit"));
        assert!(path.is_none());
    }

    #[test]
    fn host_plus_container_reports_docker_source() {
        use crate::iris::connection::DiscoverySource;
        let cfg = WorkspaceConfig {
            host: Some("localhost".into()),
            container: Some("my-iris".into()),
            ..Default::default()
        };
        let conn = workspace_config_to_connection(&cfg, "USER").expect("connection");
        match conn.source {
            DiscoverySource::Docker { ref container_name } => {
                assert_eq!(container_name, "my-iris")
            }
            ref other => panic!("expected Docker source exposing the container, got {other:?}"),
        }
    }

    #[test]
    fn web_port_accepts_port_alias() {
        let cfg: WorkspaceConfig = toml::from_str("host = \"h\"\nport = 43080\n").unwrap();
        assert_eq!(cfg.web_port, Some(43080));
    }

    #[test]
    fn toml_template_native_section_before_container() {
        let content = generate_toml_content("my-iris", "USER");
        let native_pos = content
            .find("Native IRIS")
            .expect("template must contain 'Native IRIS' section header");
        let container_pos = content
            .find("Docker container")
            .expect("template must contain 'Docker container' section header");
        assert!(
            native_pos < container_pos,
            "Native IRIS section must appear before Docker container section"
        );
    }

    #[test]
    fn toml_template_has_port_80_comment() {
        let content = generate_toml_content("my-iris", "USER");
        assert!(
            content.contains("web_port = 80"),
            "template must document port 80 as IIS default"
        );
    }

    #[test]
    fn toml_template_both_sections_commented_by_default() {
        let content = generate_toml_content("my-iris", "USER");
        // Neither host nor container should be active (uncommented) assignments
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') || trimmed.is_empty() {
                continue;
            }
            assert!(
                !trimmed.starts_with("host =") && !trimmed.starts_with("container ="),
                "host and container must be commented out in default template, found: {trimmed}"
            );
        }
    }
}

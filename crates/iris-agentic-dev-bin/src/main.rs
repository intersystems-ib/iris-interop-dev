use anyhow::Result;
use clap::{CommandFactory, Parser, Subcommand};
use std::ffi::OsString;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

mod cmd;

#[derive(Parser)]
#[command(
    name = "iris-interop-dev",
    version,
    about = "CLI and package manager for InterSystems IRIS developer ecosystem",
    long_about = None,
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Enable debug logging
    #[arg(long, global = true)]
    verbose: bool,

    /// List discovered iris-agentic-dev-* plugin commands on PATH
    #[arg(long)]
    list_plugins: bool,

    /// Which IRIS instance of a multi-instance .iris-agentic-dev.toml (`mode = "operate"`, one
    /// `[instance.<name>]` block each) `compile`, `hook` and `sync` use. Required when the file has
    /// several; refused when it has none. The MCP server serves every instance and takes the
    /// name on each tool call instead.
    #[arg(long, global = true, env = "IRIS_SERVER")]
    server: Option<String>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the MCP server (stdio or HTTP transport)
    Mcp(cmd::mcp::McpCommand),
    /// Compile ObjectScript .cls files on IRIS
    Compile(cmd::compile::CompileCommand),
    /// Claude Code hook entry points (see `hook post-edit`)
    Hook(cmd::hook::HookCommand),
    /// Initialize a .iris-agentic-dev.toml workspace config
    Init(cmd::init::InitCommand),
    /// Install packages from iris-agentic-dev.toml
    Install(cmd::install::InstallCommand),
    /// Bring local copies in step with the namespace (iris-legacy-kit source-control modes)
    Sync(cmd::sync::SyncCommand),
    // #86: any other leading token is a plugin invocation — `iris-interop-dev <name> [args…]`
    // execs `iris-agentic-dev-<name>` from PATH. Declaring this variant is what turns on clap's
    // allow_external_subcommands; without it clap exits 2 with "unrecognized subcommand" and the
    // fallback below is unreachable. OsString (not String) so a non-UTF-8 argument reaches the
    // plugin intact instead of dying at parse time. clap's derive requires this exact spelling —
    // `Vec<std::ffi::OsString>` is rejected by the macro.
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

/// A file handle shared by the tracing layer. Cloned per write; a poisoned lock is
/// recovered rather than panicked on — losing a log line must never take the server
/// down, since logging is a diagnostic aid, not a feature.
#[derive(Clone)]
struct FileSink(Arc<Mutex<std::fs::File>>);

impl Write for FileSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        let mut f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f.flush()
    }
}

/// Issue #58: traces used to exist only on stderr, which an MCP stdio client does
/// not persist — so nothing survived a session, exactly when a post-mortem is
/// wanted. `IRIS_LOG_FILE=<path>` mirrors the same output (same RUST_LOG/--verbose
/// filter) to a file, appending, and is off unless set.
///
/// Opening the file must never be fatal: on failure we warn once on stderr and run
/// without it.
fn init_tracing(verbose: bool) {
    let filter = EnvFilter::from_default_env().add_directive(if verbose {
        tracing::Level::DEBUG.into()
    } else {
        tracing::Level::WARN.into()
    });
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(false);

    let sink = std::env::var("IRIS_LOG_FILE")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .and_then(|path| match open_log_file(&path) {
            Ok(sink) => Some(sink),
            Err(e) => {
                eprintln!("iris-interop-dev: cannot write IRIS_LOG_FILE={path}: {e} — continuing without a log file");
                None
            }
        });

    match sink {
        Some(sink) => {
            let file_layer = tracing_subscriber::fmt::layer()
                .with_writer(move || sink.clone())
                .with_ansi(false);
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .with(file_layer)
                .init();
        }
        None => {
            tracing_subscriber::registry()
                .with(filter)
                .with(stderr_layer)
                .init();
        }
    }
}

/// Open the log file for append and stamp a session banner, so consecutive runs in
/// one file are separable and every session records which build produced it.
/// Deliberately records no environment values — IRIS_PASSWORD must never land here.
fn open_log_file(path: &str) -> std::io::Result<FileSink> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let _ = writeln!(
        file,
        "=== iris-interop-dev {} session start {} pid={} ===",
        env!("CARGO_PKG_VERSION"),
        chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ"),
        std::process::id()
    );
    Ok(FileSink(Arc::new(Mutex::new(file))))
}

/// #465: a hand-built runtime rather than `#[tokio::main]`, purely so that `shutdown_timeout`
/// below has a hook point.
///
/// A dropped `ScratchGuard` sends its DELETE from a detached task. Without a bounded window at
/// exit that task is dropped before it is ever polled, and the scratch class leaks after all —
/// the guard would be correct and inert. Two seconds is one HTTP round trip to a local instance
/// with room to spare, and it is an upper bound, not a wait: a process with nothing in flight
/// exits immediately.
///
/// #438: after the runtime, every CSP session the process opened is ended, so none holds a licence
/// connection until the web application's timeout. A SIGTERM or Ctrl-C (an MCP client stopping its
/// server) takes the same way out instead of killing the process before the logout.
fn main() -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let outcome = rt.block_on(async {
        tokio::select! {
            result = run() => Outcome::Finished(result),
            signal = shutdown_signal() => Outcome::Signalled(signal),
        }
    });
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    iris_agentic_dev_core::iris::csp_session::logout_blocking(LOGOUT_TIMEOUT);
    match outcome {
        Outcome::Finished(result) => result,
        Outcome::Signalled(code) => std::process::exit(code),
    }
}

/// How long the logout at exit may take in all. A session it cannot end still times out on its own.
const LOGOUT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

enum Outcome {
    Finished(Result<()>),
    /// The exit code for the signal, 128 + its number.
    Signalled(i32),
}

/// The first SIGTERM or Ctrl-C, as the exit code a shell gives it.
async fn shutdown_signal() -> i32 {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = term.recv() => 143,
                _ = tokio::signal::ctrl_c() => 130,
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                130
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
        130
    }
}

/// `std::process::exit` for a command that may have opened CSP sessions: ends them first (#438),
/// which the exit itself would skip.
pub(crate) fn exit(code: i32) -> ! {
    iris_agentic_dev_core::iris::csp_session::logout_blocking(LOGOUT_TIMEOUT);
    std::process::exit(code)
}

async fn run() -> Result<()> {
    let cli = Cli::parse();

    init_tracing(cli.verbose);

    // S5: the config loader reads the instance choice from IRIS_SERVER, so `--server` is handed to
    // it there: every single-connection path then gets the same answer without its own plumbing.
    if let Some(server) = cli.server.as_deref() {
        std::env::set_var("IRIS_SERVER", server);
    }

    if cli.list_plugins {
        cmd::plugin::list_plugins();
        return Ok(());
    }

    match cli.command {
        Some(Commands::Mcp(cmd)) => cmd.run().await,
        Some(Commands::Compile(cmd)) => cmd.run().await,
        Some(Commands::Hook(cmd)) => cmd.run().await,
        Some(Commands::Init(cmd)) => cmd.run().await,
        Some(Commands::Install(cmd)) => cmd.run().await,
        Some(Commands::Sync(cmd)) => cmd.run().await,
        Some(Commands::External(argv)) => {
            // clap always puts the command name first; stay defensive rather than index.
            let Some((name, rest)) = argv.split_first() else {
                eprintln!(
                    "iris-interop-dev: empty command. Run `iris-interop-dev --help` for usage."
                );
                std::process::exit(1);
            };
            // #86: the built-in names come from clap, so the "not a built-in subcommand
            // (…)" message and the near-miss tip cannot drift from the actual CLI.
            let command = Cli::command();
            let builtins: Vec<&str> = command
                .get_subcommands()
                .map(|c| c.get_name())
                .filter(|n| *n != "external")
                .collect();
            // Never returns Ok: it execs the plugin, or exits 1 with a message when
            // no such plugin is on PATH.
            cmd::plugin::try_dispatch_plugin(&name.to_string_lossy(), rest, &builtins)
        }
        None => {
            eprintln!("Run `iris-interop-dev --help` for usage.");
            std::process::exit(1);
        }
    }
}

/// The help text names files the commands actually use.
///
/// Both of these were wrong, and a user reads them before anything else:
///
/// * `init --help` said "Initialize a .iris-dev.toml workspace config" while `init` writes
///   `.iris-agentic-dev.toml`. `.iris-dev.toml` is not a typo — it is the LEGACY name
///   `workspace_config` still falls back to, whose own log line says "consider renaming to
///   .iris-agentic-dev.toml". So the first line of the help pointed at the deprecated file while the
///   `--force` flag two lines below named the current one. One help screen, two answers.
/// * `install --help` said "Install packages from iris-dev.toml". `install` reads
///   `iris-agentic-dev.toml` and its own error text says so, so the documented filename was one the
///   command would never open.
#[cfg(test)]
mod help_text_names_the_real_file {
    use super::*;

    fn about_of(name: &str) -> String {
        Cli::command()
            .get_subcommands()
            .find(|c| c.get_name() == name)
            .unwrap_or_else(|| panic!("no `{name}` subcommand — did it get renamed?"))
            .get_about()
            .map(|s| s.to_string())
            .unwrap_or_else(|| panic!("`{name}` has no about text"))
    }

    #[test]
    fn init_help_names_the_file_init_writes() {
        let about = about_of("init");
        // The control: the about text really names a file, so the check below means something.
        assert!(
            about.contains(".toml"),
            "init about names no file: {about:?}"
        );
        assert!(
            about.contains(".iris-agentic-dev.toml"),
            "init writes .iris-agentic-dev.toml but its help says {about:?}"
        );
    }

    /// The legacy name must not be what a new user is told to create. It stays SUPPORTED — this is
    /// about what the help advertises, not about dropping the fallback.
    #[test]
    fn init_help_does_not_advertise_the_legacy_name() {
        let about = about_of("init");
        let without_current = about.replace(".iris-agentic-dev.toml", "");
        assert!(
            !without_current.contains(".iris-dev.toml"),
            "init help advertises the legacy .iris-dev.toml: {about:?}"
        );
    }

    #[test]
    fn install_help_names_the_manifest_install_reads() {
        let about = about_of("install");
        assert!(
            about.contains(".toml"),
            "install about names no file: {about:?}"
        );
        assert!(
            about.contains("iris-agentic-dev.toml"),
            "install reads iris-agentic-dev.toml but its help says {about:?}"
        );
    }
}

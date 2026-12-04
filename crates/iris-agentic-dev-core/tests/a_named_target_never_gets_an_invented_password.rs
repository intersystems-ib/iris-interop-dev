//! A connection that names its target never gets a password nobody wrote down.
//!
//! `.iris-agentic-dev.toml` and `--host` say WHICH instance to reach. When neither they nor
//! `IRIS_PASSWORD` gave a password, the connection used `SYS`, silently: against an instance whose
//! password is `SYS` it connected with a credential nobody chose, and against any other it failed
//! with a 401 naming no cause. #189 removed the same fallback from the VS Code reader; these are
//! the connection-file and flag paths.
//!
//! The environment-only path (`IRIS_HOST` with no `IRIS_PASSWORD`) and the blind scans keep the
//! documented `SYS` default: the README's variable table promises it.
#![allow(clippy::zombie_processes)]

use iris_agentic_dev_core::iris::workspace_config::{
    load_workspace_config, workspace_config_to_connection,
};
use std::io::Write;
use std::process::Command;

// The loader reads IRIS_PASSWORD and `workspace_config_to_connection` sets it as a side effect, so
// every test that touches either takes this guard (the #95 shape, see test_workspace_config.rs).
fn env_guard() -> crate::process_env::EnvSnapshot {
    // The snapshot puts every key back as it was when the test ends, so clearing them here
    // no longer removes the caller's values for the tests that run after this one.
    let g = crate::process_env::env_snapshot();
    for k in [
        "OBJECTSCRIPT_WORKSPACE",
        "IRIS_NAMESPACE",
        "IRIS_CONTAINER",
        "IRIS_WEB_PREFIX",
        "IRIS_SCHEME",
        "IRIS_USERNAME",
        "IRIS_PASSWORD",
    ] {
        crate::process_env::remove_env(k);
    }
    g
}

fn dir_with_toml(contents: &str) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let mut f = std::fs::File::create(dir.path().join(".iris-agentic-dev.toml")).unwrap();
    f.write_all(contents.as_bytes()).unwrap();
    dir
}

// ── the connection file ──────────────────────────────────────────────────────────────────────

#[test]
fn a_file_naming_a_host_without_a_password_is_refused() {
    let _g = env_guard();
    let dir = dir_with_toml("host = \"iris.example.com\"\nweb_port = 52773\n");
    let result = load_workspace_config(Some(dir.path().to_str().unwrap()));
    let msg = match result {
        Err(e) => e.message(),
        Ok(cfg) => panic!(
            "a file naming a host, with no password in it and IRIS_PASSWORD unset, must be refused; \
             it loaded, and connects as {:?}",
            cfg.as_ref()
                .and_then(|c| workspace_config_to_connection(c, "USER"))
                .map(|c| c.password)
        ),
    };
    assert!(
        msg.contains("password =") && msg.contains("IRIS_PASSWORD"),
        "the refusal must name both ways to supply the password: {msg}"
    );
}

#[test]
fn a_file_naming_a_container_without_a_password_is_refused() {
    let _g = env_guard();
    let dir = dir_with_toml("container = \"some-iris\"\n");
    assert!(
        load_workspace_config(Some(dir.path().to_str().unwrap())).is_err(),
        "a container is a target too: discovery would reach it with the default password"
    );
}

#[test]
fn iris_password_supplies_the_password_the_file_leaves_out() {
    let _g = env_guard();
    crate::process_env::set_env("IRIS_PASSWORD", "from-the-environment");
    let dir = dir_with_toml("host = \"iris.example.com\"\n");
    let cfg = load_workspace_config(Some(dir.path().to_str().unwrap()))
        .expect("IRIS_PASSWORD is set, so the file is usable")
        .expect("the file is there");
    let conn = workspace_config_to_connection(&cfg, "USER").expect("a host is a connection");
    assert_eq!(conn.password, "from-the-environment");
}

#[test]
fn a_password_in_the_file_is_used() {
    let _g = env_guard();
    let dir = dir_with_toml("host = \"iris.example.com\"\npassword = \"from-the-file\"\n");
    let cfg = load_workspace_config(Some(dir.path().to_str().unwrap()))
        .expect("a file with a password is usable")
        .expect("the file is there");
    let conn = workspace_config_to_connection(&cfg, "USER").expect("a host is a connection");
    assert_eq!(conn.password, "from-the-file");
}

/// `docker_only` never makes an HTTP call, so it has no use for a password.
#[test]
fn a_docker_only_file_needs_no_password() {
    let _g = env_guard();
    let dir = dir_with_toml("container = \"some-iris\"\ndocker_only = true\n");
    assert!(
        matches!(
            load_workspace_config(Some(dir.path().to_str().unwrap())),
            Ok(Some(_))
        ),
        "docker_only reaches IRIS through docker exec, not with a password"
    );
}

/// A file that names no target chooses nothing, so it is not the place a password is missing from:
/// the cascade below it answers, with its own rules.
#[test]
fn a_file_naming_no_target_needs_no_password() {
    let _g = env_guard();
    let dir = dir_with_toml("web_port = 45080\nnamespace = \"APP\"\n");
    assert!(matches!(
        load_workspace_config(Some(dir.path().to_str().unwrap())),
        Ok(Some(_))
    ));
}

// ── the binary: the hook and `--host` ────────────────────────────────────────────────────────

fn iris_dev_bin() -> std::path::PathBuf {
    let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    path.pop();
    path.pop();
    path.push("target/debug/iris-interop-dev");
    assert!(
        path.exists(),
        "{} is missing — run `cargo build --workspace` first. This test refuses to pass without \
         exercising the binary.",
        path.display()
    );
    path
}

/// A command with none of the connection variables, run from `dir` as its workspace.
fn command_in(dir: &std::path::Path) -> Command {
    let mut c = Command::new(iris_dev_bin());
    c.current_dir(dir)
        .env("OBJECTSCRIPT_WORKSPACE", dir)
        .env("CLAUDE_PROJECT_DIR", dir);
    for k in [
        "IRIS_HOST",
        "IRIS_WEB_PORT",
        "IRIS_CONTAINER",
        "IRIS_USERNAME",
        "IRIS_PASSWORD",
        "IRIS_NAMESPACE",
        "IRIS_WEB_PREFIX",
        "IRIS_SCHEME",
    ] {
        c.env_remove(k);
    }
    c
}

/// The ledger's case: the hook, a connection file naming a host, no password anywhere. Nothing
/// listens on port 9. Before the fix the hook took `SYS` and tried the upload, and its block said
/// only that the upload did not reach IRIS.
fn run_hook(password_env: Option<&str>) -> std::process::Output {
    let dir = dir_with_toml("host = \"127.0.0.1\"\nweb_port = 9\nnamespace = \"USER\"\n");
    let src = dir.path().join("Probe.mac");
    std::fs::write(&src, "ROUTINE Probe\n quit\n").unwrap();
    let payload = serde_json::json!({
        "hook_event_name": "PostToolUse",
        "cwd": dir.path(),
        "tool_input": {"file_path": src},
    });
    let mut cmd = command_in(dir.path());
    cmd.args(["hook", "post-edit"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(p) = password_env {
        cmd.env("IRIS_PASSWORD", p);
    }
    let mut child = cmd.spawn().expect("spawn the hook");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().expect("the hook exits")
}

#[test]
fn the_hook_refuses_a_connection_file_without_a_password() {
    let out = run_hook(None);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "the hook must block (exit 2), not compile with an invented password. stderr: {stderr}"
    );
    assert!(
        stderr.contains("IRIS_PASSWORD") && stderr.contains("password ="),
        "the block must say what to set: {stderr}"
    );
    assert!(
        !stderr.contains("did not reach IRIS"),
        "the hook must refuse before it sends anything: {stderr}"
    );
}

/// The control: with IRIS_PASSWORD set, the same file is usable. The hook gets as far as the
/// upload, which fails because nothing listens on port 9.
#[test]
fn the_hook_takes_the_password_from_iris_password() {
    let out = run_hook(Some("from-the-environment"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("did not reach IRIS") && !stderr.contains("IRIS_PASSWORD"),
        "IRIS_PASSWORD was set: the hook must try the upload, not refuse the file: {stderr}"
    );
}

#[test]
fn compile_with_host_and_no_password_is_refused() {
    let dir = tempfile::TempDir::new().unwrap();
    // The file exists, so `compile` gets as far as the connection.
    std::fs::write(dir.path().join("Probe.cls"), "Class Probe {}\n").unwrap();
    let out = command_in(dir.path())
        .args([
            "compile",
            "Probe.cls",
            "--host",
            "127.0.0.1",
            "--web-port",
            "9",
        ])
        .output()
        .expect("spawn compile");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_ne!(out.status.code(), Some(0), "{text}");
    assert!(
        text.contains("--password") && text.contains("IRIS_PASSWORD"),
        "--host with no password must be refused, naming both ways to give one: {text}"
    );
}

/// The server's own `--host` path. Its stdin is closed, so a server that did start would read EOF
/// and exit 0: only a refusal exits non-zero.
#[test]
fn mcp_with_host_and_no_password_refuses_to_start() {
    let dir = tempfile::TempDir::new().unwrap();
    let out = command_in(dir.path())
        .args(["mcp", "--host", "127.0.0.1", "--web-port", "9"])
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn mcp");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("--password") && stderr.contains("IRIS_PASSWORD"),
        "--host with no password must be refused at startup, naming both ways to give one: {stderr}"
    );
}

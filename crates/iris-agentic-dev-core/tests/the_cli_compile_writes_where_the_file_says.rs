//! The `compile` subcommand had the defect #540 fixed in the hook, one layer over.
//!
//! Found on a Windows instance (AWS campaign, 2026-12-21): a project whose `.iris-agentic-dev.toml`
//! named namespace LEGACY ran `iris-interop-dev compile` and seven classes landed in USER. The
//! connection came from the file — right host, port and credentials — while every URL was built
//! from `--namespace`, whose clap default was `USER`. In the same run, `compile src/rtn/X.mac`
//! printed ✓ for a routine it never uploaded (a path read as a document NAME), a folder failed
//! with an empty `✗ Error []: `, and `compile --help` printed `[env: IRIS_PASSWORD=<password>]`.
//!
//! Each test runs the real binary against a mock IRIS, from a folder holding the config file, and
//! asserts on the requests that left the process: where a write goes is only visible there.
#![allow(clippy::zombie_processes)]

use std::process::Command;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn bin() -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.pop();
    p.pop();
    p.push("target/debug/iris-interop-dev");
    assert!(
        p.exists(),
        "{} is missing - run `cargo build --workspace` first; this test must not pass without \
         exercising the binary",
        p.display()
    );
    p
}

async fn iris() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for Windows (x86-64) 2026.1 (Build 235U)",
                                   "api": 8, "namespaces": ["%SYS", "USER", "LEGACY"]}}
        })))
        .mount(&server)
        .await;
    // The SystemMode question and any other query: no rows, no error.
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [], "result": {"content": []}
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": "x", "status": "", "ts": "2026-12-21 00:00:00.000"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/compile$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": ["Compilation finished successfully in 0.001s."],
            "result": {"content": []}
        })))
        .mount(&server)
        .await;
    server
}

/// A project folder with a config file naming `LEGACY`, and the sources the tests compile.
fn project(port: u16) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join(".iris-agentic-dev.toml"),
        format!("host = \"127.0.0.1\"\nweb_port = {port}\nnamespace = \"LEGACY\"\n"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src/rtn")).unwrap();
    std::fs::write(
        dir.path().join("src/rtn/OMUTL.mac"),
        "ROUTINE OMUTL\nOMUTL ; utilities\n quit\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/rtn/NOHDR.mac"),
        "NOHDR ; no header\n quit\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("Thing.cls"), "Class OM.Thing\n{\n}\n").unwrap();
    dir
}

fn compile(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .arg("compile")
        .args(args)
        .current_dir(dir)
        .env("IRIS_USERNAME", "_SYSTEM")
        .env("IRIS_PASSWORD", "SYS")
        .env_remove("IRIS_HOST")
        .env_remove("IRIS_NAMESPACE")
        .env_remove("IRIS_SERVER")
        .env_remove("IRIS_CONTAINER")
        .env_remove("OBJECTSCRIPT_WORKSPACE")
        .output()
        .expect("spawn compile")
}

/// Method and path of every request past the connect-time probe.
async fn writes(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() == "PUT" || r.url.path().ends_with("/action/compile"))
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect()
}

#[tokio::test]
async fn a_class_goes_to_the_namespace_the_config_file_names() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = compile(dir.path(), &["Thing.cls", "--format", "json"]);
    let w = writes(&server).await;
    assert_eq!(w.len(), 2, "one upload and one compile: {w:?} {out:?}");
    for r in &w {
        assert!(
            r.contains("/LEGACY/"),
            "every write must go to LEGACY, the file's namespace: {w:?}"
        );
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(v["namespace"], "LEGACY", "{v}");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

/// The control for the test above: an explicit `--namespace` still outranks the file. Without it,
/// a binary that ignored the flag entirely would pass.
#[tokio::test]
async fn an_explicit_namespace_flag_still_wins() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = compile(
        dir.path(),
        &["Thing.cls", "--namespace", "OTHER", "--format", "json"],
    );
    let w = writes(&server).await;
    assert_eq!(w.len(), 2, "{w:?} {out:?}");
    assert!(
        w.iter()
            .all(|r| r.contains("/OTHER/") && !r.contains("/LEGACY/")),
        "{w:?}"
    );
}

#[tokio::test]
async fn a_routine_file_is_uploaded_before_it_is_compiled() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = compile(dir.path(), &["src/rtn/OMUTL.mac", "--format", "json"]);
    let w = writes(&server).await;
    assert_eq!(
        w,
        vec![
            "PUT /api/atelier/v8/LEGACY/doc/OMUTL.mac".to_string(),
            "POST /api/atelier/v8/LEGACY/action/compile".to_string()
        ],
        "the routine is named from its header, uploaded, then compiled: {out:?}"
    );
}

#[tokio::test]
async fn a_routine_file_without_a_header_is_refused_and_nothing_is_sent() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = compile(dir.path(), &["src/rtn/NOHDR.mac", "--format", "json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json");
    assert_eq!(v["error_code"], "NO_ROUTINE_HEADER", "{v}");
    assert_eq!(out.status.code(), Some(1));
    assert!(writes(&server).await.is_empty());
}

#[tokio::test]
async fn a_folder_is_refused_with_a_message_and_nothing_is_sent() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = compile(dir.path(), &["src"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("IS_A_DIRECTORY"), "{err}");
    assert!(err.contains("Nothing was compiled"), "{err}");
    assert_eq!(out.status.code(), Some(1));
    assert!(writes(&server).await.is_empty());
}

/// A failed compile in text mode used to print `✗ Error []: ` and nothing else.
#[tokio::test]
async fn a_failed_compile_says_what_failed_in_text_mode() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS 2026.1", "api": 8, "namespaces": ["LEGACY"]}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/compile$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [{"error": "ERROR #5018: Routine 'NOSUCH.mac' does not exist"}]},
            "console": [], "result": {"content": []}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [], "result": {"content": []}
        })))
        .mount(&server)
        .await;
    let dir = project(server.address().port());
    let out = compile(dir.path(), &["NOSUCH.mac"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("#5018"),
        "the IRIS error must be printed: {err}"
    );
    assert!(!err.contains("Error []"), "{err}");
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn help_never_prints_the_password() {
    for sub in ["compile", "mcp"] {
        let out = Command::new(bin())
            .args([sub, "--help"])
            .env("IRIS_PASSWORD", "pw-must-not-show-7731")
            .output()
            .expect("spawn");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("IRIS_PASSWORD"),
            "control: the help must still name the variable: {text}"
        );
        assert!(
            !text.contains("pw-must-not-show-7731"),
            "{sub} --help printed the password"
        );
    }
}

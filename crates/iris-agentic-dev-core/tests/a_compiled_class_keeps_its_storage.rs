//! A compile changes the class IRIS holds, and the edit hook has to follow.
//!
//! Found in the AWS campaign (2026-12-21). Compiling a persistent class makes IRIS generate its
//! Storage block (or add a slot for a new property) and moves the document's timestamp. Measured
//! on IRIS 2026.1: a class saved at ts T and compiled reads back with a Storage block at a later
//! ts, and a save checked against T answers 409. The hook recorded T at the save, before its own
//! compile, so in client mode the NEXT edit of every persistent class was refused as "someone
//! changed it in IRIS", and in every mode the file never got the Storage block that belongs in it.
//!
//! The first half pins `with_iris_storage`, which puts IRIS's Storage blocks into the file and
//! changes nothing else. The second runs the real binary's hook against a mock IRIS whose class
//! gains a Storage block and a new timestamp when compiled, and asserts on the file, the record
//! and the next save's `If-None-Match`.
#![allow(clippy::zombie_processes)]

use iris_agentic_dev_core::sync::with_iris_storage;
use std::process::{Command, Stdio};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LOCAL: &str = "Class HOSP.MSG.Req Extends Ens.Request\n{\n\nProperty MRN As %String;\n\nMethod Show() As %String\n{\n    Quit ..MRN\n}\n\n}\n";

const STORAGE: &str = "Storage Default\n{\n<Data name=\"ReqDefaultData\">\n<Subscript>\"Req\"</Subscript>\n<Value name=\"1\">\n<Value>MRN</Value>\n</Value>\n</Data>\n<DefaultData>ReqDefaultData</DefaultData>\n<Type>%Storage.Persistent</Type>\n}";

/// The class as IRIS holds it after the compile: its own serialisation of the members (here a
/// blank line more), and the Storage block at the end.
fn iris_text(storage: &str) -> String {
    format!("Class HOSP.MSG.Req Extends Ens.Request\n{{\n\nProperty MRN As %String;\n\n\nMethod Show() As %String\n{{\n    Quit ..MRN\n}}\n\n{storage}\n\n}}\n")
}

#[test]
fn a_file_without_storage_gets_irises_block_before_the_closing_brace_and_nothing_else_changes() {
    let out = with_iris_storage(LOCAL, &iris_text(STORAGE)).expect("the block is missing");
    let expected = format!(
        "Class HOSP.MSG.Req Extends Ens.Request\n{{\n\nProperty MRN As %String;\n\nMethod Show() As %String\n{{\n    Quit ..MRN\n}}\n\n{STORAGE}\n\n}}\n"
    );
    // The member section is the file's own (one blank line, not IRIS's two).
    assert_eq!(out, expected);
}

#[test]
fn the_same_storage_changes_nothing() {
    let with = with_iris_storage(LOCAL, &iris_text(STORAGE)).unwrap();
    assert_eq!(with_iris_storage(&with, &iris_text(STORAGE)), None);
}

#[test]
fn a_changed_storage_replaces_the_files_and_is_never_duplicated() {
    let with = with_iris_storage(LOCAL, &iris_text(STORAGE)).unwrap();
    let grown = STORAGE.replace(
        "</Data>",
        "<Value name=\"2\">\n<Value>Country</Value>\n</Value>\n</Data>",
    );
    let out = with_iris_storage(&with, &iris_text(&grown)).expect("the slot is new");
    assert_eq!(out.matches("Storage Default").count(), 1, "{out}");
    assert!(out.contains("<Value>Country</Value>"), "{out}");
    assert!(out.ends_with("</Data>\n<DefaultData>ReqDefaultData</DefaultData>\n<Type>%Storage.Persistent</Type>\n}\n\n}\n"), "{out}");
}

#[test]
fn crlf_line_ends_are_kept() {
    let crlf = LOCAL.replace('\n', "\r\n");
    let out = with_iris_storage(&crlf, &iris_text(STORAGE)).unwrap();
    assert!(out.contains("Storage Default\r\n{\r\n"), "{out:?}");
    assert!(
        !out.replace("\r\n", "").contains('\n'),
        "a bare LF crept in: {out:?}"
    );
}

#[test]
fn a_class_iris_holds_without_storage_leaves_the_file_alone() {
    assert_eq!(with_iris_storage(LOCAL, LOCAL), None);
    // Nor does it remove a block the file has.
    let with = with_iris_storage(LOCAL, &iris_text(STORAGE)).unwrap();
    assert_eq!(with_iris_storage(&with, LOCAL), None);
}

// ── The hook, through the binary ─────────────────────────────────────────────

const T_SAVED: &str = "2026-12-21 10:00:00.000";
const T_COMPILED: &str = "2026-12-21 10:00:00.050";
const T_SECOND: &str = "2026-12-21 10:05:00.000";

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

fn doc_body(ts: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "status": {"errors": []}, "console": [],
        "result": {"name": "HOSP.MSG.Req.cls", "ts": ts, "content": text.lines().collect::<Vec<_>>()}
    })
}

/// Answers the class's reads in turn, the last one repeating: the versions IRIS holds as the hook
/// saves and compiles.
struct Versions {
    reads: Vec<serde_json::Value>,
    n: std::sync::atomic::AtomicUsize,
}

impl Versions {
    fn new(reads: Vec<serde_json::Value>) -> Self {
        Versions {
            reads,
            n: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl wiremock::Respond for Versions {
    fn respond(&self, _: &wiremock::Request) -> ResponseTemplate {
        let i = self.n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ResponseTemplate::new(200).set_body_json(self.reads[i.min(self.reads.len() - 1)].clone())
    }
}

/// A mock IRIS that answers the class's reads with `reads`, in turn.
async fn iris_reading(reads: Vec<serde_json::Value>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for Windows (x86-64) 2026.1 (Build 235U)",
                                   "api": 8, "namespaces": ["%SYS", "USER", "INTEROP"]}}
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
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": "HOSP.MSG.Req.cls", "status": "", "ts": T_SAVED}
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
    // The class's reads, in order; the last answer repeats.
    Mock::given(method("GET"))
        .and(path_regex(r"/doc/HOSP\.MSG\.Req\.cls$"))
        .respond_with(Versions::new(reads))
        .mount(&server)
        .await;
    server
}

/// With a store: the read-back right after the save shows the uploaded text at T_SAVED; the read
/// after the compile, the Storage block at T_COMPILED; after a second save and compile, T_SECOND.
async fn iris() -> MockServer {
    iris_reading(vec![
        doc_body(T_SAVED, LOCAL),
        doc_body(T_COMPILED, &iris_text(STORAGE)),
        doc_body(T_SECOND, &iris_text(STORAGE)),
    ])
    .await
}

fn project(port: u16) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join(".iris-agentic-dev.toml"),
        format!("host = \"127.0.0.1\"\nweb_port = {port}\nnamespace = \"INTEROP\"\n"),
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src/HOSP/MSG")).unwrap();
    std::fs::create_dir_all(dir.path().join(".claude")).unwrap();
    std::fs::write(dir.path().join("src/HOSP/MSG/Req.cls"), LOCAL).unwrap();
    dir
}

/// The hook as iris-dev's post-edit.sh runs it, for an edit of the class file.
fn hook(dir: &std::path::Path, extra: &[&str]) -> std::process::Output {
    let file = dir.join("src/HOSP/MSG/Req.cls");
    let payload = serde_json::json!({
        "hook_event_name": "PostToolUse", "tool_name": "Edit",
        "tool_input": {"file_path": file.to_string_lossy()}
    });
    let mut child = Command::new(bin())
        .args(["hook", "post-edit"])
        .args(extra)
        .current_dir(dir)
        .env("CLAUDE_PROJECT_DIR", dir)
        .env("IRIS_USERNAME", "_SYSTEM")
        .env("IRIS_PASSWORD", "SYS")
        .env_remove("IRIS_HOST")
        .env_remove("IRIS_NAMESPACE")
        .env_remove("IRIS_SERVER")
        .env_remove("IRIS_CONTAINER")
        .env_remove("OBJECTSCRIPT_WORKSPACE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hook");
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    child.wait_with_output().expect("hook output")
}

const SYNCED: &[&str] = &[
    "--sync-store",
    ".claude/iris-dev-sync.json",
    "--truth",
    "files",
];

#[tokio::test]
async fn client_mode_the_file_gets_the_storage_block_and_the_record_is_the_compiled_version() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = hook(dir.path(), SYNCED);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        stdout.contains("Storage block"),
        "the agent is told: {stdout}"
    );

    let file = std::fs::read_to_string(dir.path().join("src/HOSP/MSG/Req.cls")).unwrap();
    assert_eq!(file.matches("Storage Default").count(), 1, "{file}");
    assert!(
        file.starts_with(
            "Class HOSP.MSG.Req Extends Ens.Request\n{\n\nProperty MRN As %String;\n\nMethod"
        ),
        "the rest is the file's own: {file}"
    );

    let store: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join(".claude/iris-dev-sync.json")).unwrap(),
    )
    .unwrap();
    let rec = store.to_string();
    assert!(
        rec.contains(T_COMPILED) && !rec.contains(T_SAVED),
        "the record is the version after the compile: {store}"
    );
}

#[tokio::test]
async fn client_mode_the_next_save_is_checked_against_the_compiled_version() {
    let server = iris().await;
    let dir = project(server.address().port());
    let first = hook(dir.path(), SYNCED);
    assert_eq!(first.status.code(), Some(0), "{first:?}");
    let f = dir.path().join("src/HOSP/MSG/Req.cls");
    let edited = std::fs::read_to_string(&f).unwrap().replace(
        "Property MRN As %String;",
        "Property MRN As %String(MAXLEN = 20);",
    );
    std::fs::write(&f, edited).unwrap();
    let second = hook(dir.path(), SYNCED);
    assert_eq!(second.status.code(), Some(0), "{second:?}");

    let puts: Vec<Option<String>> = server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| r.method.as_str() == "PUT")
        .map(|r| {
            r.headers
                .get("if-none-match")
                .map(|v| v.to_str().unwrap_or("").to_string())
        })
        .collect();
    assert_eq!(puts.len(), 2, "two saves: {puts:?}");
    assert_eq!(
        puts[1].as_deref(),
        Some(T_COMPILED),
        "checked against the version the compile left, not the one before it: {puts:?}"
    );
}

#[tokio::test]
async fn without_a_store_the_file_still_gets_the_storage_block() {
    // No read-back after the save without a store: the only read is the one after the compile.
    let server = iris_reading(vec![doc_body(T_COMPILED, &iris_text(STORAGE))]).await;
    let dir = project(server.address().port());
    let out = hook(dir.path(), &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let file = std::fs::read_to_string(dir.path().join("src/HOSP/MSG/Req.cls")).unwrap();
    assert_eq!(file.matches("Storage Default").count(), 1, "{file}");
}

/// Server and none modes: IRIS is the truth, so the file takes IRIS's compiled text whole, as it
/// does after a save a source-control hook rewrote.
#[tokio::test]
async fn iris_as_the_truth_the_file_gets_irises_compiled_text() {
    let server = iris().await;
    let dir = project(server.address().port());
    let out = hook(
        dir.path(),
        &[
            "--sync-store",
            ".claude/iris-dev-sync.json",
            "--truth",
            "iris",
        ],
    );
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let file = std::fs::read_to_string(dir.path().join("src/HOSP/MSG/Req.cls")).unwrap();
    assert_eq!(
        file,
        iris_text(STORAGE),
        "IRIS's text, its blank lines included"
    );
    let store = std::fs::read_to_string(dir.path().join(".claude/iris-dev-sync.json")).unwrap();
    assert!(store.contains(T_COMPILED), "{store}");
}

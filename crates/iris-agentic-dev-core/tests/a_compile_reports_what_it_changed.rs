//! #458 through the shipped binary: a single-document `iris_compile` reports whether the compile
//! rewrote the source, returns the new text when it did, and brings a local file target up to date.
//!
//! The mock is stateful the way IRIS is: a PUT replaces the stored text, and a compile of a class that
//! declares `Extends %Persistent` appends a generated Storage block when it has none (as the compiler
//! does for a new persistent class). A class that is not persistent compiles without a change, which
//! is the control that `source_changed: true` comes from the compile and not from the reads.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const NS: &str = "USER";
const STORAGE: &[&str] = &[
    "Storage Default",
    "{",
    "<Data name=\"PDefaultData\">",
    "<Value name=\"1\">",
    "<Value>%%CLASSNAME</Value>",
    "</Value>",
    "</Data>",
    "}",
];

struct Doc {
    lines: Mutex<Vec<String>>,
    /// The GET fails from this call on (1-based), to play a read that cannot be done.
    fail_get_from: Option<usize>,
    gets: Mutex<usize>,
}

struct Shared(Arc<Doc>);

impl Respond for Shared {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        match req.method.as_str() {
            "PUT" => {
                let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
                *self.0.lines.lock().unwrap() = body["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| l.as_str().unwrap().to_string())
                    .collect();
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": [], "summary": ""}, "result": {"status": ""}
                }))
            }
            "POST" => {
                let mut st = self.0.lines.lock().unwrap();
                let persistent = st.iter().any(|l| l.contains("Extends %Persistent"));
                if persistent && !st.iter().any(|l| l.starts_with("Storage ")) {
                    // before the class's closing brace
                    let at = st.iter().rposition(|l| l.trim_end() == "}").unwrap();
                    let mut block: Vec<String> = STORAGE.iter().map(|s| s.to_string()).collect();
                    block.push(String::new());
                    st.splice(at..at, block);
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": [], "summary": ""},
                    "console": ["Compilation finished successfully."],
                    "result": {"content": []}
                }))
            }
            _ => {
                let mut n = self.0.gets.lock().unwrap();
                *n += 1;
                if self.0.fail_get_from.is_some_and(|k| *n >= k) {
                    return ResponseTemplate::new(500).set_body_string("boom");
                }
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": [], "summary": ""},
                    "result": {"content": *self.0.lines.lock().unwrap()}
                }))
            }
        }
    }
}

async fn server(initial: &str, fail_get_from: Option<usize>) -> MockServer {
    let doc = Arc::new(Doc {
        lines: Mutex::new(initial.lines().map(String::from).collect()),
        fail_get_from,
        gets: Mutex::new(0),
    });
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for UNIX 2026.1", "api": 8,
                                   "namespaces": [NS]}}
        })))
        .mount(&server)
        .await;
    for m in ["GET", "PUT"] {
        Mock::given(method(m))
            .and(path_regex(r"/doc/"))
            .respond_with(Shared(doc.clone()))
            .mount(&server)
            .await;
    }
    Mock::given(method("POST"))
        .and(path_regex(r"/action/compile"))
        .respond_with(Shared(doc.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "console": [], "result": {"content": []}
        })))
        .mount(&server)
        .await;
    server
}

fn bin() -> std::path::PathBuf {
    let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.pop();
    p.pop();
    p.push("target/debug/iris-interop-dev");
    assert!(
        p.exists(),
        "{} missing: cargo build --workspace",
        p.display()
    );
    p
}

fn call(port: u16, args: serde_json::Value) -> serde_json::Value {
    let mut child = Command::new(bin())
        .arg("mcp")
        .env("IRIS_HOST", "127.0.0.1")
        .env("IRIS_WEB_PORT", port.to_string())
        .env("IRIS_USERNAME", "_SYSTEM")
        .env("IRIS_PASSWORD", "SYS")
        .env("IRIS_NAMESPACE", NS)
        .env_remove("IRIS_CONTAINER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn");
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    for m in [
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf458","version":"0.1"}}}),
        serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iris_compile","arguments":args}}),
    ] {
        stdin.write_all((m.to_string() + "\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let answer = loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            panic!("the server closed stdout without answering");
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
            if v["id"] == 2 {
                break v;
            }
        }
        assert!(std::time::Instant::now() < deadline, "no answer in 60 s");
    };
    let _ = child.kill();
    let _ = child.wait();
    let text = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no text: {answer}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

const PERSISTENT: &str =
    "Class Wf458.P Extends %Persistent\n{\n\n/// my comment\nProperty N As %String;\n\n}\n";
const PLAIN: &str = "Class Wf458.R Extends %RegisteredObject\n{\n\nProperty N As %String;\n\n}\n";

async fn by_name(initial: &str, name: &str, fail_get_from: Option<usize>) -> serde_json::Value {
    let s = server(initial, fail_get_from).await;
    let port = s.address().port();
    let name = name.to_string();
    tokio::task::spawn_blocking(move || {
        call(port, serde_json::json!({"target": name, "namespace": NS}))
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compile_that_adds_storage_returns_the_new_text() {
    let v = by_name(PERSISTENT, "Wf458.P.cls", None).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["source_changed"], true, "{v}");
    let content = v["content"].as_str().unwrap_or_default();
    assert!(content.contains("Storage Default"), "{v}");
    assert!(content.contains("/// my comment"), "{v}");
}

/// CONTROL: the same reads around a compile that changes nothing give `false`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_compile_that_changes_nothing_says_so_and_returns_no_text() {
    let v = by_name(PLAIN, "Wf458.R.cls", None).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["source_changed"], false, "{v}");
    assert!(v.get("content").is_none(), "{v}");
}

/// A read that fails is not "unchanged": the field is absent and the reason is given.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_is_unavailable_not_unchanged() {
    // the first GET is the read before the compile
    let v = by_name(PERSISTENT, "Wf458.P.cls", Some(1)).await;
    assert_eq!(v["success"], true, "the compile itself succeeded: {v}");
    assert!(v.get("source_changed").is_none(), "{v}");
    assert!(
        v["source_changed_unavailable"]
            .as_str()
            .unwrap_or("")
            .contains("before the compile"),
        "{v}"
    );
}

/// A local file target: the file gains the generated Storage block and keeps the author's other lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_file_gets_the_storage_block_and_keeps_the_rest() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("P.cls");
    std::fs::write(&path, PERSISTENT).unwrap();
    let s = server("", None).await;
    let port = s.address().port();
    let target = path.display().to_string();
    let v = tokio::task::spawn_blocking(move || {
        call(port, serde_json::json!({"target": target, "namespace": NS}))
    })
    .await
    .unwrap();
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["source_changed"], true, "{v}");
    assert_eq!(v["local_file"]["updated"], true, "{v}");
    assert_eq!(
        v["local_file"]["storage_added"],
        serde_json::json!(["Default"]),
        "{v}"
    );
    let now = std::fs::read_to_string(&path).unwrap();
    assert!(now.contains("<Value>%%CLASSNAME</Value>"), "{now}");
    assert!(
        now.starts_with("Class Wf458.P Extends %Persistent\n{\n\n/// my comment\n"),
        "{now}"
    );
    assert!(now.ends_with("}\n"), "{now:?}");

    // A second compile of the now-current file changes nothing and leaves it alone.
    let target = path.display().to_string();
    let v = tokio::task::spawn_blocking(move || {
        call(port, serde_json::json!({"target": target, "namespace": NS}))
    })
    .await
    .unwrap();
    assert_eq!(v["source_changed"], false, "{v}");
    assert!(v.get("local_file").is_none(), "{v}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), now);
}

//! #594: `<CLASS DOES NOT EXIST>` raised inside a code generator — a DTL compiled in the same batch
//! as its message class — gets a hint that names `DependsOn`, on both compile paths.
//!
//! The compile reply below is the console IRIS 2026.1 printed for exactly that compile (iid-e2e,
//! `Wf594.Msg` + `Wf594.DT`), so the wiring is tested against the real text: the hint needs the
//! SECOND error, which names the DTL, and `iris_compile`'s first error alone does not.

use std::time::Duration;

use iris_agentic_dev_core::elicitation::{CheckoutCache, ElicitationStore};
use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::doc::{handle_iris_doc, IrisDocParams};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NS: &str = "USER";
const DEPENDSON: &str = "`[ DependsOn = Wf594.Msg ]` to Wf594.DT";

fn measured_compile() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "status": {"errors": [], "summary": ""},
        "console": [
            "",
            "Compilation started on 12/18/2026 08:04:32 with qualifiers 'cuk'",
            "Compiling 2 classes",
            "Compiling class Wf594.Msg",
            "Compiling class Wf594.DT",
            "ERROR #5001: Error with source class 'Wf594.Msg': <CLASS DOES NOT EXIST>GenerateCode+4^Ens.DTL.Transform.1 *Wf594.Msg",
            "  > ERROR #5490: Error running generator for method 'Transform:Wf594.DT' ",
            "ERROR: Ens.DataTransformDTL.cls(Transform) of generated code compiling subclass 'Wf594.DT'",
            "    > ERROR #5030: An error occurred while compiling class 'Wf594.DT'",
            "Compiling table Wf594.Msg",
            "Compiling routine Wf594.DT.1",
            "Compiling routine Wf594.Msg.1",
            "Detected 1 errors during compilation in 0.113s."
        ],
        "result": {"content": []}
    }))
}

async fn server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for UNIX 2026.1", "api": 8,
                                   "namespaces": ["USER"]}}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile.*"))
        .respond_with(measured_compile())
        .mount(&server)
        .await;
    Mock::given(method("HEAD"))
        .and(path_regex(r".*/doc/.*"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": "Wf594.DT.cls", "status": "", "ts": "2026-12-18 00:00:00.000"}
        })))
        .mount(&server)
        .await;
    server
}

#[tokio::test]
async fn iris_doc_put_names_dependson() {
    let server = server().await;
    let iris = IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    let client = reqwest::Client::new();
    let cache = CheckoutCache::new();
    cache.mark(NS, "Wf594.DT.cls");
    let p: IrisDocParams = serde_json::from_value(serde_json::json!({
        "mode": "put", "name": "Wf594.DT.cls", "namespace": NS, "compile": true,
        "content": "Class Wf594.DT Extends Ens.DataTransformDTL\n{\n}\n"
    }))
    .expect("params");
    let r = handle_iris_doc(&iris, &client, p, &ElicitationStore::new(), &cache)
        .await
        .expect("answers");
    let text = match &r.content[0] {
        rmcp::model::ContentBlock::Text(t) => t.text.clone(),
        other => panic!("{other:?}"),
    };
    let v: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(v["error_code"], "COMPILE_ERROR", "{v}");
    assert!(
        v["hint"].as_str().unwrap_or_default().contains(DEPENDSON),
        "{v}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn iris_compile_names_dependson() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let server = server().await;
    let port = server.address().port();
    let mut bin = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    bin.pop();
    bin.pop();
    bin.push("target/debug/iris-interop-dev");
    assert!(bin.exists(), "run `cargo build --workspace` first");
    let v = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(bin)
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
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf594","version":"0.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iris_compile","arguments":{"target":"Wf594.DT.cls","namespace":NS}}}),
        ];
        let mut stdin = child.stdin.take().expect("stdin");
        for m in &msgs {
            stdin
                .write_all((m.to_string() + "\n").as_bytes())
                .expect("write");
        }
        stdin.flush().expect("flush");
        let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        let reply = loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if v.get("id").and_then(|i| i.as_i64()) == Some(2) {
                        break v;
                    }
                }
            }
            assert!(std::time::Instant::now() <= deadline, "no reply");
        };
        let _ = child.kill();
        let _ = child.wait();
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{reply}"))
            .to_string();
        serde_json::from_str::<serde_json::Value>(&text).expect("json")
    })
    .await
    .expect("join");
    assert_eq!(v["error_code"], "COMPILE_ERROR", "{v}");
    assert!(
        v["hint"].as_str().unwrap_or_default().contains(DEPENDSON),
        "{v}"
    );
}

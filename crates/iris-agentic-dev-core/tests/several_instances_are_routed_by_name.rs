//! S5: one server, several IRIS instances (`mode = "operate"`, one `[instance.<name>]` block each),
//! and every call names the one it is for with `server`.
//!
//! The rule these tests hold: a call goes to the instance it names and nowhere else. A call that
//! names none, when there are several, is refused; so is a name the file does not define, and a
//! name sent to a server that has only one connection. None is ever mapped to a default: that is
//! the trap upstream's pool keeps (an omitted name goes to the default, else the hash map's first
//! entry), and here it would be a write landing on the wrong instance.
//!
//! Each instance is a mock IRIS. What reached each one is counted, so a refusal is proved by
//! "nothing was sent" and a route by "this one got it and the other did not".

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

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

fn is_mode_query(r: &Request) -> bool {
    r.method.as_str() == "POST"
        && r.url.path().ends_with("/action/query")
        && String::from_utf8_lossy(&r.body).contains("SystemMode")
}

/// A mock IRIS whose `^%SYS("SystemMode")` is `mode`, and which stores any document PUT to it.
async fn iris(mode: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/api/atelier/?$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []},
            "result": {"content": {"version": "IRIS for UNIX (Ubuntu Server LTS for ARM64 Containers) 2026.1 (Build 228U)",
                                   "api": 8, "namespaces": ["%SYS", "USER"]}}
        })))
        .mount(&server)
        .await;
    Mock::given(is_mode_query)
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [], "result": {"content": [{"Value": mode}]}
        })))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "status": {"errors": []}, "console": [],
            "result": {"name": "S5.Put.cls", "status": "", "ts": "2026-12-21 00:00:00.000"}
        })))
        .mount(&server)
        .await;
    server
}

/// Anything past the connect-time probe: a request a tool call caused.
fn is_past_the_probe(r: &Request) -> bool {
    let root = r.method.as_str() == "GET" && r.url.path().trim_end_matches('/') == "/api/atelier";
    !root && !is_mode_query(r)
}

fn is_put(r: &Request) -> bool {
    r.method.as_str() == "PUT"
}

async fn count(server: &MockServer, f: fn(&Request) -> bool) -> usize {
    server
        .received_requests()
        .await
        .unwrap_or_default()
        .iter()
        .filter(|r| f(r))
        .count()
}

/// A project folder holding `toml` as its `.iris-agentic-dev.toml`.
fn project(toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".iris-agentic-dev.toml"), toml).expect("write toml");
    dir
}

fn instance(name: &str, port: u16, extra: &str) -> String {
    format!(
        "[instance.{name}]\nhost = \"127.0.0.1\"\nweb_port = {port}\nnamespace = \"USER\"\n{extra}\n"
    )
}

/// One MCP session in `dir`, with nothing about IRIS in the environment but the shared password:
/// `requests` are sent in order and their answers returned (tools/list as its result, tools/call
/// as the payload of its text block).
fn session(
    dir: &std::path::Path,
    requests: &[(&str, serde_json::Value)],
) -> Vec<serde_json::Value> {
    let mut child = Command::new(bin())
        .arg("mcp")
        .current_dir(dir)
        .env("OBJECTSCRIPT_WORKSPACE", dir)
        .env("IRIS_PASSWORD", "SYS")
        .env("IRIS_TOOLSET", "interop")
        .env_remove("IRIS_HOST")
        .env_remove("IRIS_WEB_PORT")
        .env_remove("IRIS_NAMESPACE")
        .env_remove("IRIS_USERNAME")
        .env_remove("IRIS_CONTAINER")
        .env_remove("IRIS_SERVER")
        .env_remove("IRIS_INTEROP_SCM")
        .env_remove("IRIS_ALLOW_PROD")
        .env_remove("IRIS_READ_ONLY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn iris-interop-dev mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut reader = BufReader::new(child.stdout.take().expect("stdout"));
    let mut send = |v: serde_json::Value| {
        stdin
            .write_all((v.to_string() + "\n").as_bytes())
            .expect("write");
        stdin.flush().expect("flush");
    };
    let mut read = |id: i64| -> serde_json::Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(40);
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if v.get("id").and_then(|i| i.as_i64()) == Some(id) {
                        return v;
                    }
                }
            }
            assert!(
                std::time::Instant::now() <= deadline,
                "request {id} got no answer"
            );
        }
    };
    send(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"s5","version":"0.1"}}}),
    );
    read(1);
    send(serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}));
    let mut out = Vec::new();
    for (i, (tool, args)) in requests.iter().enumerate() {
        let id = 2 + i as i64;
        if *tool == "tools/list" {
            send(serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{}}));
            out.push(read(id)["result"].clone());
            continue;
        }
        send(
            serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}}),
        );
        let payload = read(id);
        let text = payload["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text block: {payload}"))
            .to_string();
        out.push(serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}")));
    }
    let _ = child.kill();
    let _ = child.wait();
    out
}

fn put(server: Option<&str>) -> serde_json::Value {
    let mut args = serde_json::json!({"mode": "put", "name": "S5.Put.cls", "namespace": "USER",
                                      "content": "Class S5.Put\n{\n}\n", "compile": false});
    if let Some(s) = server {
        args["server"] = serde_json::Value::String(s.to_string());
    }
    args
}

/// THE property: a write goes to the instance it names, and only there; each instance keeps its
/// own write gate, so the LIVE one refuses while the development one beside it accepts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_reaches_only_the_instance_it_names() {
    let dev = iris("DEVELOPMENT").await;
    let live = iris("LIVE").await;
    let dir = project(&format!(
        "mode = \"operate\"\n\n{}\n{}",
        instance("dev", dev.address().port(), ""),
        instance("live", live.address().port(), "")
    ));
    let path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        session(
            &path,
            &[
                ("iris_doc", put(Some("dev"))),
                ("iris_doc", put(Some("live"))),
            ],
        )
    })
    .await
    .expect("join");
    assert_ne!(
        out[0]["error_code"], "WRITE_GATED",
        "dev refused: {}",
        out[0]
    );
    assert_eq!(
        count(&dev, is_put).await,
        1,
        "the put to dev did not reach dev: {}",
        out[0]
    );
    assert_eq!(
        out[1]["error_code"], "WRITE_GATED",
        "the LIVE instance took a write: {}",
        out[1]
    );
    assert_eq!(
        count(&live, is_past_the_probe).await,
        0,
        "a request reached the LIVE instance: {}",
        out[1]
    );
}

/// With several instances, a call that names none runs nowhere, and an unknown name too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unnamed_or_unknown_instance_is_refused_and_nothing_is_sent() {
    let a = iris("DEVELOPMENT").await;
    let b = iris("DEVELOPMENT").await;
    let dir = project(&format!(
        "mode = \"operate\"\n\n{}\n{}",
        instance("a", a.address().port(), ""),
        instance("b", b.address().port(), "")
    ));
    let path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        session(
            &path,
            &[("iris_doc", put(None)), ("iris_doc", put(Some("c")))],
        )
    })
    .await
    .expect("join");
    assert_eq!(out[0]["error_code"], "SERVER_REQUIRED", "{}", out[0]);
    assert_eq!(
        out[0]["servers"],
        serde_json::json!(["a", "b"]),
        "{}",
        out[0]
    );
    assert_eq!(out[1]["error_code"], "SERVER_NOT_FOUND", "{}", out[1]);
    assert!(
        out[1]["error"].as_str().unwrap_or("").contains("a, b"),
        "{}",
        out[1]
    );
    assert_eq!(count(&a, is_past_the_probe).await, 0, "a got a request");
    assert_eq!(count(&b, is_past_the_probe).await, 0, "b got a request");
}

/// One instance: the name may be left out, and the call goes to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_only_instance_needs_no_name() {
    let only = iris("DEVELOPMENT").await;
    let dir = project(&format!(
        "mode = \"operate\"\n\n{}",
        instance("only", only.address().port(), "")
    ));
    let path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || session(&path, &[("iris_doc", put(None))]))
        .await
        .expect("join");
    assert_ne!(out[0]["error_code"], "SERVER_REQUIRED", "{}", out[0]);
    assert_eq!(count(&only, is_put).await, 1, "{}", out[0]);
}

/// A server with one flat connection has no instance names: `server` there is a mistake, said so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_sent_to_a_single_connection_is_refused() {
    let flat = iris("DEVELOPMENT").await;
    let dir = project(&format!(
        "host = \"127.0.0.1\"\nweb_port = {}\nnamespace = \"USER\"\n",
        flat.address().port()
    ));
    let path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        session(
            &path,
            &[("iris_doc", put(Some("dev"))), ("iris_doc", put(None))],
        )
    })
    .await
    .expect("join");
    assert_eq!(out[0]["error_code"], "SERVER_NOT_FOUND", "{}", out[0]);
    // Control: the same put without the name goes through on that connection.
    assert_ne!(out[1]["error_code"], "SERVER_NOT_FOUND", "{}", out[1]);
    assert_eq!(count(&flat, is_put).await, 1, "{}", out[1]);
}

/// The tool list says which instances there are, and that `server` is required on the tools that
/// reach IRIS, but not on check_config (which then reports every instance) or iris_get_log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tool_list_and_check_config_name_the_instances() {
    let a = iris("DEVELOPMENT").await;
    let b = iris("LIVE").await;
    let dir = project(&format!(
        "mode = \"operate\"\n\n{}\n{}",
        instance("a", a.address().port(), "source_control = \"server\""),
        instance("b", b.address().port(), "")
    ));
    let path = dir.path().to_path_buf();
    let out = tokio::task::spawn_blocking(move || {
        session(
            &path,
            &[
                ("tools/list", serde_json::json!({})),
                ("check_config", serde_json::json!({})),
                ("check_config", serde_json::json!({"server": "b"})),
            ],
        )
    })
    .await
    .expect("join");
    let tools = out[0]["tools"].as_array().expect("tools");
    let schema = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} not listed"))["inputSchema"]
            .clone()
    };
    let required = |s: &serde_json::Value| {
        s["required"]
            .as_array()
            .is_some_and(|r| r.iter().any(|v| v == "server"))
    };
    let doc = schema("iris_doc");
    assert_eq!(
        doc["properties"]["server"]["enum"],
        serde_json::json!(["a", "b"]),
        "{doc}"
    );
    assert!(required(&doc), "server is not required on iris_doc: {doc}");
    let cc = schema("check_config");
    assert!(cc["properties"]["server"].is_object(), "{cc}");
    assert!(!required(&cc), "check_config must not require server: {cc}");
    let log = schema("iris_get_log");
    assert!(log["properties"].get("server").is_none(), "{log}");

    let all = &out[1];
    assert_eq!(all["mode"], "operate", "{all}");
    assert_eq!(all["server_required"], true, "{all}");
    assert_eq!(all["instances"]["a"]["port"], a.address().port(), "{all}");
    assert_eq!(all["instances"]["b"]["port"], b.address().port(), "{all}");
    // Each instance's own source-control mode, and its own write gate.
    assert_eq!(all["instances"]["a"]["scm_mode"], "server", "{all}");
    assert_eq!(all["instances"]["a"]["scm_mode_source"], "config", "{all}");
    assert_eq!(all["instances"]["b"]["scm_mode"], "client", "{all}");
    assert_eq!(all["instances"]["a"]["write_tools_enabled"], true, "{all}");
    assert_eq!(all["instances"]["b"]["write_tools_enabled"], false, "{all}");
    let one = &out[2];
    assert_eq!(
        one["port"],
        b.address().port(),
        "check_config server=b: {one}"
    );
    assert!(one.get("instances").is_none(), "{one}");
}

/// A bad instance block stops the server from starting, as a bad flat file does (#312): serving
/// the other instances would hide the one the user meant.
#[test]
fn a_bad_instance_block_refuses_to_start() {
    for (toml, says) in [
        (
            "mode = \"operate\"\n[instance.a]\ncontainer = \"iris\"\nhost = \"x\"\n",
            "container",
        ),
        (
            "mode = \"operate\"\n[instance.a]\nnamespace = \"USER\"\n",
            "no host",
        ),
        ("[instance.a]\nhost = \"x\"\n", "without mode"),
        ("mode = \"operate\"\n", "no [instance"),
        (
            "mode = \"operate\"\n[instance.a]\nhost = \"x\"\nsource_control = \"git\"\n",
            "not a source-control mode",
        ),
    ] {
        let dir = project(toml);
        let out = Command::new(bin())
            .arg("mcp")
            .current_dir(dir.path())
            .env("OBJECTSCRIPT_WORKSPACE", dir.path())
            .env("IRIS_PASSWORD", "SYS")
            .env_remove("IRIS_HOST")
            .env_remove("IRIS_SERVER")
            .stdin(Stdio::null())
            .output()
            .expect("run");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "started with {toml:?}: {err}");
        assert!(err.contains(says), "{toml:?} did not say {says:?}: {err}");
    }
}

/// `IRIS_SERVER` chooses the instance of compile, hook and sync. The server serves every instance
/// and takes the name per call, so an exported IRIS_SERVER refuses the start instead of being
/// silently ignored, and the message says why. Control: the same project starts serving without it.
#[test]
fn an_iris_server_variable_does_not_start_the_server() {
    let dir = project(&format!(
        "mode = \"operate\"\n{}{}",
        instance("a", 1, ""),
        instance("b", 2, "")
    ));
    let run = |server: Option<&str>| {
        let mut cmd = Command::new(bin());
        cmd.arg("mcp")
            .current_dir(dir.path())
            .env("OBJECTSCRIPT_WORKSPACE", dir.path())
            .env("IRIS_PASSWORD", "SYS")
            .env_remove("IRIS_HOST")
            .env_remove("IRIS_CONTAINER")
            .env_remove("IRIS_SERVER")
            .stdin(Stdio::null());
        if let Some(s) = server {
            cmd.env("IRIS_SERVER", s);
        }
        cmd.output().expect("run")
    };
    let out = run(Some("a"));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "started with IRIS_SERVER=a: {err}");
    assert!(
        err.contains("--server a (or IRIS_SERVER)")
            && err.contains("server=<name> on each tool call"),
        "{err}"
    );
    // Control: without it the server gets past its flags and serves, until stdin ends before an
    // `initialize` (which it reports as a closed connection).
    let ok = run(None);
    let ok_err = String::from_utf8_lossy(&ok.stderr);
    assert!(
        ok_err.contains("initialize request") && !ok_err.contains("IRIS_SERVER"),
        "control: without IRIS_SERVER the server must reach the MCP handshake: {ok_err}"
    );
}

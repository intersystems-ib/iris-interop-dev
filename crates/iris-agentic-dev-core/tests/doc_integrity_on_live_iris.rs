//! #577 and #458 on a live instance, through the shipped binary, on IRIS's own behaviour (measured
//! on IRIS for Health 2026.1 when this was written):
//!
//! - a line edit that leaves a method half a block is refused and the stored class is unchanged; the
//!   same lines as a whole block are written and verified;
//! - IRIS keeps one blank line between members, so two inserted blank lines come back as
//!   `verified_except_blank_lines`;
//! - the first compile of a new persistent class generates its Storage (`source_changed: true`, the
//!   text in `content`), a second changes nothing, and a local file target gains the Storage block
//!   and keeps its other lines.
//!
//! Scratch classes `Wf577.Live` and `Wf458.Live`/`Wf458.Local`, deleted at the end whatever happened.

#[cfg(test)]
mod live {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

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

    fn ns() -> String {
        std::env::var("IRIS_NAMESPACE").unwrap_or_else(|_| "USER".to_string())
    }

    fn call(tool: &str, args: serde_json::Value) -> serde_json::Value {
        let mut child = Command::new(bin())
            .arg("mcp")
            .env("IRIS_HOST", std::env::var("IRIS_HOST").unwrap_or_default())
            .env(
                "IRIS_WEB_PORT",
                std::env::var("IRIS_WEB_PORT").unwrap_or_else(|_| "52780".into()),
            )
            .env(
                "IRIS_USERNAME",
                std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".into()),
            )
            .env(
                "IRIS_PASSWORD",
                std::env::var("IRIS_PASSWORD").unwrap_or_else(|_| "SYS".into()),
            )
            .env("IRIS_NAMESPACE", ns())
            .env_remove("IRIS_CONTAINER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn iris-interop-dev mcp");
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        for m in [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"e2e","version":"0.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":args}}),
        ] {
            stdin.write_all((m.to_string() + "\n").as_bytes()).unwrap();
            stdin.flush().unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let mut answer = serde_json::Value::Null;
        while std::time::Instant::now() < deadline {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if v["id"] == 2 {
                    answer = v;
                    break;
                }
            }
        }
        child.kill().ok();
        let _ = child.wait();
        let text = answer["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{tool}: no answer: {answer}"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{tool}: not JSON ({e}): {text}"))
    }

    fn doc(args: serde_json::Value) -> serde_json::Value {
        let mut a = args;
        a["namespace"] = serde_json::Value::String(ns());
        call("iris_doc", a)
    }

    fn stored(name: &str) -> String {
        let v = doc(serde_json::json!({"mode":"get","name":name}));
        v["content"]
            .as_str()
            .unwrap_or_else(|| panic!("get {name}: {v}"))
            .to_string()
    }

    fn require_iris() {
        assert!(
            !std::env::var("IRIS_HOST").unwrap_or_default().is_empty(),
            "IRIS_HOST must be set"
        );
    }

    #[test]
    #[ignore = "requires live IRIS"]
    fn a_half_block_is_refused_and_blank_lines_are_verified() {
        require_iris();
        const N: &str = "Wf577.Live.cls";
        let src = "Class Wf577.Live Extends %RegisteredObject\n{\n\nClassMethod A()\n{\n    Quit\n}\n\nClassMethod B()\n{\n    Quit\n}\n\n}\n";
        let v = doc(serde_json::json!({"mode":"put","name":N,"content":src}));
        assert_eq!(v["success"], true, "put: {v}");
        let outcome = std::panic::catch_unwind(|| {
            let at_quit = stored(N)
                .split('\n')
                .position(|l| l == "    Quit")
                .map(|i| i + 1)
                .expect("control: A's Quit is in the stored class");

            let v = doc(
                serde_json::json!({"mode":"insert_lines","name":N,"at":at_quit,
                                           "lines":["    If 1 {","    }"]}),
            );
            assert_eq!(v["readback"]["status"], "verified", "a whole block: {v}");
            let before = stored(N);

            let v = doc(
                serde_json::json!({"mode":"insert_lines","name":N,"at":at_quit,
                                           "lines":["    If 2 {"]}),
            );
            assert_eq!(
                v["error_code"], "UNBALANCED_METHOD_BODY",
                "half a block: {v}"
            );
            assert_eq!(stored(N), before, "a refused edit changed the stored class");

            let gap = before
                .split('\n')
                .position(|l| l == "ClassMethod B()")
                .expect("control: B is in the stored class");
            let v = doc(serde_json::json!({"mode":"insert_lines","name":N,"at":gap,
                                           "lines":["",""]}));
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(
                v["readback"]["status"], "verified_except_blank_lines",
                "IRIS keeps one blank line between members: {v}"
            );
        });
        let _ = doc(serde_json::json!({"mode":"delete","name":N}));
        if let Err(e) = outcome {
            std::panic::resume_unwind(e);
        }
    }

    #[test]
    #[ignore = "requires live IRIS"]
    fn a_compile_that_generates_storage_says_so_and_updates_a_local_file() {
        require_iris();
        let src = |c: &str| {
            format!("Class {c} Extends %Persistent\n{{\n\n/// kept\nProperty N As %String;\n\n}}\n")
        };
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("Wf458.Local.cls");
        std::fs::write(&path, src("Wf458.Local")).unwrap();
        let outcome = std::panic::catch_unwind(|| {
            let v = doc(serde_json::json!({"mode":"put","name":"Wf458.Live.cls",
                                           "content":src("Wf458.Live"),"compile":false}));
            assert_eq!(v["success"], true, "put: {v}");
            let v = call(
                "iris_compile",
                serde_json::json!({"target":"Wf458.Live.cls","namespace":ns()}),
            );
            assert_eq!(v["source_changed"], true, "first compile: {v}");
            assert!(
                v["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("<DataLocation>^Wf458.LiveD</DataLocation>"),
                "{v}"
            );
            let v = call(
                "iris_compile",
                serde_json::json!({"target":"Wf458.Live.cls","namespace":ns()}),
            );
            assert_eq!(v["source_changed"], false, "second compile: {v}");

            let v = call(
                "iris_compile",
                serde_json::json!({"target":path.display().to_string(),"namespace":ns()}),
            );
            assert_eq!(v["local_file"]["updated"], true, "{v}");
            let now = std::fs::read_to_string(&path).unwrap();
            assert!(now.contains("Storage Default\n{\n"), "{now}");
            assert!(
                now.contains("<DataLocation>^Wf458.LocalD</DataLocation>"),
                "{now}"
            );
            assert!(
                now.starts_with("Class Wf458.Local Extends %Persistent\n{\n\n/// kept\n"),
                "{now}"
            );
        });
        for n in ["Wf458.Live.cls", "Wf458.Local.cls"] {
            let _ = doc(serde_json::json!({"mode":"delete","name":n}));
        }
        if let Err(e) = outcome {
            std::panic::resume_unwind(e);
        }
    }
}

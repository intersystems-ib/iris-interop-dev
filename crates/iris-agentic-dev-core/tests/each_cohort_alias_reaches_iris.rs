//! #627, #626 and #625 on a live instance, through the shipped binary: each alias, hint and fallback is
//! reached from the tool a caller would use, on the text IRIS really sends.
//!
//! The pure and mock tests beside each function pin the mapping; this pins the WIRING and the IRIS
//! wording (the restart and update hints match on IRIS's own error text, read on 2026.1).
//!
//! It starts a scratch production, `Wf627.Production`, in the test namespace, and leaves the namespace
//! as it found it: the production stopped, its class and config row gone. It refuses to run when a
//! production is already running there, rather than stop someone else's.

#[cfg(test)]
mod live {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    const PROD: &str = "Wf627.Production";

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

    /// One tool call through a fresh server whose default namespace is `default_ns`.
    fn call_in(default_ns: &str, tool: &str, args: serde_json::Value) -> serde_json::Value {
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
            .env("IRIS_NAMESPACE", default_ns)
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

    fn call(tool: &str, args: serde_json::Value) -> serde_json::Value {
        call_in(&ns(), tool, args)
    }

    fn production_src() -> String {
        format!(
            "Class {PROD} Extends Ens.Production\n{{\n\nXData ProductionDefinition\n{{\n\
             <Production Name=\"{PROD}\" LogGeneralTraceEvents=\"false\">\n  \
             <ActorPoolSize>1</ActorPoolSize>\n  \
             <Item Name=\"Wf627.Off\" Category=\"\" ClassName=\"EnsLib.File.PassthroughOperation\" \
             PoolSize=\"1\" Enabled=\"false\" Foreground=\"false\" Comment=\"\" LogTraceEvents=\"false\" \
             Schedule=\"\">\n  </Item>\n</Production>\n}}\n\n}}\n"
        )
    }

    fn put_production() {
        let v = call(
            "iris_doc",
            serde_json::json!({"mode":"put","name":format!("{PROD}.cls"),"content":production_src(),
                               "compile":true,"namespace":ns()}),
        );
        assert_eq!(v["success"], true, "put {PROD}: {v}");
    }

    /// Leave the namespace as found, whatever the test reached: put the class back (a stop needs it),
    /// stop, delete the class, delete any config row.
    fn clean_up() {
        put_production();
        let _ = call(
            "iris_production",
            serde_json::json!({"action":"stop","namespace":ns()}),
        );
        let _ = call(
            "iris_doc",
            serde_json::json!({"mode":"delete","name":format!("{PROD}.cls"),"namespace":ns()}),
        );
        let _ = call(
            "iris_execute",
            serde_json::json!({"code":format!("do ##class(Ens.Config.Production).%DeleteId(\"{PROD}\")"),
                               "namespace":ns()}),
        );
    }

    #[test]
    #[ignore = "requires live IRIS"]
    fn each_cohort_alias_and_hint_is_reached_from_its_tool() {
        assert!(
            !std::env::var("IRIS_HOST").unwrap_or_default().is_empty(),
            "IRIS_HOST must be set"
        );
        let n = ns();

        // #627 item 1: the decoy default, a system class, and the control that a USER class does
        // not fall back. `ZZ627NOSUCH` is a namespace no instance has.
        let v = call_in(
            "ZZ627NOSUCH",
            "docs_introspect",
            serde_json::json!({"class_name":"%Library.String","limit":1}),
        );
        assert_eq!(v["namespace_fallback"]["requested"], "ZZ627NOSUCH", "{v}");
        assert!(
            v["methods"].as_array().is_some_and(|m| !m.is_empty()),
            "{v}"
        );
        let v = call_in(
            "ZZ627NOSUCH",
            "iris_symbols",
            serde_json::json!({"query":"EnsLib.TCP.Inbound*","limit":3}),
        );
        assert!(v["namespace_fallback"]["used"].is_string(), "{v}");
        assert!(v.to_string().contains("EnsLib.TCP.InboundAdapter"), "{v}");
        let v = call_in(
            "ZZ627NOSUCH",
            "docs_introspect",
            serde_json::json!({"class_name":"Demo.NotASystemClass"}),
        );
        assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "control: {v}");

        // #626: a line edit whose `expect` text moved is refused with where it now is. The position
        // is read from IRIS's own copy, because IRIS stores a class in its canonical layout.
        let shift = "Wf627.Shift.cls";
        let v = call(
            "iris_doc",
            serde_json::json!({"mode":"put","name":shift,"namespace":n,
                "content":"Class Wf627.Shift Extends %RegisteredObject\n{\n\nClassMethod A() As %Integer\n{\n quit 1\n}\n\nClassMethod B() As %Integer\n{\n quit 2\n}\n\n}\n"}),
        );
        assert_eq!(v["success"], true, "put {shift}: {v}");
        let got = call(
            "iris_doc",
            serde_json::json!({"mode":"get","name":shift,"namespace":n}),
        );
        let content = got["content"].as_str().unwrap_or_default().to_string();
        let b_line = content
            .split('\n')
            .position(|l| l.trim_end() == "ClassMethod B() As %Integer")
            .map(|i| i + 1)
            .unwrap_or_else(|| panic!("control: B() is in the stored class: {got}"));
        let v = call(
            "iris_doc",
            serde_json::json!({"mode":"delete_lines","name":shift,"namespace":n,"at":1,
                               "expect":"ClassMethod B() As %Integer"}),
        );
        let _ = call(
            "iris_doc",
            serde_json::json!({"mode":"delete","name":shift,"namespace":n}),
        );
        assert_eq!(v["error_code"], "LINE_EXPECT_MISMATCH", "{v}");
        assert_eq!(v["expected_found_at"], serde_json::json!([b_line]), "{v}");
        assert!(
            v["lines_total"]
                .as_u64()
                .is_some_and(|t| t >= b_line as u64),
            "{v}"
        );

        // Aliases that need no production.
        let v = call(
            "iris_lookup_manage",
            serde_json::json!({"action":"list","namespace":n}),
        );
        assert_eq!(v["success"], true, "lookup list = list_tables: {v}");
        assert!(v["tables"].is_array(), "{v}");
        let v = call(
            "iris_gateway_manage",
            serde_json::json!({"action":"status","namespace":n}),
        );
        assert_eq!(v["action"], "probe", "gateway status = probe: {v}");
        let v = call("iris_get_log", serde_json::json!({"log_id":"latest"}));
        assert_eq!(
            v["error_code"], "LOG_NOT_FOUND",
            "a fresh session stored nothing: {v}"
        );
        assert!(v["error"].as_str().unwrap_or("").contains("latest"), "{v}");

        // The production-backed ones. Refuse to touch a namespace where something already runs.
        let st = call(
            "iris_production",
            serde_json::json!({"action":"status","namespace":n}),
        );
        assert_ne!(
            st["state"], "Running",
            "a production is already running in {n}; this test will not stop it: {st}"
        );
        put_production();
        let outcome = std::panic::catch_unwind(|| {
            let v = call(
                "iris_production",
                serde_json::json!({"action":"start","production":PROD,"namespace":ns()}),
            );
            assert_eq!(v["success"], true, "start: {v}");

            let v = call(
                "iris_production_item",
                serde_json::json!({"action":"get_status","item":"Wf627.Off","production":PROD,"namespace":ns()}),
            );
            assert_eq!(v["resolved_from"], "get_status", "{v}");
            assert_eq!(v["item"]["enabled"], false, "{v}");

            let v = call(
                "iris_production",
                serde_json::json!({"action":"restart","item":"Wf627.Off","namespace":ns()}),
            );
            assert_eq!(v["success"], false, "{v}");
            assert!(
                v["hint"].as_str().unwrap_or("").contains("action=enable"),
                "restart of a disabled item names enable: {v}"
            );

            // Update after the class is gone: IRIS answers ErrProductionNotRegistered / #5809.
            let v = call(
                "iris_doc",
                serde_json::json!({"mode":"delete","name":format!("{PROD}.cls"),"namespace":ns()}),
            );
            assert_eq!(v["success"], true, "delete: {v}");
            let v = call(
                "iris_production",
                serde_json::json!({"action":"update","namespace":ns()}),
            );
            assert!(
                v["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("ErrProductionNotRegistered"),
                "control: IRIS gave the error the hint is for: {v}"
            );
            assert!(
                v["hint"]
                    .as_str()
                    .unwrap_or("")
                    .contains(&format!("iris_compile(target=\"{PROD}.cls\")")),
                "{v}"
            );
        });
        clean_up();
        let st = call(
            "iris_production",
            serde_json::json!({"action":"status","namespace":n}),
        );
        assert_ne!(st["state"], "Running", "clean-up left it running: {st}");
        if let Err(e) = outcome {
            std::panic::resume_unwind(e);
        }
    }
}

//! #620, #621, #623, #624: failures from the classroom cohort whose cause is cheap to name, and
//! which came back with a generic hint, a hint for a different cause, or none.
//!
//! The pure halves are tested against error texts measured on IRIS 2026.1 (iid-e2e). The live
//! test at the bottom drives the real binary, so it also proves that each hint is REACHED from its
//! tool, not only that the function exists.

use iris_agentic_dev_core::tools::sql_lint::{
    html_escape_hint, reserved_word_hint, reserved_word_warnings, sqlcode_hint,
};
use iris_agentic_dev_core::tools::{split_compile_targets, CompileTargets};

// ── #624: iris_query ──────────────────────────────────────────────────────────────────────────

/// Verbatim `status.errors[0].error` texts, IRIS 2026.1.
const AS_FIRST: &str = "ERROR #5540: SQLCODE: -1 Message:  IDENTIFIER expected, reserved word \
    FIRST found ^ SELECT MIN ( ID ) AS FIRST";
const BARE_LAST: &str = "ERROR #5540: SQLCODE: -25 Message:  Input (LAST) encountered after end \
    of query^ SELECT MAX ( ID ) LAST";
const OTHER_PARSE_ERROR: &str = "ERROR #5540: SQLCODE: -1 Message:  ) expected, , found ^ SELECT";

#[test]
fn a_reserved_alias_is_named_with_its_quoted_form() {
    let h = reserved_word_hint(AS_FIRST).expect("-1 with a reserved word must be named");
    assert!(h.contains("reserved word FIRST"), "{h}");
    assert!(h.contains("AS \"FIRST\""), "{h}");
    let h = reserved_word_hint(BARE_LAST).expect("-25 must get a hint");
    assert!(h.contains("before `LAST`"), "{h}");
    assert!(h.contains("AS \"LAST\""), "{h}");
    // The -25 hint does not claim it IS a reserved word: a stray token gives the same code.
    assert!(h.contains("stray token"), "{h}");
}

#[test]
fn a_parse_error_without_a_named_word_keeps_the_generic_minus_one_hint() {
    assert_eq!(reserved_word_hint(OTHER_PARSE_ERROR), None);
    // CONTROL: the generic hint is still there for it, so None above is not "no hint at all".
    assert!(sqlcode_hint(OTHER_PARSE_ERROR).is_some());
}

#[test]
fn first_and_last_are_reported_as_reserved_before_the_query_runs() {
    let w = reserved_word_warnings(
        "SELECT MIN(TimeCreated) AS First, MAX(TimeLogged) AS Last FROM Ens_Util.Log",
    );
    assert!(w.iter().any(|m| m.contains("'FIRST'")), "{w:?}");
    assert!(w.iter().any(|m| m.contains("'LAST'")), "{w:?}");
    // Delimited, they are names, and nothing is said.
    let quoted = reserved_word_warnings("SELECT MIN(TimeCreated) AS \"First\" FROM Ens_Util.Log");
    assert!(!quoted.iter().any(|m| m.contains("'FIRST'")), "{quoted:?}");
}

#[test]
fn html_entities_outside_literals_are_named_and_inside_them_are_data() {
    for q in [
        "SELECT TOP 5 ID FROM Ens.MessageHeader WHERE Status &lt;&gt; 9",
        "SELECT ID FROM X WHERE A &gt; 0",
        "SELECT ID FROM X WHERE A = 1 &amp; B = 0",
        "SELECT ID FROM X WHERE A &LT; 1",
    ] {
        let h = html_escape_hint(q).unwrap_or_else(|| panic!("not caught: {q}"));
        assert!(h.contains("HTML-escaped"), "{h}");
    }
    // Measured: a literal holding an entity runs fine, so it must not be blamed.
    assert_eq!(
        html_escape_hint("SELECT ID FROM X WHERE Name = '&lt;x&gt;'"),
        None
    );
    assert_eq!(
        html_escape_hint("SELECT ID FROM X WHERE A <> 9 AND B & C"),
        None
    );
}

// ── #621: iris_compile target lists ───────────────────────────────────────────────────────────

fn list(v: &[&str]) -> CompileTargets {
    CompileTargets::List(v.iter().map(|s| s.to_string()).collect())
}

#[test]
fn the_cohorts_comma_list_is_a_list() {
    assert_eq!(
        split_compile_targets("Pkg.RUL.Rule.cls,Pkg.Production.cls"),
        Ok(list(&["Pkg.RUL.Rule.cls", "Pkg.Production.cls"]))
    );
    for t in [
        "Pkg.A.cls, Pkg.B.cls",
        "Pkg.A.cls;Pkg.B.cls",
        "Pkg.A.cls Pkg.B.cls",
        "[\"Pkg.A.cls\",\"Pkg.B.cls\"]",
        "Pkg.A.cls,,Pkg.B.cls,",
    ] {
        assert_eq!(
            split_compile_targets(t),
            Ok(list(&["Pkg.A.cls", "Pkg.B.cls"])),
            "{t}"
        );
    }
}

#[test]
fn one_target_keeps_the_single_target_paths() {
    for (t, want) in [
        ("Pkg.A.cls", "Pkg.A.cls"),
        ("  Pkg.A.cls ", "Pkg.A.cls"),
        ("Pkg.*", "Pkg.*"),
        ("[\"Pkg.A.cls\"]", "Pkg.A.cls"),
        ("Pkg.A.cls,", "Pkg.A.cls"),
        // A path keeps its spaces: on Windows they are part of a directory name.
        (
            "C:\\Users\\Jo Doe\\src\\A.cls",
            "C:\\Users\\Jo Doe\\src\\A.cls",
        ),
    ] {
        assert_eq!(
            split_compile_targets(t),
            Ok(CompileTargets::One(want.to_string())),
            "{t}"
        );
    }
}

#[test]
fn a_list_may_not_carry_a_wildcard_or_a_path_around_their_guards() {
    for t in ["Pkg.*,Other.A.cls", "src/A.cls,Pkg.B.cls"] {
        let e = split_compile_targets(t).expect_err(t);
        assert!(e.contains("exact document names only"), "{e}");
        assert!(e.contains("Nothing was compiled"), "{e}");
    }
    assert!(split_compile_targets(" , ").is_err());
    assert!(split_compile_targets("[1,2]").is_err());
}

// ── live: each hint reached from its tool ─────────────────────────────────────────────────────

mod live {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    fn bin() -> std::path::PathBuf {
        let mut p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.pop();
        p.pop();
        p.push("target/debug/iris-interop-dev");
        p
    }

    fn ns() -> String {
        std::env::var("IRIS_NAMESPACE").unwrap_or_else(|_| "USER".to_string())
    }

    /// One tool call through a fresh server, waiting up to `secs` for its answer.
    fn call(tool: &str, args: serde_json::Value, secs: u64) -> serde_json::Value {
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
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn iris-interop-dev mcp");
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"e2e","version":"0.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":tool,"arguments":args}}),
        ];
        for m in msgs {
            stdin
                .write_all((serde_json::to_string(&m).unwrap() + "\n").as_bytes())
                .unwrap();
            stdin.flush().unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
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
            .unwrap_or_else(|| panic!("{tool}: no answer within {secs}s: {answer}"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{tool}: not JSON ({e}): {text}"))
    }

    fn put(name: &str, src: &str) {
        let v = call(
            "iris_doc",
            serde_json::json!({"mode":"put","name":name,"content":src,"namespace":ns()}),
            60,
        );
        assert_eq!(v["success"], true, "put {name}: {v}");
    }

    fn delete(name: &str) {
        let _ = call(
            "iris_doc",
            serde_json::json!({"mode":"delete","name":name,"namespace":ns()}),
            60,
        );
    }

    fn hint(v: &serde_json::Value) -> &str {
        v["hint"].as_str().unwrap_or("")
    }

    #[test]
    #[ignore = "requires live IRIS"]
    fn each_cohort_hint_is_reached_from_its_tool() {
        assert!(
            !std::env::var("IRIS_HOST").unwrap_or_default().is_empty(),
            "IRIS_HOST must be set"
        );
        let n = ns();

        // #624: the reserved alias, the bare alias, and an HTML-escaped operator.
        let v = call(
            "iris_query",
            serde_json::json!({"query":"SELECT MIN(ID) AS First FROM %Dictionary.ClassDefinition","namespace":n}),
            30,
        );
        assert_eq!(v["error_code"], "SQL_ERROR", "{v}");
        assert!(hint(&v).contains("AS \"FIRST\""), "{v}");
        let v = call(
            "iris_query",
            serde_json::json!({"query":"SELECT MAX(ID) Last FROM %Dictionary.ClassDefinition","namespace":n}),
            30,
        );
        assert!(hint(&v).contains("before `LAST`"), "{v}");
        let v = call(
            "iris_query",
            serde_json::json!({"query":"SELECT TOP 1 ID FROM %Dictionary.ClassDefinition WHERE Abstract = 1 &amp; Final = 0","namespace":n}),
            30,
        );
        // Without the new check this is -29 and the COLUMN hint.
        assert!(hint(&v).contains("HTML-escaped"), "{v}");
        // CONTROL: the unescaped query runs, so the error above was the escaping.
        let v = call(
            "iris_query",
            serde_json::json!({"query":"SELECT TOP 1 ID FROM %Dictionary.ClassDefinition WHERE Abstract = 1 & Final = 0","namespace":n}),
            30,
        );
        assert_ne!(v["error_code"], "SQL_ERROR", "{v}");

        // #621 and #623, on scratch classes.
        let a = "IrisDevE2E.ListA.cls";
        let b = "IrisDevE2E.ListB.cls";
        let missing = "IrisDevE2E.NeedsMissing.cls";
        let host = "IrisDevE2E.HostlessAdapterTest.cls";
        put(
            a,
            "Class IrisDevE2E.ListA\n{\nClassMethod X() As %String\n{\n Quit \"a\"\n}\n}\n",
        );
        put(
            b,
            "Class IrisDevE2E.ListB\n{\nClassMethod X() As %String\n{\n Quit \"b\"\n}\n}\n",
        );
        put(
            missing,
            "Class IrisDevE2E.NeedsMissing\n{\nClassMethod Make() As IrisDevE2E.NotWrittenYet\n{\n Quit \"\"\n}\n}\n",
        );

        // #621: the cohort's comma list, and the array form under an alias.
        let v = call(
            "iris_compile",
            serde_json::json!({"target": format!("{a},{b}"), "namespace": n}),
            120,
        );
        assert_eq!(v["success"], true, "{v}");
        assert_eq!(v["targets_compiled"], 2, "{v}");
        let v = call(
            "iris_compile",
            serde_json::json!({"names": [a, b], "namespace": n}),
            120,
        );
        assert_eq!(v["targets_compiled"], 2, "{v}");
        // A list is compiled as ONE call, so a broken member fails it — and names that member.
        let v = call(
            "iris_compile",
            serde_json::json!({"target": format!("{a},{missing}"), "namespace": n}),
            120,
        );
        assert_eq!(v["error_code"], "COMPILE_ERROR", "{v}");

        // #623 on both compile paths.
        assert!(
            hint(&v).contains("IrisDevE2E.NotWrittenYet does not exist"),
            "iris_compile: {v}"
        );
        let v = call(
            "iris_doc",
            serde_json::json!({"mode":"put","name":missing,"compile":true,"namespace":n,
                "content":"Class IrisDevE2E.NeedsMissing\n{\nClassMethod Make() As IrisDevE2E.NotWrittenYet\n{\n Quit \"\"\n}\n}\n"}),
            120,
        );
        assert_eq!(v["error_code"], "COMPILE_ERROR", "{v}");
        assert!(hint(&v).contains("TDD red phase"), "iris_doc put: {v}");

        // #620: the host-less adapter, from iris_execute and from inside a test.
        let v = call(
            "iris_execute",
            serde_json::json!({"code":"Set a=##class(EnsLib.SQL.OutboundAdapter).%New() Do a.OnInit()","namespace":n}),
            60,
        );
        assert_eq!(v["success"], false, "{v}");
        assert!(hint(&v).contains("NO BusinessHost"), "iris_execute: {v}");
        put(
            host,
            "Class IrisDevE2E.HostlessAdapterTest Extends %UnitTest.TestCase\n{\nMethod TestHostless()\n{\n Set a=##class(EnsLib.SQL.OutboundAdapter).%New()\n Do a.OnInit()\n Do $$$AssertTrue(1)\n}\n}\n",
        );
        let v = call(
            "iris_compile",
            serde_json::json!({"target": host, "namespace": n}),
            120,
        );
        assert_eq!(v["success"], true, "{v}");
        let v = call(
            "iris_test",
            serde_json::json!({"pattern":"IrisDevE2E.HostlessAdapterTest","namespace":n}),
            180,
        );
        assert_eq!(v["completed"], true, "{v}");
        assert!(
            v["failed"].as_u64().unwrap_or(0) >= 1,
            "the abort must fail the test: {v}"
        );
        assert!(hint(&v).contains("NO BusinessHost"), "iris_test: {v}");

        for d in [a, b, missing, host] {
            delete(d);
        }
    }
}

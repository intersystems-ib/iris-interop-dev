//! #619 / #622 against a real IRIS: `iris_test` over HTTP runs the suite as a background job.
//!
//! CI's e2e job sets `IRIS_CONTAINER`, which sends `iris_test` down the docker leg, so nothing else
//! there reaches the job. This test removes it from the child's environment. It covers what only a
//! real IRIS can show: the job really runs a %UnitTest.TestProduction green, a suite that outlasts
//! `timeout` is really stopped with its production, the production running before is really put
//! back, a production with testing on and no Testing Service item runs (IRIS adds the service
//! when the production starts), and one whose item of that name is disabled is refused before
//! anything runs.
//!
//! It refuses to run when a production is already running in the namespace, because it starts and
//! stops productions there.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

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

/// One MCP session over stdio, so several calls share one server process.
struct Session {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    next: u64,
}

impl Session {
    fn start() -> Self {
        let mut cmd = Command::new(bin());
        cmd.arg("mcp")
            .env("IRIS_HOST", std::env::var("IRIS_HOST").unwrap_or_default())
            .env(
                "IRIS_WEB_PORT",
                std::env::var("IRIS_WEB_PORT").unwrap_or_else(|_| "52773".into()),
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
            // The point of this file: without it, iris_test takes the docker leg.
            .env_remove("IRIS_CONTAINER")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().expect("spawn iris-interop-dev mcp");
        let stdin = child.stdin.take().unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Session {
            child,
            stdin,
            out,
            next: 1,
        };
        s.send(serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf619","version":"0.1"}}}));
        s.read(0, Duration::from_secs(30));
        s.send(
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
        );
        s
    }

    fn send(&mut self, m: serde_json::Value) {
        self.stdin
            .write_all((m.to_string() + "\n").as_bytes())
            .unwrap();
        self.stdin.flush().unwrap();
    }

    fn read(&mut self, id: u64, wait: Duration) -> serde_json::Value {
        let deadline = Instant::now() + wait;
        loop {
            let mut line = String::new();
            if self.out.read_line(&mut line).unwrap_or(0) > 0 {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                    if v.get("id").and_then(|i| i.as_u64()) == Some(id) {
                        return v;
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "no answer to {id} within {wait:?}"
            );
        }
    }

    fn call(&mut self, tool: &str, args: serde_json::Value) -> serde_json::Value {
        let id = self.next;
        self.next += 1;
        self.send(serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}}));
        let v = self.read(id, Duration::from_secs(240));
        let text = v["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text block: {v}"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
    }

    fn put(&mut self, name: &str, src: &str) {
        let v = self.call(
            "iris_doc",
            serde_json::json!({"mode":"put","name":name,"content":src,"compile":true,"namespace":ns()}),
        );
        assert_eq!(v["success"], true, "put {name}: {v}");
    }

    fn production_now(&mut self) -> Option<String> {
        let v = self.call(
            "iris_production",
            serde_json::json!({"action":"status","namespace":ns()}),
        );
        assert_eq!(v["success"], true, "status: {v}");
        let running = v["state"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("running"));
        running.then(|| v["production"].as_str().unwrap_or_default().to_string())
    }

    fn job_classes(&mut self) -> String {
        let v = self.call(
            "iris_execute",
            serde_json::json!({"code": "set c=\"IrisDevTmp.Job\",n=0 for { set c=$order(^oddDEF(c)) quit:$extract(c,1,14)'=\"IrisDevTmp.Job\"  set n=n+1 } write \"jobs=\",n", "namespace": ns()}),
        );
        v["output"].as_str().unwrap_or_default().trim().to_string()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const PROD: &str = r#"Class Wf619Live.Prod Extends Ens.Production
{
XData ProductionDefinition
{
<Production Name="Wf619Live.Prod" TestingEnabled="true" LogGeneralTraceEvents="false">
  <ActorPoolSize>1</ActorPoolSize>
  <Item Name="EnsLib.Testing.Service" ClassName="EnsLib.Testing.Service" PoolSize="0" Enabled="true"></Item>
</Production>
}
}
"#;

/// Testing on, no Testing Service item: IRIS adds the service when it starts. One operation, for a
/// request to show the service it added really dispatches.
const BARE: &str = r#"Class Wf619Live.Bare Extends Ens.Production
{
XData ProductionDefinition
{
<Production Name="Wf619Live.Bare" TestingEnabled="true" LogGeneralTraceEvents="false">
  <ActorPoolSize>1</ActorPoolSize>
  <Item Name="Wf619Live.Echo" ClassName="Wf619Live.Echo" PoolSize="1" Enabled="true"></Item>
</Production>
}
}
"#;

const ECHO: &str = r#"Class Wf619Live.Echo Extends Ens.BusinessOperation
{
Method OnMessage(pReq As Ens.StringRequest, Output pResp As Ens.StringResponse) As %Status
{
    Set pResp = ##class(Ens.StringResponse).%New()
    Set pResp.StringValue = "echo:"_pReq.StringValue
    Quit $$$OK
}
}
"#;

/// An item named EnsLib.Testing.Service that is disabled: it replaces the one IRIS would add.
const OFF: &str = r#"Class Wf619Live.Off Extends Ens.Production
{
XData ProductionDefinition
{
<Production Name="Wf619Live.Off" TestingEnabled="true" LogGeneralTraceEvents="false">
  <ActorPoolSize>1</ActorPoolSize>
  <Item Name="EnsLib.Testing.Service" ClassName="EnsLib.Testing.Service" PoolSize="0" Enabled="false"></Item>
</Production>
}
}
"#;

fn test_class(name: &str, production: &str, body: &str) -> String {
    format!(
        "Class Wf619Live.{name} Extends %UnitTest.TestProduction\n{{\nParameter PRODUCTION = \"{production}\";\nMethod TestIt()\n{{\n    {body}\n}}\n}}\n"
    )
}

fn clean_up(s: &mut Session) {
    let _ = s.call(
        "iris_production",
        serde_json::json!({"action":"stop","namespace":ns()}),
    );
    for c in [
        "Green", "Hang", "NoSvc", "OffSvc", "Prod", "Bare", "Off", "Echo",
    ] {
        let _ = s.call(
            "iris_doc",
            serde_json::json!({"mode":"delete","name":format!("Wf619Live.{c}.cls"),"namespace":ns()}),
        );
    }
}

#[test]
#[ignore = "requires live IRIS"]
fn a_suite_runs_as_a_job_is_stopped_at_its_timeout_and_leaves_the_namespace_as_it_found_it() {
    let mut s = Session::start();
    if let Some(p) = s.production_now() {
        panic!(
            "production {p} is running in {}; this test starts and stops productions there, so it \
             does not run beside one",
            ns()
        );
    }
    let jobs_before = s.job_classes();

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        s.put("Wf619Live.Prod.cls", PROD);
        s.put("Wf619Live.Echo.cls", ECHO);
        s.put("Wf619Live.Bare.cls", BARE);
        s.put("Wf619Live.Off.cls", OFF);
        s.put(
            "Wf619Live.Green.cls",
            &test_class("Green", "Wf619Live.Prod", "do $$$AssertEquals(1,1,\"one\")"),
        );
        s.put(
            "Wf619Live.Hang.cls",
            &test_class("Hang", "Wf619Live.Prod", "hang 600"),
        );
        s.put(
            "Wf619Live.NoSvc.cls",
            // In OnAfterProductionStart: the framework runs the production's lifecycle in its own
            // TestControl method, and a Test* method runs after the production has stopped.
            "Class Wf619Live.NoSvc Extends %UnitTest.TestProduction\n{\nParameter PRODUCTION = \"Wf619Live.Bare\";\nMethod OnAfterProductionStart() As %Status\n{\n    set r=##class(Ens.StringRequest).%New(),r.StringValue=\"hi\"\n    do $$$AssertStatusOK(..SendRequest(\"Wf619Live.Echo\",r,.p,1,20),\"sent through the service IRIS added\")\n    do $$$AssertEquals($select($isobject($get(p)):p.StringValue,1:\"\"),\"echo:hi\",\"the reply came back\")\n    quit $$$OK\n}\n}\n",
        );
        s.put(
            "Wf619Live.OffSvc.cls",
            &test_class("OffSvc", "Wf619Live.Off", "do $$$AssertEquals(1,1,\"one\")"),
        );

        // 1. Green, through the job.
        let v = s.call(
            "iris_test",
            serde_json::json!({"pattern":"Wf619Live.Green","namespace":ns(),"timeout":120}),
        );
        assert_eq!(
            v["path"], "http",
            "control: the job leg ran, not docker: {v}"
        );
        assert_eq!(v["outcome"], "passed", "{v}");
        assert_eq!(s.production_now(), None, "nothing was running before: {v}");

        // 2. A suite that outlasts its timeout is stopped, with its production.
        let t = Instant::now();
        let v = s.call(
            "iris_test",
            serde_json::json!({"pattern":"Wf619Live.Hang","namespace":ns(),"timeout":15}),
        );
        assert_eq!(v["error_code"], "TIMEOUT", "{v}");
        assert_eq!(v["stopped"], true, "{v}");
        assert_eq!(v["run_may_still_be_going"], false, "{v}");
        assert!(
            v["output_tail"].as_array().is_some_and(|a| !a.is_empty()),
            "{v}"
        );
        assert!(
            v["events"].as_array().is_some_and(|a| !a.is_empty()),
            "the production started, so the event log has entries: {v}"
        );
        assert!(t.elapsed() < Duration::from_secs(60), "{:?}", t.elapsed());
        assert_eq!(
            s.production_now(),
            None,
            "the hung suite's production must not be left running: {v}"
        );

        // 3. The production running before is put back. The start is read back from the status
        // rather than from its own verdict, which on some instances carries progress lines.
        let _ = s.call(
            "iris_production",
            serde_json::json!({"action":"start","production":"Wf619Live.Bare","namespace":ns()}),
        );
        assert_eq!(
            s.production_now().as_deref(),
            Some("Wf619Live.Bare"),
            "precondition: the prior production is running"
        );
        let v = s.call(
            "iris_test",
            serde_json::json!({"pattern":"Wf619Live.Green","namespace":ns(),"timeout":120}),
        );
        assert_eq!(v["outcome"], "passed", "{v}");
        // The stopped Hang run left an incomplete result instance; this run must not read it as
        // its own (CI e2e caught exactly that).
        let suites: Vec<&str> = v["test_suites"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t["name"].as_str()).collect())
            .unwrap_or_default();
        assert_eq!(suites, ["Wf619Live.Green"], "{v}");
        assert_eq!(
            v["production_restore"]["action"], "started Wf619Live.Bare",
            "{v}"
        );
        assert_eq!(s.production_now().as_deref(), Some("Wf619Live.Bare"), "{v}");
        let _ = s.call(
            "iris_production",
            serde_json::json!({"action":"stop","namespace":ns()}),
        );

        // 4. No Testing Service item, testing on: it runs, and the request it sends through the
        // service IRIS added comes back.
        let v = s.call(
            "iris_test",
            serde_json::json!({"pattern":"Wf619Live.NoSvc","namespace":ns(),"timeout":120}),
        );
        assert_eq!(v["outcome"], "passed", "{v}");
        assert_eq!(v["failed"], 0, "{v}");

        // 5. An item of that name, disabled: refused before anything runs.
        let t = Instant::now();
        let v = s.call(
            "iris_test",
            serde_json::json!({"pattern":"Wf619Live.OffSvc","namespace":ns(),"timeout":60}),
        );
        assert_eq!(v["error_code"], "TESTING_SERVICE_MISSING", "{v}");
        assert_eq!(v["cause"], "SERVICE_DISABLED", "{v}");
        assert!(
            t.elapsed() < Duration::from_secs(10),
            "refused before the run: {:?}",
            t.elapsed()
        );

        // Every job class was deleted.
        assert_eq!(s.job_classes(), jobs_before, "a job class was left behind");
    }));
    clean_up(&mut s);
    if let Err(e) = outcome {
        std::panic::resume_unwind(e);
    }
}

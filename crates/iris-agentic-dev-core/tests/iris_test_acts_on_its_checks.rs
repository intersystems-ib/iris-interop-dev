//! #619 / #622: what `iris_test` does with its pre-run verdict and with the job's report, driven
//! through the binary against the stateful mock of the job protocol in
//! `a_long_suite_is_started_once::through_the_binary` (`JobSim`).
//!
//! A file of its own so these tests are not appended to another file's module, which is where
//! cross-branch conflicts in this repo come from.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::a_long_suite_is_started_once::through_the_binary::{
    bin, call, hits, job_server, port, sim_server, JobSim,
};

const NS: &str = "USER";

/// A Stop that answers but says the job is still alive is not a stopped run: the answer must
/// not claim `stopped`, and must say the run may still be going.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn iris_test_whose_job_survives_the_stop_says_it_may_still_be_going() {
    let mut sim = JobSim::new(Duration::from_secs(8), 200);
    sim.survives_stop = true;
    let server = sim_server(sim).await;
    let p = port(&server);
    let v = tokio::task::spawn_blocking(move || {
        call(
            p,
            "iris_test",
            serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 2}),
            Duration::from_secs(40),
        )
    })
    .await
    .expect("join");
    assert_eq!(v["error_code"], "TIMEOUT", "{v}");
    assert_eq!(v["run_may_still_be_going"], true, "{v}");
    assert!(v.get("stopped").is_none(), "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap_or_default()
            .contains("did not end"),
        "{v}"
    );
    assert_eq!(hits(&server, "_Stop()").await, 1, "{v}");
}

// ── #622 / #619: what iris_test does with the pre-run verdict and the job's report ──────────

fn suite_call(p: u16) -> serde_json::Value {
    call(
        p,
        "iris_test",
        serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 30}),
        Duration::from_secs(60),
    )
}

/// The verdict is ACTED on: a refusal starts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_pre_run_check_starts_nothing() {
    let cases = [
        (
            r#"iid:{"mode":"","classes_known":true,"productions":[{"test_class":"Wf576.Tests.Slow","production":"P","class_exists":true,"testing_enabled":true,"service":"disabled"}]}"#,
            "TESTING_SERVICE_MISSING",
        ),
        (
            r#"iid:{"mode":"LIVE","classes_known":true,"productions":[{"test_class":"Wf576.Tests.Slow","production":"P","class_exists":true,"testing_enabled":true,"service":"enabled"}]}"#,
            "SYSTEM_MODE_LIVE",
        ),
    ];
    for (preflight, code) in cases {
        let mut sim = JobSim::new(Duration::from_secs(1), 200);
        sim.preflight = Some(preflight.to_string());
        let server = sim_server(sim).await;
        let p = port(&server);
        let v = tokio::task::spawn_blocking(move || suite_call(p))
            .await
            .expect("join");
        assert_eq!(v["error_code"], code, "{v}");
        assert_eq!(
            hits(&server, "_Start(").await,
            0,
            "{code}: nothing may start: {v}"
        );
    }
}

/// A pre-run check that cannot be read is not a pass: nothing starts (the LIVE guard depends
/// on it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unreadable_pre_run_check_starts_nothing() {
    let mut sim = JobSim::new(Duration::from_secs(1), 200);
    sim.preflight = Some("slow output".to_string());
    let server = sim_server(sim).await;
    let p = port(&server);
    let v = tokio::task::spawn_blocking(move || suite_call(p))
        .await
        .expect("join");
    assert_eq!(v["success"], false, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap_or_default()
            .contains("pre-run check"),
        "{v}"
    );
    assert_eq!(hits(&server, "_Start(").await, 0, "{v}");
}

/// The control for the two above: a clean check DOES start the run, so their zero is not a
/// mock that never answers Start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clean_pre_run_check_starts_the_run_once() {
    let server = job_server(Duration::from_secs(1), 200).await;
    let p = port(&server);
    let v = tokio::task::spawn_blocking(move || suite_call(p))
        .await
        .expect("join");
    assert_eq!(hits(&server, "_Start(").await, 1, "{v}");
    assert_eq!(hits(&server, "_Collect()").await, 1, "{v}");
}

/// The job's restore report reaches the answer, and a run that ended early says so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_restore_report_and_an_early_end_reach_the_answer() {
    let mut sim = JobSim::new(Duration::from_secs(1), 200);
    sim.restore = r#"iid:{"action":"stopped P","ok":true}"#.to_string();
    sim.dies = true;
    let server = sim_server(sim).await;
    let p = port(&server);
    let v = tokio::task::spawn_blocking(move || suite_call(p))
        .await
        .expect("join");
    assert_eq!(v["production_restore"]["action"], "stopped P", "{v}");
    assert!(
        v["job_ended_early"]
            .as_str()
            .is_some_and(|s| s.contains("incomplete")),
        "{v}"
    );
    // Control: a run that ended normally and put nothing back carries neither.
    let server = job_server(Duration::from_secs(1), 200).await;
    let p = port(&server);
    let v = tokio::task::spawn_blocking(move || suite_call(p))
        .await
        .expect("join");
    assert!(v.get("production_restore").is_none(), "{v}");
    assert!(v.get("job_ended_early").is_none(), "{v}");
}

/// Two calls for the same suite in one session start ONE run: the second waits for the first
/// and says which run it got. (A second run would stop the first one's production.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_call_for_a_running_suite_waits_for_it() {
    let server = job_server(Duration::from_secs(4), 200).await;
    let p = port(&server);
    let (a, b) = tokio::task::spawn_blocking(move || {
        let mut child = Command::new(bin())
            .args(["mcp"])
            .env("IRIS_HOST", "127.0.0.1")
            .env("IRIS_WEB_PORT", p.to_string())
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
        let args = serde_json::json!({"pattern": "Wf576.Tests.Slow", "timeout": 30});
        let msgs = [
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"wf619","version":"0.1"}}}),
            serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}),
            serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"iris_test","arguments":args}}),
        ];
        for m in &msgs {
            stdin.write_all((m.to_string() + "\n").as_bytes()).unwrap();
        }
        stdin.flush().unwrap();
        std::thread::sleep(Duration::from_secs(2));
        let second = serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"iris_test","arguments":args}});
        stdin.write_all((second.to_string() + "\n").as_bytes()).unwrap();
        stdin.flush().unwrap();
        let mut got = std::collections::HashMap::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while got.len() < 2 && std::time::Instant::now() < deadline {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) {
                if let Some(id @ (2 | 3)) = v.get("id").and_then(|i| i.as_i64()) {
                    let text = v["result"]["content"][0]["text"].as_str().unwrap_or("{}");
                    got.insert(id, serde_json::from_str::<serde_json::Value>(text).unwrap());
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        (got.remove(&2).expect("first answer"), got.remove(&3).expect("second answer"))
    })
    .await
    .expect("join");
    assert_eq!(hits(&server, "_Start(").await, 1, "one run: {a} / {b}");
    assert!(
        a.get("run_id").is_none(),
        "the call that ran it gets no run_id: {a}"
    );
    assert_eq!(b["attached_to_run"], true, "{b}");
    assert!(
        b["run_id"].as_str().is_some_and(|s| s.starts_with("run-")),
        "{b}"
    );
}

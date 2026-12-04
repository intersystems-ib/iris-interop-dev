//! #491: the skill / kb tools answered a refused `^SKILLS` / `^KBCHUNKS` write as success, and a
//! failed `^KBCHUNKS` read as "no results".
//!
//! `IrisConnection::execute` is `docker exec -i <container> iris session ...`, and it returns
//! `Ok(stdout)` whenever docker printed anything — deliberately, the output is the diagnosis for
//! `iris_execute`. So a `<DIVIDE>`, a `<PROTECT>` or an `Access Denied` reached every write arm as
//! `Ok`, and each arm did `.unwrap_or_default()` then `success: true`.
//!
//! These tests drive the real handlers against a FAKE `docker` first on PATH, whose stdout is the
//! byte-for-byte shape measured on IRIS for Health 2026.1 (iid-e2e, 2026-12-03):
//!
//! ```text
//! good write      "\nNode: ..., Instance: IRIS\n\nUSER>\nok\nUSER>\n"
//! failing write   "...USER>\n\nSET x=1/0 WRITE \"ok\"\n^\n<DIVIDE>\nUSER>\n"   (the line is ECHOED)
//! unknown ns      "...\nAccess Denied\n"                                       (exit 0)
//! ```
//!
//! Every failure case has a positive control: the same handler with the GOOD output must answer
//! `success: true`, otherwise "the failure arm fired" could just be "everything fails".
//!
//! ONE `#[test]` per environment shape is not enough here: `IRIS_CONTAINER`, `PATH` and the
//! namespace variable are process-global, so every test takes `ENV_LOCK`.
#![cfg(unix)]

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::skills::SkillRegistry;
use iris_agentic_dev_core::tools::skills_tools::{
    handle_kb, handle_skill, handle_skill_community, KbParams, SkillCommunityParams, SkillParams,
};
use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const GOOD: &str = "\nNode: a84782960061, Instance: IRIS\n\nUSER>\nok\nUSER>\n";
/// A failing line is echoed back upper-cased and CONTAINS `WRITE "ok"` — a `contains("ok")`
/// check passes it.
const ECHOED_FAILURE: &str =
    "\nNode: a84782960061, Instance: IRIS\n\nUSER>\n\nSET x=1/0 WRITE \"ok\"\n^\n<DIVIDE>\nUSER>\n";
const PROTECT: &str = "\nNode: a84782960061, Instance: IRIS\n\nUSER>\n\nKILL ^SKILLS(\"a\") WRITE \"ok\"\n^\n<PROTECT> ^SKILLS,/db/\nUSER>\n";
/// The marker is not the LAST thing IRIS said: whatever follows it is an error, so the write is
/// not vouched for.
const OK_THEN_TRAP: &str =
    "\nNode: a84782960061, Instance: IRIS\n\nUSER>\nok\n<PROTECT> ^SKILLS,/db/\nUSER>\n";
const ACCESS_DENIED: &str = "\nNode: a84782960061, Instance: IRIS\n\nAccess Denied\n";

/// A fake `docker` on PATH. Call N prints `out.N` (else `out.last`) and exits with `exit`.
///
/// `PATH`, `FAKE_DIR` and `IRIS_CONTAINER` are changed for as long as it lives, and its snapshot
/// puts back whatever they were before, set or unset, when it drops.
struct FakeDocker {
    dir: tempfile::TempDir,
    _env: crate::process_env::EnvSnapshot,
}

impl FakeDocker {
    fn new(outputs: &[&str], exit: i32) -> Self {
        let env = crate::process_env::env_snapshot();
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let script = bin.join("docker");
        std::fs::write(
            &script,
            "#!/bin/sh\ncat >/dev/null\n\
             n=$(cat \"$FAKE_DIR/n\" 2>/dev/null || echo 0); n=$((n+1)); echo $n > \"$FAKE_DIR/n\"\n\
             f=\"$FAKE_DIR/out.$n\"; [ -f \"$f\" ] || f=\"$FAKE_DIR/out.last\"\n\
             cat \"$f\"\nexit $(cat \"$FAKE_DIR/exit\")\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (i, o) in outputs.iter().enumerate() {
            std::fs::write(dir.path().join(format!("out.{}", i + 1)), o).unwrap();
        }
        std::fs::write(
            dir.path().join("out.last"),
            outputs.last().copied().unwrap_or(""),
        )
        .unwrap();
        std::fs::write(dir.path().join("exit"), exit.to_string()).unwrap();
        let old_path = std::env::var("PATH").ok();
        crate::process_env::set_env(
            "PATH",
            format!("{}:{}", bin.display(), old_path.unwrap_or_default()),
        );
        crate::process_env::set_env("FAKE_DIR", dir.path());
        crate::process_env::set_env("IRIS_CONTAINER", "fake-container");
        FakeDocker { dir, _env: env }
    }

    fn calls(&self) -> usize {
        std::fs::read_to_string(self.dir.path().join("n"))
            .map(|s| s.trim().parse().unwrap())
            .unwrap_or(0)
    }
}

fn iris() -> IrisConnection {
    // RFC 2606 `.invalid`: nothing here may dial the network; only docker (the fake) is used.
    IrisConnection::new(
        "http://never-dialled.invalid",
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::EnvVar,
    )
}

fn payload(r: &rmcp::model::CallToolResult) -> serde_json::Value {
    let text = match &r.content[0] {
        rmcp::model::ContentBlock::Text(t) => &t.text,
        _ => panic!("expected text content"),
    };
    serde_json::from_str(text).unwrap()
}

fn history(n: usize) -> Mutex<VecDeque<iris_agentic_dev_core::tools::ToolCallEntry>> {
    let mut h = VecDeque::new();
    for i in 0..n {
        h.push_back(iris_agentic_dev_core::tools::ToolCallEntry {
            tool: format!("t{}", i % 2),
            success: true,
            timestamp: std::time::Instant::now(),
        });
    }
    Mutex::new(h)
}

async fn skill(action: &str, name: Option<&str>) -> rmcp::model::CallToolResult {
    let h = history(6);
    handle_skill(
        &iris(),
        &reqwest::Client::new(),
        SkillParams {
            action: action.into(),
            name: name.map(String::from),
            query: None,
        },
        &h,
    )
    .await
    .unwrap()
}

fn assert_failure(
    what: &str,
    r: &rmcp::model::CallToolResult,
    codes: &[&str],
) -> serde_json::Value {
    let v = payload(r);
    assert_eq!(
        r.is_error,
        Some(true),
        "{what}: must be an error result: {v}"
    );
    assert_eq!(v["success"], false, "{what}: {v}");
    let code = v["error_code"].as_str().unwrap_or("");
    assert!(
        codes.contains(&code),
        "{what}: error_code {code:?} not in {codes:?}: {v}"
    );
    v
}

fn assert_success(what: &str, r: &rmcp::model::CallToolResult) -> serde_json::Value {
    let v = payload(r);
    assert_eq!(
        r.is_error,
        Some(false),
        "{what}: POSITIVE CONTROL failed: {v}"
    );
    assert_eq!(v["success"], true, "{what}: {v}");
    v
}

const WRITE_FAIL: &[&str] = &["SKILLS_WRITE_FAILED"];

/// Every shape of "IRIS did not do it" that reaches a write arm as `Ok(stdout)`.
const REFUSED: [(&str, &str); 4] = [
    ("echoed <DIVIDE>", ECHOED_FAILURE),
    ("<PROTECT>", PROTECT),
    ("Access Denied (exit 0)", ACCESS_DENIED),
    ("the marker followed by a trap", OK_THEN_TRAP),
];

#[tokio::test]
async fn skill_forget_reads_the_marker() {
    let _env = crate::process_env::env_snapshot();
    let _g = ENV_LOCK.lock().await;
    crate::process_env::remove_env("OBJECTSCRIPT_SKILLMCP_NAMESPACE");
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        let v = assert_success("forget", &skill("forget", Some("a")).await);
        assert_eq!(v["action"], "forgotten", "{v}");
    }
    for (what, out) in REFUSED {
        let _d = FakeDocker::new(&[out], 0);
        let v = assert_failure(what, &skill("forget", Some("a")).await, WRITE_FAIL);
        assert!(
            v.get("action").is_none(),
            "{what}: no 'forgotten' may survive: {v}"
        );
        assert_eq!(v["source"], "^SKILLS", "{v}");
        assert!(
            v["raw_excerpt"].as_str().is_some(),
            "{what}: carries the reason: {v}"
        );
    }
    // docker itself failed: non-zero exit, nothing printed -> Unavailable, not "forgotten".
    {
        let _d = FakeDocker::new(&[""], 1);
        assert_failure(
            "docker exit 1",
            &skill("forget", Some("a")).await,
            &["DOCKER_REQUIRED"],
        );
    }
    // no container configured at all
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        crate::process_env::remove_env("IRIS_CONTAINER");
        assert_failure(
            "no container",
            &skill("forget", Some("a")).await,
            &["DOCKER_REQUIRED"],
        );
    }
}

#[tokio::test]
async fn skill_propose_reads_the_marker() {
    let _env = crate::process_env::env_snapshot();
    let _g = ENV_LOCK.lock().await;
    crate::process_env::remove_env("OBJECTSCRIPT_SKILLMCP_NAMESPACE");
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        let v = assert_success("propose", &skill("propose", None).await);
        assert!(v["skill"]["name"].as_str().is_some(), "{v}");
    }
    for (what, out) in REFUSED {
        let _d = FakeDocker::new(&[out], 0);
        let v = assert_failure(what, &skill("propose", None).await, WRITE_FAIL);
        assert!(
            v.get("skill").is_none(),
            "{what}: a skill that was not stored is reported: {v}"
        );
    }
}

async fn registry_with(name: &str) -> SkillRegistry {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/o/r/HEAD/iris-agentic-dev.toml"))
        .respond_with(ResponseTemplate::new(200).set_body_string(format!(
            "[package]\nname = \"r\"\nversion = \"1.0.0\"\n[provides]\nskills = [\"skills/{name}\"]\n"
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/o/r/HEAD/skills/{name}/SKILL.md")))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(format!("---\nname: {name}\ndescription: d\n---\n\nbody\n")),
        )
        .mount(&server)
        .await;
    let mut reg = SkillRegistry::new();
    reg.load_from_github_at(&server.uri(), "o/r").await.unwrap();
    reg
}

#[tokio::test]
async fn community_install_reads_the_marker() {
    let _env = crate::process_env::env_snapshot();
    let _g = ENV_LOCK.lock().await;
    crate::process_env::remove_env("OBJECTSCRIPT_SKILLMCP_NAMESPACE");
    let reg = registry_with("alpha").await;
    let install = || SkillCommunityParams {
        action: "install".into(),
        package: Some("alpha".into()),
    };
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        let r = handle_skill_community(&iris(), &reqwest::Client::new(), install(), &reg)
            .await
            .unwrap();
        let v = assert_success("install", &r);
        assert_eq!(v["installed"], "alpha", "{v}");
    }
    for (what, out) in REFUSED {
        let _d = FakeDocker::new(&[out], 0);
        let r = handle_skill_community(&iris(), &reqwest::Client::new(), install(), &reg)
            .await
            .unwrap();
        let v = assert_failure(what, &r, WRITE_FAIL);
        assert!(v.get("installed").is_none(), "{what}: {v}");
    }
}

fn kb_dir(files: &[&str]) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    for f in files {
        std::fs::write(d.path().join(f), format!("# {f}\ncontent\n")).unwrap();
    }
    d
}

async fn kb_index(dir: &Path) -> rmcp::model::CallToolResult {
    handle_kb(
        &iris(),
        &reqwest::Client::new(),
        KbParams {
            action: "index".into(),
            path: Some(dir.display().to_string()),
            query: None,
            top_k: 5,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn kb_index_counts_only_confirmed_chunks() {
    let _env = crate::process_env::env_snapshot();
    let _g = ENV_LOCK.lock().await;
    crate::process_env::remove_env("OBJECTSCRIPT_SKILLMCP_NAMESPACE");
    let dir = kb_dir(&["a.md", "b.md", "c.txt"]);
    // positive control: three confirmed Sets -> indexed 3
    {
        let d = FakeDocker::new(&[GOOD], 0);
        let v = assert_success("index", &kb_index(dir.path()).await);
        assert_eq!(v["indexed"], 3, "{v}");
        assert_eq!(d.calls(), 3);
    }
    // every Set refused: the old code said `indexed: 3, success: true`
    for (what, out) in REFUSED {
        let d = FakeDocker::new(&[out], 0);
        let v = assert_failure(what, &kb_index(dir.path()).await, &["KB_WRITE_FAILED"]);
        assert_eq!(v["indexed_before_failure"], 0, "{what}: {v}");
        assert!(
            v.get("indexed").is_none(),
            "{what}: no full count may survive: {v}"
        );
        assert_eq!(d.calls(), 1, "{what}: stops at the first unconfirmed chunk");
    }
    // a PARTIAL index: the second Set is refused. read_dir order is arbitrary, so assert on
    // the count, not on which file.
    {
        let d = FakeDocker::new(&[GOOD, ECHOED_FAILURE], 0);
        let v = assert_failure("partial", &kb_index(dir.path()).await, &["KB_WRITE_FAILED"]);
        assert_eq!(v["indexed_before_failure"], 1, "{v}");
        assert!(v["failed_file"].as_str().is_some(), "{v}");
        assert_eq!(d.calls(), 2);
    }
    // no container: nothing was indexed and the answer must not be a count
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        crate::process_env::remove_env("IRIS_CONTAINER");
        assert_failure(
            "no container",
            &kb_index(dir.path()).await,
            &["DOCKER_REQUIRED"],
        );
    }
    // a directory that cannot be read is not "nothing to index"
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        let missing: PathBuf = dir.path().join("does-not-exist");
        assert_failure(
            "missing dir",
            &kb_index(&missing).await,
            &["WORKSPACE_NOT_FOUND"],
        );
    }
    // a directory with nothing indexable IS a legitimate zero (control for the line above)
    {
        let empty = kb_dir(&["x.rs"]);
        let _d = FakeDocker::new(&[GOOD], 0);
        let v = assert_success("empty dir", &kb_index(empty.path()).await);
        assert_eq!(v["indexed"], 0, "{v}");
    }
}

async fn kb_recall() -> rmcp::model::CallToolResult {
    handle_kb(
        &iris(),
        &reqwest::Client::new(),
        KbParams {
            action: "recall".into(),
            path: None,
            query: Some("hl7".into()),
            top_k: 5,
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn kb_recall_failure_is_not_zero_hits() {
    let _env = crate::process_env::env_snapshot();
    let _g = ENV_LOCK.lock().await;
    crate::process_env::remove_env("OBJECTSCRIPT_SKILLMCP_NAMESPACE");
    // controls: a genuine zero-hit recall and a one-hit recall are both successes
    {
        let _d = FakeDocker::new(&["\nNode: n, Instance: IRIS\n\nUSER>\n[]\nUSER>\n"], 0);
        let v = assert_success("zero hits", &kb_recall().await);
        assert_eq!(v["results"], serde_json::json!([]), "{v}");
    }
    {
        let hit = "\nNode: n, Instance: IRIS\n\nUSER>\n[{\"file\":\"a.md\",\"excerpt\":\"hl7\"}]\nUSER>\n";
        let _d = FakeDocker::new(&[hit], 0);
        let v = assert_success("one hit", &kb_recall().await);
        assert_eq!(v["results"].as_array().map(Vec::len), Some(1), "{v}");
    }
    // the read FAILED: each of these used to answer `results: []`, success true
    for (what, out) in [
        ("echoed <DIVIDE>", ECHOED_FAILURE),
        ("Access Denied", ACCESS_DENIED),
        (
            "a JSON object, not an array",
            "USER>\n{\"found\":0}\nUSER>\n",
        ),
    ] {
        let _d = FakeDocker::new(&[out], 0);
        let v = assert_failure(what, &kb_recall().await, &["KB_PARSE_FAILED"]);
        assert!(
            v.get("results").is_none(),
            "{what}: no results may survive: {v}"
        );
        assert_eq!(v["source"], "^KBCHUNKS", "{v}");
    }
    {
        let _d = FakeDocker::new(&[""], 1);
        assert_failure("docker exit 1", &kb_recall().await, &["DOCKER_REQUIRED"]);
    }
}

// ── the standalone tools: the WIRING layer ───────────────────────────────────────────────────
//
// `skill_forget` and `kb_index` are `#[tool]` methods in tools/mod.rs that forward to the
// functions the tests above drive. Those tests cannot reach the forwarding line, so reverting it
// to "ignore the result, answer success" left every one of them green (measured by mutation).
// This one spawns the real binary, in the toolset that carries both tools, with the same fake
// `docker` first on PATH. It runs `target/debug/iris-interop-dev`, a binary from ANOTHER package:
// `cargo test --test ...` does not rebuild it, so `cargo build --workspace` must come first (a
// stale binary makes this pass whatever src/ says).

/// Call `tool` on a freshly spawned `iris-interop-dev mcp` and return the payload plus isError.
fn call_over_stdio(tool: &str, args: serde_json::Value) -> (serde_json::Value, bool) {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    let mut bin = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    bin.pop();
    bin.pop();
    bin.push("target/debug/iris-interop-dev");
    assert!(
        bin.exists(),
        "{} missing: run `cargo build --workspace` first; this test must fail, not skip",
        bin.display()
    );
    let mut child = Command::new(&bin)
        .arg("mcp")
        .env("IRIS_HOST", "127.0.0.1")
        .env("IRIS_WEB_PORT", "9")
        .env("IRIS_TOOLSET", "merged")
        .env("OBJECTSCRIPT_LEARNING", "true")
        .env_remove("OBJECTSCRIPT_SKILLMCP_NAMESPACE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn iris-interop-dev mcp");
    let mut stdin = child.stdin.take().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut send = |m: serde_json::Value| {
        writeln!(stdin, "{m}").unwrap();
        stdin.flush().unwrap();
    };
    let mut recv = |id: u64| -> serde_json::Value {
        loop {
            let mut l = String::new();
            assert!(out.read_line(&mut l).unwrap() > 0, "server closed stdout");
            let v: serde_json::Value = serde_json::from_str(&l).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    };
    send(
        serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}),
    );
    recv(1);
    send(serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}}));
    send(
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":tool,"arguments":args}}),
    );
    let resp = recv(2);
    let _ = child.kill();
    let _ = child.wait();
    let result = resp
        .get("result")
        .unwrap_or_else(|| panic!("{tool}: JSON-RPC error instead of a tool result: {resp}"));
    let text = result["content"][0]["text"].as_str().expect("text content");
    (
        serde_json::from_str(text).unwrap(),
        result["isError"].as_bool().unwrap_or(false),
    )
}

#[tokio::test]
async fn the_standalone_tools_forward_the_write_outcome() {
    let _g = ENV_LOCK.lock().await;
    let dir = kb_dir(&["a.md"]);
    let kb_args = serde_json::json!({"workspace_path": dir.path().display().to_string()});
    let forget_args = serde_json::json!({"name": "a"});
    // positive control: the same two calls, good output -> success, so a failure below is the
    // classification and not "this harness cannot reach the tools at all".
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        let (v, err) = call_over_stdio("skill_forget", forget_args.clone());
        assert!(!err && v["success"] == true, "control skill_forget: {v}");
    }
    {
        let _d = FakeDocker::new(&[GOOD], 0);
        let (v, err) = call_over_stdio("kb_index", kb_args.clone());
        assert!(!err && v["indexed"] == 1, "control kb_index: {v}");
    }
    for (what, out) in REFUSED {
        let _d = FakeDocker::new(&[out], 0);
        let (v, err) = call_over_stdio("skill_forget", forget_args.clone());
        assert!(
            err && v["success"] == false && v["error_code"] == "SKILLS_WRITE_FAILED",
            "skill_forget / {what}: {v}"
        );
        drop(_d);
        let _d2 = FakeDocker::new(&[out], 0);
        let (v, err) = call_over_stdio("kb_index", kb_args.clone());
        assert!(
            err && v["success"] == false && v["error_code"] == "KB_WRITE_FAILED",
            "kb_index / {what}: {v}"
        );
    }
}

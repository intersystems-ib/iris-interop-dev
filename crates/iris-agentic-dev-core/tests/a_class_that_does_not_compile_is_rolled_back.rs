//! #596: an item action whose production-class edit does not compile is undone.
//!
//! Measured on IRIS for Health 2026.1 (iid-e2e): a production class stored with XData that does not
//! compile left the configuration unopenable ("Cannot open production"), so every later call on that
//! production failed and named the production, not the edit. Writing the previous class text back
//! and compiling it restored BOTH the class and the configuration (the compile replays the XData).
//!
//! So: an edit that is stored and does not compile is rolled back and answered as failed with
//! nothing changed; a rollback that fails is its own answer, carrying the text to put back; and a
//! compile whose outcome is unknown is NOT rolled back, because it may still be running.
//!
//! The production class is also a document under source control like any other, so its write
//! passes the same pre-check `iris_doc put` does, before anything is changed when it can be.

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::interop::{
    complete_item_mutation, interop_production_item_impl, ClassEditRequest, ProductionItemParams,
};
use iris_agentic_dev_core::tools::production_xdata::ClassOutcome;
use wiremock::matchers::{body_string_contains, method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const CLASS: &str = "Class Wf596.Production Extends Ens.Production\n{\n\nXData ProductionDefinition\n{\n<Production Name=\"Wf596.Production\">\n  <!-- keep me -->\n  <Item Name=\"Wf596.A\" ClassName=\"EnsLib.File.PassthroughOperation\" Enabled=\"false\" />\n</Production>\n}\n\n}\n";

const STORED: &str = r#"{"status":{"errors":[],"summary":""},"console":[],"result":{"name":"Wf596.Production.cls","db":"USER","status":"","content":[]}}"#;
const REFUSED: &str = r#"{"status":{"errors":[],"summary":""},"console":[],"result":{"name":"Wf596.Production.cls","db":"","status":"ERROR #16021: Illegal Header Line: x","content":""}}"#;
const COMPILED: &str = r#"{"status":{"errors":[],"summary":""},"console":["Compilation finished successfully in 0.1s."],"result":{"content":[]}}"#;
const DOES_NOT_COMPILE: &str = r#"{"status":{"errors":[],"summary":""},"console":["ERROR <Ens>ErrInvalidProduction: Invalid Production","Detected 1 errors during compilation"],"result":{"content":[]}}"#;
const NOT_JSON: &str = "<html>gateway error</html>";
/// Not a body: [`reply`] answers it with HTTP 500.
const HTTP_500: &str = "\u{0}http-500";

fn reply(body: &str) -> ResponseTemplate {
    if body == HTTP_500 {
        return ResponseTemplate::new(500).set_body_string("Internal Server Error");
    }
    ResponseTemplate::new(200)
        .set_body_string(body)
        .insert_header("content-type", "application/json")
}

/// The class's first PUT and compile answer `put1`/`compile1`; any later ones (the restore) answer
/// `put2`/`compile2`. The generator's scratch class is always stored and compiled.
async fn server(put2: &str, compile1: &str, compile2: &str) -> MockServer {
    let server = MockServer::start().await;
    crate::scm_mock::no_source_control(&server).await;
    let lines: Vec<&str> = CLASS.lines().collect();
    Mock::given(method("GET"))
        .and(path_regex(r".*/doc/Wf596\.Production\.cls"))
        .respond_with(reply(
            &serde_json::json!({"result": {"content": lines}}).to_string(),
        ))
        .mount(&server)
        .await;
    for (pat_put, first, later) in [(true, STORED, put2), (false, compile1, compile2)] {
        let m = if pat_put {
            Mock::given(method("PUT")).and(path_regex(r".*/doc/Wf596\.Production\.cls.*"))
        } else {
            Mock::given(method("POST"))
                .and(path_regex(r".*/action/compile.*"))
                .and(body_string_contains("Wf596.Production.cls"))
        };
        m.respond_with(reply(first))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        let m = if pat_put {
            Mock::given(method("PUT")).and(path_regex(r".*/doc/Wf596\.Production\.cls.*"))
        } else {
            Mock::given(method("POST"))
                .and(path_regex(r".*/action/compile.*"))
                .and(body_string_contains("Wf596.Production.cls"))
        };
        m.respond_with(reply(later))
            .with_priority(2)
            .mount(&server)
            .await;
    }
    Mock::given(method("PUT"))
        .respond_with(reply(STORED))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile.*"))
        .respond_with(reply(COMPILED))
        .mount(&server)
        .await;
    update_answers(&server).await;
    server
}

/// Every generator run after the source-control probe (the live update) succeeds.
async fn update_answers(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .and(body_string_contains("_Execute()"))
        .respond_with(reply(
            &serde_json::json!({"status": {"errors": [], "summary": ""}, "console": [],
                "result": {"content": [{"result": "OK:Wf596.Production"}]}})
            .to_string(),
        ))
        .mount(server)
        .await;
}

fn iris(server: &MockServer) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

/// The class texts the PUTs of `Wf596.Production.cls` carried, in order.
async fn class_puts(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.method.as_str() == "PUT" && r.url.path().contains("Wf596.Production.cls"))
        .map(|r| {
            let v: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            v["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect()
}

async fn updated(server: &MockServer) -> bool {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .any(|r: &Request| String::from_utf8_lossy(&r.body).contains("UpdateProduction"))
}

/// Enable Wf596.A on a RUNNING production, through the class step.
async fn enable(
    server: &MockServer,
) -> Result<ClassOutcome, Result<rmcp::model::CallToolResult, rmcp::ErrorData>> {
    complete_item_mutation(
        &iris(server),
        &reqwest::Client::new(),
        "USER",
        "Wf596.Production",
        true,
        None,
        &ClassEditRequest::SetEnabled("Wf596.A", true),
    )
    .await
}

fn envelope(r: Result<rmcp::model::CallToolResult, rmcp::ErrorData>) -> serde_json::Value {
    let text = r.expect("an answer").content[0]
        .as_text()
        .unwrap()
        .text
        .clone();
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn an_edit_that_does_not_compile_is_rolled_back_and_answered_as_failed() {
    let s = server(STORED, DOES_NOT_COMPILE, COMPILED).await;
    let v = envelope(
        enable(&s)
            .await
            .expect_err("a rolled-back edit is not a success"),
    );
    assert_eq!(v["error_code"], "CLASS_COMPILE_FAILED", "{v}");
    assert_eq!(v["changed"], false, "{v}");
    assert_eq!(v["restored"], true, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("ErrInvalidProduction"),
        "{v}"
    );
    let puts = class_puts(&s).await;
    assert_eq!(puts.len(), 2, "the edit, then the restore");
    assert!(
        puts[0].contains(r#"Wf596.A" ClassName="EnsLib.File.PassthroughOperation" Enabled="true""#)
    );
    assert_eq!(
        puts[1].lines().collect::<Vec<_>>(),
        CLASS.lines().collect::<Vec<_>>(),
        "the restore writes back exactly the text the edit was planned from"
    );
    assert!(
        !updated(&s).await,
        "nothing to apply to the running production"
    );
}

#[tokio::test]
async fn a_restore_that_is_refused_is_its_own_answer_with_the_text_to_put_back() {
    let s = server(REFUSED, DOES_NOT_COMPILE, COMPILED).await;
    let v = envelope(enable(&s).await.expect_err("not restored is a failure"));
    assert_eq!(v["error_code"], "CLASS_COMPILE_FAILED_NOT_RESTORED", "{v}");
    assert_eq!(v["restored"], false, "{v}");
    assert_eq!(v["changed"], true, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("#16021"),
        "the restore's reason: {v}"
    );
    assert_eq!(
        v["previous_text"]
            .as_str()
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        CLASS.lines().collect::<Vec<_>>()
    );
    assert!(
        !updated(&s).await,
        "the production cannot be opened; no update"
    );
}

#[tokio::test]
async fn a_restore_that_does_not_compile_either_is_not_restored() {
    let s = server(STORED, DOES_NOT_COMPILE, DOES_NOT_COMPILE).await;
    let v = envelope(enable(&s).await.expect_err("not restored is a failure"));
    assert_eq!(v["error_code"], "CLASS_COMPILE_FAILED_NOT_RESTORED", "{v}");
    assert_eq!(class_puts(&s).await.len(), 2);
}

/// A compile whose outcome is unknown may still be running: writing the old text over it would race
/// it. Not rolled back, and reported as the class not saved, as before.
#[tokio::test]
async fn a_compile_with_no_readable_outcome_is_not_rolled_back() {
    let s = server(STORED, NOT_JSON, COMPILED).await;
    let out = enable(&s).await.map_err(|_| "no rollback answer").unwrap();
    assert!(
        matches!(&out, ClassOutcome::NotSaved(why) if why.contains("unknown")),
        "{out:?}"
    );
    assert_eq!(class_puts(&s).await.len(), 1, "no restore was written");
}

/// A compile that answered an HTTP error said nothing about whether the class compiles, and may
/// still be running: not rolled back either.
#[tokio::test]
async fn a_compile_that_answers_an_http_error_is_not_rolled_back() {
    let s = server(STORED, HTTP_500, COMPILED).await;
    let out = enable(&s).await.map_err(|_| "no rollback answer").unwrap();
    assert!(
        matches!(&out, ClassOutcome::NotSaved(why) if why.contains("HTTP 500")),
        "{out:?}"
    );
    assert_eq!(class_puts(&s).await.len(), 1, "no restore was written");
}

/// The control: an edit that compiles is saved, written once, and the running production updated.
#[tokio::test]
async fn an_edit_that_compiles_is_saved_and_not_restored() {
    let s = server(STORED, COMPILED, COMPILED).await;
    let out = enable(&s)
        .await
        .map_err(|_| "the update answers OK")
        .unwrap();
    assert_eq!(out, ClassOutcome::Saved);
    assert_eq!(class_puts(&s).await.len(), 1);
    assert!(
        updated(&s).await,
        "the running production is updated after a saved edit"
    );
}

// ── source control ─────────────────────────────────────────────────────────────────────────

const ASKS: &str = r#"{"kind":"action","code":1,"msg":"Check out Wf596.Production.cls?"}"#;

async fn scm_server() -> MockServer {
    let server = MockServer::start().await;
    crate::scm_mock::source_control_says(&server, ASKS).await;
    let lines: Vec<&str> = CLASS.lines().collect();
    Mock::given(method("GET"))
        .and(path_regex(r".*/doc/Wf596\.Production\.cls"))
        .respond_with(reply(
            &serde_json::json!({"result": {"content": lines}}).to_string(),
        ))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .respond_with(reply(STORED))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile.*"))
        .respond_with(reply(COMPILED))
        .mount(&server)
        .await;
    update_answers(&server).await;
    server
}

async fn generator_runs(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| String::from_utf8_lossy(&r.body).contains("_Execute()"))
        .count()
}

/// With the production named, source control is asked BEFORE the configuration is saved: a class
/// that needs a checkout leaves nothing changed, and the provider's own words are passed on.
#[tokio::test]
async fn a_production_class_that_needs_a_checkout_changes_nothing() {
    let s = scm_server().await;
    let v = envelope(
        interop_production_item_impl(
            Some(&iris(&s)),
            ProductionItemParams {
                action: "enable".into(),
                item: "Wf596.A".into(),
                items: Vec::new(),
                namespace: "USER".into(),
                settings: Default::default(),
                apply: true,
                class_name: None,
                enabled: None,
                production: Some("Wf596.Production".into()),
                pool_size: None,
                category: None,
            },
        )
        .await,
    );
    assert_eq!(v["error_code"], "SCM_CHECKOUT_REQUIRED", "{v}");
    assert_eq!(v["changed"], false, "{v}");
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("Check out Wf596.Production.cls?"),
        "{v}"
    );
    assert_eq!(
        generator_runs(&s).await,
        1,
        "the probe ran; the item change did not: {v}"
    );
    assert!(class_puts(&s).await.is_empty(), "{v}");
}

/// With the production resolved only by IRIS (after the save), the class write is still asked
/// about, and a refusal leaves the class as it was.
#[tokio::test]
async fn the_late_path_asks_too_and_leaves_the_class_alone() {
    let s = scm_server().await;
    let out = enable(&s)
        .await
        .map_err(|_| "no live update was reached")
        .unwrap();
    assert!(
        matches!(&out, ClassOutcome::NotSaved(why) if why.contains("SCM_CHECKOUT_REQUIRED")),
        "{out:?}"
    );
    assert!(class_puts(&s).await.is_empty());
}

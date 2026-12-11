//! #474: `iris_source_control(action=menu)` answered `{"success": true, "actions": []}` for four
//! different situations, one of which is the only one that statement is true of:
//!
//! | what happened | old answer | now |
//! |---|---|---|
//! | the request itself failed (`xecute` returned `Err`, flattened by `unwrap_or_default`) | `actions: []` | refusal, `IRIS_EXECUTE_ERROR` (or the classifier's more specific code) |
//! | no source-control session could start (a bare `SCM_UNAVAILABLE` line) | `actions: []` | refusal, `SCM_UNAVAILABLE` |
//! | the generator wrote an `ERROR…` line (`continue`d over) | `actions: []` | refusal naming the line |
//! | the `MenuItems` query failed INSIDE IRIS (its `%Status` was discarded, so zero rows) | `actions: []` | refusal, via the snippet's own `SCMMENU|1|<why>` marker |
//! | the server answered "no actions" | `actions: []` | `success: true, actions: []` |
//!
//! The last row is the only legitimate empty menu, and it is the one that must still work: a
//! caller treats `actions: []` as "nothing to do for this document", so it may only come from the
//! snippet reaching its own completion marker `SCMMENU|0`.
//!
//! The handler is driven over wiremock, because the defect is in what the handler does with the
//! four outcomes of one call.

use iris_agentic_dev_core::elicitation::{CheckoutCache, ElicitationStore};
use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::scm::{
    handle_iris_source_control, parse_menu_output, MenuRead, ScmParams,
};
use wiremock::matchers::{body_string_contains, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn conn(server: &MockServer) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

fn payload<T: serde::Serialize>(r: &T) -> serde_json::Value {
    let v = serde_json::to_value(r).expect("the result must serialise");
    let text = v["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {v}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("content was not JSON ({e}): {text}"))
}

fn menu_params() -> ScmParams {
    serde_json::from_value(serde_json::json!({"action": "menu", "document": "Wf474.Doc.cls"}))
        .expect("ScmParams must deserialise from this shape")
}

/// Everything `execute_via_generator` touches except the SELECT that carries the output.
async fn generator(server: &MockServer) {
    Mock::given(method("PUT"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/IrisDevTmp\..*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(r"^/api/atelier/v1/USER/doc/IrisDevTmp\..*"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/atelier/v1/USER/action/compile"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": {"log": []}})),
        )
        .mount(server)
        .await;
}

async fn menu_output(server: &MockServer, out: &str) {
    Mock::given(method("POST"))
        .and(path("/api/atelier/v1/USER/action/query"))
        .and(body_string_contains("_Execute"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"result": {"content": [{"result": out}]}})),
        )
        .mount(server)
        .await;
}

async fn run(server: &MockServer) -> serde_json::Value {
    let c = conn(server);
    payload(
        &handle_iris_source_control(
            &c,
            &reqwest::Client::new(),
            menu_params(),
            &ElicitationStore::new(),
            &CheckoutCache::new(),
        )
        .await
        .expect("the handler returns Ok with an error payload, not an Err"),
    )
}

/// A refusal carries a code to branch on and NO `actions` key — a present `[]` is the negative
/// fact this refuses.
fn assert_refusal(v: &serde_json::Value, what: &str) {
    assert_eq!(v["success"], false, "{what}: {v}");
    assert!(
        v["error_code"].as_str().is_some_and(|c| !c.is_empty()),
        "{what}: no error_code to branch on: {v}"
    );
    assert!(
        v["actions"].is_null(),
        "{what}: a failed read must carry no `actions` key: {v}"
    );
}

/// iris-legacy-kit SCM-2: a namespace with NO source-control class is a fact IRIS states (the class
/// probe answers empty), and the answer says so: success, `source_control: none`, no actions. It
/// used to be the `SCM_UNAVAILABLE` refusal "the menu is UNKNOWN", while `status` on the same
/// document said `controlled: false`.
#[tokio::test]
async fn a_namespace_without_source_control_says_so() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "SCMCLASS|\nSCMNONE|").await;
    let v = run(&server).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["source_control"], "none", "{v}");
    assert_eq!(v["actions"], serde_json::json!([]), "{v}");
    assert!(
        v["note"].as_str().is_some_and(|n| n.contains("USER")),
        "{v}"
    );
}

/// With a class configured, a session that will not start is still a refusal, and the class
/// travels with an answered menu.
#[tokio::test]
async fn a_configured_class_that_will_not_start_is_still_unavailable() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "SCMCLASS|Acme.SourceControl\nSCM_UNAVAILABLE").await;
    let v = run(&server).await;
    assert_refusal(&v, "configured class, no session");

    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(
        &server,
        "SCMCLASS|Acme.SourceControl\n%CheckOut|1\nSCMMENU|0|",
    )
    .await;
    let v = run(&server).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["source_control_class"], "Acme.SourceControl", "{v}");
}

#[tokio::test]
async fn a_failed_request_is_not_an_empty_menu() {
    // Nothing mounted: the scratch-class PUT is refused, so execute_via_generator returns Err.
    let server = MockServer::start().await;
    let v = run(&server).await;
    assert_refusal(&v, "transport failure");
}

#[tokio::test]
async fn an_unavailable_session_is_not_an_empty_menu() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "SCM_UNAVAILABLE").await;
    let v = run(&server).await;
    assert_refusal(&v, "SCM_UNAVAILABLE");
    assert_eq!(v["error_code"], "SCM_UNAVAILABLE", "{v}");
}

#[tokio::test]
async fn an_error_line_is_not_an_empty_menu() {
    for out in [
        "ERROR: <PROTECT> 3 RunUser+1^IrisDevTmp.Run1.1 ^SYS",
        "ERROR($ZERROR): <UNDEFINED>x+1^Wf474 *y",
        "ERROR($DEVICE): output capture lost",
        // An ERROR line that is NOT the last line and carries no `<SIGNAL>`: `runtime_abort_line`
        // does not see it, and a completion marker after it must not launder it into an answer.
        "ERROR: plain text, no signal\nSCMMENU|0|",
    ] {
        let server = MockServer::start().await;
        generator(&server).await;
        menu_output(&server, out).await;
        let v = run(&server).await;
        assert_refusal(&v, out);
        assert!(
            v["error"]
                .as_str()
                .unwrap_or("")
                .contains(out.split(' ').next().unwrap()),
            "the refusal must carry the line it was made from ({out}): {v}"
        );
    }
}

#[tokio::test]
async fn no_output_at_all_is_not_an_empty_menu() {
    // Nothing the snippet could have written means it never ran to its end.
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "").await;
    let v = run(&server).await;
    assert_refusal(&v, "empty output with no completion marker");
}

#[tokio::test]
async fn a_menu_query_that_failed_inside_iris_is_not_an_empty_menu() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "SCMMENU|1|ERROR #5001: MenuItems query refused").await;
    let v = run(&server).await;
    assert_refusal(&v, "in-IRIS failure");
    assert!(
        v["error"].as_str().unwrap_or("").contains("#5001"),
        "the snippet's own reason must reach the caller: {v}"
    );
}

/// Rows written before the failure do not make the menu readable: a partial menu is not a menu.
#[tokio::test]
async fn a_partial_menu_is_not_a_menu() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "%CheckOut|1\nSCMMENU|1|<PROTECT>").await;
    let v = run(&server).await;
    assert_refusal(&v, "partial menu");
}

// ── the answers that must stay answers ───────────────────────────────────────────────────────

#[tokio::test]
async fn an_answered_no_actions_is_still_an_empty_menu() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "SCMMENU|0|").await;
    let v = run(&server).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["actions"], serde_json::json!([]), "{v}");
}

#[tokio::test]
async fn a_real_menu_reaches_the_caller() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(
        &server,
        "%CheckOut|1\n%UndoCheckout|0\n%GetLatest|1\nSCMMENU|0|",
    )
    .await;
    let v = run(&server).await;
    assert_eq!(v["success"], true, "{v}");
    let ids: Vec<&str> = v["actions"]
        .as_array()
        .unwrap_or_else(|| panic!("no actions array: {v}"))
        .iter()
        .map(|a| a["id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(ids, ["%CheckOut", "%GetLatest"], "{v}");
}

/// The canned outputs above prove what the HANDLER does with each reply; this proves the snippet
/// it sends is the one that can produce those replies. The reply `SCMMENU|1|…` only exists if the
/// snippet reads the status of `Execute` (measured live: with no source-control login IRIS
/// answers ERROR #5889 there and the row loop then yields zero rows) and runs under Try/Catch.
#[tokio::test]
async fn the_snippet_reports_its_own_status() {
    let server = MockServer::start().await;
    generator(&server).await;
    menu_output(&server, "SCMMENU|0|").await;
    let _ = run(&server).await;
    let seen = server.received_requests().await.expect("recorded");
    let put = seen
        .iter()
        .find(|r| r.method.as_str() == "PUT")
        .expect("the snippet is sent as a scratch class PUT");
    let body = String::from_utf8_lossy(&put.body).to_string();
    for needle in ["SCMMENU|", "IsError(sc)", "GetErrorText(sc)", "catch ex"] {
        assert!(
            body.contains(needle),
            "the menu snippet does not contain {needle:?}:\n{body}"
        );
    }
}

// ── the pure classification ──────────────────────────────────────────────────────────────────

#[test]
fn the_classification_has_three_outcomes() {
    assert!(matches!(
        parse_menu_output("SCM_UNAVAILABLE"),
        MenuRead::Unavailable
    ));
    assert!(matches!(
        parse_menu_output("ERROR: <PROTECT> x"),
        MenuRead::Failed(_)
    ));
    assert!(matches!(parse_menu_output(""), MenuRead::Failed(_)));
    match parse_menu_output("%CheckOut|1\nSCMMENU|0|") {
        MenuRead::Items(items) => {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].name, "%CheckOut");
            assert!(items[0].enabled);
        }
        _ => panic!("a complete menu was not read"),
    }
    match parse_menu_output("SCMMENU|0|") {
        MenuRead::Items(items) => assert!(items.is_empty()),
        _ => panic!("an answered empty menu was refused"),
    }
    assert!(matches!(
        parse_menu_output("SCMCLASS|\nSCMNONE|"),
        MenuRead::NoSourceControl
    ));
    // The marker alone, without the probe's empty class, is not that fact.
    assert!(!matches!(
        parse_menu_output("SCMNONE|"),
        MenuRead::NoSourceControl
    ));
}

/// #551: an elicitation issued by iris_doc's put dialog cannot be redeemed here: it is refused,
/// names the tool that redeems it, and stays pending for that tool.
#[tokio::test]
async fn a_put_grant_is_not_redeemed_by_source_control() {
    let server = MockServer::start().await;
    let store = ElicitationStore::new();
    let id = store.insert(
        "Wf551.Doc.cls",
        iris_agentic_dev_core::elicitation::ElicitationAction::Put,
        Some("Class Wf551.Doc {}".to_string()),
        None,
        "USER",
    );
    let params: ScmParams = serde_json::from_value(serde_json::json!({
        "action": "execute", "elicitation_id": id, "answer": "yes"
    }))
    .unwrap();
    let v = payload(
        &handle_iris_source_control(
            &conn(&server),
            &reqwest::Client::new(),
            params,
            &store,
            &CheckoutCache::new(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(v["error_code"], "ELICITATION_WRONG_TOOL", "{v}");
    assert!(v["error"].as_str().unwrap().contains("iris_doc"), "{v}");
    assert!(
        store.lookup(&id).is_found(),
        "the grant stays for the tool that issued it"
    );
    let rs = server.received_requests().await.unwrap_or_default();
    assert!(rs.is_empty(), "nothing reached IRIS: {}", rs.len());
}

/// #551, the other redeem site: a source-control grant is not redeemed by iris_doc.
#[tokio::test]
async fn a_source_control_grant_is_not_redeemed_by_iris_doc() {
    let server = MockServer::start().await;
    let store = ElicitationStore::new();
    let id = store.insert(
        "Wf551.Doc.cls",
        iris_agentic_dev_core::elicitation::ElicitationAction::ScmExecute,
        None,
        Some("%CheckOut".to_string()),
        "USER",
    );
    let params: iris_agentic_dev_core::tools::doc::IrisDocParams =
        serde_json::from_value(serde_json::json!({
            "mode": "put", "name": "Wf551.Doc.cls", "content": "Class Wf551.Doc {}",
            "elicitation_id": id, "elicitation_answer": "yes"
        }))
        .unwrap();
    let v = payload(
        &iris_agentic_dev_core::tools::doc::handle_iris_doc(
            &conn(&server),
            &reqwest::Client::new(),
            params,
            &store,
            &CheckoutCache::new(),
        )
        .await
        .unwrap(),
    );
    assert_eq!(v["error_code"], "ELICITATION_WRONG_TOOL", "{v}");
    assert!(
        v["error"].as_str().unwrap().contains("iris_source_control"),
        "{v}"
    );
    assert!(
        store.lookup(&id).is_found(),
        "the grant stays for the tool that issued it"
    );
}

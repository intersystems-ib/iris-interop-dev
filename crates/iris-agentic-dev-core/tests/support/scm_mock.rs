//! #596: the production-class write now asks source control first, the way `iris_doc put` does.
//!
//! The probe is a generator run, so a mock that serves a class edit must also answer that run. On
//! both paths it is the FIRST generator run: the preflight asks before the configuration is saved,
//! and the late path (production resolved by IRIS) asks before the class write. So the answer is
//! mounted once, ahead of any other generator reply, and then stops matching.

use wiremock::matchers::{body_string_contains, method, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// The probe's record for a namespace with no source-control class (`kind: none`): write freely.
pub async fn no_source_control(server: &MockServer) {
    source_control_says(server, r#"{"kind":"none"}"#).await;
}

/// The probe answers with this record (the JSON after `IADSCM|`, as the snippet writes it).
pub async fn source_control_says(server: &MockServer, record: &str) {
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .and(body_string_contains("_Execute()"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "console": [],
            "result": {"content": [{"result": format!("IADSCM|{record}")}]}
        })))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(server)
        .await;
    // The generator's own scratch class: stored, compiled and deleted around each run.
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"status": {"errors": [], "summary": ""}, "result": {}}),
        ))
        .mount(server)
        .await;
}

/// The requests that are not a generator run's own (scratch class, its compile, the run query, its
/// deletion): what the class step itself sent.
pub async fn class_requests(server: &MockServer) -> Vec<Request> {
    server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| {
            let body = String::from_utf8_lossy(&r.body);
            !r.url.path().contains("IrisDevTmp")
                && !body.contains("IrisDevTmp")
                && !r.url.path().contains("/action/query")
                && r.method.as_str() != "DELETE"
        })
        .collect()
}

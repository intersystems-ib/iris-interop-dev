//! #595: `enable`, `disable` and `set_settings` edit only their own item, as `add`/`remove` do.
//!
//! They used to end with `Ens.Config.Production.SaveToClass()`, which regenerates the whole XData.
//! Measured on IRIS for Health 2026.1 (#595): one `enable` dropped the `///` doc comment and every
//! XML comment, gave every `<Item>` `Foreground`, `Comment`, `LogTraceEvents` and `Schedule`
//! attributes, and added an empty `<Description>`. The configuration itself survived, so what was
//! lost was the user's text.
//!
//! These tests pin what makes the text edit safe: everything outside the changed attribute or
//! setting stays byte for byte, an edit and its inverse is the identity, a value that needs XML
//! escaping is escaped and compared decoded, and a class the edit cannot read is an `Err`, never a
//! regeneration.

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::interop::{
    build_set_enabled_code, build_set_settings_code, complete_item_mutation,
    interop_production_item_impl, ClassEditRequest, ProductionItemParams,
};
use iris_agentic_dev_core::tools::production_xdata::{
    plan_set_enabled, plan_set_settings, ClassOutcome, XDataEdit,
};
use wiremock::matchers::{body_string_contains, method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const CLASS: &str = r#"Class Wf595.Production Extends Ens.Production
{

/// documentation of the production
XData ProductionDefinition
{
<Production Name="Wf595.Production" TestingEnabled="true" LogGeneralTraceEvents="false">
  <Description>scratch for 595</Description>
  <ActorPoolSize>2</ActorPoolSize>
  <!-- first comment: the file service -->
  <Item Name="Wf595.FileIn" Category="Wf595" ClassName="EnsLib.File.PassthroughService" PoolSize="1" Enabled="false">
    <!-- where the files come from -->
    <Setting Target="Adapter" Name="FilePath">/tmp/in/</Setting>
    <Setting Target="Host" Name="TargetConfigNames">Wf595.FileOut</Setting>
  </Item>
  <!-- <Item Name="Wf595.FileOut" ClassName="Not.Real" Enabled="true"> a commented-out twin -->
  <Item Name="Wf595.FileOut" Category="" ClassName="EnsLib.File.PassthroughOperation" PoolSize="1" Enabled="true" />
  <Item Name="A&amp;B" ClassName="EnsLib.File.PassthroughOperation">
    <Setting Target="Adapter" Name="FilePath">/tmp/a&amp;b/</Setting>
  </Item>
</Production>
}

}
"#;

fn edited(e: Result<XDataEdit, String>) -> String {
    match e {
        Ok(XDataEdit::Edited(t)) => t,
        other => panic!("expected an edit, got {other:?}"),
    }
}

/// The lines of `after` that are not in `before`, and the reverse: what an edit changed.
fn changed_lines(before: &str, after: &str) -> (Vec<String>, Vec<String>) {
    let b: Vec<&str> = before.lines().collect();
    let a: Vec<&str> = after.lines().collect();
    let gone = b
        .iter()
        .filter(|l| !a.contains(l))
        .map(|l| l.to_string())
        .collect();
    let new = a
        .iter()
        .filter(|l| !b.contains(l))
        .map(|l| l.to_string())
        .collect();
    (gone, new)
}

fn s(t: &str, n: &str, v: &str) -> (String, String, String) {
    (t.into(), n.into(), v.into())
}

#[test]
fn enabling_changes_only_that_attribute() {
    let out = edited(plan_set_enabled(CLASS, "Wf595.FileIn", true));
    assert_eq!(
        out,
        CLASS.replacen(
            r#"PoolSize="1" Enabled="false">"#,
            r#"PoolSize="1" Enabled="true">"#,
            1
        )
    );
    // The commented-out twin of FileOut is a comment, not an item.
    let out = edited(plan_set_enabled(CLASS, "Wf595.FileOut", false));
    let (gone, new) = changed_lines(CLASS, &out);
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert!(new[0].contains(r#"Enabled="false" />"#), "{new:?}");
    assert!(out.contains("a commented-out twin"), "{out}");
}

#[test]
fn enable_then_disable_is_the_identity() {
    let on = edited(plan_set_enabled(CLASS, "Wf595.FileIn", true));
    let off = edited(plan_set_enabled(&on, "Wf595.FileIn", false));
    assert_eq!(off, CLASS);
}

#[test]
fn an_item_already_in_that_state_changes_nothing() {
    assert!(matches!(
        plan_set_enabled(CLASS, "Wf595.FileIn", false),
        Ok(XDataEdit::NoChange(_))
    ));
}

#[test]
fn an_item_with_no_enabled_attribute_gets_one_written_out() {
    for want in [true, false] {
        let out = edited(plan_set_enabled(CLASS, "A&B", want));
        let (gone, new) = changed_lines(CLASS, &out);
        assert_eq!(gone.len(), 1, "{gone:?}");
        assert_eq!(
            new,
            [format!(
                r#"  <Item Name="A&amp;B" ClassName="EnsLib.File.PassthroughOperation" Enabled="{want}">"#
            )]
        );
    }
}

#[test]
fn an_existing_setting_gets_its_value_replaced_in_place() {
    let out = edited(plan_set_settings(
        CLASS,
        "Wf595.FileIn",
        &[s("Adapter", "FilePath", "/data/in/")],
    ));
    assert_eq!(
        out,
        CLASS.replacen(
            r#"<Setting Target="Adapter" Name="FilePath">/tmp/in/</Setting>"#,
            r#"<Setting Target="Adapter" Name="FilePath">/data/in/</Setting>"#,
            1
        )
    );
}

#[test]
fn a_new_setting_is_the_items_last_child_in_the_neighbours_layout() {
    let out = edited(plan_set_settings(
        CLASS,
        "Wf595.FileIn",
        &[s("Adapter", "FileSpec", "*.hl7")],
    ));
    let (gone, new) = changed_lines(CLASS, &out);
    assert!(gone.is_empty(), "{gone:?}");
    assert_eq!(
        new,
        [r#"    <Setting Target="Adapter" Name="FileSpec">*.hl7</Setting>"#]
    );
    let at = out.find("FileSpec").unwrap();
    let close = out[at..].find("</Item>").unwrap();
    assert!(
        !out[at..at + close].contains("<Setting"),
        "it is the last child"
    );
}

#[test]
fn a_self_closing_item_opens_to_take_its_first_setting() {
    let out = edited(plan_set_settings(
        CLASS,
        "Wf595.FileOut",
        &[s("Adapter", "FilePath", "/tmp/out/")],
    ));
    assert!(
        out.contains(
            "Enabled=\"true\">\n    <Setting Target=\"Adapter\" Name=\"FilePath\">/tmp/out/</Setting>\n  </Item>\n  <Item Name=\"A&amp;B\""
        ),
        "{out}"
    );
    let (gone, _) = changed_lines(CLASS, &out);
    assert_eq!(
        gone.len(),
        1,
        "only the self-closing line changed: {gone:?}"
    );
}

#[test]
fn a_value_is_escaped_on_the_way_in_and_compared_decoded() {
    // The stored value decodes to "/tmp/a&b/": writing exactly that is no change.
    assert!(matches!(
        plan_set_settings(CLASS, "A&B", &[s("Adapter", "FilePath", "/tmp/a&b/")]),
        Ok(XDataEdit::NoChange(_))
    ));
    let out = edited(plan_set_settings(
        CLASS,
        "A&B",
        &[s("Adapter", "FilePath", "/tmp/<x>&y/")],
    ));
    assert!(out.contains("/tmp/&lt;x&gt;&amp;y/</Setting>"), "{out}");
}

#[test]
fn the_same_name_under_another_target_is_another_setting() {
    let out = edited(plan_set_settings(
        CLASS,
        "Wf595.FileIn",
        &[s("Host", "FilePath", "/host/")],
    ));
    assert!(out.contains(r#"<Setting Target="Adapter" Name="FilePath">/tmp/in/</Setting>"#));
    assert!(out.contains(r#"<Setting Target="Host" Name="FilePath">/host/</Setting>"#));
}

#[test]
fn several_settings_in_one_edit_touch_only_their_lines() {
    let out = edited(plan_set_settings(
        CLASS,
        "Wf595.FileIn",
        &[
            s("Adapter", "FilePath", "/data/in/"),
            s("Adapter", "FileSpec", "*.hl7"),
            s("Host", "TargetConfigNames", "Wf595.FileOut"),
        ],
    ));
    let (gone, new) = changed_lines(CLASS, &out);
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert_eq!(new.len(), 2, "{new:?}");
    assert!(out.contains("<!-- where the files come from -->"));
}

#[test]
fn an_item_the_xdata_does_not_hold_is_a_conflict_not_an_addition() {
    for r in [
        plan_set_enabled(CLASS, "Wf595.Nope", true),
        plan_set_settings(CLASS, "Wf595.Nope", &[s("Host", "X", "1")]),
    ] {
        assert!(matches!(r, Ok(XDataEdit::Conflict(_))), "{r:?}");
    }
}

#[test]
fn two_settings_of_one_name_are_refused_not_guessed() {
    let twice = CLASS.replacen(
        "    <Setting Target=\"Host\" Name=\"TargetConfigNames\">",
        "    <Setting Target=\"Adapter\" Name=\"FilePath\">/again/</Setting>\n    <Setting Target=\"Host\" Name=\"TargetConfigNames\">",
        1,
    );
    assert!(matches!(
        plan_set_settings(&twice, "Wf595.FileIn", &[s("Adapter", "FilePath", "/x/")]),
        Ok(XDataEdit::Conflict(_))
    ));
}

#[test]
fn a_class_that_is_not_a_production_definition_is_refused() {
    let broken = CLASS.replace("</Production>", "");
    assert!(plan_set_enabled(&broken, "Wf595.FileIn", true).is_err());
    assert!(plan_set_settings(&broken, "Wf595.FileIn", &[s("Host", "X", "1")]).is_err());
}

/// The builders no longer regenerate the class: the class step is the text edit above, run by the
/// handler after the configuration is saved.
#[test]
fn enable_disable_and_set_settings_no_longer_regenerate_the_class() {
    let mut one = std::collections::HashMap::new();
    one.insert("Adapter.FilePath".to_string(), "/x/".to_string());
    for code in [
        build_set_enabled_code("Wf595.Production", "Wf595.FileIn", true),
        build_set_enabled_code("Wf595.Production", "Wf595.FileIn", false),
        build_set_settings_code("Wf595.Production", "Wf595.FileIn", &one),
    ] {
        assert!(!code.contains("SaveToClass"), "{code}");
        assert!(
            code.contains("tProd.%Save()"),
            "control: the builder still saves the configuration: {code}"
        );
        assert!(
            code.contains("PRODUCTION_RUNNING:1"),
            "it reports whether the production runs, for the live update after the class edit: {code}"
        );
    }
}

// ── the wiring: what `enable`/`disable`/`set_settings` do after the configuration is saved ────

const STORED: &str = r#"{"status":{"errors":[],"summary":""},"console":[],"result":{"name":"Wf595.Production.cls","db":"USER","status":"","content":[]}}"#;
const COMPILED: &str = r#"{"status":{"errors":[],"summary":""},"console":["Compilation finished successfully in 0.1s."],"result":{"content":[]}}"#;

async fn class_server() -> MockServer {
    let server = MockServer::start().await;
    crate::scm_mock::no_source_control(&server).await;
    let lines: Vec<&str> = CLASS.lines().collect();
    for (verb, pat, status, body) in [
        (
            "GET",
            r".*/doc/Wf595\.Production\.cls",
            200,
            serde_json::json!({"result": {"content": lines}}).to_string(),
        ),
        ("PUT", r".*/doc/.*", 201, STORED.to_string()),
        ("POST", r".*/action/compile.*", 200, COMPILED.to_string()),
    ] {
        Mock::given(method(verb))
            .and(path_regex(pat))
            .respond_with(
                ResponseTemplate::new(status)
                    .set_body_string(body)
                    .insert_header("content-type", "application/json"),
            )
            .mount(&server)
            .await;
    }
    server
}

/// The class text the PUT carried.
async fn written(server: &MockServer) -> (Vec<String>, String) {
    let rs = crate::scm_mock::class_requests(server).await;
    let verbs = rs.iter().map(|r| r.method.to_string()).collect();
    let put = rs
        .iter()
        .find(|r| r.method.as_str() == "PUT")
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
        .unwrap_or_default();
    (verbs, put)
}

async fn mutate(server: &MockServer, request: &ClassEditRequest<'_>) -> ClassOutcome {
    let iris = IrisConnection::new(
        server.uri(),
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    complete_item_mutation(
        &iris,
        &reqwest::Client::new(),
        "USER",
        "Wf595.Production",
        false,
        None,
        request,
    )
    .await
    .map_err(|_| "no live update was due")
    .unwrap()
}

#[tokio::test]
async fn an_enable_after_the_save_writes_only_that_attribute() {
    let server = class_server().await;
    let out = mutate(&server, &ClassEditRequest::SetEnabled("Wf595.FileIn", true)).await;
    assert_eq!(out, ClassOutcome::Saved);
    let (verbs, put) = written(&server).await;
    assert_eq!(verbs, ["GET", "PUT", "POST"], "{verbs:?}");
    let (gone, new) = changed_lines(CLASS, &put);
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert!(new[0].contains(r#"Enabled="true">"#), "{new:?}");
}

#[tokio::test]
async fn a_set_settings_after_the_save_writes_only_those_settings() {
    let server = class_server().await;
    let settings = [s("Adapter", "FilePath", "/data/in/")];
    let out = mutate(
        &server,
        &ClassEditRequest::SetSettings("Wf595.FileIn", &settings),
    )
    .await;
    assert_eq!(out, ClassOutcome::Saved);
    let (verbs, put) = written(&server).await;
    assert_eq!(verbs, ["GET", "PUT", "POST"], "{verbs:?}");
    let (gone, new) = changed_lines(CLASS, &put);
    assert_eq!((gone.len(), new.len()), (1, 1), "{gone:?} {new:?}");
    assert!(new[0].contains("/data/in/"), "{new:?}");
}

/// Nothing to change is nothing written: a GET, and no PUT or compile.
#[tokio::test]
async fn an_item_already_in_that_state_writes_nothing() {
    let server = class_server().await;
    let out = mutate(
        &server,
        &ClassEditRequest::SetEnabled("Wf595.FileIn", false),
    )
    .await;
    assert!(matches!(out, ClassOutcome::AlreadyInStep(_)), "{out:?}");
    let (verbs, _) = written(&server).await;
    assert_eq!(verbs, ["GET"], "{verbs:?}");
}

/// `set_settings` on a RUNNING production, through the handler: the generator runs the item
/// change, and the live update is a second run only when `apply` is true. `apply=false` exists so
/// several calls can be batched and applied once; an update it did not ask for would apply a
/// half-made batch to the running production.
async fn generator_runs_for(apply: bool) -> (serde_json::Value, usize) {
    let server = class_server().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"status": {"errors": [], "summary": ""}, "result": {}}),
        ))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r"/action/query"))
        .and(body_string_contains("_Execute()"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "console": [],
            "result": {"content": [{"result": "OK:Wf595.Production\nPRODUCTION_RUNNING:1"}]}
        })))
        .mount(&server)
        .await;
    let iris = IrisConnection::new(
        server.uri(),
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    let mut settings = std::collections::HashMap::new();
    settings.insert("Adapter.FilePath".to_string(), "/data/in/".to_string());
    let r = interop_production_item_impl(
        Some(&iris),
        ProductionItemParams {
            action: "set_settings".into(),
            item: "Wf595.FileIn".into(),
            items: Vec::new(),
            namespace: "USER".into(),
            settings,
            apply,
            class_name: None,
            enabled: None,
            production: Some("Wf595.Production".into()),
            pool_size: None,
            category: None,
        },
    )
    .await
    .expect("answers");
    let text = r.content[0].as_text().unwrap().text.clone();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let runs = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|q| String::from_utf8_lossy(&q.body).contains("_Execute()"))
        .count();
    (v, runs)
}

#[tokio::test]
async fn apply_false_leaves_the_running_production_alone() {
    let (v, runs) = generator_runs_for(false).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["applied"], false, "{v}");
    // The source-control probe (#596), then the item change; no update.
    assert_eq!(runs, 2, "only the probe and the item change ran: {v}");
    assert_eq!(v["class_edit"], "element_only", "{v}");
}

/// The control: the same call with `apply` updates the running production, a second run.
#[tokio::test]
async fn apply_true_updates_the_running_production() {
    let (v, runs) = generator_runs_for(true).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["applied"], true, "{v}");
    assert_eq!(
        runs, 3,
        "the probe, the item change, then the live update: {v}"
    );
}

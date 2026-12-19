//! #578: `iris_production_item` add/remove regenerated the whole production class.
//!
//! Since #408 both actions saved the class with `Ens.Config.Production.SaveToClass()`. Measured on
//! IRIS for Health 2026.1 against a scratch production (four items, three XML comments, a `///`
//! doc comment on the XData): after one add and one remove the class had lost every comment and the
//! doc comment, and every `<Item>` had gained
//! `Foreground="false" Comment="" LogTraceEvents="false" Schedule=""`. Writing the original text
//! back and compiling it left the class byte-identical, so the loss is the regeneration, not the
//! compile.
//!
//! The fix edits the one `<Item>` element as text. These tests pin what makes that safe:
//!
//! * everything outside the element is untouched, byte for byte (comments included);
//! * add then remove is the identity;
//! * a name that needs XML escaping is escaped on the way in and matched on the way out;
//! * a class the edit cannot read as a production definition is an `Err`, never an unchanged text
//!   that would read as "saved" and never a regenerated one;
//! * the write is classified from `result.status` (a refused PUT answers 2xx, #566), and a compile
//!   that fails is reported as such rather than as a saved class.

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::interop::{
    build_add_item_code, build_apply_update_code, build_remove_item_code, complete_item_mutation,
    read_running_marker, ClassEditRequest,
};
use iris_agentic_dev_core::tools::production_xdata::{
    apply_plan, plan_add, plan_remove, read_class_text, store_class_text, ClassEditError,
    ClassOutcome, NewItem, XDataEdit,
};
use std::collections::HashMap;
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NS: &str = "USER";

/// The shape the Portal and `iris_doc get` produce, with everything #578 reported lost: a `///` doc
/// comment, XML comments between items, a self-closing item, a multi-line item with a setting, an
/// item whose name needs escaping, and a COMMENTED-OUT item whose name must not be matched.
const CLASS: &str = r#"Class Wf578.Production Extends Ens.Production
{

/// documentation of the production
XData ProductionDefinition
{
<Production Name="Wf578.Production" TestingEnabled="true" LogGeneralTraceEvents="false">
  <Description>scratch for 578</Description>
  <ActorPoolSize>2</ActorPoolSize>
  <!-- first comment: the alert router -->
  <Item Name="Ens.Alert" Category="Wf578" ClassName="EnsLib.MsgRouter.RoutingEngine" PoolSize="1" Enabled="true">
  </Item>
  <!-- second comment: the file service -->
  <Item Name="Wf578.FileIn" Category="Wf578" ClassName="EnsLib.File.PassthroughService" PoolSize="1" Enabled="false">
    <Setting Target="Adapter" Name="FilePath">/tmp/in/</Setting>
  </Item>
  <!-- <Item Name="Ghost" ClassName="Not.Real"> was removed on purpose -->
  <Item Name="Wf578.FileOut" Category="" ClassName="EnsLib.File.PassthroughOperation" PoolSize="1" Enabled="false" />
  <Item Name="A&amp;B" Category="" ClassName="EnsLib.File.PassthroughOperation" PoolSize="1" Enabled="false">
    <Setting Target="Adapter" Name="FilePath">/tmp/out/</Setting>
  </Item>
</Production>
}

}
"#;

fn probe() -> NewItem {
    NewItem {
        name: "Wf578.Probe".into(),
        class_name: "EnsLib.File.PassthroughOperation".into(),
        enabled: true,
        pool_size: None,
        category: Some("Wf578".into()),
        settings: vec![("Adapter".into(), "FilePath".into(), "/tmp/p<q>&r/".into())],
    }
}

fn edited(e: Result<XDataEdit, String>) -> String {
    match e {
        Ok(XDataEdit::Edited(t)) => t,
        other => panic!("expected an edit, got {other:?}"),
    }
}

fn names_of(text: &str) -> Vec<&str> {
    text.lines().collect()
}

// ── the edit itself ──────────────────────────────────────────────────────────────────────────

/// The property the issue asks for: adding one item changes only that item's element. Every line
/// that was there is still there, in order, and the only new lines are the element's.
#[test]
fn adding_an_item_changes_only_that_items_lines() {
    let new = edited(plan_add(CLASS, &probe()));
    let old: Vec<&str> = names_of(CLASS);
    let new_lines: Vec<&str> = names_of(&new);
    let added = new_lines.len() - old.len();
    assert_eq!(
        added, 3,
        "one <Item> with one <Setting> is three lines:\n{new}"
    );
    // Every original line survives, in order: remove the added block and compare to the original.
    let at = new_lines
        .iter()
        .position(|l| l.contains("Wf578.Probe"))
        .expect("the new element is in the text");
    let mut rest = new_lines.clone();
    rest.drain(at..at + added);
    assert_eq!(rest, old, "a line outside the new element changed");
    assert_eq!(new.matches("<!--").count(), CLASS.matches("<!--").count());
    assert!(new.contains("/// documentation of the production"));
    assert!(
        !new.contains("Foreground=") && !new.contains("LogTraceEvents="),
        "default attributes must not be written out:\n{new}"
    );
}

#[test]
fn the_new_element_sits_inside_production_in_the_neighbours_layout() {
    let new = edited(plan_add(CLASS, &probe()));
    let l: Vec<&str> = names_of(&new);
    let i = l.iter().position(|x| x.contains("Wf578.Probe")).unwrap();
    assert!(
        l[i].starts_with("  <Item "),
        "indent of its siblings: {:?}",
        l[i]
    );
    assert_eq!(l[i + 2], "  </Item>");
    assert_eq!(l[i + 3], "</Production>");
    assert_eq!(
        l[i],
        r#"  <Item Name="Wf578.Probe" Category="Wf578" ClassName="EnsLib.File.PassthroughOperation" Enabled="true">"#
    );
    assert_eq!(
        l[i + 1],
        r#"    <Setting Target="Adapter" Name="FilePath">/tmp/p&lt;q&gt;&amp;r/</Setting>"#
    );
}

/// Removing an item removes exactly its lines, and the comment above it stays.
#[test]
fn removing_an_item_removes_only_its_lines() {
    let new = edited(plan_remove(CLASS, "Wf578.FileIn"));
    let old: Vec<&str> = names_of(CLASS);
    let new_lines: Vec<&str> = names_of(&new);
    assert_eq!(
        old.len() - new_lines.len(),
        3,
        "the item is three lines:\n{new}"
    );
    assert!(!new.contains("Wf578.FileIn"));
    assert!(!new.contains("/tmp/in/"), "its setting went with it");
    assert_eq!(
        new.matches("<!--").count(),
        CLASS.matches("<!--").count(),
        "no comment is dropped"
    );
    assert!(new.contains("second comment: the file service"));
    for line in &new_lines {
        assert!(old.contains(line), "a line was invented: {line:?}");
    }
}

#[test]
fn a_self_closing_item_is_one_line() {
    let new = edited(plan_remove(CLASS, "Wf578.FileOut"));
    assert_eq!(names_of(CLASS).len() - names_of(&new).len(), 1);
    assert!(!new.contains("Wf578.FileOut"));
}

#[test]
fn add_then_remove_is_the_identity() {
    let added = edited(plan_add(CLASS, &probe()));
    let back = edited(plan_remove(&added, "Wf578.Probe"));
    assert_eq!(back, CLASS, "the round trip left a trace");
}

// ── names that need escaping ─────────────────────────────────────────────────────────────────

#[test]
fn a_name_that_needs_escaping_is_escaped_in_and_matched_out() {
    let mut it = probe();
    it.name = "Q&<\"x\">".into();
    it.settings.clear();
    let added = edited(plan_add(CLASS, &it));
    assert!(
        added.contains(r#"Name="Q&amp;&lt;&quot;x&quot;&gt;""#),
        "the name was not escaped:\n{added}"
    );
    let back = edited(plan_remove(&added, "Q&<\"x\">"));
    assert_eq!(back, CLASS);
}

/// The existing `A&amp;B` element is found by its DECODED name.
#[test]
fn an_escaped_name_already_in_the_text_is_matched_decoded() {
    let new = edited(plan_remove(CLASS, "A&B"));
    assert!(!new.contains("A&amp;B"));
    assert_eq!(names_of(CLASS).len() - names_of(&new).len(), 3);
    // and adding it again is a conflict, not a duplicate element
    match plan_add(
        CLASS,
        &NewItem {
            name: "A&B".into(),
            ..probe()
        },
    ) {
        Ok(XDataEdit::Conflict(why)) => assert!(why.contains("A&B"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_control_character_cannot_be_written_into_xml() {
    let mut it = probe();
    it.name = "bad\u{1}name".into();
    assert!(plan_add(CLASS, &it).is_err());
    let mut it = probe();
    it.settings = vec![("Host".into(), "X".into(), "v\u{2}".into())];
    assert!(plan_add(CLASS, &it).is_err());
}

/// XML 1.0 forbids more than the C0 controls: U+FFFE and U+FFFF are not `Char`s either. Measured
/// live on 45080: an item named `Bad\u{FFFE}Name` was PUT, the compile failed with "SAX XML Parser
/// Error: invalid character 0xFFFE", the class was left stored but uncompilable, and every later
/// call on the production answered "Cannot open production". The refusal has to come BEFORE the
/// write, in the pure edit, so the preflight can say nothing was changed.
#[test]
fn a_non_character_cannot_be_written_into_xml() {
    for bad in ['\u{FFFE}', '\u{FFFF}'] {
        let mut it = probe();
        it.name = format!("bad{bad}name");
        assert!(
            plan_add(CLASS, &it).is_err(),
            "name with U+{:04X}",
            bad as u32
        );
        let mut it = probe();
        it.category = Some(format!("c{bad}"));
        assert!(
            plan_add(CLASS, &it).is_err(),
            "category with U+{:04X}",
            bad as u32
        );
        let mut it = probe();
        it.settings = vec![("Host".into(), "X".into(), format!("v{bad}"))];
        assert!(
            plan_add(CLASS, &it).is_err(),
            "value with U+{:04X}",
            bad as u32
        );
    }
    // Positive control: a non-ASCII name that IS a Char is still written, so the refusal above is
    // the non-character and not "anything outside ASCII".
    let mut it = probe();
    it.name = "é日本\u{FFFD}\u{10000}".into();
    assert!(plan_add(CLASS, &it).is_ok());
}

// ── an item that exists, and one that does not ───────────────────────────────────────────────

#[test]
fn adding_an_item_that_is_already_there_is_a_conflict_not_a_second_element() {
    match plan_add(
        CLASS,
        &NewItem {
            name: "Ens.Alert".into(),
            ..probe()
        },
    ) {
        Ok(XDataEdit::Conflict(why)) => assert!(why.contains("Ens.Alert"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn removing_an_item_that_is_not_there_changes_nothing() {
    match plan_remove(CLASS, "Nope") {
        Ok(XDataEdit::NoChange(why)) => assert!(why.contains("Nope"), "{why}"),
        other => panic!("{other:?}"),
    }
}

/// `Ghost` appears in the text, inside a comment. It is a comment, not an item.
#[test]
fn an_item_inside_a_comment_is_not_an_item() {
    match plan_remove(CLASS, "Ghost") {
        Ok(XDataEdit::NoChange(_)) => {}
        other => panic!("a commented-out item was matched: {other:?}"),
    }
    let added = edited(plan_add(
        CLASS,
        &NewItem {
            name: "Ghost".into(),
            settings: vec![],
            ..probe()
        },
    ));
    assert!(added.contains(r#"<Item Name="Ghost" Category="Wf578""#));
}

#[test]
fn two_elements_of_one_name_are_refused_not_guessed() {
    let dup = CLASS.replace(
        "</Production>",
        "  <Item Name=\"Ens.Alert\" ClassName=\"X.Y\" />\n</Production>",
    );
    match plan_remove(&dup, "Ens.Alert") {
        Ok(XDataEdit::Conflict(why)) => assert!(why.contains('2'), "{why}"),
        other => panic!("{other:?}"),
    }
}

// ── a class that is not where we expect ──────────────────────────────────────────────────────

/// Every one of these must be an `Err`. The two wrong answers are `Ok(Edited(unchanged))`, which
/// reads as "the class was saved", and a regeneration; neither is representable in the result.
#[test]
fn a_class_that_is_not_a_production_definition_is_refused() {
    let no_xdata = "Class A.B Extends Ens.Production\n{\n\nParameter X = 1;\n\n}\n";
    let two = CLASS.replace(
        "\n}\n\n}\n",
        "\n}\n\nXData ProductionDefinition\n{\n<Production/>\n}\n\n}\n",
    );
    let no_brace = CLASS.replace(
        "XData ProductionDefinition\n{\n",
        "XData ProductionDefinition\n",
    );
    let unclosed = CLASS.replace("</Production>\n}", "}");
    let wrong_root = CLASS
        .replace("<Production ", "<Prod ")
        .replace("</Production>", "</Prod>");
    let mismatched = CLASS.replace("</Item>\n  <!-- second", "</Itm>\n  <!-- second");
    // nothing after the opener closes it, so everything below it, `</Production>` included, would
    // be "inside the comment" and an edit anchored on that text would be anchored on nothing
    let open_comment = CLASS.replace("</Production>", "<!-- never closed\n</Production>");
    let inline_close = CLASS.replace("  </Item>\n</Production>", "  </Item></Production>");
    let cases: Vec<(&str, String)> = vec![
        ("no XData block", no_xdata.to_string()),
        ("two XData blocks", two),
        ("no opening brace", no_brace),
        ("no closing </Production>", unclosed),
        ("wrong root element", wrong_root),
        ("mismatched close tag", mismatched),
        ("an unclosed comment", open_comment),
        ("empty text", String::new()),
        ("inline </Production> on add", inline_close),
    ];
    let mut refused = 0;
    for (label, text) in &cases {
        let add = plan_add(text, &probe());
        let rm = plan_remove(text, "Wf578.FileIn");
        // `inline_close` only affects add (it needs a line to insert before)
        if *label != "inline </Production> on add" {
            assert!(rm.is_err(), "{label}: remove answered {rm:?}");
        }
        assert!(add.is_err(), "{label}: add answered {add:?}");
        refused += 1;
    }
    assert_eq!(refused, cases.len(), "every case must have run");
}

/// Positive control for the sweep above: the same functions DO answer on the untouched text, so the
/// `Err`s above are about the damage and not about the helpers refusing everything.
#[test]
fn the_untouched_class_is_accepted_by_both() {
    assert!(matches!(
        plan_add(CLASS, &probe()),
        Ok(XDataEdit::Edited(_))
    ));
    assert!(matches!(
        plan_remove(CLASS, "Wf578.FileIn"),
        Ok(XDataEdit::Edited(_))
    ));
}

/// A `///` comment that names the block is not the block.
#[test]
fn a_doc_comment_mentioning_the_block_is_not_the_block() {
    let t = CLASS.replace(
        "/// documentation of the production",
        "/// see XData ProductionDefinition below\n/// XData ProductionDefinition",
    );
    assert!(matches!(plan_add(&t, &probe()), Ok(XDataEdit::Edited(_))));
}

#[test]
fn an_empty_production_takes_its_first_item_one_level_in() {
    let t = "Class A.P Extends Ens.Production\n{\n\nXData ProductionDefinition\n{\n<Production Name=\"A.P\">\n</Production>\n}\n\n}\n";
    let new = edited(plan_add(
        t,
        &NewItem {
            settings: vec![],
            ..probe()
        },
    ));
    assert!(
        new.contains("\n  <Item Name=\"Wf578.Probe\""),
        "indent one level inside <Production>:\n{new}"
    );
}

// ── the builders no longer regenerate ────────────────────────────────────────────────────────

#[test]
fn add_and_remove_no_longer_regenerate_the_class() {
    let add = build_add_item_code("P", "I", "C", true, None, None, &HashMap::new());
    let remove = build_remove_item_code("P", "I");
    for (what, code) in [("add", &add), ("remove", &remove)] {
        assert!(
            !code.contains("SaveToClass"),
            "{what} still regenerates the class:\n{code}"
        );
        assert!(
            !code.contains("UpdateProduction"),
            "{what} must leave the live update until the class has been edited:\n{code}"
        );
        assert!(
            code.contains("tProd.%Save()"),
            "{what} must still save the configuration"
        );
    }
}

#[test]
fn the_running_marker_says_whether_the_update_is_due() {
    assert_eq!(
        read_running_marker("OK:P\nPRODUCTION_RUNNING:1"),
        ("OK:P", true)
    );
    assert_eq!(read_running_marker("OK:P"), ("OK:P", false));
    assert_eq!(read_running_marker("OK:P\n"), ("OK:P", false));
    // an error answer carries no marker and must not be read as running
    assert_eq!(
        read_running_marker("ERROR:ITEM_EXISTS:x"),
        ("ERROR:ITEM_EXISTS:x", false)
    );
}

#[test]
fn the_live_update_is_its_own_guarded_step() {
    let code = build_apply_update_code("P");
    assert!(code.contains("UpdateProduction("));
    assert!(
        code.contains("If tRun=tProdName"),
        "must re-check it is still running:\n{code}"
    );
    assert!(code.contains("UPDATE_FAILED"));
}

// ── the write: classified from result.status, compile reported ───────────────────────────────

fn iris(server: &MockServer) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

const STORED: &str = r#"{"status":{"errors":[],"summary":""},"console":[],"result":{"name":"P.cls","db":"USER","status":"","content":[]}}"#;
const REFUSED: &str = r#"{"status":{"errors":[],"summary":""},"console":[],"result":{"name":"P.cls","db":"","status":"ERROR #16021: Illegal Header Line: x","content":""}}"#;
const COMPILED: &str = r#"{"status":{"errors":[],"summary":""},"console":["Compilation finished successfully in 0.1s."],"result":{"content":[]}}"#;
const COMPILE_FAILED: &str = r#"{"status":{"errors":[],"summary":""},"console":["ERROR #5559: Unexpected token","Detected 1 errors during compilation"],"result":{"content":[]}}"#;

async fn mount(server: &MockServer, verb: &str, pat: &str, status: u16, body: &str) {
    Mock::given(method(verb))
        .and(path_regex(pat))
        .respond_with(
            ResponseTemplate::new(status)
                .set_body_string(body)
                .insert_header("content-type", "application/json"),
        )
        .mount(server)
        .await;
}

/// A refused PUT answers 2xx with an EMPTY status.errors (#566). Reading the HTTP code would call
/// this stored and compile a class that never changed.
#[tokio::test]
async fn a_refused_write_is_not_a_saved_class() {
    let server = MockServer::start().await;
    mount(&server, "PUT", r".*/doc/.*", 200, REFUSED).await;
    mount(&server, "POST", r".*/action/compile.*", 200, COMPILED).await;
    let r = store_class_text(&iris(&server), &reqwest::Client::new(), "P", NS, CLASS).await;
    let why = r.expect_err("a refused document must not be reported as saved");
    assert!(
        why.contains("#16021"),
        "carry the server's own reason: {why}"
    );
    // and the compile must not have run against a class that was not stored
    let seen = server.received_requests().await.unwrap();
    assert!(
        seen.iter()
            .all(|q| !q.url.path().contains("/action/compile")),
        "a compile ran after a refused write"
    );
}

#[tokio::test]
async fn a_class_that_stores_but_does_not_compile_is_not_a_saved_class() {
    let server = MockServer::start().await;
    mount(&server, "PUT", r".*/doc/.*", 200, STORED).await;
    mount(&server, "POST", r".*/action/compile.*", 200, COMPILE_FAILED).await;
    let r = store_class_text(&iris(&server), &reqwest::Client::new(), "P", NS, CLASS).await;
    let why = r.expect_err("a compile failure is not a saved class");
    assert!(why.contains("stored") && why.contains("5559"), "{why}");
}

#[tokio::test]
async fn a_stored_and_compiled_class_is_saved_and_the_text_sent_is_the_edit() {
    let server = MockServer::start().await;
    mount(&server, "PUT", r".*/doc/.*", 201, STORED).await;
    mount(&server, "POST", r".*/action/compile.*", 200, COMPILED).await;
    let plan = plan_add(CLASS, &probe()).unwrap();
    let out = apply_plan(
        &iris(&server),
        &reqwest::Client::new(),
        "P",
        NS,
        plan.clone(),
        CLASS,
    )
    .await;
    assert_eq!(out, ClassOutcome::Saved);
    let seen = server.received_requests().await.unwrap();
    let put = seen
        .iter()
        .find(|q| q.method.as_str() == "PUT")
        .expect("a PUT");
    let body: serde_json::Value = serde_json::from_slice(&put.body).unwrap();
    let lines: Vec<&str> = body["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let XDataEdit::Edited(text) = plan else {
        unreachable!()
    };
    assert_eq!(lines, text.lines().collect::<Vec<_>>());
    assert_eq!(out.error(), None);
}

/// Nothing to write is not a failure to write, and it must not touch the server.
#[tokio::test]
async fn nothing_to_change_writes_nothing_and_is_in_step() {
    let server = MockServer::start().await;
    let out = apply_plan(
        &iris(&server),
        &reqwest::Client::new(),
        "P",
        NS,
        plan_remove(CLASS, "Nope").unwrap(),
        CLASS,
    )
    .await;
    assert!(matches!(out, ClassOutcome::AlreadyInStep(_)), "{out:?}");
    assert_eq!(out.error(), None);
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// A conflict leaves the class alone AND says so: `class_saved` must read false.
#[tokio::test]
async fn a_conflict_is_reported_as_not_saved_and_writes_nothing() {
    let server = MockServer::start().await;
    let out = apply_plan(
        &iris(&server),
        &reqwest::Client::new(),
        "P",
        NS,
        plan_add(
            CLASS,
            &NewItem {
                name: "Ens.Alert".into(),
                ..probe()
            },
        )
        .unwrap(),
        CLASS,
    )
    .await;
    assert!(out.error().is_some(), "{out:?}");
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn reading_the_class_distinguishes_missing_from_unreadable() {
    let server = MockServer::start().await;
    mount(&server, "GET", r".*/doc/Gone\.cls", 404, "").await;
    mount(&server, "GET", r".*/doc/Sick\.cls", 500, "").await;
    mount(
        &server,
        "GET",
        r".*/doc/Blank\.cls",
        200,
        r#"{"result":{"content":[]}}"#,
    )
    .await;
    let c = reqwest::Client::new();
    let i = iris(&server);
    assert!(matches!(
        read_class_text(&i, &c, "Gone", NS).await,
        Err(ClassEditError::ClassMissing(_))
    ));
    assert!(matches!(
        read_class_text(&i, &c, "Sick", NS).await,
        Err(ClassEditError::Unusable(_))
    ));
    // an empty class is not "a production with no items"
    assert!(matches!(
        read_class_text(&i, &c, "Blank", NS).await,
        Err(ClassEditError::Unusable(_))
    ));
}

#[tokio::test]
async fn a_readable_class_comes_back_whole() {
    let server = MockServer::start().await;
    let lines: Vec<&str> = CLASS.lines().collect();
    mount(
        &server,
        "GET",
        r".*/doc/P\.cls",
        200,
        &serde_json::json!({"result": {"content": lines}}).to_string(),
    )
    .await;
    let got = read_class_text(&iris(&server), &reqwest::Client::new(), "P", NS)
        .await
        .expect("readable");
    assert_eq!(got.lines().collect::<Vec<_>>(), lines);
}

// ── the wiring: what the action does after the configuration is saved ───────────────────────

fn class_json() -> String {
    let lines: Vec<&str> = CLASS.lines().collect();
    serde_json::json!({"result": {"content": lines}}).to_string()
}

/// Not running: the class is edited (one GET, one PUT, one compile) and nothing else is asked of
/// IRIS. This is the call the handler's `add` and `remove` arms make, so it is the wiring under test.
#[tokio::test]
async fn an_add_after_the_save_edits_the_class_and_reports_it_saved() {
    let server = MockServer::start().await;
    crate::scm_mock::no_source_control(&server).await;
    mount(&server, "GET", r".*/doc/P\.cls", 200, &class_json()).await;
    mount(&server, "PUT", r".*/doc/.*", 201, STORED).await;
    mount(&server, "POST", r".*/action/compile.*", 200, COMPILED).await;
    let item = probe();
    let out = complete_item_mutation(
        &iris(&server),
        &reqwest::Client::new(),
        NS,
        "P",
        false,
        None,
        &ClassEditRequest::Add(&item),
    )
    .await
    .map_err(|_| "the update must not have been attempted")
    .unwrap();
    assert_eq!(out, ClassOutcome::Saved);
    let verbs: Vec<String> = crate::scm_mock::class_requests(&server)
        .await
        .iter()
        .map(|q| q.method.to_string())
        .collect();
    assert_eq!(verbs, ["GET", "PUT", "POST"], "{verbs:?}");
}

/// A class that cannot be read is NOT silently left alone: the outcome says not saved, and the
/// reason is the one the read gave.
#[tokio::test]
async fn an_unreadable_class_after_the_save_is_reported_not_saved() {
    let server = MockServer::start().await;
    mount(&server, "GET", r".*/doc/P\.cls", 500, "").await;
    let out = complete_item_mutation(
        &iris(&server),
        &reqwest::Client::new(),
        NS,
        "P",
        false,
        None,
        &ClassEditRequest::Remove("Wf578.FileIn"),
    )
    .await
    .map_err(|_| "no update expected")
    .unwrap();
    assert!(
        out.error().is_some_and(|e| e.contains("500")),
        "an unreadable class read as saved: {out:?}"
    );
    let seen = server.received_requests().await.unwrap();
    assert!(
        seen.iter().all(|q| q.method.as_str() == "GET"),
        "nothing may be written when the class could not be read"
    );
}

/// The Portal's order, which #408 kept: the class is written and compiled BEFORE the live update.
/// The update is a generator call, which this mock does not serve, so it fails (an `Err`) — and
/// what matters is that it was attempted only after the PUT and the compile.
#[tokio::test]
async fn the_class_is_written_before_the_running_production_is_updated() {
    let server = MockServer::start().await;
    crate::scm_mock::no_source_control(&server).await;
    mount(&server, "GET", r".*/doc/P\.cls", 200, &class_json()).await;
    mount(&server, "PUT", r".*/doc/.*", 201, STORED).await;
    mount(&server, "POST", r".*/action/compile.*", 200, COMPILED).await;
    let item = probe();
    let r = complete_item_mutation(
        &iris(&server),
        &reqwest::Client::new(),
        NS,
        "P",
        true,
        None,
        &ClassEditRequest::Add(&item),
    )
    .await;
    assert!(
        r.is_err(),
        "the mock serves no generator, so the update must have been attempted and failed"
    );
    let seen = server.received_requests().await.unwrap();
    // The update is a generator call, and a generator PUTs and compiles a scratch class of its own,
    // so "a PUT" or "a compile" cannot tell the two steps apart. The class step is the one that
    // touches `P.cls`; anything else is the update (or its scratch class).
    let touches_class = |q: &wiremock::Request| q.url.path().ends_with("/doc/P.cls");
    let compiles_class = |q: &wiremock::Request| {
        q.url.path().contains("/action/compile")
            && String::from_utf8_lossy(&q.body).contains("P.cls")
    };
    let put = seen
        .iter()
        .position(|q| q.method.as_str() == "PUT" && touches_class(q))
        .expect("the class was never written");
    let compile = seen
        .iter()
        .position(compiles_class)
        .expect("the class was never compiled");
    // #596: a generator run (the source-control probe) now comes BEFORE the class step too, so "the
    // first request that is not the class" is no longer the update. The update is the generator run
    // whose scratch class carries `UpdateProduction`.
    let first_update = seen
        .iter()
        .position(|q| String::from_utf8_lossy(&q.body).contains("UpdateProduction"))
        .expect("nothing tried to update the running production");
    assert!(
        put < compile && compile < first_update,
        "expected write({put}) < compile({compile}) < update({first_update}): {:?}",
        seen.iter()
            .map(|q| format!("{} {}", q.method, q.url.path()))
            .collect::<Vec<_>>()
    );
}

/// The house bug: an answer that is not JSON parsed to `null`, which carries no errors, which reads
/// as a clean compile.
#[tokio::test]
async fn a_compile_answer_that_is_not_json_is_not_a_clean_compile() {
    let server = MockServer::start().await;
    mount(&server, "PUT", r".*/doc/.*", 200, STORED).await;
    mount(
        &server,
        "POST",
        r".*/action/compile.*",
        200,
        "<html>gateway error</html>",
    )
    .await;
    let r = store_class_text(&iris(&server), &reqwest::Client::new(), "P", NS, CLASS).await;
    let why = r.expect_err("an unparseable compile answer must not read as compiled");
    assert!(why.contains("unknown"), "{why}");
}

/// What the caller asked for is what is written: pool size, disabled, no category, a Host setting.
#[test]
fn the_element_carries_exactly_what_was_asked() {
    let it = NewItem {
        name: "N".into(),
        class_name: "C.D".into(),
        enabled: false,
        pool_size: Some(3),
        category: None,
        settings: vec![("Host".into(), "TargetConfigNames".into(), "Router".into())],
    };
    let new = edited(plan_add(CLASS, &it));
    assert!(
        new.contains(
            "  <Item Name=\"N\" ClassName=\"C.D\" PoolSize=\"3\" Enabled=\"false\">\n    <Setting Target=\"Host\" Name=\"TargetConfigNames\">Router</Setting>\n  </Item>\n</Production>"
        ),
        "{new}"
    );
    assert!(!new.contains("Category=\"\" ClassName=\"C.D\""));
}

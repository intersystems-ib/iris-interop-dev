//! #408: `iris_production_item` mutated the live configuration and left the production CLASS behind.
//!
//! `add`, `remove`, `set_settings`, `enable` and `disable` all ended in `tProd.%Save()`, which writes
//! the **extent** (`Ens_Config.Item`) — the live configuration — and then optionally
//! `Ens.Director.UpdateProduction` to apply it. None of them called `SaveToClass()`, the step the
//! Management Portal performs, so the class's `XData ProductionDefinition` kept the old item list.
//! `SaveToClass` appeared **0 times** in `crates/` (control: `iris_production_item` appeared 66).
//!
//! ## Staleness is the mild half
//!
//! The XData block is what a **compile** of the production class replays into the extent. So a stale
//! class plus any later `iris_compile` silently reverts the mutation. Worse, the obvious next step —
//! the skills plugin's drift guidance, "iris_doc get the production class and write it to src/" —
//! writes the stale class to disk *first*, making it the source of truth. The reporter hit exactly
//! that: a hand-rebuilt XML, lost `&lt;-&gt;` escaping, `ErrInvalidProduction`, and a first message
//! delivery that took 243 s instead of about 40 s.
//!
//! ## Why a failed class save must not fail the action
//!
//! By the time `SaveToClass` runs, `%Save()` has already succeeded and the change may already be
//! live. Reporting failure would tell the caller to retry a mutation that has happened. Swallowing it
//! is the same defect in new clothes. So the action still reports OK and carries `class_saved: false`
//! with the reason — a third state, which is the shape this repo keeps arriving at.
//!
//! ## Why the marker comes AFTER the OK line
//!
//! A `%Status` chain's text is multi-line. A marker written *before* the OK line would push the OK
//! line past wherever a reader looks, which is the truncation #347 fixed elsewhere; with the marker
//! last, an arbitrarily long reason cannot corrupt the production name.

//! ## #595: no action regenerates the class any more
//!
//! `add`/`remove` (#578) and now `set_settings`, `enable` and `disable` (#595) edit their own item
//! in the XData as text instead of calling `SaveToClass()`, which regenerated the whole block and
//! dropped its comments. The tests that pinned the `SaveToClass` call and its `CLASS_NOT_SAVED`
//! marker went with it; `an_item_edit_keeps_the_xdata.rs` and `a_setting_edit_keeps_the_xdata.rs`
//! pin the text edits, and the envelope tests below still hold for all five actions.

use iris_agentic_dev_core::tools::interop::{attach_class_save, class_not_saved_warning};

#[test]
fn the_envelope_says_true_when_the_class_was_saved() {
    let mut env = serde_json::json!({"success": true, "item": "Census.BS.HL7"});
    attach_class_save(&mut env, None);
    assert_eq!(env["class_saved"], serde_json::json!(true));
    assert!(
        env.get("class_error").is_none(),
        "no error field when there was no error: {env}"
    );
    assert!(env.get("warning").is_none(), "{env}");
}

#[test]
fn the_envelope_says_false_and_why_when_it_was_not() {
    let mut env = serde_json::json!({"success": true, "item": "Census.BS.HL7"});
    attach_class_save(&mut env, Some("ERROR #5002: class is deployed"));
    assert_eq!(env["class_saved"], serde_json::json!(false));
    assert_eq!(
        env["class_error"],
        serde_json::json!("ERROR #5002: class is deployed")
    );
    assert!(
        env["warning"]
            .as_str()
            .is_some_and(|w| w.contains("ERROR #5002")),
        "the warning must carry the reason, not just a category: {env}"
    );
    // The action itself succeeded — the item is in the live configuration.
    assert_eq!(env["success"], serde_json::json!(true));
}

#[test]
fn the_warning_names_the_consequence_and_the_remedy() {
    let w = class_not_saved_warning("ERROR #5002: class is deployed");
    assert!(w.contains("ERROR #5002: class is deployed"), "{w}");
    // The consequence: a recompile replays the stale XData.
    assert!(
        w.contains("revert"),
        "the caller cannot judge the risk without being told a recompile reverts this: {w}"
    );
    // The remedy, and the trap: the obvious next step is the wrong one.
    assert!(
        w.contains("iris_doc"),
        "it must name the step that would make the stale class authoritative: {w}"
    );
    assert!(
        w.contains("re-run"),
        "a refusal or warning names a way forward (#329): {w}"
    );
}

#[test]
fn the_warning_does_not_say_the_mutation_failed() {
    let w = class_not_saved_warning("ERROR #5002");
    let lower = w.to_lowercase();
    for wrong in [
        "was not applied",
        "not saved to the configuration",
        "retry the add",
    ] {
        assert!(
            !lower.contains(wrong),
            "the live change DID land; the warning must not read as a failed mutation ({wrong}): {w}"
        );
    }
    assert!(
        w.contains("live configuration was changed"),
        "it must state plainly that the live change landed: {w}"
    );
}

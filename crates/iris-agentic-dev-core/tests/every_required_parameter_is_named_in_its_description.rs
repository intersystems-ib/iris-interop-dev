//! #627 part 4: Claude Code defers some tool schemas, and 17 cohort calls (10 users) were made before
//! the schema was loaded, so the DESCRIPTION was all the model had. Every parameter a tool's schema
//! marks `required` must therefore be named in that tool's description, as a whole word.

use iris_agentic_dev_core::tools::{IrisTools, Toolset};

fn names_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        let boundary = |c: Option<char>| !c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        boundary(before) && boundary(after)
    })
}

#[test]
fn every_required_parameter_is_named_in_its_description() {
    let mut checked = 0;
    let mut missing = Vec::new();
    for ts in [
        Toolset::Interop,
        Toolset::Nostub,
        Toolset::Merged,
        Toolset::Baseline,
        Toolset::Routines,
        Toolset::InteropRoutines,
    ] {
        let t = IrisTools::new_with_toolset(None, ts).expect("IrisTools::new_with_toolset");
        for tool in t.advertised_tools() {
            let desc = tool.description.as_deref().unwrap_or("");
            let required = tool
                .input_schema
                .get("required")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default();
            for r in required.iter().filter_map(|r| r.as_str()) {
                checked += 1;
                if !names_word(desc, r) {
                    missing.push(format!("{ts:?} {}: `{r}`", tool.name));
                }
            }
        }
    }
    // CONTROL: a clean result over no required parameters would prove nothing.
    assert!(
        checked >= 20,
        "only {checked} required parameters were checked"
    );
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "required but never named:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_word_match_needs_a_boundary() {
    assert!(names_word("Required: `class_name`.", "class_name"));
    assert!(!names_word("a superclass_names list", "class_name"));
    assert!(!names_word("queryable", "query"));
}

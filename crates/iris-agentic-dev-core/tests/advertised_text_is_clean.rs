//! #378: no advertised tool description reaches a client with a run of leaked indentation.
//!
//! A Rust string continued with a trailing backslash collapses to single spaces. When that
//! continuation is COLLAPSED INTO ONE SOURCE LINE, the indentation stays inside the runtime string —
//! and seven caller-facing messages had that, found by running a tool rather than reading it:
//!
//! ```text
//! namespace_a and namespace_b are both 'USER'. Comparing a namespace with                      itself
//! ```
//!
//! ## Why this file guards DESCRIPTIONS and not "messages"
//!
//! #378 records that there is no cheap sound gate over "every string that can reach a caller":
//!
//! * A source scan cannot distinguish a collapsed continuation from a correct one without exclusion
//!   rules for whitespace test fixtures (`["", "   "]`), embedded ObjectScript whose indentation is
//!   deliberate (`"    Do ..RunUser()"`), and aligned trailing comments. Measured: the naive version
//!   reported 592 hits across 68 files, all false positives.
//! * Message CONSTANTS are a sound population but a tiny one — three of them in this crate
//!   (`TIMEOUT_HINT`, `SUSPENDED_MISMATCH_HINT`, `TABLE_NOT_FOUND_HINT`). It would not have caught
//!   any of the seven, which were literals inside functions.
//! * Error messages built at call time are only reachable by triggering their paths.
//!
//! Descriptions are the one population that is **complete, wire-facing and free**: every one of them
//! goes to every client on every `tools/list`, and `advertised_tools()` returns all of them with no
//! IRIS connection. So this asserts the surface it can assert exhaustively, and says plainly that it
//! is not the whole problem.

use iris_agentic_dev_core::tools::{IrisTools, Toolset};

/// A run of two or more spaces inside prose. Not three: a description is a single flowing sentence
/// stream, so even two is a defect there — unlike source, where `  ` is ordinary indentation.
fn leaked_run(text: &str) -> Option<(usize, String)> {
    let at = text.find("  ")?;
    let run = text[at..].chars().take_while(|c| *c == ' ').count();
    let from = at.saturating_sub(50);
    let to = (at + run + 40).min(text.len());
    Some((run, text[from..to].replace('\n', " ")))
}

#[test]
fn no_advertised_description_carries_a_run_of_leaked_indentation() {
    // Every toolset, because a description can be advertised by one and not another.
    for ts in [
        Toolset::Interop,
        Toolset::Nostub,
        Toolset::Merged,
        Toolset::Baseline,
        Toolset::Routines,
        Toolset::InteropRoutines,
    ] {
        let t = IrisTools::new_with_toolset(None, ts).expect("IrisTools::new_with_toolset");
        let tools = t.advertised_tools();
        // CONTROL: a zero here must not come from an empty list.
        assert!(
            tools.len() >= 20,
            "{ts:?} advertised only {} tools, so a clean result would prove nothing",
            tools.len()
        );
        let mut described = 0;
        for tool in &tools {
            let d = tool.description.clone().unwrap_or_default().to_string();
            if d.is_empty() {
                continue;
            }
            described += 1;
            if let Some((run, context)) = leaked_run(&d) {
                panic!(
                    "{ts:?} tool '{}' advertises a description with a {run}-space run — a Rust \
                     string continuation collapsed onto one source line keeps its indentation, and \
                     this text goes to every client on every tools/list. Context: …{context}…",
                    tool.name
                );
            }
        }
        // CONTROL: the descriptions were actually READ, not skipped as empty.
        assert!(
            described >= 20,
            "{ts:?}: only {described} tools carry a description, so the scan covered almost nothing"
        );
    }
}

/// The detector must fire. Without this, "no description is dirty" is indistinguishable from a
/// predicate that can never be true — which is how the first version of this scan produced 592
/// false positives and, tuned the other way, would have produced zero real ones.
#[test]
fn the_detector_flags_a_collapsed_continuation_and_leaves_clean_prose_alone() {
    // The real text, as it came back from the tool before the fix.
    let leaked = "namespace_a and namespace_b are both 'USER'. Comparing a namespace with                      itself always reports in_sync.";
    let (run, _) = leaked_run(leaked).expect("the detector must flag the measured defect");
    assert!(run >= 3, "run was {run}");

    // And the repaired form, which is what a correct `\` continuation produces.
    assert!(
        leaked_run("Comparing a namespace with itself always reports in_sync, which says nothing.")
            .is_none(),
        "clean prose must not be flagged"
    );
    // A newline is not a leaked run: descriptions may legitimately contain one.
    assert!(leaked_run("line one\nline two").is_none());
}

/// Every `title` found under a `properties` key of `schema`, as `(path, title)`.
///
/// #493: schemars treats a field doc comment that starts with `#` as a Markdown heading and
/// publishes its FIRST SOURCE LINE as `title`, leaving the rest as `description`. A field comment
/// written `/// #430: which kinds …` therefore advertised the title `430: which kinds to read — …`
/// (cut wherever the comment wrapped) and a description that began mid-sentence. The top-level
/// struct-name title is removed by `drop_struct_name_title`; no property-level title is wanted.
fn property_titles(schema: &serde_json::Value, path: &str, out: &mut Vec<(String, String)>) {
    match schema {
        serde_json::Value::Object(map) => {
            if path.contains("/properties/") {
                if let Some(serde_json::Value::String(t)) = map.get("title") {
                    out.push((path.to_string(), t.clone()));
                }
            }
            for (k, v) in map {
                property_titles(v, &format!("{path}/{k}"), out);
            }
        }
        serde_json::Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                property_titles(v, &format!("{path}[{i}]"), out);
            }
        }
        _ => {}
    }
}

#[test]
fn no_advertised_property_carries_a_title() {
    for ts in [
        Toolset::Interop,
        Toolset::Nostub,
        Toolset::Merged,
        Toolset::Baseline,
        Toolset::Routines,
        Toolset::InteropRoutines,
    ] {
        let tools = IrisTools::new_with_toolset(None, ts)
            .expect("IrisTools::new_with_toolset")
            .advertised_tools();
        let mut found = Vec::new();
        let mut properties = 0;
        for tool in &tools {
            let schema = serde_json::Value::Object((*tool.input_schema).clone());
            properties += schema["properties"].as_object().map_or(0, |p| p.len());
            property_titles(&schema, &tool.name, &mut found);
        }
        // CONTROL: the walk saw a real population of properties.
        assert!(
            properties >= 100,
            "{ts:?} advertised only {properties} properties, so a clean result proves nothing"
        );
        assert!(
            found.is_empty(),
            "{ts:?} advertises property titles — a field doc comment starting with `#` becomes a \
             schemars `title` holding its first source line. Move the issue reference into a `//` \
             comment so the `///` starts with prose. Found: {found:?}"
        );
    }
}

/// The walker must find a nested property title, or the test above is a predicate that can never
/// fire.
#[test]
fn the_title_walker_finds_a_nested_property_title() {
    let schema = serde_json::json!({
        "title": "TopLevelIsNotAProperty",
        "properties": {
            "kind": {"title": "430: which kinds", "type": "string"},
            "plain": {"type": "string"},
            "nested": {"anyOf": [{"properties": {"x": {"title": "deep"}}}]}
        }
    });
    let mut found = Vec::new();
    property_titles(&schema, "t", &mut found);
    let titles: Vec<&str> = found.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(titles.len(), 2, "{found:?}");
    assert!(titles.contains(&"430: which kinds") && titles.contains(&"deep"));
}

/// The tool names the `initialize` instructions mention: lowercase identifiers with an underscore
/// that start with a prefix the crate's tool names use.
fn instruction_tool_names(text: &str) -> Vec<String> {
    let mut names: Vec<String> = text
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
        .filter(|w| {
            [
                "iris_", "check_", "docs_", "hl7_", "compare_", "find_", "extract_", "stream_",
            ]
            .iter()
            .any(|p| w.starts_with(p))
        })
        .map(str::to_string)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// #495: the instructions point a client without the skills plugin at specific tools. A name that
/// the default profile does not serve is a dead link the client will try to follow.
#[test]
fn server_instructions_name_only_served_tools() {
    use iris_agentic_dev_core::tools::SERVER_INSTRUCTIONS;
    use rmcp::ServerHandler;

    let t = IrisTools::new_with_toolset(None, Toolset::Interop).expect("IrisTools");
    // The const is what goes on the wire.
    assert_eq!(
        t.get_info().instructions.as_deref(),
        Some(SERVER_INSTRUCTIONS)
    );
    let served: Vec<String> = t
        .advertised_tools()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let named = instruction_tool_names(SERVER_INSTRUCTIONS);
    // CONTROL: the extraction found the tools the text is about, so an empty `missing` below is
    // not an empty extraction.
    for expected in [
        "iris_compile",
        "iris_doc",
        "iris_production",
        "iris_interop_query",
    ] {
        assert!(
            named.iter().any(|n| n == expected),
            "{expected} not extracted from {named:?}"
        );
    }
    let missing: Vec<&String> = named.iter().filter(|n| !served.contains(n)).collect();
    assert!(
        missing.is_empty(),
        "the initialize instructions name tools the interop profile does not serve: {missing:?}"
    );
    // The upstream sentence is false here: iris_compile(target=<path>) uploads the file.
    assert!(
        !SERVER_INSTRUCTIONS.contains("never reads local files"),
        "{SERVER_INSTRUCTIONS}"
    );
}

/// The extractor flags a name that is not served — the predicate above can fire.
#[test]
fn the_instruction_extractor_finds_tool_names() {
    let names =
        instruction_tool_names("use iris_doc(mode=put) then iris_nosuch_tool, see check_config.");
    assert_eq!(names, ["check_config", "iris_doc", "iris_nosuch_tool"]);
}

/// #510: the reported version is the Cargo version, alone or followed by a `+<git describe>`
/// suffix. A test build is never a clean release-tag build unless HEAD is that tag, so the suffix
/// is checked for SHAPE, not presence.
#[test]
fn server_version_is_the_cargo_version_plus_an_optional_build_suffix() {
    use iris_agentic_dev_core::tools::SERVER_VERSION;
    use rmcp::ServerHandler;

    let pkg = env!("CARGO_PKG_VERSION");
    let rest = SERVER_VERSION
        .strip_prefix(pkg)
        .unwrap_or_else(|| panic!("{SERVER_VERSION} does not start with {pkg}"));
    assert!(
        rest.is_empty() || (rest.starts_with('+') && rest.len() > 1 && !rest.contains(' ')),
        "suffix {rest:?} is not `+<describe>`"
    );
    let t = IrisTools::new_with_toolset(None, Toolset::Interop).expect("IrisTools");
    assert_eq!(t.get_info().server_info.version, SERVER_VERSION);
}

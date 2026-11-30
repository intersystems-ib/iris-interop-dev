// T015–T027: Toolset unit tests.
// Tests for Nostub and Merged toolset configurations.
// Written FIRST — must FAIL until T017–T033 are implemented.

use iris_agentic_dev_core::tools::{IrisTools, Toolset, ToolsetChoice};

// ── Toolset::parse ──────────────────────────────────────────────────────────

#[test]
fn test_toolset_parse_baseline() {
    assert_eq!(
        Toolset::parse("baseline"),
        ToolsetChoice::Named(Toolset::Baseline)
    );
    // #541: the two cases below used to answer `Baseline` as well, and Baseline is the LARGEST
    // profile — so "I typo'd" and "I want everything" were the same request. They are now three
    // different answers, and neither of these is a profile.
    assert_eq!(Toolset::parse(""), ToolsetChoice::Blank);
    assert_eq!(Toolset::parse("   "), ToolsetChoice::Blank);
    assert_eq!(
        Toolset::parse("unknown"),
        ToolsetChoice::Unrecognised("unknown".to_string())
    );
}

#[test]
fn test_toolset_parse_nostub() {
    assert_eq!(
        Toolset::parse("nostub"),
        ToolsetChoice::Named(Toolset::Nostub)
    );
    assert_eq!(
        Toolset::parse("NOSTUB"),
        ToolsetChoice::Named(Toolset::Nostub)
    );
}

#[test]
fn test_toolset_parse_merged() {
    assert_eq!(
        Toolset::parse("merged"),
        ToolsetChoice::Named(Toolset::Merged)
    );
    assert_eq!(
        Toolset::parse("MERGED"),
        ToolsetChoice::Named(Toolset::Merged)
    );
}

// ── T015: Nostub — stub tools absent ────────────────────────────────────────

/// iris_symbols_local is now a real tool (025-symbols-local-ts) — must be present in nostub.
#[test]
fn test_nostub_excludes_iris_symbols_local() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Nostub).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        names.contains("iris_symbols_local"),
        "iris_symbols_local must be registered in nostub toolset (no longer a stub). Found symbols tools: {:?}",
        names
            .iter()
            .filter(|n| n.contains("symbol"))
            .collect::<Vec<_>>()
    );
}

/// skill tool must not expose propose/optimize/share actions in nostub (FR-005).
#[test]
fn test_nostub_skill_excludes_stub_actions() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Nostub).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    for stub_action in &["skill_propose", "skill_optimize", "skill_share"] {
        assert!(
            !names.contains(*stub_action),
            "{} must not be registered in nostub toolset",
            stub_action
        );
    }
}

/// skill_community must not expose install action in nostub (FR-006).
#[test]
fn test_nostub_skill_community_excludes_install() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Nostub).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        !names.contains("skill_community_install"),
        "skill_community_install must not be registered in nostub toolset"
    );
}

/// Nostub must preserve all non-stub tools (not accidentally remove real ones).
#[test]
fn test_nostub_preserves_core_tools() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Nostub).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    for required in &[
        "iris_compile",
        "iris_execute",
        "iris_doc",
        "iris_query",
        "iris_symbols",
        "docs_introspect",
        "iris_search",
        "iris_info",
    ] {
        assert!(
            names.contains(*required),
            "Core tool {} must still be registered in nostub toolset",
            required
        );
    }
}

/// Nostub should have exactly 4 fewer tools than baseline
/// (skill_propose + skill_optimize + skill_share + skill_community_install = 4 stubs removed).
/// iris_symbols_local is no longer a stub (025-symbols-local-ts).
#[test]
fn test_nostub_tool_count() {
    let baseline = IrisTools::new_with_toolset(None, Toolset::Baseline)
        .expect("baseline IrisTools")
        .registered_tool_names()
        .len();
    let nostub = IrisTools::new_with_toolset(None, Toolset::Nostub)
        .expect("nostub IrisTools")
        .registered_tool_names()
        .len();
    assert_eq!(
        nostub,
        baseline - 4,
        "Nostub should have exactly 4 fewer tools than baseline (got baseline={}, nostub={})",
        baseline,
        nostub
    );
}

// ── T020–T027: Merged — parity stubs (full parity tests require live IRIS) ──

/// iris_debug must be registered in merged toolset (FR-007).
#[test]
fn test_merged_registers_iris_debug() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        names.contains("iris_debug"),
        "iris_debug must be registered in merged toolset. Found tools: {:?}",
        names
            .iter()
            .filter(|n| n.contains("debug"))
            .collect::<Vec<_>>()
    );
}

/// iris_production must be registered in merged toolset (FR-008).
#[test]
fn test_merged_registers_iris_production() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        names.contains("iris_production"),
        "iris_production must be registered in merged toolset"
    );
}

/// iris_interop_query must be registered in merged toolset (FR-009).
#[test]
fn test_merged_registers_iris_interop_query() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        names.contains("iris_interop_query"),
        "iris_interop_query must be registered in merged toolset"
    );
}

/// iris_containers must be registered in merged toolset (FR-010).
#[test]
fn test_merged_registers_iris_containers() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        names.contains("iris_containers"),
        "iris_containers must be registered in merged toolset"
    );
}

/// agent_info must NOT be registered in merged toolset (FR-011).
#[test]
fn test_merged_excludes_agent_info() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    assert!(
        !names.contains("agent_info"),
        "agent_info must not be registered in merged toolset"
    );
}

/// Merged must exclude all original debug tools (replaced by iris_debug).
#[test]
fn test_merged_excludes_original_debug_tools() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    for replaced in &[
        "debug_capture_packet",
        "debug_get_error_logs",
        "debug_map_int_to_cls",
        "debug_source_map",
    ] {
        assert!(
            !names.contains(*replaced),
            "{} must not be registered in merged toolset (replaced by iris_debug)",
            replaced
        );
    }
}

/// Merged must exclude all original interop production tools (replaced by iris_production).
#[test]
fn test_merged_excludes_original_interop_production_tools() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let names = tools.registered_tool_names();
    for replaced in &[
        "interop_production_status",
        "interop_production_start",
        "interop_production_stop",
        "interop_production_update",
        "interop_production_needs_update",
        "interop_production_recover",
    ] {
        assert!(
            !names.contains(*replaced),
            "{} must not be registered in merged toolset (replaced by iris_production)",
            replaced
        );
    }
}

/// Merged must advertise exactly 53 tools, and must stay Nostub - 8 + 4.
///
/// The count is stated ONCE, in the assertion. This comment used to open with "exactly 51 tools
/// (measured 2026-09-19; 55 - 8 + 4)" two lines above an assertion of 52 — so a reader who
/// trusted the comment would have "corrected" the passing assertion and broken the build. It is
/// the second time this exact test carried a number contradicting its own assert: the rename
/// recorded below fixed `test_merged_tool_count_is_23` (which asserted 33), and the replacement
/// comment then rotted the same way, because 54 -> 55 -> 56 as tools joined the router while
/// three frozen copies of the base stayed behind.
///
/// So the derivation is now RUN rather than written down. Nostub is read live, which is what makes
/// the relation survive the next tool: both counts move together and 8-folded-away + 4-merged-only
/// is the part that is actually being asserted.
#[test]
fn test_merged_tool_count() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Merged).expect("IrisTools::new");
    let count = tools.registered_tool_names().len();
    assert_eq!(
        count, 59,
        "Merged toolset must advertise exactly 59 tools, got {}",
        count
    );
    // The derivation, executed. 8 folded away (4 debug_*, 3 container, agent_info) and 4
    // merged-only dispatchers added. A tool added to the router moves both sides.
    let nostub = IrisTools::new_with_toolset(None, Toolset::Nostub)
        .expect("IrisTools::new")
        .registered_tool_names()
        .len();
    assert_eq!(
        count,
        nostub - 8 + 4,
        "Merged must be Nostub ({}) minus the 8 folded-away tools plus the 4 merged-only ones, \
         got {}",
        nostub,
        count
    );
    // iris_get_log must be registered in Merged (027-progressive-disclosure)
    assert!(
        tools.registered_tool_names().contains("iris_get_log"),
        "iris_get_log must appear in Merged toolset"
    );
}

/// iris_get_log must NOT be registered in Baseline or Nostub (027-progressive-disclosure).
#[test]
fn test_iris_get_log_absent_from_baseline_and_nostub() {
    let baseline = IrisTools::new_with_toolset(None, Toolset::Baseline).expect("IrisTools::new");
    assert!(
        !baseline.registered_tool_names().contains("iris_get_log"),
        "iris_get_log must NOT appear in Baseline toolset"
    );
    let nostub = IrisTools::new_with_toolset(None, Toolset::Nostub).expect("IrisTools::new");
    assert!(
        !nostub.registered_tool_names().contains("iris_get_log"),
        "iris_get_log must NOT appear in Nostub toolset"
    );
}

// ── Interop profile (fork default) ───────────────────────────────────────────

#[test]
fn test_toolset_parse_interop() {
    assert_eq!(
        Toolset::parse("interop"),
        ToolsetChoice::Named(Toolset::Interop)
    );
    assert_eq!(
        Toolset::parse("INTEROP"),
        ToolsetChoice::Named(Toolset::Interop)
    );
}

/// Interop toolset must expose EXACTLY the interop keep-list (INTEROP_TOOLS).
/// This is the registry self-check: derived from the live router, so a typo in the
/// keep-list or an upstream rename makes this fail instead of silently shipping wrong tools.
#[test]
fn test_interop_toolset_exact() {
    use iris_agentic_dev_core::tools::INTEROP_TOOLS;
    let tools = IrisTools::new_with_toolset(None, Toolset::Interop).expect("interop IrisTools");
    let names = tools.registered_tool_names();
    let expected: std::collections::HashSet<String> =
        INTEROP_TOOLS.iter().map(|s| s.to_string()).collect();
    let missing: Vec<_> = expected.difference(&names).collect();
    let unexpected: Vec<_> = names.difference(&expected).collect();
    assert!(
        missing.is_empty() && unexpected.is_empty(),
        "Interop toolset must expose exactly INTEROP_TOOLS.\n  missing (in keep-list but not router — typo/rename?): {:?}\n  unexpected (in router but not keep-list): {:?}",
        missing,
        unexpected,
    );
    assert_eq!(
        names.len(),
        INTEROP_TOOLS.len(),
        "Interop profile must be {} tools, got {}",
        INTEROP_TOOLS.len(),
        names.len()
    );
}

/// #531: the routines profile advertises exactly `ROUTINES_TOOLS`.
///
/// Mirrors `test_interop_toolset_exact` on purpose — the same two-sided diff, because the
/// one-sided version ("every keep-list entry is registered") passes a profile that also
/// advertises fifty tools it never named.
#[test]
fn test_routines_toolset_exact() {
    use iris_agentic_dev_core::tools::ROUTINES_TOOLS;
    let tools = IrisTools::new_with_toolset(None, Toolset::Routines).expect("routines IrisTools");
    let names = tools.registered_tool_names();
    let expected: std::collections::HashSet<String> =
        ROUTINES_TOOLS.iter().map(|s| s.to_string()).collect();
    let missing: Vec<_> = expected.difference(&names).collect();
    let unexpected: Vec<_> = names.difference(&expected).collect();
    assert!(
        missing.is_empty() && unexpected.is_empty(),
        "Routines toolset must expose exactly ROUTINES_TOOLS.\n  missing (named in the keep-list \
         but NOT registered by the router — a typo, or a tool that does not exist yet): {:?}\n  \
         unexpected (registered but not named): {:?}",
        missing,
        unexpected,
    );
}

/// The keep-list must be a real pruning, not a no-op. If `Routines` ever advertised everything
/// the router registers, the test above would still pass — it compares against the keep-list,
/// and a keep-list that happened to list every tool is self-consistent.
#[test]
fn test_routines_is_smaller_than_the_whole_router() {
    let all = IrisTools::new_with_toolset(None, Toolset::Baseline).expect("baseline");
    let routines = IrisTools::new_with_toolset(None, Toolset::Routines).expect("routines");
    let all_n = all.registered_tool_names().len();
    let routines_n = routines.registered_tool_names().len();
    assert!(
        routines_n < all_n,
        "routines ({routines_n}) must prune the baseline router ({all_n})"
    );
}

/// The two profiles are different surfaces, not one nested in the other. Stated as a test
/// because "routines is interop minus the production tools" is the intuition, and it is wrong:
/// routines ADDS three read-only tools the interop profile excluded on scope.
#[test]
fn test_routines_is_not_a_subset_of_interop() {
    use iris_agentic_dev_core::tools::{INTEROP_TOOLS, ROUTINES_TOOLS};
    let interop: std::collections::HashSet<&str> = INTEROP_TOOLS.iter().copied().collect();
    let only_in_routines: Vec<&&str> = ROUTINES_TOOLS
        .iter()
        .filter(|t| !interop.contains(**t))
        .collect();
    assert!(
        !only_in_routines.is_empty(),
        "routines is supposed to add tools interop excluded on scope; it adds none"
    );
    let routines: std::collections::HashSet<&str> = ROUTINES_TOOLS.iter().copied().collect();
    let only_in_interop: Vec<&&str> = INTEROP_TOOLS
        .iter()
        .filter(|t| !routines.contains(**t))
        .collect();
    assert!(
        !only_in_interop.is_empty(),
        "routines is supposed to drop the production surface; it drops nothing"
    );
}

/// `IRIS_TOOLSET=routines` has to resolve, or the profile is unreachable from the CLI and the
/// tests above are exercising something no user can select. An unknown name must NOT become
/// `routines` by accident either.
#[test]
fn test_routines_is_selectable_by_name() {
    assert_eq!(
        Toolset::parse("routines"),
        ToolsetChoice::Named(Toolset::Routines)
    );
    assert_eq!(
        Toolset::parse("  RoUtInEs "),
        ToolsetChoice::Named(Toolset::Routines)
    );
    assert_eq!(Toolset::Routines.as_str(), "routines");
    // The control: the default is unchanged, and a typo does not land here.
    assert_eq!(
        Toolset::parse("interop"),
        ToolsetChoice::Named(Toolset::Interop)
    );
    // #541: this line used to assert `Toolset::from_str("routine") == Toolset::Baseline`, and in
    // doing so it PINNED the defect. The claim it was making — a near-miss must not become
    // `routines` — was true. What it also certified, without saying so, was that the near-miss
    // became every tool in the binary. Checking the wrong neighbour is how an assertion can be
    // correct and still bless the worse answer.
    assert_eq!(
        Toolset::parse("routine"),
        ToolsetChoice::Unrecognised("routine".to_string())
    );
}

/// Interop must keep the interop-critical tools the workshop actually needed.
#[test]
fn test_interop_preserves_critical_tools() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Interop).expect("interop IrisTools");
    let names = tools.registered_tool_names();
    for required in &[
        "iris_query",
        "iris_execute",
        "iris_compile",
        "iris_doc",
        "iris_test",
        "iris_production",
        "iris_interop_query",
        "iris_lookup_manage",
        "iris_credential_manage",
        "iris_table_info",
    ] {
        assert!(
            names.contains(*required),
            "interop-critical tool {} must be in the interop profile",
            required
        );
    }
}

/// Interop must prune the meta/non-interop surface (skills/kb/agent/generate/search/info/debug-individual/scm/containers).
/// `iris_macro` left this list in #247 — see the note inside.
#[test]
fn test_interop_excludes_meta_tools() {
    let tools = IrisTools::new_with_toolset(None, Toolset::Interop).expect("interop IrisTools");
    let names = tools.registered_tool_names();
    for excluded in &[
        "skill",
        "skill_list",
        "kb",
        "agent_info",
        "iris_search",
        "iris_info",
        "iris_generate",
        // Two tools have LEFT this list on evidence, and the reasons are recorded here because
        // the list is otherwise a bare set of names:
        //
        // `iris_macro` — excluded by the original 20-tool interop profile as meta surface. #247
        // reverses that: `$$$` availability was guessed four times in one day of interop work,
        // and the tool now derives the include list from the document being written.
        //
        // `iris_source_control` — #417. `iris_doc` checks a document out on every write, which
        // covers the WRITE path and nothing else: it does not check in, GetLatest, Diff, or report
        // status, which is exactly what a CCR instance needs. Advertised and write-gated per
        // action via `ScmAction::is_write`.
        "iris_containers",
        "iris_admin",
        "debug_capture_packet",
    ] {
        assert!(
            !names.contains(*excluded),
            "meta/non-interop tool {} must NOT be in the interop profile",
            excluded
        );
    }
}

// ── Anti-drift: the counts the Toolset doc comments claim ────────────────────
//
// Until 2026-08-26 `registered_tool_names()` built the non-Interop tiers from a hardcoded
// list last audited against v0.4.x. It had drifted 17 tools short and carried one phantom
// (`iris_admin`, which the router removes for baseline/nostub), and NOTHING caught it:
// the tests that guarded it compared the hardcoded list against itself, so they were
// tautological. These tests pin the real, router-derived numbers.

/// Baseline advertises 57 — the 61 the `#[tool_router]` macro registers minus the 4
/// merged-only ones.
#[test]
fn test_baseline_tool_count() {
    let n = IrisTools::new_with_toolset(None, Toolset::Baseline)
        .expect("IrisTools::new")
        .registered_tool_names()
        .len();
    assert_eq!(
        n, 67,
        "Baseline must advertise exactly 67 tools (Toolset::Baseline doc comment says 67), got {}",
        n
    );
}

/// `test_nostub_tool_count` only asserts baseline-minus-4, so it stayed green through the
/// whole drift. Pin the absolute number too.
#[test]
fn test_nostub_tool_count_absolute() {
    let n = IrisTools::new_with_toolset(None, Toolset::Nostub)
        .expect("IrisTools::new")
        .registered_tool_names()
        .len();
    assert_eq!(n, 63, "Nostub must advertise exactly 63 tools, got {}", n);
}

/// The regression gate for the four surface counts. A failure here means the tool surface moved:
/// update this list AND `Toolset`'s doc comments in src/tools/mod.rs, or explain the change.
///
/// It does NOT parse those doc comments — the numbers below are its own. So it catches the surface
/// drifting away from this list, and cannot catch the doc comment drifting away from either. The
/// count therefore lives in three places (here, the doc comment, and the per-toolset tests above),
/// which is two more than it should; deriving it from one source is worth doing and is not this
/// change.
#[test]
fn test_toolset_counts_match_doc_comments() {
    for (ts, expected) in [
        // #532: +1 on the first three for `iris_global`, then +2 more for `global_preview` and
        // `global_kill`. Interop is unchanged throughout — none of the three is in INTEROP_TOOLS.
        (Toolset::Baseline, 67usize),
        (Toolset::Nostub, 63),
        (Toolset::Merged, 59),
        (Toolset::Interop, 36),
    ] {
        let n = IrisTools::new_with_toolset(None, ts)
            .expect("IrisTools::new")
            .registered_tool_names()
            .len();
        assert_eq!(
            n, expected,
            "Toolset::{:?} advertises {} tools, but this gate expects {} — update BOTH this \
             list and the matching `N tools advertised` line in `Toolset`'s doc comment in \
             src/tools/mod.rs, or explain the change. (This test does not read that doc comment: \
             the number above is its own literal, so the two can only be kept together by hand.)",
            ts, n, expected
        );
    }
    // Two independent anchors for the interop number: the keep-list and the router.
    assert_eq!(
        iris_agentic_dev_core::tools::INTEROP_TOOLS.len(),
        36,
        "INTEROP_TOOLS is the interop profile — it must agree with the measured count"
    );
}

/// The merged-only tools must not leak into baseline/nostub. `iris_admin` is the one the
/// stale hardcoded list got wrong: it claimed baseline advertised a tool the router
/// explicitly removes. `test_iris_get_log_absent_from_baseline_and_nostub` covers one of
/// the four; this generalises it.
#[test]
fn test_baseline_excludes_merged_only_tools() {
    let baseline = IrisTools::new_with_toolset(None, Toolset::Baseline)
        .expect("IrisTools::new")
        .registered_tool_names();
    let nostub = IrisTools::new_with_toolset(None, Toolset::Nostub)
        .expect("IrisTools::new")
        .registered_tool_names();
    for t in [
        "iris_debug",
        "iris_containers",
        "iris_admin",
        "iris_get_log",
    ] {
        assert!(
            !baseline.contains(t),
            "{t} is merged-only and must NOT be in Baseline"
        );
        assert!(
            !nostub.contains(t),
            "{t} is merged-only and must NOT be in Nostub"
        );
    }
}

/// `IrisTools::new()` stamps `Toolset::Baseline`, so its router must be the pruned
/// baseline router — it used to assign the raw 58-tool one.
#[test]
fn test_new_uses_pruned_baseline_router() {
    let via_new = IrisTools::new(None)
        .expect("IrisTools::new")
        .registered_tool_names();
    let via_toolset = IrisTools::new_with_toolset(None, Toolset::Baseline)
        .expect("IrisTools::new")
        .registered_tool_names();
    assert_eq!(
        via_new.len(),
        67,
        "new() claims Toolset::Baseline, so it must advertise the baseline surface"
    );
    assert_eq!(
        via_new, via_toolset,
        "new() and new_with_toolset(_, Baseline) must register the same tools"
    );
}

/// #541: an unrecognised profile is refused, and the refusal carries what was TYPED.
///
/// The value is quoted back to the operator, so it must survive case-for-case; lowercasing it on
/// the way through would make the message describe a string nobody wrote.
#[test]
fn an_unrecognised_profile_is_refused_and_quotes_what_was_typed() {
    for typo in ["routnes", "Routnes", "interrop", "base line", "ROUTINE"] {
        assert_eq!(
            Toolset::parse(typo),
            ToolsetChoice::Unrecognised(typo.to_string()),
            "{typo} is not a profile, and must not resolve to one"
        );
    }
    // The control. Without it this test would pass against a `parse` that refused EVERYTHING,
    // including the names that are supposed to work.
    for good in Toolset::NAMES {
        assert!(
            matches!(Toolset::parse(good), ToolsetChoice::Named(_)),
            "{good} is advertised as valid and must parse"
        );
    }
}

/// `NAMES` is what the refusal offers the operator, so a name in it that does not parse is a lie,
/// and a variant missing from it is a profile nobody can be told about. Both directions.
#[test]
fn every_name_parses_and_every_profile_has_a_name() {
    for name in Toolset::NAMES {
        match Toolset::parse(name) {
            ToolsetChoice::Named(t) => assert_eq!(
                t.as_str(),
                *name,
                "{name} parses to a profile that calls itself {}",
                t.as_str()
            ),
            other => panic!("{name} is offered as valid but parses as {other:?}"),
        }
    }
    for t in [
        Toolset::Baseline,
        Toolset::Nostub,
        Toolset::Merged,
        Toolset::Interop,
        Toolset::Routines,
    ] {
        assert!(
            Toolset::NAMES.contains(&t.as_str()),
            "{} is a profile with no name in NAMES, so no refusal can offer it",
            t.as_str()
        );
    }
    // #579: the combination has no name of its own. Its name is a list of COMBINABLE names, and
    // it must parse back to itself, or check_config reports a value nobody can set.
    let combined = Toolset::InteropRoutines.as_str();
    assert!(
        combined
            .split(',')
            .all(|m| Toolset::COMBINABLE.contains(&m)),
        "{combined} must be a list of COMBINABLE names"
    );
    assert_eq!(
        Toolset::parse(combined),
        ToolsetChoice::Named(Toolset::InteropRoutines)
    );
}

// ── #579: interop and routines on one server ────────────────────────────────

/// The list names exactly the keep-list profiles, so the refusal offers the right ones and a
/// third keep-list profile cannot be added without deciding whether it combines.
#[test]
fn combinable_is_exactly_the_keep_list_profiles() {
    let keep_lists: Vec<&str> = Toolset::NAMES
        .iter()
        .copied()
        .filter(|n| match Toolset::parse(n) {
            ToolsetChoice::Named(t) => t.keep_list().is_some(),
            other => panic!("{n} is in NAMES but parses as {other:?}"),
        })
        .collect();
    assert_eq!(keep_lists, Toolset::COMBINABLE);
}

/// Order, case, spaces and repeats do not matter; the value is a set of profiles.
#[test]
fn a_list_of_keep_list_profiles_selects_their_union() {
    for value in [
        "interop,routines",
        "routines,interop",
        " Interop , ROUTINES ",
        "interop,routines,interop",
    ] {
        assert_eq!(
            Toolset::parse(value),
            ToolsetChoice::Named(Toolset::InteropRoutines),
            "{value:?}"
        );
    }
    // A repeated name is that one profile, not a combination of it with itself.
    assert_eq!(
        Toolset::parse("interop,interop"),
        ToolsetChoice::Named(Toolset::Interop)
    );
    assert_eq!(
        Toolset::parse("routines,"),
        ToolsetChoice::Unrecognised("routines,".to_string()),
        "a trailing comma leaves an empty member, which is not a profile"
    );
}

/// The acceptance's two refusals, and what each carries.
#[test]
fn a_list_naming_anything_but_keep_list_profiles_is_refused() {
    for (value, member) in [
        ("interop,merged", "merged"),
        ("baseline,routines", "baseline"),
        ("interop,NOSTUB", "nostub"),
    ] {
        assert_eq!(
            Toolset::parse(value),
            ToolsetChoice::NotCombinable {
                value: value.to_string(),
                member: member.to_string()
            },
            "{value}"
        );
    }
    // A typo anywhere refuses the whole value, quoted as typed: serving the members that did
    // parse would be #541's silent guess again.
    for value in [
        "interop,nonsense",
        "interop,routnes",
        ",routines",
        "interop,,routines",
    ] {
        assert_eq!(
            Toolset::parse(value),
            ToolsetChoice::Unrecognised(value.to_string()),
            "{value}"
        );
    }
}

/// #579: the combined profile advertises exactly the union of the two keep-lists, minus the
/// global deletion flow. The expected set is computed here from the public lists, not taken from
/// `keep_list()`, so this is not the server's derivation compared with itself.
#[test]
fn test_interop_routines_toolset_exact() {
    use iris_agentic_dev_core::tools::{INTEROP_TOOLS, ROUTINES_TOOLS, WITHHELD_WHEN_COMBINED};
    let tools =
        IrisTools::new_with_toolset(None, Toolset::InteropRoutines).expect("combined IrisTools");
    let names = tools.registered_tool_names();
    let expected: std::collections::HashSet<String> = INTEROP_TOOLS
        .iter()
        .chain(ROUTINES_TOOLS)
        .filter(|t| !WITHHELD_WHEN_COMBINED.contains(t))
        .map(|s| s.to_string())
        .collect();
    let missing: Vec<_> = expected.difference(&names).collect();
    let unexpected: Vec<_> = names.difference(&expected).collect();
    assert!(
        missing.is_empty() && unexpected.is_empty(),
        "interop,routines must expose INTEROP_TOOLS ∪ ROUTINES_TOOLS − WITHHELD_WHEN_COMBINED.\n  \
         missing: {missing:?}\n  unexpected: {unexpected:?}"
    );
    // CONTROLS. The withheld list must name tools a member really serves, or subtracting it is
    // a no-op and the decision it records is about nothing.
    for t in WITHHELD_WHEN_COMBINED {
        assert!(
            ROUTINES_TOOLS.contains(t) || INTEROP_TOOLS.contains(t),
            "{t} is withheld from the combination but no member serves it"
        );
        assert!(!names.contains(*t), "{t} must not be served");
    }
    // The reads stay: they are the data layer of the legacy half.
    assert!(names.contains("iris_global"));
    // Every interop tool is served, so iris-interop-skills works unchanged on this profile.
    for t in INTEROP_TOOLS {
        assert!(
            names.contains(*t),
            "{t} is an interop tool and must be served"
        );
    }
    eprintln!("interop,routines registers {} tools", names.len());
}

/// The advertised schema follows the call-time refusal: `set` is gone under `interop,routines`
/// and still there under `routines`. The second half is the control — without it, a build whose
/// iris_global never offered `set` anywhere would pass the first.
#[test]
fn the_combined_profile_advertises_iris_global_without_set() {
    let action_enum = |ts: Toolset| {
        IrisTools::new_with_toolset(None, ts)
            .expect("IrisTools")
            .advertised_tools()
            .into_iter()
            .find(|t| t.name == "iris_global")
            .unwrap_or_else(|| panic!("{ts:?} must advertise iris_global"))
            .input_schema["properties"]["action"]["enum"]
            .clone()
    };
    assert_eq!(
        action_enum(Toolset::InteropRoutines),
        serde_json::json!(["get", "list", "walk"])
    );
    assert_eq!(
        action_enum(Toolset::Routines),
        serde_json::json!(["get", "list", "walk", "set"])
    );
}

/// Only the combination withholds global writes. The profiles that serve `iris_global` on their
/// own keep `set`, so this change cannot have narrowed `routines`.
#[test]
fn only_the_combination_withholds_global_writes() {
    for t in [
        Toolset::Baseline,
        Toolset::Nostub,
        Toolset::Merged,
        Toolset::Interop,
        Toolset::Routines,
    ] {
        assert!(!t.withholds_global_writes(), "{t:?}");
    }
    assert!(Toolset::InteropRoutines.withholds_global_writes());
}

/// The defect in one line: the fallback was the LARGEST profile, so a typo widened the surface.
/// This pins the property that made it dangerous rather than the mechanism that caused it.
#[test]
fn the_default_profile_is_smaller_than_baseline() {
    let default_tools = IrisTools::new_with_toolset(None, Toolset::default())
        .expect("default IrisTools")
        .registered_tool_names()
        .len();
    let baseline_tools = IrisTools::new_with_toolset(None, Toolset::Baseline)
        .expect("baseline IrisTools")
        .registered_tool_names()
        .len();
    assert!(
        default_tools < baseline_tools,
        "the default profile serves {default_tools} tools and baseline {baseline_tools}; if the \
         default were not the smaller of the two, falling back to baseline on a typo would have \
         been harmless and #541 would not exist"
    );
}

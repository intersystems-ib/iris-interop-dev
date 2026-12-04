//! Every file under `tests/` shares one process (see `tests/suite.rs`), so a test that changes the
//! environment and does not put it back has changed it for every test that runs after it.
//! `support/process_env.rs` is the one way to change it that is always undone: `set_env` and
//! `remove_env` refuse to run without an `EnvSnapshot`, and the snapshot restores the whole
//! environment when it drops.
//!
//! This guard closes the way around it: a direct `set_var` or `remove_var` anywhere under `tests/`
//! fails it. Two files are exempt. `support/process_env.rs` is the implementation, and
//! `docker_discovery_e2e.rs` is a separate test binary with a process of its own.

use std::path::{Path, PathBuf};

const EXEMPT: [&str; 2] = ["support/process_env.rs", "docker_discovery_e2e.rs"];

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn rs_files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rs_files_under(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// The lines of `path` that call `set_var(` or `remove_var(`. Whole-line comments do not count:
/// a comment that names the call is not the call.
fn direct_calls(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let call = regex::Regex::new(r"\b(set_var|remove_var)\s*\(").expect("valid regex");
    text.lines()
        .enumerate()
        .filter(|(_, l)| !l.trim_start().starts_with("//") && call.is_match(l))
        .map(|(i, l)| format!("{}:{}: {}", path.display(), i + 1, l.trim()))
        .collect()
}

#[test]
fn no_test_changes_the_environment_directly() {
    let base = tests_dir();
    let mut files = Vec::new();
    rs_files_under(&base, &mut files);

    // The matcher must find the calls it exists to find: the implementation makes them.
    let own = direct_calls(&base.join("support/process_env.rs"));
    assert!(
        own.len() >= 2,
        "the matcher found {} direct calls in support/process_env.rs, which makes both kinds; \
         it would pass over a file full of them",
        own.len()
    );

    let mut offending = Vec::new();
    for f in &files {
        let rel = f
            .strip_prefix(&base)
            .expect("under tests/")
            .to_string_lossy()
            .replace('\\', "/");
        if !EXEMPT.contains(&rel.as_str()) {
            offending.extend(direct_calls(f));
        }
    }
    assert!(
        offending.is_empty(),
        "these lines change the process environment directly, so nothing undoes the change \
         before the next test runs. Use crate::process_env::{{set_env, remove_env}} while \
         holding `let _env = crate::process_env::env_snapshot();`:\n  {}",
        offending.join("\n  ")
    );
}

// ── The helper itself ──────────────────────────────────────────────────────────────────────────

use crate::process_env::{env_snapshot, remove_env, set_env};

#[test]
fn a_snapshot_puts_back_changed_removed_and_added_variables() {
    let _outer = env_snapshot();
    set_env("IID_PROBE_CHANGED", "before");
    set_env("IID_PROBE_REMOVED", "before");
    remove_env("IID_PROBE_ADDED");
    {
        let _inner = env_snapshot();
        set_env("IID_PROBE_CHANGED", "after");
        remove_env("IID_PROBE_REMOVED");
        set_env("IID_PROBE_ADDED", "after");
        // Control: the changes were made, so a restore below is a restore and not a no-op.
        assert_eq!(std::env::var("IID_PROBE_CHANGED").as_deref(), Ok("after"));
        assert!(std::env::var_os("IID_PROBE_REMOVED").is_none());
        assert_eq!(std::env::var("IID_PROBE_ADDED").as_deref(), Ok("after"));
    }
    assert_eq!(std::env::var("IID_PROBE_CHANGED").as_deref(), Ok("before"));
    assert_eq!(std::env::var("IID_PROBE_REMOVED").as_deref(), Ok("before"));
    assert!(
        std::env::var_os("IID_PROBE_ADDED").is_none(),
        "a variable the test added must be removed again, not left behind"
    );
}

#[test]
fn a_snapshot_puts_the_environment_back_when_the_test_panics() {
    let _outer = env_snapshot();
    set_env("IID_PROBE_PANIC", "before");
    let result = std::panic::catch_unwind(|| {
        let _inner = env_snapshot();
        set_env("IID_PROBE_PANIC", "after");
        panic!("the test failed");
    });
    assert!(result.is_err(), "control: the closure did panic");
    assert_eq!(std::env::var("IID_PROBE_PANIC").as_deref(), Ok("before"));
}

#[test]
fn a_change_with_no_snapshot_held_is_refused() {
    let result = std::panic::catch_unwind(|| set_env("IID_PROBE_UNGUARDED", "leaked"));
    assert!(
        result.is_err(),
        "set_env must refuse when no snapshot will undo it"
    );
    assert!(std::env::var_os("IID_PROBE_UNGUARDED").is_none());
    let result = std::panic::catch_unwind(|| remove_env("PATH"));
    assert!(
        result.is_err(),
        "remove_env must refuse when no snapshot will undo it"
    );
    assert!(std::env::var_os("PATH").is_some());
}

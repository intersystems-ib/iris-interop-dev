//! #510: embed a build suffix so two binaries built from different commits at the same Cargo
//! version can be told apart.
//!
//! `IRIS_INTEROP_DEV_BUILD_SUFFIX` is empty for a release build — HEAD carries a tag whose version
//! (`v0.32.0-interop` -> `0.32.0`, the same reading release.yml's tag guard uses) equals
//! `CARGO_PKG_VERSION`, and the tracked files are clean. Any other build gets
//! `+<git describe --tags --always --dirty>`, e.g. `+v0.32.0-interop-3-g1a2b3c4-dirty`. Without git
//! (a source tarball, a Docker build context with no `.git`) the suffix is empty: there is nothing
//! to describe, and the build must not fail for it.
//!
//! `check_config`'s `mcp_version` and the `initialize` serverInfo version carry the suffix.
//! `--version` does not: the release workflow's `guard: binary --version` compares it with
//! Cargo.toml, and a release build has no suffix anyway.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Re-run when `path` changes. Only for a path that exists: cargo treats a missing one as always
/// changed, which would re-run this script, and recompile the crate, on every build.
fn watch(path: &str) {
    if Path::new(path).exists() {
        println!("cargo:rerun-if-changed={path}");
    }
}

/// `v0.32.0-interop` -> `0.32.0`: drop a leading `v`, then everything from the first `-`.
fn tag_version(tag: &str) -> &str {
    let t = tag.strip_prefix('v').unwrap_or(tag);
    t.split('-').next().unwrap_or(t)
}

fn main() {
    // Source edits change `-dirty`; cargo does not re-run a build script for them unless asked.
    println!("cargo:rerun-if-changed=src");
    if let Some(git_dir) = git(&["rev-parse", "--git-dir"]) {
        // A commit, checkout or `git add` moves HEAD, the branch ref or the index.
        watch(&format!("{git_dir}/HEAD"));
        watch(&format!("{git_dir}/index"));
    }
    if let Some(common) = git(&["rev-parse", "--git-common-dir"]) {
        watch(&format!("{common}/packed-refs"));
        watch(&format!("{common}/refs/tags"));
        if let Some(head_ref) = git(&["symbolic-ref", "-q", "HEAD"]) {
            watch(&format!("{common}/{head_ref}"));
        }
    }

    let pkg = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let suffix = match git(&["describe", "--tags", "--always", "--dirty"]) {
        None => String::new(),
        Some(describe) => {
            let dirty = describe.ends_with("-dirty");
            let on_release_tag = git(&["tag", "--points-at", "HEAD"])
                .map(|tags| tags.lines().any(|t| tag_version(t.trim()) == pkg))
                .unwrap_or(false);
            if on_release_tag && !dirty {
                String::new()
            } else {
                format!("+{describe}")
            }
        }
    };
    println!("cargo:rustc-env=IRIS_INTEROP_DEV_BUILD_SUFFIX={suffix}");
}

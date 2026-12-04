//! The integration tests are one binary, `tests/suite.rs`, and Cargo.toml sets `autotests = false`.
//! That trades one failure for another. Before, every `tests/*.rs` was found and run by cargo
//! without anyone listing it. Now a file runs only if something declares it. A test file that
//! nothing declares is never compiled and never run, and its tests are simply missing from every
//! count, so a green suite looks the same with it as without it.
//!
//! THE RULE: every `.rs` file under `tests/` is exactly one of
//!   - a `mod` in `tests/suite.rs` (through its `#[path]`, when it has one). Shared helpers are
//!     declared there too, once, and imported where they are used;
//!   - a `[[test]] path` in Cargo.toml: a target of its own, such as `docker_discovery_e2e`.
//!
//! A file that is neither fails the test. So does a file that is both: it is compiled and run
//! twice, which doubles every count it contributes to.
//!
//! The paths are read from the files themselves at test time, never copied here, and every reader
//! FAILS rather than returning an empty set when it cannot read its input.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

fn read_or_fail(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| {
        panic!(
            "cannot read {}: {e}; this guard must fail, not skip",
            path.display()
        )
    })
}

/// Every `.rs` file under `dir`, as a `/`-separated path relative to `base`.
fn rs_files_under(dir: &Path, base: &Path, out: &mut BTreeSet<String>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot list {}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rs_files_under(&path, base, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            let rel = path
                .strip_prefix(base)
                .expect("a file found under base is under base");
            out.insert(
                rel.components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
}

/// The value of a `#[path = "…"]` attribute, if the line IS one. A comment that mentions the
/// attribute does not count: the line must start with it.
fn path_attribute(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("#[path")?;
    let start = rest.find('"')? + 1;
    let len = rest[start..].find('"')?;
    Some(&rest[start..start + len])
}

/// The module name of a `mod name;` declaration (a file module, not an inline `mod name { … }`).
fn file_mod_name(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let t = t.strip_prefix("pub ").unwrap_or(t);
    let name = t.strip_prefix("mod ")?.strip_suffix(';')?.trim();
    (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(name)
}

/// The files `tests/suite.rs` declares as modules. It is the crate root, so a plain `mod x;` is
/// `x.rs` beside it and a `#[path]` is relative to `tests/`.
fn suite_modules() -> BTreeSet<String> {
    let text = read_or_fail(&tests_dir().join("suite.rs"));
    let mut out = BTreeSet::new();
    let mut pending_path: Option<String> = None;
    for line in text.lines() {
        if let Some(p) = path_attribute(line) {
            pending_path = Some(p.to_string());
        } else if let Some(name) = file_mod_name(line) {
            out.insert(pending_path.take().unwrap_or_else(|| format!("{name}.rs")));
        }
    }
    out
}

/// The `[[test]] path`s in this crate's Cargo.toml, relative to `tests/`.
fn manifest_test_paths() -> BTreeSet<String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let value: toml::Value = toml::from_str(&read_or_fail(&manifest))
        .unwrap_or_else(|e| panic!("cannot parse {}: {e}", manifest.display()));
    let tests = value
        .get("test")
        .and_then(|t| t.as_array())
        .unwrap_or_else(|| panic!("no [[test]] in {}", manifest.display()));
    tests
        .iter()
        .map(|t| {
            let p = t.get("path").and_then(|p| p.as_str()).unwrap_or_else(|| {
                panic!("a [[test]] without a path in {}: {t:?}", manifest.display())
            });
            p.strip_prefix("tests/")
                .unwrap_or_else(|| panic!("[[test]] path {p} is not under tests/"))
                .to_string()
        })
        .collect()
}

#[test]
fn every_test_file_is_compiled_exactly_once() {
    let mut files = BTreeSet::new();
    rs_files_under(&tests_dir(), &tests_dir(), &mut files);
    let suite = suite_modules();
    let targets = manifest_test_paths();

    // The readers must have found what they exist to find, or every check below passes over
    // nothing. This file is a suite module, so the suite reader has to have seen it.
    let me = Path::new(file!())
        .file_name()
        .expect("file!() names a file")
        .to_string_lossy()
        .into_owned();
    assert!(
        suite.contains(&me),
        "the suite reader did not find this file ({me}) among {} modules: it is not reading \
         tests/suite.rs the way the compiler does",
        suite.len()
    );
    assert!(
        targets.contains("suite.rs"),
        "the manifest reader did not find the suite target: {targets:?}"
    );

    let unreached: Vec<&String> = files
        .iter()
        .filter(|f| !suite.contains(*f) && !targets.contains(*f))
        .collect();
    assert!(
        unreached.is_empty(),
        "these files under tests/ are compiled by nothing, so their tests never run:\n  {}\n\
         Add `mod <file_stem>;` to tests/suite.rs in name order (with `#[path = \"dir/file.rs\"]` \
         for a file in a subdirectory).",
        unreached
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );

    let twice: Vec<&String> = suite.intersection(&targets).collect();
    assert!(
        twice.is_empty(),
        "these files are both a suite module and a [[test]] target of their own, so each is \
         compiled and run twice: {twice:?}"
    );
}

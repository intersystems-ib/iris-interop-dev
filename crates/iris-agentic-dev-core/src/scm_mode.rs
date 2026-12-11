//! Which source-control model the project uses (#417): `files` (the default) or `ccr`.
//!
//! The same switch as iris-interop-skills' hooks (`hooks/iis_scm.py`), read the same way, so one
//! setting configures both halves: `IRIS_INTEROP_SCM` first, then the first non-comment line of
//! `.claude/iis-scm` under the workspace root. The file is there for a folder that is not trusted
//! yet, where Claude Code does not apply the project's `env`.
//!
//! An unrecognised value means `files`, the mode that keeps the default behaviour: a typo must
//! never switch a check off. It is not swallowed either: `check_config` reports it as
//! `scm_mode_warning`.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmMode {
    /// The files are the truth (git on the client): uploads overwrite the namespace.
    Files,
    /// CCR: the namespace is the truth, and a put never overwrites a version this session has not
    /// read.
    Ccr,
}

impl ScmMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ScmMode::Files => "files",
            ScmMode::Ccr => "ccr",
        }
    }
}

/// The settings file, relative to the workspace root.
pub const SCM_FILE: &str = ".claude/iis-scm";

/// The mode and, when the setting was not a mode, the warning that says so. `env` is
/// `IRIS_INTEROP_SCM`; `file` is the settings file's text.
pub fn classify(env: Option<&str>, file: Option<&str>) -> (ScmMode, Option<String>) {
    let (raw, source) = match env.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => (v.to_string(), "IRIS_INTEROP_SCM"),
        None => (
            file.and_then(|t| {
                t.lines()
                    .map(|l| l.split('#').next().unwrap_or("").trim())
                    .find(|l| !l.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_default(),
            SCM_FILE,
        ),
    };
    match raw.to_ascii_lowercase().as_str() {
        "" | "files" => (ScmMode::Files, None),
        "ccr" => (ScmMode::Ccr, None),
        _ => (
            ScmMode::Files,
            Some(format!(
                "{source}={:?} is not a source-control mode; using \"files\". Valid: \"files\" or \
                 \"ccr\".",
                raw.chars().take(40).collect::<String>()
            )),
        ),
    }
}

fn read_setting(root: &Path) -> (ScmMode, Option<String>) {
    let env = std::env::var("IRIS_INTEROP_SCM").ok();
    let file = std::fs::read_to_string(root.join(SCM_FILE)).ok();
    classify(env.as_deref(), file.as_deref())
}

/// The mode for this process's workspace.
pub fn scm_mode() -> ScmMode {
    read_setting(&crate::iris::workspace_config::workspace_root(None)).0
}

/// Why the setting was not taken as written, if it was not.
pub fn scm_mode_warning() -> Option<String> {
    read_setting(&crate::iris::workspace_config::workspace_root(None)).1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_variable_wins_and_the_file_is_the_fallback() {
        assert_eq!(classify(None, None).0, ScmMode::Files);
        assert_eq!(classify(Some("ccr"), None).0, ScmMode::Ccr);
        assert_eq!(classify(Some(" CCR "), Some("files")).0, ScmMode::Ccr);
        assert_eq!(classify(Some("files"), Some("ccr")).0, ScmMode::Files);
        assert_eq!(
            classify(Some(""), Some("# comment\n\nccr # BASE\n")).0,
            ScmMode::Ccr
        );
    }

    #[test]
    fn a_typo_keeps_files_and_says_so() {
        let (mode, warning) = classify(Some("CRR"), None);
        assert_eq!(mode, ScmMode::Files);
        let w = warning.unwrap();
        assert!(w.contains("IRIS_INTEROP_SCM=\"CRR\""), "{w}");
        let (_, warning) = classify(None, Some("git\n"));
        assert!(warning.unwrap().contains(".claude/iis-scm"));
        assert_eq!(classify(Some("ccr"), None).1, None);
    }
}

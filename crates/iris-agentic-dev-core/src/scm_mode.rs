//! Which source-control model the project uses: `client` (the default), `server` or `none`.
//!
//! - `client`: the developer's files are the truth (git on the client); uploads overwrite the
//!   namespace.
//! - `server`: the namespace is the truth. A source-control class in IRIS (CCR's, a customer's SVN
//!   class, or another) exports on save and loads on open; the developer commits with that tooling.
//! - `none`: the namespace is the truth and nothing is set up; the customer relies on backups.
//!
//! In `server` and `none` a put never overwrites a version this session has not read. Which class
//! runs in `server` mode (the provider) is not a mode: the plugins' bootstrap reads it from IRIS.
//!
//! The values of #417 stay accepted, so no existing project changes behaviour: `files` is `client`
//! and `ccr` is `server`.
//!
//! The same switch as iris-interop-skills' hooks (`hooks/iis_scm.py`), read the same way, so one
//! setting configures both halves: `IRIS_INTEROP_SCM` first, then the first non-comment line of
//! `.claude/iis-scm` under the workspace root. The file is there for a folder that is not trusted
//! yet, where Claude Code does not apply the project's `env`.
//!
//! An unrecognised value means `client`, the mode that keeps the default behaviour: a typo must
//! never switch a check off. It is not swallowed either: `check_config` reports it as
//! `scm_mode_warning`.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScmMode {
    /// The files are the truth (git on the client): uploads overwrite the namespace.
    Client,
    /// The namespace is the truth, kept in version control by a source-control class in IRIS.
    Server,
    /// The namespace is the truth, with no source control at all.
    None,
}

impl ScmMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ScmMode::Client => "client",
            ScmMode::Server => "server",
            ScmMode::None => "none",
        }
    }

    /// Whether the namespace, not the developer's files, is the truth. A put is then checked
    /// against the version this session read, so it never overwrites one nobody here looked at.
    pub fn namespace_is_truth(self) -> bool {
        match self {
            ScmMode::Client => false,
            ScmMode::Server | ScmMode::None => true,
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
        "" | "client" | "files" => (ScmMode::Client, None),
        "server" | "ccr" => (ScmMode::Server, None),
        "none" => (ScmMode::None, None),
        _ => (
            ScmMode::Client,
            Some(format!(
                "{source}={:?} is not a source-control mode; using \"client\". Valid: \"client\", \
                 \"server\" or \"none\" (\"files\" and \"ccr\" are accepted for \"client\" and \
                 \"server\").",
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
        assert_eq!(classify(None, None).0, ScmMode::Client);
        assert_eq!(classify(Some("server"), None).0, ScmMode::Server);
        assert_eq!(
            classify(Some(" SERVER "), Some("client")).0,
            ScmMode::Server
        );
        assert_eq!(classify(Some("client"), Some("server")).0, ScmMode::Client);
        assert_eq!(classify(Some("none"), Some("server")).0, ScmMode::None);
        assert_eq!(
            classify(Some(""), Some("# comment\n\nnone # backups only\n")).0,
            ScmMode::None
        );
    }

    #[test]
    fn the_old_values_keep_their_meaning() {
        assert_eq!(classify(Some("files"), None), (ScmMode::Client, None));
        assert_eq!(classify(Some(" CCR "), None), (ScmMode::Server, None));
        assert_eq!(
            classify(Some(""), Some("# comment\n\nccr # BASE\n")),
            (ScmMode::Server, None)
        );
    }

    #[test]
    fn the_put_is_checked_wherever_the_namespace_is_the_truth() {
        assert!(!ScmMode::Client.namespace_is_truth());
        assert!(ScmMode::Server.namespace_is_truth());
        assert!(ScmMode::None.namespace_is_truth());
    }

    #[test]
    fn a_typo_keeps_client_and_says_so() {
        let (mode, warning) = classify(Some("CRR"), None);
        assert_eq!(mode, ScmMode::Client);
        let w = warning.unwrap();
        assert!(w.contains("IRIS_INTEROP_SCM=\"CRR\""), "{w}");
        assert!(w.contains("using \"client\""), "{w}");
        let (mode, warning) = classify(None, Some("git\n"));
        assert_eq!(mode, ScmMode::Client);
        assert!(warning.unwrap().contains(".claude/iis-scm"));
        assert_eq!(classify(Some("server"), None).1, None);
        assert_eq!(classify(Some("none"), None).1, None);
    }
}

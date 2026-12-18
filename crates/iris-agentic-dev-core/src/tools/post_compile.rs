//! #458: what a single-document compile changed in the source, and the local file brought up to date.
//!
//! The compiler can rewrite a document beyond what was sent: for a persistent class it generates or
//! extends the Storage definition. A caller that keeps the source in a local file and does not re-read
//! it after compiling later puts back a file without those lines.
//!
//! So a single-document `iris_compile` reads the document just BEFORE and just AFTER the compile, both
//! through the same full, verbatim read, and reports `source_changed`. Comparing the two server reads,
//! never the caller's text against a server read, is deliberate: IRIS returns a class in its own
//! layout, so a local file and its stored copy can differ when the compile changed nothing.
//!
//! When the target was a LOCAL file, the file is then updated the way the VS Code ObjectScript
//! extension does it after a compile (vscode-objectscript `src/commands/compile.ts`, `loadChanges`
//! with the default `objectscript.refreshClassesOnSync: false`): for a class only the Storage
//! definitions are replaced, so the rest of the file keeps the author's text; any other document is
//! replaced whole. Unlike the extension, a Storage block that exists only in the local file is KEPT,
//! never deleted: a generated Storage block is a slot history, and dropping one is not recoverable.

use serde_json::Value;

/// Whether the compile changed the stored source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostCompile {
    Unchanged,
    /// The stored text after the compile.
    Changed(Vec<String>),
    /// One of the two reads failed, so whether it changed is unknown — never "unchanged".
    Unavailable(String),
}

/// Compare the reads taken before and after the compile.
pub fn compare(
    before: Result<Vec<String>, String>,
    after: Result<Vec<String>, String>,
) -> PostCompile {
    match (before, after) {
        (Err(e), _) => PostCompile::Unavailable(format!("the read before the compile {e}")),
        (_, Err(e)) => PostCompile::Unavailable(format!("the read after the compile {e}")),
        (Ok(b), Ok(a)) if trimmed(&b) == trimmed(&a) => PostCompile::Unchanged,
        (Ok(_), Ok(a)) => PostCompile::Changed(a),
    }
}

/// Trailing blank lines are the server's habit (it appends one), not a change.
fn trimmed(v: &[String]) -> &[String] {
    let mut end = v.len();
    while end > 0 && v[end - 1].trim().is_empty() {
        end -= 1;
    }
    &v[..end]
}

/// Above this many bytes the post-compile text is stored behind a `log_id` instead of inlined.
/// `IRIS_COMPILE_CONTENT_INLINE_BYTES` overrides it.
pub fn inline_limit() -> usize {
    crate::tools::log_store::read_inline_threshold("IRIS_COMPILE_CONTENT_INLINE_BYTES", 32 * 1024)
}

/// Write the outcome into a compile response. `store` receives a large text and returns its id.
pub fn attach(
    resp: &mut Value,
    outcome: &PostCompile,
    limit: usize,
    store: impl FnOnce(String) -> String,
) {
    match outcome {
        PostCompile::Unchanged => {
            resp["source_changed"] = Value::Bool(false);
        }
        PostCompile::Changed(lines) => {
            resp["source_changed"] = Value::Bool(true);
            let text = lines.join("\n");
            resp["content_lines"] = Value::from(lines.len());
            if text.len() <= limit {
                resp["content"] = Value::String(text);
            } else {
                let bytes = text.len();
                resp["content_log_id"] = Value::String(store(text));
                resp["content_note"] = Value::String(format!(
                    "The post-compile text is {bytes} bytes, more than the {limit} returned inline: \
                     read it with iris_get_log(log_id=<content_log_id>) or iris_doc(mode=get)."
                ));
            }
        }
        PostCompile::Unavailable(why) => {
            // No `source_changed` at all: an absent value is not a `false`.
            resp["source_changed_unavailable"] = Value::String(format!(
                "Whether the compile changed the source is unknown: {why}. Read it with \
                 iris_doc(mode=get) before putting a local copy back."
            ));
        }
    }
}

/// One `Storage <Name>` block: the index of its header line and of its closing `}` line.
fn storage_blocks(lines: &[String]) -> Vec<(String, usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some(name) = lines[i].strip_prefix("Storage ") {
            let name = name.trim().to_string();
            if let Some(close) = (i + 1..lines.len()).find(|&j| lines[j].trim_end() == "}") {
                out.push((name, i, close));
                i = close + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// What [`with_server_storage`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StorageSync {
    pub replaced: Vec<String>,
    pub added: Vec<String>,
    /// Blocks only the local file has: kept as they are.
    pub kept_local_only: Vec<String>,
}

/// `local` (a class's text) with each Storage block replaced by the server's, and the server's other
/// blocks added before the class's closing `}`. Every other line is the local file's own.
pub fn with_server_storage(local: &[String], server: &[String]) -> (Vec<String>, StorageSync) {
    let theirs: Vec<(String, Vec<String>)> = storage_blocks(server)
        .into_iter()
        .map(|(n, a, b)| (n, server[a..=b].to_vec()))
        .collect();
    let mine = storage_blocks(local);
    let mut sync = StorageSync::default();
    let mut out = Vec::with_capacity(local.len());
    let mut next = 0;
    for (name, a, b) in &mine {
        out.extend_from_slice(&local[next..*a]);
        match theirs.iter().find(|(n, _)| n == name) {
            Some((_, block)) => {
                out.extend(block.iter().cloned());
                sync.replaced.push(name.clone());
            }
            None => {
                out.extend_from_slice(&local[*a..=*b]);
                sync.kept_local_only.push(name.clone());
            }
        }
        next = b + 1;
    }
    out.extend_from_slice(&local[next..]);
    let missing: Vec<&(String, Vec<String>)> = theirs
        .iter()
        .filter(|(n, _)| !mine.iter().any(|(m, _, _)| m == n))
        .collect();
    if !missing.is_empty() {
        // Before the class's closing `}`: the last line that is exactly `}`.
        let at = out
            .iter()
            .rposition(|l| l.trim_end() == "}")
            .unwrap_or(out.len());
        let mut ins = Vec::new();
        for (name, block) in missing {
            ins.extend(block.iter().cloned());
            ins.push(String::new());
            sync.added.push(name.clone());
        }
        // Keep one blank line between the previous member and the new block.
        if at > 0 && !out[at - 1].trim().is_empty() {
            ins.insert(0, String::new());
        }
        out.splice(at..at, ins);
    }
    (out, sync)
}

/// Bring the local file at `path` up to date with `server`, the stored text after a compile that
/// changed it, and say what was done as the response's `local_file`.
///
/// Written only when the file still holds exactly `uploaded`, the text this call sent: a file edited
/// on disk while the compile ran is the author's newer work and is left alone. Line endings and the
/// final newline are kept as the file had them.
pub fn update_local_file(
    path: &std::path::Path,
    uploaded: &str,
    server: &[String],
    is_class: bool,
) -> Value {
    let shown = path.display().to_string();
    let not =
        |reason: String| serde_json::json!({"path": shown, "updated": false, "reason": reason});
    let now = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            return not(format!(
                "the file could not be read again before writing: {e}"
            ))
        }
    };
    if now != uploaded {
        return not(
            "the file changed on disk after it was uploaded, so it was left as it is; \
                    compare it with `content` (or iris_doc(mode=get))"
                .into(),
        );
    }
    let crlf = uploaded.contains("\r\n");
    let local: Vec<String> = uploaded.lines().map(String::from).collect();
    let (new_lines, scope, sync) = if is_class {
        let (lines, sync) = with_server_storage(&local, server);
        (lines, "storage", Some(sync))
    } else {
        (trimmed(server).to_vec(), "whole", None)
    };
    if new_lines == local {
        return not(if is_class {
            "the compile changed lines outside the Storage definitions; for a class only Storage is \
             copied into the local file (as the VS Code extension does), so the rest is in `content`"
                .into()
        } else {
            "the local file already matches".into()
        });
    }
    let mut text = new_lines.join(if crlf { "\r\n" } else { "\n" });
    if uploaded.ends_with('\n') {
        text.push_str(if crlf { "\r\n" } else { "\n" });
    }
    if let Err(e) = std::fs::write(path, text) {
        return not(format!("the file could not be written: {e}"));
    }
    let mut out = serde_json::json!({"path": shown, "updated": true, "scope": scope});
    if let Some(s) = sync {
        out["storage_replaced"] = serde_json::json!(s.replaced);
        out["storage_added"] = serde_json::json!(s.added);
        if !s.kept_local_only.is_empty() {
            out["storage_kept_local_only"] = serde_json::json!(s.kept_local_only);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(s: &str) -> Vec<String> {
        s.split('\n').map(String::from).collect()
    }

    const LOCAL: &str =
        "Class A.P Extends %Persistent\n{\n\n// my comment, my layout\nProperty N As %String;\n\n}";

    #[test]
    fn a_generated_block_is_added_and_the_authors_text_is_kept() {
        let server = l("Class A.P Extends %Persistent\n{\n\nProperty N As %String;\n\nStorage Default\n{\n<Data name=\"PDefaultData\">\n</Data>\n}\n\n}\n");
        let (out, sync) = with_server_storage(&l(LOCAL), &server);
        assert_eq!(sync.added, ["Default"]);
        let text = out.join("\n");
        assert!(text.contains("// my comment, my layout"), "{text}");
        assert!(
            text.contains("Storage Default\n{\n<Data name=\"PDefaultData\">"),
            "{text}"
        );
        assert!(text.ends_with("</Data>\n}\n\n}"), "{text:?}");
    }

    #[test]
    fn an_existing_block_is_replaced_in_place() {
        let local =
            l("Class A.P\n{\n\nStorage Default\n{\n<old/>\n}\n\nProperty Z As %String;\n\n}");
        let server =
            l("Class A.P\n{\nProperty Z As %String;\nStorage Default\n{\n<new/>\n<more/>\n}\n}");
        let (out, sync) = with_server_storage(&local, &server);
        assert_eq!(sync.replaced, ["Default"]);
        assert!(sync.added.is_empty());
        assert_eq!(
            out.join("\n"),
            "Class A.P\n{\n\nStorage Default\n{\n<new/>\n<more/>\n}\n\nProperty Z As %String;\n\n}"
        );
    }

    #[test]
    fn a_block_only_the_local_file_has_is_kept() {
        let local = l("Class A.P\n{\nStorage Old\n{\n<x/>\n}\n}");
        let server = l("Class A.P\n{\n}");
        let (out, sync) = with_server_storage(&local, &server);
        assert_eq!(sync.kept_local_only, ["Old"]);
        assert_eq!(out, local);
    }

    #[test]
    fn a_class_without_storage_is_returned_unchanged() {
        let (out, sync) = with_server_storage(&l(LOCAL), &l(LOCAL));
        assert_eq!(out, l(LOCAL));
        assert_eq!(sync, StorageSync::default());
    }

    #[test]
    fn compare_has_three_outcomes_and_a_trailing_blank_is_no_change() {
        let a = l("x\ny");
        assert_eq!(
            compare(Ok(a.clone()), Ok(l("x\ny\n"))),
            PostCompile::Unchanged
        );
        assert_eq!(
            compare(Ok(a.clone()), Ok(l("x\nz"))),
            PostCompile::Changed(l("x\nz"))
        );
        assert!(
            matches!(compare(Err("failed: boom".into()), Ok(a.clone())), PostCompile::Unavailable(w) if w.contains("before"))
        );
        assert!(
            matches!(compare(Ok(a), Err("failed: boom".into())), PostCompile::Unavailable(w) if w.contains("after"))
        );
    }

    #[test]
    fn attach_inlines_a_small_text_and_stores_a_large_one() {
        let mut r = serde_json::json!({});
        attach(
            &mut r,
            &PostCompile::Changed(l("a\nb")),
            100,
            |_| unreachable!(),
        );
        assert_eq!(
            (r["source_changed"].clone(), r["content"].clone()),
            (Value::Bool(true), Value::from("a\nb"))
        );
        let mut r = serde_json::json!({});
        attach(&mut r, &PostCompile::Changed(l("a\nb")), 2, |t| {
            assert_eq!(t, "a\nb");
            "L1".into()
        });
        assert_eq!(r["content_log_id"], "L1");
        assert!(r.get("content").is_none());
        let mut r = serde_json::json!({});
        attach(
            &mut r,
            &PostCompile::Unavailable("x".into()),
            100,
            |_| unreachable!(),
        );
        assert!(
            r.get("source_changed").is_none(),
            "unknown is not false: {r}"
        );
        assert!(r["source_changed_unavailable"].is_string());
        let mut r = serde_json::json!({});
        attach(&mut r, &PostCompile::Unchanged, 100, |_| unreachable!());
        assert_eq!(r, serde_json::json!({"source_changed": false}));
    }

    fn tmp(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let d = tempfile::TempDir::new().unwrap();
        let p = d.path().join("A.P.cls");
        std::fs::write(&p, text).unwrap();
        (d, p)
    }

    const SERVER: &str = "Class A.P Extends %Persistent\n{\nProperty N As %String;\nStorage Default\n{\n<Data/>\n}\n}";

    #[test]
    fn a_local_class_gains_the_storage_block_and_keeps_its_endings() {
        let up = LOCAL.replace('\n', "\r\n") + "\r\n";
        let (_d, p) = tmp(&up);
        let v = update_local_file(&p, &up, &l(SERVER), true);
        assert_eq!(v["updated"], true, "{v}");
        assert_eq!(v["storage_added"], serde_json::json!(["Default"]), "{v}");
        let now = std::fs::read_to_string(&p).unwrap();
        assert!(now.contains("// my comment, my layout\r\n"), "{now:?}");
        assert!(
            now.contains("Storage Default\r\n{\r\n<Data/>\r\n}"),
            "{now:?}"
        );
        assert!(now.ends_with("}\r\n") && !now.contains("\r\r"), "{now:?}");
    }

    #[test]
    fn a_file_edited_since_the_upload_is_not_touched() {
        let (_d, p) = tmp("Class A.P Extends %Persistent\n{\n// newer\n}\n");
        let v = update_local_file(&p, LOCAL, &l(SERVER), true);
        assert_eq!(v["updated"], false, "{v}");
        assert!(
            v["reason"].as_str().unwrap().contains("changed on disk"),
            "{v}"
        );
        assert_eq!(
            std::fs::read_to_string(&p).unwrap(),
            "Class A.P Extends %Persistent\n{\n// newer\n}\n"
        );
    }

    #[test]
    fn a_routine_is_replaced_whole() {
        let (_d, p) = tmp("ROUTINE A\n x\n");
        let v = update_local_file(&p, "ROUTINE A\n x\n", &l("ROUTINE A\n x\n y\n"), false);
        assert_eq!(
            (v["updated"].clone(), v["scope"].clone()),
            (Value::Bool(true), Value::from("whole")),
            "{v}"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "ROUTINE A\n x\n y\n");
    }

    #[test]
    fn a_change_outside_storage_leaves_a_class_file_alone_and_says_why() {
        let (_d, p) = tmp(LOCAL);
        let v = update_local_file(
            &p,
            LOCAL,
            &l("Class A.P Extends %Persistent\n{\nProperty N As %String(MAXLEN=50);\n}"),
            true,
        );
        assert_eq!(v["updated"], false, "{v}");
        assert!(
            v["reason"]
                .as_str()
                .unwrap()
                .contains("outside the Storage"),
            "{v}"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), LOCAL);
    }
}

//! A local copy of a namespace's documents, kept in step with IRIS (iris-legacy-kit source-control
//! modes, #417's conflict-checked put).
//!
//! When the files are the truth (git on the client), every upload may overwrite IRIS. When IRIS is
//! the truth (no source control and isfs-style work, server-side source-control hooks, CCR), the
//! local file is a copy: an edit starts from the version IRIS holds, and a save must not overwrite
//! a version someone else saved in between. Atelier checks exactly that when a PUT carries the
//! timestamp of the version it was based on (`If-None-Match`): measured on IRIS 2026.1 and IRIS
//! 2018.1, a stale timestamp answers 409 with the server's current text, a current one saves, and a
//! PUT with neither the header nor `ignoreConflict=1` is refused for an existing document.
//!
//! The [`SyncStore`] records, per document, the IRIS timestamp of the version the local copy came
//! from, the hash of the local text written then, and the file's path. It belongs to one server and
//! namespace: a store written for another reads as empty, so an old record never vouches for a
//! document on a different instance.

use crate::iris::connection::IrisConnection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The store's format version.
const VERSION: u32 = 1;

/// One document's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocRecord {
    /// The IRIS timestamp of the version the local copy came from. `None`: the document did not
    /// exist in IRIS when it was recorded (a new document not saved yet).
    pub ts: Option<String>,
    /// [`text_sha`] of the local text as written or uploaded then.
    pub sha256: String,
    /// The file, relative to the store's project root when it is inside it.
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct StoreData {
    version: u32,
    server: String,
    namespace: String,
    docs: BTreeMap<String, DocRecord>,
}

/// The records of one server and namespace, in a JSON file.
#[derive(Debug, Clone)]
pub struct SyncStore {
    path: PathBuf,
    data: StoreData,
}

impl SyncStore {
    /// Load `path` for `server` and `namespace`. A missing file is an empty store. An unreadable or
    /// unparseable one is an error: treating it as empty would let every document read as never
    /// synced, and a refresh would then overwrite local edits it can no longer see.
    pub fn load(path: &Path, server: &str, namespace: &str) -> Result<Self, String> {
        let fresh = StoreData {
            version: VERSION,
            server: server.to_string(),
            namespace: namespace.to_string(),
            docs: BTreeMap::new(),
        };
        let data = match std::fs::read_to_string(path) {
            Ok(text) => {
                let d: StoreData = serde_json::from_str(&text).map_err(|e| {
                    format!(
                        "the sync store {} is not readable JSON ({e})",
                        path.display()
                    )
                })?;
                if d.server.eq_ignore_ascii_case(server)
                    && d.namespace.eq_ignore_ascii_case(namespace)
                {
                    d
                } else {
                    // Another instance's records vouch for nothing here.
                    fresh
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => fresh,
            Err(e) => {
                return Err(format!(
                    "the sync store {} cannot be read ({e})",
                    path.display()
                ))
            }
        };
        Ok(Self {
            path: path.to_path_buf(),
            data,
        })
    }

    /// Write the store, through a temporary file so a crash never leaves half a store.
    pub fn save(&self) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text + "\n")
            .map_err(|e| format!("cannot write {}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| format!("cannot replace {}: {e}", self.path.display()))
    }

    pub fn get(&self, doc: &str) -> Option<&DocRecord> {
        self.data.docs.get(&doc_key(doc))
    }

    pub fn set(&mut self, doc: &str, record: DocRecord) {
        self.data.docs.insert(doc_key(doc), record);
    }

    pub fn docs(&self) -> impl Iterator<Item = (&String, &DocRecord)> {
        self.data.docs.iter()
    }

    /// Where the server's copy of a document goes when both sides changed: beside the store, in the
    /// folder [`conflicts_dir_name`] names after it, named after the document.
    pub fn conflict_path(&self, doc: &str) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(conflicts_dir_name(&self.path))
            .join(doc)
    }

    /// Where local edits go when IRIS's version replaced them in the file (IRIS as the truth):
    /// `<store dir>/<conflicts folder>/yours/<doc>`.
    pub fn set_aside_path(&self, doc: &str) -> PathBuf {
        self.conflict_path("yours").join(doc)
    }

    /// Write the server's text of `doc` to its [`Self::conflict_path`].
    pub fn write_conflict_copy(&self, doc: &str, text: &str) -> Result<PathBuf, String> {
        write_beside(self.conflict_path(doc), text)
    }

    /// Write local edits of `doc` to its [`Self::set_aside_path`].
    pub fn write_set_aside(&self, doc: &str, text: &str) -> Result<PathBuf, String> {
        write_beside(self.set_aside_path(doc), text)
    }
}

/// The conflicts folder that goes with a sync store, named after the store's file so that each
/// plugin's hooks and docs find it where they say: `iris-dev-sync.json` and every instance's
/// `iris-dev-sync.<instance>.json` share `iris-dev-conflicts`, and `iris-legacy-sync.json` keeps
/// `iris-legacy-conflicts`. Any other name `<stem>[.<more>].json` gets `<stem>-conflicts`.
pub fn conflicts_dir_name(store: &Path) -> String {
    let file = store
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = file.split('.').next().unwrap_or_default();
    match stem.strip_suffix("-sync") {
        Some(base) if !base.is_empty() => format!("{base}-conflicts"),
        _ if !stem.is_empty() => format!("{stem}-conflicts"),
        _ => "iris-dev-conflicts".to_string(),
    }
}

fn write_beside(p: PathBuf, text: &str) -> Result<PathBuf, String> {
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    std::fs::write(&p, text).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
    Ok(p)
}

/// IRIS as the truth, and IRIS changed under local edits: IRIS's version goes into the file and
/// the local edits beside the store, to be re-applied. Keeping the edits in the file and taking
/// IRIS's version as the base would let the next save put them over the other change, merged or
/// not; this way nobody's change is lost, and a colleague's cannot be overwritten by accident.
fn set_aside(
    store: &mut SyncStore,
    doc: &str,
    file: &Path,
    rel_path: &str,
    local_text: &str,
    server: &RemoteDoc,
) -> Result<PathBuf, String> {
    let yours = store.write_set_aside(doc, local_text)?;
    std::fs::write(file, &server.text)
        .map_err(|e| format!("cannot write IRIS's version to {}: {e}", file.display()))?;
    store.set(
        doc,
        DocRecord {
            ts: Some(server.ts.clone()),
            sha256: text_sha(&server.text),
            path: rel_path.to_string(),
        },
    );
    Ok(yours)
}

/// Document names are case-insensitive in IRIS; the extension is lower-cased too.
fn doc_key(doc: &str) -> String {
    match doc.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}.{}", ext.to_ascii_lowercase()),
        None => doc.to_string(),
    }
}

/// The text as compared: line endings as `\n`, one trailing newline. A file checked out on
/// Windows and the same lines from IRIS are the same text.
pub fn normalize(text: &str) -> String {
    let mut s = text.replace("\r\n", "\n");
    while s.ends_with("\n\n") {
        s.pop();
    }
    if !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

/// SHA-256 of the normalized text, in hex.
pub fn text_sha(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(normalize(text).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The Storage blocks of a class's lines, as (first, last) line indexes in order: each runs from a
/// `Storage <name>` line followed by `{` to the next line that is `}` alone. A Storage block holds
/// XML, whose lines never are.
fn storage_spans(lines: &[&str]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i].starts_with("Storage ") && lines.get(i + 1).map(|l| l.trim_end()) == Some("{") {
            if let Some(off) = lines[i + 2..].iter().position(|l| l.trim_end() == "}") {
                let last = i + 2 + off;
                spans.push((i, last));
                i = last + 1;
                continue;
            }
        }
        i += 1;
    }
    spans
}

/// A class file's text with its Storage blocks replaced by those of `iris_text`, the class as IRIS
/// holds it after a compile: compiling a persistent class generates its Storage block, or adds a
/// slot to it for a new property, and IRIS keeps that in the class definition. A file without it
/// loses it at its next upload, and the next compile regenerates the layout from scratch, which
/// moves the slots of data stored after a property was removed.
///
/// Only the Storage blocks change: the rest of the file stays as written (IRIS's text of the rest
/// is its own serialisation, not the developer's). `None` when nothing changes: the blocks are
/// already the same, IRIS's text has none, or the file has no closing `}` to put them before.
/// The file's line ends are kept.
pub fn with_iris_storage(local: &str, iris_text: &str) -> Option<String> {
    let eol = if local.contains("\r\n") { "\r\n" } else { "\n" };
    let (local_n, iris_n) = (normalize(local), normalize(iris_text));
    let ll: Vec<&str> = local_n.lines().collect();
    let il: Vec<&str> = iris_n.lines().collect();
    let block = |lines: &[&str], (a, b): (usize, usize)| -> Vec<String> {
        lines[a..=b]
            .iter()
            .map(|l| l.trim_end().to_string())
            .collect()
    };
    let iris_blocks: Vec<Vec<String>> = storage_spans(&il)
        .into_iter()
        .map(|s| block(&il, s))
        .collect();
    if iris_blocks.is_empty() {
        return None;
    }
    let local_spans = storage_spans(&ll);
    let local_blocks: Vec<Vec<String>> = local_spans.iter().map(|s| block(&ll, *s)).collect();
    if local_blocks == iris_blocks {
        return None;
    }
    // The file without its Storage blocks, nor the blank line before each.
    let mut kept: Vec<&str> = Vec::new();
    let mut spans = local_spans.iter().peekable();
    let mut i = 0;
    while i < ll.len() {
        if let Some(&&(first, last)) = spans.peek() {
            if i == first {
                if kept.last().is_some_and(|l| l.trim().is_empty()) {
                    kept.pop();
                }
                spans.next();
                i = last + 1;
                continue;
            }
        }
        kept.push(ll[i]);
        i += 1;
    }
    // IRIS's layout: the blocks at the end of the class, each after a blank line, and a blank
    // line before the class's closing brace.
    let close = kept.iter().rposition(|l| l.trim_end() == "}")?;
    let mut out: Vec<String> = kept[..close].iter().map(|l| l.to_string()).collect();
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    for b in iris_blocks {
        out.push(String::new());
        out.extend(b);
    }
    out.push(String::new());
    out.extend(kept[close..].iter().map(|l| l.to_string()));
    let mut text = out.join(eol);
    text.push_str(eol);
    Some(text)
}

/// A document as IRIS holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteDoc {
    pub ts: String,
    /// The lines joined with `\n`, ending with one.
    pub text: String,
}

fn remote_from_result(result: &serde_json::Value) -> Option<RemoteDoc> {
    let ts = result["ts"].as_str()?.to_string();
    let lines = result["content"].as_array()?;
    let text: Vec<&str> = lines.iter().filter_map(|l| l.as_str()).collect();
    Some(RemoteDoc {
        ts,
        text: normalize(&text.join("\n")),
    })
}

/// Read `doc` from IRIS. `Ok(None)` when IRIS answers that it does not exist (404); any other
/// failure is an error, never "absent".
pub async fn fetch_doc(
    iris: &IrisConnection,
    client: &reqwest::Client,
    doc: &str,
) -> Result<Option<RemoteDoc>, String> {
    let url = iris.versioned_ns_url(
        &iris.namespace,
        &format!("/doc/{}", urlencoding::encode(doc)),
    );
    let resp = client
        .get(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
        .map_err(|e| format!("{doc} could not be read from IRIS: {e}"))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!("{doc} could not be read from IRIS: HTTP {status}"));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("{doc}: IRIS's answer is not readable JSON ({e})"))?;
    remote_from_result(&body["result"])
        .map(Some)
        .ok_or_else(|| format!("{doc}: IRIS answered without a timestamp or text"))
}

/// What the upload is based on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Base<'a> {
    /// The IRIS version the local text started from: saved only if IRIS still holds it.
    Ts(&'a str),
    /// A document that did not exist in IRIS: saved only if it still does not.
    New,
    /// Overwrite whatever IRIS holds (the files are the truth).
    Force,
}

/// How a checked upload ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutOutcome {
    /// Stored; the timestamp IRIS gave the stored version, when it said.
    Saved { ts: Option<String> },
    /// IRIS holds another version than the one the edit was based on (409). `server` is that
    /// version, when the answer carried it.
    Conflict { server: Option<RemoteDoc> },
    /// IRIS answered and would not store it: a status error, such as a source-control hook
    /// refusing a document that is not checked out.
    Refused(String),
    /// The request did not complete, or the answer could not be read.
    Failed(String),
}

/// PUT `text` as `doc`, checked against `base`.
pub async fn put_checked(
    iris: &IrisConnection,
    client: &reqwest::Client,
    doc: &str,
    text: &str,
    base: Base<'_>,
) -> PutOutcome {
    let query = if base == Base::Force {
        "?ignoreConflict=1"
    } else {
        ""
    };
    let url = iris.versioned_ns_url(
        &iris.namespace,
        &format!("/doc/{}{query}", urlencoding::encode(doc)),
    );
    let lines: Vec<&str> = text.lines().collect();
    let mut req = client
        .put(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .json(&serde_json::json!({"enc": false, "content": lines}));
    if let Base::Ts(ts) = base {
        req = req.header("If-None-Match", ts);
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => return PutOutcome::Failed(format!("the upload did not reach IRIS: {e}")),
    };
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    if status == reqwest::StatusCode::CONFLICT {
        return PutOutcome::Conflict {
            server: remote_from_result(&body["result"]),
        };
    }
    if !status.is_success() {
        let hint = match status.as_u16() {
            401 | 403 => " (credentials rejected)",
            404 => " (check the namespace)",
            503 => " (IRIS declined to serve: licence or service limit)",
            _ => "",
        };
        return PutOutcome::Failed(format!("the upload was refused: HTTP {status}{hint}"));
    }
    if body.is_null() {
        return PutOutcome::Failed(format!(
            "IRIS answered HTTP {status} without a readable body, so whether it stored the \
             document is unknown"
        ));
    }
    // A refusal can arrive as HTTP 200 with `status.errors` empty and the reason in
    // `result.status`: a source-control hook's OnBeforeSave does exactly that (measured on IRIS
    // 2026.1). The classifier iris_doc uses reads both channels (#566).
    match crate::tools::doc::classify_document_write(&body) {
        crate::tools::doc::DocumentWrite::Stored => PutOutcome::Saved {
            ts: body["result"]["ts"]
                .as_str()
                .filter(|t| !t.is_empty())
                .map(str::to_string),
        },
        crate::tools::doc::DocumentWrite::Refused(msg) => PutOutcome::Refused(msg),
        crate::tools::doc::DocumentWrite::Unreported => PutOutcome::Failed(
            "IRIS answered the upload with no outcome at all (no error, no result status), so \
             whether it stored the document is unknown"
                .to_string(),
        ),
    }
}

/// Which side holds the truth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Truth {
    /// The namespace (no source control, server-side hooks, CCR): the local file is a copy, and a
    /// save never overwrites a version saved in IRIS since the copy was taken.
    Iris,
    /// The local files (git on the client): an upload may overwrite IRIS, except a version someone
    /// changed in IRIS since this copy last uploaded it.
    Files,
}

/// The local copy of one document: the file, how the store names it, and its text (absent for a
/// file that does not exist yet).
#[derive(Debug, Clone, Copy)]
pub struct LocalCopy<'a> {
    pub file: &'a Path,
    pub rel_path: &'a str,
    pub text: Option<&'a str>,
}

/// How a synced save ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Stored. `rewritten`: IRIS stored a different text (a source-control hook changed it) and
    /// the local file now holds IRIS's version.
    Saved { rewritten: bool },
    /// Files as the truth: IRIS changed since this copy last uploaded it. Nothing was stored; the
    /// edit stays in the file, the server's text is at `server_copy`, and the record names the
    /// server's version, so saving again (the user's decision) overwrites it.
    Conflict { server_copy: PathBuf },
    /// IRIS as the truth: IRIS changed since the version this edit started from. Nothing was
    /// stored; the file now holds IRIS's version and the edit is at `yours`, to be re-applied.
    SetAside { yours: PathBuf },
    /// IRIS answered and would not store it.
    Refused(String),
    /// The outcome is unknown.
    Failed(String),
}

/// After an edit: save the local text as `doc`, checked against the record, and record the result.
/// The local file is rewritten when IRIS stored something else.
pub async fn save_synced(
    iris: &IrisConnection,
    client: &reqwest::Client,
    store: &mut SyncStore,
    doc: &str,
    local: LocalCopy<'_>,
    truth: Truth,
) -> SaveOutcome {
    let (file, rel_path) = (local.file, local.rel_path);
    let Some(local_text) = local.text else {
        return SaveOutcome::Failed(format!("{doc}: there is no local text to save"));
    };
    let record = store.get(doc).cloned();
    let base_ts = record.as_ref().and_then(|r| r.ts.clone());
    let base = match (&record, &base_ts, truth) {
        (_, Some(ts), _) => Base::Ts(ts),
        (Some(_), None, _) => Base::New,
        (None, None, Truth::Files) => Base::Force,
        // A copy never synced from IRIS (no pre-edit refresh ran): whatever IRIS holds, this edit
        // was not based on it. A new document is the one case that is safe.
        (None, None, Truth::Iris) => Base::New,
    };
    match put_checked(iris, client, doc, local_text, base).await {
        PutOutcome::Saved { ts } => {
            // Read back what IRIS stored: a source-control hook may have changed it (CCR inserts
            // `SrcVer`), and its timestamp is the base of the next save.
            let (stored_ts, stored_text) = match fetch_doc(iris, client, doc).await {
                Ok(Some(r)) => (Some(r.ts), Some(r.text)),
                _ => (ts, None),
            };
            // Belt and braces: a save that happened moves the version. If IRIS still holds the
            // version this edit started from, nothing was stored, whatever the answer said, and
            // the read-back text is the OLD one: taking it for a hook's rewrite would put it over
            // the edit.
            if base_ts.is_some() && stored_ts == base_ts {
                return SaveOutcome::Failed(format!(
                    "IRIS reported {doc} saved, but still holds the version this edit started \
                     from: treat the edit as not saved"
                ));
            }
            let mut rewritten = false;
            let mut sha = text_sha(local_text);
            if truth == Truth::Iris {
                if let Some(text) = &stored_text {
                    if *text != normalize(local_text) {
                        if let Err(e) = std::fs::write(file, text) {
                            return SaveOutcome::Failed(format!(
                                "{doc} was saved, but IRIS changed its text and the local file \
                                 could not be updated ({e}): read it from IRIS before editing again"
                            ));
                        }
                        rewritten = true;
                        sha = text_sha(text);
                    }
                }
            }
            store.set(
                doc,
                DocRecord {
                    ts: stored_ts,
                    sha256: sha,
                    path: rel_path.to_string(),
                },
            );
            SaveOutcome::Saved { rewritten }
        }
        PutOutcome::Conflict { server } => {
            let server = match server {
                Some(s) => s,
                None => match fetch_doc(iris, client, doc).await {
                    Ok(Some(s)) => s,
                    Ok(None) => {
                        return SaveOutcome::Failed(format!(
                            "IRIS refused {doc} as changed, and then reported it absent"
                        ))
                    }
                    Err(e) => return SaveOutcome::Failed(e),
                },
            };
            if truth == Truth::Iris {
                return match set_aside(store, doc, file, rel_path, local_text, &server) {
                    Ok(yours) => SaveOutcome::SetAside { yours },
                    Err(e) => SaveOutcome::Failed(e),
                };
            }
            let server_copy = match store.write_conflict_copy(doc, &server.text) {
                Ok(p) => p,
                Err(e) => return SaveOutcome::Failed(e),
            };
            // The local edits are not in IRIS; keep their hash out of the record, so a refresh
            // never overwrites them, and take the server's timestamp as the base of the next save.
            let sha = record
                .as_ref()
                .map(|r| r.sha256.clone())
                .unwrap_or_default();
            store.set(
                doc,
                DocRecord {
                    ts: Some(server.ts),
                    sha256: sha,
                    path: rel_path.to_string(),
                },
            );
            SaveOutcome::Conflict { server_copy }
        }
        PutOutcome::Refused(msg) => SaveOutcome::Refused(msg),
        PutOutcome::Failed(msg) => SaveOutcome::Failed(msg),
    }
}

/// The class as IRIS holds it after a clean compile, and the file brought in line with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AfterCompile {
    /// IRIS's version after the compile: its timestamp is the base of the next checked save.
    pub remote: RemoteDoc,
    /// The file's text now.
    pub text: String,
    /// Whether the file was rewritten.
    pub rewritten: bool,
}

/// After a clean compile of `doc`: read what IRIS holds, and bring `file` in line with it.
///
/// A compile changes the class IRIS holds: for a persistent class it generates the Storage block,
/// or adds a slot to it for a new property, and that moves the document's timestamp. Measured on
/// IRIS 2026.1: a class saved at ts T, then compiled, reads back with a Storage block at a later
/// ts, and a save checked against T answers 409. So a save recorded before the compile made the
/// next edit of every persistent class a conflict that was not one, and the file never had the
/// Storage block that belongs in it.
///
/// `truth`: `None` for a save without a store (the file is the truth, no record to keep),
/// `Files` (client): only the Storage blocks change, see [`with_iris_storage`]; `Iris` (server,
/// none): the file gets IRIS's text, as after a save. A routine is read but never rewritten
/// without IRIS as the truth.
pub async fn after_compile(
    iris: &IrisConnection,
    client: &reqwest::Client,
    doc: &str,
    file: &Path,
    truth: Option<Truth>,
) -> Result<AfterCompile, String> {
    let remote = fetch_doc(iris, client, doc)
        .await?
        .ok_or_else(|| format!("IRIS reported {doc} absent right after compiling it"))?;
    let current = std::fs::read_to_string(file)
        .map_err(|e| format!("{} could not be read again ({e})", file.display()))?;
    let is_class = doc.to_ascii_lowercase().ends_with(".cls");
    let new_text = match truth {
        Some(Truth::Iris) => (normalize(&current) != remote.text).then(|| remote.text.clone()),
        _ if is_class => with_iris_storage(&current, &remote.text),
        _ => None,
    };
    match new_text {
        Some(text) => {
            std::fs::write(file, &text).map_err(|e| {
                format!(
                    "IRIS's compiled version of {doc} could not be written to {} ({e})",
                    file.display()
                )
            })?;
            Ok(AfterCompile {
                remote,
                text,
                rewritten: true,
            })
        }
        None => Ok(AfterCompile {
            remote,
            text: current,
            rewritten: false,
        }),
    }
}

/// What to do before an edit, when IRIS holds the truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreEdit {
    /// The local copy is IRIS's current version (or a new document): edit it.
    Proceed,
    /// The local file now holds IRIS's current version; the edit must be redone on it.
    Refreshed { why: String },
    /// Both changed: the local edits are not in IRIS, and IRIS changed too. The file now holds
    /// IRIS's version and the local edits are at `yours`, to be re-applied.
    SetAside { yours: PathBuf },
    /// Nothing could be established; the edit should not start on this copy.
    Unknown(String),
}

/// Before an edit of `doc`, make sure the local copy is the version IRIS holds.
pub async fn refresh_before_edit(
    iris: &IrisConnection,
    client: &reqwest::Client,
    store: &mut SyncStore,
    doc: &str,
    local: LocalCopy<'_>,
) -> PreEdit {
    let (file, rel_path, local_text) = (local.file, local.rel_path, local.text);
    let record = store.get(doc).cloned();
    let server = match fetch_doc(iris, client, doc).await {
        Ok(s) => s,
        Err(e) => {
            return PreEdit::Unknown(format!(
                "{e}. With IRIS as the truth, an edit starts from the version IRIS holds, so the \
                 local copy may be stale: check the connection (check_config), then edit again."
            ))
        }
    };
    let Some(server) = server else {
        if record.as_ref().and_then(|r| r.ts.as_ref()).is_some() {
            return PreEdit::Unknown(format!(
                "{doc} no longer exists in IRIS: it was deleted there after this copy was taken. \
                 Ask the user before creating it again."
            ));
        }
        // A new document: nothing to compare against yet.
        store.set(
            doc,
            DocRecord {
                ts: None,
                sha256: local_text.map(text_sha).unwrap_or_default(),
                path: rel_path.to_string(),
            },
        );
        return PreEdit::Proceed;
    };
    let record_ts = record.as_ref().and_then(|r| r.ts.clone());
    if record_ts.as_deref() == Some(server.ts.as_str()) {
        return PreEdit::Proceed;
    }
    let record_it = |store: &mut SyncStore, sha: String| {
        store.set(
            doc,
            DocRecord {
                ts: Some(server.ts.clone()),
                sha256: sha,
                path: rel_path.to_string(),
            },
        );
    };
    let write_server = |why: String| -> PreEdit {
        match std::fs::write(file, &server.text) {
            Ok(()) => PreEdit::Refreshed { why },
            Err(e) => PreEdit::Unknown(format!(
                "{doc} changed in IRIS and the local copy could not be refreshed ({e})"
            )),
        }
    };
    match local_text {
        None => {
            record_it(store, text_sha(&server.text));
            write_server(format!(
                "{doc} already exists in IRIS: the file now holds IRIS's version. Read it and edit \
                 it, rather than writing a new one over it."
            ))
        }
        Some(local) if normalize(local) == server.text => {
            record_it(store, text_sha(local));
            PreEdit::Proceed
        }
        Some(local) => {
            let unsynced = record
                .as_ref()
                .is_some_and(|r| !r.sha256.is_empty() && r.sha256 != text_sha(local));
            if unsynced {
                match set_aside(store, doc, file, rel_path, local, &server) {
                    Ok(yours) => PreEdit::SetAside { yours },
                    Err(e) => PreEdit::Unknown(e),
                }
            } else {
                record_it(store, text_sha(&server.text));
                write_server(format!(
                    "{doc} changed in IRIS since this copy was taken{}: the file now holds IRIS's \
                     version. Read it again, then redo the edit on it.",
                    match record_ts {
                        Some(old) => format!(" ({old} -> {})", server.ts),
                        None => String::new(),
                    }
                ))
            }
        }
    }
}

/// What a bulk sync did, or would do with `check_only`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    /// Documents listed in IRIS that the scope selected.
    pub listed: usize,
    /// New local copies written.
    pub written: Vec<String>,
    /// Local copies replaced by a newer IRIS version (they had no local edits).
    pub updated: Vec<String>,
    /// The local file differed from IRIS's version (edits not in IRIS, or a file this store never
    /// wrote): the file now holds IRIS's version, and the local text is beside the store
    /// (`iris-legacy-conflicts/yours/`). With `check_only`, a file this store never wrote counts
    /// here: whether it differs is known only on a real sync.
    pub set_aside: Vec<String>,
    /// Recorded here and no longer listed in IRIS. Reported only: nothing is deleted.
    pub deleted_in_iris: Vec<String>,
    /// Listed, but IRIS has no source to give (a deployed routine answers 404). Skipped.
    pub without_source: Vec<String>,
    pub unchanged: usize,
    pub check_only: bool,
}

/// One listed document: name and IRIS timestamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub ts: String,
}

/// The listings that hold ObjectScript source. `/docnames/MAC` answers 400; routines are listed by
/// type under RTN (measured on IRIS 2026.1, IRIS 2018.1 and Caché 2018.1).
const LISTINGS: &[&str] = &["CLS", "RTN/mac", "RTN/inc", "RTN/int"];

/// The namespace's source documents: not system (`%`), not generated. `upd` is NOT a filter: it
/// reads false for a routine saved a moment ago and true once compiled (measured on IRIS 2026.1 and
/// 2018.1), so it says nothing about who owns the document.
pub async fn list_documents(
    iris: &IrisConnection,
    client: &reqwest::Client,
) -> Result<Vec<Listed>, String> {
    let mut out = Vec::new();
    for listing in LISTINGS {
        let url = iris.versioned_ns_url(&iris.namespace, &format!("/docnames/{listing}"));
        let resp = client
            .get(&url)
            .basic_auth(&iris.username, Some(&iris.password))
            .send()
            .await
            .map_err(|e| format!("the {listing} listing did not reach IRIS: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "the {listing} listing was refused: HTTP {}",
                resp.status()
            ));
        }
        let body: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("the {listing} listing is not readable JSON ({e})"))?;
        let items = body["result"]["content"]
            .as_array()
            .ok_or_else(|| format!("the {listing} listing carried no list"))?;
        for d in items {
            let (Some(name), Some(ts)) = (d["name"].as_str(), d["ts"].as_str()) else {
                continue;
            };
            if name.starts_with('%') || d["gen"].as_bool() == Some(true) {
                continue;
            }
            out.push(Listed {
                name: name.to_string(),
                ts: ts.to_string(),
            });
        }
    }
    Ok(out)
}

/// Where a document's copy goes when it has none yet: classes by package folder
/// (`Pkg.Sub.Name.cls` -> `dir/Pkg/Sub/Name.cls`), routines flat (`dir/NAME.mac`).
pub fn default_path(dir: &str, doc: &str) -> String {
    let dir = dir.trim_end_matches('/');
    match doc.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("cls") => {
            format!("{dir}/{}.cls", stem.replace('.', "/"))
        }
        _ => format!("{dir}/{doc}"),
    }
}

/// What a sync leaves out unless asked for: the packages and routines of the InterSystems libraries
/// an interoperability or health namespace maps in (they list without a `%`).
pub const LIBRARY_EXCLUDES: &[&str] = &[
    "Ens*",
    "HS.*",
    "HSMOD.*",
    "HSFHIR*",
    "CSPX.*",
    "INFORMATION.*",
    "SchemaMap.*",
];

/// A scope pattern over document names: `*` any run, `?` one character, case ignored. No patterns
/// selects everything.
pub fn in_scope(patterns: &[String], name: &str) -> bool {
    fn matches(p: &[u8], n: &[u8]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some(b'*'), _) => matches(&p[1..], n) || (!n.is_empty() && matches(p, &n[1..])),
            (Some(b'?'), Some(_)) => matches(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => matches(&p[1..], &n[1..]),
            _ => false,
        }
    }
    patterns.is_empty()
        || patterns
            .iter()
            .any(|p| matches(p.as_bytes(), name.as_bytes()))
}

/// Which documents a sync covers.
#[derive(Debug, Clone, Default)]
pub struct SyncScope {
    /// Included when any matches; none means every document.
    pub include: Vec<String>,
    /// Left out when any matches, after `include`.
    pub exclude: Vec<String>,
    /// Also leave out [`LIBRARY_EXCLUDES`].
    pub skip_libraries: bool,
}

impl SyncScope {
    pub fn selects(&self, name: &str) -> bool {
        in_scope(&self.include, name)
            && !(self.skip_libraries
                && LIBRARY_EXCLUDES
                    .iter()
                    .any(|p| in_scope(&[p.to_string()], name)))
            && !(!self.exclude.is_empty() && in_scope(&self.exclude, name))
    }
}

/// Bring the local copies under `root/dir` in step with IRIS, for the documents in scope. Only the
/// documents whose IRIS timestamp moved are read. Local text is never lost: a copy that differs
/// from IRIS gets IRIS's version, and its text goes beside the store. With `check_only`, nothing is read or written beyond the
/// listings, and the report says what a sync would do.
pub async fn sync_dir(
    iris: &IrisConnection,
    client: &reqwest::Client,
    store: &mut SyncStore,
    root: &Path,
    dir: &str,
    scope: &SyncScope,
    check_only: bool,
) -> Result<SyncReport, String> {
    let listed: Vec<Listed> = list_documents(iris, client)
        .await?
        .into_iter()
        .filter(|d| scope.selects(&d.name))
        .collect();
    let mut report = SyncReport {
        listed: listed.len(),
        check_only,
        ..Default::default()
    };
    for d in &listed {
        let record = store.get(&d.name).cloned();
        let rel = record
            .as_ref()
            .map(|r| r.path.clone())
            .unwrap_or_else(|| default_path(dir, &d.name));
        let abs = root.join(&rel);
        let exists = abs.exists();
        if exists && record.as_ref().and_then(|r| r.ts.as_deref()) == Some(d.ts.as_str()) {
            report.unchanged += 1;
            continue;
        }
        let local = if exists {
            Some(
                std::fs::read_to_string(&abs)
                    .map_err(|e| format!("{} could not be read ({e})", abs.display()))?,
            )
        } else {
            None
        };
        let local_edited = match (&record, &local) {
            (Some(r), Some(l)) => !r.sha256.is_empty() && r.sha256 != text_sha(l),
            _ => false,
        };
        if check_only {
            match (&local, local_edited) {
                (None, _) => report.written.push(d.name.clone()),
                (Some(_), true) => report.set_aside.push(d.name.clone()),
                (Some(_), false) if record.is_none() => report.set_aside.push(d.name.clone()),
                (Some(_), false) => report.updated.push(d.name.clone()),
            }
            continue;
        }
        let Some(server) = fetch_doc(iris, client, &d.name).await? else {
            report.without_source.push(d.name.clone());
            continue;
        };
        let record_server = |store: &mut SyncStore, sha: String| {
            store.set(
                &d.name,
                DocRecord {
                    ts: Some(server.ts.clone()),
                    sha256: sha,
                    path: rel.clone(),
                },
            );
        };
        match local {
            None => {
                if let Some(parent) = abs.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                }
                std::fs::write(&abs, &server.text)
                    .map_err(|e| format!("cannot write {}: {e}", abs.display()))?;
                record_server(store, text_sha(&server.text));
                report.written.push(d.name.clone());
            }
            Some(l) if normalize(&l) == server.text => {
                record_server(store, text_sha(&l));
                report.unchanged += 1;
            }
            // Local edits, or a file this store never wrote (the first sync over an existing copy):
            // IRIS is the truth, so its version goes into the file, and the local text beside it.
            Some(l) if local_edited || record.is_none() => {
                set_aside(store, &d.name, &abs, &rel, &l, &server)?;
                report.set_aside.push(d.name.clone());
            }
            Some(_) => {
                std::fs::write(&abs, &server.text)
                    .map_err(|e| format!("cannot write {}: {e}", abs.display()))?;
                record_server(store, text_sha(&server.text));
                report.updated.push(d.name.clone());
            }
        }
    }
    let listed_names: std::collections::BTreeSet<String> =
        listed.iter().map(|d| doc_key(&d.name)).collect();
    report.deleted_in_iris = store
        .docs()
        .filter(|(name, r)| {
            r.ts.is_some() && scope.selects(name) && !listed_names.contains(name.as_str())
        })
        .map(|(name, _)| name.clone())
        .collect();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_text_ignores_line_endings_and_trailing_blank_lines() {
        assert_eq!(normalize("A\r\nB"), "A\nB\n");
        assert_eq!(normalize("A\nB\n\n\n"), "A\nB\n");
        assert_eq!(text_sha("A\r\nB"), text_sha("A\nB\n"));
        assert_ne!(text_sha("A\nB\n"), text_sha("A\nC\n"));
    }

    #[test]
    fn a_store_is_per_server_and_namespace_and_survives_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude/iris-legacy-sync.json");
        let mut s = SyncStore::load(&path, "http://h:1", "APP").expect("missing = empty");
        assert!(s.get("A.mac").is_none());
        s.set(
            "A.MAC",
            DocRecord {
                ts: Some("2026-12-11 10:00:00.000".into()),
                sha256: text_sha("x"),
                path: "src/A.mac".into(),
            },
        );
        s.save().unwrap();
        let again = SyncStore::load(&path, "http://h:1", "app").unwrap();
        assert_eq!(
            again.get("A.mac").map(|r| r.path.as_str()),
            Some("src/A.mac"),
            "names and namespaces ignore case"
        );
        let other = SyncStore::load(&path, "http://h:1", "OTHER").unwrap();
        assert!(
            other.get("A.mac").is_none(),
            "another namespace's records vouch for nothing"
        );
    }

    #[test]
    fn an_unreadable_store_is_an_error_not_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.json");
        std::fs::write(&path, "{not json").unwrap();
        let e = SyncStore::load(&path, "http://h:1", "APP").unwrap_err();
        assert!(e.contains("not readable JSON"), "{e}");
    }

    #[test]
    fn a_conflict_copy_goes_beside_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let s = SyncStore::load(&dir.path().join(".claude/iris-dev-sync.json"), "h", "N").unwrap();
        let p = s.write_conflict_copy("A.mac", "ROUTINE A\n").unwrap();
        assert!(
            p.ends_with(".claude/iris-dev-conflicts/A.mac"),
            "{}",
            p.display()
        );
        assert_eq!(std::fs::read_to_string(p).unwrap(), "ROUTINE A\n");
        let y = s.write_set_aside("A.mac", "mine\n").unwrap();
        assert!(
            y.ends_with(".claude/iris-dev-conflicts/yours/A.mac"),
            "{}",
            y.display()
        );
    }

    /// The folder each plugin's hooks and docs name (iris-dev's CLAUDE.md block and .gitignore say
    /// `.claude/iris-dev-conflicts/`; a campaign run found the copies under iris-legacy-conflicts).
    #[test]
    fn the_conflicts_folder_is_named_after_the_store() {
        for (store, want) in [
            ("iris-dev-sync.json", "iris-dev-conflicts"),
            ("iris-dev-sync.oms.json", "iris-dev-conflicts"),
            ("iris-dev-sync.int.json", "iris-dev-conflicts"),
            ("iris-legacy-sync.json", "iris-legacy-conflicts"),
            ("s.json", "s-conflicts"),
        ] {
            let got = conflicts_dir_name(Path::new(".claude").join(store).as_path());
            assert_eq!(got, want, "{store}");
        }
    }

    // ── against a mock Atelier ───────────────────────────────────────────────────────────────
    mod atelier {
        use super::super::*;
        use crate::iris::connection::DiscoverySource;
        use wiremock::matchers::{header, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        const DOC: &str = "DEMO.mac";
        const P: &str = "/api/atelier/v1/USER/doc/DEMO.mac";

        fn conn(server: &MockServer) -> IrisConnection {
            IrisConnection::new(
                server.uri(),
                "USER",
                "_SYSTEM",
                "SYS",
                DiscoverySource::ExplicitFlag,
            )
        }

        fn doc_body(ts: &str, lines: &[&str]) -> serde_json::Value {
            serde_json::json!({"status": {"errors": []}, "console": [],
                "result": {"name": DOC, "ts": ts, "content": lines, "status": ""}})
        }

        async fn serve_get(server: &MockServer, ts: &str, lines: &[&str]) {
            Mock::given(method("GET"))
                .and(path(P))
                .respond_with(ResponseTemplate::new(200).set_body_json(doc_body(ts, lines)))
                .mount(server)
                .await;
        }

        struct Fixture {
            _dir: tempfile::TempDir,
            file: PathBuf,
            store: SyncStore,
        }

        fn fixture(local: Option<&str>, record: Option<(&str, &str)>) -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("DEMO.mac");
            if let Some(t) = local {
                std::fs::write(&file, t).unwrap();
            }
            let mut store =
                SyncStore::load(&dir.path().join(".claude/sync.json"), "h", "USER").unwrap();
            if let Some((ts, synced_text)) = record {
                store.set(
                    DOC,
                    DocRecord {
                        ts: Some(ts.into()),
                        sha256: text_sha(synced_text),
                        path: "DEMO.mac".into(),
                    },
                );
            }
            Fixture {
                _dir: dir,
                file,
                store,
            }
        }

        fn local<'a>(file: &'a Path, text: Option<&'a str>) -> LocalCopy<'a> {
            LocalCopy {
                file,
                rel_path: "DEMO.mac",
                text,
            }
        }

        #[tokio::test]
        async fn a_current_copy_is_edited_as_it_is() {
            let server = MockServer::start().await;
            serve_get(&server, "T1", &["ROUTINE DEMO", " quit"]).await;
            let mut f = fixture(
                Some("ROUTINE DEMO\n quit\n"),
                Some(("T1", "ROUTINE DEMO\n quit\n")),
            );
            let r = refresh_before_edit(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some("ROUTINE DEMO\n quit\n")),
            )
            .await;
            assert_eq!(r, PreEdit::Proceed);
        }

        #[tokio::test]
        async fn a_copy_iris_changed_is_refreshed_and_the_edit_redone() {
            let server = MockServer::start().await;
            serve_get(&server, "T2", &["ROUTINE DEMO", " write 2", " quit"]).await;
            let old = "ROUTINE DEMO\n quit\n";
            let mut f = fixture(Some(old), Some(("T1", old)));
            let r = refresh_before_edit(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(old)),
            )
            .await;
            assert!(matches!(r, PreEdit::Refreshed { .. }), "{r:?}");
            assert!(std::fs::read_to_string(&f.file)
                .unwrap()
                .contains("write 2"));
            assert_eq!(f.store.get(DOC).unwrap().ts.as_deref(), Some("T2"));
        }

        #[tokio::test]
        async fn local_edits_and_a_change_in_iris_set_the_edits_aside() {
            let server = MockServer::start().await;
            serve_get(
                &server,
                "T2",
                &["ROUTINE DEMO", " write \"theirs\"", " quit"],
            )
            .await;
            let synced = "ROUTINE DEMO\n quit\n";
            let mine = "ROUTINE DEMO\n write \"mine\"\n quit\n";
            let mut f = fixture(Some(mine), Some(("T1", synced)));
            let r = refresh_before_edit(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(mine)),
            )
            .await;
            let PreEdit::SetAside { yours } = r else {
                panic!("{r:?}")
            };
            assert_eq!(
                std::fs::read_to_string(&yours).unwrap(),
                mine,
                "the local edits are kept"
            );
            assert!(
                std::fs::read_to_string(&f.file).unwrap().contains("theirs"),
                "the file is IRIS's"
            );
            let rec = f.store.get(DOC).unwrap();
            assert_eq!(rec.ts.as_deref(), Some("T2"));
            assert_eq!(
                rec.sha256,
                text_sha("ROUTINE DEMO\n write \"theirs\"\n quit\n"),
                "the record is the file now: nothing unmerged can be saved over IRIS"
            );
        }

        #[tokio::test]
        async fn a_new_document_proceeds() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(P))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            let mut f = fixture(None, None);
            let r = refresh_before_edit(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, None),
            )
            .await;
            assert_eq!(r, PreEdit::Proceed);
            assert_eq!(f.store.get(DOC).unwrap().ts, None);
        }

        #[tokio::test]
        async fn a_save_is_checked_and_what_a_hook_changed_comes_back() {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path(P))
                .and(header("If-None-Match", "T1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(doc_body("T2", &[])))
                .expect(1)
                .mount(&server)
                .await;
            // The source-control hook added a line on save.
            serve_get(
                &server,
                "T2",
                &["ROUTINE DEMO", " ; $Id$", " write 1", " quit"],
            )
            .await;
            let mine = "ROUTINE DEMO\n write 1\n quit\n";
            let mut f = fixture(Some(mine), Some(("T1", "ROUTINE DEMO\n quit\n")));
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(mine)),
                Truth::Iris,
            )
            .await;
            assert_eq!(r, SaveOutcome::Saved { rewritten: true });
            assert!(std::fs::read_to_string(&f.file).unwrap().contains("$Id$"));
            assert_eq!(f.store.get(DOC).unwrap().ts.as_deref(), Some("T2"));
        }

        #[tokio::test]
        async fn a_save_over_a_newer_version_sets_the_edit_aside_when_iris_is_the_truth() {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path(P))
                .respond_with(
                    ResponseTemplate::new(409)
                        .set_body_json(doc_body("T9", &["ROUTINE DEMO", " write \"theirs\""])),
                )
                .mount(&server)
                .await;
            let mine = "ROUTINE DEMO\n write \"mine\"\n";
            let mut f = fixture(Some(mine), Some(("T1", "ROUTINE DEMO\n")));
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(mine)),
                Truth::Iris,
            )
            .await;
            let SaveOutcome::SetAside { yours } = r else {
                panic!("{r:?}")
            };
            assert_eq!(std::fs::read_to_string(yours).unwrap(), mine);
            assert!(std::fs::read_to_string(&f.file).unwrap().contains("theirs"));
            assert_eq!(f.store.get(DOC).unwrap().ts.as_deref(), Some("T9"));
        }

        #[tokio::test]
        async fn a_save_over_a_newer_version_keeps_the_edit_and_shows_theirs_when_files_are_the_truth(
        ) {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path(P))
                .respond_with(
                    ResponseTemplate::new(409)
                        .set_body_json(doc_body("T9", &["ROUTINE DEMO", " write \"theirs\""])),
                )
                .mount(&server)
                .await;
            let mine = "ROUTINE DEMO\n write \"mine\"\n";
            let mut f = fixture(Some(mine), Some(("T1", "ROUTINE DEMO\n")));
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(mine)),
                Truth::Files,
            )
            .await;
            let SaveOutcome::Conflict { server_copy } = r else {
                panic!("{r:?}")
            };
            assert!(std::fs::read_to_string(server_copy)
                .unwrap()
                .contains("theirs"));
            assert_eq!(
                std::fs::read_to_string(&f.file).unwrap(),
                mine,
                "the file is the truth"
            );
            assert_eq!(
                f.store.get(DOC).unwrap().ts.as_deref(),
                Some("T9"),
                "saving again is the user's decision to overwrite"
            );
        }

        #[tokio::test]
        async fn files_as_the_truth_overwrite_on_the_first_upload_only() {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path(P))
                .and(query_param("ignoreConflict", "1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(doc_body("T5", &[])))
                .expect(1)
                .mount(&server)
                .await;
            serve_get(&server, "T5", &["ROUTINE DEMO"]).await;
            let mut f = fixture(Some("ROUTINE DEMO\n"), None);
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some("ROUTINE DEMO\n")),
                Truth::Files,
            )
            .await;
            assert_eq!(r, SaveOutcome::Saved { rewritten: false });
            assert_eq!(
                f.store.get(DOC).unwrap().ts.as_deref(),
                Some("T5"),
                "the next one is checked"
            );
        }

        #[tokio::test]
        async fn a_source_control_hook_refusal_leaves_the_file_and_the_record_alone() {
            // As IRIS 2026.1 answered a refusing OnBeforeSave: HTTP 200, `status.errors` empty.
            let server = MockServer::start().await;
            let refusal = "ERROR #5001: probe hook: DEMO.MAC is not checked out";
            Mock::given(method("PUT"))
                .and(path(P))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": [], "summary": ""}, "console": ["", refusal],
                    "result": {"name": DOC, "ts": "", "content": "", "status": refusal}})))
                .mount(&server)
                .await;
            serve_get(&server, "T1", &["ROUTINE DEMO"]).await;
            let mine = "ROUTINE DEMO\n write \"mine\"\n";
            let mut f = fixture(Some(mine), Some(("T1", "ROUTINE DEMO\n")));
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(mine)),
                Truth::Iris,
            )
            .await;
            assert_eq!(r, SaveOutcome::Refused(refusal.into()));
            assert_eq!(
                std::fs::read_to_string(&f.file).unwrap(),
                mine,
                "the edit is never overwritten"
            );
            assert_eq!(f.store.get(DOC).unwrap().ts.as_deref(), Some("T1"));
        }

        #[tokio::test]
        async fn a_save_that_did_not_move_the_version_is_not_taken_for_a_rewrite() {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path(P))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"status": {"errors": []}, "result": {"status": "", "ts": ""}}),
                ))
                .mount(&server)
                .await;
            // IRIS still holds the version the edit started from.
            serve_get(&server, "T1", &["ROUTINE DEMO"]).await;
            let mine = "ROUTINE DEMO\n write \"mine\"\n";
            let mut f = fixture(Some(mine), Some(("T1", "ROUTINE DEMO\n")));
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some(mine)),
                Truth::Iris,
            )
            .await;
            assert!(
                matches!(r, SaveOutcome::Failed(ref m) if m.contains("not saved")),
                "{r:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&f.file).unwrap(),
                mine,
                "the edit is never overwritten"
            );
        }

        #[tokio::test]
        async fn a_hook_refusal_is_reported_and_nothing_is_recorded() {
            let server = MockServer::start().await;
            Mock::given(method("PUT"))
                .and(path(P))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": [{"error": "ERROR #5865: not checked out"}]},
                    "result": {}})))
                .mount(&server)
                .await;
            let mut f = fixture(Some("ROUTINE DEMO\n"), Some(("T1", "ROUTINE DEMO\n")));
            let r = save_synced(
                &conn(&server),
                &reqwest::Client::new(),
                &mut f.store,
                DOC,
                local(&f.file, Some("ROUTINE DEMO\n write 1\n")),
                Truth::Iris,
            )
            .await;
            assert_eq!(
                r,
                SaveOutcome::Refused("ERROR #5865: not checked out".into())
            );
            assert_eq!(f.store.get(DOC).unwrap().ts.as_deref(), Some("T1"));
        }
    }

    #[test]
    fn scope_and_default_paths() {
        assert!(
            in_scope(&[], "Any.Thing.cls"),
            "no pattern selects everything"
        );
        let scope = vec!["DEMO*.mac".to_string(), "App.*.cls".to_string()];
        assert!(in_scope(&scope, "demostk.MAC"));
        assert!(in_scope(&scope, "App.Sub.Item.cls"));
        assert!(!in_scope(&scope, "Other.cls"));
        assert!(in_scope(&["A?C.int".to_string()], "ABC.int"));
        assert_eq!(
            default_path("src", "App.Sub.Item.cls"),
            "src/App/Sub/Item.cls"
        );
        assert_eq!(default_path("src/", "DEMO.STK.mac"), "src/DEMO.STK.mac");
    }

    mod bulk {
        use super::super::*;
        use crate::iris::connection::DiscoverySource;
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        async fn listing(server: &MockServer, route: &str, items: serde_json::Value) {
            Mock::given(method("GET"))
                .and(path(format!("/api/atelier/v1/USER/docnames/{route}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"status": {"errors": []}, "result": {"content": items}}),
                ))
                .mount(server)
                .await;
        }

        async fn doc(server: &MockServer, name: &str, ts: &str, lines: &[&str]) {
            Mock::given(method("GET"))
                .and(path(format!("/api/atelier/v1/USER/doc/{name}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": []}, "result": {"name": name, "ts": ts, "content": lines}
                })))
                .mount(server)
                .await;
        }

        #[tokio::test]
        async fn a_sync_writes_new_copies_refreshes_clean_ones_and_never_overwrites_edits() {
            let server = MockServer::start().await;
            listing(
                &server,
                "CLS",
                serde_json::json!([
                    {"name": "App.Item.cls", "ts": "T1", "upd": true, "gen": false},
                    {"name": "%Lib.Sys.cls", "ts": "T1", "upd": true, "gen": false},
                    {"name": "App.Gen.cls", "ts": "T1", "upd": true, "gen": true}
                ]),
            )
            .await;
            listing(
                &server,
                "RTN/mac",
                serde_json::json!([
                    {"name": "CLEAN.mac", "ts": "T2", "upd": true, "gen": false},
                    {"name": "EDITED.mac", "ts": "T2", "upd": true, "gen": false},
                    {"name": "EnsJob.mac", "ts": "T0", "upd": false, "gen": false},
                {"name": "DEPLOYED.mac", "ts": "T3", "upd": false, "gen": false}
                ]),
            )
            .await;
            listing(&server, "RTN/inc", serde_json::json!([])).await;
            listing(&server, "RTN/int", serde_json::json!([])).await;
            doc(&server, "App.Item.cls", "T1", &["Class App.Item {}"]).await;
            doc(&server, "CLEAN.mac", "T2", &["ROUTINE CLEAN", " write 2"]).await;
            doc(
                &server,
                "EDITED.mac",
                "T2",
                &["ROUTINE EDITED", " write \"theirs\""],
            )
            .await;

            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("src")).unwrap();
            let old = "ROUTINE CLEAN\n write 1\n";
            std::fs::write(root.join("src/CLEAN.mac"), old).unwrap();
            std::fs::write(
                root.join("src/EDITED.mac"),
                "ROUTINE EDITED\n write \"mine\"\n",
            )
            .unwrap();
            let mut store = SyncStore::load(&root.join(".claude/sync.json"), "h", "USER").unwrap();
            for (name, synced) in [("CLEAN.mac", old), ("EDITED.mac", "ROUTINE EDITED\n")] {
                store.set(
                    name,
                    DocRecord {
                        ts: Some("T1".into()),
                        sha256: text_sha(synced),
                        path: format!("src/{name}"),
                    },
                );
            }
            store.set(
                "GONE.mac",
                DocRecord {
                    ts: Some("T1".into()),
                    sha256: String::new(),
                    path: "src/GONE.mac".into(),
                },
            );

            let iris = IrisConnection::new(
                server.uri(),
                "USER",
                "_SYSTEM",
                "SYS",
                DiscoverySource::ExplicitFlag,
            );
            let check = sync_dir(
                &iris,
                &reqwest::Client::new(),
                &mut store,
                root,
                "src",
                &SyncScope {
                    skip_libraries: true,
                    ..Default::default()
                },
                true,
            )
            .await
            .unwrap();
            assert_eq!(
                check.written,
                vec!["App.Item.cls", "DEPLOYED.mac"],
                "{check:?}"
            );
            assert!(
                !root.join("src/App/Item.cls").exists(),
                "check writes nothing"
            );

            let r = sync_dir(
                &iris,
                &reqwest::Client::new(),
                &mut store,
                root,
                "src",
                &SyncScope {
                    skip_libraries: true,
                    ..Default::default()
                },
                false,
            )
            .await
            .unwrap();
            assert_eq!(
                r.listed, 4,
                "system, generated and library documents are out: {r:?}"
            );
            assert_eq!(
                r.without_source,
                vec!["DEPLOYED.mac"],
                "a 404 is skipped, not fatal"
            );
            assert_eq!(r.written, vec!["App.Item.cls"]);
            assert_eq!(r.updated, vec!["CLEAN.mac"]);
            assert_eq!(r.set_aside, vec!["EDITED.mac"]);
            assert_eq!(r.deleted_in_iris, vec!["GONE.mac"]);
            assert!(std::fs::read_to_string(root.join("src/App/Item.cls"))
                .unwrap()
                .contains("App.Item"));
            assert!(std::fs::read_to_string(root.join("src/CLEAN.mac"))
                .unwrap()
                .contains("write 2"));
            assert!(
                std::fs::read_to_string(root.join("src/EDITED.mac"))
                    .unwrap()
                    .contains("theirs"),
                "IRIS is the truth: its version is in the file"
            );
            assert!(
                std::fs::read_to_string(store.set_aside_path("EDITED.mac"))
                    .unwrap()
                    .contains("mine"),
                "and the local edits are never lost"
            );
        }
    }
}

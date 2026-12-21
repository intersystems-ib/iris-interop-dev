//! iris_doc — document CRUD via Atelier REST v8.
//! Handles get/put/delete/head with ETag conflict retry and optional SCM hooks.

use schemars::JsonSchema;
use serde::Deserialize;

/// Doc operation, parsed from a plain string param. Kept as a plain `String` in
/// `IrisDocParams` deliberately: a Rust enum makes schemars emit
/// `mode: {"$ref": "#/$defs/DocMode"}` (rmcp doesn't inline subschemas), which
/// some MCP clients reject outright — this was the only enum-typed tool param
/// left in the fork (issue #18, upstream 9bd133d).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DocMode {
    Get,
    Put,
    Delete,
    Head,
    /// #24: insert lines BEFORE `at`. A write.
    InsertLines,
    /// #24: remove `count` lines starting at `at`. A write, and the destructive one.
    DeleteLines,
}

impl DocMode {
    /// Every mode, and the ONLY definition of the set.
    ///
    /// `parse`, the advertised list in the unknown-mode error, and the write gate in
    /// `mutating_call` all derive from this. Before, the set was written out three times — here, in
    /// that error message, and as `matches!(action, "put" | "delete")` in the gate — and the third
    /// copy is the dangerous one: a mode added to the enum but not to the gate's `matches!` would be
    /// dispatched as an UNGATED WRITE. That is the report-vs-enforce split this repo keeps hitting
    /// (#110, #169, #263), and it is a live hazard the moment a positional-edit mode is added.
    pub const ALL: &'static [DocMode] = &[
        Self::Get,
        Self::Put,
        Self::Delete,
        Self::Head,
        Self::InsertLines,
        Self::DeleteLines,
    ];

    /// The wire spelling. EXHAUSTIVE match, no wildcard — a new variant does not compile until it is
    /// named here.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "get",
            Self::Put => "put",
            Self::Delete => "delete",
            Self::Head => "head",
            Self::InsertLines => "insert_lines",
            Self::DeleteLines => "delete_lines",
        }
    }

    /// Whether this mode WRITES to IRIS.
    ///
    /// EXHAUSTIVE match, no wildcard, and that is the point: a new variant is a compile ERROR until
    /// someone decides whether it writes. A `_ => false` here would turn that decision into a silent
    /// default of "safe", which is the wrong direction to be wrong in.
    pub fn is_write(self) -> bool {
        match self {
            Self::Get | Self::Head => false,
            // A positional edit reads the document, rewrites it and PUTs it back. Every bit as much a
            // write as `put`, and `delete_lines` destroys content.
            Self::Put | Self::Delete | Self::InsertLines | Self::DeleteLines => true,
        }
    }

    /// Derived from [`Self::ALL`], so the advertised list cannot omit a mode that is dispatchable.
    pub fn valid_values() -> String {
        Self::ALL
            .iter()
            .map(|m| m.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn parse(s: &str) -> Option<Self> {
        let lower = s.to_ascii_lowercase();
        Self::ALL.iter().copied().find(|m| m.as_str() == lower)
    }
}

fn default_mode() -> String {
    "get".to_string()
}

/// #454: what a model sends for a number or a flag, read as the number or the flag it means. A
/// stringified number (`"12"`), an integer-valued float (`12.0`), a stringified boolean (`"true"`)
/// and an explicit `null` failed in serde before the handler ran, as rmcp's bare -32602.
pub mod lenient {
    use serde::{Deserialize, Deserializer};

    fn usize_of(v: &serde_json::Value) -> Result<Option<usize>, String> {
        match v {
            serde_json::Value::Null => Ok(None),
            serde_json::Value::Number(n) => n
                .as_u64()
                .or_else(|| {
                    n.as_f64()
                        .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                        .map(|f| f as u64)
                })
                .map(|u| Some(u as usize))
                .ok_or_else(|| format!("{n} is not a non-negative whole number")),
            serde_json::Value::String(s) => s
                .trim()
                .parse::<usize>()
                .map(Some)
                .map_err(|_| format!("{s:?} is not a non-negative whole number")),
            other => Err(format!("{other} is not a number")),
        }
    }

    pub fn de_opt_usize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
        let v = serde_json::Value::deserialize(d)?;
        usize_of(&v).map_err(serde::de::Error::custom)
    }

    pub fn de_usize<'de, D: Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
        de_opt_usize(d).map(|o| o.unwrap_or(0))
    }

    /// #621: a list of names sent where one string is expected, read as the comma-joined string
    /// so that the handler's list rule sees it. 1 of the cohort's 9 multi-target calls sent
    /// `names` as a JSON array; the other 8 sent `"A.cls,B.cls"`.
    pub fn de_string_or_list<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(s) => Ok(s),
            serde_json::Value::Array(items) => items
                .iter()
                .map(|v| {
                    v.as_str().map(str::to_string).ok_or_else(|| {
                        serde::de::Error::custom(format!("{v} is not a document name"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()
                .map(|names| names.join(",")),
            other => Err(serde::de::Error::custom(format!(
                "{other} is not a document name or a list of them"
            ))),
        }
    }

    pub fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Null => Ok(false),
            serde_json::Value::Bool(b) => Ok(b),
            serde_json::Value::String(s) if s.trim().eq_ignore_ascii_case("true") => Ok(true),
            serde_json::Value::String(s) if s.trim().eq_ignore_ascii_case("false") => Ok(false),
            other => Err(serde::de::Error::custom(format!(
                "{other} is not true or false"
            ))),
        }
    }
}

#[cfg(test)]
mod lenient_param_tests {
    use super::IrisDocParams;

    /// #454: stringified numbers and flags, integer floats and nulls read as what they mean.
    #[test]
    fn stringified_numbers_and_flags_are_read() {
        let p: IrisDocParams = serde_json::from_value(serde_json::json!({
            "mode": "delete_lines", "name": "A.mac", "at": "12", "count": 3.0,
            "max_bytes": "4000", "offset": null, "compile": "true", "strip_license": "False",
            "expect": "x"
        }))
        .expect("lenient");
        assert_eq!(p.at, Some(12));
        assert_eq!(p.count, Some(3));
        assert_eq!(p.max_bytes, Some(4000));
        assert_eq!(p.offset, 0);
        assert!(p.compile);
        assert!(!p.strip_license);
        let plain: IrisDocParams =
            serde_json::from_value(serde_json::json!({"name": "A.mac", "at": 7, "compile": true}))
                .expect("control: plain values still read");
        assert_eq!(plain.at, Some(7));
    }

    #[test]
    fn a_value_that_is_not_a_number_is_still_refused_by_name() {
        let e = serde_json::from_value::<IrisDocParams>(
            serde_json::json!({"name": "A.mac", "at": "twelve"}),
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("twelve"), "{e}");
        assert!(serde_json::from_value::<IrisDocParams>(
            serde_json::json!({"name": "A", "at": -1})
        )
        .is_err());
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct IrisDocParams {
    /// Operation: get=fetch source, put=write, delete=remove, head=check existence. Defaults to "get".
    #[serde(default = "default_mode", alias = "action")]
    pub mode: String,
    /// Document name e.g. 'MyApp.Patient.cls'
    #[serde(alias = "document")]
    pub name: Option<String>,
    /// Multiple document names for batch get/delete
    #[serde(default)]
    pub names: Vec<String>,
    /// Source content (required for mode=put)
    pub content: Option<String>,
    /// IRIS namespace. OMIT this field to use the connection's configured namespace
    /// (IRIS_NAMESPACE) — only pass a value to deliberately target a different namespace.
    #[serde(default)]
    pub namespace: Option<String>,
    /// Elicitation resume ID (from a prior elicitation_required response)
    pub elicitation_id: Option<String>,
    /// User's answer to the elicitation question ("yes" or "no")
    pub elicitation_answer: Option<String>,
    /// If true and mode=put, compile the document after writing (default false).
    /// Saves a round-trip vs calling iris_doc(put) then iris_compile separately.
    #[serde(default, deserialize_with = "lenient::de_bool")]
    pub compile: bool,
    /// The %UnitTest class to run once the write has COMPILED — same value iris_test takes as
    /// `pattern`. Requires compile=true; nothing is run if the compile failed, because a red test
    /// and a class that never compiled are different answers. The test result arrives under `test`,
    /// with `test_ok` beside it; the write's own result is never overwritten by it.
    #[serde(default)]
    pub test: Option<String>,
    /// For mode=get: cap returned source to this many bytes (0 = unlimited). Large class source is
    /// the biggest iris_doc token sink — page through with `offset` + `max_bytes`. OMITTED on a
    /// built-in class (`%`, `Ens`, `EnsLib`, `HS`) applies a default cap and says so in
    /// `max_bytes_default_applied`; pass 0 to force the whole document.
    //
    // `Option`, not `usize`, and the distinction carries weight: with a bare `usize` an omitted
    // parameter and an explicit `max_bytes: 0` both arrive as 0, so the built-in default could not
    // tell "I did not ask" from "I asked for everything" and would silently truncate the second.
    #[serde(default, deserialize_with = "lenient::de_opt_usize")]
    pub max_bytes: Option<usize>,
    /// For mode=get: byte offset to start returning from (use with max_bytes to paginate).
    #[serde(default, deserialize_with = "lenient::de_usize")]
    pub offset: usize,
    /// For mode=get: 'full' (default) returns the document as stored. 'skeleton' returns the class
    /// header, Parameters, Properties, XData and method SIGNATURES with their `///` comments, but
    /// NOT method bodies or the Storage block. A skeleton is a PARTIAL VIEW and `put` refuses to
    /// write one back.
    #[serde(default)]
    pub shape: Option<String>,
    /// For mode=get: drop a leading `/* ... */` license/copyright block. Does not touch `///`
    /// documentation comments, which are the part of an unfamiliar class worth reading.
    #[serde(default, deserialize_with = "lenient::de_bool")]
    pub strip_license: bool,
    // ── NOT a doc comment, deliberately. ──────────────────────────────────────────────────────
    // A `///` here becomes the advertised inputSchema description, shipped on every tools/list, and
    // `mcp_server_tools_list_returns_interop_profile` rejects Rust-internal commentary in a schema
    // for exactly that reason: it is context spent on every client, every session. The rationale
    // below is for whoever reads this file; the one-line description the caller sees is on the field.
    //
    // RETIRED (#331). `put` used to STRIP Storage blocks and then refuse the write rather than
    // discard a layout silently, and this flag was the opt-in. Measured on writable throwaway
    // instances, through plain Atelier REST: IRIS ACCEPTS a class carrying a generated Storage block
    // and preserves it across compile — PUT 201 / 200 with zero errors on 2025.3 and 2026.1, slot
    // list and <DataLocation> byte-intact on read-back. So nothing is stripped, nothing needs
    // regenerating, and there is nothing to opt into.
    //
    // KEPT IN THE SCHEMA so a caller that still passes it is not rejected while deserialising with a
    // bare -32602 carrying no error_code and no hint (#211: name what happened instead of failing to
    // parse). It is read and ignored.
    /// Retired and ignored. Storage blocks are no longer stripped on write, so there is nothing to
    /// opt into; the class is written exactly as you sent it. Accepted for older callers.
    #[serde(default, deserialize_with = "lenient::de_bool")]
    pub allow_storage_regeneration: bool,
    /// mode=insert_lines / delete_lines: the 1-BASED line to act at. For insert, the new lines go
    /// BEFORE this line; `at` = one past the last line appends.
    #[serde(default, deserialize_with = "lenient::de_opt_usize")]
    pub at: Option<usize>,
    /// mode=insert_lines: the lines to insert, without newlines.
    #[serde(default)]
    pub lines: Option<Vec<String>>,
    /// mode=delete_lines: how many lines to remove starting at `at`. Defaults to 1.
    #[serde(default, deserialize_with = "lenient::de_opt_usize")]
    pub count: Option<usize>,
    /// mode=delete_lines (REQUIRED) / insert_lines (optional): the text you believe is currently at
    /// `at`. The edit is REFUSED if it does not match, because your line numbers came from an earlier
    /// read and the document may have changed since — in which case the edit would silently land
    /// somewhere else. Required for delete_lines because a delete on the wrong line destroys content.
    #[serde(default)]
    pub expect: Option<String>,
    /// insert_lines / delete_lines on a class: write the edit even though it leaves a method body
    /// whose braces balanced with more `{` than `}` (or the reverse). Off by default: IRIS stores such
    /// a body in its own layout and changes lines the edit did not send. Set it only when the braces
    /// are counted wrong, for example braces inside embedded SQL or HTML.
    #[serde(default, deserialize_with = "lenient::de_bool")]
    pub allow_unbalanced: bool,
}

/// A blank/missing `name` on get/put/delete/head produces Atelier requests against
/// `/doc/` — `ERROR #16006: Document '' name is invalid` — which reads as a server
/// error and pushes the calling model into a retry loop. Fail fast and clearly.
fn require_name(
    p: &IrisDocParams,
    mode: &str,
) -> Result<String, Result<rmcp::model::CallToolResult, rmcp::ErrorData>> {
    match p.name.as_deref().map(str::trim) {
        Some(n) if !n.is_empty() => Ok(n.to_string()),
        _ => {
            // #327: when the caller supplied `names` instead, SAY SO. The old message named only
            // `name`, so someone who passed `names` to a mode that does not read it was told a true
            // fact that did not explain their failure — and the modes differ (get and delete read
            // `names`; put, head and the line edits do not), which is not derivable from the error.
            let takes_names = matches!(mode, "get" | "delete");
            let detail = if p.names.is_empty() {
                String::new()
            } else if takes_names {
                format!(
                    " You passed {} name(s) in `names`, which mode={mode} does accept — this error \
                     means they were all empty or whitespace.",
                    p.names.len()
                )
            } else {
                format!(
                    " You passed {} name(s) in `names`, which mode={mode} does NOT read; only \
                     mode=get and mode=delete do.",
                    p.names.len()
                )
            };
            Err(crate::tools::envelope::fail_with(
                "MISSING_PARAMS",
                &format!(
                    "iris_doc mode={mode} requires `name` (e.g. \"MyApp.Patient.cls\" — \
                     include the .cls/.mac/.int/.inc extension).{detail}"
                ),
                serde_json::json!({"mode": mode, "names_count": p.names.len()}),
            ))
        }
    }
}

use crate::iris::connection::IrisConnection;
use crate::tools::doc_shape;

fn ok_json(v: serde_json::Value) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    Ok(rmcp::model::CallToolResult::success(vec![
        rmcp::model::ContentBlock::text(v.to_string()),
    ]))
}
fn err_json(code: &str, msg: &str) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    crate::tools::envelope::fail(code, msg)
}

/// Map a non-success Atelier HTTP status to an accurate error_code. `IRIS_UNREACHABLE` is reserved for
/// real transport failures (reqwest `send()` errors) and the no-connection guard — an HTTP *response*
/// means IRIS is reachable, so a 4xx/5xx must never be reported as "unreachable".
/// #101: iris_doc was the ONLY site in the tree that got this approximately right, and even
/// here `401 | 403 => "IRIS_AUTH"` collapsed two disjoint remedies into one code and attached
/// no hint at all. The map now lives in `envelope::http_status_code` so the whole surface
/// shares one scheme instead of each file re-deciding — and 401/403 split into
/// IRIS_AUTH_FAILED / IRIS_FORBIDDEN, both of which carry a `builtin_hint`.
pub(crate) fn http_error_code(status: reqwest::StatusCode) -> &'static str {
    crate::tools::envelope::http_status_code(status.as_u16())
}

/// Build an error result from a non-success Atelier response: accurate `error_code`, the response body
/// (previously discarded, which made these failures undiagnosable), and a retry `hint` for the transient
/// concurrency conflicts Atelier raises under parallel writes/compiles — a document lock (423/409) or an
/// empty-body 400 returned when a compile overlaps another. These are NOT unreachability.
/// Issue #71: Atelier addresses documents by name AND type suffix. A bare class name is
/// rejected with `ERROR #16006: Document 'X' name is invalid`, which blames the name — and
/// the name is fine; the suffix is missing. Every other name-taking tool in this server
/// (`iris_test`, `docs_introspect`, `iris_symbols`, `iris_production_item`) accepts a bare
/// class name, so `iris_doc` is the one that surprises, and the error names no remedy.
pub const ATELIER_DOC_SUFFIXES: [&str; 10] = [
    "cls", "mac", "int", "inc", "bas", "mvb", "mvi", "dfi", "csp", "csr",
];

/// The three counts a batch `get` reports about itself.
///
/// #400: a partial batch returned `success: true`, `documents`, `namespace` and nothing else, so a
/// caller's cheap check could not tell "all ten read" from "three read, seven missing". Measured in
/// namespace USER: a request for 10 names with 3 present came back `success: true` with 7 of the 10
/// `documents` entries carrying an error and no top-level indication at all.
///
/// `success: true` is kept deliberately — the comment at the return site has always said why, and
/// it is right: some documents WERE read, and flipping it would change the contract for callers
/// relying on it. That is a breaking-vs-additive decision, so this is the additive half: the
/// summary now states what happened, and `success` keeps its meaning.
///
/// `mode=delete` reports `success: false` for the same condition. The two modes still disagree on
/// that, which is recorded on the issue rather than changed here.
pub fn batch_counts(requested: usize, read: usize) -> (usize, usize, usize) {
    let read = read.min(requested);
    (requested, read, requested - read)
}

pub fn has_doc_suffix(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| ATELIER_DOC_SUFFIXES.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// What a document is CALLED, according to its own header.
///
/// #530: the compile hook built this from the path — one parent folder — so
/// `src/OM/API/Customer.cls` was sent as `API.Customer.cls`, naming a document that does not
/// exist. No number of parent folders fixes that, because a repo's layout is not its package
/// structure: `src/Customer.cls` may legitimately hold `Class OM.Customer`, and `src/cls/OM/`
/// layouts make a one-folder rule right only by coincidence.
///
/// So the content settles it or nothing does. A file with no recognisable header is REFUSED
/// rather than named from its path: a guessed name compiles the WRONG document, or names one
/// that does not exist and comes back as a 404 that reads as a namespace problem. #530's
/// acceptance list asks for the refusal explicitly (its prose also floats a path fallback "and
/// say so"; the two disagree and the acceptance wins, because a named failure is worth more here
/// than a plausible guess).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceDocName {
    /// The header named it, suffix included.
    Named(String),
    /// Nothing in the file says what it is. Carries the reason, for the caller to print.
    Unnamed(&'static str),
}

impl SourceDocName {
    pub fn named(&self) -> Option<&str> {
        match self {
            Self::Named(n) => Some(n),
            Self::Unnamed(_) => None,
        }
    }
}

/// Whether a token can be an ObjectScript document name: `OM.API.Customer`, `%Foo.Bar`.
/// Deliberately strict — anything with a brace or paren means the line was not what we thought.
fn looks_like_a_doc_name(t: &str) -> bool {
    !t.is_empty()
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '%' || c == '_')
        && !t.starts_with('.')
        && !t.ends_with('.')
}

/// The suffix a ROUTINE header declares: `inc` for an include, `int` for intermediate code, and
/// `mac` when the header names no type — IRIS's own default.
///
/// #537: ONE reader for all three. There were two, both in this file, and they disagreed about
/// exactly one type. `doc_name_from_source` (#530) read all three, while `doc_name_with_suffix` —
/// `mode=put`'s contract — tested for `INC` and sent everything else to `.mac`, so a put of
/// `ROUTINE OMORDL [Type=INT]` stored IRIS's intermediate code as MAC source, reported success,
/// and nothing anywhere pinned it. Keeping the rule in one function is the part that stops the
/// pair drifting again; which document an `.int` may be written to is a separate decision, and
/// one this function cannot make — see `plan_put_name`.
///
/// Spaces are stripped first because `[ Type = INT ]` is legal ObjectScript.
fn routine_suffix(header_line: &str) -> &'static str {
    let flat = header_line.to_ascii_uppercase().replace(' ', "");
    if flat.contains("TYPE=INC") {
        "inc"
    } else if flat.contains("TYPE=INT") {
        "int"
    } else {
        "mac"
    }
}

/// Read the document name out of ObjectScript source.
///
/// A ROUTINE header is only a header on the FIRST non-empty line, which is IRIS's own rule. A
/// `Class` line is searched for instead of assumed first, because an exported `.cls` normally
/// opens with `///` doc comments, and `Include` lines may precede it too — reading only line one
/// would refuse the commonest file in the repo.
pub fn doc_name_from_source(content: &str) -> SourceDocName {
    let mut lines = content.lines().skip_while(|l| l.trim().is_empty());

    if let Some(first) = lines.next() {
        let upper = first.trim_start().to_ascii_uppercase();
        if upper.starts_with("ROUTINE ") {
            // `split_whitespace` already skips leading whitespace, so no trim here.
            let Some(name) = first.split_whitespace().nth(1) else {
                return SourceDocName::Unnamed("the ROUTINE header carries no name");
            };
            if !looks_like_a_doc_name(name) {
                return SourceDocName::Unnamed("the ROUTINE header's name is not a document name");
            }
            return SourceDocName::Named(format!("{name}.{}", routine_suffix(first)));
        }
    }

    for line in content.lines() {
        let trimmed = line.trim_start();
        if !trimmed.to_ascii_uppercase().starts_with("CLASS ") {
            continue;
        }
        let Some(name) = trimmed.split_whitespace().nth(1) else {
            continue;
        };
        if looks_like_a_doc_name(name) {
            return SourceDocName::Named(format!("{name}.cls"));
        }
        return SourceDocName::Unnamed("the Class line's name is not a document name");
    }

    SourceDocName::Unnamed(
        "the file has no `Class <name>` line and no `ROUTINE <name>` header, so what document it \
         is cannot be read from it",
    )
}

/// The corrected name, when the CONTENT says what the document is. `mode=put` with source
/// starting `Class <name>` is a `.cls` by construction — nothing is being guessed. Returns
/// `None` when the name already carries a suffix or the content does not settle it; a
/// wrong suffix would be worse than the error.
pub fn doc_name_with_suffix(name: &str, content: Option<&str>) -> Option<String> {
    if has_doc_suffix(name) {
        return None;
    }
    let body = content.unwrap_or("").trim_start();
    let head: String = body
        .chars()
        .take(8)
        .collect::<String>()
        .to_ascii_uppercase();
    if head.starts_with("CLASS ") {
        return Some(format!("{name}.cls"));
    }
    if head.starts_with("ROUTINE ") {
        // #537: one reader for the type flag, shared with `doc_name_from_source`. This branch
        // used to test for `INC` alone, so `[Type=INT]` fell through to `.mac`.
        return Some(format!(
            "{name}.{}",
            routine_suffix(body.lines().next().unwrap_or(""))
        ));
    }
    None
}

/// `[Type=INT]` content offered where a `.mac` of the same name already exists.
pub const INT_GENERATED_FROM_MAC: &str = "INT_GENERATED_FROM_MAC";
/// `[Type=INT]` content whose sibling-`.mac` probe did not answer, so neither outcome is known.
pub const INT_SIBLING_UNKNOWN: &str = "INT_SIBLING_UNKNOWN";

/// Whether the routine a put is about to write already exists as `.mac` in the target namespace.
///
/// Three states, and the third is the point. A probe that FAILED — a 401, a 500, a timeout — has
/// not discovered an absence, and `Absent` is a FACT claim that decides whether the write happens
/// (CLAUDE.md: a failure must never be answered with a negative fact). Collapsing `Unknown` into
/// `Absent` writes an `.int` on a measurement nobody took; collapsing it into `Present` refuses on
/// one. It is therefore carried, with its reason, to `int_put_outcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacSibling {
    /// Measured present: `X.mac` is in the namespace.
    Present,
    /// Measured absent: the namespace answered, and there is no `X.mac` in it.
    Absent,
    /// Nothing was established. Carries the reason, for the refusal to print.
    Unknown(String),
}

/// What `mode=put` must do before it can name the document it is about to write.
///
/// `Settled` and `AsGiven` are the two halves of what `doc_name_with_suffix` returns on its own.
/// `NeedsMacSiblingProbe` is the case the content CANNOT settle, and it is a variant rather than a
/// name so that the type system asks the question: the caller cannot obtain a document name for
/// `[Type=INT]` content without first answering what is beside it. The put path reached this gap
/// precisely because the decision looked pure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PutNamePlan {
    /// The content settled the suffix on its own: write this document.
    Settled(String),
    /// The content declares `[Type=INT]`. Probe for `mac`, then call `int_put_outcome`.
    NeedsMacSiblingProbe { int: String, mac: String },
    /// The content settles nothing; the caller's own name stands (`doc_suffix_hint` explains it).
    AsGiven,
}

/// The stem of a document named `*.int`, case-folded exactly as `has_doc_suffix` folds a suffix.
///
/// `X.INT` is an `.int` write as far as every other part of this file is concerned, so a
/// case-sensitive test here would have left that one spelling as a way round the probe.
fn int_document_stem(doc: &str) -> Option<&str> {
    let (stem, ext) = doc.rsplit_once('.')?;
    ext.eq_ignore_ascii_case("int").then_some(stem)
}

/// The document `mode=put` should write, or the probe it must run first.
///
/// BOTH ways a put can arrive at an `.int` are read, and that is the sibling half of #537.
/// `doc_name_with_suffix` exists to ADD a missing suffix, so it answers `None` the moment the
/// caller's name already carries one — and `iris_doc(mode=get, name='X.int')` → edit →
/// `iris_doc(mode=put, name='X.int')` is the round trip a caller actually performs, carrying the
/// suffix every time. Keying the probe on the HEADER alone therefore left the commoner input
/// unprobed, and the refusal could be stepped round by typing the three characters it is about.
///
/// The issue thread states the rule per-DOCUMENT — an `.int` put where a `.mac` of that name
/// exists — and says nothing about where the suffix came from. So the probe is keyed on the
/// document about to be written, not on which branch named it.
pub fn plan_put_name(name: &str, content: Option<&str>) -> PutNamePlan {
    let corrected = doc_name_with_suffix(name, content);
    // The document this put would actually write: the content's correction if it made one, and
    // otherwise the caller's own name.
    let writing = corrected.as_deref().unwrap_or(name);
    if let Some(stem) = int_document_stem(writing) {
        return PutNamePlan::NeedsMacSiblingProbe {
            int: writing.to_string(),
            mac: format!("{stem}.mac"),
        };
    }
    match corrected {
        Some(settled) => PutNamePlan::Settled(settled),
        None => PutNamePlan::AsGiven,
    }
}

/// The two outcomes of an `[Type=INT]` put, and the refusal — all three distinguishable by a
/// caller, which is the whole of #537's acceptance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntPut {
    /// No `X.mac` in the namespace: the INT-only legacy case, whose `.mac` source was lost years
    /// ago and whose `.int` is the only thing left to maintain. Write it.
    Store(String),
    /// Write NOTHING, and tell the caller which document to edit instead.
    Refuse { code: &'static str, detail: String },
}

/// Decide an `[Type=INT]` put, once the sibling probe has answered.
///
/// Pure on purpose: the probe is one HTTP call in `probe_mac_sibling`, and everything that decides
/// whether a document gets written — including the text the caller reads — is a function of three
/// values a test can pass in.
///
/// Where `X.mac` is present, `X.int` IS its generated output: the next compile of `X.mac`
/// overwrites whatever the put stored, so accepting the write reports a success whose effect is
/// silently discarded. The remedy names the `.mac` to edit; it deliberately does NOT suggest
/// removing the `.mac` to get the `.int` accepted, because a denial that spells out its own bypass
/// is a recipe rather than a remedy.
pub fn int_put_outcome(int: &str, mac: &str, sibling: &MacSibling) -> IntPut {
    match sibling {
        MacSibling::Absent => IntPut::Store(int.to_string()),
        MacSibling::Present => IntPut::Refuse {
            code: INT_GENERATED_FROM_MAC,
            detail: format!(
                "REFUSED: nothing was written. '{int}' is the INTERMEDIATE code IRIS generates \
                 from '{mac}', and '{mac}' exists in this namespace — so the next compile of \
                 '{mac}' overwrites whatever this put stored, and the write would be reported as \
                 a success and then silently discarded. Edit the source that generates it: \
                 iris_doc(mode=put, name='{mac}', compile=true), which rebuilds '{int}' from it."
            ),
        },
        MacSibling::Unknown(why) => IntPut::Refuse {
            code: INT_SIBLING_UNKNOWN,
            detail: format!(
                "REFUSED: nothing was written. '{int}' is the INTERMEDIATE code IRIS generates \
                 from '{mac}', so it may only be written where no '{mac}' exists — and whether \
                 '{mac}' exists could not be established: {why}. A probe that did not answer is \
                 not a namespace with no '{mac}' in it. Check the connection with check_config \
                 and retry, or write the MAC source instead with iris_doc(mode=put, name='{mac}', \
                 compile=true)."
            ),
        },
    }
}

/// Is there a `.mac` beside the `.int` this put would write?
///
/// HEAD, so nothing is read and nothing is written by the probe itself — and it runs ONLY for
/// `[Type=INT]` content, so no other put pays for a round trip
/// (`a_plain_mac_routine_is_unaffected` pins that).
///
/// **A 404 is read as `Absent`, and that is a boundary rather than the #102 defect.** A 404 is an
/// answer: `handle_head` has to work harder because `exists:false` is its whole RESULT, reported
/// to a caller who will act on it. Here the 404 only decides which document the PUT that follows
/// goes to, over the same `/doc/` space on the same connection — so a wrong web prefix or a
/// missing namespace, the two cases that make a 404 mean something else, fail that PUT with their
/// own error instead of silently storing anything. What must NOT be read as absence is a reply
/// that answered a different question: a 401, a 5xx, a timeout. Those become `Unknown`.
async fn probe_mac_sibling(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    mac: &str,
) -> MacSibling {
    let url = iris.versioned_ns_url(namespace, &format!("/doc/{}", urlencoding::encode(mac)));
    match client
        .head(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
    {
        Err(e) => MacSibling::Unknown(format!("the probe for '{mac}' did not reach IRIS: {e}")),
        Ok(resp) if resp.status().is_success() => MacSibling::Present,
        Ok(resp) if resp.status().as_u16() == 404 => MacSibling::Absent,
        Ok(resp) => MacSibling::Unknown(format!(
            "the probe for '{mac}' answered HTTP {}, which says nothing about whether it is there",
            resp.status()
        )),
    }
}

/// What to tell a caller whose document name has no suffix. `(suggestion, hint)`.
pub fn doc_suffix_hint(name: &str) -> Option<(String, String)> {
    if has_doc_suffix(name) {
        return None;
    }
    let suggestion = format!("{name}.cls");
    Some((
        suggestion.clone(),
        format!(
            "Atelier document names need a type suffix and '{name}' has none — pass \
             '{suggestion}' for a class, or .mac/.inc/.int for a routine. iris_doc(put) adds \
             the suffix itself when the content starts with `Class <name>` or `ROUTINE <name>`."
        ),
    ))
}

async fn http_err(
    resp: reqwest::Response,
    doc_name: Option<&str>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let status = resp.status();
    let code = http_error_code(status);
    let body: String = resp
        .text()
        .await
        .unwrap_or_default()
        .trim()
        .chars()
        .take(500)
        .collect();
    let msg = if body.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {body}")
    };
    let transient =
        matches!(status.as_u16(), 409 | 423) || (status.as_u16() == 400 && body.is_empty());
    let mut extra = serde_json::json!({});
    // #71: IRIS says the NAME is invalid; what is missing is the type suffix. Name the
    // remedy rather than sending the caller hunting for a naming-convention problem that
    // does not exist — five consecutive #16006 calls in one measured run.
    if body.contains("16006") {
        if let Some((suggestion, hint)) = doc_name.and_then(doc_suffix_hint) {
            extra["did_you_mean"] = serde_json::json!([suggestion]);
            extra["hint"] = serde_json::Value::String(hint);
        }
    }
    if transient {
        extra["hint"] = serde_json::Value::String(
            "Transient concurrency conflict (document lock or overlapping compile) — IRIS is up. \
             Retry the same call after a short backoff, and avoid issuing many parallel \
             iris_doc(compile=true) writes at once."
                .to_string(),
        );
    }
    crate::tools::envelope::fail_with(code, &msg, extra)
}

/// Largest char boundary <= idx (stable-Rust stand-in for str::floor_char_boundary), so byte-offset
/// pagination never slices through a multi-byte UTF-8 char.
fn floor_char_boundary(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    let mut i = idx;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

pub async fn handle_iris_doc(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: IrisDocParams,
    elicitation_store: &crate::elicitation::ElicitationStore,
    checkout_cache: &crate::elicitation::CheckoutCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    match DocMode::parse(&p.mode) {
        Some(DocMode::Get) => handle_get(iris, client, p).await,
        Some(DocMode::Put) => handle_put(iris, client, p, elicitation_store, checkout_cache).await,
        Some(DocMode::Delete) => handle_delete(iris, client, p).await,
        Some(DocMode::Head) => handle_head(iris, client, p).await,
        Some(DocMode::InsertLines) | Some(DocMode::DeleteLines) => {
            handle_line_edit(iris, client, p, elicitation_store, checkout_cache).await
        }
        None => crate::tools::envelope::fail_with(
            "INVALID_PARAM",
            &format!(
                "Unknown mode='{}'. Use: {}.",
                p.mode,
                DocMode::valid_values()
            ),
            serde_json::json!({"mode": p.mode}),
        ),
    }
}

async fn handle_get(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: IrisDocParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    // Batch get — Bug 19: fetch concurrently instead of sequentially.
    if !p.names.is_empty() {
        // A shorter timeout for batch gets, so concurrent requests fail fast and the handler
        // returns within the MCP response deadline. Set per request on the shared client: a
        // client built for the batch carries no session cookie, so each batch opened CSP
        // sessions that held licence connections until they timed out (#43).
        let mut set = tokio::task::JoinSet::new();
        for name in &p.names {
            let url =
                iris.versioned_ns_url(&namespace, &format!("/doc/{}", urlencoding::encode(name)));
            let username = iris.username.clone();
            let password = iris.password.clone();
            let name = name.clone();
            let c = client.clone();
            set.spawn(async move {
                let result = c
                    .get(&url)
                    .timeout(std::time::Duration::from_secs(5))
                    .basic_auth(&username, Some(&password))
                    .send()
                    .await;
                (name, result)
            });
        }
        // Collect results, preserving insertion order via a map then re-order.
        let mut map: std::collections::HashMap<String, serde_json::Value> =
            std::collections::HashMap::new();
        // #102 P1: this arm was byte-identical to the baseline while the single-name path
        // below it was fixed, so the BATCH form still answered
        // {"documents":[{"error":"HTTP 404 Not Found"},…],"success":true} — isError:false —
        // for a namespace that does not exist, never naming the namespace. The envelope
        // claiming success made it worse than the single-name bug the issue described.
        // Track the statuses so the summary below is a reading of what happened, not a
        // constant.
        let mut first_404_url: Option<String> = None;
        let mut worst_status: Option<u16> = None;
        let mut ok_count = 0usize;
        while let Some(res) = set.join_next().await {
            if let Ok((name, fetch_result)) = res {
                let entry = match fetch_result {
                    Ok(resp) if resp.status().is_success() => {
                        ok_count += 1;
                        let body: serde_json::Value = resp.json().await.unwrap_or_default();
                        let content = doc_content_to_string(&body);
                        remember_version(iris, &namespace, &name, &doc_version(&body));
                        serde_json::json!({"name": name, "content": content})
                    }
                    Ok(resp) => {
                        let status = resp.status();
                        if status.as_u16() == 404 && first_404_url.is_none() {
                            first_404_url = Some(iris.versioned_ns_url(
                                &namespace,
                                &format!("/doc/{}", urlencoding::encode(&name)),
                            ));
                        }
                        // A per-document `error_code` so a caller branches on the code here
                        // exactly as it does on the envelope's — a 401 in this array used to
                        // be indistinguishable from a missing document.
                        //
                        // The status that speaks for the whole batch is the most ACTIONABLE
                        // one, not the numerically largest: in a mixed 401/404 batch the
                        // credentials are the reason to act, and "some of these documents do
                        // not exist" is a detail of a call that was never allowed to run.
                        worst_status = Some(match (worst_status, status.as_u16()) {
                            (Some(w), _)
                                if crate::tools::envelope::auth_status_code(w).is_some() =>
                            {
                                w
                            }
                            (_, s) if crate::tools::envelope::auth_status_code(s).is_some() => s,
                            (Some(w), s) => w.max(s),
                            (None, s) => s,
                        });
                        serde_json::json!({
                            "name": name,
                            "error": format!("HTTP {status}"),
                            "error_code": crate::tools::envelope::http_status_code(status.as_u16()),
                        })
                    }
                    Err(e) => serde_json::json!({
                        "name": name,
                        "error": e.to_string(),
                        "error_code": crate::tools::envelope::transport_error_code(&e.to_string()),
                    }),
                };
                map.insert(name, entry);
            }
        }
        let results: Vec<_> = p.names.iter().filter_map(|n| map.remove(n)).collect();
        // `!p.names.is_empty()`, not `!results.is_empty()`: a join that never produced an
        // entry at all is still a document that was not read, and the empty-`documents`
        // envelope must not come back claiming success either.
        if ok_count == 0 && !p.names.is_empty() {
            // Nothing was read. `success: true` here is the #102 shape verbatim — an envelope
            // claiming the call worked while every document in it failed.
            if let Some(url) = &first_404_url {
                if let Some(explained) = crate::tools::interop::namespace_missing_error(
                    iris,
                    client,
                    &namespace,
                    url,
                    "Nothing was read.",
                )
                .await
                {
                    return explained;
                }
            }
            let code = worst_status.map_or("IRIS_REQUEST_FAILED", |s| {
                crate::tools::envelope::http_status_code(s)
            });
            return crate::tools::envelope::fail_with(
                code,
                &format!(
                    "None of the {} requested documents could be read from namespace \
                     '{namespace}' — see `documents` for the per-document status.",
                    p.names.len()
                ),
                serde_json::json!({
                    "documents": results,
                    "namespace": namespace,
                    "requested": p.names.len(),
                    "read": 0,
                    "failed": p.names.len(),
                }),
            );
        }
        // A partial failure keeps success:true — some documents WERE read — but names the
        // namespace it read them from, which the baseline never did either.
        //
        // #400: and it now states the counts. `success: true` alone could not distinguish "all ten
        // read" from "three read, seven missing", and a caller iterating `documents` for `content`
        // had no warning that some entries carry an error instead.
        let (requested, read, failed) = batch_counts(p.names.len(), ok_count);
        return ok_json(serde_json::json!({
            "success": true,
            "documents": results,
            "namespace": namespace,
            "requested": requested,
            "read": read,
            "failed": failed,
        }));
    }

    let name = match require_name(&p, "get") {
        Ok(n) => n,
        Err(r) => return r,
    };
    let name = name.as_str();
    let url = iris.versioned_ns_url(&namespace, &format!("/doc/{}", urlencoding::encode(name)));
    let resp = match client
        .get(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
    {
        Ok(v) => v,
        Err(e) => return crate::tools::envelope::transport_fail("handle_get", &e.to_string()),
    };

    if resp.status().as_u16() == 404 {
        // #102 P1: the 404 body is ZERO bytes, so "no such document" and "no such namespace"
        // are the same wire response — and this named the DOCUMENT for both. `None` from the
        // helper means the namespace is confirmed present (or cannot be checked), and then
        // NOT_FOUND naming the document is right and survives.
        if let Some(missing) = crate::tools::interop::namespace_missing_error(
            iris,
            client,
            &namespace,
            &url,
            "Nothing was read.",
        )
        .await
        {
            return missing;
        }
        // #329: a bare "Document not found" was the largest bucket of refusals carrying no next
        // action — 43 of 2,386 error envelopes — and in that corpus the misses were near misses of
        // real classes (`Censo.Msg.*` against a `Censo.MSG.*` package that exists). The namespace
        // holds the answer, and the lookup runs ONLY here, on a path that has already established
        // the document is absent, so a successful read never pays for it.
        let misses = crate::tools::near_miss::near_misses_for(iris, client, &namespace, name).await;
        return err_json(
            "NOT_FOUND",
            &format!(
                "Document not found: {name}{}",
                crate::tools::near_miss::describe(&namespace, &misses)
            ),
        );
    }
    if !resp.status().is_success() {
        return http_err(resp, Some(name)).await;
    }

    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    let content = doc_content_to_string(&body);
    // #417: the version is `result.ts`. This read `result.content[0].ts`, and `content` is the
    // array of LINES, so `timestamp` came back empty on every get.
    let ts = doc_version(&body);
    remember_version(iris, &namespace, name, &ts);

    // #430 item 1: the view transforms, in the only order that works. `strip_license` runs on the
    // raw text because its `/* */` must still be the first thing in the string; the skeleton banner
    // is prepended after that; the byte cap applies LAST, to whatever the caller actually receives,
    // so `total_bytes` and `next_offset` page over the returned view rather than over a string the
    // caller never saw.
    let shape = match doc_shape::DocShape::parse(p.shape.as_deref()) {
        Ok(s) => s,
        Err(why) => return err_json("INVALID_SHAPE", &why),
    };
    let mut view = serde_json::Map::new();
    let mut content = content;
    if p.strip_license {
        let (stripped, removed) = doc_shape::strip_license_header(&content);
        content = stripped;
        // Reported either way: "there was no license block" and "I dropped one" are different
        // answers, and a caller sizing the result needs to know which happened.
        view.insert("license_stripped".into(), serde_json::json!(removed));
    }
    if shape == doc_shape::DocShape::Skeleton {
        match doc_shape::skeleton(&content) {
            doc_shape::Skeletonized::Elided {
                content: elided,
                bodies,
                storage,
            } => {
                content = elided;
                view.insert("shape".into(), serde_json::json!("skeleton"));
                view.insert("bodies_elided".into(), serde_json::json!(bodies));
                view.insert("storage_elided".into(), serde_json::json!(storage));
            }
            doc_shape::Skeletonized::NothingToElide => {
                // Identical to `full`, and deliberately WITHOUT the banner: a class holding no
                // method bodies and no Storage loses nothing when written back, so marking it
                // would make `put` refuse a document that is entirely safe to write.
                view.insert("shape".into(), serde_json::json!("skeleton"));
                view.insert("bodies_elided".into(), serde_json::json!(0));
                view.insert("storage_elided".into(), serde_json::json!(false));
            }
            doc_shape::Skeletonized::NotAClass => {
                // THIRD CASE (CLAUDE.md). Labelling a routine's full source `skeleton` would state
                // that bodies were removed when none were, and a caller that trusts `shape` would
                // read a complete routine as a signature list. Name the view that came back.
                view.insert("shape".into(), serde_json::json!("full"));
                view.insert("shape_requested".into(), serde_json::json!("skeleton"));
                view.insert(
                    "shape_not_applied".into(),
                    serde_json::json!(
                        "No UDL class definition was found, so there are no method bodies to \
                         elide — this is a routine or a non-class document. The FULL document is \
                         returned."
                    ),
                );
            }
        }
    }

    // Pagination: cap large source to avoid huge token blowups (iris_doc was the #1 token sink —
    // 274K tokens in the workshop, much of it re-fetching whole library classes). UTF-8 safe.
    let effective_max = match p.max_bytes {
        Some(n) => n,
        None if doc_shape::is_builtin_package(name) => doc_shape::BUILTIN_DEFAULT_MAX_BYTES,
        None => 0,
    };
    let default_cap_applied = p.max_bytes.is_none() && effective_max != 0;
    let total_bytes = content.len();
    let start = floor_char_boundary(&content, p.offset.min(total_bytes));
    let end = if effective_max == 0 {
        total_bytes
    } else {
        floor_char_boundary(&content, (start + effective_max).min(total_bytes))
    };
    let slice = &content[start..end];
    let mut out = serde_json::json!({
        "success": true, "name": name, "content": slice, "timestamp": ts,
    });
    for (k, v) in view {
        out[k] = v;
    }
    if default_cap_applied {
        // Says WHOSE cap cut the document. Without this a built-in read looks like the caller
        // asked for 8192 bytes, and the obvious next move (lower max_bytes) is the wrong one.
        out["max_bytes_default_applied"] = serde_json::json!(effective_max);
    }
    if start > 0 || end < total_bytes {
        out["truncated"] = serde_json::Value::Bool(true);
        out["total_bytes"] = serde_json::json!(total_bytes);
        out["offset"] = serde_json::json!(start);
        out["returned_bytes"] = serde_json::json!(end - start);
        if end < total_bytes {
            out["next_offset"] = serde_json::json!(end);
            out["hint"] = serde_json::Value::String(format!(
                "Truncated at {end}/{total_bytes} bytes. Fetch the rest with iris_doc(get, name='{name}', offset={end}, max_bytes=…), or use docs_introspect for signatures/structure instead of full source."
            ));
        }
    }
    ok_json(out)
}

/// #24: `insert_lines` / `delete_lines` — a positional edit instead of a full re-upload.
///
/// READ, MODIFY, WRITE, and every step has a way of going quietly wrong:
///
/// * The read goes through `handle_get`, so all of its behaviour is inherited rather than
///   reimplemented — the namespace-404 answer, the not-found envelope, the Atelier error shapes. If it
///   fails, its envelope is returned unchanged.
/// * **`handle_get` PAGINATES.** Editing a partial read and writing it back TRUNCATES THE DOCUMENT. The
///   request forces a full read (`max_bytes: 0`, `offset: 0`) AND the result is checked for
///   `truncated` anyway: the forcing is what should make it impossible, the check is what makes a
///   mistake in that reasoning loud instead of destructive.
/// * The write goes through `write_with_scm`, the same path `put` uses, so source control behaves
///   identically. Calling `do_write` directly would skip the checkout and fail with #5865 on an
///   SCM-enabled instance.
async fn handle_line_edit(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: IrisDocParams,
    elicitation_store: &crate::elicitation::ElicitationStore,
    checkout_cache: &crate::elicitation::CheckoutCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    use crate::tools::line_edit::{self, LineOp};

    let mode = DocMode::parse(&p.mode).unwrap_or(DocMode::InsertLines);
    let mode_name = mode.as_str();
    let name = match require_name(&p, mode_name) {
        Ok(n) => n,
        Err(e) => return e,
    };
    let ns = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));

    let Some(at) = p.at else {
        return err_json(
            "MISSING_PARAMS",
            &format!("iris_doc mode={mode_name} requires `at` — the 1-based line to act at."),
        );
    };

    // Build the operation before reading, so a malformed request costs no round trip.
    let op =
        match mode {
            DocMode::DeleteLines => LineOp::Delete {
                at,
                count: p.count.unwrap_or(1),
            },
            _ => match p.lines.clone() {
                Some(lines) => LineOp::Insert { at, lines },
                None => return err_json(
                    "MISSING_PARAMS",
                    "iris_doc mode=insert_lines requires `lines` — the lines to insert, without \
                     newlines.",
                ),
            },
        };

    // ── read ────────────────────────────────────────────────────────────────────────────────
    let get_params = IrisDocParams {
        mode: "get".into(),
        name: Some(name.clone()),
        names: vec![],
        // FORCE a complete, VERBATIM read. See the truncation note above.
        //
        // `shape` and `strip_license` are forced here for a reason that is not cosmetic: this
        // struct is finished with `..p.clone()`, so ANY get-side view parameter the caller passed
        // would be inherited by the read that this edit then writes back. A skeleton read would
        // write a class whose every method body had been replaced by a comment, and
        // `strip_license` would silently drop the copyright header of whatever was edited. Both
        // are total, silent content destruction, and `a_line_edit_never_inherits_a_partial_view`
        // is the test that keeps this forcing in place.
        max_bytes: Some(0),
        offset: 0,
        shape: None,
        strip_license: false,
        ..p.clone()
    };
    let got = handle_get(iris, client, get_params).await?;
    let payload = match result_payload(&got) {
        Some(v) => v,
        None => return Ok(got),
    };
    if payload["success"] != serde_json::Value::Bool(true) {
        // The read failed. Return its envelope verbatim — it already names the real cause.
        return Ok(got);
    }
    if read_was_truncated(&payload) {
        return err_json(
            "READ_TRUNCATED",
            &format!(
                "REFUSED: the read of {name} came back truncated, and editing a partial document \
                 would write back a TRUNCATED one — destroying everything past the cut. This should \
                 be impossible (the read forces max_bytes=0, offset=0), so treat it as a bug rather \
                 than retrying."
            ),
        );
    }
    let Some(content) = payload["content"].as_str() else {
        return err_json(
            "READ_UNREADABLE",
            &format!("The read of {name} returned no `content` to edit."),
        );
    };

    // ── modify ──────────────────────────────────────────────────────────────────────────────
    let (before, trailing_newline) = line_edit::split_lines(content);
    if let Err(bad) = line_edit::validate(&op, &before, p.expect.as_deref()) {
        let mut extra = serde_json::json!({
            "name": name, "namespace": ns, "mode": mode_name,
            "lines_total": before.len(),
        });
        // #626: where `expect` is now, so the retry needs no re-read. Present (possibly empty) on
        // every LINE_EXPECT_MISMATCH, absent on the other refusals.
        if matches!(bad, line_edit::EditError::ExpectMismatch { .. }) {
            extra["expected_found_at"] = serde_json::json!(bad.found_at());
        }
        return crate::tools::envelope::fail_with(bad.code(), &bad.message(), extra);
    }
    let after = line_edit::apply(&before, &op);
    let summary = line_edit::summarise(&before, &after, &op);
    let new_content = line_edit::join_lines(&after, trailing_newline);

    // ── brace balance (#577) ────────────────────────────────────────────────────────────────
    // Refused BEFORE the write: IRIS stores a method body whose braces it cannot match in its own
    // layout, so writing this state damages lines the edit never sent, and the read-back below can
    // only report that afterwards. Only a balanced-to-unbalanced transition is refused (see
    // `method_braces`), so a body already off, or one the counter misreads, does not block an edit.
    if name.to_ascii_lowercase().ends_with(".cls") && !p.allow_unbalanced {
        let broken = crate::tools::method_braces::newly_unbalanced(&before, &after);
        if !broken.is_empty() {
            return unbalanced_refusal(&broken, before.len());
        }
    }

    // ── write ───────────────────────────────────────────────────────────────────────────────
    let written = write_with_scm(
        iris,
        client,
        &name,
        &new_content,
        &ns,
        p.compile,
        p.allow_storage_regeneration,
        elicitation_store,
        checkout_cache,
    )
    .await?;
    // On failure return the write envelope unchanged: it carries the compile errors or the SCM
    // elicitation, which is what the caller has to act on. Attaching an edit summary to a failed write
    // would read as though the edit had landed.
    if !write_result_succeeded(&written) {
        return Ok(written);
    }
    let mut out = result_payload(&written).unwrap_or_else(|| serde_json::json!({"success": true}));
    out["mode"] = serde_json::Value::String(mode_name.to_string());
    out["line_edit"] = serde_json::to_value(&summary).unwrap_or(serde_json::Value::Null);

    // ── read back (#577) ────────────────────────────────────────────────────────────────────
    // The write landed, but IRIS does not always STORE what it was sent: it re-lays-out a method body
    // whose braces it parses as unbalanced, which an intermediate state of a line-edit sequence often
    // is, and the next edit then starts from the damaged text. The line count survives that, so the
    // summary above cannot show it. Re-read and compare.
    //
    // A stored text that is not the written text is a FAILURE, not a success with a footnote: a caller
    // that reads `success: true` moves on with a corrupted document. It carries `applied: true`
    // because the write DID land and repeating the edit would apply it twice on top of the damage.
    // A read-back that could not run is `unavailable` — unknown, never `verified`.
    let readback = read_back_after_edit(iris, client, &name, &ns, &after, p.compile).await;
    match &readback {
        line_edit::Readback::Verified => {}
        line_edit::Readback::VerifiedExceptBlankLines {
            first_line,
            lines_intended,
            lines_stored,
        } => {
            out["note"] = serde_json::Value::String(format!(
                "IRIS stored every non-blank line as written but added or dropped blank lines from \
                 line {first_line} on ({lines_intended} lines written, {lines_stored} stored; it keeps \
                 one blank line between members). Line numbers after that point moved: re-read with \
                 iris_doc(get) before the next positional edit."
            ));
        }
        line_edit::Readback::Unavailable { reason } => {
            out["warning"] = serde_json::Value::String(format!(
                "The edit was written but the document could not be re-read to check what IRIS \
                 stored: {reason}. Whether it matches is unknown; read it with iris_doc(get)."
            ));
        }
        line_edit::Readback::Differs { first_line, .. } => {
            let mut extra = out.clone();
            extra["readback"] = serde_json::to_value(&readback).unwrap_or(serde_json::Value::Null);
            extra["applied"] = serde_json::Value::Bool(true);
            extra["hint"] = serde_json::Value::String(
                "The edit WAS written; do NOT repeat it. Re-read the document with iris_doc(get) and \
                 repair the lines in `readback` (a full put of the corrected text is safest), or keep \
                 the braces balanced within each edit so IRIS stores the text as sent."
                    .into(),
            );
            return crate::tools::envelope::fail_with(
                "STORED_TEXT_DIFFERS",
                &format!(
                    "The edit was written, but the text IRIS stored differs from the text it wrote, \
                     starting at line {first_line} (see `readback`). IRIS re-lays-out method bodies \
                     whose braces it parses as unbalanced, and lines outside the edit can change."
                ),
                extra,
            );
        }
    }
    out["readback"] = serde_json::to_value(&readback).unwrap_or(serde_json::Value::Null);
    ok_json(out)
}

/// The #577 refusal: which methods the edit would leave unbalanced, and how to send it instead.
fn unbalanced_refusal(
    broken: &[crate::tools::method_braces::MethodBraces],
    lines_total: usize,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let describe = |m: &crate::tools::method_braces::MethodBraces| {
        let how = match m.excess {
            e if e > 0 => format!("{e} more `{{` than `}}`"),
            e if e < 0 => format!("{} more `}}` than `{{`", -e),
            _ => "a `}` that closes before its `{`".to_string(),
        };
        format!("{} (line {}): {how}", m.name, m.header_line)
    };
    let list: Vec<String> = broken.iter().map(describe).collect();
    crate::tools::envelope::fail_with(
        "UNBALANCED_METHOD_BODY",
        &format!(
            "Refused, nothing was written: after this edit the braces of {} no longer balance. IRIS \
             stores a method body whose braces it cannot match in its own layout, which changes \
             lines this edit did not send.",
            list.join("; ")
        ),
        serde_json::json!({
            "applied": false,
            "lines_total": lines_total,
            "unbalanced_methods": broken.iter().map(|m| serde_json::json!({
                "name": m.name, "header_line": m.header_line, "excess_open": m.excess,
            })).collect::<Vec<_>>(),
            "hint": "Send the opening and the closing brace in the same call: one insert_lines \
                     carrying the whole block, or a delete_lines that removes both. For a larger \
                     change, upload the finished class with iris_doc(mode=put).",
        }),
    )
}

/// Re-read `name` and compare it with `intended`, the lines the edit wrote.
///
/// Goes through `handle_get` with the same forced full, verbatim parameters as the edit's own read, so
/// it sees the stored text and not a view of it. A read that fails, truncates or carries no content is
/// `Unavailable` with the reason — never `Verified`, and never a difference it did not observe.
async fn read_back_after_edit(
    iris: &IrisConnection,
    client: &reqwest::Client,
    name: &str,
    ns: &str,
    intended: &[String],
    compiled: bool,
) -> crate::tools::line_edit::Readback {
    use crate::tools::line_edit::{self, Readback};
    let stored = match read_full_lines(iris, client, name, ns).await {
        Ok(lines) => lines,
        Err(why) => {
            return Readback::Unavailable {
                reason: format!("the read-back {why}"),
            }
        }
    };
    if compiled {
        // A compile makes IRIS generate the Storage block; those lines are the server's own.
        return line_edit::compare_readback(
            &line_edit::without_storage_blocks(intended),
            &line_edit::without_storage_blocks(&stored),
        );
    }
    line_edit::compare_readback(intended, &stored)
}

/// The whole stored text of `name`, as lines, read through `handle_get` with the forced full,
/// verbatim parameters, so it is the stored text and not a view of it. `Err` says why it could not be
/// read (phrased to follow "the read-back" or "the read"), and is never an empty document.
pub(crate) async fn read_full_lines(
    iris: &IrisConnection,
    client: &reqwest::Client,
    name: &str,
    ns: &str,
) -> Result<Vec<String>, String> {
    let get_params: IrisDocParams = serde_json::from_value(serde_json::json!({
        "mode": "get", "name": name, "namespace": ns, "max_bytes": 0
    }))
    .map_err(|e| format!("request could not be built: {e}"))?;
    let got = handle_get(iris, client, get_params)
        .await
        .map_err(|e| format!("call failed: {e:?}"))?;
    let Some(payload) = result_payload(&got) else {
        return Err("answered with no JSON payload".into());
    };
    if payload["success"] != serde_json::Value::Bool(true) {
        let why = payload["error"]
            .as_str()
            .or_else(|| payload["message"].as_str())
            .unwrap_or("no reason given");
        return Err(format!("failed: {why}"));
    }
    if read_was_truncated(&payload) {
        return Err("came back truncated".into());
    }
    let Some(content) = payload["content"].as_str() else {
        return Err("carried no `content`".into());
    };
    Ok(crate::tools::line_edit::split_lines(content).0)
}

/// Whether a `handle_get` payload came back paginated.
///
/// UNREACHABLE by construction on the line-edit path, because the read forces `max_bytes: 0` and
/// `offset: 0` — and `a_caller_supplied_max_bytes_cannot_cause_a_truncated_write` is the test that keeps
/// that forcing in place. This is the second line of defence: if the forcing is ever removed, the guard
/// turns a silent document truncation into a refusal.
///
/// A mutation removing the `if` therefore SURVIVES the handler tests and always will — nothing the mock
/// can return makes a forced-full read truncated. Its logic is tested directly instead, and that
/// asymmetry is stated rather than papered over.
fn read_was_truncated(payload: &serde_json::Value) -> bool {
    payload["truncated"] == serde_json::Value::Bool(true)
}

/// The JSON a handler put in its `CallToolResult`, for composing one handler out of another.
fn result_payload(r: &rmcp::model::CallToolResult) -> Option<serde_json::Value> {
    match r.content.first()? {
        rmcp::model::ContentBlock::Text(t) => serde_json::from_str(&t.text).ok(),
        _ => None,
    }
}

/// #327 item 2: whether a `test` asked for on an `iris_doc` call should actually be run.
///
/// Measured over 31,009 tool calls: `iris_doc(put)` is immediately followed by `iris_test` **579
/// times**. A boolean would only cover the 346 where the class written IS the class tested; a
/// STRING covers all 579, because in the other 233 the test lives beside the class
/// (`Hospital.BO.PatientDb` → `Hospital.Tests.BO.PatientDbTest`).
///
/// Keyed off the payload's `compiled`, not off the mode: every mode that compiles reports it the
/// same way, and a mode that never compiles has no key to be true. So this needs no list of modes
/// to keep in step with `DocMode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestGate {
    /// No `test` was asked for. Nothing is added to the payload — a caller who did not ask for a
    /// test must not have to read a field explaining that none ran.
    NotRequested,
    /// Run this pattern.
    Run(String),
    /// A test was asked for and the write itself did not succeed. The write's own envelope already
    /// carries the reason — a compile error, an SCM elicitation, a refusal — and is returned
    /// untouched; running the test would report a red for a class that is not there.
    SkippedCallFailed,
    /// The write succeeded and produced no compiled class. `compile_requested` separates the two
    /// ways that happens, because "you did not ask for a compile" and "this mode does not compile"
    /// need different fixes from the caller.
    SkippedNotCompiled { compile_requested: bool },
}

impl TestGate {
    /// The sentence that goes on the payload as `test_skipped`. `None` for the two cases that put
    /// nothing there: nothing was asked for, or the test is about to run.
    pub fn skipped_reason(&self) -> Option<String> {
        match self {
            TestGate::NotRequested | TestGate::Run(_) => None,
            TestGate::SkippedCallFailed => Some(
                "not run: this call did not succeed, so a test run would report a red for a class \
                 that was never written or never compiled. Fix what `error`/`error_code` names, \
                 then call again."
                    .into(),
            ),
            TestGate::SkippedNotCompiled {
                compile_requested: false,
            } => Some(
                "not run: `test` needs a COMPILED class and this call did not compile. Pass \
                 compile=true in the same call, or run iris_test yourself once the class is \
                 compiled."
                    .into(),
            ),
            TestGate::SkippedNotCompiled {
                compile_requested: true,
            } => Some(
                "not run: a compile was requested but the payload does not report a compiled \
                 class. Read `compile_errors` / `compile_console`, then call again."
                    .into(),
            ),
        }
    }
}

/// Decide the gate from what the caller asked for and what the write actually reported.
///
/// `payload` is the write's own JSON, `None` when the result carried nothing parseable — which is
/// treated as a failed call rather than as a class that compiled, since guessing the other way would
/// run a test against a state this code cannot see.
pub fn test_gate(test: Option<&str>, payload: Option<&serde_json::Value>) -> TestGate {
    let Some(pattern) = test.map(str::trim).filter(|t| !t.is_empty()) else {
        return TestGate::NotRequested;
    };
    let Some(v) = payload else {
        return TestGate::SkippedCallFailed;
    };
    if v["success"] != serde_json::Value::Bool(true) {
        return TestGate::SkippedCallFailed;
    }
    if v["compiled"] == serde_json::Value::Bool(true) {
        return TestGate::Run(pattern.to_string());
    }
    TestGate::SkippedNotCompiled {
        compile_requested: v["compile_requested"] == serde_json::Value::Bool(true),
    }
}

/// Put the test's own payload on the write's, under names that keep the two verdicts apart.
///
/// The write's `success` is NOT touched. The write landed; a red test is a fact about the code, not
/// about whether the document was stored, and collapsing them would make a red test look like a
/// failed write (and a failed write look like a red test). `test_ok` is the test's verdict, `test`
/// is its whole payload — error code, per-case failures and all.
pub fn attach_test_result(payload: &mut serde_json::Value, pattern: &str, test: serde_json::Value) {
    payload["test_pattern"] = serde_json::Value::String(pattern.to_string());
    payload["test_ok"] = serde_json::Value::Bool(test["success"] == serde_json::Value::Bool(true));
    payload["test"] = test;
}

async fn handle_put(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: IrisDocParams,
    elicitation_store: &crate::elicitation::ElicitationStore,
    checkout_cache: &crate::elicitation::CheckoutCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let ns = &namespace;

    // #327: `names` is READ NOWHERE in this function. Measured on master with a word-boundary scan
    // (`p\.names\b`, which correctly rejects `p.namespace`): handle_get reads it 5 times,
    // handle_delete 2, handle_put 0. So a caller passing `name` AND `names` had the single `name`
    // written, the rest discarded, and `success: true` returned — a partial write reported as a
    // whole one, which is the house rule's exact shape (CLAUDE.md) with data loss attached.
    //
    // This REFUSES rather than writing the batch. `put` has no multi-document machinery, and
    // inventing it here would pre-empt the separate multi-document-put item in #327. Refusing is
    // also the only answer that cannot lose content: the caller learns the rule and re-issues.
    if !p.names.is_empty() {
        return crate::tools::envelope::fail_with(
            "INVALID_PARAMS",
            &format!(
                "iris_doc mode=put writes ONE document and does not read `names`, so the {} name(s) \
                 you passed there would have been silently discarded. Pass a single `name` with its \
                 `content`, one call per document. `names` is for mode=get and mode=delete.",
                p.names.len()
            ),
            serde_json::json!({
                "mode": "put",
                "names_ignored": p.names,
                "names_supported_by": ["get", "delete"],
            }),
        );
    }

    // Elicitation resume — user answered a prior SCM dialog
    if let (Some(eid), Some(answer)) = (&p.elicitation_id, &p.elicitation_answer) {
        // #305: ONE lookup, matched once. Calling it twice would misreport: the first call removes
        // an expired entry, so the second sees NotFound and the user is told the id never existed.
        let looked_up = elicitation_store.lookup(eid);
        if let crate::elicitation::LookupResult::Found(pending) = looked_up {
            // #551: a grant answers the dialog of the tool that issued it. It is left in the store,
            // so the right tool can still redeem it.
            if pending.action != crate::elicitation::ElicitationAction::Put {
                return crate::tools::envelope::fail(
                    "ELICITATION_WRONG_TOOL",
                    &format!(
                        "Elicitation {eid} was not issued by iris_doc, so nothing was written. \
                         Answer it with {}.",
                        pending.action.redeemed_by()
                    ),
                );
            }
            elicitation_store.clear(eid);
            if answer.to_lowercase() != "yes" {
                return crate::tools::envelope::fail("WRITE_ABORTED", "User declined checkout");
            }
            // Finalize the checkout the user just approved. The pre-write check only
            // ran UserAction (which *offers* the dialog); the checkout is not actually
            // committed until AfterUserAction is called. Because do_write is a separate
            // HTTP job, the in-memory %SourceControl session from the pre-write check is
            // already gone — so without this the write hits ERROR #5865 "not checked out
            // of source control". AfterUserAction persists the checkout server-side.
            let after_code = crate::tools::scm::after_user_action_code(
                "%CheckOut",
                &pending.document,
                "yes",
                &iris.username,
                &iris.password,
            );
            // #342: this was `if let Ok(out) = ...`, which skipped the WHOLE block on an Err —
            // a transport failure, a 401, a timeout — and fell through to `checkout_cache.mark`
            // below, recording a checkout that never happened and then writing on that basis. The
            // comment above explains why AfterUserAction is called at all: without it the write
            // hits ERROR #5865 "not checked out of source control". When the call FAILS we got
            // exactly that, plus a cache entry that makes the next write skip its pre-write probe.
            //
            // The sibling at scm.rs already had a real Err arm. Two call sites for one operation,
            // one of which checked the error — and the correct one made this one look considered.
            match iris
                .execute_via_generator(&after_code, &pending.namespace, client)
                .await
            {
                Err(e) => {
                    return err_json(
                        crate::tools::scm::scm_error_code(&e.to_string()),
                        &format!(
                            "The checkout could not be finalized: {e}. The document was NOT \
                             checked out and nothing was written — a failed AfterUserAction is not \
                             a committed checkout. Retry, or check the SCM provider."
                        ),
                    );
                }
                Ok(out) => {
                    // #342: the FULL output, not `lines().next()`. after_user_action_code ends with
                    // `write $system.Status.GetErrorText(sc)`, and that returns the WHOLE %Status
                    // chain CRLF-joined — measured on 2026.1: a 2-error chain came back as
                    // "ERROR #5001: first cause\r\nERROR #5001: second cause". Taking the first
                    // line reported error 1 and discarded the rest, and on a checkout failure the
                    // specific cause is frequently the later element while the first is a generic
                    // wrapper. Empty still means success here — see the asymmetry pinned by
                    // `the_two_generators_disagree_about_empty` in scm.rs.
                    let out = out.trim();
                    if let Err((code, detail)) = crate::tools::scm::after_user_action_outcome(out) {
                        return err_json(code, &detail);
                    }
                }
            }
            // Checkout is now committed server-side — cache it so writes that follow
            // in quick succession skip the redundant pre-write probe.
            checkout_cache.mark(&pending.namespace, &pending.document);

            // User said yes — proceed with the stored content directly
            let resume_content = pending.content.as_deref().unwrap_or("");
            return do_write(
                iris,
                client,
                &pending.document,
                resume_content,
                &pending.namespace,
                p.compile,
                p.allow_storage_regeneration,
            )
            .await;
        }
        // Not found: say WHICH miss it was — the remedies differ. `looked_up` was consumed by the
        // `if let` above only on the Found arm, so this is the same single lookup, not a second one.
        return match looked_up {
            crate::elicitation::LookupResult::Expired => err_json(
                "ELICITATION_EXPIRED",
                "This elicitation has expired — they are held for 5 minutes. Re-run the write to \
                 get a new dialog.",
            ),
            _ => err_json(
                "ELICITATION_NOT_FOUND",
                "No elicitation with that id. Check the `elicitation_id` you sent; note the store \
                 is in-memory, so a server restart discards pending dialogs.",
            ),
        };
    }

    let name = match require_name(&p, "put") {
        Ok(n) => n,
        Err(r) => return r,
    };
    // #71: `Class <name>` in the content settles the type, so add the suffix instead of
    // letting Atelier answer "#16006 name is invalid" about a perfectly good class name.
    //
    // #537: `[Type=INT]` is the one header the content cannot settle alone — see `plan_put_name`.
    let name = match plan_put_name(&name, p.content.as_deref()) {
        PutNamePlan::AsGiven => name,
        PutNamePlan::Settled(fixed) => {
            tracing::info!(from = %name, to = %fixed, "iris_doc: added the missing document suffix");
            fixed
        }
        PutNamePlan::NeedsMacSiblingProbe { int, mac } => {
            let sibling = probe_mac_sibling(iris, client, ns, &mac).await;
            match int_put_outcome(&int, &mac, &sibling) {
                IntPut::Store(fixed) => {
                    tracing::info!(
                        from = %name, to = %fixed, sibling = %mac,
                        "iris_doc: [Type=INT] with no MAC beside it — storing the intermediate"
                    );
                    fixed
                }
                // Before the skeleton guard, before the ROUTINE header injection, before any SCM
                // checkout: the refusal costs one HEAD and leaves nothing half-finished.
                IntPut::Refuse { code, detail } => {
                    return crate::tools::envelope::fail_with(
                        code,
                        &detail,
                        serde_json::json!({
                            "mode": "put",
                            "namespace": ns,
                            "refused_document": int,
                            "generated_from": mac,
                            "fix": format!("iris_doc(mode=put, name='{mac}', compile=true)"),
                        }),
                    );
                }
            }
        }
    };
    let name = name.as_str();

    // #430 item 1: REFUSE a skeleton. `get(shape='skeleton')` replaces every method body with a
    // marker comment and drops the Storage block; writing that back would destroy both. Checked
    // here — before the ROUTINE header injection and before any SCM checkout — so the refusal
    // costs nothing and leaves no half-finished state.
    //
    // The guard reads `doc_shape::SKELETON_MARKER` rather than spelling the text again, so it
    // cannot drift from what the skeleton builder emits. It fails CLOSED: a class quoting the
    // marker in its own comments is refused too, which is the right direction for a write — a
    // false refusal costs one re-read, a false accept costs every method body in the class.
    if doc_shape::looks_like_a_skeleton(p.content.as_deref().unwrap_or("")) {
        return crate::tools::envelope::fail_with(
            "SKELETON_WRITE_REFUSED",
            &format!(
                "REFUSED: this content is a SKELETON, not source — it carries the marker \
                 \"{}\", which iris_doc(get, shape='skeleton') writes wherever it removed a \
                 method body. Writing it would replace every body in {name} with a comment and \
                 drop the generated Storage block. Re-read the document with shape='full' \
                 (or omit shape), edit THAT, and write it back.",
                doc_shape::SKELETON_MARKER
            ),
            serde_json::json!({
                "mode": "put",
                "marker": doc_shape::SKELETON_MARKER,
                "fix": "iris_doc(get, name, shape='full')",
            }),
        );
    }

    // Inject ROUTINE header for .mac/.inc if missing
    let raw_content = p.content.as_deref().unwrap_or("");
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    let routine_name = name.rsplit_once('.').map(|(n, _)| n).unwrap_or(name);
    let needs_header = !raw_content
        .trim_start()
        .to_uppercase()
        .starts_with("ROUTINE ");
    let content_owned: String;
    let content: &str = match ext.as_str() {
        "mac" if needs_header => {
            content_owned = format!("ROUTINE {}\n{}", routine_name, raw_content);
            &content_owned
        }
        "inc" if needs_header => {
            content_owned = format!("ROUTINE {} [Type=INC]\n{}", routine_name, raw_content);
            &content_owned
        }
        _ => raw_content,
    };

    write_with_scm(
        iris,
        client,
        name,
        content,
        ns,
        p.compile,
        p.allow_storage_regeneration,
        elicitation_store,
        checkout_cache,
    )
    .await
}

/// The ObjectScript the pre-write source-control probe runs.
///
/// Extracted (#418 §2/§3) because it was an inline `format!` inside `write_with_scm`, where no test
/// could read it — and both of its defects are only visible in the text.
///
/// **§3: it sent `msg` and dropped `target`.** CCR puts its dialog text in `target`, not `msg`: the
/// check-out prompt, and in TEST/UAT/LIVE a warning that changes there are for critical debugging
/// only and must be reverted. `iris_source_control`'s own `user_action_code` already wrote
/// `$select(msg'="":msg,target'="":target,1:"")`, so this snippet was the one copy that did not —
/// and the consequence was that the auto-check-out dialog in `iris_doc put` showed a generic
/// "requires checkout" line while the environment warning was discarded on the floor.
///
/// **It answered two different questions with one sentinel.** `NO_SCM` was written both when
/// `SourceControlClassGet()` returns `""` — genuinely no source control, where writing is correct —
/// and when the class exists but `SourceControlCreate` could not produce a session, which is the
/// #101 shape (a wrong password answers exactly here). The second is UNKNOWN, and reporting it as
/// "there is no source control" is how a document gets written outside a provider that was there
/// all along. It now writes `SCM_UNAVAILABLE` for that case, the same sentinel `scm_init_prefix`
/// uses, which `user_action_outcome` refuses.
fn scm_precheck_code(doc: &str, username: &str, password: &str) -> String {
    use crate::objectscript::os_str_expr;
    let doc_q = os_str_expr(doc);
    let user_q = os_str_expr(username);
    let pass_q = os_str_expr(password);
    // First inspect the MenuItems: if %UndoCheckout is offered, WE already hold the checkout, so we
    // must NOT re-run the %CheckOut probe. Re-invoking %CheckOut on a doc we already hold returns
    // action=1 ("needs confirmation dialog"), which made every chained edit on an already
    // checked-out doc re-elicit "requires checkout" forever. In that case emit a PROCEED sentinel.
    //
    // SourceControlCreate is used rather than %GetImplementationObject, which does not exist on any
    // IRIS version, and it gives a proper session that works over HTTP.
    let rec = crate::tools::scm::SCM_RECORD;
    format!(
        "set scmClass=##class(%Studio.SourceControl.Interface).SourceControlClassGet() \
         if scmClass=\"\" {{ set r={{}} set r.kind=\"none\" write \"{rec}\"_r.%ToJSON() }} \
         else {{ set sc=##class(%Studio.SourceControl.Interface).SourceControlCreate({user_q},{pass_q},.c,.f,.o) \
         set obj=$get(%SourceControl) \
         if '$IsObject(obj) {{ set r={{}} set r.kind=\"unavailable\" write \"{rec}\"_r.%ToJSON() }} \
         else {{ set hasUndoCheckout=0 \
         try {{ set rset=##class(%ResultSet).%New(\"%Studio.SourceControl.Interface:MenuItems\") \
         set sc=rset.Execute(\"%SourceMenu\",{doc_q},\"\") \
         while rset.Next() {{ if rset.GetData(2)&&(rset.GetData(1)=\"%UndoCheckout\") {{ set hasUndoCheckout=1 }} }} }} catch {{}} \
         if hasUndoCheckout {{ set r={{}} set r.kind=\"hold\" write \"{rec}\"_r.%ToJSON() }} \
         else {{ set action=0 set msg=\"\" set target=\"\" set reload=0 \
         set sc=obj.UserAction(0,\"%SourceMenu,%CheckOut\",{doc_q},\"\",.action,.target,.msg,.reload) \
         set r={{}} set r.kind=\"action\" set r.code=action set r.msg=msg set r.target=target \
         write \"{rec}\"_r.%ToJSON() }} }} }}"
    )
}

/// The probe snippet, for the e2e test in `scm.rs` that compiles every generator against a live
/// instance. `scm_precheck_code` stays private — this is the one caller outside this module, and it
/// is a test.
#[cfg(test)]
pub(crate) fn scm_precheck_code_for_test(doc: &str, username: &str, password: &str) -> String {
    scm_precheck_code(doc, username, password)
}

/// What the pre-write probe's output means for the write that is about to happen.
#[derive(Debug, PartialEq)]
pub(crate) enum Precheck {
    /// Write. `we_hold_checkout` is true only where the probe CONFIRMED we hold the document —
    /// never for "there is no source control", because then there is no checkout to cache.
    Proceed { we_hold_checkout: bool },
    /// Action 1: ask before writing. The message is the provider's own dialog text.
    Confirm(String),
    /// Do not write. `(error_code, detail)` — the caller hands these straight to `err_json`.
    Refuse(&'static str, String),
}

/// Classify the probe's output.
///
/// **#418 §2.** This decision used to be fifteen inline lines reading
/// `out.splitn(2, '|')` and `.parse::<u8>().ok().unwrap_or(0)`, and the `unwrap_or(0)` is the whole
/// bug: output that is not a code at all — a `<PROTECT>`, an `ERROR #…`, a provider `NOTICE` — came
/// out as action 0, which this function's caller reads as "proceed". So did every code other than 1
/// and 6, action 2 among them, which is how CCR says "your Perforce credentials are missing, here
/// is the login page". In each of those cases the document was written with no check-out.
///
/// It now goes through `user_action_outcome`, the same classifier `iris_source_control` uses, and
/// then through the same `CodeMeaning` table its two arms read. One classification, three callers.
///
/// Note which way the promotion runs: three outcomes that used to be "write it" are now refusals.
/// That is the affordable direction here — a refused write is retried after reading the message,
/// while a document written outside its source control diverges silently and is reverted by the
/// next `GetLatest`. `Empty` is included on purpose: the snippet writes a labelled record on every
/// path, so no output means it never ran rather than that it had nothing to say.
fn precheck_verdict(out: &str, doc: &str) -> Precheck {
    use crate::tools::scm::{
        parse_probe_record, undriveable_refusal, user_action_outcome, CodeMeaning, ProbeKind,
    };
    let out = out.trim();
    // #418 §1: the probe's three bare sentinels — `NO_SCM`, `SCM_UNAVAILABLE`, `PROCEED|` — are now
    // `kind` values on the same labelled record every other SCM snippet writes. Three consequences,
    // and the third is why it was worth doing rather than merely tidier:
    //
    //  * they are found wherever the hook's chatter put them, instead of having to be the whole
    //    output (`out == "NO_SCM"`) or its start (`out.starts_with("PROCEED")`);
    //  * `starts_with("PROCEED")` matched any output BEGINNING with it, so a provider line like
    //    "PROCEEDING WITH CHECKOUT" would have been read as "we already hold this document";
    //  * "no source control" and "the session could not be created" are different `kind`s rather
    //    than one sentinel answering two questions, which is the conflation that let a document be
    //    written outside a provider that was there all along.
    match parse_probe_record(out) {
        Some(ProbeKind::NoSourceControl) => Precheck::Proceed {
            we_hold_checkout: false,
        },
        Some(ProbeKind::WeHoldIt) => Precheck::Proceed {
            we_hold_checkout: true,
        },
        // Fall through to the shared classifier for an action record, a bare `SCM_UNAVAILABLE`
        // from `scm_init_prefix`, empty output, or anything unparseable.
        Some(ProbeKind::Action) | None => {
            let answer = match user_action_outcome(out) {
                Ok(v) => v,
                Err((c, detail)) => return Precheck::Refuse(c, detail),
            };
            let meaning = CodeMeaning::of(answer.code);
            let msg = answer.record.display().to_string();
            match meaning {
                CodeMeaning::NoDialog => Precheck::Proceed {
                    we_hold_checkout: false,
                },
                CodeMeaning::Confirm => Precheck::Confirm(msg),
                CodeMeaning::Declined => {
                    Precheck::Refuse("SCM_REJECTED", format!("Source control rejected: {msg}"))
                }
                // No window, no prompt, and no idea — all three mean the check-out did not happen,
                // so the write must not either.
                CodeMeaning::NeedsUi | CodeMeaning::Prompt | CodeMeaning::Undriveable => {
                    let (c, detail) = undriveable_refusal(meaning, answer.code, &msg, doc);
                    Precheck::Refuse(c, detail)
                }
            }
        }
    }
}

/// Run the SCM pre-write check, then write. `content` is the full document body to write.
// Args are all distinct scalars/handles threaded straight through from the tool entry point;
// bundling them into a struct would add indirection without clarifying anything.
#[allow(clippy::too_many_arguments)]
async fn write_with_scm(
    iris: &IrisConnection,
    client: &reqwest::Client,
    name: &str,
    content: &str,
    ns: &str,
    compile: bool,
    allow_storage_regeneration: bool,
    elicitation_store: &crate::elicitation::ElicitationStore,
    checkout_cache: &crate::elicitation::CheckoutCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    // Fast path: if we already checked this doc out earlier this session (cache hit), skip the
    // pre-write SCM probe entirely — it is one IRIS round-trip that returns the same "proceed"
    // answer every time on a chained write. A stale entry self-heals: the write below still
    // goes through IRIS, and if it is rejected we invalidate so the retry re-probes.
    if checkout_cache.is_checked_out(ns, name) {
        let result = do_write(
            iris,
            client,
            name,
            content,
            ns,
            compile,
            allow_storage_regeneration,
        )
        .await?;
        if !write_result_succeeded(&result) {
            // Cache was stale (checkout lost out-of-band) — drop it so the next call re-probes.
            checkout_cache.invalidate(ns, name);
        }
        return Ok(result);
    }

    // Whether the probe told us the doc is already writable by us (PROCEED / already checked out).
    // Only such a "we hold it" outcome is safe to cache — NOT "no source control at all",
    // where there is no checkout to remember.
    let we_hold_checkout = match scm_write_gate(iris, client, ns, name).await {
        Precheck::Proceed { we_hold_checkout } => we_hold_checkout,
        Precheck::Confirm(msg) => {
            let eid = elicitation_store.insert(
                name,
                crate::elicitation::ElicitationAction::Put,
                Some(content.to_string()),
                None,
                ns.to_string(),
            );
            return ok_json(serde_json::json!({
                "success": false,
                "elicitation_required": true,
                "elicitation_id": eid,
                "message": if msg.is_empty() { format!("{} requires checkout. Check out and write?", name) } else { msg.to_string() },
                "options": ["yes", "no"],
            }));
        }
        Precheck::Refuse(code, detail) => return err_json(code, &detail),
    };

    let result = do_write(
        iris,
        client,
        name,
        content,
        ns,
        compile,
        allow_storage_regeneration,
    )
    .await?;
    // Remember the checkout only when the probe confirmed we hold it AND the write landed, so
    // the next chained edit skips the probe. Never cache when there is no SCM (nothing to hold).
    if we_hold_checkout && write_result_succeeded(&result) {
        checkout_cache.mark(ns, name);
    }
    Ok(result)
}

/// The pre-write source-control decision, for every writer of a document: `iris_doc put` (through
/// [`write_with_scm`]) and, since #596, the production-class write of `iris_production_item`. One
/// function, so the two cannot come to disagree about when a write needs a checkout.
///
/// #418: the `Err` arm. This was `if let Ok(out) = …`, so a transport failure, a 401 or a
/// timeout skipped the whole block and the write went ahead — the same defect #342 fixed at the
/// SIBLING call site, left standing here because the two paths know different things.
///
/// It is settled in the refusing direction, and the deciding argument is NOT symmetry with the
/// sibling. It is that this repo already has the answer on record, as the reviewed remedy for
/// `SCM_UNAVAILABLE`: *"this means UNKNOWN, not 'not under source control' — check the provider
/// is configured before treating the document as free."* A probe that could not run produces
/// exactly that state, and writing on it treats unknown as free.
///
/// What this costs, stated plainly because it is a real behaviour change: on an instance where
/// `execute_via_generator` cannot run — it PUTs and compiles a scratch class, so a caller
/// without that privilege is the case — `iris_doc put` now refuses where it previously wrote.
/// It refuses WITH the transport error, so the cause is in front of whoever hit it, which the
/// silent write never was. The affordable error is the one you can read.
pub(crate) async fn scm_write_gate(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    name: &str,
) -> Precheck {
    let scm_check = scm_precheck_code(name, &iris.username, &iris.password);
    match iris.execute_via_generator(&scm_check, ns, client).await {
        Err(e) => Precheck::Refuse(
            crate::tools::scm::scm_error_code(&e.to_string()),
            format!(
                "The pre-write source-control check could not run: {e}. Nothing was written. \
                 A check that did not run is not a document that needs no checkout — if this \
                 namespace has a source-control provider, writing now would put the document \
                 outside it. Resolve the error above, or check the document out explicitly \
                 with iris_source_control(action=checkout) and retry."
            ),
        ),
        Ok(out) => precheck_verdict(out.trim(), name),
    }
}

/// Inspect a `do_write` result and report whether the write succeeded (JSON `success:true`).
fn write_result_succeeded(result: &rmcp::model::CallToolResult) -> bool {
    result
        .content
        .first()
        .and_then(|c| c.as_text())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t.text).ok())
        .map(|v| v["success"] == serde_json::Value::Bool(true))
        .unwrap_or(false)
}

/// #418 §2/§3: the pre-write source-control probe.
///
/// In-file rather than in `tests/`, because `precheck_verdict` and `scm_precheck_code` are private.
/// Making them `pub` to test them would widen the crate's surface to reach an internal decision —
/// and that decision being unreachable from a test is precisely why it carried `unwrap_or(0)` for as
/// long as it did: the only way to exercise it was through an async handler behind an HTTP round
/// trip to a source-controlled instance.
#[cfg(test)]
mod scm_precheck_tests {
    use super::*;

    fn code() -> String {
        scm_precheck_code("My.Pkg.Cls.cls", "_SYSTEM", "SYS")
    }

    /// What the probe actually writes, so these tests speak the real wire format.
    fn rec(json: &str) -> String {
        format!("{}{json}", crate::tools::scm::SCM_RECORD)
    }

    /// §3. CCR puts the check-out prompt — and in TEST/UAT/LIVE the warning that changes there must
    /// be reverted — in `target`, not `msg`. The snippet sent `msg` alone, so the warning was
    /// discarded and the caller saw a generic line.
    ///
    /// Both fields now cross the wire as their own record fields. That is stronger than the
    /// `$select(msg,target,"")` this first used: the select returned ONE string and lost which of
    /// the two it came from, and `NeedsUi` needs the address specifically.
    #[test]
    fn the_probe_sends_msg_and_target_as_separate_fields() {
        let c = code();
        assert!(
            c.contains("set r.msg=msg"),
            "the probe does not send msg:\n{c}"
        );
        assert!(
            c.contains("set r.target=target"),
            "the probe does not send target, so a CCR dialog arrives empty:\n{c}"
        );
        // And neither of the forms that LOSE one of them.
        assert!(
            !c.contains(concat!("action_", "\\\"|\\\"")),
            "the probe still writes the bare pipe form:\n{c}"
        );
        assert!(
            !c.contains("$select(msg"),
            "the probe still collapses msg and target in ObjectScript, so which one arrived is \
             unknowable:\n{c}"
        );
    }

    /// The probe and the tool must write the SAME record, or the two paths see different answers
    /// from the same provider. #418 §3 exists because they did not.
    #[test]
    fn the_probe_and_the_tool_write_the_same_record() {
        let tool = crate::tools::scm::user_action_code("%CheckOut", "D.cls", "u", "p");
        let probe = code();
        for part in [
            crate::tools::scm::SCM_RECORD,
            "%ToJSON()",
            "set r.kind=",
            "set r.code=action",
            "set r.msg=msg",
            "set r.target=target",
        ] {
            assert!(
                tool.contains(part),
                "the tool's snippet lacks {part:?}:\n{tool}"
            );
            assert!(
                probe.contains(part),
                "the probe's snippet lacks {part:?}:\n{probe}"
            );
        }
    }

    /// Two different questions used to get the same answer. `NO_SCM` was written both when
    /// `SourceControlClassGet()` returns `""` — genuinely no source control, where writing is
    /// correct — and when the class exists but no session could be created, which is UNKNOWN (the
    /// #101 shape, reached by a wrong password). They are different record `kind`s now.
    #[test]
    fn a_dead_scm_session_is_not_reported_as_no_source_control() {
        let c = code();
        assert_eq!(
            c.matches(r#"set r.kind="none""#).count(),
            1,
            "the `no source control` kind is written from more than one place:\n{c}"
        );
        assert_eq!(
            c.matches(r#"set r.kind="unavailable""#).count(),
            1,
            "the `session could not be created` kind is missing or duplicated:\n{c}"
        );
        // And it is the right branch that writes each: the class test comes first.
        let at_class = c.find(r#"if scmClass="""#).expect("the class test");
        let at_none = c.find(r#"set r.kind="none""#).expect("the none kind");
        let at_obj = c.find("if '$IsObject(obj)").expect("the object test");
        let at_unavail = c
            .find(r#"set r.kind="unavailable""#)
            .expect("the unavailable kind");
        assert!(
            at_class < at_none,
            "`none` is not written by the class branch:\n{c}"
        );
        assert!(
            at_obj < at_unavail,
            "`unavailable` is not written by the object branch:\n{c}"
        );
        // CONTROL: these patterns match the BUILT string, not the escaping of the Rust source.
        // The first version searched for the source spelling (`set r.kind=\"none\"`), found zero,
        // and reported it as "written from more than one place" — a pattern that cannot match is
        // not a measurement. So assert something that MUST be present.
        assert!(
            c.contains("set r.kind=") && c.contains("IADSCM|"),
            "the patterns in this test cannot match this snippet at all:\n{c}"
        );
        // The old bare sentinels are gone, so nothing can match them by accident.
        for old in ["\"NO_SCM\"", "\"PROCEED|\""] {
            assert!(!c.contains(old), "the snippet still writes {old}:\n{c}");
        }
    }

    /// The document name and the credentials go through the same quoting as every other snippet in
    /// this server. The probe used to do its own `"` doubling and nothing else.
    #[test]
    fn the_probe_quotes_through_os_str_expr() {
        let c = scm_precheck_code(r#"Od"d.cls"#, "u\"s", "p\"w");
        assert!(
            c.contains(r#"Od""d.cls"#),
            "document name not escaped:\n{c}"
        );
        assert!(c.contains(r#"u""s"#), "username not escaped:\n{c}");
        assert!(c.contains(r#"p""w"#), "password not escaped:\n{c}");
    }

    // ── precheck_verdict ─────────────────────────────────────────────────────

    /// THE CONTROL FOR EVERY REFUSAL BELOW. No source-control class in the namespace is the
    /// overwhelmingly common case, and it must still write. A change that refused here would break
    /// every `iris_doc put` on every ordinary instance, and all the refusal tests would still pass.
    #[test]
    fn no_source_control_still_writes_and_is_not_cached() {
        assert_eq!(
            precheck_verdict(&rec(r#"{"kind":"none"}"#), "D.cls"),
            Precheck::Proceed {
                we_hold_checkout: false
            },
            "a namespace with no source control no longer accepts writes"
        );
        // And it is found after the hook's chatter, not only as the whole output. The old test
        // asserted `out == "NO_SCM"`, which a single NOTICE line defeated.
        let noisy = format!("NOTICE: something\n{}\n", rec(r#"{"kind":"none"}"#));
        assert_eq!(
            precheck_verdict(&noisy, "D.cls"),
            Precheck::Proceed {
                we_hold_checkout: false
            },
            "a hook NOTICE hid the `no source control` answer"
        );
    }

    /// Holding the checkout proceeds AND is cacheable — different facts, and only this one licenses
    /// the cache.
    #[test]
    fn holding_the_checkout_proceeds_and_is_cacheable() {
        assert_eq!(
            precheck_verdict(&rec(r#"{"kind":"hold"}"#), "D.cls"),
            Precheck::Proceed {
                we_hold_checkout: true
            }
        );
        // Action 0 proceeds WITHOUT licensing the cache: nothing said we hold the document.
        assert_eq!(
            precheck_verdict(&rec(r#"{"kind":"action","code":0}"#), "D.cls"),
            Precheck::Proceed {
                we_hold_checkout: false
            },
            "action 0 was cached as a held checkout, which it is not"
        );
        // The old sentinel was matched with `starts_with("PROCEED")`, so any output BEGINNING with
        // it counted — a provider line like this one would have claimed we hold the document.
        assert!(
            matches!(
                precheck_verdict("PROCEEDING WITH CHECKOUT", "D.cls"),
                Precheck::Refuse(..)
            ),
            "a prefix match still reads provider prose as `we hold this document`"
        );
    }

    /// §2, the headline. `unwrap_or(0)` turned every unparseable answer into action 0, which this
    /// caller reads as "write it".
    #[test]
    fn unparseable_output_does_not_become_permission_to_write() {
        for raw in [
            "<PROTECT>zCheckOut+4^%Studio.SourceControl.ISC.1",
            "ERROR #5865: Document is not checked out",
            "NOTICE: no Perforce user is defined for this namespace",
        ] {
            match precheck_verdict(raw, "D.cls") {
                Precheck::Refuse(code, detail) => {
                    assert!(!code.is_empty(), "empty error code for {raw:?}");
                    assert!(
                        detail.contains(raw) || detail.len() > 20,
                        "the refusal for {raw:?} says nothing useful: {detail}"
                    );
                }
                other => panic!("{raw:?} was answered with {other:?}, so the write proceeds"),
            }
        }
    }

    /// The CCR login page — the one that writes a document outside source control today.
    #[test]
    fn the_login_page_refuses_and_hands_over_the_address() {
        let url = "https://ccr.example/csp/ccr/login.csp";
        let out = rec(&format!(r#"{{"kind":"action","code":2,"target":"{url}"}}"#));
        match precheck_verdict(&out, "D.cls") {
            Precheck::Refuse(code, detail) => {
                assert_eq!(code, crate::tools::scm::SCM_NEEDS_UI);
                assert!(
                    detail.contains(url),
                    "the page is not in the refusal: {detail}"
                );
            }
            other => panic!("action 2 was answered with {other:?}"),
        }
    }

    /// Every code the probe cannot drive refuses. Stated over the whole `u8` rather than a handful,
    /// because the defect was precisely that the un-enumerated ones fell through.
    #[test]
    fn no_action_code_outside_zero_and_one_permits_a_write() {
        for c in 0u8..=255 {
            let out = rec(&format!(
                r#"{{"kind":"action","code":{c},"msg":"something"}}"#
            ));
            let v = precheck_verdict(&out, "D.cls");
            let proceeds = matches!(v, Precheck::Proceed { .. });
            assert_eq!(
                proceeds,
                c == 0,
                "action {c} proceeds={proceeds}; only 0 may, and it answered {v:?}"
            );
            if c != 0 && c != 1 {
                assert!(
                    matches!(v, Precheck::Refuse(..)),
                    "action {c} is neither a write, a question, nor a refusal: {v:?}"
                );
            }
        }
    }

    /// Empty is not consent. The snippet writes a record on every path, so silence means it never
    /// ran.
    #[test]
    fn silence_is_not_permission_to_write() {
        for raw in ["", "   ", "\n\n"] {
            assert!(
                matches!(precheck_verdict(raw, "D.cls"), Precheck::Refuse(..)),
                "{raw:?} was read as permission to write"
            );
        }
    }

    /// A dead SCM session refuses, whether it arrives as the probe's record kind or as the bare
    /// sentinel `scm_init_prefix` writes.
    #[test]
    fn a_dead_scm_session_refuses() {
        for out in [
            "SCM_UNAVAILABLE".to_string(),
            rec(r#"{"kind":"unavailable"}"#),
        ] {
            match precheck_verdict(&out, "D.cls") {
                Precheck::Refuse(code, _) => assert_eq!(
                    code, "SCM_UNAVAILABLE",
                    "a dead session did not reach the caller as SCM_UNAVAILABLE: {out}"
                ),
                other => panic!("a dead session was answered with {other:?}"),
            }
        }
    }

    /// Action 1 asks, and it asks with the PROVIDER's words — including the lines after the first.
    /// CCR's environment warning is multi-line, and "revert this afterwards" is never line one.
    #[test]
    fn the_question_carries_every_line_the_provider_sent() {
        let out = rec(
            r#"{"kind":"action","code":1,"msg":"Check out My.Cls.cls?\nTHIS IS THE LIVE ENVIRONMENT.\nRevert when done."}"#,
        );
        match precheck_verdict(&out, "My.Cls.cls") {
            Precheck::Confirm(msg) => {
                assert!(msg.contains("LIVE"), "line 2 was dropped: {msg:?}");
                assert!(
                    msg.contains("Revert when done."),
                    "line 3 was dropped: {msg:?}"
                );
            }
            other => panic!("action 1 was answered with {other:?}"),
        }
    }

    /// Source control declining is a real answer, not a malfunction. The `execute` arm used to call
    /// code 6 "Unexpected action code 6".
    #[test]
    fn a_policy_refusal_is_reported_as_a_policy_refusal() {
        let out = rec(r#"{"kind":"action","code":6,"msg":"Locked by release manager"}"#);
        match precheck_verdict(&out, "D.cls") {
            Precheck::Refuse(code, detail) => {
                assert_eq!(code, "SCM_REJECTED");
                assert!(detail.contains("release manager"), "{detail}");
            }
            other => panic!("action 6 was answered with {other:?}"),
        }
    }
}

// #331: `storage_strip_blocked_message` lived here — the STORAGE_STRIP_BLOCKED text that #217
// rewrote so the FIX preceded the bypass. It is deleted with the refusal it worded, not because #217
// was wrong: its wording was right for a refusal that had to exist. Nothing strips Storage any more
// (the parser accepts it — measured on 2025.3 and 2026.1), so there is no refusal to word, and its
// first instruction — delete the block and write again — is the data-layout loss this issue is about.
// `strip_cls_suffix` went with it: the refusal was its only production caller.

/// What Atelier said about a document upload.
///
/// Measured against IRIS for Health 2026.1 (`PUT /api/atelier/v1/{ns}/doc/{name}`), because the
/// obvious reading of the response is wrong in both directions:
///
/// | outcome | HTTP | `status.errors` | `result.status` |
/// |---|---|---|---|
/// | created | 201 | `[]` | `""` |
/// | updated | 200 | `[]` | `""` |
/// | refused, illegal header line (#16021) | 200 | `[]` | the error |
/// | refused, no class definition (#16022) | 200 | `[]` | the error |
/// | refused, class name is not the document name (#16023) | 201 | `[]` | the error |
///
/// Neither signal the caller is tempted to read can separate a refusal from a success:
/// `status.errors` is EMPTY on every refusal above, and the HTTP code is 200 for a successful
/// UPDATE and 201 for a REFUSED name mismatch. `result.status` is the only field that
/// distinguishes them, and it was the one field never read — so a document Atelier threw away
/// was reported `success: true`, with an `open_uri` naming a document that does not exist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentWrite {
    /// Atelier reported nothing against the document. It is stored.
    Stored,
    /// Atelier accepted the REQUEST and refused the DOCUMENT, naming why.
    Refused(String),
    /// The body carried neither an error nor a `result.status` of any kind, so this server said
    /// nothing either way. Deliberately not `Stored`: "no refusal was reported" and "the write
    /// landed" are different claims, and collapsing them is the defect this enum exists to stop.
    Unreported,
}

/// Classify an Atelier document-PUT response body.
///
/// The HTTP status is deliberately NOT an input: the table above shows it cannot discriminate, so
/// taking it would invite a caller to believe a 201 means stored.
pub fn classify_document_write(put_body: &serde_json::Value) -> DocumentWrite {
    // The transport/Atelier-level channel (build 110's SetTextFromString NULL-namespace bug via
    // the web gateway arrives here). Read first: when populated it is the more specific complaint.
    if let Some(first) = put_body["status"]["errors"]
        .as_array()
        .and_then(|errs| errs.first())
    {
        return DocumentWrite::Refused(
            first["error"]
                .as_str()
                .unwrap_or("Document upload failed")
                .to_string(),
        );
    }
    // The document-level channel. An ABSENT key is not an empty one, which is the whole of the
    // third case: this server reported no outcome, and that is not the same as reporting success.
    match put_body["result"]["status"].as_str() {
        Some(s) if s.trim().is_empty() => DocumentWrite::Stored,
        Some(s) => DocumentWrite::Refused(s.to_string()),
        None => DocumentWrite::Unreported,
    }
}

/// A document's IRIS version in an Atelier `/doc` answer (GET, PUT, or a 409's server copy).
fn doc_version(body: &serde_json::Value) -> String {
    body["result"]["ts"].as_str().unwrap_or("").to_string()
}

/// #417: the IRIS version of each document as this process last read or wrote it, which a checked
/// write (`server` or `none` mode) names as its base. Per server and namespace; a name differing only in case is
/// the same document to Atelier's routes.
fn seen_versions() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    SEEN.get_or_init(Default::default)
}

fn version_key(iris: &IrisConnection, namespace: &str, name: &str) -> String {
    format!(
        "{}|{}|{}",
        iris.base_url,
        namespace.to_ascii_uppercase(),
        name.to_ascii_lowercase()
    )
}

fn remember_version(iris: &IrisConnection, namespace: &str, name: &str, ts: &str) {
    if ts.is_empty() {
        return;
    }
    if let Ok(mut m) = seen_versions().lock() {
        m.insert(version_key(iris, namespace, name), ts.to_string());
    }
}

fn seen_version(iris: &IrisConnection, namespace: &str, name: &str) -> Option<String> {
    seen_versions()
        .lock()
        .ok()?
        .get(&version_key(iris, namespace, name))
        .cloned()
}

/// The source-control mode of the connection being written to, as the write path sees it: the
/// connection's own config (S5: each instance can differ), else the process-wide setting.
fn active_scm_mode(iris: &IrisConnection) -> crate::scm_mode::ScmMode {
    #[cfg(test)]
    if let Some(m) = SCM_MODE_FOR_TEST.with(|c| c.get()) {
        return m;
    }
    iris.scm_mode()
}

/// Whether a write names its base version instead of overwriting: in `server` and `none` modes,
/// where the namespace is the truth.
fn write_is_checked(iris: &IrisConnection) -> bool {
    active_scm_mode(iris).namespace_is_truth()
}

// The mode for a test on this thread, so no test sets a process-wide variable under the others.
#[cfg(test)]
thread_local! {
    static SCM_MODE_FOR_TEST: std::cell::Cell<Option<crate::scm_mode::ScmMode>> =
        const { std::cell::Cell::new(None) };
}

/// A checked write refused: IRIS holds a version this session did not read.
fn doc_conflict(
    iris: &IrisConnection,
    name: &str,
    based_on: Option<&str>,
    server_ts: &str,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let server = if server_ts.is_empty() {
        String::new()
    } else {
        format!(" ({server_ts})")
    };
    let why = match based_on {
        Some(ts) => format!(
            "IRIS holds a newer version{server} than the one this session read ({ts}): someone \
             saved it in the meantime"
        ),
        None => format!(
            "it exists in IRIS{server} and this session has not read it, so the put would \
             overwrite a version nobody here looked at"
        ),
    };
    let mode = active_scm_mode(iris).as_str();
    crate::tools::envelope::fail_with(
        "DOC_CONFLICT",
        &format!(
            "'{name}' was NOT written: {why}. In source-control mode '{mode}' (source_control in the \
             connection's config, IRIS_INTEROP_SCM or .claude/iis-scm) the namespace is the truth, so a put never overwrites it blindly. \
             Read it with iris_doc(mode='get', name='{name}'), apply your change to that version, \
             then put it again."
        ),
        serde_json::json!({
            "name": name,
            "based_on": based_on,
            "server_version": if server_ts.is_empty() { None } else { Some(server_ts) },
            "scm_mode": mode,
        }),
    )
}

async fn do_write(
    iris: &IrisConnection,
    client: &reqwest::Client,
    name: &str,
    content: &str,
    namespace: &str,
    compile_after: bool,
    allow_storage_regeneration: bool,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    // #331: THE SOURCE IS WRITTEN UNTOUCHED. Storage blocks are no longer stripped.
    //
    // WHY IT USED TO STRIP. `doc.rs` carried "IRIS 2025.1 UDL parser (#5559) fails on Storage XML",
    // stripped every block unconditionally — nothing consulted the server version — and then refused
    // the write rather than discard a layout silently. The refusal was right; the strip it was
    // guarding against was the problem.
    //
    // WHY IT NO LONGER DOES. Measured on two writable throwaway instances, through plain Atelier REST
    // so the transport itself was under test:
    //
    //   2025.3 (ci.yml's tag then)     PUT 201 errors:[]   compile 200 errors:[]   block preserved
    //   2026.1 (Build 235U)            PUT 200 errors:[]   compile 200 errors:[]   block preserved
    //
    // Read back after compile, the slot list (`%%CLASSNAME`, then each property in order) and
    // `<DataLocation>` were byte-intact on both. So the strip removed a block the server would have
    // accepted, and the guard then refused the write BECAUSE the strip had happened: a loop entirely
    // of our own making. `iris_doc(get)` returns the generated block, so every get -> edit -> put of
    // a compiled %Persistent class hit it — and the refusal's own first instruction, "delete the
    // Storage block and write the class again", is the data-layout loss reached by the other door.
    //
    // WHY PASSING IT THROUGH IS THE ONLY SAFE OPTION. A generated block is not derivable from the
    // current property set: IRIS mints arbitrary global names (`Ens.Config.Credentials` stores to
    // `^Ens.Conf.CredentialsD`) and tracks slots across properties added, deleted and renamed, so a
    // deleted property's slot stays vacant to keep the survivors in place. Regeneration re-packs, and
    // a stored row is a $list addressed by slot number — slot 3 stops being `Username` while every
    // existing row still holds the old layout. Nothing errors, and both may be strings.
    //
    // Not verified: 2025.1 itself, whose community licence has expired, so the container will not
    // start. If the limitation was ever real there it was fixed by 2025.3. A version gate can be
    // added if that support is required; `strip_storage_blocks` and its unit tests are kept for
    // exactly that, unused on this path.
    let content_for_write = content;
    let _ = allow_storage_regeneration; // retired (#331); see the field's doc comment

    // Name the methods that will run ObjectScript at COMPILE time. This is reported on
    // every write and refused only when the caller asked for that (IRIS_BLOCK_CODEGEN=1)
    // — see `compile_time_methods` for why the default is to inform rather than block.
    let generators = compile_time_methods(content_for_write);
    if !generators.is_empty() && block_compile_time_code() {
        return crate::tools::envelope::fail_with(
            "COMPILE_TIME_CODE_BLOCKED",
            &format!(
                "'{name}' declares CodeMode = objectgenerator on {} ({}). A generator body \
                 runs at compile time under the identity of whoever compiles the class, not \
                 only this connection. IRIS_BLOCK_CODEGEN is set, so the write was refused. \
                 Unset it to allow generator methods.",
                if generators.len() == 1 {
                    "one method"
                } else {
                    "these methods"
                },
                generators.join(", ")
            ),
            serde_json::json!({
                "name": name,
                "compile_time_methods": generators,
                "blocked_by": "IRIS_BLOCK_CODEGEN=1",
            }),
        );
    }
    let lines: Vec<&str> = content_for_write.lines().collect();

    // #417: in `server` and `none` modes the namespace is the truth, so the write is CHECKED: it
    // names the version this session read (`If-None-Match`), and Atelier answers 409 when IRIS
    // holds another one. A document this session never read goes with no header, which Atelier
    // refuses for an existing document and accepts for a new one. In `client` mode (I-4)
    // `?ignoreConflict=1`: IRIS accepts the write unconditionally.
    let checked = write_is_checked(iris);
    let based_on = if checked {
        seen_version(iris, namespace, name)
    } else {
        None
    };
    let url = iris.versioned_ns_url(
        namespace,
        &format!(
            "/doc/{}{}",
            urlencoding::encode(name),
            if checked { "" } else { "?ignoreConflict=1" }
        ),
    );

    // Retry transient same-document locks (423) / conflicts (409). The `?ignoreConflict=1` flag avoids
    // 409 version conflicts but NOT the 423 lock taken when another write/compile of the same doc is in
    // flight (reproduced under concurrency), so a bounded retry is still needed — also for the
    // cross-process case (multiple MCP processes) the in-process compile gate cannot coordinate. A
    // checked write's 409 is an answer, not contention, and is not retried.
    let put_body = serde_json::json!({"enc": false, "content": lines});
    let resp = match crate::tools::concurrency::send_with_retry_on(
        || {
            let req = client
                .put(&url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&put_body);
            match &based_on {
                Some(ts) => req.header("If-None-Match", ts),
                None => req,
            }
        },
        false,
        !checked,
    )
    .await
    {
        Ok(v) => v,
        // #598: the PUT may have been stored; it was not sent again.
        Err(e) if crate::tools::concurrency::may_have_reached_iris(&e) => {
            return crate::tools::run_may_still_be_going_timeout(
                &crate::tools::concurrency::unanswered(&format!("the write of {name}"), &e),
            )
        }
        Err(e) => return crate::tools::envelope::transport_fail("do_write", &e.to_string()),
    };

    if checked && resp.status().as_u16() == 409 {
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        return doc_conflict(iris, name, based_on.as_deref(), &doc_version(&body));
    }
    if !resp.status().is_success() {
        return http_err(resp, Some(name)).await;
    }
    // #566: a document Atelier REFUSED arrives as 2xx with an EMPTY `status.errors` and the
    // refusal in `result.status`. Reading only `status.errors` reported every one of those as a
    // success, handing back an `open_uri` for a document that was never stored — and marking the
    // source-control checkout held, because `write_result_succeeded` reads the same `success`.
    // `classify_document_write` carries the measured table; the HTTP code is not a discriminator.
    let put_body: serde_json::Value = resp.json().await.unwrap_or_default();
    match classify_document_write(&put_body) {
        DocumentWrite::Stored => remember_version(iris, namespace, name, &doc_version(&put_body)),
        DocumentWrite::Refused(msg) => return err_json("UPLOAD_FAILED", &msg),
        DocumentWrite::Unreported => {
            return err_json(
                "UPLOAD_UNCONFIRMED",
                &format!(
                    "The server answered the upload of '{name}' with no outcome at all: no error, \
                     and no result status. Whether the document is stored is unknown, so this is \
                     not reported as a write. Read it back with iris_doc(mode='get', name='{name}') \
                     and compare it with what you sent before writing again."
                ),
            );
        }
    }

    // Write open hint for VS Code auto-open
    crate::tools::write_open_hint(namespace, name);

    let open_uri = format!("isfs://{}/{}", namespace, name);

    if compile_after {
        let compile_url = iris.versioned_ns_url(namespace, "/action/compile?flags=cuk");
        let compile_body = serde_json::json!([name]);
        // Atelier 400s ANY overlapping compile, so serialize compiles in-process (the gate) and retry
        // the transient empty-body 400 / locks (covers cross-process collisions the gate can't see).
        // The permit is held until the end of this block.
        let _compile_permit = crate::tools::concurrency::compile_gate().acquire().await;
        let compile_resp = crate::tools::concurrency::send_with_retry(
            || {
                client
                    .post(&compile_url)
                    .basic_auth(&iris.username, Some(&iris.password))
                    .json(&compile_body)
            },
            true,
        )
        .await;

        let (compile_ok, compile_errors, compile_console) = match compile_resp {
            // #598: the document IS stored, and its compile may still be running. Not a failed
            // compile: `compiled: false` would say it ran and failed, which nobody knows, so it is
            // `null`: set, as on every other outcome, and neither yes nor no.
            Err(e) if crate::tools::concurrency::may_have_reached_iris(&e) => {
                return crate::tools::run_may_still_be_going_timeout_with(
                    &crate::tools::concurrency::unanswered(&format!("the compile of {name}"), &e),
                    serde_json::json!({"name": name, "stored": true, "compile_requested": true, "compiled": null}),
                );
            }
            Err(e) => (false, vec![e.to_string()], vec![]),
            // A non-2xx compile response is a FAILURE, not success. Previously the code fell straight to
            // `r.json().unwrap_or_default()`, and Atelier's empty-body 400 (returned when a compile
            // overlaps another under concurrency) parsed to null → no errors → `compiled: true`, a silent
            // false positive. Surface it honestly with the status + body and a retry hint.
            Ok(r) if !r.status().is_success() => {
                let status = r.status();
                let body: String = r
                    .text()
                    .await
                    .unwrap_or_default()
                    .trim()
                    .chars()
                    .take(500)
                    .collect();
                let msg = if body.is_empty() {
                    format!(
                        "compile HTTP {status} (empty body — likely an overlapping concurrent compile; \
                         retry after a short backoff)"
                    )
                } else {
                    format!("compile HTTP {status}: {body}")
                };
                (false, vec![msg], vec![])
            }
            Ok(r) => {
                let body: serde_json::Value = r.json().await.unwrap_or_default();
                let console: Vec<String> = body["console"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                // #80 was fixed in iris_compile and in `compile_document` and never reached
                // HERE, the third copy of the same loop. This build prefixes per-method
                // diagnostics with `ERROR:` (colon); matching only `ERROR ` (space) missed
                // every one of them. Measured live on IRIS 2026.1 (Build 235U): a 3-method
                // class with 3 undefined macros printed `Detected 13 errors` and this path
                // reported ONE — `#5123 Unable to find entry point`, a cascade, while the
                // macros that caused it never appeared.
                let errs = crate::tools::compile_error_list(&body, &console);
                (errs.is_empty(), errs, console)
            }
        };

        // Issue #2: a compile failure is a genuine tool failure — it gets an
        // error_code, the first compiler error as `error`, and isError on the
        // wire; the full console stays as detail.
        if !compile_ok {
            let first = compile_errors
                .first()
                .cloned()
                .unwrap_or_else(|| "compile failed — see compile_console".to_string());
            let mut payload = serde_json::json!({
                "name": name,
                "open_uri": open_uri,
                "compiled": false,
                // #327 item 4: `compiled: false` alone cannot say WHY. Paired with
                // `compile_requested` the three write outcomes are distinct without reading two
                // other fields — (false,false) written and nobody asked, (false,true) the compile
                // ran and failed, (true,true) compiled clean. A compile that was never run and a
                // compile that failed are different states (#310).
                "compile_requested": true,
                "compile_errors": compile_errors,
                "compile_console": compile_console,
            });
            // #213: #5559 blames braces and is usually wrong. On THIS path the class source is
            // still in scope, so the hint can name the members whose names carry `_`. Written
            // BEFORE note_error_undercount, which overwrites `hint` unconditionally when it
            // fires — that ordering keeps the existing undercount regression green.
            if let Some((h, offenders)) = crate::tools::hint_5559(&first, Some(content_for_write)) {
                payload["hint"] = serde_json::Value::String(h);
                if !offenders.is_empty() {
                    payload["did_you_mean"] = serde_json::Value::Array(
                        offenders
                            .iter()
                            .map(|m| serde_json::Value::String(m.replace('_', "")))
                            .collect(),
                    );
                    payload["underscored_members"] = serde_json::json!(offenders);
                }
            } else if let Some(h) =
                crate::tools::compile_hint::generator_order_hint(&compile_errors.join("\n"))
            {
                // #594: a generator that needed a class not compiled yet.
                payload["hint"] = serde_json::Value::String(h);
            } else if let Some(h) = crate::tools::compile_hint::compile_code_hint(&first) {
                // #623: the same hint as iris_compile; the cohort's #5373s arrived on this path.
                payload["hint"] = serde_json::Value::String(h);
            }
            crate::tools::note_error_undercount(
                &mut payload,
                crate::tools::detected_error_count(compile_console.iter().map(String::as_str)),
                compile_errors.len(),
                "compile_console",
            );
            note_compile_time_methods(&mut payload, &generators);
            // #263 proposal 2: run the lookup FIRST, so the hint below can name the delete id
            // instead of prescribing a SELECT. No-op (and no request) for anything else.
            crate::tools::prop_collision::enrich(&mut payload, iris, client, namespace, &first)
                .await;
            // #263: AFTER note_error_undercount, which overwrites `hint` unconditionally when
            // IRIS's count beats the parsed list. Its facts are kept; only the text yields.
            crate::tools::envelope::apply_prop_collision_hint(&mut payload, &first);
            return crate::tools::envelope::fail_with("COMPILE_ERROR", &first, payload);
        }
        let mut payload = serde_json::json!({
            "success": true,
            "name": name,
            "open_uri": open_uri,
            "compiled": true,
            "compile_requested": true,
            "compile_errors": compile_errors,
            "compile_console": compile_console,
        });
        // Reached with compile_errors EMPTY. If IRIS still counted errors here, "compiled:
        // true" is the undercount at its worst — a failed compile reported as a success.
        crate::tools::note_error_undercount(
            &mut payload,
            crate::tools::detected_error_count(compile_console.iter().map(String::as_str)),
            compile_errors.len(),
            "compile_console",
        );
        // #430 item 3, the same rule as iris_compile — with one extra step that is NOT
        // cosmetic. This path parses ERROR only, so "are there warnings" cannot be read off the
        // payload the way it can for iris_compile, which collects a `warnings` array of its own.
        // The console is scanned for one instead of assuming there is none: dropping a console
        // that held a WARNING would discard the only copy of it.
        let console_has_warning =
            crate::tools::console_holds_a_warning(compile_console.iter().map(String::as_str));
        crate::tools::omit_clean_console(
            &mut payload,
            "compile_console",
            compile_errors.is_empty() && !console_has_warning,
        );
        note_compile_time_methods(&mut payload, &generators);
        return ok_json(payload);
    }

    // #331: `storage_stripped` is gone from the payload. Nothing strips any more, so the key would
    // be structurally always-false — and a field that cannot vary is the defect #332 documented one
    // tool over: an advertised value that cannot occur teaches a caller to branch on something dead.
    // It was never named in the iris_doc description, so no documented contract changes here.
    // #327 item 4: say out loud that nothing was compiled. Measured over 31,009 tool calls, 89
    // `iris_doc(put)` → `iris_compile` pairs are a put that did not pass `compile` followed by a
    // compile of the SAME class. The payload used to carry no `compiled` key at all on this branch,
    // so "was it compiled?" was answerable only by noticing an absence — and an absence reads as
    // "the field does not apply here", not as "no". Both keys are present on all three write
    // outcomes now, so a caller can branch on them unconditionally.
    let mut payload = serde_json::json!({
        "success": true,
        "name": name,
        "open_uri": open_uri,
        "compiled": false,
        "compile_requested": false,
    });
    note_compile_time_methods(&mut payload, &generators);
    ok_json(payload)
}

async fn handle_delete(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: IrisDocParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    // Batch delete
    if !p.names.is_empty() {
        let mut deleted = vec![];
        let mut errors = vec![];
        for name in &p.names {
            let url =
                iris.versioned_ns_url(&namespace, &format!("/doc/{}", urlencoding::encode(name)));
            match client
                .delete(&url)
                .basic_auth(&iris.username, Some(&iris.password))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    // HTTP 200 doesn't mean the delete happened — a locked / checked-out
                    // doc (ERROR #5845) still returns 200 with the failure in
                    // status.errors. Treat a non-empty status.errors as a failure so a
                    // locked doc lands in `errors`, not `deleted`.
                    let body: serde_json::Value = r.json().await.unwrap_or_default();
                    match body["status"]["errors"].as_array() {
                        Some(errs) if !errs.is_empty() => {
                            let msg = errs[0]["error"].as_str().unwrap_or("delete failed");
                            errors.push(serde_json::json!({"name": name, "error": msg}));
                        }
                        _ => deleted.push(name.clone()),
                    }
                }
                Ok(r) => errors.push(
                    serde_json::json!({"name": name, "error": format!("HTTP {}", r.status())}),
                ),
                Err(e) => errors.push(serde_json::json!({"name": name, "error": e.to_string()})),
            }
        }
        return ok_json(
            serde_json::json!({"success": errors.is_empty(), "deleted": deleted, "errors": errors}),
        );
    }

    let name = match require_name(&p, "delete") {
        Ok(n) => n,
        Err(r) => return r,
    };
    let name = name.as_str();
    let url = iris.versioned_ns_url(&namespace, &format!("/doc/{}", urlencoding::encode(name)));
    let resp = match client
        .delete(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
    {
        Ok(v) => v,
        Err(e) => return crate::tools::envelope::transport_fail("handle_delete", &e.to_string()),
    };

    if resp.status().as_u16() == 404 {
        // #102 P1: same zero-byte 404 as handle_get — a missing namespace was reported as a
        // missing document, and the caller had no way to tell.
        if let Some(missing) = crate::tools::interop::namespace_missing_error(
            iris,
            client,
            &namespace,
            &url,
            "Nothing was deleted.",
        )
        .await
        {
            return missing;
        }
        // #329: a bare "Document not found" was the largest bucket of refusals carrying no next
        // action — 43 of 2,386 error envelopes — and in that corpus the misses were near misses of
        // real classes (`Censo.Msg.*` against a `Censo.MSG.*` package that exists). The namespace
        // holds the answer, and the lookup runs ONLY here, on a path that has already established
        // the document is absent, so a successful read never pays for it.
        let misses = crate::tools::near_miss::near_misses_for(iris, client, &namespace, name).await;
        return err_json(
            "NOT_FOUND",
            &format!(
                "Document not found: {name}{}",
                crate::tools::near_miss::describe(&namespace, &misses)
            ),
        );
    }
    if !resp.status().is_success() {
        return http_err(resp, Some(name)).await;
    }
    // Atelier returns HTTP 200 even when the delete failed server-side (e.g. the doc is
    // locked / checked out -> ERROR #5845): the real failure is in the JSON body's
    // status.errors, not the HTTP status. Without this check we'd report success:true
    // for a delete that never happened (mirrors the put path).
    let del_body: serde_json::Value = resp.json().await.unwrap_or_default();
    if let Some(errs) = del_body["status"]["errors"].as_array() {
        if !errs.is_empty() {
            let msg = errs[0]["error"]
                .as_str()
                .unwrap_or("Document delete failed");
            return err_json("DELETE_FAILED", msg);
        }
    }
    ok_json(serde_json::json!({"success": true, "name": name}))
}

async fn handle_head(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: IrisDocParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let name = match require_name(&p, "head") {
        Ok(n) => n,
        Err(r) => return r,
    };
    let name = name.as_str();
    let url = iris.versioned_ns_url(&namespace, &format!("/doc/{}", urlencoding::encode(name)));
    let resp = match client
        .head(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
    {
        Ok(v) => v,
        Err(e) => return crate::tools::envelope::transport_fail("handle_head", &e.to_string()),
    };

    // #102 P0: this was `let exists = resp.status().is_success();` — so EVERY non-2xx became
    // a confident `{"success":true,"exists":false}`. Verified live twice: a document that
    // provably exists was reported absent both for a namespace that does not exist (404) and,
    // separately, for a wrong password against a namespace that does (401). A failed call must
    // become an ERROR, never a negative answer. Only a 404 is a legitimate "not there".
    let status = resp.status();
    if !status.is_success() && status.as_u16() != 404 {
        return http_err(resp, Some(name)).await;
    }
    if status.as_u16() == 404 {
        // ...and even a 404 has two meanings on a zero-byte body: no such document, or no
        // such namespace. This asked `namespace_missing_error`, whose `None` merges "the
        // namespace is confirmed present" with "nothing could be established" — and then fell
        // through to `exists = status.is_success()` for BOTH. Under a wrong IRIS_WEB_PREFIX
        // that produced `{"success":true,"exists":false}` for %Library.String.cls, a class
        // that answers exists:true one call earlier on the right prefix (reproduced live, and
        // again against an all-404 stub). `exists:false` is a FACT claim; it may only be
        // emitted on the arm where the namespace was actually confirmed.
        use crate::tools::interop::FourOhFour;
        match crate::tools::interop::classify_404(
            iris,
            client,
            &namespace,
            &url,
            "Nothing was read.",
        )
        .await
        {
            FourOhFour::Explained(e) => return e,
            // The namespace is there, so the document really is not: the true negative, and
            // the overwhelmingly common case, is preserved exactly.
            FourOhFour::TargetMissing => {}
            FourOhFour::Undetermined => {
                return crate::tools::interop::indeterminate_404_error(
                    iris,
                    &namespace,
                    &url,
                    &format!(
                        "Whether '{name}' exists is therefore unknown — reporting exists:false \
                         here would be a guess dressed as a reading."
                    ),
                )
            }
        }
    }
    let exists = status.is_success();
    let ts = resp
        .headers()
        .get("ETag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    ok_json(serde_json::json!({"success": true, "name": name, "exists": exists, "timestamp": ts}))
}

/// Strip `Storage Name { ... }` blocks from ObjectScript class content.
/// Returns (content_without_storage, storage_was_present).
/// IRIS 2025.1 UDL parser fails on explicit Storage XML blocks (#5559);
/// omitting them lets IRIS auto-generate correct storage on first compile.
pub fn strip_storage_blocks(content: &str) -> (String, bool) {
    let mut result = Vec::new();
    let mut in_storage = false;
    let mut brace_depth: i32 = 0;
    let mut found = false;

    for line in content.lines() {
        let trimmed = line.trim();

        if !in_storage {
            // Detect start of Storage block: "Storage Name" or "Storage Name {"
            let is_storage_start = {
                let mut parts = trimmed.split_whitespace();
                parts.next() == Some("Storage") && parts.next().is_some()
            };
            if is_storage_start {
                in_storage = true;
                found = true;
                let opens = line.chars().filter(|&c| c == '{').count() as i32;
                let closes = line.chars().filter(|&c| c == '}').count() as i32;
                brace_depth += opens - closes;
                // Only exit immediately if this line contained a { and it balanced
                // (single-line storage like "Storage Default {}"). If brace_depth==0
                // because no { appeared yet, the { is on the next line — stay in_storage.
                if opens > 0 && brace_depth <= 0 {
                    in_storage = false;
                    brace_depth = 0;
                }
                continue; // skip this line
            }
            result.push(line);
        } else {
            // Inside storage block — track brace depth
            brace_depth += line.chars().filter(|&c| c == '{').count() as i32;
            brace_depth -= line.chars().filter(|&c| c == '}').count() as i32;
            if brace_depth <= 0 {
                in_storage = false;
                brace_depth = 0;
                // Don't add this closing-brace line to result
            }
            // Skip all lines inside storage block
        }
    }

    if found {
        // Remove trailing blank lines that were before the storage block
        while result
            .last()
            .map(|l: &&str| l.trim().is_empty())
            .unwrap_or(false)
        {
            result.pop();
        }
        (result.join("\n") + "\n", true)
    } else {
        (content.to_string(), false)
    }
}

/// Strip double-quoted ObjectScript literals from `line`, so brace counting and
/// keyword scanning never see syntax that lives inside a string. ObjectScript escapes
/// a quote by doubling it, so a `""` inside a literal does not end it.
fn without_literals(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        match (in_str, c) {
            (false, '"') => in_str = true,
            (false, _) => out.push(c),
            (true, '"') => {
                // A doubled quote is an escaped quote, not the end of the literal.
                if chars.peek() == Some(&'"') {
                    chars.next();
                } else {
                    in_str = false;
                }
            }
            (true, _) => {}
        }
    }
    out
}

/// The method name and keyword block of a member signature line, if it starts one.
/// `Method`/`ClassMethod`/`ClientMethod` only — a `Property` or `Parameter` carries no
/// CodeMode, and matching them would only widen the surface for no gain.
fn member_signature_name(sig: &str) -> Option<&str> {
    let rest = ["ClassMethod", "ClientMethod", "Method"]
        .iter()
        .find_map(|kw| sig.strip_prefix(*kw))?;
    // Require real whitespace after the keyword: `Methodical(` is not a method named
    // `ical`, and `ClassMethodFoo` is not a ClassMethod.
    let rest = rest.strip_prefix(char::is_whitespace)?.trim_start();
    let name = rest
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or("");
    (!name.is_empty()).then_some(name)
}

/// `CodeMode` as declared in a member's `[ ... ]` keyword block, lowercased.
fn declared_code_mode(sig: &str) -> Option<String> {
    // The keyword block is the last bracketed run on the signature. Searching from the
    // end skips any `[` that appeared in a default value or a type parameter.
    let open = sig.rfind('[')?;
    let block = &sig[open + 1..];
    let block = block.split(']').next().unwrap_or(block);
    block.split(',').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k.trim().eq_ignore_ascii_case("CodeMode")).then(|| v.trim().to_lowercase())
    })
}

/// Names of the methods in `content` that declare `CodeMode = objectgenerator`,
/// in source order.
///
/// Why this one keyword is worth naming: a generator method's body is ObjectScript
/// that runs at COMPILE time, under the identity of whoever triggers the compile —
/// which need not be the agent that wrote the class. `iris_execute` also runs
/// arbitrary ObjectScript, so on a write-allowed connection a generator grants no new
/// capability *now*; what it adds is code that fires LATER and as SOMEONE ELSE.
///
/// `CodeMode = expression` and `CodeMode = call` are deliberately not reported. They
/// inline the body at the call site; they do not execute a generator at compile time.
/// Upstream's gate refuses all three, which is why this one does not simply port it.
///
/// Only member SIGNATURES are scanned, never bodies. Braces are counted with string
/// literals removed, so a method body that merely mentions `CodeMode = objectgenerator`
/// in a comment, a string or a doc sample sits at depth >= 2 and is never considered.
pub fn compile_time_methods(content: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut depth: i32 = 0;
    // A signature may wrap across lines; accumulate until the body opens.
    let mut pending: Option<(String, String)> = None;

    for line in content.lines() {
        let code = without_literals(line);
        let trimmed = code.trim();
        // `///` and `//` are documentation/comment lines; `;` is the ObjectScript
        // comment form. None of them can carry a signature.
        let is_comment = trimmed.starts_with("//") || trimmed.starts_with(';');

        if pending.is_none() && depth <= 1 && !is_comment {
            if let Some(name) = member_signature_name(trimmed) {
                pending = Some((name.to_string(), String::new()));
            }
        }
        if let Some((name, sig)) = pending.as_mut() {
            sig.push(' ');
            sig.push_str(trimmed);
            // The signature ends where the body opens, or at a `;` for the bodyless
            // forms. Either way the keyword block is complete by then.
            if trimmed.contains('{') || trimmed.ends_with(';') {
                if declared_code_mode(sig).as_deref() == Some("objectgenerator") {
                    found.push(name.clone());
                }
                pending = None;
            }
        }

        depth += code.matches('{').count() as i32;
        depth -= code.matches('}').count() as i32;
        if depth < 0 {
            depth = 0;
        }
    }
    found
}

/// Attach the generator finding to a write result. Absent when there is nothing to
/// report, so an ordinary class keeps the payload it has always had.
fn note_compile_time_methods(payload: &mut serde_json::Value, generators: &[String]) {
    if generators.is_empty() {
        return;
    }
    if let Some(obj) = payload.as_object_mut() {
        obj.insert(
            "compile_time_methods".to_string(),
            serde_json::json!(generators),
        );
        obj.insert(
            "compile_time_code_note".to_string(),
            serde_json::json!(
                "These methods declare CodeMode = objectgenerator: their bodies run at \
                 compile time, under the identity of whoever compiles the class. The write \
                 was allowed; set IRIS_BLOCK_CODEGEN=1 to refuse writes like this one."
            ),
        );
    }
}

/// Whether the caller opted in to refusing generator writes outright.
/// Off by default: this server targets development instances, where the write is
/// already allowed and `iris_execute` runs arbitrary ObjectScript anyway. On a Live
/// instance the #114 gate refuses the whole write before this is ever consulted, so
/// blocking by default would buy nothing and would break writing back an
/// IRIS-generated class that legitimately carries a generator.
pub fn block_compile_time_code() -> bool {
    std::env::var("IRIS_BLOCK_CODEGEN")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

pub(crate) fn doc_content_to_string(body: &serde_json::Value) -> String {
    // Atelier GET /doc/<name> returns result.content as a flat array of line strings.
    body["result"]["content"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod compile_time_code_tests {
    use super::{block_compile_time_code, compile_time_methods, without_literals};

    const GENERATOR: &str = r#"Class Demo.BS.Probe Extends %RegisteredObject
{

Parameter DOMAIN = "Demo";

/// Builds the dispatch table at compile time.
ClassMethod BuildTable() As %Status [ CodeMode = objectgenerator ]
{
    Do %code.WriteLine(" Quit 1")
    Quit $$$OK
}

Method Plain() As %String
{
    Quit "CodeMode = objectgenerator"
}

}
"#;

    #[test]
    fn finds_a_generator_method_by_name() {
        assert_eq!(compile_time_methods(GENERATOR), vec!["BuildTable"]);
    }

    #[test]
    fn a_body_that_merely_mentions_the_keyword_is_not_a_generator() {
        // The `Plain` body contains the exact phrase in a string literal. Reporting it
        // would be the false positive that makes an advisory worth ignoring.
        let only_bodies = r#"Class Demo.BS.Probe Extends %RegisteredObject
{

Method Plain() As %String
{
    // CodeMode = objectgenerator
    Quit "CodeMode = objectgenerator"
}

}
"#;
        assert!(compile_time_methods(only_bodies).is_empty());
    }

    #[test]
    fn an_ordinary_class_reports_nothing() {
        let plain = "Class Demo.MSG.Order Extends Ens.Request\n{\n\nProperty Id As %String;\n\n}\n";
        assert!(compile_time_methods(plain).is_empty());
    }

    #[test]
    fn expression_and_call_are_not_reported() {
        // They inline at the call site; they do not execute a generator at compile time.
        // Upstream's gate refuses them, which is the part this fork deliberately drops.
        let inlined = r#"Class Demo.Util Extends %RegisteredObject
{

ClassMethod Version() As %String [ CodeMode = expression ]
{
"1.0"
}

ClassMethod Legacy() [ CodeMode = call ]
{
Legacy^DemoUtil
}

}
"#;
        assert!(compile_time_methods(inlined).is_empty());
    }

    #[test]
    fn a_signature_wrapped_across_lines_still_matches() {
        let wrapped = r#"Class Demo.Util Extends %RegisteredObject
{

ClassMethod Build(pName As %String = "x") As %Status [ CodeMode = objectgenerator,
    Private ]
{
    Quit $$$OK
}

}
"#;
        assert_eq!(compile_time_methods(wrapped), vec!["Build"]);
    }

    #[test]
    fn the_keyword_is_matched_case_insensitively() {
        let odd = "Class D.U Extends %RegisteredObject\n{\n\nClassMethod G() [ codemode = ObjectGenerator ]\n{\n}\n\n}\n";
        assert_eq!(compile_time_methods(odd), vec!["G"]);
    }

    #[test]
    fn a_method_whose_name_merely_starts_with_the_keyword_is_not_a_member_start() {
        // `ClassMethodical` must not parse as a ClassMethod named `ical`.
        let odd =
            "Class D.U Extends %RegisteredObject\n{\n\nProperty ClassMethodical As %String;\n\n}\n";
        assert!(compile_time_methods(odd).is_empty());
    }

    #[test]
    fn every_generator_in_a_class_is_listed_in_source_order() {
        let two = r#"Class D.U Extends %RegisteredObject
{

ClassMethod First() [ CodeMode = objectgenerator ]
{
}

ClassMethod Second() [ CodeMode = objectgenerator ]
{
}

}
"#;
        assert_eq!(compile_time_methods(two), vec!["First", "Second"]);
    }

    #[test]
    fn a_brace_inside_a_string_does_not_swallow_the_rest_of_the_class() {
        // Unbalanced braces in a literal would leave the scanner stuck at depth >= 2
        // and silently miss every later generator — a false negative, not a noisy one.
        let tricky = r#"Class D.U Extends %RegisteredObject
{

Method Noisy() As %String
{
    Quit "{{{"
}

ClassMethod Gen() [ CodeMode = objectgenerator ]
{
}

}
"#;
        assert_eq!(compile_time_methods(tricky), vec!["Gen"]);
    }

    #[test]
    fn without_literals_keeps_doubled_quotes_inside_the_literal() {
        assert_eq!(without_literals(r#"Set x = "a""b" _ y"#), "Set x =  _ y");
    }

    #[test]
    fn blocking_is_off_unless_the_env_var_is_set() {
        // The default must stay "inform, do not block": on a Live instance the #114 gate
        // already refused the write, and on a dev instance friction is the thing this
        // fork exists to avoid.
        assert!(!block_compile_time_code());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── strip_storage_blocks: brace-on-next-line (issue #18 / upstream #80) ──
    #[test]
    fn test_strip_storage_blocks_brace_on_next_line() {
        // "Storage Default" on its own line, opening "{" on the following line.
        // Prior to the fix, brace_depth was 0 after the "Storage Default" line,
        // triggering immediate in_storage=false and leaving the XML body and
        // closing "}" orphaned in the output.
        let cls = "Class App.Data.Probe Extends %Persistent\n{\nProperty Nome As %String;\n\nStorage Default\n{\n<Data name=\"ProbeDefaultData\">\n<Value name=\"1\"><Value>%%CLASSNAME</Value></Value>\n</Data>\n<DataLocation>^ProbeD</DataLocation>\n}\n}\n";
        let (stripped, flag) = strip_storage_blocks(cls);
        assert!(flag, "storage must be detected");
        assert!(
            !stripped.contains("<Data") && !stripped.contains("DataLocation"),
            "storage XML must not leak into the written class: {stripped}"
        );
        // Class body must survive, including its own closing brace.
        assert!(stripped.contains("Property Nome"));
        assert!(stripped.trim_end().ends_with('}'));
    }

    #[test]
    fn test_strip_storage_blocks_single_line_still_works() {
        let cls = "Class A.B\n{\nStorage Default {}\nProperty X As %String;\n}\n";
        let (stripped, flag) = strip_storage_blocks(cls);
        assert!(flag);
        assert!(stripped.contains("Property X"));
    }

    // ── DocMode string parsing (issue #18 / upstream 9bd133d) ────────────────
    #[test]
    fn test_docmode_parses_case_insensitive_and_rejects_unknown() {
        assert!(matches!(DocMode::parse("get"), Some(DocMode::Get)));
        assert!(matches!(DocMode::parse("PUT"), Some(DocMode::Put)));
        assert!(matches!(DocMode::parse("Delete"), Some(DocMode::Delete)));
        assert!(matches!(DocMode::parse("head"), Some(DocMode::Head)));
        assert!(DocMode::parse("fragment").is_none());
        assert!(DocMode::parse("").is_none());
    }

    #[test]
    fn test_doc_params_mode_is_plain_string_in_schema() {
        // The enum-typed param shipped `mode: {"$ref": "#/$defs/DocMode"}`, which
        // some MCP clients reject. As a String the schema must inline a type.
        let schema = schemars::schema_for!(IrisDocParams);
        let v = serde_json::to_value(&schema).unwrap();
        let mode = &v["properties"]["mode"];
        assert!(
            mode.get("$ref").is_none(),
            "mode must not be a $ref: {mode}"
        );
    }

    #[test]
    fn test_http_error_code_is_accurate_not_unreachable() {
        use reqwest::StatusCode;
        // Concurrency conflicts and client errors must NOT be reported as "unreachable".
        assert_eq!(http_error_code(StatusCode::BAD_REQUEST), "IRIS_BAD_REQUEST");
        assert_eq!(http_error_code(StatusCode::LOCKED), "IRIS_LOCKED");
        assert_eq!(http_error_code(StatusCode::CONFLICT), "IRIS_CONFLICT");
        // #101: 401 and 403 are two problems with two disjoint remedies — a 401 caller edits
        // IRIS_PASSWORD, a 403 caller cannot (IRIS validated the password before it could
        // evaluate %Development). One code would have left English prose in `hint` as the
        // only thing separating them.
        assert_eq!(
            http_error_code(StatusCode::UNAUTHORIZED),
            "IRIS_AUTH_FAILED"
        );
        assert_eq!(http_error_code(StatusCode::FORBIDDEN), "IRIS_FORBIDDEN");
        assert_ne!(
            http_error_code(StatusCode::UNAUTHORIZED),
            http_error_code(StatusCode::FORBIDDEN),
            "a 401 and a 403 must not share an error_code"
        );
        assert_eq!(http_error_code(StatusCode::NOT_FOUND), "NOT_FOUND");
        assert_eq!(
            http_error_code(StatusCode::INTERNAL_SERVER_ERROR),
            "IRIS_SERVER_ERROR"
        );
        assert_eq!(http_error_code(StatusCode::IM_A_TEAPOT), "IRIS_HTTP_ERROR");
        // The whole point: no HTTP status maps to IRIS_UNREACHABLE (that's transport-only).
        for code in [400u16, 401, 403, 404, 409, 423, 500, 502, 503, 418] {
            let s = StatusCode::from_u16(code).unwrap();
            assert_ne!(http_error_code(s), "IRIS_UNREACHABLE");
        }
    }

    #[test]
    fn test_doc_content_to_string_flat_array() {
        let body = serde_json::json!({
            "result": {
                "content": ["Class Foo", "{", "}", ""]
            }
        });
        let s = doc_content_to_string(&body);
        assert!(s.contains("Class Foo"));
        assert!(s.contains("{"));
    }

    #[test]
    fn test_doc_content_to_string_empty_array() {
        let body = serde_json::json!({"result": {"content": []}});
        let s = doc_content_to_string(&body);
        assert_eq!(s, "");
    }

    #[test]
    fn test_doc_content_to_string_missing_result() {
        let body = serde_json::json!({});
        let s = doc_content_to_string(&body);
        assert_eq!(s, "");
    }

    #[test]
    fn test_strip_storage_blocks_single_line_storage() {
        // Storage on one line (unusual but possible)
        let cls = "Class Foo {\nStorage Default {}\n}";
        let (stripped, flag) = strip_storage_blocks(cls);
        assert!(flag, "should detect storage");
        assert!(!stripped.contains("Storage Default"), "should strip");
    }

    #[test]
    fn test_strip_storage_blocks_preserves_class_wrapper() {
        // Storage block with opening brace on same line as Storage keyword
        let cls = "Class Foo {\nProperty X As %String;\nStorage Default {\n<Type>T</Type>\n}\n}";
        let (stripped, _) = strip_storage_blocks(cls);
        assert!(stripped.contains("Class Foo"), "class wrapper preserved");
        assert!(stripped.contains("Property X"), "property preserved");
        assert!(
            stripped.trim_end().ends_with('}'),
            "closing brace preserved"
        );
    }

    #[test]
    fn test_strip_storage_blocks_inline_brace_strips_content() {
        // Storage block with { on same line — content including nested braces is stripped
        let cls =
            "Class Foo {\nStorage Default {\n<Data>\n<Value>{ nested }</Value>\n</Data>\n}\n}";
        let (stripped, flag) = strip_storage_blocks(cls);
        assert!(flag);
        assert!(!stripped.contains("Storage Default"));
        assert!(!stripped.contains("nested"));
    }
}

#[cfg(test)]
mod doc_name_suffix_tests {
    use super::{doc_name_with_suffix, doc_suffix_hint, has_doc_suffix};

    /// #71: `Class <name>` settles the type — nothing is guessed, so put can add `.cls`
    /// instead of letting Atelier answer "#16006 name is invalid" about a good class name.
    #[test]
    fn class_content_settles_a_bare_name() {
        let content = "Class ZZVerify.BareName Extends %RegisteredObject\n{\n}\n";
        assert_eq!(
            doc_name_with_suffix("ZZVerify.BareName", Some(content)).as_deref(),
            Some("ZZVerify.BareName.cls")
        );
    }

    /// A name that already carries a suffix is left exactly as sent — including one this
    /// server does not add itself.
    #[test]
    fn an_existing_suffix_is_never_touched() {
        let content = "Class X Extends %RegisteredObject\n{\n}\n";
        assert_eq!(doc_name_with_suffix("X.cls", Some(content)), None);
        assert_eq!(doc_name_with_suffix("X.CLS", Some(content)), None);
        assert_eq!(doc_name_with_suffix("X.dfi", None), None);
        assert!(has_doc_suffix("Pkg.Sub.Thing.mac"));
        assert!(!has_doc_suffix("Pkg.Sub.Thing"));
    }

    /// Routines split by their header: `[Type=INC]` is an include, anything else a .mac.
    #[test]
    fn a_routine_header_picks_mac_or_inc() {
        assert_eq!(
            doc_name_with_suffix("MyApp.Util", Some("ROUTINE MyApp.Util\n w 1")).as_deref(),
            Some("MyApp.Util.mac")
        );
        assert_eq!(
            doc_name_with_suffix("MyApp.Macros", Some("ROUTINE MyApp.Macros [Type=INC]\n"))
                .as_deref(),
            Some("MyApp.Macros.inc")
        );
    }

    /// When the content does not settle it, nothing is invented — a wrong suffix would be
    /// worse than the error, and the error now carries the remedy.
    #[test]
    fn ambiguous_content_is_left_for_the_error_to_explain() {
        assert_eq!(doc_name_with_suffix("MyApp.Thing", Some(" quit 1")), None);
        assert_eq!(doc_name_with_suffix("MyApp.Thing", None), None);
        let (suggestion, hint) = doc_suffix_hint("MyApp.Thing").unwrap();
        assert_eq!(suggestion, "MyApp.Thing.cls");
        assert!(hint.contains("type suffix"), "{hint}");
        assert!(hint.contains("MyApp.Thing.cls"), "{hint}");
        assert!(doc_suffix_hint("MyApp.Thing.cls").is_none());
    }
}

// ── Issue #102: a failed call may never become a negative ANSWER ─────────────
//
// The matrix is the same for every site, because the defect was NOT 404-blindness — it was
// non-2xx blindness. Case (d) is the one the issue text missed and the one written first: a
// wrong password against a namespace that EXISTS produced the identical lie.
#[cfg(test)]
mod head_get_delete_status_tests {
    use super::*;
    use crate::iris::connection::DiscoverySource;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn root_descriptor(namespaces: &[&str]) -> serde_json::Value {
        serde_json::json!({"result": {"content": {
            "version": "IRIS for UNIX 2026.1", "api": 8, "namespaces": namespaces
        }}})
    }

    fn params(mode: &str, namespace: &str) -> IrisDocParams {
        serde_json::from_value(serde_json::json!({
            "mode": mode, "name": "Ens.Director.cls", "namespace": namespace
        }))
        .unwrap()
    }

    fn payload(r: &rmcp::model::CallToolResult) -> serde_json::Value {
        match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => serde_json::from_str(&t.text).unwrap(),
            _ => panic!("expected text content"),
        }
    }

    /// Mount a `/doc/...` response for `verb` plus a root descriptor, then run the handler.
    async fn run(
        verb: &str,
        doc: ResponseTemplate,
        root: Option<ResponseTemplate>,
        ns: &str,
    ) -> (Option<bool>, serde_json::Value) {
        let server = MockServer::start().await;
        Mock::given(method(verb))
            .and(path_regex(r".*/doc/.*"))
            .respond_with(doc)
            .mount(&server)
            .await;
        if let Some(root) = root {
            Mock::given(method("GET"))
                .and(path_regex(r"^/api/atelier/$"))
                .respond_with(root)
                .mount(&server)
                .await;
        }
        let iris = IrisConnection::new(
            server.uri(),
            "APP",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        let client = reqwest::Client::new();
        let mode = match verb {
            "HEAD" => "head",
            "DELETE" => "delete",
            _ => "get",
        };
        let p = params(mode, ns);
        let r = match mode {
            "head" => handle_head(&iris, &client, p).await,
            "delete" => handle_delete(&iris, &client, p).await,
            _ => handle_get(&iris, &client, p).await,
        }
        .expect("the tool must answer, not error out of the transport");
        (r.is_error, payload(&r))
    }

    fn ok_root() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(root_descriptor(&["APP", "USER"]))
    }

    /// (a) A document that is there is still reported as there.
    #[test]
    fn head_still_answers_exists_true_for_a_document_that_exists() {
        rt().block_on(async {
            let (is_err, v) = run("HEAD", ResponseTemplate::new(200), None, "APP").await;
            assert_ne!(is_err, Some(true), "{v}");
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["exists"], true, "{v}");
        });
    }

    /// (b) The legitimate negative — the namespace IS there, the document is not. The guard
    /// against over-firing: this must NOT become NAMESPACE_NOT_FOUND.
    #[test]
    fn head_keeps_exists_false_when_the_namespace_is_confirmed_present() {
        rt().block_on(async {
            let (is_err, v) = run("HEAD", ResponseTemplate::new(404), Some(ok_root()), "APP").await;
            assert_ne!(is_err, Some(true), "{v}");
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["exists"], false, "{v}");
        });
    }

    /// (c) #93 applied to iris_doc: a 404 body is ZERO bytes, so only a second question can
    /// tell "no such document" from "no such namespace".
    #[test]
    fn head_names_the_namespace_when_the_namespace_is_the_reason() {
        rt().block_on(async {
            let (is_err, v) = run(
                "HEAD",
                ResponseTemplate::new(404),
                Some(ok_root()),
                "ZZNOSUCHNS",
            )
            .await;
            assert_eq!(is_err, Some(true), "{v}");
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert_eq!(
                v["available_namespaces"],
                serde_json::json!(["APP", "USER"]),
                "{v}"
            );
            assert!(
                v["attempted_url"].as_str().unwrap().contains("ZZNOSUCHNS"),
                "{v}"
            );
            assert!(!v.to_string().contains("Check IRIS_HOST"), "{v}");
            assert!(
                v["hint"].as_str().unwrap().contains("Nothing was read"),
                "{v}"
            );
        });
    }

    /// (d) THE ASSERTION THAT ENCODES THE ISSUE. Live, with a wrong password against APP — a
    /// namespace that exists, on an instance that answers — `iris_doc(head)` said the document
    /// did not exist. It provably did. A 401 is not an answer about a document.
    #[test]
    fn head_reports_a_401_instead_of_claiming_the_document_is_absent() {
        rt().block_on(async {
            let (is_err, v) = run(
                "HEAD",
                ResponseTemplate::new(401).set_body_string("Unauthorized"),
                Some(ok_root()),
                "APP",
            )
            .await;
            assert_eq!(is_err, Some(true), "{v}");
            assert_eq!(v["error_code"], "IRIS_AUTH_FAILED", "{v}");
            assert_eq!(
                v["exists"],
                serde_json::Value::Null,
                "no negative FACT: {v}"
            );
            assert_eq!(v["success"], false, "{v}");
            assert!(v["hint"].as_str().unwrap().contains("IRIS_PASSWORD"), "{v}");
        });
    }

    /// (d, continued) 403 and 5xx are failures too, and each says which kind.
    #[test]
    fn head_codes_a_403_and_a_500_from_the_status() {
        rt().block_on(async {
            for (status, code) in [(403u16, "IRIS_FORBIDDEN"), (500, "IRIS_SERVER_ERROR")] {
                let (is_err, v) = run(
                    "HEAD",
                    ResponseTemplate::new(status),
                    Some(ok_root()),
                    "APP",
                )
                .await;
                assert_eq!(is_err, Some(true), "{v}");
                assert_eq!(v["error_code"], code, "{v}");
                assert_eq!(v["exists"], serde_json::Value::Null, "{v}");
            }
        });
    }

    /// (e) The cannot-tell contract, corrected. It used to read "leave the caller's own
    /// ANSWER alone" and was pinned as `..._leaves_exists_false_alone` — which made a test
    /// out of the P0 itself. `exists:false` is not the caller's error being preserved; it is
    /// a FACT claim, `success:true`, `isError:false`, indistinguishable from the true
    /// negative, and it was emitted precisely when the server had established nothing.
    ///
    /// Reproduced live against IRIS 2026.1 with `IRIS_WEB_PREFIX=/zznoprefix`:
    /// `head(%Library.String.cls)` answered `{"exists":false,"success":true}` for a class
    /// that answered `exists:true` on the correct prefix seconds earlier.
    ///
    /// Cannot-tell means the tool says so. Nothing here may read as a reading.
    #[test]
    fn an_unreadable_root_descriptor_never_becomes_exists_false() {
        rt().block_on(async {
            for root in [
                // A sick instance, and an older Atelier that does not list namespaces.
                ResponseTemplate::new(500),
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"result": {"content": {"version": "IRIS 2019.1"}}}),
                ),
            ] {
                let (is_err, v) =
                    run("HEAD", ResponseTemplate::new(404), Some(root), "ZZNOSUCHNS").await;
                assert_eq!(is_err, Some(true), "an absent answer is an error: {v}");
                assert_eq!(v["error_code"], "INDETERMINATE", "{v}");
                assert_eq!(
                    v["exists"],
                    serde_json::Value::Null,
                    "no negative FACT may survive: {v}"
                );
                assert_eq!(v["success"], false, "{v}");
            }
        });
    }

    /// ...and the case that IS knowable is answered, not shrugged at. A 404 root descriptor
    /// means the Atelier application is not at this URL at all — the wrong-IRIS_WEB_PREFIX
    /// signature — so head names that instead of either guessing or giving up.
    #[test]
    fn a_404_root_descriptor_makes_head_name_the_prefix() {
        rt().block_on(async {
            let (is_err, v) = run(
                "HEAD",
                ResponseTemplate::new(404),
                Some(ResponseTemplate::new(404)),
                "APP",
            )
            .await;
            assert_eq!(is_err, Some(true), "{v}");
            assert_eq!(v["error_code"], "ATELIER_NOT_FOUND", "{v}");
            assert_eq!(v["exists"], serde_json::Value::Null, "{v}");
            assert!(
                v["hint"].as_str().unwrap().contains("IRIS_WEB_PREFIX"),
                "{v}"
            );
        });
    }

    // The guard that keeps (e) from swallowing the common case — a confirmed namespace still
    // answers `exists:false` — is `head_keeps_exists_false_when_the_namespace_is_confirmed_present`
    // above, unchanged by any of this. That is the point: only the arm with no evidence moved.

    /// #102 P1 for get: a missing NAMESPACE was reported as a missing DOCUMENT.
    #[test]
    fn get_names_the_namespace_but_keeps_not_found_for_a_real_document_miss() {
        rt().block_on(async {
            let (_, v) = run("GET", ResponseTemplate::new(404), Some(ok_root()), "APP").await;
            assert_eq!(v["error_code"], "NOT_FOUND", "the namespace is there: {v}");
            assert!(
                v["error"].as_str().unwrap().contains("Ens.Director.cls"),
                "{v}"
            );

            let (_, v) = run(
                "GET",
                ResponseTemplate::new(404),
                Some(ok_root()),
                "ZZNOSUCHNS",
            )
            .await;
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert!(
                v["hint"].as_str().unwrap().contains("Nothing was read"),
                "{v}"
            );
        });
    }

    /// The same for delete — and its effect line says nothing was DELETED, not compiled.
    #[test]
    fn delete_names_the_namespace_but_keeps_not_found_for_a_real_document_miss() {
        rt().block_on(async {
            let (_, v) = run("DELETE", ResponseTemplate::new(404), Some(ok_root()), "APP").await;
            assert_eq!(v["error_code"], "NOT_FOUND", "{v}");

            let (_, v) = run(
                "DELETE",
                ResponseTemplate::new(404),
                Some(ok_root()),
                "ZZNOSUCHNS",
            )
            .await;
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert!(
                v["hint"].as_str().unwrap().contains("Nothing was deleted"),
                "the hint must not claim a compile that never happened: {v}"
            );
        });
    }

    // ── #102 P1, the BATCH arm of get ────────────────────────────────────────
    //
    // The single-name path above was fixed while `names: [...]`, twenty lines higher in the
    // same function, stayed byte-identical to the baseline. It answered
    // {"documents":[{"error":"HTTP 404 Not Found"},…],"success":true} — isError:false — for a
    // namespace that does not exist, which is worse than the bug the issue described: the
    // envelope claimed the call worked.

    /// Run batch get for `names` against a `/doc/...` mock and the given root descriptor.
    async fn run_batch(
        doc: ResponseTemplate,
        root: Option<ResponseTemplate>,
        ns: &str,
        names: &[&str],
    ) -> (Option<bool>, serde_json::Value) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex(r".*/doc/.*"))
            .respond_with(doc)
            .mount(&server)
            .await;
        if let Some(root) = root {
            Mock::given(method("GET"))
                .and(path_regex(r"^/api/atelier/$"))
                .respond_with(root)
                .mount(&server)
                .await;
        }
        let iris = IrisConnection::new(
            server.uri(),
            "APP",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        let p: IrisDocParams = serde_json::from_value(serde_json::json!({
            "mode": "get", "names": names, "namespace": ns
        }))
        .unwrap();
        let r = handle_get(&iris, &reqwest::Client::new(), p)
            .await
            .expect("the tool must answer, not error out of the transport");
        (r.is_error, payload(&r))
    }

    /// The filed shape: every document 404s because the NAMESPACE is missing, and the
    /// envelope said success while never mentioning the namespace.
    #[test]
    fn a_batch_get_in_a_missing_namespace_names_the_namespace_and_fails() {
        rt().block_on(async {
            let (is_err, v) = run_batch(
                ResponseTemplate::new(404),
                Some(ok_root()),
                "ZZNOSUCHNS",
                &["%Library.String.cls", "%Library.Integer.cls"],
            )
            .await;
            assert_eq!(
                is_err,
                Some(true),
                "nothing was read — that is a failure: {v}"
            );
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert_eq!(v["success"], false, "{v}");
            assert!(
                v["available_namespaces"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty()),
                "#93 asks for the namespaces that DO exist: {v}"
            );
        });
    }

    /// A 401 across the batch is credentials, not a pile of missing documents — and it must
    /// carry the same code and hint the single-name path gives (#101).
    #[test]
    fn a_batch_get_rejected_by_credentials_says_so() {
        rt().block_on(async {
            let (is_err, v) = run_batch(
                ResponseTemplate::new(401),
                Some(ok_root()),
                "APP",
                &["A.cls", "B.cls"],
            )
            .await;
            assert_eq!(is_err, Some(true), "{v}");
            assert_eq!(v["error_code"], "IRIS_AUTH_FAILED", "{v}");
            assert!(v["hint"].as_str().unwrap().contains("IRIS_PASSWORD"), "{v}");
            // The per-document detail survives, and each entry is coded too.
            assert_eq!(v["documents"][0]["error_code"], "IRIS_AUTH_FAILED", "{v}");
        });
    }

    /// A batch where nothing was read but the statuses disagree speaks with the most
    /// ACTIONABLE one. A 401 mixed with a 404 is a call that was never allowed to run — a
    /// numerically-largest rule would have summarised it as NOT_FOUND and sent the caller
    /// looking for documents instead of at the password.
    #[test]
    fn a_mixed_status_batch_leads_with_the_credentials() {
        rt().block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path_regex(r".*/doc/LOCKED\.cls$"))
                .respond_with(ResponseTemplate::new(401))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path_regex(r".*/doc/.*"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path_regex(r"^/api/atelier/$"))
                .respond_with(ResponseTemplate::new(200).set_body_json(root_descriptor(&["APP"])))
                .mount(&server)
                .await;
            let iris = IrisConnection::new(
                server.uri(),
                "APP",
                "_SYSTEM",
                "SYS",
                DiscoverySource::EnvVar,
            );
            let p: IrisDocParams = serde_json::from_value(serde_json::json!({
                "mode": "get", "names": ["GONE.cls", "LOCKED.cls"], "namespace": "APP"
            }))
            .unwrap();
            let r = handle_get(&iris, &reqwest::Client::new(), p).await.unwrap();
            let v = payload(&r);
            assert_eq!(r.is_error, Some(true), "{v}");
            assert_eq!(v["error_code"], "IRIS_AUTH_FAILED", "{v}");
            // Both per-document verdicts still survive intact.
            assert_eq!(v["documents"][0]["error_code"], "NOT_FOUND", "{v}");
            assert_eq!(v["documents"][1]["error_code"], "IRIS_AUTH_FAILED", "{v}");
        });
    }

    /// The guard: a batch where SOMETHING was read is still a success, and the per-document
    /// errors ride along exactly as before — only now they are coded and the namespace is
    /// named.
    #[test]
    fn a_batch_get_that_read_something_is_still_a_success() {
        rt().block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path_regex(r".*/doc/GOOD\.cls$"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"result": {"content": ["Class GOOD {", "}"]}}),
                ))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path_regex(r".*/doc/.*"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            let iris = IrisConnection::new(
                server.uri(),
                "APP",
                "_SYSTEM",
                "SYS",
                DiscoverySource::EnvVar,
            );
            let p: IrisDocParams = serde_json::from_value(serde_json::json!({
                "mode": "get", "names": ["GOOD.cls", "MISSING.cls"], "namespace": "APP"
            }))
            .unwrap();
            let r = handle_get(&iris, &reqwest::Client::new(), p).await.unwrap();
            let v = payload(&r);
            assert_ne!(r.is_error, Some(true), "{v}");
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["namespace"], "APP", "{v}");
            assert!(v["documents"][0]["content"].is_string(), "{v}");
            assert_eq!(v["documents"][1]["error_code"], "NOT_FOUND", "{v}");
        });
    }
}

#[cfg(test)]
mod line_edit_mode_tests {
    //! #24: `insert_lines` / `delete_lines` driven through the REAL handler with wiremock, not through
    //! the pure helpers — those are covered in `line_edit`. What is only testable here is the wiring:
    //! that the read is complete, that the bytes PUT back are the edited document, and that a refusal
    //! writes nothing at all.
    use super::*;
    use crate::iris::connection::DiscoverySource;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// LF, because that is what this transport can actually produce.
    ///
    /// MEASURED, after a first attempt built a CRLF fixture and asserted the CRs survived a write:
    /// Atelier is LINE-BASED IN BOTH DIRECTIONS. `doc_content_to_string` joins the returned lines with
    /// LF, and `do_write` sends `content.lines()` — terminators stripped. So a document read through
    /// this path never carries a CR, and one written back cannot either. Line endings are the
    /// transport's business, not this feature's.
    ///
    /// `line_edit::split_lines` is still CR-safe, and `the_split_is_cr_safe_even_though_the_transport_is_not`
    /// in that module covers it — but asserting CRLF survives an `iris_doc` write would be asserting
    /// something the write path deliberately does not do.
    fn doc() -> String {
        let mut d = [
            "Class Demo.T Extends %RegisteredObject",
            "{",
            "Method A()",
            "{",
            "}",
            "}",
        ]
        .join("\n");
        d.push('\n');
        d
    }

    pub(super) fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    pub(super) fn params(mode: &str) -> IrisDocParams {
        serde_json::from_value(serde_json::json!({
            "mode": mode, "name": "Demo.T.cls", "namespace": "APP"
        }))
        .unwrap()
    }

    /// Answer the pre-write source-control probe with "there is no source-control class here".
    ///
    /// #418 gave `write_with_scm` a real `Err` arm, so a probe that cannot RUN refuses the write
    /// instead of writing anyway. These mocks never mounted the generator's `/action/query`
    /// endpoint — wiremock answers an unmatched request with a 404 — so every one of them was
    /// silently exercising the path where the probe FAILS, and passing because the old code wrote
    /// regardless. Five tests in this module broke on the change, which is the blast radius
    /// measured rather than argued: a server that cannot run the generator now refuses the write.
    ///
    /// The probe's own PUT of its scratch class is already excluded from `puts` below, so mounting
    /// this does not change what the assertions see.
    async fn mount_no_source_control(server: &MockServer) {
        let body = format!("{}{{\"kind\":\"none\"}}", crate::tools::scm::SCM_RECORD);
        Mock::given(method("POST"))
            .and(path_regex(r".*/action/query.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": {"content": [{"result": body}]}
            })))
            .mount(server)
            .await;
    }

    /// GET returns `DOC`; PUT and the compile succeed. Returns the handler payload AND every PUT body
    /// the server received, so a test can assert on the BYTES that were written — the only way to know
    /// the document was not corrupted.
    async fn run(p: IrisDocParams) -> (serde_json::Value, Vec<String>) {
        run_with_doc(doc(), p).await
    }

    /// `run` against a caller-supplied document.
    ///
    /// Split out for `a_line_edit_never_inherits_a_partial_view`, which cannot use `doc()`: its
    /// `Method A()` body is EMPTY, so the skeleton of it is byte-identical to its full source and
    /// the test would pass with the forcing deleted. A guard needs a fixture on which the thing it
    /// forbids would actually show.
    pub(super) async fn run_with_doc(
        src: String,
        p: IrisDocParams,
    ) -> (serde_json::Value, Vec<String>) {
        let server = MockServer::start().await;
        // #577: the edit now READS THE DOCUMENT BACK, so a GET that keeps answering the original text
        // after a PUT plays a server that discarded the write — and is reported as such. The document
        // is stateful: a PUT to it replaces what the next GET returns.
        let stored = std::sync::Arc::new(std::sync::Mutex::new(
            src.split('\n').map(str::to_string).collect::<Vec<String>>(),
        ));
        Mock::given(method("GET"))
            .and(path_regex(r".*/doc/.*"))
            // Atelier returns result.content as a FLAT array of line strings — see
            // doc_content_to_string. Wrapping it as content[0].content (my first attempt) makes
            // filter_map(as_str) drop everything, so the document parses as ZERO lines and every edit
            // is refused as out of range. The tests caught the harness, which is the right order.
            .respond_with({
                let stored = stored.clone();
                move |_: &wiremock::Request| {
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "result": {"content": *stored.lock().unwrap()}
                    }))
                }
            })
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path_regex(r".*/doc/.*"))
            .respond_with({
                let stored = stored.clone();
                move |req: &wiremock::Request| {
                    // Only the DOCUMENT, not write_with_scm's scratch probe class.
                    if req.url.path().ends_with("/Demo.T.cls") {
                        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&req.body) {
                            if let Some(a) = v["content"].as_array() {
                                *stored.lock().unwrap() = a
                                    .iter()
                                    .filter_map(|l| l.as_str().map(str::to_string))
                                    .collect();
                            }
                        }
                    }
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        // #566: a real Atelier PUT always carries `result.status` — "" when the
                        // document was stored. Omitting it is a shape IRIS never sends.
                        "result": {"status": ""}
                    }))
                }
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r".*/action/compile.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": []}, "console": []
            })))
            .mount(&server)
            .await;
        mount_no_source_control(&server).await;
        let iris = IrisConnection::new(
            server.uri(),
            "APP",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        let client = reqwest::Client::new();
        let store = crate::elicitation::ElicitationStore::default();
        let cache = crate::elicitation::CheckoutCache::default();
        let r = handle_iris_doc(&iris, &client, p, &store, &cache)
            .await
            .expect("the tool must answer, not error out of the transport");
        let payload = match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => {
                serde_json::from_str(&t.text).unwrap_or(serde_json::Value::Null)
            }
            _ => serde_json::Value::Null,
        };
        // Every PUT body the mock saw.
        let puts: Vec<String> = server
            .received_requests()
            .await
            .unwrap_or_default()
            .iter()
            // Only the DOCUMENT put — not write_with_scm's temp IrisDevTmp probe class.
            .filter(|r| r.method.as_str() == "PUT" && r.url.path().ends_with("/Demo.T.cls"))
            .map(|r| String::from_utf8_lossy(&r.body).to_string())
            .collect();
        (payload, puts)
    }

    /// The document that gets written back must be the edited one — reconstructed from the `content`
    /// line array the PUT body carries.
    pub(super) fn written_doc(puts: &[String]) -> String {
        // There are TWO PUTs: write_with_scm first PUTs a temp class (IrisDevTmp.Run*.cls) for its
        // source-control probe, then PUTs the document. Selecting by path rather than assuming one PUT —
        // asserting `len == 1` failed here and the cause was the SCM probe, not the edit.
        assert_eq!(puts.len(), 1, "expected one DOCUMENT PUT, got: {puts:?}");
        let v: serde_json::Value = serde_json::from_str(&puts[0]).expect("PUT body is JSON");
        v["content"]
            .as_array()
            .expect("content array")
            .iter()
            .map(|l| l.as_str().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// FIXTURE CONTROL. Six lines and a trailing newline — if the fixture drifted, every count
    /// assertion below would be measuring something else. It also pins that the fixture carries NO CR,
    /// which is what this transport really produces; a CRLF fixture here would test a case that cannot
    /// occur and did, on the first attempt, assert something the write path does not do.
    #[test]
    fn the_fixture_matches_what_atelier_can_actually_return() {
        let d = doc();
        assert!(!d.contains('\r'), "Atelier joins lines with LF: {d:?}");
        let (lines, trailing) = crate::tools::line_edit::split_lines(&d);
        assert_eq!(lines.len(), 6, "{lines:?}");
        assert!(trailing, "a .cls ends with a newline");
    }

    /// The transport NORMALISES terminators, and that is worth pinning so the next reader does not
    /// reintroduce a CRLF expectation: whatever is written, `do_write` sends `content.lines()`, so the
    /// PUT body is an array of terminator-free lines.
    #[test]
    fn the_put_body_is_an_array_of_terminator_free_lines() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(1);
            p.lines = Some(vec!["// top".into()]);
            let (_v, puts) = run(p).await;
            let body: serde_json::Value = serde_json::from_str(&puts[0]).expect("JSON");
            let arr = body["content"].as_array().expect("content array");
            assert!(!arr.is_empty());
            for l in arr {
                let t = l.as_str().unwrap_or("");
                assert!(
                    !t.contains('\r') && !t.contains('\n'),
                    "line carries a terminator: {t:?}"
                );
            }
        });
    }

    /// A FAILED READ must return the read's own envelope and write NOTHING.
    ///
    /// A MUTATION SURVIVED without this: deleting the `success != true` check passed, because every mock
    /// made the read succeed. The handler would then have edited whatever `content` an error payload
    /// happened to carry — most likely nothing — and PUT it, replacing the document with an empty one.
    #[test]
    fn a_failed_read_returns_its_own_envelope_and_writes_nothing() {
        rt().block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path_regex(r".*/doc/.*"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            Mock::given(method("PUT"))
                .and(path_regex(r".*/doc/.*"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    // #566: a real Atelier PUT always carries `result.status` — "" when the
                    // document was stored. Omitting it is a shape IRIS never sends.
                    "result": {"status": ""}
                })))
                .mount(&server)
                .await;
            let iris = IrisConnection::new(
                server.uri(),
                "APP",
                "_SYSTEM",
                "SYS",
                DiscoverySource::EnvVar,
            );
            let client = reqwest::Client::new();
            let store = crate::elicitation::ElicitationStore::default();
            let cache = crate::elicitation::CheckoutCache::default();
            let mut p = params("insert_lines");
            p.at = Some(1);
            p.lines = Some(vec!["x".into()]);
            let r = handle_iris_doc(&iris, &client, p, &store, &cache)
                .await
                .unwrap();
            let v = match &r.content[0] {
                rmcp::model::ContentBlock::Text(t) => {
                    serde_json::from_str::<serde_json::Value>(&t.text).unwrap()
                }
                _ => panic!("text"),
            };
            assert_eq!(v["success"], false, "{v}");
            assert!(
                v["line_edit"].is_null(),
                "a failed read must not report an edit: {v}"
            );
            // The caller must get the READ's own envelope, which names the real cause (the missing
            // document / namespace), NOT this handler's generic fallback. Both refuse and both write
            // nothing, so only the error_code distinguishes them — and a mutation deleting the
            // success check falls through to READ_UNREADABLE and would otherwise pass.
            assert_ne!(
                v["error_code"], "READ_UNREADABLE",
                "the read's own diagnosis must survive, not be replaced by a generic one: {v}"
            );
            let puts = server
                .received_requests()
                .await
                .unwrap_or_default()
                .iter()
                .filter(|q| q.method.as_str() == "PUT")
                .count();
            assert_eq!(puts, 0, "nothing may be written after a failed read");
        });
    }

    /// #418: a pre-write source-control probe that could not RUN must not become permission to
    /// write — and this has to be a BEHAVIOURAL test, because the source guard could not carry it.
    ///
    /// `a_failed_pre_write_probe_does_not_become_permission_to_write` in
    /// `tests/scm_policy_lives_in_one_table.rs` asserts the window has no `if let Ok(`, has an
    /// `Err(e) =>` arm, and that the arm returns an error. A mutation that inserts
    /// `Err(_e) => false,` BEFORE the real arm satisfies all three — the refusing arm is still
    /// textually there, just unreachable — and **that mutant survived**. The oracle was wrong, not
    /// the mutation. What cannot be faked is whether a PUT of the document happens, so that is what
    /// this asserts.
    ///
    /// The fixture is the real failure: GET, PUT and compile are mounted, `/action/query` is not, so
    /// the generator's probe 404s exactly as it does on an instance that cannot run it.
    #[test]
    fn a_probe_that_cannot_run_writes_nothing() {
        rt().block_on(async {
            async fn attempt(mount_probe: bool) -> (serde_json::Value, usize) {
                let server = MockServer::start().await;
                Mock::given(method("GET"))
                    .and(path_regex(r".*/doc/.*"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "result": {"content": doc().split('\n').collect::<Vec<_>>()}
                    })))
                    .mount(&server)
                    .await;
                Mock::given(method("PUT"))
                    .and(path_regex(r".*/doc/.*"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        // #566: a real Atelier PUT always carries `result.status` — "" when the
                        // document was stored. Omitting it is a shape IRIS never sends.
                        "result": {"status": ""}
                    })))
                    .mount(&server)
                    .await;
                Mock::given(method("POST"))
                    .and(path_regex(r".*/action/compile.*"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                        "status": {"errors": []}, "console": []
                    })))
                    .mount(&server)
                    .await;
                if mount_probe {
                    mount_no_source_control(&server).await;
                }
                let iris = IrisConnection::new(
                    server.uri(),
                    "APP",
                    "_SYSTEM",
                    "SYS",
                    DiscoverySource::EnvVar,
                );
                let client = reqwest::Client::new();
                let store = crate::elicitation::ElicitationStore::default();
                let cache = crate::elicitation::CheckoutCache::default();
                let mut p = params("put");
                p.content = Some("Class Demo.T { }\n".to_string());
                let r = handle_iris_doc(&iris, &client, p, &store, &cache)
                    .await
                    .expect("the tool must answer");
                let v = match &r.content[0] {
                    rmcp::model::ContentBlock::Text(t) => {
                        serde_json::from_str(&t.text).unwrap_or(serde_json::Value::Null)
                    }
                    _ => serde_json::Value::Null,
                };
                // The DOCUMENT put only — not the probe's own IrisDevTmp scratch class.
                let puts = server
                    .received_requests()
                    .await
                    .unwrap_or_default()
                    .iter()
                    .filter(|q| q.method.as_str() == "PUT" && q.url.path().ends_with("/Demo.T.cls"))
                    .count();
                (v, puts)
            }

            let (v, puts) = attempt(false).await;
            assert_eq!(
                puts, 0,
                "the document was written although the pre-write check never ran — a check that \
                 did not run is not a document that needs no checkout: {v}"
            );
            assert_eq!(v["success"], false, "{v}");
            assert!(
                v["error_code"].is_string(),
                "the refusal carries no error code, so the caller cannot tell why: {v}"
            );

            // CONTROL, and it is the load-bearing half: with the probe answering, the SAME call
            // writes. Without this, "refuse everything" would satisfy the assertions above.
            let (v2, puts2) = attempt(true).await;
            assert_eq!(
                puts2, 1,
                "the document is not written even when the probe answers, so the assertion above \
                 says nothing about the probe: {v2}"
            );
        });
    }

    /// A FAILED WRITE must return the write's envelope UNCHANGED — with its compile errors, and with no
    /// `line_edit` summary.
    ///
    /// A MUTATION SURVIVED without this too: removing the `write_result_succeeded` check passed, because
    /// every mock made the compile succeed. Attaching a summary to a failed write tells the caller the
    /// edit landed when it did not, which is worse than a bare failure.
    #[test]
    fn a_failed_write_keeps_its_own_envelope_and_reports_no_edit() {
        rt().block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path_regex(r".*/doc/.*"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "result": {"content": doc().split('\n').collect::<Vec<_>>()}
                })))
                .mount(&server)
                .await;
            Mock::given(method("PUT"))
                .and(path_regex(r".*/doc/.*"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    // #566: a real Atelier PUT always carries `result.status` — "" when the
                    // document was stored. Omitting it is a shape IRIS never sends.
                    "result": {"status": ""}
                })))
                .mount(&server)
                .await;
            // the compile REJECTS the class
            Mock::given(method("POST"))
                .and(path_regex(r".*/action/compile.*"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": [{"error": "ERROR #1026: Invalid command"}]},
                    "console": ["ERROR #1026: Invalid command"]
                })))
                .mount(&server)
                .await;
            mount_no_source_control(&server).await;
            let iris = IrisConnection::new(
                server.uri(),
                "APP",
                "_SYSTEM",
                "SYS",
                DiscoverySource::EnvVar,
            );
            let client = reqwest::Client::new();
            let store = crate::elicitation::ElicitationStore::default();
            let cache = crate::elicitation::CheckoutCache::default();
            let mut p = params("insert_lines");
            p.at = Some(1);
            p.lines = Some(vec!["// oops".into()]);
            p.compile = true;
            let r = handle_iris_doc(&iris, &client, p, &store, &cache)
                .await
                .unwrap();
            let v = match &r.content[0] {
                rmcp::model::ContentBlock::Text(t) => {
                    serde_json::from_str::<serde_json::Value>(&t.text).unwrap()
                }
                _ => panic!("text"),
            };
            assert_eq!(v["error_code"], "COMPILE_ERROR", "{v}");
            assert!(
                v["line_edit"].is_null(),
                "a failed write must not claim the edit landed: {v}"
            );
            assert!(
                v["compile_errors"].is_array(),
                "the compile diagnostics must survive: {v}"
            );
        });
    }

    /// The truncation guard's LOGIC, tested directly.
    ///
    /// The integration path cannot produce a truncated read — it forces `max_bytes: 0`, and
    /// `a_caller_supplied_max_bytes_cannot_cause_a_truncated_write` keeps that forcing. So a mutation
    /// removing the `if` survives the handler tests and always will; what is testable is the predicate,
    /// and it matters because the guard is what saves the document if the forcing is ever dropped.
    #[test]
    fn the_truncation_predicate_only_fires_on_a_truncated_payload() {
        assert!(read_was_truncated(
            &serde_json::json!({"success": true, "truncated": true})
        ));
        assert!(!read_was_truncated(
            &serde_json::json!({"success": true, "content": "x"})
        ));
        // not a string "true", and not merely present
        assert!(!read_was_truncated(
            &serde_json::json!({"truncated": "true"})
        ));
        assert!(!read_was_truncated(&serde_json::json!({})));
    }

    #[test]
    fn insert_writes_back_the_document_with_the_lines_added() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(3);
            p.lines = Some(vec!["/// doc".to_string()]);
            let (v, puts) = run(p).await;
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["line_edit"]["lines_before"], 6, "{v}");
            assert_eq!(v["line_edit"]["lines_after"], 7, "{v}");
            assert_eq!(v["line_edit"]["inserted"][0], "/// doc", "{v}");
            let doc = written_doc(&puts);
            assert!(
                doc.contains("/// doc"),
                "the new line must be written: {doc:?}"
            );
            // No CR assertions: the transport strips terminators, see
            // the_put_body_is_an_array_of_terminator_free_lines.
            assert!(doc.contains("Method A()"), "the rest survives: {doc:?}");
        });
    }

    #[test]
    fn delete_writes_back_the_document_with_the_line_gone() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(3);
            p.expect = Some("Method A()".into());
            let (v, puts) = run(p).await;
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["line_edit"]["removed"][0], "Method A()", "{v}");
            assert_eq!(v["line_edit"]["lines_after"], 5, "{v}");
            let doc = written_doc(&puts);
            assert!(
                !doc.contains("Method A()"),
                "the line must be gone: {doc:?}"
            );
            assert!(
                doc.starts_with("Class Demo.T"),
                "the rest survives: {doc:?}"
            );
        });
    }

    /// THE REFUSAL MUST NOT WRITE. A rejected edit that still PUT something would be the worst outcome
    /// available: the caller is told no, and the document changed anyway.
    #[test]
    fn a_wrong_expect_refuses_and_writes_nothing() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(3);
            p.expect = Some("Method NOPE()".into());
            let (v, puts) = run(p).await;
            assert_eq!(v["error_code"], "LINE_EXPECT_MISMATCH", "{v}");
            assert!(puts.is_empty(), "a refused edit must PUT nothing: {puts:?}");
        });
    }

    /// #626: the refusal carries `expected_found_at` and `lines_total` as JSON, so a caller can retry
    /// at the right line without reading the document again. `Method A()` is line 3 of `doc()`.
    #[test]
    fn a_shifted_expect_returns_where_the_text_now_is() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(5);
            p.expect = Some("Method A()".into());
            let (v, puts) = run(p).await;
            assert_eq!(v["error_code"], "LINE_EXPECT_MISMATCH", "{v}");
            assert_eq!(v["expected_found_at"], serde_json::json!([3]), "{v}");
            assert_eq!(v["lines_total"], 6, "{v}");
            assert!(puts.is_empty(), "still refused, nothing written: {puts:?}");
        });
    }

    /// Only the mismatch carries the field: on another refusal it would read as a claim about text
    /// nobody asked to find.
    #[test]
    fn other_line_edit_refusals_carry_no_found_at() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(3);
            let (v, _) = run(p).await;
            assert_eq!(v["success"], false, "{v}");
            assert!(v.get("expected_found_at").is_none(), "{v}");
        });
    }

    /// Same for delete without `expect`: refused, and nothing written.
    #[test]
    fn delete_without_expect_refuses_and_writes_nothing() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(3);
            let (v, puts) = run(p).await;
            assert_eq!(v["success"], false, "{v}");
            assert!(
                v["error"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("requires `expect`"),
                "{v}"
            );
            assert!(puts.is_empty(), "{puts:?}");
        });
    }

    /// An out-of-range `at` is refused before any write, and the message carries the real line count.
    #[test]
    fn an_out_of_range_at_refuses_and_writes_nothing() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(99);
            p.lines = Some(vec!["x".into()]);
            let (v, puts) = run(p).await;
            assert_eq!(v["success"], false, "{v}");
            assert_eq!(v["lines_total"], 6, "must report the real total: {v}");
            assert!(puts.is_empty(), "{puts:?}");
        });
    }

    /// A missing `at` is refused with no round trip at all — not even the read.
    #[test]
    fn a_missing_at_is_refused_before_reading() {
        rt().block_on(async {
            let p = params("insert_lines");
            let (v, puts) = run(p).await;
            assert_eq!(v["error_code"], "MISSING_PARAMS", "{v}");
            assert!(puts.is_empty(), "{puts:?}");
        });
    }

    /// insert_lines without `lines` is refused — inserting nothing is not an edit.
    #[test]
    fn insert_without_lines_is_refused() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(1);
            let (v, puts) = run(p).await;
            assert_eq!(v["error_code"], "MISSING_PARAMS", "{v}");
            assert!(puts.is_empty(), "{puts:?}");
        });
    }

    /// The read must be forced COMPLETE. A caller passing max_bytes must not cause a partial read to be
    /// edited and written back — that would truncate the document at the byte cap.
    #[test]
    fn a_caller_supplied_max_bytes_cannot_cause_a_truncated_write() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(1);
            p.lines = Some(vec!["// top".into()]);
            p.max_bytes = Some(10); // would slice the document to 10 bytes if it were honoured
            let (v, puts) = run(p).await;
            assert_eq!(v["success"], true, "{v}");
            let doc = written_doc(&puts);
            // the WHOLE document came back, plus the inserted line
            assert!(doc.contains("Method A()"), "tail must survive: {doc:?}");
            assert!(doc.ends_with("}"), "and the last line: {doc:?}");
            assert_eq!(v["line_edit"]["lines_before"], 6, "a full read: {v}");
        });
    }

    /// A class whose method body is NOT empty, carrying a license block.
    ///
    /// Both halves matter: with an empty body a skeleton equals the full source, and with no
    /// `/* */` header `strip_license` is a no-op — either way the assertions below would hold for
    /// the wrong reason.
    const BODIED_DOC: &str = "/* Copyright (c) 2026 by InterSystems Corporation. */\n\
         Class Demo.T Extends %RegisteredObject\n\
         {\n\
         Method A()\n\
         {\n\
         \tSet x = 41 + 1\n\
         \tQuit x\n\
         }\n\
         }\n";

    /// A document comfortably larger than the built-in default cap.
    fn oversized() -> String {
        let mut s = String::from("Class %Library.Big Extends %RegisteredObject\n{\n");
        // Derived from the constant, not a literal: the fixture must stay oversized if the cap
        // changes (CLAUDE.md — never restate a number that can be computed).
        while s.len() < crate::tools::doc_shape::BUILTIN_DEFAULT_MAX_BYTES * 2 {
            s.push_str("Parameter PADDINGVALUEFORTHISTEST = \"xxxxxxxxxxxxxxxxxxxxxxxx\";\n");
        }
        s.push_str("}\n");
        s
    }

    /// #430: a built-in class read with NO `max_bytes` is capped by default, and the envelope says
    /// whose cap did it.
    ///
    /// Written because `is_builtin_package` and the cap constant were unit-tested while nothing
    /// asserted the cap was ever APPLIED — a `pub` function with passing tests and no reachable
    /// call site looks identical to a working feature (CLAUDE.md).
    #[test]
    fn a_builtin_read_is_capped_by_default_and_says_so() {
        rt().block_on(async {
            let mut p = params("get");
            p.name = Some("%Library.Big.cls".into());
            let (v, _) = run_with_doc(oversized(), p).await;
            assert_eq!(v["truncated"], true, "{v}");
            assert_eq!(
                v["max_bytes_default_applied"],
                crate::tools::doc_shape::BUILTIN_DEFAULT_MAX_BYTES,
                "the envelope must name the default that cut it: {v}"
            );
            let hint = v["hint"].as_str().unwrap_or_default();
            assert!(
                hint.contains("next_offset") || v["next_offset"].is_number(),
                "{v}"
            );
        });
    }

    /// The other half: a USER class is not capped. Without this, a cap applied to everything would
    /// pass the test above, and the pair is what makes the built-in check load-bearing.
    #[test]
    fn a_user_class_is_not_capped_by_default() {
        rt().block_on(async {
            let p = params("get");
            let (v, _) = run_with_doc(oversized(), p).await;
            assert!(
                v["truncated"].is_null(),
                "a user class must come back whole: {}",
                v["truncated"]
            );
            assert!(
                v["max_bytes_default_applied"].is_null(),
                "and no default was applied: {v}"
            );
        });
    }

    /// `max_bytes: 0` means unlimited and must DEFEAT the built-in default.
    ///
    /// This is the behavioural proof for making the field `Option<usize>`. With a bare `usize`,
    /// "I said 0" and "I said nothing" are the same request, so this test and
    /// `a_builtin_read_is_capped_by_default_and_says_so` could not both pass.
    #[test]
    fn an_explicit_zero_defeats_the_builtin_default() {
        rt().block_on(async {
            let mut p = params("get");
            p.name = Some("%Library.Big.cls".into());
            p.max_bytes = Some(0);
            let (v, _) = run_with_doc(oversized(), p).await;
            assert!(
                v["truncated"].is_null(),
                "an explicit 0 is unlimited: {}",
                v["truncated"]
            );
            assert!(
                v["max_bytes_default_applied"].is_null(),
                "and the default did not fire: {v}"
            );
        });
    }

    /// #430: `put` REFUSES a skeleton, and writes nothing at all.
    ///
    /// Written because the guard was unreachable when first added: `SKELETON_WRITE_REFUSED`
    /// appeared in exactly one place in the workspace — its own source line — so every assertion
    /// about it was an assertion about text, not about behaviour (CLAUDE.md: existence is not
    /// reachability). The `puts.is_empty()` half is the one that matters: a refusal that still
    /// PUT the document would be worse than no guard, because the envelope would say refused.
    #[test]
    fn a_skeleton_is_refused_on_write_and_nothing_is_put() {
        rt().block_on(async {
            let mut p = params("put");
            // Built by the real skeleton builder, not hand-written, so the test cannot pass on a
            // marker that drifted from what `get` actually emits.
            let built = match crate::tools::doc_shape::skeleton(BODIED_DOC) {
                crate::tools::doc_shape::Skeletonized::Elided { content, .. } => content,
                other => panic!("the fixture must yield a skeleton, got {other:?}"),
            };
            p.content = Some(built);
            let (v, puts) = run_with_doc(BODIED_DOC.to_string(), p).await;
            assert_eq!(v["error_code"], "SKELETON_WRITE_REFUSED", "{v}");
            assert!(
                puts.is_empty(),
                "a refused write must PUT nothing: {puts:?}"
            );
            let msg = v["error"].as_str().unwrap_or_default();
            assert!(
                msg.contains("shape='full'"),
                "the refusal must name the way forward: {msg:?}"
            );
        });
    }

    /// The other side of the guard: ordinary source is NOT refused.
    ///
    /// Without this, a guard that refused every write would pass the test above, and the pair is
    /// what makes the refusal a discrimination rather than a blanket.
    #[test]
    fn ordinary_source_is_still_written() {
        rt().block_on(async {
            let mut p = params("put");
            p.content = Some(BODIED_DOC.to_string());
            let (v, puts) = run_with_doc(BODIED_DOC.to_string(), p).await;
            assert_ne!(v["error_code"], "SKELETON_WRITE_REFUSED", "{v}");
            assert_eq!(puts.len(), 1, "the document must be written: {puts:?}");
        });
    }

    /// #430: a get-side VIEW parameter must never reach the read that an edit writes back.
    ///
    /// `insert_lines` builds its read with `..p.clone()`, so every new `get` parameter is inherited
    /// by default — that is the trap this pins. A `shape='skeleton'` read written back replaces
    /// every method body with a comment, and `strip_license` would drop the copyright header of
    /// whatever was edited. Both are silent, total content loss, and both are what the caller
    /// literally asked for on the READ side, which is why the forcing cannot be left implicit.
    #[test]
    fn a_line_edit_never_inherits_a_partial_view() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(1);
            p.lines = Some(vec!["// top".into()]);
            p.shape = Some("skeleton".into());
            p.strip_license = true;
            let (v, puts) = run_with_doc(BODIED_DOC.to_string(), p).await;
            assert_eq!(v["success"], true, "{v}");
            let written = written_doc(&puts);
            assert!(
                written.contains("Set x = 41 + 1"),
                "the method body must survive the write: {written:?}"
            );
            assert!(
                !written.contains(crate::tools::doc_shape::SKELETON_MARKER),
                "an elision marker must never be written to IRIS: {written:?}"
            );
            assert!(
                written.contains("Copyright"),
                "strip_license must not reach the write either: {written:?}"
            );
            assert!(
                written.contains("// top"),
                "and the edit itself still happened: {written:?}"
            );
        });
    }
}

#[cfg(test)]
mod prop_collision_put_tests {
    //! #263 on the tool the report actually used: `iris_doc{mode:put, compile:true}`.
    //!
    //! The first attempt at this fix put the branch in `builtin_hint` and verified it there. That
    //! is invisible to the real defect: `fail_with` lets the payload's own `hint` beat the built-in
    //! one, and this path sets `hint` whenever `note_error_undercount` fires. So the coverage has
    //! to run through `do_write`, which is what this does.
    //!
    //! NOTE: `do_write` writes the VS Code breadcrumb `~/.iris-agentic-dev/open-hint.json` on every
    //! successful PUT, so running these rewrites that one transient file — exactly as a real put
    //! does. Nothing else outside the process is touched.
    use super::*;
    use crate::iris::connection::DiscoverySource;
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// The verbatim console line from the report.
    const PROP_COLLISION: &str = "ERROR <EnsSearchTable>PropCollision: SearchTable property \
         collision: Property 'PatientFirstName' in class 'HOSPITAL.Search.HL7' cannot override \
         the definition from class 'Hospital.SearchTable.PatientFirstName'";

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// PUT succeeds, then the compile comes back with `console` as given and the first line as the
    /// structured error — the shape `compile_error_list` reads.
    async fn put_then_compile(first_error: &str, console: Vec<&str>) -> serde_json::Value {
        put_compile_and_query(first_error, console, None, None).await
    }

    /// As above, but also answers `/action/query`. #263 proposal 2 issues two of them and they must
    /// be told apart, so each is routed on the SQL text in the request body:
    /// `SearchTableProp` for the registration lookup, `CompiledClass` for the class probe.
    /// `None` leaves that route unmounted, which is how the "the lookup failed" case is produced —
    /// wiremock answers an unmatched request with a 404.
    async fn put_compile_and_query(
        first_error: &str,
        console: Vec<&str>,
        registration_rows: Option<serde_json::Value>,
        class_probe_rows: Option<serde_json::Value>,
    ) -> serde_json::Value {
        let server = MockServer::start().await;
        if let Some(rows) = registration_rows {
            Mock::given(method("POST"))
                .and(path_regex(r".*/action/query.*"))
                .and(wiremock::matchers::body_string_contains("SearchTableProp"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"result": {"content": rows}})),
                )
                .mount(&server)
                .await;
        }
        if let Some(rows) = class_probe_rows {
            Mock::given(method("POST"))
                .and(path_regex(r".*/action/query.*"))
                .and(wiremock::matchers::body_string_contains("CompiledClass"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({"result": {"content": rows}})),
                )
                .mount(&server)
                .await;
        }
        Mock::given(method("PUT"))
            .and(path_regex(r".*/doc/.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                // #566: a real Atelier PUT always carries `result.status` — "" when the
                // document was stored. Omitting it is a shape IRIS never sends.
                "result": {"status": ""}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r".*/action/compile.*"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": [{"error": first_error}]},
                "console": console,
            })))
            .mount(&server)
            .await;
        let iris = IrisConnection::new(
            server.uri(),
            "HOSPITAL",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        let client = reqwest::Client::new();
        let r = do_write(
            &iris,
            &client,
            "HOSPITAL.Search.HL7.cls",
            "Class HOSPITAL.Search.HL7 Extends EnsLib.HL7.SearchTable\n{\n}\n",
            "HOSPITAL",
            true,
            false,
        )
        .await
        .expect("the tool must answer, not error out of the transport");
        match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => serde_json::from_str(&t.text).unwrap(),
            _ => panic!("expected text content"),
        }
    }

    /// End to end on the reported tool. NOTE: this one passes even without the explicit
    /// `apply_prop_collision_hint` call on this path, because with no undercount nothing sets
    /// `hint` and the envelope's built-in branch supplies it. It is here to pin the OUTCOME the
    /// report asked for; `the_diagnosis_beats_the_undercount_hint_on_the_put_path` is the one that
    /// pins the call.
    #[test]
    fn iris_doc_put_carries_the_prop_collision_diagnosis() {
        rt().block_on(async {
            let v = put_then_compile(PROP_COLLISION, vec![PROP_COLLISION]).await;
            assert_eq!(v["error_code"], "COMPILE_ERROR", "{v}");
            let h = v["hint"].as_str().unwrap_or_default();
            assert!(h.contains("Ens_Config.SearchTableProp"), "{v}");
            assert!(h.contains("%DeleteId"), "{v}");
            assert!(
                !h.contains("cascades of the first"),
                "the generic text must not be what the caller gets: {v}"
            );
        });
    }

    /// The case that defeats a naive fix, and the one that kills the mutation: IRIS counted more
    /// errors than were parsed, so `note_error_undercount` overwrites `hint` AFTER everything else.
    /// The diagnosis must still win, and the incompleteness must survive as a fact and in the text.
    #[test]
    fn the_diagnosis_beats_the_undercount_hint_on_the_put_path() {
        rt().block_on(async {
            let v = put_then_compile(
                PROP_COLLISION,
                vec![
                    PROP_COLLISION,
                    "  > ERROR #5490: Error running generator for method 'IndexDoc'",
                    "Detected 7 errors during compilation in 0.03s.",
                ],
            )
            .await;
            assert_eq!(v["errors_incomplete"], true, "precondition — {v}");
            let h = v["hint"].as_str().unwrap_or_default();
            assert!(
                h.contains("Ens_Config.SearchTableProp"),
                "the diagnosis must beat the undercount text: {v}"
            );
            assert!(
                h.contains("INCOMPLETE"),
                "and must not silently swallow the undercount: {v}"
            );
        });
    }

    // ── #263 proposal 2: the answer on the payload ──────────────────────────────────────────

    /// The whole point: the delete argument arrives with the failure, and the hint names it, so the
    /// fix is one `%DeleteId` with no diagnostic query.
    #[test]
    fn the_stale_registration_is_looked_up_and_the_hint_names_the_delete_id() {
        rt().block_on(async {
            let v = put_compile_and_query(
                PROP_COLLISION,
                vec![PROP_COLLISION],
                Some(serde_json::json!([{
                    "ID": "EnsLib.HL7.SearchTable||PatientFirstName",
                    "Name": "PatientFirstName",
                    "PropId": 5,
                    "ClassExtent": "EnsLib.HL7.SearchTable",
                    "ClassDerivation": "Hospital.SearchTable.PatientFirstName~EnsLib.HL7.SearchTable",
                }])),
                // the accused class probe comes back EMPTY — the class really is gone
                Some(serde_json::json!([])),
            )
            .await;
            let sr = &v["stale_registration"];
            assert_eq!(
                sr["delete_id"], "EnsLib.HL7.SearchTable||PatientFirstName",
                "{v}"
            );
            assert_eq!(sr["prop"], "PatientFirstName", "{v}");
            assert_eq!(
                sr["accused_class"], "Hospital.SearchTable.PatientFirstName",
                "{v}"
            );
            assert_eq!(
                sr["accused_class_exists"], false,
                "an empty dictionary probe means the accused class is gone: {v}"
            );
            let h = v["hint"].as_str().unwrap_or_default();
            assert!(
                h.contains("ALREADY ON THIS PAYLOAD"),
                "the hint must stop prescribing a SELECT once the answer is present: {v}"
            );
            assert!(
                h.contains("EnsLib.HL7.SearchTable||PatientFirstName"),
                "the hint must name the actual id: {v}"
            );
        });
    }

    /// The honest-silence case. With no `/action/query` route mounted the lookup gets a 404, and a
    /// broken query must NOT be reported as "no stale registration" — that would read as a clean
    /// answer. The field is absent and the hint falls back to prescribing the SELECT.
    #[test]
    fn a_failed_lookup_attaches_nothing_and_keeps_the_select_in_the_hint() {
        rt().block_on(async {
            let v = put_compile_and_query(PROP_COLLISION, vec![PROP_COLLISION], None, None).await;
            assert!(
                v["stale_registration"].is_null(),
                "a failed lookup must not invent an answer: {v}"
            );
            let h = v["hint"].as_str().unwrap_or_default();
            assert!(
                h.contains("Ens_Config.SearchTableProp"),
                "the hint is still correct and still actionable: {v}"
            );
            assert!(
                !h.contains("ALREADY ON THIS PAYLOAD"),
                "must not claim an answer it does not have: {v}"
            );
        });
    }

    /// Found by a SURVIVING MUTATION: changing `Undetermined => None` to `Undetermined => Some(false)`
    /// in `enrich` passed every test, because the only assertion on that mapping went through
    /// `build` with a hand-written `None`. The real path was unasserted — so a broken class probe
    /// could have reported `accused_class_exists: false`, i.e. "that class is gone", on the strength
    /// of a failed query. The registration route is mounted and the class probe is NOT, which is
    /// what makes `class_presence` return `Undetermined`.
    #[test]
    fn an_unanswerable_class_probe_omits_the_existence_claim_on_the_real_path() {
        rt().block_on(async {
            let v = put_compile_and_query(
                PROP_COLLISION,
                vec![PROP_COLLISION],
                Some(serde_json::json!([{
                    "ID": "EnsLib.HL7.SearchTable||PatientFirstName",
                    "Name": "PatientFirstName",
                    "PropId": 5,
                    "ClassExtent": "EnsLib.HL7.SearchTable",
                    "ClassDerivation": "Hospital.SearchTable.PatientFirstName~EnsLib.HL7.SearchTable",
                }])),
                None,
            )
            .await;
            let sr = &v["stale_registration"];
            // the lookup itself still succeeded, so the useful part is present
            assert_eq!(
                sr["delete_id"], "EnsLib.HL7.SearchTable||PatientFirstName",
                "{v}"
            );
            // but nothing is claimed about the accused class
            assert!(
                sr.get("accused_class_exists").is_none(),
                "an undetermined probe must not become a false: {v}"
            );
        });
    }

    /// Zero rows is a different real answer, and the hint must not then promise a delete id.
    #[test]
    fn no_registered_row_is_reported_as_a_live_collision_not_a_stale_one() {
        rt().block_on(async {
            let v = put_compile_and_query(
                PROP_COLLISION,
                vec![PROP_COLLISION],
                Some(serde_json::json!([])),
                Some(serde_json::json!([{"IsCompiled": 1}])),
            )
            .await;
            let sr = &v["stale_registration"];
            assert!(sr["delete_id"].is_null(), "{v}");
            assert!(
                sr["note"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("NOT a stale"),
                "{v}"
            );
            assert_eq!(
                sr["accused_class_exists"], true,
                "the probe found the class compiled: {v}"
            );
            let h = v["hint"].as_str().unwrap_or_default();
            assert!(!h.contains("ALREADY ON THIS PAYLOAD"), "{v}");
        });
    }

    /// POSITIVE CONTROL on this path: an ordinary compile error is untouched.
    #[test]
    fn an_ordinary_put_compile_error_keeps_the_generic_hint() {
        rt().block_on(async {
            let v = put_then_compile(
                "ERROR #1026: Invalid command",
                vec!["ERROR #1026: Invalid command"],
            )
            .await;
            let h = v["hint"].as_str().unwrap_or_default();
            assert!(!h.contains("SearchTableProp"), "{v}");
            assert!(h.contains("cascades of the first"), "{v}");
        });
    }
}

// #331: `storage_strip_message_tests` lived here — eight tests pinning the properties of the
// STORAGE_STRIP_BLOCKED message (the FIX before the bypass; the bypass unnamed when the class is
// absent). Removed with the message they assert on. They were good tests of a message that should no
// longer exist, and the guard that replaces them is
// `the_5559_hint_never_advises_deleting_a_storage_block` in mod.rs — which asserts the destructive
// INSTRUCTION appears nowhere, rather than that it is well worded.

#[cfg(test)]
mod doc_mode_single_source_tests {
    //! `DocMode` is the only definition of the mode set. These tests pin the three things that used
    //! to be written out separately: what parses, what is advertised, and what the write gate treats
    //! as a write.
    use super::*;

    /// Every variant, listed ONCE for the tests.
    ///
    /// The `match` below is what makes this list impossible to leave stale: it has no wildcard, so
    /// adding a `DocMode` variant is a COMPILE error here until it is named. That is the guard that a
    /// hand-written count or a `ALL.len() == 4` assertion cannot give — those go stale silently.
    fn every_variant() -> Vec<DocMode> {
        let exhaustiveness_probe = DocMode::Get;
        match exhaustiveness_probe {
            DocMode::Get
            | DocMode::Put
            | DocMode::Delete
            | DocMode::Head
            | DocMode::InsertLines
            | DocMode::DeleteLines => {}
        }
        vec![
            DocMode::Get,
            DocMode::Put,
            DocMode::Delete,
            DocMode::Head,
            DocMode::InsertLines,
            DocMode::DeleteLines,
        ]
    }

    /// `ALL` must contain every variant. If one is missing, `parse` can never produce it, so its
    /// dispatch arm is dead code and the mode is silently unreachable.
    #[test]
    fn all_contains_every_variant() {
        for v in every_variant() {
            assert!(
                DocMode::ALL.contains(&v),
                "{v:?} is missing from DocMode::ALL — parse() can never return it, so its dispatch \
                 arm is unreachable"
            );
        }
        assert_eq!(
            DocMode::ALL.len(),
            every_variant().len(),
            "ALL has an entry that is not a real variant, or a duplicate"
        );
    }

    #[test]
    fn every_variant_round_trips_through_its_wire_spelling() {
        for v in every_variant() {
            assert_eq!(DocMode::parse(v.as_str()), Some(v), "{v:?}");
        }
    }

    /// Parsing stays case-insensitive — the behaviour before `parse` was rewritten to derive from
    /// `ALL`. A caller sending `PUT` must still write.
    #[test]
    fn parsing_is_still_case_insensitive() {
        assert_eq!(DocMode::parse("PUT"), Some(DocMode::Put));
        assert_eq!(DocMode::parse("Delete"), Some(DocMode::Delete));
        assert_eq!(DocMode::parse("HeAd"), Some(DocMode::Head));
        assert_eq!(DocMode::parse("nonsense"), None);
    }

    /// The advertised list must name every mode, so the unknown-mode error cannot omit one that
    /// actually works.
    #[test]
    fn the_advertised_list_names_every_variant() {
        let advertised = DocMode::valid_values();
        for v in every_variant() {
            assert!(
                advertised.contains(v.as_str()),
                "{} is dispatchable but not advertised in {advertised:?}",
                v.as_str()
            );
        }
    }

    /// The expected verdict for every mode, stated as DATA and independently of `is_write`.
    ///
    /// A MUTATION SURVIVED without this. The gate now DERIVES from `is_write`, which is right — but it
    /// makes "the gate agrees with is_write" TAUTOLOGICAL: a mode dispatched to a write handler and
    /// classified as a read has both sides reading the same wrong answer, and they agree. The risk
    /// moved from "two copies disagree" to "the one copy is wrong", and only an independent statement
    /// of the verdict catches that.
    ///
    /// Same shape as `every_interop_tool_is_classified` for tools: a second, deliberate assertion so a
    /// new entry cannot inherit a default.
    const EXPECTED_WRITE: &[(&str, bool)] = &[
        ("get", false),
        ("head", false),
        ("put", true),
        ("delete", true),
        // #24: a positional edit reads the document, rewrites it and PUTs it back — as much a write as
        // `put`, and `delete_lines` destroys content. Stated here deliberately: the compile error from
        // the exhaustiveness probe above is what forced this decision rather than letting the new modes
        // inherit whatever `is_write` happened to say.
        ("insert_lines", true),
        ("delete_lines", true),
    ];

    /// Every mode must appear in `EXPECTED_WRITE`. A new mode FAILS here, by name, until someone
    /// states whether it writes — rather than silently taking whatever `is_write` happens to say.
    #[test]
    fn every_mode_has_an_independently_stated_verdict() {
        for v in every_variant() {
            let stated = EXPECTED_WRITE
                .iter()
                .find(|(name, _)| *name == v.as_str())
                .map(|(_, w)| *w);
            let Some(stated) = stated else {
                panic!(
                    "mode '{}' has no entry in EXPECTED_WRITE. Add one saying whether it WRITES — \
                     deliberately, because the write gate derives from is_write() and cannot \
                     second-guess it. If it writes, a missing entry means an ungated write.",
                    v.as_str()
                );
            };
            assert_eq!(
                v.is_write(),
                stated,
                "mode '{}': is_write() says {} but EXPECTED_WRITE says {}",
                v.as_str(),
                v.is_write(),
                stated
            );
        }
        assert_eq!(
            EXPECTED_WRITE.len(),
            every_variant().len(),
            "EXPECTED_WRITE names a mode that does not exist, or duplicates one"
        );
    }

    /// CONTROL: both polarities occur. If `is_write` were stuck on or off, the per-variant test above
    /// would catch it — but this says so directly, so a future all-write or all-read enum is visible.
    #[test]
    fn both_polarities_exist() {
        let writes = every_variant().iter().filter(|m| m.is_write()).count();
        assert!(writes > 0, "no write modes at all?");
        assert!(writes < every_variant().len(), "every mode is a write?");
    }
}

#[cfg(test)]
mod checked_write_tests {
    //! #417: under CCR a put names the version this session read, and a 409 is a typed refusal.
    use super::*;
    use crate::iris::connection::DiscoverySource;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    const P: &str = "/api/atelier/v1/USER/doc/Demo.Item.cls";
    const CLS: &str = "Class Demo.Item\n{\n}\n";

    fn conn(server: &MockServer) -> IrisConnection {
        // wiremock hands a finished test's server to the next one, URI included: forget what an
        // earlier test recorded against it.
        let prefix = format!("{}|", server.uri());
        seen_versions()
            .lock()
            .unwrap()
            .retain(|k, _| !k.starts_with(&prefix));
        IrisConnection::new(
            server.uri(),
            "USER",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        )
    }

    fn json_of(r: &rmcp::model::CallToolResult) -> serde_json::Value {
        match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => serde_json::from_str(&t.text).unwrap(),
            _ => panic!("expected text content"),
        }
    }

    async fn serve_get(server: &MockServer, ts: &str) {
        Mock::given(method("GET"))
            .and(path(P))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": []},
                "result": {"name": "Demo.Item.cls", "ts": ts, "content": ["Class Demo.Item", "{", "}"]}
            })))
            .mount(server)
            .await;
    }

    async fn get(iris: &IrisConnection) -> serde_json::Value {
        let p: IrisDocParams =
            serde_json::from_value(serde_json::json!({"mode": "get", "name": "Demo.Item.cls"}))
                .unwrap();
        json_of(&handle_get(iris, &reqwest::Client::new(), p).await.unwrap())
    }

    async fn put(iris: &IrisConnection) -> serde_json::Value {
        json_of(
            &do_write(
                iris,
                &reqwest::Client::new(),
                "Demo.Item.cls",
                CLS,
                "USER",
                false,
                false,
            )
            .await
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn a_get_reports_the_version() {
        let server = MockServer::start().await;
        serve_get(&server, "2026-12-11 10:00:00.000").await;
        let v = get(&conn(&server)).await;
        assert_eq!(v["timestamp"], "2026-12-11 10:00:00.000", "{v}");
    }

    #[tokio::test]
    async fn under_ccr_a_put_names_the_version_read_and_the_next_one_the_version_written() {
        SCM_MODE_FOR_TEST.with(|c| c.set(Some(crate::scm_mode::ScmMode::Server)));
        let server = MockServer::start().await;
        serve_get(&server, "T1").await;
        Mock::given(method("PUT"))
            .and(path(P))
            .and(header("If-None-Match", "T1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"status": {"errors": []}, "result": {"status": "", "ts": "T2"}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path(P))
            .and(header("If-None-Match", "T2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"status": {"errors": []}, "result": {"status": "", "ts": "T3"}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let iris = conn(&server);
        get(&iris).await;
        assert_eq!(put(&iris).await["success"], true);
        assert_eq!(put(&iris).await["success"], true);
        let reqs: Vec<Request> = server.received_requests().await.unwrap();
        assert!(
            reqs.iter()
                .filter(|r| r.method.as_str() == "PUT")
                .all(|r| r.url.query().is_none()),
            "a checked write never sends ignoreConflict"
        );
    }

    #[tokio::test]
    async fn under_ccr_a_newer_version_is_a_typed_refusal_and_is_not_retried() {
        SCM_MODE_FOR_TEST.with(|c| c.set(Some(crate::scm_mode::ScmMode::Server)));
        let server = MockServer::start().await;
        serve_get(&server, "T1").await;
        Mock::given(method("PUT"))
            .and(path(P))
            .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
                "status": {"errors": []},
                "result": {"name": "Demo.Item.cls", "ts": "T9", "content": ["Class Demo.Item", "{", "}"]}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let iris = conn(&server);
        get(&iris).await;
        let v = put(&iris).await;
        assert_eq!(v["error_code"], "DOC_CONFLICT", "{v}");
        assert_eq!(v["based_on"], "T1", "{v}");
        assert_eq!(v["server_version"], "T9", "{v}");
        assert_eq!(v["scm_mode"], "server", "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap_or_default()
                .contains("iris_doc(mode='get'"),
            "{v}"
        );
        // The refusal does not adopt the server's version: only a read does.
        assert_eq!(
            seen_version(&iris, "USER", "Demo.Item.cls").as_deref(),
            Some("T1")
        );
    }

    #[tokio::test]
    async fn under_ccr_a_document_never_read_goes_without_a_base() {
        SCM_MODE_FOR_TEST.with(|c| c.set(Some(crate::scm_mode::ScmMode::Server)));
        let server = MockServer::start().await;
        Mock::given(method("PUT"))
            .and(path(P))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                serde_json::json!({"status": {"errors": []}, "result": {"ts": "T4"}}),
            ))
            .mount(&server)
            .await;
        let v = put(&conn(&server)).await;
        assert_eq!(v["error_code"], "DOC_CONFLICT", "{v}");
        assert!(v["based_on"].is_null(), "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap_or_default()
                .contains("has not read it"),
            "{v}"
        );
        let reqs: Vec<Request> = server.received_requests().await.unwrap();
        assert!(reqs
            .iter()
            .all(|r| !r.headers.contains_key("if-none-match")));
    }

    #[tokio::test]
    async fn in_none_mode_a_put_is_checked_as_in_server_mode() {
        SCM_MODE_FOR_TEST.with(|c| c.set(Some(crate::scm_mode::ScmMode::None)));
        let server = MockServer::start().await;
        serve_get(&server, "T1").await;
        Mock::given(method("PUT"))
            .and(path(P))
            .respond_with(ResponseTemplate::new(409).set_body_json(
                serde_json::json!({"status": {"errors": []}, "result": {"ts": "T9"}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let iris = conn(&server);
        get(&iris).await;
        let v = put(&iris).await;
        assert_eq!(v["error_code"], "DOC_CONFLICT", "{v}");
        assert_eq!(v["based_on"], "T1", "{v}");
        assert_eq!(v["scm_mode"], "none", "{v}");
        let reqs: Vec<Request> = server.received_requests().await.unwrap();
        let puts: Vec<&Request> = reqs.iter().filter(|r| r.method.as_str() == "PUT").collect();
        assert_eq!(puts.len(), 1, "one PUT, sent with its base version");
        assert!(
            puts[0].headers.contains_key("if-none-match"),
            "a put in none mode names the version this session read"
        );
        assert!(
            !puts[0].url.query().unwrap_or("").contains("ignoreConflict"),
            "a put in none mode must not ask IRIS to ignore the conflict"
        );
    }

    #[tokio::test]
    async fn outside_ccr_a_put_still_overwrites() {
        SCM_MODE_FOR_TEST.with(|c| c.set(Some(crate::scm_mode::ScmMode::Client)));
        let server = MockServer::start().await;
        serve_get(&server, "T1").await;
        Mock::given(method("PUT"))
            .and(path(P))
            .and(query_param("ignoreConflict", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"status": {"errors": []}, "result": {"status": "", "ts": "T2"}}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let iris = conn(&server);
        get(&iris).await;
        assert_eq!(put(&iris).await["success"], true);
        let reqs: Vec<Request> = server.received_requests().await.unwrap();
        assert!(reqs
            .iter()
            .all(|r| !r.headers.contains_key("if-none-match")));
    }
}

/// #577: a line edit that would leave a method body's braces unbalanced is refused before anything is
/// written, through the handler, on the same stateful mock the other line-edit tests use.
#[cfg(test)]
mod unbalanced_line_edit_tests {
    use super::line_edit_mode_tests::{params, rt, run_with_doc, written_doc};

    fn class() -> String {
        [
            "Class Demo.T Extends %RegisteredObject",
            "{",
            "",
            "ClassMethod Run(x As %Integer)",
            "{",
            "    If x {",
            "        Write 1",
            "    }",
            "    Quit",
            "}",
            "",
            "}",
            "",
        ]
        .join("\n")
    }

    #[test]
    fn deleting_one_brace_of_a_pair_is_refused_and_writes_nothing() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(8);
            p.expect = Some("    }".into());
            let (v, puts) = run_with_doc(class(), p).await;
            assert_eq!(v["error_code"], "UNBALANCED_METHOD_BODY", "{v}");
            assert_eq!(v["applied"], false, "{v}");
            assert_eq!(v["unbalanced_methods"][0]["name"], "Run", "{v}");
            assert_eq!(v["unbalanced_methods"][0]["excess_open"], 1, "{v}");
            assert!(
                v["error"].as_str().unwrap_or("").contains("Run (line 4)"),
                "{v}"
            );
            assert!(
                !puts.iter().any(|b| b.contains("Demo.T")),
                "a refused edit must not PUT the document: {puts:?}"
            );
        });
    }

    #[test]
    fn allow_unbalanced_writes_it() {
        rt().block_on(async {
            let mut p = params("delete_lines");
            p.at = Some(8);
            p.expect = Some("    }".into());
            p.allow_unbalanced = true;
            let (v, puts) = run_with_doc(class(), p).await;
            assert_ne!(v["error_code"], "UNBALANCED_METHOD_BODY", "{v}");
            let doc = written_doc(&puts);
            assert!(
                doc.contains("        Write 1\n    Quit"),
                "the edit was written: {doc:?}"
            );
        });
    }

    #[test]
    fn a_whole_block_in_one_insert_is_written() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(9);
            p.lines = Some(vec![
                "    If x=2 {".into(),
                "        Write 2".into(),
                "    }".into(),
            ]);
            let (v, puts) = run_with_doc(class(), p).await;
            assert_eq!(v["success"], true, "{v}");
            assert!(written_doc(&puts).contains("        Write 2"), "{puts:?}");
        });
    }

    #[test]
    fn half_a_block_in_one_insert_is_refused() {
        rt().block_on(async {
            let mut p = params("insert_lines");
            p.at = Some(9);
            p.lines = Some(vec!["    If x=2 {".into(), "        Write 2".into()]);
            let (v, _) = run_with_doc(class(), p).await;
            assert_eq!(v["error_code"], "UNBALANCED_METHOD_BODY", "{v}");
        });
    }
}

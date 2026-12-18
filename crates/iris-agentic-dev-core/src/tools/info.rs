//! iris_info — namespace/document discovery via Atelier REST.
//! iris_macro — macro introspection.
//! iris_debug — debug tools via Atelier xecute + SQL.
//! iris_generate — LLM-based class/test generation.

use crate::iris::connection::IrisConnection;
use crate::objectscript::os_str_expr;
use crate::tools::log_store;
use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::{Arc, Mutex};

fn ok_json(v: serde_json::Value) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    Ok(rmcp::model::CallToolResult::success(vec![
        rmcp::model::ContentBlock::text(v.to_string()),
    ]))
}
fn err_json(code: &str, msg: &str) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    crate::tools::envelope::fail(code, msg)
}
fn default_limit() -> usize {
    20
}

// ── iris_info ────────────────────────────────────────────────────────────────

/// The values `iris_info`'s `what` accepts.
///
/// This list used to exist three times — the field's doc comment, the tool description, and the
/// "Unknown what=" error — with nothing tying them together. Unlike the other eight enum parameters,
/// `what` carries no `#[schemars(extend("enum" = …))]`, so the schema does not constrain it and the
/// description is all a caller has to go on. That shape has already cost this repo twice: the two new
/// `iris_doc` modes shipped absent from their own description, and the README's tool list drifted by
/// seven entries (#294).
///
/// The error text is now generated from here, and the test below pins the description against it. The
/// match arms themselves are NOT checked — that would need a live call per value — so adding a value
/// here without an arm still reaches the `other` branch. Stated so this is not read as more than it is.
pub(crate) const INFO_WHAT: &[&str] = &[
    "documents",
    "modified",
    "namespace",
    "metadata",
    "jobs",
    "csp_apps",
    "csp_debug",
    "sa_schema",
];

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InfoParams {
    /// What to fetch: documents, modified, namespace, metadata, jobs, csp_apps, csp_debug, sa_schema
    pub what: String,
    /// Document type filter for what=documents: ALL (default, every type), CLS, RTN (every
    /// routine type), MAC, INT, INC, CSP, OTH
    pub doc_type: Option<String>,
    /// what=sa_schema: the XData namespace URL of the Studio Assist schema, e.g.
    /// `http://www.intersystems.com/deepsee/subjectarea` (not a cube name)
    pub name: Option<String>,
    /// IRIS namespace. OMIT this field to use the connection's configured namespace
    /// (IRIS_NAMESPACE) — only pass a value to deliberately target a different namespace.
    #[serde(default)]
    pub namespace: Option<String>,
    /// If true, bypass the log store and return the results inline. For what=documents the list
    /// is still capped at IRIS_INFO_MAX_DOCUMENTS (default 500), with truncated/total_count.
    #[serde(default)]
    pub inline: bool,
    /// what=documents: also list this server's scratch classes (IrisDevTmp.*), hidden by default.
    #[serde(default)]
    pub include_scratch: bool,
}

/// #476: the `/docnames` route of a `doc_type`. Atelier's categories are CLS, RTN, CSP and OTH,
/// with `*` for all; routine types are a second segment. `ALL` used to mean classes only, and
/// MAC/INT/INC went to `/docnames/MAC`, which answers 400 (measured on IRIS 2026.1, IRIS 2018.1
/// and Caché 2018.1).
pub fn docnames_route(doc_type: &str) -> String {
    match doc_type.to_ascii_uppercase().as_str() {
        "" | "ALL" | "*" => "*".to_string(),
        t @ ("MAC" | "INT" | "INC") => format!("RTN/{}", t.to_ascii_lowercase()),
        t => t.to_string(),
    }
}

/// #476: the most document names `inline=true` returns, so a namespace's whole listing (83,546
/// names, ~20 MB, measured upstream) never goes out in one answer.
pub fn document_ceiling() -> usize {
    std::env::var("IRIS_INFO_MAX_DOCUMENTS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(500)
}

/// #476: one `documents` list, taken OUT of `result.content` (it used to go out twice, and the
/// copy left in `result.content` defeated the truncation on every call), with this server's own
/// scratch classes hidden unless asked for, and `inline` capped at [`document_ceiling`].
pub fn shape_documents(
    result_json: &mut serde_json::Value,
    include_scratch: bool,
    inline: bool,
    ceiling: usize,
) {
    let Some(content) = result_json["result"]
        .as_object_mut()
        .and_then(|r| r.remove("content"))
        .and_then(|c| c.as_array().cloned())
    else {
        return;
    };
    let is_scratch = |d: &serde_json::Value| {
        d.as_str()
            .or_else(|| d.get("name").and_then(|n| n.as_str()))
            .is_some_and(|n| n.starts_with("IrisDevTmp."))
    };
    let (docs, scratch): (Vec<_>, Vec<_>) = content
        .into_iter()
        .partition(|d| include_scratch || !is_scratch(d));
    if !scratch.is_empty() {
        result_json["scratch_hidden"] = serde_json::json!(scratch.len());
    }
    let total = docs.len();
    result_json["total_count"] = serde_json::json!(total);
    if inline && total > ceiling {
        result_json["documents"] = serde_json::Value::Array(docs[..ceiling].to_vec());
        result_json["truncated"] = serde_json::json!(true);
        result_json["hint"] = serde_json::json!(format!(
            "{total} documents; inline=true returns at most {ceiling} \
             (IRIS_INFO_MAX_DOCUMENTS). Narrow with doc_type, or omit inline to get a log_id for \
             the full list."
        ));
    } else {
        result_json["documents"] = serde_json::Value::Array(docs);
    }
}

/// #477: what is wrong with an `sa_schema` name, if anything. Atelier's `/saschema/` takes the
/// XData namespace URL of a Studio Assist schema; a cube name was the usual mistake.
pub fn sa_schema_name_problem(name: &str) -> Option<String> {
    let lower = name.trim().to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return None;
    }
    Some(format!(
        "what='sa_schema' takes the XData namespace URL of a Studio Assist schema (http:// or \
         https://), not {}. To list the cubes, run `do ##class(%DeepSee.Utils).%GetCubeList(.c) \
         zwrite c` with iris_execute.",
        if name.is_empty() {
            "an empty name".to_string()
        } else {
            format!("'{name}'")
        }
    ))
}

/// #477: the path segment of an `sa_schema` URL. Each part is percent-encoded and the slashes
/// stay raw; encoding the whole URL (slashes as `%2F`) answered 404 for every input (measured
/// upstream, ecd61f3).
pub fn sa_schema_path(url: &str) -> String {
    url.trim()
        .split('/')
        .map(|seg| urlencoding::encode(seg).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// #477: how long `sa_schema` waits while IRIS answers 202 (it is building the grammar).
const SA_SCHEMA_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub async fn handle_iris_info(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: InfoParams,
    log_store: Arc<Mutex<log_store::LogStore>>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let ns = &namespace;
    let url = match p.what.as_str() {
        "documents" => {
            // Bug 14: use versioned_ns_url so future API versions are used automatically.
            let route = docnames_route(p.doc_type.as_deref().unwrap_or("ALL"));
            iris.versioned_ns_url(ns, &format!("/docnames/{route}"))
        }
        // I-8 (iris-legacy-kit, Caché 2018.1 work): this was `GET /<ns>/modified/0`, which every
        // version answers 405. Atelier's `modified` is a POST that compares database hashes the
        // caller already holds, and this tool has no such input: refused, never an empty list.
        "modified" => {
            return err_json(
                "NOT_IMPLEMENTED",
                "what='modified' is not available: Atelier reports changed documents only \
                 against database hashes the caller supplies, and this tool takes none. Nothing \
                 was read, so this is not a report that nothing changed. List the documents with \
                 what='documents', or read one with iris_doc(mode=\"head\") for its timestamp.",
            )
        }
        "namespace" => iris.versioned_ns_url(ns, ""), // namespace metadata endpoint
        "metadata" => iris.atelier_url("/"),          // root endpoint returns server metadata
        // I-8: Atelier serves these three under %SYS only; under any other namespace every
        // version answers 404 (measured 2026-12-10 on IRIS 2026.1, IRIS 2018.1 and Caché 2018.1).
        // Jobs are the instance's; web applications are those of `ns`.
        "jobs" => iris.versioned_ns_url("%SYS", "/jobs"),
        "csp_apps" => {
            iris.versioned_ns_url("%SYS", &format!("/cspapps/{}", urlencoding::encode(ns)))
        }
        "csp_debug" => iris.versioned_ns_url("%SYS", "/cspdebugid"),
        "sa_schema" => {
            let name = p.name.as_deref().unwrap_or("");
            if let Some(problem) = sa_schema_name_problem(name) {
                return err_json("INVALID_PARAMS", &problem);
            }
            iris.versioned_ns_url(ns, &format!("/saschema/{}", sa_schema_path(name)))
        }
        other => {
            return err_json(
                "INVALID_PARAM",
                &format!("Unknown what='{}'. Use: {}", other, INFO_WHAT.join(", ")),
            )
        }
    };

    // #477: while IRIS builds an sa_schema grammar it answers 202; ask again every 500 ms.
    let started = std::time::Instant::now();
    let resp = loop {
        let resp = match client
            .get(&url)
            .basic_auth(&iris.username, Some(&iris.password))
            .send()
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return crate::tools::envelope::transport_fail("handle_iris_info", &e.to_string())
            }
        };
        if p.what != "sa_schema" || resp.status() != reqwest::StatusCode::ACCEPTED {
            break resp;
        }
        if started.elapsed() >= SA_SCHEMA_WAIT {
            return err_json(
                "SA_SCHEMA_PENDING",
                &format!(
                    "IRIS is still building the schema for '{}' after {} s (HTTP 202 each \
                     time). Nothing was read; ask again in a little while.",
                    p.name.as_deref().unwrap_or(""),
                    SA_SCHEMA_WAIT.as_secs()
                ),
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    };

    if !resp.status().is_success() {
        // #108: a 404 here had two very different causes and one bare answer. A wrong
        // IRIS_WEB_PREFIX and a nonexistent namespace both produced `NOT_FOUND` with no
        // hint — iris_info was the last Atelier-backed tool not reaching the shared
        // classifier, which names the prefix in the first case and lists the accessible
        // namespaces in the second. `Undetermined` means the root probe could not tell,
        // and the status-coded error below still stands.
        if resp.status().as_u16() == 404 {
            if let crate::tools::interop::FourOhFour::Explained(e) =
                crate::tools::interop::classify_404(
                    iris,
                    client,
                    ns,
                    &url,
                    &format!("Nothing was read for what='{}'.", p.what),
                )
                .await
            {
                return e;
            }
        }
        // #101: IRIS answered — it is reachable by definition. This said IRIS_UNREACHABLE for
        // every status, so a wrong password sent the caller to debug networking.
        return crate::tools::envelope::http_status_fail("iris_info", resp.status(), &url);
    }

    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    let mut result_json = serde_json::json!({"success": true, "what": p.what, "namespace": namespace, "result": body["result"]});

    // The lists the e2e checks read by name: the instance's jobs, the namespace's web apps.
    if p.what == "jobs" || p.what == "csp_apps" {
        match result_json["result"]["content"].as_array().cloned() {
            Some(content) => result_json[p.what.as_str()] = serde_json::Value::Array(content),
            None => {
                return err_json(
                    "MALFORMED_RESULT",
                    &format!(
                        "iris_info what='{}': IRIS answered 200 without a list in \
                         result.content, so nothing can be reported (not an empty list).",
                        p.what
                    ),
                )
            }
        }
        if p.what == "jobs" {
            result_json["scope"] = serde_json::json!("instance");
        }
    }

    // Progressive disclosure (027): for what=documents, truncate the document list.
    // The document names are in result["content"] — moved to a top-level "documents" key (#476).
    if p.what == "documents" {
        if result_json["result"]["content"].as_array().is_none() {
            return err_json(
                "MALFORMED_RESULT",
                "iris_info what='documents': IRIS answered 200 without a list in result.content, \
                 so nothing can be reported (not an empty namespace).",
            );
        }
        shape_documents(
            &mut result_json,
            p.include_scratch,
            p.inline,
            document_ceiling(),
        );
        if !p.inline {
            let threshold = log_store::read_inline_threshold("IRIS_INLINE_INFO", 30);
            log_store::apply_truncation(
                &mut result_json,
                "documents",
                threshold,
                false,
                &log_store,
                "iris_info",
            );
        }
    }

    ok_json(result_json)
}

// ── iris_macro ───────────────────────────────────────────────────────────────

/// Each macro action has its OWN Atelier endpoint. There is no `/action/getmacro`: posting
/// there answers 404 for a real macro and a nonsense one alike, which is how four of this
/// tool's five actions were broken without anyone seeing it. Verified 200 on IRIS for Health
/// 2026.1 (API 8).
pub fn macro_endpoint(action: &str) -> &'static str {
    match action {
        "signature" => "/action/getmacrosignature",
        "location" => "/action/getmacrolocation",
        "definition" => "/action/getmacrodefinition",
        _ => "/action/getmacroexpansion",
    }
}

/// The body of a macro request.
///
/// `arguments` is ONE string, the argument list as written in a call: `"(rec,2)"`. Sent as a JSON
/// array, IRIS answers 200 with an empty expansion, and `[]` empties even an argumentless macro's
/// expansion, so every call that sent `args` read as "IRIS resolved nothing". Measured 2026-12-10
/// with `$$$ADDSC(a,b)` and `$$$OK` from %occStatus: the array gave `[]` and the string the
/// expansion on IRIS 2026.1 (API 8), IRIS 2018.1 (API 2) and Caché 2018.1.13 (API 4) alike. With
/// no `args` the key is left out, which expands an argumentless macro on all three.
pub fn macro_request_body(
    docname: &str,
    macro_name: &str,
    includes: &[String],
    args: &[String],
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "docname": docname,
        "macroname": macro_name,
        "includes": includes,
    });
    if !args.is_empty() {
        body["arguments"] = serde_json::Value::String(format!("({})", args.join(",")));
    }
    body
}

/// True when the macro endpoint actually resolved something. Every field it can return is
/// a string or a list, and IRIS answers with the field PRESENT but empty when it resolved
/// nothing — `{"document":"","line":""}` or `{"definition":[]}` — so "has content" is the
/// only reading that separates an answer from a non-answer.
pub fn macro_answer_is_resolved(content: &serde_json::Value) -> bool {
    match content {
        serde_json::Value::Object(m) => m.values().any(macro_answer_is_resolved),
        serde_json::Value::Array(a) => !a.is_empty(),
        serde_json::Value::String(s) => !s.trim().is_empty(),
        serde_json::Value::Null => false,
        _ => true,
    }
}

/// What to say when the endpoint answered but resolved nothing. It must not read as "no such
/// macro": the commonest cause is that the needed Include was not named.
/// Include names are BARE document stems — `Ensemble`, `%occStatus` — never `%occStatus.inc`.
/// Measured on IRIS for Health 2026.1, the suffixed form fails two different ways and neither
/// says so: at the resolver `%occStatus.inc` answers `ERROR #5001: Failure to compile include
/// files`, and through the REST layer it never gets that far, because
/// `%Atelier.v2.Utils.Macros:FormatMacroArgs` screens every include through
/// `ExistsDoc(name_".INC")` and `%occStatus.inc.INC` does not exist — so the include is dropped
/// in silence and the answer comes back empty, which reads exactly like "no such macro".
/// Callers write the suffixed form by reflex, so normalise it rather than punish it.
pub fn normalize_include(raw: &str) -> Option<String> {
    let t = raw.trim();
    let t = match t.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("inc") => stem.trim(),
        _ => t,
    };
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

pub fn build_include_code_query() -> &'static str {
    "SELECT IncludeCode FROM %Dictionary.CompiledClass WHERE Name = ?"
}

/// `%Dictionary.CompiledClass.IncludeCode` is a comma-separated list of bare include names.
/// Measured shapes: `Ensemble`, `EnsAlertErrors`, `Ensemble,%ZEN.Utils`.
pub fn parse_include_code(raw: &str) -> Vec<String> {
    raw.split(',').filter_map(normalize_include).collect()
}

pub fn parse_include_code_row(body: &serde_json::Value) -> Vec<String> {
    body["result"]["content"]
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row["IncludeCode"].as_str())
        .map(parse_include_code)
        .unwrap_or_default()
}

/// The class whose Include list we can look up, from the document the macro is resolved as seen
/// from. `None` for a routine (`.mac`/`.int`/`.inc`), which carries its includes as `#include`
/// lines in its text rather than in the class dictionary.
pub fn docname_class_stem(docname: &str) -> Option<&str> {
    let d = docname.trim();
    match d.rsplit_once('.') {
        Some((stem, ext)) if ext.eq_ignore_ascii_case("cls") && !stem.trim().is_empty() => {
            Some(stem.trim())
        }
        _ => None,
    }
}

/// Includes derived from the document, then those the caller named — normalised, de-duplicated
/// case-insensitively, document order first. The caller can only ever ADD scope this way, which
/// is the safe direction: a surplus include costs nothing, a missing one costs a wrong answer.
pub fn merge_includes(derived: &[String], caller: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in derived.iter().chain(caller.iter()) {
        if let Some(name) = normalize_include(raw) {
            if !out.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
                out.push(name);
            }
        }
    }
    out
}

pub fn unresolved_macro_note(macro_name: &str, docname: &str, includes: &[String]) -> String {
    let named = if includes.is_empty() {
        "no includes in force".to_string()
    } else {
        format!("includes {}", includes.join(", "))
    };
    format!(
        "IRIS resolved nothing for '{macro_name}' as seen from '{docname}' with {named}. This \
         does NOT mean the macro does not exist. Macro visibility is decided by the include list \
         alone, and this API does not read the document's own Include list — so a real macro \
         whose include is not in force answers byte-for-byte like a macro that does not exist. \
         iris_macro derives the includes from 'docname' when it names a compiled class; if that \
         class is not compiled, or 'docname' names a routine, nothing is derived and the \
         includes must be named here. Use BARE names — includes=[\"Ensemble\"], not \
         [\"Ensemble.inc\"]. Ensemble macros such as GeneralError need [\"Ensemble\"]; \
         %occStatus macros such as OK and ERROR resolve with no includes at all."
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MacroParams {
    /// Action: list, signature, location, definition, expand
    #[schemars(extend("enum" = ["list", "signature", "location", "definition", "expand"]))]
    pub action: String,
    pub name: Option<String>,
    /// The document the macro is resolved AS SEEN FROM, e.g. My.Pkg.BO.Sender.cls. Pass the
    /// class you are writing: when it names a compiled class, its Include list is looked up and
    /// used automatically, which is what puts a macro in scope. The document need not exist —
    /// naming one that does not simply derives nothing.
    #[serde(default)]
    pub docname: Option<String>,
    /// EXTRA include files in force, beyond those derived from 'docname'. Bare names, no .inc
    /// suffix: ["Ensemble"], not ["Ensemble.inc"]. Only needed when 'docname' is a routine, is
    /// not compiled, or the macro lives outside that document's own Include list.
    #[serde(default)]
    pub includes: Vec<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// IRIS namespace. OMIT this field to use the connection's configured namespace
    /// (IRIS_NAMESPACE) — only pass a value to deliberately target a different namespace.
    #[serde(default)]
    pub namespace: Option<String>,
}

pub async fn handle_iris_macro(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: MacroParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    match p.action.as_str() {
        "list" => {
            // Bug 14: use versioned_ns_url instead of hardcoded /v1/.
            // `INC` is not an Atelier document CATEGORY — the categories are CLS / RTN / CSP /
            // OTH, and .inc files live under RTN. `/docnames/INC` answers HTTP 400 Bad Request
            // on every instance (verified live on IRIS 2026.1 Build 235U), so this listing has
            // never once worked. Nobody noticed because the non-2xx arm below swallowed it into
            // `success:true, macros:[], "No include files found in this namespace"` — the very
            // #102 P0 lie. Unmasking the status is what made the broken URL visible.
            let url = iris.versioned_ns_url(&namespace, "/docnames/RTN");
            let resp = match client
                .get(&url)
                .basic_auth(&iris.username, Some(&iris.password))
                .send()
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    return crate::tools::envelope::transport_fail(
                        "handle_iris_macro",
                        &e.to_string(),
                    )
                }
            };
            // #102 P0: EVERY non-2xx used to become `success:true, macros:[], "No include
            // files found in this namespace"` — a confident negative FACT produced by a call
            // that never succeeded. Verified live with a wrong password against a namespace
            // that exists and is reachable: HTTP 401, and the tool said there were no include
            // files. A 2xx with an empty content array still answers macros:[]; that is the
            // legitimate negative and it is unchanged.
            if !resp.status().is_success() {
                let status = resp.status();
                if status.as_u16() == 404 {
                    if let Some(missing) = crate::tools::interop::namespace_missing_error(
                        iris,
                        client,
                        &namespace,
                        &url,
                        "No macros were listed.",
                    )
                    .await
                    {
                        return missing;
                    }
                }
                return crate::tools::envelope::http_status_fail("iris_macro", status, &url);
            }
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            // RTN carries .mac / .int / .inc / .bas together, and each element is an object
            // (`{"cat":"RTN","name":"%apiCBIND.inc",...}`), not a bare string — the old
            // `as_str()` would have dropped every name even if the URL had been right.
            let inc_files: Vec<String> = body["result"]["content"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .filter_map(|v| v["name"].as_str().or_else(|| v.as_str()))
                .filter(|n| n.to_ascii_lowercase().ends_with(".inc"))
                .map(|n| n.to_string())
                .collect();
            ok_json(serde_json::json!({
                "success": true,
                "macros": inc_files,
                "note": "Lists .inc include files — macro definitions are found within these files"
            }))
        }
        action @ ("signature" | "location" | "definition" | "expand") => {
            // These four posted to `/action/getmacro`, which is not an Atelier endpoint. Every
            // call returned HTTP 404 — for a real macro and for a nonsense one alike, which is
            // the signature of a missing endpoint rather than a missing macro. Four of this
            // tool's five advertised actions had therefore never worked, and nothing noticed
            // because the tool sits outside the interop profile. Measured against IRIS for
            // Health 2026.1 (API 8): each action has its OWN endpoint, and all four answer 200.
            let endpoint = macro_endpoint(action);
            let name = p.name.as_deref().unwrap_or("").trim();
            // `$$$Foo` is how the macro is written at the call site; the API wants the bare name.
            let macro_name = name.trim_start_matches('$');
            if macro_name.is_empty() {
                return err_json(
                    "MISSING_PARAMS",
                    "'name' is required for this action — the macro to resolve, with or without \
                     its $$$ prefix. Nothing was run.",
                );
            }
            // `docname` does NOT decide resolution. Measured against the worker the REST layer
            // calls, `$$GetMacroLocation^%qccServer`: with includes=["Ensemble"], `GeneralError`
            // resolves to %occErrors.inc(1415) from a real class, from a made-up class, from a
            // .mac name and from no docname at all — identically. IRIS says so itself, in
            // `%Atelier.v2.Utils.Macros:ParseMacroRequest`: "The macro api does not require the
            // document to exist". The include list is the only lever, and `FormatMacroArgs`
            // builds it purely from what the CALLER posts — the document's own Include list is
            // never read. So derive it here: that is the difference between an agent naming the
            // class it is editing and an agent guessing an include name.
            let docname = p.docname.as_deref().unwrap_or("%occStatus.inc");
            let derived: Vec<String> = match docname_class_stem(docname) {
                Some(class) => match iris
                    .query(
                        build_include_code_query(),
                        vec![serde_json::Value::String(class.to_string())],
                        &namespace,
                        client,
                    )
                    .await
                {
                    Ok(body) => parse_include_code_row(&body),
                    Err(e) => {
                        tracing::debug!("IncludeCode lookup failed for {class}: {e}");
                        Vec::new()
                    }
                },
                None => Vec::new(),
            };
            let includes = merge_includes(&derived, &p.includes);
            let url = iris.versioned_ns_url(&namespace, endpoint);
            let resp = match client
                .post(&url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&macro_request_body(docname, macro_name, &includes, &p.args))
                .send()
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    return crate::tools::envelope::transport_fail(
                        "handle_iris_macro",
                        &e.to_string(),
                    )
                }
            };
            if !resp.status().is_success() {
                return crate::tools::envelope::http_status_fail("iris_macro", resp.status(), &url);
            }
            let body: serde_json::Value = resp.json().await.unwrap_or_default();
            let content = &body["result"]["content"];
            let resolved = macro_answer_is_resolved(content);
            // An empty answer is NOT "this macro does not exist". Measured: `GeneralError`
            // resolves only with includes=["Ensemble"] (to %occErrors.inc line 1415) and comes
            // back empty with %occStatus.inc, EnsUtil, EnsConstants or none — and empty again
            // when asked from a real Business Operation with no includes, because the API does
            // not read the document's own Include list. Reporting a bare empty success is how a
            // caller concludes the macro is absent when the includes were simply not named.
            ok_json(serde_json::json!({
                "success": true,
                "resolved": resolved,
                "name": name,
                "macro_name": macro_name,
                "action": action,
                "docname": docname,
                "includes": includes,
                "includes_from_document": derived,
                "namespace": namespace,
                "result": content,
                "note": if resolved { serde_json::Value::Null } else {
                    serde_json::Value::String(unresolved_macro_note(macro_name, docname, &includes))
                },
            }))
        }
        other => err_json(
            "INVALID_PARAM",
            &format!(
                "Unknown action='{}'. Use: list, signature, location, definition, expand",
                other
            ),
        ),
    }
}

// ── iris_debug ───────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DebugParams {
    /// Action: map_int, error_logs, capture, source_map
    // #112: the valid set was in the description prose only, so the schema said "any
    // string". Caught by `every_tool_advertises_the_parameters_it_reads` — iris_debug was
    // the tool held up as the example of a well-described dispatcher, and it had the same
    // gap one level down.
    #[schemars(extend("enum" = ["map_int", "error_logs", "capture", "source_map"]))]
    pub action: String,
    /// Error string for map_int e.g. "<UNDEFINED>x+3^MyApp.Foo.1"
    pub error_string: Option<String>,
    // #534. The issue number stays in this `//` comment: a `///` line is the advertised schema
    // description, and `mcp_handshake` refuses maintainer bookkeeping on the wire.
    /// map_int ONLY, optional: the .INT listing the frame's routine compiled to, as text.
    /// Supply it and map_int counts LABEL+offset against THAT text, or refuses with a named
    /// reason rather than guessing. Omit it for a routine frame and map_int reads the .int and
    /// the .mac itself and returns the exact INT line plus the .MAC line it was generated
    /// from. Supply it to map a frame against a listing this server cannot reach, or to map
    /// one against a specific generation of the routine.
    #[serde(default)]
    pub int_source: Option<String>,
    /// Class name for source_map
    pub class_name: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    /// IRIS namespace. OMIT this field to use the connection's configured namespace
    /// (IRIS_NAMESPACE) — only pass a value to deliberately target a different namespace.
    #[serde(default)]
    pub namespace: Option<String>,
}

/// One frame of an ObjectScript runtime error, decomposed.
///
/// `<ILLEGAL VALUE>SlotKey+1^Radio.BO.RisWorklistOut.1` is
/// signal `<ILLEGAL VALUE>`, label `SlotKey`, offset `1`, INT routine
/// `Radio.BO.RisWorklistOut.1`, whose class is `Radio.BO.RisWorklistOut`.
///
/// #534: `class` is only meaningful when `kind` is
/// [`FrameKind::Class`](crate::tools::int_frame::FrameKind::Class). For a routine frame it
/// holds the routine's own name, which is NOT a class and must never be looked up as one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntFrame {
    pub signal: String,
    pub label: String,
    pub offset: i64,
    pub routine: String,
    pub class: String,
    /// Whether `routine` is a class's generated INT routine or a routine's own.
    pub kind: crate::tools::int_frame::FrameKind,
}

/// #142: the old parse was `$piece($piece(err,"^",2),".",1)` — the FIRST
/// dot-piece — so `Radio.BO.RisWorklistOut.1` resolved to the routine `Radio`.
/// The trailing `.1` is the INT-routine suffix and only IT should come off; a
/// class name has dots all through it.
pub fn parse_int_frame(err: &str) -> Option<IntFrame> {
    use crate::tools::int_frame::{class_of_int_routine, classify_routine, FrameKind};
    let err = err.trim();
    let (left, routine) = err.split_once('^')?;
    // #534: `routine.trim()` was not enough. IRIS appends the offending reference to the
    // frame, so `<UNDEFINED>F2+1^OMCUSTL *X` carried `OMCUSTL *X` into the lookup — a name
    // nothing could ever match, measured on a live 2026.2 stack.
    let routine = crate::tools::int_frame::routine_reference(routine);
    if routine.is_empty() {
        return None;
    }
    // #534: the trailing numeric INT suffix, and whether there is one at all, are decided in
    // ONE place — so the class NAME and the class/routine KIND cannot disagree.
    let kind = classify_routine(routine);
    let class = class_of_int_routine(routine).unwrap_or(routine);
    // The signal is the leading <...>, when present.
    let (signal, rest) = match (left.find('<'), left.find('>')) {
        (Some(a), Some(b)) if b > a => (left[a..=b].to_string(), left[b + 1..].trim()),
        _ => (String::new(), left.trim()),
    };
    let (label, offset) = match rest.rsplit_once('+') {
        Some((l, o)) => (l.trim().to_string(), o.trim().parse::<i64>().ok()?),
        None => (rest.to_string(), 0),
    };
    if label.is_empty() {
        return None;
    }
    // #534: `z` is the CLASS compiler's generated method-label prefix, so stripping it is a
    // CLASS rule. In a routine `zINIT` is a label its author typed and `INIT` need not exist
    // at all, which turned the label lookup into a second failure the caller could not see.
    let label = match kind {
        FrameKind::Class => label.strip_prefix('z').unwrap_or(&label).to_string(),
        FrameKind::Routine => label,
    };
    Some(IntFrame {
        signal,
        label,
        offset,
        routine: routine.to_string(),
        class: class.to_string(),
        kind,
    })
}

/// Whether a `%Studio.Debugger` method is present on this instance. #142:
/// `MapToINT` is GONE on IRIS 2026.1 (Build 235U) while `SourceLine` remains,
/// and calling the absent one produced `<METHOD DOES NOT EXIST>` inside a data
/// field of a `success: true` payload.
async fn studio_debugger_has(
    iris: &crate::iris::IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    method: &str,
) -> Option<bool> {
    let sql = "SELECT COUNT(*) AS N FROM %Dictionary.CompiledMethod \
               WHERE parent = '%Studio.Debugger' AND Name = ?";
    match iris
        .query(sql, vec![serde_json::json!(method)], namespace, client)
        .await
    {
        // #524: a missing row or a failed query is "could not tell", never "absent".
        Ok(resp) => resp["result"]["content"][0]["N"]
            .as_i64()
            .or_else(|| {
                resp["result"]["content"][0]["N"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
            })
            .map(|n| n > 0),
        Err(_) => None,
    }
}

/// Whether the routine a frame names has a generated `.INT` in the namespace.
#[derive(Debug)]
enum RoutineSource {
    /// Measured present: `RTN.int` is in the namespace.
    Present,
    /// Measured absent: the namespace was CONFIRMED reachable, and there is no `RTN.int` in it.
    Absent,
    /// Nothing was established. Carries the reason, for the refusal to print.
    Undetermined(String),
    /// `classify_404` produced a strictly BETTER error than this probe could word — the
    /// namespace does not exist, or Atelier is not published at this URL at all. Returned
    /// verbatim, as `handle_head` does, because restating it as a routine problem would name
    /// the wrong cause.
    Explained(Result<rmcp::model::CallToolResult, rmcp::ErrorData>),
}

/// Probe `RTN.int` with a HEAD.
///
/// Unlike `probe_mac_sibling`, which only routes a PUT, this answer is REPORTED to the caller as
/// `ROUTINE_NOT_FOUND` — a fact claim about the world — so it carries `handle_head`'s stricter
/// discipline. A bare 404 is not absence: #102 measured a document that provably exists reported
/// absent both for a namespace that does not exist and for a wrong password, and a wrong
/// `IRIS_WEB_PREFIX` 404s everything. Only `classify_404`'s `TargetMissing` arm, where the
/// namespace was actually confirmed, may become `Absent`.
async fn probe_int_routine(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    routine: &str,
) -> RoutineSource {
    let doc = format!("{routine}.int");
    let url = iris.versioned_ns_url(namespace, &format!("/doc/{}", urlencoding::encode(&doc)));
    let resp = match client
        .head(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
    {
        Ok(v) => v,
        Err(e) => {
            return RoutineSource::Undetermined(format!(
                "the probe for '{doc}' did not reach IRIS: {e}"
            ))
        }
    };
    let status = resp.status();
    if status.is_success() {
        return RoutineSource::Present;
    }
    if status.as_u16() != 404 {
        return RoutineSource::Undetermined(format!(
            "the probe for '{doc}' answered HTTP {status}, which says nothing about whether the \
             routine is there"
        ));
    }
    use crate::tools::interop::FourOhFour;
    match crate::tools::interop::classify_404(iris, client, namespace, &url, "Nothing was read.")
        .await
    {
        FourOhFour::TargetMissing => RoutineSource::Absent,
        FourOhFour::Explained(e) => RoutineSource::Explained(e),
        FourOhFour::Undetermined => RoutineSource::Undetermined(format!(
            "'{doc}' answered 404 and it could not be established whether namespace \
             '{namespace}' is reachable, so this is not reported as a missing routine"
        )),
    }
}

/// Read a document's text, or say why not. An absent content array is never "empty".
async fn fetch_document_text(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    doc: &str,
) -> Result<String, String> {
    let url = iris.versioned_ns_url(namespace, &format!("/doc/{}", urlencoding::encode(doc)));
    let resp = client
        .get(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
        .map_err(|e| format!("the read of '{doc}' did not reach IRIS: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "the read of '{doc}' answered HTTP {}",
            resp.status()
        ));
    }
    let body: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("the read of '{doc}' was not JSON: {e}"))?;
    match body["result"]["content"].as_array() {
        Some(lines) => Ok(lines
            .iter()
            .map(|l| l.as_str().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")),
        None => Err(format!(
            "'{doc}' came back with no content array, so its text was never read"
        )),
    }
}

pub async fn handle_iris_debug(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: DebugParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));

    match p.action.as_str() {
        "map_int" => {
            // #142: this used to hand `%Studio.Debugger.SourceLine` a routine name it
            // had mis-parsed and report whatever came back as `source_location`. On
            // IRIS 2026.1 SourceLine returns "1" for EVERY input — the correct routine
            // name, the mis-parsed one, and a routine that has never existed — so the
            // answer was indistinguishable from a real mapping and a caller could not
            // tell it had learned nothing. It now decomposes the frame itself, checks
            // the class is real, and never invents a line.
            let err = p.error_string.as_deref().unwrap_or("");
            let Some(frame) = parse_int_frame(err) else {
                return crate::tools::envelope::fail_with(
                    "INVALID_PARAM",
                    &format!(
                        "'{err}' is not an ObjectScript error frame. Expected <SIGNAL>label+offset^Routine, e.g. <UNDEFINED>zMyMethod+3^My.Pkg.Class.1"
                    ),
                    serde_json::json!({"error_string": err}),
                );
            };
            // #534: a routine frame is answered WITHOUT asking %Dictionary.CompiledClass
            // anything. `OMORDL` is not a class, so "'OMORDL' is not a compiled class" was a
            // true sentence about the wrong question standing in for the answer. What comes
            // back instead is the decomposition plus, when the caller supplied the .INT text,
            // the exact INT line — see `int_frame`.
            if frame.kind == crate::tools::int_frame::FrameKind::Routine {
                // #534: when the CALLER brings the listing, map against it and probe nothing.
                // That is the offline path and it is deliberate — it maps a frame against a
                // listing from an instance this server cannot reach, or against a specific
                // generation of the routine. Probing existence there could only fail for
                // reasons that have nothing to do with the text in hand.
                if let Some(src) = p.int_source.as_deref() {
                    // The `.mac` is still worth trying: it costs one document read and, where it
                    // is reachable, turns the INT line into the source line. `.ok()` because its
                    // absence is not an error — see the best-effort note below.
                    let mac_text = fetch_document_text(
                        iris,
                        client,
                        &namespace,
                        &format!("{}.mac", frame.routine),
                    )
                    .await
                    .ok();
                    return crate::tools::int_frame::map_int_answer(
                        err,
                        &frame,
                        Some(src),
                        mac_text.as_deref(),
                    );
                }
                // Nothing was supplied, so this server reads it — and before anything is
                // counted, establishes that the routine EXISTS. The original path asked
                // %Dictionary.CompiledClass and answered ROUTINE_NOT_FOUND for a routine that
                // was there; not asking at all was honest about the class but still never said
                // when the routine was genuinely absent.
                match probe_int_routine(iris, client, &namespace, &frame.routine).await {
                    RoutineSource::Explained(e) => return e,
                    RoutineSource::Absent => {
                        return crate::tools::envelope::fail_with(
                            "ROUTINE_NOT_FOUND",
                            &format!(
                                "there is no compiled routine '{rtn}' in namespace '{ns}' — the \
                                 namespace answered and has no '{rtn}.int' — so the frame cannot \
                                 be resolved. This is about a ROUTINE; no class of that name was \
                                 looked for.",
                                rtn = frame.routine,
                                ns = namespace
                            ),
                            serde_json::json!({
                                "error_string": err,
                                "routine": frame.routine,
                                "namespace": namespace,
                                "frame_kind": frame.kind.as_str(),
                                "hint": format!(
                                    "List what is there with iris_doc(mode='list', \
                                     namespace='{ns}') and check the spelling, or pass the \
                                     namespace the routine actually lives in — a frame carries \
                                     no namespace, so the one used here is the tool's default.",
                                    ns = namespace
                                ),
                            }),
                        );
                    }
                    RoutineSource::Undetermined(why) => {
                        return crate::tools::envelope::fail_with(
                            "ROUTINE_PRESENCE_UNDETERMINED",
                            &format!(
                                "{why}. Whether '{rtn}' is in namespace '{ns}' was not \
                                 established, so this is NOT a report that it is missing.",
                                rtn = frame.routine,
                                ns = namespace
                            ),
                            serde_json::json!({
                                "error_string": err,
                                "routine": frame.routine,
                                "namespace": namespace,
                                "hint": "Fix the connection or the namespace and retry. To map \
                                         the frame without this server reading anything, pass \
                                         the listing yourself as int_source.",
                            }),
                        );
                    }
                    RoutineSource::Present => {}
                }
                // Read the listing, which is what #534 asks for: the caller should not have to
                // fetch it to get an answer.
                let fetched_int = {
                    match fetch_document_text(
                        iris,
                        client,
                        &namespace,
                        &format!("{}.int", frame.routine),
                    )
                    .await
                    {
                        Ok(t) => t,
                        Err(why) => {
                            return crate::tools::envelope::fail_with(
                                "INT_SOURCE_UNREADABLE",
                                &format!(
                                    "{why}. The routine is there — the HEAD probe confirmed \
                                         it — so this is a failed READ, not a missing routine, \
                                         and no line was counted."
                                ),
                                serde_json::json!({
                                    "error_string": err,
                                    "routine": frame.routine,
                                    "namespace": namespace,
                                    "hint": format!(
                                        "Retry, or read it yourself with \
                                         iris_doc(mode='get', name='{}.int') and pass the \
                                         text as int_source.",
                                        frame.routine
                                    ),
                                }),
                            );
                        }
                    }
                };
                let int_text = Some(fetched_int.as_str());
                // The `.mac` is best effort on purpose: a routine with no `.mac` is the INT-only
                // legacy case the routines profile exists to serve (#537), not an error. Its
                // absence costs the caller the source line and nothing else.
                let mac_text = fetch_document_text(
                    iris,
                    client,
                    &namespace,
                    &format!("{}.mac", frame.routine),
                )
                .await
                .ok();
                return crate::tools::int_frame::map_int_answer(
                    err,
                    &frame,
                    int_text,
                    mac_text.as_deref(),
                );
            }
            let exists = match iris
                .query(
                    "SELECT COUNT(*) AS N FROM %Dictionary.CompiledClass WHERE Name = ?",
                    vec![serde_json::json!(frame.class)],
                    &namespace,
                    client,
                )
                .await
            {
                // #524: a reply without the count is not a count of zero.
                Ok(resp) => match resp["result"]["content"][0]["N"].as_i64().or_else(|| {
                    resp["result"]["content"][0]["N"]
                        .as_str()
                        .and_then(|s| s.parse().ok())
                }) {
                    Some(n) => n > 0,
                    None => {
                        return crate::tools::envelope::fail(
                            "MALFORMED_RESULT",
                            &format!(
                                "iris_debug: whether class {} exists could not be read (the \
                                 count came back without a row), so the frame was not mapped.",
                                frame.class
                            ),
                        )
                    }
                },
                Err(e) => {
                    return crate::tools::envelope::transport_fail("iris_debug", &e.to_string())
                }
            };
            if !exists {
                return crate::tools::envelope::fail_with(
                    "ROUTINE_NOT_FOUND",
                    &format!(
                        "'{}' is not a compiled class in namespace '{}', so the frame cannot be resolved. Previously this answered as if it had mapped.",
                        frame.class, namespace
                    ),
                    serde_json::json!({
                        "error_string": err,
                        "class": frame.class,
                        "namespace": namespace,
                    }),
                );
            }
            // #534: the class exists and the caller brought its .INT, so the same arithmetic
            // the routine path uses applies here — a class's INT routine is `Pkg.Class.N` and
            // its labels are counted the same way. Without the text, the note below stands.
            if let Some(src) = p.int_source.as_deref() {
                // No `mac_source`: a class's source is its `.cls`, and mapping an INT line
                // into a class body is a different problem from counting `.mac` lines (#142).
                return crate::tools::int_frame::map_int_answer(err, &frame, Some(src), None);
            }
            ok_json(serde_json::json!({
                "success": true,
                "error_string": err,
                "signal": frame.signal,
                "class": frame.class,
                "routine": frame.routine,
                "method": frame.label,
                "offset": frame.offset,
                "mapped_to_source_line": false,
                "note": format!(
                    "The frame is decomposed and '{}' exists, but this IRIS cannot map an INT offset to a source line: %Studio.Debugger.SourceLine returns the same value for every input, including routines that do not exist. Read the method with iris_doc(mode=get, name='{}.cls') and count {} line(s) into {}. For an error raised by code YOU ran, iris_execute already reports source_line and source_line_number directly.",
                    frame.class, frame.class, frame.offset, frame.label
                ),
            }))
        }
        "error_logs" => {
            // #533: this arm used to return `{"success": true, "logs": [], "note": "…Set
            // IRIS_CONTAINER…"}` WITHOUT MAKING A REQUEST. A caller reads `success: true,
            // logs: []` as "this namespace logged no errors"; measured on a live 2026.2 stack,
            // `^ERRORS` held two entries at that moment. Both halves of the note were false
            // besides: the log is a GLOBAL, so plain HTTP reaches it — no container needed —
            // and the reporting instance already had `container` set, so the remedy it named
            // was already in force.
            //
            // It now walks ^ERRORS and reports one of three outcomes. The refusal carries no
            // `logs` key at all: a present `[]` beside `success: false` is how a caller turns a
            // failure straight back into the negative fact this is fixing.
            let code = crate::tools::error_log::build_error_log_code(p.limit);
            let read = match iris
                .execute_via_generator_read_only(&code, &namespace, client)
                .await
            {
                Ok(output) => crate::tools::error_log::parse_error_log_output(&output),
                // A transport or generator failure is a failed READ, not an empty log — the same
                // discrimination, one layer out.
                Err(e) => crate::tools::error_log::ErrorLogRead::Unreadable(format!(
                    "the ^ERRORS walk could not be run: {e}"
                )),
            };
            match crate::tools::error_log::read_json(&read, &namespace) {
                Some(v) => ok_json(v),
                None => {
                    let why = crate::tools::error_log::unreadable_reason(&read)
                        .unwrap_or("the error log could not be read");
                    crate::tools::envelope::fail_with(
                        // The literal, not the const: see `error_log::ERROR_LOG_UNAVAILABLE`.
                        "ERROR_LOG_UNAVAILABLE",
                        why,
                        serde_json::json!({
                            "global": "^ERRORS",
                            "namespace": namespace,
                            "hint": "Nothing was read, so nothing is known about what this namespace logged. Read ^ERRORS directly with iris_global(action=walk, name='ERRORS') or iris_execute to see the raw layout, and check the connecting user holds READ on the database holding it.",
                        }),
                    )
                }
            }
        }
        "capture" => {
            let code = "set err=$ZERROR write \"error:\"_err,! set loc=$ZPOSITION write \"position:\"_loc,!";
            match iris
                .execute_via_generator_read_only(code, &namespace, client)
                .await
            {
                Ok(output) => {
                    ok_json(serde_json::json!({"success": true, "capture": output.trim()}))
                }
                Err(e) => err_json("EXECUTION_FAILED", &e.to_string()),
            }
        }
        "source_map" => {
            let cls = p.class_name.as_deref().unwrap_or("");
            // #142: %Studio.Debugger.MapToINT does not exist on IRIS 2026.1 (Build
            // 235U). Calling it put "<METHOD DOES NOT EXIST> ... MapToINT" inside the
            // `mapping` field of a success:true payload — the same shape as #123.
            // Probe first and fail closed.
            let has_map = studio_debugger_has(iris, client, &namespace, "MapToINT").await;
            if has_map.is_none() {
                return crate::tools::envelope::fail_with(
                    "IRIS_EXECUTE_ERROR",
                    "Whether %Studio.Debugger.MapToINT exists could not be read (the dictionary \
                     query failed or returned no row), so no map was built. This is not a \
                     statement about the IRIS version.",
                    serde_json::json!({"class": cls, "namespace": namespace}),
                );
            }
            if has_map == Some(false) {
                return crate::tools::envelope::fail_with(
                    "UNSUPPORTED_IRIS_VERSION",
                    "%Studio.Debugger.MapToINT is not present on this IRIS, so a .INT-to-.CLS map cannot be built.",
                    serde_json::json!({
                        "class": cls,
                        "namespace": namespace,
                        "missing_method": "%Studio.Debugger.MapToINT",
                        "hint": "Use iris_debug(action=map_int) to decompose a single error frame, or iris_doc(mode=get) to read the class source. An error raised by code run through iris_execute already carries source_line and source_line_number.",
                    }),
                );
            }
            let code = format!(
                "set map=\"\" set line=1 do {{set int=##class(%Studio.Debugger).MapToINT({cls},line,.intline) if int=\"\" quit set map=map_line_\"->\"_intline_\",\" set line=line+1 }} while 1 write map",
                cls = crate::objectscript::os_str_expr(cls)
            );
            match iris
                .execute_via_generator_read_only(&code, &namespace, client)
                .await
            {
                Ok(output) => {
                    let out = output.trim();
                    // A wrapper abort is not a mapping, whatever field it lands in.
                    if let Some(abort) = crate::tools::runtime_abort_line(out) {
                        return crate::tools::envelope::fail_with(
                            "EXECUTION_FAILED",
                            abort,
                            serde_json::json!({"class": cls, "namespace": namespace}),
                        );
                    }
                    ok_json(serde_json::json!({"success": true, "class": cls, "mapping": out}))
                }
                Err(e) => err_json("EXECUTION_FAILED", &e.to_string()),
            }
        }
        other => err_json(
            "INVALID_PARAM",
            &format!(
                "Unknown action='{}'. Use: map_int, error_logs, capture, source_map",
                other
            ),
        ),
    }
}

// ── iris_generate ─────────────────────────────────────────────────────────────
//
// Context-provider design: returns everything the calling AI agent needs to
// write the class itself. No API key, no server-side LLM call, works with
// Copilot, Claude Code, or any MCP client.

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GenerateParams {
    /// What to generate — natural language description, e.g. "a Patient class with Name and DOB properties"
    pub description: String,
    /// Type: "class" (default) or "test"
    #[serde(default = "default_type")]
    pub gen_type: String,
    /// Existing class name to generate tests for (gen_type=test only)
    pub class_name: Option<String>,
    /// IRIS namespace. OMIT this field to use the connection's configured namespace
    /// (IRIS_NAMESPACE) — only pass a value to deliberately target a different namespace.
    #[serde(default)]
    pub namespace: Option<String>,
}

fn default_type() -> String {
    "class".to_string()
}

/// The outcome of reading an Atelier `/action/query` response inside this module.
///
/// #106: `iris_generate` parsed its context queries with `.unwrap_or_default()` and never
/// looked at the status. A 401 therefore became `existing_classes: []`, and the tool went
/// on to instruct the model *"Use package prefix 'MyApp' to match existing classes in this
/// namespace"* — advice derived entirely from a request IRIS had rejected. That is worse
/// than a wrong error code: it launders an auth failure into a confident instruction to a
/// model. An empty namespace and a refused request are different facts and must not share
/// a response shape.
enum QueryRead {
    Body(serde_json::Value),
    /// Already-rendered refusal envelope — the caller returns it unchanged.
    Failed(Result<rmcp::model::CallToolResult, rmcp::ErrorData>),
}

/// Read a `/action/query` response through the SAME interpreter `query_once` uses (#105),
/// so a refusal cannot be mistaken for an empty answer here either.
async fn read_query_context(tool: &str, resp: reqwest::Response, url: &str) -> QueryRead {
    use crate::iris::connection::{interpret_query_response, QueryOutcome};
    let status = resp.status();
    let text = match resp.text().await {
        Ok(t) => t,
        Err(e) => {
            return QueryRead::Failed(crate::tools::envelope::transport_fail(tool, &e.to_string()))
        }
    };
    match interpret_query_response(status, &text) {
        QueryOutcome::Rows(body) => QueryRead::Body(body),
        QueryOutcome::IrisError(msg) => QueryRead::Failed(crate::tools::envelope::fail_with(
            "SQL_ERROR",
            &msg,
            serde_json::json!({
                "attempted_url": url,
                "hint": "IRIS rejected the introspection query this tool runs to gather \
                         context. No context was gathered; nothing was generated.",
            }),
        )),
        QueryOutcome::HttpError { status, .. } => {
            QueryRead::Failed(crate::tools::envelope::http_status_fail(tool, status, url))
        }
        QueryOutcome::NonJson { snippet, .. } => {
            QueryRead::Failed(crate::tools::envelope::fail_with(
                "IRIS_REQUEST_FAILED",
                &format!("non-JSON response from {url}: {snippet}"),
                serde_json::json!({
                    "attempted_url": url,
                    "http_status": status.as_u16(),
                    "hint": "IRIS answered, but not with JSON — typically a proxy error page or \
                             an HTML login redirect in front of the Atelier API. No context was \
                             gathered; this is not an empty namespace.",
                }),
            ))
        }
    }
}

pub async fn handle_iris_generate(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: GenerateParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let ns = &namespace;
    let query_url = iris.versioned_ns_url(ns, "/action/query");

    match p.gen_type.as_str() {
        "test" => {
            let cls = p.class_name.as_deref().unwrap_or("");

            // Fetch the class's methods and properties as generation context
            let sql = format!(
                "SELECT Name, FormalSpec, ReturnType, Description \
                 FROM %Dictionary.CompiledMethod WHERE parent = '{}' ORDER BY Name",
                cls.replace('\'', "''")
            );
            let resp = match client
                .post(&query_url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&serde_json::json!({"query": sql}))
                .send()
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    return crate::tools::envelope::transport_fail(
                        "handle_iris_generate",
                        &e.to_string(),
                    )
                }
            };
            let body = match read_query_context("iris_generate", resp, &query_url).await {
                QueryRead::Body(b) => b,
                QueryRead::Failed(e) => return e,
            };
            let methods = body["result"]["content"].clone();

            let prompt = format!(
                "Write an InterSystems IRIS %UnitTest.TestCase subclass to test '{}'. \
                 Requirements: {}. \
                 The class has these methods: {}. \
                 Rules: extend %UnitTest.TestCase, prefix test methods with 'Test', \
                 use $$$AssertEquals/$$$AssertTrue macros, include ##class({}).%New() in setup. \
                 Write only valid ObjectScript — no explanations, no markdown fences.",
                cls,
                p.description,
                serde_json::to_string(&methods).unwrap_or_default(),
                cls
            );

            ok_json(serde_json::json!({
                "success": true,
                "gen_type": "test",
                "target_class": cls,
                "namespace": ns,
                "prompt": prompt,
                "context": {
                    "methods": methods,
                    "suggested_class_name": format!("{}.Test", cls),
                },
                "instructions": "Use the prompt above to write the class, then call iris_doc(mode=put) to save it and iris_compile to compile it."
            }))
        }

        _ => {
            // Fetch existing classes in the namespace as naming/style context
            let sql = "SELECT TOP 10 Name FROM %Dictionary.ClassDefinition \
                       WHERE Name NOT LIKE '%\\%%' ESCAPE '\\' ORDER BY Name";
            let resp = match client
                .post(&query_url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&serde_json::json!({"query": sql}))
                .send()
                .await
            {
                Ok(v) => v,
                Err(e) => {
                    return crate::tools::envelope::transport_fail(
                        "handle_iris_generate",
                        &e.to_string(),
                    )
                }
            };
            let body = match read_query_context("iris_generate", resp, &query_url).await {
                QueryRead::Body(b) => b,
                QueryRead::Failed(e) => return e,
            };
            let existing: Vec<String> = body["result"]["content"]
                .as_array()
                .unwrap_or(&vec![])
                .iter()
                .filter_map(|r| r["Name"].as_str().map(|s| s.to_string()))
                .collect();

            // Detect likely package prefix from existing classes
            let package = existing
                .first()
                .and_then(|n| n.split('.').next())
                .unwrap_or("MyApp")
                .to_string();

            let prompt = format!(
                "Write an InterSystems IRIS ObjectScript class. \
                 Requirements: {}. \
                 Use package prefix '{}' to match existing classes in this namespace. \
                 Rules: valid ObjectScript syntax, extend %Persistent or %RegisteredObject \
                 as appropriate, include property definitions with types, add basic accessor \
                 methods if needed. Write only the class code — no explanations, no markdown fences.",
                p.description, package
            );

            ok_json(serde_json::json!({
                "success": true,
                "gen_type": "class",
                "namespace": ns,
                "prompt": prompt,
                "context": {
                    "existing_classes": existing,
                    "suggested_package": package,
                    "iris_version": iris.version.as_deref().unwrap_or("unknown"),
                },
                "instructions": "Use the prompt above to write the class, then call iris_doc(mode=put) to save it and iris_compile to compile it."
            }))
        }
    }
}

// ── iris_table_info ───────────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
pub struct TableInfoParams {
    /// SQL table in Schema.Table form ("SQLUser.MyTable", "Ens_Config.Item") — or the CLASS name
    /// ("Ens.Config.Item"), which is resolved for you: IRIS projects class `A.B.C.Name` onto
    /// schema `A_B_C`, table `Name`. A miss names the tables that do exist in that package.
    pub table: String,
    /// IRIS namespace to query. Defaults to the connection namespace (IRIS_NAMESPACE).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Include approximate row count (runs SELECT COUNT(*) — may be slow on large tables).
    #[serde(default)]
    pub include_row_count: bool,
}

/// Every `(schema, table)` pair worth trying for one caller-supplied name, best first (#120).
///
/// `iris_table_info` used to accept the exact SQL table name and nothing else, so handing it the
/// CLASS name — which is what a caller actually has, and what every other tool here takes —
/// returned a bare `TABLE_NOT_FOUND`. Agents then brute-forced the separator, three and four
/// calls at a time, while the success payload was already reporting `class` back to them.
///
/// IRIS projects class `A.B.C.Name` onto SQL schema `A_B_C`, table `Name`. That mapping is
/// mechanical, so it is applied here rather than left to the caller:
///
/// * as given — split at the FIRST dot, `SQLUser` when there is none. Unchanged, so a name that
///   resolved before still resolves first and no existing call changes meaning.
/// * two dots or more — split at the LAST dot and underscore the schema
///   (`EnsLib.HL7.Message` → `EnsLib_HL7` / `Message`).
/// * no dot but underscores — split at the LAST underscore
///   (`Admissions_MSG_AdmitNoticeReq` → `Admissions_MSG` / `AdmitNoticeReq`).
pub fn sql_table_candidates(input: &str) -> Vec<(String, String)> {
    let name = input.trim();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut push = |schema: String, table: String| {
        if !table.is_empty() && !out.iter().any(|(s, t)| *s == schema && *t == table) {
            out.push((schema, table));
        }
    };

    match name.find('.') {
        Some(idx) => push(name[..idx].to_string(), name[idx + 1..].to_string()),
        None => push("SQLUser".to_string(), name.to_string()),
    }

    if name.matches('.').count() >= 2 {
        if let Some(idx) = name.rfind('.') {
            push(name[..idx].replace('.', "_"), name[idx + 1..].to_string());
        }
    }

    if !name.contains('.') {
        if let Some(idx) = name.rfind('_') {
            push(name[..idx].to_string(), name[idx + 1..].to_string());
        }
    }

    out
}

/// Order and filter the tables offered back as `did_you_mean` (#120).
///
/// `pkg` are tables in the package the caller's name points at ("what does exist in `Ens_Rule`?");
/// `near` are tables anywhere whose name starts the same way ("this table, in another schema?").
/// Package hits rank first because they answer the more useful question.
///
/// A suggestion sharing nothing with the request is worse than no suggestion. The first cut of
/// this offered `%DeepSee_Dashboard.Definition` for `Ens.Rule.Definition` and told the caller to
/// pass it — so a candidate must share the request's leading segment, and a `%`-schema table is
/// only ever offered to a caller who asked for one.
pub fn rank_table_suggestions(requested: &str, pkg: Vec<String>, near: Vec<String>) -> Vec<String> {
    let wants_system = requested.starts_with('%');
    let lead = requested
        .split(['.', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let plausible = |cand: &String| {
        if cand.starts_with('%') && !wants_system {
            return false;
        }
        lead.is_empty() || cand.to_ascii_lowercase().starts_with(&lead)
    };
    let mut out: Vec<String> = Vec::new();
    for cand in pkg.into_iter().chain(near) {
        if plausible(&cand) && !out.contains(&cand) {
            out.push(cand);
        }
    }
    out.truncate(5);
    out
}

pub async fn handle_iris_table_info(
    iris: &crate::iris::connection::IrisConnection,
    client: &reqwest::Client,
    p: TableInfoParams,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let candidates = sql_table_candidates(&p.table);
    // Two needles for did_you_mean, because they answer different questions. The most-normalised
    // candidate's TABLE half ("did you mean this table, in some other schema?") and its SCHEMA
    // half ("what does exist in this package?"). The second is the more useful of the two:
    // `Ens.Rule.Definition` has no table anywhere, but `Ens_Rule.*` has five.
    let (needle_schema, needle_table) = candidates
        .last()
        .cloned()
        .unwrap_or_else(|| (String::new(), p.table.clone()));
    let (mut sql_schema, mut sql_table) = candidates
        .first()
        .cloned()
        .unwrap_or_else(|| ("SQLUser".to_string(), p.table.clone()));

    let cand_list = candidates
        .iter()
        .map(|(s, t)| os_str_expr(&format!("{s}^{t}")))
        .collect::<Vec<_>>()
        .join(",");

    // Look up class projection: find a compiled class whose SQL mapping matches.
    // Every candidate is tried inside ONE round trip — resolution must not cost the caller the
    // extra calls it was meant to save. The `while` condition is fully parenthesised on purpose:
    // ObjectScript has no operator precedence (see #118).
    let lookup_code = format!(
        r#"
set cands = $LISTBUILD({cands})
set found = "", ci = 0
while (found = "") && (ci < $LISTLENGTH(cands)) {{
    set ci = ci + 1
    set one = $LIST(cands, ci)
    set cs = $PIECE(one, "^", 1), ct = $PIECE(one, "^", 2)
    set rsEx = ##class(%SQL.Statement).%ExecDirect(,"SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?", cs, ct)
    if rsEx.%Next() {{ if (rsEx.%GetData(1) '= 0) {{ set found = one }} }}
}}
if found = "" {{
    set rsP = ##class(%SQL.Statement).%ExecDirect(,"SELECT TOP 5 TABLE_SCHEMA, TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA %STARTSWITH ? ORDER BY TABLE_SCHEMA, TABLE_NAME", {needle_schema})
    while rsP.%Next() {{ write "PKG:",rsP.%GetData(1),".",rsP.%GetData(2),! }}
    set rsN = ##class(%SQL.Statement).%ExecDirect(,"SELECT TOP 8 TABLE_SCHEMA, TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_NAME %STARTSWITH ? ORDER BY TABLE_SCHEMA", {needle_table})
    while rsN.%Next() {{ write "NEAR:",rsN.%GetData(1),".",rsN.%GetData(2),! }}
    write "NOT_FOUND",!
    quit
}}
set sqlSchema = $PIECE(found, "^", 1), sqlTable = $PIECE(found, "^", 2)
write "RESOLVED:",sqlSchema,".",sqlTable,!
// Look for backing class
set rs = ##class(%SQL.Statement).%ExecDirect(,"SELECT c.Name, c.ClassType, s.DataLocation, s.IndexLocation, s.IDLocation, s.StreamLocation FROM %Dictionary.CompiledClass c LEFT JOIN %Dictionary.CompiledStorage s ON s.parent = c.Name WHERE c.SqlSchemaName = ? AND c.SqlTableName = ?", sqlSchema, sqlTable)
if rs.%Next() {{
    write "CLASS:",rs.Name,!
    write "CLASSTYPE:",rs.ClassType,!
    write "DATA:",rs.DataLocation,!
    write "INDEX:",rs.IndexLocation,!
    write "ID:",rs.IDLocation,!
    write "STREAM:",rs.StreamLocation,!
}} else {{
    write "DDL_TABLE",!
}}
"#,
        cands = cand_list,
        needle_schema = os_str_expr(&needle_schema),
        needle_table = os_str_expr(&needle_table),
    );

    let output = match iris
        .execute_via_generator_read_only(&lookup_code, &namespace, client)
        .await
    {
        Ok(v) => v,
        Err(e) => {
            // #102: a mistyped namespace answered `info::output: PUT doc failed: HTTP 404 Not
            // Found` — the generator's scaffolding, not the caller's mistake. #101: a wrong
            // password answered the same shape under IRIS_EXECUTE_ERROR, which named neither
            // credentials nor the 401.
            if let Some(missing) = crate::tools::interop::namespace_missing_error_for(
                iris,
                client,
                &namespace,
                "No table info was read.",
                &e,
            )
            .await
            {
                return missing;
            }
            let msg = e.to_string();
            return crate::tools::envelope::fail(
                crate::tools::interop::classify_iris_error_or(&msg, "IRIS_EXECUTE_ERROR"),
                &format!("info::output: {msg}"),
            );
        }
    };

    let lines: std::collections::HashMap<&str, &str> =
        output.lines().filter_map(|l| l.split_once(':')).collect();

    if output.lines().any(|l| l.trim() == "NOT_FOUND") {
        // #120: a truthful "not found" that names no alternative is what made callers guess the
        // separator. Same treatment #107 gave docs_introspect: say what was tried, and name what
        // actually exists.
        let collect = |prefix: &str| -> Vec<String> {
            output
                .lines()
                .filter_map(|l| l.strip_prefix(prefix))
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect()
        };
        let did_you_mean = rank_table_suggestions(&p.table, collect("PKG:"), collect("NEAR:"));
        let tried: Vec<String> = candidates
            .iter()
            .map(|(sc, tb)| format!("{sc}.{tb}"))
            .collect();
        let mut extra = serde_json::json!({
            "table": p.table,
            "namespace": namespace,
            "tried": tried,
        });
        if !did_you_mean.is_empty() {
            extra["did_you_mean"] = did_you_mean.clone().into();
            extra["hint"] = format!(
                "No such table. IRIS projects class 'A.B.C.Name' onto SQL schema 'A_B_C', table \
                 'Name' — pass the SQL name, not the class name. These exist in this namespace: \
                 {}.",
                did_you_mean.join(", ")
            )
            .into();
        } else {
            extra["hint"] = format!(
                "No such table in namespace '{namespace}'. IRIS projects class 'A.B.C.Name' onto \
                 SQL schema 'A_B_C', table 'Name'. Check the namespace, or call \
                 iris_symbols/docs_introspect to confirm the class exists and is %Persistent."
            )
            .into();
        }
        return crate::tools::envelope::fail_with(
            "TABLE_NOT_FOUND",
            &format!("Table '{}' not found in namespace '{}'", p.table, namespace),
            extra,
        );
    }

    // Which candidate actually resolved. Everything downstream — the row count, the DDL global
    // names — must use the resolved pair, not what the caller typed.
    let requested = format!("{sql_schema}.{sql_table}");
    if let Some(resolved) = lines.get("RESOLVED").map(|v| v.trim()) {
        if let Some(idx) = resolved.rfind('.') {
            sql_schema = resolved[..idx].to_string();
            sql_table = resolved[idx + 1..].to_string();
        }
    }
    let resolved_table = format!("{sql_schema}.{sql_table}");
    let renamed = resolved_table != requested;

    let result = if lines.contains_key("CLASS") {
        // Class-projected table
        let class_name = lines.get("CLASS").copied().unwrap_or("").trim();
        let data_global = lines.get("DATA").copied().unwrap_or("").trim();
        let index_global = lines.get("INDEX").copied().unwrap_or("").trim();
        // #248: both of these were already SELECTed. `IDLocation` was read into `lines` and
        // then discarded, and `StreamLocation` was never asked for — so the tool knew the id
        // global and threw it away, and could not answer the question that matters most for
        // interop.
        //
        // The stream global is where an HL7 message's CONTENT lives, and its name is not
        // derivable from the class: measured on IRIS for Health 2026.1, EnsLib.HL7.Message
        // stores to `^EnsLib.H.MessageD` / `^EnsLib.H.MessageS` — an abbreviated global nobody
        // would guess. Subclasses inherit the parent's: Ens.AlarmRequest reports
        // `^Ens.MessageBodyS`. For purge sizing, orphaned-extent diagnosis, or "where did the
        // message bodies actually go", this is the global you need.
        //
        // `ExtentSize` is deliberately NOT reported. Measured: 1476 of this instance's 3177
        // storage rows carry exactly "100000" and the rest are blank — it is the query
        // optimizer's declared hint, not a row count, and surfacing it as one would invite
        // exactly the misreading. `include_row_count` gives the real figure.
        let id_global = lines.get("ID").copied().unwrap_or("").trim();
        let stream_global = lines.get("STREAM").copied().unwrap_or("").trim();
        let or_null = |v: &str| -> serde_json::Value {
            if v.is_empty() {
                serde_json::Value::Null
            } else {
                v.into()
            }
        };

        let mut obj = serde_json::json!({
            "table": resolved_table,
            "type": "class_projection",
            "class": class_name,
            "namespace": namespace,
            "data_global": or_null(data_global),
            "index_global": or_null(index_global),
            "id_global": or_null(id_global),
            // Null means the class declares NO STORAGE at all — the same condition that nulls
            // data_global and index_global — not "no stream properties". Measured with the
            // control: 1387 storage rows carry both a data and a stream global, ZERO carry a
            // data global without one, and all 609 rows lacking a stream global lack a data
            // global too. IRIS declares the stream global whenever it declares storage,
            // whether or not the class uses stream properties.
            "stream_global": or_null(stream_global),
            "accessible_from_embedded_python": true,
        });

        if p.include_row_count {
            let (count, why) = get_row_count(iris, client, &namespace, &sql_schema, &sql_table)
                .await
                .into_payload();
            obj["row_count"] = count;
            obj["row_count_error"] = why;
        }
        obj
    } else if output.lines().any(|l| l.trim() == "DDL_TABLE") {
        // DDL-created table — infer global names by IRIS naming convention.
        //
        // #248 adds `stream_global` for class-projected tables, where IRIS states it. It is
        // deliberately NOT inferred here: the D/I/C convention is established, a stream
        // convention for DDL tables is not something this fork has measured, and emitting an
        // unverified global name is worse than omitting the field.
        let data_global = format!("^{}.{}D", sql_schema, sql_table);
        let index_global = format!("^{}.{}I", sql_schema, sql_table);
        let id_counter_global = format!("^{}.{}C", sql_schema, sql_table);

        let mut obj = serde_json::json!({
            "table": resolved_table,
            "type": "ddl_table",
            "namespace": namespace,
            "data_global": data_global,
            "index_global": index_global,
            "id_counter_global": id_counter_global,
            "accessible_from_embedded_python": true,
        });

        if p.include_row_count {
            let (count, why) = get_row_count(iris, client, &namespace, &sql_schema, &sql_table)
                .await
                .into_payload();
            obj["row_count"] = count;
            obj["row_count_error"] = why;
        }
        obj
    } else {
        // #475: neither marker. An error, an empty reply or a reply cut short used to land in the
        // DDL branch, which then invented global names for a table it had not identified.
        let seen: String = output.trim().chars().take(300).collect();
        return crate::tools::envelope::fail_with(
            "MALFORMED_RESULT",
            &format!(
                "iris_table_info: the lookup for '{}' ended without saying whether a class \
                 projects it (no CLASS or DDL_TABLE line), so no globals are reported.",
                p.table
            ),
            serde_json::json!({"table": p.table, "namespace": namespace, "output": seen}),
        );
    };

    let mut payload = serde_json::json!({
        "success": true,
        "result": result,
    });
    if renamed {
        // Say so rather than silently answering about a different name than the one asked for.
        payload["requested"] = p.table.clone().into();
        payload["note"] = format!(
            "'{}' is a class name; it resolves to SQL table '{}'.",
            p.table, resolved_table
        )
        .into();
    }
    crate::tools::ok_json(payload)
}

/// A row count, or the reason there is not one.
///
/// #303: the previous signature returned `serde_json::Value` and answered EVERY failure with
/// `Null` — a refused query, an unparseable answer, and the generator script's own literal
/// `"error"` were indistinguishable from one another, and `null` in the payload reads as a fact
/// about the table rather than as "we could not ask". Two states cannot express that difference,
/// so the caller could not either. See CLAUDE.md: a failure must never be answered with a
/// negative fact.
///
/// `Counted(0)` is a real zero. Measured on IRIS 2026.1, `Ens_Config.Item` in an empty namespace
/// answers `[{"row_count": 0}]` while `%Dictionary.ClassDefinition` answers `[{"row_count": 15915}]`
/// — the same path produces both, which is what makes the zero trustworthy.
enum RowCount {
    Counted(u64),
    Unavailable(String),
}

impl RowCount {
    /// `(row_count, row_count_error)` — exactly one of the two is non-null.
    fn into_payload(self) -> (serde_json::Value, serde_json::Value) {
        match self {
            RowCount::Counted(n) => (serde_json::Value::from(n), serde_json::Value::Null),
            RowCount::Unavailable(why) => (serde_json::Value::Null, serde_json::Value::from(why)),
        }
    }
}

async fn get_row_count(
    iris: &crate::iris::connection::IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    schema: &str,
    table: &str,
) -> RowCount {
    // #303: a COUNT(*) is a pure SELECT, and it used to travel through `execute_via_generator`,
    // which PUTs a scratch class, compiles it, runs it and deletes it — a real write, on an
    // optional branch of a tool the caller experiences as a read. `IrisConnection::query` is the
    // Atelier /action/query path, needs no scratch class, and already carries the transparent
    // retry that idempotent SELECTs are safe to have (#7). This is the "remove the write instead
    // of relabelling it" case: nothing about the answer needed a generator.
    //
    // The count is ALIASED. Measured on IRIS 2026.1: an un-aliased COUNT(*) comes back as
    // `[{"Aggregate_1": 0}]`, and that name is generated — it would keep parsing until IRIS chose
    // to generate a different one, then silently stop matching.
    let sql = format!(r#"SELECT COUNT(*) AS row_count FROM "{schema}".{table}"#);
    let body = match iris.query(&sql, vec![], namespace, client).await {
        Ok(b) => b,
        // The message carries IRIS's own text, e.g.
        // `ERROR #5540: SQLCODE: -30 Message: Table 'NO_SUCH.NOPE' not found`.
        Err(e) => return RowCount::Unavailable(format!("the row count could not be read: {e}")),
    };
    // A COUNT(*) returns exactly one row. An absent or empty `content` is therefore a failure to
    // ask, NOT a count of zero, and collapsing it to 0 would be the same defect in a new coat.
    let Some(row) = body["result"]["content"].as_array().and_then(|a| a.first()) else {
        return RowCount::Unavailable(format!(
            "the row count query returned no row, which a COUNT(*) never does: {}",
            crate::iris::connection::truncate_body(&body.to_string(), 200)
        ));
    };
    match row["row_count"].as_u64() {
        Some(n) => RowCount::Counted(n),
        None => RowCount::Unavailable(format!(
            "the row count column was missing or not a number in {}",
            crate::iris::connection::truncate_body(&row.to_string(), 200)
        )),
    }
}

#[cfg(test)]
mod row_count_tests {
    use super::RowCount;

    #[test]
    fn a_counted_row_count_carries_the_number_and_no_reason() {
        let (n, why) = RowCount::Counted(15915).into_payload();
        assert_eq!(n, serde_json::json!(15915));
        assert!(
            why.is_null(),
            "a successful count must carry no error: {why}"
        );
    }

    #[test]
    fn zero_is_a_count_not_an_absence() {
        // Measured: Ens_Config.Item in an empty namespace answers [{"row_count": 0}] on the same
        // path that answers 15915 for %Dictionary.ClassDefinition. The zero is real, and it must
        // NOT be rendered the way a failure is.
        let (n, why) = RowCount::Counted(0).into_payload();
        assert_eq!(
            n,
            serde_json::json!(0),
            "zero must stay a number, not become null"
        );
        assert!(why.is_null());
    }

    #[test]
    fn an_unavailable_row_count_is_null_and_also_carries_the_reason() {
        let (n, why) = RowCount::Unavailable(
            "the row count could not be read: ERROR #5540: SQLCODE: -30 Message: Table \
             'NO_SUCH.NOPE' not found"
                .to_string(),
        )
        .into_payload();
        assert!(
            n.is_null(),
            "a failure must not be rendered as a number: {n}"
        );
        let text = why.as_str().expect("the reason must be a string");
        assert!(
            text.contains("-30") && text.contains("not found"),
            "the reason must carry IRIS's own text, not a generic message: {text}"
        );
    }

    #[test]
    fn the_two_states_are_never_both_populated_nor_both_null() {
        // This is the property the old `serde_json::Value` return could not express: `Null` meant
        // refused, unparseable, and IRIS's own literal "error" all at once, so no caller could tell
        // "the table is empty" from "we could not ask".
        for rc in [
            RowCount::Counted(0),
            RowCount::Counted(7),
            RowCount::Unavailable("why".to_string()),
        ] {
            let (n, why) = rc.into_payload();
            assert_ne!(
                n.is_null(),
                why.is_null(),
                "exactly one of row_count / row_count_error must be null, got {n} and {why}"
            );
        }
    }
}

#[cfg(test)]
mod table_candidate_tests {
    use super::sql_table_candidates;

    fn tried(input: &str) -> Vec<String> {
        sql_table_candidates(input)
            .into_iter()
            .map(|(s, t)| format!("{s}.{t}"))
            .collect()
    }

    /// The exact corpus failure: 37 `TABLE_NOT_FOUND`s, agents guessing separators.
    #[test]
    fn a_class_name_yields_the_projected_table() {
        assert!(tried("EnsLib.HL7.Message").contains(&"EnsLib_HL7.Message".to_string()));
        assert!(tried("Admissions.MSG.AdmitNoticeReq")
            .contains(&"Admissions_MSG.AdmitNoticeReq".to_string()));
    }

    /// `Admissions_MSG_AdmitNoticeReq` was the second guess in the corpus; one underscore short.
    #[test]
    fn an_all_underscore_name_splits_at_the_last_underscore() {
        assert!(tried("Admissions_MSG_AdmitNoticeReq")
            .contains(&"Admissions_MSG.AdmitNoticeReq".to_string()));
    }

    /// No regression: whatever resolved before still resolves, and still resolves FIRST.
    #[test]
    fn the_exact_sql_name_is_always_tried_first() {
        assert_eq!(tried("EnsLib_HL7.Message")[0], "EnsLib_HL7.Message");
        assert_eq!(tried("SQLUser.MyTable")[0], "SQLUser.MyTable");
        assert_eq!(tried("MyTable")[0], "SQLUser.MyTable");
        assert_eq!(tried("Billing.LabCharge")[0], "Billing.LabCharge");
    }

    #[test]
    fn candidates_are_deduped_and_never_empty_tabled() {
        for input in ["A.B", "A_B", "A", "A.B.C", "A_B_C", "  Padded.Name  "] {
            let c = sql_table_candidates(input);
            assert!(!c.is_empty(), "{input} produced no candidate");
            assert!(c.iter().all(|(_, t)| !t.is_empty()), "{input} empty table");
            let mut seen = c.clone();
            seen.sort();
            seen.dedup();
            assert_eq!(seen.len(), c.len(), "{input} produced duplicates");
        }
    }
}

#[cfg(test)]
mod table_suggestion_tests {
    use super::rank_table_suggestions;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The regression this ranker exists for: the first cut answered `Ens.Rule.Definition` with
    /// `%DeepSee_Dashboard.Definition` and told the caller to pass it.
    #[test]
    fn an_unrelated_system_table_is_never_offered() {
        let out = rank_table_suggestions(
            "Ens.Rule.Definition",
            v(&["Ens_Rule.Assign", "Ens_Rule.Rule"]),
            v(&["%DeepSee_Dashboard.Definition", "%IPM_Repo.Definition"]),
        );
        assert_eq!(out, v(&["Ens_Rule.Assign", "Ens_Rule.Rule"]));
    }

    #[test]
    fn nothing_plausible_yields_nothing_rather_than_noise() {
        let out = rank_table_suggestions(
            "Totally.Bogus.Name",
            vec![],
            v(&["%Dictionary.ClassDefinition", "Ens_Rule.Rule"]),
        );
        assert!(out.is_empty(), "{out:?}");
    }

    /// A caller who asks for a `%` schema is asking for system tables.
    #[test]
    fn a_system_request_still_gets_system_answers() {
        let out = rank_table_suggestions(
            "%Dictionary.Nope",
            v(&["%Dictionary.CompiledClass"]),
            vec![],
        );
        assert_eq!(out, v(&["%Dictionary.CompiledClass"]));
    }

    #[test]
    fn package_hits_rank_ahead_of_name_hits_and_duplicates_collapse() {
        let out = rank_table_suggestions(
            "Ens.Config.Nope",
            v(&["Ens_Config.Item"]),
            v(&["Ens_Config.Item", "Ens_Util.Nope"]),
        );
        assert_eq!(out, v(&["Ens_Config.Item", "Ens_Util.Nope"]));
    }

    #[test]
    fn at_most_five_are_offered() {
        let many = v(&[
            "Ens_A.1", "Ens_A.2", "Ens_A.3", "Ens_A.4", "Ens_A.5", "Ens_A.6",
        ]);
        assert_eq!(rank_table_suggestions("Ens.A.X", many, vec![]).len(), 5);
    }
}

#[cfg(test)]
mod int_frame_tests {
    use super::parse_int_frame;

    /// #142's core defect: `$piece(routine,".",1)` took only the FIRST dot-piece,
    /// so `Radio.BO.RisWorklistOut.1` was handed to SourceLine as `Radio`.
    #[test]
    fn the_class_keeps_every_dot_except_the_int_suffix() {
        let f = parse_int_frame("<ILLEGAL VALUE>SlotKey+1^Radio.BO.RisWorklistOut.1").unwrap();
        assert_eq!(f.class, "Radio.BO.RisWorklistOut");
        assert_eq!(f.routine, "Radio.BO.RisWorklistOut.1");
        assert_eq!(f.label, "SlotKey");
        assert_eq!(f.offset, 1);
        assert_eq!(f.signal, "<ILLEGAL VALUE>");
    }

    /// The z-prefixed label form from the same report.
    #[test]
    fn a_generated_label_loses_its_z_prefix() {
        let f = parse_int_frame("<ILLEGAL VALUE>zSlotKey+1^Radio.BO.RisWorklistOut.1").unwrap();
        assert_eq!(f.label, "SlotKey");
    }

    /// Only a NUMERIC trailing piece is an INT suffix. A class whose last segment
    /// is a word must not be truncated.
    #[test]
    fn a_non_numeric_last_segment_is_part_of_the_class() {
        let f = parse_int_frame("<UNDEFINED>zRun+3^My.Pkg.Helper").unwrap();
        assert_eq!(f.class, "My.Pkg.Helper");
    }

    #[test]
    fn a_frame_with_no_offset_reads_as_zero() {
        let f = parse_int_frame("<UNDEFINED>zRun^My.Pkg.Helper.1").unwrap();
        assert_eq!(f.offset, 0);
        assert_eq!(f.label, "Run");
    }

    #[test]
    fn a_multi_digit_offset_survives() {
        let f = parse_int_frame("<UNDEFINED>zNoSuchLabel+99^Totally.Bogus.Class.1").unwrap();
        assert_eq!(f.offset, 99);
        assert_eq!(f.class, "Totally.Bogus.Class");
    }

    /// Refusing to parse is how the caller learns it sent something else — the old
    /// code accepted anything and answered "1".
    #[test]
    fn a_string_that_is_not_a_frame_is_refused() {
        for bad in ["", "just some text", "<UNDEFINED>", "^Only.A.Routine.1"] {
            assert!(parse_int_frame(bad).is_none(), "{bad:?} must not parse");
        }
    }
}

/// #247: the four macro actions that had never worked, and the empty answer that must not
/// read as "no such macro".
#[cfg(test)]
mod macro_action_tests {

    // A `.inc` suffix is the reflex spelling and it is wrong in BOTH layers: the resolver
    // answers `ERROR #5001: Failure to compile include files`, and the REST layer screens the
    // name out via `ExistsDoc("%occStatus.inc.INC")` = 0 and answers empty instead. Measured on
    // IRIS for Health 2026.1.
    #[test]
    fn an_inc_suffix_is_stripped_because_it_resolves_nothing() {
        assert_eq!(
            normalize_include("%occStatus.inc").as_deref(),
            Some("%occStatus")
        );
        assert_eq!(
            normalize_include("Ensemble.INC").as_deref(),
            Some("Ensemble")
        );
        assert_eq!(normalize_include(" Ensemble ").as_deref(), Some("Ensemble"));
        // A dotted package name is NOT a suffix and must survive intact.
        assert_eq!(
            normalize_include("%ZEN.Utils").as_deref(),
            Some("%ZEN.Utils")
        );
        assert_eq!(normalize_include("   "), None);
        assert_eq!(normalize_include(".inc"), None);
    }

    #[test]
    fn include_code_splits_into_bare_names() {
        assert_eq!(parse_include_code("Ensemble"), vec!["Ensemble"]);
        assert_eq!(
            parse_include_code("Ensemble,%ZEN.Utils"),
            vec!["Ensemble", "%ZEN.Utils"]
        );
        assert_eq!(parse_include_code(""), Vec::<String>::new());
        assert_eq!(
            parse_include_code("Ensemble, ,EnsAlertErrors"),
            vec!["Ensemble", "EnsAlertErrors"]
        );
    }

    #[test]
    fn include_code_is_read_from_the_dictionary_row() {
        let body =
            serde_json::json!({"result": {"content": [{"IncludeCode": "Ensemble,%ZEN.Utils"}]}});
        assert_eq!(
            parse_include_code_row(&body),
            vec!["Ensemble", "%ZEN.Utils"]
        );
        // Not compiled / no such class: derive nothing rather than guess.
        let empty = serde_json::json!({"result": {"content": []}});
        assert_eq!(parse_include_code_row(&empty), Vec::<String>::new());
        let null_col = serde_json::json!({"result": {"content": [{"IncludeCode": null}]}});
        assert_eq!(parse_include_code_row(&null_col), Vec::<String>::new());
    }

    #[test]
    fn only_a_class_document_has_an_include_list_to_derive() {
        assert_eq!(
            docname_class_stem("Ens.AbstractDelegate.cls"),
            Some("Ens.AbstractDelegate")
        );
        assert_eq!(
            docname_class_stem("My.Pkg.BO.Sender.CLS"),
            Some("My.Pkg.BO.Sender")
        );
        // A routine carries `#include` lines in its text, not in the class dictionary.
        assert_eq!(docname_class_stem("ZZfoo.mac"), None);
        assert_eq!(docname_class_stem("%occStatus.inc"), None);
        assert_eq!(docname_class_stem(""), None);
        assert_eq!(docname_class_stem(".cls"), None);
    }

    #[test]
    fn derived_includes_come_first_and_the_caller_can_only_add() {
        let derived = vec!["Ensemble".to_string()];
        let caller = vec!["EnsAlertErrors".to_string()];
        assert_eq!(
            merge_includes(&derived, &caller),
            vec!["Ensemble", "EnsAlertErrors"]
        );
        // The caller re-naming a derived include must not duplicate it, suffix or not.
        assert_eq!(
            merge_includes(&derived, &["Ensemble.inc".to_string()]),
            vec!["Ensemble"]
        );
        assert_eq!(
            merge_includes(&derived, &["ENSEMBLE".to_string()]),
            vec!["Ensemble"]
        );
        // Nothing derived (routine, or class not compiled) leaves the caller in charge.
        assert_eq!(merge_includes(&[], &caller), vec!["EnsAlertErrors"]);
        assert_eq!(merge_includes(&[], &[]), Vec::<String>::new());
    }

    // The whole point of the note: an un-included macro and an absent macro are byte-identical
    // at the API, so the note must never let an empty answer read as "no such macro" — and must
    // not repeat the `.inc` advice that caused the problem.
    #[test]
    fn the_note_denies_absence_and_teaches_bare_include_names() {
        let n = unresolved_macro_note(
            "GeneralError",
            "My.Pkg.BO.Sender.cls",
            &["Ensemble".to_string()],
        );
        assert!(n.contains("does NOT mean the macro does not exist"), "{n}");
        assert!(n.contains("Ensemble"), "{n}");
        // The suffixed spelling may appear ONLY as the counter-example it is.
        assert!(n.contains("BARE names"), "{n}");
        assert!(
            n.contains("not [\"Ensemble.inc\"]"),
            "the .inc trap must be named as wrong, not merely omitted: {n}"
        );
        // The old text recommended ["%occStatus.inc"] for OK/ERROR. Both halves of that were
        // wrong: the suffix is screened out, and OK/ERROR resolve with no includes at all.
        assert!(
            !n.contains("need [\"%occStatus"),
            "note still prescribes an include for OK/ERROR: {n}"
        );
        let none = unresolved_macro_note("Foo", "ZZ.mac", &[]);
        assert!(none.contains("no includes in force"), "{none}");
    }

    use super::{
        docname_class_stem, macro_answer_is_resolved, macro_endpoint, macro_request_body,
        merge_includes, normalize_include, parse_include_code, parse_include_code_row,
        unresolved_macro_note,
    };

    /// The defect: every action posted to `/action/getmacro`, which does not exist. It
    /// answered 404 for a real macro and for a nonsense one identically — a missing endpoint,
    /// not a missing macro.
    #[test]
    fn no_action_posts_to_the_endpoint_that_does_not_exist() {
        for a in ["signature", "location", "definition", "expand"] {
            let ep = macro_endpoint(a);
            assert_ne!(ep, "/action/getmacro", "{a} still uses the 404 endpoint");
            assert!(ep.starts_with("/action/getmacro"), "{a}: {ep}");
            assert!(ep.len() > "/action/getmacro".len(), "{a}: {ep}");
        }
    }

    #[test]
    fn each_action_has_its_own_endpoint() {
        let eps: Vec<&str> = ["signature", "location", "definition", "expand"]
            .iter()
            .map(|a| macro_endpoint(a))
            .collect();
        let mut sorted = eps.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            eps.len(),
            "two actions share an endpoint: {eps:?}"
        );
        assert_eq!(macro_endpoint("location"), "/action/getmacrolocation");
        assert_eq!(macro_endpoint("definition"), "/action/getmacrodefinition");
        assert_eq!(macro_endpoint("signature"), "/action/getmacrosignature");
        assert_eq!(macro_endpoint("expand"), "/action/getmacroexpansion");
    }

    /// #477: each part encoded, the slashes raw; a name that is not a URL is refused.
    #[test]
    fn an_sa_schema_url_keeps_its_slashes() {
        use super::{sa_schema_name_problem, sa_schema_path};
        assert_eq!(
            sa_schema_path("http://www.intersystems.com/deepsee/subjectarea"),
            "http%3A//www.intersystems.com/deepsee/subjectarea"
        );
        assert_eq!(sa_schema_path("https://h/a b"), "https%3A//h/a%20b");
        assert!(sa_schema_name_problem("http://x/y").is_none());
        assert!(sa_schema_name_problem("HTTPS://x/y").is_none());
        let why = sa_schema_name_problem("HoleFoods").expect("a cube name is refused");
        assert!(why.contains("%GetCubeList"), "{why}");
        assert!(sa_schema_name_problem("").is_some());
    }

    /// #476: the routes Atelier serves. Measured: `/docnames/MAC` is 400 on every version.
    #[test]
    fn document_types_go_to_routes_atelier_serves() {
        use super::docnames_route;
        assert_eq!(docnames_route("ALL"), "*");
        assert_eq!(docnames_route("all"), "*");
        assert_eq!(docnames_route("CLS"), "CLS");
        assert_eq!(docnames_route("RTN"), "RTN");
        assert_eq!(docnames_route("mac"), "RTN/mac");
        assert_eq!(docnames_route("INT"), "RTN/int");
        assert_eq!(docnames_route("INC"), "RTN/inc");
        assert_eq!(docnames_route("CSP"), "CSP");
    }

    /// #476: the list goes out once, scratch classes are hidden unless asked for, and inline=true
    /// is capped.
    #[test]
    fn the_document_list_goes_out_once_and_bounded() {
        use super::shape_documents;
        let body = |n: usize| {
            let mut c: Vec<serde_json::Value> = (0..n)
                .map(|i| serde_json::json!({"name": format!("A.C{i}.cls")}))
                .collect();
            c.push(serde_json::json!({"name": "IrisDevTmp.Run1.cls"}));
            serde_json::json!({"success": true, "result": {"content": c}})
        };
        let mut v = body(3);
        shape_documents(&mut v, false, false, 500);
        assert!(v["result"].get("content").is_none(), "sent twice: {v}");
        assert_eq!(v["documents"].as_array().unwrap().len(), 3, "{v}");
        assert_eq!(v["scratch_hidden"], 1, "{v}");
        assert_eq!(v["total_count"], 3, "{v}");

        let mut v = body(3);
        shape_documents(&mut v, true, false, 500);
        assert_eq!(
            v["documents"].as_array().unwrap().len(),
            4,
            "include_scratch: {v}"
        );

        let mut v = body(10);
        shape_documents(&mut v, false, true, 4);
        assert_eq!(v["documents"].as_array().unwrap().len(), 4, "{v}");
        assert_eq!(v["truncated"], true, "{v}");
        assert_eq!(v["total_count"], 10, "{v}");
        assert!(
            v["hint"]
                .as_str()
                .unwrap()
                .contains("IRIS_INFO_MAX_DOCUMENTS"),
            "{v}"
        );
    }

    /// I-7 (iris-legacy-kit, Caché 2018.1 work): IRIS expands with `arguments` as the call's
    /// argument string, and answers an array with an empty expansion.
    #[test]
    fn macro_arguments_go_as_the_call_s_argument_string() {
        let b = macro_request_body(
            "X.mac",
            "Qty",
            &["X".to_string()],
            &["rec".to_string(), "2".to_string()],
        );
        assert_eq!(b["arguments"], serde_json::json!("(rec,2)"), "{b}");
        assert_eq!(b["macroname"], "Qty");
        assert_eq!(b["includes"], serde_json::json!(["X"]));
        let one = macro_request_body("X.mac", "Qty", &[], &["rec".to_string()]);
        assert_eq!(one["arguments"], serde_json::json!("(rec)"), "{one}");
    }

    /// `[]` emptied even `$$$OK`'s expansion: with no args, no `arguments` key at all.
    #[test]
    fn an_argumentless_call_sends_no_arguments() {
        let b = macro_request_body("X.mac", "OK", &["%occStatus".to_string()], &[]);
        assert!(b.get("arguments").is_none(), "{b}");
    }

    /// IRIS answers with the field PRESENT but empty when it resolved nothing. Measured
    /// shapes, both directions.
    #[test]
    fn an_empty_answer_is_not_a_resolution() {
        for empty in [
            serde_json::json!({"document":"","line":""}),
            serde_json::json!({"definition":[]}),
            serde_json::json!({"signature":""}),
            serde_json::json!(null),
        ] {
            assert!(
                !macro_answer_is_resolved(&empty),
                "must read as unresolved: {empty}"
            );
        }
    }

    /// The positive side, from real responses: without these the "unresolved" check could be
    /// vacuously true for everything.
    #[test]
    fn a_real_answer_reads_as_resolved() {
        for full in [
            serde_json::json!({"document":"%occErrors.inc","line":1415}),
            serde_json::json!({"document":"%sySystem.inc","line":114}),
            serde_json::json!({"definition":["#def1arg ERROR(%ErrorArgList)"]}),
        ] {
            assert!(macro_answer_is_resolved(&full), "must resolve: {full}");
        }
    }

    /// The note is the whole point of reporting `resolved: false` rather than an empty
    /// success — a caller who reads "not found" concludes the macro does not exist, when the
    /// real cause is almost always an Include that was not named.
    #[test]
    fn the_unresolved_note_refuses_to_say_the_macro_does_not_exist() {
        let n = unresolved_macro_note("GeneralError", "My.Op.cls", &["%occStatus.inc".into()]);
        assert!(n.contains("does NOT mean"), "{n}");
        assert!(
            n.contains("Ensemble"),
            "must name the include that works: {n}"
        );
        assert!(
            n.contains("%occStatus.inc"),
            "must echo what was tried: {n}"
        );
        assert!(n.contains("My.Op.cls"), "must name the document: {n}");
    }

    /// An empty include list is the commonest call and the likeliest to resolve nothing,
    /// because the API does not read the document's own Include list.
    #[test]
    fn the_note_handles_no_includes_without_pretending_some_were_named() {
        let n = unresolved_macro_note("GeneralError", "My.Op.cls", &[]);
        assert!(n.contains("no includes in force"), "{n}");
        assert!(
            !n.contains("with includes "),
            "must not claim includes were sent: {n}"
        );
    }
}

/// #296: `iris_info`'s description is the only place a caller can learn the `what` values, since
/// `what` carries no schema enum. Lives here, beside INFO_WHAT, rather than in `mod.rs`: three
/// branches were inserting guards before one shared anchor there and any two of them conflicted.
#[cfg(test)]
mod iris_info_what_guard {
    use super::INFO_WHAT;

    /// `iris_info`'s description must advertise every `what` value the tool accepts.
    ///
    /// `what` is the one enum-ish parameter with no `#[schemars(extend("enum" = …))]` — the other
    /// eight declare theirs, so the schema rejects a bad value before dispatch. For `what` the
    /// DESCRIPTION is the only thing a caller can read, which makes it load-bearing rather than
    /// documentation. A value that works but is not advertised does not exist for a model, and that
    /// has happened here before: the two new `iris_doc` modes shipped absent from their own
    /// description.
    ///
    /// Reads the description through `advertised_tools()` rather than by string-searching mod.rs.
    /// A test in this file once did the latter and matched the literal inside its own `find` call.
    #[test]
    fn iris_info_advertises_every_what_value_it_accepts() {
        let t = crate::tools::IrisTools::new_with_toolset(None, crate::tools::Toolset::Baseline)
            .expect("build");
        let tools = t.advertised_tools();
        let info = tools
            .iter()
            .find(|x| x.name == "iris_info")
            .expect("iris_info is advertised in the baseline profile");
        let desc = info
            .description
            .as_ref()
            .map(|d| d.to_string())
            .expect("iris_info has a description");
        // The control: the description really talks about `what`, so a match below means something.
        assert!(
            desc.contains("what="),
            "iris_info's description does not mention what= at all: {desc}"
        );
        let missing: Vec<&&str> = INFO_WHAT
            .iter()
            .filter(|v| !desc.contains(&format!("what={v}")))
            .collect();
        assert!(
            missing.is_empty(),
            "iris_info accepts these `what` values but does not advertise them: {missing:?} — a \
         value a caller cannot discover does not exist for them"
        );
    }
}

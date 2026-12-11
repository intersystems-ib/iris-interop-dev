//! iris_search — full-text search via Atelier REST v2 with sync→async fallback.

use crate::iris::connection::IrisConnection;
use crate::tools::log_store;
use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::{Arc, Mutex};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchParams {
    pub query: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default)]
    pub case_sensitive: bool,
    /// Filter to document category: CLS, MAC, INT, INC, or ALL (default)
    pub category: Option<String>,
    // #473.
    /// The most matches to return (1 to 10000, default 200). Atelier stops at its `max` and says
    /// so only in its console; the answer carries `limit_reached` when the cap was hit.
    #[serde(default, alias = "limit")]
    pub max_results: Option<u32>,
    /// REQUIRED wildcard document scope, e.g. ["MyPkg.*.cls"] or ["HS.FHIR.**.cls"].
    /// Atelier search is a sequential grep — an empty scope greps the whole namespace
    /// and times out server-side, so at least one scope must be provided.
    #[serde(default)]
    pub documents: Vec<String>,
    /// IRIS namespace. OMIT this field to use the connection's configured namespace
    /// (IRIS_NAMESPACE) — only pass a value to deliberately target a different namespace.
    #[serde(default)]
    pub namespace: Option<String>,
    /// If true, bypass the log store and return all results inline regardless of count.
    #[serde(default)]
    pub inline: bool,
}

fn ok_json(v: serde_json::Value) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    Ok(rmcp::model::CallToolResult::success(vec![
        rmcp::model::ContentBlock::text(v.to_string()),
    ]))
}

/// #473: the default and the bounds of `max_results`. Atelier's own default is 200, applied
/// silently.
pub const DEFAULT_MAX_RESULTS: u32 = 200;
pub const MAX_MAX_RESULTS: u32 = 10_000;

/// #473: the categories Atelier's search knows. The value went into the query string raw, so a
/// caller could append parameters (`CLS&sys=true`).
pub const SEARCH_CATEGORIES: &[&str] = &["ALL", "CLS", "MAC", "INT", "INC"];

/// Resolve the Atelier `files` scope for a search.
///
/// Atelier `/action/search` is a sequential grep, not an index: it searches only
/// the documents matched by the `files` wildcard list. A caller who supplies
/// `documents` gets exactly that scope (comma-joined). A caller who supplies none
/// is asking to grep the *entire* namespace — which times out server-side on any
/// real namespace, so we refuse with SCOPE_REQUIRED rather than return a
/// misleading empty result.
fn resolve_files(documents: &[String]) -> Option<String> {
    if documents.is_empty() {
        return None;
    }
    Some(documents.join(","))
}

/// Flatten Atelier search response content into one result per MATCH.
///
/// Response shape varies by API version:
///   • v8 (IRIS 2024+): `result` is itself the array of document entries.
///   • older/async:      `result.content` holds the array.
/// Entries either nest matches (`{doc, matches:[{text, line, member}]}`) or put a
/// single match flat on the entry (`{doc, atLine, text, member}`). Flatten both so
/// `total_found` counts matches, not documents.
fn flatten_results(body: &serde_json::Value) -> Vec<serde_json::Value> {
    let content = body["result"]
        .as_array()
        .or_else(|| body["result"]["content"].as_array())
        .cloned()
        .unwrap_or_default();

    let mut results: Vec<serde_json::Value> = Vec::new();
    for item in content {
        let doc = item["doc"].clone();
        match item["matches"].as_array() {
            Some(matches) if !matches.is_empty() => {
                for m in matches {
                    results.push(serde_json::json!({
                        "document": doc,
                        // v2 nested matches use `line`; tolerate `atLine` too.
                        "line": if m["line"].is_null() { m["atLine"].clone() } else { m["line"].clone() },
                        "member": m["member"],
                        "content": m["text"],
                    }));
                }
            }
            _ => {
                results.push(serde_json::json!({
                    "document": doc,
                    "line": if item["line"].is_null() { item["atLine"].clone() } else { item["line"].clone() },
                    "member": item["member"],
                    "content": item["text"],
                }));
            }
        }
    }
    results
}

pub async fn handle_iris_search(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: SearchParams,
    log_store: Arc<Mutex<log_store::LogStore>>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let category_owned = p.category.as_deref().unwrap_or("ALL").to_ascii_uppercase();
    let category = category_owned.as_str();
    if !SEARCH_CATEGORIES.contains(&category) {
        return crate::tools::envelope::fail_with(
            "INVALID_PARAM",
            &format!(
                "iris_search: category must be one of {}, not '{}'.",
                SEARCH_CATEGORIES.join(", "),
                p.category.as_deref().unwrap_or("")
            ),
            serde_json::json!({"query": p.query}),
        );
    }
    let max = p.max_results.unwrap_or(DEFAULT_MAX_RESULTS);
    if !(1..=MAX_MAX_RESULTS).contains(&max) {
        return crate::tools::envelope::fail_with(
            "INVALID_PARAM",
            &format!("iris_search: max_results must be from 1 to {MAX_MAX_RESULTS}, not {max}."),
            serde_json::json!({"query": p.query}),
        );
    }
    // A scope is mandatory. Without one Atelier would grep the whole namespace and
    // time out server-side, returning nothing — an empty result that reads as
    // "term not found" when the term is simply out of a (nonexistent) scope.
    let files = match resolve_files(&p.documents) {
        Some(f) => f,
        None => {
            return crate::tools::envelope::fail_with(
                "SCOPE_REQUIRED",
                "iris_search requires a document scope. Namespace-wide search greps \
                 every document sequentially and times out server-side. Pass \
                 `documents` with a wildcard scope, e.g. [\"MyPkg.*.cls\"].",
                serde_json::json!({"query": p.query}),
            );
        }
    };
    // I-6: Atelier does not apply a regex to the text of a line; see `regex_search`.
    if p.regex {
        return regex_search(iris, client, &namespace, category, max, &p, &log_store).await;
    }
    // Atelier `/action/search` treats a *missing* `case` param as case-SENSITIVE,
    // so omitting it (the old behaviour when `case_sensitive=false`) silently made
    // every default search exact-case. Always send `case` explicitly:
    // `case=0` = insensitive (the tool default), `case=1` = sensitive.
    let case_flag = if p.case_sensitive { 1 } else { 0 };
    let query_string = format!(
        "query={}&regex={}&sys=false&category={}&files={}&case={}&max={}",
        urlencoding::encode(&p.query),
        p.regex,
        category,
        urlencoding::encode(&files),
        case_flag,
        max,
    );

    let sync_url = iris.versioned_ns_url(&namespace, &format!("/action/search?{}", query_string));

    // Try the synchronous search first. Many IRIS servers answer `/action/search`
    // synchronously — even for wildcard scopes that take several seconds — and
    // never hand back a `workId` to poll. A tight timeout trips on those, falls
    // through to the async POST, which on those servers returns an empty `{}`
    // (no workId) and parses as zero hits. Give the sync path a generous,
    // env-overridable budget; async polling remains the fallback for servers
    // that genuinely defer via workId.
    let sync_timeout_secs = std::env::var("IRIS_SEARCH_SYNC_TIMEOUT")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(30);
    // The budget is set on the REQUEST, not on a client built for it: a fresh client carries no
    // session cookie, so every search opened a CSP session that held a licence connection until
    // it timed out (#43 keeps one session per server).
    let sync_result = client
        .get(&sync_url)
        .timeout(std::time::Duration::from_secs(sync_timeout_secs))
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await;

    // #106: what the sync leg answered, when it answered with a refusal rather than a
    // timeout. Both used to land in the same `_` arm and vanish. The fallback POST below
    // is kept for BOTH cases (a server that 404s the GET form is speculative, and
    // preserving the fallback costs one request), but a refusal is now carried forward so
    // the failure can be reported instead of becoming zero hits.
    let mut sync_refusal: Option<reqwest::StatusCode> = None;
    match sync_result {
        Ok(resp) if resp.status().is_success() => {
            // A 200 whose body does not parse is NOT an empty result set. `unwrap_or_default()`
            // here yielded `Value::Null`, and every step after that treats Null as "nothing
            // found": `Null["result"]["workId"].is_null()` is true, so it took the sync path,
            // and `flatten_results(&Null)` ends in its own `unwrap_or_default()` — so the caller
            // received `success: true, total_found: 0`, a confident "no matches" for a search
            // that never parsed. #106 hardened the REFUSAL path in this same function (see the
            // comment above) and left this one, which is the sibling shape CLAUDE.md warns about.
            let body: serde_json::Value = match resp.json().await {
                Ok(b) => b,
                Err(e) => {
                    return crate::tools::envelope::fail_with(
                        "PARSE_ERROR",
                        &format!(
                            "iris_search: IRIS answered 200 but the body could not be parsed \
                             ({e}) — this is NOT a result of zero matches, and the search was \
                             not performed as far as this server can tell."
                        ),
                        serde_json::json!({"query": p.query, "namespace": namespace}),
                    );
                }
            };
            // If we got a workId, it's async — fall through to polling
            if body["result"]["workId"].is_null() {
                return parse_search_results(body, &p.query, p.inline, max, &log_store);
            }
            let work_id = body["result"]["workId"].as_str().unwrap_or("").to_string();
            poll_async_search(
                iris, client, &work_id, &namespace, &p.query, p.inline, max, &log_store,
            )
            .await
        }
        _ => {
            if let Ok(resp) = &sync_result {
                sync_refusal = Some(resp.status());
            }
            // Timeout or error — fall back to async POST
            let post_url = iris.versioned_ns_url(&namespace, "/action/search");
            let post_body = serde_json::json!({
                "query": p.query,
                "regex": p.regex,
                "sys": false,
                "category": category,
                "files": files,
                // Always explicit — a missing `case` defaults to case-sensitive server-side.
                "case": case_flag,
                "max": max,
            });
            let resp = client
                .post(&post_url)
                .basic_auth(&iris.username, Some(&iris.password))
                .json(&post_body)
                .send()
                .await
                .map_err(|e| {
                    rmcp::ErrorData::internal_error(format!("Search request failed: {e}"), None)
                })?;

            // #106, the filed repro: this never looked at the status and parsed with
            // `unwrap_or_default()`, so `IRIS_PASSWORD=WRONGPW` answered
            // `{"success":true,"total_found":0}` — a caller reads "that string is not in
            // that document" from a search IRIS refused to run. A search that did not run
            // has no result, empty or otherwise.
            if !resp.status().is_success() {
                return search_request_failed(
                    iris,
                    client,
                    &namespace,
                    resp.status(),
                    &post_url,
                    sync_refusal,
                )
                .await;
            }
            let text = resp.text().await.map_err(|e| {
                rmcp::ErrorData::internal_error(format!("Search request failed: {e}"), None)
            })?;
            let body: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(_) => {
                    return crate::tools::envelope::fail_with(
                        "IRIS_REQUEST_FAILED",
                        &format!(
                            "non-JSON response from {post_url}: {}",
                            text.trim().chars().take(200).collect::<String>()
                        ),
                        serde_json::json!({
                            "attempted_url": post_url,
                            "query": p.query,
                            "hint": "IRIS answered, but not with JSON — typically a proxy \
                                     error page or an HTML login redirect in front of the \
                                     Atelier API. The search did not run; this is not a \
                                     zero-hit result.",
                        }),
                    );
                }
            };
            if let Some(work_id) = body["result"]["workId"].as_str() {
                poll_async_search(
                    iris, client, work_id, &namespace, &p.query, p.inline, max, &log_store,
                )
                .await
            } else {
                parse_search_results(body, &p.query, p.inline, max, &log_store)
            }
        }
    }
}

/// Render a refused `/action/search` request. A 404 goes through the shared classifier so
/// a bad IRIS_WEB_PREFIX and a nonexistent namespace stay distinguishable; anything else
/// keeps its status and lets `builtin_hint` supply the advice that fits it.
async fn search_request_failed(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    status: reqwest::StatusCode,
    url: &str,
    sync_status: Option<reqwest::StatusCode>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    if status.as_u16() == 404 {
        if let crate::tools::interop::FourOhFour::Explained(e) =
            crate::tools::interop::classify_404(
                iris,
                client,
                namespace,
                url,
                "The search did not run — no documents were searched.",
            )
            .await
        {
            return e;
        }
    }
    if let Some(sync) = sync_status {
        tracing::debug!(
            sync_status = sync.as_u16(),
            post_status = status.as_u16(),
            "iris_search: both the sync and async legs were refused"
        );
    }
    crate::tools::envelope::http_status_fail("iris_search", status, url)
}

// The query and its two output knobs travel with the work id; one more than the lint's 7.
#[allow(clippy::too_many_arguments)]
async fn poll_async_search(
    iris: &IrisConnection,
    client: &reqwest::Client,
    work_id: &str,
    namespace: &str,
    query: &str,
    inline: bool,
    max: u32,
    log_store: &Arc<Mutex<log_store::LogStore>>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let poll_url = iris.versioned_ns_url(
        namespace,
        &format!("/action/search?workId={}", urlencoding::encode(work_id)),
    );

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;

        if std::time::Instant::now() > deadline {
            return crate::tools::envelope::fail_with(
                "SEARCH_TIMEOUT",
                "Async search did not complete within 5 minutes",
                serde_json::json!({"query": query}),
            );
        }

        let resp = client
            .get(&poll_url)
            .basic_auth(&iris.username, Some(&iris.password))
            .send()
            .await;

        match resp {
            Ok(r) if r.status().is_success() => {
                // Same as the sync leg: an unparseable poll response became Null, and a Null
                // `workId` reads as "the search finished" rather than "still pending" or
                // "failed" — so the loop returned zero results instead of polling on or
                // reporting the fault.
                let body: serde_json::Value = match r.json().await {
                    Ok(b) => b,
                    Err(e) => {
                        return crate::tools::envelope::fail_with(
                            "PARSE_ERROR",
                            &format!(
                                "iris_search: the async poll returned 200 with a body that \
                                 could not be parsed ({e}) — treating this as zero results \
                                 would claim the search completed."
                            ),
                            serde_json::json!({"query": query, "namespace": namespace}),
                        );
                    }
                };
                if body["result"]["workId"].is_null() {
                    return parse_search_results(body, query, inline, max, log_store);
                }
                // Still pending — keep polling
            }
            // #106: a refusal is not "still pending". Polling through a 401 for the full
            // five minutes and then reporting SEARCH_TIMEOUT describes the wrong problem
            // and costs five minutes to say it. A transport blip stays retryable.
            Ok(r) => {
                return search_request_failed(iris, client, namespace, r.status(), &poll_url, None)
                    .await;
            }
            Err(_) => continue,
        }
    }
}

/// #473: say when the answer may be cut short. Atelier stops at `max` matches and reports it only
/// in its console, so a full page means there may be more.
fn mark_limit(resp: &mut serde_json::Value, total: usize, max: u32) {
    let reached = total >= max as usize;
    resp["limit_reached"] = serde_json::json!(reached);
    if reached {
        resp["warning"] = serde_json::json!(format!(
            "{total} matches: the cap (max_results={max}) was reached, so there may be more. \
             Raise max_results (up to {MAX_MAX_RESULTS}) or narrow `documents`."
        ));
    }
}

/// The most documents one regex search reads.
pub const REGEX_DOCUMENT_CAP: usize = 200;

/// The `/docnames` listings a scope pattern can name: its own suffix's, or else `category`'s, or
/// else the four that hold ObjectScript source. Routines are listed by type under `RTN`;
/// `/docnames/MAC` answers 400 (measured on IRIS 2026.1, IRIS 2018.1 and Caché 2018.1).
fn regex_listings(pattern: &str, category: &str) -> Vec<&'static str> {
    let listing = |cat: &str| match cat {
        "CLS" => Some("CLS"),
        "MAC" => Some("RTN/mac"),
        "INT" => Some("RTN/int"),
        "INC" => Some("RTN/inc"),
        _ => None,
    };
    let ext = pattern
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_uppercase())
        .unwrap_or_default();
    if let Some(l) = listing(&ext) {
        return vec![l];
    }
    match listing(&category.to_ascii_uppercase()) {
        Some(l) => vec![l],
        None => vec!["CLS", "RTN/mac", "RTN/inc", "RTN/int"],
    }
}

/// A scope pattern as a regex over full document names: `*` any run of characters, `?` one,
/// the rest literal, case aside.
fn scope_regex(pattern: &str) -> regex::Regex {
    let mut re = String::from("(?i)^");
    for c in pattern.chars() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push('$');
    regex::Regex::new(&re).expect("an escaped glob is a valid regex")
}

/// I-6 (iris-legacy-kit, Caché 2018.1 work): a regex search, evaluated by this server.
///
/// The tool sent `regex=true`, which Atelier reads as off, so `ISS.E` was searched as literal text
/// and found nothing in a routine holding `ISSUE(ITEM,QTY)`: `success: true, total_found: 0`. Atelier
/// does apply a regex with `regex=1`, to the WHOLE line: `.*(?:ISS.E).*` finds the line on IRIS
/// 2026.1 and IRIS 2018.1, `ISS.E` does not (measured 2026-12-11, correcting 0.31.0's note, which
/// had tried each half on its own). Caché 2018.1 was not measured that way.
///
/// This server evaluates the regex itself, which is what was verified on Caché 2018.1.13 as well:
/// the scope is listed (`/docnames`, narrowed by the pattern's literal prefix), each document is
/// read, and the regex is applied to each line here. Every step that cannot be done is a refusal,
/// never a smaller result: an unreadable listing or document, and a scope wider than
/// [`REGEX_DOCUMENT_CAP`] documents.
async fn regex_search(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    category: &str,
    max: u32,
    p: &SearchParams,
    log_store: &Arc<Mutex<log_store::LogStore>>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    use crate::tools::envelope;
    let re = match regex::RegexBuilder::new(&p.query)
        .case_insensitive(!p.case_sensitive)
        .build()
    {
        Ok(re) => re,
        Err(e) => {
            return envelope::fail_with(
                "INVALID_PARAM",
                &format!("iris_search: the query is not a valid regex: {e}"),
                serde_json::json!({"query": p.query}),
            )
        }
    };

    let mut docs: std::collections::BTreeSet<String> = Default::default();
    for pattern in &p.documents {
        let names = scope_regex(pattern);
        for listing in regex_listings(pattern, category) {
            let list_url = iris.versioned_ns_url(namespace, &format!("/docnames/{listing}"));
            let filter = super::wildcard_listing_filter(pattern);
            let mut url = match filter {
                Some(f) => format!("{list_url}?filter={}", urlencoding::encode(f)),
                None => list_url.clone(),
            };
            let mut listing = client
                .get(&url)
                .basic_auth(&iris.username, Some(&iris.password))
                .send()
                .await;
            // A listing that refuses `?filter=` is read once more, unfiltered, as
            // `expand_compile_wildcard` does. The scope regex still selects the names.
            if filter.is_some() && !matches!(&listing, Ok(r) if r.status().is_success()) {
                url = list_url;
                listing = client
                    .get(&url)
                    .basic_auth(&iris.username, Some(&iris.password))
                    .send()
                    .await;
            }
            let body: serde_json::Value = match listing {
                Ok(r) if r.status().is_success() => match r.json().await {
                    Ok(b) => b,
                    Err(e) => {
                        return envelope::fail_with(
                            "LISTING_UNAVAILABLE",
                            &format!(
                                "iris_search: the document listing could not be read ({e}), so \
                                 nothing was searched. This is not a result of zero matches."
                            ),
                            serde_json::json!({"attempted_url": url}),
                        )
                    }
                },
                Ok(r) => {
                    return envelope::fail_with(
                        "LISTING_UNAVAILABLE",
                        &format!(
                            "iris_search: IRIS answered the document listing with HTTP {}, so \
                             nothing was searched. This is not a result of zero matches.",
                            r.status()
                        ),
                        serde_json::json!({"attempted_url": url}),
                    )
                }
                Err(e) => {
                    return envelope::transport_fail("iris_search", &e.to_string());
                }
            };
            if body["result"]["content"].as_array().is_none() {
                return envelope::fail_with(
                    "LISTING_UNAVAILABLE",
                    "iris_search: the document listing carried no list, so nothing was searched. \
                     This is not a result of zero matches.",
                    serde_json::json!({"attempted_url": url}),
                );
            }
            for name in super::docnames_in_body(&body) {
                // `sys=false`, as for the plain search: system documents are out of scope.
                if !name.starts_with('%') && names.is_match(name) {
                    docs.insert(name.to_string());
                }
            }
        }
        if docs.len() > REGEX_DOCUMENT_CAP {
            return envelope::fail_with(
                "TOO_BROAD",
                &format!(
                    "iris_search: the scope matches more than {REGEX_DOCUMENT_CAP} documents, and \
                     a regex search reads each one; nothing was searched. Narrow `documents` \
                     (add the next package level), or search for a plain text with regex: false."
                ),
                serde_json::json!({"documents": p.documents, "cap": REGEX_DOCUMENT_CAP}),
            );
        }
    }

    let mut results: Vec<serde_json::Value> = Vec::new();
    // Listed with no source to read (a deployed routine answers 404, as `EnsJob.mac` does on IRIS
    // 2026.1): named in the answer, never silently dropped.
    let mut without_source: Vec<String> = Vec::new();
    for name in &docs {
        let url = iris.versioned_ns_url(namespace, &format!("/doc/{}", urlencoding::encode(name)));
        let read = client
            .get(&url)
            .basic_auth(&iris.username, Some(&iris.password))
            .send()
            .await;
        let body: serde_json::Value = match read {
            Ok(r) if r.status().is_success() => r.json().await.unwrap_or_default(),
            Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                without_source.push(name.clone());
                continue;
            }
            Ok(r) => {
                return envelope::fail_with(
                    "READ_ERROR",
                    &format!(
                        "iris_search: {name} could not be read (HTTP {}), so the search is \
                         incomplete and nothing is reported.",
                        r.status()
                    ),
                    serde_json::json!({"document": name, "attempted_url": url}),
                )
            }
            Err(e) => return envelope::transport_fail("iris_search", &e.to_string()),
        };
        let Some(lines) = body["result"]["content"].as_array() else {
            return envelope::fail_with(
                "READ_ERROR",
                &format!(
                    "iris_search: {name} came back without its text, so the search is \
                     incomplete and nothing is reported."
                ),
                serde_json::json!({"document": name, "attempted_url": url}),
            );
        };
        for (i, line) in lines.iter().enumerate() {
            if results.len() >= max as usize {
                break;
            }
            let text = line.as_str().unwrap_or_default();
            if re.is_match(text) {
                results.push(serde_json::json!({
                    "document": name,
                    "line": i + 1,
                    "member": null,
                    "content": text,
                }));
            }
        }
    }

    if !docs.is_empty() && without_source.len() == docs.len() {
        return envelope::fail_with(
            "READ_ERROR",
            "iris_search: every document in scope answered 404 (listed, but no source to read), \
             so nothing was searched. This is not a result of zero matches.",
            serde_json::json!({"documents_without_source": without_source}),
        );
    }
    let total = results.len();
    let mut resp = serde_json::json!({
        "success": true,
        "query": p.query,
        "regex": true,
        "results": results,
        "total_found": total,
        // The denominator: a zero means these documents were read and none matched.
        "documents_searched": docs.len() - without_source.len(),
        "documents_without_source": without_source,
        "evaluated_by": "iris-interop-dev",
    });
    mark_limit(&mut resp, total, max);
    let threshold = log_store::read_inline_threshold("IRIS_INLINE_SEARCH", 30);
    log_store::apply_truncation(
        &mut resp,
        "results",
        threshold,
        p.inline,
        log_store,
        "iris_search",
    );
    ok_json(resp)
}

fn parse_search_results(
    body: serde_json::Value,
    query: &str,
    inline: bool,
    max: u32,
    log_store: &Arc<Mutex<log_store::LogStore>>,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let results = flatten_results(&body);
    let total = results.len();

    let mut resp = serde_json::json!({
        "success": true,
        "query": query,
        "results": results,
        "total_found": total,
    });
    mark_limit(&mut resp, total, max);

    // Progressive disclosure (027): truncate results when count exceeds threshold.
    let threshold = log_store::read_inline_threshold("IRIS_INLINE_SEARCH", 30);
    log_store::apply_truncation(
        &mut resp,
        "results",
        threshold,
        inline,
        log_store,
        "iris_search",
    );

    ok_json(resp)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── I-6: regex search evaluated by this server ────────────────────────────
    mod regex_search_tests {
        use super::*;
        use crate::iris::connection::DiscoverySource;
        use wiremock::matchers::{method, path, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        fn lines(v: &[&str]) -> serde_json::Value {
            serde_json::json!({"status": {"errors": []}, "console": [], "result": {"content": v}})
        }

        async fn iris_with_demostk() -> MockServer {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/docnames/RTN/mac"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": []}, "console": [],
                    "result": {"content": [
                        {"name": "DEMOSTK.mac"}, {"name": "OTHER.mac"}, {"name": "%DEMOSYS.mac"}
                    ]}
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/doc/DEMOSTK.mac"))
                .respond_with(ResponseTemplate::new(200).set_body_json(lines(&[
                    "DEMOSTK ; stock demo",
                    "ISSUE(ITEM,QTY) ; take QTY out of stock",
                    " quit",
                ])))
                .mount(&server)
                .await;
            // The Atelier search must not be asked: it would answer zero matches.
            Mock::given(path_regex(r"/action/search"))
                .respond_with(ResponseTemplate::new(200).set_body_json(lines(&[])))
                .expect(0)
                .mount(&server)
                .await;
            server
        }

        async fn search(server: &MockServer, args: serde_json::Value) -> serde_json::Value {
            let iris = IrisConnection::new(
                server.uri(),
                "USER",
                "_SYSTEM",
                "SYS",
                DiscoverySource::ExplicitFlag,
            );
            let client = reqwest::Client::new();
            let p: SearchParams = serde_json::from_value(args).unwrap();
            let store = Arc::new(Mutex::new(log_store::LogStore::new(50, 600)));
            let r = handle_iris_search(&iris, &client, p, store).await.unwrap();
            let text = r.content[0].as_text().unwrap().text.clone();
            serde_json::from_str(&text).unwrap()
        }

        #[tokio::test]
        async fn a_regex_matches_inside_a_line() {
            let server = iris_with_demostk().await;
            let v = search(
                &server,
                serde_json::json!({"query": "ISS.E", "regex": true, "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["total_found"], 1, "{v}");
            assert_eq!(
                v["documents_searched"], 1,
                "OTHER.mac and %DEMOSYS.mac are out: {v}"
            );
            assert_eq!(v["results"][0]["document"], "DEMOSTK.mac", "{v}");
            assert_eq!(v["results"][0]["line"], 2, "{v}");
            assert_eq!(v["limit_reached"], false, "{v}");
        }

        #[tokio::test]
        async fn case_follows_case_sensitive() {
            let server = iris_with_demostk().await;
            let v = search(
                &server,
                serde_json::json!({"query": "iss.e", "regex": true, "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["total_found"], 1, "insensitive by default: {v}");
            let v = search(
                &server,
                serde_json::json!({"query": "iss.e", "regex": true, "case_sensitive": true,
                                   "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["success"], true, "{v}");
            assert_eq!(v["total_found"], 0, "{v}");
            assert_eq!(
                v["documents_searched"], 1,
                "a zero over a document that was read: {v}"
            );
        }

        #[tokio::test]
        async fn an_unreadable_listing_is_a_refusal_not_zero_matches() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/docnames/RTN/mac"))
                .respond_with(ResponseTemplate::new(500))
                .mount(&server)
                .await;
            let v = search(
                &server,
                serde_json::json!({"query": "ISS.E", "regex": true, "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["error_code"], "LISTING_UNAVAILABLE", "{v}");
            assert!(v.get("total_found").is_none(), "{v}");
        }

        /// A listed document with no source (404) is named and skipped; the rest is searched.
        #[tokio::test]
        async fn a_document_without_source_is_named_not_dropped() {
            let server = iris_with_demostk().await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/docnames/RTN/mac"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": []}, "console": [],
                    "result": {"content": [{"name": "DEMOSTK.mac"}, {"name": "DEMODEPL.mac"}]}
                })))
                .with_priority(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/doc/DEMODEPL.mac"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            let v = search(
                &server,
                serde_json::json!({"query": "ISS.E", "regex": true, "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["total_found"], 1, "{v}");
            assert_eq!(v["documents_searched"], 1, "{v}");
            assert_eq!(
                v["documents_without_source"],
                serde_json::json!(["DEMODEPL.mac"]),
                "{v}"
            );
        }

        /// A listing that refuses `?filter=` is read unfiltered.
        #[tokio::test]
        async fn a_listing_that_refuses_the_filter_is_read_unfiltered() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/docnames/RTN/mac"))
                .and(wiremock::matchers::query_param("filter", "DEMO"))
                .respond_with(ResponseTemplate::new(400))
                .with_priority(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/docnames/RTN/mac"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": []}, "console": [],
                    "result": {"content": [{"name": "DEMOSTK.mac"}, {"name": "OTHER.mac"}]}
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/atelier/v1/USER/doc/DEMOSTK.mac"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(lines(&["ISSUE(ITEM,QTY) ;"])),
                )
                .mount(&server)
                .await;
            let v = search(
                &server,
                serde_json::json!({"query": "ISS.E", "regex": true, "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["total_found"], 1, "{v}");
            assert_eq!(v["documents_searched"], 1, "{v}");
        }

        #[tokio::test]
        async fn an_invalid_regex_is_refused() {
            let server = MockServer::start().await;
            let v = search(
                &server,
                serde_json::json!({"query": "ISSUE(", "regex": true, "documents": ["DEMO*.mac"]}),
            )
            .await;
            assert_eq!(v["error_code"], "INVALID_PARAM", "{v}");
        }

        /// #473: an unknown category is refused (it went into the query string raw), and so is a
        /// cap outside 1..10000.
        #[tokio::test]
        async fn a_category_or_cap_out_of_range_is_refused() {
            let server = MockServer::start().await;
            let v = search(
                &server,
                serde_json::json!({"query": "x", "category": "CLS&sys=true", "documents": ["A*.cls"]}),
            )
            .await;
            assert_eq!(v["error_code"], "INVALID_PARAM", "{v}");
            for bad in [0, 10_001] {
                let v = search(
                    &server,
                    serde_json::json!({"query": "x", "max_results": bad, "documents": ["A*.cls"]}),
                )
                .await;
                assert_eq!(v["error_code"], "INVALID_PARAM", "max_results={bad}: {v}");
            }
        }

        /// #473: the cap reaches Atelier as `max`, and a full page says it may be cut short.
        #[tokio::test]
        async fn the_cap_goes_to_atelier_and_a_full_page_says_so() {
            let server = MockServer::start().await;
            let hit =
                |d: &str| serde_json::json!({"doc": d, "matches": [{"text": "x", "line": 1}]});
            Mock::given(method("GET"))
                .and(path_regex(r"/action/search$"))
                .and(wiremock::matchers::query_param("max", "2"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "status": {"errors": []}, "console": [],
                    "result": [hit("A.cls"), hit("B.cls")]
                })))
                .mount(&server)
                .await;
            let v = search(
                &server,
                serde_json::json!({"query": "x", "max_results": 2, "documents": ["*.cls"]}),
            )
            .await;
            assert_eq!(v["total_found"], 2, "{v}");
            assert_eq!(v["limit_reached"], true, "{v}");
            assert!(
                v["warning"].as_str().unwrap().contains("max_results=2"),
                "{v}"
            );

            let v = search(
                &server,
                serde_json::json!({"query": "ISS.E", "regex": true, "limit": 5, "documents": ["DEMO*.mac"]}),
            )
            .await;
            // The regex path takes the same cap, under its alias too.
            assert_eq!(
                v["error_code"], "LISTING_UNAVAILABLE",
                "nothing mounted: {v}"
            );
        }

        #[test]
        fn scope_patterns_select_whole_names() {
            let re = scope_regex("DEMO*.mac");
            assert!(re.is_match("DEMOSTK.mac") && re.is_match("demostk.MAC"));
            assert!(!re.is_match("XDEMOSTK.mac") && !re.is_match("DEMOSTK.int"));
            assert!(scope_regex("My.Pkg.*.cls").is_match("My.Pkg.Sub.A.cls"));
            assert!(
                !scope_regex("My.Pkg.*.cls").is_match("MyXPkg.A.cls"),
                "dots are literal"
            );
            assert_eq!(regex_listings("DEMO*.mac", "ALL"), vec!["RTN/mac"]);
            assert_eq!(regex_listings("DEMO*.INC", "ALL"), vec!["RTN/inc"]);
            assert_eq!(regex_listings("My.Pkg.*", "CLS"), vec!["CLS"]);
            assert_eq!(regex_listings("My.Pkg.*", "ALL").len(), 4);
        }
    }

    // ── SearchParams serde ────────────────────────────────────────────────────
    #[test]
    fn test_search_params_minimal() {
        let p: SearchParams =
            serde_json::from_str(r#"{"query":"test","namespace":"USER"}"#).unwrap();
        assert_eq!(p.query, "test");
    }

    #[test]
    fn test_search_params_namespace_optional_field() {
        // Explicit namespace is kept; omitted resolves to the connection
        // namespace at call time (issue #15).
        let result: Result<SearchParams, _> =
            serde_json::from_str(r#"{"query":"x","namespace":"MYNS"}"#);
        assert!(result.is_ok());
        assert_eq!(result.unwrap().namespace.as_deref(), Some("MYNS"));
        let omitted: SearchParams = serde_json::from_str(r#"{"query":"x"}"#).unwrap();
        assert_eq!(omitted.namespace, None);
    }

    // ── resolve_files (issue #17: scope must reach the query) ─────────────────
    #[test]
    fn resolve_files_joins_scopes() {
        assert_eq!(
            resolve_files(&["A.*.cls".into(), "B.*.mac".into()]).as_deref(),
            Some("A.*.cls,B.*.mac")
        );
        assert_eq!(
            resolve_files(&["Pkg.**.cls".into()]).as_deref(),
            Some("Pkg.**.cls")
        );
    }

    #[test]
    fn resolve_files_empty_means_no_scope() {
        assert_eq!(resolve_files(&[]), None);
    }

    // ── flatten_results (issue #17: v8 array + matches[] shapes) ──────────────
    #[test]
    fn flatten_handles_legacy_content_shape() {
        let body = serde_json::json!({"result": {"content": [
            {"doc": "A.cls", "atLine": 3, "member": "M", "text": "hit"}
        ]}});
        let r = flatten_results(&body);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["document"], "A.cls");
        assert_eq!(r[0]["line"], 3);
        assert_eq!(r[0]["content"], "hit");
    }

    #[test]
    fn flatten_handles_v8_result_array_with_nested_matches() {
        let body = serde_json::json!({"result": [
            {"doc": "A.cls", "matches": [
                {"text": "one", "line": 1, "member": "X"},
                {"text": "two", "line": 9, "member": "Y"}
            ]},
            {"doc": "B.cls", "matches": [{"text": "three", "atLine": 5}]}
        ]});
        let r = flatten_results(&body);
        // one result per MATCH (3), not per document (2)
        assert_eq!(r.len(), 3);
        assert_eq!(r[0]["document"], "A.cls");
        assert_eq!(r[1]["line"], 9);
        assert_eq!(r[2]["document"], "B.cls");
        assert_eq!(
            r[2]["line"], 5,
            "atLine must be tolerated in nested matches"
        );
    }

    #[test]
    fn flatten_empty_body_is_empty() {
        assert!(flatten_results(&serde_json::json!({})).is_empty());
        assert!(flatten_results(&serde_json::json!({"result": {}})).is_empty());
    }
}

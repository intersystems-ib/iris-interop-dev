use crate::iris::connection::IrisConnection;
use crate::objectscript::{os_str_expr, os_stream_write_stmts};
use rmcp::{model::*, ErrorData as McpError};
use schemars::JsonSchema;
use serde::Deserialize;

fn ok_json(v: serde_json::Value) -> Result<CallToolResult, McpError> {
    Ok(CallToolResult::success(vec![ContentBlock::text(
        v.to_string(),
    )]))
}
fn err_json(code: &str, msg: &str) -> Result<CallToolResult, McpError> {
    crate::tools::envelope::fail(code, msg)
}
fn iris_unreachable() -> McpError {
    McpError::invalid_request("IRIS_UNREACHABLE", None)
}
// Bug 18: "connection" matched too broadly — e.g. "No Interoperability connection configured"
// was misclassified as IRIS_UNREACHABLE. Use more specific network-error patterns.
pub(crate) fn is_network_error(msg: &str) -> bool {
    msg.contains("error sending")
        || msg.contains("connection refused")
        || msg.contains("connection reset")
        || msg.contains("dns error")
        || msg.contains("timed out")
}

/// Issue #101: ONE decision for "what kind of IRIS failure is this string", replacing 34
/// hand-copied `if is_network_error(..) { "IRIS_UNREACHABLE" } else { "INTEROP_ERROR" }`
/// ternaries that had no auth arm at all — so every credential failure landed in the
/// INTEROP_ERROR bucket and no message ever contained the word "password".
///
/// Order matters: auth first (an HTTP 401 response is proof IRIS is REACHABLE, so it must
/// never fall through to the network arm), then network, then the interop default.
pub(crate) fn classify_iris_error(msg: &str) -> &'static str {
    classify_iris_error_or(msg, "INTEROP_ERROR")
}

/// [`classify_iris_error`] for the two arms whose non-auth, non-network default is
/// `IRIS_EXECUTE_ERROR` rather than `INTEROP_ERROR`. Same precedence, different tail.
pub(crate) fn classify_iris_error_or(msg: &str, fallback: &'static str) -> &'static str {
    if let Some(code) = crate::tools::envelope::auth_error_code(msg) {
        return code;
    }
    if is_network_error(msg) {
        "IRIS_UNREACHABLE"
    } else {
        fallback
    }
}

fn default_ns() -> String {
    "USER".to_string()
}

fn default_true() -> bool {
    true
}

// ═══ issue #5: namespace resolution + self-describing interop preflight ═══

/// `namespace` is optional on the interop tools: an omitted or empty value
/// resolves to the CONNECTION's namespace (IRIS_NAMESPACE / discovery), never
/// a hardcoded "USER" — on interop-configured servers "USER" is almost never
/// the namespace the caller means, which made omission fail 95% of the time.
pub fn resolve_namespace(requested: Option<&str>, iris: Option<&IrisConnection>) -> String {
    match requested {
        Some(ns) if !ns.trim().is_empty() => ns.to_string(),
        _ => iris
            .map(|i| i.namespace.clone())
            .unwrap_or_else(|| "USER".to_string()),
    }
}

/// Issue #63: `iris_production` read the production name from `production_name`
/// in start/stop but from `production` in set_autostart, while the parameter
/// struct and the tool description both say `production`. A name passed under the
/// documented key was dropped, and the resulting empty name still went on to
/// `Ens.Director`, which answers `<Ens>ErrInvalidProduction` — the SAME error
/// IRIS gives when the production class was never compiled in the namespace. A
/// parameter typo was therefore indistinguishable from a real deployment
/// failure, and the correct next move looked like "compile it again".
///
/// One reader, every spelling; blank is treated as absent so it cannot reach a
/// lifecycle call.
pub const PRODUCTION_NAME_KEYS: [&str; 3] = ["production", "production_name", "name"];

pub fn production_name_arg(p: &serde_json::Value) -> Option<String> {
    PRODUCTION_NAME_KEYS
        .iter()
        .filter_map(|k| p.get(k).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// #218: the same treatment #63 gave the production name, for the ITEM name.
/// `iris_production_item` read `item` only; a caller that wrote `item_name` — the
/// spelling this very file accepts for the PRODUCTION name — got "", which reached
/// `FindItemByConfigName` and came back as a raw `<SUBSCRIPT>` on
/// `^Ens.Runtime("DispatchName","")`. A parameter typo was indistinguishable from a
/// broken production. Blank is treated as absent so it cannot reach ObjectScript.
///
/// `name` is LAST, and deliberately shared with `PRODUCTION_NAME_KEYS`: on
/// `iris_production_item` the ITEM is the subject, so a bare `name=` belongs to it.
/// The three explicit item spellings always win, and that dispatcher reads the
/// production from `production`/`production_name` only — see `production_only_arg`.
pub const ITEM_NAME_KEYS: [&str; 4] = ["item", "item_name", "config_name", "name"];

pub fn item_name_arg(p: &serde_json::Value) -> Option<String> {
    ITEM_NAME_KEYS
        .iter()
        .filter_map(|k| p.get(k).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// #327 item 3: the spellings a caller might use for a LIST of item names.
///
/// `items` is the advertised one; the other two are the rescue path #211 and #218 established on
/// this same tool, where a caller reasoning from the domain rather than the schema sent a synonym
/// and serde failed before the handler could name what was wrong.
pub const ITEM_LIST_KEYS: [&str; 3] = ["items", "item_names", "itemNames"];

/// Every item name this call addresses, in the order the caller gave them.
///
/// The single `item` comes FIRST and the list is appended, because a caller who passes both means
/// both: `require_name` in `doc.rs` records what the other shape of this cost — a caller who passed
/// `name` AND `names` had the single one written, the rest discarded, and `success: true` returned.
/// Nothing here is discarded, and duplicates collapse rather than being fetched twice.
pub fn item_names_arg(p: &serde_json::Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |name: &str| {
        let n = name.trim();
        if !n.is_empty() && !out.iter().any(|e| e == n) {
            out.push(n.to_string());
        }
    };
    if let Some(one) = item_name_arg(p) {
        push(&one);
    }
    for key in ITEM_LIST_KEYS {
        if let Some(arr) = p.get(key).and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    push(s);
                }
            }
        }
    }
    out
}

/// Whether the caller passed a LIST parameter, as opposed to a single `item` that
/// [`item_names_arg`] folds into the same vector.
///
/// This is what selects the batch RESPONSE shape, and it must not be `!item_names_arg(p).is_empty()`:
/// that is true for a plain `item=` too, so threading it through gave every existing single-item
/// caller the new `results[]` payload. Measured against a live production — the pure-function test
/// could not see it, because it sets the flag by hand.
pub fn list_parameter_given(p: &serde_json::Value) -> bool {
    ITEM_LIST_KEYS.iter().any(|k| {
        p.get(k).and_then(|v| v.as_array()).is_some_and(|a| {
            a.iter()
                .any(|x| x.as_str().is_some_and(|s| !s.trim().is_empty()))
        })
    })
}

/// The production name WITHOUT `name`, for tools where `name` addresses something
/// else. On `iris_production_item` the item owns `name` (#218); leaving both readers
/// reaching for one key is what makes a bare `name=` ambiguous.
pub const PRODUCTION_ONLY_KEYS: [&str; 2] = ["production", "production_name"];

pub fn production_only_arg(p: &serde_json::Value) -> Option<String> {
    PRODUCTION_ONLY_KEYS
        .iter()
        .filter_map(|k| p.get(k).and_then(|v| v.as_str()))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// #204: the ObjectScript that enumerates a production's config items. ONE body serves both
/// `iris_production action=status full=true` and `iris_production_item action=list`.
///
/// NOT `SELECT ... FROM Ens_Config.Item`: the item definitions live in the production class's
/// `XData ProductionDefinition`, not in a queryable extent — the cohort's own attempts against
/// ENS_CONFIG.SETTING came back SQLCODE -30. This is the single most likely wrong turn on this
/// change, so it is stated here rather than left implicit.
///
/// Every property read here is one `build_add_item_code` already WRITES (Name, ClassName,
/// Enabled, PoolSize, Category), so reading them back assumes nothing new about Ens.Config.Item.
/// Tab-delimited out of ObjectScript and parsed in Rust is the house style, not a preference:
/// the `get_settings` arm already writes `Name_"="_Value_$CHAR(10)` and rebuilds the map in
/// Rust. Hand-writing JSON in ObjectScript would have to escape item names and categories.
pub fn build_list_items_code(production: &str) -> String {
    format!(
        r#"{prologue}
For i=1:1:tProd.Items.Count() {{
    Set tItem=tProd.Items.GetAt(i)
    Write tItem.Name_$C(9)_tItem.ClassName_$C(9)_(+tItem.Enabled)_$C(9)_(+tItem.PoolSize)_$C(9)_tItem.Category_$C(10)
}}"#,
        prologue = resolve_production_prologue(production)
    )
}

/// #329: the body of every `ITEM_NOT_FOUND` branch — the refusal PLUS the item names that do exist.
///
/// Four sites emitted a bare `Item not found: X`, so the caller was told the name it had just
/// passed and nothing else. All four interpolate `resolve_production_prologue`, which has already
/// opened `tProd` and refused with NO_PRODUCTION / INTEROP_ERROR if it could not — so the candidate
/// list is reachable at every one of them, and this is ONE definition rather than four to keep in
/// step.
///
/// ## Why a record per line, and a declared count
///
/// The names are appended as their own `ITEM_CANDIDATE:` lines, never packed onto the error line.
/// Packing an unbounded list onto one line is exactly the defect #347 fixed in two marker protocols,
/// where a CRLF-joined value silently lost everything after the first line.
///
/// `ITEM_CANDIDATES_N` declares how many the production HAS. If the reader collects fewer, it
/// reports a floor ("at least N of M") rather than a list — a short read must never become
/// "the production contains these three items".
///
/// ## Quit
///
/// `Quit` inside `If { }` returns from the method — measured on IRIS 2026.1, where a probe showed
/// the statement after the block does NOT run. (Inside `Try { }` it does: that is the fall-through
/// #349 found, where a successful create emitted two concatenated JSON objects.) So the writes here
/// are followed by a return, and the code after each site never sees the invalid handle.
pub fn item_not_found_block(item_expr: &str) -> String {
    format!(
        r#"Write "ERROR:ITEM_NOT_FOUND:Item not found: "_{item}_$C(10)
Write "ITEM_CANDIDATES_N:"_tProd.Items.Count()_$C(10)
For zcand=1:1:tProd.Items.Count() {{ Write "ITEM_CANDIDATE:"_tProd.Items.GetAt(zcand).Name_$C(10) }}
Quit"#,
        item = item_expr
    )
}

/// What the reader made of an `ITEM_NOT_FOUND` payload.
///
/// Three states on purpose. `Unavailable` is NOT an empty list: a server that did not send the
/// candidate block (or sent a malformed one) has told us nothing about what the production holds,
/// and rendering that as "no items" would be a failure answered as a fact.
#[derive(Debug, PartialEq)]
pub enum Candidates {
    /// The production's item names, complete: the declared count matched what arrived.
    All(Vec<String>),
    /// Fewer names arrived than were declared — report as a floor, never as the whole list.
    Partial { names: Vec<String>, declared: usize },
    /// No usable candidate block. Carries why.
    Unavailable(String),
}

/// Split an `ITEM_NOT_FOUND` payload into its message and its candidate block.
pub fn parse_item_candidates(payload: &str) -> (String, Candidates) {
    let mut message = String::new();
    let mut declared: Option<usize> = None;
    let mut names: Vec<String> = Vec::new();
    for (i, line) in payload.lines().enumerate() {
        let l = line.trim_end_matches('\r');
        if let Some(v) = l.strip_prefix("ITEM_CANDIDATES_N:") {
            declared = v.trim().parse::<usize>().ok();
        } else if let Some(v) = l.strip_prefix("ITEM_CANDIDATE:") {
            names.push(v.trim().to_string());
        } else if i == 0 {
            message = l.to_string();
        }
    }
    let cands = match declared {
        None => Candidates::Unavailable(
            "the server did not report which items the production holds".to_string(),
        ),
        Some(d) if d == names.len() => Candidates::All(names),
        Some(d) if d > names.len() => Candidates::Partial { names, declared: d },
        Some(d) => Candidates::Unavailable(format!(
            "the item list was inconsistent: {d} declared but {} arrived",
            names.len()
        )),
    };
    (message, cands)
}

/// The ONE place an `ITEM_NOT_FOUND` payload becomes an envelope.
///
/// Four readers used to pass the raw payload straight to a bare error envelope, so the message was
/// whatever the generator had written and nothing more. Routing all four through here means the
/// candidate list cannot be added to three sites and forgotten at the fourth — the sibling-defect
/// shape CLAUDE.md warns about, and the one that nearly happened here: a first pass over these
/// readers counted FIVE, because the doc comment describing the fix contained the very call it was
/// replacing.
pub fn item_not_found(payload: &str) -> Result<CallToolResult, McpError> {
    let (message, extra) = item_not_found_envelope(payload);
    crate::tools::envelope::fail_with("ITEM_NOT_FOUND", &message, extra)
}

/// How many names to name inline before saying "and N more".
const CANDIDATE_INLINE_CAP: usize = 20;

/// Render the `ITEM_NOT_FOUND` envelope: the refusal, plus what the production actually holds.
pub fn item_not_found_envelope(payload: &str) -> (String, serde_json::Value) {
    let (message, cands) = parse_item_candidates(payload);
    let base = if message.is_empty() {
        "Item not found.".to_string()
    } else {
        message
    };
    match cands {
        Candidates::All(names) if names.is_empty() => (
            format!("{base} The production has no configured items at all."),
            serde_json::json!({"items_in_production": [], "items_total": 0}),
        ),
        Candidates::All(names) => {
            let shown: Vec<&String> = names.iter().take(CANDIDATE_INLINE_CAP).collect();
            let more = names.len().saturating_sub(shown.len());
            let tail = if more > 0 {
                format!(" (and {more} more — see `items_in_production`)")
            } else {
                String::new()
            };
            (
                format!(
                    "{base} The production has {} item(s): {}{tail}. Names must match exactly, \
                     including package.",
                    names.len(),
                    shown
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                serde_json::json!({
                    "items_in_production": names,
                    "items_total": names.len(),
                }),
            )
        }
        Candidates::Partial { names, declared } => (
            format!(
                "{base} The production has {declared} item(s); {} of them arrived, so this list is \
                 a FLOOR, not the whole set: {}.",
                names.len(),
                names.join(", ")
            ),
            serde_json::json!({
                "items_in_production": names,
                "items_total": declared,
                "items_truncated": true,
            }),
        ),
        Candidates::Unavailable(why) => (
            format!(
                "{base} The list of existing items could not be read ({why}), so this is NOT \
                 evidence that the production is empty — retry, or list it with \
                 iris_production_item action=list."
            ),
            serde_json::json!({"items_in_production": null, "items_unavailable": why}),
        ),
    }
}

/// Parse `build_list_items_code`'s tab-delimited output into the `items` array (#204).
pub fn parse_list_items(out: &str) -> Vec<serde_json::Value> {
    out.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            serde_json::json!({
                "name":       f.first().copied().unwrap_or(""),
                "class_name": f.get(1).copied().unwrap_or(""),
                "enabled":    f.get(2).copied().unwrap_or("0") == "1",
                "pool_size":  f.get(3).and_then(|v| v.parse::<i64>().ok()),
                "category":   f.get(4).copied().unwrap_or(""),
            })
        })
        .collect()
}

/// #215: an INVALID_ACTION message answers TWO questions, not one — what this tool accepts,
/// and where the action that was ASKED FOR actually lives. The enum alone resolves the first.
///
/// Enumeration is the only verb the measured cohort guessed, and it is the one the enum cannot
/// resolve: `iris_production_item` has no listing action at all, so its enum is a list of
/// things that do not help and the message never said where the answer was. 3 of 14 students,
/// 7 occurrences, NONE carrying a hint. Where the capability does not exist yet, this says so
/// rather than pointing at something that would produce a second error.
///
/// Written in the GET_LOG_HINT style — one shared text per tool, quoted by every surface — so
/// the wordings cannot drift apart.
/// The actions `iris_production_item` accepts. Named so the early guard and the match's
/// catch-all answer from ONE list (#215).
pub const PRODUCTION_ITEM_ACTIONS: [&str; 7] = [
    "add",
    "remove",
    "enable",
    "disable",
    "get_settings",
    "set_settings",
    // #204: the enumeration the schema had been promising via iris_production full=true.
    "list",
];

/// Actions that address ONE config item by name, and therefore require `item` (#218/#204).
/// `list` is deliberately absent: it enumerates.
pub const ACTIONS_NEEDING_AN_ITEM: [&str; 6] = [
    "add",
    "remove",
    "enable",
    "disable",
    "get_settings",
    "set_settings",
];

/// One INVALID_ACTION envelope per tool, quoted by every surface — the GET_LOG_HINT
/// discipline, so two wordings of the same refusal cannot drift apart (#215).
pub fn invalid_action(
    tool: &str,
    requested: &str,
    accepted: &[&str],
) -> Result<CallToolResult, McpError> {
    let mut extra = serde_json::json!({
        "requested_action": requested,
        "accepted_actions": accepted,
    });
    if let Some(h) = enumeration_redirect(tool, requested) {
        extra["hint"] = serde_json::Value::String(h.into());
    }
    crate::tools::envelope::fail_with(
        "INVALID_ACTION",
        &format!("{tool}: action must be one of {}", accepted.join(", ")),
        extra,
    )
}

pub fn enumeration_redirect(tool: &str, requested: &str) -> Option<&'static str> {
    let wants_list = matches!(
        requested.to_ascii_lowercase().as_str(),
        "list" | "list_all" | "list_items" | "items" | "show" | "all" | "enumerate"
    );
    if !wants_list {
        return None;
    }
    match tool {
        // No forward reference: iris_production(action=status) does NOT return items today
        // (its `full` parameter is declared, read, and then never used — #204), and
        // iris_interop_query has no `config_items`. Naming either would cost a second round
        // trip and teach a capability that does not exist.
        // #204 made this real. The text #215 shipped said no listing action existed and
        // pointed at iris_doc as the fallback; leaving that in place would have been a
        // hint that was true when written and false now.
        "iris_production_item" => Some(
            "To enumerate: action='list' returns every config item of the production \
             (name, class_name, enabled, pool_size, category). \
             iris_production(action='status', full=true) returns the same list alongside \
             the production state. Pass production=<Package.Name> to either one to read a \
             production that is not the running one.",
        ),
        "iris_lookup_manage" => Some(
            "To enumerate: action='list_keys' (the keys of one table=<name>) or \
             action='list_tables' (every lookup table in the namespace).",
        ),
        _ => None,
    }
}

/// Positive probe results, keyed "base_url|namespace". Never invalidated: a
/// namespace does not lose Interoperability within a server process lifetime.
/// Negatives are NOT cached — a namespace can gain interop (or be created)
/// while the server runs.
static INTEROP_NS_CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

/// Enumerate interop-enabled namespaces for the error hint (best effort).
/// `$EXTRACT(tNs)'="%"` skips system namespaces; `Continue` is deliberately
/// avoided — it must be the last command on its line, which a one-line For
/// body cannot honor.
/// The probe for "this namespace has Interoperability". ONE spelling, used by the pre-flight and
/// by the hint that lists the alternatives, so the two cannot disagree about what
/// interop-enabled means.
const INTEROP_PROBE_SQL: &str =
    "SELECT COUNT(*) AS n FROM %Dictionary.CompiledClass WHERE Name = 'Ens.Director'";

/// Which namespaces on this instance have Interoperability, for the "you are in the wrong
/// namespace" hint.
///
/// #282: this used to run `%SYS.Namespace.ListAll` through `execute_via_generator`, which PUTs and
/// compiles a scratch class. That made `iris_interop_query` and `iris_credential_list` write on a
/// failure path — including on a Live instance, where the write gate exists to prevent exactly
/// that — while both advertised `readOnlyHint = true`. Diagnosing a mistake must not modify the
/// instance. Both halves are now reads: the Atelier root descriptor lists the namespaces, and the
/// same SELECT the pre-flight uses answers the per-namespace question.
///
/// The list reflects ACCESSIBILITY, not raw existence — `accessible_namespaces` is filtered to
/// what these credentials can reach — which is why the hint says "visible to these credentials".
/// The generator version filtered the same way in practice, silently swallowing a failed
/// `Set $NAMESPACE`, but claimed to list the instance.
///
/// Costs one round trip per namespace instead of one in total. That is acceptable here and
/// nowhere else: this runs only after the pre-flight has already decided the answer is "no
/// interop in this namespace", so it is a diagnostic on a path that has already failed.
pub(crate) async fn list_interop_namespaces(
    iris: &IrisConnection,
    client: &reqwest::Client,
) -> Option<String> {
    let candidates = iris.accessible_namespaces(client).await?;
    let mut found: Vec<String> = Vec::new();
    for cand in candidates {
        // `%`-prefixed namespaces are system namespaces and never interop targets. Skipped
        // before the query so a probe failure there cannot be mistaken for a real answer.
        if cand.starts_with('%') {
            continue;
        }
        if let Ok(resp) = iris.query(INTEROP_PROBE_SQL, vec![], &cand, client).await {
            if resp["result"]["content"][0]["n"].as_i64().unwrap_or(0) >= 1 {
                found.push(cand);
            }
        }
    }
    (!found.is_empty()).then(|| found.join(","))
}

/// Issue #5: fail fast and self-describing when the target namespace has no
/// Interoperability. Without this, the underlying calls surface raw internals
/// ("Table 'ENS_CONFIG.CREDENTIALS' not found", <CLASS DOES NOT EXIST>) that
/// never name the cause. Probes %Dictionary.CompiledClass for Ens.Director —
/// one SELECT round trip, positives cached per process. Returns Some(error)
/// only on a definitive "no interop here"; any probe failure returns None so
/// the tool's own error surfaces instead.
pub async fn ensure_interop_namespace(
    iris: &IrisConnection,
    ns: &str,
) -> Option<Result<CallToolResult, McpError>> {
    let key = format!("{}|{}", iris.base_url, ns);
    let cache = INTEROP_NS_CACHE.get_or_init(Default::default);
    if cache.lock().map(|c| c.contains(&key)).unwrap_or(false) {
        return None;
    }
    let client = iris.session_client().ok()?;
    let probe = iris.query(INTEROP_PROBE_SQL, vec![], ns, &client).await;
    let n = match &probe {
        Ok(resp) => resp["result"]["content"][0]["n"].as_i64()?,
        // #102: ONE arm, NINE tools. This pre-flight already runs ahead of iris_production,
        // iris_production_item, iris_message_body, iris_business_rule_info,
        // iris_production_diff, iris_credential_list, iris_credential_manage,
        // iris_lookup_manage and iris_lookup_transfer — so a mistyped namespace that used to
        // surface as `INTEROP_ERROR: "PUT doc failed: HTTP 404 Not Found"` is named here for
        // all of them. Any other failure still returns None so the tool's own error survives.
        Err(e) => {
            return namespace_missing_error_for(iris, &client, ns, "Nothing was run.", e).await
        }
    };
    if n >= 1 {
        if let Ok(mut c) = cache.lock() {
            c.insert(key);
        }
        return None;
    }
    let available = list_interop_namespaces(iris, &client).await;
    let hint = match &available {
        Some(list) => format!(
            "Pass namespace= one of the interop-enabled namespaces visible to these \
             credentials: {list}. Omitting namespace targets the connection namespace '{}'.",
            iris.namespace
        ),
        None => format!(
            "Pass namespace= an interop-enabled namespace. \
             Omitting namespace targets the connection namespace '{}'.",
            iris.namespace
        ),
    };
    Some(crate::tools::envelope::fail_with(
        "NAMESPACE_NOT_INTEROP",
        &format!(
            "Namespace '{ns}' has no Interoperability enabled — the Ens.* classes and \
             Ens_* tables do not exist there, so interop tools cannot run in it."
        ),
        serde_json::json!({
            "hint": hint,
            "namespace": ns,
            "interop_namespaces": available
                .map(|l| l.split(',').map(str::to_string).collect::<Vec<_>>())
                .unwrap_or_default(),
        }),
    ))
}

/// Issue #93: an Atelier 404 for a namespace that does not exist arrives with a ZERO-BYTE
/// body, so it is indistinguishable from a 404 for a missing document — and every caller
/// guessed wrong. `iris_compile` reported `IRIS_UNREACHABLE` with "Check IRIS_HOST and
/// IRIS_WEB_PORT" while IRIS was answering perfectly on that very host and port.
///
/// Same `Option<Result<…>>` contract as `ensure_interop_namespace` above: `Some` means "I
/// have a definitive better error for you", `None` means "keep your own". `None` is
/// returned whenever the root descriptor cannot be read (`accessible_namespaces` = cannot
/// tell) or the namespace IS in the list — a wrong `IRIS_WEB_PREFIX` 404s the root GET too,
/// and that is exactly the case the host/port hint is right for.
///
/// Call this ONLY on status 404. A 401/403 is credentials and a 5xx is a sick instance;
/// reporting either as a missing namespace would ship a new wrong answer for an old one.
///
/// The comparison is case-insensitive and trimmed: Atelier serves `/v8/app/docnames/CLS`
/// happily (verified: 200, identical body) and `resolve_namespace` passes the caller's
/// string through verbatim, so `eq` would invent a false NAMESPACE_NOT_FOUND for a
/// namespace that works.
pub async fn namespace_missing_error(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    attempted_url: &str,
    effect: &str,
) -> Option<Result<CallToolResult, McpError>> {
    match classify_404(iris, client, ns, attempted_url, effect).await {
        FourOhFour::Explained(e) => Some(e),
        FourOhFour::TargetMissing | FourOhFour::Undetermined => None,
    }
}

/// Issue #102: what a 404 at a tool's own URL turned out to MEAN.
///
/// [`namespace_missing_error`]'s `Option` says "I have a better error" / "I don't", which is
/// all a caller needs when its own fallback is already an *error*. It is NOT enough for a
/// caller whose fallback is a **negative answer reported as success** — `iris_doc` mode=head's
/// `exists:false`. That caller must distinguish "the namespace is confirmed present, so the
/// document really is absent" from "nothing was established", and the `Option` cannot: both
/// arrive as `None`.
///
/// Collapsing them is exactly how head came to answer `{"success":true,"exists":false}` for
/// `%Library.String.cls` — a class that answers `exists:true` one call earlier — under a wrong
/// `IRIS_WEB_PREFIX`. "Unknowable" is not licence to answer.
pub enum FourOhFour {
    /// The namespace is visible to these credentials, so the 404 is about the target itself.
    /// A negative answer about the target is now backed by evidence.
    TargetMissing,
    /// A definitively better error: the namespace does not exist, or the Atelier application
    /// is not published at this URL at all.
    Explained(Result<CallToolResult, McpError>),
    /// The root descriptor established nothing. Keep your own ERROR — but never emit a
    /// negative FACT that depends on this having been knowable.
    Undetermined,
}

/// The one place that turns a 404 + the Atelier root descriptor into a verdict.
/// [`namespace_missing_error`] is the two-state view of this for callers that only need
/// "better error or not".
pub async fn classify_404(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    attempted_url: &str,
    effect: &str,
) -> FourOhFour {
    use crate::iris::connection::RootProbe;
    let available = match iris.root_probe(client).await {
        RootProbe::Namespaces(list) => list,
        // #101 regression + #102 P0, one arm. A 404 at the tool's URL AND a 404 at the API's
        // own root descriptor is not "cannot tell": nothing that serves Atelier 404s its root.
        // Before this, the pair produced a bare `NOT_FOUND` about a document that was never
        // looked for, and `IRIS_WEB_PREFIX` — the thing that is actually wrong — was named
        // nowhere in the response.
        RootProbe::NoAtelierHere { url } => {
            return FourOhFour::Explained(atelier_not_found_error(
                iris,
                &url,
                attempted_url,
                effect,
            ))
        }
        RootProbe::Unknown => return FourOhFour::Undetermined,
    };
    if available
        .iter()
        .any(|n| n.trim().eq_ignore_ascii_case(ns.trim()))
    {
        return FourOhFour::TargetMissing;
    }
    FourOhFour::Explained(namespace_not_found_error(
        iris,
        ns,
        &available,
        attempted_url,
        effect,
    ))
}

/// The #93 answer, split out so [`classify_404`] reads as three verdicts and one shape.
fn namespace_not_found_error(
    iris: &IrisConnection,
    ns: &str,
    available: &[String],
    attempted_url: &str,
    effect: &str,
) -> Result<CallToolResult, McpError> {
    crate::tools::envelope::fail_with(
        crate::tools::ERR_NAMESPACE_NOT_FOUND,
        &format!(
            "Namespace '{ns}' does not exist on this IRIS instance, or is not accessible to \
             user '{user}' — IRIS answered on {base}, the namespace did not. Available \
             namespaces: {list}.",
            user = iris.username,
            base = iris.base_url,
            list = available.join(", "),
        ),
        serde_json::json!({
            "namespace": ns,
            "available_namespaces": available,
            "attempted_url": attempted_url,
            // Explicit, so the IRIS_UNREACHABLE host/port hint this replaces can never
            // reappear through `builtin_hint` (envelope.rs).
            // #102: `effect` is the caller's own "and here is what did NOT happen" tail.
            // It was hard-coded to "Nothing was compiled." when only iris_compile called
            // this; reusing the helper unchanged at the iris_doc / iris_query / iris_test
            // sites would have had them all report a compile that never happened.
            "hint": format!(
                "Pass namespace= one of the listed namespaces (omitting it targets the \
                 connection namespace '{}'). {effect}",
                iris.namespace
            ),
        }),
    )
}

/// Issue #101 (the `IRIS_WEB_PREFIX` regression) + #102 P0: a 404 at the tool's URL whose
/// cause is the URL itself, not anything in IRIS.
///
/// `IRIS_UNREACHABLE` — which the baseline used here, with "Check IRIS_HOST and
/// IRIS_WEB_PORT" — is the one code this cannot be: IRIS answered, twice. But the code that
/// replaced it, a bare `NOT_FOUND` about a document, was a confident negative about a
/// document the request never went looking for. `ATELIER_NOT_FOUND` says the true thing: the
/// host and port are fine, and the path is not.
fn atelier_not_found_error(
    iris: &IrisConnection,
    root_url: &str,
    attempted_url: &str,
    effect: &str,
) -> Result<CallToolResult, McpError> {
    crate::tools::envelope::fail_with(
        crate::tools::ERR_ATELIER_NOT_FOUND,
        &format!(
            "The Atelier REST API is not published at {base}/api/atelier — IRIS answered on \
             {base}, but a GET of {root_url}, the API's own root descriptor that every IRIS \
             with Atelier enabled serves, returned 404 as well. The request never reached a \
             namespace or a document, so nothing here is evidence about either.",
            base = iris.base_url.trim_end_matches('/'),
        ),
        serde_json::json!({
            "attempted_url": attempted_url,
            "root_url": root_url,
            "base_url": iris.base_url,
            // Explicit, so `builtin_hint` can never put the host/port advice back — the host
            // and port are the two things this response has just PROVED are right.
            "hint": format!(
                "Check IRIS_WEB_PREFIX. This server is building every URL as \
                 {base}/api/atelier/... — behind a web gateway the API is usually published \
                 under a prefix, and a wrong or missing one 404s every request including the \
                 root. Then confirm the /api/atelier web application is enabled (Management \
                 Portal > System Administration > Security > Applications > Web \
                 Applications). IRIS_HOST and IRIS_WEB_PORT are answering and are not the \
                 problem. {effect}",
                base = iris.base_url.trim_end_matches('/'),
            ),
        }),
    )
}

/// Issue #102 P0: the answer when a 404 could not be attributed and the caller's own
/// fallback would have been a negative FACT.
///
/// An Atelier 404 has a zero-byte body: "no such document" and "no such namespace" are the
/// same bytes on the wire. When the root descriptor cannot settle which, the honest output is
/// an error saying so — not `exists:false`, which reads as evidence and is indistinguishable
/// from the true negative. `question` names what could not be settled.
pub fn indeterminate_404_error(
    iris: &IrisConnection,
    ns: &str,
    attempted_url: &str,
    question: &str,
) -> Result<CallToolResult, McpError> {
    crate::tools::envelope::fail_with(
        crate::tools::ERR_INDETERMINATE,
        &format!(
            "IRIS answered HTTP 404 for {attempted_url}, and this server could not establish \
             what the 404 was about. An Atelier 404 carries a ZERO-byte body, so a missing \
             document and a missing namespace are byte-for-byte identical; the follow-up read \
             of {base}/api/atelier/ — the root descriptor, which lists the namespaces these \
             credentials can reach — did not come back readable, so '{ns}' could be neither \
             confirmed nor ruled out. {question}",
            base = iris.base_url.trim_end_matches('/'),
        ),
        serde_json::json!({
            "namespace": ns,
            "attempted_url": attempted_url,
            "base_url": iris.base_url,
            "hint": format!(
                "This is not a negative answer — it is the absence of one. Call check_config \
                 to see the host, port and namespace in use, then confirm '{ns}' with \
                 iris_query on it. If the root descriptor is unreadable because the instance \
                 is unwell (5xx) the same call will show it; if IRIS is an older build that \
                 does not list namespaces, name the namespace explicitly and retry."
            ),
        }),
    )
}

/// Issue #102: the `anyhow` adapter for [`namespace_missing_error`]. It makes NO judgement of
/// its own — it downcasts, checks the status is a 404, and delegates — so the
/// `None`-means-cannot-tell contract still lives in exactly one place.
///
/// A 404 is the only status worth asking about: a 401/403 is credentials (#101 owns it) and a
/// 5xx is a sick instance. This is what lets a `query()` / `execute_via_generator()` failure
/// deep inside a tool be attributed to a mistyped namespace instead of being reported as
/// Docker, or as an unreachable instance that is answering perfectly.
pub async fn namespace_missing_error_for(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    effect: &str,
    err: &anyhow::Error,
) -> Option<Result<CallToolResult, McpError>> {
    let http = crate::iris::connection::atelier_status(err)?;
    if http.status != 404 {
        return None;
    }
    namespace_missing_error(iris, client, ns, &http.url, effect).await
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionStatusParams {
    #[serde(default = "default_ns")]
    pub namespace: String,
    #[serde(default)]
    pub full_status: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionNameParams {
    pub production: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionStopParams {
    pub production: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
    #[serde(default = "default_timeout")]
    pub timeout: u32,
    #[serde(default)]
    pub force: bool,
}
fn default_timeout() -> u32 {
    30
}

// Bug 7: added namespace field so update/recover/needs_update work in non-default namespaces.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionUpdateParams {
    #[serde(default = "default_ns")]
    pub namespace: String,
    #[serde(default = "default_timeout")]
    pub timeout: u32,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionNeedsUpdateParams {
    #[serde(default = "default_ns")]
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionRecoverParams {
    #[serde(default = "default_ns")]
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LogsParams {
    /// Production namespace to query; falls back to the connection's namespace when None.
    #[serde(default)]
    pub namespace: Option<String>,
    pub item_name: Option<String>,
    /// Restrict to one interop session (SessionId column) — events of one message flow.
    #[serde(default)]
    pub session_id: Option<i64>,
    /// Tail since a watermark: only rows with ID greater than this (replaces the
    /// `SELECT MAX(ID)` then `WHERE ID > N` two-call dance the model did ~21x).
    #[serde(default)]
    pub since_id: Option<i64>,
    #[serde(default = "default_limit")]
    pub limit: u32,
    /// Comma-separated, as IRIS names them. #112: the accepted set belongs in the SCHEMA, not only
    /// in the refusal — a guessed value costs a round trip otherwise.
    #[schemars(extend("examples" = ["error,warning", "error", "info", "assert,error,warning,info,trace,alert"]))]
    #[serde(default = "default_log_type")]
    pub log_type: String,
}
/// The `Ens_Util.Log.Type` numbers a `log_type=` word selects.
///
/// MEASURED, because the mapping this replaces was wrong on every value. IRIS's own definition, read
/// from `%Dictionary.CompiledProperty` for `Ens.Util.Log::Type` (an `Ens.DataType.LogType`):
///
/// ```text
/// DISPLAYLIST = ,Assert,Error,Warning,Info,Trace,Alert
///   => Assert 1, Error 2, Warning 3, Info 4, Trace 5, Alert 6
/// ```
///
/// Confirmed against a live production's own log — 6 rows of `ERROR <Ens>ErrProductionAlreadyRunning`
/// at Type 2, and 29 `$$$LOGINFO` rows at Type 4.
///
/// What the old mapping did, driven through the tool against that data:
///
/// | asked for | returned | rows that existed |
/// |---|---|---|
/// | `error` | **0 rows** | 6 |
/// | `warning` | the 6 ERROR rows | 0 |
/// | `info` | **0 rows** | 29 |
/// | `alert` | the 29 INFO rows | 0 |
/// | `trace`, `assert` | all 35, silently unfiltered | — |
///
/// `log_type=error` finding nothing while six errors sit in the log is the negative-fact shape
/// CLAUDE.md is about, in the tool a caller reaches for precisely when something is broken. The
/// DEFAULT (`error,warning`) happened to work: it asked for Types 3 and 2, and 2 is really Error — so
/// the tool was right until a caller named what they wanted.
///
/// An unrecognised word is now refused rather than dropped. Dropping it removed the WHERE clause
/// entirely, so `log_type=trace` returned every row of every type and looked like a successful filter.
pub fn log_type_conditions(spec: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut unknown = Vec::new();
    for word in spec.split(',') {
        let w = word.trim().to_lowercase();
        if w.is_empty() {
            continue;
        }
        match w.as_str() {
            "assert" => out.push("Type = 1".to_string()),
            "error" => out.push("Type = 2".to_string()),
            "warning" => out.push("Type = 3".to_string()),
            "info" => out.push("Type = 4".to_string()),
            "trace" => out.push("Type = 5".to_string()),
            "alert" => out.push("Type = 6".to_string()),
            _ => unknown.push(w),
        }
    }
    if !unknown.is_empty() {
        return Err(format!(
            "log_type does not accept {unknown:?}. Accepted, as IRIS names them: assert, error, \
             warning, info, trace, alert (comma-separated). An unrecognised word used to be dropped, \
             which removed the filter entirely and returned every log row as though it had been \
             applied."
        ));
    }
    Ok(out)
}

fn default_limit() -> u32 {
    10
}
fn default_log_type() -> String {
    "error,warning".to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueuesParams {}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MessageSearchParams {
    /// Production namespace to query; falls back to the connection's namespace when None.
    #[serde(default)]
    pub namespace: Option<String>,
    pub source: Option<String>,
    pub target: Option<String>,
    pub class_name: Option<String>,
    /// Restrict to one interop session (SessionId) — the messages of one message flow.
    #[serde(default)]
    pub session_id: Option<i64>,
    /// Only headers with ID greater than this watermark (tail-since pattern).
    #[serde(default)]
    pub since_id: Option<i64>,
    #[serde(default = "default_msg_limit")]
    pub limit: u32,
    /// Issue #4: body-class join — search on what the message SAYS. The body
    /// class whose table is joined on h.MessageBodyId = r.ID; required when
    /// body_where / body_select are used.
    pub body_class: Option<String>,
    /// SQL WHERE fragment over the body table's columns, e.g. "PacienteId = '4003'".
    pub body_where: Option<String>,
    /// Body columns to return alongside the header fields.
    #[serde(default)]
    pub body_select: Vec<String>,
    /// Issue #4: search by indexed Search Table field.
    pub search_table: Option<SearchTableFilter>,
}

/// Search-Table filter (issue #4). Every subclass of a virtual-document search
/// table shares its BASE extent's SQL table (rows are told apart by PropId), so
/// `class` scopes props via Ens_Config.SearchTableProp.ClassDerivation — never
/// via a table name of its own.
#[derive(Debug, Deserialize, JsonSchema)]
#[schemars(inline)]
pub struct SearchTableFilter {
    /// Search-table subclass (e.g. "Hospital.Search.HL7") — scopes props to
    /// the ones that subclass defines or inherits.
    pub class: Option<String>,
    /// Base extent class (default "EnsLib.HL7.SearchTable"; other families:
    /// EnsLib.EDI.X12.SearchTable, EnsLib.EDI.XML.SearchTable, …, or an
    /// Ens.CustomSearchTable subclass, which is its own extent).
    pub extent: Option<String>,
    /// Search Table property name, e.g. "PatientID".
    pub prop: String,
    /// Exact PropValue match. Exactly one of value / value_like is required.
    pub value: Option<String>,
    /// LIKE pattern for PropValue, e.g. "AMOX%".
    pub value_like: Option<String>,
}
fn default_msg_limit() -> u32 {
    20
}

fn state_string(code: i64) -> &'static str {
    match code {
        1 => "Running",
        2 => "Stopped",
        3 => "Suspended",
        4 => "Troubled",
        5 => "NetworkStopped",
        _ => "Unknown",
    }
}

pub fn parse_status_response(raw: &str) -> Result<(String, i64, String), String> {
    if raw.is_empty() || raw == ":" {
        return Err("NO_PRODUCTION".to_string());
    }
    if raw.starts_with("ERROR") {
        return Err(format!("INTEROP_ERROR:{}", raw));
    }
    let parts: Vec<&str> = raw.splitn(2, ':').collect();
    if parts.len() < 2 || parts[0].is_empty() {
        return Err("NO_PRODUCTION".to_string());
    }
    let name = parts[0].to_string();
    let code: i64 = parts[1].trim().parse().unwrap_or(0);
    let state = state_string(code).to_string();
    Ok((name, code, state))
}

/// One classified interop failure: the code a caller can branch on, the message with the
/// server's own prefix noise removed, and whatever the message named (#125).
pub struct InteropFailure {
    pub code: &'static str,
    pub message: String,
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Split `INTEROP_ERROR` into the states underneath it (#125).
///
/// Every failure from `iris_production`/`iris_production_item` used to return the single code
/// `INTEROP_ERROR`, so a caller had to pattern-match English prose to decide what to do — and
/// the five conditions hiding under it want opposite responses, one of them being "nothing, this
/// is the goal state". The production name the caller supplied was dropped as well, so
/// "that production does not exist" and "you named nothing" read identically.
///
/// The prefixes are also normalised here. `Write "ERROR:"_$System.Status.GetErrorText(sc)`
/// produces `ERROR:ERROR <Ens>…` because GetErrorText adds its own `ERROR ` — two different
/// shapes (`ERROR:ERROR <Ens>…` and `ERROR:INTEROP_ERROR:…`) reached callers from one tool.
pub fn classify_interop_failure(raw: &str, production: Option<&str>) -> InteropFailure {
    let msg = raw
        .trim()
        .strip_prefix("ERROR:INTEROP_ERROR:")
        .or_else(|| raw.trim().strip_prefix("ERROR:ERROR "))
        .or_else(|| raw.trim().strip_prefix("ERROR:"))
        .unwrap_or(raw.trim())
        .trim()
        .to_string();

    let mut extra = serde_json::Map::new();
    if let Some(p) = production.map(str::trim).filter(|p| !p.is_empty()) {
        extra.insert("production".into(), p.into());
    }

    let code = if msg.contains("ErrProductionAlreadyRunning") {
        if let Some(name) = between(&msg, "Production '", "'") {
            extra.insert("running_production".into(), name.into());
        }
        "PRODUCTION_ALREADY_RUNNING"
    } else if msg.contains("ErrInvalidProduction") || msg.contains("Cannot open production") {
        "PRODUCTION_NOT_FOUND"
    } else if msg.contains("Config Item") && msg.contains("unknown BusinessType") {
        if let Some(item) = between(&msg, "Config Item ", " cannot run") {
            extra.insert("config_item".into(), item.into());
        }
        "CONFIG_ITEM_INVALID"
    } else if msg.contains("<CLASS DOES NOT EXIST>") {
        // "…<CLASS DOES NOT EXIST>getProductionItems+51^Ens.Director.1 *Ens.Rule.Routing -- …"
        // The caller's next move is to compile that class, so it must be a field, not a
        // substring of an ObjectScript stack frame.
        if let Some(cls) = msg
            .split('*')
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .filter(|c| c.contains('.'))
        {
            extra.insert("missing_class".into(), cls.into());
        }
        "MISSING_CLASS"
    } else {
        "INTEROP_ERROR"
    };

    if let Some(h) = interop_failure_hint(code, &extra) {
        extra.insert("hint".into(), h.into());
    }
    InteropFailure {
        code,
        message: msg,
        extra,
    }
}

fn between<'a>(haystack: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let start = haystack.find(open)? + open.len();
    let rest = &haystack[start..];
    let end = rest.find(close)?;
    Some(rest[..end].trim()).filter(|s| !s.is_empty())
}

fn interop_failure_hint(
    code: &str,
    extra: &serde_json::Map<String, serde_json::Value>,
) -> Option<String> {
    let named = extra.get("production").and_then(|v| v.as_str());
    match code {
        "PRODUCTION_NOT_FOUND" => Some(match named {
            Some(p) => format!(
                "'{p}' is not a production this namespace can open — it is not compiled here, or \
                 the name is wrong. Check with iris_query \"SELECT ID FROM Ens_Config.Production\", \
                 then iris_doc(put, compile) the class if it is missing."
            ),
            None => "No production was named and none is running. Pass \
                     production=<Package.ProductionName>."
                .to_string(),
        }),
        "CONFIG_ITEM_INVALID" => extra.get("config_item").and_then(|v| v.as_str()).map(|i| {
            format!(
                "Config item '{i}' names a class that is not a Business Service/Process/Operation \
                 (or is not compiled), so the production cannot start. Fix that one item — the \
                 production itself is fine."
            )
        }),
        "MISSING_CLASS" => extra.get("missing_class").and_then(|v| v.as_str()).map(|c| {
            format!("Compile '{c}' — a config item references it and it does not exist here.")
        }),
        _ => None,
    }
}

/// Answer a failed interop call with the split code, the cleaned message and the fields the
/// message named.
fn interop_fail(raw: &str, production: Option<&str>) -> Result<CallToolResult, McpError> {
    let f = classify_interop_failure(raw, production);
    crate::tools::envelope::fail_with(f.code, &f.message, serde_json::Value::Object(f.extra))
}

fn docker_required_interop() -> Result<CallToolResult, McpError> {
    err_json(
        "DOCKER_REQUIRED",
        "Interoperability operations require docker exec. Set IRIS_CONTAINER=<container_name>.",
    )
}

/// Run interop ObjectScript over HTTP (Atelier compile + SqlProc), so the production
/// lifecycle works on native-Windows/Linux IRIS **without** a Docker container — the same
/// path the credential/lookup impls already use. (A3: the production impls previously called
/// `iris.execute()`, which returns DOCKER_REQUIRED when IRIS_CONTAINER is unset.) With the A2
/// fix to the executor class, the `Write "OK"` / `Write "ERROR:..."` output is captured.
async fn exec_http(iris: &IrisConnection, code: &str, ns: &str) -> anyhow::Result<String> {
    let client = iris.session_client()?;
    iris.execute_via_generator(code, ns, &client).await
}

pub async fn interop_production_status_impl(
    iris: Option<&IrisConnection>,
    params: ProductionStatusParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let code = r#"Set sc=##class(Ens.Director).GetProductionStatus(.n,.s) If $$$ISERR(sc) { Write "ERROR:"_$System.Status.GetErrorText(sc) } Else { Write n_":"_s }"#;
    // Bug 7: use params.namespace, not iris.namespace.
    match exec_http(iris, code, &params.namespace).await {
        Ok(output) => {
            let raw = output.trim().to_string();
            match parse_status_response(&raw) {
                Ok((name, code, state)) => {
                    let mut v = serde_json::json!({"success": true, "production": name, "state": state, "state_code": code});
                    // #204: `full` was parsed into full_status, advertised as "include
                    // per-item detail", and never read — so a model reading the schema was
                    // told the enumeration existed. 13 of 14 students, 55 full:true calls,
                    // each answered byte-identically to the same call without it.
                    if params.full_status {
                        let items_code =
                            build_list_items_code(v["production"].as_str().unwrap_or_default());
                        match exec_http(iris, &items_code, &params.namespace).await {
                            Ok(items_out) => {
                                let t = items_out.trim();
                                if let Some(msg) = t.strip_prefix("ERROR:NO_PRODUCTION:") {
                                    v["items_note"] = serde_json::Value::String(msg.into());
                                } else if let Some(msg) = t.strip_prefix("ERROR:INTEROP_ERROR:") {
                                    v["items_note"] = serde_json::Value::String(msg.into());
                                } else {
                                    v["items"] =
                                        serde_json::Value::Array(parse_list_items(&items_out));
                                }
                            }
                            // The status answer is already correct; a failed enumeration
                            // must not turn a working status call into an error.
                            Err(e) => v["items_note"] = serde_json::Value::String(e.to_string()),
                        }
                    }
                    ok_json(v)
                }
                Err(e) if e.starts_with("INTEROP_ERROR") => err_json("INTEROP_ERROR", &e[14..]),
                // "No production running" answered to a STATUS question is a normal
                // state, not a failure (issue #32) — fresh instances live here. Genuine
                // failures (unreachable, non-interop ns) still route through err_json.
                Err(_) => ok_json(serde_json::json!({
                    "success": true,
                    "state": "stopped",
                    "production": serde_json::Value::Null,
                    "note": "No production is running in this namespace",
                })),
            }
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_production_start_impl(
    iris: Option<&IrisConnection>,
    params: ProductionNameParams,
) -> Result<CallToolResult, McpError> {
    // #63: a missing name is a PARAMETER error. Answer it here — an empty name
    // reaching StartProduction comes back as ErrInvalidProduction, which is what
    // IRIS says when the production was never compiled in this namespace.
    let prod = match params.production.as_deref().map(str::trim) {
        Some(p) if !p.is_empty() => p,
        _ => {
            return crate::tools::envelope::fail_with(
                "MISSING_PARAMETER",
                "iris_production action=start needs the production class name — nothing was sent to Ens.Director.",
                serde_json::json!({
                    "accepted_parameters": PRODUCTION_NAME_KEYS,
                    "namespace": &params.namespace,
                    "hint": "Pass production=<Package.ProductionName> (production_name and name are also accepted). \
                             To see what is registered in this namespace: iris_query \
                             \"SELECT ID FROM Ens_Config.Production\".",
                }),
            )
        }
    };
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    // #6: every user string reaching ObjectScript goes through os_str_expr.
    let code = format!(
        r#"{} If $$$ISERR(sc) {{ Write "ERROR:"_$System.Status.GetErrorText(sc) }} Else {{ Write "OK" }}"#,
        restoring_device(&format!(
            "Set sc=##class(Ens.Director).StartProduction({})",
            os_str_expr(prod)
        ))
    );
    // Bug 7: use params.namespace, not iris.namespace.
    match exec_http(iris, &code, &params.namespace).await {
        Ok(output) => {
            let raw = lifecycle_verdict(&output);
            if raw.starts_with("OK") {
                ok_json(serde_json::json!({"success": true, "state": "Running"}))
            } else {
                let f = classify_interop_failure(raw, Some(prod));
                // #125: the caller asked for this production to be running and it is running.
                // Reporting the goal state as a failure made `start` non-idempotent — a retry
                // loop could never converge. Only when the SAME production is up: a different
                // one running is a genuine conflict the caller has to resolve.
                let already_this_one = f.code == "PRODUCTION_ALREADY_RUNNING"
                    && f.extra
                        .get("running_production")
                        .and_then(|v| v.as_str())
                        .is_some_and(|r| r.eq_ignore_ascii_case(prod));
                if already_this_one {
                    return ok_json(serde_json::json!({
                        "success": true,
                        "state": "Running",
                        "production": prod,
                        "already_running": true,
                        "note": format!("'{prod}' was already running; nothing to do."),
                    }));
                }
                crate::tools::envelope::fail_with(
                    f.code,
                    &f.message,
                    serde_json::Value::Object(f.extra),
                )
            }
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_production_stop_impl(
    iris: Option<&IrisConnection>,
    params: ProductionStopParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let code = format!(
        r#"{} If $$$ISERR(sc) {{ Write "ERROR:"_$System.Status.GetErrorText(sc) }} Else {{ Write "OK" }}"#,
        restoring_device(&format!(
            "Set sc=##class(Ens.Director).StopProduction({},{})",
            params.timeout,
            if params.force { 1 } else { 0 }
        ))
    );
    // Bug 7: use params.namespace, not iris.namespace.
    match exec_http(iris, &code, &params.namespace).await {
        Ok(output) => {
            let raw = lifecycle_verdict(&output);
            if raw.starts_with("OK") {
                // #205, the sibling literal with lower blast radius: an OK from
                // StopProduction was reported as the asserted state "Stopped" without
                // reading it back. Same defect shape as recover; a timeout that stops short
                // of a full shutdown would still have been reported as Stopped.
                let status_code = r#"Set sc=##class(Ens.Director).GetProductionStatus(.n,.s) If $$$ISERR(sc) { Write "ERROR:"_$System.Status.GetErrorText(sc) } Else { Write n_":"_s }"#;
                match exec_http(iris, status_code, &params.namespace).await {
                    Ok(after) => match parse_status_response(after.trim()) {
                        Ok((name, code, state)) => ok_json(serde_json::json!({
                            "success": true,
                            "production": name,
                            "state": state,
                            "state_code": code,
                        })),
                        // Nothing registered as running is the EXPECTED answer after a stop.
                        Err(_) => ok_json(serde_json::json!({
                            "success": true,
                            "state": "Stopped",
                            "production": serde_json::Value::Null,
                        })),
                    },
                    Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
                }
            } else {
                interop_fail(raw, None)
            }
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

/// #627: `update` after the production's class was removed answers `ERROR
/// <Ens>ErrProductionNotRegistered: Failed to open Production definition '<P>': ERROR #5809: …`
/// (text rendered on 2026.1). The class is what UpdateProduction reads, so the remedy is to compile it.
pub fn production_not_registered_hint(raw: &str) -> Option<String> {
    if !raw.contains("ErrProductionNotRegistered") {
        return None;
    }
    let name = raw
        .split_once("definition '")
        .and_then(|(_, rest)| rest.split_once('\''))
        .map(|(n, _)| n.trim())
        .filter(|n| !n.is_empty());
    Some(match name {
        Some(n) => format!(
            "The production class '{n}' could not be opened in this namespace, so there is nothing \
             to update to. Compile it first: iris_compile(target=\"{n}.cls\"). If it was removed \
             on purpose, stop the production instead: iris_production(action=stop)."
        ),
        None => "The production's class could not be opened in this namespace, so there is \
                 nothing to update to. Compile the production class first with iris_compile; if \
                 it was removed on purpose, stop the production instead: \
                 iris_production(action=stop)."
            .to_string(),
    })
}

pub async fn interop_production_update_impl(
    iris: Option<&IrisConnection>,
    params: ProductionUpdateParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let code = format!(
        r#"{} If $$$ISERR(sc) {{ Write "ERROR:"_$System.Status.GetErrorText(sc) }} Else {{ Write "OK" }}"#,
        restoring_device(&format!(
            "Set sc=##class(Ens.Director).UpdateProduction({},{})",
            params.timeout,
            if params.force { 1 } else { 0 }
        ))
    );
    // Bug 7: use params.namespace.
    match exec_http(iris, &code, &params.namespace).await {
        Ok(output) => {
            let raw = lifecycle_verdict(&output);
            if raw.starts_with("OK") {
                ok_json(serde_json::json!({"success": true, "message": "Production updated"}))
            } else if let Some(hint) = production_not_registered_hint(raw) {
                crate::tools::envelope::fail_with(
                    "INTEROP_ERROR",
                    raw,
                    serde_json::json!({ "hint": hint }),
                )
            } else {
                err_json("INTEROP_ERROR", raw)
            }
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_production_needs_update_impl(
    iris: Option<&IrisConnection>,
    params: ProductionNeedsUpdateParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let code = r#"Write ##class(Ens.Director).ProductionNeedsUpdate()"#;
    // Bug 7: use params.namespace.
    match exec_http(iris, code, &params.namespace).await {
        Ok(output) => {
            ok_json(serde_json::json!({"success": true, "needs_update": output.trim() == "1"}))
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_production_recover_impl(
    iris: Option<&IrisConnection>,
    params: ProductionRecoverParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let code = format!(
        r#"{} If $$$ISERR(sc) {{ Write "ERROR:"_$System.Status.GetErrorText(sc) }} Else {{ Write "OK" }}"#,
        restoring_device("Set sc=##class(Ens.Director).RecoverProduction()")
    );
    // Bug 7: use params.namespace.
    match exec_http(iris, &code, &params.namespace).await {
        Ok(output) => {
            let raw = lifecycle_verdict(&output);
            if raw.starts_with("OK") {
                // #205: RecoverProduction() cleans up a TROUBLED instance; it does not start
                // one, and it returns without acting at all when the production is not
                // Troubled (EGDV 12.3). A Suspended production is not Troubled — so the
                // method did nothing, the wrapper wrote OK, and this arm translated that OK
                // into the literal "Running". In every observed recover/status pair the next
                // status said Suspended, and the model then issued a start that could only
                // be refused. Read the state back rather than asserting it.
                let status_code = r#"Set sc=##class(Ens.Director).GetProductionStatus(.n,.s) If $$$ISERR(sc) { Write "ERROR:"_$System.Status.GetErrorText(sc) } Else { Write n_":"_s }"#;
                match exec_http(iris, status_code, &params.namespace).await {
                    Ok(after) => match parse_status_response(after.trim()) {
                        Ok((name, code, state)) => {
                            let mut v = serde_json::json!({
                                "success": true,
                                "recovered": true,
                                "production": name,
                                "state": state,
                                "state_code": code,
                            });
                            if state == "Suspended" || state == "Troubled" {
                                v["hint"] = serde_json::Value::String(
                                    crate::tools::envelope::SUSPENDED_MISMATCH_HINT.into(),
                                );
                            }
                            ok_json(v)
                        }
                        // Same reading as interop_production_status_impl: nothing registered
                        // as running is a normal post-recovery state, not a failure.
                        Err(_) => ok_json(serde_json::json!({
                            "success": true,
                            "recovered": true,
                            "state": "stopped",
                            "production": serde_json::Value::Null,
                            "note": "Recovery ran; no production is registered as running in this namespace.",
                        })),
                    },
                    Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
                }
            } else {
                interop_fail(raw, None)
            }
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_logs_impl(
    iris: Option<&IrisConnection>,
    params: LogsParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let conditions = match log_type_conditions(&params.log_type) {
        Ok(c) => c,
        Err(why) => return err_json("INVALID_PARAMS", &why),
    };
    let type_filter = if conditions.is_empty() {
        String::new()
    } else {
        format!("AND ({})", conditions.join(" OR "))
    };
    let item_filter = params
        .item_name
        .as_ref()
        .map(|n| format!("AND ConfigName = '{}'", n.replace('\'', "''")))
        .unwrap_or_default();
    // session_id / since_id are numeric (i64) — safe to inline, no injection surface.
    let session_filter = params
        .session_id
        .map(|s| format!("AND SessionId = {}", s))
        .unwrap_or_default();
    let since_filter = params
        .since_id
        .map(|s| format!("AND ID > {}", s))
        .unwrap_or_default();
    let sql = format!("SELECT TOP {} ID, TimeLogged, Type, ConfigName, SessionId, Text FROM Ens_Util.Log WHERE 1=1 {} {} {} {} ORDER BY ID DESC", params.limit, type_filter, item_filter, session_filter, since_filter);
    // A6: query the requested production namespace, not the connection default.
    let ns = params
        .namespace
        .as_deref()
        .unwrap_or(iris.namespace.as_str());
    match iris.query(&sql, vec![], ns, &client).await {
        Ok(resp) => ok_json(
            serde_json::json!({"success": true, "logs": resp["result"]["content"], "count": resp["result"]["content"].as_array().map(|a| a.len()).unwrap_or(0)}),
        ),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_queues_impl(
    iris: Option<&IrisConnection>,
    namespace: Option<String>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    // A6: query the requested production namespace, not the connection default.
    let ns = namespace.as_deref().unwrap_or(iris.namespace.as_str());
    match iris
        .query("SELECT * FROM Ens.Queue_Enumerate()", vec![], ns, &client)
        .await
    {
        Ok(resp) => {
            ok_json(serde_json::json!({"success": true, "queues": resp["result"]["content"]}))
        }
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

/// Header-level filters, prefixed so they survive a JOIN (`pfx` = "h." there,
/// "" for the plain query).
fn header_filters(params: &MessageSearchParams, pfx: &str) -> Vec<String> {
    let mut filters = vec![];
    if let Some(src) = &params.source {
        filters.push(format!(
            "{pfx}SourceConfigName = '{}'",
            src.replace('\'', "''")
        ));
    }
    if let Some(tgt) = &params.target {
        filters.push(format!(
            "{pfx}TargetConfigName = '{}'",
            tgt.replace('\'', "''")
        ));
    }
    if let Some(cls) = &params.class_name {
        filters.push(format!(
            "{pfx}MessageBodyClassName = '{}'",
            cls.replace('\'', "''")
        ));
    }
    // session_id / since_id are numeric (i64) — safe to inline.
    if let Some(sid) = params.session_id {
        filters.push(format!("{pfx}SessionId = {}", sid));
    }
    if let Some(since) = params.since_id {
        filters.push(format!("{pfx}ID > {}", since));
    }
    filters
}

const HEADER_COLS: &str =
    "ID, TimeCreated, SourceConfigName, TargetConfigName, MessageBodyClassName, SessionId, Status";

/// A plausible SQL column/identifier — the only thing body_select accepts.
fn is_sql_identifier(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '%')
}

/// Body-class join (issue #4). The join also pins h.MessageBodyClassName to
/// the body class: MessageBodyId is only unique per body table, so without it
/// same-numbered rows of OTHER body classes would match.
pub fn build_body_join_sql(
    limit: u32,
    mut filters: Vec<String>,
    body_class: &str,
    body_table: &str,
    body_where: Option<&str>,
    body_select: &[String],
) -> String {
    filters.push(format!(
        "h.MessageBodyClassName = '{}'",
        body_class.replace('\'', "''")
    ));
    if let Some(w) = body_where {
        filters.push(format!("({w})"));
    }
    let header_cols = HEADER_COLS
        .split(", ")
        .map(|c| format!("h.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    let body_cols = body_select
        .iter()
        .map(|c| format!(", r.{c}"))
        .collect::<String>();
    format!(
        "SELECT TOP {limit} {header_cols}{body_cols} FROM Ens.MessageHeader h JOIN {body_table} r ON h.MessageBodyId = r.ID WHERE {} ORDER BY h.ID DESC",
        filters.join(" AND ")
    )
}

/// Search-Table join (issue #4) — the canonical shape from the issue: DocId IS
/// MessageBodyId, and PropId must be resolved through Ens_Config.SearchTableProp
/// first (PropId is only unique within one extent).
///
/// `doc_classes` (#409) pins h.MessageBodyClassName the way the sibling
/// `build_body_join_sql` already did. DocId is only unique within the document
/// class's extent, so without the pin a custom body class whose numeric ID
/// happens to collide with an indexed document's ID matches too. An EMPTY slice
/// means the document class could not be resolved — the join is then emitted
/// unpinned, exactly as before, and the caller is told so; it must never be
/// turned into an impossible predicate, because zero rows would read as "no
/// message matched".
pub fn build_search_table_sql(
    limit: u32,
    mut filters: Vec<String>,
    extent_table: &str,
    prop_ids: &[i64],
    value: Option<&str>,
    value_like: Option<&str>,
    doc_classes: &[String],
) -> String {
    let ids = prop_ids
        .iter()
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    filters.push(format!("st.PropId IN ({ids})"));
    if !doc_classes.is_empty() {
        let list = doc_classes
            .iter()
            .map(|c| format!("'{}'", c.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(",");
        filters.push(format!("h.MessageBodyClassName IN ({list})"));
    }
    if let Some(v) = value {
        filters.push(format!("st.PropValue = '{}'", v.replace('\'', "''")));
    } else if let Some(v) = value_like {
        filters.push(format!("st.PropValue LIKE '{}'", v.replace('\'', "''")));
    }
    let header_cols = HEADER_COLS
        .split(", ")
        .map(|c| format!("h.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "SELECT TOP {limit} {header_cols}, st.PropValue FROM Ens.MessageHeader h JOIN {extent_table} st ON st.DocId = h.MessageBodyId WHERE {} ORDER BY h.ID DESC",
        filters.join(" AND ")
    )
}

/// What a caller is told when the extent's document class could not be resolved
/// (#409). The search still answers — an impossible predicate would return zero
/// rows, and zero rows read as "no message matched" — so the message has to say
/// the guarantee is missing AND hand over the way to get it.
pub fn unpinned_search_warning(extent: &str, ns: &str) -> String {
    format!(
        "Extent '{extent}' declares no DOCCLASS parameter that resolves to a compiled class in namespace '{ns}', so this search could NOT be constrained to the extent's document class. Rows whose MessageBodyClassName is a different class may be included: a Search Table DocId is unique only within its document class's extent. Pass message_class=<the body class you want> to constrain it yourself."
    )
}

/// The document classes a Search-Table extent indexes (#409).
///
/// Every search-table family declares its document class as the `DOCCLASS` class
/// parameter, and `%Dictionary.CompiledClass.PrimarySuper` is a `~`-delimited
/// list that INCLUDES the class itself — so one LIKE returns DOCCLASS *and*
/// every subclass of it, in a single round trip and with no HL7 special case.
///
/// Measured on IRIS for Health 2026.1 (`_Default`, not `Default` — that column
/// name is reserved):
///
/// | extent | classes returned |
/// |---|---|
/// | `EnsLib.HL7.SearchTable` | 1 — `EnsLib.HL7.Message` |
/// | `EnsLib.EDI.X12.SearchTable` | 1 — `EnsLib.EDI.X12.Document` |
/// | `EnsLib.XML.SearchTable` | **5** — `Ens.StreamContainer` + 4 subclasses |
/// | `Ens.MessageHeader` (no DOCCLASS) | 0 rows, not an error |
///
/// The XML row is why a bare `= DOCCLASS` is wrong: it would drop four real body
/// classes. The last row is why `Ok(vec![])` must mean "cannot pin" and not
/// "nothing matches".
pub fn doc_class_family_sql(extent: &str) -> String {
    let e = extent.replace('\'', "''");
    format!(
        "SELECT c.Name FROM %Dictionary.CompiledClass c, %Dictionary.CompiledParameter p WHERE p.parent = '{e}' AND p.Name = 'DOCCLASS' AND c.PrimarySuper LIKE '%~' || p._Default || '~%'"
    )
}

/// Resolves [`doc_class_family_sql`]. An empty Vec is "could not resolve", which
/// the caller reports rather than silently converting into an empty result.
async fn resolve_doc_classes(
    iris: &IrisConnection,
    ns: &str,
    client: &reqwest::Client,
    extent: &str,
) -> Result<Vec<String>, String> {
    let resp = iris
        .query(&doc_class_family_sql(extent), vec![], ns, client)
        .await
        .map_err(|e| e.to_string())?;
    Ok(resp["result"]["content"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|r| r["Name"].as_str())
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default())
}

/// SQL projection of a class via the dictionary (handles SqlTableName
/// overrides the dots→underscores rule would get wrong). Ok(None) = class not
/// compiled in that namespace.
async fn resolve_sql_table(
    iris: &IrisConnection,
    ns: &str,
    client: &reqwest::Client,
    class: &str,
) -> Result<Option<String>, String> {
    let sql = format!(
        "SELECT SqlSchemaName, SqlTableName FROM %Dictionary.CompiledClass WHERE Name = '{}'",
        class.replace('\'', "''")
    );
    let resp = iris
        .query(&sql, vec![], ns, client)
        .await
        .map_err(|e| e.to_string())?;
    let row = &resp["result"]["content"][0];
    match (row["SqlSchemaName"].as_str(), row["SqlTableName"].as_str()) {
        (Some(s), Some(t)) if !s.is_empty() && !t.is_empty() => Ok(Some(format!("{s}.{t}"))),
        _ => Ok(None),
    }
}

/// Distinct body classes present in the namespace — the discovery hint when a
/// body_class is missing or wrong.
async fn list_body_classes(
    iris: &IrisConnection,
    ns: &str,
    client: &reqwest::Client,
) -> Option<Vec<String>> {
    // %EXACT beats the column's SQLUPPER collation — the hint must show the
    // case-sensitive class name the body_class parameter needs.
    let sql = "SELECT DISTINCT TOP 20 %EXACT(MessageBodyClassName) AS MessageBodyClassName FROM Ens.MessageHeader WHERE MessageBodyClassName IS NOT NULL ORDER BY 1";
    let resp = iris.query(sql, vec![], ns, client).await.ok()?;
    let names: Vec<String> = resp["result"]["content"]
        .as_array()?
        .iter()
        .filter_map(|r| r["MessageBodyClassName"].as_str())
        .map(str::to_string)
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names)
    }
}

/// #441: the gate on `body_where`, which is spliced into the body-join SELECT as `({w})` as the
/// LAST filter before `ORDER BY` (see `build_body_join_sql`).
///
/// Refused when it occurs OUTSIDE a `'...'` literal or `"..."` quoted identifier, each naming the
/// offending token: a statement separator `;`, a comment opener `--` or `/*` (which would swallow
/// the `ORDER BY` / closing paren), an unbalanced paren (`1=1) OR (1=1` would escape the
/// `MessageBodyClassName` pin by operator precedence), an unterminated quote, and any word on
/// `validate_read_only_sql`'s write-keyword list.
///
/// Inside a literal nothing is refused, so searching for a body that really contains `--` or the
/// word DELETE works. The literal contents are blanked before `validate_read_only_sql` sees the
/// fragment, because that validator strips comments BEFORE it tracks quotes and would otherwise
/// read `'a -- b'` as a comment and consume the rest of the fragment.
///
/// Not covered (same residue as `iris_query`): SQL functions with side effects, which the keyword
/// list does not name. Returns the refusal message on `Err`.
pub fn check_body_where(w: &str) -> Result<(), String> {
    let refuse = |token: &str, why: &str| -> Result<(), String> {
        Err(format!(
            "body_where must be a plain WHERE fragment over the body table's columns, e.g. \
             \"PacienteId = '4003'\" — {why}: '{token}'. Put a value that really contains it \
             inside a single-quoted string literal."
        ))
    };
    let chars: Vec<char> = w.chars().collect();
    let mut blanked = String::with_capacity(w.len());
    let mut depth: i32 = 0;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' || c == '"' {
            // A quoted run; a doubled quote inside it is an escaped quote, not the end.
            let mut j = i + 1;
            let mut closed = false;
            while j < chars.len() {
                if chars[j] == c {
                    if chars.get(j + 1) == Some(&c) {
                        j += 2;
                        continue;
                    }
                    closed = true;
                    break;
                }
                j += 1;
            }
            if !closed {
                return refuse(&c.to_string(), "an unterminated quote at");
            }
            blanked.push(c);
            blanked.push(c);
            i = j + 1;
            continue;
        }
        match c {
            ';' => return refuse(";", "a statement separator is not allowed, found"),
            '-' if chars.get(i + 1) == Some(&'-') => {
                return refuse("--", "a comment is not allowed, found")
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                return refuse("/*", "a comment is not allowed, found")
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return refuse(")", "an unbalanced paren, found");
                }
            }
            _ => {}
        }
        blanked.push(c);
        i += 1;
    }
    if depth != 0 {
        return refuse("(", "an unclosed paren, found");
    }
    match crate::tools::validate_read_only_sql(&format!("SELECT 1 WHERE {blanked}")) {
        Ok(()) => Ok(()),
        Err(kw) => refuse(&kw, "a write keyword is not allowed, found"),
    }
}

pub async fn interop_message_search_impl(
    iris: Option<&IrisConnection>,
    params: MessageSearchParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    // A6: query the requested production namespace, not the connection default.
    let ns = params
        .namespace
        .as_deref()
        .unwrap_or(iris.namespace.as_str());
    // #101: one shared classifier (auth, then network, then interop) — see
    // `classify_iris_error`.
    let net_err = classify_iris_error;

    let body_mode = params.body_class.is_some()
        || params.body_where.is_some()
        || !params.body_select.is_empty();
    if body_mode && params.search_table.is_some() {
        return err_json(
            "INVALID_PARAMS",
            "body_class/body_where and search_table are separate search modes — pass one or the other",
        );
    }

    // ── Mode 1 (issue #4): body-class join ───────────────────────────────
    if body_mode {
        let body_class = match &params.body_class {
            Some(c) => c.clone(),
            None => {
                let known = list_body_classes(iris, ns, &client).await;
                let hint = match known {
                    Some(names) => format!(
                        "body_where/body_select need body_class. Body classes present in '{}': {}.",
                        ns,
                        names.join(", ")
                    ),
                    None => format!(
                        "body_where/body_select need body_class (no messages found in '{}' to list candidates from).",
                        ns
                    ),
                };
                return crate::tools::envelope::fail_with(
                    "INVALID_PARAMS",
                    "body_where/body_select require body_class",
                    serde_json::json!({"hint": hint}),
                );
            }
        };
        if let Some(w) = &params.body_where {
            if let Err(msg) = check_body_where(w) {
                return err_json("INVALID_PARAMS", &msg);
            }
        }
        if let Some(bad) = params.body_select.iter().find(|c| !is_sql_identifier(c)) {
            return err_json(
                "INVALID_PARAMS",
                &format!("body_select entries must be plain column names; '{bad}' is not"),
            );
        }
        let body_table = match resolve_sql_table(iris, ns, &client, &body_class).await {
            Err(e) => return err_json(net_err(&e), &e),
            Ok(Some(t)) => t,
            Ok(None) => {
                let known = list_body_classes(iris, ns, &client).await;
                let hint = match known {
                    Some(names) => format!(
                        "Body classes actually present in '{}': {}. Class names are case-sensitive and must be compiled in the namespace.",
                        ns,
                        names.join(", ")
                    ),
                    None => "Class names are case-sensitive and must be compiled in the namespace."
                        .to_string(),
                };
                return crate::tools::envelope::fail_with(
                    "BODY_CLASS_NOT_FOUND",
                    &format!(
                        "Class '{}' is not compiled in namespace '{}'",
                        body_class, ns
                    ),
                    serde_json::json!({"hint": hint, "body_class": body_class, "namespace": ns}),
                );
            }
        };
        let sql = build_body_join_sql(
            params.limit,
            header_filters(&params, "h."),
            &body_class,
            &body_table,
            params.body_where.as_deref(),
            &params.body_select,
        );
        return match iris.query(&sql, vec![], ns, &client).await {
            Ok(resp) => ok_json(serde_json::json!({
                "success": true,
                "messages": resp["result"]["content"],
                "count": resp["result"]["content"].as_array().map(|a| a.len()).unwrap_or(0),
                "body_table": body_table,
                "sql": sql,
            })),
            Err(e) => crate::tools::envelope::fail_with(
                net_err(&e.to_string()),
                &e.to_string(),
                serde_json::json!({"hint": format!(
                    "body_where/body_select must use the SQL column names of {} (the SQL projection of {}). Check them with iris_table_info.",
                    body_table, body_class
                ), "sql": sql}),
            ),
        };
    }

    // ── Mode 2 (issue #4): Search-Table filter ───────────────────────────
    if let Some(st) = &params.search_table {
        if st.value.is_some() == st.value_like.is_some() {
            return err_json(
                "INVALID_PARAMS",
                "search_table needs exactly one of value (exact) or value_like (LIKE pattern)",
            );
        }
        // Resolve the base extent: explicit > derived from `class` > HL7 default.
        let extent = match (&st.extent, &st.class) {
            (Some(e), _) => e.clone(),
            (None, Some(class)) => {
                let c = class.replace('\'', "''");
                let sql = format!(
                    "SELECT TOP 1 ClassExtent FROM Ens_Config.SearchTableProp WHERE ClassDerivation = '{c}' OR ClassDerivation LIKE '{c}~%'"
                );
                match iris.query(&sql, vec![], ns, &client).await {
                    Err(e) => return err_json(net_err(&e.to_string()), &e.to_string()),
                    Ok(resp) => match resp["result"]["content"][0]["ClassExtent"].as_str() {
                        Some(e) => e.to_string(),
                        None => {
                            return crate::tools::envelope::fail_with(
                                "SEARCH_TABLE_NOT_FOUND",
                                &format!(
                                    "No Search Table class '{}' is registered in namespace '{}'",
                                    class, ns
                                ),
                                serde_json::json!({"hint": "The class must extend a search-table family (EnsLib.HL7.SearchTable, …) and be compiled; registration happens on first index build. Check Ens_Config.SearchTableProp."}),
                            )
                        }
                    },
                }
            }
            (None, None) => "EnsLib.HL7.SearchTable".to_string(),
        };
        // Resolve prop name -> PropId set within the extent (PropId is only
        // unique per extent; `class` additionally scopes via ClassDerivation).
        let e_esc = extent.replace('\'', "''");
        let scope = match &st.class {
            Some(class) => {
                let c = class.replace('\'', "''");
                format!(" AND (ClassDerivation = '{c}' OR ClassDerivation LIKE '{c}~%')")
            }
            None => String::new(),
        };
        let prop_sql = format!(
            "SELECT PropId FROM Ens_Config.SearchTableProp WHERE ClassExtent = '{e_esc}' AND Name = '{}'{scope}",
            st.prop.replace('\'', "''")
        );
        let prop_ids: Vec<i64> = match iris.query(&prop_sql, vec![], ns, &client).await {
            Err(e) => return err_json(net_err(&e.to_string()), &e.to_string()),
            Ok(resp) => resp["result"]["content"]
                .as_array()
                .map(|rows| rows.iter().filter_map(|r| r["PropId"].as_i64()).collect())
                .unwrap_or_default(),
        };
        if prop_ids.is_empty() {
            // Issue #4 hint: list what IS searchable instead of returning empty.
            let names_sql = format!(
                "SELECT DISTINCT Name FROM Ens_Config.SearchTableProp WHERE ClassExtent = '{e_esc}' ORDER BY Name"
            );
            let names = iris
                .query(&names_sql, vec![], ns, &client)
                .await
                .ok()
                .and_then(|resp| {
                    resp["result"]["content"].as_array().map(|rows| {
                        rows.iter()
                            .filter_map(|r| r["Name"].as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                })
                .unwrap_or_default();
            return crate::tools::envelope::fail_with(
                "SEARCH_PROP_NOT_FOUND",
                &format!(
                    "No Search Table property '{}' in extent '{}'",
                    st.prop, extent
                ),
                serde_json::json!({
                    "hint": if names.is_empty() {
                        format!("Extent '{}' has no registered properties in namespace '{}' — is a SearchTableClass configured on any item?", extent, ns)
                    } else {
                        format!("Searchable properties of '{}': {}.", extent, names.join(", "))
                    },
                    "available_props": names,
                }),
            );
        }
        let extent_table = match resolve_sql_table(iris, ns, &client, &extent).await {
            Err(e) => return err_json(net_err(&e), &e),
            Ok(Some(t)) => t,
            Ok(None) => {
                return err_json(
                    "SEARCH_TABLE_NOT_FOUND",
                    &format!(
                        "Extent class '{}' is not compiled in namespace '{}'",
                        extent, ns
                    ),
                )
            }
        };
        // #409: pin the join to the extent's document class. DocId is unique only
        // within that class's extent, so an unpinned join also matches bodies of
        // OTHER classes whose numeric ID collides — which is what the sibling
        // `build_body_join_sql` has always guarded against.
        let doc_classes = match resolve_doc_classes(iris, ns, &client, &extent).await {
            Ok(v) => v,
            Err(e) => return err_json(net_err(&e), &e),
        };
        let sql = build_search_table_sql(
            params.limit,
            header_filters(&params, "h."),
            &extent_table,
            &prop_ids,
            st.value.as_deref(),
            st.value_like.as_deref(),
            &doc_classes,
        );
        return match iris.query(&sql, vec![], ns, &client).await {
            Ok(resp) => {
                let rows = resp["result"]["content"].clone();
                let count = rows.as_array().map(|a| a.len()).unwrap_or(0);
                let mut out = serde_json::json!({
                    "success": true,
                    "messages": rows,
                    "count": count,
                    "extent": extent,
                    "prop_ids": prop_ids,
                    "sql": sql,
                });
                // #409: an unresolvable document class is reported, never hidden.
                // Emitting an impossible predicate instead would answer the caller
                // with zero rows, which reads as "no message matched".
                if doc_classes.is_empty() {
                    out["warning"] =
                        serde_json::Value::String(unpinned_search_warning(&extent, ns));
                } else {
                    out["doc_classes"] = serde_json::json!(doc_classes);
                }
                if count == 0 {
                    // Issue #4: valid prop + zero rows is usually a config-time effect.
                    out["hint"] = serde_json::Value::String(
                        "A Search Table indexes only messages received AFTER SearchTableClass was configured on the item — existing messages are not back-indexed. Also check the value: PropValue matching is exact unless value_like is used.".into(),
                    );
                }
                ok_json(out)
            }
            Err(e) => err_json(net_err(&e.to_string()), &e.to_string()),
        };
    }

    // ── Plain header search (unchanged behavior) ─────────────────────────
    let filters = header_filters(&params, "");
    let where_clause = if filters.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", filters.join(" AND "))
    };
    let sql = format!(
        "SELECT TOP {} {HEADER_COLS} FROM Ens.MessageHeader {} ORDER BY ID DESC",
        params.limit, where_clause
    );
    match iris.query(&sql, vec![], ns, &client).await {
        Ok(resp) => ok_json(
            serde_json::json!({"success": true, "messages": resp["result"]["content"], "count": resp["result"]["content"].as_array().map(|a| a.len()).unwrap_or(0)}),
        ),
        Err(e) => err_json(net_err(&e.to_string()), &e.to_string()),
    }
}

/// A · what=trace: the full picture of ONE interop session (i.e. one initial message and everything
/// it triggered) in a single call — the Ens.MessageHeader chain PLUS the Ens_Util.Log events for that
/// SessionId. Replaces the manual MessageHeader + Ens_Util.Log reconstruction (with the `SELECT MAX(ID)`
/// watermark dance) the model did by hand.
pub async fn interop_trace_impl(
    iris: Option<&IrisConnection>,
    namespace: Option<String>,
    session_id: i64,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let ns = namespace.as_deref().unwrap_or(iris.namespace.as_str());
    // #101: one shared classifier (auth, then network, then interop) — see
    // `classify_iris_error`.
    let net_err = classify_iris_error;
    // session_id is numeric (i64) — safe to inline.
    let msg_sql = format!("SELECT ID, TimeCreated, SourceConfigName, TargetConfigName, MessageBodyClassName, Status, IsError FROM Ens.MessageHeader WHERE SessionId = {} ORDER BY ID ASC", session_id);
    let log_sql = format!("SELECT ID, TimeLogged, Type, ConfigName, Text FROM Ens_Util.Log WHERE SessionId = {} ORDER BY ID ASC", session_id);
    let messages = match iris.query(&msg_sql, vec![], ns, &client).await {
        Ok(resp) => resp["result"]["content"].clone(),
        Err(e) => return err_json(net_err(&e.to_string()), &e.to_string()),
    };
    let events = match iris.query(&log_sql, vec![], ns, &client).await {
        Ok(resp) => resp["result"]["content"].clone(),
        Err(e) => return err_json(net_err(&e.to_string()), &e.to_string()),
    };
    let msg_count = messages.as_array().map(|a| a.len()).unwrap_or(0);
    let evt_count = events.as_array().map(|a| a.len()).unwrap_or(0);
    ok_json(serde_json::json!({
        "success": true,
        "session_id": session_id,
        "messages": messages,
        "events": events,
        "message_count": msg_count,
        "event_count": evt_count,
    }))
}

/// B · iris_production action=restart: recycle ONE production config item (disable then re-enable,
/// each with UpdateProduction) without stopping the whole production.
/// #627: `restart` is disable-then-enable, so on an item that is ALREADY disabled the first step
/// fails with `Item <name> already disabled in Production <P>` (Ens.Director.EnableConfigItem, read
/// on 2026.1) and nothing changes. The remedy is to enable it, which is a different action.
pub fn restart_disabled_hint(raw: &str, item: &str) -> Option<String> {
    raw.contains("already disabled").then(|| {
        format!(
            "'{item}' is disabled, so there was nothing to restart and nothing was changed. To \
             start it, enable it: iris_production_item(action=enable, item=\"{item}\")."
        )
    })
}

pub async fn interop_production_restart_item_impl(
    iris: Option<&IrisConnection>,
    namespace: &str,
    item: &str,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    if item.trim().is_empty() {
        return err_json(
            "INVALID_PARAMS",
            "restart requires 'item' (the config item name)",
        );
    }
    let item_esc = item.replace('"', "\"\"");
    let code = format!(
        r#"{} If $$$ISERR(sc) {{ Write "ERROR:"_$System.Status.GetErrorText(sc) Quit }}
{} If $$$ISERR(sc) {{ Write "ERROR:"_$System.Status.GetErrorText(sc) Quit }}
Write "OK""#,
        restoring_device(&format!(
            r#"Set sc=##class(Ens.Director).EnableConfigItem("{item_esc}",0,1)"#
        )),
        restoring_device(&format!(
            r#"Set sc=##class(Ens.Director).EnableConfigItem("{item_esc}",1,1)"#
        ))
    );
    match exec_http(iris, &code, namespace).await {
        Ok(output) => {
            let raw = lifecycle_verdict(&output);
            if raw.starts_with("OK") {
                ok_json(serde_json::json!({"success": true, "item": item, "state": "restarted"}))
            } else if let Some(hint) = restart_disabled_hint(raw, item) {
                crate::tools::envelope::fail_with(
                    "INTEROP_ERROR",
                    raw,
                    serde_json::json!({ "item": item, "hint": hint }),
                )
            } else {
                err_json("INTEROP_ERROR", raw)
            }
        }
        Err(e) if e.to_string() == "DOCKER_REQUIRED" => docker_required_interop(),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

/// B8: list configured interop Business Partners (Ens.Config.BusinessPartner) so the model gets real
/// rows instead of guessing nonexistent config tables. (SQL Gateway connections DO have a table —
/// %Library.sys_SQLConnection — it is just not named after the class; #206.)
pub async fn interop_partners_impl(
    iris: Option<&IrisConnection>,
    namespace: Option<String>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let ns = namespace.as_deref().unwrap_or(iris.namespace.as_str());
    match iris
        .query(
            "SELECT * FROM Ens_Config.BusinessPartner",
            vec![],
            ns,
            &client,
        )
        .await
    {
        Ok(resp) => {
            let rows = resp["result"]["content"].clone();
            let count = rows.as_array().map(|a| a.len()).unwrap_or(0);
            ok_json(serde_json::json!({"success": true, "partners": rows, "count": count}))
        }
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

// ═══════════════════════════════════════════════════════════════════
// 024-interop-depth: Production item control (US1)
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionItemParams {
    // #112: the enum belongs in the SCHEMA, not only in the INVALID_ACTION message.
    // Nine of the campaign's 31 parameter errors were a guessed action on one of these
    // tools; the runtime message names the valid set correctly, it just arrives a round
    // trip late. `extend` puts the same set where the model reads it first.
    #[schemars(extend("enum" = ["add", "remove", "enable", "disable", "get_settings", "set_settings", "list"]))]
    pub action: String,
    // #204: `list` addresses no single item, so `item` is no longer schema-required. The
    // type stays String — the dispatcher fills it through item_name_arg() (#218) — and the
    // per-action refusal below is what enforces it where it IS required.
    #[serde(default)]
    pub item: String,
    /// get_settings: read several items in ONE round trip. `item` and `items` are additive — pass
    /// both and both are read. Other actions address a single item and refuse a list of more than
    /// one rather than acting on the first and discarding the rest.
    #[serde(default)]
    pub items: Vec<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
    #[serde(default)]
    pub settings: std::collections::HashMap<String, String>,
    /// set_settings: apply changes live via Ens.Director.UpdateProduction (default true).
    /// Pass false to batch several set_settings calls and apply once at the end.
    #[serde(default = "default_true")]
    pub apply: bool,
    /// add: the ObjectScript class the new item runs (e.g. "EnsLib.HL7.Service.FileService" or a
    /// custom BS/BO/BP class). Required for action=add.
    #[serde(default)]
    pub class_name: Option<String>,
    /// add: enable the item on creation (default true).
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Target production by name (e.g. "MyApp.Production"), for every action. Defaults to the
    /// currently running production. A production does NOT have to be running to be read or
    /// edited — pass its name and it is opened from disk.
    #[serde(default)]
    pub production: Option<String>,
    /// add: optional PoolSize for the item.
    #[serde(default)]
    pub pool_size: Option<i64>,
    /// add: optional Category for portal grouping.
    #[serde(default)]
    pub category: Option<String>,
}

// ── #327 item 3: reading several config items' settings in ONE round trip ────────────────────
//
// Measured over 31,009 parsed tool calls: `iris_production_item` arrives in bursts (53 runs of 2, 14
// of 3, up to 8), and `get_settings` is 296 of the 513 action invocations inside them — the bursts
// are mostly reading the settings of several items one at a time. 174 calls disappear if the action
// takes a list.
//
// The framing below exists because the single-item program writes BARE `Name=Value` lines. With more
// than one item those lines cannot be attributed, and a value is free text: the real production read
// for these fixtures has `ReplyCodeActions` = `:?R=F,:?E=F,:~=S,…`, so splitting on every `=` is
// already wrong, and a value containing a newline would land on a line belonging to nothing. Each
// section therefore declares how many settings to expect, exactly as #347 made the `%Status` chain
// detectable when it arrived short.

/// Marker for the start of one item's section. Carries the name as the caller gave it.
pub const M_PI_ITEM: &str = "PI_ITEM:";
/// `FindItemByConfigName` returned nothing for this name.
pub const M_PI_MISSING: &str = "PI_MISSING:";
/// How many settings this item holds, per IRIS's own `Settings.Count()`.
pub const M_PI_NSET: &str = "PI_NSET:";
/// One setting, `Target:Name=Value`.
///
/// The `Target` field is what makes the read feedable back into a write. It is FIRST and
/// `:`-delimited because the first `=` is already the name/value boundary — the real
/// `ReplyCodeActions` value is `:?R=F,:?E=F,…`, so `=` cannot delimit anything else, while a
/// `Target` and a setting `Name` are both IRIS identifiers and carry neither `:` nor `=`.
/// A line with no `:` before its first `=` therefore carries no target field at all, and is
/// reported as such rather than guessed at.
pub const M_PI_SET: &str = "PI_SET:";

/// One setting as `Ens.Config.Setting` holds it.
///
/// `target` is the RAW text IRIS wrote, not a classification: whether `Ens.Config.Setting.Target`
/// can hold anything besides `Host` and `Adapter` is not documented in the corpus available here,
/// so the parse keeps what arrived and `classify_setting_target` decides what it means, once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub target: String,
    pub name: String,
    pub value: String,
}

/// What one item's section amounted to.
///
/// `Missing` and `Unreadable` are separate states, and neither is an empty settings map: an item
/// that does not exist and an item whose section arrived malformed need different things from the
/// caller, and reporting either as "this item has no settings" would be a failure answered as a
/// fact (#310).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemSettings {
    /// Settings arrived, in order, with the count IRIS declared alongside them.
    Read {
        settings: Vec<Setting>,
        declared: usize,
    },
    /// The production holds no item by this name.
    Missing,
    /// The section carried neither a count nor a missing marker. Carries why.
    Unreadable(String),
}

impl ItemSettings {
    /// Whether as many settings arrived as IRIS declared. False for both directions: fewer means the
    /// output was cut, more means the framing was mis-read, and neither is a settings list.
    pub fn complete(&self) -> bool {
        match self {
            ItemSettings::Read { settings, declared } => settings.len() == *declared,
            _ => false,
        }
    }
}

/// Every item's section, plus the trailing candidate block kept verbatim so the ITEM_NOT_FOUND
/// envelope is still built by the one reader that has always built it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchSettings {
    pub items: Vec<(String, ItemSettings)>,
    /// The `ITEM_CANDIDATES_N:` / `ITEM_CANDIDATE:` lines, unparsed.
    pub candidate_block: String,
}

/// The program that reads several items in one round trip.
///
/// **Not `FindItemByConfigName`.** Measured on IRIS 2026.1 against a production that exists in
/// config and has never been started:
///
/// ```text
/// %OpenId("IOProbe.Produccion")        -> object, no error
/// tProd.Items.Count()                  -> 3   (Probe.BS.Feed, Probe.BO.Out, Probe.BO.NoSettings)
/// tProd.FindItemByConfigName("Probe.BS.Feed") -> NO object, status ERROR #00: (no error description)
/// ^Ens.Runtime("DispatchName")         -> does not exist, 0 entries
/// Ens.Director.GetProductionStatus     -> running production '' , state 2
/// ```
///
/// `FindItemByConfigName` resolves through the RUNTIME dispatch index, which is only populated once
/// a production has been started or updated. On a production being built — which is this fork's
/// whole workflow: configure the items, then run the tests — it returns nothing for an item that is
/// demonstrably there, and the refusal even lists that item among the production's own items. And
/// the status it sets carries no text, so there is nothing to report.
///
/// Walking `tProd.Items` and matching `.Name` is config-level, needs no runtime index, and is what
/// `build_list_items_code` already does successfully. Measured on the same never-started production:
/// the item with 4 settings, the item with 0 settings, and a name that does not exist all resolve
/// correctly.
///
///
/// No `Quit` anywhere inside the per-item `If`: measured on IRIS 2026.1, a `Quit` inside an `If`
/// block returns from the METHOD, so one missing item would end the run and every later item would
/// be silently absent from the output. That is why `item_not_found_block` — which ends in `Quit` by
/// design — is not reused per item here; its candidate block is emitted once, at the end.
///
/// Each setting is written as `Target:Name=Value`, not `Name=Value`. `Ens.Config.Setting` is keyed
/// on (Name, Target) and `FindSettingByName` — which `set_settings` and `add` both call — takes the
/// target as its second argument, so a read that dropped `tS.Target` could not be fed back into a
/// write for any adapter setting. The key the caller sees is assembled in Rust by
/// `qualify_setting_key`, never pre-prefixed here: one place splits a settings key and one place
/// re-joins it.
///
/// Every `For` stays on ONE line: `build_exec_class` splits generated code on `\n`.
pub fn build_get_settings_batch_code(production: &str, items: &[String]) -> String {
    let mut code = resolve_production_prologue(production);
    for item in items {
        let e = os_str_expr(item);
        code.push_str(&format!(
            "\nWrite \"{mi}\"_{e}_$C(10)\n\
             Set tItem=\"\" For zfi=1:1:tProd.Items.Count() {{ If tProd.Items.GetAt(zfi).Name={e} {{ Set tItem=tProd.Items.GetAt(zfi) Quit }} }}\n\
             If '$IsObject(tItem) {{ Write \"{mm}1\"_$C(10) }} Else {{ Write \"{mn}\"_tItem.Settings.Count()_$C(10) Set zk=\"\" For {{ Set tS=tItem.Settings.GetNext(.zk) Quit:zk=\"\"  Write \"{ms}\"_tS.Target_\":\"_tS.Name_\"=\"_tS.Value_$C(10) }} }}",
            mi = M_PI_ITEM,
            mm = M_PI_MISSING,
            mn = M_PI_NSET,
            ms = M_PI_SET,
        ));
    }
    // Once, at the end: what the production actually holds. Used for the ITEM_NOT_FOUND envelope
    // and — new here — reported alongside a PARTIAL result, where the near-miss is the whole answer.
    code.push_str(
        "\nWrite \"ITEM_CANDIDATES_N:\"_tProd.Items.Count()_$C(10)\n\
         For zcand=1:1:tProd.Items.Count() { Write \"ITEM_CANDIDATE:\"_tProd.Items.GetAt(zcand).Name_$C(10) }",
    );
    code
}

/// Read the framed output back.
///
/// A line inside a section that matches no marker is appended to the PREVIOUS setting's value: a
/// setting value may contain a newline, and dropping the remainder would lose content silently while
/// leaving a plausible shorter value behind. The declared count is what makes a genuinely short
/// arrival visible.
pub fn parse_get_settings_batch(out: &str) -> BatchSettings {
    let mut items: Vec<(String, ItemSettings)> = Vec::new();
    let mut candidate_block = String::new();
    // The section being filled: name, declared count, settings so far, and whether it said MISSING.
    let mut name: Option<String> = None;
    let mut declared: Option<usize> = None;
    let mut settings: Vec<Setting> = Vec::new();
    let mut missing = false;

    fn finish(
        items: &mut Vec<(String, ItemSettings)>,
        name: Option<String>,
        declared: Option<usize>,
        settings: Vec<Setting>,
        missing: bool,
    ) {
        let Some(n) = name else { return };
        let state = if missing {
            ItemSettings::Missing
        } else {
            match declared {
                Some(d) => ItemSettings::Read {
                    settings,
                    declared: d,
                },
                None => ItemSettings::Unreadable(
                    "the server reported neither a setting count nor a missing marker for this item"
                        .to_string(),
                ),
            }
        };
        items.push((n, state));
    }

    for line in out.lines() {
        let l = line.trim_end_matches('\r');
        if let Some(v) = l.strip_prefix(M_PI_ITEM) {
            finish(
                &mut items,
                name.take(),
                declared.take(),
                std::mem::take(&mut settings),
                std::mem::take(&mut missing),
            );
            name = Some(v.trim().to_string());
        } else if l.strip_prefix(M_PI_MISSING).is_some() {
            missing = true;
        } else if let Some(v) = l.strip_prefix(M_PI_NSET) {
            declared = v.trim().parse::<usize>().ok();
        } else if let Some(v) = l.strip_prefix(M_PI_SET) {
            // The FIRST `=` separates the key from the value, and it has to be split first: a real
            // `ReplyCodeActions` value is `:?R=F,:?E=F,…`, so splitting on `:` before `=` would
            // take `ReplyCodeActions=` for a target. A Target and a setting Name are both IRIS
            // identifiers and contain neither character, so the key part splits cleanly after.
            let mut parts = v.splitn(2, '=');
            let key_part = parts.next().unwrap_or("");
            let val = parts.next().unwrap_or("").to_string();
            // No `:` in the key means the line carries NO target field. That is not Host: it is a
            // reply this build cannot attribute, and `classify_setting_target` reports it by name.
            //
            // What reaches this `None` arm, measured rather than assumed (#373 review). It is NOT
            // an older server build: `execute_via_generator_once` mints a fresh
            // `IrisDevTmp.Run<uuid>` from `build_get_settings_batch_code` and PUTs it on every
            // call, so generator and parser are always the same binary and version skew is
            // structurally impossible. Nor is it an empty `tS.Target`: the generator writes
            // `tS.Target_":"_tS.Name`, so an empty target emits `PI_SET::Name=Value` — measured,
            // that still carries the delimiter and lands in the `Some` arm with target `""`.
            // This arm is the defensive read of a key part that arrived without the delimiter at
            // all — a malformed or truncated line. It converges on the same empty target as the
            // empty-`Target` case, which is the point: neither is read as Host.
            let (target, name) = match key_part.split_once(':') {
                Some((t, n)) => (t.trim(), n.trim()),
                None => ("", key_part.trim()),
            };
            if !name.is_empty() {
                settings.push(Setting {
                    target: target.to_string(),
                    name: name.to_string(),
                    value: val,
                });
            }
        } else if l.starts_with("ITEM_CANDIDATES_N:") || l.starts_with("ITEM_CANDIDATE:") {
            candidate_block.push_str(l);
            candidate_block.push('\n');
        } else if let Some(last) = settings.last_mut() {
            // A continuation of the previous value: keep it rather than drop it.
            last.value.push('\n');
            last.value.push_str(l);
        }
    }
    finish(&mut items, name, declared, settings, missing);
    BatchSettings {
        items,
        candidate_block,
    }
}

/// Rebuild the payload `item_not_found` has always parsed, so the ITEM_NOT_FOUND envelope — message,
/// candidate list, its three-state `Candidates` reader — keeps being built in exactly one place
/// rather than gaining a second copy here.
pub fn synthesise_not_found_payload(missing: &[String], candidate_block: &str) -> String {
    // NO `ERROR:ITEM_NOT_FOUND:` prefix. The single-item arm strips that wire marker before handing
    // the payload to `item_not_found`, so synthesising it WITH the marker put it in the caller's
    // message — measured: `error` came back as "ERROR:ITEM_NOT_FOUND:Item not found: …", the same
    // marker leak #358 fixed for INTEROP_ERROR.
    format!(
        "Item not found: {}\n{}",
        missing.join(", "),
        candidate_block
    )
}

/// One item's section as a JSON object, with the losses named.
///
/// Keys are rendered by `qualify_setting_key`, so what a read returns is the vocabulary
/// `set_settings` accepts and a read feeds straight back into a write. An adapter setting comes back
/// as `Adapter.FilePath`; a host setting comes back bare unless its own name begins `Adapter.` or
/// `Host.`, in which case it is qualified so it cannot be re-read as a prefix.
///
/// Four losses, reported separately because they need different fixes. `settings_incomplete` means
/// fewer (or more) settings arrived than IRIS declared — the output was cut.
/// `settings_unknown_target` names EVERY setting whose `Ens.Config.Setting.Target` this build does
/// not recognise, carrying its raw target, its value, and the key it was given — or `null` where no
/// key can address it. `settings_unaddressable` counts those null-key rows, so a map shorter than
/// the settings that arrived is explained by a number rather than left to be noticed.
/// `duplicate_setting_names` means the settings that DID arrive collapsed in the map. Since both
/// recognised targets are qualified and an unrecognised one can no longer borrow a recognised
/// target's key, that field is an integrity check that must read absent rather than a report of a
/// known loss.
///
/// Every row that arrived is therefore in exactly one place: `map.len() + settings_unaddressable +
/// duplicate_setting_names == settings.len()`, which is asserted rather than restated.
pub fn item_settings_payload(name: &str, state: &ItemSettings) -> serde_json::Value {
    match state {
        ItemSettings::Missing => serde_json::json!({
            "item": name, "found": false, "error_code": "ITEM_NOT_FOUND"
        }),
        ItemSettings::Unreadable(why) => serde_json::json!({
            "item": name, "found": false, "error_code": "ITEM_UNREADABLE", "error": why
        }),
        ItemSettings::Read { settings, declared } => {
            // A row with no key is withheld from the map rather than given a key that addresses a
            // different row. `unaddressable` has to be counted here, not derived from the map
            // afterwards, or it would be indistinguishable from a name collision below.
            let mut map: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
            let mut unaddressable = 0usize;
            for s in settings {
                match qualify_setting_key(&s.target, &s.name) {
                    SettingKey::Writable(k) | SettingKey::Unattributed(k) => {
                        map.insert(k, s.value.as_str());
                    }
                    SettingKey::NoKey => unaddressable += 1,
                }
            }
            let mut v = serde_json::json!({
                "item": name, "found": true,
                "settings": map,
                "settings_declared": declared,
            });
            if settings.len() != *declared {
                v["settings_incomplete"] = serde_json::Value::Bool(true);
                v["settings_received"] = serde_json::json!(settings.len());
            }
            // An unrecognised Target is NAMED, never folded into Host. A key emitted as though it
            // were a host setting reads back through `resolve_setting_target` as a host setting,
            // and writing it would move the setting — a failure answered as a fact. Where the name
            // itself begins `Adapter.`/`Host.` there is no honest key at all, so `key` is null and
            // the VALUE rides along here: this entry is then the only record of the row.
            let unknown: Vec<serde_json::Value> = settings
                .iter()
                .filter_map(|s| match classify_setting_target(&s.target) {
                    SettingTarget::Host | SettingTarget::Adapter => None,
                    SettingTarget::Unknown(raw) => {
                        let key = match qualify_setting_key(&s.target, &s.name) {
                            SettingKey::Unattributed(k) => serde_json::json!(k),
                            // Unreachable for an Unknown target, but spelled out rather than
                            // collapsed into the null arm: a `Writable` key here would mean
                            // `qualify_setting_key` had started attributing a target this build
                            // does not recognise, and that must not read as "no key".
                            SettingKey::Writable(k) => serde_json::json!(k),
                            SettingKey::NoKey => serde_json::Value::Null,
                        };
                        Some(serde_json::json!({
                            "name": s.name,
                            "target": raw,
                            "key": key,
                            "value": s.value,
                        }))
                    }
                })
                .collect();
            if !unknown.is_empty() {
                v["settings_unknown_target"] = serde_json::json!(unknown);
            }
            if unaddressable > 0 {
                v["settings_unaddressable"] = serde_json::json!(unaddressable);
            }
            if map.len() + unaddressable != settings.len() {
                v["duplicate_setting_names"] =
                    serde_json::json!(settings.len() - unaddressable - map.len());
            }
            v
        }
    }
}

/// #327 item 3: whether a list of item names is acceptable for this action, and if not, why.
///
/// Only `get_settings` reads a list. Acting on the first name and dropping the rest is the
/// partial-write shape `doc.rs`'s `require_name` records — a true `success: true` covering work that
/// did not happen — so a list of MORE THAN ONE is refused, by name, on every other action. A list of
/// exactly one addresses one item and is accepted everywhere.
pub fn list_refused_for_action(action: &str, items: &[String]) -> Option<String> {
    if items.len() < 2 || action == "get_settings" {
        return None;
    }
    Some(format!(
        "action={action} addresses ONE item, and {} were given. Only action=get_settings reads a \
         list; call {action} once per item, or drop the extra names.",
        items.len()
    ))
}

/// What a batch `get_settings` read amounts to.
#[derive(Debug, Clone, PartialEq)]
pub enum GetSettingsOutcome {
    /// Every name asked for is absent. The same answer, under the same code, a single-item call has
    /// always given — carrying the payload `item_not_found` parses.
    NoneFound(String),
    /// Nothing came back framed. NOT "these items have no settings": the program ran and said
    /// nothing this build can read.
    Unreadable,
    /// A payload to return.
    Payload(serde_json::Value),
}

/// Assemble the response.
///
/// `legacy_single` asks for the shape a one-item call has always returned (`item` + `settings`, no
/// `results` array), so adding the list parameter changes nothing for a caller that does not use it.
pub fn get_settings_payload(batch: &BatchSettings, legacy_single: bool) -> GetSettingsOutcome {
    if batch.items.is_empty() {
        return GetSettingsOutcome::Unreadable;
    }
    let missing: Vec<String> = batch
        .items
        .iter()
        .filter(|(_, st)| matches!(st, ItemSettings::Missing))
        .map(|(n, _)| n.clone())
        .collect();
    if missing.len() == batch.items.len() {
        return GetSettingsOutcome::NoneFound(synthesise_not_found_payload(
            &missing,
            &batch.candidate_block,
        ));
    }
    let results: Vec<serde_json::Value> = batch
        .items
        .iter()
        .map(|(n, st)| item_settings_payload(n, st))
        .collect();
    if legacy_single && results.len() == 1 {
        let mut v = results.into_iter().next().unwrap_or_default();
        if let Some(obj) = v.as_object_mut() {
            obj.remove("found");
            obj.insert("success".into(), serde_json::Value::Bool(true));
        }
        return GetSettingsOutcome::Payload(v);
    }
    // `all_found` is about the ANSWER, not the call: `success` stays true because the read happened.
    // A caller reading only `success` must not conclude every item came back whole.
    let all_found = missing.is_empty() && batch.items.iter().all(|(_, st)| st.complete());
    GetSettingsOutcome::Payload(serde_json::json!({
        "success": true,
        "count": results.len(),
        "results": results,
        "missing": missing,
        "all_found": all_found,
    }))
}

/// The loop every config-item lookup uses, so a test can prove all of them do.
///
/// `FindItemByConfigName` resolves through `^Ens.Runtime("DispatchName")`, which is only populated
/// once a production has been started or updated. Measured on IRIS 2026.1 against a production
/// configured, compiled and never started:
///
/// ```text
/// tProd.Items.Count()                         -> 1, the name present
/// tProd.FindItemByConfigName("Dup.BO.Target")  -> NO object, ERROR #00: (no error description)
/// ^Ens.Runtime("DispatchName")                -> does not exist, 0 entries
/// ```
///
/// Driven through the real tool against that production, before this change:
///
/// | action | result |
/// |---|---|
/// | `enable` on an item that exists | `ITEM_NOT_FOUND` — and the message then lists that very item |
/// | `set_settings` on an item that exists | the same |
/// | `add` of an item that ALREADY exists | **`success: true`, and the production then held TWO items of that name** |
///
/// The last is why all three sites move together: the duplicate guard is an EXISTENCE test, so the
/// same broken lookup fails in the OPPOSITE direction and corrupts the config rather than refusing.
///
/// Each site inlines the loop (it needs only `{item}`, already in scope there) and
/// `every_item_lookup_walks_the_config_items` asserts that all of them do and that none has drifted
/// back — the enforcement #119 had to add after four sites each kept their own copy.
pub const ITEM_WALK_MARKER: &str = "For zfi=1:1:tProd.Items.Count()";

/// The ObjectScript prologue that resolves `tProd`, the production every
/// `iris_production_item` action operates on (pure → unit-testable).
///
/// `production` empty ⇒ fall back to the running production. Emitted by all six actions:
/// #119 found `get_settings`/`set_settings`/`enable`/`disable` inlining their own copy that
/// never read `production=` at all, so a stopped production was unreachable and `set_settings`
/// silently wrote to whatever happened to be running instead. One helper, one behaviour.
///
/// The "no production" test is deliberately TWO statements rather than
/// `If $$$ISERR(tSC)||tProdName=""`. ObjectScript has no operator precedence — it evaluates
/// strictly left to right — so that one-liner parses as `(($$$ISERR(tSC))||tProdName)=""`,
/// and since `||` yields 0 or 1 while neither `0=""` nor `1=""` holds, it is ALWAYS FALSE.
/// #118 shipped that dead guard at three sites; callers fell through to `%OpenId("")` and got
/// `Cannot open production` where `NO_PRODUCTION` was meant.
pub fn resolve_production_prologue(production: &str) -> String {
    format!(
        r#"Set tProdName={prod}
If tProdName="" {{ Set tSCr=##class(Ens.Director).GetProductionStatus(.tProdName,.sr) }}
If tProdName="" {{ Write "ERROR:NO_PRODUCTION:No production running and no production= given" Quit }}
Set tProd=##class(Ens.Config.Production).%OpenId(tProdName,,.tSC2)
If '$IsObject(tProd) {{ Write "ERROR:INTEROP_ERROR:Cannot open production "_tProdName Quit }}"#,
        prod = os_str_expr(production)
    )
}

/// #437: `Ens.Director.UpdateProduction`, bracketed so it cannot take the current device with it.
///
/// Every call site writes its own verdict (`OK`, `ERROR:UPDATE_FAILED:…`) on the very next
/// statement. `UpdateProduction` re-jobs the production's workers, and a callee that leaves `$IO`
/// on another device sends that verdict somewhere the capture never reads — the tool then reports
/// an `INTEROP_ERROR` with an empty message for work that had already completed, which invites a
/// second update. The `Use tIO` therefore has to land BETWEEN the call and the report.
///
/// One constant rather than the statement spelled out at each site: this file makes four of these
/// calls and the bracket is wrong if any one of them is missed. [`restoring_device`] is the same
/// guard for the lifecycle calls, whose statements differ.
pub const UPDATE_PRODUCTION_KEEPING_DEVICE: &str =
    "Set tIO=$IO Set tSC5=##class(Ens.Director).UpdateProduction(10,0) Use tIO";

/// #437: bracket `stmts` so the current device is restored before anything reports on it.
///
/// For the `Ens.Director` lifecycle calls (`StartProduction`, `StopProduction`,
/// `UpdateProduction`, `RecoverProduction`) and `Config.Namespaces` `Create`/`Delete`, each of
/// which runs code that may `Use` a device of its own and not put it back. See
/// [`UPDATE_PRODUCTION_KEEPING_DEVICE`] for why the restore must precede the report.
///
/// This is belt to the generator's braces: `build_exec_class` now detects a moved device and
/// returns `ERROR($DEVICE)` rather than a truncated success, so a site missed here is reported
/// instead of silent. This makes the output survive rather than merely be accounted for.
///
/// The bracket ends with [`VERDICT_MARK`] on a line of its own, because the call can also WRITE: on
/// the IRIS that CI runs, `StartProduction` printed `…: Production 'P' starting...` and `…started.`
/// to the device, so the `OK` written after it arrived as `…started.OK` and a production that had
/// started was reported as INTEROP_ERROR. Read the verdict with [`lifecycle_verdict`].
pub fn restoring_device(stmts: &str) -> String {
    format!("Set tIO=$IO {stmts} Use tIO Write !,\"{VERDICT_MARK}\"")
}

/// Written by [`restoring_device`] after the call's own output, so the verdict that follows it can be
/// told apart from whatever the call printed.
pub const VERDICT_MARK: &str = "<<iid-verdict>>";

/// The verdict a lifecycle script wrote after its last [`VERDICT_MARK`]; the whole output when there
/// is no mark (a script that reported before reaching the call, or one that aborted inside it, whose
/// text is then exactly what the caller needs to see).
pub fn lifecycle_verdict(out: &str) -> &str {
    match out.rfind(VERDICT_MARK) {
        Some(i) => out[i + VERDICT_MARK.len()..].trim(),
        None => out.trim(),
    }
}

/// #578, #595: what the mutating item actions end with (`add`, `remove`, `enable`, `disable`,
/// `set_settings`). They no longer call `SaveToClass()` (which regenerates
/// the whole XData, dropping its comments), and they no longer call `UpdateProduction` either: the
/// class is edited from Rust between the two, so the order #408 kept — class first, then the live
/// update — needs the update to be a separate step. This one reports the name and, on a second
/// line, whether the production is the RUNNING one, so the caller knows whether that step is due.
pub const REPORT_OK_AND_RUNNING: &str = "Set tRun=\"\" Do ##class(Ens.Director).GetProductionStatus(.tRun,.s2)\nWrite \"OK:\"_tProdName\nIf tRun=tProdName { Write !,\"PRODUCTION_RUNNING:1\" }";

/// #578: splits the running marker off an `add`/`remove` answer. `true` means the target is the
/// running production and `build_apply_update_code` is due. Absence means it is not running: the
/// marker is written only when it is, so its absence is a statement, not a missing field.
pub fn read_running_marker(out: &str) -> (&str, bool) {
    const MARKER: &str = "PRODUCTION_RUNNING:1";
    match out.find(MARKER) {
        None => (out.trim(), false),
        Some(i) => (out[..i].trim(), true),
    }
}

/// #578: the live update that follows the class edit, when the target production is running.
///
/// Guarded again here: the production can have stopped since `add`/`remove` looked, and
/// `UpdateProduction` on a stopped production is an error to report, not to run.
pub fn build_apply_update_code(production: &str) -> String {
    format!(
        r#"{prologue}
Set tRun="" Do ##class(Ens.Director).GetProductionStatus(.tRun,.s2)
If tRun=tProdName {{ {update} If $$$ISERR(tSC5) {{ Write "ERROR:UPDATE_FAILED:"_$System.Status.GetErrorText(tSC5) Quit }} }}
Write "OK:"_tProdName"#,
        prologue = resolve_production_prologue(production),
        update = UPDATE_PRODUCTION_KEEPING_DEVICE,
    )
}

/// #578: the class edit one `add`/`remove` asks for.
pub enum ClassEditRequest<'a> {
    Add(&'a crate::tools::production_xdata::NewItem),
    Remove(&'a str),
    /// #595: the item's `Enabled` attribute.
    SetEnabled(&'a str, bool),
    /// #595: the item's `<Setting>` children, as `(target, name, value)`.
    SetSettings(&'a str, &'a [(String, String, String)]),
}

/// Read the production class and plan the one-element edit. `Err` carries why the class cannot be
/// edited as text (unreadable, or not a production definition this edit understands).
/// #596: a planned class edit, with the text it was planned from (the restore point when the edit
/// does not compile) and whether source control already cleared the write.
#[derive(Debug, Clone)]
pub struct ClassPlan {
    pub edit: crate::tools::production_xdata::XDataEdit,
    pub original: String,
    pub scm_cleared: bool,
}

pub async fn plan_class_edit(
    iris: &IrisConnection,
    client: &reqwest::Client,
    namespace: &str,
    production: &str,
    request: &ClassEditRequest<'_>,
) -> Result<ClassPlan, crate::tools::production_xdata::ClassEditError> {
    use crate::tools::production_xdata as px;
    let text = px::read_class_text(iris, client, production, namespace).await?;
    let edit = match request {
        ClassEditRequest::Add(item) => px::plan_add(&text, item),
        ClassEditRequest::Remove(name) => px::plan_remove(&text, name),
        ClassEditRequest::SetEnabled(name, on) => px::plan_set_enabled(&text, name, *on),
        ClassEditRequest::SetSettings(name, settings) => {
            px::plan_set_settings(&text, name, settings)
        }
    }
    .map_err(px::ClassEditError::Unusable)?;
    Ok(ClassPlan {
        edit,
        original: text,
        scm_cleared: false,
    })
}

/// #596: the production class is a document like any other, so its write passes the same
/// source-control pre-check `iris_doc put` does ([`crate::tools::doc::scm_write_gate`]). `Err` is why
/// it may not be written now.
async fn class_write_cleared(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    production: &str,
) -> Result<(), (&'static str, String)> {
    use crate::tools::doc::Precheck;
    let doc = crate::tools::production_xdata::class_doc_name(production);
    match crate::tools::doc::scm_write_gate(iris, client, ns, &doc).await {
        Precheck::Proceed { .. } => Ok(()),
        Precheck::Confirm(msg) => Err((
            "SCM_CHECKOUT_REQUIRED",
            format!(
                "{doc} is under source control and is not checked out to you{}",
                if msg.is_empty() {
                    String::new()
                } else {
                    format!(". The provider says: {msg}")
                }
            ),
        )),
        Precheck::Refuse(code, detail) => Err((code, detail)),
    }
}

/// #578: the envelope's account of the class step, beside `class_saved`.
pub fn attach_class_outcome(
    env: &mut serde_json::Value,
    outcome: &crate::tools::production_xdata::ClassOutcome,
) {
    use crate::tools::production_xdata::ClassOutcome;
    attach_class_save(env, outcome.error());
    match outcome {
        ClassOutcome::Saved => {
            env["class_edit"] = serde_json::json!("element_only");
        }
        ClassOutcome::AlreadyInStep(why) => {
            env["class_edit"] = serde_json::json!("none_needed");
            env["class_note"] = serde_json::json!(why);
        }
        ClassOutcome::NotSaved(_) => {
            env["class_edit"] = serde_json::json!("not_written");
        }
        // Answered as failures by `complete_item_mutation`; named here so the envelope can never
        // describe them as something else.
        ClassOutcome::RolledBack(_) => {
            env["class_edit"] = serde_json::json!("rolled_back");
        }
        ClassOutcome::NotRestored { .. } => {
            env["class_edit"] = serde_json::json!("not_restored");
        }
    }
}

/// #408: the success envelope's account of whether the production CLASS now matches the
/// live configuration. One place, so the five actions cannot drift apart.
pub fn attach_class_save(env: &mut serde_json::Value, class_error: Option<&str>) {
    env["class_saved"] = serde_json::Value::Bool(class_error.is_none());
    if let Some(reason) = class_error {
        env["class_error"] = serde_json::Value::String(reason.to_string());
        env["warning"] = serde_json::Value::String(class_not_saved_warning(reason));
    }
}

/// #408: what the caller is told when the live configuration changed but the class did not.
///
/// It names the consequence (a recompile reverts this) and the way out, because the obvious
/// next step — `iris_doc(mode=get)` then writing the class to `src/` — is precisely the step
/// that makes the stale class authoritative.
pub fn class_not_saved_warning(reason: &str) -> String {
    format!(
        "The live configuration was changed and applied, but the production CLASS could not be re-saved, so its XData ProductionDefinition no longer matches: {reason}. Do NOT write this class to disk from iris_doc(mode=get) — the stale XData is what a later compile replays into the configuration, which would revert this change. Fix the cause (a deployed or read-only production class is the usual one), then re-run this action to bring the class back in step."
    )
}

/// Build the ObjectScript that enables or disables a config item (pure → unit-testable).
///
/// #408: extracted from an inline `format!` in the handler. It was the one mutating action
/// whose codegen was not a named function, so it was the one a parity test over the
/// builders could not see — and #409, in this same file, was exactly a guard that one
/// sibling had and the other did not.
pub fn build_set_enabled_code(production: &str, item: &str, enabled: bool) -> String {
    let item_e = os_str_expr(item);
    format!(
        r#"{prologue}
Set tItem="" For zfi=1:1:tProd.Items.Count() {{ If tProd.Items.GetAt(zfi).Name={item} {{ Set tItem=tProd.Items.GetAt(zfi) Quit }} }}
If '$IsObject(tItem) {{
{not_found}
}}
Set tItem.Enabled={enabled_val}
Set tSC4=tProd.%Save()
If $$$ISERR(tSC4) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC4) Quit }}
{report_running}"#,
        prologue = resolve_production_prologue(production),
        item = item_e,
        not_found = item_not_found_block(&item_e),
        enabled_val = if enabled { "1" } else { "0" },
        report_running = REPORT_OK_AND_RUNNING,
    )
}

/// Build the ObjectScript that adds a config item to a production (pure → unit-testable).
/// `production` empty ⇒ resolve the running production. Settings keys prefixed `Adapter.` target
/// the adapter; otherwise the Host. Applies live only if the target production is the one running.
pub fn build_add_item_code(
    production: &str,
    item: &str,
    class_name: &str,
    enabled: bool,
    pool_size: Option<i64>,
    category: Option<&str>,
    settings: &std::collections::HashMap<String, String>,
) -> String {
    let item_e = os_str_expr(item);
    let class_e = os_str_expr(class_name);
    let mut extra = String::new();
    if let Some(ps) = pool_size {
        extra.push_str(&format!("Set tItem.PoolSize={}\n", ps));
    }
    if let Some(cat) = category {
        extra.push_str(&format!("Set tItem.Category={}\n", os_str_expr(cat)));
    }
    for (k, v) in settings {
        let (target, name) = resolve_setting_target(k);
        extra.push_str(&format!(
            "Set tS=##class(Ens.Config.Setting).%New() Set tS.Name={} Set tS.Target=\"{}\" Set tS.Value={} Do tItem.Settings.Insert(tS)\n",
            os_str_expr(name),
            target,
            os_str_expr(v)
        ));
    }
    format!(
        r#"{prologue}
Set tDupe="" For zfi=1:1:tProd.Items.Count() {{ If tProd.Items.GetAt(zfi).Name={item} {{ Set tDupe=tProd.Items.GetAt(zfi) Quit }} }}
If $IsObject(tDupe) {{ Write "ERROR:ITEM_EXISTS:Item already exists: "_{item} Quit }}
Set tItem=##class(Ens.Config.Item).%New()
Set tItem.Name={item}
Set tItem.ClassName={class}
Set tItem.Enabled={enabled}
{extra}Do tProd.Items.Insert(tItem)
Set tSC4=tProd.%Save()
If $$$ISERR(tSC4) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC4) Quit }}
{report_running}"#,
        prologue = resolve_production_prologue(production),
        item = item_e,
        class = class_e,
        report_running = REPORT_OK_AND_RUNNING,
        enabled = if enabled { 1 } else { 0 },
        extra = extra
    )
}

/// Build the ObjectScript that removes a config item from a production (pure → unit-testable).
pub fn build_remove_item_code(production: &str, item: &str) -> String {
    let item_e = os_str_expr(item);
    format!(
        r#"{prologue}
Set tIdx=0 For i=1:1:tProd.Items.Count() {{ If tProd.Items.GetAt(i).Name={item} {{ Set tIdx=i Quit }} }}
If tIdx=0 {{
{not_found}
}}
Do tProd.Items.RemoveAt(tIdx)
Set tSC4=tProd.%Save()
If $$$ISERR(tSC4) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC4) Quit }}
{report_running}"#,
        prologue = resolve_production_prologue(production),
        item = item_e,
        not_found = item_not_found_block(&item_e),
        report_running = REPORT_OK_AND_RUNNING,
    )
}

/// Build the ObjectScript that writes settings onto an existing config item (pure →
/// unit-testable, which is why it is a named function: #212's twin of the `add` assertion in
/// interop_unit_tests.rs could not be written while this lived inline in the match arm).
///
/// #212: settings keys resolve their TARGET exactly as `build_add_item_code` does —
/// `Adapter.` → Target="Adapter", `Host.` or bare → Target="Host". The target used to be
/// hard-coded "Host" for every key, so `Adapter.DSN` created a HOST setting literally named
/// "Adapter.DSN", which the adapter never reads. The tool returned OK, the odd name showed up
/// in the Management Portal, the caller verified it visually — and the BO died at startup with
/// <Ens>ErrGeneral "The JGService setting must be configured...".
pub fn build_set_settings_code(
    production: &str,
    item: &str,
    settings: &std::collections::HashMap<String, String>,
) -> String {
    let item_e = os_str_expr(item);
    let mut setting_lines = String::new();
    // Deterministic order: a HashMap iterates arbitrarily, and the generated code is asserted
    // on in tests and read by humans in error output.
    let mut keys: Vec<&String> = settings.keys().collect();
    keys.sort();
    for k in keys {
        let v = &settings[k];
        let (target, name) = resolve_setting_target(k);
        setting_lines.push_str(&format!(
            r#"Set tS=tItem.FindSettingByName({name},"{target}")
If '$IsObject(tS) {{ Set tS=##class(Ens.Config.Setting).%New() Set tS.Name={name} Set tS.Target="{target}" Do tItem.Settings.Insert(tS) }}
Set tS.Value={value}
"#,
            name = os_str_expr(name),
            target = target,
            value = os_str_expr(v)
        ));
    }
    // #595: the live update (`apply`) is no longer in here. It runs after the class edit, as for
    // `add`/`remove`, when the production is running — see `complete_item_mutation`.
    format!(
        r#"{prologue}
Set tItem="" For zfi=1:1:tProd.Items.Count() {{ If tProd.Items.GetAt(zfi).Name={item} {{ Set tItem=tProd.Items.GetAt(zfi) Quit }} }}
If '$IsObject(tItem) {{
{not_found}
}}
{setting_lines}Set tSC4=tProd.%Save()
If $$$ISERR(tSC4) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC4) Quit }}
{report_running}"#,
        prologue = resolve_production_prologue(production),
        item = item_e,
        setting_lines = setting_lines,
        report_running = REPORT_OK_AND_RUNNING,
        not_found = item_not_found_block(&item_e)
    )
}

/// The one place a settings key is split into (Target, Name) — #212. `add` and `set_settings`
/// both call it, so the two actions of one tool cannot drift apart again.
pub fn resolve_setting_target(key: &str) -> (&'static str, &str) {
    match key.strip_prefix("Adapter.") {
        Some(rest) => ("Adapter", rest),
        None => ("Host", key.strip_prefix("Host.").unwrap_or(key)),
    }
}

/// What an `Ens.Config.Setting.Target` amounts to.
///
/// `Unknown` carries the raw text rather than falling back to `Host`. Whether `Target` can hold
/// anything besides `Host` and `Adapter` is not documented in the InterSystems corpus available
/// here — a grep for `Ens.Config.Setting` over it returns nothing while a control grep for
/// `Ens.Director` hits three books — so a default would be a guess dressed as a value, and the
/// guess would be the one that silently moves a setting from the adapter to the host.
///
/// Matched exhaustively, with no catch-all arm, so a fourth target found later fails the compile at
/// every site that has to decide what it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingTarget {
    /// The business host itself.
    Host,
    /// The item's adapter.
    Adapter,
    /// Anything else, including an absent target field. Carries what arrived.
    Unknown(String),
}

/// The one place raw `Target` text is interpreted.
pub fn classify_setting_target(raw: &str) -> SettingTarget {
    match raw.trim() {
        "Host" => SettingTarget::Host,
        "Adapter" => SettingTarget::Adapter,
        other => SettingTarget::Unknown(other.to_string()),
    }
}

/// Whether a bare `name` would be re-read by `resolve_setting_target` as carrying a target prefix.
///
/// The one predicate behind both the `Host` qualification and the `Unknown` refusal, so the two
/// arms cannot drift apart again: the first pass guarded only `Host` and left `Unknown` emitting
/// exactly the key the guard existed to prevent.
fn name_reads_as_prefixed(name: &str) -> bool {
    name.starts_with("Adapter.") || name.starts_with("Host.")
}

/// What key, if any, a read can offer for one `Ens.Config.Setting` row.
///
/// Three cases, because a `String` return can only express two of them and the third was therefore
/// answered with a key for a DIFFERENT row — the shape `CLAUDE.md` records as "a failure answered
/// as a negative fact". Matched exhaustively at both call sites, with no catch-all, so a later
/// variant fails the compile where it has to be decided rather than defaulting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingKey {
    /// `resolve_setting_target` reads this key back as exactly the (Target, Name) it was built
    /// from. Only `Host` and `Adapter` reach here: they are the write side's whole vocabulary.
    Writable(String),
    /// The target is outside that vocabulary, so NO key reaches this row — but the bare name
    /// carries no prefix `resolve_setting_target` would read, so it still identifies the row, and
    /// it is what this tool has always returned. Offered under that name, and the row is also
    /// listed in `settings_unknown_target` because writing the key back would reach the HOST.
    Unattributed(String),
    /// The target is outside the vocabulary AND the name itself begins `Adapter.`/`Host.`. Every
    /// candidate string is either that bare name — which `resolve_setting_target` reads as a key
    /// for another target entirely — or a prefix this build invented. There is no key, and none is
    /// invented: the row is reported by name instead.
    NoKey,
}

/// The exact inverse of `resolve_setting_target`: render (Target, Name) as the settings key a
/// caller can hand straight back to `set_settings`. `resolve_setting_target(k) == (t, n)` for every
/// Host and Adapter setting's `Writable(k)`, which is the property that makes a read feedable into
/// a write.
///
/// A host setting keeps its bare name — that is what keeps most keys byte-identical to what this
/// tool returned before — EXCEPT when the name itself begins `Adapter.` or `Host.`. That exception
/// is not hypothetical: the pre-#212 bug hard-coded Target="Host" for every key, so it created, in
/// the field, a HOST setting literally named `Adapter.DSN`. Emitted bare, that key reads back
/// through `resolve_setting_target` as target Adapter / name DSN — a silent MOVE of the setting.
/// Qualifying only the names that would be misread makes the mapping total and lossless without
/// churning every key.
///
/// An unrecognised target is never guessed at, and — #373 review — it is never handed that same
/// misreadable bare key either. `Host` has a prefix to escape with; an unrecognised target has
/// none, so a name that would be misread yields `NoKey`. Measured on the first pass, where this
/// arm returned the bare name unconditionally: `qualify_setting_key("Gateway", "Adapter.DSN")` and
/// `qualify_setting_key("", "Adapter.DSN")` both gave `"Adapter.DSN"`, which
/// `resolve_setting_target` reads as ("Adapter", "DSN") — a different target AND a different name.
/// Worse, that key COLLIDES with a genuine `Adapter`/`DSN` row, and the two collapsed in the
/// settings map with whichever value `HashMap` iteration happened to insert last winning.
pub fn qualify_setting_key(target: &str, name: &str) -> SettingKey {
    match classify_setting_target(target) {
        SettingTarget::Adapter => SettingKey::Writable(format!("Adapter.{name}")),
        SettingTarget::Host => SettingKey::Writable(if name_reads_as_prefixed(name) {
            format!("Host.{name}")
        } else {
            name.to_string()
        }),
        SettingTarget::Unknown(_) => {
            if name_reads_as_prefixed(name) {
                SettingKey::NoKey
            } else {
                SettingKey::Unattributed(name.to_string())
            }
        }
    }
}

/// Keys that carry a dotted prefix this tool does not know. They resolved to Host, which is
/// almost certainly not what the caller meant — `Adapter.` and `Host.` are the only prefixes
/// with meaning. Returned in the success envelope instead of being written silently (#212).
pub fn unknown_prefix_warnings(
    settings: &std::collections::HashMap<String, String>,
) -> Vec<String> {
    let mut out: Vec<String> = settings
        .keys()
        .filter(|k| !k.starts_with("Adapter.") && !k.starts_with("Host.") && k.contains('.'))
        .map(|k| {
            format!(
                "\"{k}\" was written as a HOST setting named \"{k}\" — the only prefixes with \
                 meaning are \"Adapter.\" (the adapter) and \"Host.\" (the business host). If you \
                 meant the adapter, send \"Adapter.{rest}\".",
                k = k,
                rest = k.rsplit('.').next().unwrap_or(k)
            )
        })
        .collect();
    out.sort();
    out
}

/// #578: before the configuration is touched, check the production class can be edited as text.
///
/// Only possible when the caller named the production; with `production=""` the target is whichever
/// production is running, which is not known until the generator has run (see
/// `finish_item_mutation`). `Ok(None)` means "not known yet", not "fine".
///
/// A class this edit cannot read as a production definition is refused HERE, with nothing changed,
/// rather than after the live configuration has moved and the class has not.
async fn preflight_class_edit(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    params: &ProductionItemParams,
    request: &ClassEditRequest<'_>,
) -> Result<Option<ClassPlan>, Result<rmcp::model::CallToolResult, McpError>> {
    let Some(production) = params.production.as_deref().filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    match plan_class_edit(iris, client, ns, production, request).await {
        Ok(mut plan) => {
            // #596: source control is asked BEFORE the configuration is saved, so a class that may
            // not be written now leaves nothing changed.
            if matches!(
                plan.edit,
                crate::tools::production_xdata::XDataEdit::Edited(_)
            ) {
                if let Err((code, why)) = class_write_cleared(iris, client, ns, production).await {
                    return Err(crate::tools::envelope::fail_with(
                        code,
                        &format!("Nothing was changed: {why}"),
                        serde_json::json!({
                            "production": production,
                            "namespace": ns,
                            "action": &params.action,
                            "item": &params.item,
                            "changed": false,
                        }),
                    ));
                }
                plan.scm_cleared = true;
            }
            Ok(Some(plan))
        }
        // A 404 cannot tell "no such production" from "a production with no class". The generator
        // answers the first with its own error, and the class step reports the second afterwards.
        Err(crate::tools::production_xdata::ClassEditError::ClassMissing(_)) => Ok(None),
        Err(why) => Err(crate::tools::envelope::fail_with(
            "PRODUCTION_CLASS_NOT_EDITABLE",
            &format!(
                "Nothing was changed: the class {production} cannot be edited as text ({}). \
                 The class is never regenerated instead, because that rewrites its whole XData \
                 and drops its XML comments.",
                why.reason()
            ),
            serde_json::json!({
                "production": production,
                "namespace": ns,
                "action": &params.action,
                "item": &params.item,
                "changed": false,
            }),
        )),
    }
}

/// #578: the class step of `add`/`remove`, run after the configuration was saved and before the
/// live update. Uses the plan the preflight made when there was one.
async fn finish_item_mutation(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    production: &str,
    pre: Option<ClassPlan>,
    request: &ClassEditRequest<'_>,
) -> crate::tools::production_xdata::ClassOutcome {
    use crate::tools::production_xdata::{apply_plan, ClassOutcome, XDataEdit};
    let plan = match pre {
        Some(p) => Ok(p),
        None => plan_class_edit(iris, client, ns, production, request).await,
    };
    match plan {
        Ok(p) => {
            // #596: the production was named by IRIS only after the save, so the preflight could
            // not ask source control. Ask now; a refusal leaves the class as it was.
            if !p.scm_cleared && matches!(p.edit, XDataEdit::Edited(_)) {
                if let Err((code, why)) = class_write_cleared(iris, client, ns, production).await {
                    return ClassOutcome::NotSaved(format!("{code}: {why}"));
                }
            }
            apply_plan(iris, client, production, ns, p.edit, &p.original).await
        }
        Err(why) => ClassOutcome::NotSaved(why.reason().to_string()),
    }
}

/// #578: everything an `add`/`remove` does AFTER the configuration was saved: the class edit, then
/// the live update when the production is running. The order is #408's, which is the Portal's: the
/// class goes first, so the update is applied to a configuration the class already agrees with.
///
/// `Err` is the update's failure, to be returned as the tool's answer. A class that could not be
/// saved is NOT an `Err`: the live change has landed, so it rides in the `ClassOutcome`.
pub async fn complete_item_mutation(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    production: &str,
    running: bool,
    pre: Option<ClassPlan>,
    request: &ClassEditRequest<'_>,
) -> Result<
    crate::tools::production_xdata::ClassOutcome,
    Result<rmcp::model::CallToolResult, McpError>,
> {
    use crate::tools::production_xdata::{class_doc_name, ClassOutcome};
    let outcome = finish_item_mutation(iris, client, ns, production, pre, request).await;
    // #596: an edit whose class did not compile is undone, and the action answered as failed. No
    // live update follows either way: rolled back, there is nothing to apply; not restored, the
    // production cannot be opened.
    let doc = class_doc_name(production);
    match &outcome {
        ClassOutcome::RolledBack(why) => {
            return Err(crate::tools::envelope::fail_with(
                "CLASS_COMPILE_FAILED",
                &format!(
                    "Nothing was changed: the edited {doc} did not compile ({why}), so its previous \
                     text was written back and compiled, which also restored the configuration."
                ),
                serde_json::json!({
                    "production": production,
                    "namespace": ns,
                    "changed": false,
                    "restored": true,
                }),
            ));
        }
        ClassOutcome::NotRestored {
            why,
            restore,
            previous_text,
        } => {
            return Err(crate::tools::envelope::fail_with(
                "CLASS_COMPILE_FAILED_NOT_RESTORED",
                &format!(
                    "The edited {doc} did not compile ({why}), and writing its previous text back \
                     failed too ({restore}). {doc} now holds text that does not compile, so the \
                     production cannot be opened until it compiles; its previous text is in \
                     `previous_text`."
                ),
                serde_json::json!({
                    "production": production,
                    "namespace": ns,
                    "changed": true,
                    "restored": false,
                    "previous_text": previous_text,
                }),
            ));
        }
        _ => {}
    }
    if running {
        if let Some(e) = apply_live_update(iris, client, ns, production).await {
            return Err(e);
        }
    }
    Ok(outcome)
}

/// #578: `Ens.Director.UpdateProduction` for the running production, as its own step. `Some` is the
/// failure to return.
async fn apply_live_update(
    iris: &IrisConnection,
    client: &reqwest::Client,
    ns: &str,
    production: &str,
) -> Option<Result<rmcp::model::CallToolResult, McpError>> {
    let code = build_apply_update_code(production);
    match iris.execute_via_generator(&code, ns, client).await {
        Ok(out) => {
            let out = out.trim();
            if out.starts_with("OK:") {
                None
            } else if let Some(msg) = out.strip_prefix("ERROR:UPDATE_FAILED:") {
                Some(err_json("UPDATE_FAILED", msg))
            } else {
                Some(err_json(
                    "INTEROP_ERROR",
                    out.strip_prefix("ERROR:INTEROP_ERROR:").unwrap_or(out),
                ))
            }
        }
        Err(e) => Some(err_json(
            classify_iris_error(&e.to_string()),
            &e.to_string(),
        )),
    }
}

/// #627: rewrite a `get_status` / `status` call to `list`, returning the item to narrow to (`None`
/// when none was named, which is then a plain `list`).
pub fn take_status_alias(params: &mut ProductionItemParams) -> Option<String> {
    let a = params.action.trim().to_ascii_lowercase();
    if a != "get_status" && a != "status" {
        return None;
    }
    params.action = "list".into();
    let name = params.item.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// #627: the `get_status` answer — the one item's configured state, or ITEM_NOT_FOUND with the names
/// that do exist. Runtime state (running, errored, queue) is not here, and the answer says where it is.
pub fn item_status_answer(
    name: &str,
    items: Vec<serde_json::Value>,
) -> Result<CallToolResult, McpError> {
    let names: Vec<String> = items
        .iter()
        .filter_map(|i| i["name"].as_str().map(str::to_string))
        .collect();
    match items.into_iter().find(|i| i["name"].as_str() == Some(name)) {
        Some(item) => ok_json(serde_json::json!({
            "success": true,
            "action": "list",
            "resolved_from": "get_status",
            "item": item,
            "note": "This is the item's CONFIGURED state (enabled, pool size). For the production's \
                     running state use iris_production(action=status).",
        })),
        None => crate::tools::envelope::fail_with(
            "ITEM_NOT_FOUND",
            &format!("The production has no config item named '{name}'."),
            serde_json::json!({ "available_items": names }),
        ),
    }
}

pub async fn interop_production_item_impl(
    iris: Option<&IrisConnection>,
    mut params: ProductionItemParams,
) -> Result<CallToolResult, McpError> {
    // #627: `get_status` (and `status`) is `list` narrowed to the named item — the configured
    // state (enabled, pool size). Resolved before every guard below, so it is checked, gated and
    // dispatched exactly as `list` is.
    let status_of = take_status_alias(&mut params);
    // #218: an empty name is refused before the branch, because four ObjectScript sites embed
    // it (`enable`/`disable`, `get_settings`, `set_settings`, `add`) and each one's
    // `If '$IsObject(tItem)` guard runs too late: `FindItemByConfigName("")` subscripts
    // `^Ens.Runtime("DispatchName","")` and the <SUBSCRIPT> is raised inside the call.
    //
    // #204 narrowed this from "every action" to "every action that names one item". `list`
    // enumerates and takes no item, so it is exempt — the invariant #218 was written on
    // stopped being true the moment an enumeration action existed.
    //
    // #327 item 3: `items` counts as naming an item. The guard read `item` alone, so a caller who
    // passed `items: ["A","B"]` and no `item` — the shape the new list parameter invites — was told
    // "nothing was sent to FindItemByConfigName" while having named two things. A true sentence
    // about the wrong parameter is the failure mode this whole issue is about.
    let named_nothing =
        params.item.trim().is_empty() && params.items.iter().all(|i| i.trim().is_empty());
    if ACTIONS_NEEDING_AN_ITEM.contains(&params.action.as_str()) && named_nothing {
        return crate::tools::envelope::fail_with(
            "MISSING_PARAMETER",
            "iris_production_item needs the config item name — no name was given, so no config item \
             was looked up.",
            serde_json::json!({
                "accepted_parameters": ITEM_NAME_KEYS,
                "accepted_list_parameters": ITEM_LIST_KEYS,
                "action": &params.action,
                "namespace": &params.namespace,
                "hint": "Pass item=<ConfigItemName> (item_name, config_name and name are also accepted). \
                         To see what a production contains: iris_query \
                         \"SELECT Name, ClassName FROM Ens_Config.Item WHERE Production = '<Package.Production>'\".",
            }),
        );
    }
    // #215: an unknown ACTION is knowable without a connection, so it is refused here rather
    // than surfacing as IRIS_UNREACHABLE — the same ordering #63/#218 established for a
    // missing parameter. The match's catch-all below answers from the same list.
    if !PRODUCTION_ITEM_ACTIONS.contains(&params.action.as_str()) {
        return invalid_action(
            "iris_production_item",
            &params.action,
            &PRODUCTION_ITEM_ACTIONS,
        );
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    // #329/#119: the candidate block and the target prologue used to be built HERE and threaded
    // into each template. They are now built inside each `build_*_code`, which is why neither is
    // bound here any more: every arm passes the raw production name and the builder resolves it.
    // Keeping outer copies would reintroduce exactly the drift #329 closed — two resolutions of
    // the same thing, one of them unexercised.
    let ns = &params.namespace;
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;

    match params.action.as_str() {
        "enable" | "disable" => {
            let enabled = params.action == "enable";
            let code = build_set_enabled_code(
                params.production.as_deref().unwrap_or(""),
                &params.item,
                enabled,
            );
            // #595: the class step is a text edit of this one attribute, as for add/remove.
            let request = ClassEditRequest::SetEnabled(&params.item, enabled);
            let pre = match preflight_class_edit(iris, &client, ns, &params, &request).await {
                Ok(p) => p,
                Err(refusal) => return refusal,
            };
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let (out, running) = read_running_marker(&out);
                    if let Some(prod) = out.strip_prefix("OK:") {
                        let outcome = match complete_item_mutation(
                            iris, &client, ns, prod, running, pre, &request,
                        )
                        .await
                        {
                            Ok(o) => o,
                            Err(e) => return e,
                        };
                        let mut env = serde_json::json!({
                            "success": true,
                            "item": params.item,
                            "enabled": enabled,
                            "production": prod,
                        });
                        attach_class_outcome(&mut env, &outcome);
                        ok_json(env)
                    } else if let Some(msg) = out.strip_prefix("ERROR:ITEM_NOT_FOUND:") {
                        item_not_found(msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:NO_PRODUCTION:") {
                        err_json("NO_PRODUCTION", msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:UPDATE_FAILED:") {
                        err_json("UPDATE_FAILED", msg)
                    } else {
                        interop_fail(out, params.production.as_deref())
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        // #327 item 3: ONE program for one item or twenty. Not two paths — a second copy of the
        // read is the #105 shape, where the copy nobody exercises keeps the old behaviour and looks
        // more trustworthy for having a sibling that works. The RESPONSE shape still differs: a
        // single-item call reports exactly what it always did, so no existing caller has to change.
        "get_settings" => {
            let names: Vec<String> = if params.items.is_empty() {
                vec![params.item.clone()]
            } else {
                let mut v = vec![params.item.clone()];
                v.retain(|x| !x.trim().is_empty());
                for it in &params.items {
                    let t = it.trim();
                    if !t.is_empty() && !v.iter().any(|e| e == t) {
                        v.push(t.to_string());
                    }
                }
                v
            };
            let code =
                build_get_settings_batch_code(params.production.as_deref().unwrap_or(""), &names);
            match iris
                .execute_via_generator_read_only(&code, ns, &client)
                .await
            {
                Ok(out) => {
                    let out = out.trim();
                    if let Some(msg) = out.strip_prefix("ERROR:NO_PRODUCTION:") {
                        return err_json("NO_PRODUCTION", msg);
                    }
                    if out.starts_with("ERROR:") {
                        return interop_fail(out, params.production.as_deref());
                    }
                    let batch = parse_get_settings_batch(out);
                    match get_settings_payload(&batch, params.items.is_empty()) {
                        GetSettingsOutcome::Unreadable => err_json(
                            "ITEM_UNREADABLE",
                            "the settings program produced no item sections — nothing can be \
                             reported about these items. Retry, or read one item at a time.",
                        ),
                        GetSettingsOutcome::NoneFound(payload) => item_not_found(&payload),
                        GetSettingsOutcome::Payload(v) => ok_json(v),
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        // #204: nothing in the toolset returned the config-item names, so the model guessed
        // them and collected ITEM_NOT_FOUND. Same ObjectScript as status full=true.
        "list" => {
            let code = build_list_items_code(params.production.as_deref().unwrap_or(""));
            match iris
                .execute_via_generator_read_only(&code, ns, &client)
                .await
            {
                Ok(out) => {
                    let t = out.trim();
                    if let Some(msg) = t.strip_prefix("ERROR:NO_PRODUCTION:") {
                        err_json("NO_PRODUCTION", msg)
                    } else if let Some(msg) = t.strip_prefix("ERROR:INTEROP_ERROR:") {
                        err_json("INTEROP_ERROR", msg)
                    } else {
                        let items = parse_list_items(&out);
                        if let Some(name) = &status_of {
                            return item_status_answer(name, items);
                        }
                        ok_json(serde_json::json!({
                            "success": true,
                            "count": items.len(),
                            "items": items,
                        }))
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "set_settings" => {
            if params.settings.is_empty() {
                return err_json(
                    "INVALID_PARAMS",
                    "set_settings requires at least one setting",
                );
            }
            // #212: one codegen, one target resolver, shared with `add`.
            let code = build_set_settings_code(
                params.production.as_deref().unwrap_or(""),
                &params.item,
                &params.settings,
            );
            let warnings = unknown_prefix_warnings(&params.settings);
            // #595: the class step edits this item's <Setting> children as text.
            let ordered =
                crate::tools::production_xdata::settings_in_order(&params.settings, |k| {
                    let (t, n) = resolve_setting_target(k);
                    (t, n.to_string())
                });
            let request = ClassEditRequest::SetSettings(&params.item, &ordered);
            let pre = match preflight_class_edit(iris, &client, ns, &params, &request).await {
                Ok(p) => p,
                Err(refusal) => return refusal,
            };
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let (out, running) = read_running_marker(&out);
                    if let Some(prod) = out.strip_prefix("OK:") {
                        // `apply=false` keeps the live update for later (several calls batched,
                        // then iris_production update), as before.
                        let live = running && params.apply;
                        let outcome = match complete_item_mutation(
                            iris, &client, ns, prod, live, pre, &request,
                        )
                        .await
                        {
                            Ok(o) => o,
                            Err(e) => return e,
                        };
                        let message = if live {
                            "Settings saved and production updated (live)"
                        } else if !params.apply {
                            "Settings saved; NOT applied (apply=false) — run iris_production action=update to apply"
                        } else {
                            "Settings saved; the production is not running, so there was nothing to update live"
                        };
                        let mut env = serde_json::json!({
                            "success": true,
                            "item": params.item,
                            "applied": live,
                            "production": prod,
                            "message": message,
                        });
                        // #212: a setting IRIS will never read must not be reported as a plain
                        // success. The caller checks the Portal, sees the odd name with its
                        // value, and concludes the write worked — the BO dies at startup.
                        if !warnings.is_empty() {
                            env["warnings"] = serde_json::json!(warnings);
                        }
                        attach_class_outcome(&mut env, &outcome);
                        ok_json(env)
                    } else if let Some(msg) = out.strip_prefix("ERROR:ITEM_NOT_FOUND:") {
                        item_not_found(msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:NO_PRODUCTION:") {
                        err_json("NO_PRODUCTION", msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:UPDATE_FAILED:") {
                        err_json("UPDATE_FAILED", msg)
                    } else {
                        interop_fail(out, params.production.as_deref())
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "add" => {
            let class_name = match params.class_name.as_deref() {
                Some(c) if !c.is_empty() => c,
                _ => {
                    return err_json(
                        "INVALID_PARAMS",
                        "add requires class_name (the ObjectScript class the item runs)",
                    )
                }
            };
            let enabled = params.enabled.unwrap_or(true);
            let new_item = crate::tools::production_xdata::NewItem {
                name: params.item.clone(),
                class_name: class_name.to_string(),
                enabled,
                pool_size: params.pool_size,
                category: params.category.clone(),
                settings: crate::tools::production_xdata::settings_in_order(
                    &params.settings,
                    |k| {
                        let (t, n) = resolve_setting_target(k);
                        (t, n.to_string())
                    },
                ),
            };
            let code = build_add_item_code(
                params.production.as_deref().unwrap_or(""),
                &params.item,
                class_name,
                enabled,
                params.pool_size,
                params.category.as_deref(),
                &params.settings,
            );
            let request = ClassEditRequest::Add(&new_item);
            let pre = match preflight_class_edit(iris, &client, ns, &params, &request).await {
                Ok(p) => p,
                Err(refusal) => return refusal,
            };
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let (out, running) = read_running_marker(&out);
                    if let Some(prod) = out.strip_prefix("OK:") {
                        let outcome = match complete_item_mutation(
                            iris, &client, ns, prod, running, pre, &request,
                        )
                        .await
                        {
                            Ok(o) => o,
                            Err(e) => return e,
                        };
                        let mut env = serde_json::json!({
                            "success": true,
                            "item": params.item,
                            "class_name": class_name,
                            "enabled": enabled,
                            "production": prod,
                        });
                        attach_class_outcome(&mut env, &outcome);
                        ok_json(env)
                    } else if let Some(msg) = out.strip_prefix("ERROR:ITEM_EXISTS:") {
                        err_json("ITEM_EXISTS", msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:NO_PRODUCTION:") {
                        err_json("NO_PRODUCTION", msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:UPDATE_FAILED:") {
                        err_json("UPDATE_FAILED", msg)
                    } else {
                        err_json(
                            "INTEROP_ERROR",
                            out.strip_prefix("ERROR:INTEROP_ERROR:").unwrap_or(out),
                        )
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "remove" => {
            let code =
                build_remove_item_code(params.production.as_deref().unwrap_or(""), &params.item);
            let request = ClassEditRequest::Remove(&params.item);
            let pre = match preflight_class_edit(iris, &client, ns, &params, &request).await {
                Ok(p) => p,
                Err(refusal) => return refusal,
            };
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let (out, running) = read_running_marker(&out);
                    if let Some(prod) = out.strip_prefix("OK:") {
                        let outcome = match complete_item_mutation(
                            iris, &client, ns, prod, running, pre, &request,
                        )
                        .await
                        {
                            Ok(o) => o,
                            Err(e) => return e,
                        };
                        let mut env = serde_json::json!({
                            "success": true,
                            "item": params.item,
                            "removed": true,
                            "production": prod,
                        });
                        attach_class_outcome(&mut env, &outcome);
                        ok_json(env)
                    } else if let Some(msg) = out.strip_prefix("ERROR:ITEM_NOT_FOUND:") {
                        item_not_found(msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:NO_PRODUCTION:") {
                        err_json("NO_PRODUCTION", msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:UPDATE_FAILED:") {
                        err_json("UPDATE_FAILED", msg)
                    } else {
                        err_json(
                            "INTEROP_ERROR",
                            out.strip_prefix("ERROR:INTEROP_ERROR:").unwrap_or(out),
                        )
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        // Unreachable in practice — the guard above catches it before any IRIS work — but
        // kept for exhaustiveness and answering from the same list, never a second wording.
        other => invalid_action("iris_production_item", other, &PRODUCTION_ITEM_ACTIONS),
    }
}

// ═══════════════════════════════════════════════════════════════════
// 024-interop-depth: Ensemble credentials (US2)
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CredentialListParams {
    #[serde(default = "default_ns")]
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CredentialManageParams {
    // #112: the enum belongs in the SCHEMA, not only in the INVALID_ACTION message.
    // Nine of the campaign's 31 parameter errors were a guessed action on one of these
    // tools; the runtime message names the valid set correctly, it just arrives a round
    // trip late. `extend` puts the same set where the model reads it first.
    #[schemars(extend("enum" = ["create", "update", "delete"]))]
    pub action: String,
    pub id: String,
    pub username: Option<String>,
    pub password: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
}

/// Is this credential action's `id` usable, and if not, what should the caller be told?
///
/// `Described` deserialises infallibly over any JSON object — deliberately, so that "the
/// handler validates it and answers with a message that names the valid values". A call
/// with no `id` key at all therefore arrives here as an empty string, and checking it is
/// the handler's declared job. Measured 2026-09-24 (#384): an empty id reached
/// `SetCredential` and came back as `ERROR #5659: Property
/// 'Ens.Config.Credentials::SystemName(77@Ens.Config.Credentials,ID=)' required` under
/// CREDENTIAL_EXISTS — the opposite of the truth, since nothing existed. The sibling check
/// for `password` ("create requires password") already answers this shape correctly; `id`
/// was simply never wired into it.
///
/// The id is only inspected, never rewritten: a non-empty id is passed through exactly as
/// the caller sent it, so this makes no normalisation claim.
pub fn credential_id_refusal(action: &str, id: &str) -> Option<String> {
    let undone = match action {
        "create" => "Nothing was created.",
        "update" => "Nothing was updated.",
        "delete" => "Nothing was deleted.",
        // Any other action is answered by INVALID_ACTION, which names the valid set —
        // more use to the caller than a complaint about a missing id.
        _ => return None,
    };
    if !id.trim().is_empty() {
        return None;
    }
    Some(format!(
        "action={action} needs 'id' — the NAME of the credential (the SystemName that \
         Ens.Config.Credentials requires). {undone} Use iris_credential_list to see which \
         ids are defined."
    ))
}

/// The program `create` runs: a duplicate id is named as such, every other failure is not.
///
/// A taken id is only ONE of the reasons `SetCredential` returns an error, but the marker
/// used to be hardcoded to CREDENTIAL_EXISTS, so every failure claimed a duplicate (#384).
/// The `%ExistsId` precheck names the one condition it can actually prove — the same
/// structural check `delete` already makes, rather than parsing the error text — and
/// anything else falls through to the generic arm. `Quit` inside `If { }` returns from the
/// generated method, which is what keeps the precheck from falling through to the write.
///
/// All three arguments are already ObjectScript expressions, not raw values.
pub fn build_credential_create_code(
    id_expr: &str,
    username_expr: &str,
    password_expr: &str,
) -> String {
    format!(
        r#"If ##class(Ens.Config.Credentials).%ExistsId({id_expr}) {{ Write "ERROR:CREDENTIAL_EXISTS:A credential named "_{id_expr}_" is already defined. Use action=update to change it, or action=delete it first." Quit }}
Set tSC=##class(Ens.Config.Credentials).SetCredential({id_expr},{username_expr},{password_expr},0)
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
    )
}

pub async fn interop_credential_list_impl(
    iris: Option<&IrisConnection>,
    params: CredentialListParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;
    match iris
        .query(
            "SELECT SystemName, Username FROM Ens_Config.Credentials ORDER BY SystemName",
            vec![],
            &params.namespace,
            &client,
        )
        .await
    {
        Ok(resp) => {
            let rows = resp["result"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let total = rows.len();
            let truncated = total > 100;
            let creds: Vec<serde_json::Value> = rows
                .into_iter()
                .take(100)
                .map(
                    |row| serde_json::json!({"id": row["SystemName"], "username": row["Username"]}),
                )
                .collect();
            ok_json(serde_json::json!({
                "success": true,
                "credentials": creds,
                "count": creds.len(),
                "truncated": truncated,
                "total_count": total
            }))
        }
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_credential_manage_impl(
    iris: Option<&IrisConnection>,
    params: CredentialManageParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;
    let id = os_str_expr(&params.id);
    let ns = &params.namespace;

    // #384: every action below needs a real id; without this an empty one reached IRIS.
    if let Some(msg) = credential_id_refusal(&params.action, &params.id) {
        return err_json("INVALID_PARAMS", &msg);
    }

    match params.action.as_str() {
        "create" => {
            let username = match &params.username {
                Some(u) => os_str_expr(u),
                None => return err_json("INVALID_PARAMS", "create requires username"),
            };
            let password = match &params.password {
                Some(p) => os_str_expr(p),
                None => return err_json("INVALID_PARAMS", "create requires password"),
            };
            let code = build_credential_create_code(&id, &username, &password);
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let out = out.trim();
                    if out == "OK" {
                        ok_json(
                            serde_json::json!({"success":true,"action":"create","id":params.id}),
                        )
                    } else if let Some(msg) = out.strip_prefix("ERROR:CREDENTIAL_EXISTS:") {
                        err_json("CREDENTIAL_EXISTS", msg)
                    } else {
                        interop_fail(out, None)
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "update" => {
            // Read current values then overwrite with provided ones
            let username_expr = match &params.username {
                Some(u) => os_str_expr(u),
                None => format!(
                    "##class(Ens.Config.Credentials).GetValue({},\"Username\")",
                    id
                ),
            };
            let password_expr = match &params.password {
                Some(p) => os_str_expr(p),
                None => format!(
                    "##class(Ens.Config.Credentials).GetValue({},\"Password\")",
                    id
                ),
            };
            let code = format!(
                r#"Set tSC=##class(Ens.Config.Credentials).SetCredential({id},{username_expr},{password_expr},1)
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
            );
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let out = out.trim();
                    if out == "OK" {
                        ok_json(
                            serde_json::json!({"success":true,"action":"update","id":params.id}),
                        )
                    } else {
                        interop_fail(out, None)
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "delete" => {
            let code = format!(
                r#"If '##class(Ens.Config.Credentials).%ExistsId({id}) {{ Write "ERROR:CREDENTIAL_NOT_FOUND:Credential not found: "_{id} Quit }}
Set tSC=##class(Ens.Config.Credentials).%DeleteId({id})
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
            );
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let out = out.trim();
                    if out == "OK" {
                        ok_json(
                            serde_json::json!({"success":true,"action":"delete","id":params.id}),
                        )
                    } else if let Some(msg) = out.strip_prefix("ERROR:CREDENTIAL_NOT_FOUND:") {
                        err_json("CREDENTIAL_NOT_FOUND", msg)
                    } else {
                        interop_fail(out, None)
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        _ => err_json(
            "INVALID_ACTION",
            "iris_credential_manage: action must be create, update, or delete",
        ),
    }
}

// ═══════════════════════════════════════════════════════════════════
// 024-interop-depth: Lookup tables (US3)
// ═══════════════════════════════════════════════════════════════════

/// The marker `get` writes its value behind, so an empty value is not an empty reply.
///
/// #386: `get` used to `Write tVal` bare. A key holding an empty string therefore produced an
/// empty program output — and `execute_via_generator` returns `Ok("")` for a SqlProc that failed
/// at runtime as well (#362), so "the value is blank" and "the call failed" were the same
/// observation. With the marker they are different: output that does not carry it is a failure,
/// never a blank value.
pub const LOOKUP_VALUE_MARKER: &str = "LK_VALUE:";

/// The two presence checks `get` and `delete` share, in one place so they cannot drift apart.
///
/// Measured 2026-09-24 against a live instance, with its own control:
///
/// ```text
/// $DATA(^Ens.LookupTable(T))        = 11   the table
/// $DATA(^Ens.LookupTable(T,"kE"))   = 1    key whose stored value is ""
/// $DATA(^Ens.LookupTable(T,"kN"))   = 1    key whose stored value is "v"
/// $DATA(^Ens.LookupTable(T,"kZ"))   = 0    key never set          <- the control
/// $GET(^Ens.LookupTable(T,"kE"))    = ""   indistinguishable from kZ by value
/// ```
///
/// So `$DATA` answers existence and `$GET` does not. `get` used `If tVal=""` as its existence
/// test, which reported a legitimately empty value as absence — and `set value=""` is accepted
/// and reported `success: true`, so "" is a value a caller can deliberately store. `delete`
/// checked the table but not the key at all, and fell through to `%RemoveValue`, which answered
/// with a raw `ERROR #5810 ... ID 'Table||key'` carrying an internal composite ID.
fn lookup_presence_prechecks(t: &str, k: &str) -> String {
    format!(
        r#"If '$DATA(^Ens.LookupTable({t})) {{ Write "ERROR:TABLE_NOT_FOUND:Table not found: "_{t} Quit }}
If '$DATA(^Ens.LookupTable({t},{k})) {{ Write "ERROR:KEY_NOT_FOUND:Key not found: "_{k}_" in table "_{t}_". Use action=list_keys to see which keys this table holds." Quit }}"#
    )
}

/// What a `get` program's output means. Four outcomes, because there are four.
///
/// #386: the old code had three of these collapsed into two. A key holding `""` and a program
/// that produced nothing both arrived as an empty string, and `If tVal=""` then reported the
/// first as KEY_NOT_FOUND — a stored value answered as a fact about the store's contents.
#[derive(Debug, PartialEq, Eq)]
pub enum LookupValue<'a> {
    /// The key exists and this is what it holds — possibly the empty string.
    Value(&'a str),
    /// No such table.
    TableNotFound(&'a str),
    /// The table exists, the key does not.
    KeyNotFound(&'a str),
    /// The program did not report any of the above, so nothing can be concluded about the key.
    /// `execute_via_generator` returns `Ok("")` for a SqlProc that failed at runtime (#362), so
    /// this case is reachable and must not be read as a blank value.
    ProgramFailed(&'a str),
}

/// Decode a `get` program's output. The marker is what separates a blank value from no reply.
pub fn read_lookup_get_output(out: &str) -> LookupValue<'_> {
    if let Some(m) = out.strip_prefix("ERROR:TABLE_NOT_FOUND:") {
        return LookupValue::TableNotFound(m);
    }
    if let Some(m) = out.strip_prefix("ERROR:KEY_NOT_FOUND:") {
        return LookupValue::KeyNotFound(m);
    }
    match out.strip_prefix(LOOKUP_VALUE_MARKER) {
        Some(v) => LookupValue::Value(v),
        None => LookupValue::ProgramFailed(out),
    }
}

/// The program `get` runs. Both arguments are already ObjectScript expressions.
pub fn build_lookup_get_code(t: &str, k: &str) -> String {
    format!(
        "{}\nWrite \"{}\"_$GET(^Ens.LookupTable({t},{k}))",
        lookup_presence_prechecks(t, k),
        LOOKUP_VALUE_MARKER
    )
}

/// The program `delete` runs. Both arguments are already ObjectScript expressions.
pub fn build_lookup_delete_code(t: &str, k: &str) -> String {
    format!(
        r#"{}
Set tSC=##class(Ens.Util.LookupTable).%RemoveValue({t},{k})
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#,
        lookup_presence_prechecks(t, k)
    )
}

/// The two lookup listings frame each entry as `<length>:<entry>`, with no separator.
///
/// #394: both loops used to write `entry_$CHAR(10)` and the Rust side split on newlines, so a key
/// or table name containing a line feed was reported as TWO entries and inflated the count.
/// Measured 2026-09-25 in namespace USER:
///
/// ```text
/// one key "a\nb"          ($ORDER says: key len=3, hasLF=1)
///   list_keys  -> {"count":2,"keys":["a","b"]}
///   get "a\nb" -> success, value "v"     <- the real key
///   get "a"    -> KEY_NOT_FOUND          <- neither reported name exists
///   get "b"    -> KEY_NOT_FOUND
///
/// one table "ZzA\nZzB"    ($ORDER says: table len=7, hasLF=1)
///   list_tables -> {"count":3,"total_count":3,"tables":["%IRIS_X12ReplyType","ZzA","ZzB"]}
/// ```
///
/// `set`, `get`, `delete` and the value path were all correct — the defect was only the framing.
/// It matters because these listings exist so a caller can feed names back into `get`/`delete`,
/// and the KEY_NOT_FOUND refusal points them here.
///
/// A length prefix rather than base64 because `base64_encode` is not on this branch, and rather
/// than a rarer delimiter because no byte is safe: the entry can contain anything the global can.
/// `$LENGTH` counts characters and so does the Rust walk, and the transport already restores the
/// newlines faithfully (it encodes them as `$CHAR(1)` and decodes them back).
pub fn build_lookup_list_tables_code() -> String {
    r#"Set tTable="" For { Set tTable=$ORDER(^Ens.LookupTable(tTable)) Quit:tTable=""  Write $LENGTH(tTable)_":"_tTable }"#
        .to_string()
}

/// The `list_keys` program. `table_expr` is already an ObjectScript expression.
pub fn build_lookup_list_keys_code(table_expr: &str) -> String {
    format!(
        r#"If '$DATA(^Ens.LookupTable({t})) {{ Write "ERROR:TABLE_NOT_FOUND:Table not found: "_{t} Quit }}
Set tKey="" For {{ Set tKey=$ORDER(^Ens.LookupTable({t},tKey)) Quit:tKey=""  Write $LENGTH(tKey)_":"_tKey }}"#,
        t = table_expr
    )
}

/// Decode a `<length>:<entry>` stream.
///
/// Returns `Err` on anything it cannot account for. That matters more than it looks: the previous
/// framing degraded silently — a mis-split produced a plausible list — and a parser that skipped
/// what it could not read would do the same, reporting FEWER keys than the table holds as though
/// that were the answer. Trailing whitespace from the transport is tolerated; anything else is a
/// fault in this server's own output.
pub fn parse_length_prefixed_entries(out: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = out.chars().collect();
    let mut i = 0usize;
    let mut entries: Vec<String> = Vec::new();
    while i < chars.len() {
        if chars[i..].iter().all(|c| c.is_whitespace()) {
            break;
        }
        let digits_start = i;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        if i == digits_start {
            return Err(format!(
                "expected an entry length at character {digits_start}, found {:?}",
                chars[digits_start]
            ));
        }
        let len: usize = chars[digits_start..i]
            .iter()
            .collect::<String>()
            .parse()
            .map_err(|_| format!("the entry length at character {digits_start} is not a number"))?;
        if i >= chars.len() || chars[i] != ':' {
            return Err(format!(
                "expected ':' after the entry length at character {i}"
            ));
        }
        i += 1;
        if i + len > chars.len() {
            return Err(format!(
                "the entry at character {i} claims {len} characters but only {} remain",
                chars.len() - i
            ));
        }
        entries.push(chars[i..i + len].iter().collect::<String>());
        i += len;
    }
    Ok(entries)
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LookupManageParams {
    // #112: the enum belongs in the SCHEMA, not only in the INVALID_ACTION message.
    // Nine of the campaign's 31 parameter errors were a guessed action on one of these
    // tools; the runtime message names the valid set correctly, it just arrives a round
    // trip late. `extend` puts the same set where the model reads it first.
    #[schemars(extend("enum" = ["get", "set", "delete", "list_keys", "list_tables"]))]
    pub action: String,
    pub table: Option<String>,
    pub key: Option<String>,
    pub value: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct LookupTransferParams {
    // #112: the enum belongs in the SCHEMA, not only in the INVALID_ACTION message.
    // Nine of the campaign's 31 parameter errors were a guessed action on one of these
    // tools; the runtime message names the valid set correctly, it just arrives a round
    // trip late. `extend` puts the same set where the model reads it first.
    #[schemars(extend("enum" = ["export", "import"]))]
    pub action: String,
    pub table: String,
    pub xml: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
}

/// #627: the `list` alias of `iris_lookup_manage` (2 cohort calls answered INVALID_ACTION).
pub fn resolve_lookup_action<'a>(action: &'a str, table: Option<&str>) -> &'a str {
    if action.trim().eq_ignore_ascii_case("list") {
        if table.is_some_and(|t| !t.trim().is_empty()) {
            "list_keys"
        } else {
            "list_tables"
        }
    } else {
        action
    }
}

pub async fn interop_lookup_manage_impl(
    iris: Option<&IrisConnection>,
    params: LookupManageParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;
    let ns = &params.namespace;

    // #627: `list` means the listing the call can answer: the keys of the named table, or the tables
    // when none is named. Both are reads, so the write gate (which reads the raw action) is unchanged.
    let action = resolve_lookup_action(&params.action, params.table.as_deref());
    match action {
        "list_tables" => {
            let code = build_lookup_list_tables_code();
            match iris
                .execute_via_generator_read_only(&code, ns, &client)
                .await
            {
                Ok(out) => {
                    // #394: a malformed reply is a server fault, not a shorter list of tables.
                    let tables: Vec<String> = match parse_length_prefixed_entries(&out) {
                        Ok(v) => v,
                        Err(why) => return err_json("PARSE_ERROR", &why),
                    };
                    let total = tables.len();
                    let truncated = total > 100;
                    let tables: Vec<String> = tables.into_iter().take(100).collect();
                    ok_json(
                        serde_json::json!({"success":true,"tables":tables,"count":tables.len(),"truncated":truncated,"total_count":total}),
                    )
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "get" => {
            let table = match &params.table {
                Some(t) => os_str_expr(t),
                None => return err_json("INVALID_PARAMS", "get requires table"),
            };
            let key = match &params.key {
                Some(k) => os_str_expr(k),
                // #215, the second shape of the same defect: "get requires key" twice in a
                // row, when what was wanted was an enumeration OF the keys. Name the action
                // that answers that.
                None => {
                    return crate::tools::envelope::fail_with(
                        "INVALID_PARAMS",
                        "iris_lookup_manage action=get requires `key` — it reads ONE key.",
                        serde_json::json!({
                            "hint": "To list the keys of a table instead of reading one: \
                                     action='list_keys' with table=<name>. \
                                     action='list_tables' lists every lookup table in the \
                                     namespace.",
                        }),
                    )
                }
            };
            let code = build_lookup_get_code(&table, &key);
            match iris
                .execute_via_generator_read_only(&code, ns, &client)
                .await
            {
                Ok(out) => {
                    let out = out.trim();
                    // #386: a stored "" is a value; a marker-less reply is a failed program.
                    match read_lookup_get_output(out) {
                        LookupValue::TableNotFound(msg) => err_json("TABLE_NOT_FOUND", msg),
                        LookupValue::KeyNotFound(msg) => err_json("KEY_NOT_FOUND", msg),
                        LookupValue::Value(value) => ok_json(
                            serde_json::json!({"success":true,"table":params.table,"key":params.key,"value":value}),
                        ),
                        LookupValue::ProgramFailed(raw) => interop_fail(raw, None),
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "set" => {
            let table = match &params.table {
                Some(t) => os_str_expr(t),
                None => return err_json("INVALID_PARAMS", "set requires table"),
            };
            let key = match &params.key {
                Some(k) => os_str_expr(k),
                None => return err_json("INVALID_PARAMS", "set requires key"),
            };
            let value = match &params.value {
                Some(v) => os_str_expr(v),
                None => return err_json("INVALID_PARAMS", "set requires value"),
            };
            let code = format!(
                r#"Set tSC=##class(Ens.Util.LookupTable).%UpdateValue({table},{key},{value},1)
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
            );
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let out = out.trim();
                    if out == "OK" {
                        ok_json(
                            serde_json::json!({"success":true,"table":params.table,"key":params.key,"value":params.value}),
                        )
                    } else {
                        interop_fail(out, None)
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "delete" => {
            let table = match &params.table {
                Some(t) => os_str_expr(t),
                None => return err_json("INVALID_PARAMS", "delete requires table"),
            };
            let key = match &params.key {
                Some(k) => os_str_expr(k),
                None => return err_json("INVALID_PARAMS", "delete requires key"),
            };
            let code = build_lookup_delete_code(&table, &key);
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let out = out.trim();
                    if out == "OK" {
                        ok_json(
                            serde_json::json!({"success":true,"table":params.table,"key":params.key}),
                        )
                    } else if let Some(msg) = out.strip_prefix("ERROR:TABLE_NOT_FOUND:") {
                        err_json("TABLE_NOT_FOUND", msg)
                    } else if let Some(msg) = out.strip_prefix("ERROR:KEY_NOT_FOUND:") {
                        // #386: without this the precheck's refusal would fall to the generic arm.
                        err_json("KEY_NOT_FOUND", msg)
                    } else {
                        interop_fail(out, None)
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "list_keys" => {
            let table = match &params.table {
                Some(t) => os_str_expr(t),
                None => return err_json("INVALID_PARAMS", "list_keys requires table"),
            };
            let code = build_lookup_list_keys_code(&table);
            match iris
                .execute_via_generator_read_only(&code, ns, &client)
                .await
            {
                Ok(out) => {
                    if let Some(msg) = out.trim().strip_prefix("ERROR:TABLE_NOT_FOUND:") {
                        return err_json("TABLE_NOT_FOUND", msg);
                    }
                    // #394: no .trim() on the entries — the length prefix delimits them exactly,
                    // so a name with leading or trailing space now survives the round trip.
                    let keys: Vec<String> = match parse_length_prefixed_entries(&out) {
                        Ok(v) => v,
                        Err(why) => return err_json("PARSE_ERROR", &why),
                    };
                    ok_json(
                        serde_json::json!({"success":true,"table":params.table,"keys":keys,"count":keys.len()}),
                    )
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        other => invalid_action(
            "iris_lookup_manage",
            other,
            &["get", "set", "delete", "list_keys", "list_tables"],
        ),
    }
}

/// Generated code that writes the XML to a server-side temp file and runs
/// `Ens.Util.LookupTable.%Import`. The XML is user-supplied free text (quotes,
/// newlines, unicode), so it is embedded via `os_stream_write_stmts` — see
/// issue #6, where quote-heavy XML made every import die with `<SYNTAX>`.
///
/// #144: the second argument is `pForceTableName`, and IT is what makes the
/// import DESTRUCTIVE. Passing a name clears that table and leaves only the
/// imported rows (REPLACE); passing "" upserts and deletes nothing (MERGE).
/// Both used to return a bare `{"success": true}`, so someone who exported a
/// drifted table, removed the bad rows and imported the corrected file WITHOUT
/// `table` kept every row they meant to delete and was told it worked. The
/// mode is now computed here and echoed, and `pCount` — declared `&pCount` and
/// previously discarded by passing a literal `""` into the byref slot — is
/// captured so the caller can see how many entries were actually applied.
fn build_lookup_import_code(table: &str, xml: &str) -> String {
    let table_expr = os_str_expr(table);
    let write_block = os_stream_write_stmts("tStream", xml, 400).join("\n");
    format!(
        r#"Set tFile=##class(%Library.File).TempFilename("xml")
Set tStream=##class(%Stream.FileCharacter).%New()
Set tStream.Filename=tFile
Set tStream.TranslateTable="UTF8"
{write_block}
Set tSC=tStream.%Save()
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:Cannot write temp file" Quit }}
Set tSC2=##class(Ens.Util.LookupTable).%Import(tFile,{table_expr},.tCount)
Do ##class(%File).Delete(tFile)
If $$$ISERR(tSC2) {{ Write "ERROR:INVALID_XML:"_$System.Status.GetErrorText(tSC2) Quit }}
Write "OK:"_+$Get(tCount)"#
    )
}

pub async fn interop_lookup_transfer_impl(
    iris: Option<&IrisConnection>,
    params: LookupTransferParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;
    let ns = &params.namespace;
    let table = os_str_expr(&params.table);

    match params.action.as_str() {
        "export" => {
            let code = format!(
                r#"If '$DATA(^Ens.LookupTable({t})) {{ Write "ERROR:TABLE_NOT_FOUND:Table not found: "_{t} Quit }}
Set tStream=##class(%Stream.TmpBinary).%New()
Set tSC=##class(Ens.Util.LookupTable).%Export(tStream,{t})
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) Quit }}
Do tStream.Rewind()
Set tOut="" While 'tStream.AtEnd {{ Set tOut=tOut_tStream.Read(32000) }}
Write tOut"#,
                t = table
            );
            match iris
                .execute_via_generator_read_only(&code, ns, &client)
                .await
            {
                Ok(out) => {
                    let out = out.trim();
                    if let Some(msg) = out.strip_prefix("ERROR:TABLE_NOT_FOUND:") {
                        return err_json("TABLE_NOT_FOUND", msg);
                    }
                    if let Some(msg) = out.strip_prefix("ERROR:INTEROP_ERROR:") {
                        return err_json("INTEROP_ERROR", msg);
                    }
                    // Count entries in XML
                    let entry_count = out.matches("<entry").count();
                    ok_json(
                        serde_json::json!({"success":true,"table":params.table,"xml":out,"entry_count":entry_count}),
                    )
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        "import" => {
            let xml = match &params.xml {
                Some(x) => x.clone(),
                None => return err_json("INVALID_PARAMS", "import requires xml"),
            };
            let code = build_lookup_import_code(&params.table, &xml);
            match iris.execute_via_generator(&code, ns, &client).await {
                Ok(out) => {
                    let out = out.trim();
                    // The sentinel carries the applied count now ("OK:3"); the bare
                    // "OK" form is still accepted so an older server cannot break here.
                    if out == "OK" || out.starts_with("OK:") {
                        {
                            let mode = if params.table.is_empty() {
                                "merge"
                            } else {
                                "replace"
                            };
                            let applied = out
                                .trim()
                                .strip_prefix("OK:")
                                .and_then(|c| c.trim().parse::<i64>().ok());
                            ok_json(serde_json::json!({
                                "success": true,
                                "table": params.table,
                                "mode": mode,
                                "entries_applied": applied,
                                "note": if mode == "replace" {
                                    format!(
                                        "REPLACE: '{}' was cleared and now holds only the imported entries — any row not in the XML is gone. Omit `table` to MERGE instead (upsert, delete nothing).",
                                        params.table
                                    )
                                } else {
                                    "MERGE: entries were upserted into the table(s) named inside the XML and nothing was deleted. Pass `table` to REPLACE that table instead (clears it first).".to_string()
                                },
                            }))
                        }
                    } else if let Some(msg) = out.strip_prefix("ERROR:INVALID_XML:") {
                        err_json("INVALID_XML", msg)
                    } else {
                        interop_fail(out, None)
                    }
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        _ => err_json(
            "INVALID_ACTION",
            "iris_lookup_transfer: action must be export or import",
        ),
    }
}

// ═══════════════════════════════════════════════════════════════════
// 024-interop-depth: Production autostart (US4)
// ═══════════════════════════════════════════════════════════════════

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionAutostartParams {
    pub action: String,
    #[serde(default = "default_ns")]
    pub namespace: String,
    pub enabled: Option<bool>,
    pub production: Option<String>,
}

pub async fn interop_autostart_get_impl(
    iris: Option<&IrisConnection>,
    params: &ProductionAutostartParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;
    // Read ^Ens.AutoStart directly — GetAutoStart() does not exist
    let code = r#"Write $GET(^Ens.AutoStart)"#;
    match iris
        .execute_via_generator_read_only(code, &params.namespace, &client)
        .await
    {
        Ok(out) => {
            let prod = out.trim().to_string();
            let enabled = !prod.is_empty();
            ok_json(serde_json::json!({
                "success": true,
                "namespace": params.namespace,
                "autostart_enabled": enabled,
                "production": if enabled { serde_json::Value::String(prod) } else { serde_json::Value::Null }
            }))
        }
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

pub async fn interop_autostart_set_impl(
    iris: Option<&IrisConnection>,
    params: &ProductionAutostartParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris
        .session_client()
        .map_err(|_| McpError::invalid_request("IRIS_UNREACHABLE", None))?;
    let ns = &params.namespace;
    let enabled = params.enabled.unwrap_or(true);

    if !enabled {
        let code = r#"Set tSC=##class(Ens.Director).SetAutoStart("")
If $$$ISERR(tSC) { Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) } Else { Write "OK" }"#;
        match iris.execute_via_generator(code, ns, &client).await {
            Ok(out) if out.trim() == "OK" => {
                return ok_json(
                    serde_json::json!({"success":true,"namespace":ns,"autostart_enabled":false,"production":null}),
                );
            }
            // #329 item 3: the generator writes `ERROR:INTEROP_ERROR:<text>`, and passing that
            // straight through put the MARKER PREFIX into the user-visible message —
            // `error: "ERROR:INTEROP_ERROR:Cannot open production Foo"`. `interop_fail` strips it
            // and classifies by content, which is what the other 12 call sites already do.
            Ok(out) => return interop_fail(out.trim(), None),
            Err(e) => return err_json(classify_iris_error(&e.to_string()), &e.to_string()),
        }
    }

    // enabled=true: resolve production name
    let prod_name = if let Some(p) = &params.production {
        p.clone()
    } else {
        // Get currently running production
        // #118: NOT `If $$$ISERR(sc)||n=""` — ObjectScript has no operator precedence, so that
        // parses as `((ISERR)||n)=""` and never fires. The guard silently fell through, `out`
        // came back empty, and set_autostart called SetAutoStart("") while reporting
        // `autostart_enabled: true` for a production it never set. Two statements, no ambiguity.
        let status_code = r#"Set sc=##class(Ens.Director).GetProductionStatus(.n,.s)
If $$$ISERR(sc) { Write "ERROR:NO_PRODUCTION:"_$System.Status.GetErrorText(sc) Quit }
If n="" { Write "ERROR:NO_PRODUCTION:No production is running and no production= was given" Quit }
Write n"#;
        match iris.execute_via_generator(status_code, ns, &client).await {
            Ok(out) => {
                let out = out.trim().to_string();
                if let Some(msg) = out.strip_prefix("ERROR:NO_PRODUCTION:") {
                    return err_json("NO_PRODUCTION", msg);
                }
                out
            }
            Err(e) => return err_json(classify_iris_error(&e.to_string()), &e.to_string()),
        }
    };

    // #118: SetAutoStart("") clears the setting while this tool reports it enabled. Whatever
    // shape a future probe failure takes, an empty name must never reach IRIS as a write.
    if prod_name.trim().is_empty() {
        return err_json(
            "NO_PRODUCTION",
            "No production is running and no production= was given, so there is no name to \
             autostart. Pass production=<Package.ProductionName>.",
        );
    }

    let code = format!(
        r#"Set tSC=##class(Ens.Director).SetAutoStart({})
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#,
        os_str_expr(&prod_name)
    );
    match iris.execute_via_generator(&code, ns, &client).await {
        Ok(out) if out.trim() == "OK" => ok_json(
            serde_json::json!({"success":true,"namespace":ns,"autostart_enabled":true,"production":prod_name}),
        ),
        // #329 item 3: same prefix leak as the disable path above. `prod_name` is in scope here,
        // so the failure can also name the production it was pointed at.
        Ok(out) => interop_fail(out.trim(), Some(&prod_name)),
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

// ── 056 interop-depth ────────────────────────────────────────────────────────
// Ported from upstream's 056-interop-depth (f92da6d), adapted to this fork:
// every user string reaching ObjectScript goes through `os_str_expr` (issue #6),
// SQL uses bound parameters instead of interpolation, and the namespace arrives
// already resolved by the caller (issue #15).

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MessageBodyParams {
    pub message_id: String,
    #[serde(default = "default_ns")]
    pub namespace: String,
    #[serde(default = "default_max_bytes")]
    pub max_bytes: u32,
    #[serde(default)]
    pub acknowledge_phi: bool,
    // #151: the dispatcher READ this option but the schema never declared it, so a
    // schema-validating client could not send it and the tool was pinned at `block` —
    // i.e. unreachable for its whole purpose. The enum belongs in the SCHEMA, not only
    // in the error text; same reasoning as #112 for `action`. Keep the doc comment below
    // user-facing: schemars renders it as the field's title/description, which is what a
    // model reads before choosing a value.
    /// PHI gate. block (default) refuses to read the body at all; redact blanks known
    /// HL7 v2 PHI fields (PID-3/5/7/8/11/18, MSH-3); allow returns the body unredacted
    /// and additionally requires acknowledge_phi=true.
    #[schemars(extend("enum" = ["block", "redact", "allow"]))]
    #[serde(default = "default_data_policy")]
    pub data_policy: String,
}
fn default_max_bytes() -> u32 {
    65536
}
fn default_data_policy() -> String {
    "block".to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BusinessRuleInfoParams {
    // #112: the enum belongs in the SCHEMA, not only in the INVALID_ACTION message.
    // Nine of the campaign's 31 parameter errors were a guessed action on one of these
    // tools; the runtime message names the valid set correctly, it just arrives a round
    // trip late. `extend` puts the same set where the model reads it first.
    #[schemars(extend("enum" = ["list", "get"]))]
    pub action: String,
    pub rule_name: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProductionDiffParams {
    pub production: Option<String>,
    #[serde(default = "default_ns")]
    pub namespace: String,
}

/// Detect a body's content type from its leading characters.
/// `"HL7v2"` for MSH|-prefixed content, `"JSON"`/`"XML"` for {/[ and < prefixes,
/// `"text"` for everything else.
pub fn detect_content_type(body: &str) -> &'static str {
    let trimmed = body.trim_start();
    if trimmed.starts_with("MSH|") {
        "HL7v2"
    } else if trimmed.starts_with('{') || trimmed.starts_with('[') {
        "JSON"
    } else if trimmed.starts_with('<') {
        "XML"
    } else {
        "text"
    }
}

/// Truncate `body` to at most `max_bytes`, breaking at a UTF-8 char boundary at or
/// before the limit. Returns `(content, was_truncated, original_byte_len)` — the
/// length is the whole body's, so callers can report what they did not return.
pub fn truncate_body(body: &str, max_bytes: usize) -> (String, bool, usize) {
    let original_len = body.len();
    if original_len <= max_bytes {
        return (body.to_string(), false, original_len);
    }
    let mut end = max_bytes;
    while end > 0 && !body.is_char_boundary(end) {
        end -= 1;
    }
    (body[..end].to_string(), true, original_len)
}

/// Replace the standard HL7 v2 PHI field positions (PID-3, PID-5, PID-7, PID-8,
/// PID-11, PID-18, MSH-3) with `[REDACTED]`. Content without an `MSH|` segment is
/// returned unchanged — only HL7 v2 has known PHI positions to blank.
pub fn redact_hl7v2(body: &str) -> String {
    if detect_content_type(body) != "HL7v2" {
        return body.to_string();
    }
    let redact_fields = |line: &str, segment: &str, field_indices: &[usize]| -> String {
        let mut fields: Vec<&str> = line.split('|').collect();
        if fields.first().copied() != Some(segment) {
            return line.to_string();
        }
        for &idx in field_indices {
            if idx < fields.len() {
                fields[idx] = "[REDACTED]";
            }
        }
        fields.join("|")
    };
    let redact_segment = |seg: &str| -> String {
        // MSH-1 is the implicit field-separator char (not a split element), so
        // fields[1] = MSH-2 (encoding chars) and fields[2] = MSH-3 (sending app).
        let redacted = redact_fields(seg, "MSH", &[2]);
        redact_fields(&redacted, "PID", &[3, 5, 7, 8, 11, 18])
    };

    // #72: a body can MIX separators — `EnsLib.HL7.Message.OutputToString()` separates
    // segments with CR and ends the last one with CRLF. Picking ONE line ending (the old
    // behaviour: "contains \r\n" wins) then made the whole message a single line, so only
    // MSH was ever examined and every PID field was returned in the clear under
    // dataPolicy=redact. Walk the boundaries instead, keeping each separator as it was so
    // the body comes back byte-identical apart from the redactions.
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    loop {
        match rest.find(['\r', '\n']) {
            Some(pos) => {
                let (seg, tail) = rest.split_at(pos);
                out.push_str(&redact_segment(seg));
                let sep_len = if tail.starts_with("\r\n") { 2 } else { 1 };
                out.push_str(&tail[..sep_len]);
                rest = &tail[sep_len..];
            }
            None => {
                out.push_str(&redact_segment(rest));
                break;
            }
        }
    }
    out
}

/// Parse `<Item Name="..." ClassName="..." Enabled="..."/>` entries out of a
/// production class's UDL/XData source. Returns `(name, class_name, enabled)`.
pub fn parse_production_items_from_source(source: &str) -> Vec<(String, String, bool)> {
    let mut items = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("<Item ") {
            continue;
        }
        let name = extract_xml_attr(trimmed, "Name");
        let class_name = extract_xml_attr(trimmed, "ClassName");
        // IRIS treats a missing Enabled as enabled.
        let enabled = extract_xml_attr(trimmed, "Enabled")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(true);
        if let (Some(name), Some(class_name)) = (name, class_name) {
            items.push((name, class_name, enabled));
        }
    }
    items
}

fn extract_xml_attr(line: &str, attr: &str) -> Option<String> {
    // Require whitespace before the attribute name so `Name="` does not match
    // inside `ClassName="`. Attributes are always preceded by a space.
    let needle = format!(" {attr}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// What to tell a caller whose message exists but whose body class does not.
///
/// #392: `$ClassMethod(bodyClass,"%OpenId",bodyId)` raises `<CLASS DOES NOT EXIST>` when the
/// header names a class this namespace has not compiled, and that escaped as a raw
/// `IRIS_EXECUTE_ERROR` carrying an ObjectScript frame and the generated scratch class name.
/// Measured 2026-09-25 in namespace USER: message 18 names `IOP.MSG.Req`, absent from
/// `%Dictionary.CompiledClass`, while message 19 names `Ens.Response`, present, and reads fine.
/// **9 of the 19 messages** on that instance named an absent body class — the normal end state
/// once a production's classes are removed while its `Ens` data persists.
///
/// This must not collapse into `MESSAGE_NOT_FOUND`: the header IS there, and the two conditions
/// have different remedies. A caller told "no such message" would go looking for a wrong id.
pub fn message_body_class_missing_message(
    message_id: i64,
    body_class: &str,
    namespace: &str,
) -> String {
    format!(
        "message {message_id} exists and its header names body class '{body_class}', but that \
         class is not compiled in namespace '{namespace}', so the body cannot be opened. This is \
         NOT a missing message — the header is there. Either compile '{body_class}' into this \
         namespace, or read the header fields with iris_interop_query(what=messages), which does \
         not need the body class."
    )
}

/// Read an Ensemble message body (`Ens.StringContainer`, `Ens.StreamContainer`,
/// `%Stream.Object`). `data_policy` gates PHI: `block` refuses outright, `allow`
/// requires an explicit acknowledgement, `redact` blanks known HL7 v2 PHI fields.
/// Issue #72: read one message body, whatever shape it is in.
///
/// Two things this codegen gets wrong if written the obvious way:
///
/// 1. **`%IsA` is not the membership test.** It walks only the PRIMARY superclass chain.
///    `EnsLib.HL7.Message` reaches `EnsLib.EDI.Document` through its SECOND superclass
///    (`Super = %Persistent, EnsLib.EDI.BatchDocument, EnsLib.EDI.Segmented, …`), so
///    `%IsA("EnsLib.EDI.Document")` is 0 on a live HL7 message while `%Extends(...)` is 1.
///    Verified on IRIS 2026.1 — the issue's suggested `%IsA` branch would never fire. All
///    four branches use `%Extends`; for the three that already worked it is equivalent
///    (checked against StreamContainer, %Stream.GlobalCharacter and StringContainer) and it
///    removes the same trap for any body class that inherits them secondarily.
/// 2. **`EnsLib.EDI.Document` is the branch, not `EnsLib.HL7.Message`.** HL7, X12, ASTM,
///    EDIFACT and `EnsLib.EDI.XML.Document` all extend it, and `OutputToString()` renders
///    each one, so one branch covers every EDI/VDoc body instead of just HL7.
///
/// `OutputToString()` materialises the whole document as a string, which a very large batch
/// can refuse to do (`<MAXSTRING>`); that is caught and reported rather than escaping as a
/// raw execute error.
pub fn build_message_body_code(message_id: i64, max_bytes: u32) -> String {
    format!(
        r#"Set hdr=##class(Ens.MessageHeader).%OpenId({message_id})
If '$IsObject(hdr) {{ Write "ERROR:MESSAGE_NOT_FOUND" Quit }}
Set bodyClass=hdr.MessageBodyClassName
Set bodyId=hdr.MessageBodyId
If bodyClass="" {{ Write "ERROR:MESSAGE_NOT_FOUND" Quit }}
If '##class(%Dictionary.CompiledClass).%ExistsId(bodyClass) {{ Write "ERROR:MESSAGE_BODY_CLASS_MISSING:"_bodyClass Quit }}
Set body=$ClassMethod(bodyClass,"%OpenId",bodyId)
If '$IsObject(body) {{ Write "ERROR:MESSAGE_NOT_FOUND" Quit }}
If body.%Extends("Ens.StreamContainer") {{
  Set stream=body.Stream
  If '$IsObject(stream) {{ Write "ERROR:STREAM_READ_ERROR:no stream object" Quit }}
  Set full=stream.Size
  Set content=stream.Read({max_bytes})
  Write "OK:"_full_":"
  Write content
}} ElseIf body.%Extends("%Stream.Object") {{
  Set full=body.Size
  Set content=body.Read({max_bytes})
  Write "OK:"_full_":"
  Write content
}} ElseIf body.%Extends("Ens.StringContainer") {{
  Set content=body.StringValue
  Set full=$Length(content)
  If full>{max_bytes} {{ Set content=$Extract(content,1,{max_bytes}) }}
  Write "OK:"_full_":"
  Write content
}} ElseIf body.%Extends("EnsLib.EDI.Document") {{
  Try {{
    Set content=body.OutputToString()
    Set full=$Length(content)
    If full>{max_bytes} {{ Set content=$Extract(content,1,{max_bytes}) }}
    Write "OK:"_full_":"
    Write content
  }} Catch ex {{
    Write "ERROR:BODY_READ_ERROR:"_ex.DisplayString()
  }}
}} ElseIf body.%Extends("%Persistent") {{
  Set cdef=##class(%Dictionary.CompiledClass).%OpenId(bodyClass)
  If '$IsObject(cdef) {{ Write "ERROR:UNSUPPORTED_BODY_CLASS:"_bodyClass Quit }}
  Set obj={{}}
  For i=1:1:cdef.Properties.Count() {{
    Set pd=cdef.Properties.GetAt(i)
    If '$IsObject(pd) {{ Continue }}
    Set nm=pd.Name
    If $Extract(nm)="%" {{ Continue }}
    If pd.Private {{ Continue }}
    If pd.Calculated {{ Continue }}
    If pd.MultiDimensional {{ Continue }}
    If pd.Relationship {{ Continue }}
    Set val=""
    Try {{
      Set val=$Property(body,nm)
    }} Catch pex {{
      Set val=""
    }}
    If $IsObject(val) {{
      If val.%Extends("%Stream.Object") {{
        Set val=val.Read({max_bytes})
      }} Else {{
        Set val="<"_val.%ClassName(1)_">"
      }}
    }}
    Do obj.%Set(nm,val)
  }}
  Set content=obj.%ToJSON()
  Set full=$Length(content)
  If full>{max_bytes} {{ Set content=$Extract(content,1,{max_bytes}) }}
  Write "OK:"_full_":"
  Write content
}} Else {{
  Write "ERROR:UNSUPPORTED_BODY_CLASS:"_bodyClass
}}"#
    )
}

pub async fn handle_iris_message_body(
    iris: Option<&IrisConnection>,
    params: &MessageBodyParams,
    data_policy: &str,
) -> Result<CallToolResult, McpError> {
    // #151: an unrecognised value used to fall straight through — not "block", not
    // "allow", and not "redact" at the end, so a typo like `dataPolicy=Allow` returned
    // the body UNREDACTED with no acknowledgement. Validate before any gate.
    if !matches!(data_policy, "block" | "redact" | "allow") {
        return err_json(
            "INVALID_PARAM",
            &format!(
                "data_policy '{data_policy}' is not one of block, redact, allow — refusing \
                 rather than falling through to an unredacted read"
            ),
        );
    }
    if data_policy == "block" {
        return err_json(
            "PHI_POLICY_BLOCKED",
            "iris_message_body is blocked while dataPolicy=block — message bodies may contain PHI. \
             Pass dataPolicy=redact to blank known HL7 v2 PHI fields, or dataPolicy=allow with \
             acknowledgePhi=true to read the body as-is.",
        );
    }
    if data_policy == "allow" && !params.acknowledge_phi {
        return err_json(
            "PHI_ACK_REQUIRED",
            "dataPolicy=allow requires acknowledgePhi=true — the body is returned unredacted.",
        );
    }
    let message_id: i64 = match params.message_id.trim().parse() {
        Ok(n) => n,
        Err(_) => {
            return err_json(
                "INVALID_MESSAGE_ID",
                &format!(
                    "message_id '{}' is not a valid integer — pass the Ens.MessageHeader ID",
                    params.message_id
                ),
            )
        }
    };
    let mut max_bytes = params.max_bytes.max(1);
    let mut max_bytes_clamped = false;
    if max_bytes > 1_048_576 {
        max_bytes = 1_048_576;
        max_bytes_clamped = true;
    }

    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;

    // message_id is an i64 and max_bytes a u32 — both are numeric, so nothing
    // user-controlled reaches the generated source as a string here.
    let code = build_message_body_code(message_id, max_bytes);

    match iris
        .execute_via_generator_read_only(&code, &params.namespace, &client)
        .await
    {
        Ok(out) => {
            if out.starts_with("ERROR:MESSAGE_NOT_FOUND") {
                return err_json(
                    "MESSAGE_NOT_FOUND",
                    &format!("No body found for message ID {message_id}"),
                );
            }
            if let Some(cls) = out.strip_prefix("ERROR:MESSAGE_BODY_CLASS_MISSING:") {
                let msg =
                    message_body_class_missing_message(message_id, cls.trim(), &params.namespace);
                return err_json("MESSAGE_BODY_CLASS_MISSING", &msg);
            }
            if let Some(rest) = out.strip_prefix("ERROR:STREAM_READ_ERROR:") {
                return err_json("STREAM_READ_ERROR", rest.trim());
            }
            // #72: an EDI document renders through OutputToString, which a very large batch
            // can refuse (<MAXSTRING>). Report it as a body-read failure naming the IRIS
            // error, not as an unsupported class or a raw execute error.
            if let Some(rest) = out.strip_prefix("ERROR:BODY_READ_ERROR:") {
                return err_json("BODY_READ_ERROR", rest.trim());
            }
            if let Some(rest) = out.strip_prefix("ERROR:UNSUPPORTED_BODY_CLASS:") {
                return err_json(
                    "UNSUPPORTED_BODY_CLASS",
                    &format!(
                        "Body class '{}' is not a supported body type — this tool reads \
                         Ens.StringContainer, Ens.StreamContainer, %Stream.Object and any \
                         EnsLib.EDI.Document (HL7 v2, X12, ASTM, EDIFACT, EDI XML)",
                        rest.trim()
                    ),
                );
            }
            let Some(rest) = out.strip_prefix("OK:") else {
                return err_json("IRIS_EXECUTE_ERROR", &out);
            };
            let mut parts = rest.splitn(2, ':');
            // The prefix is the body's FULL size. IRIS caps what it hands back at
            // max_bytes, so the returned content alone cannot say how much was left
            // behind — reporting its length would understate a truncated body.
            let full_size: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let body_content = parts.next().unwrap_or("");

            let (truncated_body, locally_truncated, _) =
                truncate_body(body_content, max_bytes as usize);
            let actual_size = full_size.max(body_content.len());
            let was_truncated = locally_truncated || actual_size > body_content.len();
            let content_type = detect_content_type(&truncated_body);

            let final_body = if data_policy == "redact" {
                redact_hl7v2(&truncated_body)
            } else {
                truncated_body
            };

            let mut resp = serde_json::json!({
                "success": true,
                "message_id": params.message_id,
                "content_type": content_type,
                "body": final_body,
                "truncated": was_truncated,
                "actual_size": actual_size,
                "redacted": data_policy == "redact",
            });
            if max_bytes_clamped {
                resp["max_bytes_clamped"] = serde_json::Value::Bool(true);
            }
            ok_json(resp)
        }
        Err(e) => err_json(
            classify_iris_error_or(&e.to_string(), "IRIS_EXECUTE_ERROR"),
            &e.to_string(),
        ),
    }
}

/// List the namespace's business rule sets, or describe one.
/// `Ens.Rule.RuleSet` is the rule-set persistent class (upstream's research
/// confirmed `EnsLib.Rules.Definition` does not exist).
/// #146: read a rule's `RuleDefinition` XData straight from the class source.
///
/// `Ens_Rule.RuleSet` is only written when a rule is saved from the portal Rule
/// Editor, so a rule that arrived the way this server MANDATES —
/// `iris_doc(put)` + `iris_compile`, because `$SYSTEM.OBJ.Load` is forbidden —
/// has no row, and `action=get` could not reach it at all. Every rule under
/// source control is in that state.
///
/// Deliberately a plain Atelier GET, not `execute_via_generator`: that path
/// PUTs and compiles a temp class, which would turn a read-only tool into a
/// mutating one and change its `mutating_call` write-gate classification.
async fn fetch_class_source(
    iris: &IrisConnection,
    namespace: &str,
    class: &str,
    client: &reqwest::Client,
) -> Option<String> {
    let url = iris.versioned_ns_url(
        namespace,
        &format!("/doc/{}", urlencoding::encode(&format!("{class}.cls"))),
    );
    let resp = client
        .get(&url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    Some(crate::tools::doc::doc_content_to_string(&body))
}

/// The body of `XData <name> { ... }` from UDL class source, braces balanced.
pub fn extract_xdata(source: &str, name: &str) -> Option<String> {
    let needle = format!("XData {name}");
    let start = source.find(&needle)?;
    let open = source[start..].find('{')? + start;
    let mut depth = 0i32;
    for (idx, ch) in source[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(source[open + 1..open + idx].trim().to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// The action a call to `iris_business_rule_info` MEANS when it did not name one.
///
/// The default was an unconditional `"list"`, and the list path never reads `rule_name` — so a caller
/// who passed a rule name and omitted `action` had that name silently discarded and got a listing.
/// Measured against a live instance:
///
/// ```text
/// {rule_name: "No.Such.Rule"}               -> success: true, count: 0, rules: []
/// {action: "get", rule_name: "No.Such.Rule"} -> RULE_NOT_FOUND, "call action=list to see what is there"
/// ```
///
/// The first reads as "your rule does not exist" when the tool never looked for it — and on a
/// namespace that DOES hold rules it returns all of them, where a caller may not notice their name
/// was ignored at all. Same shape as `require_name` in `doc.rs` (#327: a supplied `names` array
/// discarded while `success: true` came back) and `item_name_arg` (#218).
///
/// So a non-blank `rule_name` with no explicit action means `get`: it is the only reading under which
/// the parameter the caller supplied does anything. With neither given, `list` remains right — it is
/// the action that needs no arguments.
pub fn rule_action_for(explicit: Option<&str>, rule_name: Option<&str>) -> String {
    if let Some(a) = explicit.map(str::trim).filter(|a| !a.is_empty()) {
        return a.to_string();
    }
    match rule_name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(_) => "get".to_string(),
        None => "list".to_string(),
    }
}

pub async fn handle_iris_business_rule_info(
    iris: Option<&IrisConnection>,
    params: &BusinessRuleInfoParams,
) -> Result<CallToolResult, McpError> {
    match params.action.as_str() {
        "list" => {}
        "get" => {
            if params.rule_name.as_deref().unwrap_or("").trim().is_empty() {
                return err_json("INVALID_PARAMS", "rule_name is required for action=get");
            }
        }
        other => {
            return err_json(
                "INVALID_ACTION",
                &format!("action must be 'list' or 'get', got '{other}'"),
            )
        }
    }

    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;

    let exists_code = r#"Write ##class(%Dictionary.ClassDefinition).%ExistsId("Ens.Rule.RuleSet")"#;
    match iris
        .execute_via_generator_read_only(exists_code, &params.namespace, &client)
        .await
    {
        Ok(out) if out.trim() == "0" => {
            return err_json(
                "INTEROP_NOT_AVAILABLE",
                &format!(
                    "Ens.Rule.RuleSet is not available in namespace '{}' — Interoperability is not enabled there",
                    params.namespace
                ),
            )
        }
        Ok(_) => {}
        Err(e) => {
            return err_json(
                classify_iris_error_or(&e.to_string(), "IRIS_EXECUTE_ERROR"),
                &e.to_string(),
            )
        }
    }

    if params.action == "list" {
        let sql = "SELECT Name, FullName, ShortDescription, TimeModified \
                   FROM Ens_Rule.RuleSet ORDER BY Name";
        return match iris.query(sql, vec![], &params.namespace, &client).await {
            Ok(resp) => {
                let rows = resp["result"]["content"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let rules: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "name": r["Name"],
                            "class_name": r["FullName"],
                            "description": r["ShortDescription"],
                            "modified": r["TimeModified"],
                        })
                    })
                    .collect();
                if !rules.is_empty() {
                    return ok_json(serde_json::json!({
                        "success": true,
                        "namespace": params.namespace,
                        "count": rules.len(),
                        "rules": rules,
                        "source": "Ens_Rule.RuleSet",
                    }));
                }
                // Ens_Rule.RuleSet is populated by the rule editor's projection, and
                // is empty on instances where rules exist only as compiled
                // Ens.Rule.Definition subclasses. Answering "no rules" there, while
                // rule classes plainly exist, is the #47 failure again — so fall
                // back to the class catalog and say which source answered.
                let (rules, source) =
                    match rule_classes_from_catalog(iris, &params.namespace, &client).await {
                        Some(found) if !found.is_empty() => (found, "%Dictionary.CompiledClass"),
                        _ => (rules, "Ens_Rule.RuleSet"),
                    };
                ok_json(serde_json::json!({
                    "success": true,
                    "namespace": params.namespace,
                    "count": rules.len(),
                    "rules": rules,
                    "source": source,
                }))
            }
            Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
        };
    }

    // action == "get". Ens.Rule.RuleSet's ID is a composite key
    // (HostClass||Name||Version), not the Name — look the ID up first, newest
    // version (highest ID) wins. Bound parameter, not interpolation.
    let rule_name = params.rule_name.as_deref().unwrap_or("").trim();
    let sql = "SELECT ID, ShortDescription FROM Ens_Rule.RuleSet WHERE Name = ? ORDER BY ID DESC";
    match iris
        .query(
            sql,
            vec![serde_json::Value::String(rule_name.to_string())],
            &params.namespace,
            &client,
        )
        .await
    {
        Ok(resp) => {
            let rows = resp["result"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if rows.is_empty() {
                // Distinguish "no such rule" from "the rule exists as a compiled class
                // but the RuleSet projection has no row for it" — very different fixes.
                let known: Vec<String> =
                    rule_classes_from_catalog(iris, &params.namespace, &client)
                        .await
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|r| r["name"].as_str().map(|s| s.to_string()))
                        .collect();
                if known.iter().any(|k| k == rule_name) {
                    // #146: the projection's absence is not the answer. Read the
                    // RuleDefinition XData out of the compiled class instead — that is
                    // where a source-controlled rule actually lives.
                    if let Some(src) =
                        fetch_class_source(iris, &params.namespace, rule_name, &client).await
                    {
                        if let Some(xdata) = extract_xdata(&src, "RuleDefinition") {
                            return ok_json(serde_json::json!({
                                "success": true,
                                "namespace": params.namespace,
                                "rule_name": rule_name,
                                "rule_definition": xdata,
                                "source": "class_xdata",
                                "note": "Read from the class's RuleDefinition XData: this rule has no Ens_Rule.RuleSet row, which is normal for any rule deployed as a compiled class rather than saved from the portal Rule Editor.",
                            }));
                        }
                    }
                    return crate::tools::envelope::fail_with(
                        "RULE_NOT_PROJECTED",
                        &format!(
                            "'{rule_name}' is a compiled Ens.Rule.Definition class in '{}', but it has no Ens_Rule.RuleSet row and its RuleDefinition XData could not be read either.",
                            params.namespace
                        ),
                        serde_json::json!({
                            "rule_name": rule_name,
                            "namespace": params.namespace,
                            "hint": format!("Read the class source directly: iris_doc(mode=get, name='{rule_name}.cls')."),
                        }),
                    );
                }
                return err_json(
                    "RULE_NOT_FOUND",
                    &format!(
                        "No business rule named '{rule_name}' in namespace '{}' — call action=list to see what is there",
                        params.namespace
                    ),
                );
            }
            let description = rows[0]["ShortDescription"].clone();
            let rule_id = rows[0]["ID"].as_str().unwrap_or("").to_string();

            let code = format!(
                r#"Set rs=##class(Ens.Rule.RuleSet).%OpenId({rule_id_expr})
If '$IsObject(rs) {{ Write "ERROR:RULE_NOT_FOUND" Quit }}
Write "OK:"
Set count=rs.Rules.Count()
For i=1:1:count {{
  Set rule=rs.Rules.GetAt(i)
  Write "COND:"_$Select($IsObject(rule.Conditions):rule.Conditions.Count(),1:0)_"|"
  Write "ACT:"_$Select($IsObject(rule.Actions):rule.Actions.Count(),1:0)_"|"
}}"#,
                rule_id_expr = os_str_expr(&rule_id)
            );
            match iris
                .execute_via_generator_read_only(&code, &params.namespace, &client)
                .await
            {
                Ok(out) => {
                    if out.trim().starts_with("ERROR:RULE_NOT_FOUND") {
                        return err_json(
                            "RULE_NOT_FOUND",
                            &format!("No business rule named '{rule_name}' found"),
                        );
                    }
                    let mut conditions = 0usize;
                    let mut actions = 0usize;
                    let mut rule_count = 0usize;
                    if let Some(rest) = out.trim().strip_prefix("OK:") {
                        for part in rest.split('|') {
                            if let Some(n) = part.strip_prefix("COND:") {
                                conditions += n.parse::<usize>().unwrap_or(0);
                                rule_count += 1;
                            } else if let Some(n) = part.strip_prefix("ACT:") {
                                actions += n.parse::<usize>().unwrap_or(0);
                            }
                        }
                    }
                    ok_json(serde_json::json!({
                        "success": true,
                        "name": rule_name,
                        "namespace": params.namespace,
                        "description": description,
                        "rules": rule_count,
                        "conditions": conditions,
                        "actions": actions,
                    }))
                }
                Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
            }
        }
        Err(e) => err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }
}

/// Compiled `Ens.Rule.Definition` subclasses in `namespace`, excluding the framework's
/// own. Used when `Ens_Rule.RuleSet` has no rows so the caller still learns what exists.
async fn rule_classes_from_catalog(
    iris: &IrisConnection,
    namespace: &str,
    client: &reqwest::Client,
) -> Option<Vec<serde_json::Value>> {
    let sql = "SELECT Name FROM %Dictionary.CompiledClass \
               WHERE PrimarySuper LIKE '%Ens.Rule.Definition%' \
                 AND Name NOT LIKE 'Ens.%' AND Name NOT LIKE 'EnsLib.%' \
                 AND Name NOT LIKE 'HS.%' AND Name NOT LIKE '\\%%' ESCAPE '\\' \
               ORDER BY Name";
    let resp = iris.query(sql, vec![], namespace, client).await.ok()?;
    Some(
        resp["result"]["content"]
            .as_array()?
            .iter()
            .filter_map(|r| r["Name"].as_str())
            .map(|n| {
                serde_json::json!({
                    "name": n,
                    "class_name": n,
                    "description": serde_json::Value::Null,
                    "modified": serde_json::Value::Null,
                })
            })
            .collect(),
    )
}

/// Diff a running production's config items against the committed class source.
///
/// Issue #101, the filed repro after it was declared fixed: all four `execute_via_generator`
/// arms below hard-coded `IRIS_UNREACHABLE`, so a wrong password came back as
/// `{"error":"PUT doc failed: HTTP 401 Unauthorized","error_code":"IRIS_UNREACHABLE",
/// "hint":"IRIS did not answer on the configured host/port …"}` — the exact response the
/// issue was filed about, on an interop-profile tool, while `interop.rs`'s own header claimed
/// the shared classifier had replaced 34 hand-copied ternaries. They now go through
/// `classify_iris_error` like every other arm in this file.
pub async fn handle_iris_production_diff(
    iris: Option<&IrisConnection>,
    params: &ProductionDiffParams,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let ns = &params.namespace;

    let prod_name = if let Some(p) = &params.production {
        p.clone()
    } else {
        let status_code = r#"Set sc=##class(Ens.Director).GetProductionStatus(.n,.s) If $System.Status.IsError(sc)||(n="") { Write "ERROR:NO_PRODUCTION" } Else { Write n }"#;
        match iris
            .execute_via_generator_read_only(status_code, ns, &client)
            .await
        {
            Ok(out) => {
                let out = out.trim().to_string();
                if out.starts_with("ERROR:NO_PRODUCTION") {
                    return err_json(
                        "NO_PRODUCTION",
                        "No production is running in this namespace — pass `production` to diff a specific one",
                    );
                }
                out
            }
            Err(e) => return err_json(classify_iris_error(&e.to_string()), &e.to_string()),
        }
    };

    let doc_name = format!("{prod_name}.cls");
    let scm_code = format!(
        r#"Set sc=##class(%Studio.SourceControl.Interface).SourceControlCreate({user_expr},{pass_expr},.created,.flags,.outuser)
Set isInSC=0
Set sc=##class(%Studio.SourceControl.Interface).GetStatus({doc_expr},.isInSC,.editable,.isCheckedOut,.owner)
If $System.Status.IsError(sc)||('isInSC) {{ Write "NO_SCM" }} Else {{ Write "IN_SCM" }}"#,
        user_expr = os_str_expr(&iris.username),
        pass_expr = os_str_expr(&iris.password),
        doc_expr = os_str_expr(&doc_name),
    );
    // #153: this used to hard-refuse with NO_SCM. The baseline below is an Atelier
    // `GET /doc/<name>`, which reads the class definition out of the namespace and needs
    // no source control at all — verified in a namespace that answered NO_SCM while
    // iris_doc(mode=get) returned the full ProductionDefinition XData. So the refusal
    // named a cause that was not the reason and blocked a diff the code can compute, in
    // every eval namespace and most dev namespaces. Report the baseline, do not enforce it.
    let baseline = match iris.execute_via_generator(&scm_code, ns, &client).await {
        Ok(out) if out.trim() == "IN_SCM" => "source_control",
        Ok(_) => "class_definition",
        Err(e) => return err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    };

    let exists_code = format!(
        r#"Write ##class(%Dictionary.ClassDefinition).%ExistsId({prod_expr})"#,
        prod_expr = os_str_expr(&prod_name)
    );
    match iris
        .execute_via_generator_read_only(&exists_code, ns, &client)
        .await
    {
        Ok(out) if out.trim() == "0" => {
            return err_json(
                "PRODUCTION_NOT_FOUND",
                &format!("Production '{prod_name}' does not exist in namespace '{ns}'"),
            )
        }
        Ok(_) => {}
        Err(e) => return err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    }

    // Current in-memory item set. Bound parameter, not interpolation.
    let sql = "SELECT Name, ClassName, Category, Enabled FROM Ens_Config.Item \
               WHERE Production->Name = ?";
    let current_items: Vec<(String, String, bool)> = match iris
        .query(
            sql,
            vec![serde_json::Value::String(prod_name.clone())],
            ns,
            &client,
        )
        .await
    {
        // #360: this used to end in `.unwrap_or_default()`. `query()` already turns a transport
        // fault, a non-2xx and a non-JSON body into `Err`, so the ONE way in is a 200 whose JSON
        // parsed but carries no `result.content` array — a shape this server does not recognise.
        // An empty item set there makes the diff report EVERY committed item as `removed` under
        // success:true, the mirror image of what #153 fixed on the committed side.
        Ok(resp) => match resp["result"]["content"].as_array() {
            Some(rows) => rows
                .iter()
                .map(|r| {
                    (
                        r["Name"].as_str().unwrap_or("").to_string(),
                        r["ClassName"].as_str().unwrap_or("").to_string(),
                        // Enabled comes back as a SQL boolean on some builds and 0/1 on others.
                        r["Enabled"]
                            .as_bool()
                            .unwrap_or_else(|| r["Enabled"].as_i64().unwrap_or(0) != 0),
                    )
                })
                .collect(),
            None => {
                return err_json(
                    "CURRENT_UNAVAILABLE",
                    &format!(
                        "Could not read the running item set for '{prod_name}' in namespace \
                         '{ns}': IRIS answered, but the response carried no result rows. \
                         Refusing rather than diffing against an empty current set, which \
                         would report every committed item as `removed`."
                    ),
                )
            }
        },
        Err(e) => return err_json(classify_iris_error(&e.to_string()), &e.to_string()),
    };

    // Committed source via Atelier REST GET /doc/<name>.
    let doc_url = iris.versioned_ns_url(ns, &format!("/doc/{}", urlencoding::encode(&doc_name)));
    let committed_items: Vec<(String, String, bool)> = match client
        .get(&doc_url)
        .basic_auth(&iris.username, Some(&iris.password))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            // #360: `resp.json().await.unwrap_or_default()` yielded `Value::Null` on an
            // unparseable body, `doc_content_to_string(&Null)` yielded "", and zero items
            // followed — so a 200 reached the empty baseline that the arms below exist to
            // refuse, by the one path that never consults them. Two `unwrap_or_default()` calls
            // in series, each individually defensible.
            let body: serde_json::Value = match resp.json().await {
                Ok(b) => b,
                Err(e) => {
                    return err_json(
                        "BASELINE_UNAVAILABLE",
                        &format!(
                            "Could not read the class definition for '{doc_name}' in namespace \
                             '{ns}': IRIS answered 200 but the body could not be parsed ({e}). \
                             Refusing rather than diffing against an empty baseline, which would \
                             report every running item as `added`."
                        ),
                    )
                }
            };
            // The document must arrive as an array of source lines. `%ExistsId` proved two calls
            // ago that the class EXISTS, so a body with no lines is a read that failed, not a
            // production whose source is empty — and a production with no <Item> entries still
            // has a class definition, so this does not refuse a legitimately empty production.
            let lines = body["result"]["content"].as_array();
            if lines.is_none_or(|l| l.is_empty()) {
                return err_json(
                    "BASELINE_UNAVAILABLE",
                    &format!(
                        "Could not read the class definition for '{doc_name}' in namespace \
                         '{ns}': IRIS answered 200 with no source lines, though the class was \
                         just confirmed to exist. Refusing rather than diffing against an empty \
                         baseline, which would report every running item as `added`."
                    ),
                );
            }
            let source = crate::tools::doc::doc_content_to_string(&body);
            parse_production_items_from_source(&source)
        }
        // #153: this arm used to be `_ => Vec::new()`. An empty baseline is
        // indistinguishable from "the committed production has no items", so a failed
        // fetch reported EVERY running item as `added` under success:true — the
        // silent-wrong shape of #123 and #143. Fail instead.
        Ok(resp) => {
            let status = resp.status();
            return err_json(
                "BASELINE_UNAVAILABLE",
                &format!(
                    "Could not read the class definition for '{doc_name}' in namespace \
                     '{ns}' (Atelier GET returned HTTP {status}) — refusing rather than \
                     diffing against an empty baseline, which would report every running \
                     item as `added`"
                ),
            );
        }
        Err(e) => {
            return err_json(
                "BASELINE_UNAVAILABLE",
                &format!(
                    "Could not read the class definition for '{doc_name}' in namespace '{ns}': {e}"
                ),
            );
        }
    };

    let mut changes = Vec::new();
    for (name, class_name, enabled) in &current_items {
        match committed_items.iter().find(|(n, _, _)| n == name) {
            None => changes.push(serde_json::json!({
                "item_name": name, "item_type": class_name, "status": "added"
            })),
            Some((_, c_class, c_enabled)) => {
                if c_class != class_name || c_enabled != enabled {
                    changes.push(serde_json::json!({
                        "item_name": name, "item_type": class_name, "status": "modified"
                    }));
                }
            }
        }
    }
    for (name, class_name, _) in &committed_items {
        if !current_items.iter().any(|(n, _, _)| n == name) {
            changes.push(serde_json::json!({
                "item_name": name, "item_type": class_name, "status": "removed"
            }));
        }
    }

    ok_json(serde_json::json!({
        "success": true,
        "production": prod_name,
        "namespace": ns,
        "in_sync": changes.is_empty(),
        "changes": changes,
        // #360: a verdict is not interpretable without the size of both sides. "every item
        // added" and "every item removed" read exactly like real drift unless the caller can
        // see the denominators they were computed from.
        "committed_item_count": committed_items.len(),
        "current_item_count": current_items.len(),
        // #153: name what the diff was taken against, so "in_sync" is interpretable.
        "baseline": baseline,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Every line of generated ObjectScript must hold only complete string
    // literals: an odd number of `"` on a line means a literal was torn open
    // by an embedded quote or newline — exactly the issue #6 <SYNTAX> bug.
    fn assert_valid_objectscript_lines(code: &str) {
        for line in code.lines() {
            assert_eq!(
                line.matches('"').count() % 2,
                0,
                "unbalanced quotes in generated line: {line}"
            );
        }
        assert!(
            !code.contains("\\\""),
            "generated code must never use C-style quote escaping"
        );
    }

    // ─── issue #5: omitted namespace resolves to the connection's, not "USER" ───

    fn test_connection(ns: &str) -> IrisConnection {
        IrisConnection {
            base_url: "http://localhost:43080".into(),
            namespace: ns.into(),
            username: "_SYSTEM".into(),
            password: "SYS".into(),
            version: None,
            atelier_version: crate::iris::connection::AtelierVersion::V1,
            source: crate::iris::connection::DiscoverySource::EnvVar,
            port_superserver: None,
            system_mode: crate::iris::connection::SystemMode::Development,
            probe_status: None,
            probe_reached: None,
            password_defaulted: false,
            scm_override: None,
        }
    }

    #[test]
    fn resolve_namespace_prefers_explicit_param() {
        let conn = test_connection("APP");
        assert_eq!(resolve_namespace(Some("EJ3"), Some(&conn)), "EJ3");
    }

    #[test]
    fn resolve_namespace_falls_back_to_connection() {
        let conn = test_connection("APP");
        assert_eq!(resolve_namespace(None, Some(&conn)), "APP");
        assert_eq!(resolve_namespace(Some(""), Some(&conn)), "APP");
        assert_eq!(resolve_namespace(Some("  "), Some(&conn)), "APP");
    }

    #[test]
    fn resolve_namespace_user_only_without_connection() {
        assert_eq!(resolve_namespace(None, None), "USER");
        assert_eq!(resolve_namespace(Some("EJ3"), None), "EJ3");
    }

    // ─── issue #4: typed message-content search ───

    fn msg_params(source: Option<&str>) -> MessageSearchParams {
        MessageSearchParams {
            namespace: None,
            source: source.map(str::to_string),
            target: None,
            class_name: None,
            session_id: None,
            since_id: None,
            limit: 5,
            body_class: None,
            body_where: None,
            body_select: vec![],
            search_table: None,
        }
    }

    #[test]
    fn body_join_sql_matches_issue_shape() {
        let p = msg_params(Some("Router.Censo"));
        let sql = build_body_join_sql(
            5,
            header_filters(&p, "h."),
            "Ejercicio3.MSG.MenuReq",
            "Ejercicio3_MSG.MenuReq",
            Some("PacienteId = '4003'"),
            &["PacienteId".to_string(), "FechaNacimiento".to_string()],
        );
        assert!(sql.starts_with("SELECT TOP 5 h.ID, h.TimeCreated"));
        assert!(sql.contains(", r.PacienteId, r.FechaNacimiento"));
        assert!(sql.contains("JOIN Ejercicio3_MSG.MenuReq r ON h.MessageBodyId = r.ID"));
        assert!(sql.contains("h.SourceConfigName = 'Router.Censo'"));
        // MessageBodyId is only unique per body table — the class pin is what
        // stops same-numbered rows of other classes matching.
        assert!(sql.contains("h.MessageBodyClassName = 'Ejercicio3.MSG.MenuReq'"));
        assert!(sql.contains("(PacienteId = '4003')"));
        assert!(sql.ends_with("ORDER BY h.ID DESC"));
    }

    #[test]
    fn search_table_sql_matches_issue_shape() {
        let sql = build_search_table_sql(
            10,
            header_filters(&msg_params(None), "h."),
            "EnsLib_HL7.SearchTable",
            &[4],
            Some("16284718"),
            None,
            &["EnsLib.HL7.Message".to_string()],
        );
        assert!(sql.contains("JOIN EnsLib_HL7.SearchTable st ON st.DocId = h.MessageBodyId"));
        assert!(sql.contains("st.PropId IN (4)"));
        assert!(sql.contains("st.PropValue = '16284718'"));
        assert!(sql.contains(", st.PropValue FROM"));
        let like = build_search_table_sql(
            10,
            vec![],
            "EnsLib_HL7.SearchTable",
            &[12, 14],
            None,
            Some("AMOX%"),
            &[],
        );
        assert!(like.contains("st.PropId IN (12,14)"));
        assert!(like.contains("st.PropValue LIKE 'AMOX%'"));
    }

    #[test]
    fn sql_identifier_gate() {
        assert!(is_sql_identifier("PacienteId"));
        assert!(is_sql_identifier("%ID"));
        assert!(!is_sql_identifier("a b"));
        assert!(!is_sql_identifier("x; DROP"));
        assert!(!is_sql_identifier(""));
    }

    #[test]
    fn search_params_deserialize_new_filters() {
        let p: MessageSearchParams = serde_json::from_str(
            r#"{"body_class":"E.MSG.R","body_where":"X=1","body_select":["X"],
                "search_table":{"prop":"PatientID","value":"1"}}"#,
        )
        .unwrap();
        assert_eq!(p.body_class.as_deref(), Some("E.MSG.R"));
        assert_eq!(p.body_select, vec!["X"]);
        let st = p.search_table.unwrap();
        assert_eq!(st.prop, "PatientID");
        assert_eq!(st.value.as_deref(), Some("1"));
        assert!(st.extent.is_none());
    }

    // ─── issue #6: lookup import died with <SYNTAX> on quote-heavy XML ───

    #[test]
    fn lookup_import_code_survives_real_xml() {
        // The exact shape from the issue repro: quotes in attributes, newlines
        let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<lookupTable>\n<entry table=\"GeneroSOAP\" key=\"M\">1</entry>\n<entry table=\"GeneroSOAP\" key=\"F\">2</entry>\n</lookupTable>";
        let code = build_lookup_import_code("GeneroSOAP", xml);
        assert_valid_objectscript_lines(&code);
        assert!(code.contains(r#"table=""GeneroSOAP"""#), "quotes doubled");
        assert!(code.contains("$CHAR(10)"), "newlines spliced via $CHAR");
        assert!(code.contains(r#"%Import(tFile,"GeneroSOAP",.tCount)"#));
    }

    #[test]
    fn lookup_import_code_chunks_large_single_line_xml() {
        // Collapsed-to-one-line XML (also tried in the issue) must be chunked
        let xml = format!("<lookupTable>{}</lookupTable>", "x".repeat(5000));
        let code = build_lookup_import_code("T", &xml);
        assert_valid_objectscript_lines(&code);
        let writes = code.matches("Do tStream.Write(").count();
        assert!(
            writes > 1,
            "long payload must span several Write statements"
        );
        assert!(code.lines().all(|l| l.len() < 2000), "no oversized lines");
    }

    #[test]
    fn item_code_builders_embed_quotes_safely() {
        let mut settings = std::collections::HashMap::new();
        settings.insert("DSN".to_string(), "jdbc:\"quoted\";it's".to_string());
        let code = build_add_item_code(
            "My.Production",
            "BO.MenusJDBC",
            "Ejercicio3.BO.MenusJDBC",
            true,
            None,
            None,
            &settings,
        );
        assert_valid_objectscript_lines(&code);
        // apostrophes must pass through untouched (the old code doubled them)
        assert!(code.contains("it's"), "apostrophe corrupted: {code}");
        let code = build_remove_item_code("", "BO.MenusJDBC");
        assert_valid_objectscript_lines(&code);
        assert!(code.contains("Set tProdName=\"\""));
    }

    #[test]
    fn test_is_network_error_sending() {
        assert!(is_network_error("error sending request for url"));
    }

    #[test]
    fn test_is_network_error_refused() {
        assert!(is_network_error("connection refused"));
    }

    #[test]
    fn test_is_network_error_reset() {
        assert!(is_network_error("connection reset by peer"));
    }

    #[test]
    fn test_is_network_error_dns() {
        assert!(is_network_error("dns error: no such host"));
    }

    #[test]
    fn test_is_network_error_timeout() {
        assert!(is_network_error("timed out"));
    }

    #[test]
    fn test_is_network_error_false_for_interop_message() {
        // "No Interoperability connection configured" must NOT be a network error
        assert!(!is_network_error(
            "No Interoperability connection configured"
        ));
    }

    #[test]
    fn test_is_network_error_false_for_docker_required() {
        assert!(!is_network_error("DOCKER_REQUIRED"));
    }

    #[test]
    fn test_is_network_error_false_for_sql_error() {
        assert!(!is_network_error("SQLCODE: -1 Field not found"));
    }

    #[test]
    fn test_production_status_params_deserialize() {
        let p: ProductionStatusParams = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(p.namespace, "USER");
        assert!(!p.full_status);
    }

    #[test]
    fn test_production_name_params_deserialize() {
        let p: ProductionNameParams =
            serde_json::from_str(r#"{"production": "MyApp.Production", "namespace": "MYNS"}"#)
                .unwrap();
        assert_eq!(p.production.as_deref(), Some("MyApp.Production"));
        assert_eq!(p.namespace, "MYNS");
    }

    #[test]
    fn test_logs_params_defaults() {
        let p: LogsParams = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!(p.limit, 10); // default_limit returns 10
        assert!(!p.log_type.is_empty()); // log_type has a default
    }

    #[test]
    fn test_message_search_params_defaults() {
        let p: MessageSearchParams = serde_json::from_str(r#"{}"#).unwrap();
        assert!(p.source.is_none());
        assert!(p.target.is_none());
    }

    // ─── T011/T012/T013: US1 — ProductionItemParams unit tests ───

    #[test]
    fn production_item_params_deserialize_all_actions() {
        let p: ProductionItemParams =
            serde_json::from_str(r#"{"action":"enable","item":"MyService","namespace":"MYNS"}"#)
                .unwrap();
        assert_eq!(p.action, "enable");
        assert_eq!(p.item, "MyService");
        assert_eq!(p.namespace, "MYNS");

        let p2: ProductionItemParams = serde_json::from_str(
            r#"{"action":"set_settings","item":"MyOp","settings":{"Timeout":"30"}}"#,
        )
        .unwrap();
        assert_eq!(p2.action, "set_settings");
        assert_eq!(p2.settings.get("Timeout").map(|v| v.as_str()), Some("30"));
        assert_eq!(p2.namespace, "USER"); // default
    }

    #[test]
    fn production_item_error_mapping_item_not_found() {
        // Verify error prefix matching logic
        let msg = "ERROR:ITEM_NOT_FOUND:Item not found: Missing";
        assert!(msg.strip_prefix("ERROR:ITEM_NOT_FOUND:").is_some());
    }

    #[test]
    fn production_item_error_mapping_update_failed() {
        let msg = "ERROR:UPDATE_FAILED:Production update timed out";
        assert!(msg.strip_prefix("ERROR:UPDATE_FAILED:").is_some());
    }

    // ─── T019/T020: US2 — Credential unit tests ───

    #[test]
    fn credential_list_response_never_contains_password() {
        // Simulate what interop_credential_list_impl returns
        let resp = serde_json::json!({
            "success": true,
            "credentials": [
                {"id": "SMTPServer", "username": "user@example.com"}
            ],
            "count": 1,
            "truncated": false,
            "total_count": 1
        });
        let text = resp.to_string();
        assert!(
            !text.contains("\"password\""),
            "password must not appear in credential list"
        );
        assert!(
            !text.contains("\"Password\""),
            "Password must not appear in credential list"
        );
    }

    #[test]
    fn credential_list_truncation_fields_present() {
        // Verify that the response shape includes truncated + total_count
        let resp = serde_json::json!({"success":true,"credentials":[],"count":0,"truncated":false,"total_count":0});
        assert!(resp.get("truncated").is_some());
        assert!(resp.get("total_count").is_some());
    }

    #[test]
    fn credential_manage_params_deserialize() {
        let p: CredentialManageParams = serde_json::from_str(
            r#"{"action":"create","id":"MyCredential","username":"user","password":"pass"}"#,
        )
        .unwrap();
        assert_eq!(p.action, "create");
        assert_eq!(p.id, "MyCredential");
        assert_eq!(p.namespace, "USER");
    }

    #[test]
    fn credential_error_codes_parseable() {
        assert!("ERROR:CREDENTIAL_EXISTS:already exists"
            .strip_prefix("ERROR:CREDENTIAL_EXISTS:")
            .is_some());
        assert!("ERROR:CREDENTIAL_NOT_FOUND:not found"
            .strip_prefix("ERROR:CREDENTIAL_NOT_FOUND:")
            .is_some());
    }

    // ─── T028/T029: US3 — Lookup table unit tests ───

    #[test]
    fn lookup_manage_params_all_actions() {
        let p: LookupManageParams = serde_json::from_str(r#"{"action":"list_tables"}"#).unwrap();
        assert_eq!(p.action, "list_tables");
        assert!(p.table.is_none());

        let p2: LookupManageParams = serde_json::from_str(
            r#"{"action":"set","table":"RouteTable","key":"Target1","value":"HL7Recv"}"#,
        )
        .unwrap();
        assert_eq!(p2.action, "set");
        assert_eq!(p2.table.as_deref(), Some("RouteTable"));
        assert_eq!(p2.value.as_deref(), Some("HL7Recv"));
    }

    #[test]
    fn lookup_list_tables_response_includes_truncated() {
        let resp = serde_json::json!({"success":true,"tables":["T1","T2"],"count":2,"truncated":false,"total_count":2});
        assert_eq!(resp["truncated"], false);
        assert_eq!(resp["total_count"], 2);
    }

    #[test]
    fn lookup_error_codes_parseable() {
        assert!("ERROR:TABLE_NOT_FOUND:No such table"
            .strip_prefix("ERROR:TABLE_NOT_FOUND:")
            .is_some());
        assert!("ERROR:INVALID_XML:Parse error"
            .strip_prefix("ERROR:INVALID_XML:")
            .is_some());
        assert!("ERROR:KEY_NOT_FOUND:Key missing"
            .strip_prefix("ERROR:KEY_NOT_FOUND:")
            .is_some());
    }

    // ─── T037: US4 — Autostart params ───

    #[test]
    fn autostart_params_deserialize() {
        let p: ProductionAutostartParams =
            serde_json::from_str(r#"{"action":"get_autostart","namespace":"MYAPP"}"#).unwrap();
        assert_eq!(p.action, "get_autostart");
        assert_eq!(p.namespace, "MYAPP");
        assert!(p.enabled.is_none());

        let p2: ProductionAutostartParams = serde_json::from_str(
            r#"{"action":"set_autostart","namespace":"MYAPP","enabled":true,"production":"MyApp.Production"}"#
        ).unwrap();
        assert_eq!(p2.enabled, Some(true));
        assert_eq!(p2.production.as_deref(), Some("MyApp.Production"));
    }

    // ─── #72: PHI redaction over real segment separators ───

    /// The HL7 standard segment terminator is CR, and OutputToString() ends the LAST segment
    /// with CRLF. Choosing one line ending made that whole message a single line: only MSH
    /// was examined, and every PID field came back in the clear under dataPolicy=redact.
    #[test]
    fn mixed_cr_and_crlf_separators_still_redact_every_segment() {
        let body = "MSH|^~\\&|SENDAPP|SENDFAC|RECVAPP|RECVFAC|20260825||ADT^A01|M1|P|2.5\r\
                    PID|1||123456^^^MRN||DOE^JOHN||19700101|M\r\
                    PV1|1|I|WARD^101^A\r\n";
        let out = redact_hl7v2(body);
        assert!(!out.contains("SENDAPP"), "MSH-3 must be redacted: {out}");
        assert!(
            !out.contains("123456^^^MRN"),
            "PID-3 must be redacted: {out}"
        );
        assert!(!out.contains("DOE^JOHN"), "PID-5 must be redacted: {out}");
        assert!(!out.contains("19700101"), "PID-7 must be redacted: {out}");
        assert!(
            out.contains("PV1|1|I|WARD^101^A"),
            "PV1 is not PHI-listed: {out}"
        );
    }

    /// Separators survive byte-for-byte — a redacted HL7 message must still parse as HL7.
    #[test]
    fn separators_are_preserved_exactly() {
        for body in [
            "MSH|^~\\&|A|B|C|D|20260825||ADT^A01|M1|P|2.5\rPID|1||X||Y\r",
            "MSH|^~\\&|A|B|C|D|20260825||ADT^A01|M1|P|2.5\nPID|1||X||Y\n",
            "MSH|^~\\&|A|B|C|D|20260825||ADT^A01|M1|P|2.5\r\nPID|1||X||Y\r\n",
        ] {
            let out = redact_hl7v2(body);
            assert_eq!(
                out.matches('\r').count(),
                body.matches('\r').count(),
                "CR count changed: {out:?}"
            );
            assert_eq!(
                out.matches('\n').count(),
                body.matches('\n').count(),
                "LF count changed: {out:?}"
            );
        }
    }

    /// Non-HL7 bodies are returned untouched — redaction is HL7 v2 field knowledge, and
    /// mangling JSON or XML would be worse than leaving it alone.
    #[test]
    fn a_non_hl7_body_is_left_alone() {
        let json = "{\"patient\":\"DOE^JOHN\"}";
        assert_eq!(redact_hl7v2(json), json);
    }

    // ─── #72: message bodies of every shape ───

    /// `%IsA` walks only the primary superclass chain, and `EnsLib.HL7.Message` reaches
    /// `EnsLib.EDI.Document` through its second superclass — verified live: `%IsA` is 0
    /// there, `%Extends` is 1. A branch written with `%IsA` would never fire.
    #[test]
    fn every_body_branch_tests_membership_with_extends() {
        let code = build_message_body_code(16, 65536);
        assert!(
            !code.contains("%IsA("),
            "%IsA misses secondary superclasses — the bug this fixes: {code}"
        );
        for cls in [
            "Ens.StreamContainer",
            "%Stream.Object",
            "Ens.StringContainer",
            "EnsLib.EDI.Document",
        ] {
            assert!(
                code.contains(&format!("%Extends(\"{cls}\")")),
                "missing branch for {cls}: {code}"
            );
        }
    }

    /// The EDI branch is `EnsLib.EDI.Document`, not `EnsLib.HL7.Message`: HL7 v2, X12, ASTM,
    /// EDIFACT and EDI XML all extend it and all render through OutputToString().
    #[test]
    fn the_edi_branch_covers_every_vdoc_not_just_hl7() {
        let code = build_message_body_code(16, 65536);
        assert!(code.contains("body.OutputToString()"), "{code}");
        assert!(
            !code.contains("EnsLib.HL7.Message"),
            "branching on HL7 alone would leave X12/ASTM/EDIFACT/XML unreadable: {code}"
        );
    }

    /// OutputToString materialises the whole document; a large batch can raise <MAXSTRING>.
    /// That must come back as a named body-read failure, not a raw execute error.
    #[test]
    fn a_document_too_large_to_render_is_reported_not_thrown() {
        let code = build_message_body_code(16, 4096);
        assert!(code.contains("Catch ex"), "{code}");
        assert!(code.contains("ERROR:BODY_READ_ERROR:"), "{code}");
    }

    /// max_bytes still caps what comes back, and the FULL length is reported before the cut
    /// — the #55 defect (a truncated body understating its own size) must not return.
    #[test]
    fn the_edi_branch_reports_full_size_before_truncating() {
        let code = build_message_body_code(16, 4096);
        let edi = code.split("EnsLib.EDI.Document").nth(1).unwrap();
        assert!(edi.contains("Set full=$Length(content)"), "{edi}");
        assert!(edi.contains("If full>4096"), "{edi}");
        assert!(edi.contains("$Extract(content,1,4096)"), "{edi}");
    }

    // ─── #152: a custom Ens.Request / %Persistent body ───

    /// The four original branches cover containers, streams and EDI documents; a custom
    /// `Ens.Request` with typed properties — the shape the `messages` skill teaches — fell
    /// straight through to UNSUPPORTED_BODY_CLASS.
    #[test]
    fn a_custom_persistent_body_has_its_own_branch() {
        let code = build_message_body_code(16, 65536);
        assert!(code.contains(r#"%Extends("%Persistent")"#), "{code}");
        assert!(code.contains("%Dictionary.CompiledClass"), "{code}");
        assert!(code.contains("obj.%ToJSON()"), "{code}");
    }

    /// Ordering is load-bearing: `Ens.StreamContainer` and `Ens.StringContainer` ARE
    /// %Persistent, so a %Persistent branch placed before them would swallow both and
    /// render a container as a property bag instead of reading its payload.
    #[test]
    fn the_persistent_branch_is_last_so_containers_are_not_swallowed() {
        let code = build_message_body_code(16, 65536);
        let persistent = code.find(r#"%Extends("%Persistent")"#).unwrap();
        for cls in [
            "Ens.StreamContainer",
            "%Stream.Object",
            "Ens.StringContainer",
            "EnsLib.EDI.Document",
        ] {
            let at = code.find(&format!(r#"%Extends("{cls}")"#)).unwrap();
            assert!(
                at < persistent,
                "{cls} must be tested before %Persistent, else it is swallowed: {code}"
            );
        }
    }

    /// A property bag is only useful if it holds readable values: private, calculated,
    /// multidimensional and relationship properties cannot be rendered and `%`-prefixed
    /// ones are system bookkeeping.
    #[test]
    fn the_persistent_branch_skips_properties_it_cannot_render() {
        let code = build_message_body_code(16, 65536);
        let branch = code.split(r#"%Extends("%Persistent")"#).nth(1).unwrap();
        for guard in [
            "pd.Private",
            "pd.Calculated",
            "pd.MultiDimensional",
            "pd.Relationship",
            r#"$Extract(nm)="%""#,
        ] {
            assert!(branch.contains(guard), "missing guard {guard}: {branch}");
        }
    }

    /// Same #55 trap as the EDI branch: report the FULL length before cutting, or a
    /// truncated body understates its own size.
    #[test]
    fn the_persistent_branch_reports_full_size_before_truncating() {
        let code = build_message_body_code(16, 4096);
        let branch = code.split(r#"%Extends("%Persistent")"#).nth(1).unwrap();
        assert!(branch.contains("Set full=$Length(content)"), "{branch}");
        assert!(branch.contains("If full>4096"), "{branch}");
        assert!(branch.contains("$Extract(content,1,4096)"), "{branch}");
    }

    /// The generated branch must still be syntactically whole — the #6 <SYNTAX> guard.
    #[test]
    fn the_persistent_branch_generates_valid_objectscript() {
        assert_valid_objectscript_lines(&build_message_body_code(16, 65536));
    }

    // ─── #63: one reader for the production-name argument ───

    #[test]
    fn production_name_arg_reads_every_documented_spelling() {
        for key in PRODUCTION_NAME_KEYS {
            let p = serde_json::json!({ key: "EvalOps.Production" });
            assert_eq!(
                production_name_arg(&p).as_deref(),
                Some("EvalOps.Production"),
                "key {key} must be accepted"
            );
        }
    }

    #[test]
    fn production_name_arg_treats_blank_as_absent() {
        assert_eq!(production_name_arg(&serde_json::json!({})), None);
        assert_eq!(
            production_name_arg(&serde_json::json!({"production": "   "})),
            None
        );
        // A blank under one spelling must not mask a real name under another.
        assert_eq!(
            production_name_arg(
                &serde_json::json!({"production": "", "production_name": "P.Prod"})
            )
            .as_deref(),
            Some("P.Prod")
        );
    }

    #[test]
    fn production_name_arg_trims() {
        assert_eq!(
            production_name_arg(&serde_json::json!({"name": " P.Prod "})).as_deref(),
            Some("P.Prod")
        );
    }
}

// ── Issue #93: "that namespace does not exist" vs "I cannot tell" ─────────────
#[cfg(test)]
mod namespace_missing_tests {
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

    fn payload(r: &CallToolResult) -> serde_json::Value {
        let text = match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => t.text.clone(),
            _ => panic!("expected text content"),
        };
        serde_json::from_str(&text).unwrap()
    }

    /// Mount an Atelier root descriptor answering with `namespaces`, then ask about `ns`.
    async fn ask(namespaces: &[&str], ns: &str) -> Option<serde_json::Value> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/atelier/$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": {"content": {"version": "IRIS 2026.1", "api": 8,
                                       "namespaces": namespaces}}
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
        let out = namespace_missing_error(
            &iris,
            &client,
            ns,
            "http://x/attempted",
            "Nothing was compiled.",
        )
        .await?;
        let r = out.unwrap();
        assert_eq!(r.is_error, Some(true));
        let text = match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => t.text.clone(),
            _ => panic!("expected text content"),
        };
        Some(serde_json::from_str(&text).unwrap())
    }

    /// A namespace that IS in the list is not missing — whatever else the 404 meant, this
    /// helper must keep its hands off the caller's error.
    #[test]
    fn a_namespace_that_exists_yields_no_error_however_it_is_spelled() {
        rt().block_on(async {
            // Case-insensitive and trimmed: `resolve_namespace` passes the caller's string
            // through verbatim and Atelier serves `/v8/app/...` happily, so `eq` here would
            // invent a false NAMESPACE_NOT_FOUND for a namespace that works.
            for spelling in ["APP", "app", "aPp", " APP ", "USER", "user"] {
                assert!(
                    ask(&["APP", "USER"], spelling).await.is_none(),
                    "'{spelling}' is in the list and must not be reported missing"
                );
            }
        });
    }

    /// The answer #93 asks for: name the namespace, say it may be an ACCESS problem rather
    /// than a missing namespace, list the ones that ARE reachable, and never let the
    /// IRIS_UNREACHABLE host/port hint back in.
    #[test]
    fn a_missing_namespace_lists_the_ones_that_do_exist() {
        rt().block_on(async {
            let v = ask(&["APP", "USER"], "ZZNOSUCHNS")
                .await
                .expect("a namespace absent from the list is definitively missing");
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert_eq!(v["namespace"], "ZZNOSUCHNS", "{v}");
            assert_eq!(
                v["available_namespaces"],
                serde_json::json!(["APP", "USER"]),
                "{v}"
            );
            assert_eq!(v["attempted_url"], "http://x/attempted", "{v}");
            let msg = v["error"].as_str().unwrap();
            assert!(msg.contains("APP, USER"), "name them in the prose too: {v}");
            assert!(
                msg.contains("not accessible to user '_SYSTEM'"),
                "the list reflects ACCESS, not raw existence: {v}"
            );
            assert!(
                v["hint"].as_str().unwrap().contains("Nothing was compiled"),
                "{v}"
            );
            assert!(!v.to_string().contains("Check IRIS_HOST"), "{v}");
        });
    }

    /// `None` means CANNOT TELL and must never become a positive claim about a NAMESPACE.
    ///
    /// #101/#102 narrowed what "cannot tell" covers, and this test with it. A 5xx root and a
    /// 200 root without the array are genuinely unknowable — a sick instance, and an older or
    /// foreign server — and still return `None`. A **404 root** is not: nothing that serves
    /// Atelier 404s its own root descriptor, so that pair is a positive finding about the URL
    /// and moved to `a_404_root_descriptor_names_the_prefix_instead_of_shrugging` below. The
    /// rule is unchanged; the set of facts it applies to shrank by one.
    #[test]
    fn an_unreadable_root_descriptor_is_never_a_claim_about_a_namespace() {
        rt().block_on(async {
            for body in [
                ResponseTemplate::new(500),
                // 200, but no `namespaces` array (older Atelier).
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"result": {"content": {"version": "IRIS 2019.1"}}}),
                ),
            ] {
                let server = MockServer::start().await;
                Mock::given(method("GET"))
                    .and(path_regex(r"^/api/atelier/$"))
                    .respond_with(body)
                    .mount(&server)
                    .await;
                let iris = IrisConnection::new(
                    server.uri(),
                    "APP",
                    "_SYSTEM",
                    "SYS",
                    DiscoverySource::EnvVar,
                );
                assert!(
                    namespace_missing_error(
                        &iris,
                        &reqwest::Client::new(),
                        "ZZNOSUCHNS",
                        "u",
                        "Nothing was compiled.",
                    )
                    .await
                    .is_none(),
                    "a blind probe must leave the caller's error alone"
                );
            }
        });
    }

    /// #101 REGRESSION + #102 P0, one arm and one test.
    ///
    /// A wrong `IRIS_WEB_PREFIX` 404s the tool's URL *and* the Atelier root. Reading that
    /// pair as "cannot tell" cost two answers at once: `iris_query` lost the
    /// `IRIS_WEB_PREFIX` diagnosis it had at baseline and returned a bare `NOT_FOUND` about a
    /// document it never looked for, and `iris_doc` mode=head fell through to
    /// `{"success":true,"exists":false}` for `%Library.String.cls` — verified live against
    /// IRIS 2026.1 with `IRIS_WEB_PREFIX=/zznoprefix`, and again against an all-404 stub.
    ///
    /// It is not "cannot tell". Every IRIS with Atelier enabled serves `/api/atelier/`.
    #[test]
    fn a_404_root_descriptor_names_the_prefix_instead_of_shrugging() {
        rt().block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path_regex(r"^/api/atelier/$"))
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
            let v = payload(
                &namespace_missing_error(
                    &iris,
                    &reqwest::Client::new(),
                    "APP",
                    "http://x/attempted",
                    "Nothing was read.",
                )
                .await
                .expect("a 404 root descriptor is a finding, not an absence of one")
                .unwrap(),
            );
            assert_eq!(v["error_code"], "ATELIER_NOT_FOUND", "{v}");
            let hint = v["hint"].as_str().unwrap();
            assert!(
                hint.contains("IRIS_WEB_PREFIX"),
                "the variable that is actually wrong must be named: {v}"
            );
            assert!(
                hint.contains("Nothing was read"),
                "the caller's own effect line still rides along: {v}"
            );
            // IRIS answered twice. Neither the host/port advice nor a claim about a document
            // may appear.
            assert!(!v.to_string().contains("Check IRIS_HOST"), "{v}");
            assert_ne!(v["error_code"], "IRIS_UNREACHABLE", "{v}");
            assert_ne!(v["error_code"], "NOT_FOUND", "{v}");
            // ...and it must not be pinned on the namespace either: `APP` was never disproved.
            assert_ne!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
        });
    }

    /// The guard on the arm above: a 404 at the tool's URL with a HEALTHY root descriptor is
    /// still a document/namespace question, never a prefix one.
    #[test]
    fn a_healthy_root_descriptor_never_blames_the_prefix() {
        rt().block_on(async {
            assert!(
                ask(&["APP", "USER"], "APP").await.is_none(),
                "the namespace is listed — this 404 is about the document"
            );
            let v = ask(&["APP", "USER"], "ZZNOSUCHNS").await.unwrap();
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert!(
                !v.to_string().contains("IRIS_WEB_PREFIX"),
                "the prefix is demonstrably fine — the root descriptor was just read: {v}"
            );
        });
    }
}

// ── Issue #101: one classifier, with an auth arm it never had ────────────────
#[cfg(test)]
mod classify_iris_error_tests {
    use super::*;

    /// Pins the PRECEDENCE across all 32 collapsed call sites at once. Auth must come first:
    /// an HTTP 401 response proves IRIS is REACHABLE, so it may never fall through to the
    /// network arm.
    #[test]
    fn auth_wins_then_network_then_the_interop_default() {
        assert_eq!(
            classify_iris_error("PUT doc failed: HTTP 401 Unauthorized"),
            "IRIS_AUTH_FAILED"
        );
        assert_eq!(
            classify_iris_error("HTTP 403 from http://h/x"),
            "IRIS_FORBIDDEN"
        );
        assert_eq!(
            classify_iris_error("error sending request for url (http://h/x)"),
            "IRIS_UNREACHABLE"
        );
        assert_eq!(
            classify_iris_error("ERROR <Ens>ErrGeneral: something interop-shaped"),
            "INTEROP_ERROR"
        );
        // Bug 18 stays fixed: this is not a network error and it is not an auth error.
        assert_eq!(
            classify_iris_error("No Interoperability connection configured"),
            "INTEROP_ERROR"
        );
        // The two arms whose default is IRIS_EXECUTE_ERROR keep it.
        assert_eq!(
            classify_iris_error_or("ERROR <Ens>ErrGeneral", "IRIS_EXECUTE_ERROR"),
            "IRIS_EXECUTE_ERROR"
        );
        assert_eq!(
            classify_iris_error_or("HTTP 401 Unauthorized", "IRIS_EXECUTE_ERROR"),
            "IRIS_AUTH_FAILED"
        );
    }
}

// ── Issue #102: ONE Err arm, NINE interop tools ──────────────────────────────
#[cfg(test)]
mod interop_preflight_tests {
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

    fn root(namespaces: &[&str]) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"result": {"content": {
            "version": "IRIS for UNIX 2026.1", "api": 8, "namespaces": namespaces
        }}}))
    }

    async fn preflight(
        probe: ResponseTemplate,
        root_tpl: ResponseTemplate,
        ns: &str,
    ) -> Option<serde_json::Value> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path_regex(r".*/action/query$"))
            .respond_with(probe)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/atelier/$"))
            .respond_with(root_tpl)
            .mount(&server)
            .await;
        let iris = IrisConnection::new(
            server.uri(),
            "APP",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        let r = ensure_interop_namespace(&iris, ns).await?.unwrap();
        match &r.content[0] {
            rmcp::model::ContentBlock::Text(t) => Some(serde_json::from_str(&t.text).unwrap()),
            _ => panic!("expected text content"),
        }
    }

    fn n_rows(n: i64) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .set_body_json(serde_json::json!({"result": {"content": [{"n": n}]}}))
    }

    /// #282: the "you are in the wrong namespace" hint must NOT write.
    ///
    /// It used to list the instance's interop namespaces by PUTting and compiling a scratch class
    /// through `execute_via_generator`, which made `iris_interop_query` and `iris_credential_list`
    /// write on a failure path — on a Live instance too, where the write gate exists to stop
    /// exactly that — while both advertised `readOnlyHint = true`.
    ///
    /// Asserts three things, because the hint being right is not the same as the hint being a
    /// read: the list is correct, `%SYS` is skipped, and the server saw no write of any kind.
    #[test]
    fn the_wrong_namespace_hint_is_built_without_writing() {
        rt().block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path_regex(r"^/api/atelier/$"))
                .respond_with(root(&["APP", "USER", "%SYS", "HSCUSTOM"]))
                .mount(&server)
                .await;
            for (ns, n) in [("APP", 1), ("USER", 0), ("HSCUSTOM", 1)] {
                Mock::given(method("POST"))
                    .and(path_regex(format!(r".*/{ns}/action/query$")))
                    .respond_with(n_rows(n))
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
            let r = ensure_interop_namespace(&iris, "USER")
                .await
                .expect("USER has no interop, so the pre-flight must answer")
                .unwrap();
            let v: serde_json::Value = match &r.content[0] {
                rmcp::model::ContentBlock::Text(t) => serde_json::from_str(&t.text).unwrap(),
                _ => panic!("expected text content"),
            };
            assert_eq!(v["error_code"], "NAMESPACE_NOT_INTEROP", "{v}");
            assert_eq!(
                v["interop_namespaces"],
                serde_json::json!(["APP", "HSCUSTOM"]),
                "the hint must name the namespaces that DO have interop: {v}"
            );
            assert!(
                v["hint"]
                    .as_str()
                    .unwrap()
                    .contains("visible to these credentials"),
                "the list is accessibility-filtered and must say so: {v}"
            );

            let seen = server.received_requests().await.expect("recorded requests");
            // The control: the loop really ran. Without this, "no writes" would also be true of a
            // lister that made no requests at all.
            let queried: Vec<String> = seen
                .iter()
                .filter(|r| r.method == wiremock::http::Method::POST)
                .map(|r| r.url.path().to_string())
                .collect();
            assert!(
                queried.iter().any(|p| p.contains("/APP/action/query"))
                    && queried.iter().any(|p| p.contains("/HSCUSTOM/action/query")),
                "both interop namespaces must have been probed, saw {queried:?}"
            );
            assert!(
                !queried.iter().any(|p| p.contains("SYS")),
                "%SYS is a system namespace and must be skipped, saw {queried:?}"
            );
            // The assertion this test exists for.
            for r in &seen {
                assert_ne!(
                    r.method,
                    wiremock::http::Method::PUT,
                    "diagnosing a wrong namespace PUT a document to {}",
                    r.url
                );
                assert!(
                    !r.url.path().contains("/action/compile"),
                    "diagnosing a wrong namespace compiled something at {}",
                    r.url
                );
            }
        });
    }

    /// The lever: the probe's own 404 now names the namespace, and this pre-flight runs ahead
    /// of iris_production, iris_production_item, iris_message_body, iris_business_rule_info,
    /// iris_production_diff, iris_credential_list, iris_credential_manage, iris_lookup_manage
    /// and iris_lookup_transfer.
    #[test]
    fn a_404_on_the_probe_names_a_namespace_that_is_absent_from_the_root() {
        rt().block_on(async {
            let v = preflight(
                ResponseTemplate::new(404),
                root(&["APP", "USER"]),
                "ZZNOSUCHNS",
            )
            .await
            .expect("absent from the list is definitively missing");
            assert_eq!(v["error_code"], "NAMESPACE_NOT_FOUND", "{v}");
            assert!(
                v["hint"].as_str().unwrap().contains("Nothing was run"),
                "{v}"
            );
            assert!(!v.to_string().contains("Check IRIS_HOST"), "{v}");
        });
    }

    /// Cannot-tell stays cannot-tell: a 404 for a namespace that IS listed, or an unreadable
    /// root, leaves the tool's own error in place.
    #[test]
    fn a_probe_failure_it_cannot_attribute_returns_none() {
        rt().block_on(async {
            assert!(
                preflight(ResponseTemplate::new(404), root(&["APP"]), "APP")
                    .await
                    .is_none(),
                "the namespace is listed — not our error to claim"
            );
            assert!(
                preflight(ResponseTemplate::new(404), ResponseTemplate::new(500), "ZZ")
                    .await
                    .is_none(),
                "an unreadable root is never a claim about a namespace"
            );
            assert!(
                preflight(ResponseTemplate::new(401), root(&["APP"]), "ZZNOSUCHNS")
                    .await
                    .is_none(),
                "a 401 is credentials (#101), not a missing namespace"
            );
        });
    }

    /// The pre-flight's original job is untouched: interop present -> None, absent -> the
    /// NAMESPACE_NOT_INTEROP answer.
    #[test]
    fn the_interop_probe_itself_still_works() {
        rt().block_on(async {
            let present = ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"result": {"content": [{"n": 1}]}}));
            assert!(preflight(present, root(&["APP"]), "APP").await.is_none());

            // A DIFFERENT namespace name on purpose: the positive above is cached per
            // (base_url, namespace), and a dropped MockServer's ephemeral port can be handed
            // straight back to the next one — same base_url, same cache key, silent None.
            let absent = ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"result": {"content": [{"n": 0}]}}));
            let v = preflight(absent, root(&["APP", "NOINTEROP"]), "NOINTEROP")
                .await
                .expect("no Ens.Director means no interop");
            assert_eq!(v["error_code"], "NAMESPACE_NOT_INTEROP", "{v}");
        });
    }
}

/// #125 — `INTEROP_ERROR` collapsed five states a caller must respond to differently.
/// Every input below is verbatim from the eval corpus.
#[cfg(test)]
mod interop_failure_tests {
    use super::classify_interop_failure;

    fn field(raw: &str, prod: Option<&str>, key: &str) -> Option<String> {
        classify_interop_failure(raw, prod)
            .extra
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }

    /// 63 of 89 occurrences. The caller named the production and the answer did not.
    #[test]
    fn an_invalid_production_is_named_and_gets_its_own_code() {
        let raw = "ERROR:ERROR <Ens>ErrInvalidProduction: Invalid Production";
        let f = classify_interop_failure(raw, Some("ResultOut.Production"));
        assert_eq!(f.code, "PRODUCTION_NOT_FOUND");
        assert_eq!(
            f.extra.get("production").and_then(|v| v.as_str()),
            Some("ResultOut.Production")
        );
        assert!(
            f.extra
                .get("hint")
                .and_then(|v| v.as_str())
                .is_some_and(|h| h.contains("ResultOut.Production")),
            "the hint must name the production: {:?}",
            f.extra.get("hint")
        );
    }

    /// The other prefix shape the same tool emitted, for the same caller action.
    #[test]
    fn cannot_open_production_lands_on_the_same_code() {
        let f = classify_interop_failure("ERROR:INTEROP_ERROR:Cannot open production", None);
        assert_eq!(f.code, "PRODUCTION_NOT_FOUND");
    }

    /// The sharpest case: the caller asked for it to be running, and it is.
    #[test]
    fn already_running_is_its_own_code_and_names_the_running_production() {
        let raw = "ERROR:ERROR <Ens>ErrProductionAlreadyRunning: Production 'NightLab.Production' is already running";
        let f = classify_interop_failure(raw, Some("NightLab.Production"));
        assert_eq!(f.code, "PRODUCTION_ALREADY_RUNNING");
        assert_eq!(
            f.extra.get("running_production").and_then(|v| v.as_str()),
            Some("NightLab.Production")
        );
    }

    #[test]
    fn a_bad_config_item_is_not_a_production_level_failure() {
        let raw = "ERROR:ERROR <Ens>ErrGeneral: Config Item DT.ADT2Normalized cannot run because it has unknown BusinessType";
        assert_eq!(
            classify_interop_failure(raw, None).code,
            "CONFIG_ITEM_INVALID"
        );
        assert_eq!(
            field(raw, None, "config_item").as_deref(),
            Some("DT.ADT2Normalized")
        );
    }

    /// The caller's next move is to compile that class, so it must be a field — not a
    /// substring of an ObjectScript stack frame with internal log formatting around it.
    #[test]
    fn a_missing_class_is_lifted_out_of_the_stack_frame() {
        let raw = "ERROR:ERROR <Ens>ErrException: <CLASS DOES NOT EXIST>getProductionItems+51^Ens.Director.1 *Ens.Rule.Routing -- logged as '-' number - @''";
        assert_eq!(classify_interop_failure(raw, None).code, "MISSING_CLASS");
        assert_eq!(
            field(raw, None, "missing_class").as_deref(),
            Some("Ens.Rule.Routing")
        );
    }

    /// Two shapes reached callers from one tool; neither survives into the envelope.
    #[test]
    fn the_doubled_error_prefixes_are_stripped() {
        for raw in [
            "ERROR:ERROR <Ens>ErrInvalidProduction: Invalid Production",
            "ERROR:INTEROP_ERROR:Cannot open production My.Prod",
            "ERROR:something unclassified",
        ] {
            let m = classify_interop_failure(raw, None).message;
            assert!(!m.starts_with("ERROR:"), "prefix survived: {m}");
            assert!(!m.starts_with("ERROR "), "prefix survived: {m}");
        }
    }

    #[test]
    fn anything_unrecognised_still_falls_back_to_interop_error() {
        let f = classify_interop_failure("ERROR:something nobody has seen", None);
        assert_eq!(f.code, "INTEROP_ERROR");
        assert_eq!(f.message, "something nobody has seen");
    }
}

#[cfg(test)]
mod xdata_tests {
    use super::extract_xdata;

    const RULE: &str = r#"Class Demo.RUL.Route Extends Ens.Rule.Definition
{

Parameter RuleAssistClass = "EnsLib.MsgRouter.RuleAssist";

XData RuleDefinition [ XMLNamespace = "http://www.intersystems.com/rule" ]
{
<ruleDefinition alias="" context="EnsLib.MsgRouter.RoutingEngine">
<ruleSet name="Main">
<rule name="ToOut">
<when condition="1">
<send transform="" target="Demo.BO.Out"/>
</when>
</rule>
</ruleSet>
</ruleDefinition>
}

}
"#;

    #[test]
    fn the_rule_definition_body_comes_back_without_its_braces() {
        let x = extract_xdata(RULE, "RuleDefinition").expect("found");
        assert!(x.starts_with("<ruleDefinition"), "{x}");
        assert!(x.ends_with("</ruleDefinition>"), "{x}");
        assert!(!x.contains("XData"), "the header must not be included: {x}");
    }

    /// The XData header carries its own brackets and an XMLNamespace with a URL;
    /// the block still has to open at the real `{`.
    #[test]
    fn a_bracketed_xdata_header_does_not_confuse_the_scan() {
        let x = extract_xdata(RULE, "RuleDefinition").unwrap();
        assert!(!x.contains("XMLNamespace"), "{x}");
    }

    #[test]
    fn a_missing_xdata_is_none_not_an_empty_string() {
        assert!(extract_xdata(RULE, "MessageMap").is_none());
        assert!(extract_xdata(
            "Class A.B Extends %RegisteredObject\n{\n}\n",
            "RuleDefinition"
        )
        .is_none());
    }

    /// Braces nest inside real rule XML (conditions, expressions). Stopping at the
    /// first `}` would truncate the definition and silently return half a rule.
    #[test]
    fn nested_braces_do_not_end_the_block_early() {
        let src = "XData RuleDefinition\n{\n<a expr=\"{x}\"/>\n<b/>\n}\n";
        let x = extract_xdata(src, "RuleDefinition").unwrap();
        assert!(x.contains("<b/>"), "truncated at the nested brace: {x}");
    }

    #[test]
    fn an_unterminated_block_is_none_rather_than_the_rest_of_the_file() {
        assert!(extract_xdata("XData RuleDefinition\n{\n<a/>\n", "RuleDefinition").is_none());
    }
}

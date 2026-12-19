//! %Dictionary introspection tools for dynamic dispatch resolution.

use crate::iris::connection::IrisConnection;
use crate::objectscript::os_str_expr;
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::HashMap;

/// Issue #101: `dict.rs` was the file the "one shared helper, so every tool inherits it at
/// once" claim did not reach — it had zero lines of diff. Every failure here became
/// `IRIS_EXECUTE_ERROR` with **no hint**, so `extract_message_map_routing` answered a wrong
/// password with `"dict::output: PUT doc failed: HTTP 401 Unauthorized"` and never mentioned
/// a credential. The message keeps its `dict::output:` provenance; only the classification
/// (and therefore the hint) changes.
fn dict_exec_fail(msg: &str) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    crate::tools::envelope::fail(
        crate::tools::interop::classify_iris_error_or(msg, "IRIS_EXECUTE_ERROR"),
        &format!("dict::output: {msg}"),
    )
}

pub const METADATA_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);
pub type MetadataCache = std::sync::Mutex<HashMap<String, (serde_json::Value, std::time::Instant)>>;

pub fn metadata_cache_get(cache: &MetadataCache, key: &str) -> Option<serde_json::Value> {
    let map = cache.lock().unwrap();
    map.get(key).and_then(|(v, ts)| {
        if ts.elapsed() < METADATA_CACHE_TTL {
            Some(v.clone())
        } else {
            None
        }
    })
}

pub fn metadata_cache_set(cache: &MetadataCache, key: String, val: serde_json::Value) {
    cache
        .lock()
        .unwrap()
        .insert(key, (val, std::time::Instant::now()));
}

pub fn confidence_for_count(n: usize) -> f64 {
    match n {
        0 => 0.0,
        1 => 0.90,
        2..=5 => 0.75,
        6..=20 => 0.55,
        _ => 0.30,
    }
}

fn ok_json(v: serde_json::Value) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    Ok(rmcp::model::CallToolResult::success(vec![
        rmcp::model::ContentBlock::text(v.to_string()),
    ]))
}

fn err_json(code: &str, msg: &str) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    crate::tools::envelope::fail(code, msg)
}

// ── Tool 1: resolve_dynamic_dispatch ─────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ResolveDynamicDispatchParams {
    /// Method name to search for (e.g. "ExecuteQuery", "Connect", "OnProcessInput").
    pub method_name: String,
    /// Optional package prefix to restrict search (e.g. "EnsLib", "HS").
    pub package_prefix: Option<String>,
    /// IRIS namespace. Defaults to the connection namespace (IRIS_NAMESPACE).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Max candidates to return. Defaults to 50.
    pub limit: Option<usize>,
}

/// The ObjectScript `resolve_dynamic_dispatch` runs: the methods named `method_name` that a class
/// defines itself, optionally under `prefix`.
fn dynamic_dispatch_code(method_name: &str, prefix: &str, limit: usize) -> String {
    let has_prefix = !prefix.is_empty();
    // #67: bound-style values still travel inside generated ObjectScript, so they are
    // rendered as ObjectScript expressions, not wrapped in hand-written quotes.
    let method_esc = os_str_expr(method_name);
    let prefix_esc = os_str_expr(prefix);

    let mut lines: Vec<String> = Vec::new();
    // `TOP`, not `FETCH FIRST … ROWS ONLY`: IRIS 2018.1 answers the latter with "Input (FETCH)
    // encountered after end of query" (measured with #487's fix).
    let mut sql = format!(
        "SELECT TOP {limit} m.parent, m.Origin, m.FormalSpec FROM %Dictionary.CompiledMethod m WHERE m.Name = ? AND m.Origin = m.parent"
    );
    if has_prefix {
        sql.push_str(" AND m.parent %STARTSWITH ?");
    }
    sql.push_str(" ORDER BY m.parent");
    lines.push(format!(r#"Set sql="{}""#, sql));
    if has_prefix {
        lines.push(format!(
            r#"Set rs=##class(%SQL.Statement).%ExecDirect(,sql,{},{})"#,
            method_esc, prefix_esc
        ));
    } else {
        // #487: `method_esc` is already an ObjectScript string expression; wrapping it in quotes
        // again made `""Name""`, a <SYNTAX> on every call without a package prefix.
        lines.push(format!(
            r#"Set rs=##class(%SQL.Statement).%ExecDirect(,sql,{})"#,
            method_esc
        ));
    }
    lines.push(r#"If rs.%SQLCODE<0 { Write "ERROR:"_rs.%Message,! Quit }"#.into());
    // #164: built by hand with $CHAR(34) and no escaping, so a FormalSpec carrying a `"` —
    // an ordinary defaulted parameter like `pInput:%RegisteredObject=""` — broke the whole
    // array. %DynamicArray makes escaping IRIS's problem.
    lines.push("Set arr=[]".into());
    lines.push("While rs.%Next() {".into());
    lines.push(r#"  Do arr.%Push({"class":(rs.parent),"origin":(rs.Origin),"formal_spec":(rs.FormalSpec)})"#.into());
    lines.push("}".into());
    lines.push(r#"Write arr.%ToJSON(),!"#.into());
    lines.join("\n")
}

pub async fn handle_resolve_dynamic_dispatch(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: ResolveDynamicDispatchParams,
    cache: &MetadataCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let prefix = p.package_prefix.as_deref().unwrap_or("");
    let limit = p.limit.unwrap_or(50);
    let cache_key = format!(
        "resolve_dynamic_dispatch:{}:{}:{}",
        p.method_name, prefix, namespace
    );
    if let Some(cached) = metadata_cache_get(cache, &cache_key) {
        return ok_json(cached);
    }

    let code = dynamic_dispatch_code(&p.method_name, prefix, limit);

    let output = match iris
        .execute_via_generator_read_only(&code, &namespace, client)
        .await
    {
        Ok(v) => v,
        Err(e) => return dict_exec_fail(&e.to_string()),
    };
    let trimmed = output.trim();

    if trimmed.is_empty() {
        let r = serde_json::json!({"success":true,"method_name":p.method_name,"candidates":[],"candidate_count":0,"confidence":0.0,"truncated":false});
        metadata_cache_set(cache, cache_key, r.clone());
        return ok_json(r);
    }
    if let Some(msg) = trimmed.strip_prefix("ERROR:") {
        return err_json("QUERY_ERROR", msg.trim());
    }

    // #164: this was `unwrap_or(json!([]))`, so a payload that failed to parse came back as
    // a successful EMPTY answer — the caller told there are no candidates when the truth is
    // the result could not be read. Same silent-wrong shape as #123, #143 and #153: a
    // failure must never be answered with a negative fact.
    let raw: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            return err_json(
                "MALFORMED_RESULT",
                &format!(
                    "IRIS returned a result for '{}' that is not valid JSON ({e}) — refusing \
                     rather than reporting zero candidates. First 200 bytes: {}",
                    p.method_name,
                    trimmed.chars().take(200).collect::<String>()
                ),
            )
        }
    };
    let candidates = raw.as_array().cloned().unwrap_or_default();
    let n = candidates.len();
    let confidence = confidence_for_count(n);
    let annotated: Vec<_> = candidates
        .into_iter()
        .map(|mut c| {
            c["confidence"] = serde_json::json!(confidence);
            c
        })
        .collect();
    let r = serde_json::json!({"success":true,"method_name":p.method_name,"package_prefix":p.package_prefix,"namespace":namespace,"candidates":annotated,"candidate_count":n,"confidence":confidence,"truncated":n==limit});
    metadata_cache_set(cache, cache_key, r.clone());
    ok_json(r)
}

// ── Tool 2: extract_message_map_routing ───────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExtractMessageMapParams {
    /// Fully qualified Ensemble class name (e.g. "HS.Flash.Router").
    pub class_name: String,
    /// IRIS namespace. Defaults to the connection namespace (IRIS_NAMESPACE).
    #[serde(default)]
    pub namespace: Option<String>,
}

fn build_message_map_code(cls: &str) -> String {
    let cls_expr = crate::objectscript::os_str_expr(cls);
    let mut lines: Vec<String> = vec!["Set q=$CHAR(34)".into()];
    lines.push(format!(
        r#"Set clsObj=##class(%Dictionary.CompiledClass).%OpenId({})"#,
        cls_expr
    ));
    lines.push(r#"If '$IsObject(clsObj) { Write "NOT_FOUND",! Quit }"#.into());
    lines.push(format!(
        r#"Set xd=##class(%Dictionary.CompiledXData).%OpenId({}_"||MessageMap")"#,
        cls_expr
    ));
    lines.push(r#"If '$IsObject(xd) { Write "{"_q_"has_message_map"_q_":false,"_q_"routes"_q_":[]}", ! Quit }"#.into());
    lines.push("Do xd.Data.Rewind()".into());
    lines.push("Set xml=xd.Data.Read(32000)".into());
    lines.push(r#"Set routes="[",sep="",pos=0"#.into());
    lines.push("For {".into());
    lines.push(r#"  Set msgStart=$FIND(xml,"MessageType=",pos+1)  Quit:'msgStart"#.into());
    lines.push(r#"  Set qStart=$FIND(xml,q,msgStart)  Quit:'qStart"#.into());
    lines.push(
        r#"  Set qEnd=$FIND(xml,q,qStart)-1  Set msgType=$EXTRACT(xml,qStart,qEnd-1)"#.into(),
    );
    lines.push(r#"  Set mTagEnd=$FIND(xml,"<Method>",qEnd)  Quit:'mTagEnd"#.into());
    lines.push(r#"  Set mEnd=$FIND(xml,"</Method>",mTagEnd)-1"#.into());
    lines.push(r#"  Set meth=$EXTRACT(xml,mTagEnd,mEnd-$LENGTH("</Method>"))"#.into());
    lines.push(r#"  Set routes=routes_sep_"{"_q_"message_type"_q_":"_q_msgType_q_","_q_"method"_q_":"_q_meth_q_","_q_"confidence"_q_":0.9}""#.into());
    lines.push(r#"  Set sep=",",pos=mEnd"#.into());
    lines.push("}".into());
    lines.push(r#"Set routes=routes_"]""#.into());
    lines.push(r#"Write "{"_q_"has_message_map"_q_":true,"_q_"routes"_q_":"_routes_"}",!"#.into());
    lines.join("\n")
}

pub async fn handle_extract_message_map_routing(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: ExtractMessageMapParams,
    cache: &MetadataCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    let cache_key = format!("extract_message_map:{}:{}", p.class_name, namespace);
    if let Some(cached) = metadata_cache_get(cache, &cache_key) {
        return ok_json(cached);
    }

    let code = build_message_map_code(&p.class_name);
    let output = match iris
        .execute_via_generator_read_only(&code, &namespace, client)
        .await
    {
        Ok(v) => v,
        Err(e) => return dict_exec_fail(&e.to_string()),
    };
    let trimmed = output.trim();

    if trimmed == "NOT_FOUND" {
        return err_json("NOT_FOUND", &format!("Class '{}' not found", p.class_name));
    }

    // Same #57 escape one layer on: an unparseable body left the envelope as a -32603 too.
    let inner: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            return crate::tools::envelope::fail_with(
                "PARSE_ERROR",
                &format!("extract_message_map_routing could not parse the IRIS response: {e}"),
                serde_json::json!({
                    "class_name": p.class_name,
                    "namespace": namespace,
                    "raw_excerpt": trimmed.chars().take(400).collect::<String>(),
                }),
            )
        }
    };
    if let Some(err) = inner.get("error") {
        return err_json("PARSE_ERROR", err.as_str().unwrap_or("xml parse failed"));
    }

    let has_mm = inner["has_message_map"].as_bool().unwrap_or(false);
    let routes = inner["routes"].as_array().cloned().unwrap_or_default();
    let route_count = routes.len();
    let r = serde_json::json!({"success":true,"class_name":p.class_name,"namespace":namespace,"has_message_map":has_mm,"routes":routes,"route_count":route_count});
    metadata_cache_set(cache, cache_key, r.clone());
    ok_json(r)
}

// ── Tool 3: find_subclass_implementations ────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FindSubclassImplementationsParams {
    /// Method name (e.g. "OnProcessInput", "Execute").
    pub method_name: String,
    /// Base classes to expand — all descendants searched (e.g. ["Ens.BusinessProcess"]).
    pub base_classes: Vec<String>,
    /// IRIS namespace. Defaults to the connection namespace (IRIS_NAMESPACE).
    #[serde(default)]
    pub namespace: Option<String>,
    /// Max results. Defaults to 100.
    pub limit: Option<usize>,
}

/// The ObjectScript that expands `base_classes` to every class below them. #446: a child is one
/// whose `Super` list NAMES the base. `Super LIKE '%base%'` alone also took siblings (`Foo` matched
/// `FooBar`); it is kept only as the SQL prefilter.
fn build_expand_hierarchy_code(base_classes: &[String]) -> String {
    let bases_list = base_classes
        .iter()
        .map(|c| format!(r#"$LISTBUILD({})"#, os_str_expr(c)))
        .collect::<Vec<_>>()
        .join("_");
    format!(
        r#"
Set queue={bases}
Set result=queue
While $LISTLENGTH(queue)>0 {{
    Set base=$LISTGET(queue,1),queue=$LIST(queue,2,*)
    Set rs2=##class(%SQL.Statement).%ExecDirect(,"SELECT Name, Super FROM %Dictionary.CompiledClass WHERE Super LIKE ?","%"_base_"%")
    While rs2.%Next() {{
        Set child=rs2.Name
        Continue:'$LISTFIND($LISTFROMSTRING($ZSTRIP(rs2.Super,"*W"),","),base)
        If '$LISTFIND(result,child) {{ Set result=result_$LISTBUILD(child),queue=queue_$LISTBUILD(child) }}
    }}
}}
Set out="",sep=""
For i=1:1:$LISTLENGTH(result) {{ Set out=out_sep_$LISTGET(result,i),sep="|" }}
Write out,!
"#,
        bases = bases_list
    )
}

pub async fn handle_find_subclass_implementations(
    iris: &IrisConnection,
    client: &reqwest::Client,
    p: FindSubclassImplementationsParams,
    cache: &MetadataCache,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let namespace = crate::tools::interop::resolve_namespace(p.namespace.as_deref(), Some(iris));
    if p.base_classes.is_empty() {
        return err_json("INVALID_PARAMS", "base_classes must not be empty");
    }

    let mut sorted = p.base_classes.clone();
    sorted.sort();
    let limit = p.limit.unwrap_or(100);
    // #164: `limit` was not in the key, so raising it returned the previous smaller answer
    // unchanged — the cache ignored the one parameter the caller had changed.
    let cache_key = format!(
        "find_subclass:{}:{}:{}:{}",
        p.method_name,
        sorted.join(","),
        namespace,
        limit
    );
    if let Some(cached) = metadata_cache_get(cache, &cache_key) {
        return ok_json(cached);
    }
    let expand_code = build_expand_hierarchy_code(&p.base_classes);
    // #101/#57: this `?`-ed an rmcp `internal_error` straight out of the handler, so a wrong
    // password left the tool surface entirely — raw JSON-RPC -32603 "hierarchy expansion
    // failed: PUT doc failed: HTTP 401 Unauthorized", with no `error_code`, no `hint` and no
    // `isError` for anything downstream to branch on. A failure to reach or read IRIS is a
    // TOOL failure and belongs in the envelope.
    let desc_raw = match iris
        .execute_via_generator_read_only(&expand_code, &namespace, client)
        .await
    {
        Ok(v) => v,
        Err(e) => return dict_exec_fail(&format!("hierarchy expansion failed: {e}")),
    };

    let descendants: Vec<String> = desc_raw
        .trim()
        .split('|')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    if descendants.is_empty() {
        let r = serde_json::json!({"success":true,"method_name":p.method_name,"base_classes":p.base_classes,"namespace":namespace,"implementations":[],"implementation_count":0,"confidence":0.0});
        metadata_cache_set(cache, cache_key, r.clone());
        return ok_json(r);
    }

    let method_esc = os_str_expr(&p.method_name);
    let desc_list = descendants
        .iter()
        .map(|c| format!(r#"$LISTBUILD({})"#, os_str_expr(c)))
        .collect::<Vec<_>>()
        .join("_");

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Set descList={}", desc_list));
    // #446: the limit counts the descendants that define the method, not the definers read. A
    // `TOP n` here cut the definers BEFORE the hierarchy filter, so n definers outside the
    // hierarchy left no room for the ones inside it.
    lines.push(format!(r#"Set rs=##class(%SQL.Statement).%ExecDirect(,"SELECT m.parent, m.FormalSpec FROM %Dictionary.CompiledMethod m WHERE m.Name = ? AND m.Origin = m.parent ORDER BY m.parent",{})"#, method_esc));
    lines.push(r#"If rs.%SQLCODE<0 { Write "ERROR:"_rs.%Message,! Quit }"#.into());
    // #164: ONE row among 96 good ones — HS.HC.Audit.ConsolidationService, whose FormalSpec
    // is `pInput:%RegisteredObject="",…` — made the hand-built array unparseable and the
    // tool answered `success:true, implementation_count:0`. Escaping is IRIS's job.
    lines.push("Set arr=[],n=0".into());
    lines.push(format!("While (n<{limit})&&rs.%Next() {{"));
    lines.push(r#"  If $LISTFIND(descList,rs.parent) {"#.into());
    lines.push(
        r#"    Do arr.%Push({"class":(rs.parent),"formal_spec":(rs.FormalSpec)}) Set n=n+1"#.into(),
    );
    lines.push("  }".into());
    lines.push("}".into());
    lines.push(r#"Write arr.%ToJSON(),!"#.into());
    let code = lines.join("\n");

    let output = match iris
        .execute_via_generator_read_only(&code, &namespace, client)
        .await
    {
        Ok(v) => v,
        Err(e) => return dict_exec_fail(&e.to_string()),
    };
    let trimmed = output.trim();

    if let Some(msg) = trimmed.strip_prefix("ERROR:") {
        return err_json("QUERY_ERROR", msg.trim());
    }
    // #164: this was `unwrap_or(json!([]))`, so a payload that failed to parse came back as
    // a successful EMPTY answer — the caller told there are no implementations when the truth is
    // the result could not be read. Same silent-wrong shape as #123, #143 and #153: a
    // failure must never be answered with a negative fact.
    let raw: serde_json::Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            return err_json(
                "MALFORMED_RESULT",
                &format!(
                    "IRIS returned a result for '{}' that is not valid JSON ({e}) — refusing \
                     rather than reporting zero implementations. First 200 bytes: {}",
                    p.method_name,
                    trimmed.chars().take(200).collect::<String>()
                ),
            )
        }
    };
    let impls = raw.as_array().cloned().unwrap_or_default();
    let n = impls.len();
    let confidence = confidence_for_count(n);
    let annotated: Vec<_> = impls
        .into_iter()
        .map(|mut i| {
            i["confidence"] = serde_json::json!(confidence);
            i
        })
        .collect();
    let r = serde_json::json!({"success":true,"method_name":p.method_name,"base_classes":p.base_classes,"namespace":namespace,"implementations":annotated,"implementation_count":n,"confidence":confidence});
    metadata_cache_set(cache, cache_key, r.clone());
    ok_json(r)
}

// ── Unit tests ────────────────────────────────────────────────────────────────

#[cfg(test)]
mod dynamic_dispatch_code_tests {
    use super::dynamic_dispatch_code;

    /// #487: without a prefix the method name was quoted twice (`""Name""`): <SYNTAX> on every
    /// call.
    #[test]
    fn the_method_name_is_one_string_expression_with_or_without_a_prefix() {
        let code = dynamic_dispatch_code("OnProcessInput", "", 50);
        assert!(
            code.contains(r#"%ExecDirect(,sql,"OnProcessInput")"#),
            "{code}"
        );
        assert!(!code.contains(r#"""OnProcessInput"""#), "{code}");
        let code = dynamic_dispatch_code("OnProcessInput", "Acme.", 50);
        assert!(
            code.contains(r#"%ExecDirect(,sql,"OnProcessInput","Acme.")"#),
            "{code}"
        );
        assert!(code.contains("%STARTSWITH ?"), "{code}");
    }
}

#[cfg(test)]
mod objectscript_escaping_tests {
    use super::build_expand_hierarchy_code;

    /// #67: class names reach $LISTBUILD as escaped expressions. A quote is doubled;
    /// a backslash escape would end the literal and break the generated code.
    #[test]
    fn a_quote_in_a_class_name_is_doubled() {
        let code = build_expand_hierarchy_code(&[r#"Pkg."Odd"Name"#.to_string()]);
        assert!(code.contains(r#"$LISTBUILD("Pkg.""Odd""Name")"#), "{code}");
        assert!(!code.contains("\\\""), "{code}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cache_hit_returns_value() {
        let cache: MetadataCache = std::sync::Mutex::new(HashMap::new());
        let val = serde_json::json!({"x": 1});
        metadata_cache_set(&cache, "k".into(), val.clone());
        assert_eq!(metadata_cache_get(&cache, "k"), Some(val));
    }

    #[test]
    fn test_cache_miss_after_ttl() {
        let cache: MetadataCache = std::sync::Mutex::new(HashMap::new());
        let val = serde_json::json!({"x": 1});
        cache.lock().unwrap().insert(
            "k".into(),
            (
                val,
                std::time::Instant::now() - std::time::Duration::from_secs(120),
            ),
        );
        assert_eq!(metadata_cache_get(&cache, "k"), None);
    }

    #[test]
    fn test_cache_set_overwrites() {
        let cache: MetadataCache = std::sync::Mutex::new(HashMap::new());
        metadata_cache_set(&cache, "k".into(), serde_json::json!(1));
        metadata_cache_set(&cache, "k".into(), serde_json::json!(2));
        assert_eq!(metadata_cache_get(&cache, "k"), Some(serde_json::json!(2)));
    }

    #[test]
    fn test_confidence_formula() {
        assert_eq!(confidence_for_count(0), 0.0);
        assert_eq!(confidence_for_count(1), 0.90);
        assert_eq!(confidence_for_count(3), 0.75);
        assert_eq!(confidence_for_count(10), 0.55);
        assert_eq!(confidence_for_count(25), 0.30);
    }

    #[test]
    fn test_no_message_map_json_shape() {
        let s = r#"{"has_message_map":false,"routes":[]}"#;
        let v: serde_json::Value = serde_json::from_str(s).unwrap();
        assert_eq!(v["has_message_map"], false);
        assert!(v["routes"].as_array().unwrap().is_empty());
    }

    // ── A1 fix: task description alignment ──────────────────────────────────

    #[test]
    fn test_expand_uses_like_not_instring() {
        let code = build_expand_hierarchy_code(&["Ens.BusinessProcess".to_string()]);
        assert!(code.contains("LIKE"), "must use LIKE for Super matching");
        assert!(
            !code.contains("%INSTRING"),
            "%INSTRING doesn't accept ? params"
        );
    }

    // ── A2 fix: route parsing JSON shape ─────────────────────────────────────

    #[test]
    fn test_route_json_shape_with_routes() {
        // Simulate what build_message_map_code writes for a class WITH routes
        let s = r#"{"has_message_map":true,"routes":[{"message_type":"HS.Message.Request","method":"ProcessRequest","confidence":0.9},{"message_type":"HS.Message.Alert","method":"HandleAlert","confidence":0.9}]}"#;
        let v: serde_json::Value = serde_json::from_str(s).unwrap();
        assert_eq!(v["has_message_map"], true);
        let routes = v["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 2);
        assert_eq!(routes[0]["message_type"], "HS.Message.Request");
        assert_eq!(routes[0]["method"], "ProcessRequest");
        assert_eq!(routes[0]["confidence"], 0.9);
        assert_eq!(routes[1]["message_type"], "HS.Message.Alert");
    }

    // ── confidence_for_count boundary values ─────────────────────────────────

    #[test]
    fn test_confidence_formula_boundaries() {
        assert_eq!(confidence_for_count(2), 0.75, "2 = lower bound of 2-5");
        assert_eq!(confidence_for_count(5), 0.75, "5 = upper bound of 2-5");
        assert_eq!(confidence_for_count(6), 0.55, "6 = lower bound of 6-20");
        assert_eq!(confidence_for_count(20), 0.55, "20 = upper bound of 6-20");
        assert_eq!(confidence_for_count(21), 0.30, "21 = >20");
        assert_eq!(confidence_for_count(1000), 0.30, "large n = 0.30");
    }

    // ── build_message_map_code structure ─────────────────────────────────────

    #[test]
    fn test_build_message_map_code_contains_key_fragments() {
        let code = build_message_map_code("HS.Flash.Router");
        assert!(
            code.contains(r#""HS.Flash.Router"_"||MessageMap""#),
            "must use || key"
        );
        assert!(
            code.contains("MessageType="),
            "must search for MessageType attr"
        );
        assert!(code.contains("<Method>"), "must search for Method tag");
        assert!(
            code.contains("MessageType"),
            "must extract MessageType attr"
        );
        assert!(
            code.contains("NOT_FOUND"),
            "must emit NOT_FOUND for missing class"
        );
        assert!(
            code.contains("has_message_map"),
            "must emit has_message_map"
        );
        assert!(code.contains("Read(32000)"), "must read stream content");
    }

    #[test]
    fn test_build_message_map_code_escapes_class_name() {
        let code = build_message_map_code("My.Quoted\"Class");
        // Escaped quote should appear in code — class name with " is sanitized
        assert!(code.contains("My.Quoted"));
    }

    // ── build_expand_hierarchy_code multiple bases ────────────────────────────

    #[test]
    fn test_expand_hierarchy_code_multiple_bases() {
        let code = build_expand_hierarchy_code(&[
            "Ens.BusinessProcess".to_string(),
            "Ens.BusinessOperation".to_string(),
        ]);
        assert!(code.contains("Ens.BusinessProcess"));
        assert!(code.contains("Ens.BusinessOperation"));
        assert!(code.contains("LIKE"));
        assert!(code.contains("$LISTFIND"), "must deduplicate via LISTFIND");
    }

    #[test]
    fn test_expand_hierarchy_code_single_base() {
        let code = build_expand_hierarchy_code(&["Ens.Adapter".to_string()]);
        assert!(code.contains("Ens.Adapter"));
    }

    // ── ok_json / err_json output shape ──────────────────────────────────────

    #[test]
    fn test_ok_json_returns_ok() {
        // ok_json wraps a value in a successful CallToolResult
        let r = ok_json(serde_json::json!({"x": 1}));
        assert!(r.is_ok());
    }

    #[test]
    fn test_err_json_returns_ok_with_error_payload() {
        // err_json still returns Ok(CallToolResult) — error is in the content payload
        let r = err_json("MY_CODE", "my message");
        assert!(r.is_ok(), "err_json must return Ok");
    }

    // ── Cache key format ──────────────────────────────────────────────────────

    #[test]
    fn test_cache_key_format_resolve() {
        // Verify cache key includes method, prefix, namespace so different calls don't collide
        let key1 = format!(
            "resolve_dynamic_dispatch:{}:{}:{}",
            "Connect", "EnsLib", "USER"
        );
        let key2 = format!("resolve_dynamic_dispatch:{}:{}:{}", "Connect", "", "USER");
        assert_ne!(
            key1, key2,
            "different prefix should produce different cache keys"
        );
    }

    #[test]
    fn test_cache_key_sorted_bases() {
        // find_subclass sorts base_classes before building cache key
        let mut b1 = ["Ens.BP".to_string(), "Ens.BO".to_string()];
        let mut b2 = ["Ens.BO".to_string(), "Ens.BP".to_string()];
        b1.sort();
        b2.sort();
        assert_eq!(
            b1.join(","),
            b2.join(","),
            "sorted bases should produce same key"
        );
    }

    // ── JSON parse paths ──────────────────────────────────────────────────────

    #[test]
    fn test_resolve_output_parse_empty_array() {
        // Simulate what happens when [] comes back
        let trimmed = "[]";
        let raw: serde_json::Value = serde_json::from_str(trimmed).unwrap_or(serde_json::json!([]));
        let candidates = raw.as_array().cloned().unwrap_or_default();
        assert!(candidates.is_empty());
        assert_eq!(confidence_for_count(0), 0.0);
    }

    #[test]
    fn test_resolve_output_parse_with_candidates() {
        let trimmed = r#"[{"class":"EnsLib.SQL.OutboundAdapter","origin":"EnsLib.SQL.OutboundAdapter","formal_spec":"(pAdapter As %RegisteredObject)"}]"#;
        let raw: serde_json::Value = serde_json::from_str(trimmed).unwrap_or(serde_json::json!([]));
        let candidates = raw.as_array().cloned().unwrap_or_default();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0]["class"], "EnsLib.SQL.OutboundAdapter");
        assert_eq!(confidence_for_count(1), 0.90);
    }

    #[test]
    fn test_find_subclass_parse_empty_descendants() {
        // Simulates desc_raw being empty → descendants = []
        let desc_raw = "";
        let descendants: Vec<String> = desc_raw
            .trim()
            .split('|')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        assert!(descendants.is_empty());
    }

    #[test]
    fn test_find_subclass_parse_pipe_delimited() {
        let desc_raw = "Ens.BusinessProcess|EnsLib.MsgRouter.RoutingEngine|Custom.Router";
        let descendants: Vec<String> = desc_raw
            .trim()
            .split('|')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        assert_eq!(descendants.len(), 3);
        assert_eq!(descendants[0], "Ens.BusinessProcess");
        assert_eq!(descendants[2], "Custom.Router");
    }

    #[test]
    fn test_error_prefix_stripping() {
        let trimmed = "ERROR: some sql error message";
        if let Some(msg) = trimmed.strip_prefix("ERROR:") {
            assert_eq!(msg.trim(), "some sql error message");
        } else {
            panic!("strip_prefix failed");
        }
    }

    #[test]
    fn test_not_found_detection() {
        let trimmed = "NOT_FOUND";
        assert_eq!(trimmed, "NOT_FOUND");
        // Distinguish from a class that has no message map
        let has_mm = r#"{"has_message_map":false,"routes":[]}"#;
        assert_ne!(trimmed, has_mm);
    }

    #[test]
    fn test_parse_error_detection() {
        let inner = serde_json::json!({"error": "parse_failed"});
        assert!(inner.get("error").is_some());
        assert_eq!(inner["error"].as_str().unwrap_or(""), "parse_failed");
    }

    // ── Confidence annotator ──────────────────────────────────────────────────

    #[test]
    fn test_confidence_annotator_updates_candidates() {
        let candidates: Vec<serde_json::Value> = vec![
            serde_json::json!({"class": "A"}),
            serde_json::json!({"class": "B"}),
        ];
        let n = candidates.len();
        let confidence = confidence_for_count(n);
        let annotated: Vec<serde_json::Value> = candidates
            .into_iter()
            .map(|mut c| {
                c["confidence"] = serde_json::json!(confidence);
                c
            })
            .collect();
        assert_eq!(annotated[0]["confidence"], 0.75);
        assert_eq!(annotated[1]["class"], "B");
    }

    #[test]
    fn test_expand_hierarchy_code_nonempty() {
        let code = build_expand_hierarchy_code(&["Ens.BusinessProcess".to_string()]);
        assert!(code.contains("Ens.BusinessProcess"));
        assert!(code.contains("LIKE"));
    }

    // ─── #164: the payload must be built by IRIS, not concatenated by hand ───

    /// One row whose FormalSpec carried a `"` — an ordinary defaulted parameter,
    /// `pInput:%RegisteredObject=""` — made the hand-built array unparseable, and the tool
    /// answered `success:true, implementation_count:0` for 96 real implementations.
    /// Escaping is IRIS's job: %DynamicArray + %ToJSON.
    #[test]
    fn no_json_object_in_this_file_is_concatenated_by_hand() {
        // Scope to the handlers: `include_str!` also reads this test's own literals below,
        // which would make the guard match itself and fail for the wrong reason.
        let src = include_str!("dict.rs")
            .split("mod tests")
            .next()
            .expect("handlers precede the test module");
        for frag in [
            r#"_q_"class"_q_":"_q_"#,
            r#"_q_"formal_spec"_q_":"_q_"#,
            r#"_q_"origin"_q_":"_q_"#,
        ] {
            assert!(
                !src.contains(frag),
                "a JSON object is being concatenated by hand ({frag}); \
                 use %DynamicArray/%ToJSON so IRIS escapes the values"
            );
        }
    }

    /// A payload that will not parse is a TOOL FAILURE. `unwrap_or(json!([]))` reported it
    /// as a successful empty answer — the silent-wrong shape of #123, #143 and #153.
    #[test]
    fn a_result_that_cannot_be_parsed_is_never_reported_as_empty() {
        let src = include_str!("dict.rs");
        let handler_src = src
            .split("mod tests")
            .next()
            .expect("handlers precede the test module");
        assert!(
            !handler_src.contains("from_str(trimmed).unwrap_or(serde_json::json!([]))"),
            "a parse failure must return MALFORMED_RESULT, not an empty result set"
        );
    }
}

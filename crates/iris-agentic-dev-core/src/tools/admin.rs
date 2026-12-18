//! IRIS administration tools — namespace, database, user, role, and webapp management.
//! All operations execute in the %SYS namespace via HTTP ObjectScript execution.
//! Read operations are always available; write operations require IRIS_ADMIN_TOOLS=1.

use crate::iris::connection::IrisConnection;
use crate::objectscript::os_str_expr;
use rmcp::{model::*, ErrorData as McpError};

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

/// Issue #101: every failing admin call reported `IRIS_UNREACHABLE` and inherited the
/// "check IRIS_HOST / IRIS_WEB_PORT" hint — including a wrong password, which IRIS had
/// answered with a 401 from that very host and port. `IRIS_UNREACHABLE` now comes only from
/// the network arm; a 401/403 names the credentials, and everything else says the request
/// failed without claiming to know why.
///
/// `err_json("IRIS_UNREACHABLE", "No IRIS connection")` is deliberately NOT routed here:
/// that guard fires before any request, and there genuinely is no connection.
fn admin_error_code(msg: &str) -> &'static str {
    crate::tools::interop::classify_iris_error_or(msg, "IRIS_REQUEST_FAILED")
}

/// Returns true if write operations are permitted (IRIS_ADMIN_TOOLS=1 or true).
pub fn admin_write_allowed() -> bool {
    std::env::var("IRIS_ADMIN_TOOLS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

fn write_disabled() -> Result<CallToolResult, McpError> {
    err_json(
        "ADMIN_WRITE_DISABLED",
        "Set IRIS_ADMIN_TOOLS=1 to enable admin write operations.",
    )
}

// ── List namespaces ──────────────────────────────────────────────────────────

pub async fn admin_list_namespaces_impl(
    iris: Option<&IrisConnection>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    match iris
        .query(
            "SELECT Name, Globals, Routines FROM Config.Namespaces ORDER BY Name",
            vec![],
            "%SYS",
            &client,
        )
        .await
    {
        Ok(resp) => {
            let rows = resp["result"]["content"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let namespaces: Vec<serde_json::Value> = rows
                .iter()
                .map(|r| {
                    serde_json::json!({
                        "name": r["Name"],
                        "code_database": r["Routines"],
                        "data_database": r["Globals"],
                    })
                })
                .collect();
            let count = namespaces.len();
            ok_json(serde_json::json!({"success":true,"namespaces":namespaces,"count":count}))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── List databases ───────────────────────────────────────────────────────────

pub async fn admin_list_databases_impl(
    iris: Option<&IrisConnection>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    // Use SYS.Database:List query (documented in IRIS class reference)
    let code = r#"Set tRS=##class(%ResultSet).%New("SYS.Database:List")
Set tSC=tRS.Execute()
If $$$ISERR(tSC) { Write "ERROR:"_$System.Status.GetErrorText(tSC) Quit }
While tRS.Next() {
  Write tRS.Get("Directory"),"|",tRS.Get("Mounted"),"|",tRS.Get("Size"),"|",tRS.Get("MaxSize"),!
}"#;
    match iris
        .execute_via_generator_read_only(code, "%SYS", &client)
        .await
    {
        Ok(out) => {
            let databases = match parse_database_listing(&out) {
                DatabaseListing::Rows(rows) => rows,
                DatabaseListing::ToolError(msg) => return err_json("INTEROP_ERROR", &msg),
                DatabaseListing::GeneratorFailure(msg) => {
                    return err_json(
                        "IRIS_RUNTIME_ERROR",
                        &format!(
                            "listing the databases failed, so which ones exist is UNKNOWN — this \
                             is not an empty list: {msg}"
                        ),
                    )
                }
            };
            let count = databases.len();
            ok_json(serde_json::json!({"success":true,"databases":databases,"count":count}))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── List users ───────────────────────────────────────────────────────────────

pub async fn admin_list_users_impl(
    iris: Option<&IrisConnection>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    // Fetch all to get total_count; password never exposed. #489: `Roles` is a $LIST, which came
    // back as raw bytes ("\u0006\u0001%All"); $LISTTOSTRING gives "%All" (measured on IRIS 2026.1
    // and IRIS 2018.1).
    match iris
        .query(
            "SELECT Name, FullName, Enabled, $LISTTOSTRING(Roles) AS Roles FROM Security.Users ORDER BY Name",
            vec![],
            "%SYS",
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
            let users: Vec<serde_json::Value> = rows
                .into_iter()
                .take(100)
                .map(|r| {
                    serde_json::json!({
                        "name": r["Name"],
                        "full_name": r["FullName"],
                        "enabled": r["Enabled"],
                        "roles": r["Roles"],
                    })
                })
                .collect();
            let count = users.len();
            ok_json(serde_json::json!({
                "success": true,
                "users": users,
                "count": count,
                "truncated": truncated,
                "total_count": total,
            }))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── List roles ───────────────────────────────────────────────────────────────

pub async fn admin_list_roles_impl(
    iris: Option<&IrisConnection>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    match iris
        .query(
            "SELECT Name, Description FROM Security.Roles ORDER BY Name",
            vec![],
            "%SYS",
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
            let roles: Vec<serde_json::Value> = rows
                .into_iter()
                .take(100)
                .map(|r| serde_json::json!({"name": r["Name"], "description": r["Description"]}))
                .collect();
            let count = roles.len();
            ok_json(serde_json::json!({
                "success": true,
                "roles": roles,
                "count": count,
                "truncated": truncated,
                "total_count": total,
            }))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── List webapps ─────────────────────────────────────────────────────────────

pub async fn admin_list_webapps_impl(
    iris: Option<&IrisConnection>,
    type_filter: Option<&str>,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    // Try with Type column first; fall back to without if needed
    let resp = iris
        .query(
            "SELECT Name, NameSpace, DispatchClass, Enabled, Type FROM Security.Applications ORDER BY Name",
            vec![],
            "%SYS",
            &client,
        )
        .await;
    let rows = match resp {
        Ok(r) => r["result"]["content"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
        Err(e) => return err_json(admin_error_code(&e.to_string()), &e.to_string()),
    };

    let mut webapps: Vec<serde_json::Value> = rows
        .into_iter()
        .filter_map(|r| {
            // Determine type: use Type field if numeric, else infer from DispatchClass
            let type_val = match r["Type"].as_i64() {
                Some(1) => "REST",
                Some(0) => "CSP",
                _ => {
                    if r["DispatchClass"]
                        .as_str()
                        .map(|s| !s.is_empty())
                        .unwrap_or(false)
                    {
                        "REST"
                    } else {
                        "CSP"
                    }
                }
            };
            // Apply filter
            if let Some(filter) = type_filter {
                if !type_val.eq_ignore_ascii_case(filter) {
                    return None;
                }
            }
            Some(serde_json::json!({
                "path": r["Name"],
                "namespace": r["NameSpace"],
                "dispatch_class": r["DispatchClass"],
                "enabled": r["Enabled"],
                "type": type_val,
            }))
        })
        .collect();

    let filtered_total = webapps.len();
    let truncated = filtered_total > 100;
    webapps.truncate(100);
    let count = webapps.len();
    ok_json(serde_json::json!({
        "success": true,
        "webapps": webapps,
        "count": count,
        "truncated": truncated,
        "total_count": filtered_total,
    }))
}

// ── List user roles ──────────────────────────────────────────────────────────

pub async fn admin_list_user_roles_impl(
    iris: Option<&IrisConnection>,
    username: &str,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let un = os_str_expr(username);
    let code = format!(
        r#"Set tSC=##class(Security.Users).Get({un},.props)
If $$$ISERR(tSC) {{ Write "ERROR:USER_NOT_FOUND:User not found: "_{un} Quit }}
Write $GET(props("Roles"))"#
    );
    match iris
        .execute_via_generator_read_only(&code, "%SYS", &client)
        .await
    {
        Ok(out) => {
            let out = out.trim();
            let roles = match parse_user_roles(out) {
                UserRoles::Roles(roles) => roles,
                UserRoles::NotFound(msg) => return err_json("USER_NOT_FOUND", &msg),
                UserRoles::GeneratorFailure(msg) => {
                    return err_json(
                        "IRIS_RUNTIME_ERROR",
                        &format!(
                            "reading the roles of {username} failed, so which roles they hold is \
                             UNKNOWN — this is not an empty role list: {msg}"
                        ),
                    )
                }
            };
            ok_json(serde_json::json!({"success":true,"username":username,"roles":roles}))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Get webapp ───────────────────────────────────────────────────────────────

pub async fn admin_get_webapp_impl(
    iris: Option<&IrisConnection>,
    path: &str,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let p = os_str_expr(path);
    let code = format!(
        r#"Set tSC=##class(Security.Applications).Get({p},.props)
If $$$ISERR(tSC) {{ Write "ERROR:WEBAPP_NOT_FOUND:Webapp not found: "_{p} Quit }}
Set dc=$GET(props("DispatchClass"))
Set ns=$GET(props("NameSpace"))
Set en=$GET(props("Enabled"))
Set tp=$SELECT(dc'="":"REST",1:"CSP")
Write ns_"|"_dc_"|"_en_"|"_tp"#
    );
    match iris
        .execute_via_generator_read_only(&code, "%SYS", &client)
        .await
    {
        Ok(out) => {
            let out = out.trim();
            if let Some(msg) = out.strip_prefix("ERROR:WEBAPP_NOT_FOUND:") {
                return err_json("WEBAPP_NOT_FOUND", msg);
            }
            let parts: Vec<&str> = out.splitn(4, '|').collect();
            if parts.len() < 4 {
                return err_json("INTEROP_ERROR", "unexpected response from IRIS");
            }
            ok_json(serde_json::json!({
                "success": true,
                "path": path,
                "namespace": parts[0],
                "dispatch_class": parts[1],
                "enabled": parts[2] != "0",
                "type": parts[3],
            }))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Check permission ─────────────────────────────────────────────────────────

pub async fn admin_check_permission_impl(
    iris: Option<&IrisConnection>,
    resource: &str,
    permission: &str,
) -> Result<CallToolResult, McpError> {
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    // Map common permission names to IRIS operation codes
    let perm_upper = permission.to_uppercase();
    let op = match perm_upper.as_str() {
        "USE" | "U" => "U",
        "WRITE" | "W" => "W",
        "READ" | "R" => "R",
        "CREATE" | "C" => "C",
        "DELETE" | "D" => "D",
        other => other,
    };
    let res = os_str_expr(resource);
    let op_escaped = os_str_expr(op);
    // %SYSTEM.Security.Check(ResourceName, Permissions) — documented IRIS API
    let code = format!(
        r#"If ##class(%SYSTEM.Security).Check({},{}) {{ Write "GRANTED" }} Else {{ Write "DENIED" }}"#,
        res, op_escaped
    );
    // Get the current username from env for reporting
    let current_user = std::env::var("IRIS_USERNAME").unwrap_or_else(|_| "_SYSTEM".into());
    match iris
        .execute_via_generator_read_only(&code, "%SYS", &client)
        .await
    {
        Ok(out) => {
            let granted = out.trim() == "GRANTED";
            ok_json(serde_json::json!({
                "success": true,
                "resource": resource,
                "permission": permission,
                "granted": granted,
                "user": current_user,
            }))
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Write: create user ────────────────────────────────────────────────────────

pub async fn admin_create_user_impl(
    iris: Option<&IrisConnection>,
    username: &str,
    password: &str,
    full_name: Option<&str>,
    roles: Option<&str>,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let un = os_str_expr(username);
    let pw = os_str_expr(password);
    let fn_ = os_str_expr(full_name.unwrap_or(""));
    let ro = os_str_expr(roles.unwrap_or(""));
    let code = format!(
        r#"Set props("Password")={pw}
Set props("FullName")={fn_}
Set props("Roles")={ro}
Set tSC=##class(Security.Users).Create({un},.props)
If $$$ISERR(tSC) {{ Write "ERROR:USER_EXISTS:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = out.trim();
            if out == "OK" {
                ok_json(
                    serde_json::json!({"success":true,"action":"create_user","username":username}),
                )
            } else if let Some(msg) = out.strip_prefix("ERROR:USER_EXISTS:") {
                err_json("USER_EXISTS", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Write: update user ────────────────────────────────────────────────────────

pub async fn admin_update_user_impl(
    iris: Option<&IrisConnection>,
    username: &str,
    password: Option<&str>,
    enabled: Option<bool>,
    roles: Option<&str>,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let un = os_str_expr(username);
    let mut set_lines = String::new();
    if let Some(pw) = password {
        set_lines.push_str(&format!("Set props(\"Password\")={}\n", os_str_expr(pw)));
    }
    if let Some(en) = enabled {
        set_lines.push_str(&format!(
            "Set props(\"Enabled\")={}\n",
            if en { 1 } else { 0 }
        ));
    }
    if let Some(ro) = roles {
        set_lines.push_str(&format!("Set props(\"Roles\")={}\n", os_str_expr(ro)));
    }
    let code = format!(
        r#"Set tSC=##class(Security.Users).Get({un},.props)
If $$$ISERR(tSC) {{ Write "ERROR:USER_NOT_FOUND:User not found: "_{un} Quit }}
{set_lines}Set tSC2=##class(Security.Users).Modify({un},.props)
If $$$ISERR(tSC2) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC2) }} Else {{ Write "OK" }}"#
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = out.trim();
            if out == "OK" {
                ok_json(
                    serde_json::json!({"success":true,"action":"update_user","username":username}),
                )
            } else if let Some(msg) = out.strip_prefix("ERROR:USER_NOT_FOUND:") {
                err_json("USER_NOT_FOUND", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Write: delete user ────────────────────────────────────────────────────────

pub async fn admin_delete_user_impl(
    iris: Option<&IrisConnection>,
    username: &str,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let un = os_str_expr(username);
    let code = format!(
        r#"If '##class(Security.Users).Exists({un}) {{ Write "ERROR:USER_NOT_FOUND:User not found: "_{un} Quit }}
Set tSC=##class(Security.Users).Delete({un})
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = out.trim();
            if out == "OK" {
                ok_json(
                    serde_json::json!({"success":true,"action":"delete_user","username":username}),
                )
            } else if let Some(msg) = out.strip_prefix("ERROR:USER_NOT_FOUND:") {
                err_json("USER_NOT_FOUND", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Write: create namespace ───────────────────────────────────────────────────

pub async fn admin_create_namespace_impl(
    iris: Option<&IrisConnection>,
    name: &str,
    code_database: &str,
    data_database: &str,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let nm = os_str_expr(name);
    let cd = os_str_expr(code_database);
    let dd = os_str_expr(data_database);
    let code = format!(
        r#"Set ns("Globals")={dd}
Set ns("Routines")={cd}
Set ns("Database")={dd}
{create}
If $$$ISERR(tSC) {{ Write "ERROR:NAMESPACE_EXISTS:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#,
        create = crate::tools::interop::restoring_device(&format!(
            "Set tSC=##class(Config.Namespaces).Create({nm},.ns)"
        )),
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = crate::tools::interop::lifecycle_verdict(&out);
            if out == "OK" {
                ok_json(serde_json::json!({"success":true,"action":"create_namespace","name":name}))
            } else if let Some(msg) = out.strip_prefix("ERROR:NAMESPACE_EXISTS:") {
                err_json("NAMESPACE_EXISTS", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── interpreting generator output: three cases, never two ─────────────────────────────────────
//
// #437. Both functions below used to decide with `starts_with("ERROR:")`, which does NOT match
// the generator's other two failure shapes — `ERROR($ZERROR): <SIGNAL>…` (an abort that left no
// output) and `ERROR($DEVICE): …` (the body moved the current device, so the capture is short).
// Neither starts with `ERROR:`; both fell through into the parser and came back as DATA with
// `success: true`. A `<PROTECT>` on a system database became a database named
// `ERROR($ZERROR): <PROTECT>…`, and a failed role read became a list of roles.
//
// `runtime_abort_line` is the one place those shapes are recognised, so both now ask it first.
// The third enum case is what makes the compiler enumerate the call sites — see CLAUDE.md.

/// Rows of `SYS.Database:List`, or why they could not be read.
pub enum DatabaseListing {
    Rows(Vec<serde_json::Value>),
    /// The snippet ran and `SYS.Database:List` itself refused — a `%Status` we can quote.
    ToolError(String),
    /// The wrapper could not run the snippet, or could not capture what it wrote.
    GeneratorFailure(String),
}

pub fn parse_database_listing(out: &str) -> DatabaseListing {
    let out = out.trim();
    if let Some(reason) = crate::tools::runtime_abort_line(out) {
        return DatabaseListing::GeneratorFailure(reason.to_string());
    }
    if out.starts_with("ERROR:") {
        return DatabaseListing::ToolError(out.to_string());
    }
    DatabaseListing::Rows(
        out.lines()
            .filter(|l| !l.is_empty())
            .map(|line| {
                let parts: Vec<&str> = line.splitn(4, '|').collect();
                serde_json::json!({
                    "directory": parts.first().copied().unwrap_or(""),
                    "mounted": parts.get(1).copied().unwrap_or("0") != "0",
                    "size_mb": parts.get(2).copied().unwrap_or("0").trim().parse::<f64>().unwrap_or(0.0),
                    "max_size_mb": parts.get(3).copied().unwrap_or("0").trim().parse::<f64>().unwrap_or(0.0),
                })
            })
            .collect(),
    )
}

/// The roles a user holds, or why they could not be read.
pub enum UserRoles {
    Roles(Vec<String>),
    NotFound(String),
    GeneratorFailure(String),
}

pub fn parse_user_roles(out: &str) -> UserRoles {
    let out = out.trim();
    if let Some(msg) = out.strip_prefix("ERROR:USER_NOT_FOUND:") {
        return UserRoles::NotFound(msg.to_string());
    }
    if let Some(reason) = crate::tools::runtime_abort_line(out) {
        return UserRoles::GeneratorFailure(reason.to_string());
    }
    // A role name never begins with `ERROR`, so anything that does is a failure shape this
    // function has not been taught — report it rather than splitting it into role names.
    if out.starts_with("ERROR") {
        return UserRoles::GeneratorFailure(out.to_string());
    }
    if out.is_empty() {
        return UserRoles::Roles(vec![]);
    }
    UserRoles::Roles(out.split(',').map(|r| r.trim().to_string()).collect())
}

// ── Write: delete namespace ───────────────────────────────────────────────────

pub async fn admin_delete_namespace_impl(
    iris: Option<&IrisConnection>,
    name: &str,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let nm = os_str_expr(name);
    // Deletes namespace definition only — databases are NOT deleted (by design)
    let code = format!(
        r#"If '##class(Config.Namespaces).Exists({nm}) {{ Write "ERROR:NAMESPACE_NOT_FOUND:Namespace not found: "_{nm} Quit }}
{delete}
If $$$ISERR(tSC) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#,
        delete = crate::tools::interop::restoring_device(&format!(
            "Set tSC=##class(Config.Namespaces).Delete({nm})"
        )),
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = crate::tools::interop::lifecycle_verdict(&out);
            if out == "OK" {
                ok_json(serde_json::json!({"success":true,"action":"delete_namespace","name":name}))
            } else if let Some(msg) = out.strip_prefix("ERROR:NAMESPACE_NOT_FOUND:") {
                err_json("NAMESPACE_NOT_FOUND", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Write: create webapp ──────────────────────────────────────────────────────

pub async fn admin_create_webapp_impl(
    iris: Option<&IrisConnection>,
    path: &str,
    namespace: &str,
    dispatch_class: Option<&str>,
    enabled: bool,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let p = os_str_expr(path);
    let ns = os_str_expr(namespace);
    let dc = os_str_expr(dispatch_class.unwrap_or(""));
    let en = if enabled { 1 } else { 0 };
    let code = format!(
        r#"Set props("NameSpace")={ns}
Set props("DispatchClass")={dc}
Set props("Enabled")={en}
Set props("AutheEnabled")=32
Set tSC=##class(Security.Applications).Create({p},.props)
If $$$ISERR(tSC) {{ Write "ERROR:WEBAPP_EXISTS:"_$System.Status.GetErrorText(tSC) }} Else {{ Write "OK" }}"#
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = out.trim();
            if out == "OK" {
                ok_json(serde_json::json!({"success":true,"action":"create_webapp","path":path}))
            } else if let Some(msg) = out.strip_prefix("ERROR:WEBAPP_EXISTS:") {
                err_json("WEBAPP_EXISTS", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

// ── Write: delete webapp ──────────────────────────────────────────────────────

pub async fn admin_delete_webapp_impl(
    iris: Option<&IrisConnection>,
    path: &str,
) -> Result<CallToolResult, McpError> {
    if !admin_write_allowed() {
        return write_disabled();
    }
    let iris = match iris {
        Some(i) => i,
        None => return err_json("IRIS_UNREACHABLE", "No IRIS connection"),
    };
    let client = iris.session_client().map_err(|_| iris_unreachable())?;
    let p = os_str_expr(path);
    let code = format!(
        r#"Set tSC=##class(Security.Applications).Get({p},.props)
If $$$ISERR(tSC) {{ Write "ERROR:WEBAPP_NOT_FOUND:Webapp not found: "_{p} Quit }}
Set tSC2=##class(Security.Applications).Delete({p})
If $$$ISERR(tSC2) {{ Write "ERROR:INTEROP_ERROR:"_$System.Status.GetErrorText(tSC2) }} Else {{ Write "OK" }}"#
    );
    match iris.execute_via_generator(&code, "%SYS", &client).await {
        Ok(out) => {
            let out = out.trim();
            if out == "OK" {
                ok_json(serde_json::json!({"success":true,"action":"delete_webapp","path":path}))
            } else if let Some(msg) = out.strip_prefix("ERROR:WEBAPP_NOT_FOUND:") {
                err_json("WEBAPP_NOT_FOUND", msg)
            } else {
                err_json("INTEROP_ERROR", out)
            }
        }
        Err(e) => err_json(admin_error_code(&e.to_string()), &e.to_string()),
    }
}

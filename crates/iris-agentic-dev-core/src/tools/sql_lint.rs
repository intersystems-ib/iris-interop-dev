//! Lightweight, IRIS-flavoured SQL lints for `iris_query` — pure functions, unit-testable
//! without a live IRIS. Targets the two dominant workshop failure shapes (ObjectScript typed
//! into a SQL tool, ~28 of 447 calls; and unquoted IRIS reserved words / wrong separators,
//! ~26 calls), plus a table-not-found classifier so the handler can point at `iris_table_info`
//! instead of letting the model guess nonexistent catalog tables (84 calls).

/// IRIS SQL reserved words that commonly bite when used as *unquoted* identifiers.
/// Not exhaustive — the high-frequency ones from the workshop logs + the IRIS SQL manual.
const RESERVED: &[&str] = &[
    "CONNECTION",
    "DEFAULT",
    "DOMAIN",
    "LANGUAGE",
    "OUTPUT",
    "USER",
    "VALUE",
    "ROLE",
    "WINDOW",
    "SECTION",
    "SYSTEM",
    "DATA",
    "FILE",
    "NAME",
    "TIME",
    "ZONE",
    "SIZE",
    "PUBLIC",
    "PRIVATE",
    "OPERATION",
    "STATEMENT",
    "WORK",
    // #624: the commonest alias pair in the cohort's monitoring queries —
    // `MIN(TimeCreated) AS First, MAX(TimeLogged) AS Last` — and both are reserved. Measured on
    // IRIS 2026.1: `AS First` is SQLCODE -1 "IDENTIFIER expected, reserved word FIRST found", and
    // the same alias WITHOUT `AS` is -25 "Input (FIRST) encountered after end of query".
    "FIRST",
    "LAST",
];

/// If the text looks like ObjectScript rather than SQL, return a short reason.
/// Conservative: only full-word leading commands and ObjectScript-only syntax, so a
/// legitimate `SELECT`/`WITH`/`VALUES` query is never misflagged.
pub fn looks_like_objectscript(query: &str) -> Option<&'static str> {
    let q = query.trim_start();
    let lower = q.to_ascii_lowercase();
    const OS_STARTS: &[&str] = &[
        "set ", "write ", "do ", "kill ", "new ", "quit", "zwrite ", "zn ", "merge ^", "if ",
        "for ", "while ",
    ];
    if OS_STARTS.iter().any(|p| lower.starts_with(p)) {
        return Some("starts with an ObjectScript command (set/write/do/kill/new/quit/...)");
    }
    if lower.contains("##class(") {
        return Some("contains ##class(...) — ObjectScript, not SQL");
    }
    if lower.contains("&sql(") {
        return Some(
            "contains &sql(...) — embedded SQL; run the surrounding ObjectScript via iris_execute",
        );
    }
    if q.starts_with('^') {
        return Some("starts with a ^global reference — ObjectScript, not SQL");
    }
    None
}

/// Non-fatal warnings for unquoted IRIS reserved words used as identifiers.
/// Skips words inside delimited identifiers / string literals.
pub fn reserved_word_warnings(query: &str) -> Vec<String> {
    let stripped = strip_quoted(query).to_ascii_uppercase();
    let mut out = Vec::new();
    for w in RESERVED {
        if contains_word(&stripped, w) {
            out.push(format!(
                "'{w}' is an IRIS SQL reserved word; if it names a column/table, delimit it with double quotes (\"{w}\")."
            ));
        }
    }
    out
}

/// Does the SQL error look like a missing-table/view/field error? (IRIS SQLCODE -30 etc.)
pub fn is_table_not_found(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains("table or view not found")
        || low.contains("table not found")
        || low.contains("sqlcode: -30")
        || low.contains("sqlcode=-30")
        || low.contains("sqlcode -30")
        // #208: the catch-all must not swallow SQLCODE -29, whose IRIS wording is
        // "Field 'X' not found in the applicable tables" — it contains both "not found" and
        // "table", so it matched, and the caller was told the TABLE was wrong when the table
        // had resolved perfectly and only the column was wrong. 8 of 14 students, 7 of 10
        // -29 errors carried the wrong hint. Both halves of TABLE_NOT_FOUND_HINT are false
        // for a -29: nothing to discover about the table, and dots-to-underscores has
        // nothing to do with a wrong column.
        || (low.contains("not found")
            && (low.contains("table") || low.contains("class"))
            && sqlcode(err) != Some(-29)
            && !low.contains("field '"))
}

/// Hint string pointing the model at the real schema-discovery path instead of guessing.
pub const TABLE_NOT_FOUND_HINT: &str = "Table/view not found. Call \
iris_table_info(table=\"Schema.Table\" or the class name) to list the real tables and columns \
before querying. IRIS SQL uses Schema.Table and maps package \
dots to '_' (e.g. class Ens.Util.Log -> table Ens_Util.Log; Ens.MessageHeader stays Ens.MessageHeader).";

/// The SQLCODE an IRIS SQL error reports, in any of the three spellings seen in the wild
/// (`SQLCODE: -359`, `SQLCODE=-359`, `SQLCODE -359`).
pub fn sqlcode(err: &str) -> Option<i32> {
    let low = err.to_ascii_lowercase();
    let at = low.find("sqlcode")? + "sqlcode".len();
    let rest = low[at..].trim_start_matches([':', '=', ' ']);
    let end = rest
        .char_indices()
        .find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && *c == '-')))
        .map(|(i, _)| i)
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Hints for the SQLCODEs the table did not reach (#126).
///
/// #208 corrected the premise of this comment. It used to claim that "-30 table not found and
/// -29 field not found were already covered and are demonstrably effective". -30 was; -29 never
/// had an arm here at all — it was merely ABSORBED by `is_table_not_found`'s catch-all, which is
/// exactly how the wrong hint got out. The one code this comment named as covered was the one
/// the server diagnosed backwards.
///
/// -359 was the third most common and the largest single
/// unhinted group, and it is the one where a hint helps most. `STRING_AGG` is real in other
/// dialects, so a model reaching for it learns only that THAT name is absent and tries the next
/// synonym — nothing tells it IRIS spells this `LIST()`.
///
/// Both suggestions below were executed against IRIS 2026.1 before being written down.
pub fn sqlcode_hint(err: &str) -> Option<&'static str> {
    match sqlcode(err)? {
        // #208: the table RESOLVED. Only the column did not, and a column name is not
        // derivable from a property name — SqlFieldName overrides the projection, so
        // `DeptCode` can project as `UnitCode`. Do not send the caller back to the table.
        -29 => Some(
            "SQLCODE -29 is a COLUMN error, not a table error: the table resolved and the field \
             name did not. Column names are NOT derivable from property names — SqlTableName and \
             SqlFieldName override the projection, so a property `DeptCode` can project as \
             column `UnitCode`. Call iris_table_info(table=\"<the table you just queried>\") to \
             list its real columns, or docs_introspect(class_name=\"<Class>\") for the class's \
             properties and their SqlFieldName. Do not re-derive the name from the class \
             definition.",
        ),
        -359 => Some(
            "No such SQL function in IRIS. IRIS does not carry the T-SQL/Postgres aggregate \
             names: string aggregation is LIST(expr) (verified: SELECT LIST(Name) FROM \
             Ens_Config.Production), and $LIST-valued columns use %DLIST. To see which class \
             methods ARE callable from SQL: SELECT parent, Name FROM %Dictionary.CompiledMethod \
             WHERE SqlProc = 1 AND parent %STARTSWITH '<Package>'.",
        ),
        // #329 item 4. Measured on IRIS 2026.1 rather than inferred, because the neighbouring
        // guesses were wrong: `BETWEEN 1 2` without AND and `IN 1` without parens are BOTH -1, and
        // a doubled operator is -12. Only two operands with no operator between them give -14
        // (`WHERE ID 5`, `WHERE Name Super`, `HAVING COUNT(*) 1`).
        //
        // The echo is the useful part and its shape is not obvious: IRIS prints `^` and then your
        // statement re-parsed and TRUNCATED at the point it stopped, with literals replaced by `?`
        // — so `WHERE Name Super` comes back as `... WHERE Name `. The missing operator belongs at
        // the END of that echo, which is a position, not a guess.
        -14 => Some(
            "SQLCODE -14 means two operands with no comparison operator between them — IRIS \
             reached a point where it needed =, <>, <, >, LIKE or similar and found the next term \
             instead. The message carries the position: after the `^` IRIS re-prints your \
             statement truncated where parsing stopped, with literals replaced by `?`, so the \
             operator belongs at the END of that echo. A missing `=` in a WHERE or HAVING clause \
             is the usual cause. Note this is NOT the code for a malformed BETWEEN or IN — those \
             are -1, and a doubled operator is -12.",
        ),
        -1 => Some(
            "SQLCODE -1 is a parse error. Two things to check first in IRIS SQL: a package maps \
             to a schema with underscores (class Ens.Config.Item -> table Ens_Config.Item), and \
             string concatenation is || — `+` is NUMERIC addition here and silently yields 0 on \
             text rather than erroring. Call iris_table_info to confirm the real schema, table \
             and column names.",
        ),
        _ => None,
    }
}

/// #624: the two IRIS messages that say a RESERVED WORD stopped the parse, with the word named.
///
/// The word is in the message, so the hint can name it — which is why this is a separate function
/// returning a `String` rather than one more arm of [`sqlcode_hint`]. Both shapes measured on IRIS
/// 2026.1 (iid-e2e), and both come from the same query written two ways:
///
/// * `SELECT MIN(ID) AS First FROM …` → SQLCODE -1 `IDENTIFIER expected, reserved word FIRST found`
/// * `SELECT MIN(ID) First FROM …` → SQLCODE -25 `Input (FIRST) encountered after end of query`
///
/// The -25 form is NOT only a reserved word: any stray token after a complete statement gives it
/// (`… ORDER BY ID LAST` measured the same way), so its hint names both readings and does not claim
/// which one this is. The -1 form is generic too, and keeps [`sqlcode_hint`]'s text for every -1
/// that does not carry the "reserved word X found" phrase.
pub fn reserved_word_hint(err: &str) -> Option<String> {
    match sqlcode(err)? {
        -1 => {
            let word = between(err, "reserved word ", " found")?;
            Some(format!(
                "SQLCODE -1 here means IRIS met the reserved word {word} where it expected a name — \
                 usually a column alias such as `MIN(TimeCreated) AS {word}`. Delimit it with double \
                 quotes, `AS \"{word}\"`, or rename it to a name that is not reserved. Reserved \
                 words are reserved as aliases too, not only as column names."
            ))
        }
        -25 => {
            let word = between(err, "Input (", ") encountered after end of query")?;
            Some(format!(
                "SQLCODE -25: IRIS considered the statement complete before `{word}` and found more \
                 input. If `{word}` is meant as a column alias written without AS (`MAX(x) {word}`), \
                 IRIS read it as a keyword: delimit it, `AS \"{word}\"`, or rename it. Otherwise \
                 look for a stray token or a missing comma just before `{word}` — the text after \
                 the `^` in the message is your statement up to that point."
            ))
        }
        _ => None,
    }
}

/// The text between the first `open` and the next `close` after it, when it is one plain word.
fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let from = s.find(open)? + open.len();
    let len = s[from..].find(close)?;
    let word = s[from..from + len].trim();
    (!word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '%'))
    .then_some(word)
}

/// #624: HTML entities OUTSIDE string literals mean the query was HTML-escaped on its way here
/// (the cohort's were generated by subagents: `Status &lt;&gt; 9`).
///
/// Checked BEFORE every other hint, because each of them misreads this query. IRIS reads `&` as
/// AND (measured: `WHERE Abstract = 1 & Final = 0` runs), so the entity is parsed as `& lt ;` and
/// the error IRIS reports is about something else — measured on 2026.1: `&lt;&gt;` and `&gt;` are
/// SQLCODE -14 "A comparison operator is required here", whose hint blames a missing `=`, and
/// `&amp;` is -29 "Field 'AMP' not found", whose hint sends the caller to look for a column.
///
/// Inside a quoted literal (`WHERE Name = '&lt;x&gt;'`) the entity is data and runs fine, so
/// literals and delimited identifiers are stripped before looking.
pub fn html_escape_hint(query: &str) -> Option<&'static str> {
    let bare = strip_quoted(query).to_ascii_lowercase();
    ["&lt;", "&gt;", "&amp;", "&quot;", "&apos;", "&#"]
        .iter()
        .any(|e| bare.contains(e))
        .then_some(
            "The query contains HTML entities (&lt; &gt; &amp;) outside string literals: it was \
             HTML-escaped somewhere on its way here, and the error above is a side effect, not \
             the real problem. IRIS reads `&` as AND, so `&lt;&gt;` fails as SQLCODE -14 and \
             `&amp;` as -29 \"Field 'AMP' not found\". Send the characters themselves: <>, <, >, \
             and AND (or &).",
        )
}

/// Targeted redirect for the specific nonexistent catalog tables the model repeatedly guessed
/// in the retest (67% of system-table guesses failed: SQL-Gateway, namespace, production
/// config/status/settings tables). Returns a hint naming the typed tool/approach to use
/// instead of guessing, or None when the SQL doesn't match a known guess. Checked BEFORE the
/// generic TABLE_NOT_FOUND_HINT so the model gets the specific tool, not "go look it up".
pub fn targeted_table_hint(sql: &str) -> Option<&'static str> {
    let u = sql.to_ascii_uppercase();
    // SQL-Gateway / external language gateway connections — there is no SQL catalog table.
    if u.contains("SQLCONNECTION")
        || u.contains("SQLGATEWAY")
        || u.contains("OBJECTGATEWAY")
        || u.contains("CONFIG.GATEWAYS")
        || u.contains("CONFIG.SQLCONNECTIONS")
    {
        return Some(
            "SQL Gateway connections are not queried by the class name — but they ARE in a table. \
It is %Library.sys_SQLConnection: iris_query(query=\"SELECT * FROM %Library.sys_SQLConnection\"). \
To resolve one by logical name from ObjectScript: ##class(%SQLConnection).ConnExists(\"<name>\"), \
or the class queries %SQLConnection:ByName / :ByConnection. To test one: \
Do $SYSTEM.SQLGateway.TestConnection(\"<name>\"), which writes diagnostics to the current device. \
check_config reports THIS server's connection to IRIS, not the namespace's gateway connections. \
If the failure was <CLASS/METHOD/PROPERTY DOES NOT EXIST>, the next call is \
docs_introspect(class_name=\"<Class>\"), never another guessed name.",
        );
    }
    // Namespace enumeration — not a SQL table in the interop toolset.
    if u.contains("%SYS.NAMESPACE")
        || u.contains("CONFIG.NAMESPACES")
        || u.contains("NAMESPACE_LIST")
        || u.contains("%SYS.NAMESPACES")
    {
        return Some(
            "The namespace list is not a SQL table. The connected namespace is reported by \
check_config; switch namespace with the tool's namespace= argument.",
        );
    }
    // Production items / settings / status — use the typed production tools.
    if u.contains("ENS_CONFIG.SETTING")
        || u.contains("ENS_CONFIG.ITEM")
        || u.contains("ITEMSETTINGS")
        || u.contains("ITEM_SETTINGS")
        || (u.contains("ENS_CONFIG.PRODUCTION") && u.contains("STATUS"))
    {
        return Some(
            "Don't query Ens_Config item/setting/status tables directly — use \
iris_production(action=status) for production state and iris_production_item(action=get_settings) \
for an item's settings.",
        );
    }
    // Search-table indexed properties.
    if u.contains("SEARCHTABLEPROP") {
        return Some(
            "Use iris_table_info on the SearchTable class to see its indexed properties \
instead of guessing Ens_Config.SearchTableProp.",
        );
    }
    None
}

/// Advisory redirect for `iris_execute` payloads that should have used a typed tool.
/// Pure, non-blocking: the handler runs the code anyway and only attaches the returned hint.
/// Targets the dominant Round-4 waste shapes — ~60% of iris_execute calls were introspection
/// or ad-hoc SQL the typed tools answer in one round-trip, plus the load-from-file anti-pattern.
/// Priority: filesystem-load (worst, host-coupling) > production/catalog config > class
/// dictionary introspection > hand-rolled Ens.* interop config/control (#330) > bare SELECT.
/// Returns None for legitimate side-effecting ObjectScript (object %New/%Save, globals,
/// message objects, etc.).
/// #206: `targeted_table_hint` reads the text of a SQL QUERY. Handing it a block of
/// ObjectScript makes a substring match ("SQLCONNECTION") claim the caller queried a table
/// they never queried. A `##class(...)` reference must never receive a table hint.
fn looks_like_sql(code: &str) -> bool {
    let u = code.to_ascii_uppercase();
    let t = u.trim_start();
    t.starts_with("SELECT ")
        || t.starts_with("INSERT ")
        || t.starts_with("UPDATE ")
        || t.starts_with("DELETE ")
        || u.contains(" FROM ")
        || u.contains("&SQL(")
        || u.contains("%SQL.STATEMENT")
}

/// The `%Dictionary` redirect (arm 3 of [`execute_redirect_hint`]).
pub const DICTIONARY_REDIRECT_HINT: &str =
    "Introspect classes with typed tools, not %Dictionary SQL: docs_introspect(class_name=...) \
for methods/properties, iris_symbols(pattern=...) to find classes, iris_table_info(table=...) for \
projected tables. One typed call, no guessing at catalog table/column names.";

/// The bare-SQL-read redirect (arm 5 of [`execute_redirect_hint`]).
pub const SQL_READ_REDIRECT_HINT: &str =
    "This reads rows via SQL — use iris_query(query=...) instead of hand-rolling \
%SQL.Statement inside iris_execute. iris_query returns typed rows directly and avoids the \
<SYNTAX>errdone+2^%qaqqt failures that malformed dynamic SQL throws through iris_execute.";

/// #625: the redirects that appear at most ONCE PER SESSION on a call that SUCCEEDED. On a failed
/// call they always appear, because that is when they can explain something.
///
/// Measured in a classroom cohort (about 3,730 calls): the SQL-read hint fired 7 times, all on
/// successful calls, and the `%Dictionary` one 50 times; no model acted differently on a repeat. The
/// owner chose these two, by name. The other redirects (load-from-file, production config, Ens.*
/// control) are unchanged.
pub fn is_once_per_session_on_success(hint: &str) -> bool {
    hint == DICTIONARY_REDIRECT_HINT || hint == SQL_READ_REDIRECT_HINT
}

pub fn execute_redirect_hint(code: &str) -> Option<&'static str> {
    let u = code.to_ascii_uppercase();

    // 1. Loading/compiling classes from a filesystem path. Only works when IRIS shares the MCP
    //    host's disk — an anti-pattern. iris_doc/iris_compile push source over Atelier instead.
    if u.contains("$SYSTEM.OBJ.LOAD")
        || u.contains("$SYSTEM.OBJ.IMPORT")
        || u.contains("STUDIOOPENDOCUMENT")
        || u.contains(".OBJ.LOADDIR")
        || u.contains(".OBJ.LOADSTREAM")
    {
        return Some(
            "Loading/compiling a class from a filesystem path makes IRIS read THIS host's disk — \
it only works when IRIS and the MCP share a filesystem (anti-pattern; breaks once they're on \
different hosts). Send the source over Atelier instead: iris_doc(action=put, compile=true) writes \
and compiles a class in-memory, or iris_compile compiles an existing document by name. \
Host-independent and the supported path.",
        );
    }

    // 2. Production / interop config read as ad-hoc SQL — reuse the typed-tool redirects.
    //    #206: ONLY when this really is SQL. targeted_table_hint reads the text of a SQL
    //    QUERY; handing it a block of ObjectScript let a substring match ("SQLCONNECTION")
    //    claim the caller queried a table they never queried — 49 of 81 firings landed on
    //    calls that had already SUCCEEDED, and on failures the generic steer took the one
    //    hint slot away from the abort's own explanation.
    if looks_like_sql(code) {
        if let Some(h) = targeted_table_hint(code) {
            return Some(h);
        }
    }

    // 3. Class/dictionary introspection via %Dictionary.* SQL — typed tools do this in one call.
    if u.contains("%DICTIONARY.") {
        return Some(DICTIONARY_REDIRECT_HINT);
    }

    // 4. Interoperability config/control hand-rolled through the Ens.* classes (#330). The
    //    typed tools cover this whole family and no arm here named one, so the call shape this
    //    redirect was most likely to meet — production control — fell through silently.
    //    WORDED AS ADVICE ON PURPOSE: the match is a substring of the uppercased code, so an arm
    //    also fires on a comment or a string literal that merely mentions the class. A false
    //    positive must read as a suggestion, never as a claim about what the caller did. Parsing
    //    ObjectScript to tell the two apart is not worth it for a non-blocking hint.
    //
    //    MATCHED ON IDENTIFIER BOUNDARIES, not a bare substring test. The first version used the
    //    plain substring form, and an adversarial pass ran it: `##class(Cocina.Ens.DirectoryWatcher)`
    //    fired the Director arm and `Ens.Config.ItemSettings` fired the item arm, because both
    //    names merely START with a pattern. `contains_word` (above) requires a non-identifier byte
    //    on each side, and `.` is not an identifier byte, so `ENS.DIRECTOR` still matches
    //    `##class(Ens.Director).StartProduction(..)` while `ENS.DIRECTORYWATCHER` no longer does.
    //    The in-file control for this was `Ens.StringRequest`, which rules out a DIFFERENT
    //    package and could never have caught either case — see the boundary tests in
    //    tests/execute_redirect_hint_interop.rs.
    if contains_word(&u, "ENS.CONFIG.CREDENTIALS") {
        return Some(
            "If you are managing credentials through Ens.Config.Credentials here, \
iris_credential_manage(action=create|update|delete, id=..., username=..., password=...) is the \
typed path, and iris_credential_list names the IDs and usernames that exist (never passwords). \
It keeps the secret out of the ObjectScript you send, and it is write-gated on Live instances.",
        );
    }
    if contains_word(&u, "ENS.CONFIG.ITEM") || contains_word(&u, "ENS.CONFIG.PRODUCTION") {
        return Some(
            "If you are building or editing production config through Ens.Config.Item / \
Ens.Config.Production here, iris_production_item does it in one typed call: action=add \
(item=..., class_name=..., optional settings=...), action=remove, action=enable, action=disable, \
action=get_settings, action=set_settings. Prefix a settings key with 'Adapter.' to target the \
adapter rather than the Host — and get_settings returns its keys in that same form, so a read \
feeds straight back into a write. add/set_settings apply the change live via \
Ens.Director.UpdateProduction when that production is running (set_settings takes apply=false to \
batch), so there is no separate update step to remember.",
        );
    }
    if contains_word(&u, "ENS.DIRECTOR") {
        return Some(
            "If you are driving a production through Ens.Director here, iris_production does the \
same job typed: action=start for StartProduction (production=\"Pkg.Production\"), action=stop \
for StopProduction, action=status for GetProductionStatus, action=update for UpdateProduction, \
action=recover for RecoverProduction, action=restart to recycle a single config item. \
EnableConfigItem is iris_production_item(action=enable or action=disable, \
item=\"<config item>\"). Each returns the production state as a typed result — a %Status handed \
back to iris_execute is invisible unless you write it out yourself. Ens.Director methods outside \
that set (CreateBusinessService, SetItemStatus, IsProductionRunning and friends) have no typed \
equivalent, so calling them here is the right move; only the six above are covered.",
        );
    }

    // 5. A bare SELECT, or %SQL.Statement used only to READ rows — that's iris_query's job.
    //    Excludes writes (INSERT/UPDATE/DELETE/MERGE/CALL) which iris_query blocks by design.
    let is_write = u.contains("INSERT ")
        || u.contains("UPDATE ")
        || u.contains("DELETE ")
        || u.contains("MERGE ")
        || u.contains(" CALL ");
    let reads_via_sql = u.trim_start().starts_with("SELECT ")
        || (u.contains("%SQL.STATEMENT") && u.contains("SELECT "));
    // #625: code that OPENS each row as an object (`%OpenId`, `%Open`) is not a SQL read iris_query
    // can replace — 5 of the 7 cohort firings were exactly that shape, and every one had succeeded.
    let opens_objects = u.contains("%OPENID(") || u.contains("%OPEN(");
    if reads_via_sql && !is_write && !opens_objects {
        return Some(SQL_READ_REDIRECT_HINT);
    }

    None
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whole-word match of an already-uppercased `word` in an already-uppercased haystack.
fn contains_word(haystack_upper: &str, word: &str) -> bool {
    let bytes = haystack_upper.as_bytes();
    let mut i = 0;
    while let Some(pos) = haystack_upper[i..].find(word) {
        let start = i + pos;
        let end = start + word.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        i = start + 1;
        if i >= haystack_upper.len() {
            break;
        }
    }
    false
}

/// Replace double-quoted delimited identifiers and single-quoted string literals with
/// spaces, so reserved-word scanning doesn't flag already-delimited names or string contents.
fn strip_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                for d in chars.by_ref() {
                    if d == '"' {
                        break;
                    }
                }
                out.push(' ');
            }
            '\'' => {
                for d in chars.by_ref() {
                    if d == '\'' {
                        break;
                    }
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// #329 item 4: the SQLCODE -14 tail.
    ///
    /// Every string here was captured from IRIS 2026.1 over Atelier `/action/query`, not written
    /// from the documentation — and capturing them is what stopped the hint claiming two things
    /// that are false. The neighbours are kept as fixtures precisely so the arm cannot quietly
    /// widen onto them.
    mod sqlcode_14 {
        use super::super::*;

        /// Two operands with no operator between them. All three measured.
        const MEASURED_14: &[&str] = &[
            "ERROR #5540: SQLCODE: -14 Message:  A comparison operator is required here^ SELECT * FROM %Dictionary . ClassDefinition WHERE ID ?",
            "ERROR #5540: SQLCODE: -14 Message:  A comparison operator is required here^ SELECT * FROM %Dictionary . ClassDefinition WHERE Name ",
            "ERROR #5540: SQLCODE: -14 Message:  A comparison operator is required here^ SELECT COUNT ( * ) FROM %Dictionary . ClassDefinition HAVING COUNT ( * ) ?",
        ];

        /// The NEAR MISSES — each one a shape a reader would expect to be -14, and none of them is.
        const MEASURED_NOT_14: &[(&str, &str)] = &[
            ("BETWEEN without AND", "ERROR #5540: SQLCODE: -1 Message:  AND expected, ? found ^ SELECT * FROM %Dictionary . ClassDefinition WHERE ID BETWEEN ? ?"),
            ("IN without parens",   "ERROR #5540: SQLCODE: -1 Message:  ( expected, ? found ^ SELECT * FROM %Dictionary . ClassDefinition WHERE ID IN ?"),
            ("doubled operator",    "ERROR #5540: SQLCODE: -12 Message:  A term expected, beginning with either of:  identifier, constant, aggregate"),
        ];

        #[test]
        fn every_measured_minus_fourteen_gets_the_hint() {
            for err in MEASURED_14 {
                let h = sqlcode_hint(err)
                    .unwrap_or_else(|| panic!("no hint for a real -14 envelope: {err}"));
                assert!(
                    h.contains("comparison operator"),
                    "the hint must name what is missing: {h}"
                );
            }
        }

        #[test]
        fn the_hint_explains_where_to_look_not_just_what_is_wrong() {
            // The position is the actionable half. IRIS re-prints the statement after `^`
            // TRUNCATED at the point it stopped, so the operator belongs at the end of that echo —
            // which a caller cannot guess from "a comparison operator is required".
            let h = sqlcode_hint(MEASURED_14[0]).expect("hint");
            assert!(h.contains('^'), "must point at the marker IRIS prints: {h}");
            assert!(
                h.contains("END of that echo") || h.contains("end of that echo"),
                "must say the operator belongs at the end of the truncated echo: {h}"
            );
        }

        #[test]
        fn the_arm_does_not_widen_onto_its_neighbours() {
            // THE CONTROL that the measurement bought. A hint that claimed BETWEEN and IN would
            // pass every test above while being wrong about both — they are -1.
            for (shape, err) in MEASURED_NOT_14 {
                let h = sqlcode_hint(err).unwrap_or("");
                assert!(
                    !h.contains("comparison operator"),
                    "{shape} is not -14, so it must not get the -14 hint: {h}"
                );
            }
        }

        #[test]
        fn minus_one_still_gets_its_own_hint_and_minus_twelve_gets_none() {
            // Positive control: the table still answers for a code it covers, so an empty result
            // above means "no arm" rather than "sqlcode_hint stopped working".
            let (_, minus_one) = MEASURED_NOT_14[0];
            assert!(
                sqlcode_hint(minus_one).is_some_and(|h| h.contains("parse error")),
                "-1 must still reach its own arm"
            );
            let (_, minus_twelve) = MEASURED_NOT_14[2];
            assert!(
                sqlcode_hint(minus_twelve).is_none(),
                "-12 has no arm yet; this pins that it is a deliberate gap, not a silent wrong hint"
            );
        }

        #[test]
        fn a_table_not_found_is_still_routed_away_from_here() {
            // -30 is handled by `is_table_not_found` before `sqlcode_hint` is consulted, and that
            // ordering is the thing #208 had to fix once. Assert the classifier still claims it.
            let minus_thirty =
                "ERROR #5540: SQLCODE: -30 Message:  Table 'NO_SUCH.THING' not found";
            assert!(
                is_table_not_found(minus_thirty),
                "-30 must still be claimed by the table arm"
            );
        }
    }

    use super::*;

    /// #208: `is_table_not_found`'s catch-all matched SQLCODE -29, whose IRIS wording is
    /// "Field 'X' not found in the applicable tables" — both "not found" and "table" are in
    /// it. The caller was told the table was wrong when the table had resolved and only the
    /// column was wrong. 8 of 14 students; 7 of 10 -29 errors carried the wrong hint.
    mod sqlcode_29 {
        use super::*;

        /// The five measured errors, verbatim in shape.
        const MEASURED: [&str; 5] = [
            "ERROR #5540: SQLCODE: -29 Message: Field 'OUTCOME' not found in the applicable tables^ SELECT TOP ? Name , Outcome ,",
            "ERROR #5540: SQLCODE: -29 Message: Field 'SOURCECONFIGNAME' not found in the applicable tables",
            "ERROR #5540: SQLCODE: -29 Message: Field 'CLASSNAME' not found in the applicable tables",
            "ERROR #5540: SQLCODE: -29 Message: Field 'RULEDEFINITIONCLASS' not found in the applicable tables",
            "ERROR #5540: SQLCODE: -29 Message: Field 'PORT' not found in the applicable tables",
        ];

        #[test]
        fn a_field_error_is_no_longer_claimed_as_a_table_error() {
            for err in MEASURED {
                assert!(
                    !is_table_not_found(err),
                    "-29 must not be absorbed by the table branch: {err}"
                );
            }
        }

        /// It must now reach `sqlcode_hint`, which had no -29 arm despite its own comment
        /// claiming the code was covered.
        #[test]
        fn it_reaches_a_hint_that_says_the_table_was_fine() {
            for err in MEASURED {
                let h = sqlcode_hint(err).unwrap_or_else(|| panic!("no hint for: {err}"));
                assert!(h.contains("COLUMN error, not a table error"), "{h}");
                assert!(
                    h.contains("SqlFieldName"),
                    "must say why the name is not derivable: {h}"
                );
                // The two claims that were FALSE for a -29 must not come back.
                assert!(!h.contains("Table/view not found"), "{h}");
                assert!(
                    !h.contains("dots"),
                    "dots-to-underscores is irrelevant here: {h}"
                );
            }
        }

        /// The regression that matters: a real -30 must still take the table branch.
        #[test]
        fn a_real_table_error_is_unaffected() {
            for err in [
                "ERROR #5540: SQLCODE: -30 Message: Table 'SQLUSER.NOPE' not found",
                "Table or view not found",
                "[SQLCODE: -30] Table or view not found",
            ] {
                assert!(is_table_not_found(err), "{err} must still be a table error");
            }
        }

        /// The hint pointed at a parameter that does not exist: iris_table_info takes
        /// `table`, never `schema` (TableInfoParams is table/namespace/include_row_count).
        #[test]
        fn the_table_hint_names_a_parameter_that_exists() {
            assert!(
                !TABLE_NOT_FOUND_HINT.contains("schema=..."),
                "{TABLE_NOT_FOUND_HINT}"
            );
            assert!(
                TABLE_NOT_FOUND_HINT.contains("iris_table_info(table="),
                "{TABLE_NOT_FOUND_HINT}"
            );
        }
    }

    /// #206: the gateway redirect is written for SQL QUERY text. Delegating to it from
    /// `iris_execute` let a bare substring match claim the caller had queried a table —
    /// 49 of 81 firings landed on calls that had already SUCCEEDED.
    #[test]
    fn objectscript_mentioning_a_gateway_class_gets_no_table_hint() {
        // The measured case: a call that succeeded, and still got the hint.
        let succeeded =
            r#"Write ##class(%Dictionary.CompiledClass).%ExistsId("Config.SQLConnections"),"|","#;
        let h = execute_redirect_hint(succeeded);
        assert!(
            !h.unwrap_or("").contains("sys_SQLConnection"),
            "a ##class() reference must never receive a TABLE hint: {h:?}"
        );

        // The #185 evidence call: the slot must be left free for the abort explanation.
        assert_eq!(
            execute_redirect_hint(
                "Set rs = ##class(%Library.SQLGatewayConnection).ListConnections()"
            ),
            None,
            "ObjectScript with no SQL in it must produce no redirect at all"
        );
        assert_eq!(
            execute_redirect_hint("Do $SYSTEM.SQLGateway.TestConnection(\"MyConn\")"),
            None
        );
    }

    /// The other half: real SQL must STILL be redirected. Gating on "looks like SQL" is
    /// only correct if it does not cost the case the hint was written for.
    #[test]
    fn real_sql_against_a_gateway_table_still_redirects() {
        for sql in [
            "SELECT * FROM Config.SQLConnections",
            "select Name from Config.Gateways",
            "  SELECT id FROM %Library.sys_SQLConnection",
        ] {
            let h = execute_redirect_hint(sql);
            assert!(
                h.unwrap_or("").contains("%Library.sys_SQLConnection"),
                "real SQL lost its redirect: {sql}"
            );
        }
        // iris_query calls targeted_table_hint directly — that path is unchanged.
        assert!(targeted_table_hint("SELECT * FROM Config.SQLConnections").is_some());
    }

    /// #206(b): the old text said there was no table. There is one — saying otherwise is
    /// the half-truth that sent the model looking for a non-SQL path that does not exist.
    #[test]
    fn the_gateway_hint_names_the_table_that_exists() {
        let h = targeted_table_hint("SELECT * FROM Config.SQLConnections").unwrap();
        assert!(h.contains("%Library.sys_SQLConnection"), "{h}");
        assert!(
            !h.contains("NOT a queryable SQL table"),
            "the claim this issue corrects is back: {h}"
        );
        // A hint is read as contract: it must not name a plugin agent this server
        // cannot assume is installed.
        assert!(!h.contains("introspect-dont-guess"), "{h}");
    }

    #[test]
    fn looks_like_sql_separates_query_text_from_objectscript() {
        assert!(looks_like_sql("SELECT 1"));
        assert!(looks_like_sql("  select x from t"));
        assert!(looks_like_sql("&sql(select 1 into :x)"));
        assert!(looks_like_sql("Set st=##class(%SQL.Statement).%New()"));
        assert!(!looks_like_sql("Write ##class(Foo).Bar()"));
        assert!(!looks_like_sql("Set x = 1"));
    }

    #[test]
    fn objectscript_detected() {
        assert!(looks_like_objectscript("set x = 1").is_some());
        assert!(looks_like_objectscript("  write $ZVERSION").is_some());
        assert!(looks_like_objectscript("do ##class(Foo).Bar()").is_some());
        assert!(looks_like_objectscript("SELECT id, ##class(X).Y() FROM t").is_some());
        assert!(looks_like_objectscript("^Ens.Config").is_some());
        assert!(looks_like_objectscript("&sql(select 1 into :x)").is_some());
    }

    #[test]
    fn real_sql_not_flagged_as_objectscript() {
        assert!(looks_like_objectscript("SELECT * FROM Ens_Util.Log").is_none());
        assert!(looks_like_objectscript("  select TimeLogged from Ens_Util.Log").is_none());
        assert!(looks_like_objectscript("WITH t AS (SELECT 1 x) SELECT * FROM t").is_none());
    }

    #[test]
    fn reserved_words_flagged_unless_quoted() {
        let w = reserved_word_warnings("SELECT Connection, Default FROM Config.SQLGateways");
        assert!(w.iter().any(|m| m.contains("CONNECTION")));
        assert!(w.iter().any(|m| m.contains("DEFAULT")));
        // delimited identifiers must NOT be flagged
        let w2 = reserved_word_warnings("SELECT \"Connection\", \"Default\" FROM t");
        assert!(
            w2.is_empty(),
            "delimited identifiers should not warn: {w2:?}"
        );
        // substrings of larger identifiers must NOT be flagged
        let w3 = reserved_word_warnings("SELECT UserName, DataValue FROM t");
        assert!(w3.is_empty(), "substring matches should not warn: {w3:?}");
    }

    #[test]
    fn table_not_found_classified() {
        assert!(is_table_not_found("Table 'SQLUSER.FOO' not found"));
        assert!(is_table_not_found("[SQLCODE: -30] Table or view not found"));
        assert!(!is_table_not_found("Syntax error near 'FROM'"));
    }

    #[test]
    fn targeted_hints_redirect_known_guesses() {
        // #206: assert the table the hint must NAME. The previous form asserted the
        // string "SQL-Gateway", which the wrong text ("NOT a queryable SQL table") also
        // satisfied — the assertion could not tell the two apart.
        assert!(targeted_table_hint("SELECT * FROM Config.Gateways")
            .unwrap()
            .contains("%Library.sys_SQLConnection"));
        assert!(targeted_table_hint("SELECT * FROM %Library.SQLConnection")
            .unwrap()
            .contains("%Library.sys_SQLConnection"));
        assert!(targeted_table_hint("SELECT NAME FROM %SYS.Namespace")
            .unwrap()
            .contains("namespace"));
        assert!(targeted_table_hint("SELECT STATUS FROM Ens_Config.Item")
            .unwrap()
            .contains("iris_production"));
        // real domain tables must NOT be hinted
        assert!(targeted_table_hint("SELECT * FROM Hospital.Patient").is_none());
        assert!(targeted_table_hint("SELECT * FROM Ens.MessageHeader").is_none());
    }

    #[test]
    fn execute_redirect_flags_load_from_file() {
        let h = execute_redirect_hint(
            "set sc = $System.OBJ.Load(\"C:\\src\\Cocina\\Production.cls\",\"cuk\")",
        )
        .unwrap();
        assert!(h.contains("Atelier"), "{h}");
        assert!(h.contains("iris_doc"), "{h}");
        assert!(
            execute_redirect_hint("Do ##class(%Studio.Project).StudioOpenDocument(f)").is_some()
        );
    }

    #[test]
    fn execute_redirect_flags_adhoc_sql_and_introspection() {
        // bare SELECT pasted into iris_execute
        assert!(execute_redirect_hint("SELECT Name FROM Hospital.Patient")
            .unwrap()
            .contains("iris_query"));
        // %SQL.Statement read
        assert!(execute_redirect_hint(
            "set rs=##class(%SQL.Statement).%ExecDirect(,\"SELECT Nsp FROM %SYS.Namespace_List()\")"
        )
        .is_some());
        // %Dictionary introspection -> typed tools
        assert!(execute_redirect_hint(
            "set rs=##class(%SQL.Statement).%ExecDirect(,\"SELECT Name FROM %Dictionary.ClassDefinition WHERE Name LIKE 'Cocina.%'\")"
        )
        .unwrap()
        .contains("docs_introspect"));
        // Ens_Config catalog -> production tools (via targeted_table_hint)
        assert!(execute_redirect_hint("SELECT Name FROM Ens_Config.Item")
            .unwrap()
            .contains("iris_production"));
    }

    /// #330 CHANGED THIS TEST'S PREMISE. It used to assert that
    /// `##class(Ens.Director).StartProduction(...)` produced no redirect, and filed that under
    /// "legit ObjectScript" — but iris_production is exactly the typed tool for it, and the
    /// silence was the gap #330 closes, not a property worth guarding. That snippet now gets
    /// the production redirect; the assertion for it lives in
    /// tests/execute_redirect_hint_interop.rs. What remains here is ObjectScript no typed tool
    /// replaces: an object save, a global, a writing %SQL.Statement.
    #[test]
    fn execute_redirect_silent_on_legit_objectscript() {
        assert!(
            execute_redirect_hint("set o=##class(Cocina.MSG.MenuRequest).%New() do o.%Save()")
                .is_none()
        );
        // An interop MESSAGE class is not interop CONFIG: the new arms must not degrade into
        // "any class whose name starts with Ens.".
        assert!(execute_redirect_hint(
            "set msg=##class(Ens.StringRequest).%New() set msg.StringValue=\"x\" do msg.%Save()"
        )
        .is_none());
        assert!(execute_redirect_hint("set ^Cocina.Menu(1)=\"soup\"").is_none());
        assert!(execute_redirect_hint("write $ZVERSION,!").is_none());
        assert!(execute_redirect_hint(
            "set rs=##class(%SQL.Statement).%ExecDirect(,\"INSERT INTO public.menus VALUES (?)\",1)"
        )
        .is_none());
    }
}

/// #126 — the SQLCODEs the hint table did not reach. Messages are verbatim from the corpus.
#[cfg(test)]
mod sqlcode_hint_tests {
    use super::{is_table_not_found, sqlcode, sqlcode_hint};

    const F359: &str = "ERROR #5540: SQLCODE: -359 Message:  User defined SQL function 'SQLUSER.STRING_AGG' does not exist";
    const F30: &str =
        "ERROR #5540: SQLCODE: -30 Message: Table 'SQLUSER.LABCSV_DATA_LABRESULT' not found";
    const F29: &str = "ERROR #5540: SQLCODE: -29 Message: Field 'VALUE' not found in the applicable tables^ SELECT Name , Value FROM";

    #[test]
    fn the_code_is_read_in_every_spelling() {
        assert_eq!(sqlcode(F359), Some(-359));
        assert_eq!(sqlcode("SQLCODE=-30 something"), Some(-30));
        assert_eq!(sqlcode("sqlcode -1 near ')'"), Some(-1));
        assert_eq!(sqlcode("no code here"), None);
    }

    /// The largest unhinted group: 16 occurrences, no hint at all.
    #[test]
    fn a_missing_sql_function_now_names_the_iris_equivalent() {
        let h = sqlcode_hint(F359).expect("-359 must be hinted");
        assert!(h.contains("LIST("), "must name the IRIS spelling: {h}");
        assert!(h.contains("SqlProc"), "must point at the catalog: {h}");
    }

    #[test]
    fn a_syntax_error_names_only_verified_iris_behaviour() {
        let h = sqlcode_hint("ERROR #5540: SQLCODE: -1 Message: Syntax error").expect("-1 hinted");
        // Only claims verified against IRIS 2026.1 belong here. An earlier draft said "there is
        // no LIMIT/OFFSET"; the instance accepts both, so that sentence was removed rather than
        // shipped. `||` concatenates and `+` coerces text to 0 — both executed before writing.
        assert!(
            h.contains("||"),
            "must name the concatenation operator: {h}"
        );
        assert!(
            !h.contains("LIMIT"),
            "unverified LIMIT claim came back: {h}"
        );
    }

    /// #208 CORRECTED THIS TEST'S PREMISE. It used to assert that both F30 and F29 matched
    /// `is_table_not_found`, describing that as "the two codes that already had coverage" —
    /// the same false belief as the design comment on `sqlcode_hint`. -29 being absorbed by
    /// the table branch was not coverage; it was the defect, and it made the server answer a
    /// COLUMN error with "Table/view not found" plus a dots-to-underscores lesson, neither of
    /// which is true for a -29. 7 of 10 measured -29 errors carried that wrong hint.
    ///
    /// So: -30 still belongs to the table branch, -29 must NOT, and -29 now has its own arm.
    #[test]
    fn a_table_code_takes_the_table_branch_and_a_field_code_does_not() {
        assert!(
            is_table_not_found(F30),
            "a real table error must still match: {F30}"
        );
        assert!(
            !is_table_not_found(F29),
            "a FIELD error must not be claimed as a table error (#208): {F29}"
        );
        // And the field error is not merely un-matched — it reaches a hint of its own.
        let h = sqlcode_hint(F29).expect("-29 must now have its own arm");
        assert!(h.contains("COLUMN error, not a table error"), "{h}");
    }

    #[test]
    fn an_unmapped_code_still_gets_no_invented_advice() {
        assert!(sqlcode_hint("ERROR #5540: SQLCODE: -12 Message: whatever").is_none());
    }
}

#[cfg(test)]
mod once_per_session_redirect_tests {
    use super::*;

    /// #625: code that opens each row as an object is not a read iris_query can replace, so the
    /// SQL-read redirect stays quiet. The plain read beside it is the control that the arm fires.
    #[test]
    fn the_sql_read_hint_skips_code_that_opens_rows_as_objects() {
        let plain = "set rs=##class(%SQL.Statement).%ExecDirect(,\"SELECT ID FROM Demo.P\") \
                     while rs.%Next() { write rs.ID,! }";
        assert_eq!(execute_redirect_hint(plain), Some(SQL_READ_REDIRECT_HINT));
        for opener in ["%OpenId(rs.ID)", "%Open(oid)"] {
            let objects = format!(
                "set rs=##class(%SQL.Statement).%ExecDirect(,\"SELECT ID FROM Demo.P\") \
                 while rs.%Next() {{ set o=##class(Demo.P).{opener} write o.Name,! }}"
            );
            assert_eq!(execute_redirect_hint(&objects), None, "{objects}");
        }
    }

    /// Exactly the two hints the owner named are gated; the predicate is an equality, so a reworded
    /// constant cannot drift out of it.
    #[test]
    fn exactly_the_two_named_hints_are_gated() {
        assert!(is_once_per_session_on_success(DICTIONARY_REDIRECT_HINT));
        assert!(is_once_per_session_on_success(SQL_READ_REDIRECT_HINT));
        assert!(!is_once_per_session_on_success("anything else"));
    }
}

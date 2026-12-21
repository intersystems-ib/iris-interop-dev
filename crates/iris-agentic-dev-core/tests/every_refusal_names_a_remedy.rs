//! #329 item 5: every error code this server can emit has a remedy on record.
//!
//! The other four items in #329 fix individual refusals. This one is the property they share, and
//! the reason #310 exists: a refusal that says only what is absent leaves the caller — a model —
//! with a fact about the world and no next step. It then acts on that fact.
//!
//! ## Why this asserts over CODES, not over call sites
//!
//! Measured on master at the time of writing (the numbers are printed by the tests below, never
//! restated in prose — see CLAUDE.md on counts rotting):
//!
//! * `err_json` is called from ~290 places, but **only ~45% pass a literal code.** The rest pass a
//!   classifier call, so a table keyed on literals would cover under half the sites while looking
//!   complete. That is the exact failure shape this repo keeps hitting.
//! * every classifier returns `&'static str`, so the set of codes that can reach a caller IS
//!   enumerable even though the call sites are not usefully so.
//!
//! The producers, and why each is read the way it is:
//!
//! | producer | how a code gets out |
//! |---|---|
//! | `err_json("LITERAL", …)` | the literal itself |
//! | `classify_iris_error_or(msg, FALLBACK)` | the caller's `&'static str` fallback |
//! | `classify_iris_error(msg)` | delegates to the above with `"INTEROP_ERROR"` |
//! | `envelope::http_status_code(u16)` | its own table |
//! | `envelope::auth_error_code(msg)` | its own table |
//! | `envelope::transport_error_code(msg)` | its own table |
//! | `admin::admin_error_code(msg)` | its own table |
//!
//! ## What this test does NOT claim
//!
//! It asserts a remedy is **on record for every code**, reviewed once by a human. It does not judge
//! whether a sentence is *good*, and it does not assert the server puts that sentence in the
//! envelope at runtime — the table here is a review gate, so a NEW code cannot be added without
//! someone writing down what the caller should do. Wiring these into the emitted `hint` is the
//! follow-up, and is deliberately not smuggled in under this test's name.

use std::path::{Path, PathBuf};

// #378 review: this file's brace matcher counted `{` and `}` over the RAW text, so a brace inside a
// string or char literal moved the closing brace. The repaired, mask-based matcher now lives in one
// place, shared with `no_literal_leaks_its_source_indentation.rs` — the gate it was copied into,
// where the defect was found and fixed while this copy was left behind. It is declared once, in
// `tests/suite.rs`, because both files are modules of that one binary.
use crate::rust_source_scan;

use rust_source_scan::{find_chars, fn_body, mask_of, match_paren, strip_test_mods};

// The stripper recognises the exact spelling `#[cfg(test)]` and no other. That this tree contains
// no other is asserted by `every_cfg_test_attribute_in_the_tree_is_a_shape_the_stripper_recognises`
// in `no_literal_leaks_its_source_indentation.rs`, over `crates/*/src` — a strict superset of the
// `src/tools` population scanned here, so it covers this gate too.

/// Remedy on record for every code the server can emit.
///
/// A remedy names an ACTION available to the caller, not a restatement of the failure. "The
/// namespace does not exist" is the failure; "list namespaces with `check_config`, then retry with
/// one of those" is the remedy.
///
/// Adding a code without adding a row here fails `every_emitted_code_has_a_remedy`. That is the
/// whole point: the gate is at authoring time, when the author still knows what the caller should do.
const REMEDIES: &[(&str, &str)] = &[
    ("ACTION_NOT_IN_TOOLSET", "the tool is served but this toolset withholds that action on purpose, so nothing ran and nothing was written; use one of the actions the tool's schema lists here (for iris_global under interop,routines: get, list or walk), or change the data through the code that owns it — a different toolset is the operator's decision, not a retry"),
    ("ADMIN_WRITE_DISABLED", "admin write tools are off unless asked for; set IRIS_ADMIN_TOOLS=1 in the server's environment and restart it, or make the change in the Management Portal instead"),
    ("ATELIER_NOT_FOUND", "the Atelier REST API is not served at that path, so NOTHING was read and this is not a report that the document is absent; check the /api/atelier web application is enabled on the instance and that IRIS_WEB_PORT points at the right one"),
    ("BASELINE_UNAVAILABLE", "the committed side of the comparison could not be read, so no verdict exists; check the production class is readable with iris_doc(mode=get) and retry — an unread baseline is not an empty production"),
    ("BODY_CLASS_NOT_FOUND", "the message's body class is not compiled in this namespace, so the body cannot be projected; compile it with iris_compile, or read the header alone"),
    ("BODY_READ_ERROR", "the response began but could not be read to the end; retry, and if it repeats capture the partial body — this is a transport fault, not a rejection"),
    ("CHECKIN_BLOCKED", "check-in is disabled unless asked for; set IRIS_SCM_ALLOW_CHECKIN=1 to enable it, or check the document in through your own source-control client"),
    ("CLASS_COMPILE_FAILED", "the edited production class did not compile, so its previous text was written back and compiled and NOTHING was changed — configuration and class are as they were; the message carries the compiler's error, which names what the edit could not satisfy: fix that (often a component class that does not compile, or a generator in the production class) and repeat the call"),
    ("CLASS_COMPILE_FAILED_NOT_RESTORED", "the edited production class did not compile AND writing its previous text back failed, so the class now holds text that does not compile and the production cannot be opened; put `previous_text` back with iris_doc(mode=put, compile=true), confirm it compiles, then repeat the original call"),
    ("CLASS_NOT_COMPILED", "the class exists but has no compiled members to read; compile it with iris_compile and retry — nothing was read, so do not conclude it has no methods"),
    ("CLASS_NOT_FOUND", "the class is not compiled in that namespace, so nothing ran; find it with iris_symbols, or compile it there with iris_doc(mode=put, compile=true)"),
    ("COMPARE_BOTH_SIDES_EMPTY", "both namespaces listed NO application classes, so nothing was compared and this is NOT a report that they are in sync; if you passed a `package` filter check its spelling and that it is a PREFIX rather than a pattern, and otherwise confirm with iris_symbols that either namespace holds application classes at all"),
    ("COMPARE_DOC_UNREADABLE", "the document could not be read from one of the two namespaces, so the copies were NOT compared — this is neither 'they differ' nor 'they match'; the payload names which side and what IRIS said, so read that document there with iris_doc(mode=get) to see the failure directly, then re-run"),
    ("COMPARE_SIDE_UNREADABLE", "one of the two namespaces could not be listed, so nothing was compared and the pair is NOT reported as matching; the payload names which side — check that namespace exists with check_config and that this user can read it, then re-run"),
    ("COMPILE_ERROR", "the source was written but IRIS refused to compile it; the message and compile_console carry the ObjectScript errors — fix those rather than retrying the same source"),
    ("DOC_CONFLICT", "in source-control mode server or none (the namespace is the truth) a put is checked against the version this session read, and IRIS holds another one; iris_doc(mode=get) it, apply the change to that version, then put it again"),
    ("COMPILE_TIME_CODE_BLOCKED", "the write carries a body that runs at compile time; read the generator, then either drop CodeMode=objectgenerator or unset IRIS_BLOCK_CODEGEN for code you have audited"),
    ("CONFIG_ITEM_INVALID", "a config item names a business type IRIS cannot run; the payload names the item — fix its class or remove it from the production, then recompile"),
    ("CONTAINER_NOT_FOUND", "no running container matched that name; the payload lists the ones that are up — pass one of those, or start the container first"),
    ("CONTAINER_UNREACHABLE", "the container exists but its web server did not answer; wait for startup to finish and check the web port is published, then retry"),
    ("CREDENTIAL_EXISTS", "a credential of that name is already defined; pick another name, or update the existing one instead of creating it"),
    ("CREDENTIAL_NOT_FOUND", "list the defined credentials with iris_credential_list and use one of those names, or create it first"),
    ("CURRENT_UNAVAILABLE", "the running item set could not be read, so no comparison is possible; check the production is running and Ens_Config.Item is readable, then retry — an unread current set is not a production with no items"),
    ("DELETE_FAILED", "the delete was attempted and refused; the message carries the server's reason — check for a lock or a dependent item before retrying"),
    ("DOCKER_REQUIRED", "this path needs a reachable Docker daemon and IRIS_CONTAINER set; start the daemon, or use the HTTP path by setting IRIS_HOST and IRIS_WEB_PORT"),
    ("ELICITATION_EXPIRED", "pending dialogs are held for five minutes only; re-run the original write to get a fresh one and confirm it promptly"),
    ("ELICITATION_WRONG_TOOL", "the elicitation id was issued by another tool's dialog, so nothing ran and the grant is still pending; answer it with the tool the message names"),
    ("ELICITATION_NOT_FOUND", "no pending dialog has that id; re-run the write to get a new one, and note a server restart discards the in-memory store"),
    ("EMPTY_QUERY", "the statement was empty once comments were stripped; send the SQL itself rather than a comment block"),
    ("ERROR_LOG_UNAVAILABLE", "the error log could not be read, so nothing is known about what this namespace logged — do NOT read it as `no errors`; the message carries the reason, and ^ERRORS can be read directly with iris_global(action=walk, name='ERRORS') or iris_execute once the connecting user holds READ on the database that holds it"),
    ("EXECUTE_FAILED", "the method could not be run at all; the message carries IRIS's reason — check the class is compiled and the arguments match the signature before retrying"),
    ("EXECUTION_FAILED", "the code reached IRIS and IRIS refused it; the message carries the ObjectScript error — fix the code, do not retry unchanged"),
    ("FILE_NOT_FOUND", "the path names no file on the machine this server runs on, so nothing was compiled; check the path from the directory the message names, or pass the document's name (Pkg.Class.cls) to compile what is already in IRIS"),
    ("GATEWAY_BAD_OUTPUT", "the connection test returned something that is not a verdict, so whether the gateway works is unknown and no query was sent; re-run the test and treat this as unknown, not as a failed connection"),
    ("GATEWAY_LIST_UNAVAILABLE", "the instance's gateway connections could not be read, so this is NOT an empty list; fix the read failure named in the message, or look at the connections in the Management Portal before concluding none exist"),
    ("GATEWAY_QUERY_FAILED", "the external database rejected the statement and its own error is passed through unchanged; correct the SQL for that database's dialect and retry"),
    ("GLOBAL_CHANGED", "the subtree changed between the preview and the kill, so the token no longer describes what is there and NOTHING was deleted; the message names the first differing node — run global_preview again, read the new list, and only then kill"),
    ("GLOBAL_CONFIRM_CONSUMED", "that deletion token was already redeemed, so this call did nothing at all — it is neither a second deletion nor a failed one; a token is single use because a kill is not idempotent, so if the subtree is back something re-created it and you should read it with iris_global(action=get) before previewing again"),
    ("GLOBAL_CONFIRM_EXPIRED", "deletion tokens live five minutes, because the point of a preview is that what you authorise is what is there now; nothing was deleted — run global_preview again and use the new token promptly"),
    ("GLOBAL_CONFIRM_NOT_FOUND", "no deletion token with that id is held by this server — either it was never issued here or it expired long enough ago to have been swept, and the store is in memory so a restart empties it; nothing was deleted, so run global_preview to get a token"),
    ("GLOBAL_CONFIRM_REQUIRED", "deleting a global needs a token from global_preview and none was supplied, so nothing was deleted; call global_preview with the same global_name and subscripts, read the list of nodes it returns, and pass its confirm_token back to global_kill"),
    ("GLOBAL_CONFIRM_TARGET_MISMATCH", "the token authorises deleting a different namespace, global or subscript depth than this call asked for, and nothing was deleted; a token covers the exact subtree its preview enumerated, so preview the one you actually mean and use that token"),
    ("GLOBAL_FAMILY_UNDETERMINED", "the global name differs from a reserved IRIS family only in letter case, and IRIS global names are case-sensitive, so WHICH global you meant is unknown and nothing was written; read it first with iris_global(action=get) to confirm it is your own, then write it back with the casing that read returned"),
    ("GLOBAL_PREVIEW_NODE_CAP", "the subtree has more nodes than the preview was allowed to list, so it was not fully enumerated and NO deletion token was issued — a token cannot cover a subtree nobody counted; raise max_nodes (1000 is the ceiling) or pass more subscripts to preview a narrower subtree"),
    ("GLOBAL_PREVIEW_TIME_LIMIT", "the preview walk ran out of its time budget, so how much of the subtree remains is unknown and no deletion token was issued; raising max_nodes will NOT help because the clock stopped it rather than the cap — narrow the subtree with more subscripts instead"),
    ("GLOBAL_REVERIFY_INCOMPLETE", "the check that the subtree still matches its preview could not finish, so whether it changed is UNKNOWN — this is not a report that it changed, and nothing was deleted; preview again with a larger max_nodes, or narrow the subtree so the re-check can complete"),
    ("HL7_EMPTY_SCHEMA_READ", "the read returned no fields, which is not the same as a segment having none; check the version and segment names and re-read before concluding the segment is empty"),
    ("HL7_NOT_AVAILABLE", "the HL7 schema classes are not present in that namespace; work in a namespace where EnsLib HL7 is installed, or install schema support there first"),
    ("HL7_SCHEMA_ERROR", "IRIS refused the schema request and its message is carried through; check the version identifier exists on this instance, then retry"),
    ("INDETERMINATE", "the probe ran but its answer does not decide the question either way; treat it as unknown rather than as a no, and re-read the specific object the message names"),
    ("INSUFFICIENT_HISTORY", "a skill is mined from recent tool calls and there are too few so far; keep working and retry later, or author the skill by hand"),
    ("INTERNAL_ERROR", "a bug in this server, not in the request; the message names the failing step — please report it with that text"),
    ("INT_GENERATED_FROM_MAC", "the content's header says [Type=INT] and a .mac of that name exists, so the .int is that routine's GENERATED output and the next compile of the .mac would overwrite this write — nothing was stored; edit the .mac the payload names with iris_doc(mode=put, name='<routine>.mac', compile=true), which rebuilds the .int from it"),
    ("INT_LABEL_NOT_FOUND", "the frame's label is not a label of the int_source text supplied, so no line was counted and NOTHING here says the routine is missing; the payload lists the labels the text does contain — if they are not the ones you expected you fetched the wrong document, so re-read it with iris_doc(mode=get, name='<routine>.int') and pass that, and note the .INT is what a frame counts against, never the .MAC or the class source"),
    ("INT_OFFSET_INVALID", "the frame carried a negative offset, which no IRIS frame emits, so nothing was counted and no text was searched; re-read the error_string you passed — a frame is <SIGNAL>LABEL+N^ROUTINE where N counts lines PAST the label, and a frame with no +N at all means offset 0, the label line itself"),
    ("INT_OFFSET_PAST_LABEL_BLOCK", "the offset runs past the last line of that label's block, so no line is returned rather than a neighbouring one being guessed; the payload gives the label's line, the size of its block and the highest offset that would have resolved — the usual cause is that the routine was recompiled after the error was raised, so fetch the .INT again with iris_doc(mode=get) and retry, and never count the offset from a different label"),
    ("INT_SIBLING_UNKNOWN", "whether a .mac of that name exists could not be established, so whether this .int would survive the next compile is unknown and nothing was written — a probe that did not answer is not a namespace without that .mac; check the connection with check_config and retry, or write the MAC source instead with iris_doc(mode=put, name='<routine>.mac', compile=true)"),
    ("INT_SOURCE_REQUIRED", "the frame names a ROUTINE and this server does not fetch the .INT itself, so no line was counted — this is NOT a report that the routine is missing and NOT the old 'is not a compiled class' answer; read the listing with iris_doc(mode=get, name='<routine>.int') and call map_int again with int_source set to that text, or count LABEL+offset in it by hand, where offset 0 is the label line"),
    ("INT_SOURCE_UNREADABLE", "the routine is there but its .int could not be read; the payload carries the server's reason — retry, or read the listing with iris_doc(mode=get) and pass it as int_source"),
    ("INT_SOURCE_UNUSABLE", "the int_source text holds no label at the start of any line, so it is not an .INT listing and nothing was searched — an empty read, a class source, and a .MAC whose every line is indented all land here; fetch the routine's own listing with iris_doc(mode=get, name='<routine>.int') and pass that text"),
    ("INTEROP_ERROR", "the interop call reached IRIS and failed; the message carries the Ens error — check the production is running and the item name is exact"),
    ("INTEROP_NOT_AVAILABLE", "Interoperability is not enabled in that namespace; pick an interop namespace (check_config lists them) or enable interop there before retrying"),
    ("INVALID_ACTION", "the action argument is not one this tool accepts; the message lists the accepted values — resend with one of those"),
    ("INVALID_GLOBAL_NAME", "that is not a global name, so nothing was spliced into ObjectScript and nothing was read or written; a name is an optional %, a letter, then letters, digits and single periods — put subscripts in `subscripts` and the namespace in `namespace`, and note an extended reference (^|\"NS\"|G) is refused here on purpose because it would redirect the call to a namespace the caller did not ask for"),
    ("INVALID_MESSAGE_ID", "message_id must be the numeric Ens.MessageHeader ID; get it from iris_interop_query what=messages and pass that number"),
    ("INVALID_OUTPUT", "the generated text is not a compilable class and nothing was written; the raw output is in the payload — regenerate it, or fix it and write it with iris_doc"),
    ("INVALID_PARAM", "one argument is malformed; the message names which — correct it and retry"),
    ("INVALID_PARAMS", "a required argument is missing or empty; the message names which one — supply it and retry"),
    ("INVALID_SHAPE", "shape selects which VIEW of the document to return and the value was refused rather than guessed, so nothing was read; re-issue the get with shape='full' for the whole document or shape='skeleton' for signatures without method bodies"),
    ("INVALID_WHAT", "`what` selects which interop view to read; the message lists the valid values — pass one of them"),
    ("INVALID_XML", "the document is not well-formed XML; the message carries the parser's position — fix it there"),
    ("IRIS_AUTH_FAILED", "IRIS rejected the credentials; check IRIS_USERNAME and IRIS_PASSWORD, and that the account is not expired or locked"),
    ("IRIS_BAD_REQUEST", "IRIS rejected the request as malformed; the message carries its reason — this will not succeed on retry unchanged"),
    ("IRIS_CONFLICT", "another writer holds the document or the compile overlapped; retry once after a short pause"),
    ("IRIS_EXECUTE_ERROR", "the execution reached IRIS and failed; the message carries the ObjectScript error — fix the code rather than retrying"),
    ("IRIS_FORBIDDEN", "the account authenticated but lacks the privilege; grant the role the operation needs, or use an account that has it"),
    ("IRIS_HTTP_ERROR", "IRIS answered with an unexpected HTTP status; the message carries it — treat as a server fault and check the instance log"),
    ("IRIS_LOCKED", "the document is checked out or locked by another process; release it, or wait and retry"),
    ("IRIS_REQUEST_FAILED", "the request reached IRIS and came back unusable; the message carries what arrived — check the instance log for the matching entry"),
    ("IRIS_RUNTIME_ERROR", "the code ran and IRIS raised an error mid-execution; the message carries the ObjectScript error and location — this will not succeed on retry unchanged"),
    ("IRIS_UNAVAILABLE", "IRIS answered 503 and ran nothing; on a licensed instance no unit is left for a new web session — check the licence use, end stale web sessions or wait for their timeout, then retry; otherwise check the web application is enabled"),
    ("DOCKER_LOGIN_REQUIRED", "the container's terminal asked for a user name, so nothing ran through docker exec; run over HTTP instead (remove `container` from the workspace config or unset IRIS_CONTAINER), or allow OS authentication for the terminal service"),
    ("IRIS_SERVER_ERROR", "IRIS raised a 5xx; this is an instance fault, not a bad request — check the instance log, then retry"),
    ("IRIS_UNREACHABLE", "nothing answered at the configured address; check IRIS_HOST and IRIS_WEB_PORT, and that the instance is up — this is NOT evidence that what you asked for is absent"),
    ("IRIS_UNREADABLE_OUTPUT", "IRIS answered but the reply could not be decoded, so the result is UNKNOWN and this is NOT an empty one; the message carries what was received — re-run the same call, and if it repeats narrow the request (fewer nodes, a deeper subscript) so the reply is smaller"),
    ("ITEM_EXISTS", "a config item of that name is already in the production; update it, or choose another name"),
    ("ITEM_NOT_FOUND", "list the production's items with iris_production_item and use one of those names — the name must match exactly, including package"),
    ("ITEM_UNREADABLE", "the item is in the production but its settings could not be read, which is NOT the same as having none; for a single item the payload's `error` names the cause, and a whole batch reporting it means the settings program returned no sections at all — re-read the items one at a time to find which one fails, and confirm the item's class is compiled here with iris_compile"),
    ("KEY_NOT_FOUND", "the lookup table has no such key; list the table's keys first, or add the key before reading it"),
    ("KILL_DID_NOT_LAND", "IRIS accepted the Kill and then reading the global back still found data there, so the subtree was NOT removed and how much of it went is unknown; read it with iris_global(action=get) and check the namespace is writable and not mapped to a read-only database before retrying"),
    ("LEARNING_DISABLED", "the skills tools are opt-in; set OBJECTSCRIPT_LEARNING=true in the server's environment and restart before using them"),
    ("LISTING_UNAVAILABLE", "the namespace's document list could not be read, so the wildcard was NOT expanded and nothing ran; fix the listing failure named in the message, or name the documents explicitly"),
    ("LOG_EXPIRED", "stored output is kept for a limited time and this entry is past it; re-run the tool that produced it — the entry is gone, not empty"),
    ("LOG_NOT_FOUND", "no stored output has that id; use the id from the response that offered it, and note a server restart clears the store"),
    ("MALFORMED_RESULT", "IRIS answered with something this server cannot parse, so no result is reported; the first bytes are in the message — retry, and if it repeats treat it as a bug here rather than as an empty answer"),
    ("MESSAGE_BODY_CLASS_MISSING", "the message header is present but its body class is not compiled in that namespace; compile the class there, or read the header fields with iris_interop_query(what=messages), which does not open the body"),
    ("MESSAGE_NOT_FOUND", "no body is stored for that message id; confirm the id with iris_interop_query what=messages, and note bodies can be purged while headers remain"),
    ("METHOD_NOT_FOUND", "the class is compiled but has no such method, so nothing ran; list the methods it does have with docs_introspect — a rename or a stale compile looks the same from the call site"),
    ("METHOD_THREW", "the method RAN and raised; the message carries the ObjectScript signal and location, which is the diagnosis — fix the method or the arguments rather than retrying unchanged. If the class or the method does not exist, the code is CLASS_NOT_FOUND or METHOD_NOT_FOUND instead"),
    ("MISSING_CLASS", "the production references a class that is not compiled in this namespace; the payload names it — compile that class with iris_compile, then retry"),
    ("MISSING_PARAMETER", "a required argument was absent and nothing was sent to IRIS; the payload lists the accepted parameter names — supply one and retry"),
    ("MISSING_PARAMS", "the mode you asked for needs an argument you did not send; the message names which one — add it and retry"),
    ("MISSING_SESSION_ID", "a trace is read one session at a time; pass the numeric session_id that iris_interop_query what=messages reports for each message"),
    ("MISSING_WHAT", "this tool dispatches on `what` and none was given; the message lists the values — pass one of them"),
    ("NAMESPACE_EXISTS", "a namespace of that name is already defined; use it, or pick another name"),
    ("NAMESPACE_NOT_FOUND", "list the available namespaces with check_config and pass one of those — an omitted namespace defaults to USER, which is rarely the interop one"),
    ("NAMESPACE_NOT_INTEROP", "that namespace has no Ens.* classes, so no interop tool can run in it; choose an interop namespace (check_config lists them) or enable Interoperability there"),
    ("NOT_A_CLASS_METHOD", "this tool calls class methods only; either make the method a ClassMethod, or instantiate the object and call it through iris_execute"),
    ("NOT_FOUND", "the document or resource is not in that namespace; the message names what IS there when it can — check the namespace and the exact name, suffix included"),
    ("NOT_IMPLEMENTED", "this entry point is a stub in this build and does nothing; perform the step by hand and do not wait on it to appear"),
    ("NOT_SQL", "iris_query runs SQL statements only; send ObjectScript through iris_execute instead"),
    ("NO_PRODUCTION", "no production is running in that namespace; start one with iris_production, or pass the production name explicitly"),
    ("NO_RUNNABLE_TESTS", "the class was found but exposes no Test* methods to run, so a green result here would mean nothing; add at least one Test* method, or pass the class that actually holds them"),
    ("NO_TESTS_FOUND", "no test class matched, so nothing ran — this is NOT a pass; `pattern` does not expand a package, so pass the fully qualified case-correct class name, and compile it first (a class that failed to compile does not exist to the runner)"),
    ("PARAM_NOT_FOR_ACTION", "the action does not read that argument, so it was refused rather than silently ignored; the message names the action that DOES read it — reissue with that action, or drop the argument"),
    ("PARSE_ERROR", "the server's own output could not be parsed; this is a fault in this server or a version mismatch — report it with the message text"),
    ("PHI_ACK_REQUIRED", "an unredacted body needs acknowledgePhi=true alongside dataPolicy=allow; set both deliberately, or use dataPolicy=redact"),
    ("PHI_POLICY_BLOCKED", "the policy in force blocks message bodies; pass dataPolicy=redact for a masked body, or dataPolicy=allow with acknowledgePhi=true if you are authorised to read PHI"),
    ("PRODUCTION_ALREADY_RUNNING", "another production is already running in that namespace and IRIS will not start a second; the payload names it — stop that one first, or work in the namespace where yours runs"),
    ("PRODUCTION_CLASS_NOT_EDITABLE", "the production class could not be read as a production definition, so NOTHING was changed — neither the configuration nor the class — and the class is never regenerated instead, because that would drop its XML comments; the message says why: read the class with iris_doc(mode=get), fix its XData ProductionDefinition so it is a single well-formed <Production> block, then repeat the call"),
    ("PRODUCTION_NOT_FOUND","no production of that name exists in the namespace; list them with iris_query \"SELECT ID FROM Ens_Config.Production\", then use one of those names or compile the missing class"),
    ("QUERY_ERROR", "the SQL reached IRIS and IRIS refused it; the message carries the SQLCODE and text — fix the statement rather than retrying"),
    ("READ_ERROR", "the document could not be read, so nothing downstream ran; the message carries the reason — check the name and namespace, then retry"),
    ("READ_TRUNCATED", "the document came back cut short and editing it would write the truncation back; do not retry the edit — report this, and make any change through a full put"),
    ("READ_UNREADABLE", "the read returned no content, so the edit was refused rather than applied to nothing; confirm the document with iris_doc(mode=get) first"),
    ("ROUTINE_NOT_FOUND", "the frame names a class that is not compiled here, so it cannot be mapped; compile the class, or read the frame as raw .INT text"),
    ("RULE_NOT_FOUND", "no business rule of that name is in the namespace; call action=list to see which rules are there and use one of those names"),
    ("RULE_NOT_PROJECTED", "the rule class is compiled but neither its Ens_Rule.RuleSet row nor its XData could be read; recompile the rule class so IRIS reprojects it, then retry"),
    ("ROUTINE_PRESENCE_UNDETERMINED", "whether the routine exists was not established, so nothing is claimed about it; fix the connection or name the namespace it lives in, or pass the listing yourself as int_source"),
    ("RUN_NOT_FOUND", "this server process knows no run by that id (results are kept 15 minutes, and a restarted server knows none), or the run was of another pattern; run the suite again without run_id"),
    ("SA_SCHEMA_PENDING", "IRIS is still building the Studio Assist grammar and nothing was read; ask again in a little while — a schema that takes minutes to build is normal on a first request"),
    ("SCM_ADMIN_BLOCKED", "this action reconfigures the namespace's source-control integration rather than touching one document, so it is off unless the operator turned it on; the server's administrator can set IRIS_SCM_ALLOW_DISCONNECT=1 and restart it — otherwise connect or disconnect from your own source-control client"),
    ("SCM_CHECKOUT_FAILED", "the source-control checkout was attempted and refused; the message carries the provider's reason — the document was NOT checked out, so do not write on the assumption that it was"),
    ("SCM_ERROR", "the source-control hook raised an error; the message carries it — resolve it in the provider before retrying the write"),
    ("SCM_NEEDS_INPUT", "source control wants a typed value before it will act and this path cannot supply one; run iris_source_control(action=execute) for the same document, which can carry the answer, or complete the action in the provider's UI"),
    ("SCM_NEEDS_UI", "the provider answered with a page to open rather than a result, so nothing was changed; the message carries the address — open it and complete the step there, then retry. For CCR this is also how a missing Perforce credential arrives, so check you are logged in"),
    ("SCM_NO_OUTPUT", "the source-control snippet produced nothing, so whether the action ran is UNKNOWN — it is not a success and not a refusal; re-run it, and if it stays silent check the provider with iris_source_control(action=status) before writing anything"),
    ("SCM_REJECTED", "source control declined the operation by policy; the message carries the provider's reason — this needs a change in the provider, not a retry"),
    ("SCM_UNAVAILABLE", "no source-control provider answered; this means UNKNOWN, not 'not under source control' — check the provider is configured before treating the document as free"),
    ("SCOPE_REQUIRED", "the pattern would select on its tail alone, which is the whole namespace; qualify it with at least one package level and retry"),
    ("SCRATCH_WRITE_BLOCKED", "this tool reads, but answers by writing a temporary class, and strict read-only refuses that; set IRIS_SOFT_READ_ONLY instead if a scratch class is acceptable — it still refuses every declared mutation"),
    ("SERVER_NOT_FOUND", "nothing ran: no IRIS instance has that name. Pass one of the names in the refusal's servers list (check_config lists them); on a server with one connection and no instances, leave server out"),
    ("SERVER_REQUIRED", "nothing ran: this server reaches several IRIS instances and the call did not say which. Repeat the call with server=<name>, one of the names in the refusal's servers list"),
    ("SEARCH_PROP_NOT_FOUND", "that property is not registered on the Search Table extent; the payload lists the ones that are — use one of those"),
    ("SEARCH_TABLE_NOT_FOUND", "the search-table class is not registered or not compiled here; compile it, or drop the search_table filter — do not read this as no matches"),
    ("SEARCH_TIMEOUT", "the asynchronous search did not finish in its window, so nothing can be concluded about matches; narrow the document scope or the pattern and run it again"),
    ("SKELETON_WRITE_REFUSED", "the content is a SKELETON — iris_doc(get, shape='skeleton') replaced every method body with a marker comment and dropped the Storage block, so writing it would destroy both; re-read the document with iris_doc(mode=get, shape='full'), apply the edit to that text, and write THAT back"),
    ("KB_PARSE_FAILED", "the knowledge-base read was answered with something that is not a JSON array, so nothing can be concluded about what is indexed — IRIS was reachable, so this is NOT an empty result; inspect raw_excerpt, and confirm the namespace is the one kb(action=index) wrote to"),
    ("KB_WRITE_FAILED", "the chunk named in failed_file was not confirmed stored, and indexing stopped there; indexed_before_failure were confirmed — raw_excerpt carries what IRIS said, so fix the cause (permissions on ^KBCHUNKS, the namespace) and run kb(action=index) again, which rewrites chunks idempotently"),
    ("SKILLS_WRITE_FAILED", "the ^SKILLS write or removal was not confirmed by IRIS, so it is NOT established that it ran; raw_excerpt carries what IRIS said — fix the cause (permissions on ^SKILLS, the namespace), then read the registry with skill(action=list) to see its real state before retrying"),
    ("SKILLS_PARSE_FAILED", "the registry was read but could not be parsed; IRIS was reachable, so this is NOT an empty registry — inspect the stored content before writing over it"),
    ("SQL_ERROR", "IRIS rejected the SQL; the message carries the SQLCODE and its text — resolve real table and column names with iris_table_info or docs_introspect rather than guessing, then correct the statement"),
    ("SQL_NOT_READ_ONLY", "the statement is not read-only and this path runs SELECTs only; rewrite it as a SELECT, or make the change through a tool that is allowed to write"),
    ("SQL_WRITE_BLOCKED", "a destructive keyword was rejected; resend with force: true if the write is intended, otherwise rewrite the statement as a SELECT"),
    ("STORED_TEXT_DIFFERS", "the line edit WAS written, but IRIS stored different text (it re-lays-out a method body whose braces it parses as unbalanced); do not repeat the edit — re-read with iris_doc(mode=get) and repair the lines in `readback`, or keep the braces balanced within each edit"),
    ("STREAM_NOT_FOUND", "%ExistsId found no stream with that id in this namespace, which is NOT an empty stream — an empty one reports success with size 0; pass the stream's %Id (for a message body it comes from the body object's own stream property, which iris_message_body reports), and pass the namespace that holds it, because a stream id means nothing outside it"),
    ("STREAM_READ_ERROR", "the stream could not be read; retry, and if it repeats the document may be corrupt on the server"),
    ("STREAM_UNREADABLE", "the inspect program returned nothing usable, so nothing can be concluded about the stream's contents — do not read it as an empty stream; retry, and confirm the namespace is the one holding the stream, and if it repeats treat it as a fault in this server rather than as an answer about the data"),
    ("SYSTEM_MODE_LIVE", "the instance's System Mode is LIVE or FAILOVER and the suite includes a %UnitTest.TestProduction, which stops the running production and starts its own; nothing was run — run the suite on a development or test instance"),
    ("SYSTEM_GLOBAL_WRITE_REFUSED", "that global belongs to IRIS or to the interoperability framework — the % family, the ^odd class dictionary, ^SYS, ^ROUTINE, the routine index, or the ^Ens/^IRIS/^IPM/^AQDev/^UnitTest families — and writing it corrupts namespace state no later call can repair; there is NO configuration override, so change the thing that owns it instead: a class through iris_doc and iris_compile, interop state through iris_production_item or iris_lookup_manage"),
    ("TABLE_NOT_FOUND", "resolve the real table name with iris_table_info or docs_introspect — IRIS table names differ from class names and the separator is not a dot"),
    ("TESTING_SERVICE_MISSING", "the TestProduction's production cannot take test requests and nothing was run; `cause` says which part is missing — add an enabled item named EnsLib.Testing.Service and TestingEnabled=\"true\" to the production class, compile it, and run again"),
    ("TEST_EXECUTION_ERROR", "the test run itself failed rather than the tests failing, so there is no verdict; the message carries what IRIS said — most often ^UnitTestRoot pointing at a directory that does not exist on the server"),
    ("TIMEOUT", "the operation did not finish inside its budget and may STILL be running on the server; check the instance's state, then raise timeout or narrow the work before retrying"),
    ("TOOL_NOT_IN_TOOLSET", "the tool exists in this build but the running toolset does not include it; restart the server with --toolset baseline (or IRIS_TOOLSET=baseline) if you need it"),
    ("TOO_BROAD", "the wildcard matched more documents than one request may queue and nothing ran; add the next package level to narrow it and proceed in parts"),
    ("UNBALANCED_METHOD_BODY", "the line edit was refused before anything was written, because it would leave a method body's braces unbalanced and IRIS would then re-lay-out lines the edit did not send; send the opening and closing brace in the same call (one insert_lines with the whole block), or upload the finished class with iris_doc(mode=put)"),
    ("UNKNOWN_ACTION", "the action is not one this tool accepts; the payload lists the valid actions — resend with one of them"),
    ("UNKNOWN_SEGMENT_OR_CATEGORY", "the segment or category is not defined in that schema version; list what the version defines and use one of those names"),
    ("UNKNOWN_TOOL", "no tool of that name exists in this build; list the advertised tools and use one of those names, and check the build with check_config if you expected it to be there"),
    ("UNSUPPORTED_BODY_CLASS", "this tool projects only the body families the message lists; read the body through iris_query against its own table, or convert it first"),
    ("UNSUPPORTED_IRIS_VERSION", "this IRIS build lacks the API the feature needs; the payload names the missing method — use a newer instance or take the manual route"),
    ("UPDATE_FAILED", "the update was attempted and refused; the message carries the server's reason — re-read the current value before retrying"),
    ("UPLOAD_FAILED", "the document was sent and not accepted; the message carries the server's reason — this is not a transport fault, so retrying unchanged will fail again"),
    ("UPLOAD_UNCONFIRMED", "the server reported neither success nor a refusal, so whether the document is stored is unknown; read it back with iris_doc(mode=get) and compare before writing again"),
    ("USER_EXISTS", "a user of that name already exists; modify that account rather than creating it"),
    ("USER_NOT_FOUND", "list users with iris_credential_list or check_config and use an existing name, or create the account first"),
    ("VALUE_TRUNCATED", "the value arrived incomplete and is therefore not reported as the result; re-read it in pieces or through a stream rather than using the partial text"),
    ("WEBAPP_EXISTS", "a web application is already mapped at that path; edit it, or choose a different path"),
    ("WEBAPP_NOT_FOUND", "list the defined web applications and use one of those paths — the path must include its leading slash"),
    ("WORKSPACE_NOT_FOUND", "the path does not exist on the host running this server; pass a path that exists there — a path on your own machine is not visible to this process"),
    ("WRITE_ABORTED", "the write was cancelled before anything changed — you declined the source-control checkout it needed; re-issue and approve it, or check the document out first"),
    ("WRITE_DID_NOT_LAND", "IRIS accepted the Set and then reading the node back reported no value there, so the write did NOT take effect and this is not a success; check the namespace is writable and that no global mapping sends this global to a read-only database, then re-read it with iris_global(action=get)"),
    ("WRITE_GATED", "the write gate is shut, so the mutation was never attempted; the read actions of this tool still work, and the server log names what to set if the gate is shut by a heuristic and writing is intended — an explicitly requested read-only mode is deliberate and has no override"),
];

/// Below this many literal codes, assume the scan broke rather than that the server stopped
/// refusing things. A guard that parses nothing reports full coverage.
const MIN_LITERAL_CODES: usize = 25;
/// The classifier tables that must each be located. Zero found = the windows moved.
const MIN_PRODUCERS_FOUND: usize = 4;
/// Below this many `#[test]` attributes in the scanned tree, assume the walk or the counter broke
/// rather than that the tree stopped having tests. Without it, "none survived the stripping" is
/// equally satisfied by a strip that found nothing to strip.
const MIN_TEST_ATTRS_FOUND: usize = 200;

fn tools_dir() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    p.push("src");
    p.push("tools");
    p
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| {
        panic!(
            "cannot read {}: {e} — refusing to report a clean scan",
            dir.display()
        )
    });
    for entry in entries {
        let entry =
            entry.unwrap_or_else(|e| panic!("cannot read an entry in {}: {e}", dir.display()));
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

/// Drop `//` line comments. A code named in a comment is not a code the server emits, and a comment
/// explaining a refusal is exactly where the code name appears in prose.
///
/// KNOWN WEAKNESS, deliberately left as it is. This is line-based and literal-unaware, so it also
/// truncates a line at a `//` INSIDE a string — `"https://host/x"` becomes `"https:`. The mask the
/// window-finders now use would fix that too, but it would change which codes this file admits, and
/// that is a different claim from the #378 review's finding. It is why every window-finder below is
/// fed the test-mod-stripped source with its comments INTACT and strips comments from the window it
/// extracted: a truncated literal leaves an unmatched quote behind, and a mask built over that is
/// desynced from the first stray quote onward.
fn strip_line_comments(text: &str) -> String {
    text.lines()
        .map(|l| match l.find("//") {
            Some(at) => &l[..at],
            None => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `"SCREAMING_SNAKE"` literal passed as the FIRST ARGUMENT of `pat`, for every occurrence.
///
/// #361: this used to be handed the pattern with the opening quote attached — `err_json("` — so it
/// saw only calls whose code sits on the same line as the paren. `rustfmt` moves the first argument
/// onto its own line as soon as the message is long, so whether a code was ever reviewed depended
/// on how long its message happened to be. It read 36 of the tree's 90 literal codes while all four
/// tests here were green, and the ones it skipped were the long-message refusals most worth
/// reviewing. Skipping the whitespace between the paren and the literal is the whole fix.
fn codes_after(code: &str, pat: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = code[from..].find(pat) {
        let at = from + rel + pat.len();
        if let Some(tok) = first_arg_code(&code[at..]) {
            out.push(tok);
        }
        from = at;
    }
    out
}

/// The code literal at the head of an argument list. `None` when the first argument is a classifier
/// call, a variable, or a wrapper's context string — those carry a vocabulary somewhere else, which
/// is what `EMITTER_ROUTES` below exists to keep honest.
fn first_arg_code(args: &str) -> Option<String> {
    let rest = args.trim_start().strip_prefix('"')?;
    let tok: String = rest
        .chars()
        .take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_')
        .collect();
    if tok.is_empty() || !rest[tok.len()..].starts_with('"') {
        return None;
    }
    Some(tok)
}

/// Codes written straight into a payload as `"error_code": "CODE"`.
///
/// `McpError::invalid_params(msg, Some(json!({"error_code": "X", ...})))` is a complete emission
/// route that goes nowhere near `err_json`, so none of the other scans can see it.
fn error_code_fields(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0usize;
    let pat = "\"error_code\"";
    while let Some(rel) = code[from..].find(pat) {
        let at = from + rel + pat.len();
        if let Some(rest) = code[at..].trim_start().strip_prefix(':') {
            if let Some(tok) = first_arg_code(rest) {
                out.push(tok);
            }
        }
        from = at;
    }
    out
}

/// The `&'static str` fallback passed as the 2nd argument of `classify_iris_error_or(msg, "CODE")`.
///
/// `text` is the test-mod-stripped SOURCE, comments intact — the argument list is delimited over
/// the mask, for the same reason the braces are: `')'` is not a closing paren. Comments are then
/// stripped from the extracted window, so what is read out of it is what the old raw version read.
fn fallback_codes(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mask = mask_of(text);
    let chars: Vec<char> = text.chars().collect();
    const PAT: &str = "classify_iris_error_or(";
    let pat_len = PAT.chars().count();
    let mut from = 0usize;
    while let Some(rel) = find_chars(&mask, PAT, from) {
        let open = rel + pat_len;
        let end = match_paren(&mask, open)
            .unwrap_or_else(|| {
                panic!(
                    "`{PAT}` at line {} has no closing `)`: the scanner desynced, so the argument \
                     window — and therefore the fallback code read out of it — would be wrong",
                    rust_source_scan::line_of(&mask, open)
                )
            })
            .min(chars.len());
        let args = strip_line_comments(&chars[open..end].iter().collect::<String>());
        if let Some(comma) = args.rfind(',') {
            let second = args[comma + 1..].trim();
            if let Some(lit) = second.strip_prefix('"').and_then(|s| s.split('"').next()) {
                if !lit.is_empty() && lit.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
                    out.push(lit.to_string());
                }
            }
        }
        from = open;
    }
    out
}

/// Every code the server can emit, with the producer that can emit it.
fn vocabulary() -> Vec<(String, Vec<String>)> {
    let mut files = Vec::new();
    rust_files(&tools_dir(), &mut files);
    assert!(
        !files.is_empty(),
        "no .rs files under {} — scanning nothing",
        tools_dir().display()
    );

    let mut map: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        Default::default();
    let mut add = |code: String, producer: &str| {
        map.entry(code).or_default().insert(producer.to_string());
    };

    let mut producers_found = 0usize;
    for f in &files {
        let raw = std::fs::read_to_string(f)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", f.display()));
        // `stripped` keeps its comments, so the mask the window-finders build over it is sound;
        // `prod` is what the pattern scans read, unchanged. See `strip_line_comments`.
        let stripped = strip_test_mods(&raw);
        let prod = strip_line_comments(&stripped);
        for c in codes_after(&prod, "err_json(") {
            add(c, "literal");
        }
        for c in codes_after(&prod, "err_json_with_url(") {
            add(c, "literal");
        }
        // #329: `envelope::fail_with` / `fail` are a THIRD emission route, and this scan missed them
        // entirely. The omission was invisible until item 2 replaced four `err_json("ITEM_NOT_FOUND",
        // …)` calls with one `fail_with("ITEM_NOT_FOUND", …)` helper — at which point
        // `no_remedy_entry_is_stale` declared the code unreachable while the server still emitted it.
        // Measuring the route turned up FOUR live codes with no remedy on record, so the guarantee
        // this file advertises was narrower than its name for as long as it has existed.
        for c in codes_after(&prod, "fail_with(") {
            add(c, "fail_with");
        }
        for c in codes_after(&prod, "fail(") {
            add(c, "fail");
        }
        for c in fallback_codes(&stripped) {
            add(c, "fallback");
        }
        // A THIRD emission route, found when SCRATCH_WRITE_BLOCKED was added for #303 and this file
        // called the brand-new row stale. `McpError::invalid_params` carries its own
        // `json!({"error_code": ...})` payload and never touches `err_json`, so the route was
        // invisible to every scan above — including `WRITE_GATED`, the write gate's own refusal,
        // which has reached callers with no reviewed remedy for as long as the gate has existed.
        for c in error_code_fields(&prod) {
            add(c, "error_code field");
        }
        // #418: a FOURTH idiom this scan could not see — `const SCM_NEEDS_UI: &str =
        // "SCM_NEEDS_UI";` handed to `err_json` through a binding. The producer list above reads
        // literals in ARGUMENT POSITION and classifier fallbacks, and a const is neither, so every
        // code declared this way was invisible: measured when this producer was added, EIGHT live
        // codes had no remedy on record, `NO_TESTS_FOUND` and `TEST_EXECUTION_ERROR` among them.
        //
        // That is the fourth time this file has been found narrower than its own name (see the
        // `fail_with`, `error_code field` and `classify_interop_failure` notes above), and the shape
        // repeats: a new way of naming a code is invisible until something forces the question. The
        // population is well defined and small — a `const` whose &str value is SCREAMING_SNAKE
        // exists for one reason.
        for c in code_consts(&prod) {
            add(c, "const");
        }
        let name = f
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let tables: &[&str] = match name.as_str() {
            "envelope.rs" => &[
                "http_status_code",
                "auth_error_code",
                "transport_error_code",
            ],
            "admin.rs" => &["admin_error_code"],
            // #361: `interop_fail` routes 14 sites through `classify_interop_failure`, whose five
            // codes reached callers while no window here read them — the same population gap as
            // the wrapped literals, arriving through a wrapper instead of through rustfmt.
            "interop.rs" => &["classify_interop_failure"],
            _ => &[],
        };
        for t in tables {
            match fn_body(&stripped, t) {
                Some(body) => {
                    producers_found += 1;
                    for c in string_literals_upper(&strip_line_comments(&body)) {
                        add(c, t);
                    }
                }
                None => panic!(
                    "cannot locate `fn {t}` in {name} — the window moved, so this scan would \
                     silently under-report the vocabulary"
                ),
            }
        }
    }
    assert!(
        producers_found >= MIN_PRODUCERS_FOUND,
        "located only {producers_found} classifier tables (expected >= {MIN_PRODUCERS_FOUND})"
    );
    map.into_iter()
        .map(|(k, v)| (k, v.into_iter().collect()))
        .collect()
}

/// Error codes declared as `const NAME: &str = "SCREAMING_SNAKE";`.
///
/// The VALUE is read, not the name: `ERR_NO_TESTS_FOUND` emits `NO_TESTS_FOUND`, and keying on the
/// identifier would have put the wrong string in the table while looking right.
fn code_consts(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let Some(eq) = line.find(": &str = \"") else {
            continue;
        };
        if !line[..eq].contains("const ") {
            continue;
        }
        let rest = &line[eq + ": &str = \"".len()..];
        let Some(end) = rest.find('"') else { continue };
        let val = &rest[..end];
        if !val.is_empty()
            && val
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            out.push(val.to_string());
        }
    }
    out
}

/// Upper-case string literals in a snippet.
fn string_literals_upper(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'"' {
            if let Some(end) = text[i + 1..].find('"') {
                let lit = &text[i + 1..i + 1 + end];
                if lit.len() >= 3
                    && lit
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
                {
                    out.push(lit.to_string());
                }
                i += 1 + end + 1;
                continue;
            }
        }
        i += 1;
    }
    out
}

#[test]
fn every_emitted_code_has_a_remedy() {
    let vocab = vocabulary();
    let literal_count = vocab
        .iter()
        .filter(|(_, p)| p.iter().any(|x| x == "literal"))
        .count();
    // CONTROL: the scan found real codes. A parse that matched nothing satisfies the claim below
    // vacuously, and reads exactly like a clean tree.
    assert!(
        literal_count >= MIN_LITERAL_CODES,
        "found only {literal_count} codes emitted as literals (expected >= {MIN_LITERAL_CODES}); \
         the scan broke rather than the refusals disappearing"
    );

    let missing: Vec<String> = vocab
        .iter()
        .filter(|(c, _)| !REMEDIES.iter().any(|(k, _)| k == c))
        .map(|(c, p)| format!("{c} (emitted via {})", p.join(", ")))
        .collect();
    assert!(
        missing.is_empty(),
        "these codes can reach a caller with no remedy on record. Add a row to REMEDIES naming what \
         the caller should DO — not a restatement of the failure:\n  {}",
        missing.join("\n  ")
    );
    eprintln!(
        "codes with a remedy on record: {} ({literal_count} emitted as literals)",
        vocab.len()
    );
}

#[test]
fn no_remedy_entry_is_stale() {
    let vocab = vocabulary();
    let stale: Vec<&str> = REMEDIES
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| !vocab.iter().any(|(c, _)| c == k))
        .collect();
    assert!(
        stale.is_empty(),
        "these REMEDIES rows name codes the server can no longer emit — delete them, or the table \
         rots into fiction and stops being reviewable: {stale:?}"
    );
}

#[test]
fn a_remedy_names_an_action_not_just_the_failure() {
    // Deliberately weak: it pins LENGTH and the absence of the empty string, not quality. Judging
    // "actionable" mechanically is not something this test can honestly claim to do, and a strict
    // keyword rule would be satisfied by pasting the keyword in.
    let thin: Vec<&str> = REMEDIES
        .iter()
        .filter(|(_, r)| r.trim().len() < 40)
        .map(|(k, _)| *k)
        .collect();
    assert!(
        thin.is_empty(),
        "these remedies are too short to name an action; say what the caller should do: {thin:?}"
    );
    let dupes: Vec<&str> = REMEDIES
        .iter()
        .enumerate()
        .filter(|(i, (k, _))| REMEDIES[..*i].iter().any(|(j, _)| j == k))
        .map(|(_, (k, _))| *k)
        .collect();
    assert!(dupes.is_empty(), "duplicate REMEDIES rows: {dupes:?}");
}

#[test]
fn the_scanner_ignores_test_modules_and_comments() {
    // Positive control for all three windows, on a sample whose right answer is known by reading.
    let sample = r#"
fn real(&self) -> X {
    return err_json("REAL_CODE", "m");
}
// err_json("COMMENTED_CODE", "m") — named in prose, not emitted
#[cfg(test)]
pub(crate) const SOME_TABLE: &[&str] = &["NOT_A_CODE"];
fn also_real() -> X {
    return err_json("SECOND_REAL", "m");
}
fn wrapped_by_rustfmt() -> X {
    return err_json(
        "WRAPPED_REAL",
        &format!("a message long enough that rustfmt moved the code onto its own line"),
    );
}
fn a_wrapper_passing_context_not_a_code() -> X {
    return transport_fail("handle_something", &e);
}
#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        let _ = err_json("TEST_ONLY_CODE", "m");
    }
}
"#;
    let prod = strip_line_comments(&strip_test_mods(sample));
    let found = codes_after(&prod, "err_json(");
    assert!(
        found.iter().any(|c| c == "REAL_CODE"),
        "a production literal must be seen: {found:?}"
    );
    assert!(
        found.iter().any(|c| c == "SECOND_REAL"),
        "a `#[cfg(test)] const` must NOT swallow the code after it — this is the mod.rs bug: {found:?}"
    );
    assert!(
        !found.iter().any(|c| c == "TEST_ONLY_CODE"),
        "a code inside `#[cfg(test)] mod` must be excluded: {found:?}"
    );
    assert!(
        !found.iter().any(|c| c == "COMMENTED_CODE"),
        "a code named in a comment must not count: {found:?}"
    );
    assert!(
        found.iter().any(|c| c == "WRAPPED_REAL"),
        "#361: a call rustfmt wrapped is the same call — whether a code is scanned must not depend \
         on where the literal sits relative to the paren: {found:?}"
    );
    assert_eq!(
        found.len(),
        3,
        "exactly the three production codes, nothing else — a wrapper's context string is not a \
         code: {found:?}"
    );
}

/// The routes read as code emitters, kept beside the scan that uses them.
const EMITTERS: &[&str] = &["err_json(", "err_json_with_url(", "fail_with(", "fail("];

/// Every callee those patterns match, and where its codes come from. A wrapper that passes a
/// context string rather than a code still emits one — from a classifier — and this table is where
/// that is written down.
const EMITTER_ROUTES: &[(&str, &str)] = &[
    (
        "err_json",
        "first argument: a literal, or a classifier whose fallback is read",
    ),
    ("err_json_with_url", "first argument"),
    ("fail", "first argument"),
    ("fail_with", "first argument"),
    (
        "transport_fail",
        "envelope::transport_error_code, read as a producer table",
    ),
    (
        "http_status_fail",
        "envelope::http_status_code, read as a producer table",
    ),
    (
        "interop_fail",
        "interop::classify_interop_failure, read as a producer table",
    ),
    (
        "skills_read_fail",
        "its own match arms, each a literal this scan reads directly",
    ),
    (
        "skills_write_fail",
        "its own match arms, each a literal this scan reads directly",
    ),
    (
        "dict_exec_fail",
        "classify_iris_error_or, whose fallback this scan reads",
    ),
];

/// #361: the control that fails on a PARTIAL scan, which `MIN_LITERAL_CODES` cannot.
///
/// A floor of N codes is cleared as easily by a scan reading 40% of the tree as by one reading all
/// of it — and that floor was itself measured through the broken parse, so it moved with the
/// defect. The population, not the count, is what has to be pinned: every call site these patterns
/// match belongs to a callee named here, with its code source written beside it. A new wrapper —
/// the shape that hid `classify_interop_failure`'s five codes — is then a red rather than a
/// silently smaller number.
#[test]
fn every_emitter_names_where_its_codes_come_from() {
    let mut files = Vec::new();
    rust_files(&tools_dir(), &mut files);
    let mut seen: std::collections::BTreeSet<String> = Default::default();
    let mut unknown: Vec<String> = Vec::new();

    for f in &files {
        let raw = std::fs::read_to_string(f)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", f.display()));
        let prod = strip_line_comments(&strip_test_mods(&raw));
        for pat in EMITTERS {
            let mut from = 0usize;
            while let Some(rel) = prod[from..].find(pat) {
                let at = from + rel;
                // Walk back over the full path so `crate::tools::envelope::fail` and a bare `fail`
                // are the same callee, and `interop_fail` is not mistaken for one.
                let mut start = at;
                while start > 0 {
                    let c = prod[..start].chars().next_back().unwrap_or(' ');
                    if c.is_alphanumeric() || c == '_' || c == ':' {
                        start -= c.len_utf8();
                    } else {
                        break;
                    }
                }
                let callee = prod[start..at + pat.len() - 1]
                    .rsplit("::")
                    .next()
                    .unwrap_or_default()
                    .to_string();
                if EMITTER_ROUTES.iter().any(|(n, _)| *n == callee) {
                    seen.insert(callee);
                } else {
                    let line = prod[..at].matches('\n').count() + 1;
                    unknown.push(format!(
                        "{}:{line} {callee}(",
                        f.file_name().unwrap_or_default().to_string_lossy()
                    ));
                }
                from = at + pat.len();
            }
        }
    }

    assert!(
        unknown.is_empty(),
        "these callees emit an error envelope and are not in EMITTER_ROUTES, so nothing here knows \
         where their codes come from — add a row naming the source, and a producer table in \
         `vocabulary()` if the codes are not literals:\n  {}",
        unknown.join("\n  ")
    );
    // CONTROL: both kinds were actually walked. A broken walk finds neither, and a walk that finds
    // only bare emitters is the #361 state — the wrappers unexamined.
    assert!(
        seen.contains("err_json") && seen.iter().any(|c| c != "err_json" && c.ends_with("fail")),
        "the walk saw {seen:?} — it must meet both a bare emitter and a wrapper, or it is not \
         reading the tree this test claims to cover"
    );
    eprintln!("emitter callees in the tree: {seen:?}");
}

/// `#[test]` attributes per file, over the comment-stripped text so a commented-out one is not read
/// as real. Counted on TRIMMED lines: an attribute is its own line in this tree.
fn count_test_attrs(text: &str) -> usize {
    text.lines()
        .filter(|l| {
            let l = l.trim();
            l == "#[test]" || l == "#[tokio::test]" || l.starts_with("#[tokio::test(")
        })
        .count()
}

/// A brace inside a string or char LITERAL must not close a `#[cfg(test)] mod` early.
///
/// #378's review found this file's own matcher counting `{` and `}` over the raw text, after the
/// repaired version had already shipped in the gate this one was copied into. Reproduced against
/// the real tree before the fix: `gateway_manage.rs`'s single `#[cfg(test)] mod tests {` (line
/// 1430) closed at line 1618 instead of 2899, because line 1616 holds `rest.find([',', '}'])` — a
/// `'}'` char literal. 1281 lines of test code therefore sat inside what this gate calls the
/// PRODUCTION population, and injecting one `err_json("ZZ_FIXTURE", …)` into that window made
/// `vocabulary()` admit ZZ_FIXTURE, which is a demand for a REMEDIES row that no product site
/// needs: a false red in the gate that guards every refusal in the product.
///
/// This runs the real pipeline rather than asserting over the matcher's source text, because the
/// claim is about which codes come OUT, not about how the braces are counted.
#[test]
fn a_brace_in_a_literal_does_not_close_the_test_mod_early() {
    // The measured shape, reduced to its smallest form: a `'}'` char literal in a test fixture,
    // with a further emission site AFTER it inside the same module.
    let src = "\
fn product() {\n\
    let _ = err_json(\"REAL_PRODUCT_CODE\", \"m\");\n\
}\n\
#[cfg(test)]\n\
mod tests {\n\
    fn split(rest: &str) -> usize {\n\
        rest.find([',', '}']).expect(\"field value must terminate\")\n\
    }\n\
    #[test]\n\
    fn t() {\n\
        let _ = err_json(\"ZZ_FIXTURE_ONLY\", \"m\");\n\
    }\n\
}\n";
    let found = codes_after(&strip_line_comments(&strip_test_mods(src)), "err_json(");
    // POSITIVE CONTROL, first: the pipeline does see product code on this very input. Without it,
    // the assertion below is equally satisfied by a strip that deleted the whole file.
    assert!(
        found.iter().any(|c| c == "REAL_PRODUCT_CODE"),
        "the product emission site was not seen at all, so the next assertion proves nothing: \
         {found:?}"
    );
    assert!(
        !found.iter().any(|c| c == "ZZ_FIXTURE_ONLY"),
        "a `'}}'` char literal closed the `#[cfg(test)] mod` early, so a test fixture's code entered \
         the production vocabulary: {found:?}"
    );

    // And the control for the input shape itself: with the braces taken out of the char literal
    // the answer is the same, so the assertion above is about the literal and not about the walk.
    let plain = src.replace("[',', '}']", "[',', ';']");
    // Assert the SUBSTITUTION HAPPENED. A needle that matches nothing leaves `plain == src`, and
    // the assertion below then passes for the wrong reason — it would be measuring the same input
    // twice while reading as a second, independent case.
    assert_ne!(
        plain, src,
        "the brace-free variant is identical to the input, so the control below is vacuous"
    );
    let plain_found = codes_after(&strip_line_comments(&strip_test_mods(&plain)), "err_json(");
    assert_eq!(
        plain_found,
        vec!["REAL_PRODUCT_CODE".to_string()],
        "the brace-free variant did not give exactly the product code: {plain_found:?}"
    );
}

/// REAL-TREE control for the same defect: every `#[cfg(test)] mod` in the scanned tree is removed
/// WHOLE, so no `#[test]` function survives into the population this gate calls production.
///
/// The fixture above is the mechanism; this is the population. A mod closed early leaves its
/// remaining `#[test]` functions behind, and that is measurable without knowing which codes they
/// carry — which is the point, because today's survivors carry none and tomorrow's might. Before
/// the fix this reported survivors in `gateway_manage.rs` and `mod.rs`.
#[test]
fn no_test_function_survives_the_test_mod_stripping() {
    let mut files = Vec::new();
    rust_files(&tools_dir(), &mut files);
    assert!(
        !files.is_empty(),
        "no .rs files under {} — scanning nothing",
        tools_dir().display()
    );
    let mut total = 0usize;
    let mut survivors: Vec<String> = Vec::new();
    for f in &files {
        let raw = std::fs::read_to_string(f)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", f.display()));
        total += count_test_attrs(&strip_line_comments(&raw));
        let left = count_test_attrs(&strip_line_comments(&strip_test_mods(&raw)));
        if left > 0 {
            survivors.push(format!(
                "{}: {left} `#[test]` fn(s) left in the production population",
                f.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
    }
    // CONTROL, first: there were test attributes to strip. A tree with none, and a counter that
    // matches nothing, both print a clean "none survived".
    assert!(
        total >= MIN_TEST_ATTRS_FOUND,
        "counted only {total} `#[test]` attributes under {} (floor {MIN_TEST_ATTRS_FOUND}) — the \
         walk or the counter broke, so a clean result below would mean nothing",
        tools_dir().display()
    );
    assert!(
        survivors.is_empty(),
        "a `#[cfg(test)] mod` was not removed whole, so test code is being scanned as production \
         — which makes a fixture's error code a demand for a REMEDIES row:\n  {}",
        survivors.join("\n  ")
    );
    eprintln!("`#[test]` attributes stripped from the production population: {total}");
}

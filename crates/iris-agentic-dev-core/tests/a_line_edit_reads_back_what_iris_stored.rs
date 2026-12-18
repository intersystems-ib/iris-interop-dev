//! #577: a sequence of `iris_doc` `insert_lines` / `delete_lines` edits left lines OUTSIDE each edit
//! with their indentation gone and `} ElseIf` stored as `}ElseIf`, while every call answered
//! `success: true` with a correct line count.
//!
//! MECHANISM, MEASURED on IRIS for Health 2026.1 (container iid-e2e, port 45080), with plain Atelier
//! `PUT` then `GET` and NO iris-interop-dev binary in the path:
//!
//! | text sent to PUT /doc/Wf577.Probe.cls                         | text GET returns                         |
//! |---------------------------------------------------------------|------------------------------------------|
//! | balanced braces in every method body                          | identical, plus one trailing blank line  |
//! | one `}` too few in a method body                              | identical, plus a `}` and a blank line   |
//! | one `}` too many in a method body                             | `}` / `Set ...` / `Quit` de-indented to column 0, `    } ElseIf a = 4 {` -> `    }ElseIf a = 4 {` |
//! | a balanced block then an inserted `        } ElseIf x {` line | that line split into `}` and `ElseIf x {`, a later `} ElseIf` -> `}ElseIf` |
//!
//! So the server re-emits a method body in its own layout whenever it parses the braces as
//! unbalanced. Every line edit is a read-modify-write of the WHOLE document, and the intermediate
//! document after one edit of a sequence is often unbalanced; the next edit then reads the damaged
//! text as its base. The tool's own read and write were measured faithful (`handle_get` returns the
//! lines verbatim, `do_write` sends them verbatim), so this is not preventable here. What the tool
//! must do is SAY SO: re-read after the write and report where the stored text is not the text it
//! wrote, instead of answering `success: true` with nothing to show it.
//!
//! The mock below plays the measured server: it stores what is PUT, appends the one trailing blank
//! line IRIS always adds, and in `mangling` mode applies the two measured rewrites.

use iris_agentic_dev_core::elicitation::{CheckoutCache, ElicitationStore};
use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::doc::{handle_iris_doc, IrisDocParams};
use std::sync::{Arc, Mutex};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

const NS: &str = "USER";
const NAME: &str = "Wf577.T.cls";

fn fixture() -> Vec<String> {
    [
        "Class Wf577.T Extends %RegisteredObject",
        "{",
        "",
        "ClassMethod Run(pPlan As %RegisteredObject) As %Integer",
        "{",
        "    Set tKey = \"\"",
        "    Set tNotSent = pPlan.queries.%Size() - tSent",
        "    If tOk = tSent {",
        "        Set tStatus = \"ok\"",
        "    } ElseIf tOk > 0 {",
        "        Set tStatus = \"partial\"",
        "    }",
        "    Quit tStatus",
        "}",
        "",
        "}",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Server {
    /// Stores the text, adds the trailing blank line IRIS adds.
    Faithful,
    /// As above, plus the two measured rewrites.
    Mangling,
    /// The read-back (second and later GET) fails.
    ReadBackFails,
    /// Stores faithfully, and a COMPILE appends a generated Storage block, as IRIS does for a
    /// persistent class.
    StorageOnCompile,
    /// Both: the two measured rewrites AND a generated Storage block on compile.
    ManglingAndStorageOnCompile,
    /// Stores every line as sent but adds a blank line after the class's opening brace.
    AddsBlankLine,
}

struct Doc {
    mode: Server,
    stored: Mutex<Vec<String>>,
    gets: Mutex<usize>,
}

struct Shared(Arc<Doc>);

impl Respond for Shared {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        if req.method.as_str() == "PUT" {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            let mut lines: Vec<String> = body["content"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap().to_string())
                .collect();
            if matches!(
                self.0.mode,
                Server::Mangling | Server::ManglingAndStorageOnCompile
            ) {
                lines = lines
                    .into_iter()
                    .map(|l| {
                        let l = l.replace("} ElseIf", "}ElseIf");
                        if l.trim_start().starts_with("Set tNotSent") {
                            l.trim_start().to_string()
                        } else {
                            l
                        }
                    })
                    .collect();
            }
            if self.0.mode == Server::AddsBlankLine {
                lines.insert(2, String::new());
            }
            lines.push(String::new()); // the measured trailing blank line
            *self.0.stored.lock().unwrap() = lines;
            return ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"result": {"status": ""}}));
        }
        if req.method.as_str() == "POST" {
            // the compile: IRIS generates a Storage block for the persistent class
            if matches!(
                self.0.mode,
                Server::StorageOnCompile | Server::ManglingAndStorageOnCompile
            ) {
                let mut st = self.0.stored.lock().unwrap();
                let tail = st.pop(); // keep the trailing blank line last
                for l in [
                    "Storage Default",
                    "{",
                    "<Data name=\"TDefaultData\">",
                    "</Data>",
                    "}",
                ] {
                    st.push(l.to_string());
                }
                st.extend(tail);
            }
            return ResponseTemplate::new(200).set_body_json(serde_json::json!(
                {"status": {"errors": [], "summary": ""}, "console": [], "result": {"log": []}}
            ));
        }
        let mut n = self.0.gets.lock().unwrap();
        *n += 1;
        if self.0.mode == Server::ReadBackFails && *n > 1 {
            return ResponseTemplate::new(500).set_body_string("boom");
        }
        ResponseTemplate::new(200).set_body_json(
            serde_json::json!({"result": {"content": *self.0.stored.lock().unwrap()}}),
        )
    }
}

async fn edit(mode: Server, params: serde_json::Value) -> serde_json::Value {
    let doc = Arc::new(Doc {
        mode,
        stored: Mutex::new({
            let mut f = fixture();
            f.push(String::new());
            f
        }),
        gets: Mutex::new(0),
    });
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex(r".*/doc/.*"))
        .respond_with(Shared(doc.clone()))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path_regex(r".*/doc/.*"))
        .respond_with(Shared(doc.clone()))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path_regex(r".*/action/compile"))
        .respond_with(Shared(doc.clone()))
        .mount(&server)
        .await;
    let iris = IrisConnection::new(
        server.uri(),
        NS,
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    );
    let client = reqwest::Client::new();
    let store = ElicitationStore::new();
    let cache = CheckoutCache::new();
    // skip write_with_scm's source-control probe; it is not what is under test
    cache.mark(NS, NAME);
    let mut p = serde_json::json!({"name": NAME, "namespace": NS, "compile": false});
    for (k, v) in params.as_object().unwrap() {
        p[k] = v.clone();
    }
    let p: IrisDocParams = serde_json::from_value(p).expect("params");
    let r = handle_iris_doc(&iris, &client, p, &store, &cache)
        .await
        .expect("the tool must answer");
    let text = match &r.content[0] {
        rmcp::model::ContentBlock::Text(t) => t.text.clone(),
        other => panic!("expected text, got {other:?}"),
    };
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

fn insert_elseif() -> serde_json::Value {
    // before the `    }` that closes the If (line 12), so the inserted `} ElseIf … {` continues the
    // chain and the body stays balanced. At line 13 the same lines leave a `}` that closes nothing,
    // which #577's guard refuses before writing (`the_issues_own_edit_is_refused_before_it_is_written`);
    // these tests are about what the read-back reports once a write HAS landed.
    serde_json::json!({"mode": "insert_lines", "at": 12,
        "lines": ["    } ElseIf tNotSent {", "        Set tStatus = \"none\""]})
}

/// #577's prevention: the edit as the issue sent it (after the If's closing brace, so its `}` closes
/// nothing) is refused before anything is written, so there is nothing for the server to mangle.
#[tokio::test]
async fn the_issues_own_edit_is_refused_before_it_is_written() {
    let v = edit(
        Server::Mangling,
        serde_json::json!({"mode": "insert_lines", "at": 13,
            "lines": ["    } ElseIf tNotSent {", "        Set tStatus = \"none\""]}),
    )
    .await;
    assert_eq!(v["error_code"], "UNBALANCED_METHOD_BODY", "{v}");
    assert_eq!(v["applied"], false, "{v}");
    assert!(
        v.get("readback").is_none(),
        "nothing was written, so nothing was read back: {v}"
    );
}

fn delete_a_line() -> serde_json::Value {
    serde_json::json!({"mode": "delete_lines", "at": 11, "count": 1,
        "expect": "        Set tStatus = \"partial\""})
}

/// CONTROL for everything below: a server that stores what it is sent (and adds its one trailing
/// blank line) produces NO drift report. Without this, "always report drift" would pass the next tests.
#[tokio::test]
async fn a_faithful_server_is_reported_verified_in_both_modes() {
    for (label, params) in [("insert", insert_elseif()), ("delete", delete_a_line())] {
        let v = edit(Server::Faithful, params).await;
        assert_eq!(v["success"], true, "{label}: {v}");
        assert_eq!(v["readback"]["status"], "verified", "{label}: {v}");
        assert!(v.get("warning").is_none(), "{label}: no warning: {v}");
    }
}

/// THE DEFECT. The server rewrote lines the edit never wrote and one it did; the answer was
/// `success: true` and nothing else. It must now say where.
#[tokio::test]
async fn a_server_that_rewrites_the_text_is_reported_not_trusted() {
    let v = edit(Server::Mangling, insert_elseif()).await;
    // #577: a stored text that is not the written text is a FAILURE, not a success with a footnote
    assert_eq!(v["success"], false, "{v}");
    assert_eq!(v["error_code"], "STORED_TEXT_DIFFERS", "{v}");
    assert_eq!(
        v["applied"], true,
        "the write did land, so the caller must not repeat it: {v}"
    );
    assert!(
        v["hint"].as_str().unwrap_or("").contains("do NOT repeat"),
        "the hint must say the edit is not to be retried: {v}"
    );
    assert_eq!(
        v["line_edit"]["inserted"].as_array().map(|a| a.len()),
        Some(2),
        "{v}"
    );
    assert_eq!(v["readback"]["status"], "differs", "{v}");
    // the first line that differs is the existing, never-sent `Set tNotSent` line (line 7)
    assert_eq!(v["readback"]["first_line"], 7, "{v}");
    let stored = v["readback"]["stored"].to_string();
    let intended = v["readback"]["intended"].to_string();
    assert!(stored.contains("}ElseIf tNotSent"), "{stored}");
    assert!(intended.contains("} ElseIf tNotSent"), "{intended}");
}

/// The sibling mode takes the same path and must report the same thing.
#[tokio::test]
async fn delete_lines_reports_a_rewrite_too() {
    let v = edit(Server::Mangling, delete_a_line()).await;
    assert_eq!(v["success"], false, "{v}");
    assert_eq!(v["error_code"], "STORED_TEXT_DIFFERS", "{v}");
    assert_eq!(v["applied"], true, "{v}");
    assert_eq!(v["readback"]["status"], "differs", "{v}");
    assert_eq!(v["readback"]["first_line"], 7, "{v}");
}

/// #577, owner's decision: a server that only adds or drops BLANK lines stored the edit; the answer
/// is a success that says the line numbers moved, not STORED_TEXT_DIFFERS.
#[tokio::test]
async fn a_blank_line_change_is_a_success_with_a_note() {
    let v = edit(Server::AddsBlankLine, insert_elseif()).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(
        v["readback"]["status"], "verified_except_blank_lines",
        "{v}"
    );
    // The added blank goes after the class's `{` (line 2), next to the fixture's own blank line 3,
    // so the two texts first differ at line 4.
    assert_eq!(v["readback"]["first_line"], 4, "{v}");
    assert!(
        v["note"].as_str().unwrap_or("").contains("re-read"),
        "the note says the numbers moved: {v}"
    );
}

/// THIRD CASE. A read-back that could not run is not a verification: it must neither say
/// `verified` nor invent a difference.
#[tokio::test]
async fn a_failed_readback_is_unavailable_not_verified() {
    let v = edit(Server::ReadBackFails, insert_elseif()).await;
    assert_eq!(v["success"], true, "the write itself landed: {v}");
    assert_eq!(v["readback"]["status"], "unavailable", "{v}");
    assert!(
        v["readback"]["reason"]
            .as_str()
            .is_some_and(|r| !r.is_empty()),
        "{v}"
    );
    assert!(v["warning"].is_string(), "{v}");
}

/// The region is bounded by what really differs: the unchanged tail is not dragged into it. A server
/// that splits one line in two shifts every later line, so a line-by-line index compare would call the
/// whole rest of the class different.
#[tokio::test]
async fn the_reported_region_stops_where_the_text_matches_again() {
    let v = edit(Server::Mangling, insert_elseif()).await;
    let stored = v["readback"]["stored"].to_string();
    assert!(!stored.contains("Quit tStatus"), "{stored}");
    assert_eq!(v["readback"]["truncated"], false, "{v}");
}

/// FALSE POSITIVE. A compiled persistent class gains a generated Storage block that no edit wrote.
/// That must not turn a clean edit into a failure.
#[tokio::test]
async fn a_generated_storage_block_is_not_a_difference() {
    let mut params = insert_elseif();
    params["compile"] = serde_json::json!(true);
    let v = edit(Server::StorageOnCompile, params).await;
    assert_eq!(v["success"], true, "{v}");
    assert_eq!(v["readback"]["status"], "verified", "{v}");
}

/// CONTROL for the exemption above: it hides the Storage block, not the rest of the class. A server
/// that mangles the text AND generates Storage is still reported.
#[tokio::test]
async fn the_storage_exemption_does_not_hide_a_real_rewrite() {
    let mut params = insert_elseif();
    params["compile"] = serde_json::json!(true);
    let v = edit(Server::ManglingAndStorageOnCompile, params).await;
    assert_eq!(v["success"], false, "{v}");
    assert_eq!(v["error_code"], "STORED_TEXT_DIFFERS", "{v}");
    assert_eq!(v["readback"]["first_line"].as_u64(), Some(7), "{v}");
}

/// The stripper drops a closed column-0 Storage block and nothing else.
#[test]
fn only_a_closed_storage_block_is_dropped() {
    let u = iris_agentic_dev_core::tools::line_edit::without_storage_blocks(&[
        "a".into(),
        "Storage Default".into(),
        "{".into(),
        "}".into(),
        "b".into(),
    ]);
    assert_eq!(u, vec!["a".to_string(), "b".to_string()]);
    // an unterminated block is not understood, so nothing is dropped
    let open: Vec<String> = ["a", "Storage Default", "{", "x"]
        .map(String::from)
        .to_vec();
    assert_eq!(
        iris_agentic_dev_core::tools::line_edit::without_storage_blocks(&open),
        open
    );
}

mod compare {
    use iris_agentic_dev_core::tools::line_edit::{compare_readback, Readback, READBACK_CAP};

    fn l(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    /// A server that splits a line shifts the rest; the region still ends where the text agrees again.
    #[test]
    fn a_split_line_is_one_region_not_a_shifted_tail() {
        let intended = l(&["a", "} ElseIf x {", "b", "c"]);
        let stored = l(&["a", "}", "ElseIf x {", "b", "c"]);
        match compare_readback(&intended, &stored) {
            Readback::Differs {
                first_line,
                intended,
                stored,
                ..
            } => {
                assert_eq!(first_line, 2);
                assert_eq!(intended, l(&["} ElseIf x {"]));
                assert_eq!(stored, l(&["}", "ElseIf x {"]));
            }
            other => panic!("{other:?}"),
        }
    }

    /// Trailing blank lines are the server's habit and are not reported at all. Since the owner's
    /// #577 decision a blank line added or dropped in the MIDDLE is verified too, but SAYS so, because
    /// the line numbers after it moved.
    #[test]
    fn blank_lines_are_verified_and_a_middle_one_is_reported() {
        assert_eq!(
            compare_readback(&l(&["a", "b"]), &l(&["a", "b", "", ""])),
            Readback::Verified
        );
        assert_eq!(
            compare_readback(&l(&["a", "b"]), &l(&["a", "", "b"])),
            Readback::VerifiedExceptBlankLines {
                first_line: 2,
                lines_intended: 2,
                lines_stored: 3
            }
        );
        // whitespace-only counts as blank, on either side
        assert!(compare_readback(&l(&["a", "  ", "b"]), &l(&["a", "b"])).is_verified());
    }

    /// CONTROL: a blank-line change next to a real one is still a difference.
    #[test]
    fn a_blank_line_does_not_hide_a_changed_line_beside_it() {
        assert!(matches!(
            compare_readback(&l(&["a", "    b", "c"]), &l(&["a", "", "b", "c"])),
            Readback::Differs { first_line: 2, .. }
        ));
        // ... or a reordering of non-blank lines
        assert!(matches!(
            compare_readback(&l(&["a", "b", "", "c"]), &l(&["a", "c", "", "b"])),
            Readback::Differs { .. }
        ));
    }

    /// A rewrite of a whole method is capped, and says it was.
    #[test]
    fn a_large_difference_is_capped_and_says_so() {
        let n = READBACK_CAP + 10;
        let intended: Vec<String> = (0..n).map(|i| format!("    x{i}")).collect();
        let stored: Vec<String> = (0..n).map(|i| format!("x{i}")).collect();
        match compare_readback(&intended, &stored) {
            Readback::Differs {
                intended,
                stored,
                truncated,
                ..
            } => {
                assert_eq!(intended.len(), READBACK_CAP);
                assert_eq!(stored.len(), READBACK_CAP);
                assert!(truncated);
            }
            other => panic!("{other:?}"),
        }
    }

    /// Identical text, and an empty document against an empty one, are verified.
    #[test]
    fn identical_text_is_verified() {
        assert_eq!(compare_readback(&l(&["a"]), &l(&["a"])), Readback::Verified);
        assert_eq!(compare_readback(&[], &[]), Readback::Verified);
    }
}

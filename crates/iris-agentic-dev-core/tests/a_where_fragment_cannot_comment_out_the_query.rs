//! #441: `iris_interop_query`'s `body_where` was spliced into the body-join SELECT as `({w})`,
//! and the only gate on the whole path was `w.contains(';')`.
//!
//! The fragment is the LAST filter before `ORDER BY`, so `1=1) --` closes the wrapper paren and
//! comments the ordering away as valid SQL; and a write keyword reached IRIS from a tool that is
//! annotated read-only, which `iris_query` would have refused.
//!
//! What is refused, and what is deliberately NOT:
//!
//! | outside a string literal / quoted identifier | refused, naming |
//! |---|---|
//! | `--`, `/*`, `;` | that token |
//! | `)` with no open `(`, or `(` never closed | the paren |
//! | a word from `validate_read_only_sql`'s list (DELETE, DROP, EXEC, LOAD, ...) | that word |
//! | an unterminated `'` or `"` | the quote |
//!
//! Inside `'...'` (SQL `''` escape) and `"..."` nothing is refused: a message body that really
//! contains `--` or the word DELETE is a legitimate thing to search for.
//!
//! The handler is driven with a mock that has nothing mounted. A refusal must happen BEFORE the
//! first request to the body table, so the request count is part of the assertion.

use iris_agentic_dev_core::iris::connection::{DiscoverySource, IrisConnection};
use iris_agentic_dev_core::tools::interop::{
    check_body_where, interop_message_search_impl, MessageSearchParams,
};
use wiremock::MockServer;

fn conn(server: &MockServer) -> IrisConnection {
    IrisConnection::new(
        server.uri(),
        "USER",
        "_SYSTEM",
        "SYS",
        DiscoverySource::ExplicitFlag,
    )
}

fn payload<T: serde::Serialize>(r: &T) -> serde_json::Value {
    let v = serde_json::to_value(r).expect("the result must serialise");
    let text = v["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("expected text content, got: {v}"));
    serde_json::from_str(text).unwrap_or_else(|e| panic!("content was not JSON ({e}): {text}"))
}

fn search(where_: &str) -> MessageSearchParams {
    serde_json::from_value(serde_json::json!({
        "body_class": "Wf441.Msg",
        "body_where": where_,
    }))
    .expect("MessageSearchParams must deserialise from this shape")
}

/// (fragment, the token the refusal must name)
const REFUSED: &[(&str, &str)] = &[
    // the paren is the first offence on the way in; both would be refused on their own
    ("1=1) --", ")"),
    ("1=1 --", "--"),
    ("X = 1 -- the rest", "--"),
    ("X = 1 /* c */", "/*"),
    ("X = 1; DROP TABLE T", ";"),
    ("X = 1 OR 1 IN (DELETE)", "DELETE"),
    ("X = 1 OR kill = 1", "KILL"),
    ("1=1) OR (1=1", ")"),
    ("(X = 1", "("),
    ("X = 'unterminated", "'"),
    // A literal that LOOKS like a comment opener must not hide what follows it from the keyword
    // check: `validate_read_only_sql` strips comments before it tracks quotes.
    ("T = 'a -- b' OR 1 IN (DELETE)", "DELETE"),
    ("T = '/*' OR 1 IN (DROP) OR T = '*/'", "DROP"),
];

const ALLOWED: &[&str] = &[
    "PacienteId = '4003'",
    "Texto = 'a -- b'",
    "Texto LIKE '%/*%'",
    "Nota = 'please DELETE this; now'",
    "Nombre = 'O''Brien' AND X IN (1, 2)",
    "\"Update\" = 1",
    "(A = 1 OR B = 2) AND C = 3",
    // The two quote forms the scanner must skip as a unit. A doubled quote is an escaped quote,
    // not the end of the run (so the `--` below is still inside the literal), and a `"..."`
    // identifier hides its contents from the scanner just as a literal does.
    "T = 'it''s -- fine'",
    "T = 'a''/*b'",
    "\"a--b\" = 1",
    "\"a;b\" = 'x'",
];

#[test]
fn every_refusal_names_the_offending_token() {
    for (frag, token) in REFUSED {
        match check_body_where(frag) {
            Ok(()) => panic!("{frag:?} was accepted"),
            Err(msg) => assert!(
                msg.contains(token),
                "{frag:?} was refused but the message does not name {token:?}: {msg}"
            ),
        }
    }
    println!("{} refusals checked", REFUSED.len());
}

/// The positive control: a gate that refused everything would pass the test above.
#[test]
fn legitimate_fragments_pass() {
    for frag in ALLOWED {
        if let Err(msg) = check_body_where(frag) {
            panic!("{frag:?} is a legitimate fragment but was refused: {msg}");
        }
    }
    println!("{} fragments accepted", ALLOWED.len());
}

#[tokio::test]
async fn the_handler_refuses_before_any_request() {
    for (frag, token) in REFUSED {
        let server = MockServer::start().await;
        let c = conn(&server);
        let v = payload(
            &interop_message_search_impl(Some(&c), search(frag))
                .await
                .expect("the handler returns Ok with an error payload"),
        );
        assert_eq!(v["success"], false, "{frag:?}: {v}");
        assert_eq!(v["error_code"], "INVALID_PARAMS", "{frag:?}: {v}");
        assert!(
            v["error"].as_str().unwrap_or("").contains(token),
            "{frag:?}: the refusal does not name {token:?}: {v}"
        );
        let seen = server.received_requests().await.expect("recorded");
        assert!(
            seen.is_empty(),
            "{frag:?}: {} request(s) went out before the refusal",
            seen.len()
        );
    }
}

/// Control for the test above: a legitimate fragment gets PAST the gate, so it does issue a
/// request (which fails here, because nothing is mounted — what matters is that it was sent).
#[tokio::test]
async fn a_legitimate_fragment_reaches_iris() {
    let server = MockServer::start().await;
    let c = conn(&server);
    let v = payload(
        &interop_message_search_impl(Some(&c), search("PacienteId = '4003'"))
            .await
            .expect("the handler returns Ok with an error payload"),
    );
    let seen = server.received_requests().await.expect("recorded");
    assert!(
        !seen.is_empty(),
        "a valid fragment was stopped before IRIS: {v}"
    );
}

//! #504: the `User-Agent` this process sends on every request to IRIS.
//!
//! `iris-interop-dev/<version> (<mode>[; <label>][; <client>/<client version>])`
//!
//! - `mode` is `mcp` for the MCP server and `cli` for every other command (`compile`, `hook`, …).
//! - `label` is `IRIS_AGENT_LABEL`, so an operator can tell two agents on one instance apart.
//! - `client` is the MCP client's own `clientInfo` from `initialize` (Claude Code, Cursor, …), known
//!   only after the first tool call; a client built before that carries no client part.
//!
//! Without it the Web Gateway log and `%request.CgiEnvs("HTTP_USER_AGENT")` show this server's traffic
//! exactly like curl, VS Code or a person, and reqwest sends no User-Agent by default.
//!
//! **SELF-REPORTED, NOT A SECURITY CONTROL.** Any client can send any User-Agent; it attributes honest
//! traffic and proves nothing about dishonest traffic. Authorisation stays with the IRIS account.
//!
//! Every part that comes from outside (the label, the client's name and version) is reduced to printable
//! ASCII without the characters that structure the comment (`;`, `(`, `)`), and capped. Two reasons,
//! both measured upstream rather than assumed: a non-ASCII byte breaks `%SYS.Audit` export, and an
//! invalid header value makes `reqwest::ClientBuilder::build` FAIL — which would take every IRIS call
//! down with it. [`header`] therefore always returns a valid value, falling back to the bare product
//! token.

use std::sync::OnceLock;

/// The product token: the binary's name, which is what an operator sees in `ps` and in the docs.
pub const PRODUCT: &str = "iris-interop-dev";

/// The cap on each outside-supplied part, in bytes after sanitising.
pub const PART_CAP: usize = 64;

static MODE: OnceLock<&'static str> = OnceLock::new();
static CLIENT: OnceLock<String> = OnceLock::new();

/// Record that this process is the MCP server. Called once by the `mcp` command; any other command
/// leaves the default, `cli`. First call wins.
pub fn set_mode_mcp() {
    let _ = MODE.set("mcp");
}

/// Record the MCP client's `clientInfo`. First call wins: the client of a stdio session cannot change.
pub fn set_client(name: &str, version: &str) {
    let name = sanitize(name);
    if name.is_empty() {
        return;
    }
    let version = sanitize(version);
    let part = if version.is_empty() {
        name
    } else {
        format!("{name}/{version}")
    };
    let _ = CLIENT.set(part);
}

/// Whether [`set_client`] has run: a client built before it carries no client part, so a holder of a
/// long-lived client rebuilds it once this turns true.
pub fn client_known() -> bool {
    CLIENT.get().is_some()
}

/// Keep printable ASCII other than the comment's own delimiters, collapse whitespace runs to one
/// space, trim, and cap at [`PART_CAP`] bytes (every kept byte is ASCII, so any cut is a char boundary).
pub fn sanitize(raw: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in raw.chars() {
        if c.is_ascii_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if !c.is_ascii_graphic() || matches!(c, ';' | '(' | ')') {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    out.truncate(PART_CAP);
    out.trim_end().to_string()
}

/// The pure formatter, separate from the process-wide state so it can be tested without it.
pub fn format(version: &str, mode: &str, label: Option<&str>, client: Option<&str>) -> String {
    let mut parts = vec![mode.to_string()];
    for p in [label.map(sanitize), client.map(sanitize)]
        .into_iter()
        .flatten()
    {
        if !p.is_empty() {
            parts.push(p);
        }
    }
    format!("{PRODUCT}/{version} ({})", parts.join("; "))
}

/// The User-Agent for a client built now.
pub fn current() -> String {
    let label = std::env::var("IRIS_AGENT_LABEL").ok();
    format(
        env!("CARGO_PKG_VERSION"),
        MODE.get().copied().unwrap_or("cli"),
        label.as_deref(),
        CLIENT.get().map(String::as_str),
    )
}

/// [`current`] as a header value that is always valid.
pub fn header() -> reqwest::header::HeaderValue {
    reqwest::header::HeaderValue::from_str(&current()).unwrap_or_else(|_| {
        reqwest::header::HeaderValue::from_static(concat!(
            "iris-interop-dev/",
            env!("CARGO_PKG_VERSION")
        ))
    })
}

/// The ONLY way this crate starts a client that talks to IRIS: a reqwest builder that already carries
/// [`header`]. Every IRIS client is built from it, so none can lose the header by being written
/// without it; `every_reqwest_client_is_built_in_one_place` (tests/every_iris_request_says_who_sent_it.rs)
/// refuses a `Client::builder()` anywhere else.
pub fn iris_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder().user_agent(header())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_full_form_names_version_mode_label_and_client() {
        assert_eq!(
            format("1.2.3", "mcp", Some("ci-bot"), Some("claude-code/2.1.0")),
            "iris-interop-dev/1.2.3 (mcp; ci-bot; claude-code/2.1.0)"
        );
    }

    #[test]
    fn absent_or_empty_parts_are_left_out() {
        assert_eq!(
            format("1.2.3", "cli", None, None),
            "iris-interop-dev/1.2.3 (cli)"
        );
        assert_eq!(
            format("1.2.3", "mcp", Some("  ;()  "), Some("x/1")),
            "iris-interop-dev/1.2.3 (mcp; x/1)",
            "a label that sanitises to nothing is dropped, not left as an empty `; ;`"
        );
    }

    /// Non-ASCII breaks %SYS.Audit export; control characters and the comment delimiters would break
    /// the header or forge a part. Each is removed, and the result is a valid header value.
    #[test]
    fn outside_text_is_reduced_to_safe_ascii() {
        assert_eq!(sanitize("équipe\r\nX-Evil: 1"), "quipe X-Evil: 1");
        assert_eq!(sanitize("a; b (c)"), "a b c");
        assert_eq!(sanitize("  many   spaces  "), "many spaces");
        let ua = format("1", "mcp", Some("é\u{0}\t;"), Some("Ünïcode\u{7f}/1.0\n"));
        assert!(
            reqwest::header::HeaderValue::from_str(&ua).is_ok(),
            "{ua:?}"
        );
        assert!(ua.is_ascii(), "{ua:?}");
    }

    #[test]
    fn each_part_is_capped() {
        let long = "x".repeat(500);
        assert_eq!(sanitize(&long).len(), PART_CAP);
    }

    /// The process-wide value is always a valid header with the product token first, whatever
    /// IRIS_AGENT_LABEL holds in this test process.
    #[test]
    fn the_header_is_always_valid_and_names_the_product() {
        let h = header();
        let s = h.to_str().expect("ASCII");
        assert!(
            s.starts_with(concat!(
                "iris-interop-dev/",
                env!("CARGO_PKG_VERSION"),
                " ("
            )),
            "{s}"
        );
    }
}

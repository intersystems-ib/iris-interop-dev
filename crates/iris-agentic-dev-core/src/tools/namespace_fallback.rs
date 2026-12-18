//! #627 item 1: read-only introspection of a SYSTEM class does not fail on a missing default namespace.
//!
//! A workshop pins `IRIS_NAMESPACE` to a decoy (`DONOTUSE`) so that a write which omits `namespace`
//! fails instead of landing somewhere real. That is right for writes. But `docs_introspect` and
//! `iris_symbols` called without `namespace` on `EnsLib.TCP.InboundAdapter` failed the same way 4 times
//! in a classroom cohort, and a system class is the same class in every namespace, so the refusal
//! protected nothing.
//!
//! Scope, chosen by the owner and deliberately narrow:
//! - only these two tools, only when the caller OMITTED `namespace`, only when the default namespace
//!   is confirmed ABSENT from the instance's own list (an unreadable list changes nothing), and only for
//!   a system class or a pattern that names one (`%`, `Ens.`, `EnsLib.`, `EnsPortal.`, `HS.`);
//! - the answer says which namespace it used (`namespace_fallback`), on success AND on failure, so it
//!   is never mistaken for an answer from the namespace the caller configured;
//! - `iris_query` keeps refusing: the same table name holds different rows in each namespace, and its
//!   NAMESPACE_NOT_FOUND already lists the namespaces.

use crate::iris::connection::{IrisConnection, RootProbe};

/// Class-name prefixes whose classes are the same in every namespace that has them.
const SYSTEM_PREFIXES: &[&str] = &["%", "Ens.", "EnsLib.", "EnsPortal.", "HS."];

/// The prefixes that exist only in an Interoperability-enabled namespace (HS.* rides on the same
/// foundation mapping), as opposed to `%` classes, which every namespace has.
const INTEROP_PREFIXES: &[&str] = &["Ens.", "EnsLib.", "EnsPortal.", "HS."];

/// Whether a class name (already `%`-expanded) is a system class.
pub fn is_system_class(name: &str) -> bool {
    SYSTEM_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Whether an `iris_symbols` query can only match system classes: it must START with a system
/// prefix. A substring query or a bare `*` would also match the caller's own classes, which do differ
/// by namespace, so it never falls back.
pub fn is_system_pattern(query: &str) -> bool {
    is_system_class(query.trim())
}

fn needs_interop(name: &str) -> bool {
    INTEROP_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// What a fallback did, for the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback {
    pub requested: String,
    pub used: String,
}

impl Fallback {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "requested": self.requested,
            "used": self.used,
            "reason": format!(
                "The connection's default namespace '{}' does not exist on this instance, and \
                 `namespace` was omitted. A system class is the same in every namespace that has \
                 it, so this read used '{}'. Pass namespace= to choose.",
                self.requested, self.used
            ),
        })
    }
}

/// The pure choice. `available` is the instance's namespace list; `interop` the interop-enabled ones
/// (`None` = could not be read). Returns `None` whenever the default exists or nothing suitable does.
pub fn choose(
    default_ns: &str,
    target: &str,
    available: &[String],
    interop: Option<&[String]>,
) -> Option<String> {
    if available
        .iter()
        .any(|n| n.trim().eq_ignore_ascii_case(default_ns.trim()))
    {
        return None;
    }
    if needs_interop(target) {
        // USER when it is interop-enabled, else the first one listed. Measured on IRIS for Health
        // 2026.1: the first listed was HSCUSTOM, a system namespace a reader would not expect.
        let list = interop?;
        return list
            .iter()
            .find(|n| n.eq_ignore_ascii_case("USER"))
            .or_else(|| list.first())
            .cloned();
    }
    // A `%` class: any namespace has it. USER when present (the conventional one), else the first
    // non-system namespace, else whatever is there.
    available
        .iter()
        .find(|n| n.eq_ignore_ascii_case("USER"))
        .or_else(|| available.iter().find(|n| !n.starts_with('%')))
        .or_else(|| available.first())
        .cloned()
}

/// Decide whether this read falls back, by asking the instance. `explicit` is the caller's own
/// `namespace`; any value there means no fallback, whatever it is.
pub async fn decide(
    iris: &IrisConnection,
    client: &reqwest::Client,
    explicit: Option<&str>,
    default_ns: &str,
    target: &str,
) -> Option<Fallback> {
    if explicit.is_some_and(|s| !s.trim().is_empty()) || !is_system_class(target) {
        return None;
    }
    let RootProbe::Namespaces(available) = iris.root_probe(client).await else {
        return None;
    };
    let interop = if needs_interop(target)
        && !available
            .iter()
            .any(|n| n.trim().eq_ignore_ascii_case(default_ns.trim()))
    {
        crate::tools::interop::list_interop_namespaces(iris, client)
            .await
            .map(|s| s.split(',').map(str::to_string).collect::<Vec<_>>())
    } else {
        None
    };
    choose(default_ns, target, &available, interop.as_deref()).map(|used| Fallback {
        requested: default_ns.to_string(),
        used,
    })
}

/// Add `namespace_fallback` to a tool's JSON answer, success or failure alike.
pub fn annotate(
    r: Result<rmcp::model::CallToolResult, rmcp::ErrorData>,
    fb: &Fallback,
) -> Result<rmcp::model::CallToolResult, rmcp::ErrorData> {
    let mut r = r?;
    if let Some(rmcp::model::ContentBlock::Text(t)) = r.content.first_mut() {
        if let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&t.text) {
            if v.is_object() {
                v["namespace_fallback"] = fb.to_json();
                t.text = v.to_string();
            }
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn system_classes_and_patterns_are_recognised() {
        for yes in [
            "%Library.String",
            "Ens.Director",
            "EnsLib.TCP.InboundAdapter",
            "HS.FHIR.X",
            "EnsPortal.X",
        ] {
            assert!(is_system_class(yes), "{yes}");
        }
        for no in [
            "Demo.P",
            "Ensemble.Mine",
            "EnsLibrary.X",
            "HSX.Y",
            "*",
            "Patient",
        ] {
            assert!(!is_system_class(no), "{no}");
        }
        assert!(is_system_pattern("EnsLib.TCP.*"));
        assert!(
            !is_system_pattern("*Adapter"),
            "a substring can match user classes"
        );
    }

    #[test]
    fn an_existing_default_never_falls_back() {
        assert_eq!(
            choose("APP", "%Library.String", &s(&["APP", "USER"]), None),
            None
        );
        assert_eq!(
            choose("app", "Ens.Director", &s(&["APP"]), Some(&s(&["APP"]))),
            None
        );
    }

    #[test]
    fn a_percent_class_prefers_user_then_any_user_namespace() {
        let avail = s(&["%SYS", "APP", "USER"]);
        assert_eq!(
            choose("DONOTUSE", "%Library.String", &avail, None),
            Some("USER".into())
        );
        assert_eq!(
            choose("DONOTUSE", "%Library.String", &s(&["%SYS", "APP"]), None),
            Some("APP".into())
        );
        assert_eq!(
            choose("DONOTUSE", "%Library.String", &s(&["%SYS"]), None),
            Some("%SYS".into())
        );
    }

    /// An interop class needs an interop namespace; USER is not one unless the probe says so, and
    /// an unreadable interop list means no fallback rather than a guess.
    #[test]
    fn an_interop_class_uses_an_interop_namespace_or_none() {
        let avail = s(&["%SYS", "USER", "HEALTH"]);
        assert_eq!(
            choose(
                "DONOTUSE",
                "EnsLib.TCP.InboundAdapter",
                &avail,
                Some(&s(&["HEALTH"]))
            ),
            Some("HEALTH".into())
        );
        assert_eq!(
            choose("DONOTUSE", "EnsLib.TCP.InboundAdapter", &avail, None),
            None
        );
        assert_eq!(choose("DONOTUSE", "Ens.Director", &avail, Some(&[])), None);
        assert_eq!(
            choose(
                "DONOTUSE",
                "EnsLib.X",
                &avail,
                Some(&s(&["HSCUSTOM", "USER"]))
            ),
            Some("USER".into()),
            "USER is preferred when it is interop-enabled"
        );
    }

    #[test]
    fn the_annotation_names_both_namespaces() {
        let fb = Fallback {
            requested: "DONOTUSE".into(),
            used: "USER".into(),
        };
        let r = annotate(
            crate::tools::envelope::ok_json(serde_json::json!({"x": 1})),
            &fb,
        )
        .unwrap();
        let rmcp::model::ContentBlock::Text(t) = &r.content[0] else {
            panic!()
        };
        let v: serde_json::Value = serde_json::from_str(&t.text).unwrap();
        assert_eq!(v["x"], 1);
        assert_eq!(v["namespace_fallback"]["requested"], "DONOTUSE");
        assert_eq!(v["namespace_fallback"]["used"], "USER");
    }
}

/// Through the real handlers, against a mock instance that lists `%SYS`, `USER` and `HEALTH` (the
/// last one interop-enabled) and 404s every request to the decoy default `DONOTUSE`.
#[cfg(test)]
mod through_the_tools {
    use crate::iris::connection::{DiscoverySource, IrisConnection};
    use crate::tools::{Described, IrisTools, Toolset};
    use rmcp::handler::server::wrapper::Parameters;
    use wiremock::matchers::{body_string_contains, method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn rows(v: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": {"errors": [], "summary": ""}, "console": [], "result": {"content": v}
        }))
    }

    async fn instance() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path_regex(r"^/api/atelier/?$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "result": {"content": {"version": "IRIS for UNIX 2026.1", "api": 8,
                                       "namespaces": ["%SYS", "USER", "HEALTH"]}}
            })))
            .mount(&server)
            .await;
        Mock::given(path_regex(r"/DONOTUSE/"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        // The interop probe: only HEALTH has Ens.Director.
        Mock::given(method("POST"))
            .and(path_regex(r"/HEALTH/action/query$"))
            .and(body_string_contains("Ens.Director"))
            .respond_with(rows(serde_json::json!([{"n": 1}])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r"/(USER|%25SYS|%SYS)/action/query$"))
            .and(body_string_contains("Ens.Director"))
            .respond_with(rows(serde_json::json!([{"n": 0}])))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r"/action/query$"))
            .respond_with(rows(serde_json::json!([
                {"Name": "OnInit", "FormalSpec": "", "ReturnType": "%Status", "Type": ""}
            ])))
            .mount(&server)
            .await;
        server
    }

    fn tools(server: &MockServer) -> IrisTools {
        let conn = IrisConnection::new(
            server.uri(),
            "DONOTUSE",
            "_SYSTEM",
            "SYS",
            DiscoverySource::EnvVar,
        );
        IrisTools::new_with_toolset(Some(conn), Toolset::Interop).unwrap()
    }

    fn payload(r: &rmcp::model::CallToolResult) -> serde_json::Value {
        let rmcp::model::ContentBlock::Text(t) = &r.content[0] else {
            panic!("text")
        };
        serde_json::from_str(&t.text).unwrap()
    }

    async fn introspect(server: &MockServer, args: serde_json::Value) -> serde_json::Value {
        let r = tools(server)
            .docs_introspect(Parameters(Described::new(args)))
            .await
            .expect("answers");
        payload(&r)
    }

    async fn query_paths(server: &MockServer) -> Vec<String> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().ends_with("/action/query"))
            .map(|r| r.url.path().to_string())
            .collect()
    }

    #[test]
    fn a_percent_class_is_read_from_user_and_says_so() {
        rt().block_on(async {
            let server = instance().await;
            let v = introspect(
                &server,
                serde_json::json!({"class_name": "%Library.String"}),
            )
            .await;
            assert_eq!(v["namespace_fallback"]["requested"], "DONOTUSE", "{v}");
            assert_eq!(v["namespace_fallback"]["used"], "USER", "{v}");
            assert_ne!(v["success"], false, "{v}");
            let paths = query_paths(&server).await;
            assert!(
                !paths.is_empty() && paths.iter().all(|p| p.contains("/USER/")),
                "{paths:?}"
            );
        });
    }

    #[test]
    fn an_interop_class_is_read_from_the_interop_namespace() {
        rt().block_on(async {
            let server = instance().await;
            let v = introspect(
                &server,
                serde_json::json!({"class_name": "EnsLib.TCP.InboundAdapter"}),
            )
            .await;
            assert_eq!(v["namespace_fallback"]["used"], "HEALTH", "{v}");
        });
    }

    /// The two controls: a namespace the caller NAMED is never replaced, and a user class never
    /// falls back. Both still answer NAMESPACE_NOT_FOUND, which is what makes the two cases above
    /// evidence of the fallback and not of a mock that ignores the namespace.
    #[test]
    fn a_named_namespace_or_a_user_class_still_refuses() {
        rt().block_on(async {
            let server = instance().await;
            let named = introspect(
                &server,
                serde_json::json!({"class_name": "%Library.String", "namespace": "DONOTUSE"}),
            )
            .await;
            assert_eq!(
                named["error_code"],
                crate::tools::ERR_NAMESPACE_NOT_FOUND,
                "{named}"
            );
            assert!(named.get("namespace_fallback").is_none(), "{named}");
            let user = introspect(&server, serde_json::json!({"class_name": "Demo.P"})).await;
            assert_eq!(
                user["error_code"],
                crate::tools::ERR_NAMESPACE_NOT_FOUND,
                "{user}"
            );
            assert!(user.get("namespace_fallback").is_none(), "{user}");
        });
    }

    #[test]
    fn iris_symbols_falls_back_for_a_system_prefix_only() {
        rt().block_on(async {
            let server = instance().await;
            let t = tools(&server);
            let sys = payload(
                &t.iris_symbols(Parameters(
                    serde_json::from_value(serde_json::json!({"query": "EnsLib.TCP.*"})).unwrap(),
                ))
                .await
                .unwrap(),
            );
            assert_eq!(sys["namespace_fallback"]["used"], "HEALTH", "{sys}");
            let mine = payload(
                &t.iris_symbols(Parameters(
                    serde_json::from_value(serde_json::json!({"query": "*Adapter"})).unwrap(),
                ))
                .await
                .unwrap(),
            );
            assert_eq!(
                mine["error_code"],
                crate::tools::ERR_NAMESPACE_NOT_FOUND,
                "{mine}"
            );
        });
    }
}

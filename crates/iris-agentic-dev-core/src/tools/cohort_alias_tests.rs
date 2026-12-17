//! #627 part 3: the seven aliases and hints from the classroom cohort, each tested at the function
//! that applies it and, where a handler routes it, through that handler.

// The body sits in its own `#[cfg(test)] mod`: the remedy gate (tests/every_refusal_names_a_remedy.rs)
// scans tools/ as production code and strips test code only by `#[cfg(test)] mod` blocks.
#[cfg(test)]
mod cases {
    use super::super::*;

    fn payload(r: &CallToolResult) -> serde_json::Value {
        let rmcp::model::ContentBlock::Text(t) = &r.content[0] else {
            panic!("text")
        };
        serde_json::from_str(&t.text).unwrap()
    }

    // ── iris_lookup_manage action=list ─────────────────────────────────────────────────────────

    #[test]
    fn lookup_list_means_keys_with_a_table_and_tables_without() {
        use interop::resolve_lookup_action as r;
        assert_eq!(r("list", Some("Codes")), "list_keys");
        assert_eq!(r("LIST", None), "list_tables");
        assert_eq!(
            r("list", Some("  ")),
            "list_tables",
            "a blank table is no table"
        );
        assert_eq!(
            r("get", Some("Codes")),
            "get",
            "control: other actions pass through"
        );
    }

    /// The alias must stay a READ for the write gate, which reads the raw action.
    #[test]
    fn the_aliases_are_reads_for_the_write_gate() {
        for (tool, action) in [
            ("iris_lookup_manage", "list"),
            ("iris_gateway_manage", "status"),
            ("iris_production_item", "get_status"),
        ] {
            assert_eq!(
                mutating_call(tool, &serde_json::json!({ "action": action })),
                None,
                "{tool} {action}"
            );
        }
    }

    // ── iris_gateway_manage action=status ──────────────────────────────────────────────────────

    #[test]
    fn gateway_status_is_probe() {
        use gateway_manage::{parse_action, Action};
        assert_eq!(parse_action("status"), Some(Action::Probe));
        assert_eq!(parse_action(" Status "), Some(Action::Probe));
        assert_eq!(parse_action("probe"), Some(Action::Probe), "control");
        assert_eq!(parse_action("stats"), None, "no wider than the alias");
    }

    // ── iris_production_item action=get_status ─────────────────────────────────────────────────

    fn item_params(action: &str, item: &str) -> interop::ProductionItemParams {
        serde_json::from_value(serde_json::json!({"action": action, "item": item})).unwrap()
    }

    #[test]
    fn get_status_becomes_list_narrowed_to_the_item() {
        let mut p = item_params("get_status", "In.File");
        assert_eq!(interop::take_status_alias(&mut p), Some("In.File".into()));
        assert_eq!(p.action, "list");
        let mut bare = item_params("status", "");
        assert_eq!(
            interop::take_status_alias(&mut bare),
            None,
            "no item: a plain list"
        );
        assert_eq!(bare.action, "list");
        let mut other = item_params("enable", "In.File");
        assert_eq!(interop::take_status_alias(&mut other), None);
        assert_eq!(other.action, "enable", "control: other actions untouched");
    }

    #[test]
    fn get_status_answers_the_one_item_or_names_the_others() {
        let items = interop::parse_list_items(
            "In.File\tEnsLib.File.PassthroughService\t1\t1\t\nOut\tX\t0\t1\t\n",
        );
        let v = payload(&interop::item_status_answer("Out", items.clone()).unwrap());
        assert_eq!(v["item"]["name"], "Out", "{v}");
        assert_eq!(v["item"]["enabled"], false, "{v}");
        assert_eq!(v["resolved_from"], "get_status", "{v}");
        let r = interop::item_status_answer("Nope", items).unwrap();
        assert_eq!(r.is_error, Some(true));
        let v = payload(&r);
        assert_eq!(v["error_code"], "ITEM_NOT_FOUND", "{v}");
        assert_eq!(
            v["available_items"],
            serde_json::json!(["In.File", "Out"]),
            "{v}"
        );
    }

    // ── iris_production restart on a disabled item ─────────────────────────────────────────────

    #[test]
    fn restarting_a_disabled_item_says_to_enable_it() {
        let raw = "ERROR <Ens>ErrGeneral: Item In.File already disabled in Production Demo.Prod";
        let h = interop::restart_disabled_hint(raw, "In.File").expect("fires");
        assert!(h.contains("action=enable"), "{h}");
        assert!(h.contains("nothing was changed"), "{h}");
        assert!(interop::restart_disabled_hint("ERROR <Ens>ErrGeneral: other", "x").is_none());
    }

    // ── iris_production update after the class was removed (#5809) ────────────────────────────

    #[test]
    fn update_without_the_production_class_says_to_compile_it() {
        // The text IRIS 2026.1 renders for this status (measured on iid-e2e).
        let raw = "ERROR <Ens>ErrProductionNotRegistered: Failed to open Production definition \
               'Demo.Gone.Production': ERROR #5809: Object to load not found";
        let h = interop::production_not_registered_hint(raw).expect("fires");
        assert!(
            h.contains("iris_compile(target=\"Demo.Gone.Production.cls\")"),
            "{h}"
        );
        let nameless =
            interop::production_not_registered_hint("ErrProductionNotRegistered").unwrap();
        assert!(nameless.contains("iris_compile"), "{nameless}");
        assert!(interop::production_not_registered_hint("ERROR #5002: other").is_none());
    }

    // ── iris_get_log log_id=latest ─────────────────────────────────────────────────────────────

    fn store_of(ids: &[&str]) -> Arc<std::sync::Mutex<log_store::LogStore>> {
        let store = Arc::new(std::sync::Mutex::new(log_store::LogStore::new(50, 60)));
        for id in ids {
            store.lock().unwrap().store(log_store::LogEntry {
                id: id.to_string(),
                tool: "iris_test".into(),
                created_at: std::time::Instant::now(),
                preview: vec![],
                full_result: serde_json::json!([{ "from": id }]),
                total_count: 1,
            });
        }
        store
    }

    fn get_log(
        store: &Arc<std::sync::Mutex<log_store::LogStore>>,
        args: serde_json::Value,
    ) -> serde_json::Value {
        let p: GetLogParams = serde_json::from_value(args).unwrap();
        payload(&get_log_impl(store, p).unwrap())
    }

    #[test]
    fn latest_is_the_most_recent_entry() {
        let store = store_of(&["first", "second"]);
        for key in ["log_id", "id"] {
            let v = get_log(&store, serde_json::json!({ key: "latest" }));
            assert_eq!(v["log_id"], "second", "{key}: {v}");
            assert_eq!(v["resolved_from"], "latest", "{v}");
            assert_eq!(v["result"][0]["from"], "second", "{v}");
        }
        let plain = get_log(&store, serde_json::json!({"log_id": "first"}));
        assert_eq!(
            plain["result"][0]["from"], "first",
            "control: a real id is untouched"
        );
        assert!(plain.get("resolved_from").is_none(), "{plain}");
    }

    #[test]
    fn latest_on_an_empty_store_says_the_store_is_empty() {
        let v = get_log(&store_of(&[]), serde_json::json!({"log_id": "latest"}));
        assert_eq!(v["error_code"], "LOG_NOT_FOUND", "{v}");
        assert!(v["error"].as_str().unwrap().contains("stored none"), "{v}");
    }

    // ── iris_gateway_query without `connection` ────────────────────────────────────────────────

    mod gateway_query_default {
        use super::*;
        use crate::iris::connection::{DiscoverySource, IrisConnection};
        use wiremock::matchers::{body_string_contains, method, path_regex};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        fn rows(v: serde_json::Value) -> ResponseTemplate {
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "status": {"errors": [], "summary": ""}, "console": [], "result": {"content": v}
            }))
        }

        async fn run(connections: serde_json::Value) -> (serde_json::Value, Vec<String>) {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path_regex(r"/action/query$"))
                .and(body_string_contains("sys_SQLConnection"))
                .respond_with(rows(connections))
                .mount(&server)
                .await;
            // Anything else (the query run itself) fails loudly, so the answer carries a code that
            // proves the call went past the connection step.
            Mock::given(wiremock::matchers::any())
                .respond_with(ResponseTemplate::new(500))
                .mount(&server)
                .await;
            let iris = IrisConnection::new(
                server.uri(),
                "USER",
                "_SYSTEM",
                "SYS",
                DiscoverySource::EnvVar,
            );
            let p: gateway::GatewayQueryParams =
                serde_json::from_value(serde_json::json!({"query": "SELECT 1"})).unwrap();
            let r = gateway::handle_gateway_query(&iris, &reqwest::Client::new(), p)
                .await
                .unwrap();
            let bodies = server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .map(|r| String::from_utf8_lossy(&r.body).to_string())
                .collect();
            (payload(&r), bodies)
        }

        fn rt() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
        }

        #[test]
        fn the_only_connection_is_used_and_named() {
            rt().block_on(async {
                let (v, _) =
                    run(serde_json::json!([{"Connection_Name": "PG_ONLY", "isJDBC": true}])).await;
                assert_eq!(v["connection_defaulted"], "PG_ONLY", "{v}");
                assert_ne!(v["error_code"], "MISSING_PARAMS", "{v}");
            });
        }

        #[test]
        fn several_connections_are_listed_and_none_is_chosen() {
            rt().block_on(async {
                let (v, bodies) = run(serde_json::json!([
                {"Connection_Name": "A", "isJDBC": true}, {"Connection_Name": "B", "isJDBC": true}
            ]))
            .await;
                assert_eq!(v["error_code"], "MISSING_PARAMS", "{v}");
                assert_eq!(
                    v["available_connections"],
                    serde_json::json!(["A", "B"]),
                    "{v}"
                );
                assert_eq!(bodies.len(), 1, "only the listing ran: {bodies:?}");
            });
        }

        #[test]
        fn no_connections_says_so_and_points_at_create() {
            rt().block_on(async {
                let (v, _) = run(serde_json::json!([])).await;
                assert_eq!(v["error_code"], "MISSING_PARAMS", "{v}");
                assert!(
                    v["error"].as_str().unwrap().contains("action=create"),
                    "{v}"
                );
            });
        }
    }
}

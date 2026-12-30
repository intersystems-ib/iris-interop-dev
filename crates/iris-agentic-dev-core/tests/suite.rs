//! The integration tests, as ONE test binary.
//!
//! Every file in this directory used to be a test target of its own, so `cargo test` linked the
//! crate and all of its dependencies into a separate binary for each one, and every change to
//! `Cargo.lock` or the toolchain left a complete stale set of them in `target/`. Measured on
//! 2026-12-04, before this file existed: one developer `target/` held 65 copies of the
//! `mcp_handshake` binary and 278 GB in all. On that machine each freshly linked test binary also
//! waited over a minute before its first test ran, once per binary. One binary is linked once.
//!
//! What this changes for anyone adding or running a test:
//!
//! - **A new test file must be declared below**, in name order. `autotests = false` in Cargo.toml
//!   means cargo no longer finds `tests/*.rs` by itself, so an undeclared file is never compiled
//!   and never run, and nothing else would notice. `every_test_file_is_in_the_suite` fails while a
//!   file under `tests/` is reached by no module, no `[[test]]` and no `#[path]` include.
//! - **Each module keeps its file's name**, so a test is still `<file>::<test>`. Run one file with
//!   a filter: `cargo test --test suite -- mcp_handshake::`. A filter matches ANYWHERE in the
//!   name, so `test_e2e::` also selects `test_iris_test_e2e::…`; add
//!   `--skip test_iris_test_e2e::`, and read the `N filtered out` count to see what you ran.
//! - **Tests run one at a time.** `.cargo/config.toml` sets `RUST_TEST_THREADS=1` (an explicit
//!   `RUST_TEST_THREADS` or `--test-threads` still wins). A file used to share its process only
//!   with its own tests. Now every file shares one, and several of them set process-wide state:
//!   environment variables such as `IRIS_HOST` and `IRIS_CONTAINER`, and a `PATH` that puts a fake
//!   `docker` first. Running in parallel, another file's test, or a server it spawns, would read
//!   that state in the middle of its own run.
//! - **Change the environment only through `process_env`** (`support/process_env.rs`): hold
//!   `let _env = crate::process_env::env_snapshot();` and call `set_env` / `remove_env`. The
//!   snapshot puts every variable back when the test ends, so a change cannot reach the tests that
//!   run after it; `every_env_change_is_restored` fails on a direct `std::env::set_var`.
//!
//! `docker_discovery_e2e` is still a target of its own: see Cargo.toml.

// Helpers shared by several test files are declared once, here, and imported where they are used:
// a file that two modules each declare is compiled twice (clippy::duplicate_mod).
#[path = "support/process_env.rs"]
mod process_env;
#[path = "support/rust_source_scan.rs"]
mod rust_source_scan;
#[path = "support/scm_mock.rs"]
mod scm_mock;

mod a_bounded_answer_reports_what_it_withheld;
mod a_class_that_does_not_compile_is_rolled_back;
mod a_compile_reports_what_it_changed;
mod a_compiled_class_keeps_its_storage;
mod a_continuation_prompt_is_not_output;
mod a_defaulted_password_is_reported;
mod a_generator_failure_is_not_a_short_answer;
mod a_generator_order_error_names_dependson;
mod a_lean_payload_still_says_what_it_dropped;
mod a_line_edit_reads_back_what_iris_stored;
mod a_live_instance_refuses_writes_on_every_discovery_path;
mod a_long_suite_is_started_once;
mod a_moved_device_is_not_an_empty_output;
mod a_named_cause_outranks_the_generic_hint;
mod a_named_target_never_gets_an_invented_password;
mod a_read_is_asked_again_when_the_connection_breaks;
mod a_read_setting_cannot_be_written_back;
mod a_refused_document_is_not_a_stored_one;
mod a_refused_skills_write_is_not_a_stored_one;
mod a_reported_error_is_not_a_transport_failure;
mod a_routine_frame_is_not_a_missing_class;
mod a_routine_frame_is_resolved_against_the_instance;
mod a_setting_edit_keeps_the_xdata;
mod a_short_lived_client_ends_its_session;
mod a_skeleton_is_a_partial_view;
mod a_where_fragment_cannot_comment_out_the_query;
mod a_wrong_arch_download_verifies_before_it_fails;
mod admin_e2e_tests;
mod admin_unit_tests;
mod advertised_text_is_clean;
mod an_external_language_body_is_elided;
mod an_int_frame_maps_to_mac_on_a_live_instance;
mod an_int_line_maps_back_to_its_mac_line;
mod an_int_routine_header_is_stored_as_mac;
mod an_item_edit_keeps_the_xdata;
mod an_unanswered_write_is_not_sent_again;
mod an_unread_error_log_is_not_an_empty_one;
mod an_unreadable_menu_is_not_an_empty_menu;
mod batch_get_says_how_many_failed;
mod benchmark_binary_name;
mod check_config_reports_an_ignored_config_file;
mod cli_compile_wildcard_guards;
mod coverage_script_names;
mod credential_create_names_the_real_failure;
mod discovery_tests;
mod doc_integrity_on_live_iris;
mod doc_put_runs_the_test;
mod docs_are_not_silently_ignored;
mod each_cohort_alias_reaches_iris;
mod every_env_change_is_restored;
mod every_iris_request_says_who_sent_it;
mod every_refusal_names_a_remedy;
mod every_required_parameter_is_named_in_its_description;
mod every_test_file_is_in_the_suite;
mod execute_method_names_what_was_missing;
mod execute_redirect_hint_interop;
mod generator_sqlproc_failure;
mod global_e2e;
mod global_kill_grants;
mod global_reference_and_data;
mod global_wire_framing;
mod global_write_framing;
mod global_write_refusals;
mod hook_compiles_a_path_outside_the_project;
mod hook_document_name;
mod hook_post_edit;
mod interop_e2e_tests;
mod interop_error_prefix_is_stripped;
mod interop_unit_tests;
mod introspect_reads_only_what_was_asked_for;
mod iris_test_acts_on_its_checks;
mod iris_test_as_a_job_on_live_iris;
mod iris_test_failed_tests_record;
mod item_lookup_without_runtime_index;
mod item_not_found_names_candidates;
mod log_store_tests;
mod log_type_matches_iris;
mod lookup_empty_value_is_not_absence;
mod lookup_listing_framing;
mod manifest_tests;
mod mcp_handshake;
mod message_body_class_missing;
mod negotiated_version_shapes_the_tool_list;
mod no_literal_leaks_its_source_indentation;
mod non_ascii_output_survives_the_capture_pipe;
mod one_session_per_identity;
mod probe_refuses_a_connection_it_cannot_honour;
mod production_diff_unavailable;
mod production_item_batch_settings;
mod production_mutations_save_the_class;
mod progressive_disclosure_integration;
mod put_refuses_names;
mod readme_tool_list;
mod refusals_offer_a_next_step;
mod row_count_is_a_read;
mod rule_name_without_an_action;
mod scm_action_codes_mean_one_thing;
mod scm_checkout_finalization;
mod scm_policy_lives_in_one_table;
mod scratch_class_deleted_on_drop;
mod search_table_pins_the_document_class;
mod search_unparseable_body;
mod searches_say_when_truncated;
mod several_instances_are_routed_by_name;
mod skill_storage_guidance;
mod skills_tests;
mod source_control_is_exposed_and_gated;
mod spawn_env_is_pinned;
mod status_chain_decoded;
mod status_chain_e2e;
mod symbols_local_tests;
#[path = "integration/test_compile_cmd.rs"]
mod test_compile_cmd;
#[path = "unit/test_compile_params.rs"]
mod test_compile_params;
#[path = "unit/test_connection_fixes.rs"]
mod test_connection_fixes;
#[path = "unit/test_discovery_unit.rs"]
mod test_discovery_unit;
#[path = "unit/test_doc_params.rs"]
mod test_doc_params;
#[path = "integration/test_e2e.rs"]
mod test_e2e;
#[path = "integration/test_e2e_all_tools.rs"]
mod test_e2e_all_tools;
#[path = "unit/test_elicitation.rs"]
mod test_elicitation;
#[path = "unit/test_elicitation_sweep.rs"]
mod test_elicitation_sweep;
#[path = "unit/test_generate_unit.rs"]
mod test_generate_unit;
#[path = "unit/test_info_unit.rs"]
mod test_info_unit;
#[path = "integration/test_iris_test_e2e.rs"]
mod test_iris_test_e2e;
#[path = "unit/test_iris_test_http.rs"]
mod test_iris_test_http;
#[path = "unit/test_live_reload.rs"]
mod test_live_reload;
#[path = "integration/test_live_reload_e2e.rs"]
mod test_live_reload_e2e;
#[path = "integration/test_mcp_iris.rs"]
mod test_mcp_iris;
#[path = "integration/test_retry.rs"]
mod test_retry;
#[path = "integration/test_scm.rs"]
mod test_scm;
#[path = "unit/test_scm_escaping.rs"]
mod test_scm_escaping;
#[path = "unit/test_scm_unit.rs"]
mod test_scm_unit;
#[path = "unit/test_search_unit.rs"]
mod test_search_unit;
#[path = "unit/test_skills_unit.rs"]
mod test_skills_unit;
#[path = "unit/test_sql_safety.rs"]
mod test_sql_safety;
#[path = "integration/test_sql_safety_e2e.rs"]
mod test_sql_safety_e2e;
#[path = "unit/test_sql_translate.rs"]
mod test_sql_translate;
#[path = "integration/test_sql_translate_e2e.rs"]
mod test_sql_translate_e2e;
#[path = "unit/test_tools_fixes.rs"]
mod test_tools_fixes;
#[path = "unit/test_toolset.rs"]
mod test_toolset;
#[path = "unit/test_workspace_config.rs"]
mod test_workspace_config;
mod the_cli_compile_writes_where_the_file_says;
mod the_file_outranks_the_environment;
mod tools_excluded_is_classified;
mod transport_e2e;
mod upstream_surface_gate;
mod vscode_config_tests;
mod workflows_are_reachable;

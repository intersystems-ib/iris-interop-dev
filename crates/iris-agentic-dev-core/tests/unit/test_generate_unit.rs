// Unit tests for generate.rs — pure functions and constants.
// No IRIS connection, no network required.

use iris_agentic_dev_core::generate::{
    extract_class_name, validate_cls_syntax, GENERATE_CLASS_SYSTEM, GENERATE_TEST_SYSTEM,
    RETRY_TEMPLATE,
};

// ── validate_cls_syntax ──────────────────────────────────────────────────────

#[test]
fn test_validate_cls_syntax_valid_class() {
    let cls = "Class MyApp.Foo { ClassMethod Run() { } }";
    assert!(
        validate_cls_syntax(cls),
        "valid class should pass syntax check"
    );
}

#[test]
fn test_validate_cls_syntax_empty_fails() {
    assert!(!validate_cls_syntax(""), "empty string should fail");
}

#[test]
fn test_validate_cls_syntax_not_a_class() {
    assert!(
        !validate_cls_syntax("function foo() { return 1; }"),
        "non-ObjectScript should fail — missing 'Class '"
    );
}

#[test]
fn test_validate_cls_syntax_minimal_class() {
    assert!(
        validate_cls_syntax("Class Foo { }"),
        "minimal Class {{}} should pass"
    );
}

#[test]
fn test_validate_cls_syntax_missing_class_keyword() {
    // Has braces but no Class keyword
    assert!(
        !validate_cls_syntax("{ something }"),
        "no Class keyword fails"
    );
}

#[test]
fn test_validate_cls_syntax_unbalanced_open_brace() {
    // Extra open brace means counts don't match
    assert!(
        !validate_cls_syntax("Class Foo { Method Bar() { }"),
        "unbalanced braces should fail"
    );
}

#[test]
fn test_validate_cls_syntax_unbalanced_close_brace() {
    assert!(
        !validate_cls_syntax("Class Foo { } }"),
        "extra close brace should fail"
    );
}

#[test]
fn test_validate_cls_syntax_class_keyword_case_sensitive() {
    // "class" lowercase should fail — ObjectScript uses "Class"
    assert!(
        !validate_cls_syntax("class Foo { }"),
        "lowercase 'class' should fail"
    );
}

#[test]
fn test_validate_cls_syntax_multiline_valid() {
    let cls = "Class MyApp.Patient Extends %Persistent {\n\nProperty Name As %String;\n\n}";
    assert!(validate_cls_syntax(cls), "multiline class should pass");
}

#[test]
fn test_validate_cls_syntax_with_extends() {
    let cls = "Class MyApp.Foo Extends %RegisteredObject { ClassMethod Test() { Quit 1 } }";
    assert!(validate_cls_syntax(cls));
}

#[test]
fn test_validate_cls_syntax_nested_braces_balanced() {
    let cls = "Class Foo { ClassMethod Bar() { if 1 { do something } } }";
    assert!(
        validate_cls_syntax(cls),
        "balanced nested braces should pass"
    );
}

#[test]
fn test_validate_cls_syntax_no_braces() {
    assert!(
        !validate_cls_syntax("Class Foo"),
        "Class with no braces should fail"
    );
}

// ── extract_class_name (additional cases beyond test_tools_fixes.rs) ─────────

#[test]
fn test_extract_class_name_with_extends() {
    assert_eq!(
        extract_class_name("Class Ens.Director Extends %RegisteredObject { }"),
        Some("Ens.Director".to_string())
    );
}

#[test]
fn test_extract_class_name_multiline() {
    let cls = "/// Some doc\nClass MyPkg.MyClass [\n  ClassType = persistent\n] {\n}";
    assert_eq!(extract_class_name(cls), Some("MyPkg.MyClass".to_string()));
}

#[test]
fn test_extract_class_name_deep_package() {
    assert_eq!(
        extract_class_name("Class A.B.C.D { }"),
        Some("A.B.C.D".to_string())
    );
}

#[test]
fn test_extract_class_name_single_segment() {
    assert_eq!(extract_class_name("Class Foo { }"), Some("Foo".to_string()));
}

#[test]
fn test_extract_class_name_no_class_line() {
    assert_eq!(extract_class_name("// just a comment\n{ }"), None);
}

#[test]
fn test_extract_class_name_leading_whitespace() {
    assert_eq!(
        extract_class_name("  Class MyApp.Foo { }"),
        Some("MyApp.Foo".to_string())
    );
}

#[test]
fn test_extract_class_name_invalid_special_chars() {
    assert_eq!(extract_class_name("Class <Bad> {}"), None);
}

#[test]
fn test_extract_class_name_numeric_first_char() {
    // Class names starting with a digit are invalid ObjectScript
    assert_eq!(extract_class_name("Class 1Bad.Foo {}"), None);
}

#[test]
fn test_extract_class_name_hyphen_in_name() {
    // Hyphens are not valid in ObjectScript class names
    assert_eq!(extract_class_name("Class My-App.Foo {}"), None);
}

// ── Constants ────────────────────────────────────────────────────────────────

#[test]
fn test_generate_class_system_not_empty() {
    assert!(
        !GENERATE_CLASS_SYSTEM.is_empty(),
        "GENERATE_CLASS_SYSTEM must not be empty"
    );
    assert!(
        GENERATE_CLASS_SYSTEM.len() > 50,
        "GENERATE_CLASS_SYSTEM must be substantial (len={})",
        GENERATE_CLASS_SYSTEM.len()
    );
}

#[test]
fn test_generate_class_system_mentions_objectscript() {
    assert!(
        GENERATE_CLASS_SYSTEM.contains("ObjectScript") || GENERATE_CLASS_SYSTEM.contains("IRIS"),
        "system prompt should mention ObjectScript or IRIS"
    );
}

#[test]
fn test_generate_class_system_mentions_class_format() {
    assert!(
        GENERATE_CLASS_SYSTEM.contains("Class"),
        "class system prompt should mention Class keyword"
    );
}

#[test]
fn test_generate_test_system_not_empty() {
    assert!(
        !GENERATE_TEST_SYSTEM.is_empty(),
        "GENERATE_TEST_SYSTEM must not be empty"
    );
    assert!(
        GENERATE_TEST_SYSTEM.len() > 50,
        "GENERATE_TEST_SYSTEM must be substantial (len={})",
        GENERATE_TEST_SYSTEM.len()
    );
}

#[test]
fn test_generate_test_system_mentions_unittest() {
    assert!(
        GENERATE_TEST_SYSTEM.contains("UnitTest") || GENERATE_TEST_SYSTEM.contains("TestCase"),
        "test system prompt should mention UnitTest or TestCase"
    );
}

#[test]
fn test_retry_template_not_empty() {
    assert!(
        !RETRY_TEMPLATE.is_empty(),
        "RETRY_TEMPLATE must not be empty"
    );
}

#[test]
fn test_retry_template_contains_errors_placeholder() {
    assert!(
        RETRY_TEMPLATE.contains("{errors}"),
        "RETRY_TEMPLATE must contain {{errors}} placeholder"
    );
}

// ── LlmClient::from_env ──────────────────────────────────────────────────────

// #95: this was FOUR `#[test]`s — `test_llm_client_from_env_none_when_model_unset`,
// `..._none_when_api_key_unset`, `..._some_when_both_set` and
// `..._anthropic_key_accepted` — and they RACED, the same defect as #91.
// `IRIS_GENERATE_CLASS_MODEL`, `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` are
// process-global; cargo runs all four on parallel threads in this one binary.
//
// Found by running the widened gate three times rather than once — the first two runs
// were green. Reproduced afterwards at 2 of 40 raw-binary runs, failing at what was
// :283 with "should return Some when model and ANTHROPIC_API_KEY are set": the
// `remove_var("IRIS_GENERATE_CLASS_MODEL")` in the model-unset test lands between the
// anthropic test's `set_var` and its `LlmClient::from_env()` read, so `from_env` sees no
// model and correctly returns None. Every ordering of the four has a losing interleaving.
//
// The low rate is the point: at 5% this would have read as an unrelated infrastructure
// blip for months. Merging into one sequential function gives the binary exactly ONE
// env-var timeline. No assertion is lost; each phase is labelled so a future red says
// which one failed.
#[test]
fn llm_client_from_env_gate() {
    let _env = crate::process_env::env_snapshot();
    use iris_agentic_dev_core::generate::LlmClient;

    // ── phase 1: no model -> None, whatever the keys say ─────────────────────
    crate::process_env::remove_env("IRIS_GENERATE_CLASS_MODEL");
    crate::process_env::set_env("OPENAI_API_KEY", "sk-test-key");
    assert!(
        LlmClient::from_env().is_none(),
        "phase 1 (was test_llm_client_from_env_none_when_model_unset): should be None when \
         IRIS_GENERATE_CLASS_MODEL is unset, even with a key present"
    );

    // ── phase 2: model but no key -> None ────────────────────────────────────
    crate::process_env::set_env("IRIS_GENERATE_CLASS_MODEL", "gpt-4o");
    crate::process_env::remove_env("OPENAI_API_KEY");
    crate::process_env::remove_env("ANTHROPIC_API_KEY");
    assert!(
        LlmClient::from_env().is_none(),
        "phase 2 (was test_llm_client_from_env_none_when_api_key_unset): should be None when \
         both OPENAI_API_KEY and ANTHROPIC_API_KEY are unset"
    );

    // ── phase 3: model + OpenAI key -> Some ──────────────────────────────────
    crate::process_env::set_env("OPENAI_API_KEY", "sk-test-key");
    assert!(
        LlmClient::from_env().is_some(),
        "phase 3 (was test_llm_client_from_env_some_when_both_set): should return Some when \
         model and OPENAI_API_KEY are set"
    );

    // ── phase 4: model + Anthropic key, no OpenAI key -> Some ────────────────
    crate::process_env::set_env("IRIS_GENERATE_CLASS_MODEL", "claude-3-5-sonnet-20241022");
    crate::process_env::remove_env("OPENAI_API_KEY");
    crate::process_env::set_env("ANTHROPIC_API_KEY", "sk-ant-test-key");
    assert!(
        LlmClient::from_env().is_some(),
        "phase 4 (was test_llm_client_from_env_anthropic_key_accepted): should return Some \
         when model and ANTHROPIC_API_KEY are set"
    );

    // Leave the process as we found it for anything that runs after us.
    crate::process_env::remove_env("IRIS_GENERATE_CLASS_MODEL");
    crate::process_env::remove_env("OPENAI_API_KEY");
    crate::process_env::remove_env("ANTHROPIC_API_KEY");
}

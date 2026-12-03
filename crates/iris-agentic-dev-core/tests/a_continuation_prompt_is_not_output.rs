//! #466: piping multi-line code to `iris session` with a block still open makes the terminal print
//! CONTINUATION prompts — `USER 1S1>`, the namespace, a space, then a stack/level counter — and
//! `strip_iris_banner` only knew the bare `USER>` form, because `is_bare_prompt_line` rejected any
//! token with a space. Those lines leaked into the tool result.
//!
//! The repair is two-sided, and the second side is the one that matters: relaxing a predicate that
//! decides which lines of REAL output disappear is the inverse of the usual defect — a silent loss
//! instead of a silent invention. So this file pins both directions.
//!
//! What is recognised (inferred from upstream's fixture, not measured on IRIS — the shapes with
//! `TL` and `d` are IRIS's documented transaction-level and debug-level prompt decorations):
//!
//! | shape | example |
//! |---|---|
//! | continuation, only AFTER a plain prompt was seen | `USER 1S1>`, `USER 2d0>`, `%SYS 1S3>` |
//! | transaction level prefix, either form | `TL1:USER>`, `TL2:USER 1S1>` |
//!
//! What is NOT: anything with content after the `>`, two spaces, a missing digit either side of
//! the letter, extra words, or a continuation shape on a stream in which no plain prompt has
//! appeared (output that never went through `iris session` has no prompts to strip).
//!
//! Known limit, stated rather than hidden: after a plain prompt, a genuine output line that is
//! exactly `<WORD> <n>S<m>>` is indistinguishable from a prompt and is stripped.

use iris_agentic_dev_core::iris::connection::strip_iris_banner;

#[test]
fn continuation_prompts_are_stripped() {
    let raw = "USER>\nUSER 1S1>\nUSER 2S1>\nOK|ready\nUSER 3S1>\nUSER>\n";
    assert_eq!(strip_iris_banner(raw), "OK|ready");
}

#[test]
fn level_and_transaction_decorations_are_stripped() {
    for prompt in [
        "USER 2d0>",
        "%SYS 1S3>",
        "APP_2 12S10>",
        "TL1:USER>",
        "TL2:USER 1S1>",
    ] {
        let raw = format!("USER>\n{prompt}\nkept line\nUSER>\n");
        let got = strip_iris_banner(&raw);
        assert_eq!(got, "kept line", "{prompt:?} was not stripped: {got:?}");
    }
}

/// Lines that LOOK like the prompt but are output. Each is preceded by a plain prompt so the
/// continuation rule is armed — only the shape can save them.
#[test]
fn real_output_resembling_a_prompt_is_kept() {
    for line in [
        "USER 1S1> hello",
        "USER 1S1>>",
        "USER 1S>",
        "USER S1>",
        "USER 1 S1>",
        "USER  1S1>",
        "USER 1Q1>",
        "a b 1S1>",
        "<USER 1S1>",
        "x 1S1> 2S2>",
        "5 > 3",
        "TL:USER>",
        "TLx:USER>",
    ] {
        let raw = format!("USER>\n{line}\nUSER>\n");
        let got = strip_iris_banner(&raw);
        assert_eq!(got, line, "real output {line:?} was altered: {got:?}");
    }
}

/// With no plain prompt anywhere, the stream did not come through `iris session`, so a line of
/// continuation shape is data.
#[test]
fn a_continuation_shape_with_no_prompt_before_it_is_kept() {
    let raw = "USER 1S1>\nOK|ready";
    assert_eq!(strip_iris_banner(raw), raw);
}

/// Positive control for the tests above: the pre-existing behaviour is unchanged.
#[test]
fn plain_prompts_and_banner_still_go() {
    let raw = "IRIS for UNIX 2026.1\nUSER>\nanswer\n%SYS>\nUSER>\n";
    assert_eq!(strip_iris_banner(raw), "answer");
}

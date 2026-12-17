//! #623: specific hints for compile errors that have a specific, cheap explanation.
//!
//! Each of these came back from the classroom cohort with only the generic COMPILE_ERROR text
//! ("fix the first error — later ones are cascades"), and none of them is a cascade. The error
//! texts below were measured on IRIS 2026.1 (iid-e2e), not copied from the issue:
//!
//! * #5373 `Class 'IidScratch.NotYetWritten', used by 'IidScratch.HintA:Make:ReturnType', does not
//!   exist` — a class whose method returns a type nobody has written yet.
//! * #5477 `Keyword signature error in IidScratch.HintB:Method:SendRequest, keyword 'ClassMethod'
//!   must be '1'` — a `Method SendRequest` in a subclass of `%UnitTest.TestProduction`, where
//!   `SendRequest` is a ClassMethod.
//! * #5564 `Storage reference: 'P1' used in 'P2' is already registered for use by 'P3'` — the
//!   message template, read from `$SYSTEM.Status.Error(5564,…)`. Not reproduced live: in the
//!   cohort the named class did not exist and the identical retry succeeded, 3 times of 3.
//!
//! Pure: no request, so the same text is produced on the `iris_compile` and `iris_doc put` paths.

/// The hint for the first compile error, when its code has one.
pub fn compile_code_hint(first_error: &str) -> Option<String> {
    if first_error.contains("#5373") {
        let missing = quoted_after(first_error, "Class '").unwrap_or("<the class named first>");
        let user = quoted_after(first_error, "used by '");
        return Some(format!(
            "#5373 is not a cascade: class {missing} does not exist in this namespace{}. If you \
             are writing a test first (TDD red phase), the test cannot compile while it refers to \
             a class that is not written yet — type the helper as %RegisteredObject (or leave the \
             return type off) until the class exists, or create an empty stub class first. \
             Otherwise check the spelling and the namespace of {missing}.",
            user.map(|u| format!(", and {u} refers to it"))
                .unwrap_or_default()
        ));
    }
    if first_error.contains("#5477") {
        let member = between(first_error, "Keyword signature error in ", ", keyword");
        let keyword = quoted_after(first_error, "keyword '");
        let value = quoted_after(first_error, "must be '");
        if let (Some(keyword), Some(value)) = (keyword, value) {
            let what = member.map(|m| format!("{m} ")).unwrap_or_default();
            let specific = if keyword == "ClassMethod" && value == "1" {
                " The superclass declares this method as a ClassMethod, so it cannot be \
                 overridden as an instance Method: declare yours `ClassMethod` too, or give it a \
                 name of its own."
            } else if keyword == "ClassMethod" && value == "0" {
                " The superclass declares this method as an instance Method, so it cannot be \
                 overridden as a ClassMethod: declare yours `Method`, or give it a name of its own."
            } else {
                ""
            };
            return Some(format!(
                "#5477 is not a cascade: {what}overrides a superclass member and changes its \
                 '{keyword}' keyword, which an override must keep as '{value}'.{specific}"
            ));
        }
        return None;
    }
    if first_error.contains("#5564") {
        let owner = quoted_after(first_error, "already registered for use by '")?;
        let global = quoted_after(first_error, "Storage reference: '");
        return Some(format!(
            "#5564: the storage global{} is registered to {owner}. If {owner} no longer exists \
             (check with iris_symbols or docs_introspect), the registration is stale — left \
             behind by a deleted class — and the identical compile retried once succeeded in \
             every case observed. If {owner} does exist, two classes share that global: give \
             this class its own DataLocation/IndexLocation, or a different class name.",
            global.map(|g| format!(" {g}")).unwrap_or_default()
        ));
    }
    None
}

/// The text up to the next `'` after `open`.
fn quoted_after<'a>(s: &'a str, open: &str) -> Option<&'a str> {
    between(s, open, "'")
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let from = s.find(open)? + open.len();
    let len = s[from..].find(close)?;
    let text = s[from..from + len].trim();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::compile_code_hint;

    /// Verbatim `status.errors[0].error` texts from IRIS 2026.1 (iid-e2e), CRLF and all.
    const E5373: &str = "ERROR #5373: Class 'IidScratch.NotYetWritten', used by \
        'IidScratch.HintA:Make:ReturnType', does not exist\r\n  > ERROR #5030: An error occurred \
        while compiling class 'IidScratch.HintA'";
    const E5477: &str = "ERROR #5477: Keyword signature error in \
        IidScratch.HintB:Method:SendRequest, keyword 'ClassMethod' must be '1'\r\n  > ERROR #5030: \
        An error occurred while compiling class 'IidScratch.HintB'";
    /// The message template with the cohort's values put in.
    const E5564: &str =
        "ERROR #5564: Storage reference: '^Ens.MessageBodyI(\"Pkg.MSG.Req\")' used \
        in 'Pkg.MSG.Req.cls' is already registered for use by 'Pkg.MSG.Old.cls'";

    #[test]
    fn a_missing_class_names_the_class_and_the_tdd_way_out() {
        let h = compile_code_hint(E5373).expect("#5373 must get its own hint");
        assert!(h.contains("IidScratch.NotYetWritten does not exist"), "{h}");
        assert!(
            h.contains("IidScratch.HintA:Make:ReturnType refers to it"),
            "{h}"
        );
        assert!(h.contains("%RegisteredObject") && h.contains("stub"), "{h}");
        assert!(h.contains("not a cascade"), "{h}");
    }

    #[test]
    fn a_classmethod_overridden_as_a_method_says_which_way_round() {
        let h = compile_code_hint(E5477).expect("#5477 must get its own hint");
        assert!(h.contains("IidScratch.HintB:Method:SendRequest"), "{h}");
        assert!(h.contains("declare yours `ClassMethod` too"), "{h}");
        // The opposite direction gets the opposite advice, not the same sentence.
        let opposite = E5477.replace("must be '1'", "must be '0'");
        let h0 = compile_code_hint(&opposite).unwrap();
        assert!(h0.contains("declare yours `Method`"), "{h0}");
        assert!(!h0.contains("`ClassMethod` too"), "{h0}");
        // Another keyword: the general sentence, with no ClassMethod advice.
        let other = E5477.replace("'ClassMethod' must be '1'", "'Final' must be '0'");
        let hf = compile_code_hint(&other).unwrap();
        assert!(
            hf.contains("'Final' keyword") && hf.contains("as '0'"),
            "{hf}"
        );
        assert!(!hf.contains("declare yours"), "{hf}");
    }

    #[test]
    fn a_storage_registration_names_its_owner_and_does_not_assert_it_is_stale() {
        let h = compile_code_hint(E5564).expect("#5564 must get its own hint");
        assert!(h.contains("registered to Pkg.MSG.Old.cls"), "{h}");
        assert!(h.contains("^Ens.MessageBodyI(\"Pkg.MSG.Req\")"), "{h}");
        // Both readings, because the hint has not checked which one this is.
        assert!(h.contains("If Pkg.MSG.Old.cls no longer exists"), "{h}");
        assert!(h.contains("If Pkg.MSG.Old.cls does exist"), "{h}");
    }

    #[test]
    fn other_errors_keep_the_generic_hint() {
        for other in [
            "ERROR #5559: The class definition for class 'X' has non-matching {} or () characters",
            "ERROR #5030: An error occurred while compiling class 'X'",
            "",
        ] {
            assert_eq!(compile_code_hint(other), None, "{other}");
        }
        // A recognised code whose message lost its parts gets nothing rather than a broken
        // sentence.
        assert_eq!(compile_code_hint("ERROR #5564: something else"), None);
    }
}

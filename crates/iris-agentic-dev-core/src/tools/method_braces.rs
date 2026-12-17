//! #577: refuse a line edit that takes a balanced ObjectScript method body to an unbalanced one.
//!
//! Measured on IRIS 2026.1 (see `line_edit::Readback`): a method body whose braces IRIS parses as
//! unbalanced is stored in the server's own layout — indentation dropped, `} ElseIf` turned into
//! `}ElseIf` — on lines the edit never sent. A line-edit SEQUENCE passes through such a state whenever
//! an opening brace and its closing one go in separate calls. The read-back reports the damage after
//! the fact; this check stops the edit that would cause it, before anything is written.
//!
//! Only a TRANSITION is refused: a body that was already unbalanced before the edit — or that this
//! counter misreads, say braces inside `&sql(...)` or `&html<...>` — is left alone, so a wrong count
//! cannot block an edit that changes nothing about it.

/// One method body in a class's UDL text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodBraces {
    pub name: String,
    /// 1-based line of the member header.
    pub header_line: usize,
    /// `{` minus `}` over the body, outside strings and comments.
    pub excess: i64,
    /// A `}` closed more than had been opened at some point in the body.
    pub went_negative: bool,
}

impl MethodBraces {
    pub fn balanced(&self) -> bool {
        self.excess == 0 && !self.went_negative
    }
}

const METHOD_KEYWORDS: &[&str] = &["ClassMethod", "Method", "ClientMethod", "Trigger"];
const OTHER_MEMBER_KEYWORDS: &[&str] = &[
    "Property",
    "Parameter",
    "Index",
    "ForeignKey",
    "Projection",
    "Query",
    "Relationship",
    "Storage",
    "XData",
];

/// The keyword a member header starts with. Members start at column 0 in UDL; an indented line is
/// body text, so a body line `Method` (a variable) is not a header.
fn member_keyword<'k>(line: &str, keywords: &[&'k str]) -> Option<&'k str> {
    keywords.iter().copied().find(|k| {
        line.strip_prefix(k)
            .is_some_and(|rest| rest.starts_with([' ', '\t']))
    })
}

fn is_member_start(line: &str) -> bool {
    member_keyword(line, METHOD_KEYWORDS).is_some()
        || member_keyword(line, OTHER_MEMBER_KEYWORDS).is_some()
        || line.starts_with("///")
}

/// The member name after the keyword: up to `(`, whitespace or `[`. Quoted names keep their quotes.
fn member_name(header: &str, keyword: &str) -> String {
    let rest = header[keyword.len()..].trim_start();
    if let Some(q) = rest.strip_prefix('"') {
        return format!("\"{}\"", q.split('"').next().unwrap_or(""));
    }
    rest.split(['(', ' ', '\t', '['])
        .next()
        .unwrap_or("")
        .to_string()
}

/// A body in a language other than ObjectScript is not counted: Python's `{` and `}` are dict and
/// set literals, and IRIS does not re-lay them out.
///
/// Only the `[ … ]` keyword list is read, so a method NAMED `GetLanguage` is not mistaken for one.
fn is_objectscript(header: &str) -> bool {
    let h = header.to_ascii_lowercase();
    let Some(kw) = h.rfind('[').map(|i| &h[i..]) else {
        return true;
    };
    match kw.find("language") {
        None => true,
        Some(i) => {
            let v = kw[i + "language".len()..]
                .trim_start()
                .trim_start_matches('=')
                .trim_start();
            v.starts_with("objectscript") || v.starts_with("cache")
        }
    }
}

/// `{` minus `}` on one line of ObjectScript, outside strings and comments, carrying a `/* */`
/// comment across lines in `in_block`. Returns (net, lowest running depth relative to the start).
fn line_braces(line: &str, in_block: &mut bool) -> (i64, i64) {
    let b = line.as_bytes();
    let (mut net, mut low) = (0i64, 0i64);
    let mut i = 0;
    let mut in_str = false;
    while i < b.len() {
        let c = b[i];
        if *in_block {
            if c == b'*' && b.get(i + 1) == Some(&b'/') {
                *in_block = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if in_str {
            if c == b'"' {
                if b.get(i + 1) == Some(&b'"') {
                    i += 2; // "" is an escaped quote inside a string
                    continue;
                }
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => in_str = true,
            b';' => break, // `;`, `#;` and `##;` comment to end of line
            b'/' if b.get(i + 1) == Some(&b'/') => break,
            b'/' if b.get(i + 1) == Some(&b'*') => {
                *in_block = true;
                i += 2;
                continue;
            }
            b'{' => net += 1,
            b'}' => {
                net -= 1;
                low = low.min(net);
            }
            _ => {}
        }
        i += 1;
    }
    (net, low)
}

/// Every ObjectScript method body in `lines` (a class's UDL text) and how its braces stand.
///
/// A body runs from the line after the header's `{` line to the LAST column-0 `}` before the next
/// member (or the class's own closing `}`). Taking the last one is deliberate: a damaged body can hold
/// a column-0 `}` of its own (the issue's line 273), and the method's closing brace still comes after.
pub fn method_braces(lines: &[String]) -> Vec<MethodBraces> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let header = lines[i].as_str();
        let Some(kw) = member_keyword(header, METHOD_KEYWORDS) else {
            i += 1;
            continue;
        };
        let header_line = i + 1;
        let name = member_name(header, kw);
        // The header may wrap; its body opens at the first column-0 `{` line.
        let Some(open) = (i + 1..lines.len()).find(|&j| lines[j].trim_end() == "{") else {
            break;
        };
        // The next member, or the end of the text (the class's `}` is the last column-0 `}`).
        let next = (open + 1..lines.len())
            .find(|&j| is_member_start(&lines[j]))
            .unwrap_or(lines.len());
        let mut close = (open + 1..next).rev().find(|&j| lines[j].trim_end() == "}");
        if next == lines.len() {
            // Last member: the final column-0 `}` is the CLASS's; the method's is the one before.
            close = close.and_then(|c| (open + 1..c).rev().find(|&j| lines[j].trim_end() == "}"));
        }
        if is_objectscript(header) {
            let body_end = close.unwrap_or(next);
            let (mut excess, mut low, mut in_block) = (0i64, 0i64, false);
            for l in &lines[open + 1..body_end] {
                let (n, lo) = line_braces(l, &mut in_block);
                low = low.min(excess + lo);
                excess += n;
            }
            out.push(MethodBraces {
                name,
                header_line,
                // A body with no closing `}` line is short of one.
                excess: if close.is_none() { excess + 1 } else { excess },
                went_negative: low < 0,
            });
        }
        i = close.map(|c| c + 1).unwrap_or(next).max(i + 1);
    }
    out
}

/// The methods that are balanced in `before` (or absent from it) and unbalanced in `after`.
pub fn newly_unbalanced(before: &[String], after: &[String]) -> Vec<MethodBraces> {
    let was = method_braces(before);
    method_braces(after)
        .into_iter()
        .filter(|m| !m.balanced())
        .filter(|m| {
            was.iter()
                .find(|w| w.name.eq_ignore_ascii_case(&m.name))
                .is_none_or(|w| w.balanced())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    const CLASS: &str = "Class A.B Extends %RegisteredObject\n{\n\n/// doc\nClassMethod Run(x As %Integer) As %Status\n{\n    If x {\n        Write \"}\"\n    } ElseIf x=2 {\n        // a } in a comment\n        Write 1 ; and { here\n    }\n    Quit $$$OK\n}\n\nMethod Py() [ Language = python ]\n{\n    d = {1: 2\n}\n\nProperty P As %String;\n\n}\n";

    #[test]
    fn a_class_as_written_is_balanced_and_python_is_not_counted() {
        let m = method_braces(&l(CLASS));
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m[0].name, "Run");
        assert_eq!(m[0].header_line, 5);
        assert!(m[0].balanced(), "{m:?}");
    }

    #[test]
    fn only_the_keyword_list_names_the_language() {
        assert!(is_objectscript("ClassMethod GetLanguage() As %String"));
        assert!(is_objectscript(
            "ClassMethod X() [ Language = objectscript ]"
        ));
        assert!(!is_objectscript("ClassMethod X() [ Language = python ]"));
        assert!(!is_objectscript(
            "Method X() [ CodeMode = code, Language = tsql ]"
        ));
    }

    #[test]
    fn deleting_a_closing_brace_is_a_transition() {
        let before = l(CLASS);
        let mut after = before.clone();
        after.remove(11); // "    }" closing the ElseIf
        let n = newly_unbalanced(&before, &after);
        assert_eq!(n.len(), 1, "{n:?}");
        assert_eq!((n[0].name.as_str(), n[0].excess), ("Run", 1));
    }

    #[test]
    fn an_already_unbalanced_body_is_not_refused() {
        let mut before = l(CLASS);
        before.remove(11);
        let mut after = before.clone();
        after.insert(12, "    Write 2".into());
        assert!(newly_unbalanced(&before, &after).is_empty());
    }

    #[test]
    fn braces_in_strings_comments_and_block_comments_do_not_count() {
        let mut b = false;
        assert_eq!(line_braces(r#"Write "{""}" "#, &mut b), (0, 0));
        assert_eq!(line_braces("Set x=1 // {", &mut b), (0, 0));
        assert_eq!(line_braces("Set x=1 ; {", &mut b), (0, 0));
        assert_eq!(line_braces("Set x=1 #; {", &mut b), (0, 0));
        assert_eq!(line_braces("/* { */ If 1 {", &mut b), (1, 0));
        assert_eq!(line_braces("/* {", &mut b), (0, 0));
        assert!(b, "a block comment carries over");
        assert_eq!(line_braces("} still comment */ }", &mut b), (-1, -1));
    }

    #[test]
    fn a_new_unbalanced_method_is_refused_and_a_new_balanced_one_is_not() {
        let before = l(CLASS);
        let mut after = before.clone();
        let at = after
            .iter()
            .position(|x| x.starts_with("Property"))
            .unwrap();
        for (k, line) in ["ClassMethod New()", "{", "    If 1 {", "}", ""]
            .iter()
            .enumerate()
        {
            after.insert(at + k, line.to_string());
        }
        let n = newly_unbalanced(&before, &after);
        assert_eq!(
            n.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["New"]
        );
        let mut ok = before.clone();
        for (k, line) in ["ClassMethod New()", "{", "    If 1 { }", "}", ""]
            .iter()
            .enumerate()
        {
            ok.insert(at + k, line.to_string());
        }
        assert!(newly_unbalanced(&before, &ok).is_empty());
    }

    #[test]
    fn the_last_method_is_measured_against_its_own_brace_not_the_classes() {
        let text = l("Class A.B\n{\n\nClassMethod Z()\n{\n    If 1 {\n    }\n}\n\n}\n");
        let m = method_braces(&text);
        assert!(m[0].balanced(), "{m:?}");
        let mut cut = text.clone();
        cut.remove(6); // the If's "    }"
        assert_eq!(
            method_braces(&cut)[0].excess,
            1,
            "{:?}",
            method_braces(&cut)
        );
    }
}

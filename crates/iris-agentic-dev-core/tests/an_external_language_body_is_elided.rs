//! A skeleton elides an EXTERNAL-language body too: a `[ Language = python ]` method and a
//! ClientMethod. Grammar 2.x holds their braces in an `external_method` child rather than directly
//! under the member, and with the 1.x walk no such body came out while the ObjectScript ones did:
//! the skeleton kept Python and JavaScript source and counted nothing for it. The ObjectScript
//! method is the control: it is elided under both grammars, so a pass here is about the external
//! bodies, not about the skeleton working at all.

use iris_agentic_dev_core::tools::doc_shape::{skeleton, Skeletonized, SKELETON_MARKER};

const CLASS: &str = r#"Class Demo.Langs Extends %RegisteredObject
{

Method Py(x As %Integer) As %Integer [ Language = python ]
{
    return x + 4242
}

ClientMethod onload() [ Language = javascript ]
{
    return "client-body-7171";
}

ClassMethod Os() As %Status
{
    Set ^DemoOs = 9191
    Quit $$$OK
}

}
"#;

#[test]
fn a_python_method_and_a_clientmethod_lose_their_bodies() {
    let Skeletonized::Elided {
        content, bodies, ..
    } = skeleton(CLASS)
    else {
        panic!(
            "a class with three bodies must be elided: {:?}",
            skeleton(CLASS)
        );
    };
    assert_eq!(
        bodies, 3,
        "all three bodies, the external ones included:\n{content}"
    );
    for body in ["4242", "client-body-7171", "9191"] {
        assert!(
            !content.contains(body),
            "the body holding {body} must be elided:\n{content}"
        );
    }
    assert_eq!(
        content.matches(SKELETON_MARKER).count(),
        4,
        "the banner and one marker per elided body:\n{content}"
    );
    // The signatures stay: a skeleton is the API surface.
    for sig in [
        "Method Py(",
        "ClientMethod onload()",
        "ClassMethod Os()",
        "Language = python",
    ] {
        assert!(content.contains(sig), "{sig} must survive:\n{content}");
    }
}

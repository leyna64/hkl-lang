use hklc::parser::parse;
use hklc::resolve::resolve;

/// The warnings in the body of a function, after asserting there are no errors.
fn warnings(body: &str) -> Vec<String> {
    let src = format!("void f() {{ mut int a = 0; int b = 1; int c = 2; {body} }}");
    let diags = resolve(&parse(&src).unwrap());
    let errors: Vec<&str> = diags.iter().filter(|d| !d.is_warning).map(|d| d.msg.as_str()).collect();
    assert!(errors.is_empty(), "unexpected errors: {errors:#?}");
    diags.into_iter().map(|d| d.msg).collect()
}

#[test]
fn assigning_to_a_copy_warns() {
    for body in [
        "mode copy { a = b + c; }",
        "mode borrow { mode copy { a = b + c; } }",
        "(copy a) = b + c;",
        "(deep a) = 1;",
        "mode copy (a) { a += 1; }",
    ] {
        let found = warnings(body);
        assert!(found.len() == 1 && found[0].contains("assigns to a copy"), "{body}: {found:#?}");
    }
}

#[test]
fn assigning_to_the_variable_itself_does_not_warn() {
    for body in [
        "a = b + c;",
        "mode borrow (a) { mode copy (b, c) { a = b + c; } }",
        "mode copy { (borrow a) = b + c; }",
        "mode copy (b, c) { a = b; }",
    ] {
        assert!(warnings(body).is_empty(), "{body}");
    }
}

#[test]
fn warnings_render_as_warnings() {
    let src = "void f() { mut int a = 0; (copy a) = 1; }";
    let diags = resolve(&parse(src).unwrap());
    assert!(diags[0].render("test.hkl", src).starts_with("test.hkl:1:28: warning: "));
}

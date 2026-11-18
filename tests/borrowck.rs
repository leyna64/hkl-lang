//! The borrow checker: programs that use memory wrongly must be rejected, and
//! programs that use it rightly must not be.

use hklc::driver;

/// The program with the imports nearly every test needs, added after it so that
/// positions in the program stay the same.
fn with_std(source: &str) -> String {
    format!("{source}
import std::io; import std::list; import std::string;")
}

/// The messages of all errors in a program.
fn errors(source: &str) -> Vec<String> {
    let full = with_std(source);
    match driver::check(&full) {
        Ok(_) => Vec::new(),
        Err(diags) => diags.into_iter().filter(|d| !d.is_warning).map(|d| d.msg).collect(),
    }
}

/// Asserts that a program has exactly one error, containing `text`.
fn one_error(source: &str, text: &str) {
    let found = errors(source);
    assert!(found.len() == 1 && found[0].contains(text), "expected one error containing {text:?}, got {found:#?}\nin: {source}");
}

fn ok(source: &str) {
    let found = errors(source);
    assert!(found.is_empty(), "expected no errors, got {found:#?}\nin: {source}");
}

const DECLS: &str = "
type Res { int id; }
extend Res with Drop { void drop(borrow self) { } }
type Point { int x; int y; }
void take(move Res r) { }
void look(ref Res r) { }
void change(borrow Res r) { r.id += 1; }
void both(borrow Res a, ref Res b) { }
void two(ref Res a, ref Res b) { }
void swap_ids(borrow Res a, borrow Res b) { }
int id_of(ref Res r) { return r.id; }
";

/// Wraps statements in a function body.
fn body(code: &str) -> String {
    format!("{DECLS} void f(copy bool flag) {{ {code} }}")
}

// ----- moves -----

#[test]
fn a_moved_value_cannot_be_used() {
    one_error(&body("Res a = new Res(1); take(move a); look(ref a);"), "`a` was moved away");
    one_error(&body("Res a = new Res(1); Res b = move a; int n = copy a.id;"), "`a` was moved away");
    one_error(&body("Res a = new Res(1); take(move a); take(move a);"), "`a` was moved away");
    one_error(&body("int d = 3; int e = move d; int f = d + 1;"), "`d` was moved away");
    ok(&body("Res a = new Res(1); look(ref a); look(ref a); take(move a);"));
}

#[test]
fn giving_a_new_value_makes_a_variable_usable_again() {
    ok(&body("mut Res a = new Res(1); take(move a); a = new Res(2); look(ref a);"));
}

#[test]
fn a_move_on_one_path_counts() {
    one_error(&body("Res a = new Res(1); if flag { take(move a); } look(ref a);"), "`a` may have been moved away");
    ok(&body("Res a = new Res(1); if flag { take(move a); } else { take(move a); }"));
    one_error(&body("Res a = new Res(1); if flag { take(move a); } else { take(move a); } look(ref a);"), "`a` was moved away");
    // A path that leaves the function does not count.
    ok(&body("Res a = new Res(1); if flag { take(move a); return; } look(ref a);"));
    one_error(
        &body("Res a = new Res(1); switch by flag { true => { take(move a); } false => { } } look(ref a);"),
        "`a` may have been moved away",
    );
}

#[test]
fn a_move_inside_a_loop_is_missed_in_the_next_round() {
    one_error(&body("Res a = new Res(1); for (int i in 0..3) { take(move a); }"), "`a` may have been moved away");
    one_error(&body("Res a = new Res(1); while flag { take(move a); }"), "`a` may have been moved away");
    ok(&body("for (int i in 0..3) { Res a = new Res(copy i); take(move a); }"));
    ok(&body("mut Res a = new Res(1); for (int i in 0..3) { take(move a); a = new Res(copy i); }"));
    ok(&body("Res a = new Res(1); for (int i in 0..3) { take(move a); break; }"));
    one_error(&body("Res a = new Res(1); for (int i in 0..3) { if flag { take(move a); break; } } look(ref a);"), "`a` may have been moved away");
}

#[test]
fn only_whole_variables_are_moved() {
    let decls = format!("{DECLS} type Pair {{ Res first; Res second; }}");
    one_error(
        &format!("{decls} void f() {{ Pair p = new Pair(new Res(1), new Res(2)); take(move p.first); }}"),
        "only a whole variable can be moved, not a part of `p`",
    );
    // A part that can be copied may be taken with `move`: nothing is lost.
    ok(&format!("{DECLS} void f() {{ Point p = new Point(1, 2); int x = move p.x; int y = copy p.y; }}"));
    one_error(
        &format!("{decls} void f(ref List<Res> all) {{ for (Res each in ref all) {{ take(move each); }} }}"),
        "`each` is only a view",
    );
    one_error(
        &format!("{decls} enum Holder {{ Res Full, Empty }} void f(ref Holder h) {{ switch by h {{ Holder::Full r => {{ take(move r); }} Holder::Empty => {{ }} }} }}"),
        "cannot be taken out of a reference",
    );
}

// ----- values that are not there yet -----

#[test]
fn a_variable_needs_a_value_before_it_is_used() {
    one_error(&body("int x; int y = x + 1;"), "`x` is used here, but it may not have a value yet");
    one_error(&body("int x; if flag { x = 1; } int y = copy x;"), "may not have a value yet");
    ok(&body("int x; if flag { x = 1; } else { x = 2; } int y = copy x;"));
    ok(&body("int x; x = 5; int y = x + 1;"));
}

// ----- borrows -----

#[test]
fn one_call_cannot_change_and_read_the_same_variable() {
    one_error(&body("mut Res a = new Res(1); both(borrow a, ref a);"), "`a` is used twice in one call");
    one_error(&body("mut Res a = new Res(1); swap_ids(borrow a, borrow a);"), "`a` is used twice in one call");
    ok(&body("mut Res a = new Res(1); two(ref a, ref a);"));
    ok(&body("mut Res a = new Res(1); mut Res b = new Res(2); both(borrow a, ref b); swap_ids(borrow a, borrow b);"));
    // The argument is computed before the borrow starts.
    ok(&body("mut Res a = new Res(1); mut List<int> xs = new List<int>(); (borrow xs).push((ref xs).len()); (borrow xs).push(id_of(ref a));"));
}

#[test]
fn a_view_of_a_string_blocks_changes_to_it() {
    one_error(
        "void f() { mut String s = new String(\"a\"); str view = (ref s).as_str(); (borrow s).push_str(\"b\"); println(ref view); }",
        "`s` cannot be borrowed for changing: `view` still refers to it",
    );
    one_error(
        "void f() { mut String s = new String(\"a\"); (borrow s).push_str((ref s).as_str()); }",
        "`s` is used twice in one call",
    );
    // After the last use of the view the string is free again.
    ok("void f() { mut String s = new String(\"a\"); str view = (ref s).as_str(); println(ref view); (borrow s).push_str(\"b\"); }");
    one_error(
        "void f() { String s = new String(\"a\"); str view = (ref s).as_str(); String t = move s; println(ref view); }",
        "`s` cannot be moved: `view` still refers to it",
    );
}

#[test]
fn a_reference_blocks_changes_until_its_last_use() {
    one_error(
        &body("mut Res a = new Res(1); ref Res r = ref a; a.id = 5; look(ref r);"),
        "`a` cannot be changed here: `r` still refers to it",
    );
    one_error(
        &body("mut Res a = new Res(1); ref Res r = ref a; change(borrow a); look(ref r);"),
        "`a` cannot be borrowed for changing: `r` still refers to it",
    );
    one_error(
        &body("mut Res a = new Res(1); ref Res r = ref a; a = new Res(2); look(ref r);"),
        "`a` cannot be changed here",
    );
    ok(&body("mut Res a = new Res(1); ref Res r = ref a; look(ref r); a.id = 5; change(borrow a);"));
    ok(&body("mut Res a = new Res(1); ref Res r = ref a; ref Res s = ref a; look(ref r); look(ref s);"));
}

#[test]
fn a_borrow_shuts_out_every_other_use() {
    one_error(
        &body("mut Res a = new Res(1); borrow Res b = borrow a; look(ref a); change(borrow b);"),
        "`a` cannot be used here: `b` has borrowed it for changing",
    );
    one_error(
        &body("mut Res a = new Res(1); borrow Res b = borrow a; borrow Res c = borrow a; change(borrow b); change(borrow c);"),
        "`a` cannot be borrowed for changing: `b` still refers to it",
    );
    ok(&body("mut Res a = new Res(1); borrow Res b = borrow a; change(borrow b); look(ref a);"));
}

#[test]
fn a_loop_keeps_its_collection_borrowed() {
    one_error(
        "void f() { mut List<int> xs = new List<int>(); (borrow xs).push(1); for (int x in ref xs) { (borrow xs).push(copy x); } }",
        "`xs` cannot be borrowed for changing",
    );
    ok("void f() { mut List<int> xs = new List<int>(); mut List<int> ys = new List<int>(); for (int x in ref xs) { (borrow ys).push(copy x); } (borrow xs).push(1); }");
    one_error(
        "void f() { mut int[3] xs = [1, 2, 3]; for (int x in ref xs) { xs[0] = copy x; } }",
        "`xs` cannot be changed here",
    );
}

#[test]
fn a_switch_arm_keeps_its_value_borrowed() {
    let decls = "enum Holder { int Full, Empty } ";
    one_error(
        &format!("{decls} void f() {{ mut Holder h = Holder::Full(1); switch by h {{ Holder::Full n => {{ h = Holder::Empty; print_int(copy n); }} Holder::Empty => {{ }} }} }}"),
        "`h` cannot be changed here: `n` still refers to it",
    );
    ok(&format!("{decls} void f() {{ mut Holder h = Holder::Full(1); switch by h {{ Holder::Full n => {{ print_int(copy n); h = Holder::Empty; }} Holder::Empty => {{ }} }} }}"));
}

// ----- references that outlive their value -----

#[test]
fn a_reference_to_a_local_cannot_be_returned() {
    one_error(&format!("{DECLS} ref Res f() {{ Res a = new Res(1); return a; }}"), "returns a reference to `a`");
    one_error(&format!("{DECLS} ref Res f() {{ Res a = new Res(1); ref Res r = ref a; return r; }}"), "returns a reference to `a`");
    one_error(&format!("{DECLS} ref Res f(move Res a) {{ return a; }}"), "returns a reference to `a`");
    one_error("str f() { String s = new String(\"a\"); return (ref s).as_str(); }", "returns a reference to `s`");
    one_error("int[] f() { int[3] xs = [1, 2, 3]; return xs[0..2]; }", "returns a reference to `xs`");
    // What the caller handed in may be handed back.
    ok(&format!("{DECLS} ref Res f(ref Res a, ref Res b, copy bool first) {{ if first {{ return a; }} return b; }}"));
    ok(&format!("{DECLS} ref int f(ref Res a) {{ return a.id; }}"));
    ok("str f(ref str text) { return text[0..1]; } str g(ref String s) { return (ref s).as_str(); } str h() { return \"fixed\"; }");
    ok("type Wrap { String text; } extend Wrap { str text(ref self) { return (ref self.text).as_str(); } ref String inner(ref self) { return self.text; } }");
}

#[test]
fn a_reference_cannot_be_kept_longer_than_its_value() {
    let decls = format!("{DECLS} type Holder {{ ref Res inside; }}");
    one_error(
        &format!("{decls} Holder f() {{ Res a = new Res(1); Holder h = new Holder(ref a); return h; }}"),
        "returns a reference to `a`",
    );
    one_error(
        &format!("{decls} void f() {{ mut Res a = new Res(1); Holder h = new Holder(ref a); a.id = 2; look(ref h.inside); }}"),
        "`a` cannot be changed here: `h` still refers to it",
    );
    ok(&format!("{decls} Holder f(ref Res a) {{ return new Holder(ref a); }}"));
    one_error(
        "void f() { mut List<str> names = new List<str>(); { String s = new String(\"a\"); (borrow names).push((ref s).as_str()); } }",
        "`names` would keep a reference to `s`",
    );
    ok("void f() { String s = new String(\"a\"); mut List<str> names = new List<str>(); (borrow names).push((ref s).as_str()); (borrow names).push(\"fixed\"); }");
}

// ----- things that must keep working -----

#[test]
fn ordinary_programs_pass() {
    ok(&body("mut Res a = new Res(1); change(borrow a); look(ref a); change(borrow a); take(move a);"));
    ok(&body("mut int total = 0; for (int i in 0..10) { if i == 3 { continue; } total += i; } int done = copy total;"));
    ok(&body("mut Point p = new Point(1, 2); p.x = p.y + 1; Point q = copy p; p.y = copy q.x;"));
    ok(&body("mode ref { Res a = new Res(1); look(a); two(a, a); }"));
    ok(&body("mut Res a = new Res(1); mode borrow (a) { change(a); change(a); } take(move a);"));
    ok("int f(ref List<int> xs) { mut int sum = 0; for (int x in ref xs) { sum += x; } return sum + xs[0]; }");
    ok("String f(ref str a, ref str b) { mut String out = new String(a[0..1]); (borrow out).push_str(ref b); return out; }");
    ok("int? first(ref List<int> xs) { if (ref xs).is_empty() { return none; } return copy xs[0]; }");
}

#[test]
fn raw_pointers_are_not_tracked() {
    ok("extern \"C\" { ptr<int> grab(); } void f() { unsafe { ptr<int> p = grab(); p[0] = 1; int a = move p[0]; int b = move p[0]; *p = a + b; } }");
}

#[test]
fn a_value_that_owns_something_stays_behind_its_reference() {
    one_error(&format!("{DECLS} void f(ref Res a) {{ take(move a); }}"), "a `Res` cannot be taken out of a reference");
    one_error(&format!("{DECLS} void f(ref Res a) {{ Res mine = move a; }}"), "cannot be taken out of a reference");
    one_error(&format!("{DECLS} Res f(ref Res a) {{ return a; }}"), "cannot be taken out of a reference");
    one_error("void f(ref List<int> xs) { List<int> mine = move xs; }", "a `List<int>` cannot be taken out of a reference");
    // A value that owns nothing is simply copied out.
    ok(&format!("{DECLS} Point f(ref Point p) {{ Point mine = move p; return p; }}"));
    ok("List<int> f(ref List<int> xs) { return deep xs; }");
    // The same holds for a generic value, checked where the function is used.
    one_error(
        &format!("{DECLS} T out<T>(ref T value) {{ return value; }} void f(ref Res a) {{ Res b = out(ref a); }}"),
        "`out` copies its `T`, but a `Res` owns a resource",
    );
}

#[test]
fn a_reference_to_a_temporary_cannot_be_returned() {
    one_error(&format!("{DECLS} ref Res f() {{ return new Res(1); }}"), "returns a reference to a temporary value");
    one_error(&format!("{DECLS} Res make() {{ return new Res(1); }} ref Res f() {{ return make(); }}"), "returns a reference to a temporary value");
    ok(&format!("{DECLS} ref Res same(ref Res a) {{ return a; }} ref Res f(ref Res a) {{ return same(ref a); }}"));
}

#[test]
fn harder_cases() {
    // A reference made before a loop and used inside it lasts for the whole loop.
    one_error(
        &body("mut Res a = new Res(1); ref Res r = ref a; for (int i in 0..3) { change(borrow a); look(ref r); }"),
        "`a` cannot be borrowed for changing: `r` still refers to it",
    );
    // A reference into a list keeps the list from growing.
    one_error(
        "void f() { mut List<int> xs = new List<int>(); (borrow xs).push(1); ref int first = ref xs[0]; (borrow xs).push(2); print_int(copy first); }",
        "`xs` cannot be borrowed for changing: `first` still refers to it",
    );
    // The result of a function refers to its reference arguments.
    let pick = format!("{DECLS} ref Res pick(ref Res a, ref Res b) {{ return a; }}");
    one_error(
        &format!("{pick} void f() {{ Res x = new Res(1); Res y = new Res(2); ref Res p = pick(ref x, ref y); take(move y); look(ref p); }}"),
        "`y` cannot be moved: `p` still refers to it",
    );
    ok(&format!("{pick} void f() {{ Res x = new Res(1); Res y = new Res(2); ref Res p = pick(ref x, ref y); look(ref p); take(move x); }}"));
    // A value moved in the condition of a loop is missed when the condition runs again.
    one_error(
        &format!("{DECLS} bool gone(move Res r) {{ return true; }} void f() {{ Res a = new Res(1); while gone(move a) {{ }} }}"),
        "`a` may have been moved away",
    );
    // A value that holds a reference cannot be given a shorter-lived one.
    one_error(
        &format!("{DECLS} type Holder {{ ref Res inside; }} void f() {{ Res o = new Res(0); mut Holder h = new Holder(ref o); {{ Res a = new Res(1); h = new Holder(ref a); }} look(ref h.inside); }}"),
        "`h` would keep a reference to `a`",
    );
    // `mode` blocks are checked like the modes they stand for.
    one_error(&body("mut Res a = new Res(1); mode borrow (a) { both(a, ref a); }"), "`a` is used twice in one call");
}

#[test]
fn nothing_may_refer_to_a_temporary_after_its_statement() {
    let decls = format!("{DECLS} Res make() {{ return new Res(1); }} String text() {{ return new String(\"a\"); }}");
    // Declaring a variable keeps the temporary for the rest of the block.
    ok(&format!("{decls} void f() {{ ref Res r = ref make(); look(ref r); str view = (ref text()).as_str(); println(ref view); }}"));
    ok(&format!("{decls} void f() {{ println((ref text()).as_str()); println(text().as_str()); look(ref make()); }}"));
    one_error(
        &format!("{decls} void f() {{ mut List<str> names = new List<str>(); (borrow names).push((ref text()).as_str()); }}"),
        "`names` would keep a reference to a temporary value",
    );
    one_error(
        &format!("{decls} void f() {{ mut List<str> names = new List<str>(); (borrow names).push(text().as_str()); }}"),
        "`names` would keep a reference to a temporary value",
    );
    one_error(
        &format!("{decls} void f() {{ mut str view = \"x\"; view = (ref text()).as_str(); println(ref view); }}"),
        "`view` would keep a reference to a temporary value",
    );
    one_error(&format!("{decls} str f() {{ return (ref text()).as_str(); }}"), "returns a reference to a temporary value");
    one_error(
        &format!("{decls} void f() {{ str view = {{ (ref text()).as_str(); }}; println(ref view); }}"),
        "refers to a temporary value, which is gone at the end of its statement",
    );
    one_error(
        &format!("{decls} void f(copy bool b) {{ str view = switch by b {{ true => (ref text()).as_str(), false => \"no\", }}; println(ref view); }}"),
        "refers to a temporary value",
    );
}

#[test]
fn checking_a_value_with_a_question_mark_takes_it() {
    let decls = format!("{DECLS} Res? maybe() {{ return new Res(1); }} int? number() {{ return 1; }}");
    one_error(
        &format!("{decls} Res? f() {{ Res? found = maybe(); Res a = found?; Res b = found?; return none; }}"),
        "`found` was moved away",
    );
    ok(&format!("{decls} Res? f() {{ Res? found = maybe(); Res a = found?; return move a; }}"));
    // A value that can be copied stays usable.
    ok(&format!("{decls} int? f() {{ int? n = number(); int a = n?; int b = n?; return a + b; }}"));
}

#[test]
fn a_variable_used_as_a_value_is_handed_on() {
    // The value of a block, an arm or a `return` moves the variable it names.
    one_error(&body("Res a = new Res(1); Res b = new Res(2); Res picked = if flag { a; } else { b; }; look(ref a);"), "`a` may have been moved away");
    one_error(
        &body("Res a = new Res(1); Res picked = switch by flag { true => a, false => new Res(2), }; look(ref a);"),
        "`a` may have been moved away",
    );
    ok(&body("Res a = new Res(1); Res b = new Res(2); Res picked = if flag { a; } else { b; }; look(ref picked);"));
    // A value that can be copied stays.
    ok(&body("int a = 1; int b = 2; int picked = if flag { a; } else { b; }; int again = a + b + picked;"));
    // A statement whose value nobody uses takes nothing.
    ok(&body("Res a = new Res(1); if flag { a; } look(ref a);"));
    one_error(
        &format!("{DECLS} type Pair {{ Res first; Res second; }} Res f(move Pair p) {{ return p.first; }}"),
        "only a whole variable can be moved, not a part of `p`",
    );
    one_error(
        &format!("{DECLS} Res f(ref List<Res> all) {{ for (Res each in ref all) {{ return each; }} return new Res(0); }}"),
        "`each` is only a view",
    );
    ok(&format!("{DECLS} Res f(move Res a) {{ return a; }} int g(ref Point p) {{ return p.x; }}"));
}

// ----- parts of a value -----

#[test]
fn borrows_are_kept_per_field() {
    let decls = "type Pair { Res a; Res b; int n; } type Team { List<Res> members; Res lead; }
        extend Team {
            void rename(borrow self) { ref Res lead = ref self.lead; (borrow self.members).push(new Res(id_of(ref lead))); look(ref lead); }
        }";
    let bad = "extend Team { void broken(borrow self) { ref Res first = ref self.members[0]; (borrow self.members).push(new Res(1)); look(ref first); } }";
    // Two fields of one value can be borrowed side by side.
    ok(&format!("{DECLS} {decls} void f(move Pair p) {{ mut Pair q = move p; borrow Res x = borrow q.a; ref Res y = ref q.b; change(borrow x); look(ref y); q.n = 3; change(borrow x); }}"));
    ok(&format!("{DECLS} {decls} void f() {{ mut Pair q = new Pair(new Res(1), new Res(2), 0); both(borrow q.a, ref q.b); swap_ids(borrow q.a, borrow q.b); }}"));
    ok(&format!("{DECLS} {decls} void f() {{ mut (Res, Res) t = (new Res(1), new Res(2)); borrow Res x = borrow t.0; look(ref t.1); change(borrow x); }}"));
    // The same field, or the whole value, is still in the way.
    let errors_of = |code: &str| errors(&format!("{DECLS} {decls} void f() {{ mut Pair q = new Pair(new Res(1), new Res(2), 0); {code} }}"));
    let found = errors_of("borrow Res x = borrow q.a; look(ref q.a); change(borrow x);");
    assert!(found.iter().any(|e| e.contains("`q` cannot be used here: `x` has borrowed it for changing")), "{found:#?}");
    let found = errors_of("borrow Res x = borrow q.a; Pair moved = move q; change(borrow x);");
    assert!(found.iter().any(|e| e.contains("`q` cannot be moved: `x` still refers to it")), "{found:#?}");
    let found = errors_of("ref Res x = ref q.a; q.a = new Res(5); look(ref x);");
    assert!(found.iter().any(|e| e.contains("`q` cannot be changed here: `x` still refers to it")), "{found:#?}");
    let found = errors_of("ref Res x = ref q.a; borrow Pair whole = borrow q; look(ref x); change(borrow whole.b);");
    assert!(found.iter().any(|e| e.contains("`q` cannot be borrowed for changing: `x` still refers to it")), "{found:#?}");
    let found = errors_of("swap_ids(borrow q.a, borrow q.a);");
    assert!(found.iter().any(|e| e.contains("`q` is used twice in one call, and one of the uses changes it")), "{found:#?}");
    // The fields of `self` count the same way; elements of one list do not.
    ok(&format!("{DECLS} {decls}"));
    let found = errors(&format!("{DECLS} {decls} {bad}"));
    assert_eq!(found.len(), 1, "{found:#?}");
    assert!(found[0].contains("cannot be borrowed for changing: `first` still refers to it"), "{found:#?}");
}

mod support;
use support::{PY_SUM, SUM, SUM_REWRITTEN, sum_renamed};
use twin::extract::{Function, extract, is_source};

fn names(file: &str, text: &str) -> Vec<String> {
    extract(file, text).into_iter().map(|function| function.name).collect()
}

fn first(file: &str, text: &str) -> Function {
    extract(file, text).into_iter().next().expect("a function")
}

fn same(file: &str, a: &str, b: &str) -> bool {
    first(file, a).exact_key == first(file, b).exact_key
}

#[test]
fn finds_every_kind_of_javascript_function() {
    let body = "{ const a = x + 1; const b = a * 2; return a + b; }";
    let text = format!(
        "export function one(x: number) {body}
        const two = (x: number) => {body};
        class C {{ three(x: number) {body}  four = (x: number) => {body}; }}
        const five = memo((x: number) => {body});
        const o = {{ six(x: number) {body}, seven: (x: number) => {body} }};
        export default function (x: number) {body}
        const notAFunction = {{ a: 1, b: 2, c: 3, d: 4, e: 5, f: 6 }};
        const notOneEither = [1, 2, 3].map((x: number) => {body});"
    );
    assert_eq!(names("a.tsx", &text), ["one", "two", "three", "four", "five", "six", "seven", "default"]);
}

#[test]
fn finds_python_functions_methods_and_inner_functions() {
    let text = format!("@cached\nasync {PY_SUM}\nclass C:\n    def method(self, a, b):\n        def inner(c, d):\n            return [c + d + a, c * d * b]\n        return inner(a, b) + inner(b, a)\n");
    assert_eq!(names("a.py", &text), ["total_of", "method", "inner"]);
}

#[test]
fn says_where_a_function_is() {
    let function = first("a.ts", &format!("\n\n{SUM}"));
    assert_eq!((function.line, function.end_line), (3, 7));
    let function = first("a.py", &format!("import x\n\n{PY_SUM}"));
    assert_eq!((function.line, function.end_line), (3, 7));
}

#[test]
fn leaves_out_trivial_functions_generated_files_and_other_languages() {
    assert!(names("a.ts", "const id = (x: number) => x;").is_empty());
    assert!(names("a.ts", &format!("// @generated\n{SUM}")).is_empty());
    assert!(is_source("a.py") && is_source("a.mjs") && !is_source("a.d.ts") && !is_source("a.md") && !is_source("Makefile"));
}

#[test]
fn text_that_is_not_ascii_or_does_not_parse_is_no_problem() {
    let long = format!("// {}\n{SUM}", "é".repeat(400));
    assert_eq!(names("a.ts", &long), ["totalOf"]);
    extract("a.ts", "export function broken( {{{ `${");
    extract("a.py", "def broken(:\n  x = '");
}

#[test]
fn name_comments_quotes_and_formatting_do_not_change_the_exact_key() {
    assert!(same("a.ts", SUM, &sum_renamed()));
    assert!(same("a.ts", SUM, &SUM.replace('\n', " ").replace("export ", "")));
    let call = |quote: &str, comma: &str| format!("function f(a: string) {{ return send({{ a, kind: {quote}x{quote}, at: Date.now(){comma} }}); }}");
    assert!(same("a.ts", &call("\"", ""), &call("'", ",")));
    let commented = PY_SUM.replace("total_of", "add").replace("    total = 0", "    \"\"\"Adds them up.\"\"\"\n\n    total = 0  # start");
    assert!(same("a.py", PY_SUM, &commented));
    let call = |quote: &str| format!("def f(a, b):\n    return send({{{quote}a{quote}: a, {quote}b{quote}: b}})\n");
    assert!(same("a.py", &call("'"), &call("\"")));
}

#[test]
fn behaviour_changes_the_exact_key() {
    for (from, to) in [("+=", "-="), ("total = 0", "total = 1"), (".amount;", ".price;")] {
        assert!(!same("a.ts", SUM, &SUM.replace(from, to)), "{from} -> {to}");
    }
    assert!(!same("a.ts", SUM, SUM_REWRITTEN));
    let text = |quote: &str| format!("def f(a, b):\n    return a.join([b, {quote}x{{a}}{quote}, {quote}y{quote}])\n");
    assert!(!same("a.py", &text("'"), &text("'").replace("'x", "f'x")), "an f-string is not a string");
}

#[test]
fn python_indentation_changes_the_exact_key() {
    let inside = "def f(a, b):\n    for x in a:\n        b.append(x)\n        b.sort()\n    return b\n";
    let outside = "def f(a, b):\n    for x in a:\n        b.append(x)\n    b.sort()\n    return b\n";
    assert!(!same("a.py", inside, outside));
}

#[test]
fn a_recursive_function_keeps_its_key_when_renamed() {
    let walk = "function walk(n: Node): number { if (!n.next) return 1; return 1 + walk(n.next); }";
    assert!(same("a.ts", walk, &walk.replace("walk", "depth")));
}

#[test]
fn marks_functions_a_framework_or_the_language_wants_there() {
    let entry = |file: &str, text: &str| first(file, text).entry;
    assert!(entry("src/app/x/route.ts", &SUM.replace("totalOf", "GET")));
    assert!(!entry("src/lib/router.ts", SUM));
    assert!(entry("shop/migrations/0002_x.py", PY_SUM));
    assert!(entry("api.py", &format!("@app.get(\"/x\")\n{PY_SUM}")));
    assert!(entry("a.py", &PY_SUM.replace("total_of", "__call__")));
    assert!(!entry("a.py", &format!("@cached\n{PY_SUM}")));
    let nested = "export function Page() { const go = (a: number, b: number) => { save(a, b); close(a); return a + b; }; return go(1, 2); }";
    assert_eq!(extract("src/app/page.tsx", nested).iter().map(|f| f.entry).collect::<Vec<_>>(), [true, false]);
}

#[test]
fn marks_test_code() {
    for file in ["tests/support/x.ts", "src/x.test.ts", "src/__tests__/x.tsx"] {
        assert!(first(file, SUM).test, "{file}");
    }
    for file in ["shop/tests.py", "test_shop.py", "shop_test.py", "conftest.py"] {
        assert!(first(file, PY_SUM).test, "{file}");
    }
    assert!(!first("src/latest/contest.ts", SUM).test);
}

#[test]
fn a_comment_right_above_allows_a_copy() {
    for text in [format!("// twin: allow the kit ships its own\n{SUM}"), format!("/* twin: allow it */\n{SUM_REWRITTEN}")] {
        assert!(first("a.ts", &text).allowed, "{text}");
    }
    assert!(first("a.py", &format!("# twin: allow it\n@cached\n{PY_SUM}")).allowed);
    assert!(!first("a.ts", SUM).allowed);
    let second = extract("a.ts", &format!("// twin: allow it\n{SUM}\n{}", sum_renamed())).pop().unwrap();
    assert!(!second.allowed, "only the function below the comment");
}

#[test]
fn marks_functions_inside_another_one() {
    let nested = |file: &str, text: &str| extract(file, text).iter().map(|f| (f.name.clone(), f.nested)).collect::<Vec<_>>();
    let body = "{ const a = x + 1; const b = a * 2; return a + b; }";
    let text = format!("export const Panel = memo((y: number) => {{ const toggle = (x: number) => {body}; return toggle(y); }}); class C {{ method(x: number) {body} }}");
    assert_eq!(nested("a.tsx", &text), [("Panel".into(), false), ("toggle".into(), true), ("method".into(), false)]);
    let text = "class C:\n    def method(self, a, b):\n        def inner(c, d):\n            return [c + d + a, c * d * b]\n        return inner(a, b) + inner(b, a)\n";
    assert_eq!(nested("a.py", text), [("method".into(), false), ("inner".into(), true)]);
}

use super::{ALLOW, Found, Parsed, Token};
use tree_sitter::{Node, Parser};

/// Decorators such as `@app.get("/x")` hand the function to a web framework.
const ROUTES: [&str; 8] = [".get(", ".post(", ".put(", ".patch(", ".delete(", ".route(", ".websocket(", ".api_route("];

pub fn parse(file: &str, text: &str) -> Parsed {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_python::LANGUAGE.into()).expect("the bundled Python grammar fits this tree-sitter");
    let mut out = Parsed { functions: vec![], tokens: vec![], allows: vec![] };
    if let Some(tree) = parser.parse(text, None) {
        let migration = file.split('/').any(|part| matches!(part, "migrations" | "alembic"));
        walk(tree.root_node(), text, migration, &mut out);
    }
    out
}

fn walk(node: Node, text: &str, migration: bool, out: &mut Parsed) {
    let raw = &text[node.byte_range()];
    let mut push = |start: usize, text: &str| out.tokens.push(Token { start, text: text.to_string() });
    match node.kind() {
        "comment" => {
            if raw.contains(ALLOW) {
                out.allows.push(node.end_byte());
            }
            return;
        }
        "function_definition" => {
            if let Some(name) = node.child_by_field_name("name") {
                let name = &text[name.byte_range()];
                let dunder = name.starts_with("__") && name.ends_with("__");
                out.functions.push(Found { name: name.to_string(), start: node.start_byte(), end: node.end_byte(), entry: migration || dunder || is_route(node, text), nested: is_nested(node) });
            }
        }
        // `'a'`, `"a"` and `"""a"""` are one spelling; a prefix such as `f` stays.
        "string_start" | "string_end" => return push(node.start_byte(), &format!("{}\"", raw.trim_matches(['\'', '"']).to_lowercase())),
        _ if node.child_count() == 0 => {
            if !raw.trim().is_empty() {
                push(node.start_byte(), raw);
            }
            return;
        }
        _ => {}
    }
    // Indentation carries meaning in Python, so blocks and statements leave marks of their own.
    let block = node.kind() == "block";
    if block {
        push(node.start_byte(), "<block>");
    }
    let mut cursor = node.walk();
    let mut first = true;
    for child in node.children(&mut cursor) {
        if block && child.kind() != "comment" {
            if std::mem::take(&mut first) && is_docstring(child) {
                continue;
            }
            out.tokens.push(Token { start: child.start_byte(), text: "<line>".to_string() });
        }
        walk(child, text, migration, out);
    }
    if block {
        out.tokens.push(Token { start: node.end_byte(), text: "</block>".to_string() });
    }
}

fn is_docstring(statement: Node) -> bool {
    statement.kind() == "string" || (statement.kind() == "expression_statement" && statement.child_count() == 1 && statement.child(0).is_some_and(|child| child.kind() == "string"))
}

fn is_route(function: Node, text: &str) -> bool {
    let Some(parent) = function.parent().filter(|parent| parent.kind() == "decorated_definition") else { return false };
    let decorators = &text[parent.start_byte()..function.start_byte()];
    ROUTES.iter().any(|route| decorators.contains(route))
}

fn is_nested(function: Node) -> bool {
    std::iter::successors(function.parent(), Node::parent).any(|outer| outer.kind() == "function_definition")
}

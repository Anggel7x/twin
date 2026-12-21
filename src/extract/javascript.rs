use super::{ALLOW, Found, Parsed, Token};
use oxc_allocator::Allocator;
use oxc_ast::ast::*;
use oxc_ast_visit::{Visit, walk};
use oxc_parser::{Kind, Parser, config::TokensParserConfig};
use oxc_span::{GetSpan, SourceType, Span};
use oxc_syntax::scope::ScopeFlags;

/// Next.js looks these files up by name and calls what they export.
const ENTRY_FILES: [&str; 9] = ["page", "layout", "loading", "error", "global-error", "not-found", "template", "default", "route"];

pub fn parse(file: &str, text: &str) -> Parsed {
    let allocator = Allocator::default();
    // Plain .js files may hold JSX.
    let kind = if file.ends_with("js") { SourceType::jsx() } else { SourceType::from_path(file).unwrap_or_else(|_| SourceType::ts()) };
    let parsed = Parser::new(&allocator, text, kind).with_config(TokensParserConfig).parse();
    let name = file.rsplit('/').next().unwrap_or(file);
    let mut finder = Finder {
        text,
        entry_file: name.split_once('.').is_some_and(|(stem, extension)| ENTRY_FILES.contains(&stem) && !extension.contains('.')),
        depth: 0,
        found: vec![],
    };
    finder.visit_program(&parsed.program);
    Parsed {
        functions: finder.found,
        tokens: parsed.tokens.iter().filter_map(|token| spell(token.kind(), token.span(), text)).collect(),
        allows: parsed.program.comments.iter().filter(|c| slice(text, c.span).contains(ALLOW)).map(|c| c.span.end as usize).collect(),
    }
}

fn spell(kind: Kind, span: Span, text: &str) -> Option<Token> {
    let raw = slice(text, span);
    let text = match kind {
        Kind::Eof => return None,
        Kind::Str if raw.len() >= 2 => format!("\"{}\"", &raw[1..raw.len() - 1]),
        Kind::JSXText => raw.split_whitespace().collect::<Vec<_>>().join(" "),
        _ => raw.to_string(),
    };
    (!text.is_empty()).then_some(Token { start: span.start as usize, text })
}

fn slice(text: &str, span: Span) -> &str {
    &text[span.start as usize..span.end as usize]
}

struct Finder<'t> {
    text: &'t str,
    entry_file: bool,
    /// How many functions we are inside of.
    depth: usize,
    found: Vec<Found>,
}

impl Finder<'_> {
    fn add(&mut self, name: &str, span: Span) {
        self.found.push(Found { name: name.to_string(), start: span.start as usize, end: span.end as usize, entry: self.entry_file && self.depth == 0, nested: self.depth > 0 });
    }
}

impl<'a> Visit<'a> for Finder<'_> {
    fn visit_function(&mut self, function: &Function<'a>, flags: ScopeFlags) {
        if function.r#type == FunctionType::FunctionDeclaration && function.body.is_some() {
            self.add(function.id.as_ref().map_or("default", |id| id.name.as_str()), function.span);
        }
        self.depth += 1;
        walk::walk_function(self, function, flags);
        self.depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, function: &ArrowFunctionExpression<'a>) {
        self.depth += 1;
        walk::walk_arrow_function_expression(self, function);
        self.depth -= 1;
    }

    fn visit_variable_declarator(&mut self, variable: &VariableDeclarator<'a>) {
        if variable.init.as_ref().is_some_and(holds_function)
            && let Some(name) = variable.id.get_identifier_name()
        {
            self.add(&name, variable.span);
        }
        walk::walk_variable_declarator(self, variable);
    }

    fn visit_method_definition(&mut self, method: &MethodDefinition<'a>) {
        if method.value.body.is_some() {
            self.add(slice(self.text, method.key.span()), method.span);
        }
        walk::walk_method_definition(self, method);
    }

    fn visit_object_property(&mut self, property: &ObjectProperty<'a>) {
        if holds_function(&property.value) {
            self.add(slice(self.text, property.key.span()), property.span);
        }
        walk::walk_object_property(self, property);
    }

    fn visit_object_method_property(&mut self, method: &ObjectMethodProperty<'a>) {
        self.add(slice(self.text, method.key.span()), method.span);
        walk::walk_object_method_property(self, method);
    }

    fn visit_property_definition(&mut self, property: &PropertyDefinition<'a>) {
        if property.value.as_ref().is_some_and(holds_function) {
            self.add(slice(self.text, property.key.span()), property.span);
        }
        walk::walk_property_definition(self, property);
    }
}

/// A function, or one handed to a wrapper such as `memo(...)` or `cache(...)`.
fn holds_function(value: &Expression) -> bool {
    match value {
        Expression::ArrowFunctionExpression(_) | Expression::FunctionExpression(_) => true,
        // Not `list.map(...)`, which gives a value.
        Expression::CallExpression(call) if is_wrapper(&call.callee) => {
            matches!(call.arguments.first(), Some(Argument::ArrowFunctionExpression(_) | Argument::FunctionExpression(_)))
        }
        _ => false,
    }
}

fn is_wrapper(callee: &Expression) -> bool {
    match callee {
        Expression::Identifier(_) => true,
        Expression::StaticMemberExpression(member) => matches!(&member.object, Expression::Identifier(object) if object.name == "React"),
        _ => false,
    }
}

//! Finds the functions in a source file.

mod javascript;
mod python;

use sha2::{Digest, Sha256};

/// Smaller functions are too trivial to call duplicates.
const MIN_TOKENS: usize = 15;
const ALLOW: &str = "twin: allow";

#[derive(Clone, Debug)]
pub struct Function {
    pub name: String,
    pub file: String,
    pub line: usize,
    pub end_line: usize,
    pub code: String,
    /// Equal for two functions whose code differs only in name, comments and formatting.
    pub exact_key: String,
    pub tokens: usize,
    pub start: usize,
    pub end: usize,
    /// A framework or the language wants this function in this place (a route, a page,
    /// `__init__`), so having the same one twice is no mistake.
    pub entry: bool,
    pub test: bool,
    /// Inside another function, whose variables it can use, so nothing else can call it.
    pub nested: bool,
    /// A `twin: allow` comment sits above it.
    pub allowed: bool,
}

impl Function {
    pub fn contains(&self, inner: &Function) -> bool {
        self.file == inner.file && self.start <= inner.start && self.end >= inner.end && (self.start, self.end) != (inner.start, inner.end)
    }

    pub fn is(&self, other: &Function) -> bool {
        self.file == other.file && self.start == other.start && self.end == other.end
    }
}

/// What a language's parser reports; everything else is worked out here.
struct Parsed {
    functions: Vec<Found>,
    /// Every code token in source order, spelled one way (quotes, no comments).
    tokens: Vec<Token>,
    /// Where each comment holding `twin: allow` ends.
    allows: Vec<usize>,
}

struct Found {
    name: String,
    start: usize,
    end: usize,
    entry: bool,
    nested: bool,
}

struct Token {
    start: usize,
    text: String,
}

#[derive(Clone, Copy, PartialEq)]
enum Language {
    JavaScript,
    Python,
}

fn language(file: &str) -> Option<Language> {
    let (stem, extension) = file.rsplit_once('.')?;
    match extension {
        "ts" | "mts" | "cts" if stem.ends_with(".d") => None,
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Some(Language::JavaScript),
        "py" => Some(Language::Python),
        _ => None,
    }
}

pub fn is_source(file: &str) -> bool {
    language(file).is_some()
}

/// Every function in the file, nested ones included, in the order they start.
pub fn extract(file: &str, text: &str) -> Vec<Function> {
    let Some(language) = language(file) else { return vec![] };
    let head = &text[..text.floor_char_boundary(500)];
    if head.contains("@generated") {
        return vec![];
    }
    let parsed = match language {
        Language::JavaScript => javascript::parse(file, text),
        Language::Python => python::parse(file, text),
    };
    let test = is_test(file);
    let lines: Vec<usize> = text.match_indices('\n').map(|(at, _)| at).collect();
    let line_at = |at: usize| lines.partition_point(|&end| end < at) + 1;
    let mut functions: Vec<Function> = parsed
        .functions
        .into_iter()
        .filter_map(|found| {
            let tokens = own_tokens(&parsed.tokens, &found);
            (tokens.len() >= MIN_TOKENS).then(|| Function {
                line: line_at(found.start),
                end_line: line_at(found.end),
                code: text[found.start..found.end].to_string(),
                exact_key: hash(&tokens.join("\0")),
                tokens: tokens.len(),
                start: found.start,
                end: found.end,
                entry: found.entry,
                test,
                nested: found.nested,
                allowed: parsed.allows.iter().any(|&end| is_right_above(text, end, found.start)),
                name: found.name,
                file: file.to_string(),
            })
        })
        .collect();
    functions.sort_by_key(|function| (function.start, std::cmp::Reverse(function.end)));
    functions
}

/// The function's tokens with its own name blanked, without `;` and trailing commas.
fn own_tokens<'a>(all: &'a [Token], found: &Found) -> Vec<&'a str> {
    let first = all.partition_point(|token| token.start < found.start);
    let mut out: Vec<&str> = vec![];
    for token in all[first..].iter().take_while(|token| token.start < found.end) {
        match token.text.as_str() {
            ";" => continue,
            ")" | "]" | "}" if out.last() == Some(&",") => {
                out.pop();
            }
            _ => {}
        }
        out.push(if token.text == found.name { "_" } else { &token.text });
    }
    out
}

/// Only a declaration's own keywords or decorators may stand between the comment and the function.
fn is_right_above(text: &str, comment_end: usize, start: usize) -> bool {
    comment_end <= start && start - comment_end < 400 && {
        let between = &text[comment_end..start];
        !between.contains([';', '{', '}']) && !between.contains("\n\n")
    }
}

fn is_test(file: &str) -> bool {
    let mut parts: Vec<&str> = file.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    parts.iter().any(|part| matches!(*part, "test" | "tests" | "__tests__" | "__mocks__" | "e2e"))
        || [".test.", ".spec.", ".stories."].iter().any(|mark| name.contains(mark))
        || (name.ends_with(".py") && (name.starts_with("test_") || name.ends_with("_test.py") || name == "conftest.py" || name == "tests.py"))
}

pub(crate) fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())[..16].iter().map(|byte| format!("{byte:02x}")).collect()
}

//! How well twin finds functions written twice, hidden among a real repo's own functions.
//! Run it before changing the model, the prompts or the ranking:
//!   cargo run --release --example eval -- <an indexed repo>
//! Needs a repo in the pairs' language; it reads that repo's index and changes neither.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;
use twin::extract::Function;
use twin::model::{Model, model_dir};
use twin::repo::{Repo, twin_home};
use twin::{Match, Twin, Work};

#[derive(Deserialize)]
struct Pair {
    language: String,
    text: String,
    a: String,
    b: String,
}

fn main() -> Result<()> {
    let folder = PathBuf::from(std::env::args().nth(1).context("which repo?")?);
    let pairs: Vec<Pair> = serde_json::from_str(include_str!("../eval/pairs.json"))?;
    let repo = Repo::open(&folder)?;
    let index = repo.index_path(&twin_home())?;
    let own = repo.functions()?;
    // Work on a copy, so the made-up functions never enter the repo's index.
    let copy = std::env::temp_dir().join(format!("twin-eval-{}.sqlite", std::process::id()));
    rusqlite::Connection::open(&index)?.execute("vacuum into ?1", [copy.to_str().context("a readable path")?])?;
    let mut twin = Twin::with(repo, copy.clone(), || Ok(Box::new(Model::load(&model_dir())?)));
    let indexed = twin.store()?.vectors()?.len();
    for language in ["ts", "py"] {
        let pairs: Vec<&Pair> = pairs.iter().filter(|pair| pair.language == language).collect();
        let made_up: Vec<Function> = pairs.iter().enumerate().flat_map(|(at, pair)| [(at, "a", &pair.a), (at, "b", &pair.b)]).map(|(at, side, code)| made_up(at, side, language, code)).collect();
        let mut functions = own.clone();
        functions.retain(|function| !function.nested && function.file.ends_with(".py") == (language == "py"));
        if functions.is_empty() {
            continue;
        }
        functions.extend(made_up.clone());
        twin.update(&made_up, &[], &Work::default())?;
        let (mut similar, mut found) = ([0; 3], [0; 3]);
        for function in &made_up {
            let others: Vec<Function> = functions.iter().filter(|other| other.file != function.file).cloned().collect();
            let twin_file = function.file.replace("/a.", "/?.").replace("/b.", "/a.").replace("/?.", "/b.");
            count(&mut similar, &twin.similar(&function.code, &others, 6)?, &twin_file);
        }
        for (at, pair) in pairs.iter().enumerate() {
            let matches = twin.find(&pair.text, &functions, 6)?;
            count(&mut found, &matches, &format!("made-up/{at}/"));
        }
        println!("{language}: among {} functions ({indexed} embeddings)", functions.len());
        println!("  a function finds its twin:       first {}, top 3 {}, top 6 {} of {}", similar[0], similar[1], similar[2], made_up.len());
        println!("  a sentence finds either of them: first {}, top 3 {}, top 6 {} of {}", found[0], found[1], found[2], pairs.len());
    }
    std::fs::remove_file(copy)?;
    Ok(())
}

fn count(tally: &mut [usize; 3], matches: &[Match], file: &str) {
    if let Some(rank) = matches.iter().position(|found| found.function.file.starts_with(file)) {
        for (at, top) in [1, 3, 6].into_iter().enumerate() {
            tally[at] += usize::from(rank < top);
        }
    }
}

/// Built by hand: some are smaller than what twin looks at in a repo.
fn made_up(at: usize, side: &str, language: &str, code: &str) -> Function {
    let name = code.split(|c: char| !c.is_alphanumeric() && c != '_').find(|word| !["async", "function", "const", "def"].contains(word)).unwrap_or_default();
    Function { name: name.into(), file: format!("made-up/{at}/{side}.{language}"), line: 1, end_line: 1, code: code.into(), exact_key: format!("{at}{side}{language}"), tokens: 50, start: 0, end: code.len(), entry: false, test: false, nested: false, allowed: false }
}

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use std::io::{IsTerminal, Read};
use std::path::Path;
use std::time::{Duration, Instant};
use twin::extract::Function;
use twin::hook::{self, describe};
use twin::{Finding, Match, Twin, Work};

/// An edit waits for the guard, so it answers within this or not at all.
const GUARD_LIMIT: Duration = Duration::from_millis(1000);
const ADVISE_LIMIT: Duration = Duration::from_secs(120);

/// Stops AI agents from duplicating code: finds functions this repo already has, even when they were written differently.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,
    /// Stop embedding after this many seconds; the next run continues
    #[arg(long, global = true, value_name = "SECONDS")]
    max_seconds: Option<u64>,
}

#[derive(Subcommand)]
enum Command {
    /// Embed what is new. Turns twin on in this repo; the first time is slow
    Index,
    /// Functions that do what the text says
    Find {
        #[arg(required = true)]
        text: Vec<String>,
        #[arg(long, default_value_t = 6)]
        top: usize,
    },
    /// The functions this branch adds, and what is closest to each
    Check {
        /// Compare with this ref instead of the default branch
        #[arg(long)]
        base: Option<String>,
        #[arg(long, default_value_t = 6)]
        top: usize,
    },
    /// Exact copies in the repo's product code, then the closest pairs
    Scan {
        #[arg(long, default_value_t = 20)]
        top: usize,
        /// Look at test code too
        #[arg(long)]
        tests: bool,
    },
    /// Claude Code hook: deny an edit that adds an exact copy, or report one that a Bash command wrote
    Guard,
    /// Claude Code hook after an edit or a Bash command, async: tell what is similar to what was added
    Advise,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Guard => {
            answer("guard", GUARD_LIMIT, hook::guard);
            return Ok(());
        }
        Command::Advise => {
            answer("advise", ADVISE_LIMIT, hook::advise);
            return Ok(());
        }
        _ => {}
    }
    let mut twin = Twin::open(Path::new("."))?;
    let work = Work { deadline: cli.max_seconds.map(|seconds| Instant::now() + Duration::from_secs(seconds)), progress: Some(&progress) };
    let print = |json: Value, lines: Vec<String>, missing: usize| {
        if cli.json {
            println!("{json:#}");
            return;
        }
        println!("{}", lines.join("\n"));
        if missing > 0 {
            println!("{missing} functions are not indexed yet and were not compared: run twin index");
        }
    };
    if let Command::Check { base, top } = &cli.command {
        let (findings, missing) = twin.check(base.as_deref(), *top, &work)?;
        let lines = if findings.is_empty() { vec!["No new functions.".to_string()] } else { findings.iter().flat_map(finding_lines).collect() };
        print(json!({ "findings": findings.iter().map(finding_json).collect::<Vec<_>>(), "missing": missing }), lines, missing);
        return Ok(());
    }
    let functions = twin.repo.functions()?;
    let updated = twin.update(&functions, &[], &work)?;
    let missing = updated.missing;
    match &cli.command {
        Command::Find { text, top } => {
            let matches = twin.find(&text.join(" "), &functions, *top)?;
            print(json!({ "matches": matches.iter().map(match_json).collect::<Vec<_>>(), "missing": missing }), matches.iter().map(match_line).collect(), missing);
        }
        Command::Scan { top, tests } => {
            let scope: Vec<Function> = functions.into_iter().filter(|function| *tests || !function.test).collect();
            let (copies, pairs) = twin.scan(&scope, *top)?;
            let mut lines = vec![format!("Exact copies: {} groups", copies.len())];
            lines.extend(copies.iter().map(|group| format!("  {}x  {}", group.len(), group.iter().map(describe).collect::<Vec<_>>().join("  "))));
            lines.push(format!("\nClosest pairs: {}", pairs.len()));
            lines.extend(pairs.iter().map(|pair| format!("  {:.2}  {}  ~  {}", pair.score, describe(&pair.a), describe(&pair.b))));
            let json = json!({
                "copies": copies.iter().map(|group| group.iter().map(function_json).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "pairs": pairs.iter().map(|pair| json!({ "a": function_json(&pair.a), "b": function_json(&pair.b), "score": pair.score })).collect::<Vec<_>>(),
                "missing": missing,
            });
            print(json, lines, missing);
        }
        _ => print(
            json!({ "total": updated.total, "embedded": updated.embedded, "missing": missing }),
            vec![format!("{} functions, {} newly embedded", updated.total, updated.embedded)],
            missing,
        ),
    }
    Ok(())
}

/// Never blocks an edit by failing: an error or a delay means no opinion.
fn answer(name: &'static str, limit: Duration, hook: impl Fn(&hook::Input, fn(&Path) -> Result<Twin>) -> Result<Option<Value>>) {
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        eprintln!("twin {name}: gave up after {limit:?}");
        std::process::exit(0);
    });
    let result = (|| {
        let mut stdin = String::new();
        std::io::stdin().read_to_string(&mut stdin)?;
        hook(&serde_json::from_str(&stdin).context("the hook input is not what Claude Code sends")?, Twin::open)
    })();
    match result {
        Ok(Some(output)) => println!("{output}"),
        Ok(None) => {}
        Err(error) => eprintln!("twin {name}: {error:#}"),
    }
}

fn progress(done: usize, total: usize) {
    if std::io::stderr().is_terminal() {
        eprint!("\rembedding {done}/{total}{}", if done == total { "\n" } else { "" });
    } else if done == total {
        eprintln!("embedded {done}");
    }
}

fn finding_lines(finding: &Finding) -> Vec<String> {
    let mut lines = vec![describe(&finding.function)];
    lines.extend(finding.copies.iter().map(|copy| format!("  exact copy of {}", describe(copy))));
    lines.extend(finding.similar.iter().map(|found| format!("  {}", match_line(found))));
    lines
}

fn match_line(found: &Match) -> String {
    format!("{:.2}  {}", found.score, describe(&found.function))
}

fn function_json(function: &Function) -> Value {
    json!({ "name": function.name, "file": function.file, "line": function.line, "end_line": function.end_line })
}

fn match_json(found: &Match) -> Value {
    let mut json = function_json(&found.function);
    json["score"] = json!(found.score);
    json
}

fn finding_json(finding: &Finding) -> Value {
    let mut json = function_json(&finding.function);
    json["copies"] = finding.copies.iter().map(function_json).collect();
    json["similar"] = finding.similar.iter().map(match_json).collect();
    json
}

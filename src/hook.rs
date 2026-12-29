//! Answers Claude Code hooks for the tools that write files.

use crate::extract::{Function, is_source};
use crate::store::Pending;
use crate::{Finding, Twin};
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// `cargo run --example eval` finds nearly every rewritten twin within this many.
const TOP: usize = 6;
/// A Bash command that names more repos than this is not writing code in each.
const MAX_REPOS: usize = 8;
/// Of what one Bash command wrote, so that a big one does not flood the agent, or keep the model busy for a minute.
const MAX_TOLD: usize = 10;
/// For a Claude Code that does not say how long the command ran: its default limit for one.
const DEFAULT_RUN: Duration = Duration::from_secs(120);
/// Between the end of the command and the start of the hook.
const HOOK_DELAY: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
pub struct Input {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: PathBuf,
    #[serde(default)]
    hook_event_name: String,
    #[serde(default)]
    tool_name: String,
    duration_ms: Option<u64>,
    #[serde(default)]
    tool_input: ToolInput,
}

#[derive(Deserialize, Default)]
struct ToolInput {
    file_path: Option<PathBuf>,
    content: Option<String>,
    command: Option<String>,
    #[serde(flatten)]
    edit: Option<Replace>,
    #[serde(default)]
    edits: Vec<Replace>,
}

#[derive(Deserialize)]
struct Replace {
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

/// Before an edit: denies an exact copy and queues the other new functions for advice.
/// After a Bash command, which can't be read beforehand: reports the exact copies it wrote.
/// None means no opinion, as in a repo nobody ran `twin index` in.
pub fn guard(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Result<Option<Value>> {
    if input.tool_name == "Bash" {
        return report_copies(input, open);
    }
    let Some((mut twin, path, file)) = locate(input, open)? else { return Ok(None) };
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    let Some(after) = edited(&before, input) else { return Ok(None) };
    let (copies, ask) = twin.check_edit(&file, &before, &after)?;
    if !copies.is_empty() {
        return Ok(Some(json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": denial(&copies) } })));
    }
    if !ask.is_empty() {
        let pending: Vec<Pending> = ask.iter().map(pending).collect();
        twin.store()?.queue(&input.session_id, &pending)?;
    }
    Ok(None)
}

fn report_copies(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Result<Option<Value>> {
    let mut findings = vec![];
    for (mut twin, copies, _) in written(input, open) {
        for copy in copies {
            if twin.store()?.tell(&input.session_id, "copy", &pending(&copy.function))? {
                findings.push(copy);
            }
        }
    }
    let more = findings.len().saturating_sub(MAX_TOLD);
    findings.truncate(MAX_TOLD);
    Ok((!findings.is_empty()).then(|| context(input, report(&findings), more)))
}

/// After an edit or a Bash command: tells what is closest to the functions it added.
pub fn advise(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Result<Option<Value>> {
    let session = &input.session_id;
    let mut findings = vec![];
    let mut more = 0;
    if input.tool_name == "Bash" {
        // `guard` may run at the same time, so this can't wait for what it would queue.
        for (mut twin, _, ask) in written(input, open) {
            let mut new = vec![];
            for function in ask.iter().map(pending) {
                if twin.store()?.tell(session, "advice", &function)? {
                    new.push(function);
                }
            }
            more += new.len().saturating_sub(MAX_TOLD);
            new.truncate(MAX_TOLD);
            if !new.is_empty() {
                twin.store()?.queue(session, &new)?;
            }
            findings.extend(advise_queued(&mut twin, session)?);
        }
    } else if let Some((mut twin, _, _)) = locate(input, open)? {
        findings = advise_queued(&mut twin, session)?;
    }
    Ok((!findings.is_empty()).then(|| context(input, advice(&findings), more)))
}

fn advise_queued(twin: &mut Twin, session: &str) -> Result<Vec<Finding>> {
    let mut findings = vec![];
    if !twin.store()?.start_advising(session)? {
        return Ok(findings);
    }
    loop {
        let queued = twin.store()?.take(session)?;
        if queued.is_empty() {
            break;
        }
        // Only now, as Claude Code may have refused the edit that queued it.
        let landed = twin.landed(&queued)?;
        for function in &landed {
            twin.store()?.tell(session, "advice", &pending(function))?;
        }
        findings.extend(twin.advise(landed, TOP)?);
    }
    Ok(findings)
}

/// A failed command, which may have written files first, has an event of its own.
fn context(input: &Input, mut text: String, more: usize) -> Value {
    if more > 0 {
        text += &format!("\nAnd {more} more functions, not listed: `twin check --max-seconds 60` shows them all.");
    }
    let event = if input.hook_event_name == "PostToolUseFailure" { "PostToolUseFailure" } else { "PostToolUse" };
    json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": text } })
}

fn pending(function: &Function) -> Pending {
    Pending { file: function.file.clone(), name: function.name.clone() }
}

/// What the Bash command that just ended added, in each repo it names: the exact copies, and what deserves advice.
fn written(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Vec<(Twin, Vec<Finding>, Vec<Function>)> {
    if input.hook_event_name == "PreToolUse" {
        return vec![];
    }
    let run = input.duration_ms.map_or(DEFAULT_RUN, Duration::from_millis);
    let since = SystemTime::now() - run - HOOK_DELAY;
    let command = input.tool_input.command.as_deref().unwrap_or_default();
    let twins = repos_named(command, &input.cwd).into_iter().filter_map(|root| open(&root).ok().filter(Twin::is_indexed));
    // One repo in a strange state, such as without a commit, says nothing about the others.
    twins.filter_map(|twin| twin.check_written(since).ok().map(|(copies, ask)| (twin, copies, ask))).collect()
}

/// The working copies around the current folder and around every path in the command: an agent often
/// works in a repo other than the one it was started in.
fn repos_named(command: &str, cwd: &Path) -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let mut roots = vec![];
    let mut add = |path: &Path| {
        let root = real_path(path).ancestors().find(|folder| folder.join(".git").exists()).map(Path::to_path_buf);
        if let Some(root) = root.filter(|root| roots.len() < MAX_REPOS && !roots.contains(root)) {
            roots.push(root);
        }
    };
    add(cwd);
    let mut folder = cwd.to_path_buf();
    let mut after_cd = false;
    for word in command.split(|c: char| c.is_whitespace() || "'\"`()=,;:|&<>{}[]".contains(c)).filter(|word| !word.is_empty()) {
        let path = match ["~", "$HOME"].iter().find_map(|start| word.strip_prefix(start)) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
            _ => folder.join(word),
        };
        if after_cd && path.is_dir() {
            folder = path.clone();
        }
        if after_cd || word.contains('/') {
            add(&path);
        }
        after_cd = matches!(word, "cd" | "pushd" | "-C");
    }
    roots
}

/// The repo and file the tool writes to, when twin is on there.
fn locate(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Result<Option<(Twin, PathBuf, String)>> {
    let Some(path) = &input.tool_input.file_path else { return Ok(None) };
    if !path.to_str().is_some_and(is_source) {
        return Ok(None);
    }
    let path = real_path(&input.cwd.join(path));
    let Some(folder) = path.ancestors().skip(1).find(|folder| folder.is_dir()) else { return Ok(None) };
    let twin = open(folder)?;
    let Ok(file) = path.strip_prefix(&twin.repo.root).map(|file| file.to_string_lossy().into_owned()) else { return Ok(None) };
    Ok(twin.is_indexed().then_some((twin, path, file)))
}

/// Resolves links in the part of the path that exists: `/tmp` is one on a Mac.
fn real_path(path: &Path) -> PathBuf {
    match (path.canonicalize(), path.parent(), path.file_name()) {
        (Ok(real), _, _) => real,
        (_, Some(parent), Some(name)) => real_path(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// The file as the tool would leave it. None when the tool will refuse the edit itself.
fn edited(before: &str, input: &Input) -> Option<String> {
    let edits = match input.tool_name.as_str() {
        "Write" => return input.tool_input.content.clone(),
        "Edit" => std::slice::from_ref(input.tool_input.edit.as_ref()?),
        "MultiEdit" => &input.tool_input.edits,
        _ => return None,
    };
    let mut text = before.to_string();
    for Replace { old_string, new_string, replace_all } in edits {
        text = match (old_string.is_empty(), text.contains(old_string.as_str())) {
            (true, _) if text.is_empty() => new_string.clone(),
            (true, _) | (_, false) => return None,
            _ if *replace_all => text.replace(old_string.as_str(), new_string),
            _ => text.replacen(old_string.as_str(), new_string, 1),
        };
    }
    Some(text)
}

fn denial(copies: &[Finding]) -> String {
    let mut lines = vec!["twin: this code already exists in the repo.".to_string()];
    lines.extend(copies.iter().map(|copy| copy_line(&copy.function.name, copy)));
    lines.push("Use the existing function instead, moving it to a shared file if needed. To move it, delete the original first.".into());
    lines.push("If the copy must exist, put a comment `twin: allow <reason>` right above it.".into());
    lines.join("\n")
}

fn report(copies: &[Finding]) -> String {
    let mut lines = vec!["twin: your last command wrote code that already exists in the repo.".to_string()];
    lines.extend(copies.iter().map(|copy| copy_line(&describe(&copy.function), copy)));
    lines.push("Use the existing function and remove yours, moving it to a shared file if needed. If you are moving it, delete the original.".into());
    lines.push("If the copy must exist, put a comment `twin: allow <reason>` right above it.".into());
    lines.join("\n")
}

fn copy_line(name: &str, copy: &Finding) -> String {
    format!("- {name} is an exact copy of {}", copy.copies.iter().map(describe).collect::<Vec<_>>().join(", "))
}

fn advice(findings: &[Finding]) -> String {
    let mut lines = vec!["twin: existing functions similar to the ones you just added. There is always a closest match, so most are not duplicates.".to_string()];
    for Finding { function, similar, .. } in findings {
        lines.push(format!("{} is closest to:", describe(function)));
        lines.extend(similar.iter().map(|found| format!("- {}", describe(&found.function))));
    }
    lines.push("If one already does the same job, use it and remove yours. Otherwise carry on.".into());
    lines.join("\n")
}

pub fn describe(function: &Function) -> String {
    format!("{} ({}:{})", function.name, function.file, function.line)
}

//! Answers Claude Code hooks for the tools that write files.

use crate::extract::{Function, is_source};
use crate::store::Pending;
use crate::{Finding, Twin};
use anyhow::Result;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// `cargo run --example eval` finds nearly every rewritten twin within this many.
const TOP: usize = 6;

#[derive(Deserialize)]
pub struct Input {
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    cwd: PathBuf,
    #[serde(default)]
    tool_name: String,
    #[serde(default)]
    tool_input: ToolInput,
}

#[derive(Deserialize, Default)]
struct ToolInput {
    file_path: Option<PathBuf>,
    content: Option<String>,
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
/// None means no opinion, as in a repo nobody ran `twin index` in.
pub fn guard(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Result<Option<Value>> {
    let Some((mut twin, path, file)) = locate(input, open)? else { return Ok(None) };
    let before = std::fs::read_to_string(&path).unwrap_or_default();
    let Some(after) = edited(&before, input) else { return Ok(None) };
    let (copies, ask) = twin.check_edit(&file, &before, &after)?;
    if !copies.is_empty() {
        return Ok(Some(json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": denial(&copies) } })));
    }
    if !ask.is_empty() {
        let pending: Vec<Pending> = ask.into_iter().map(|function| Pending { file: function.file, name: function.name }).collect();
        twin.store()?.queue(&input.session_id, &pending)?;
    }
    Ok(None)
}

/// After an edit, in the background: tells what is closest to the queued functions.
pub fn advise(input: &Input, open: impl Fn(&Path) -> Result<Twin>) -> Result<Option<Value>> {
    let Some((mut twin, _, _)) = locate(input, open)? else { return Ok(None) };
    let session = &input.session_id;
    if !twin.store()?.start_advising(session)? {
        return Ok(None);
    }
    let mut findings = vec![];
    loop {
        let pending = twin.store()?.take(session)?;
        if pending.is_empty() {
            break;
        }
        findings.extend(twin.advise_pending(&pending, TOP)?);
    }
    if findings.is_empty() {
        return Ok(None);
    }
    Ok(Some(json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": advice(&findings) } })))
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
    for Finding { function, copies, .. } in copies {
        lines.push(format!("- {} is an exact copy of {}", function.name, copies.iter().map(describe).collect::<Vec<_>>().join(", ")));
    }
    lines.push("Use the existing function instead, moving it to a shared file if needed. To move it, delete the original first.".into());
    lines.push("If the copy must exist, put a comment `twin: allow <reason>` right above it.".into());
    lines.join("\n")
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

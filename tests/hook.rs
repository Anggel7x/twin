mod support;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};
use support::{GREET, PY_SUM, SUM, SUM_REWRITTEN, TestRepo, sum_renamed};
use twin::hook;

const START: [(&str, &str); 2] = [("src/sum.ts", SUM), ("src/greet.ts", GREET)];

fn input(repo: &TestRepo, tool: &str, file: &str, mut fields: Value) -> hook::Input {
    fields["file_path"] = json!(repo.root().join(file));
    serde_json::from_value(json!({ "session_id": "s", "cwd": repo.root(), "tool_name": tool, "tool_input": fields })).unwrap()
}

fn guard(repo: &TestRepo, tool: &str, file: &str, fields: Value) -> Option<String> {
    let output = hook::guard(&input(repo, tool, file, fields), |folder| repo.open(folder)).unwrap()?;
    assert_eq!(output["hookSpecificOutput"]["permissionDecision"], "deny");
    Some(output["hookSpecificOutput"]["permissionDecisionReason"].as_str().unwrap().to_string())
}

fn advise(repo: &TestRepo, file: &str) -> Option<String> {
    let output = hook::advise(&input(repo, "Write", file, json!({})), |folder| repo.open(folder)).unwrap()?;
    Some(output["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string())
}

#[test]
fn denies_an_exact_copy_and_names_the_original() {
    let repo = TestRepo::indexed(&[START[0], START[1], ("shop/sum.py", PY_SUM)]);
    let before = repo.embedded();
    let reason = guard(&repo, "Write", "src/deep/new/file.ts", json!({ "content": sum_renamed() })).unwrap();
    assert!(reason.contains("sumAmounts is an exact copy of totalOf (src/sum.ts:1)"), "{reason}");
    let reason = guard(&repo, "Write", "shop/other.py", json!({ "content": PY_SUM.replace("total_of", "add") })).unwrap();
    assert!(reason.contains("add is an exact copy of total_of (shop/sum.py:1)"), "{reason}");
    assert_eq!(repo.embedded(), before, "the guard never needs the model");
}

#[test]
fn denies_edits_that_add_an_exact_copy() {
    let repo = TestRepo::indexed(&START);
    let with_copy = format!("{}\nexport function greeting", sum_renamed());
    let edit = json!({ "old_string": "export function greeting", "new_string": with_copy });
    assert!(guard(&repo, "Edit", "src/greet.ts", edit.clone()).is_some());
    let first = json!({ "old_string": "Good morning", "new_string": "Morning" });
    assert!(guard(&repo, "MultiEdit", "src/greet.ts", json!({ "edits": [first, edit] })).is_some());
    let twice = json!({ "content": format!("{SUM}\n{}", sum_renamed()) });
    assert!(guard(&repo, "Write", "src/sum.ts", twice).is_some(), "a copy within its own file");
}

#[test]
fn lets_a_rewritten_function_through_and_advises_afterwards() {
    let repo = TestRepo::indexed(&START);
    let before = repo.embedded();
    assert_eq!(guard(&repo, "Write", "src/new.ts", json!({ "content": SUM_REWRITTEN })), None);
    repo.write("src/new.ts", SUM_REWRITTEN);
    let advice = advise(&repo, "src/new.ts").unwrap();
    assert!(advice.contains("amountTotal (src/new.ts:1) is closest to:\n- totalOf (src/sum.ts:1)"), "{advice}");
    assert_eq!(repo.embedded(), before + 1, "its embedding was stored");
    assert_eq!(advise(&repo, "src/new.ts"), None, "advice is given once");
}

#[test]
fn an_edit_that_never_happened_gets_no_advice() {
    let repo = TestRepo::indexed(&START);
    guard(&repo, "Write", "src/new.ts", json!({ "content": SUM_REWRITTEN }));
    assert_eq!(advise(&repo, "src/new.ts"), None);
}

#[test]
fn has_no_opinion_when_no_function_is_added() {
    let repo = TestRepo::indexed(&START);
    for (tool, file, fields) in [
        ("Edit", "src/greet.ts", json!({ "old_string": "Good morning", "new_string": "Morning" })),
        ("Edit", "src/greet.ts", json!({ "old_string": "not in the file", "new_string": SUM })),
        ("Write", "README.md", json!({ "content": SUM })),
        ("Write", "src/sum.ts", json!({ "content": format!("{SUM}// done\n") })),
        ("Read", "src/sum.ts", json!({})),
    ] {
        assert_eq!(guard(&repo, tool, file, fields), None, "{tool} {file}");
    }
    assert_eq!(advise(&repo, "src/greet.ts"), None);
}

#[test]
fn a_copy_that_must_exist_gets_through() {
    let repo = TestRepo::indexed(&START);
    assert_eq!(guard(&repo, "Write", "src/new.ts", json!({ "content": format!("// twin: allow shipped on its own\n{}", sum_renamed()) })), None);
    assert_eq!(guard(&repo, "Write", "src/app/x/page.ts", json!({ "content": sum_renamed() })), None);
}

#[test]
fn moving_a_function_works_when_the_original_goes_first() {
    let repo = TestRepo::indexed(&START);
    std::fs::remove_file(repo.root().join("src/sum.ts")).unwrap();
    assert_eq!(guard(&repo, "Write", "src/moved.ts", json!({ "content": SUM })), None);
}

#[test]
fn does_nothing_in_a_repo_that_was_never_indexed() {
    let repo = TestRepo::new(&START);
    assert_eq!(guard(&repo, "Write", "src/new.ts", json!({ "content": sum_renamed() })), None);
    assert!(!repo.index().exists());
}

/// As Claude Code calls the hooks after a Bash command that ran in `cwd`.
fn bash(cwd: &std::path::Path, command: &str) -> hook::Input {
    serde_json::from_value(json!({ "session_id": "s", "cwd": cwd, "hook_event_name": "PostToolUse", "tool_name": "Bash", "duration_ms": 50, "tool_input": { "command": command } })).unwrap()
}

fn after_bash(repo: &TestRepo) -> (Option<String>, Option<String>) {
    let input = bash(&repo.root(), "a command");
    let text = |output: Option<Value>| output.map(|output| output["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string());
    (text(hook::guard(&input, |folder| repo.open(folder)).unwrap()), text(hook::advise(&input, |folder| repo.open(folder)).unwrap()))
}

/// The repo's files and commit are older than any command.
fn settled(files: &[(&str, &str)]) -> TestRepo {
    let repo = TestRepo::indexed(files);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    repo
}

#[test]
fn reports_what_a_bash_command_wrote_once() {
    let repo = settled(&START);
    assert_eq!(after_bash(&repo), (None, None));
    repo.write("src/copy.ts", &sum_renamed());
    repo.write("src/new.ts", SUM_REWRITTEN);
    let (copies, advice) = after_bash(&repo);
    let (copies, advice) = (copies.unwrap(), advice.unwrap());
    assert!(copies.contains("sumAmounts (src/copy.ts:1) is an exact copy of totalOf (src/sum.ts:1)"), "{copies}");
    assert!(!copies.contains("amountTotal"), "{copies}");
    assert!(advice.contains("amountTotal (src/new.ts:1) is closest to:"), "{advice}");
    assert!(!advice.contains("sumAmounts (src/copy.ts:1) is closest"), "{advice}");
    assert_eq!(after_bash(&repo), (None, None), "said once per session");
}

#[test]
fn sees_code_the_command_also_committed() {
    let repo = settled(&START);
    repo.write("src/copy.ts", &sum_renamed());
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "copy"]);
    assert!(after_bash(&repo).0.is_some());
}

#[test]
fn code_that_git_brought_or_that_only_moved_is_not_reported() {
    let repo = TestRepo::indexed(&START);
    repo.git(&["switch", "-qc", "other"]);
    repo.write("src/copy.ts", &sum_renamed());
    repo.write("src/new.ts", SUM_REWRITTEN);
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "copy"]);
    repo.git(&["switch", "-q", "-"]);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    repo.git(&["switch", "-q", "other"]);
    assert_eq!(after_bash(&repo), (None, None), "a switch");
    std::fs::rename(repo.root().join("src/new.ts"), repo.root().join("src/moved.ts")).unwrap();
    assert_eq!(after_bash(&repo), (None, None), "a move");
}

#[test]
fn older_work_in_progress_is_not_reported() {
    let repo = TestRepo::indexed(&START);
    repo.write("src/copy.ts", &sum_renamed());
    std::thread::sleep(std::time::Duration::from_millis(2100));
    assert_eq!(after_bash(&repo), (None, None));
}

#[test]
fn advice_on_an_edit_is_not_repeated_after_a_bash_command() {
    let repo = settled(&START);
    guard(&repo, "Write", "src/new.ts", json!({ "content": SUM_REWRITTEN }));
    repo.write("src/new.ts", SUM_REWRITTEN);
    assert!(advise(&repo, "src/new.ts").is_some());
    assert_eq!(after_bash(&repo), (None, None));
}

#[test]
fn finds_the_repo_in_the_command_when_the_session_is_elsewhere() {
    let elsewhere = tempfile::tempdir().unwrap();
    let repo = settled(&START);
    repo.write("src/copy.ts", &sum_renamed());
    let root = repo.root();
    let parent = root.parent().unwrap().display();
    for (session, command) in [format!("cat > {}/src/copy.ts <<'EOF'", root.display()), format!("cd \"{parent}\" && cd repo && cat > src/copy.ts"), format!("D={}; echo", root.display())].iter().enumerate() {
        let mut input = serde_json::to_value(json!({ "cwd": elsewhere.path(), "hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "duration_ms": 50, "tool_input": { "command": command } })).unwrap();
        input["session_id"] = json!(session.to_string());
        let output = hook::guard(&serde_json::from_value(input).unwrap(), |folder| repo.open(folder)).unwrap();
        assert_eq!(output.expect(command)["hookSpecificOutput"]["hookEventName"], "PostToolUseFailure");
    }
    let silent = bash(elsewhere.path(), "ls");
    assert!(hook::guard(&silent, |folder| repo.open(folder)).unwrap().is_none());
}

/// Commits `text` on another branch, then on `main` a change of its own to the same file.
fn diverged(file: &str, text: &str) -> TestRepo {
    let repo = TestRepo::indexed(&START);
    repo.git(&["switch", "-qc", "other"]);
    repo.write(file, text);
    repo.write("src/shared.ts", "export const side = 'other';\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "other"]);
    repo.git(&["switch", "-q", "main"]);
    repo.write("src/shared.ts", "export const side = 'main';\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "main"]);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    repo
}

#[test]
fn a_merge_that_stopped_at_a_conflict_brings_no_new_code() {
    let repo = diverged("src/new.ts", &format!("{SUM_REWRITTEN}{}", sum_renamed()));
    assert!(!repo.try_git(&["merge", "-q", "other"]), "it conflicts");
    assert_eq!(after_bash(&repo), (None, None));
}

#[test]
fn a_rebase_does_not_make_the_branch_new_again() {
    let repo = diverged("src/new.ts", &format!("{SUM_REWRITTEN}{}", sum_renamed()));
    repo.git(&["switch", "-q", "other"]);
    std::thread::sleep(std::time::Duration::from_millis(2100));
    repo.git(&["rebase", "-q", "-X", "theirs", "main"]);
    assert_eq!(after_bash(&repo), (None, None));
}

#[test]
fn a_change_all_over_the_repo_does_not_report_the_copies_it_already_had() {
    let repo = settled(&[START[0], START[1], ("src/copy.ts", &sum_renamed())]);
    for (file, text) in [("src/sum.ts", SUM.to_string()), ("src/copy.ts", sum_renamed())] {
        repo.write(file, &text.replace("total +=", "total = total +"));
    }
    assert_eq!(after_bash(&repo), (None, None));
    repo.write("src/greet.ts", &SUM.replace("total +=", "total = total +").replace("totalOf", "greeting"));
    assert!(after_bash(&repo).0.unwrap().contains("greeting (src/greet.ts:1) is an exact copy of"), "this one became a copy");
}

#[test]
fn a_command_that_writes_a_lot_does_not_flood_the_agent() {
    let repo = settled(&START);
    let many: String = (0..30).map(|at| format!("{}{}", SUM.replace("totalOf", &format!("copy{at}")), SUM_REWRITTEN.replace("amountTotal", &format!("new{at}")).replace("0)", &format!("{at})")))).collect();
    repo.write("src/many.ts", &many);
    let (copies, advice) = after_bash(&repo);
    let (copies, advice) = (copies.unwrap(), advice.unwrap());
    assert_eq!(copies.matches(" is an exact copy of ").count(), 10, "{copies}");
    assert!(copies.contains("20 more"), "{copies}");
    assert_eq!(advice.matches(" is closest to:").count(), 10, "{advice}");
    assert!(advice.contains("20 more"), "{advice}");
    assert_eq!(after_bash(&repo), (None, None), "nor bit by bit");
}

#[test]
fn a_command_that_writes_in_many_files_is_a_tool_at_work() {
    let repo = settled(&START);
    for at in 0..60 {
        repo.write(&format!("src/made/{at}.ts"), &SUM_REWRITTEN.replace("amountTotal", &format!("new{at}")));
    }
    assert_eq!(after_bash(&repo), (None, None));
}

#[test]
fn an_edit_that_was_refused_and_then_went_through_bash_gets_its_advice() {
    let repo = settled(&START);
    guard(&repo, "Write", "src/new.ts", json!({ "content": SUM_REWRITTEN }));
    // Claude Code refused that one, as it does for a file not read yet. Another edit came first.
    assert_eq!(advise(&repo, "src/greet.ts"), None);
    repo.write("src/new.ts", SUM_REWRITTEN);
    assert!(after_bash(&repo).1.is_some());
}

#[test]
fn leaves_the_lock_of_git_alone() {
    let repo = settled(&START);
    let index = repo.root().join(".git/index");
    // The same text with a new time: `git diff` would lock and rewrite the index, and fail the agent's next `git add`.
    repo.write("src/sum.ts", SUM);
    let before = std::fs::read(&index).unwrap();
    after_bash(&repo);
    assert!(std::fs::read(&index).unwrap() == before);
}

#[test]
fn the_commands_never_fail_an_edit() {
    for command in ["guard", "advise"] {
        for stdin in ["not json", "{}", r#"{"tool_name":"Write","tool_input":{"file_path":"/a.ts","content":"x"}}"#] {
            let mut child = Command::new(env!("CARGO_BIN_EXE_twin")).arg(command).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
            let output = child.wait_with_output().unwrap();
            assert_eq!((output.status.code(), output.stdout.len()), (Some(0), 0), "{command} {stdin}");
        }
    }
}

#[test]
fn scan_leaves_test_code_out_unless_asked() {
    let repo = TestRepo::new(&[START[0], ("src/copy.ts", &sum_renamed()), ("tests/a.ts", GREET), ("tests/b.ts", GREET)]);
    let home = repo.root().join("../home");
    let scan = |args: &[&str]| {
        // No time to embed: exact copies need no model.
        let output = Command::new(env!("CARGO_BIN_EXE_twin")).args(["scan", "--json", "--max-seconds", "0"]).args(args).current_dir(repo.root()).env("TWIN_HOME", &home).output().unwrap();
        let json: Value = serde_json::from_slice(&output.stdout).unwrap();
        json["copies"].as_array().unwrap().len()
    };
    assert_eq!((scan(&[]), scan(&["--tests"])), (1, 2));
}

#[test]
fn a_function_inside_another_one_is_never_the_answer() {
    let inside = format!("export function Panel(props: Props) {{\n{}\n  return totalOf(props.rows);\n}}\n", SUM.replace("export ", ""));
    let repo = TestRepo::indexed(&[("src/panel.tsx", &inside)]);
    assert_eq!(guard(&repo, "Write", "src/new.ts", json!({ "content": sum_renamed() })), None);
    let repo = TestRepo::indexed(&START);
    let reason = guard(&repo, "Write", "src/panel.tsx", json!({ "content": inside })).unwrap();
    assert!(reason.contains("totalOf is an exact copy of totalOf (src/sum.ts:1)"), "but it can repeat one that is reusable: {reason}");
}

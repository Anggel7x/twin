mod support;
use std::path::Path;
use std::time::Instant;
use support::{GREET, PY_SUM, SUM, SUM_REWRITTEN, TestRepo, sum_renamed};
use twin::repo::Repo;
use twin::{Match, Twin, Updated, Work};

const START: [(&str, &str); 2] = [("src/sum.ts", SUM), ("src/greet.ts", GREET)];

fn update(twin: &mut Twin) -> Updated {
    let functions = twin.repo.functions().unwrap();
    twin.update(&functions, &[], &Work::default()).unwrap()
}

fn names(matches: &[Match]) -> Vec<&str> {
    matches.iter().map(|found| found.function.name.as_str()).collect()
}

fn similar(twin: &mut Twin, code: &str) -> Vec<Match> {
    let functions = twin.repo.functions().unwrap();
    twin.similar(code, &functions, 5).unwrap()
}

#[test]
fn embeds_each_function_once_whatever_the_branch_or_process() {
    let repo = TestRepo::new(&START);
    assert_eq!(update(&mut repo.twin()), Updated { total: 2, embedded: 2, missing: 0 });
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.write("src/new.ts", SUM_REWRITTEN);
    assert_eq!(update(&mut repo.twin()), Updated { total: 3, embedded: 1, missing: 0 });
    repo.git(&["mv", "src/sum.ts", "src/moved.ts"]);
    assert_eq!(update(&mut repo.twin()).embedded, 0);
}

#[test]
fn stops_at_the_deadline_and_says_what_is_missing() {
    let repo = TestRepo::new(&START);
    let mut twin = repo.twin();
    let functions = twin.repo.functions().unwrap();
    let work = Work { deadline: Some(Instant::now()), ..Work::default() };
    assert_eq!(twin.update(&functions, &[], &work).unwrap(), Updated { total: 2, embedded: 0, missing: 2 });
}

#[test]
fn a_deleted_function_is_never_a_match() {
    let repo = TestRepo::indexed(&START);
    let mut twin = repo.twin();
    assert_eq!(names(&similar(&mut twin, SUM_REWRITTEN))[0], "totalOf");
    std::fs::remove_file(repo.root().join("src/sum.ts")).unwrap();
    assert_eq!(names(&similar(&mut twin, SUM_REWRITTEN)), ["greeting"]);
}

#[test]
fn find_uses_the_words_in_names_even_among_exact_copies() {
    let repo = TestRepo::indexed(&[START[0], START[1], ("src/week.ts", &GREET.replace("greeting", "formatWeekdayLabel"))]);
    let mut twin = repo.twin();
    let functions = twin.repo.functions().unwrap();
    assert_eq!(names(&twin.find("weekday labels", &functions, 1).unwrap()), ["formatWeekdayLabel"]);
}

#[test]
fn check_reports_what_the_branch_adds_and_nothing_else() {
    let repo = TestRepo::new(&START);
    repo.git(&["checkout", "-q", "-b", "work"]);
    repo.write("src/committed.ts", &sum_renamed());
    repo.git(&["add", "."]);
    repo.git(&["commit", "-q", "-m", "work"]);
    repo.write("src/untracked.ts", SUM_REWRITTEN);
    repo.write("src/greet.ts", &GREET.replace("12", "11"));
    let (findings, missing) = repo.twin().check(None, 5, &Work::default()).unwrap();
    assert_eq!(missing, 0);
    let summary: Vec<(&str, Vec<&str>)> = findings.iter().map(|f| (f.function.name.as_str(), f.copies.iter().map(|copy| copy.name.as_str()).collect())).collect();
    assert_eq!(summary, [("sumAmounts", vec!["totalOf"]), ("amountTotal", vec![])]);
    assert!(findings[0].similar.is_empty());
    assert_eq!(names(&findings[1].similar).len(), 2, "the two copies count as one match, greeting is the other");
}

#[test]
fn check_says_nothing_about_a_function_that_moved() {
    let repo = TestRepo::new(&START);
    repo.git(&["checkout", "-q", "-b", "work"]);
    repo.git(&["mv", "src/sum.ts", "src/elsewhere.ts"]);
    assert!(repo.twin().check(None, 5, &Work::default()).unwrap().0.is_empty());
}

#[test]
fn check_explains_a_base_it_cannot_find() {
    let repo = TestRepo::new(&START);
    let error = repo.twin().check(Some("nope"), 5, &Work::default()).err().unwrap();
    assert!(error.to_string().contains("nope"));
}

#[test]
fn product_code_is_not_compared_with_tests_or_another_language() {
    let repo = TestRepo::indexed(&[("tests/support/sum.ts", SUM), ("tools/sum.py", PY_SUM)]);
    let twin = repo.twin();
    let copies = |file: &str, text: &str| twin.check_edit(file, "", text).unwrap().0.len();
    assert_eq!(copies("src/a.ts", &sum_renamed()), 0);
    assert_eq!(copies("tests/a.ts", &sum_renamed()), 1);
    assert_eq!(copies("src/a.py", &PY_SUM.replace("total_of", "add")), 1);
    repo.write("src/a.py", &PY_SUM.replace("total", "sum"));
    let pending = twin::store::Pending { file: "src/a.py".into(), name: "sum_of".into() };
    let landed = repo.twin().landed(&[pending]).unwrap();
    let advice = repo.twin().advise(landed, 5).unwrap();
    assert_eq!(names(&advice[0].similar), ["total_of"]);
}

#[test]
fn scan_groups_copies_without_their_inner_functions() {
    let outer = |name: &str| format!("export function {name}(rows: Row[]) {{\n  const inner = (list: Row[]) => {{ let n = 0; for (const row of list) n += row.amount; return n; }};\n  return inner(rows) * 2;\n}}\n");
    let repo = TestRepo::indexed(&[("a.ts", &outer("a")), ("b.ts", &outer("b")), ("c.ts", GREET)]);
    let mut twin = repo.twin();
    let functions = twin.repo.functions().unwrap();
    let (copies, pairs) = twin.scan(&functions, 20).unwrap();
    assert_eq!(copies.iter().map(|group| group.iter().map(|f| f.name.as_str()).collect::<Vec<_>>()).collect::<Vec<_>>(), [["a", "b"]]);
    assert!(!pairs.is_empty() && pairs.iter().all(|pair| pair.a.exact_key != pair.b.exact_key));
}

#[test]
fn ignored_folders_are_left_out_and_a_bad_config_is_an_error() {
    let repo = TestRepo::new(&[START[0], ("registry/sum.ts", &sum_renamed()), (".twin.json", r#"{ "ignore": ["registry"] }"#)]);
    assert_eq!(repo.twin().repo.functions().unwrap().len(), 1);
    repo.write(".twin.json", r#"{ "ignored": ["registry"] }"#);
    assert!(Repo::open(&repo.root()).err().unwrap().to_string().contains("should look like"));
}

#[test]
fn clones_and_worktrees_share_an_index_and_other_repos_do_not() {
    let path = |folder: &Path| Repo::open(folder).unwrap().index_path(Path::new("/home")).unwrap();
    let repo = TestRepo::new(&START);
    repo.git(&["worktree", "add", "-q", "../tree"]);
    assert_eq!(path(&repo.root().join("../tree")), path(&repo.root()));
    repo.git(&["remote", "add", "origin", "git@github.com:me/thing.git"]);
    assert!(path(&repo.root()).to_str().unwrap().starts_with("/home/repos/thing-"));
    let clone = TestRepo::new(&START);
    assert_ne!(path(&clone.root()), path(&repo.root()));
    clone.git(&["remote", "add", "origin", "https://token@github.com/me/thing"]);
    assert_eq!(path(&clone.root()), path(&repo.root()));
    clone.git(&["remote", "set-url", "origin", "https://github.com/you/thing"]);
    assert_ne!(path(&clone.root()), path(&repo.root()));
}

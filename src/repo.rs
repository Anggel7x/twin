use crate::extract::{Function, extract, hash, is_source};
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Bigger files are not written by hand.
const MAX_FILE_BYTES: u64 = 1_000_000;

pub fn twin_home() -> PathBuf {
    match std::env::var_os("TWIN_HOME") {
        Some(home) => home.into(),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache/twin"),
    }
}

/// One git working copy, read fresh from disk each time.
pub struct Repo {
    pub root: PathBuf,
    ignore: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// Folders left out, such as `registry/`.
    #[serde(default)]
    ignore: Vec<String>,
}

/// `now` is what changed or was added; `before` is what changed or was deleted.
pub struct Changed {
    pub now: BTreeSet<String>,
    pub before: Vec<String>,
}

impl Repo {
    pub fn open(folder: &Path) -> Result<Repo> {
        let root = PathBuf::from(git(folder, &["rev-parse", "--show-toplevel"])?.trim_end()).canonicalize()?;
        let path = root.join(".twin.json");
        let ignore = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let config: Config = serde_json::from_str(&text).with_context(|| format!("{} should look like {{ \"ignore\": [\"registry/\"] }}", path.display()))?;
                config.ignore.into_iter().map(|folder| format!("{}/", folder.trim_matches('/'))).collect()
            }
            Err(_) => vec![],
        };
        Ok(Repo { root, ignore })
    }

    /// The same for every clone and worktree of a repo, so they share one index.
    pub fn index_path(&self, home: &Path) -> Result<PathBuf> {
        let (id, name) = match git(&self.root, &["remote", "get-url", "origin"]) {
            Ok(url) => {
                let id = normalise_remote(url.trim());
                let name = id.rsplit('/').next().unwrap_or("repo").to_string();
                (id, name)
            }
            Err(_) => {
                let common = self.root.join(git(&self.root, &["rev-parse", "--git-common-dir"])?.trim_end()).canonicalize()?;
                let name = common.parent().and_then(Path::file_name).unwrap_or_default().to_string_lossy().into_owned();
                (common.to_string_lossy().into_owned(), name)
            }
        };
        let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
        Ok(home.join("repos").join(format!("{name}-{}.sqlite", &hash(&id)[..8])))
    }

    pub fn includes(&self, file: &str) -> bool {
        is_source(file) && !self.ignore.iter().any(|folder| file.starts_with(folder))
    }

    pub fn files(&self) -> Result<BTreeSet<String>> {
        self.list(&["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
    }

    pub fn functions(&self) -> Result<Vec<Function>> {
        Ok(self.functions_in(&self.files()?))
    }

    pub fn functions_in(&self, files: &BTreeSet<String>) -> Vec<Function> {
        let files: Vec<&String> = files.iter().collect();
        files.par_iter().flat_map_iter(|file| self.read(file).map(|text| extract(file, &text)).unwrap_or_default()).collect()
    }

    /// None when the file is gone, too big or not text.
    fn read(&self, file: &str) -> Option<String> {
        let path = self.root.join(file);
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return None;
        }
        std::fs::read_to_string(path).ok()
    }

    /// The commit this work started from: where HEAD left `base`, or the repo's default branch.
    pub fn merge_base(&self, base: Option<&str>) -> Result<String> {
        let candidates = match base {
            Some(base) => vec![base],
            None => vec!["origin/HEAD", "origin/main", "origin/master", "main", "master"],
        };
        for candidate in candidates {
            if let Ok(commit) = git(&self.root, &["merge-base", "HEAD", candidate]) {
                return Ok(commit.trim().to_string());
            }
        }
        match base {
            Some(base) => bail!("cannot find where HEAD left {base}"),
            None => bail!("cannot find the default branch: pass --base <ref>"),
        }
    }

    /// The commits whose code was there before `since`, or that git brought after it: HEAD without the commits
    /// made since then, where HEAD was at that time, and what an unfinished merge is bringing.
    pub fn known_since(&self, since: SystemTime) -> Result<Vec<String>> {
        let mut commits = vec![self.head_before(since)?];
        // A rebase makes every commit of the branch anew. The reflog still has the old ones.
        let moves = git(&self.root, &["log", "-g", "-n", "200", "--date=unix", "--format=%H %gd", "HEAD"]).unwrap_or_default();
        let at = |line: &str| line.rsplit_once("@{").and_then(|(_, at)| at.trim_end_matches('}').parse::<i64>().ok());
        let was = moves.lines().find(|line| at(line).is_some_and(|at| at < seconds(since))).and_then(|line| line.split(' ').next());
        commits.extend(was.map(String::from));
        commits.extend(git(&self.root, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).ok().map(|commit| commit.trim().to_string()));
        commits.dedup();
        Ok(commits)
    }

    /// HEAD without the commits made since then on top of it. A merge stays: what it brings is not new code.
    fn head_before(&self, since: SystemTime) -> Result<String> {
        let since = seconds(since);
        let log = git(&self.root, &["log", "--first-parent", "-n", "50", "--format=%H %ct %P"])?;
        let mut commit = String::new();
        for line in log.lines() {
            let mut fields = line.split(' ');
            commit = fields.next().unwrap_or_default().to_string();
            let made = fields.next().and_then(|at| at.parse().ok()).unwrap_or(0);
            if made < since || fields.count() != 1 {
                break;
            }
        }
        Ok(commit)
    }

    /// By the time of its last change of any kind, as `mv` keeps the time of writing.
    pub fn written_since(&self, file: &str, since: SystemTime) -> bool {
        std::fs::metadata(self.root.join(file)).is_ok_and(|meta| meta.ctime() >= seconds(since))
    }

    pub fn changed_since(&self, commit: &str) -> Result<Changed> {
        let diff = |filter: &str| self.list(&["diff", "--name-only", "-z", "--no-renames", filter, commit]);
        let mut now = diff("--diff-filter=AM")?;
        now.extend(self.list(&["ls-files", "-z", "--others", "--exclude-standard"])?);
        Ok(Changed { now, before: diff("--diff-filter=DM")?.into_iter().collect() })
    }

    pub fn functions_at(&self, commit: &str, files: &[String]) -> Vec<Function> {
        files.par_iter().flat_map_iter(|file| git(&self.root, &["show", &format!("{commit}:{file}")]).map(|text| extract(file, &text)).unwrap_or_default()).collect()
    }

    fn list(&self, args: &[&str]) -> Result<BTreeSet<String>> {
        Ok(git(&self.root, args)?.split('\0').filter(|file| self.includes(file)).map(String::from).collect())
    }
}

fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}

/// `git@github.com:a/b.git` and `https://token@github.com/a/b` are the same repo.
fn normalise_remote(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((_, rest)) => (true, rest),
        None => (false, url),
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    let rest = match rest[..host_end].rfind('@') {
        Some(at) => &rest[at + 1..],
        None => rest,
    };
    let rest = if scheme { rest.to_string() } else { rest.replacen(':', "/", 1) };
    rest.trim_end_matches('/').trim_end_matches(".git").to_lowercase()
}

fn git(folder: &Path, args: &[&str]) -> Result<String> {
    // Without the setting, `git diff` takes the index lock to save file times, and the agent's own git fails meanwhile.
    let output = Command::new("git").arg("-C").arg(folder).args(["-c", "diff.autoRefreshIndex=false"]).args(args).output().context("cannot run git")?;
    if !output.status.success() {
        bail!("git {}: {}", args[0], String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::normalise_remote;

    #[test]
    fn the_ways_to_write_a_remote_name_one_repo() {
        for url in ["git@github.com:Owner/Repo.git", "https://github.com/owner/repo", "https://x-access-token:secret@github.com/owner/repo.git", "ssh://git@github.com/owner/repo/"] {
            assert_eq!(normalise_remote(url), "github.com/owner/repo");
        }
    }
}

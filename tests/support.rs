#![allow(dead_code)]
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::TempDir;
use twin::model::Embedder;
use twin::repo::Repo;
use twin::{Twin, Work};

pub const SUM: &str = "export function totalOf(rows: { amount: number }[]): number {
  let total = 0;
  for (const row of rows) total += row.amount;
  return total;
}
";
pub const SUM_REWRITTEN: &str = "export const amountTotal = (rows: { amount: number }[]): number => rows.reduce((total, row) => total + row.amount, 0);\n";
pub const GREET: &str = "export function greeting(name: string, hour: number): string {
  const word = hour < 12 ? 'Good morning' : 'Good evening';
  return word + ', ' + name + '!';
}
";
pub const PY_SUM: &str = "def total_of(rows):
    total = 0
    for row in rows:
        total += row.amount
    return total
";

pub fn sum_renamed() -> String {
    SUM.replace("totalOf", "sumAmounts").replace("  let", "  // adds them up\n  let")
}

/// A real git repo with one commit on `main`, and an index of its own.
pub struct TestRepo {
    folder: TempDir,
    embedded: Arc<AtomicUsize>,
}

impl TestRepo {
    pub fn new(files: &[(&str, &str)]) -> TestRepo {
        let repo = TestRepo { folder: tempfile::tempdir().unwrap(), embedded: Arc::default() };
        std::fs::create_dir(repo.root()).unwrap();
        repo.git(&["init", "-q", "-b", "main"]);
        for (file, text) in files {
            repo.write(file, text);
        }
        repo.git(&["add", "."]);
        repo.git(&["commit", "-q", "-m", "start"]);
        repo
    }

    pub fn indexed(files: &[(&str, &str)]) -> TestRepo {
        let repo = TestRepo::new(files);
        let mut twin = repo.twin();
        let functions = twin.repo.functions().unwrap();
        twin.update(&functions, &[], &Work::default()).unwrap();
        repo
    }

    pub fn root(&self) -> PathBuf {
        self.folder.path().canonicalize().unwrap().join("repo")
    }

    pub fn index(&self) -> PathBuf {
        self.folder.path().join("index.sqlite")
    }

    pub fn twin(&self) -> Twin {
        self.open(&self.root()).unwrap()
    }

    pub fn open(&self, folder: &Path) -> Result<Twin> {
        let count = self.embedded.clone();
        Ok(Twin::with(Repo::open(folder)?, self.index(), move || Ok(Box::new(BagOfWords(count.clone())))))
    }

    /// How many texts were embedded so far.
    pub fn embedded(&self) -> usize {
        self.embedded.load(Ordering::SeqCst)
    }

    pub fn write(&self, file: &str, text: &str) {
        let path = self.root().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    pub fn git(&self, args: &[&str]) {
        assert!(self.try_git(args), "git {args:?}");
    }

    pub fn try_git(&self, args: &[&str]) -> bool {
        Command::new("git").args(["-c", "user.name=t", "-c", "user.email=t@example.com"]).args(args).current_dir(self.root()).status().unwrap().success()
    }
}

/// Stands in for the model: texts sharing words get close vectors.
struct BagOfWords(Arc<AtomicUsize>);

impl Embedder for BagOfWords {
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        self.0.fetch_add(texts.len(), Ordering::SeqCst);
        Ok(texts
            .iter()
            .map(|text| {
                let mut vector = vec![0f32; 256];
                for word in text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()) {
                    let hash = word.bytes().fold(7u32, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte.into()));
                    vector[hash as usize % 256] += 1.0;
                }
                let length = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
                vector.iter().map(|value| value / length).collect()
            })
            .collect())
    }
}

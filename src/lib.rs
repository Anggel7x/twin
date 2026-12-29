//! Stops AI agents from duplicating code: finds functions a repo already has, even when they were written differently.

pub mod extract;
#[cfg(all(target_os = "linux", target_env = "gnu"))]
mod glibc;
pub mod hook;
pub mod model;
pub mod repo;
pub mod store;
mod words;

use anyhow::Result;
use extract::{Function, extract, hash};
use model::{Embedder, MODEL_ID, Model};
use rayon::prelude::*;
use repo::{Repo, twin_home};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};
use store::{Pending, Store, Vector};

/// Longer functions are compared by their beginning.
const MAX_BYTES: usize = 2000;
/// An exact copy smaller than this is a coincidence, such as a one-line wrapper.
const MIN_COPY_TOKENS: usize = 20;
/// Saves, and looks at the deadline, after about this much code: some 20 short functions or 3 long ones.
const SAVE_EVERY_BYTES: usize = 6000;
/// A command that wrote more source files than this is a codemod, a generator or a copied folder.
const MAX_WRITTEN_FILES: usize = 50;

pub struct Match {
    pub function: Function,
    /// Cosine similarity. It ranks matches; no value of it proves a duplicate.
    pub score: f32,
}

pub struct Finding {
    pub function: Function,
    pub copies: Vec<Function>,
    pub similar: Vec<Match>,
}

pub struct Pair {
    pub a: Function,
    pub b: Function,
    pub score: f32,
}

#[derive(Debug, PartialEq)]
pub struct Updated {
    pub total: usize,
    pub embedded: usize,
    /// Functions without an embedding, which no search will show.
    pub missing: usize,
}

/// Limits and reports on embedding, the slow part.
#[derive(Default)]
pub struct Work<'a> {
    pub deadline: Option<Instant>,
    /// Called with how many are done, of how many.
    pub progress: Option<&'a dyn Fn(usize, usize)>,
}

type Load = Box<dyn Fn() -> Result<Box<dyn Embedder>>>;

pub struct Twin {
    pub repo: Repo,
    path: PathBuf,
    load: Load,
    store: Option<Store>,
    embedder: Option<Box<dyn Embedder>>,
}

impl Twin {
    /// The repo around `folder`, with its own index under `~/.cache/twin`.
    pub fn open(folder: &Path) -> Result<Twin> {
        let repo = Repo::open(folder)?;
        let path = repo.index_path(&twin_home())?;
        Ok(Twin::with(repo, path, || {
            let folder = model::model_dir();
            model::install(&folder)?;
            Ok(Box::new(Model::load(&folder)?))
        }))
    }

    /// With another index file and embedder.
    pub fn with(repo: Repo, path: PathBuf, load: impl Fn() -> Result<Box<dyn Embedder>> + 'static) -> Twin {
        Twin { repo, path, load: Box::new(load), store: None, embedder: None }
    }

    /// Whether someone has indexed this repo.
    pub fn is_indexed(&self) -> bool {
        self.path.is_file()
    }

    pub fn store(&mut self) -> Result<&mut Store> {
        if self.store.is_none() {
            self.store = Some(Store::open(&self.path)?);
        }
        Ok(self.store.as_mut().expect("it was just opened"))
    }

    /// Embeds the reusable functions that have no embedding yet, `first` before the rest, shortest first.
    /// What it finished is kept, so the next call continues.
    pub fn update(&mut self, functions: &[Function], first: &[Function], work: &Work) -> Result<Updated> {
        let known = self.store()?.vectors()?;
        let functions = reusable(functions);
        let mut seen = HashSet::new();
        let mut todo = vec![];
        for part in [first.iter().collect(), functions.clone()] {
            let mut new: Vec<(String, &Function)> =
                part.into_iter().map(|function| (vector_key(&function.code), function)).filter(|(key, _)| !known.contains_key(key) && seen.insert(key.clone())).collect();
            new.sort_by_key(|(_, function)| function.code.len());
            todo.extend(new);
        }
        let mut done = 0;
        while done < todo.len() && work.deadline.is_none_or(|deadline| Instant::now() < deadline) {
            let mut bytes = 0;
            let fits = todo[done..].iter().take_while(|(_, function)| {
                bytes += function.code.len().min(MAX_BYTES);
                bytes <= SAVE_EVERY_BYTES
            });
            let part = &todo[done..done + fits.count()];
            let vectors = self.embed(part.iter().map(|(_, function)| embedding_text(&function.code)).collect())?;
            let entries: Vec<(String, Vector)> = part.iter().map(|(key, _)| key.clone()).zip(vectors).collect();
            self.store()?.add(&entries)?;
            done += part.len();
            if let Some(progress) = work.progress {
                progress(done, todo.len());
            }
        }
        let used: Vec<String> = functions.par_iter().map(|function| vector_key(&function.code)).collect();
        self.store()?.keep(used.iter())?;
        Ok(Updated { total: functions.len(), embedded: done, missing: todo.len() - done })
    }

    /// The indexed functions closest to this code.
    pub fn similar(&mut self, code: &str, functions: &[Function], top: usize) -> Result<Vec<Match>> {
        let vector = self.vectors_of(&[code])?.remove(0);
        let known = self.store()?.vectors()?;
        Ok(nearest(&vector, functions.iter(), &known, top))
    }

    /// Functions that do what `text` says, by meaning and by the words in them.
    pub fn find(&mut self, text: &str, functions: &[Function], top: usize) -> Result<Vec<Match>> {
        let query = self.embed(vec![format!("task: code retrieval | query: {text}")])?.remove(0);
        let known = self.store()?.vectors()?;
        let functions = reusable(functions);
        let mut by_meaning: Vec<(usize, f32)> =
            functions.par_iter().enumerate().filter_map(|(at, function)| known.get(&vector_key(&function.code)).map(|vector| (at, dot(&query, vector)))).collect();
        by_meaning.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        // Each list votes by rank, so their scores need no common scale (reciprocal rank fusion).
        let mut points = vec![0.0; functions.len()];
        let mut score = vec![0.0; functions.len()];
        for (rank, &(at, value)) in by_meaning.iter().enumerate() {
            points[at] += 1.0 / (60 + rank) as f32;
            score[at] = value;
        }
        for (rank, at) in words::rank(text, &functions).into_iter().enumerate() {
            points[at] += 1.0 / (60 + rank) as f32;
        }
        let mut order: Vec<usize> = (0..functions.len()).filter(|&at| points[at] > 0.0).collect();
        order.sort_by(|&a, &b| points[b].total_cmp(&points[a]).then(a.cmp(&b)));
        let mut seen = HashSet::new();
        Ok(order.into_iter().filter(|&at| seen.insert(&functions[at].exact_key)).take(top).map(|at| Match { function: functions[at].clone(), score: score[at] }).collect())
    }

    /// The functions this branch and working copy add, each with what already does the same.
    pub fn check(&mut self, base: Option<&str>, top: usize, work: &Work) -> Result<(Vec<Finding>, usize)> {
        let commit = self.repo.merge_base(base)?;
        let changed = self.repo.changed_since(&commit)?;
        let before = self.repo.functions_at(&commit, &changed.before);
        let functions = self.repo.functions()?;
        let added = added(functions.iter().filter(|function| changed.now.contains(&function.file)), &before);
        if added.is_empty() {
            return Ok((vec![], 0));
        }
        let copied = copies(&added, &functions);
        let ask = worth_advice(&added, &copied);
        let missing = self.update(&functions, &ask, work)?.missing;
        let mut findings: Vec<Finding> = copied;
        findings.extend(self.advise_among(ask, &functions, top)?);
        Ok((findings, missing))
    }

    /// What a file's new content would add: the exact copies, and what deserves advice later.
    /// Needs no model, so an edit can wait for it.
    pub fn check_edit(&self, file: &str, before: &str, after: &str) -> Result<(Vec<Finding>, Vec<Function>)> {
        if !self.repo.includes(file) {
            return Ok((vec![], vec![]));
        }
        let now = extract(file, after);
        let added = added(now.iter(), &extract(file, before));
        if added.is_empty() {
            return Ok((vec![], vec![]));
        }
        let mut others = self.repo.files()?;
        others.remove(file);
        let mut functions = self.repo.functions_in(&others);
        functions.extend(now);
        let copied = copies(&added, &functions);
        let ask = worth_advice(&added, &copied);
        Ok((copied, ask))
    }

    /// What the files written since then add to the code that was there or that git brought: the exact
    /// copies, and what deserves advice. Needs no model.
    pub fn check_written(&self, since: SystemTime) -> Result<(Vec<Finding>, Vec<Function>)> {
        let commits = self.repo.known_since(since)?;
        let mut now = self.repo.changed_since(&commits[0])?.now;
        now.retain(|file| self.repo.written_since(file, since));
        if now.is_empty() || now.len() > MAX_WRITTEN_FILES {
            return Ok((vec![], vec![]));
        }
        let functions = self.repo.functions()?;
        let mut before = vec![];
        let mut new: Option<Vec<Added>> = None;
        for commit in &commits {
            let changed = self.repo.changed_since(commit)?;
            let had = self.repo.functions_at(commit, &changed.before);
            let mut here = added(functions.iter().filter(|function| now.contains(&function.file) && changed.now.contains(&function.file)), &had);
            // Only what no commit has is new.
            if let Some(new) = new {
                here.retain_mut(|one| new.iter().find(|other| other.function.is(&one.function)).map(|other| one.is_new &= other.is_new).is_some());
            }
            before.extend(had);
            new = Some(here);
        }
        let new = new.unwrap_or_default();
        let mut copied = copies(&new, &functions);
        // A rename or a codemod changes both of two copies. They were copies already.
        let key_before = |function: &Function| before.iter().find(|old| old.file == function.file && old.name == function.name).map(|old| &old.exact_key);
        for finding in &mut copied {
            if let Some(key) = key_before(&finding.function) {
                finding.copies.retain(|copy| key_before(copy) != Some(key));
            }
        }
        copied.retain(|finding| !finding.copies.is_empty());
        let ask = worth_advice(&new, &copied);
        Ok((copied, ask))
    }

    /// The queued functions that made it into the working copy.
    pub fn landed(&self, pending: &[Pending]) -> Result<Vec<Function>> {
        let files = pending.iter().map(|function| function.file.clone()).collect();
        Ok(self.repo.functions_in(&files).into_iter().filter(|function| pending.iter().any(|p| p.file == function.file && p.name == function.name)).collect())
    }

    /// What is closest to these functions of the working copy.
    pub fn advise(&mut self, ask: Vec<Function>, top: usize) -> Result<Vec<Finding>> {
        let functions = self.repo.functions()?;
        self.advise_among(ask, &functions, top)
    }

    /// Groups of exact copies, then the closest pairs of the rest.
    pub fn scan(&mut self, functions: &[Function], top: usize) -> Result<(Vec<Vec<Function>>, Vec<Pair>)> {
        let functions: Vec<&Function> = reusable(functions).into_iter().filter(|function| !function.entry && !function.allowed).collect();
        let mut groups: HashMap<&str, Vec<&Function>> = HashMap::new();
        for function in functions.iter().filter(|function| function.tokens >= MIN_COPY_TOKENS) {
            groups.entry(&function.exact_key).or_default().push(function);
        }
        groups.retain(|_, group| group.len() > 1);
        // A copied function brings its inner functions along: report the outer one only.
        let mut copied: HashMap<&str, Vec<&Function>> = HashMap::new();
        for function in groups.values().flatten() {
            copied.entry(&function.file).or_default().push(function);
        }
        let mut copies: Vec<Vec<Function>> = groups
            .values()
            .filter(|group| !group.iter().all(|function| copied[function.file.as_str()].iter().any(|outer| outer.contains(function))))
            .map(|group| group.iter().map(|&function| function.clone()).collect())
            .collect();
        copies.sort_by_key(|group| (std::cmp::Reverse((group.len() - 1) * group[0].tokens), group[0].file.clone(), group[0].start));
        let known = self.store()?.vectors()?;
        Ok((copies, closest_pairs(&functions, &known, top)))
    }

    fn advise_among(&mut self, ask: Vec<Function>, functions: &[Function], top: usize) -> Result<Vec<Finding>> {
        if ask.is_empty() {
            return Ok(vec![]);
        }
        let vectors = self.vectors_of(&ask.iter().map(|function| function.code.as_str()).collect::<Vec<_>>())?;
        let known = self.store()?.vectors()?;
        let findings = ask.into_iter().zip(vectors).map(|(function, vector)| {
            let similar = nearest(&vector, functions.iter().filter(|other| !other.entry && comparable(&function, other)), &known, top);
            Finding { function, copies: vec![], similar }
        });
        Ok(findings.filter(|finding| !finding.similar.is_empty()).collect())
    }

    /// Embeddings of this code, computed and stored when they are new.
    fn vectors_of(&mut self, codes: &[&str]) -> Result<Vec<Vector>> {
        let mut known = self.store()?.vectors()?;
        let mut missing: Vec<&str> = codes.iter().copied().filter(|code| !known.contains_key(&vector_key(code))).collect();
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            let vectors = self.embed(missing.iter().map(|code| embedding_text(code)).collect())?;
            let entries: Vec<(String, Vector)> = missing.iter().map(|code| vector_key(code)).zip(vectors).collect();
            self.store()?.add(&entries)?;
            known.extend(entries);
        }
        Ok(codes.iter().map(|code| known[&vector_key(code)].clone()).collect())
    }

    fn embed(&mut self, texts: Vec<String>) -> Result<Vec<Vector>> {
        if self.embedder.is_none() {
            self.embedder = Some((self.load)()?);
        }
        self.embedder.as_mut().expect("it was just loaded").embed(&texts)
    }
}

/// What other code could call: the only useful answers.
fn reusable(functions: &[Function]) -> Vec<&Function> {
    functions.iter().filter(|function| !function.nested).collect()
}

struct Added {
    function: Function,
    /// False when a function of that name was already in the file: it was edited, not added.
    is_new: bool,
}

/// What `now` has that `before` didn't. Code that only moved is not an addition.
fn added<'a>(now: impl Iterator<Item = &'a Function>, before: &[Function]) -> Vec<Added> {
    let names: HashSet<(&str, &str)> = before.iter().map(|function| (function.file.as_str(), function.name.as_str())).collect();
    let mut had: HashMap<&str, usize> = HashMap::new();
    for function in before {
        *had.entry(&function.exact_key).or_default() += 1;
    }
    now.filter(|function| match had.get_mut(function.exact_key.as_str()) {
        Some(left) if *left > 0 => {
            *left -= 1;
            false
        }
        _ => true,
    })
    .map(|function| Added { function: function.clone(), is_new: !names.contains(&(function.file.as_str(), function.name.as_str())) })
    .collect()
}

fn copies(added: &[Added], functions: &[Function]) -> Vec<Finding> {
    let mut findings: Vec<Finding> = vec![];
    for Added { function, .. } in added {
        if function.entry || function.allowed || function.tokens < MIN_COPY_TOKENS || findings.iter().any(|outer| outer.function.contains(function)) {
            continue;
        }
        let copies: Vec<Function> = functions.iter().filter(|other| other.exact_key == function.exact_key && !other.entry && !other.nested && comparable(function, other)).cloned().collect();
        if !copies.is_empty() {
            findings.push(Finding { function: function.clone(), copies, similar: vec![] });
        }
    }
    findings
}

/// The new functions that are no copy. An inner function is part of its outer one.
fn worth_advice(added: &[Added], copied: &[Finding]) -> Vec<Function> {
    let mut out: Vec<Function> = vec![];
    for Added { function, is_new } in added {
        let covered = copied.iter().any(|copy| copy.function.is(function) || copy.function.contains(function)) || out.iter().any(|outer| outer.contains(function));
        if *is_new && !covered && !function.entry && !function.allowed {
            out.push(function.clone());
        }
    }
    out
}

/// Whether `function` could use `other` instead: not a part of itself, in the same language,
/// and never test code as the answer for product code.
fn comparable(function: &Function, other: &Function) -> bool {
    !function.is(other)
        && !function.contains(other)
        && !other.contains(function)
        && function.file.ends_with(".py") == other.file.ends_with(".py")
        && (function.test || !other.test)
}

/// The best matches, one per code: five copies of the best would hide the next four.
fn nearest<'a>(vector: &[f32], functions: impl Iterator<Item = &'a Function>, known: &HashMap<String, Vector>, top: usize) -> Vec<Match> {
    let mut scored: Vec<(&Function, f32)> = functions.filter(|function| !function.nested).filter_map(|function| known.get(&vector_key(&function.code)).map(|other| (function, dot(vector, other)))).collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut seen = HashSet::new();
    scored.into_iter().filter(|(function, _)| seen.insert(&function.exact_key)).take(top).map(|(function, score)| Match { function: function.clone(), score }).collect()
}

fn closest_pairs(functions: &[&Function], known: &HashMap<String, Vector>, top: usize) -> Vec<Pair> {
    let mut seen = HashSet::new();
    let items: Vec<(&Function, &Vector)> =
        functions.iter().filter(|function| seen.insert(&function.exact_key)).filter_map(|&function| known.get(&vector_key(&function.code)).map(|vector| (function, vector))).collect();
    let best = |mut pairs: Vec<(usize, usize, f32)>| {
        pairs.sort_by(|x, y| y.2.total_cmp(&x.2).then((x.0, x.1).cmp(&(y.0, y.1))));
        pairs.truncate(top);
        pairs
    };
    let pairs = (0..items.len())
        .into_par_iter()
        .fold(Vec::new, |mut pairs, a| {
            let own = (a + 1..items.len()).filter(|&b| comparable(items[a].0, items[b].0)).map(|b| (a, b, dot(items[a].1, items[b].1)));
            pairs.extend(own);
            best(pairs)
        })
        .reduce(Vec::new, |mut x, y| {
            x.extend(y);
            best(x)
        });
    pairs.into_iter().map(|(a, b, score)| Pair { a: items[a].0.clone(), b: items[b].0.clone(), score }).collect()
}

fn embedding_text(code: &str) -> String {
    format!("task: sentence similarity | query: {}", &code[..code.floor_char_boundary(MAX_BYTES)])
}

fn vector_key(code: &str) -> String {
    hash(&format!("{MODEL_ID}\n{}", embedding_text(code)))
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

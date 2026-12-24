use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior, params};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
const UNUSED_DAYS: i64 = 30;
/// An `advise` that has held the queue this long has died.
const BUSY_SECONDS: i64 = 180;

pub type Vector = Vec<f32>;

/// A function the edit hook saw being added, waiting for advice.
#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub file: String,
    pub name: String,
}

/// Embeddings by the hash of the code they came from. It says nothing about
/// which functions exist: that is read from the working copy each time.
pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let mut db = Connection::open(path)?;
        // Several sessions share the file, so wait for each other's writes.
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "journal_mode", "wal")?;
        db.pragma_update(None, "synchronous", "normal")?;
        db.execute_batch(
            "create table if not exists vectors (key text primary key, vector blob not null, used_at integer not null);
             create table if not exists pending (session text not null, file text not null, name text not null, at integer not null, primary key (session, file, name)) without rowid;
             create table if not exists told (session text not null, what text not null, file text not null, name text not null, at integer not null, primary key (session, what, file, name)) without rowid;
             create table if not exists busy (session text primary key, at integer not null) without rowid;",
        )?;
        shrink(&mut db)?;
        Ok(Store { db })
    }

    pub fn vectors(&self) -> Result<HashMap<String, Vector>> {
        let mut query = self.db.prepare("select key, vector from vectors")?;
        let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)))?;
        rows.map(|row| {
            let (key, bytes) = row?;
            Ok((key, bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()))
        })
        .collect()
    }

    pub fn add(&mut self, entries: &[(String, Vector)]) -> Result<()> {
        let now = now();
        let change = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (key, vector) in entries {
            let bytes: Vec<u8> = vector.iter().flat_map(|value| value.to_le_bytes()).collect();
            change.execute("insert into vectors values (?1, ?2, ?3) on conflict (key) do update set used_at = excluded.used_at", params![key, bytes, now])?;
        }
        Ok(change.commit()?)
    }

    /// Marks these as used and deletes what nothing has used for a month.
    pub fn keep<'a>(&mut self, keys: impl Iterator<Item = &'a String>) -> Result<()> {
        self.keep_at(keys, now())
    }

    fn keep_at<'a>(&mut self, keys: impl Iterator<Item = &'a String>, now: i64) -> Result<()> {
        let change = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut touch = change.prepare("update vectors set used_at = ?1 where key = ?2")?;
            for key in keys {
                touch.execute(params![now, key])?;
            }
        }
        change.execute("delete from vectors where used_at < ?1", [now - UNUSED_DAYS * DAY])?;
        change.execute("delete from pending where at < ?1", [now - DAY])?;
        change.execute("delete from told where at < ?1", [now - UNUSED_DAYS * DAY])?;
        Ok(change.commit()?)
    }

    pub fn queue(&mut self, session: &str, functions: &[Pending]) -> Result<()> {
        let change = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for Pending { file, name } in functions {
            change.execute("insert or replace into pending values (?1, ?2, ?3, ?4)", params![session, file, name, now()])?;
        }
        Ok(change.commit()?)
    }

    /// Notes that the session heard this about the function. False when it already had.
    pub fn tell(&mut self, session: &str, what: &str, function: &Pending) -> Result<bool> {
        Ok(self.db.execute("insert or ignore into told values (?1, ?2, ?3, ?4, ?5)", params![session, what, function.file, function.name, now()])? == 1)
    }

    /// Makes this process the only one advising the session. False when another already is:
    /// it will take what was queued meanwhile, so one model is in memory at a time.
    pub fn start_advising(&mut self, session: &str) -> Result<bool> {
        let now = now();
        let change = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        change.execute("delete from busy where at < ?1", [now - BUSY_SECONDS])?;
        let started = change.execute("insert or ignore into busy select ?1, ?2 where exists (select 1 from pending where session = ?1)", params![session, now])? == 1;
        change.commit()?;
        Ok(started)
    }

    /// Everything queued for the session. When nothing is left, this process stops being its adviser.
    pub fn take(&mut self, session: &str) -> Result<Vec<Pending>> {
        let change = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let taken: Vec<Pending> = {
            let mut query = change.prepare("delete from pending where session = ?1 returning file, name")?;
            query.query_map([session], |row| Ok(Pending { file: row.get(0)?, name: row.get(1)? }))?.collect::<Result<_, _>>()?
        };
        if taken.is_empty() {
            change.execute("delete from busy where session = ?1", [session])?;
        }
        change.commit()?;
        Ok(taken)
    }
}

/// Converts an index of twin 0.1.0. Its table was `without rowid`, which spends whole pages
/// on each vector and made the file three times as large.
fn shrink(db: &mut Connection) -> Result<()> {
    let is_old = |db: &Connection| db.query_row("select exists (select 1 from sqlite_master where name = 'vectors' and sql like '%without rowid%')", [], |row| row.get::<_, bool>(0));
    if !is_old(db)? {
        return Ok(());
    }
    let change = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Another process may have converted it while this one waited.
    if is_old(&change)? {
        change.execute_batch(
            "create table smaller (key text primary key, vector blob not null, used_at integer not null);
             insert into smaller select key, vector, used_at from vectors;
             drop table vectors;
             alter table smaller rename to vectors;",
        )?;
    }
    change.commit()?;
    // Gives the space back. When another process is reading, the file stays large but works.
    let _ = db.execute_batch("vacuum");
    Ok(())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("deep/index.sqlite")).unwrap();
        (folder, store)
    }

    #[test]
    fn embeddings_nothing_used_for_a_month_are_deleted() {
        let (_folder, mut store) = store();
        store.add(&[("old".into(), vec![1.0]), ("used".into(), vec![0.5, -2.0])]).unwrap();
        store.keep_at([&"used".to_string()].into_iter(), now() + 31 * DAY).unwrap();
        assert_eq!(store.vectors().unwrap(), HashMap::from([("used".to_string(), vec![0.5, -2.0])]));
    }

    #[test]
    fn an_index_of_the_first_version_is_kept_and_shrinks() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("index.sqlite");
        let entries: Vec<(String, Vector)> = (0..500).map(|at| (format!("{at:064}"), vec![at as f32; 256])).collect();
        let old = Connection::open(&path).unwrap();
        old.execute_batch("create table vectors (key text primary key, vector blob not null, used_at integer not null) without rowid").unwrap();
        for (key, vector) in &entries {
            let bytes: Vec<u8> = vector.iter().flat_map(|value| value.to_le_bytes()).collect();
            old.execute("insert into vectors values (?1, ?2, ?3)", params![key, bytes, now()]).unwrap();
        }
        drop(old);
        let before = std::fs::metadata(&path).unwrap().len();
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.vectors().unwrap(), entries.into_iter().collect());
        store.add(&[("new".into(), vec![1.0])]).unwrap();
        drop(store);
        assert_eq!(Store::open(&path).unwrap().vectors().unwrap().len(), 501);
        let after = std::fs::metadata(&path).unwrap().len();
        assert!(after * 2 < before, "{before} bytes became {after}");
    }

    #[test]
    fn one_adviser_at_a_time_takes_what_its_session_queued() {
        let (_folder, mut store) = store();
        let one = Pending { file: "a.ts".into(), name: "one".into() };
        assert!(!store.start_advising("s").unwrap(), "nothing is queued");
        store.queue("s", std::slice::from_ref(&one)).unwrap();
        store.queue("other", std::slice::from_ref(&one)).unwrap();
        assert!(store.start_advising("s").unwrap());
        assert!(!store.start_advising("s").unwrap(), "already advising");
        assert!(store.start_advising("other").unwrap(), "sessions don't wait for each other");
        assert_eq!(store.take("s").unwrap(), vec![one.clone()]);
        assert_eq!(store.take("s").unwrap(), vec![]);
        store.queue("s", &[one]).unwrap();
        assert!(store.start_advising("s").unwrap(), "free again once the queue was empty");
    }
}

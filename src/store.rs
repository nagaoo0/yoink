use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Result, ToSql};

use crate::indexer::{Collection, Links, Lists, Tag};
use crate::library::File;

pub struct Store(Connection);

#[derive(Default)]
pub struct Changes {
    /// the full new list of roots, if it changed
    pub roots: Option<Vec<String>>,
    pub put: Vec<Arc<File>>,
    pub remove: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.roots.is_none() && self.put.is_empty() && self.remove.is_empty()
    }
}

impl Store {
    pub fn open(data_dir: &Path) -> Result<Store> {
        // if this fails, opening the database reports it
        let _ = std::fs::create_dir_all(data_dir);
        let db = Connection::open(data_dir.join("index.db"))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "pragma journal_mode = wal;
             create table if not exists roots (path text primary key);
             create table if not exists files (
                 path text primary key, size integer not null, modified integer not null
             ) without rowid;
             create table if not exists classes (
                 path text primary key, size integer not null, modified integer not null,
                 class text not null
             ) without rowid;
             create table if not exists favourites (path text primary key);
             create table if not exists collections (id integer primary key, name text not null);
             create table if not exists members (
                 collection integer not null, path text not null, primary key (collection, path)
             ) without rowid;
             create table if not exists tags (
                 name text not null, path text not null, primary key (name, path)
             ) without rowid;
             create table if not exists links (
                 a text not null, b text not null, linked integer not null, primary key (a, b)
             ) without rowid;
             create table if not exists queued (
                 path text primary key, reason text not null, size integer not null,
                 modified integer not null, used_by text not null
             ) without rowid;
             create table if not exists smart (
                 id integer primary key, query text not null
             );",
        )?;
        Ok(Store(db))
    }

    /// opens the index without the right to change it; fails when there is none yet
    pub fn open_read_only(data_dir: &Path) -> Result<Store> {
        let db = Connection::open_with_flags(
            data_dir.join("index.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        Ok(Store(db))
    }

    pub fn load(&self) -> Result<(Vec<String>, Vec<File>)> {
        let roots = self
            .0
            .prepare("select path from roots order by path")?
            .query_map((), |row| row.get(0))?
            .collect::<Result<_>>()?;
        let mut classes: HashMap<String, (i64, i64, String)> = self
            .0
            .prepare("select path, size, modified, class from classes")?
            .query_map((), |row| {
                Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?)))
            })?
            .collect::<Result<_>>()?;
        let mut rows: Vec<(String, i64, i64)> = self
            .0
            .prepare("select path, size, modified from files")?
            .query_map((), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_>>()?;

        // splitting a million paths into words is the slow part, so every core takes a share
        let cores = thread::available_parallelism().map_or(1, |n| n.get());
        let share = rows.len().div_ceil(cores).max(1);
        let mut files: Vec<File> = thread::scope(|scope| {
            let parts: Vec<_> = rows
                .chunks_mut(share)
                .map(|part| {
                    scope.spawn(|| {
                        part.iter_mut()
                            .map(|(path, size, modified)| {
                                File::new(std::mem::take(path), *size as u64, *modified)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|part| part.join().unwrap())
                .collect()
        });
        if !classes.is_empty() {
            for file in &mut files {
                if let Some((size, modified, class)) = classes.remove(&file.path)
                    && (size as u64, modified) == (file.size, file.modified)
                {
                    file.set_class(class);
                }
            }
        }
        Ok((roots, files))
    }

    pub fn load_lists(&self) -> Result<Lists> {
        let favourites = self
            .0
            .prepare("select path from favourites order by path")?
            .query_map((), |row| row.get(0))?
            .collect::<Result<_>>()?;
        let mut members = self
            .0
            .prepare("select path from members where collection = ?1")?;
        let mut smart: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
        if let Ok(mut statement) = self.0.prepare("select id, query from smart") {
            let mut rows = statement.query(())?;
            while let Some(row) = rows.next()? {
                smart.insert(row.get(0)?, row.get(1)?);
            }
        }
        let collections = self
            .0
            .prepare("select id, name from collections")?
            .query_map((), |row| {
                let id: i64 = row.get(0)?;
                let files: BTreeSet<String> = members
                    .query_map([id], |row| row.get(0))?
                    .collect::<Result<_>>()?;
                let query = smart
                    .get(&id)
                    .and_then(|text| serde_json::from_str(text).ok());
                Ok(Collection {
                    id,
                    name: row.get(1)?,
                    files: Arc::new(files),
                    query,
                })
            })?
            .collect::<Result<_>>()?;

        let mut tags: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut statement = self.0.prepare("select name, path from tags")?;
        let mut rows = statement.query(())?;
        while let Some(row) = rows.next()? {
            tags.entry(row.get(0)?).or_default().insert(row.get(1)?);
        }
        let tags = tags
            .into_iter()
            .map(|(name, files)| Tag {
                name,
                files: Arc::new(files),
            })
            .collect();

        let mut links = Links::default();
        let mut statement = self.0.prepare("select a, b, linked from links")?;
        let mut rows = statement.query(())?;
        while let Some(row) = rows.next()? {
            let (a, b): (String, String) = (row.get(0)?, row.get(1)?);
            links.set(&a, &b, row.get(2)?);
        }

        let mut queued = Vec::new();
        // older index files have no queue yet
        if let Ok(mut statement) = self
            .0
            .prepare("select path, reason, size, modified, used_by from queued order by path")
        {
            let mut rows = statement.query(())?;
            while let Some(row) = rows.next()? {
                let used_by: String = row.get(4)?;
                queued.push(crate::indexer::Queued {
                    path: row.get(0)?,
                    reason: row.get(1)?,
                    size: row.get::<_, i64>(2)? as u64,
                    modified: row.get(3)?,
                    used_by: serde_json::from_str(&used_by).unwrap_or_default(),
                });
            }
        }

        Ok(Lists {
            favourites,
            collections,
            tags,
            links: Arc::new(links),
            queued,
        })
    }

    pub fn set_favourite(&mut self, folder: &str, on: bool) -> Result<()> {
        let sql = if on {
            "insert or ignore into favourites values (?1)"
        } else {
            "delete from favourites where path = ?1"
        };
        self.0.execute(sql, [folder])?;
        Ok(())
    }

    pub fn create_collection(
        &mut self,
        id: i64,
        name: &str,
        files: &BTreeSet<String>,
        query: Option<&crate::library::Query>,
    ) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute("insert into collections values (?1, ?2)", (id, name))?;
        {
            let mut add = tx.prepare("insert into members values (?1, ?2)")?;
            for file in files {
                add.execute((id, file))?;
            }
            if let Some(query) = query {
                let text = serde_json::to_string(query).unwrap_or_default();
                tx.execute("insert or replace into smart values (?1, ?2)", (id, text))?;
            }
        }
        tx.commit()
    }

    pub fn rename_collection(&mut self, id: i64, name: &str) -> Result<()> {
        self.0
            .execute("update collections set name = ?2 where id = ?1", (id, name))?;
        Ok(())
    }

    pub fn delete_collection(&mut self, id: i64) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute("delete from members where collection = ?1", [id])?;
        tx.execute("delete from smart where id = ?1", [id])?;
        tx.execute("delete from collections where id = ?1", [id])?;
        tx.commit()
    }

    pub fn add_members(&mut self, id: i64, files: &[String]) -> Result<()> {
        self.each_file("insert or ignore into members values (?1, ?2)", id, files)
    }

    pub fn remove_members(&mut self, id: i64, files: &[String]) -> Result<()> {
        let sql = "delete from members where collection = ?1 and path = ?2";
        self.each_file(sql, id, files)
    }

    pub fn tag(&mut self, name: &str, files: &[String]) -> Result<()> {
        self.each_file("insert or ignore into tags values (?1, ?2)", name, files)
    }

    pub fn untag(&mut self, name: &str, files: &[String]) -> Result<()> {
        let sql = "delete from tags where name = ?1 and path = ?2";
        self.each_file(sql, name, files)
    }

    fn each_file(&mut self, sql: &str, key: impl ToSql, files: &[String]) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut statement = tx.prepare(sql)?;
            for file in files {
                statement.execute((&key, file))?;
            }
        }
        tx.commit()
    }

    /// a pair is stored in both directions, so renaming needs no order between them
    pub fn set_link(&mut self, a: &str, b: &str, linked: bool) -> Result<()> {
        let tx = self.0.transaction()?;
        for pair in [(a, b), (b, a)] {
            tx.execute(
                "insert or replace into links values (?1, ?2, ?3)",
                (pair.0, pair.1, linked),
            )?;
        }
        tx.commit()
    }

    /// writes every path of the lists anew, after files were renamed
    pub fn rewrite_lists(&mut self, lists: &Lists) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute_batch(
            "delete from favourites; delete from members; delete from tags; delete from links;
             delete from queued; delete from smart;",
        )?;
        {
            let mut favourite = tx.prepare("insert into favourites values (?1)")?;
            for folder in &lists.favourites {
                favourite.execute([folder])?;
            }
            let mut member = tx.prepare("insert into members values (?1, ?2)")?;
            let mut smart = tx.prepare("insert into smart values (?1, ?2)")?;
            for collection in &lists.collections {
                for file in collection.files.iter() {
                    member.execute((collection.id, file))?;
                }
                if let Some(query) = &collection.query {
                    let text = serde_json::to_string(query).unwrap_or_default();
                    smart.execute((collection.id, text))?;
                }
            }
            let mut tag = tx.prepare("insert into tags values (?1, ?2)")?;
            for t in &lists.tags {
                for file in t.files.iter() {
                    tag.execute((&t.name, file))?;
                }
            }
            let mut link = tx.prepare("insert into links values (?1, ?2, ?3)")?;
            for (a, b, linked) in lists.links.pairs() {
                link.execute((a, b, linked))?;
            }
            let mut queue = tx.prepare("insert into queued values (?1, ?2, ?3, ?4, ?5)")?;
            for q in &lists.queued {
                let used_by = serde_json::to_string(&q.used_by).unwrap_or_else(|_| "[]".into());
                queue.execute((&q.path, &q.reason, q.size as i64, q.modified, &used_by))?;
            }
        }
        tx.commit()
    }

    pub fn apply(&mut self, changes: &Changes) -> Result<()> {
        let tx = self.0.transaction()?;
        if let Some(roots) = &changes.roots {
            tx.execute("delete from roots", ())?;
            for root in roots {
                tx.execute("insert into roots values (?1)", [root])?;
            }
        }
        {
            let mut remove = tx.prepare("delete from files where path = ?1")?;
            let mut forget = tx.prepare("delete from classes where path = ?1")?;
            for path in &changes.remove {
                remove.execute([path])?;
                forget.execute([path])?;
            }
            let mut class = tx.prepare("insert or replace into classes values (?1, ?2, ?3, ?4)")?;
            let mut put = tx.prepare("insert or replace into files values (?1, ?2, ?3)")?;
            for file in &changes.put {
                put.execute((&file.path, file.size as i64, file.modified))?;
                if let Some(name) = &file.class {
                    class.execute((&file.path, file.size as i64, file.modified, name))?;
                }
            }
        }
        tx.commit()
    }
}

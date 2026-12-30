use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Result, ToSql};

use crate::indexer::{Collection, Links, Lists, Tag};
use crate::library::File;
use crate::marks::{Label, Mark, Marks};
use crate::origins::{Origin, Records, Sell};

pub struct Store(Connection);

const PUT_ORIGIN: &str = "insert or replace into origins values (?1, ?2, ?3, ?4)";
const PUT_SENT: &str = "insert or replace into sent values (?1, ?2, ?3)";

fn sell_number(sell: Sell) -> i64 {
    match sell {
        Sell::Unknown => 0,
        Sell::Yes => 1,
        Sell::Credit => 2,
        Sell::No => 3,
    }
}

fn sell_from(number: i64) -> Sell {
    match number {
        1 => Sell::Yes,
        2 => Sell::Credit,
        3 => Sell::No,
        _ => Sell::Unknown,
    }
}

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

/// what arrived from a team, saved at once
#[derive(Default)]
pub struct Rows {
    /// name, path, on
    pub tags: Vec<(String, String, bool)>,
    pub members: Vec<(i64, String, bool)>,
    /// none takes the pair out
    pub links: Vec<(String, String, Option<bool>)>,
    /// id, name, folder, id in the log
    pub collections: Vec<(i64, String, String, String)>,
    /// collections deleted
    pub gone: Vec<i64>,
    pub marks: Vec<(String, Mark)>,
    /// none takes the entry out
    pub origins: Vec<(String, Option<Origin>)>,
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
             );
             create table if not exists marks (
                 path text primary key, stars integer not null, label text
             ) without rowid;
             create table if not exists origins (
                 path text primary key, source text not null, licence text not null,
                 sell integer not null
             ) without rowid;
             create table if not exists sent (
                 path text not null, target text not null, at integer not null,
                 primary key (path, target)
             ) without rowid;
             create table if not exists team_collections (
                 id integer primary key, folder text not null, cid text not null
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
        self.load_only(&[])
    }

    /// only files with one of these lowercase extensions, all when none are given
    pub fn load_only(&self, extensions: &[String]) -> Result<(Vec<String>, Vec<File>)> {
        let wanted = |path: &str| {
            let ends =
                |(_, end): (&str, &str)| extensions.iter().any(|e| end.eq_ignore_ascii_case(e));
            extensions.is_empty() || path.rsplit_once('.').is_some_and(ends)
        };
        let roots = self
            .0
            .prepare("select path from roots order by path")?
            .query_map((), |row| row.get(0))?
            .collect::<Result<_>>()?;
        let mut classes: HashMap<String, (i64, i64, String)> = HashMap::new();
        let mut statement = self
            .0
            .prepare("select path, size, modified, class from classes")?;
        let mut found = statement.query(())?;
        while let Some(row) = found.next()? {
            let path = row.get_ref(0)?.as_str()?;
            if wanted(path) {
                classes.insert(path.to_owned(), (row.get(1)?, row.get(2)?, row.get(3)?));
            }
        }
        let mut rows: Vec<(String, i64, i64)> = Vec::new();
        let mut statement = self.0.prepare("select path, size, modified from files")?;
        let mut found = statement.query(())?;
        while let Some(row) = found.next()? {
            let path = row.get_ref(0)?.as_str()?;
            if wanted(path) {
                rows.push((path.to_owned(), row.get(1)?, row.get(2)?));
            }
        }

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
                    shared: false,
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

        let mut marks = Marks::new();
        // nor marks
        if let Ok(mut statement) = self.0.prepare("select path, stars, label from marks") {
            let mut rows = statement.query(())?;
            while let Some(row) = rows.next()? {
                let label: Option<String> = row.get(2)?;
                let named = |name: String| {
                    let mut all = Label::ALL.into_iter();
                    all.find(|l| l.name().eq_ignore_ascii_case(&name))
                };
                let mark = Mark {
                    stars: row.get::<_, u8>(1)?.min(5),
                    label: label.and_then(named),
                };
                marks.insert(row.get(0)?, mark);
            }
        }

        let mut records = Records::default();
        // older index files have neither table
        if let Ok(mut statement) = self
            .0
            .prepare("select path, source, licence, sell from origins")
        {
            let mut rows = statement.query(())?;
            while let Some(row) = rows.next()? {
                let origin = Origin {
                    source: row.get(1)?,
                    licence: row.get(2)?,
                    sell: sell_from(row.get(3)?),
                };
                records.origins.insert(row.get(0)?, origin);
            }
        }
        if let Ok(mut statement) = self.0.prepare("select path, target, at from sent") {
            let mut rows = statement.query(())?;
            while let Some(row) = rows.next()? {
                let (path, to): (String, String) = (row.get(0)?, row.get(1)?);
                records.add_sent(&path, &to, row.get(2)?);
            }
        }

        let mut lists = Lists {
            marks: Arc::new(marks),
            favourites,
            collections,
            tags,
            links: Arc::new(links),
            queued,
            records: Arc::new(records),
            ..Lists::default()
        };
        for (id, ..) in self.team_collections()? {
            if let Some(c) = lists.collections.iter_mut().find(|c| c.id == id) {
                c.shared = true;
            }
        }
        Ok(lists)
    }

    /// id, folder and id in the log of each shared collection
    pub fn team_collections(&self) -> Result<Vec<(i64, String, String)>> {
        // older index files have none
        let Ok(mut statement) = self
            .0
            .prepare("select id, folder, cid from team_collections")
        else {
            return Ok(Vec::new());
        };
        let rows = statement.query_map((), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    }

    pub fn share_collection(&mut self, id: i64, folder: &str, cid: &str) -> Result<()> {
        let sql = "insert or replace into team_collections values (?1, ?2, ?3)";
        self.0.execute(sql, (id, folder, cid))?;
        Ok(())
    }

    /// the collections of a team that was left are private again
    pub fn leave_team(&mut self, folder: &str) -> Result<()> {
        self.0
            .execute("delete from team_collections where folder = ?1", [folder])?;
        Ok(())
    }

    pub fn merge(&mut self, rows: &Rows) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut add = tx.prepare("insert or ignore into tags values (?1, ?2)")?;
            let mut remove = tx.prepare("delete from tags where name = ?1 and path = ?2")?;
            for (name, path, on) in &rows.tags {
                let statement = if *on { &mut add } else { &mut remove };
                statement.execute((name, path))?;
            }
            for (id, name, folder, cid) in &rows.collections {
                // the name is new or changed
                if tx.execute("update collections set name = ?2 where id = ?1", (id, name))? == 0 {
                    tx.execute("insert into collections values (?1, ?2)", (id, name))?;
                }
                let sql = "insert or replace into team_collections values (?1, ?2, ?3)";
                tx.execute(sql, (id, folder, cid))?;
            }
            let mut add = tx.prepare("insert or ignore into members values (?1, ?2)")?;
            let mut remove =
                tx.prepare("delete from members where collection = ?1 and path = ?2")?;
            for (id, path, on) in &rows.members {
                let statement = if *on { &mut add } else { &mut remove };
                statement.execute((id, path))?;
            }
            let mut set = tx.prepare("insert or replace into links values (?1, ?2, ?3)")?;
            let mut unset = tx.prepare("delete from links where a = ?1 and b = ?2")?;
            for (a, b, linked) in &rows.links {
                for (a, b) in [(a, b), (b, a)] {
                    match linked {
                        Some(linked) => set.execute((a, b, linked))?,
                        None => unset.execute((a, b))?,
                    };
                }
            }
            for id in &rows.gone {
                tx.execute("delete from members where collection = ?1", [id])?;
                tx.execute("delete from collections where id = ?1", [id])?;
                tx.execute("delete from team_collections where id = ?1", [id])?;
            }
            put_marks(&tx, &rows.marks)?;
            let mut put = tx.prepare(PUT_ORIGIN)?;
            let mut remove = tx.prepare("delete from origins where path = ?1")?;
            for (path, origin) in &rows.origins {
                match origin {
                    Some(o) => put.execute((path, &o.source, &o.licence, sell_number(o.sell)))?,
                    None => remove.execute([path])?,
                };
            }
        }
        tx.commit()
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
        tx.execute("delete from team_collections where id = ?1", [id])?;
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

    /// a default mark takes its row away
    pub fn set_marks(&mut self, marks: &[(String, Mark)]) -> Result<()> {
        let tx = self.0.transaction()?;
        put_marks(&tx, marks)?;
        tx.commit()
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

    /// saves what the records now say about these paths
    pub fn set_origins(&mut self, paths: &[String], records: &Records) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut put = tx.prepare(PUT_ORIGIN)?;
            let mut remove = tx.prepare("delete from origins where path = ?1")?;
            for path in paths {
                match records.origins.get(path) {
                    Some(o) => put.execute((path, &o.source, &o.licence, sell_number(o.sell)))?,
                    None => remove.execute([path])?,
                };
            }
        }
        tx.commit()
    }

    pub fn add_sent(&mut self, files: &[String], to: &str, at: i64) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut put = tx.prepare(PUT_SENT)?;
            for file in files {
                put.execute((file, to, at))?;
            }
        }
        tx.commit()
    }

    pub fn forget_sent(&mut self, files: &[String], to: &str) -> Result<()> {
        let tx = self.0.transaction()?;
        {
            let mut remove = tx.prepare("delete from sent where path = ?1 and target = ?2")?;
            for file in files {
                remove.execute((file, to))?;
            }
        }
        tx.commit()
    }

    /// writes every path of the lists anew, after files were renamed
    pub fn rewrite_lists(&mut self, lists: &Lists) -> Result<()> {
        let tx = self.0.transaction()?;
        tx.execute_batch(
            "delete from favourites; delete from members; delete from tags; delete from links;
             delete from queued; delete from smart; delete from marks; delete from origins;
             delete from sent;",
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
            let mut marked = tx.prepare("insert into marks values (?1, ?2, ?3)")?;
            for (path, mark) in lists.marks.iter() {
                marked.execute((path, mark.stars, stored(mark.label)))?;
            }
            let mut queue = tx.prepare("insert into queued values (?1, ?2, ?3, ?4, ?5)")?;
            for q in &lists.queued {
                let used_by = serde_json::to_string(&q.used_by).unwrap_or_else(|_| "[]".into());
                queue.execute((&q.path, &q.reason, q.size as i64, q.modified, &used_by))?;
            }
            let mut origin = tx.prepare(PUT_ORIGIN)?;
            for (path, o) in &lists.records.origins {
                origin.execute((path, &o.source, &o.licence, sell_number(o.sell)))?;
            }
            let mut sent = tx.prepare(PUT_SENT)?;
            for (path, targets) in &lists.records.sent {
                for (to, at) in targets {
                    sent.execute((path, to, at))?;
                }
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

fn put_marks(db: &Connection, marks: &[(String, Mark)]) -> Result<()> {
    let mut put = db.prepare("insert or replace into marks values (?1, ?2, ?3)")?;
    let mut remove = db.prepare("delete from marks where path = ?1")?;
    for (path, mark) in marks {
        if *mark == Mark::default() {
            remove.execute([path])?;
        } else {
            put.execute((path, mark.stars, stored(mark.label)))?;
        }
    }
    Ok(())
}

fn stored(label: Option<Label>) -> Option<String> {
    label.map(|l| l.name().to_ascii_lowercase())
}

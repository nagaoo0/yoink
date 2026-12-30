//! thumbs.db, which can be deleted without losing anything

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, Result};

use super::VERSION;
use crate::library::File;

#[derive(Debug, PartialEq)]
pub enum Row {
    /// an encoded picture, png when it has see-through parts
    Picture(Vec<u8>),
    /// why there is none
    Failed(String),
}

pub struct Cache(Connection);

impl Cache {
    pub fn open(data_dir: &Path) -> Result<Cache> {
        // if this fails, opening the database reports it
        let _ = std::fs::create_dir_all(data_dir);
        let db = Connection::open(data_dir.join("thumbs.db"))?;
        // several threads read and write at once
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch(
            "pragma journal_mode = wal;
             pragma synchronous = normal;
             create table if not exists thumbs (
                 path text primary key, size integer not null, modified integer not null,
                 version integer not null, picture blob, failure text
             );",
        )?;
        Ok(Cache(db))
    }

    /// for reading beside the app; fails when there is none yet and never makes one
    pub fn open_read_only(data_dir: &Path) -> Result<Cache> {
        let db = Connection::open_with_flags(
            data_dir.join("thumbs.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        db.busy_timeout(Duration::from_secs(1))?;
        Ok(Cache(db))
    }

    /// the row, if it was made from the file as it is now by the makers as they are now
    pub fn get(&self, file: &File) -> Option<Row> {
        let sql = "select picture, failure from thumbs
                   where path = ?1 and size = ?2 and modified = ?3 and version = ?4";
        let key = (&file.path, file.size as i64, file.modified, VERSION);
        self.0
            .query_row(sql, key, |row| {
                Ok(match row.get(0)? {
                    Some(picture) => Row::Picture(picture),
                    None => Row::Failed(row.get(1)?),
                })
            })
            .optional()
            .ok()
            .flatten()
    }

    pub fn has(&self, file: &File) -> bool {
        let sql = "select 1 from thumbs
                   where path = ?1 and size = ?2 and modified = ?3 and version = ?4";
        let key = (&file.path, file.size as i64, file.modified, VERSION);
        self.0.query_row(sql, key, |_| Ok(())).is_ok()
    }

    pub fn put(&self, file: &File, row: &Row) -> Result<()> {
        let (picture, failure) = match row {
            Row::Picture(bytes) => (Some(bytes), None),
            Row::Failed(reason) => (None, Some(reason)),
        };
        self.0.execute(
            "insert or replace into thumbs values (?1, ?2, ?3, ?4, ?5, ?6)",
            (
                &file.path,
                file.size as i64,
                file.modified,
                VERSION,
                picture,
                failure,
            ),
        )?;
        Ok(())
    }

    /// once per `attempt`: files without a picture count as never tried, and hdr pictures too,
    /// as the ones made before attempt 2 have lost their highlights
    pub fn forget_failures(&self, attempt: u32) -> Result<()> {
        let before: u32 = self
            .0
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        if before < attempt {
            self.0.execute(
                "delete from thumbs
                 where picture is null or path like '%.hdr' or path like '%.exr'",
                (),
            )?;
            self.0.pragma_update(None, "user_version", attempt)?;
        }
        Ok(())
    }

    /// size, modified and maker version of every row
    pub fn all(&self) -> Result<HashMap<String, (u64, i64, u32)>> {
        self.0
            .prepare("select path, size, modified, version from thumbs")?
            .query_map((), |row| {
                let size: i64 = row.get(1)?;
                Ok((row.get(0)?, (size as u64, row.get(2)?, row.get(3)?)))
            })?
            .collect()
    }

    pub fn remove(&mut self, paths: &[String]) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let tx = self.0.transaction()?;
        {
            let mut remove = tx.prepare("delete from thumbs where path = ?1")?;
            for path in paths {
                remove.execute([path])?;
            }
        }
        tx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_counts_only_for_the_same_file_and_makers() {
        let dir = std::env::temp_dir().join(format!("yoink-cache-{}", std::process::id()));
        let cache = Cache::open(&dir).unwrap();
        let file = File::new("a.png".into(), 10, 20);
        let broken = File::new("b.png".into(), 1, 2);
        let picture = Row::Picture(vec![1, 2, 3]);
        let failure = Row::Failed("damaged".into());
        cache.put(&file, &picture).unwrap();
        cache.put(&broken, &failure).unwrap();
        assert_eq!(cache.get(&file), Some(picture));
        assert_eq!(cache.get(&broken), Some(failure));
        assert_eq!(cache.get(&File::new("a.png".into(), 11, 20)), None);
        assert!(!cache.has(&File::new("a.png".into(), 10, 21)));
        // a new attempt drops the failure, but only once
        cache.forget_failures(1).unwrap();
        assert!(cache.has(&file) && !cache.has(&broken));
        cache.put(&broken, &Row::Failed("damaged".into())).unwrap();
        cache.forget_failures(1).unwrap();
        assert!(cache.has(&broken));
        cache
            .0
            .execute("update thumbs set version = version - 1", ())
            .unwrap();
        assert_eq!(cache.get(&file), None);
        drop(cache);
        let _ = std::fs::remove_dir_all(dir);
    }
}

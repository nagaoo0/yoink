//! search by look: what every thumbnail shows, as numbers in looks.db

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage, RgbaImage};
use instant_clip_tokenizer::{Token, Tokenizer};
use rten::{Model, RunOptions, ThreadPool, Value};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, Tensor};
use rusqlite::{Connection, OpenFlags};

use crate::library::File;
use crate::thumbs::VERSION;

/// numbers per picture
const LENGTH: usize = 512;
const SIDE: u32 = 224;
const TOKENS: usize = 77;
const BATCH: usize = 8;
/// the grey behind pictures, as in the window
const BACK: u8 = 0x24;

type Vector = [i8; LENGTH];

/// fnv-1a over the path, the size and the time, so a changed file is looked at again
pub fn key(path: &str, size: u64, modified: i64) -> i64 {
    let bytes = path.bytes().chain(size.to_le_bytes());
    let hash = bytes
        .chain(modified.to_le_bytes())
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
    hash as i64
}

pub fn open_db(data_dir: &Path) -> rusqlite::Result<Connection> {
    // if this fails, opening the database reports it
    let _ = std::fs::create_dir_all(data_dir);
    let db = Connection::open(data_dir.join("looks.db"))?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.execute_batch(
        // 15 rows fill a page this size nearly to the end
        "pragma page_size = 8192;
         pragma journal_mode = wal;
         pragma synchronous = normal;
         create table if not exists looks (
             id integer primary key autoincrement, key integer not null, vector blob not null
         );",
    )?;
    Ok(db)
}

/// in one transaction
pub fn store(db: &mut Connection, looks: &[(i64, Vector)]) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    {
        let mut insert = tx.prepare("insert into looks (key, vector) values (?1, ?2)")?;
        for (key, vector) in looks {
            insert.execute((key, vector.map(|v| v as u8)))?;
        }
    }
    tx.commit()
}

fn load(model: &'static [u8]) -> Result<Model, String> {
    Model::load_static_slice(model)
        .map_err(|e| format!("Could not load the search by look model: {e}"))
}

/// the one output of a model with one input, as a flat list
fn run(model: &Model, input: Value, pool: Option<Arc<ThreadPool>>) -> Result<Vec<f32>, String> {
    let failed = |e: &dyn std::fmt::Display| format!("The search by look model failed: {e}");
    let options = RunOptions::default().with_thread_pool(pool);
    let input = vec![(model.input_ids()[0], input.into())];
    let mut output = model
        .run(input, model.output_ids(), Some(options))
        .map_err(|e| failed(&e))?;
    let output: Tensor<f32> = output.remove(0).try_into().map_err(|e| failed(&e))?;
    Ok(output.to_vec())
}

/// the whole picture, centred on grey, as red, green and blue planes from 0 to 1
fn planes(picture: &RgbaImage) -> Vec<f32> {
    let flat = RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let p = picture.get_pixel(x, y);
        let over = |c: u8| {
            let alpha = u32::from(p[3]);
            ((u32::from(c) * alpha + u32::from(BACK) * (255 - alpha) + 127) / 255) as u8
        };
        Rgb([over(p[0]), over(p[1]), over(p[2])])
    });
    let longest = flat.width().max(flat.height()).max(1);
    let fit = |side: u32| ((side * SIDE + longest / 2) / longest).clamp(1, SIDE);
    let (w, h) = (fit(flat.width()), fit(flat.height()));
    let small = imageops::resize(&flat, w, h, FilterType::CatmullRom);
    let mut square = RgbImage::from_pixel(SIDE, SIDE, Rgb([BACK; 3]));
    let (x, y) = ((SIDE - w) / 2, (SIDE - h) / 2);
    imageops::replace(&mut square, &small, x.into(), y.into());
    (0..3)
        .flat_map(|c| square.pixels().map(move |p| f32::from(p[c]) / 255.0))
        .collect()
}

/// start, words, end, then zeros
fn tokens(tokenizer: &Tokenizer, text: &str) -> Vec<i32> {
    let mut words = vec![tokenizer.start_of_text()];
    tokenizer.encode(&text.to_lowercase(), &mut words);
    words.truncate(TOKENS - 1);
    words.push(tokenizer.end_of_text());
    let mut tokens: Vec<i32> = words
        .into_iter()
        .map(Token::to_u16)
        .map(i32::from)
        .collect();
    tokens.resize(TOKENS, 0);
    tokens
}

fn stored(vector: &[f32]) -> Vector {
    let mut out = [0; LENGTH];
    for (out, v) in out.iter_mut().zip(vector) {
        *out = (v * 200.0).round().clamp(-127.0, 127.0) as i8;
    }
    out
}

// widened first, which the compiler turns into much faster code
fn dot(a: &[i8], b: &[i16; LENGTH]) -> i32 {
    let mut wide = [0_i16; LENGTH];
    for (wide, &a) in wide.iter_mut().zip(a) {
        *wide = i16::from(a);
    }
    wide.iter()
        .zip(b)
        .map(|(&a, &b)| i32::from(a) * i32::from(b))
        .sum()
}

// run by `--look-worker <data_dir>`, the child of the app that looks at the pictures
pub fn serve(model: &'static [u8]) {
    crate::thumbs::worker::quiet_crashes();
    let Some(data_dir) = std::env::args_os().nth(2) else {
        return;
    };
    if let Err(e) = look_at_all(Path::new(&data_dir), model) {
        eprintln!("{e}");
    }
}

/// a thumbnail that has not been looked at: its row in thumbs.db and its key
type Todo = (i64, i64);

fn look_at_all(data_dir: &Path, model: &'static [u8]) -> Result<(), String> {
    let db = |e: rusqlite::Error| e.to_string();
    let (todo, total) = todo(data_dir).map_err(db)?;
    if !todo.is_empty() {
        let model = load(model)?;
        let done = Mutex::new(total - todo.len());
        let batches = Mutex::new(todo.chunks(BATCH));
        let gone = AtomicBool::new(false);
        let cores = thread::available_parallelism().map_or(1, |n| n.get());
        thread::scope(|scope| {
            let work = || -> Result<(), String> {
                let thumbs = Connection::open(data_dir.join("thumbs.db")).map_err(db)?;
                thumbs.busy_timeout(Duration::from_secs(10)).map_err(db)?;
                let mut looks = open_db(data_dir).map_err(db)?;
                let pool = Arc::new(ThreadPool::with_num_threads(1));
                while !gone.load(Ordering::Relaxed) {
                    let Some(batch) = lock(&batches).next() else {
                        break;
                    };
                    let found = look_at(&thumbs, &model, &pool, batch)?;
                    store(&mut looks, &found).map_err(db)?;
                    let mut done = lock(&done);
                    *done += batch.len();
                    let mut out = std::io::stdout().lock();
                    let told = writeln!(out, "{} {total}", *done).and_then(|()| out.flush());
                    // the app is gone
                    if told.is_err() {
                        gone.store(true, Ordering::Relaxed);
                    }
                }
                Ok(())
            };
            let threads: Vec<_> = (0..(cores / 4).clamp(1, 4))
                .map(|_| scope.spawn(work))
                .collect();
            threads
                .into_iter()
                .try_for_each(|t| t.join().map_err(|_| "a thread crashed".to_owned())?)
        })?;
        if gone.into_inner() {
            return Ok(());
        }
    }
    forget_gone(data_dir).map_err(db)
}

/// what is left to look at, and how many pictures there are in all
fn todo(data_dir: &Path) -> rusqlite::Result<(Vec<Todo>, usize)> {
    let done: HashSet<i64> = open_db(data_dir)?
        .prepare("select key from looks")?
        .query_map((), |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
    let thumbs = Connection::open_with_flags(data_dir.join("thumbs.db"), flags)?;
    thumbs.busy_timeout(Duration::from_secs(10))?;
    let mut rows = thumbs.prepare(
        "select rowid, path, size, modified from thumbs
         where picture is not null and version = ?1",
    )?;
    let mut rows = rows.query([VERSION])?;
    let (mut todo, mut total) = (Vec::new(), 0);
    while let Some(row) = rows.next()? {
        let path: String = row.get(1)?;
        let key = key(&path, row.get::<_, i64>(2)? as u64, row.get(3)?);
        total += 1;
        if !done.contains(&key) {
            todo.push((row.get(0)?, key));
        }
    }
    Ok((todo, total))
}

/// the pictures are only read now, and one that does not decode is left out
fn look_at(
    thumbs: &Connection,
    model: &Model,
    pool: &Arc<ThreadPool>,
    batch: &[Todo],
) -> Result<Vec<(i64, Vector)>, String> {
    let mut read = thumbs
        .prepare_cached("select path, size, modified, picture from thumbs where rowid = ?1")
        .map_err(|e| e.to_string())?;
    let (mut keys, mut pixels) = (Vec::new(), Vec::new());
    for &(row, wanted) in batch {
        let picture = read.query_row([row], |r| {
            let path: String = r.get(0)?;
            let found = key(&path, r.get::<_, i64>(1)? as u64, r.get(2)?);
            Ok((found, r.get::<_, Option<Vec<u8>>>(3)?))
        });
        // the row may have been replaced since it was listed
        let Ok((found, Some(bytes))) = picture else {
            continue;
        };
        if found == wanted
            && let Ok(picture) = image::load_from_memory(&bytes)
        {
            keys.push(wanted);
            pixels.extend(planes(&picture.into_rgba8()));
        }
    }
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let side = SIDE as usize;
    let input = NdTensor::from_data([keys.len(), 3, side, side], pixels);
    let output = run(model, input.into(), Some(pool.clone()))?;
    let vectors = output.chunks(LENGTH).map(stored);
    Ok(keys.into_iter().zip(vectors).collect())
}

/// drops the looks of files that have left the library
fn forget_gone(data_dir: &Path) -> rusqlite::Result<()> {
    let listed = || -> rusqlite::Result<HashSet<i64>> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
        let index = Connection::open_with_flags(data_dir.join("index.db"), flags)?;
        index.busy_timeout(Duration::from_secs(10))?;
        let mut files = index.prepare("select path, size, modified from files")?;
        let keys = files.query_map((), |row| {
            let path: String = row.get(0)?;
            Ok(key(&path, row.get::<_, i64>(1)? as u64, row.get(2)?))
        })?;
        keys.collect()
    };
    let listed = listed().unwrap_or_default();
    // an index that cannot be read or is empty says nothing about what is gone
    if listed.is_empty() {
        return Ok(());
    }
    let mut db = open_db(data_dir)?;
    // by id, as finding a key goes through the whole table
    let all: Vec<(i64, i64)> = db
        .prepare("select id, key from looks")?
        .query_map((), |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let tx = db.transaction()?;
    for (id, _) in all.iter().filter(|(_, key)| !listed.contains(key)) {
        tx.execute("delete from looks where id = ?1", [id])?;
    }
    tx.commit()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct Rows {
    /// key to the place of its vector
    at: HashMap<i64, u32>,
    vectors: Vec<i8>,
    /// the highest id read
    last: i64,
}

impl Rows {
    /// takes in what was stored since the last time
    fn read(&mut self, data_dir: &Path) -> rusqlite::Result<()> {
        let db = open_db(data_dir)?;
        let sql = "select count(*) from looks where id > ?1";
        let new: i64 = db.query_row(sql, [self.last], |row| row.get(0))?;
        self.at.reserve(new as usize);
        self.vectors.reserve(new as usize * LENGTH);
        let mut rows = db.prepare("select id, key, vector from looks where id > ?1 order by id")?;
        let mut rows = rows.query([self.last])?;
        while let Some(row) = rows.next()? {
            self.last = row.get(0)?;
            // borrowed, a copy per row adds up with a million of them
            let vector = row.get_ref(2)?.as_blob()?;
            if vector.len() != LENGTH {
                continue;
            }
            let next = (self.vectors.len() / LENGTH) as u32;
            let at = *self.at.entry(row.get(1)?).or_insert(next);
            let start = at as usize * LENGTH;
            if at == next {
                self.vectors.resize(start + LENGTH, 0);
            }
            for (to, from) in self.vectors[start..].iter_mut().zip(vector) {
                *to = *from as i8;
            }
        }
        Ok(())
    }

    fn vector(&self, file: &File) -> Option<&[i8]> {
        let at = *self.at.get(&key(&file.path, file.size, file.modified))?;
        self.vectors.get(at as usize * LENGTH..)?.get(..LENGTH)
    }
}

#[derive(Default)]
struct Held {
    rows: Mutex<Rows>,
    text: Mutex<Option<Arc<(Model, Tokenizer)>>>,
}

/// what the app holds to search by look, loaded at the first search
pub struct Looks {
    data_dir: PathBuf,
    text_model: &'static [u8],
    // swapped to forget, so that the window never waits for a search
    held: Mutex<Arc<Held>>,
    /// the last search, none while nobody waits to forget
    used: Mutex<Option<Instant>>,
}

impl Looks {
    pub fn new(data_dir: PathBuf, text_model: &'static [u8]) -> Looks {
        Looks {
            data_dir,
            text_model,
            held: Mutex::default(),
            used: Mutex::default(),
        }
    }

    fn held(&self) -> Arc<Held> {
        lock(&self.held).clone()
    }

    pub fn forget(&self) {
        *lock(&self.held) = Arc::default();
    }

    /// to be called at every search: forgets once there was none for `idle`
    pub fn forget_after(self: &Arc<Looks>, idle: Duration) {
        if lock(&self.used).replace(Instant::now()).is_some() {
            return;
        }
        let looks = self.clone();
        thread::spawn(move || {
            loop {
                let mut used = lock(&looks.used);
                let left = used.map_or(Duration::ZERO, |at| idle.saturating_sub(at.elapsed()));
                if left.is_zero() {
                    *used = None;
                    return looks.forget();
                }
                drop(used);
                thread::sleep(left);
            }
        });
    }

    /// the vector of a description
    pub fn words(&self, text: &str) -> Result<Vec<f32>, String> {
        let held = self.held();
        let loaded = lock(&held.text).clone();
        let text_model = match loaded {
            Some(loaded) => loaded,
            None => {
                let loaded = Arc::new((load(self.text_model)?, Tokenizer::new()));
                *lock(&held.text) = Some(loaded.clone());
                loaded
            }
        };
        let (model, tokenizer) = &*text_model;
        let phrase = format!("a photo of {}", text.trim().to_lowercase());
        let input = NdTensor::from_data([1, TOKENS], tokens(tokenizer, &phrase));
        run(model, input.into(), None)
    }

    /// the vector of a file that has been looked at
    pub fn like(&self, file: &File) -> Result<Vec<f32>, String> {
        let held = self.held();
        let mut rows = lock(&held.rows);
        rows.read(&self.data_dir)
            .map_err(|e| format!("Could not read what the pictures look like: {e}"))?;
        let vector = rows.vector(file);
        let vector = vector.ok_or_else(|| {
            format!(
                "{} has not been looked at yet, try again later.",
                file.name()
            )
        })?;
        Ok(vector.iter().map(|&v| f32::from(v) / 200.0).collect())
    }

    /// the `most` files that look closest to `wanted`, best first
    pub fn rank(&self, files: Vec<Arc<File>>, wanted: &[f32], most: usize) -> Vec<Arc<File>> {
        let held = self.held();
        let mut rows = lock(&held.rows);
        // what was read before still counts
        if let Err(e) = rows.read(&self.data_dir) {
            eprintln!("looks.db: {e}");
        }
        let wanted: [i16; LENGTH] = std::array::from_fn(|i| {
            let v = wanted.get(i).copied().unwrap_or_default();
            (v * 200.0).round().clamp(-127.0, 127.0) as i16
        });
        let cores = thread::available_parallelism().map_or(1, |n| n.get());
        let size = files.len().div_ceil(cores).max(1);
        // the score turned round and the place, so that the smallest is the best
        let mut scored: Vec<(i32, u32)> = thread::scope(|scope| {
            let rows = &*rows;
            let wanted = &wanted;
            let parts: Vec<_> = files
                .chunks(size)
                .enumerate()
                .map(|(part, chunk)| {
                    scope.spawn(move || {
                        let score = |(i, file): (usize, &Arc<File>)| {
                            let vector = rows.vector(file)?;
                            Some((-dot(vector, wanted), (part * size + i) as u32))
                        };
                        chunk
                            .iter()
                            .enumerate()
                            .filter_map(score)
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|p| p.join().unwrap_or_default())
                .collect()
        });
        if most < scored.len() {
            scored.select_nth_unstable(most);
            scored.truncate(most);
        }
        scored.sort_unstable();
        scored
            .into_iter()
            .map(|(_, i)| files[i as usize].clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumbs::cache::{Cache, Row};

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yoink-look-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(path: &str) -> Arc<File> {
        Arc::new(File::new(path.into(), 1, 2))
    }

    fn of(file: &File) -> i64 {
        key(&file.path, file.size, file.modified)
    }

    // leans `x` of the way to the first axis and `y` to the second
    fn leaning(x: i8, y: i8) -> Vector {
        let mut v = [0; LENGTH];
        (v[0], v[1]) = (x, y);
        v
    }

    #[test]
    fn a_changed_file_has_another_key() {
        let one = key("a.png", 1, 2);
        assert_eq!(one, key("a.png", 1, 2));
        for other in [key("b.png", 1, 2), key("a.png", 2, 2), key("a.png", 1, 3)] {
            assert_ne!(one, other);
        }
    }

    #[test]
    fn only_new_rows_are_read() {
        let dir = folder("rows");
        let mut db = open_db(&dir).unwrap();
        store(&mut db, &[(1, leaning(1, -2))]).unwrap();
        let mut rows = Rows::default();
        rows.read(&dir).unwrap();
        assert_eq!((rows.at.len(), rows.last), (1, 1));
        // a changed row that was read already is not read again
        db.execute("update looks set vector = zeroblob(512)", ())
            .unwrap();
        store(&mut db, &[(2, leaning(3, 4))]).unwrap();
        rows.read(&dir).unwrap();
        assert_eq!((rows.at.len(), rows.last), (2, 2));
        assert_eq!(rows.vectors[..2], [1, -2]);
        assert_eq!(rows.vectors[LENGTH..][..2], [3, 4]);
        // one that was stored again takes its old place
        store(&mut db, &[(1, leaning(5, 6))]).unwrap();
        rows.read(&dir).unwrap();
        assert_eq!(rows.vectors.len(), 2 * LENGTH);
        assert_eq!(rows.vectors[..2], [5, 6]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_closest_come_first_and_no_more_than_asked_for() {
        let dir = folder("rank");
        let files = ["far", "near", "none", "middle"].map(file);
        let looks = [
            (of(&files[0]), leaning(0, 127)),
            (of(&files[1]), leaning(127, 0)),
            (of(&files[3]), leaning(90, 90)),
        ];
        store(&mut open_db(&dir).unwrap(), &looks).unwrap();
        let held = Looks::new(dir.clone(), &[]);
        let wanted = held.like(&files[1]).unwrap();
        let names = |most| {
            let ranked = held.rank(files.to_vec(), &wanted, most);
            ranked.iter().map(|f| f.path.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(10), ["near", "middle", "far"]);
        assert_eq!(names(2), ["near", "middle"]);
        assert!(held.like(&files[2]).is_err());
        held.forget();
        assert_eq!(names(1), ["near"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_is_held_goes_a_while_after_the_last_search() {
        let dir = folder("idle");
        let one = file("one");
        store(&mut open_db(&dir).unwrap(), &[(of(&one), leaning(1, 1))]).unwrap();
        let looks = Arc::new(Looks::new(dir.clone(), &[]));
        let held = || lock(&looks.held().rows).at.len();
        for _ in 0..2 {
            looks.forget_after(Duration::from_millis(500));
            looks.like(&one).unwrap();
            assert_eq!(held(), 1);
            let start = Instant::now();
            while held() == 1 {
                assert!(start.elapsed() < Duration::from_secs(10));
                thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn looks_of_files_that_left_go() {
        let dir = folder("gone");
        let index = Connection::open(dir.join("index.db")).unwrap();
        index
            .execute_batch(
                "create table files (path text, size integer, modified integer);
                 insert into files values ('here', 1, 2);",
            )
            .unwrap();
        let looks = ["here", "gone"].map(|path| (of(&file(path)), leaning(1, 1)));
        store(&mut open_db(&dir).unwrap(), &looks).unwrap();
        forget_gone(&dir).unwrap();
        let mut rows = Rows::default();
        rows.read(&dir).unwrap();
        assert_eq!(rows.at.keys().collect::<Vec<_>>(), [&looks[0].0]);
        drop(index);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn text_becomes_tokens() {
        let tokenizer = Tokenizer::new();
        let found = tokens(&tokenizer, "Hi there");
        assert_eq!(found.len(), TOKENS);
        assert_eq!(found[..5], [49406, 1883, 997, 49407, 0]);
        let long = tokens(&tokenizer, &"hi ".repeat(200));
        assert_eq!((long.len(), long[TOKENS - 1]), (TOKENS, 49407));
    }

    #[test]
    fn a_picture_fits_whole_on_grey() {
        let wide = RgbaImage::from_pixel(100, 50, image::Rgba([255, 0, 0, 255]));
        let found = planes(&wide);
        let side = SIDE as usize;
        assert_eq!(found.len(), 3 * side * side);
        let at = |c: usize, x: usize, y: usize| found[c * side * side + y * side + x];
        let grey = f32::from(BACK) / 255.0;
        assert_eq!([at(0, 0, 0), at(1, 0, 55)], [grey, grey]);
        assert_eq!([at(0, 0, 56), at(1, 0, 56)], [1.0, 0.0]);
        assert_eq!([at(0, 223, 167), at(0, 223, 168)], [1.0, grey]);
        let clear = RgbaImage::new(8, 8);
        assert!(planes(&clear).iter().all(|&v| v == grey));
    }

    #[test]
    fn the_model_finds_a_colour() {
        let dir = folder("model");
        let files = ["blue", "red"].map(file);
        let cache = Cache::open(&dir).unwrap();
        for (file, colour) in files.iter().zip([[0, 0, 255, 255], [255, 0, 0, 255]]) {
            let picture = RgbaImage::from_pixel(64, 64, image::Rgba(colour));
            let mut png = std::io::Cursor::new(Vec::new());
            picture.write_to(&mut png, image::ImageFormat::Png).unwrap();
            cache.put(file, &Row::Picture(png.into_inner())).unwrap();
        }
        look_at_all(&dir, include_bytes!("../assets/look/image.onnx")).unwrap();
        let text = include_bytes!("../assets/look/text.onnx");
        let looks = Looks::new(dir.clone(), text);
        for (colour, first) in [("a red square", "red"), ("a blue square", "blue")] {
            let wanted = looks.words(colour).unwrap();
            let length: f32 = wanted.iter().map(|v| v * v).sum();
            assert!((length - 1.0).abs() < 0.01, "{length}");
            assert_eq!(looks.rank(files.to_vec(), &wanted, 1)[0].path, first);
        }
        drop(cache);
        let _ = std::fs::remove_dir_all(dir);
    }
}

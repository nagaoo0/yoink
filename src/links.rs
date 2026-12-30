//! the other files of the same asset: paths written inside a file, and files named alike

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use memchr::{memchr, memmem};

use crate::library::{File, Kind, Library};
use crate::{packed, unreal};

const MAX_LINKS: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// the path is written inside the selected file
    Stored,
    /// only the names agree
    Name,
}

#[derive(Clone, Debug)]
pub struct Link {
    pub file: Arc<File>,
    pub how: How,
}

/// paths written inside the file, as written, with `\` separators.
/// empty when there are none or the file cannot be read
pub fn stored(path: &Path) -> Vec<String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let found = match ext.to_ascii_lowercase().as_str() {
        "fbx" => fbx(path),
        "obj" => obj(path),
        "mtl" => mtl(path),
        "gltf" | "glb" => gltf(path),
        "blend" | "blend1" => blend(path),
        "uasset" | "umap" => packages(path),
        _ => return Vec::new(),
    };
    let mut seen = HashSet::new();
    let mut paths = found.unwrap_or_default();
    for p in &mut paths {
        *p = p.trim().replace('/', "\\");
    }
    paths.retain(|p| !p.is_empty() && seen.insert(p.to_lowercase()));
    paths
}

// ---------------------------------------------------------------- unreal

/// packages such as "/Game/A/B", which `resolve` turns into files
fn packages(path: &Path) -> io::Result<Vec<String>> {
    let package = unreal::read(path).map_err(io::Error::other)?;
    Ok([package.depends, package.soft].concat())
}

// ---------------------------------------------------------------- fbx

const FBX_MAGIC: &[u8] = b"Kaydara FBX Binary  \0";

fn fbx(path: &Path) -> io::Result<Vec<String>> {
    let file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut r = BufReader::new(file);
    let mut head = [0; 27];
    let n = read_up_to(&mut r, &mut head)?;
    let mut out = Vec::new();
    if n == 27 && head.starts_with(FBX_MAGIC) {
        let wide = u32::from_le_bytes(head[23..].try_into().unwrap()) >= 7500;
        fbx_nodes(&mut r, len, wide, 0, &mut out)?;
    } else {
        r.seek(SeekFrom::Start(0))?;
        fbx_ascii(r, &mut out)?;
    }
    Ok(out)
}

/// walks sibling records up to `end`, jumping over everything that cannot hold a path
fn fbx_nodes(
    r: &mut BufReader<fs::File>,
    end: u64,
    wide: bool,
    depth: u32,
    out: &mut Vec<String>,
) -> io::Result<()> {
    let header: u64 = if wide { 25 } else { 13 };
    let mut pos = r.stream_position()?;
    while pos + header <= end {
        let mut h = [0; 25];
        r.read_exact(&mut h[..header as usize])?;
        let next = if wide { le(&h[..8]) } else { le(&h[..4]) };
        // a null record ends the list
        if next == 0 {
            break;
        }
        let mut name = vec![0; h[header as usize - 1] as usize];
        r.read_exact(&mut name)?;
        let props = if wide { le(&h[16..24]) } else { le(&h[8..12]) };
        let body = pos + header + name.len() as u64;
        if next > end || next < body || props > next - body {
            return Err(io::ErrorKind::InvalidData.into());
        }
        match (depth, name.as_slice()) {
            (0, b"Objects") | (1, b"Texture" | b"Video") => {
                r.seek_relative(props as i64)?;
                fbx_nodes(r, next, wide, depth + 1, out)?;
            }
            (2, b"FileName" | b"Filename" | b"RelativeFilename") if props >= 5 => {
                let mut value = vec![0; props.min(4096) as usize];
                r.read_exact(&mut value)?;
                if value[0] == b'S' {
                    let n = le(&value[1..5]) as usize;
                    let text = &value[5..value.len().min(5 + n)];
                    out.push(String::from_utf8_lossy(text).into_owned());
                }
            }
            _ => {}
        }
        let at = r.stream_position()?;
        r.seek_relative(next as i64 - at as i64)?;
        pos = next;
    }
    Ok(())
}

/// ascii files keep the textures behind the geometry, so the whole file is scanned
fn fbx_ascii(mut r: impl Read, out: &mut Vec<String>) -> io::Result<()> {
    // FileName, Filename and RelativeFilename
    let key = memmem::Finder::new(b"ame:");
    let mut buf = vec![0; 1 << 20];
    let mut kept = 0;
    loop {
        let n = read_up_to(&mut r, &mut buf[kept..])?;
        let data = &buf[..kept + n];
        // only whole lines are searched, the rest waits for the next read
        let whole = match memchr::memrchr(b'\n', data) {
            Some(i) if n > 0 => i + 1,
            _ => data.len(),
        };
        for at in key.find_iter(&data[..whole]) {
            if at < 4 || !data[at - 4..at].eq_ignore_ascii_case(b"ilen") {
                continue;
            }
            let rest = &data[at + 4..whole];
            let line = &rest[..memchr(b'\n', rest).unwrap_or(rest.len())];
            let mut quoted = line.split(|&b| b == b'"');
            if let Some(value) = quoted.nth(1) {
                out.push(String::from_utf8_lossy(value).into_owned());
            }
        }
        if n == 0 {
            return Ok(());
        }
        kept = data.len() - whole;
        // a line longer than the buffer holds no file name
        if kept == buf.len() {
            kept = 0;
        }
        buf.copy_within(whole..whole + kept, 0);
    }
}

// ---------------------------------------------------------------- obj and mtl

fn obj(path: &Path) -> io::Result<Vec<String>> {
    // exporters write mtllib first, the geometry behind it is never read
    let mut head = vec![0; 1 << 16];
    let n = read_up_to(&mut fs::File::open(path)?, &mut head)?;
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(&head[..n]).lines() {
        let Some(name) = line.trim().strip_prefix("mtllib ") else {
            continue;
        };
        let name = name.trim().replace('\\', "/");
        let dir = name.rfind('/').map_or("", |i| &name[..=i]);
        let beside = path.parent().unwrap_or(Path::new("")).join(&name);
        out.push(name.clone());
        for map in mtl(&beside).unwrap_or_default() {
            // maps are relative to the mtl, not to the obj
            if map.contains(':') || map.starts_with(['/', '\\']) {
                out.push(map);
            } else {
                out.push(format!("{dir}{map}"));
            }
        }
    }
    Ok(out)
}

fn mtl(path: &Path) -> io::Result<Vec<String>> {
    let mut text = Vec::new();
    fs::File::open(path)?.take(4 << 20).read_to_end(&mut text)?;
    let mut out = Vec::new();
    for line in String::from_utf8_lossy(&text).lines() {
        let Some((key, mut rest)) = line.trim().split_once([' ', '\t']) else {
            continue;
        };
        let key = key.to_ascii_lowercase();
        if !key.starts_with("map_") && !["bump", "disp", "decal", "norm", "refl"].contains(&&*key) {
            continue;
        }
        // options come first, the file name is the rest and may hold spaces
        rest = rest.trim_start();
        while rest.starts_with('-') {
            let (option, after) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
            rest = after.trim_start();
            let (least, most) = match option {
                "-o" | "-s" | "-t" => (1, 3),
                "-mm" => (2, 2),
                _ => (1, 1),
            };
            for i in 0..most {
                let (value, after) = rest.split_once([' ', '\t']).unwrap_or((rest, ""));
                if i >= least && value.parse::<f32>().is_err() {
                    break;
                }
                rest = after.trim_start();
            }
        }
        out.push(rest.to_owned());
    }
    Ok(out)
}

// ---------------------------------------------------------------- gltf

fn gltf(path: &Path) -> io::Result<Vec<String>> {
    let mut file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = [0; 20];
    let n = read_up_to(&mut file, &mut head)?;
    // a glb starts with its json chunk, the binary data behind it is never read
    let json_len = if n == 20 && head.starts_with(b"glTF") {
        le(&head[12..16]).min(len)
    } else {
        file.seek(SeekFrom::Start(0))?;
        len
    };
    let mut json = Vec::new();
    file.take(json_len.min(128 << 20)).read_to_end(&mut json)?;
    let json: serde_json::Value = serde_json::from_slice(&json)?;
    let uris = ["images", "buffers"].into_iter().flat_map(|list| {
        let items = json[list].as_array().map_or(&[][..], Vec::as_slice);
        items.iter().filter_map(|item| item["uri"].as_str())
    });
    Ok(uris
        .filter(|uri| !uri.starts_with("data:"))
        .map(unescape)
        .collect())
}

/// %20 and friends
fn unescape(uri: &str) -> String {
    let mut out = Vec::new();
    let mut rest = uri.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail
            .get(..2)
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) if *first == b'%' => {
                out.push(byte);
                rest = &tail[2..];
            }
            _ => {
                out.push(*first);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------- blend

/// a stream that can jump ahead, which is all a walk over the blocks needs
trait Source: Read {
    fn skip(&mut self, n: u64) -> io::Result<()>;
}

impl Source for BufReader<fs::File> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        self.seek_relative(n as i64)
    }
}

impl Source for flate2::read::MultiGzDecoder<fs::File> {
    fn skip(&mut self, n: u64) -> io::Result<()> {
        io::copy(&mut self.take(n), &mut io::sink()).map(drop)
    }
}

/// blender writes zstd as many small frames with a table of their sizes at the
/// end, so frames that are jumped over are never decompressed
struct Frames {
    file: fs::File,
    /// per frame: offset in the file, packed and unpacked size
    table: Vec<(u64, u32, u32)>,
    next: usize,
    data: Vec<u8>,
    at: usize,
}

impl Frames {
    fn open(mut file: fs::File) -> io::Result<Frames> {
        let bad = || io::Error::from(io::ErrorKind::InvalidData);
        let len = file.seek(SeekFrom::End(-9))? + 9;
        let mut foot = [0; 9];
        file.read_exact(&mut foot)?;
        if le(&foot[5..]) != 0x8F92_EAB1 {
            return Err(bad());
        }
        let count = le(&foot[..4]);
        let entry = if foot[4] & 0x80 != 0 { 12 } else { 8 };
        let size = count * entry;
        if size + 9 > len {
            return Err(bad());
        }
        file.seek(SeekFrom::Start(len - 9 - size))?;
        let mut raw = vec![0; size as usize];
        file.read_exact(&mut raw)?;
        let mut offset = 0;
        let table = raw.chunks_exact(entry as usize).map(|e| {
            let frame = (offset, le(&e[..4]) as u32, le(&e[4..8]) as u32);
            offset += u64::from(frame.1);
            frame
        });
        let table = table.collect();
        Ok(Frames {
            file,
            table,
            next: 0,
            data: Vec::new(),
            at: 0,
        })
    }

    fn load(&mut self) -> io::Result<()> {
        let Some(&(offset, packed, unpacked)) = self.table.get(self.next) else {
            return Err(io::ErrorKind::UnexpectedEof.into());
        };
        if packed > 64 << 20 || unpacked > 64 << 20 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut raw = vec![0; packed as usize];
        self.file.seek(SeekFrom::Start(offset))?;
        self.file.read_exact(&mut raw)?;
        self.data.clear();
        ruzstd::decoding::StreamingDecoder::new(raw.as_slice())
            .map_err(io::Error::other)?
            .take(u64::from(unpacked))
            .read_to_end(&mut self.data)?;
        self.next += 1;
        self.at = 0;
        Ok(())
    }
}

impl Read for Frames {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.data.len() {
            if self.next == self.table.len() {
                return Ok(0);
            }
            self.load()?;
        }
        let n = buf.len().min(self.data.len() - self.at);
        buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

impl Source for Frames {
    fn skip(&mut self, mut n: u64) -> io::Result<()> {
        let here = (self.data.len() - self.at) as u64;
        if n <= here {
            self.at += n as usize;
            return Ok(());
        }
        n -= here;
        self.data.clear();
        self.at = 0;
        while let Some(&(_, _, unpacked)) = self.table.get(self.next) {
            if n < u64::from(unpacked) {
                self.load()?;
                self.at = (n as usize).min(self.data.len());
                return Ok(());
            }
            n -= u64::from(unpacked);
            self.next += 1;
        }
        Ok(())
    }
}

fn blend(path: &Path) -> io::Result<Vec<String>> {
    let mut file = fs::File::open(path)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    match magic {
        [0x1f, 0x8b, ..] => blend_blocks(flate2::read::MultiGzDecoder::new(file)),
        [0x28, 0xb5, 0x2f, 0xfd] => blend_blocks(Frames::open(file)?),
        _ => blend_blocks(BufReader::new(file)),
    }
}

/// the datablocks that point at a file
const BLEND_CODES: [&[u8; 4]; 7] = [
    b"IM\0\0", b"LI\0\0", b"SO\0\0", b"MC\0\0", b"VF\0\0", b"CF\0\0", b"VO\0\0",
];

fn blend_blocks(mut r: impl Source) -> io::Result<Vec<String>> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut head = [0; 12];
    r.read_exact(&mut head)?;
    if !head.starts_with(b"BLENDER") {
        return Err(bad());
    }
    // blender 5: "BLENDER17-01v0500", older: "BLENDER-v402"
    let new = head[7].is_ascii_digit();
    let (pointer, endian) = if new {
        r.skip(5)?;
        (if head[9] == b'-' { 8 } else { 4 }, b'v')
    } else {
        (if head[7] == b'-' { 8 } else { 4 }, head[8])
    };
    // big endian files are from another age
    if endian != b'v' {
        return Err(bad());
    }

    let mut blocks = Vec::new();
    let dna = loop {
        let mut b = [0; 32];
        let size = if new { 32 } else { 16 + pointer };
        r.read_exact(&mut b[..size])?;
        let code: [u8; 4] = b[..4].try_into().unwrap();
        let (len, sdna) = if new {
            (le(&b[16..24]), le(&b[4..8]))
        } else {
            (le(&b[4..8]), le(&b[8 + pointer..12 + pointer]))
        };
        if &code == b"ENDB" {
            return Err(bad());
        }
        let is_dna = &code == b"DNA1";
        if is_dna || BLEND_CODES.contains(&&code) {
            if len > 16 << 20 {
                return Err(bad());
            }
            let mut data = vec![0; len as usize];
            r.read_exact(&mut data)?;
            if is_dna {
                break data;
            }
            blocks.push((sdna as usize, data));
        } else {
            r.skip(len)?;
        }
    };

    let structs = sdna(&dna, pointer).ok_or_else(bad)?;
    let mut out = Vec::new();
    for (nr, data) in blocks {
        let Some(fields) = structs.get(nr) else {
            continue;
        };
        let get = |name: &str| {
            let &(offset, size) = fields.get(name)?;
            data.get(offset..offset + size)
        };
        // packed into the blend, nothing on disk is needed
        let packed = ["*packedfile", "packedfiles"]
            .iter()
            .any(|f| get(f).is_some_and(|b| b.iter().take(pointer).any(|&b| b != 0)));
        // before 2.9 the path was called name; libraries then also had a filepath
        let text = get("name")
            .filter(|b| b.len() >= 240)
            .or_else(|| get("filepath"));
        let Some(text) = text.filter(|_| !packed) else {
            continue;
        };
        let text = &text[..memchr(0, text).unwrap_or(text.len())];
        let text = String::from_utf8_lossy(text);
        // the fonts and environment lights blender ships are not part of an asset
        let shipped = text.contains("datafiles");
        if text != "<builtin>" && !shipped {
            // two slashes mean next to the blend
            let text = text.strip_prefix("//").unwrap_or(&text);
            out.push(text.replace("<UDIM>", "1001"));
        }
    }
    Ok(out)
}

/// field name without array brackets -> offset and size
type Fields<'a> = HashMap<&'a str, (usize, usize)>;

/// the file's own description of its structs
fn sdna(dna: &[u8], pointer: usize) -> Option<Vec<Fields<'_>>> {
    let mut at = 4;
    let tag = |at: &mut usize, name: &[u8]| {
        *at = at.next_multiple_of(4);
        let found = dna.get(*at..*at + 4)? == name;
        *at += 4;
        found.then_some(())
    };
    let int = |at: &mut usize, n: usize| {
        let v = le(dna.get(*at..*at + n)?) as usize;
        *at += n;
        Some(v)
    };
    let strings = |at: &mut usize| {
        let count = int(at, 4)?;
        let mut all = Vec::new();
        for _ in 0..count {
            let rest = dna.get(*at..)?;
            let end = memchr(0, rest)?;
            all.push(std::str::from_utf8(&rest[..end]).ok()?);
            *at += end + 1;
        }
        Some(all)
    };
    tag(&mut at, b"NAME")?;
    let names = strings(&mut at)?;
    tag(&mut at, b"TYPE")?;
    let types = strings(&mut at)?.len();
    tag(&mut at, b"TLEN")?;
    let mut lengths = Vec::new();
    for _ in 0..types {
        lengths.push(int(&mut at, 2)?);
    }
    tag(&mut at, b"STRC")?;
    let mut structs = Vec::new();
    for _ in 0..int(&mut at, 4)? {
        int(&mut at, 2)?;
        let mut fields = Fields::new();
        let mut offset = 0;
        for _ in 0..int(&mut at, 2)? {
            let kind = int(&mut at, 2)?;
            let name = *names.get(int(&mut at, 2)?)?;
            let count = name
                .split('[')
                .skip(1)
                .filter_map(|n| n.trim_end_matches(']').parse::<usize>().ok())
                .try_fold(1usize, |a, n| a.checked_mul(n))?;
            let one = if name.starts_with(['*', '(']) {
                pointer
            } else {
                *lengths.get(kind)?
            };
            let size = one.checked_mul(count)?;
            fields.insert(name.split('[').next()?, (offset, size));
            offset = offset.checked_add(size)?;
        }
        structs.push(fields);
    }
    Some(structs)
}

// ---------------------------------------------------------------- finding

/// stored paths first, then files named like this one, closest first
pub fn find(library: &Library, file: &File, stored: &[String]) -> Vec<Link> {
    let mut seen = HashSet::from([file.path.as_str()]);
    let mut links = Vec::new();
    for found in resolve(library, file, stored).into_iter().flatten() {
        if seen.insert(&found.path) {
            links.push(Link {
                file: found.clone(),
                how: How::Stored,
            });
        }
    }
    for found in named_alike(library, file) {
        if seen.insert(&found.path) {
            links.push(Link {
                file: found.clone(),
                how: How::Name,
            });
        }
    }
    links.truncate(MAX_LINKS);
    links
}

/// stored paths that lead to nothing in the library, one per file name
/// (fbx writes an absolute and a relative path for the same texture)
pub fn missing(library: &Library, file: &File, stored: &[String]) -> Vec<String> {
    let found = resolve(library, file, stored);
    // of a package's needs only the project's own are surely meant to be here
    let ours = |p: &str| !unreal::is_package(&file.path) || p.starts_with(r"\Game\");
    let name = |p: &str| file_name(p).to_lowercase();
    let mut known: HashSet<String> = stored
        .iter()
        .zip(&found)
        .filter(|(_, f)| f.is_some())
        .map(|(p, _)| name(p))
        .collect();
    stored
        .iter()
        .filter(|p| ours(p) && known.insert(name(p)))
        .cloned()
        .collect()
}

/// of the names that are not in the index, those that are not on disk either.
/// a file often holds several paths to the same texture, any of them will do
pub fn gone(file: &Path, stored: &[String], missing: Vec<String>) -> Vec<String> {
    let dir = file.parent().unwrap_or(Path::new(""));
    let remote = |p: &str| p.starts_with(r"\\") && !file.to_string_lossy().starts_with(r"\\");
    missing
        .iter()
        .map(|m| file_name(m))
        .filter(|name| {
            // a server that does not answer says nothing either way
            let mut local = stored
                .iter()
                .filter(|p| file_name(p).eq_ignore_ascii_case(name) && !remote(p))
                .peekable();
            local.peek().is_some() && local.all(|p| matches!(dir.join(p).try_exists(), Ok(false)))
        })
        .map(str::to_owned)
        .collect()
}

/// per stored path the file it means: exactly that path, else the closest of that name
fn resolve<'a>(library: &'a Library, file: &File, stored: &[String]) -> Vec<Option<&'a Arc<File>>> {
    if stored.is_empty() {
        return Vec::new();
    }
    // files only link to files in the same zip, or to none that is packed
    let zip = |path| packed::zip_in(&library.files, path);
    let own = zip(&file.path);
    if unreal::is_package(&file.path) {
        let one = |p: &String| {
            let found = unreal::resolve(&p.replace('\\', "/"), &file.path, &library.files);
            found.filter(|f| zip(&f.path) == own)
        };
        return stored.iter().map(one).collect();
    }
    let dir = folder(&file.path);
    let stem = stem(file.name());
    let wanted: Vec<(String, &str)> = stored
        .iter()
        .map(|p| (absolute(dir, p), file_name(p)))
        .collect();
    // exact path beats any distance
    let mut best: Vec<Option<(u32, &Arc<File>)>> = vec![None; stored.len()];
    for other in &library.files {
        for ((full, name), best) in wanted.iter().zip(&mut best) {
            // the name first: most files differ in length and are never looked into
            if !same(other.name(), name) || zip(&other.path) != own {
                continue;
            }
            let rank = if same(&other.path, full) {
                Some(0)
            } else {
                distance(library, dir, folder(&other.path), &stem, true).map(|d| d + 1)
            };
            if let Some(rank) = rank
                && best.is_none_or(|(b, _)| rank < b)
            {
                *best = Some((rank, other));
            }
        }
    }
    best.into_iter().map(|b| b.map(|(_, f)| f)).collect()
}

fn named_alike<'a>(library: &'a Library, file: &File) -> Vec<&'a Arc<File>> {
    let stem = stem(file.name());
    if GENERIC.split(' ').any(|g| g == stem) {
        return Vec::new();
    }
    let first = stem.split('_').next().unwrap_or("").as_bytes();
    let dir = folder(&file.path);
    // nothing outside the folder two levels up can be near
    let top = format!("{}\\", folder(folder(dir)));
    let start = library.files.partition_point(|f| f.path < top);
    // files of a folder follow each other, so its distance is worked out once
    let mut last = ("", None);
    let mut found: Vec<(u32, &Arc<File>)> = Vec::new();
    for other in library.files[start..]
        .iter()
        .take_while(|f| f.path.starts_with(&top))
    {
        let of_an_asset = matches!(
            other.kind,
            Kind::Model | Kind::Texture | Kind::Work | Kind::Engine | Kind::Material
        );
        // cheap test first, most files fail it
        if !(of_an_asset || other.kind == file.kind) || !contains(other.name().as_bytes(), first) {
            continue;
        }
        let to = folder(&other.path);
        if to != last.0 {
            last = (to, distance(library, dir, to, &stem, false));
        }
        if let Some(d) = last.1
            && self::stem(other.name()) == stem
            && packed::zip_in(&library.files, &other.path)
                == packed::zip_in(&library.files, &file.path)
        {
            found.push((d, other));
        }
    }
    found.sort_by_key(|&(d, f)| (d, &f.path));
    found.into_iter().map(|(_, f)| f).collect()
}

/// folder words that say what kind of file is inside, not which asset.
/// one of these is enough: `Chair_Textures`
const FORMATS: &str = "textures texture tex maps fbx obj glb gltf blend stl usd abc c4d zbrush \
    ztl ztools substance spp";

/// words that also turn up in the names of packs, so the whole folder name has
/// to consist of them: `Source_Files`, not `Animal_Models_Pack`
const ROLES: &str = "map blender max maya source sources src export exports exported model models \
    mesh meshes geo lowpoly highpoly low high poly lp hp materials material render renders \
    preview previews 1k 2k 4k 8k unreal ue ue4 ue5 unity files work wip scenes scene png jpg \
    tga tif exr";

/// names that say nothing about the asset
const GENERIC: &str = "untitled scene model mesh texture material image preview thumbnail render \
    readme license default new test object cube diffuse albedo basecolor normal roughness";

/// how far apart two folders are, None when they are not the same asset's.
/// up at most two levels, and the first step down from there must be a folder
/// like textures or fbx: a sibling with any other name is another asset.
/// a stored path may also go anywhere below its own folder.
fn distance(library: &Library, from: &str, to: &str, stem: &str, stored: bool) -> Option<u32> {
    let mut base = from;
    for up in 0..=2 {
        let below = if to.len() == base.len() && same(to, base) {
            Some("")
        } else {
            to.get(..base.len())
                .filter(|head| same(head, base))
                .and_then(|_| to[base.len()..].strip_prefix('\\'))
        };
        // a library root holds everything, so it is nobody's asset folder
        let is_root = library
            .roots
            .iter()
            .any(|r| same(r.trim_end_matches('\\'), base));
        if let Some(below) = below
            && (up == 0 || !is_root || below.is_empty())
        {
            let down = below.split('\\').filter(|s| !s.is_empty()).count() as u32;
            let first = below.split('\\').next().unwrap_or("");
            let fits =
                down == 0 || (stored && up == 0) || is_role(first) || self::stem(first) == stem;
            return fits.then_some(up * 2 + down);
        }
        base = folder(base);
    }
    None
}

fn is_role(dir: &str) -> bool {
    let dir = dir.to_lowercase();
    let mut words = dir
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty());
    let is = |list: &str, word: &str| list.split_whitespace().any(|w| w == word);
    words.clone().any(|w| is(FORMATS, w)) || words.all(|w| is(FORMATS, w) || is(ROLES, w))
}

/// the name without extension and without what only tells variants apart,
/// words joined by `_`
fn stem(name: &str) -> String {
    let name = name
        .rsplit_once('.')
        .map_or(name, |(s, _)| s)
        .to_lowercase();
    let mut words: Vec<&str> = name
        .split(['_', '-', ' ', '.'])
        .filter(|w| !w.is_empty())
        .collect();
    // unreal style: T_Chair_D belongs to SM_Chair
    let unreal_texture = words.first() == Some(&"t");
    if words.len() > 1 && ["t", "sm", "sk", "m", "mi"].contains(&words[0]) {
        words.remove(0);
    }
    while words.len() > 1 {
        let last = words[words.len() - 1];
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let version = last.strip_prefix('v').is_some_and(number);
        // tiles of a udim set
        let udim = last.len() == 4 && last.starts_with("10") && number(last);
        let letter = unreal_texture && ["d", "n", "r", "m"].contains(&last);
        if !(version || udim || letter || SUFFIXES.split_whitespace().any(|s| s == last)) {
            break;
        }
        words.pop();
        // two word forms
        let before = match last {
            "color" | "colour" => "base",
            "occlusion" => "ambient",
            "poly" => "low high",
            _ => "",
        };
        if words.len() > 1 && before.split(' ').any(|b| b == words[words.len() - 1]) {
            words.pop();
        }
    }
    words.join("_")
}

const SUFFIXES: &str = "albedo basecolor basecolour color colour col diffuse diff normal normals \
    nrm nor roughness rough metallic metalness height displacement disp bump ao occlusion \
    ambientocclusion opacity alpha emissive emission specular spec gloss glossiness orm mask \
    curvature thickness cavity opengl directx gl dx 1k 2k 4k 8k 16k 512 1024 2048 4096 8192 \
    lowpoly highpoly low high lp hp poly";

/// a stored path as a full path, with `.` and `..` worked out
fn absolute(dir: &str, path: &str) -> String {
    let full = if path.contains(':') || path.starts_with("\\\\") {
        path.to_owned()
    } else {
        format!("{dir}\\{}", path.trim_start_matches('\\'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('\\') {
        match part {
            "." => {}
            ".." => drop(parts.pop()),
            _ => parts.push(part),
        }
    }
    parts.join("\\")
}

fn folder(path: &str) -> &str {
    path.rfind('\\').map_or(path, |i| &path[..i])
}

fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

/// windows paths ignore case; accented letters only match exactly
fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn contains(hay: &[u8], lower: &[u8]) -> bool {
    // non ascii words are left to the full comparison
    lower.is_empty()
        || !lower.is_ascii()
        || hay
            .windows(lower.len())
            .any(|w| w.eq_ignore_ascii_case(lower))
}

fn le(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0, |v, &b| v << 8 | u64::from(b))
}

fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(got) => n += got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a folder of its own per test
    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("yoink-links-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(name: &str, data: &[u8]) -> Vec<String> {
        let path = temp(name).join(name);
        fs::write(&path, data).unwrap();
        stored(&path)
    }

    fn node(
        at: usize,
        name: &str,
        props: &[u8],
        children: &[Box<dyn Fn(usize) -> Vec<u8>>],
    ) -> Vec<u8> {
        let mut body = Vec::new();
        let start = at + 13 + name.len() + props.len();
        for child in children {
            body.extend(child(start + body.len()));
        }
        if !children.is_empty() {
            body.extend([0; 13]);
        }
        let end = (start + body.len()) as u32;
        let mut out = end.to_le_bytes().to_vec();
        out.extend(1u32.to_le_bytes());
        out.extend((props.len() as u32).to_le_bytes());
        out.push(name.len() as u8);
        out.extend(name.as_bytes());
        out.extend(props);
        out.extend(body);
        out
    }

    fn leaf(name: &'static str, text: &'static str) -> Box<dyn Fn(usize) -> Vec<u8>> {
        Box::new(move |at| {
            let mut props = vec![b'S'];
            props.extend((text.len() as u32).to_le_bytes());
            props.extend(text.as_bytes());
            node(at, name, &props, &[])
        })
    }

    fn parent(
        name: &'static str,
        children: Vec<Box<dyn Fn(usize) -> Vec<u8>>>,
    ) -> Box<dyn Fn(usize) -> Vec<u8>> {
        Box::new(move |at| node(at, name, &[], &children))
    }

    #[test]
    fn binary_fbx() {
        let mut data = FBX_MAGIC.to_vec();
        data.extend([0x1a, 0]);
        data.extend(7400u32.to_le_bytes());
        let objects = parent(
            "Objects",
            vec![
                parent("Geometry", vec![leaf("FileName", "not me")]),
                parent(
                    "Texture",
                    vec![
                        leaf("FileName", "C:/a/wood.png"),
                        leaf("RelativeFilename", "t\\wood.png"),
                    ],
                ),
                parent("Video", vec![leaf("Filename", "C:/a/wood.png")]),
            ],
        );
        data.extend(objects(data.len()));
        data.extend([0; 13]);
        assert_eq!(read("a.fbx", &data), ["C:\\a\\wood.png", "t\\wood.png"]);
    }

    #[test]
    fn ascii_fbx() {
        let mut data = b"; FBX 7.4.0\nObjects: {\n".to_vec();
        // push the names across a buffer boundary
        data.extend("v: 1,2,3\n".repeat(120_000).bytes());
        data.extend(b"  Texture: 1 {\r\n    FileName: \"D:\\x\\a b.png\"\r\n    RelativeFilename: \"tex/a b.png\"\r\n  }\r\n}\r\n");
        assert_eq!(read("b.fbx", &data), ["D:\\x\\a b.png", "tex\\a b.png"]);
    }

    #[test]
    fn obj_and_mtl() {
        fs::create_dir_all(temp("o.obj").join("m")).unwrap();
        fs::write(
            temp("o.obj").join("m/o a.mtl"),
            "newmtl a\n map_Kd -s 1 1 1 wood color.png\nbump -bm 0.5 n.png\nKd 1 1 1\n",
        )
        .unwrap();
        let found = read("o.obj", b"# x\nmtllib m/o a.mtl\nv 0 0 0\n");
        assert_eq!(found, ["m\\o a.mtl", "m\\wood color.png", "m\\n.png"]);
    }

    #[test]
    fn glb_and_gltf() {
        let json = br#"{"images":[{"uri":"t/a%20b.png"},{"uri":"data:image/png;base64,AA"},{"bufferView":0}],"buffers":[{"uri":"a.bin"}]}"#;
        assert_eq!(read("g.gltf", json), ["t\\a b.png", "a.bin"]);
        let mut glb = b"glTF\x02\0\0\0\0\0\0\0".to_vec();
        glb.extend((json.len() as u32).to_le_bytes());
        glb.extend(b"JSON");
        glb.extend(json);
        glb.extend([1, 2, 3, 4]);
        assert_eq!(read("g.glb", &glb), ["t\\a b.png", "a.bin"]);
    }

    /// one image and one packed image, in the old and the blender 5 layout
    fn blend_bytes(new: bool) -> Vec<u8> {
        let mut dna = b"SDNA".to_vec();
        let table = |dna: &mut Vec<u8>, tag: &str, items: &[&str]| {
            dna.resize(dna.len().next_multiple_of(4), 0);
            dna.extend(tag.bytes());
            dna.extend((items.len() as u32).to_le_bytes());
            for s in items {
                dna.extend(s.bytes());
                dna.push(0);
            }
        };
        table(&mut dna, "NAME", &["filepath[256]", "*packedfile"]);
        table(&mut dna, "TYPE", &["char", "Image"]);
        dna.resize(dna.len().next_multiple_of(4), 0);
        dna.extend(b"TLEN\x01\0\x08\x01");
        dna.extend(b"STRC\x01\0\0\0");
        for v in [1u16, 2, 0, 0, 0, 1] {
            dna.extend(v.to_le_bytes());
        }
        let mut out = if new {
            b"BLENDER17-01v0500".to_vec()
        } else {
            b"BLENDER-v402".to_vec()
        };
        let mut block = |code: &[u8; 4], data: &[u8]| {
            out.extend(code);
            if new {
                out.extend([0; 12]);
                out.extend((data.len() as u64).to_le_bytes());
                out.extend(1u64.to_le_bytes());
            } else {
                out.extend((data.len() as u32).to_le_bytes());
                out.extend([0; 16]);
            }
            out.extend(data);
        };
        let image = |path: &str, packed: u8| {
            let mut data = path.as_bytes().to_vec();
            data.resize(264, 0);
            data[256] = packed;
            data
        };
        block(b"DATA", &[7; 5000]);
        block(b"IM\0\0", &image("//tex/a.png", 0));
        block(b"IM\0\0", &image("//packed.png", 1));
        block(b"DNA1", &dna);
        block(b"ENDB", &[]);
        out
    }

    #[test]
    fn blend_plain_and_compressed() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        assert_eq!(read("o.blend", &blend_bytes(false)), ["tex\\a.png"]);
        assert_eq!(read("n.blend", &blend_bytes(true)), ["tex\\a.png"]);
        // zstd in small frames with a seek table, as blender writes it
        let mut packed = Vec::new();
        let mut table = Vec::new();
        for chunk in blend_bytes(true).chunks(700) {
            let frame = compress_to_vec(chunk, CompressionLevel::Fastest);
            table.extend((frame.len() as u32).to_le_bytes());
            table.extend((chunk.len() as u32).to_le_bytes());
            packed.extend(frame);
        }
        let frames = table.len() as u32 / 8;
        packed.extend(0x184D_2A5Eu32.to_le_bytes());
        packed.extend((table.len() as u32 + 9).to_le_bytes());
        packed.extend(table);
        packed.extend(frames.to_le_bytes());
        packed.push(0);
        packed.extend(0x8F92_EAB1u32.to_le_bytes());
        assert_eq!(read("z.blend", &packed), ["tex\\a.png"]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        io::Write::write_all(&mut gz, &blend_bytes(false)).unwrap();
        assert_eq!(read("g.blend", &gz.finish().unwrap()), ["tex\\a.png"]);
    }

    fn library(paths: &[&str]) -> Library {
        let mut paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        paths.sort();
        let files = paths
            .into_iter()
            .map(|p| Arc::new(File::new(p, 0, 0)))
            .collect();
        Library::new(vec!["D:\\lib".into()], files)
    }

    fn found(lib: &Library, path: &str, stored: &[&str]) -> Vec<(String, How)> {
        let file = lib.files.iter().find(|f| f.path == path).unwrap();
        let stored: Vec<String> = stored.iter().map(|s| s.to_string()).collect();
        find(lib, file, &stored)
            .into_iter()
            .map(|l| (l.file.path.replace("D:\\lib\\", ""), l.how))
            .collect()
    }

    fn names(lib: &Library, path: &str) -> Vec<String> {
        found(lib, path, &[]).into_iter().map(|(p, _)| p).collect()
    }

    #[test]
    fn suffixes() {
        assert_eq!(stem("SM_Chair_v03.fbx"), "chair");
        assert_eq!(stem("T_Chair_D.tga"), "chair");
        assert_eq!(stem("chair_Base_Color_4k.png"), "chair");
        assert_eq!(stem("chair-Normal_OpenGL.png"), "chair");
        assert_eq!(stem("chair_low_poly.obj"), "chair");
        assert_eq!(stem("part_1.obj"), "part_1");
        assert_eq!(stem("part_d.obj"), "part_d");
        assert_eq!(stem("tower_base.obj"), "tower_base");
        assert_eq!(stem("normal.png"), "normal");
    }

    #[test]
    fn similar_names_and_neighbours() {
        let lib = library(&[
            "D:\\lib\\cat\\A\\FBX\\part_1.fbx",
            "D:\\lib\\cat\\A\\FBX\\part_10.fbx",
            "D:\\lib\\cat\\A\\OBJ\\Part_1.obj",
            "D:\\lib\\cat\\A\\Textures\\Metal\\part_1_Normal.png",
            "D:\\lib\\cat\\A\\part_1.blend",
            "D:\\lib\\cat\\A\\part_1.txt",
            // another pack with the same names
            "D:\\lib\\cat\\B\\part_1.blend",
            "D:\\lib\\cat\\B\\FBX\\part_1.fbx",
            "D:\\lib\\cat\\Old_Models_Pack\\part_1.blend",
        ]);
        assert_eq!(
            names(&lib, "D:\\lib\\cat\\A\\FBX\\part_1.fbx"),
            [
                "cat\\A\\part_1.blend",
                "cat\\A\\OBJ\\Part_1.obj",
                "cat\\A\\Textures\\Metal\\part_1_Normal.png"
            ]
        );
    }

    #[test]
    fn resolution_order() {
        let lib = library(&[
            "D:\\lib\\a\\m\\x.obj",
            "D:\\lib\\a\\m\\Wood.png",
            "D:\\lib\\a\\textures\\wood.png",
            "D:\\lib\\far\\wood.png",
        ]);
        let x = "D:\\lib\\a\\m\\x.obj";
        let one = |stored: &str| found(&lib, x, &[stored]);
        let is = |path: &str| vec![(path.to_owned(), How::Stored)];
        // as written beats nearness, whatever the case
        assert_eq!(one("d:\\LIB\\far\\WOOD.PNG"), is("far\\wood.png"));
        assert_eq!(one("..\\textures\\wood.png"), is("a\\textures\\wood.png"));
        // by name: closest first
        assert_eq!(one("C:\\gone\\wood.png"), is("a\\m\\Wood.png"));
        let file = lib.files.iter().find(|f| f.path == x).unwrap();
        let stored = [
            "C:\\gone\\no.png".into(),
            "no.png".into(),
            "wood.png".into(),
        ];
        assert_eq!(missing(&lib, file, &stored), ["C:\\gone\\no.png"]);
    }
}

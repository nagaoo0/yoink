//! substance files. painter saves its presets as hdf5 with a qt map of details
//! in /.alg_meta/preset.bin, which also holds the shelf thumbnail. designer
//! graphs are xml, published archives are 7z. only what is needed is read.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

use image::{ImageReader, Limits, RgbaImage};

use super::mesh::{Mesh, NONE, Triangle};

pub type Facts = Vec<(&'static str, String)>;

// limits against damaged files, far above anything real
const MAX_READ: u64 = 32 << 20;
const MAX_PICTURE: u32 = 4096;
const MAX_NODES: usize = 4096;
const MAX_CHILDREN: u64 = 1024;
const MAX_HEADER: u64 = 1 << 20;
// a project's model is stored whole, the largest seen is 82 MB
const MAX_MODEL: u64 = 512 << 20;
const MAX_POINTS: usize = 20_000_000;

const CUT_SHORT: &str = "the file is cut short";
const DAMAGED: &str = "the file is damaged";

pub fn type_name(path: &Path) -> Option<&'static str> {
    Some(match extension(path).as_str() {
        "spsm" => "Substance smart material",
        "spmsk" => "Substance smart mask",
        "sppr" => "Substance preset",
        "spp" => "Substance project",
        "sbsar" => "Substance archive",
        "sbs" => "Substance graph",
        _ => return None,
    })
}

/// the preview the file was saved with, None when it has none
pub fn thumbnail(path: &Path) -> Result<Option<RgbaImage>, String> {
    match extension(path).as_str() {
        "spsm" | "spmsk" | "sppr" | "spp" => {
            let mut hdf = Hdf::open(path)?;
            if let Some(meta) = hdf.metadata()?
                && let Some(data) = painter_picture(&meta)?
            {
                return picture(data).map(Some);
            }
            beside(path)
        }
        "sbs" => sbs_icon(&sbs_text(path)?)?
            .map(|png| picture(&png))
            .transpose(),
        "sbsar" => {
            archive(path)?;
            beside(path)
        }
        _ => Err("not a Substance file".into()),
    }
}

#[allow(dead_code)] // for the details panel
pub fn facts(path: &Path) -> Result<Facts, String> {
    let kind = type_name(path).ok_or("not a Substance file")?;
    let mut facts = vec![("Type", kind.to_string())];
    match extension(path).as_str() {
        "sbsar" => {
            let version = archive(path)?;
            facts.push(("Format", format!("7z {version}")));
        }
        "sbs" => sbs_facts(&sbs_text(path)?, &mut facts)?,
        _ => {
            let mut hdf = Hdf::open(path)?;
            facts.push(("Format", "HDF5".into()));
            if let Some(meta) = hdf.metadata()?
                && let Ok(Some((10, shelf))) = entry(&meta, "relative_shelf_path")
            {
                let shelf = utf16(shelf);
                facts.push(("Shelf", shelf.trim_start_matches('/').to_string()));
            }
            if let Some(version) = hdf.painter_version()? {
                facts.push(("Saved with", format!("Painter {version}")));
            }
        }
    }
    Ok(facts)
}

/// the model a painter project was painted on, which it carries as a binary
/// dump of an assimp scene
pub fn mesh(path: &Path) -> Result<Mesh, String> {
    let mut hdf = Hdf::open(path)?;
    let mut at = hdf.root;
    for name in ["paint", "scene.assbin"] {
        at = hdf.child(at, name)?.ok_or("no model stored in the file")?;
    }
    let data = hdf.dataset(at, MAX_MODEL)?;
    scene(&data)
}

/// little endian, in order
struct Dump<'a>(&'a [u8]);

impl<'a> Dump<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(DAMAGED)?;
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    /// a block that starts with its size, the eight bytes of the size included
    fn block(&mut self) -> Result<Dump<'a>, String> {
        let size = number(self.0, 0, 8)?.checked_sub(8).ok_or(DAMAGED)?;
        self.take(8)?;
        let size = usize::try_from(size).map_err(|_| DAMAGED)?;
        self.take(size).map(Dump)
    }

    /// a count, then that many items of a size
    fn array(&mut self, item: usize) -> Result<&'a [u8], String> {
        let count = self.u32()? as usize;
        self.take(count.checked_mul(item).ok_or(DAMAGED)?)
    }

    fn vectors(&mut self) -> Result<impl Iterator<Item = [f32; 3]> + use<'a>, String> {
        let items = self.array(12)?.as_chunks::<12>().0.iter();
        Ok(items.map(|v| std::array::from_fn(|i| f32::from_le_bytes(v.as_chunks::<4>().0[i]))))
    }
}

/// a 512 byte header, then the scene: flags, the node tree, the meshes. painter
/// bakes the node transforms into the points, so the tree is not needed
fn scene(data: &[u8]) -> Result<Mesh, String> {
    if !data.starts_with(b"ASSIMP.binary-dump.") {
        return Err("the model is stored in a way that cannot be read".into());
    }
    // shortened and compressed dumps lay the rest out differently
    if number(data, 60, 4)? != 0 {
        return Err("the model is stored in a way that cannot be read".into());
    }
    let mut file = Dump(data.get(512..).ok_or(CUT_SHORT)?);
    let mut scene = file.block()?;
    scene.u32()?;
    scene.block()?;
    let mut mesh = Mesh::new();
    for _ in 0..scene.u32()? {
        part(&mut mesh, scene.block()?)?;
    }
    if mesh.triangles.is_empty() {
        return Err("no surface to draw".into());
    }
    mesh.done()
}

/// name, primitive types, material, which arrays follow, the arrays, the faces
fn part(mesh: &mut Mesh, mut data: Dump) -> Result<(), String> {
    data.array(1)?;
    data.take(8)?;
    let has = data.u32()?;
    let first = mesh.positions.len();
    let normals = mesh.normals.len();
    mesh.positions.extend(data.vectors()?);
    if mesh.positions.len() > MAX_POINTS {
        return Err("the model is too large".into());
    }
    let points = mesh.positions.len() - first;
    if has & 2 != 0 {
        mesh.normals.extend(data.vectors()?);
    }
    let shaded = mesh.normals.len() - normals == points;
    // tangents and bitangents
    if has & 4 != 0 {
        data.array(12)?;
        data.array(12)?;
    }
    for set in 0..8 {
        if has & (0x10000 << set) != 0 {
            data.array(16)?;
        }
    }
    for set in 0..8 {
        if has & (0x100 << set) != 0 {
            data.u32()?;
            data.array(12)?;
        }
    }
    for _ in 0..data.u32()? {
        data.u32()?;
        let face = data.array(4)?.as_chunks::<4>().0;
        let corner = |i: usize| {
            let v = u32::from_le_bytes(face[i]) as usize;
            if v < points { v } else { NONE as usize }
        };
        // points and lines have no area
        for i in 2..face.len() {
            let c = [corner(0), corner(i - 1), corner(i)];
            if c.contains(&(NONE as usize)) {
                return Err(DAMAGED.into());
            }
            let room = mesh.push(Triangle {
                positions: c.map(|v| (first + v) as u32),
                normals: c.map(|v| if shaded { (normals + v) as u32 } else { NONE }),
                uvs: [NONE; 3],
                material: 0,
            });
            if !room {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn extension(path: &Path) -> String {
    let extension = path.extension().unwrap_or_default();
    extension.to_string_lossy().to_ascii_lowercase()
}

/// a file read in pieces, every piece checked against its length
pub(super) struct Source {
    file: File,
    pub len: u64,
}

impl Source {
    pub fn open(path: &Path) -> Result<Source, String> {
        let io = |_| "the file could not be read".to_string();
        let file = File::open(path).map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        Ok(Source { file, len })
    }

    pub fn read(&mut self, at: u64, n: u64) -> Result<Vec<u8>, String> {
        self.read_up_to(at, n, MAX_READ)
    }

    pub fn read_up_to(&mut self, at: u64, n: u64, limit: u64) -> Result<Vec<u8>, String> {
        if at.checked_add(n).is_none_or(|end| end > self.len) {
            return Err(CUT_SHORT.into());
        }
        if n > limit {
            return Err("a part of the file is too large".into());
        }
        let mut data = vec![0; n as usize];
        self.file
            .seek(SeekFrom::Start(at))
            .and_then(|_| self.file.read_exact(&mut data))
            .map_err(|_| "the file could not be read")?;
        Ok(data)
    }
}

/// png, jpeg or webp bytes
pub(super) fn picture(data: &[u8]) -> Result<RgbaImage, String> {
    let bad = |_| "the stored picture cannot be decoded".to_string();
    let mut reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .map_err(|_| DAMAGED)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PICTURE);
    limits.max_image_height = Some(MAX_PICTURE);
    reader.limits(limits);
    Ok(reader.decode().map_err(bad)?.to_rgba8())
}

/// little endian number out of a piece already read
fn number(data: &[u8], at: usize, size: usize) -> Result<u64, String> {
    let bytes = data.get(at..at + size).ok_or(DAMAGED)?;
    Ok(bytes.iter().rev().fold(0, |n, &b| n << 8 | u64::from(b)))
}

/// the small part of hdf5 that painter writes: version 0 superblock, groups as
/// symbol tables, datasets without filters
struct Hdf {
    source: Source,
    root: u64,
    /// tree and group nodes visited, so that a loop in a damaged file ends
    visited: usize,
}

const SYMBOL_TABLE: u64 = 0x11;
const CONTINUATION: u64 = 0x10;
const DATASPACE: u64 = 0x01;
const LAYOUT: u64 = 0x08;
const FILTERS: u64 = 0x0b;

impl Hdf {
    fn open(path: &Path) -> Result<Hdf, String> {
        let mut source = Source::open(path)?;
        let start = source.read(0, 96.min(source.len))?;
        if !start.starts_with(b"\x89HDF\r\n\x1a\n") {
            return Err("not a Substance Painter file".into());
        }
        if start.len() < 96 {
            return Err(CUT_SHORT.into());
        }
        // version, then sizes of addresses and lengths
        if start[8] != 0 || start[13] != 8 || start[14] != 8 || number(&start, 24, 8)? != 0 {
            return Err("a newer file layout that cannot be read".into());
        }
        if number(&start, 40, 8)? > source.len {
            return Err(CUT_SHORT.into());
        }
        let root = number(&start, 64, 8)?;
        Ok(Hdf {
            source,
            root,
            visited: 0,
        })
    }

    fn visit(&mut self) -> Result<(), String> {
        self.visited += 1;
        if self.visited > MAX_NODES {
            return Err(DAMAGED.into());
        }
        Ok(())
    }

    /// the header messages of an object, as kind and body
    fn messages(&mut self, at: u64) -> Result<Vec<(u64, Vec<u8>)>, String> {
        let head = self.source.read(at, 16)?;
        if head[0] != 1 {
            return Err("a newer file layout that cannot be read".into());
        }
        let count = number(&head, 2, 2)? as usize;
        let mut blocks = vec![(at + 16, number(&head, 8, 4)?)];
        let mut out = Vec::new();
        let mut next = 0;
        while let Some(&(at, size)) = blocks.get(next) {
            next += 1;
            self.visit()?;
            if size > MAX_HEADER {
                return Err(DAMAGED.into());
            }
            let block = self.source.read(at, size)?;
            let mut i = 0;
            while i + 8 <= block.len() && out.len() < count {
                let kind = number(&block, i, 2)?;
                let size = number(&block, i + 2, 2)? as usize;
                let body = block.get(i + 8..i + 8 + size).ok_or(DAMAGED)?;
                if kind == CONTINUATION {
                    blocks.push((number(body, 0, 8)?, number(body, 8, 8)?));
                }
                out.push((kind, body.to_vec()));
                i += 8 + size;
            }
        }
        Ok(out)
    }

    /// address of a member of a group
    fn child(&mut self, group: u64, name: &str) -> Result<Option<u64>, String> {
        let messages = self.messages(group)?;
        let Some((_, table)) = messages.iter().find(|m| m.0 == SYMBOL_TABLE) else {
            return Err("a newer file layout that cannot be read".into());
        };
        let tree = number(table, 0, 8)?;
        let heap = self.source.read(number(table, 8, 8)?, 32)?;
        if !heap.starts_with(b"HEAP") {
            return Err(DAMAGED.into());
        }
        let names = self
            .source
            .read(number(&heap, 24, 8)?, number(&heap, 8, 8)?)?;
        let mut nodes = vec![tree];
        while let Some(at) = nodes.pop() {
            self.visit()?;
            let head = self.source.read(at, 8)?;
            let count = number(&head, 6, 2)?;
            if count > MAX_CHILDREN {
                return Err(DAMAGED.into());
            }
            if head.starts_with(b"TREE") {
                // left and right neighbour, then keys and children in turn
                let body = self.source.read(at + 24, count * 16 + 8)?;
                for i in 0..count as usize {
                    nodes.push(number(&body, i * 16 + 8, 8)?);
                }
            } else if head.starts_with(b"SNOD") {
                let body = self.source.read(at + 8, count * 40)?;
                for entry in body.as_chunks::<40>().0 {
                    let from = number(entry, 0, 8)? as usize;
                    let rest = names.get(from..).ok_or(DAMAGED)?;
                    if rest.split(|&b| b == 0).next() == Some(name.as_bytes()) {
                        return number(entry, 8, 8).map(Some);
                    }
                }
            } else {
                return Err(DAMAGED.into());
            }
        }
        Ok(None)
    }

    /// all bytes of a one dimensional byte dataset
    fn dataset(&mut self, at: u64, limit: u64) -> Result<Vec<u8>, String> {
        let messages = self.messages(at)?;
        let body = |kind| messages.iter().find(|m| m.0 == kind).map(|m| &m.1);
        if body(FILTERS).is_some() {
            return Err("the details are compressed".into());
        }
        let space = body(DATASPACE).ok_or(DAMAGED)?;
        let dims = if space.first() == Some(&1) { 8 } else { 4 };
        let len = number(space, dims, 8)?;
        if len > limit || len > self.source.len {
            return Err(DAMAGED.into());
        }
        let layout = body(LAYOUT).ok_or(DAMAGED)?;
        if layout.first() != Some(&3) {
            return Err("a newer file layout that cannot be read".into());
        }
        match number(layout, 1, 1)? {
            0 => {
                let size = number(layout, 2, 2)? as usize;
                Ok(layout.get(4..4 + size).ok_or(DAMAGED)?.to_vec())
            }
            1 => self.source.read_up_to(number(layout, 2, 8)?, len, limit),
            2 if number(layout, 2, 1)? == 2 => self.chunked(number(layout, 3, 8)?, len as usize),
            _ => Err("a newer file layout that cannot be read".into()),
        }
    }

    /// chunks of one dimension: each key is size, mask and two offsets
    fn chunked(&mut self, tree: u64, len: usize) -> Result<Vec<u8>, String> {
        let mut out = vec![0; len];
        let mut filled = 0;
        let mut nodes = vec![tree];
        while let Some(at) = nodes.pop() {
            self.visit()?;
            let head = self.source.read(at, 8)?;
            if !head.starts_with(b"TREE") {
                return Err(DAMAGED.into());
            }
            let count = number(&head, 6, 2)?;
            if count > MAX_CHILDREN {
                return Err(DAMAGED.into());
            }
            let body = self.source.read(at + 24, count * 32 + 24)?;
            for key in body.as_chunks::<32>().0.iter().take(count as usize) {
                let child = number(key, 24, 8)?;
                if head[5] > 0 {
                    nodes.push(child);
                    continue;
                }
                let size = number(key, 0, 4)?;
                let offset = number(key, 8, 8)? as usize;
                let room = len.checked_sub(offset).ok_or(DAMAGED)?;
                let chunk = self.source.read(child, size.min(room as u64))?;
                out[offset..offset + chunk.len()].copy_from_slice(&chunk);
                filled += chunk.len();
                if chunk.is_empty() || filled > len {
                    return Err(DAMAGED.into());
                }
            }
        }
        if filled < len {
            return Err(DAMAGED.into());
        }
        Ok(out)
    }

    /// a project records it in its settings, presets do not
    fn painter_version(&mut self) -> Result<Option<String>, String> {
        let Some(at) = self.child(self.root, "projectsettings.ini")? else {
            return Ok(None);
        };
        let settings = self.dataset(at, MAX_READ)?;
        // a setting of a kind not known here only costs this one line
        let part = |name: &str| match entry(&settings, &format!("versionAtLastSave/{name}")) {
            Ok(Some((2, &[a, b, c, d]))) => Some(u32::from_be_bytes([a, b, c, d])),
            _ => None,
        };
        let version = (part("major"), part("minor"), part("patch"));
        Ok(match version {
            (Some(major), Some(minor), Some(patch)) => Some(format!("{major}.{minor}.{patch}")),
            _ => None,
        })
    }

    /// painter's details about the file itself, not about what is inside it
    fn metadata(&mut self) -> Result<Option<Vec<u8>>, String> {
        let Some(group) = self.child(self.root, ".alg_meta")? else {
            return Ok(None);
        };
        match self.child(group, "preset.bin")? {
            Some(at) => self.dataset(at, MAX_READ).map(Some),
            None => Ok(None),
        }
    }
}

fn utf16(bytes: &[u8]) -> String {
    let wide = bytes.as_chunks::<2>().0.iter();
    let wide = wide.map(|&c| u16::from_be_bytes(c));
    char::decode_utf16(wide)
        .map(|c| c.unwrap_or('\u{fffd}'))
        .collect()
}

/// qt's data stream: big endian, strings are utf-16 with their length in bytes
struct Qt<'a>(&'a [u8]);

impl<'a> Qt<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(DAMAGED)?;
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    /// a byte array, or the bytes of a string; all ones means null
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        match self.u32()? {
            u32::MAX => Ok(&[]),
            n => self.take(n as usize),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.bytes().map(utf16)
    }

    /// the bytes of one variant: for a byte array or an image what is in it
    fn variant(&mut self) -> Result<(u32, &'a [u8]), String> {
        let kind = self.u32()?;
        self.take(1)?;
        let value = match kind {
            1 => self.take(1)?,
            2 | 3 => self.take(4)?,
            4..=6 => self.take(8)?,
            // uuid
            30 => self.take(16)?,
            // strings, byte arrays and urls
            10 | 12 | 17 => self.bytes()?,
            11 => {
                for _ in 0..self.u32()? {
                    self.bytes()?;
                }
                &[]
            }
            70 if self.u32()? != 0 => self.png()?,
            70 => &[],
            _ => return Err("the details hold a value that cannot be read".into()),
        };
        Ok((kind, value))
    }

    /// an image is stored as a bare png, which ends with its IEND chunk
    fn png(&mut self) -> Result<&'a [u8], String> {
        let start = self.0;
        self.take(8)?;
        loop {
            let len = self.u32()? as usize;
            let name = self.take(4)?;
            self.take(len.checked_add(4).ok_or(DAMAGED)?)?;
            if name == b"IEND" {
                return Ok(&start[..start.len() - self.0.len()]);
            }
        }
    }
}

/// the value under a key of a qt variant map. an archive's details put
/// "graph-id-name-" in front of every key of a graph
fn entry<'a>(map: &'a [u8], wanted: &str) -> Result<Option<(u32, &'a [u8])>, String> {
    let mut map = Qt(map);
    for _ in 0..map.u32()? {
        let key = map.string()?;
        let value = map.variant()?;
        let prefix = key.strip_suffix(wanted);
        if prefix.is_some_and(|p| p.is_empty() || p.starts_with("graph-id-") && p.ends_with('-')) {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

/// the picture someone chose, else the one painter rendered. the others under
/// "previews" are single channels and are not thumbnails
fn painter_picture(meta: &[u8]) -> Result<Option<&[u8]>, String> {
    if let Some((70, png)) = entry(meta, "custom-preview")?
        && !png.is_empty()
    {
        return Ok(Some(png));
    }
    let Some((12, previews)) = entry(meta, "previews")? else {
        return Ok(None);
    };
    // here the values are plain byte arrays, not variants
    let mut previews = Qt(previews);
    for _ in 0..previews.u32()? {
        let key = previews.string()?;
        let data = previews.bytes()?;
        if key == "__DEFAULT_PREVIEW__" {
            return Ok((!data.is_empty()).then_some(data));
        }
    }
    Ok(None)
}

/// a painter shelf folder keeps the details of a file it cannot write into
/// under .alg_meta, by the same name. one that cannot be read is no preview
fn beside(path: &Path) -> Result<Option<RgbaImage>, String> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(None);
    };
    let Ok(mut source) = Source::open(&folder.join(".alg_meta").join(name)) else {
        return Ok(None);
    };
    let meta = source.read(0, source.len);
    let data = meta.as_deref().ok().map(painter_picture);
    Ok(data
        .and_then(Result::ok)
        .flatten()
        .and_then(|d| picture(d).ok()))
}

/// checks the signature and length of a 7z file and gives its version
fn archive(path: &Path) -> Result<String, String> {
    let mut source = Source::open(path)?;
    let start = source.read(0, 32.min(source.len))?;
    if !start.starts_with(b"7z\xbc\xaf\x27\x1c") {
        return Err("not a Substance archive".into());
    }
    // the header sits at the end: its offset and size come after the version
    let end = number(&start, 12, 8)?
        .checked_add(number(&start, 20, 8)?)
        .and_then(|n| n.checked_add(32));
    if end.is_none_or(|end| end > source.len) {
        return Err(CUT_SHORT.into());
    }
    Ok(format!("{}.{}", start[6], start[7]))
}

fn sbs_text(path: &Path) -> Result<String, String> {
    let mut source = Source::open(path)?;
    let data = source.read(0, source.len)?;
    String::from_utf8(data).map_err(|_| "not a Substance graph".into())
}

fn sbs_parse(text: &str) -> Result<roxmltree::Document<'_>, String> {
    let document = roxmltree::Document::parse(text).map_err(|_| "the XML is broken")?;
    if !document.root_element().has_tag_name("package") {
        return Err("not a Substance graph".into());
    }
    Ok(document)
}

type Node<'a> = roxmltree::Node<'a, 'a>;

fn graphs<'a>(document: &'a roxmltree::Document<'a>) -> impl Iterator<Item = Node<'a>> {
    let content = child(document.root_element(), "content");
    let inside = content.into_iter().flat_map(|c| c.descendants());
    inside.filter(|n| n.has_tag_name("graph"))
}

fn child<'a>(node: Node<'a>, name: &str) -> Option<Node<'a>> {
    node.children().find(|n| n.has_tag_name(name))
}

/// the "v" of a child, which is how these files hold every value
fn value<'a>(node: Node<'a>, name: &str) -> Option<&'a str> {
    child(node, name)?.attribute("v")
}

/// the icon of the first graph that has one, as png bytes
fn sbs_icon(text: &str) -> Result<Option<Vec<u8>>, String> {
    let document = sbs_parse(text)?;
    let icon = graphs(&document).find_map(|g| child(child(g, "attributes")?, "icon"));
    let Some(data) = icon.and_then(|i| value(i, "strdata")) else {
        return Ok(None);
    };
    // qt's compression: base64 of the plain length, then a zlib stream
    let packed = base64(data).ok_or(DAMAGED)?;
    let zlib = packed.get(4..).ok_or(DAMAGED)?;
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(zlib)
        .take(MAX_READ)
        .read_to_end(&mut out)
        .map_err(|_| "the icon cannot be unpacked")?;
    Ok(Some(out))
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut have) = (0u32, 0);
    for c in text.bytes().take_while(|&c| c != b'=') {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        bits = bits << 6 | u32::from(six);
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    Some(out)
}

fn sbs_facts(text: &str, facts: &mut Facts) -> Result<(), String> {
    let document = sbs_parse(text)?;
    facts.push(("Format", "XML".into()));
    if let Some(version) = value(document.root_element(), "formatVersion") {
        facts.push(("Format version", version.into()));
    }
    let mut graphs = graphs(&document);
    let first = graphs.next();
    let count = usize::from(first.is_some()) + graphs.count();
    facts.push(("Graphs", count.to_string()));
    if let Some(attributes) = first.and_then(|g| child(g, "attributes")) {
        for (name, tag) in [("Label", "label"), ("Author", "author")] {
            if let Some(v) = value(attributes, tag).filter(|v| !v.is_empty()) {
                facts.push((name, v.into()));
            }
        }
    }
    Ok(())
}

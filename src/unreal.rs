//! read only look into unreal packages (.uasset, .umap): the header and the saved thumbnail.
//! layout follows FPackageFileSummary and friends, little endian only.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use image::{ImageFormat, ImageReader, Limits, RgbaImage};

use crate::library::{File as Indexed, Kind};
use crate::thumbs::SIDE;

/// whether the file is a package this can read, by its name
pub fn is_package(path: &str) -> bool {
    let ext = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    ext.eq_ignore_ascii_case("uasset") || ext.eq_ignore_ascii_case("umap")
}

#[derive(Debug, Default)]
pub struct Package {
    /// class of the main asset as unreal names it, such as "StaticMesh"
    pub class: String,
    /// name of the main asset
    pub asset: String,
    /// engine that saved it, such as "5.3"
    pub engine: Option<String>,
    /// asset registry tags of the main asset
    pub tags: Vec<(String, String)>,
    /// packages it needs, such as "/Game/A/B", without engine and script ones
    pub depends: Vec<String>,
    /// packages it only points to
    pub soft: Vec<String>,
}

// package versions at which the layout changes, ue4 numbering then ue5
const OLDEST: i32 = 214;
const WORLD_LEVEL_INFO: i32 = 224;
const ENGINE_VERSION: i32 = 336;
const LOAD_FOR_EDITOR_GAME: i32 = 365;
const SOFT_REFERENCES: i32 = 384;
const COMPATIBLE_VERSION: i32 = 444;
const TEXT_IN_PACKAGES: i32 = 459;
const PACKAGE_NAMES_ONLY: i32 = 484;
const COOKED_ASSETS: i32 = 485;
const NAME_HASHES: i32 = 504;
const PRELOAD_DEPENDENCIES: i32 = 507;
const TEMPLATE_INDEX: i32 = 508;
const SEARCHABLE_NAMES: i32 = 510;
const LONG_EXPORT_SIZES: i32 = 511;
const SOFT_OBJECT_PATH: i32 = 514;
const LOCALIZATION_ID: i32 = 516;
const PACKAGE_OWNER: i32 = 518;
const IMPORT_PACKAGE: i32 = 520;
const DEPENDENCY_FLAGS: i32 = 521;
const NEWEST: i32 = 522;
const OPTIONAL_RESOURCES: i32 = 1003;
const NO_EXPORT_GUID: i32 = 1005;
const INHERITED_EXPORTS: i32 = 1006;
const SOFT_PATH_LIST: i32 = 1008;
const SCRIPT_OFFSETS: i32 = 1010;
const METADATA_OFFSET: i32 = 1014;
const VERSE_CELLS: i32 = 1015;
const SAVED_HASH: i32 = 1016;
const TYPE_HIERARCHIES: i32 = 1018;

const COOKED: u32 = 0x200;
const UNVERSIONED_PROPERTIES: u32 = 0x2000;
const EDITOR_DATA_STRIPPED: u32 = 0x8000_0000;

// limits against damaged files, far above anything real
const MAX_HEADER: u64 = 64 << 20;
const MAX_NAME: usize = 2048;
const MAX_TAG: usize = 4096;
const MAX_PICTURE: u32 = 4096;

const DAMAGED: &str = "damaged package";

type Result<T> = std::result::Result<T, String>;

struct Cur<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cur<'a> {
    fn new(data: &'a [u8], at: i64) -> Result<Self> {
        match usize::try_from(at) {
            Ok(at) if at <= data.len() => Ok(Cur { data, at }),
            _ => Err(DAMAGED.into()),
        }
    }

    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or(DAMAGED)?;
        let out = self.data.get(self.at..end).ok_or(DAMAGED)?;
        self.at = end;
        Ok(out)
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().unwrap())
    }

    fn u16(&mut self) -> Result<u16> {
        self.array().map(u16::from_le_bytes)
    }

    fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn i32(&mut self) -> Result<i32> {
        self.array().map(i32::from_le_bytes)
    }

    fn i64(&mut self) -> Result<i64> {
        self.array().map(i64::from_le_bytes)
    }

    /// checks that `n` things of at least `size` bytes can still follow
    fn fits(&self, n: i32, size: usize) -> Result<usize> {
        let n = usize::try_from(n).map_err(|_| DAMAGED)?;
        match n.checked_mul(size) {
            Some(total) if total <= self.data.len() - self.at => Ok(n),
            _ => Err(DAMAGED.into()),
        }
    }

    fn count(&mut self, size: usize) -> Result<usize> {
        let n = self.i32()?;
        self.fits(n, size)
    }

    /// a negative length means utf-16, both end in a zero
    fn string(&mut self) -> Result<String> {
        let n = self.i32()?;
        let size = n.unsigned_abs() as usize;
        if n < 0 {
            let raw = self.bytes(size.checked_mul(2).ok_or(DAMAGED)?)?;
            let wide = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| u16::from_le_bytes(c))
                .take_while(|&c| c != 0);
            Ok(char::decode_utf16(wide)
                .map(|c| c.unwrap_or('\u{fffd}'))
                .collect())
        } else {
            let raw = self.bytes(size)?;
            let end = memchr::memchr(0, raw).unwrap_or(raw.len());
            Ok(String::from_utf8_lossy(&raw[..end]).into_owned())
        }
    }
}

#[derive(Default)]
struct Summary {
    ue4: i32,
    ue5: i32,
    flags: u32,
    header_size: i32,
    engine: Option<String>,
    names: (i32, i32),
    exports: (i32, i32),
    imports: (i32, i32),
    soft: (i32, i32),
    thumbnails: i32,
    registry: i32,
}

/// count then offset, as the summary stores a table
fn table(c: &mut Cur) -> Result<(i32, i32)> {
    Ok((c.i32()?, c.i32()?))
}

fn summary(data: &[u8]) -> Result<Summary> {
    let mut c = Cur::new(data, 0)?;
    match c.u32()? {
        0x9E2A_83C1 => {}
        0xC183_2A9E => return Err("big endian package".into()),
        _ => return Err("not an Unreal package, or encrypted".into()),
    }
    let legacy = c.i32()?;
    if !(-9..=-2).contains(&legacy) {
        return Err("unknown package format".into());
    }
    if legacy != -4 {
        c.skip(4)?;
    }
    let mut s = Summary {
        ue4: c.i32()?,
        ..Summary::default()
    };
    if legacy <= -8 {
        s.ue5 = c.i32()?;
    }
    let licensee = c.i32()?;
    if s.ue4 == 0 && s.ue5 == 0 && licensee == 0 {
        return Err("cooked package without version numbers".into());
    }
    if s.ue4 < OLDEST {
        return Err("package version too old".into());
    }
    if s.ue4 > NEWEST || s.ue5 > TYPE_HIERARCHIES {
        return Err("package version too new".into());
    }
    if s.ue5 >= SAVED_HASH {
        c.skip(20)?;
        s.header_size = c.i32()?;
    }
    // custom versions
    let size = match legacy {
        -2 => 8,
        -5..=-3 => 24,
        _ => 20,
    };
    for _ in 0..c.count(size)? {
        match legacy {
            -2 => c.skip(8)?,
            -5..=-3 => {
                c.skip(20)?;
                c.string()?;
            }
            _ => c.skip(20)?,
        }
    }
    if s.ue5 < SAVED_HASH {
        s.header_size = c.i32()?;
    }
    c.string()?;
    s.flags = c.u32()?;
    if s.flags & (COOKED | EDITOR_DATA_STRIPPED) != 0 {
        return Err("cooked package".into());
    }
    s.names = table(&mut c)?;
    if s.ue5 >= SOFT_PATH_LIST {
        c.skip(8)?;
    }
    if s.ue4 >= LOCALIZATION_ID {
        c.string()?;
    }
    if s.ue4 >= TEXT_IN_PACKAGES {
        c.skip(8)?;
    }
    s.exports = table(&mut c)?;
    s.imports = table(&mut c)?;
    if s.ue5 >= VERSE_CELLS {
        c.skip(16)?;
    }
    if s.ue5 >= METADATA_OFFSET {
        c.skip(4)?;
    }
    c.skip(4)?; // depends
    if s.ue4 >= SOFT_REFERENCES {
        s.soft = table(&mut c)?;
    }
    if s.ue4 >= SEARCHABLE_NAMES {
        c.skip(4)?;
    }
    s.thumbnails = c.i32()?;
    if s.ue5 >= TYPE_HIERARCHIES {
        c.skip(8)?;
    }
    if s.ue5 < SAVED_HASH {
        c.skip(16)?; // guid
    }
    if s.ue4 >= PACKAGE_OWNER {
        c.skip(16)?;
        if s.ue4 < IMPORT_PACKAGE {
            c.skip(16)?;
        }
    }
    for _ in 0..c.count(8)? {
        c.skip(8)?;
    }
    if s.ue4 >= ENGINE_VERSION {
        let (major, minor) = (c.u16()?, c.u16()?);
        c.skip(6)?;
        c.string()?;
        s.engine = (major > 0).then(|| format!("{major}.{minor}"));
    } else {
        c.skip(4)?;
    }
    if s.ue4 >= COMPATIBLE_VERSION {
        c.skip(10)?;
        c.string()?;
    }
    c.skip(4)?; // compression flags
    if c.i32()? != 0 {
        return Err("compressed package".into());
    }
    c.skip(4)?; // package source
    for _ in 0..c.count(4)? {
        c.string()?;
    }
    if legacy > -7 {
        c.skip(4)?;
    }
    s.registry = c.i32()?;
    c.skip(8)?; // bulk data start
    if s.ue4 >= WORLD_LEVEL_INFO {
        c.skip(4)?;
    }
    Ok(s)
}

/// reads the summary and then the header, never the object data behind it
fn load(r: &mut (impl Read + Seek)) -> Result<(Vec<u8>, Summary)> {
    let io = |e: std::io::Error| e.to_string();
    let len = r.seek(SeekFrom::End(0)).map_err(io)?;
    r.seek(SeekFrom::Start(0)).map_err(io)?;
    let mut data = Vec::new();
    let mut want = 4096;
    let s = loop {
        let more = want.min(len) - data.len() as u64;
        r.by_ref().take(more).read_to_end(&mut data).map_err(io)?;
        match summary(&data) {
            Ok(s) => break s,
            // the summary may just be longer than what was read so far
            Err(e) if e != DAMAGED => return Err(e),
            Err(_) if (data.len() as u64) < len && want < 1 << 20 => want *= 16,
            Err(e) if (data.len() as u64) < len => return Err(e),
            Err(_) => return Err("truncated package".into()),
        }
    };
    let header = u64::try_from(s.header_size).map_err(|_| DAMAGED)?;
    if header > len {
        return Err("truncated package".into());
    }
    if header > MAX_HEADER {
        return Err("header too large".into());
    }
    if header > data.len() as u64 {
        let more = header - data.len() as u64;
        data.reserve_exact(more as usize);
        r.by_ref().take(more).read_to_end(&mut data).map_err(io)?;
    }
    data.truncate(header as usize);
    Ok((data, s))
}

struct Names(Vec<String>);

impl Names {
    fn read(data: &[u8], s: &Summary) -> Result<Names> {
        let (count, offset) = s.names;
        let mut c = Cur::new(data, offset.into())?;
        let hashes = if s.ue4 >= NAME_HASHES { 4 } else { 0 };
        let count = c.fits(count, 4 + hashes)?;
        let mut names = Vec::with_capacity(count.min(1 << 16));
        for _ in 0..count {
            let name = c.string()?;
            if name.len() > MAX_NAME {
                return Err(DAMAGED.into());
            }
            names.push(name);
            c.skip(hashes)?;
        }
        Ok(Names(names))
    }

    /// an index into the table and a number, 0 meaning no suffix
    fn next(&self, c: &mut Cur) -> Result<(&str, u32)> {
        let index = c.u32()? as usize;
        let number = c.u32()?;
        Ok((self.0.get(index).ok_or(DAMAGED)?, number))
    }

    fn full(&self, c: &mut Cur) -> Result<String> {
        let (name, number) = self.next(c)?;
        Ok(match number {
            0 => name.to_string(),
            n => format!("{name}_{}", n - 1),
        })
    }
}

struct Import {
    name: String,
    package: bool,
}

fn imports(data: &[u8], s: &Summary, names: &Names) -> Result<Vec<Import>> {
    let (count, offset) = s.imports;
    let mut c = Cur::new(data, offset.into())?;
    let count = c.fits(count, 28)?;
    let mut out = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        names.next(&mut c)?;
        let (class, _) = names.next(&mut c)?;
        let outer = c.i32()?;
        let name = names.full(&mut c)?;
        if s.ue4 >= IMPORT_PACKAGE {
            c.skip(8)?;
        }
        if s.ue5 >= OPTIONAL_RESOURCES {
            c.skip(4)?;
        }
        let package = outer == 0 && class == "Package";
        out.push(Import { name, package });
    }
    Ok(out)
}

struct Export {
    class: i32,
    outer: i32,
    name: String,
    asset: bool,
}

fn exports(data: &[u8], s: &Summary, names: &Names) -> Result<Vec<Export>> {
    let (count, offset) = s.exports;
    let mut c = Cur::new(data, offset.into())?;
    let count = c.fits(count, 60)?;
    let mut out = Vec::with_capacity(count.min(1 << 16));
    let since = |v: i32, bytes: usize| if s.ue4.max(s.ue5) >= v { bytes } else { 0 };
    for _ in 0..count {
        let class = c.i32()?;
        c.skip(4 + since(TEMPLATE_INDEX, 4))?;
        let outer = c.i32()?;
        let name = names.full(&mut c)?;
        // flags, serial size and offset, three bools
        c.skip(4 + 8 + since(LONG_EXPORT_SIZES, 8) + 12)?;
        if s.ue5 < NO_EXPORT_GUID {
            c.skip(16)?;
        }
        c.skip(since(INHERITED_EXPORTS, 4) + 4 + since(LOAD_FOR_EDITOR_GAME, 4))?;
        let asset = s.ue4 >= COOKED_ASSETS && c.i32()? != 0;
        c.skip(since(OPTIONAL_RESOURCES, 4) + since(PRELOAD_DEPENDENCIES, 20))?;
        if s.flags & UNVERSIONED_PROPERTIES == 0 {
            c.skip(since(SCRIPT_OFFSETS, 16))?;
        }
        out.push(Export {
            class,
            outer,
            name,
            asset,
        });
    }
    Ok(out)
}

/// class and name of what the package is about
fn main_asset(exports: &[Export], imports: &[Import], stem: &str) -> (String, String) {
    let class_of = |e: &Export| -> String {
        let i = e.class.unsigned_abs() as usize;
        match e.class {
            0 => Some("Class"),
            c if c < 0 => imports.get(i - 1).map(|x| x.name.as_str()),
            _ => exports.get(i - 1).map(|x| x.name.as_str()),
        }
        .unwrap_or_default()
        .to_string()
    };
    let rank = |e: &Export| {
        (
            e.asset,
            e.name.eq_ignore_ascii_case(stem),
            e.outer == 0,
            !class_of(e).ends_with("GeneratedClass"),
        )
    };
    // the first of the best ones
    let best = exports.iter().rev().max_by_key(|e| rank(e));
    best.map_or_else(Default::default, |e| (class_of(e), e.name.clone()))
}

/// class and tags of `asset` from the asset registry block
fn registry(data: &[u8], s: &Summary, asset: &str) -> Result<(String, Vec<(String, String)>)> {
    let mut found = (String::new(), Vec::new());
    if s.registry <= 0 {
        return Ok(found);
    }
    let mut c = Cur::new(data, s.registry.into())?;
    if s.ue4 >= DEPENDENCY_FLAGS {
        c.i64()?;
    }
    for i in 0..c.count(12)? {
        let path = c.string()?;
        let class = c.string()?;
        let ours = path.eq_ignore_ascii_case(asset);
        let keep = ours || i == 0;
        let mut tags = Vec::new();
        for _ in 0..c.count(8)? {
            let (key, value) = (c.string()?, c.string()?);
            // blueprints store whole search indexes as tags
            if keep && !value.is_empty() && value.len() <= MAX_TAG {
                tags.push((key, value));
            }
        }
        if keep {
            // newer packages write "/Script/Engine.StaticMesh"
            let class = class.rsplit('.').next().unwrap_or_default().to_string();
            found = (class, tags);
        }
        if ours {
            break;
        }
    }
    Ok(found)
}

fn soft_references(data: &[u8], s: &Summary, names: &Names) -> Result<Vec<String>> {
    let (count, offset) = s.soft;
    if count == 0 || offset <= 0 {
        return Ok(Vec::new());
    }
    let mut c = Cur::new(data, offset.into())?;
    let by_name = s.ue4 >= SOFT_OBJECT_PATH;
    let count = c.fits(count, if by_name { 8 } else { 4 })?;
    let mut out = Vec::with_capacity(count.min(1 << 16));
    for _ in 0..count {
        let mut path = if by_name {
            names.full(&mut c)?
        } else {
            c.string()?
        };
        if s.ue4 < PACKAGE_NAMES_ONLY {
            path.truncate(path.find('.').unwrap_or(path.len()));
        }
        out.push(path);
    }
    Ok(out)
}

/// packages of the project or its plugins, sorted and without repeats
fn own_packages<'a>(paths: impl Iterator<Item = &'a String>) -> Vec<String> {
    let outside = ["/Script/", "/Engine/", "/Temp/", "/Memory/"];
    paths
        .filter(|p| p.starts_with('/') && !outside.iter().any(|o| p.starts_with(o)))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .cloned()
        .collect()
}

fn parse(data: &[u8], s: &Summary, stem: &str) -> Result<Package> {
    let names = Names::read(data, s)?;
    let imports = imports(data, s, &names)?;
    let exports = exports(data, s, &names)?;
    let (mut class, mut asset) = main_asset(&exports, &imports, stem);
    let (registry_class, tags) = registry(data, s, &asset)?;
    if class.is_empty() {
        class = registry_class;
        asset = stem.to_string();
    }
    let soft = soft_references(data, s, &names)?;
    let packages = imports.iter().filter(|i| i.package).map(|i| &i.name);
    Ok(Package {
        class,
        asset,
        engine: s.engine.clone(),
        tags,
        depends: own_packages(packages),
        soft: own_packages(soft.iter()),
    })
}

/// the picture of `asset`, or of whatever else has one
fn picture(data: &[u8], s: &Summary, asset: &str) -> Result<Option<RgbaImage>> {
    if s.thumbnails <= 0 {
        return Ok(None);
    }
    let mut c = Cur::new(data, s.thumbnails.into())?;
    let mut entries = Vec::new();
    for _ in 0..c.count(12)? {
        c.string()?; // class
        let path = c.string()?;
        let offset = c.i32()?;
        entries.push((!path.eq_ignore_ascii_case(asset), offset));
    }
    entries.sort_by_key(|e| e.0);
    for (_, offset) in entries {
        let mut c = Cur::new(data, offset.into())?;
        let (width, height) = (c.i32()?, c.i32()?);
        // tiny ones are placeholders
        if width == 0 || height == 0 || width.max(height.saturating_abs()) <= 2 {
            continue;
        }
        let size = c.count(1)?;
        if size == 0 {
            continue;
        }
        // a negative height marks jpeg, the bytes say it too
        return decode(c.bytes(size)?, width, height.unsigned_abs()).map(Some);
    }
    Ok(None)
}

fn decode(bytes: &[u8], width: i32, height: u32) -> Result<RgbaImage> {
    let width = u32::try_from(width).map_err(|_| DAMAGED)?;
    if width > MAX_PICTURE || height > MAX_PICTURE {
        return Err("thumbnail too large".into());
    }
    let format = match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some(ImageFormat::Png),
        [0xFF, 0xD8, 0xFF, ..] => Some(ImageFormat::Jpeg),
        _ => None,
    };
    let mut image = match format {
        Some(format) => {
            let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
            let mut limits = Limits::default();
            limits.max_image_width = Some(MAX_PICTURE);
            limits.max_image_height = Some(MAX_PICTURE);
            limits.max_alloc = Some(128 << 20);
            reader.limits(limits);
            let image = reader.decode().map_err(|_| "damaged thumbnail")?;
            image.into_rgba8()
        }
        None if bytes.len() as u64 == u64::from(width) * u64::from(height) * 4 => {
            RgbaImage::from_raw(width, height, bytes.to_vec()).ok_or(DAMAGED)?
        }
        None => return Err("unknown thumbnail format".into()),
    };
    // unreal hands its bgra pixels to the encoders as if they were rgba, and alpha is leftover
    for p in image.pixels_mut() {
        p.0 = [p.0[2], p.0[1], p.0[0], 255];
    }
    Ok(image)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn open(path: &Path) -> Result<File> {
    File::open(path).map_err(|e| e.to_string())
}

pub fn read_from(r: &mut (impl Read + Seek), stem: &str) -> Result<Package> {
    let (data, s) = load(r)?;
    parse(&data, &s, stem)
}

pub fn thumbnail_from(r: &mut (impl Read + Seek), stem: &str) -> Result<Option<RgbaImage>> {
    let (data, s) = load(r)?;
    if s.thumbnails <= 0 {
        return Ok(None);
    }
    let names = Names::read(&data, &s)?;
    let imports = imports(&data, &s, &names)?;
    let exports = exports(&data, &s, &names)?;
    picture(&data, &s, &main_asset(&exports, &imports, stem).1)
}

pub fn read(path: &Path) -> Result<Package> {
    read_from(&mut open(path)?, &stem(path))
}

pub fn thumbnail(path: &Path) -> Result<Option<RgbaImage>> {
    thumbnail_from(&mut open(path)?, &stem(path))
}

/// for the thumbnail maker; the reason is empty when the package simply holds no picture
pub fn preview(path: &Path) -> Result<RgbaImage> {
    let image = thumbnail(path)?.ok_or_else(String::new)?;
    let (w, h) = image.dimensions();
    if w.max(h) <= SIDE {
        return Ok(image);
    }
    let fit = |side: u32| (side * SIDE / w.max(h)).max(1);
    Ok(image::imageops::thumbnail(&image, fit(w), fit(h)))
}

/// plain words for a class, such as "Static Mesh"
pub fn class_name(raw: &str) -> String {
    let known = match raw {
        "World" => "Level",
        "SoundWave" => "Sound",
        "Texture2D" => "Texture",
        "TextureCube" => "Cube Texture",
        "MaterialInstanceConstant" => "Material Instance",
        "AnimSequence" => "Animation",
        "AnimBlueprint" => "Animation Blueprint",
        "AnimMontage" => "Animation Montage",
        "WidgetBlueprint" => "Widget Blueprint",
        "MapBuildDataRegistry" => "Level Lighting Data",
        "ObjectRedirector" => "Redirector",
        "UserDefinedStruct" => "Structure",
        "UserDefinedEnum" => "Enumeration",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_string();
    }
    // split at capitals, keeping runs like "PCG" together
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' {
            out.push(' ');
            continue;
        }
        let after_lower = i > 0 && chars[i - 1].is_lowercase();
        let ends_run = i > 0
            && chars[i - 1].is_uppercase()
            && chars.get(i + 1).is_some_and(|n| n.is_lowercase());
        if c.is_uppercase() && (after_lower || ends_run) && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

pub fn kind(class: &str) -> Kind {
    match class {
        "Texture2D" | "TextureCube" | "Texture2DArray" | "TextureCubeArray" | "VolumeTexture" => {
            Kind::Texture
        }
        "StaticMesh" | "SkeletalMesh" => Kind::Model,
        "SoundWave" | "SoundCue" | "MetaSoundSource" => Kind::Audio,
        "Material" | "MaterialInstanceConstant" => Kind::Material,
        _ => Kind::Engine,
    }
}

/// the registry tags worth showing, as label and value
pub fn facts(tags: &[(String, String)]) -> Vec<(&'static str, String)> {
    const SHOWN: &[(&str, &str)] = &[
        ("Dimensions", "Size"),
        ("Format", "Format"),
        ("Triangles", "Triangles"),
        ("Vertices", "Vertices"),
        ("LODs", "LODs"),
        ("Materials", "Materials"),
        ("Bones", "Bones"),
        ("UVChannels", "UV channels"),
        ("ApproxSize", "Bounds (cm)"),
        ("NaniteEnabled", "Nanite"),
        ("Duration", "Duration (s)"),
        ("SequenceLength", "Duration (s)"),
        ("NumChannels", "Channels"),
        ("NumFrames", "Frames"),
        ("SampleRate", "Sample rate (Hz)"),
    ];
    let value = |key| tags.iter().find(|t| t.0 == key).map(|t| t.1.clone());
    SHOWN
        .iter()
        .filter_map(|&(key, label)| Some((label, value(key)?)))
        .collect()
}

fn parts(path: &str) -> impl DoubleEndedIterator<Item = &str> {
    path.split(['/', '\\']).filter(|p| !p.is_empty())
}

/// the file of `package` ("/Game/A/B" or "/Plugin/A/B") as needed by the file `from`,
/// out of `files`, which must be sorted by path
pub fn resolve<'a>(
    package: &str,
    from: &str,
    files: &'a [Arc<Indexed>],
) -> Option<&'a Arc<Indexed>> {
    let (mount, inside) = package.strip_prefix('/')?.split_once('/')?;
    let game = mount == "Game";
    let separator = if from.contains('\\') { "\\" } else { "/" };
    // the nearest folder called Content above `from`
    let mut content = None;
    let mut at = 0;
    for part in from.split_inclusive(['/', '\\']) {
        at += part.len();
        if part
            .trim_end_matches(['/', '\\'])
            .eq_ignore_ascii_case("content")
            && at < from.len()
        {
            content = Some(&from[..at]);
        }
    }
    let endings = [".uasset", ".umap"];
    if let Some(content) = content.filter(|_| game) {
        let base = format!("{content}{}", inside.replace('/', separator));
        let wanted = endings.map(|ending| format!("{base}{ending}"));
        for want in &wanted {
            if let Ok(i) = files.binary_search_by(|f| f.path.as_str().cmp(want)) {
                return Some(&files[i]);
            }
        }
        // the same with other capitals
        return files
            .iter()
            .find(|f| wanted.iter().any(|w| f.path.eq_ignore_ascii_case(w)));
    }
    // a plugin or a loose folder: the longest common ending, then the nearest to `from`.
    // a plugin's name alone proves nothing, so one more part has to match
    let wanted: Vec<&str> = parts(inside).collect();
    let last = *wanted.last()?;
    let least = if game { 1 } else { 2 };
    let score = |file: &str| {
        let (stem, _) = file.rsplit_once('.')?;
        let tail = parts(stem)
            .rev()
            .zip(wanted.iter().rev())
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .count();
        let near = parts(file)
            .zip(parts(from))
            .take_while(|(a, b)| a == b)
            .count();
        (tail >= least).then_some((tail, near))
    };
    // the name first, few files get further
    let named = |f: &Indexed| {
        is_package(f.name())
            && f.name()
                .rsplit_once('.')
                .is_some_and(|(stem, _)| stem.eq_ignore_ascii_case(last))
    };
    files
        .iter()
        .filter(|f| named(f))
        .filter_map(|f| Some((score(&f.path)?, f)))
        .max_by_key(|&(s, _)| s)
        .map(|(_, f)| f)
}

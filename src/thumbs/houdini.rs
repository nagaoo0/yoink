//! houdini files. a scene is a cpio archive, a digital asset is an indexed
//! container of sections, and .geo geometry is json.

use std::path::Path;

use image::RgbaImage;

use super::bgeo::{self, Node};
use super::mesh::{Mesh, NONE, Triangle};
use super::substance::{Facts, Source, picture};

// limits against damaged files, far above anything real
const MAX_INDEX: u64 = 64 << 10;
const MAX_ENTRIES: usize = 64;
const MAX_GEO: u64 = 256 << 20;
const MAX_POINTS: usize = 20_000_000;

const DAMAGED: &str = "the file is damaged";
const NOT_ASSET: &str = "not a Houdini digital asset";
const NOT_SCENE: &str = "not a Houdini scene";
const NO_SURFACE: &str = "no surface to draw";
const UNREAD_GEO: &str = "geometry stored in a way that cannot be read";

pub fn type_name(path: &Path) -> Option<&'static str> {
    Some(match extension(path).as_str() {
        "hip" | "hiplc" | "hipnc" => "Houdini scene",
        "hda" | "hdalc" | "hdanc" | "otl" => "Houdini digital asset",
        "geo" | "bgeo" => "Houdini geometry",
        "sc" if is_bgeo_sc(path) => "Houdini geometry",
        _ => return None,
    })
}

fn extension(path: &Path) -> String {
    let extension = path.extension().unwrap_or_default();
    extension.to_string_lossy().to_ascii_lowercase()
}

fn is_bgeo_sc(path: &Path) -> bool {
    let name = path.to_string_lossy().to_ascii_lowercase();
    name.ends_with(".bgeo.sc")
}

/// an asset's own icon when it carries one. scenes have no picture
pub fn thumbnail(path: &Path) -> Result<Option<RgbaImage>, String> {
    match type_name(path) {
        Some("Houdini scene") => scene(path).map(|_| None),
        Some("Houdini digital asset") => {
            let mut asset = Asset::open(path)?;
            asset.icon_data()?.map(|data| picture(&data)).transpose()
        }
        _ => Err("not a Houdini scene or asset".into()),
    }
}

#[allow(dead_code)] // for the details panel
pub fn facts(path: &Path) -> Result<Facts, String> {
    let kind = type_name(path).ok_or("not a Houdini file")?;
    let mut facts = vec![("Type", kind.to_string())];
    match kind {
        "Houdini scene" => facts.extend(scene(path)?),
        "Houdini digital asset" => {
            let asset = Asset::open(path)?;
            facts.push(("Operator", asset.operators[0].clone()));
            if !asset.label.is_empty() {
                facts.push(("Label", asset.label));
            }
            if asset.operators.len() > 1 {
                facts.push(("Operators", asset.operators.len().to_string()));
            }
        }
        _ => {}
    }
    Ok(facts)
}

/// name, place in the file and size of a section
type Section = (String, u64, u64);

/// "INDX", eight zeros, a count, then name, offset, size and time of each.
/// offsets count from the end of this list
fn index(source: &mut Source, at: u64) -> Result<Vec<Section>, String> {
    let room = source.len.saturating_sub(at).min(MAX_INDEX);
    let data = source.read(at, room)?;
    if !data.starts_with(b"INDX") {
        return Err(NOT_ASSET.into());
    }
    let mut c = Bytes(&data[4..]);
    c.take(8)?;
    let mut out = Vec::new();
    for _ in 0..c.u32()? {
        let name = c.string()?;
        let (offset, size) = (c.u32()?, c.u32()?);
        c.take(4)?;
        out.push((name, u64::from(offset), u64::from(size)));
    }
    let base = at + (data.len() - c.0.len()) as u64;
    for (_, offset, size) in &mut out {
        *offset += base;
        if *offset + *size > source.len {
            return Err("the file is cut short".into());
        }
    }
    Ok(out)
}

/// big endian, strings carry their length
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(DAMAGED)?;
        self.0 = rest;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn string(&mut self) -> Result<String, String> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

struct Asset {
    source: Source,
    sections: Vec<Section>,
    /// "Sop/name" of each operator in the library
    operators: Vec<String>,
    /// label and icon of the first one
    #[allow(dead_code)]
    label: String,
    icon: String,
}

impl Asset {
    fn open(path: &Path) -> Result<Asset, String> {
        let mut source = Source::open(path)?;
        let sections = index(&mut source, 0)?;
        let operators: Vec<String> = sections
            .iter()
            .filter(|s| s.0.contains('/'))
            .map(|s| s.0.clone())
            .collect();
        if operators.is_empty() {
            return Err("an asset library without assets".into());
        }
        let (mut label, mut icon) = (String::new(), String::new());
        if let Some(table) = sections.iter().find(|s| s.0 == "INDEX_SECTION") {
            let data = source.read(table.1, table.2)?;
            // count, a version, then name, label, path and icon
            let mut c = Bytes(&data);
            c.take(8)?;
            c.string()?;
            label = c.string()?;
            c.string()?;
            icon = c.string()?;
        }
        Ok(Asset {
            source,
            sections,
            operators,
            label,
            icon,
        })
    }

    /// an icon such as "opdef:/Sop/name?IconImage" is a section of the asset.
    /// any other name is one of houdini's own icons, which the file does not hold
    fn icon_data(&mut self) -> Result<Option<Vec<u8>>, String> {
        let Some((_, wanted)) = self
            .icon
            .strip_prefix("opdef:")
            .and_then(|i| i.split_once('?'))
        else {
            return Ok(None);
        };
        let first = self.sections.iter().find(|s| s.0 == self.operators[0]);
        let first = first.ok_or(DAMAGED)?;
        let sections = index(&mut self.source, first.1)?;
        let Some(section) = sections.iter().find(|s| s.0 == wanted) else {
            return Ok(None);
        };
        let data = self.source.read(section.1, section.2)?;
        // svg and houdini's own picture format cannot be drawn here
        let known = image::guess_format(&data).is_ok();
        Ok(known.then_some(data))
    }
}

/// the limited licences save scenes scrambled, so only the licence shows
fn licence(start: &[u8]) -> Option<&'static str> {
    match start.get(..6)? {
        b"HouLC\x1a" => Some("Indie"),
        b"HouNC\x1a" => Some("Non-commercial"),
        _ => None,
    }
}

/// what .variables and .start say. entries have a 76 byte header of octal text
fn scene(path: &Path) -> Result<Facts, String> {
    let mut source = Source::open(path)?;
    let mut at = 0;
    if let Some(licence) = licence(&source.read(0, source.len.min(6))?) {
        return Ok(vec![("Licence", licence.to_string())]);
    }
    let mut facts = vec![("Format", "cpio".to_string())];
    for _ in 0..MAX_ENTRIES {
        let head = source.read(at, 76)?;
        if !head.starts_with(b"070707") {
            return Err(NOT_SCENE.into());
        }
        let octal = |range: std::ops::Range<usize>| {
            let text = std::str::from_utf8(&head[range]).ok();
            text.and_then(|t| u64::from_str_radix(t, 8).ok())
                .ok_or(DAMAGED)
        };
        let (name_size, size) = (octal(59..65)?, octal(65..76)?);
        let name = source.read(at + 76, name_size)?;
        let body = at + 76 + name_size;
        at = body + size;
        match name.strip_suffix(&[0]).unwrap_or(&name) {
            b".start" => {
                let text = source.read(body, size.min(MAX_INDEX))?;
                for line in String::from_utf8_lossy(&text).lines() {
                    match line.split_ascii_whitespace().collect::<Vec<_>>()[..] {
                        ["fps", fps] => facts.push(("FPS", fps.into())),
                        ["frange", from, to] => facts.push(("Frames", format!("{from} to {to}"))),
                        _ => {}
                    }
                }
            }
            b".variables" => {
                let text = source.read(body, size.min(MAX_INDEX))?;
                let text = String::from_utf8_lossy(&text);
                let set = |key: &str| {
                    let after = text.split_once(&format!("{key} = '"))?.1;
                    Some(after.split_once('\'')?.0.to_string())
                };
                if let Some(version) = set("_HIP_SAVEVERSION") {
                    facts.push(("Saved with", format!("Houdini {version}")));
                }
                return Ok(facts);
            }
            b"TRAILER!!!" => return Ok(facts),
            _ => {}
        }
    }
    Ok(facts)
}

/// the value after a key in a list of keys and values, which is how geometry
/// writes its maps
fn get<'a>(list: &'a Node, key: &str) -> Option<&'a Node> {
    let Node::List(list) = list else { return None };
    let mut pairs = list.as_chunks::<2>().0.iter();
    pairs.find(|p| is(&p[0], key)).map(|p| &p[1])
}

fn is(node: &Node, text: &str) -> bool {
    matches!(node, Node::Text(t) if t == text)
}

fn list(node: &Node) -> Option<&[Node]> {
    match node {
        Node::List(list) => Some(list),
        _ => None,
    }
}

fn numbers(node: &Node) -> Option<Vec<f64>> {
    match node {
        Node::Numbers(n) => Some(n.clone()),
        Node::List(list) => list
            .iter()
            .map(|n| match n {
                Node::Number(n) => Some(*n),
                Node::Bool(b) => Some(f64::from(u8::from(*b))),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

/// whole numbers that are not negative
fn listed(node: &Node) -> Option<Vec<usize>> {
    let whole = |n: f64| (n >= 0.0 && n.fract() == 0.0 && n <= 1e15).then_some(n as usize);
    numbers(node)?.into_iter().map(whole).collect()
}

fn whole(node: Option<&Node>) -> Option<usize> {
    match node? {
        &Node::Number(n) if n >= 0.0 && n.fract() == 0.0 && n <= 1e15 => Some(n as usize),
        _ => None,
    }
}

fn from_json(value: serde_json::Value) -> Node {
    use serde_json::Value;
    match value {
        Value::Null => Node::Null,
        Value::Bool(b) => Node::Bool(b),
        Value::Number(n) => Node::Number(n.as_f64().unwrap_or_default()),
        Value::String(s) => Node::Text(s),
        Value::Array(a) => Node::List(a.into_iter().map(from_json).collect()),
        Value::Object(map) => Node::List(
            map.into_iter()
                .flat_map(|(k, v)| [Node::Text(k), from_json(v)])
                .collect(),
        ),
    }
}

/// points and polygons of a .geo, .bgeo or .bgeo.sc file
pub fn geo(path: &Path) -> Result<Mesh, String> {
    let file = document(path)?;
    let mut mesh = Mesh::new();
    let count = whole(get(&file, "pointcount")).ok_or(UNREAD_GEO)?;
    // particles and volumes may come with points only, and that is no error
    if whole(get(&file, "primitivecount")) == Some(0) {
        return Err(NO_SURFACE.into());
    }
    if count > MAX_POINTS {
        return Err("too large to read".into());
    }
    mesh.positions = attribute(&file, "P", count).ok_or(UNREAD_GEO)?;
    let normals = attribute(&file, "N", count);
    if let Some(normals) = &normals {
        mesh.normals.clone_from(normals);
    }
    let corners: Vec<u32> = get(&file, "topology")
        .and_then(|t| listed(get(get(t, "pointref")?, "indices")?))
        .ok_or(UNREAD_GEO)?
        .into_iter()
        .map(|i| u32::try_from(i).unwrap_or(NONE))
        .collect();
    let primitives = get(&file, "primitives").and_then(list);
    for pair in primitives.ok_or(NO_SURFACE)? {
        let pair = list(pair).filter(|p| p.len() == 2).ok_or(UNREAD_GEO)?;
        polygons(&mut mesh, &corners, normals.is_some(), &pair[0], &pair[1]).ok_or(UNREAD_GEO)?;
    }
    if mesh.triangles.is_empty() {
        return Err(NO_SURFACE.into());
    }
    mesh.done()
}

fn document(path: &Path) -> Result<Node, String> {
    let name = path.to_string_lossy().to_ascii_lowercase();
    let mut source = Source::open(path)?;
    if source.len > MAX_GEO {
        return Err("too large to read".into());
    }
    let data = source.read_up_to(0, source.len, MAX_GEO)?;
    if name.ends_with(".bgeo.sc") {
        return bgeo::parse(&bgeo::unpack(&data)?);
    }
    if name.ends_with(".bgeo") {
        return bgeo::parse(&data);
    }
    let json = serde_json::from_slice(&data).map_err(|_| "not a readable .geo file")?;
    Ok(from_json(json))
}

/// a point attribute of three numbers, as tuples or as pages
fn attribute(file: &Node, name: &str, count: usize) -> Option<Vec<[f32; 3]>> {
    let attributes = list(get(get(file, "attributes")?, "pointattributes")?)?;
    let found = attributes
        .iter()
        .filter_map(list)
        .find(|a| a.len() == 2 && get(&a[0], "name").is_some_and(|n| is(n, name)))?;
    let values = get(&found[1], "values")?;
    let width = whole(get(values, "size")).filter(|&n| (3..=4).contains(&n))?;
    let vector = |v: &[f64]| Some([v[0] as f32, v[1] as f32, v.get(2).copied()? as f32]);
    let out: Vec<[f32; 3]> = if let Some(tuples) = get(values, "tuples") {
        let tuples = list(tuples)?.iter();
        tuples
            .map(|t| vector(&numbers(t).filter(|t| t.len() >= 3)?))
            .collect::<Option<_>>()?
    } else {
        pages(values, width, count)?
            .chunks_exact(width)
            .map(vector)
            .collect::<Option<_>>()?
    };
    (out.len() == count).then_some(out)
}

/// a page holds its values one packed part after the other. a part that is the
/// same all through a page is written once
fn pages(values: &Node, width: usize, count: usize) -> Option<Vec<f64>> {
    let data = numbers(get(values, "rawpagedata")?)?;
    let page = whole(get(values, "pagesize")).filter(|&n| n > 0)?;
    let packing = match get(values, "packing") {
        Some(packing) => listed(packing)?,
        None => vec![width],
    };
    if packing.iter().try_fold(0usize, |a, &b| a.checked_add(b)) != Some(width) {
        return None;
    }
    let constant: Vec<Vec<f64>> = match get(values, "constantpageflags") {
        Some(flags) => list(flags)?.iter().map(numbers).collect::<Option<_>>()?,
        None => Vec::new(),
    };
    // count is bounded by MAX_POINTS and width by 4
    let mut out = vec![0.0; count * width];
    let mut at = 0;
    for start in (0..count).step_by(page) {
        let here = page.min(count - start);
        let mut column = 0;
        for (part, &size) in packing.iter().enumerate() {
            let flag = constant.get(part).and_then(|f| f.get(start / page));
            let same = flag.is_some_and(|&f| f != 0.0);
            let stored = if same { 1 } else { here };
            let slice = data.get(at..at + stored * size)?;
            for i in 0..here {
                let from = if same { 0 } else { i * size };
                let to = (start + i) * width + column;
                out[to..to + size].copy_from_slice(&slice[from..from + size]);
            }
            at += stored * size;
            column += size;
        }
    }
    Some(out)
}

/// one entry of the primitive list. kinds other than polygons are passed over
fn polygons(
    mesh: &mut Mesh,
    corners: &[u32],
    shaded: bool,
    head: &Node,
    body: &Node,
) -> Option<()> {
    let Node::Text(kind) = get(head, "type")? else {
        return None;
    };
    // vertex numbers of one face, turned into a fan. houdini winds clockwise
    let mut face = |vertices: &mut dyn Iterator<Item = usize>| -> Option<()> {
        let mut points = vertices.map(|v| corners.get(v).copied().unwrap_or(NONE));
        let (Some(first), Some(mut last)) = (points.next(), points.next()) else {
            return Some(());
        };
        for next in points {
            let room = mesh.push(Triangle {
                positions: [first, next, last],
                normals: if shaded {
                    [first, next, last]
                } else {
                    [NONE; 3]
                },
                uvs: [NONE; 3],
                material: 0,
            });
            // only a file made to do harm lists this many faces
            if !room {
                return None;
            }
            last = next;
        }
        Some(())
    };
    match kind.as_str() {
        "Polygon_run" => {
            let mut start = whole(get(body, "startvertex"))?;
            let sizes = match get(body, "nvertices") {
                Some(sizes) => listed(sizes)?.into_iter().map(|n| (n, 1)).collect(),
                // run length encoded: size, how many, size, how many
                None => listed(get(body, "nvertices_rle")?)?
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| (c[0], c[1]))
                    .collect::<Vec<_>>(),
            };
            for (size, count) in sizes {
                for _ in 0..count {
                    let end = start.checked_add(size).filter(|&e| e <= corners.len())?;
                    if size == 0 {
                        break;
                    }
                    face(&mut (start..end))?;
                    start = end;
                }
            }
        }
        "Poly" if !matches!(get(body, "closed"), Some(Node::Bool(false))) => {
            face(&mut listed(get(body, "vertex")?)?.into_iter())?;
        }
        "run" if is(get(head, "runtype")?, "Poly") => {
            // each row holds the fields named as varying, in their order
            let varying = list(get(head, "varyingfields")?)?;
            let column = varying.iter().position(|f| is(f, "vertex"))?;
            for row in list(body)? {
                face(&mut listed(list(row)?.get(column)?)?.into_iter())?;
            }
        }
        _ => {}
    }
    Some(())
}

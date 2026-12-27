//! every file here is made in memory

use std::io::Write;
use std::path::{Path, PathBuf};

use image::{ImageFormat, Rgba, RgbaImage};

use super::{houdini, substance};

fn save(name: &str, data: &[u8]) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/test-files")
        .join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, data).unwrap();
    path
}

fn png(side: u32, red: u8) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    let image = RgbaImage::from_pixel(side, side, Rgba([red, 0, 0, 255]));
    image.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

// the qt data stream

fn counted(data: &[u8]) -> Vec<u8> {
    [&(data.len() as u32).to_be_bytes(), data].concat()
}

fn utf16(text: &str) -> Vec<u8> {
    counted(
        &text
            .encode_utf16()
            .flat_map(u16::to_be_bytes)
            .collect::<Vec<_>>(),
    )
}

fn variant(kind: u32, value: &[u8]) -> Vec<u8> {
    [&kind.to_be_bytes()[..], &[0], value].concat()
}

fn map(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = (entries.len() as u32).to_be_bytes().to_vec();
    for (key, value) in entries {
        out.extend(utf16(key));
        out.extend(value);
    }
    out
}

fn previews(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let entries: Vec<_> = entries.iter().map(|(k, v)| (*k, counted(v))).collect();
    variant(12, &counted(&map(&entries)))
}

// hdf5

enum Node<'a> {
    Data(Vec<u8>),
    Group(Vec<(&'a str, Node<'a>)>),
}

fn le(out: &mut Vec<u8>, value: u64, size: usize) {
    out.extend(&value.to_le_bytes()[..size]);
}

fn header(out: &mut Vec<u8>, messages: &[(u64, Vec<u8>)]) -> u64 {
    let at = out.len() as u64;
    let size: usize = messages.iter().map(|m| 8 + m.1.len()).sum();
    le(out, 1, 2);
    le(out, messages.len() as u64, 2);
    le(out, 1, 4);
    le(out, size as u64, 8);
    for (kind, body) in messages {
        le(out, *kind, 2);
        le(out, body.len() as u64, 2);
        le(out, 0, 4);
        out.extend(body);
    }
    at
}

/// appends a node and gives the address of its header
fn node(out: &mut Vec<u8>, what: &Node) -> u64 {
    match what {
        Node::Data(data) => {
            let at = out.len() as u64;
            out.extend(data);
            let mut space = vec![1, 1, 0, 0, 0, 0, 0, 0];
            le(&mut space, data.len() as u64, 8);
            let mut layout = vec![3, 1];
            le(&mut layout, at, 8);
            le(&mut layout, data.len() as u64, 8);
            header(out, &[(1, space), (8, layout)])
        }
        Node::Group(members) => {
            let mut names = vec![0; 8];
            let mut entries = Vec::new();
            for (name, member) in members {
                entries.push((names.len() as u64, node(out, member)));
                names.extend(name.as_bytes());
                names.push(0);
            }
            let names_at = out.len() as u64;
            out.extend(&names);
            let heap = out.len() as u64;
            out.extend(b"HEAP\0\0\0\0");
            le(out, names.len() as u64, 8);
            le(out, 0, 8);
            le(out, names_at, 8);
            let leaf = out.len() as u64;
            out.extend(b"SNOD\x01\0");
            le(out, entries.len() as u64, 2);
            for (name, at) in entries {
                le(out, name, 8);
                le(out, at, 8);
                out.extend([0; 24]);
            }
            let tree = out.len() as u64;
            out.extend(b"TREE\0\0");
            le(out, 1, 2);
            le(out, u64::MAX, 8);
            le(out, u64::MAX, 8);
            le(out, 0, 8);
            le(out, leaf, 8);
            le(out, 0, 8);
            let mut table = Vec::new();
            le(&mut table, tree, 8);
            le(&mut table, heap, 8);
            header(out, &[(0x11, table)])
        }
    }
}

fn hdf(root: Vec<(&str, Node)>) -> Vec<u8> {
    let mut out = vec![0; 96];
    out[..8].copy_from_slice(b"\x89HDF\r\n\x1a\n");
    (out[13], out[14]) = (8, 8);
    let root = node(&mut out, &Node::Group(root));
    let end = out.len() as u64;
    out[40..48].copy_from_slice(&end.to_le_bytes());
    out[64..72].copy_from_slice(&root.to_le_bytes());
    out
}

fn preset(meta: Vec<u8>) -> Vec<u8> {
    let meta = Node::Group(vec![("preset.bin", Node::Data(meta))]);
    hdf(vec![(".alg_meta", meta)])
}

fn smart_material() -> Vec<u8> {
    preset(map(&[
        (
            "relative_shelf_path",
            variant(10, &utf16("/smart-materials")),
        ),
        (
            "previews",
            previews(&[("basecolor", png(2, 1)), ("__DEFAULT_PREVIEW__", png(8, 2))]),
        ),
    ]))
}

fn project() -> Vec<u8> {
    let part = |n: u32| variant(2, &n.to_be_bytes());
    let settings = map(&[
        ("projectUUID", variant(30, &[7; 16])),
        ("versionAtLastSave/major", part(12)),
        ("versionAtLastSave/minor", part(1)),
        ("versionAtLastSave/patch", part(2)),
    ]);
    hdf(vec![("projectsettings.ini", Node::Data(settings))])
}

fn fact(facts: &substance::Facts, name: &str) -> String {
    let found = facts.iter().find(|f| f.0 == name);
    found.map(|f| f.1.clone()).unwrap_or_default()
}

#[test]
fn smart_material_gives_its_default_preview() {
    let path = save("a.spsm", &smart_material());
    let picture = substance::thumbnail(&path).unwrap().unwrap();
    assert_eq!((picture.width(), picture.get_pixel(0, 0)[0]), (8, 2));
    let facts = substance::facts(&path).unwrap();
    assert_eq!(fact(&facts, "Shelf"), "smart-materials");
}

#[test]
fn chosen_picture_wins() {
    let chosen = variant(70, &[&1u32.to_be_bytes()[..], &png(4, 9)].concat());
    let meta = map(&[
        ("previews", previews(&[("__DEFAULT_PREVIEW__", png(8, 2))])),
        ("custom-preview", chosen),
    ]);
    let picture = substance::thumbnail(&save("b.sppr", &preset(meta))).unwrap();
    assert_eq!(picture.unwrap().width(), 4);
}

#[test]
fn channels_and_embedded_resources_are_not_thumbnails() {
    let meta = map(&[("previews", previews(&[("basecolor", png(2, 1))]))]);
    let resources = Node::Group(vec![("x.sbsar", Node::Data(png(8, 3)))]);
    let inner = Node::Group(vec![("preset.bin", Node::Data(meta))]);
    let data = hdf(vec![(".alg_meta", inner), ("resources", resources)]);
    assert_eq!(substance::thumbnail(&save("c.spsm", &data)), Ok(None));
    let none = hdf(vec![("preset.bin", Node::Data(png(8, 3)))]);
    assert_eq!(substance::thumbnail(&save("d.spsm", &none)), Ok(None));
}

#[test]
fn project_tells_its_version_and_has_no_picture() {
    let path = save("e.spp", &project());
    assert_eq!(substance::thumbnail(&path), Ok(None));
    let facts = substance::facts(&path).unwrap();
    assert_eq!(fact(&facts, "Saved with"), "Painter 12.1.2");
}

#[test]
fn details_beside_a_file_are_its_preview() {
    let mut archive = b"7z\xbc\xaf\x27\x1c\0\x03".to_vec();
    archive.extend([0; 24]);
    let meta = map(&[("previews", previews(&[("__DEFAULT_PREVIEW__", png(8, 2))]))]);
    let path = save("shelf/f.sbsar", &archive);
    save("shelf/.alg_meta/f.sbsar", &meta);
    assert_eq!(substance::thumbnail(&path).unwrap().unwrap().width(), 8);
    // as painter writes them for an archive: one set of keys per graph
    let graph = map(&[(
        "graph-id-Name(1)/Name-previews",
        previews(&[("__DEFAULT_PREVIEW__", png(4, 2))]),
    )]);
    save("shelf/.alg_meta/f.sbsar", &graph);
    assert_eq!(substance::thumbnail(&path).unwrap().unwrap().width(), 4);
    save("shelf/.alg_meta/f.sbsar", b"nonsense");
    assert_eq!(substance::thumbnail(&path), Ok(None));
}

fn base64(data: &[u8]) -> String {
    const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for part in data.chunks(3) {
        let mut three = [0; 3];
        three[..part.len()].copy_from_slice(part);
        let bits = u32::from_be_bytes([0, three[0], three[1], three[2]]);
        for i in 0..4 {
            out.push(match i <= part.len() {
                true => SET[(bits >> (18 - 6 * i)) as usize & 63] as char,
                false => '=',
            });
        }
    }
    out
}

fn graph() -> String {
    let plain = png(6, 5);
    let mut packed = (plain.len() as u32).to_be_bytes().to_vec();
    let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), Default::default());
    zlib.write_all(&plain).unwrap();
    packed.extend(zlib.finish().unwrap());
    format!(
        r#"<?xml version="1.0"?><package><formatVersion v="1.1"/><content><group><content>
        <graph><attributes><label v="Wet"/><icon><strdata v="{}"/></icon></attributes></graph>
        </content></group></content></package>"#,
        base64(&packed)
    )
}

#[test]
fn graph_icon_is_unpacked() {
    let path = save("g.sbs", graph().as_bytes());
    assert_eq!(substance::thumbnail(&path).unwrap().unwrap().width(), 6);
    assert_eq!(fact(&substance::facts(&path).unwrap(), "Label"), "Wet");
}

#[test]
fn deeply_nested_xml_is_survived() {
    let text = format!(
        "<package><content>{}{}</content></package>",
        "<a>".repeat(200_000),
        "</a>".repeat(200_000)
    );
    let _ = substance::thumbnail(&save("deep.sbs", text.as_bytes()));
}

// houdini

fn index(sections: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"INDX\0\0\0\0\0\0\0\0".to_vec();
    out.extend((sections.len() as u32).to_be_bytes());
    let mut offset = 0u32;
    for (name, data) in sections {
        out.extend(counted(name.as_bytes()));
        out.extend(offset.to_be_bytes());
        out.extend((data.len() as u32).to_be_bytes());
        out.extend([0; 4]);
        offset += data.len() as u32;
    }
    for (_, data) in sections {
        out.extend(data);
    }
    out
}

fn asset(icon: &str) -> Vec<u8> {
    let mut table = [1u32.to_be_bytes(), 4u32.to_be_bytes()].concat();
    for text in ["box", "A Box", "oplib:/Sop/box?Sop/box", icon] {
        table.extend(counted(text.as_bytes()));
    }
    let inside = index(&[("IconImage", png(5, 1)), ("IconSVG", b"<svg/>".to_vec())]);
    index(&[("INDEX_SECTION", table), ("Sop/box", inside)])
}

#[test]
fn asset_icon_of_its_own_only() {
    let path = save("h.hda", &asset("opdef:/Sop/box?IconImage"));
    assert_eq!(houdini::thumbnail(&path).unwrap().unwrap().width(), 5);
    for icon in [
        "SOP_subnet",
        "",
        "opdef:/Sop/box?IconSVG",
        "opdef:/Sop/box?Gone",
    ] {
        let path = save("i.hda", &asset(icon));
        assert_eq!(houdini::thumbnail(&path), Ok(None), "{icon}");
    }
    let facts = houdini::facts(&path).unwrap();
    assert_eq!(fact(&facts, "Operator"), "Sop/box");
    assert_eq!(fact(&facts, "Label"), "A Box");
}

fn entry(name: &str, data: &str) -> Vec<u8> {
    let head = format!(
        "070707{}{:06o}{:011o}",
        "0".repeat(53),
        name.len() + 1,
        data.len()
    );
    [head.as_bytes(), name.as_bytes(), &[0], data.as_bytes()].concat()
}

fn scene() -> Vec<u8> {
    [
        entry(".start", "fps 24\nfrange 1 240\n"),
        entry(".variables", "set -g _HIP_SAVEVERSION = '19.5.435'\n"),
    ]
    .concat()
}

#[test]
fn scene_facts() {
    let path = save("j.hip", &scene());
    assert_eq!(houdini::thumbnail(&path), Ok(None));
    let facts = houdini::facts(&path).unwrap();
    assert_eq!(fact(&facts, "Saved with"), "Houdini 19.5.435");
    assert_eq!(fact(&facts, "Frames"), "1 to 240");
    let indie = save("k.hiplc", b"HouLC\x1a0123");
    assert_eq!(fact(&houdini::facts(&indie).unwrap(), "Licence"), "Indie");
    assert_eq!(houdini::thumbnail(&indie), Ok(None));
}

/// a square and a triangle, in the three ways polygons are written
fn geometry(primitives: &str, values: &str) -> String {
    format!(
        r#"["fileversion","19.5","pointcount",4,
        "topology",["pointref",["indices",[0,1,2,3,0,1,2]]],
        "attributes",["pointattributes",[[["scope","public","name","P"],["size",3,"values",{values}]]]],
        "primitives",[{primitives}]]"#
    )
}

const TUPLES: &str = r#"["size",3,"tuples",[[0,0,0],[1,0,0],[1,1,0],[0,1,0]]]"#;
const PAGES: &str = r#"["size",3,"pagesize",1024,"rawpagedata",[0,0,0,1,0,0,1,1,0,0,1,0]]"#;

#[test]
fn geometry_polygons() {
    let kinds = [
        r#"[["type","Polygon_run"],["startvertex",0,"nprimitives",2,"nvertices_rle",[4,1,3,1]]]"#,
        r#"[["type","Polygon_run"],["startvertex",0,"nprimitives",2,"nvertices",[4,3]]]"#,
        r#"[["type","Poly"],["vertex",[0,1,2,3],"closed",true]],
           [["type","Poly"],["vertex",[4,5,6]]]"#,
        r#"[["type","run","runtype","Poly","varyingfields",["vertex"]],[[[0,1,2,3]],[[4,5,6]]]]"#,
    ];
    for (primitives, values) in kinds.iter().zip([TUPLES, PAGES, TUPLES, PAGES]) {
        let path = save("l.geo", geometry(primitives, values).as_bytes());
        let mesh = houdini::geo(&path).unwrap();
        assert_eq!(mesh.positions.len(), 4, "{primitives}");
        assert_eq!(mesh.positions[2], [1.0, 1.0, 0.0]);
        let corners: Vec<_> = mesh.triangles.iter().map(|t| t.positions).collect();
        assert_eq!(corners, [[0, 2, 1], [0, 3, 2], [0, 2, 1]], "{primitives}");
    }
    let split = r#"["size",3,"packing",[1,1,1],"rawpagedata",[0,0,0]]"#;
    let path = save("m.geo", geometry(kinds[0], split).as_bytes());
    assert!(houdini::geo(&path).is_err());
}

fn read_all(path: &Path) {
    let _ = substance::thumbnail(path);
    let _ = substance::facts(path);
    let _ = houdini::thumbnail(path);
    let _ = houdini::facts(path);
    let _ = houdini::geo(path);
}

#[test]
fn cut_and_flipped_files_only_ever_fail() {
    let kind = r#"[["type","Polygon_run"],["startvertex",0,"nvertices_rle",[4,1,3,1]]]"#;
    for (name, data) in [
        ("n.spsm", smart_material()),
        ("n.spp", project()),
        ("n.sbs", graph().into_bytes()),
        ("n.hda", asset("opdef:/Sop/box?IconImage")),
        ("n.hip", scene()),
        ("n.geo", geometry(kind, TUPLES).into_bytes()),
    ] {
        for end in 0..data.len() {
            read_all(&save(name, &data[..end]));
        }
        for at in 0..data.len() {
            for value in [0x00, 0x7f, 0xff, data[at] ^ 1] {
                let mut bad = data.clone();
                bad[at] = value;
                read_all(&save(name, &bad));
            }
        }
    }
}

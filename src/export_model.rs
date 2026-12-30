//! Scale and turn written into a copy of a model, for where no script can do it on import.

use std::fs;
use std::io::Write;
use std::path::Path;

use memchr::memmem;
use serde_json::{Value, json};

use super::{Turn, extension};

const DAMAGED: &str = "the file can't be read";

type Rewrite = fn(&[u8], f64, Turn) -> Result<Vec<u8>, String>;

/// rewrites the file at `path`, which must be a copy. it is left alone on an error
pub fn adjust(path: &Path, scale: f64, turn: Turn) -> Result<(), String> {
    let rewrite: Rewrite = match extension(path).as_str() {
        "obj" => obj,
        "stl" => stl,
        "gltf" => gltf,
        "glb" => glb,
        "fbx" => fbx,
        _ => return Err("scale and turn need another format".into()),
    };
    let bytes = fs::read(path).map_err(|_| DAMAGED)?;
    replace(path, &rewrite(&bytes, scale, turn)?)
}

/// writes beside the file and renames over it, so that it is never left half written
pub fn replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let beside = path.with_file_name(format!("yoink-{:x}.part", super::unique()));
    fs::write(&beside, bytes)
        .and_then(|()| fs::rename(&beside, path))
        .map_err(|_| {
            let _ = fs::remove_file(&beside);
            "could not be written".into()
        })
}

fn turned(turn: Turn, [x, y, z]: [f64; 3]) -> [f64; 3] {
    match turn {
        Turn::Keep => [x, y, z],
        Turn::YToZ => [x, -z, y],
        Turn::ZToY => [x, z, -y],
    }
}

/// rewrites the three numbers after each keyword, the rest stays as it is.
/// a keyword says whether its numbers are a place, which is scaled, or a direction
fn lines(
    bytes: &[u8],
    keywords: &[(&str, bool)],
    scale: f64,
    turn: Turn,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(bytes.len());
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let text = line.trim_ascii_start();
        let found = keywords.iter().find(|(word, _)| {
            text.strip_prefix(word.as_bytes())
                .is_some_and(|rest| rest.starts_with(b" ") || rest.starts_with(b"\t"))
        });
        let Some(&(word, place)) = found else {
            out.extend(line);
            continue;
        };
        let start = line.len() - text.len() + word.len();
        out.extend(&line[..start]);
        let mut rest = &line[start..];
        let mut numbers = [0.0; 3];
        for number in &mut numbers {
            let from = rest.trim_ascii_start();
            let length = from.iter().position(u8::is_ascii_whitespace);
            let (word, after) = from.split_at(length.unwrap_or(from.len()));
            *number = std::str::from_utf8(word)
                .ok()
                .and_then(|w| w.parse().ok())
                .ok_or(DAMAGED)?;
            rest = after;
        }
        for number in turned(turn, numbers) {
            let number = if place { number * scale } else { number };
            let _ = write!(out, " {number}");
        }
        out.extend(rest);
    }
    Ok(out)
}

fn obj(bytes: &[u8], scale: f64, turn: Turn) -> Result<Vec<u8>, String> {
    lines(bytes, &[("v", true), ("vn", false)], scale, turn)
}

fn stl(bytes: &[u8], scale: f64, turn: Turn) -> Result<Vec<u8>, String> {
    // binary: 80 bytes of header, a count, then 50 bytes per triangle
    let count = bytes.get(80..84).and_then(|b| b.try_into().ok());
    let binary = count
        .is_some_and(|count| bytes.len() as u64 == 84 + 50 * u64::from(u32::from_le_bytes(count)));
    if !binary {
        if !bytes.trim_ascii_start().starts_with(b"solid") {
            return Err(DAMAGED.into());
        }
        let keywords = [("vertex", true), ("facet normal", false)];
        return lines(bytes, &keywords, scale, turn);
    }
    let mut out = bytes.to_vec();
    for triangle in out[84..].as_chunks_mut::<50>().0 {
        // the normal and then three corners
        for (i, point) in triangle[..48]
            .as_chunks_mut::<12>()
            .0
            .iter_mut()
            .enumerate()
        {
            let fours = point.as_chunks_mut::<4>().0;
            let number = |i: usize| f64::from(f32::from_le_bytes(fours[i]));
            let new = turned(turn, [number(0), number(1), number(2)]);
            let scale = if i == 0 { 1.0 } else { scale };
            for (four, number) in fours.iter_mut().zip(new) {
                *four = ((number * scale) as f32).to_le_bytes();
            }
        }
    }
    Ok(out)
}

/// one new node holds what were the roots of the scenes
fn gltf(bytes: &[u8], scale: f64, turn: Turn) -> Result<Vec<u8>, String> {
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut file: Value = serde_json::from_slice(text).map_err(|_| DAMAGED)?;
    let wrapper = file["nodes"].as_array().ok_or(DAMAGED)?.len();
    let mut roots = Vec::new();
    let scenes = file.get_mut("scenes").and_then(Value::as_array_mut);
    for scene in scenes.into_iter().flatten() {
        let Some(nodes) = scene.get_mut("nodes").and_then(Value::as_array_mut) else {
            continue;
        };
        for node in nodes.drain(..) {
            if !roots.contains(&node) {
                roots.push(node);
            }
        }
        nodes.push(wrapper.into());
    }
    if roots.is_empty() {
        return Err("no scene inside".into());
    }
    let half = f64::from(turn.degrees()).to_radians() / 2.0;
    let node = json!({
        "children": roots,
        "scale": [scale, scale, scale],
        "rotation": [half.sin(), 0.0, 0.0, half.cos()],
    });
    file["nodes"].as_array_mut().ok_or(DAMAGED)?.push(node);
    serde_json::to_vec(&file).map_err(|_| DAMAGED.into())
}

/// the json chunk comes first and is rebuilt, the others are copied
fn glb(bytes: &[u8], scale: f64, turn: Turn) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(b"glTF") || bytes.get(16..20) != Some(b"JSON") {
        return Err(DAMAGED.into());
    }
    let length = bytes[12..16].try_into().map_err(|_| DAMAGED)?;
    let end = 20 + u32::from_le_bytes(length) as usize;
    let mut text = gltf(bytes.get(20..end).ok_or(DAMAGED)?, scale, turn)?;
    text.resize(text.len().next_multiple_of(4), b' ');
    let rest = &bytes[end..];
    let size = |n: usize| u32::try_from(n).map(u32::to_le_bytes);
    let total = size(20 + text.len() + rest.len()).map_err(|_| "too large")?;
    let length = size(text.len()).map_err(|_| "too large")?;
    Ok([&bytes[..8], &total, &length, b"JSON", &text, rest].concat())
}

/// where the value of a property in a binary fbx starts: after its name come its type,
/// label and flags, then a letter for the kind of value
fn property(bytes: &[u8], name: &str, kind: u8, size: usize) -> Result<usize, String> {
    let missing = || "no unit and axis settings inside".to_owned();
    let mut key = vec![b'S'];
    key.extend((name.len() as u32).to_le_bytes());
    key.extend(name.as_bytes());
    let mut at = memmem::find(bytes, &key).ok_or_else(missing)? + key.len();
    for _ in 0..3 {
        let head = bytes.get(at..at + 5).filter(|head| head[0] == b'S');
        let length = head.and_then(|head| head[1..].try_into().ok());
        at += 5 + u32::from_le_bytes(length.ok_or_else(missing)?) as usize;
    }
    let value = bytes.get(at..at + 1 + size).filter(|v| v[0] == kind);
    value.map(|_| at + 1).ok_or_else(missing)
}

/// only the settings change: what unit the numbers are in, and which way is up
fn fbx(bytes: &[u8], scale: f64, turn: Turn) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(b"Kaydara FBX Binary") {
        return Err("only binary FBX can be changed".into());
    }
    let mut out = bytes.to_vec();
    if scale != 1.0 {
        let at = property(bytes, "UnitScaleFactor", b'D', 8)?;
        let mut unit = [0; 8];
        unit.copy_from_slice(&bytes[at..at + 8]);
        out[at..at + 8].copy_from_slice(&(f64::from_le_bytes(unit) * scale).to_le_bytes());
    }
    if turn == Turn::Keep {
        return Ok(out);
    }
    // turning the model is turning the axes it is read by the other way
    let back = match turn {
        Turn::YToZ => Turn::ZToY,
        _ => Turn::YToZ,
    };
    for name in ["UpAxis", "FrontAxis", "CoordAxis"] {
        let axis_at = property(bytes, name, b'I', 4)?;
        let sign_at = property(bytes, &format!("{name}Sign"), b'I', 4)?;
        let number = |at: usize| {
            i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        let mut axis = [0.0; 3];
        *usize::try_from(number(axis_at))
            .ok()
            .and_then(|i| axis.get_mut(i))
            .ok_or(DAMAGED)? = f64::from(number(sign_at));
        let axis = turned(back, axis);
        let i = axis.iter().position(|&v| v != 0.0).ok_or(DAMAGED)?;
        out[axis_at..axis_at + 4].copy_from_slice(&(i as i32).to_le_bytes());
        out[sign_at..sign_at + 4].copy_from_slice(&(axis[i] as i32).to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn file(name: &str, content: &[u8]) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("yoink-test-model-{:x}", super::super::unique()));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    /// the file after a scale of 2 and y turned to z
    fn adjusted(name: &str, content: &[u8]) -> Vec<u8> {
        let path = file(name, content);
        adjust(&path, 2.0, Turn::YToZ).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        bytes
    }

    #[test]
    fn text_models_change_only_their_numbers() {
        let obj = b"# a\r\nv 1 2 3 0.5 0.6 0.7\r\nvt 1 2\r\nvn 0 1 0\r\n  v\t4 5 6\nf 1 2 3";
        assert_eq!(
            String::from_utf8(adjusted("a.obj", obj)).unwrap(),
            "# a\r\nv 2 -6 4 0.5 0.6 0.7\r\nvt 1 2\r\nvn 0 -0 1\r\n  v 8 -12 10\nf 1 2 3"
        );
        let stl = b"solid a\n facet normal 0 1 0\n  outer loop\n   vertex 1 2 3\n  endloop\n";
        assert_eq!(
            String::from_utf8(adjusted("a.stl", stl)).unwrap(),
            "solid a\n facet normal 0 -0 1\n  outer loop\n   vertex 2 -6 4\n  endloop\n"
        );
    }

    #[test]
    fn binary_stl_keeps_its_shape() {
        let floats = |numbers: [f32; 12]| numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
        let build = |numbers| {
            let mut bytes = vec![7; 80];
            bytes.extend(1u32.to_le_bytes());
            let triangle: Vec<u8> = floats(numbers);
            bytes.extend(triangle);
            bytes.extend([9, 9]);
            bytes
        };
        let old = build([0., 1., 0., 1., 2., 3., 0., 0., 0., 1., 0., 0.]);
        let new = build([0., 0., 1., 2., -6., 4., 0., 0., 0., 2., 0., 0.]);
        let got = adjusted("a.stl", &old);
        let read = |b: &[u8]| -> Vec<f32> {
            let fours = b[84..132].as_chunks::<4>().0;
            fours.iter().map(|&four| f32::from_le_bytes(four)).collect()
        };
        assert_eq!(read(&got), read(&new));
        assert_eq!((&got[..84], &got[132..]), (&old[..84], &old[132..]));
    }

    #[test]
    fn gltf_gets_one_node_above_the_roots() {
        let json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0,1]}],
            "nodes":[{"translation":[0.1,0.2,0.3]},{"children":[2]},{}]}"#;
        let check = |bytes: &[u8]| {
            let read = gltf::Gltf::from_slice(bytes).unwrap();
            let roots: Vec<_> = read.scenes().next().unwrap().nodes().collect();
            assert_eq!(roots.len(), 1);
            let (_, rotation, scale) = roots[0].transform().decomposed();
            assert_eq!(scale, [2.0; 3]);
            assert!((rotation[0] - 0.5f32.sqrt()).abs() < 1e-6 && rotation[1] == 0.0);
            let children: Vec<_> = roots[0].children().collect();
            assert_eq!(
                children.iter().map(|n| n.index()).collect::<Vec<_>>(),
                [0, 1]
            );
            assert_eq!(children[0].transform().decomposed().0, [0.1, 0.2, 0.3]);
        };
        check(&adjusted("a.gltf", json.as_bytes()));

        let chunk = |kind: &[u8], data: &[u8]| {
            let length = (data.len() as u32).to_le_bytes();
            [&length[..], kind, data].concat()
        };
        let mut text = json.as_bytes().to_vec();
        text.resize(text.len().next_multiple_of(4), b' ');
        let binary = chunk(b"BIN\0", &[1, 2, 3, 4]);
        let chunks = [chunk(b"JSON", &text), binary.clone()].concat();
        let total = (12 + chunks.len() as u32).to_le_bytes();
        let glb = [&b"glTF\x02\0\0\0"[..], &total, &chunks].concat();
        let new = adjusted("a.glb", &glb);
        check(&new);
        assert_eq!(new.len() % 4, 0);
        assert_eq!(new[8..12], (new.len() as u32).to_le_bytes());
        assert!(new.ends_with(&binary));
    }

    /// a binary fbx with nothing but its settings, y up
    fn small_fbx() -> Vec<u8> {
        fn node(out: &mut Vec<u8>, name: &str, props: &[Vec<u8>], inside: &dyn Fn(&mut Vec<u8>)) {
            let start = out.len();
            out.extend([0; 4]);
            out.extend((props.len() as u32).to_le_bytes());
            out.extend((props.concat().len() as u32).to_le_bytes());
            out.push(name.len() as u8);
            out.extend(name.as_bytes());
            out.extend(props.concat());
            let before = out.len();
            inside(out);
            if out.len() > before {
                out.extend([0; 13]);
            }
            let end = (out.len() as u32).to_le_bytes();
            out[start..start + 4].copy_from_slice(&end);
        }
        let text = |t: &str| {
            let length = (t.len() as u32).to_le_bytes();
            [&b"S"[..], &length, t.as_bytes()].concat()
        };
        let mut out = b"Kaydara FBX Binary  \0\x1a\0".to_vec();
        out.extend(7400u32.to_le_bytes());
        node(&mut out, "GlobalSettings", &[], &|out| {
            node(out, "Properties70", &[], &|out| {
                for (name, value) in [
                    ("UpAxis", 1),
                    ("UpAxisSign", 1),
                    ("FrontAxis", 2),
                    ("FrontAxisSign", 1),
                    ("CoordAxis", 0),
                    ("CoordAxisSign", 1),
                    ("OriginalUpAxis", 1),
                ] {
                    let value = [&b"I"[..], &i32::to_le_bytes(value)].concat();
                    let props = [text(name), text("int"), text("Integer"), text(""), value];
                    node(out, "P", &props, &|_| {});
                }
                for name in ["OriginalUnitScaleFactor", "UnitScaleFactor"] {
                    let value = [&b"D"[..], &1f64.to_le_bytes()].concat();
                    let props = [text(name), text("double"), text("Number"), text(""), value];
                    node(out, "P", &props, &|_| {});
                }
            });
        });
        out.extend([0; 13]);
        out
    }

    #[test]
    fn fbx_changes_its_settings_in_place() {
        use ufbx::CoordinateAxis as Axis;
        let old = small_fbx();
        let new = adjusted("a.fbx", &old);
        assert_eq!(new.len(), old.len());
        let load = |bytes: &[u8]| ufbx::load_memory(bytes, Default::default()).unwrap();
        let (old, new) = (load(&old), load(&new));
        assert_eq!(old.settings.axes.up, Axis::PositiveY);
        // read with y to the back and z down, what was up points to the front
        assert_eq!(new.settings.axes.up, Axis::NegativeZ);
        assert_eq!(new.settings.axes.front, Axis::PositiveY);
        assert_eq!(new.settings.axes.right, Axis::PositiveX);
        assert_eq!(new.settings.unit_meters, old.settings.unit_meters * 2.0);
        assert_eq!(
            new.settings.original_unit_meters,
            old.settings.original_unit_meters
        );
    }

    #[test]
    fn what_cannot_be_changed_is_left_alone() {
        for name in ["a.fbx", "a.blend", "a.glb", "a.gltf", "a.stl"] {
            let path = file(name, b"; FBX 7.4.0 project file\n");
            assert!(adjust(&path, 2.0, Turn::Keep).is_err(), "{name}");
            assert_eq!(fs::read(&path).unwrap(), b"; FBX 7.4.0 project file\n");
            fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    }
}

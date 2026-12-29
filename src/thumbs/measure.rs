//! what a model holds: how many triangles, how many without uvs, and the files it
//! needs. read without decoding textures, for the health check

use std::collections::HashSet;
use std::io::BufReader;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::mesh;
use crate::links;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Measured {
    /// none when the geometry is not read
    pub triangles: Option<u64>,
    /// triangles without uvs
    pub bare: u64,
    /// outside files it needs, as written
    pub files: Vec<String>,
}

pub fn measure(path: &Path) -> Result<Measured, String> {
    let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
    let mut measured = match extension.to_str().unwrap_or_default() {
        // a compiled program file
        "obj" if mesh::starts_binary(path) => counted(0, 0),
        "fbx" | "obj" => ufbx(path)?,
        "gltf" | "glb" => gltf(path)?,
        "stl" | "ply" | "dae" => loaded(path)?,
        "blend" | "blend1" => Measured {
            triangles: None,
            bare: 0,
            files: links::stored(path),
        },
        _ => return Err("not a model format that can be read".into()),
    };
    // udim patterns and folders are not files to look for
    measured.files.retain(|file| {
        !file.contains(['<', '*']) && file.rsplit('\\').next().unwrap_or(file).contains('.')
    });
    Ok(measured)
}

fn counted(triangles: u64, bare: u64) -> Measured {
    Measured {
        triangles: Some(triangles),
        bare,
        files: Vec::new(),
    }
}

/// the last part of a path, as windows compares it
fn name(path: &str) -> String {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.to_lowercase()
}

fn ufbx(path: &Path) -> Result<Measured, String> {
    let scene = mesh::ufbx_scene(path)?;
    let (mut triangles, mut bare) = (0, 0);
    for node in &scene.nodes {
        let Some(source) = &node.mesh else { continue };
        if mesh::is_collision(&node.element.name) || mesh::is_collision(&source.element.name) {
            continue;
        }
        triangles += source.num_triangles as u64;
        if !source.vertex_uv.exists {
            bare += source.num_triangles as u64;
        }
    }
    // textures packed into the file are not needed beside it
    let packed: HashSet<String> = scene
        .texture_files
        .iter()
        .filter(|t| !t.content.is_empty())
        .flat_map(|t| [&t.filename, &t.relative_filename, &t.absolute_filename])
        .map(|n| name(n))
        .collect();
    let mut files = links::stored(path);
    files.retain(|file| !packed.contains(&name(file)));
    Ok(Measured {
        files,
        ..counted(triangles, bare)
    })
}

// the counts are in the json, so no data file is read, not even a missing or packed one
fn gltf(path: &Path) -> Result<Measured, String> {
    use gltf::Semantic;
    use gltf::mesh::Mode;

    let file = std::fs::File::open(path).map_err(|_| "the file could not be read")?;
    let gltf::Gltf { document, .. } =
        gltf::Gltf::from_reader_without_validation(BufReader::new(file))
            .map_err(|_| "not a readable glTF file")?;
    let mut stack: Vec<gltf::Node> = match document
        .default_scene()
        .or_else(|| document.scenes().next())
    {
        Some(scene) => scene.nodes().collect(),
        None => document.nodes().collect(),
    };
    let (mut triangles, mut bare) = (0, 0);
    // a broken file can make its nodes go round in a circle
    let mut visits = 100_000;
    while let Some(node) = stack.pop() {
        visits -= 1;
        if visits == 0 {
            break;
        }
        stack.extend(node.children());
        let Some(source) = node.mesh() else { continue };
        if mesh::is_collision(node.name().unwrap_or_default())
            || mesh::is_collision(source.name().unwrap_or_default())
        {
            continue;
        }
        for primitive in source.primitives() {
            let Some(positions) = primitive.get(&Semantic::Positions) else {
                continue;
            };
            let corners = primitive.indices().unwrap_or(positions).count() as u64;
            let count = match primitive.mode() {
                Mode::Triangles => corners / 3,
                Mode::TriangleStrip | Mode::TriangleFan => corners.saturating_sub(2),
                _ => 0,
            };
            triangles += count;
            if primitive.get(&Semantic::TexCoords(0)).is_none() {
                bare += count;
            }
        }
    }
    Ok(Measured {
        files: links::stored(path),
        ..counted(triangles, bare)
    })
}

fn loaded(path: &Path) -> Result<Measured, String> {
    let mesh = mesh::load(path)?;
    // stl has no place for uvs, so they are not missed
    let stl = path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("stl"));
    let bare = mesh
        .triangles
        .iter()
        .filter(|t| t.uvs.contains(&mesh::NONE));
    let bare = if stl { 0 } else { bare.count() };
    Ok(counted(mesh.triangles.len() as u64, bare as u64))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::{fs, process};

    use super::*;

    fn write(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yoink-measure-{}", process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn read(name: &str, content: &str) -> (Option<u64>, u64, Vec<String>) {
        let m = measure(&write(name, content)).unwrap();
        (m.triangles, m.bare, m.files)
    }

    const CORNERS: &str = "v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\n";

    #[test]
    fn obj_counts_triangles_and_those_without_uvs() {
        let bare = format!("{CORNERS}f 1 2 3 4\n");
        assert_eq!(read("bare.obj", &bare), (Some(2), 2, vec![]));
        let uvs = format!("{CORNERS}vt 0 0\nvt 1 0\nvt 1 1\nf 1/1 2/2 3/3\n");
        assert_eq!(read("uvs.obj", &uvs), (Some(1), 0, vec![]));
        assert_eq!(read("empty.obj", "# nothing\n"), (Some(0), 0, vec![]));
        assert_eq!(read("program.obj", "d\u{86}\0\0"), (Some(0), 0, vec![]));
    }

    #[test]
    fn udim_patterns_and_folders_are_not_needed_files() {
        write(
            "p.mtl",
            "map_Kd a.<UDIM>.png\nmap_Ks textures\nmap_Bump b.png\n",
        );
        let obj = format!("mtllib p.mtl\n{CORNERS}f 1 2 3\n");
        assert_eq!(read("p.obj", &obj).2, ["p.mtl", "b.png"]);
    }

    #[test]
    fn a_texture_packed_into_an_fbx_is_not_needed() {
        let fbx = |content: &str| {
            format!(
                "; FBX 7.4.0 project file\n\
                 FBXHeaderExtension:  {{\n\tFBXVersion: 7400\n}}\n\
                 Objects:  {{\n\
                 \tVideo: 1, \"Video::v\", \"Clip\" {{\n\
                 \t\tFileName: \"C:\\x\\wood.png\"\n\
                 \t\tRelativeFilename: \"wood.png\"\n{content}\t}}\n\
                 \tTexture: 2, \"Texture::t\", \"\" {{\n\
                 \t\tFileName: \"C:\\x\\Wood.png\"\n\
                 \t\tRelativeFilename: \"wood.png\"\n\t}}\n\
                 }}\n\
                 Connections:  {{\n\tC: \"OO\",1,2\n}}\n"
            )
        };
        let packed = fbx("\t\tContent: ,\n\t\t\"aGVsbG8=\"\n");
        assert_eq!(read("packed.fbx", &packed), (Some(0), 0, vec![]));
        let outside = read("outside.fbx", &fbx("")).2;
        assert_eq!(outside, ["C:\\x\\wood.png", "wood.png"]);
    }

    #[test]
    fn gltf_is_counted_without_its_data_file() {
        let json = r#"{"asset":{"version":"2.0"},
            "extensionsRequired":["KHR_draco_mesh_compression"],
            "scene":0,"scenes":[{"nodes":[0,1]}],
            "nodes":[{"mesh":0},{"mesh":0,"name":"UCX_box"}],
            "meshes":[{"primitives":[
                {"attributes":{"POSITION":0},"indices":1},
                {"attributes":{"POSITION":0,"TEXCOORD_0":0},"mode":5}]}],
            "accessors":[
                {"componentType":5126,"count":5,"type":"VEC3"},
                {"componentType":5125,"count":6,"type":"SCALAR"}],
            "images":[{"uri":"skin.png"}],
            "buffers":[{"uri":"gone.bin","byteLength":100}]}"#;
        let files = vec!["skin.png".to_owned(), "gone.bin".to_owned()];
        assert_eq!(read("a.gltf", json), (Some(5), 2, files));
    }

    #[test]
    fn stl_and_ply() {
        let stl = "solid a\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\n\
                   vertex 0 1 0\nendloop\nendfacet\nendsolid a\n";
        assert_eq!(read("a.stl", stl), (Some(1), 0, vec![]));
        let ply = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\n\
                   property float y\nproperty float z\nelement face 1\n\
                   property list uchar int vertex_indices\nend_header\n\
                   0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";
        assert_eq!(read("a.ply", ply), (Some(1), 1, vec![]));
        assert!(measure(&write("empty.stl", "solid a\nendsolid a\n")).is_err());
    }

    #[test]
    fn a_blend_is_only_asked_for_its_files() {
        assert_eq!(read("a.blend", "not a blend"), (None, 0, vec![]));
    }
}

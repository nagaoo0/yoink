//! model files into triangles, y up, front towards +z

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::RgbaImage;

use super::render::{self, View};
use super::surface::Surface;

/// "no normal" or "no uv" in a triangle corner
pub const NONE: u32 = u32::MAX;

const GREY: [f32; 3] = [0.42; 3];
const NO_GEOMETRY: &str = "no geometry in the file";
const CUT_SHORT: &str = "the file is cut short";
// more than this adds nothing to a picture and only costs memory
const MAX_TRIANGLES: usize = 20_000_000;
const TEXTURE_SIDE: u32 = 1024;

pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// v points down, as in the image
    pub uvs: Vec<[f32; 2]>,
    /// srgb, one per position, or empty
    pub colors: Vec<[u8; 3]>,
    pub triangles: Vec<Triangle>,
    pub materials: Vec<Material>,
    /// positions the camera fits to, and the sphere around them
    pub(super) fit: Vec<u32>,
    pub(super) center: [f32; 3],
    pub(super) radius: f32,
}

pub struct Triangle {
    pub positions: [u32; 3],
    pub normals: [u32; 3],
    pub uvs: [u32; 3],
    pub material: u32,
}

pub struct Material {
    /// linear
    pub color: [f32; 3],
    pub texture: Option<Arc<RgbaImage>>,
    /// see-through texels are holes
    pub cutout: bool,
    /// a whole texture set, which takes the place of the colour and texture
    pub surface: Option<Arc<Surface>>,
}

pub fn thumbnail(path: &Path) -> Result<RgbaImage, String> {
    let mesh = load(path)?;
    Ok(render::render(
        &mesh,
        &View::default(),
        super::SIDE,
        super::SIDE,
    ))
}

pub fn load(path: &Path) -> Result<Mesh, String> {
    let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
    let mesh = match extension.to_str().unwrap_or_default() {
        "obj" if starts_binary(path) => Err("a compiled program file, not a model".into()),
        "fbx" | "obj" => load_ufbx(path),
        "gltf" | "glb" => load_gltf(path),
        "stl" => load_stl(&read(path)?),
        "ply" => load_ply(&read(path)?),
        "dae" => super::dae::load(path),
        _ => Err("not a model format that can be read".into()),
    }?;
    mesh.finish()
}

pub(super) fn starts_binary(path: &Path) -> bool {
    let mut start = [0; 512];
    let read = std::fs::File::open(path).and_then(|mut file| file.read(&mut start));
    read.is_ok_and(|n| start[..n].contains(&0))
}

pub(super) fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|_| "the file could not be read".into())
}

impl Mesh {
    pub(super) fn new() -> Mesh {
        Mesh {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            colors: Vec::new(),
            triangles: Vec::new(),
            // material 0 is for faces that have none
            materials: vec![Material {
                color: GREY,
                texture: None,
                cutout: false,
                surface: None,
            }],
            fit: Vec::new(),
            center: [0.0; 3],
            radius: 1.0,
        }
    }

    pub(super) fn add_material(&mut self, material: Material) -> u32 {
        self.materials.push(material);
        self.materials.len() as u32 - 1
    }

    /// false once there is enough, and triangles with indices out of range are dropped
    pub(super) fn push(&mut self, triangle: Triangle) -> bool {
        let fits =
            |list: [u32; 3], len: usize| list.iter().all(|&i| i == NONE || (i as usize) < len);
        if triangle.positions.contains(&NONE)
            || !fits(triangle.positions, self.positions.len())
            || !fits(triangle.normals, self.normals.len())
            || !fits(triangle.uvs, self.uvs.len())
        {
            return true;
        }
        self.triangles.push(triangle);
        self.triangles.len() < MAX_TRIANGLES
    }

    fn finish(mut self) -> Result<Mesh, String> {
        let mut used = vec![false; self.positions.len()];
        for triangle in &self.triangles {
            for &i in &triangle.positions {
                used[i as usize] = true;
            }
        }
        self.fit = (0..self.positions.len() as u32)
            .filter(|&i| {
                used[i as usize] && self.positions[i as usize].iter().all(|v| v.is_finite())
            })
            .collect();
        if self.fit.is_empty() {
            return Err(NO_GEOMETRY.into());
        }
        if !self.colors.is_empty() {
            self.colors.resize(self.positions.len(), [255; 3]);
        }

        // stray points: far outside the box that holds 98 percent of the others
        let step = (self.fit.len() / 50_000).max(1);
        let mut low = [0.0; 3];
        let mut high = [0.0; 3];
        for axis in 0..3 {
            let mut values: Vec<f32> = self
                .fit
                .iter()
                .step_by(step)
                .map(|&i| self.positions[i as usize][axis])
                .collect();
            values.sort_by(f32::total_cmp);
            low[axis] = values[values.len() / 100];
            high[axis] = values[values.len() - 1 - values.len() / 100];
        }
        let reach = (0..3).map(|a| high[a] - low[a]).fold(0.0, f32::max) * 4.0;
        if reach > 0.0 {
            let positions = &self.positions;
            self.fit.retain(|&i| {
                let p = positions[i as usize];
                (0..3).all(|a| p[a] >= low[a] - reach && p[a] <= high[a] + reach)
            });
        }

        let mut low = [f32::MAX; 3];
        let mut high = [f32::MIN; 3];
        for &i in &self.fit {
            for axis in 0..3 {
                low[axis] = low[axis].min(self.positions[i as usize][axis]);
                high[axis] = high[axis].max(self.positions[i as usize][axis]);
            }
        }
        self.center = std::array::from_fn(|a| (low[a] + high[a]) * 0.5);
        let radius = self
            .fit
            .iter()
            .map(|&i| {
                let p = self.positions[i as usize];
                (0..3).map(|a| (p[a] - self.center[a]).powi(2)).sum::<f32>()
            })
            .fold(0.0, f32::max)
            .sqrt();
        if !(radius > 0.0 && radius.is_finite()) {
            return Err(NO_GEOMETRY.into());
        }
        self.radius = radius;
        Ok(self)
    }

    pub(super) fn done(self) -> Result<Mesh, String> {
        self.finish()
    }
}

/// the colour of a material without a texture. black, white and missing are
/// what programs write when nobody chose one
pub(super) fn plain(color: Option<[f32; 3]>) -> [f32; 3] {
    let Some(color) = color else { return GREY };
    let max = color.iter().copied().fold(0.0, f32::max);
    let min = color.iter().copied().fold(1.0, f32::min);
    if max < 0.004 || (min > 0.75 && max - min < 0.02) {
        return GREY;
    }
    color.map(|c| c.clamp(0.0, 0.8))
}

/// names game engines give to collision shapes
pub(super) fn is_collision(name: &str) -> bool {
    ["UCX_", "UBX_", "UCP_", "USP_", "MCDCX_"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// whether windows would go to another computer for this path
pub(super) fn is_network(path: &str) -> bool {
    let path = path.replace('\\', "/");
    path.starts_with("//") || path.starts_with("/??/")
}

/// a name inside a model must not lead to a server, but a model that already
/// sits on a share may still read from that share
fn may_open(path: &str, model: &str) -> bool {
    let share = |path: &str| {
        let path = path.replace('\\', "/").to_lowercase();
        let parts = if path.starts_with("//?/unc/") { 6 } else { 4 };
        path.split('/').take(parts).collect::<Vec<_>>().join("/")
    };
    !is_network(path) || share(path) == share(model)
}

pub(super) struct Textures {
    folder: PathBuf,
    loaded: HashMap<PathBuf, Option<Arc<RgbaImage>>>,
}

impl Textures {
    pub(super) fn beside(model: &Path) -> Textures {
        Textures {
            folder: model.parent().unwrap_or(Path::new("")).to_path_buf(),
            loaded: HashMap::new(),
        }
    }

    /// the first of the names a file gives that leads to a readable image
    pub(super) fn find(&mut self, names: &[&str]) -> Option<Arc<RgbaImage>> {
        let path = names.iter().find_map(|name| self.locate(name))?;
        self.loaded
            .entry(path)
            .or_insert_with_key(|path| {
                let reader = image::ImageReader::open(path).ok()?;
                shrink(reader.with_guessed_format().ok()?.decode().ok()?)
            })
            .clone()
    }

    fn locate(&self, name: &str) -> Option<PathBuf> {
        let name = name.replace('\\', "/");
        // a network path can hang for longer than the whole file may take
        if name.is_empty() || is_network(&name) {
            return None;
        }
        let direct = self.folder.join(&name);
        if direct.is_file() {
            return Some(direct);
        }
        let file = Path::new(&name).file_name()?;
        let up = self.folder.parent();
        [Some(self.folder.as_path()), up]
            .into_iter()
            .flatten()
            .flat_map(|folder| {
                ["", "textures", "texture", "maps", "tex"].map(|sub| folder.join(sub).join(file))
            })
            .find(|path| path.is_file())
    }
}

pub(super) fn decode(bytes: &[u8]) -> Option<Arc<RgbaImage>> {
    shrink(image::load_from_memory(bytes).ok()?)
}

fn shrink(picture: image::DynamicImage) -> Option<Arc<RgbaImage>> {
    let picture = if picture.width().max(picture.height()) > TEXTURE_SIDE {
        picture.thumbnail(TEXTURE_SIDE, TEXTURE_SIDE)
    } else {
        picture
    };
    Some(Arc::new(picture.to_rgba8()))
}

// column major, as gltf has it
pub(super) type Matrix = [[f32; 4]; 4];

pub(super) const IDENTITY: Matrix = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

pub(super) fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|c| std::array::from_fn(|r| (0..4).map(|k| a[k][r] * b[c][k]).sum()))
}

pub(super) fn point(m: &Matrix, p: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r])
}

/// the matrix that carries normals along with `m`
pub(super) fn normal_matrix(m: &Matrix) -> Matrix {
    let axis = |i: usize| [m[i][0], m[i][1], m[i][2]];
    let (x, y, z) = (axis(0), axis(1), axis(2));
    let sign = if dot(x, cross(y, z)) < 0.0 { -1.0 } else { 1.0 };
    let mut out = IDENTITY;
    for (column, v) in [cross(y, z), cross(z, x), cross(x, y)].iter().enumerate() {
        for row in 0..3 {
            out[column][row] = v[row] * sign;
        }
    }
    out
}

pub(super) fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(super) fn normalize(v: [f32; 3]) -> [f32; 3] {
    let length = dot(v, v).sqrt();
    if length > 0.0 {
        v.map(|c| c / length)
    } else {
        [0.0, 0.0, 1.0]
    }
}

// fbx and obj

pub(super) fn ufbx_scene(path: &Path) -> Result<ufbx::SceneRoot, String> {
    let name = path.to_str().ok_or("the file name cannot be opened")?;
    let beside = |file: &str, _: &ufbx::OpenFileInfo| {
        let file = may_open(file, name).then(|| std::fs::File::open(file).ok())?;
        file.map(ufbx::Stream::File)
    };
    let options = ufbx::LoadOpts {
        // the model was chosen by the user, only the files it names are checked
        open_main_file_with_default: true,
        open_file_cb: ufbx::OpenFileCb::Ref(&beside),
        ignore_animation: true,
        // for the .mtl beside an obj
        load_external_files: true,
        ignore_missing_external_files: true,
        obj_search_mtl_by_filename: true,
        skip_skin_vertices: true,
        // big files on a cold disk are slow in small pieces
        read_buffer_size: 1 << 20,
        target_axes: ufbx::CoordinateAxes::right_handed_y_up(),
        ..Default::default()
    };
    ufbx::load_file(name, options).map_err(|error| {
        let description: &str = &error.description;
        format!("could not be read: {}", description.to_lowercase())
    })
}

fn load_ufbx(path: &Path) -> Result<Mesh, String> {
    let scene = ufbx_scene(path)?;
    let mut mesh = Mesh::new();
    let mut textures = Textures::beside(path);
    let mut materials = HashMap::new();
    let vec3 = |v: ufbx::Vec3| [v.x as f32, v.y as f32, v.z as f32];
    let mut corners = Vec::new();

    'nodes: for node in &scene.nodes {
        let Some(source) = &node.mesh else { continue };
        if is_collision(&node.element.name) || is_collision(&source.element.name) {
            continue;
        }
        let used: Vec<u32> = node
            .materials
            .iter()
            .map(|material| {
                *materials
                    .entry(material.element.element_id)
                    .or_insert_with(|| {
                        let material = ufbx_material(material, &mut textures);
                        mesh.add_material(material)
                    })
            })
            .collect();

        let to_world = &node.geometry_to_world;
        let for_normals = ufbx::matrix_for_normals(to_world);
        let first_position = mesh.positions.len() as u32;
        let first_normal = mesh.normals.len() as u32;
        let first_uv = mesh.uvs.len() as u32;
        mesh.positions.extend(
            source
                .vertex_position
                .values
                .iter()
                .map(|&p| vec3(ufbx::transform_position(to_world, p))),
        );
        if source.vertex_normal.exists {
            mesh.normals.extend(
                source
                    .vertex_normal
                    .values
                    .iter()
                    .map(|&n| normalize(vec3(ufbx::transform_direction(&for_normals, n)))),
            );
        }
        if source.vertex_uv.exists {
            let values = source.vertex_uv.values.iter();
            mesh.uvs
                .extend(values.map(|uv| [uv.x as f32, 1.0 - uv.y as f32]));
        }

        corners.resize(source.max_face_triangles * 3, 0);
        for (index, &face) in source.faces.iter().enumerate() {
            if source.face_hole.len() > index && source.face_hole[index] {
                continue;
            }
            let material = match source.face_material.len() > index {
                true => used.get(source.face_material[index] as usize),
                false => used.first(),
            };
            let count = source.triangulate_face(&mut corners, face) as usize;
            for corner in corners[..count * 3].as_chunks::<3>().0 {
                let pick = |exists: bool, indices: &[u32], first: u32| {
                    std::array::from_fn(|k| match exists {
                        true => first.saturating_add(indices[corner[k] as usize]),
                        false => NONE,
                    })
                };
                let triangle = Triangle {
                    positions: pick(true, &source.vertex_position.indices, first_position),
                    normals: pick(
                        source.vertex_normal.exists,
                        &source.vertex_normal.indices,
                        first_normal,
                    ),
                    uvs: pick(source.vertex_uv.exists, &source.vertex_uv.indices, first_uv),
                    material: material.copied().unwrap_or(0),
                };
                if !mesh.push(triangle) {
                    break 'nodes;
                }
            }
        }
    }
    Ok(mesh)
}

fn ufbx_material(material: &ufbx::Material, textures: &mut Textures) -> Material {
    let map = [&material.pbr.base_color, &material.fbx.diffuse_color]
        .into_iter()
        .find(|map| map.texture.is_some())
        .unwrap_or(&material.pbr.base_color);
    let texture = map.texture.as_ref().and_then(|texture| {
        // a layered texture holds its files one level down
        let texture = match texture.file_textures.len() {
            0 => &**texture,
            _ => &texture.file_textures[0],
        };
        if !texture.content.is_empty()
            && let Some(picture) = decode(&texture.content)
        {
            return Some(picture);
        }
        textures.find(&[
            &texture.filename,
            &texture.relative_filename,
            &texture.absolute_filename,
        ])
    });
    let color = map.has_value.then(|| {
        let v = map.value_vec4;
        [v.x as f32, v.y as f32, v.z as f32]
    });
    Material {
        color: match texture {
            Some(_) => [1.0; 3],
            None => plain(color),
        },
        texture,
        cutout: false,
        surface: None,
    }
}

// gltf and glb

fn load_gltf(path: &Path) -> Result<Mesh, String> {
    const BROKEN: &str = "not a readable glTF file";
    let file = std::fs::File::open(path).map_err(|_| "the file could not be read")?;
    let gltf::Gltf { document, mut blob } =
        gltf::Gltf::from_reader_without_validation(std::io::BufReader::new(file))
            .map_err(|_| BROKEN)?;
    let packed = [
        "KHR_draco_mesh_compression",
        "KHR_mesh_quantization",
        "EXT_meshopt_compression",
    ];
    if document
        .extensions_required()
        .any(|name| packed.contains(&name))
    {
        return Err("compressed in an unsupported way".into());
    }

    let folder = path.parent().unwrap_or(Path::new(""));
    let fetch = |uri: &str| -> Option<Vec<u8>> {
        match uri.strip_prefix("data:") {
            Some(data) => base64(data.split_once(";base64,")?.1),
            None => {
                let name = percent_decode(uri);
                if is_network(&name) {
                    return None;
                }
                std::fs::read(folder.join(name)).ok()
            }
        }
    };
    let mut buffers = Vec::new();
    for buffer in document.buffers() {
        buffers.push(match buffer.source() {
            gltf::buffer::Source::Bin => blob.take().ok_or(CUT_SHORT)?,
            gltf::buffer::Source::Uri(uri) => {
                fetch(uri).ok_or("a data file beside it is missing")?
            }
        });
        if buffers.last().is_some_and(|b| b.len() < buffer.length()) {
            return Err(CUT_SHORT.into());
        }
    }

    let mut mesh = Mesh::new();
    let mut textures = Textures::beside(path);
    let materials: Vec<u32> = document
        .materials()
        .map(|material| {
            let pbr = material.pbr_metallic_roughness();
            let factor = pbr.base_color_factor();
            let factor = [factor[0], factor[1], factor[2]];
            let texture =
                pbr.base_color_texture()
                    .and_then(|info| match info.texture().source().source() {
                        gltf::image::Source::View { view, .. } => {
                            let buffer = buffers.get(view.buffer().index())?;
                            decode(buffer.get(view.offset()..view.offset() + view.length())?)
                        }
                        gltf::image::Source::Uri { uri, .. } if uri.starts_with("data:") => {
                            decode(&fetch(uri)?)
                        }
                        gltf::image::Source::Uri { uri, .. } => {
                            textures.find(&[&percent_decode(uri)])
                        }
                    });
            mesh.add_material(Material {
                color: match texture {
                    Some(_) => factor,
                    None => plain(Some(factor)),
                },
                texture,
                cutout: material.alpha_mode() == gltf::material::AlphaMode::Mask,
                surface: None,
            })
        })
        .collect();

    let mut stack: Vec<(gltf::Node, Matrix)> = match document
        .default_scene()
        .or_else(|| document.scenes().next())
    {
        Some(scene) => scene.nodes().map(|node| (node, IDENTITY)).collect(),
        None => document.nodes().map(|node| (node, IDENTITY)).collect(),
    };
    // a broken file can make its nodes go round in a circle
    let mut visits = 100_000;
    while let Some((node, parent)) = stack.pop() {
        visits -= 1;
        if visits == 0 {
            break;
        }
        let world = multiply(&parent, &node.transform().matrix());
        stack.extend(node.children().map(|child| (child, world)));
        let Some(source) = node.mesh() else { continue };
        if is_collision(node.name().unwrap_or_default())
            || is_collision(source.name().unwrap_or_default())
        {
            continue;
        }
        let for_normals = normal_matrix(&world);
        for primitive in source.primitives() {
            use gltf::mesh::Mode;
            let reader = primitive.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
            let Some(positions) = reader.read_positions() else {
                continue;
            };
            let first = mesh.positions.len() as u32;
            mesh.positions.extend(positions.map(|p| point(&world, p)));
            let count = mesh.positions.len() as u32 - first;

            let first_normal = mesh.normals.len() as u32;
            if let Some(normals) = reader.read_normals() {
                mesh.normals
                    .extend(normals.map(|n| normalize(point(&for_normals, n))));
            }
            let has_normals = mesh.normals.len() as u32 - first_normal == count;

            let material = primitive.material();
            let set = material
                .pbr_metallic_roughness()
                .base_color_texture()
                .map_or(0, |info| info.tex_coord());
            let first_uv = mesh.uvs.len() as u32;
            if let Some(uvs) = reader.read_tex_coords(set) {
                mesh.uvs.extend(uvs.into_f32());
            }
            let has_uvs = mesh.uvs.len() as u32 - first_uv == count;

            if let Some(colors) = reader.read_colors(0) {
                mesh.colors.resize(first as usize, [255; 3]);
                mesh.colors.extend(
                    colors
                        .into_rgb_f32()
                        .map(|c| c.map(|v| (render::to_srgb(v) * 255.0) as u8)),
                );
            }

            let indices: Vec<u32> = match reader.read_indices() {
                Some(indices) => indices.into_u32().collect(),
                None => (0..count).collect(),
            };
            let material = material.index().map_or(0, |i| materials[i]);
            let length = indices.len();
            let triangles = match primitive.mode() {
                Mode::Triangles => length / 3,
                Mode::TriangleStrip | Mode::TriangleFan => length.saturating_sub(2),
                _ => 0,
            };
            for t in 0..triangles {
                let corner = match primitive.mode() {
                    Mode::Triangles => [t * 3, t * 3 + 1, t * 3 + 2],
                    Mode::TriangleStrip => [t, t + 1, t + 2],
                    _ => [0, t + 1, t + 2],
                }
                .map(|i| indices[i]);
                if corner.iter().any(|&i| i >= count) {
                    continue;
                }
                let go_on = mesh.push(Triangle {
                    positions: corner.map(|i| first + i),
                    normals: corner.map(|i| if has_normals { first_normal + i } else { NONE }),
                    uvs: corner.map(|i| if has_uvs { first_uv + i } else { NONE }),
                    material,
                });
                if !go_on {
                    return Ok(mesh);
                }
            }
        }
    }
    Ok(mesh)
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            c if c.is_ascii_whitespace() => continue,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

pub(super) fn percent_decode(uri: &str) -> String {
    let mut out = Vec::new();
    let mut rest = uri.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let escaped = tail
            .get(..2)
            .filter(|_| first == b'%')
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        out.push(escaped.unwrap_or(first));
        rest = &tail[if escaped.is_some() { 2 } else { 0 }..];
    }
    String::from_utf8_lossy(&out).into_owned()
}

// stl

// stl and ply are mostly written z up
fn upright(p: [f32; 3]) -> [f32; 3] {
    [p[0], p[2], -p[1]]
}

fn load_stl(data: &[u8]) -> Result<Mesh, String> {
    let count = data
        .get(80..84)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize);
    let size = count.map(|n| 84 + n as u64 as usize * 50);
    let text = data.starts_with(b"solid") && size != Some(data.len());
    let mut mesh = Mesh::new();
    let corner = |mesh: &mut Mesh, p: [f32; 3]| {
        mesh.positions.push(upright(p));
        let n = mesh.positions.len() as u32;
        !n.is_multiple_of(3)
            || mesh.push(Triangle {
                positions: [n - 3, n - 2, n - 1],
                normals: [NONE; 3],
                uvs: [NONE; 3],
                material: 0,
            })
    };
    if text {
        let mut words = std::str::from_utf8(data)
            .map_err(|_| "not a readable STL file")?
            .split_ascii_whitespace();
        while let Some(word) = words.next() {
            if word == "vertex" {
                let mut next = || words.next().and_then(|w| w.parse().ok());
                let (Some(x), Some(y), Some(z)) = (next(), next(), next()) else {
                    return Err("not a readable STL file".into());
                };
                if !corner(&mut mesh, [x, y, z]) {
                    break;
                }
            }
        }
    } else {
        let body = data.get(84..).ok_or("not a readable STL file")?;
        let count = count.unwrap_or(0);
        if body.len() / 50 < count {
            return Err(CUT_SHORT.into());
        }
        'records: for record in body.as_chunks::<50>().0.iter().take(count) {
            // twelve bytes of normal come first
            for vertex in record[12..48].as_chunks::<12>().0 {
                let p = std::array::from_fn(|a| {
                    f32::from_le_bytes(vertex[a * 4..a * 4 + 4].try_into().unwrap())
                });
                if !corner(&mut mesh, p) {
                    break 'records;
                }
            }
        }
    }
    Ok(mesh)
}

// ply

#[derive(Clone, Copy)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn named(name: &str) -> Option<Scalar> {
        Some(match name {
            "char" | "int8" => Scalar::I8,
            "uchar" | "uint8" => Scalar::U8,
            "short" | "int16" => Scalar::I16,
            "ushort" | "uint16" => Scalar::U16,
            "int" | "int32" => Scalar::I32,
            "uint" | "uint32" => Scalar::U32,
            "float" | "float32" => Scalar::F32,
            "double" | "float64" => Scalar::F64,
            _ => return None,
        })
    }

    /// what to multiply a colour of this type by to get 0..255
    fn to_byte(self) -> f64 {
        match self {
            Scalar::F32 | Scalar::F64 => 255.0,
            Scalar::U16 => 1.0 / 257.0,
            _ => 1.0,
        }
    }
}

struct Property {
    name: String,
    /// the type of the length, for a list
    list: Option<Scalar>,
    kind: Scalar,
}

enum Values<'a> {
    Text(std::str::SplitAsciiWhitespace<'a>),
    Binary(&'a [u8], bool),
}

impl Values<'_> {
    fn next(&mut self, kind: Scalar) -> Result<f64, String> {
        match self {
            Values::Text(words) => words
                .next()
                .and_then(|w| w.parse().ok())
                .ok_or_else(|| CUT_SHORT.into()),
            Values::Binary(rest, big) => {
                macro_rules! take {
                    ($t:ty) => {{
                        let (bytes, tail) = rest.split_first_chunk().ok_or(CUT_SHORT)?;
                        *rest = tail;
                        match big {
                            true => <$t>::from_be_bytes(*bytes) as f64,
                            false => <$t>::from_le_bytes(*bytes) as f64,
                        }
                    }};
                }
                Ok(match kind {
                    Scalar::I8 => take!(i8),
                    Scalar::U8 => take!(u8),
                    Scalar::I16 => take!(i16),
                    Scalar::U16 => take!(u16),
                    Scalar::I32 => take!(i32),
                    Scalar::U32 => take!(u32),
                    Scalar::F32 => take!(f32),
                    Scalar::F64 => take!(f64),
                })
            }
        }
    }
}

fn load_ply(data: &[u8]) -> Result<Mesh, String> {
    const BROKEN: &str = "not a readable PLY file";
    let end = data
        .windows(10)
        .position(|w| w == b"end_header")
        .ok_or(BROKEN)?;
    let start = end + data[end..].iter().position(|&b| b == b'\n').ok_or(BROKEN)? + 1;
    let header = String::from_utf8_lossy(&data[..end]);
    if !header.starts_with("ply") {
        return Err(BROKEN.into());
    }

    let mut format = "";
    let mut elements: Vec<(&str, usize, Vec<Property>)> = Vec::new();
    for line in header.lines() {
        let words: Vec<&str> = line.split_ascii_whitespace().collect();
        match words[..] {
            ["format", name, _] => format = name,
            ["element", name, count] => {
                elements.push((name, count.parse().map_err(|_| BROKEN)?, Vec::new()))
            }
            ["property", "list", length, kind, name] => {
                elements.last_mut().ok_or(BROKEN)?.2.push(Property {
                    name: name.into(),
                    list: Some(Scalar::named(length).ok_or(BROKEN)?),
                    kind: Scalar::named(kind).ok_or(BROKEN)?,
                })
            }
            // blender writes vertex group names with spaces in them
            ["property", kind, ref name @ ..] => {
                elements.last_mut().ok_or(BROKEN)?.2.push(Property {
                    name: name.join(" "),
                    list: None,
                    kind: Scalar::named(kind).ok_or(BROKEN)?,
                })
            }
            _ => {}
        }
    }
    let body = &data[start..];
    let mut values = match format {
        "ascii" => Values::Text(
            std::str::from_utf8(body)
                .map_err(|_| BROKEN)?
                .split_ascii_whitespace(),
        ),
        "binary_little_endian" => Values::Binary(body, false),
        "binary_big_endian" => Values::Binary(body, true),
        _ => return Err(BROKEN.into()),
    };

    let mut mesh = Mesh::new();
    let mut list = Vec::new();
    for (element, count, properties) in &elements {
        if *count > body.len() {
            return Err(CUT_SHORT.into());
        }
        if properties.is_empty() {
            continue;
        }
        let has = |name: &str| properties.iter().any(|p| p.name == name);
        let vertex = *element == "vertex";
        let normals = vertex && has("nx") && has("ny") && has("nz");
        let colors = vertex && (has("red") || has("diffuse_red"));
        let uvs = vertex && (has("s") || has("u") || has("texture_u"));
        for _ in 0..*count {
            let (mut p, mut n, mut uv, mut color) = ([0.0; 3], [0.0; 3], [0.0; 2], [255; 3]);
            for property in properties {
                if let Some(length) = property.list {
                    let length = values.next(length)? as usize;
                    if length > body.len() {
                        return Err(CUT_SHORT.into());
                    }
                    list.clear();
                    for _ in 0..length {
                        list.push(values.next(property.kind)?);
                    }
                    if *element == "face" && property.name.starts_with("vertex_ind") {
                        // polygons become fans
                        for k in 2..list.len() {
                            let corner = [list[0], list[k - 1], list[k]].map(|i| i as u32);
                            mesh.push(Triangle {
                                positions: corner,
                                normals: match mesh.normals.is_empty() {
                                    true => [NONE; 3],
                                    false => corner,
                                },
                                uvs: match mesh.uvs.is_empty() {
                                    true => [NONE; 3],
                                    false => corner,
                                },
                                material: 0,
                            });
                        }
                    }
                    continue;
                }
                let value = values.next(property.kind)?;
                let byte = || (value * property.kind.to_byte()) as u8;
                match property.name.as_str() {
                    "x" => p[0] = value as f32,
                    "y" => p[1] = value as f32,
                    "z" => p[2] = value as f32,
                    "nx" => n[0] = value as f32,
                    "ny" => n[1] = value as f32,
                    "nz" => n[2] = value as f32,
                    "s" | "u" | "texture_u" => uv[0] = value as f32,
                    "t" | "v" | "texture_v" => uv[1] = 1.0 - value as f32,
                    "red" | "diffuse_red" => color[0] = byte(),
                    "green" | "diffuse_green" => color[1] = byte(),
                    "blue" | "diffuse_blue" => color[2] = byte(),
                    _ => {}
                }
            }
            if vertex {
                mesh.positions.push(upright(p));
                if normals {
                    mesh.normals.push(normalize(upright(n)));
                }
                if uvs {
                    mesh.uvs.push(uv);
                }
                if colors {
                    mesh.colors.push(color);
                }
            }
        }
    }
    // all white or all black means nobody painted it
    let painted = |c: &[u8; 3]| c.iter().any(|&v| v > 5) && c.iter().any(|&v| v < 250);
    if !mesh.colors.iter().any(painted) {
        mesh.colors.clear();
    }
    // vertex colours are the colour, not a tint on grey
    if !mesh.colors.is_empty() {
        mesh.materials[0].color = [0.8; 3];
    }
    Ok(mesh)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const CORNERS: [[f32; 3]; 8] = [
        [0.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        [0.0, 1.0, 1.0],
    ];
    pub(in super::super) const FACES: [[usize; 4]; 6] = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [1, 2, 6, 5],
        [0, 4, 7, 3],
    ];

    fn triangles() -> impl Iterator<Item = [usize; 3]> {
        FACES
            .iter()
            .flat_map(|f| [[f[0], f[1], f[2]], [f[0], f[2], f[3]]])
    }

    fn words(p: [f32; 3]) -> String {
        format!("{} {} {}", p[0], p[1], p[2])
    }

    /// a file holding the cube loads as 12 triangles and fills the middle of the picture
    pub(in super::super) fn check(name: &str, bytes: &[u8]) -> Mesh {
        let path = std::env::temp_dir().join(format!("yoink-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let mesh = load(&path);
        std::fs::remove_file(&path).unwrap();
        let mesh = mesh.unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(mesh.triangles.len(), 12, "{name}");

        let side = super::super::SIDE;
        let picture = render::render(&mesh, &View::default(), side, side);
        let background = *picture.get_pixel(0, 0);
        let (mut low, mut high) = ([side; 2], [0; 2]);
        for (x, y, _) in picture.enumerate_pixels().filter(|p| *p.2 != background) {
            low = [low[0].min(x), low[1].min(y)];
            high = [high[0].max(x), high[1].max(y)];
        }
        assert!(low[0] < high[0], "{name}: empty picture");
        for axis in 0..2 {
            let margins = i64::from(low[axis]) - i64::from(side - 1 - high[axis]);
            assert!(margins.abs() <= 2, "{name}: off centre");
        }
        let extent = (high[0] - low[0]).max(high[1] - low[1]) as f32 / side as f32;
        assert!((0.86..0.90).contains(&extent), "{name}: fills {extent}");
        mesh
    }

    #[test]
    fn obj() {
        let mut text = String::new();
        for p in CORNERS {
            text += &format!("v {}\n", words(p));
        }
        for f in FACES {
            text += &format!("f {} {} {} {}\n", f[0] + 1, f[1] + 1, f[2] + 1, f[3] + 1);
        }
        check("cube.obj", text.as_bytes());
    }

    #[test]
    fn a_material_file_beside_it_is_read() {
        let mtl = format!("yoink-{}-beside.mtl", std::process::id());
        let path = std::env::temp_dir().join(&mtl);
        std::fs::write(&path, "newmtl red\nKd 0.5 0 0\n").unwrap();
        let mut text = format!("mtllib {mtl}\nusemtl red\n");
        for p in CORNERS {
            text += &format!("v {}\n", words(p));
        }
        for f in FACES {
            text += &format!("f {} {} {} {}\n", f[0] + 1, f[1] + 1, f[2] + 1, f[3] + 1);
        }
        let mesh = check("beside.obj", text.as_bytes());
        std::fs::remove_file(path).unwrap();
        assert!(mesh.materials.iter().any(|m| m.color == [0.5, 0.0, 0.0]));
    }

    #[test]
    fn names_do_not_lead_to_other_computers() {
        for name in [
            "//host/share/a",
            r"\\host\share\a",
            r"/\host\a",
            r"\??\UNC\host\a",
        ] {
            assert!(is_network(name), "{name}");
            assert!(!may_open(name, r"C:\models\a.obj"), "{name}");
            assert!(!may_open(name, r"\\nas\lib\a.obj"), "{name}");
        }
        assert!(may_open(r"C:\models\a.mtl", r"C:\models\a.obj"));
        assert!(may_open(r"\\NAS\lib\tex\a.mtl", r"\\nas\lib\sub\a.obj"));
        assert!(!may_open(r"\\nas\other\a.mtl", r"\\nas\lib\a.obj"));
        assert!(!may_open(r"\\?\UNC\host\x\a", r"\\?\UNC\nas\lib\a.obj"));
    }

    #[test]
    fn stl() {
        let mut text = String::from("solid cube\n");
        let mut binary = vec![0; 80];
        binary.extend(12u32.to_le_bytes());
        for t in triangles() {
            text += "facet normal 0 0 0\nouter loop\n";
            binary.extend([0; 12]);
            for i in t {
                text += &format!("vertex {}\n", words(CORNERS[i]));
                binary.extend(CORNERS[i].iter().flat_map(|v| v.to_le_bytes()));
            }
            text += "endloop\nendfacet\n";
            binary.extend([0; 2]);
        }
        check("ascii.stl", (text + "endsolid cube\n").as_bytes());
        check("binary.stl", &binary);
    }

    #[test]
    fn ply() {
        let header = |format: &str| {
            format!(
                "ply\nformat {format} 1.0\nelement vertex 8\nproperty float x\nproperty float y\n\
                 property float z\nproperty float Eye Sockets\nproperty uchar red\n\
                 property uchar green\nproperty uchar blue\nelement face 6\n\
                 property list uchar int vertex_indices\nend_header\n"
            )
        };
        let mut text = header("ascii");
        for p in CORNERS {
            text += &format!("{} 1 200 40 40\n", words(p));
        }
        for f in FACES {
            text += &format!("4 {} {} {} {}\n", f[0], f[1], f[2], f[3]);
        }
        let mesh = check("ascii.ply", text.as_bytes());
        assert_eq!(mesh.colors[0], [200, 40, 40]);

        for big in [false, true] {
            let float = |v: f32| match big {
                true => v.to_be_bytes(),
                false => v.to_le_bytes(),
            };
            let mut data = header(match big {
                true => "binary_big_endian",
                false => "binary_little_endian",
            })
            .into_bytes();
            for p in CORNERS {
                data.extend([p[0], p[1], p[2], 1.0].into_iter().flat_map(float));
                data.extend([200, 40, 40]);
            }
            for f in FACES {
                data.push(4);
                for i in f {
                    let i = i as i32;
                    data.extend(if big {
                        i.to_be_bytes()
                    } else {
                        i.to_le_bytes()
                    });
                }
            }
            check("binary.ply", &data);
        }
    }

    #[test]
    fn glb() {
        let mut bin: Vec<u8> = CORNERS
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        bin.extend(triangles().flatten().flat_map(|i| (i as u16).to_le_bytes()));
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
            "nodes":[{{"mesh":0,"translation":[5,0,0]}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"indices":1}}]}}],
            "buffers":[{{"byteLength":{}}}],
            "bufferViews":[{{"buffer":0,"byteLength":96}},{{"buffer":0,"byteOffset":96,"byteLength":72}}],
            "accessors":[{{"bufferView":0,"componentType":5126,"count":8,"type":"VEC3","min":[0,0,0],"max":[1,1,1]}},
            {{"bufferView":1,"componentType":5123,"count":36,"type":"SCALAR"}}]}}"#,
            bin.len()
        )
        .into_bytes();
        json.resize(json.len().next_multiple_of(4), b' ');
        let mut data = b"glTF".to_vec();
        data.extend(2u32.to_le_bytes());
        data.extend((12 + 8 + json.len() as u32 + 8 + bin.len() as u32).to_le_bytes());
        for (kind, chunk) in [(b"JSON", &json), (b"BIN\0", &bin)] {
            data.extend((chunk.len() as u32).to_le_bytes());
            data.extend(kind);
            data.extend(chunk);
        }
        check("cube.glb", &data);
    }
}

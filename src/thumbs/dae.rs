//! collada, read from the xml

use std::collections::HashMap;
use std::path::Path;

use roxmltree::{Document, Node, ParsingOptions};

use super::mesh::{
    IDENTITY, Material, Matrix, Mesh, NONE, Textures, Triangle, cross, dot, is_collision, multiply,
    normal_matrix, normalize, percent_decode, plain, point, read,
};

const BROKEN: &str = "not a readable Collada file";

pub(super) fn load(path: &Path) -> Result<Mesh, String> {
    let bytes = read(path)?;
    let text = String::from_utf8_lossy(&bytes);
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let document = Document::parse_with_options(&text, options).map_err(|_| BROKEN)?;
    let root = document.root_element();
    if root.tag_name().name() != "COLLADA" {
        return Err(BROKEN.into());
    }

    let mut scene = Scene {
        ids: root
            .descendants()
            .filter_map(|n| Some((n.attribute("id")?, n)))
            .collect(),
        mesh: Mesh::new(),
        textures: Textures::beside(path),
        materials: HashMap::new(),
        geometries: HashMap::new(),
        up: IDENTITY,
        from_blender: root
            .descendants()
            .find(|n| is(n, "authoring_tool"))
            .and_then(|n| n.text())
            .is_some_and(|tool| tool.contains("Blender")),
        visits: 100_000,
    };

    let asset = child(root, "asset");
    scene.mesh.unit = asset
        .and_then(|a| child(a, "unit")?.attribute("meter")?.parse::<f32>().ok())
        .filter(|meters| *meters > 0.0 && meters.is_finite());
    let up = asset.and_then(|a| child(a, "up_axis"));
    let mut world = IDENTITY;
    match up.and_then(|n| n.text()).map(str::trim) {
        Some("Z_UP") => (world[1], world[2]) = ([0.0, 0.0, -1.0, 0.0], [0.0, 1.0, 0.0, 0.0]),
        Some("X_UP") => (world[0], world[1]) = ([0.0, 1.0, 0.0, 0.0], [-1.0, 0.0, 0.0, 0.0]),
        _ => {}
    }
    scene.up = world;

    let visual = child(root, "scene")
        .and_then(|s| child(s, "instance_visual_scene"))
        .and_then(|i| scene.target(i, "url"))
        .or_else(|| root.descendants().find(|n| is(n, "visual_scene")));
    for node in visual.iter().flat_map(|v| children(*v, "node")) {
        scene.node(node, &world, 0);
    }
    // a file with shapes that no scene places
    if scene.mesh.triangles.is_empty() {
        for geometry in root.descendants().filter(|n| is(n, "geometry")) {
            scene.place(geometry, None, &world);
        }
    }
    Ok(scene.mesh)
}

// the elements carry a namespace, which differs between versions
fn is(node: &Node, name: &str) -> bool {
    node.is_element() && node.tag_name().name() == name
}

fn children<'a, 'i>(node: Node<'a, 'i>, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children().filter(move |n| is(n, name))
}

fn child<'a, 'i>(node: Node<'a, 'i>, name: &'static str) -> Option<Node<'a, 'i>> {
    children(node, name).next()
}

fn numbers<T: std::str::FromStr>(node: Node) -> Vec<T> {
    node.text()
        .unwrap_or_default()
        .split_ascii_whitespace()
        .filter_map(|w| w.parse().ok())
        .collect()
}

/// sixteen numbers, row by row
fn matrix(values: &[f32]) -> Matrix {
    match values.len() {
        16 => std::array::from_fn(|c| std::array::from_fn(|r| values[r * 4 + c])),
        _ => IDENTITY,
    }
}

/// the transforms of a node, applied in the order written
fn local(node: Node) -> Matrix {
    let mut out = IDENTITY;
    for element in node.children().filter(Node::is_element) {
        let name = element.tag_name().name();
        if !matches!(name, "matrix" | "translate" | "rotate" | "scale") {
            continue;
        }
        let v: Vec<f32> = numbers(element);
        let mut m = IDENTITY;
        match (name, v.len()) {
            ("matrix", 16) => m = matrix(&v),
            ("translate", 3) => m[3] = [v[0], v[1], v[2], 1.0],
            ("scale", 3) => (m[0][0], m[1][1], m[2][2]) = (v[0], v[1], v[2]),
            ("rotate", 4) => {
                let [x, y, z] = normalize([v[0], v[1], v[2]]);
                let (s, c) = v[3].to_radians().sin_cos();
                let t = 1.0 - c;
                m[0] = [t * x * x + c, t * x * y + s * z, t * x * z - s * y, 0.0];
                m[1] = [t * x * y - s * z, t * y * y + c, t * y * z + s * x, 0.0];
                m[2] = [t * x * z + s * y, t * y * z - s * x, t * z * z + c, 0.0];
            }
            _ => continue,
        }
        out = multiply(&out, &m);
    }
    out
}

/// position, normal and uv of one corner
type Corner = [u32; 3];

#[derive(Default)]
struct Geometry {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    /// material symbol and its triangles
    parts: Vec<(String, Vec<[Corner; 3]>)>,
}

struct Scene<'a, 'i> {
    ids: HashMap<&'a str, Node<'a, 'i>>,
    mesh: Mesh,
    textures: Textures,
    materials: HashMap<String, u32>,
    geometries: HashMap<usize, std::rc::Rc<Geometry>>,
    /// turns the file's up axis to y
    up: Matrix,
    from_blender: bool,
    /// a broken file can make its nodes go round in a circle
    visits: u32,
}

impl<'a, 'i> Scene<'a, 'i> {
    /// the element an attribute like url="#id" points at
    fn target(&self, node: Node, attribute: &str) -> Option<Node<'a, 'i>> {
        let url = node.attribute(attribute)?;
        self.ids.get(url.strip_prefix('#').unwrap_or(url)).copied()
    }

    fn node(&mut self, node: Node<'a, 'i>, parent: &Matrix, depth: u32) {
        if depth > 64 || self.visits == 0 {
            return;
        }
        self.visits -= 1;
        let world = multiply(parent, &local(node));
        let collision = is_collision(node.attribute("name").unwrap_or_default());
        for element in node.children().filter(Node::is_element) {
            match element.tag_name().name() {
                "node" => self.node(element, &world, depth + 1),
                "instance_node" => {
                    if let Some(other) = self.target(element, "url") {
                        self.node(other, &world, depth + 1);
                    }
                }
                "instance_geometry" if !collision => {
                    if let Some(geometry) = self.target(element, "url") {
                        self.place(geometry, Some(element), &world);
                    }
                }
                "instance_controller" if !collision => self.skinned(element, &world),
                _ => {}
            }
        }
    }

    /// a skin in its bind pose sits where its bind shape matrix puts it, whatever
    /// node it hangs on. blender writes that matrix relative to the armature, so
    /// there the node counts too, or characters end up lying down
    fn skinned(&mut self, instance: Node<'a, 'i>, world: &Matrix) {
        let mut source = self.target(instance, "url");
        let mut bind = None;
        // skin or morph, possibly one on top of the other
        for _ in 0..4 {
            let Some(controller) = source.filter(|n| is(n, "controller")) else {
                break;
            };
            let Some(inner) = controller.children().find(Node::is_element) else {
                return;
            };
            if is(&inner, "skin") {
                let values = child(inner, "bind_shape_matrix").map(numbers);
                bind = Some(matrix(&values.unwrap_or_default()));
            }
            source = self.target(inner, "source");
        }
        let Some(geometry) = source else { return };
        let world = match bind {
            Some(bind) if self.from_blender => multiply(world, &bind),
            // the up axis still applies, the place in the scene does not
            Some(bind) => multiply(&self.up, &bind),
            None => *world,
        };
        self.place(geometry, Some(instance), &world);
    }

    fn place(&mut self, geometry: Node<'a, 'i>, instance: Option<Node<'a, 'i>>, world: &Matrix) {
        if is_collision(geometry.attribute("name").unwrap_or_default()) {
            return;
        }
        let key = geometry.range().start;
        let geometry = match self.geometries.get(&key) {
            Some(parsed) => parsed.clone(),
            None => {
                let parsed = std::rc::Rc::new(self.geometry(geometry));
                self.geometries.insert(key, parsed.clone());
                parsed
            }
        };

        // symbol in the geometry to material id
        let bound: HashMap<&str, &str> = instance
            .into_iter()
            .flat_map(|i| i.descendants())
            .filter(|n| is(n, "instance_material"))
            .filter_map(|n| Some((n.attribute("symbol")?, n.attribute("target")?)))
            .collect();

        let first_position = self.mesh.positions.len() as u32;
        let first_normal = self.mesh.normals.len() as u32;
        let first_uv = self.mesh.uvs.len() as u32;
        let for_normals = normal_matrix(world);
        self.mesh
            .positions
            .extend(geometry.positions.iter().map(|&p| point(world, p)));
        // the normal matrix has no translation, so points come out as directions
        let normals = geometry.normals.iter();
        self.mesh
            .normals
            .extend(normals.map(|&n| normalize(point(&for_normals, n))));
        self.mesh.uvs.extend_from_slice(&geometry.uvs);

        for (symbol, triangles) in &geometry.parts {
            let id = bound
                .get(symbol.as_str())
                .map_or(symbol.as_str(), |target| target.trim_start_matches('#'));
            let material = self.material(id);
            for corners in triangles {
                let shift = |k: usize, first: u32| {
                    corners.map(|c| match c[k] {
                        NONE => NONE,
                        i => first.saturating_add(i),
                    })
                };
                self.mesh.push(Triangle {
                    positions: shift(0, first_position),
                    normals: shift(1, first_normal),
                    uvs: shift(2, first_uv),
                    material,
                });
            }
        }
    }

    /// the rows of a source, `N` numbers from each
    fn source<const N: usize>(&self, source: Node<'a, 'i>) -> Vec<[f32; N]> {
        let values: Vec<f32> = child(source, "float_array")
            .map(numbers)
            .unwrap_or_default();
        let accessor = child(source, "technique_common").and_then(|t| child(t, "accessor"));
        let number = |name| accessor.and_then(|a| a.attribute(name)?.parse::<usize>().ok());
        let stride = number("stride").unwrap_or(N).max(1);
        values
            .get(number("offset").unwrap_or(0)..)
            .unwrap_or_default()
            .chunks(stride)
            .map(|row| std::array::from_fn(|k| row.get(k).copied().unwrap_or(0.0)))
            .collect()
    }

    fn geometry(&self, geometry: Node<'a, 'i>) -> Geometry {
        let mut out = Geometry::default();
        let Some(mesh) = child(geometry, "mesh") else {
            return out;
        };
        // where each source already sits in the output, and its length
        let mut positions = HashMap::new();
        let mut normals = HashMap::new();
        let mut uvs = HashMap::new();

        for element in mesh.children().filter(Node::is_element) {
            let kind = element.tag_name().name();
            if !matches!(kind, "triangles" | "polylist" | "polygons") {
                continue;
            }
            // (offset, first, length) for position, normal and uv
            let mut streams: [Option<(usize, u32, u32)>; 3] = [None; 3];
            let mut stride = 1;
            for input in children(element, "input") {
                let offset: usize = input
                    .attribute("offset")
                    .and_then(|o| o.parse().ok())
                    .unwrap_or(0);
                stride = stride.max(offset.saturating_add(1).min(32));
                // a vertex input stands for several others
                let inner: Vec<Node> = match input.attribute("semantic") {
                    Some("VERTEX") => self
                        .target(input, "source")
                        .map(|v| children(v, "input").collect())
                        .unwrap_or_default(),
                    _ => vec![input],
                };
                for input in inner {
                    let Some(source) = self.target(input, "source") else {
                        continue;
                    };
                    let key = source.range().start;
                    let (slot, span) = match input.attribute("semantic") {
                        Some("POSITION") => (
                            0,
                            *positions.entry(key).or_insert_with(|| {
                                append(&mut out.positions, self.source::<3>(source))
                            }),
                        ),
                        Some("NORMAL") => (
                            1,
                            *normals.entry(key).or_insert_with(|| {
                                append(&mut out.normals, self.source::<3>(source))
                            }),
                        ),
                        Some("TEXCOORD") if streams[2].is_none() => (
                            2,
                            *uvs.entry(key).or_insert_with(|| {
                                let rows = self.source::<2>(source);
                                let down = rows.into_iter().map(|[u, v]| [u, 1.0 - v]);
                                append(&mut out.uvs, down.collect())
                            }),
                        ),
                        _ => continue,
                    };
                    streams[slot] = Some((offset, span.0, span.1));
                }
            }
            if streams[0].is_none() {
                continue;
            }

            let mut triangles = Vec::new();
            let mut polygon = |indices: &[u32]| {
                let corners: Vec<Corner> = indices
                    .chunks_exact(stride)
                    .map(|row| {
                        streams.map(|stream| match stream {
                            Some((offset, first, length)) => row
                                .get(offset)
                                .filter(|&&i| i < length)
                                .map_or(NONE, |&i| first + i),
                            None => NONE,
                        })
                    })
                    .collect();
                if corners.iter().any(|c| c[0] == NONE) {
                    return;
                }
                let shape: Vec<[f32; 3]> = corners
                    .iter()
                    .map(|c| out.positions[c[0] as usize])
                    .collect();
                for ear in triangulate(&shape) {
                    triangles.push(ear.map(|i| corners[i]));
                }
            };
            let indices = children(element, "p").map(numbers::<u32>);
            match kind {
                "triangles" => indices.for_each(|p| {
                    p.chunks_exact(3 * stride).for_each(&mut polygon);
                }),
                "polylist" => {
                    let counts: Vec<usize> =
                        child(element, "vcount").map(numbers).unwrap_or_default();
                    let all: Vec<u32> = indices.flatten().collect();
                    let mut at = 0usize;
                    for count in counts {
                        let end = at.saturating_add(count.saturating_mul(stride));
                        let Some(p) = all.get(at..end) else { break };
                        polygon(p);
                        at = end;
                    }
                }
                _ => {
                    indices.for_each(|p| polygon(&p));
                    // polygons with holes, drawn without them
                    for with_holes in children(element, "ph") {
                        if let Some(p) = child(with_holes, "p") {
                            polygon(&numbers(p));
                        }
                    }
                }
            }
            let symbol = element.attribute("material").unwrap_or_default();
            out.parts.push((symbol.to_string(), triangles));
        }
        out
    }

    fn material(&mut self, id: &str) -> u32 {
        if let Some(&index) = self.materials.get(id) {
            return index;
        }
        let effect = self
            .ids
            .get(id)
            .and_then(|m| child(*m, "instance_effect"))
            .and_then(|i| self.target(i, "url"));
        let index = match effect {
            Some(effect) => {
                let material = self.effect(effect);
                self.mesh.add_material(material)
            }
            None => 0,
        };
        self.materials.insert(id.to_string(), index);
        index
    }

    fn effect(&mut self, effect: Node<'a, 'i>) -> Material {
        let diffuse = effect.descendants().find(|n| is(n, "diffuse"));
        let texture = diffuse
            .and_then(|d| child(d, "texture"))
            .and_then(|t| t.attribute("texture"))
            .and_then(|name| {
                let path = self.image_path(effect, name)?;
                self.textures.find(&[&path])
            });
        let color = diffuse
            .and_then(|d| child(d, "color"))
            .map(numbers::<f32>)
            .and_then(|v| Some([*v.first()?, *v.get(1)?, *v.get(2)?]));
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

    /// from a sampler name through the surface to the file of the image
    fn image_path(&self, effect: Node<'a, 'i>, sampler: &str) -> Option<String> {
        let parameter = |sid: &str| {
            effect
                .descendants()
                .find(|n| is(n, "newparam") && n.attribute("sid") == Some(sid))
        };
        let inner = |node: Node<'a, 'i>, name: &str| node.descendants().find(|n| is(n, name));
        let mut image = sampler.to_string();
        if let Some(found) = parameter(sampler) {
            if let Some(instance) = inner(found, "instance_image") {
                image = instance.attribute("url")?.trim_start_matches('#').into();
            } else {
                let surface = parameter(inner(found, "source")?.text()?.trim())?;
                image = inner(surface, "init_from")?.text()?.trim().into();
            }
        }
        let from = child(*self.ids.get(image.as_str())?, "init_from")?;
        let text = child(from, "ref").unwrap_or(from).text()?.trim();
        let path = percent_decode(text);
        let path = path.strip_prefix("file://").unwrap_or(&path);
        // "/C:/folder" is how a windows path looks in an address
        let drive = path.len() > 2 && path.starts_with('/') && path.as_bytes()[2] == b':';
        Some(path[usize::from(drive)..].to_string())
    }
}

/// adds rows and says where they went
fn append<T>(to: &mut Vec<T>, rows: Vec<T>) -> (u32, u32) {
    let first = to.len() as u32;
    to.extend(rows);
    (first, to.len() as u32 - first)
}

/// cuts ears off a flat polygon, which may be concave
fn triangulate(shape: &[[f32; 3]]) -> Vec<[usize; 3]> {
    let count = shape.len();
    if !(4..=512).contains(&count) {
        return (2..count).map(|k| [0, k - 1, k]).collect();
    }
    let edge = |a: usize, b: usize| std::array::from_fn(|k| shape[b][k] - shape[a][k]);
    let mut normal = [0.0; 3];
    for k in 1..count - 1 {
        let n = cross(edge(0, k), edge(0, k + 1));
        normal = std::array::from_fn(|i| normal[i] + n[i]);
    }
    // whether the turn at b, going from a to c, has the same sense as the whole
    let turns = |a: usize, b: usize, c: usize| dot(cross(edge(a, b), edge(b, c)), normal) > 0.0;
    let mut left: Vec<usize> = (0..count).collect();
    let mut out = Vec::new();
    while left.len() > 3 {
        let size = left.len();
        let ear = (0..size).find(|&i| {
            let [a, b, c] = [left[(i + size - 1) % size], left[i], left[(i + 1) % size]];
            turns(a, b, c)
                && !left.iter().any(|&p| {
                    ![a, b, c].contains(&p) && turns(a, b, p) && turns(b, c, p) && turns(c, a, p)
                })
        });
        let Some(i) = ear else { break };
        out.push([left[(i + size - 1) % size], left[i], left[(i + 1) % size]]);
        left.remove(i);
    }
    out.extend((2..left.len()).map(|k| [left[0], left[k - 1], left[k]]));
    out
}

#[cfg(test)]
mod tests {
    use super::super::mesh::tests::{FACES, check};

    #[test]
    fn cube() {
        let corners = "0 0 0 1 0 0 1 1 0 0 1 0 0 0 1 1 0 1 1 1 1 0 1 1";
        let indices: Vec<String> = FACES.iter().flatten().map(|i| i.to_string()).collect();
        let text = format!(
            r##"<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema" version="1.4.1">
            <asset><up_axis>Z_UP</up_axis></asset>
            <library_geometries><geometry id="g"><mesh>
              <source id="p"><float_array count="24">{corners}</float_array>
                <technique_common><accessor stride="3"/></technique_common></source>
              <vertices id="v"><input semantic="POSITION" source="#p"/></vertices>
              <polylist count="6"><input semantic="VERTEX" source="#v" offset="0"/>
                <vcount>4 4 4 4 4 4</vcount><p>{}</p></polylist>
            </mesh></geometry></library_geometries>
            <library_visual_scenes><visual_scene id="s"><node>
              <translate>3 0 0</translate><rotate>0 0 1 90</rotate>
              <instance_geometry url="#g"/>
            </node></visual_scene></library_visual_scenes>
            <scene><instance_visual_scene url="#s"/></scene>
            </COLLADA>"##,
            indices.join(" ")
        );
        check("cube.dae", text.as_bytes());
    }

    #[test]
    fn odd_texture_names_and_offsets_do_not_panic() {
        // "/aé" has no character boundary at 3, and the uv offset is past any stride
        let row = |i| format!("{i}{} ", " 0".repeat(31));
        let text = format!(
            r##"<COLLADA>
            <library_images><image id="i"><init_from>/a&#233;.png</init_from></image></library_images>
            <library_effects><effect id="e"><diffuse><texture texture="i"/></diffuse></effect></library_effects>
            <library_materials><material id="m"><instance_effect url="#e"/></material></library_materials>
            <library_geometries><geometry id="g"><mesh>
              <source id="p"><float_array>0 0 0 1 0 0 0 1 0</float_array></source>
              <triangles material="m"><input semantic="POSITION" source="#p" offset="0"/>
                <input semantic="TEXCOORD" source="#p" offset="99"/>
                <p>{}</p>
              </triangles>
            </mesh></geometry></library_geometries>
        </COLLADA>"##,
            [0, 1, 2].map(row).concat()
        );
        let path = std::env::temp_dir().join(format!("yoink-{}-odd.dae", std::process::id()));
        std::fs::write(&path, text).unwrap();
        let mesh = super::load(&path);
        std::fs::remove_file(path).unwrap();
        assert_eq!(mesh.unwrap().triangles.len(), 1);
    }
}

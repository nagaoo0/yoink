//! the animations of a model file

use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::mesh::{
    IDENTITY, Matrix, Mesh, cross, fbx_normals, fbx_positions, multiply, normal_matrix, normalize,
    point,
};

/// how many moments of a clip the camera's frame is made from
const SAMPLES: usize = 8;

pub struct Clip {
    pub name: String,
    pub seconds: f32,
}

/// what it takes to pose a mesh again
pub struct Motion {
    pub clips: Vec<Clip>,
    rig: Rig,
    /// what the loader made, as the file has it
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    /// the clip the frame holds, and the frame from before it
    framed: Option<(usize, [f32; 3], f32)>,
}

enum Rig {
    Fbx {
        scene: ufbx::SceneRoot,
        parts: Vec<FbxPart>,
        /// the animation stack of each clip
        stacks: Vec<usize>,
    },
    Gltf(Gltf),
}

impl Mesh {
    pub fn clips(&self) -> &[Clip] {
        self.motion.as_ref().map_or(&[], |motion| &motion.clips)
    }

    /// moves the mesh to a time of a clip, or back to how the file has it.
    /// the camera's frame then holds the whole clip
    pub fn pose(&mut self, at: Option<(usize, f32)>) {
        let Some(motion) = &mut self.motion else {
            return;
        };
        let Some((clip, time)) = at else {
            self.positions[..motion.positions.len()].copy_from_slice(&motion.positions);
            self.normals[..motion.normals.len()].copy_from_slice(&motion.normals);
            if let Some((_, center, radius)) = motion.framed.take() {
                (self.center, self.radius) = (center, radius);
            }
            return;
        };
        let Some(seconds) = motion.clips.get(clip).map(|c| c.seconds) else {
            return;
        };
        if motion.framed.is_none_or(|framed| framed.0 != clip) {
            let (center, radius) = motion
                .framed
                .map_or((self.center, self.radius), |f| (f.1, f.2));
            motion.framed = Some((clip, center, radius));
            let step = (self.fit.len() / 50_000).max(1);
            let mut points = Vec::new();
            for sample in 0..SAMPLES {
                let time = seconds * sample as f32 / (SAMPLES - 1) as f32;
                motion
                    .rig
                    .apply(clip, time, &mut self.positions, &mut self.normals);
                let fit = self.fit.iter().step_by(step);
                points.extend(
                    fit.map(|&i| self.positions[i as usize])
                        .filter(|p| p.iter().all(|v| v.is_finite())),
                );
            }
            let mut low = [f32::MAX; 3];
            let mut high = [f32::MIN; 3];
            for p in &points {
                for a in 0..3 {
                    (low[a], high[a]) = (low[a].min(p[a]), high[a].max(p[a]));
                }
            }
            let middle: [f32; 3] = std::array::from_fn(|a| (low[a] + high[a]) * 0.5);
            let far = points
                .iter()
                .map(|p| (0..3).map(|a| (p[a] - middle[a]).powi(2)).sum::<f32>())
                .fold(0.0, f32::max)
                .sqrt();
            (self.center, self.radius) = match far > 0.0 && far.is_finite() {
                true => (middle, far),
                false => (center, radius),
            };
        }
        let time = time.max(0.0).min(seconds);
        motion
            .rig
            .apply(clip, time, &mut self.positions, &mut self.normals);
    }
}

impl Rig {
    /// writes the positions and normals of a moment over what the loader made
    fn apply(&self, clip: usize, time: f32, positions: &mut [[f32; 3]], normals: &mut [[f32; 3]]) {
        match self {
            Rig::Fbx {
                scene,
                parts,
                stacks,
            } => {
                let Some(stack) = scene.anim_stacks.get(stacks[clip]) else {
                    return;
                };
                let at = stack.time_begin + f64::from(time);
                let Ok(moved) = ufbx::evaluate_scene(scene, &stack.anim, at, Default::default())
                else {
                    return;
                };
                for part in parts {
                    let Some(node) = moved.nodes.get(part.node) else {
                        continue;
                    };
                    let Some(source) = &node.mesh else { continue };
                    let positions = &mut positions[part.positions.clone()];
                    let normals = &mut normals[part.normals.clone()];
                    if source.skin_deformers.is_empty() && source.blend_deformers.is_empty() {
                        if source.skinned_position.values.len() == positions.len() {
                            fill(positions, fbx_positions(node, source));
                        }
                        if fbx_normals(node, source).count() == normals.len() {
                            fill(normals, fbx_normals(node, source));
                        }
                    } else {
                        deform(node, source, positions, normals);
                    }
                }
            }
            Rig::Gltf(rig) => rig.apply(Some((clip, time)), positions, normals),
        }
    }
}

fn fill(out: &mut [[f32; 3]], from: impl Iterator<Item = [f32; 3]>) {
    for (out, value) in out.iter_mut().zip(from) {
        *out = value;
    }
}

/// morph targets and skin, then normals as smooth as the ones from loading.
/// ufbx can do all of it but works out the whole topology again every time,
/// which is far too slow to play
fn deform(
    node: &ufbx::Node,
    source: &ufbx::Mesh,
    positions: &mut [[f32; 3]],
    normals: &mut [[f32; 3]],
) {
    let mut moved: Vec<ufbx::Vec3> = source.vertex_position.values.to_vec();
    if moved.len() != positions.len() {
        return;
    }
    for blend in &source.blend_deformers {
        ufbx::add_blend_vertex_offsets(blend, &mut moved, 1.0);
    }
    let skin = source.skin_deformers.iter().next();
    for (vertex, (out, &p)) in positions.iter_mut().zip(&moved).enumerate() {
        let matrix = match skin {
            Some(skin) => ufbx::get_skin_vertex_matrix(skin, vertex, &node.geometry_to_world),
            None => node.geometry_to_world,
        };
        let p = ufbx::transform_position(&matrix, p);
        *out = [p.x as f32, p.y as f32, p.z as f32];
    }

    // the corners that shared a normal when loading
    let slots = &source.skinned_normal.indices;
    let corners = &source.vertex_position.indices;
    normals.fill([0.0; 3]);
    for face in &source.faces {
        let ring = face.index_begin as usize..(face.index_begin + face.num_indices) as usize;
        let at = |i: usize| corners.get(i).and_then(|&v| positions.get(v as usize));
        let mut sum = [0.0; 3];
        let mut before = ring.end.wrapping_sub(1);
        for i in ring.clone() {
            if let (Some(a), Some(b)) = (at(before), at(i)) {
                let area = cross(*a, *b);
                sum = std::array::from_fn(|k| sum[k] + area[k]);
            }
            before = i;
        }
        for i in ring {
            if let Some(normal) = slots.get(i).and_then(|&n| normals.get_mut(n as usize)) {
                *normal = std::array::from_fn(|k| normal[k] + sum[k]);
            }
        }
    }
    // loading turns the normals of a mirrored node the right way, unless a skin placed it
    let mirrored = skin.is_none() && ufbx::matrix_determinant(&node.geometry_to_world) < 0.0;
    let side = if mirrored { -1.0 } else { 1.0 };
    for normal in normals {
        *normal = normalize(normal.map(|v| v * side));
    }
}

impl Motion {
    fn new(clips: Vec<Clip>, rig: Rig, mesh: &Mesh) -> Option<Motion> {
        (!clips.is_empty()).then(|| Motion {
            clips,
            rig,
            positions: mesh.positions.clone(),
            normals: mesh.normals.clone(),
            framed: None,
        })
    }

    pub(super) fn fbx(scene: ufbx::SceneRoot, parts: Vec<FbxPart>, mesh: &Mesh) -> Option<Motion> {
        let mut clips = Vec::new();
        let mut stacks = Vec::new();
        for (index, stack) in scene.anim_stacks.iter().enumerate() {
            let seconds = (stack.time_end - stack.time_begin) as f32;
            if seconds > 0.0 && seconds.is_finite() {
                clips.push(Clip {
                    name: clip_name(&stack.element.name, clips.len()),
                    seconds,
                });
                stacks.push(index);
            }
        }
        Motion::new(
            clips,
            Rig::Fbx {
                scene,
                parts,
                stacks,
            },
            mesh,
        )
    }

    /// puts skins and morph targets where the file has them, and keeps what moves
    pub(super) fn gltf(
        document: &gltf::Document,
        buffers: &[Vec<u8>],
        placed: Vec<(usize, Option<usize>)>,
        drawn: Vec<GltfPart>,
        mesh: &mut Mesh,
    ) {
        // the reader panics on accessors that point nowhere
        let read = catch_unwind(AssertUnwindSafe(|| {
            Gltf::read(document, buffers, placed, drawn)
        }));
        let Ok((clips, rig)) = read else { return };
        let bends = rig
            .parts
            .iter()
            .any(|p| p.skin.is_some() || !p.targets.is_empty());
        if bends {
            rig.apply(None, &mut mesh.positions, &mut mesh.normals);
        }
        mesh.motion = Motion::new(clips, Rig::Gltf(rig), mesh);
    }
}

fn clip_name(name: &str, index: usize) -> String {
    match name.is_empty() {
        true => format!("Clip {}", index + 1),
        false => name.to_string(),
    }
}

/// a node of an fbx file and what the loader made of its mesh
pub(super) struct FbxPart {
    pub node: usize,
    pub positions: Range<usize>,
    pub normals: Range<usize>,
}

/// a primitive as the loader drew it
pub(super) struct GltfPart {
    /// which of the placed nodes
    pub placed: usize,
    pub primitive: usize,
    pub positions: Range<usize>,
    /// where its normals start, when it has them
    pub normals: Option<usize>,
}

struct Gltf {
    /// node and the place of its parent, parents first
    placed: Vec<(usize, Option<usize>)>,
    nodes: Vec<Node>,
    skins: Vec<Skin>,
    parts: Vec<Part>,
    clips: Vec<Vec<Channel>>,
}

#[derive(Clone)]
struct Node {
    matrix: Matrix,
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
    weights: Vec<f32>,
}

struct Skin {
    /// for each joint, where its node is placed and its inverse bind matrix
    joints: Vec<(Option<usize>, Matrix)>,
}

/// positions and normals as the file has them, before the node or any joint
struct Part {
    drawn: GltfPart,
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    skin: Option<usize>,
    joints: Vec<[u16; 4]>,
    weights: Vec<[f32; 4]>,
    /// what each morph target adds to positions and normals
    targets: Vec<[Vec<[f32; 3]>; 2]>,
}

struct Channel {
    node: usize,
    path: gltf::animation::Property,
    step: bool,
    cubic: bool,
    times: Vec<f32>,
    /// `width` numbers for each time, three times that when cubic
    values: Vec<f32>,
    width: usize,
}

impl Gltf {
    fn read(
        document: &gltf::Document,
        buffers: &[Vec<u8>],
        placed: Vec<(usize, Option<usize>)>,
        drawn: Vec<GltfPart>,
    ) -> (Vec<Clip>, Gltf) {
        let data = |b: gltf::Buffer| buffers.get(b.index()).map(Vec::as_slice);
        let nodes: Vec<Node> = document
            .nodes()
            .map(|node| {
                let (translation, rotation, scale) = node.transform().decomposed();
                let targets = node
                    .mesh()
                    .and_then(|m| m.primitives().map(|p| p.morph_targets().count()).max());
                let mut weights = node
                    .weights()
                    .or_else(|| node.mesh()?.weights())
                    .unwrap_or_default()
                    .to_vec();
                weights.resize(targets.unwrap_or(0), 0.0);
                Node {
                    matrix: node.transform().matrix(),
                    translation,
                    rotation,
                    scale,
                    weights,
                }
            })
            .collect();

        // a node placed under a parent wins over the same one listed on its own
        let mut place = vec![None; nodes.len()];
        for (at, &(node, above)) in placed.iter().enumerate() {
            if place[node].is_none() || above.is_some() {
                place[node] = Some(at);
            }
        }
        let skins: Vec<Skin> = document
            .skins()
            .map(|skin| {
                let mut inverse = skin.reader(data).read_inverse_bind_matrices();
                let joints = skin.joints().map(|joint| {
                    let matrix = inverse.as_mut().and_then(Iterator::next);
                    (place[joint.index()], matrix.unwrap_or(IDENTITY))
                });
                Skin {
                    joints: joints.collect(),
                }
            })
            .collect();

        let parts = drawn
            .into_iter()
            .filter_map(|drawn| {
                let node = document.nodes().nth(placed[drawn.placed].0)?;
                let primitive = node.mesh()?.primitives().nth(drawn.primitive)?;
                let reader = primitive.reader(data);
                let count = drawn.positions.len();
                let positions: Vec<_> = reader.read_positions()?.collect();
                let normals: Vec<_> = match drawn.normals {
                    Some(_) => reader.read_normals()?.collect(),
                    None => Vec::new(),
                };
                let joints: Vec<_> = reader
                    .read_joints(0)
                    .map_or_else(Vec::new, |j| j.into_u16().collect());
                let weights: Vec<_> = reader
                    .read_weights(0)
                    .map_or_else(Vec::new, |w| w.into_f32().collect());
                let skin = node
                    .skin()
                    .map(|s| s.index())
                    .filter(|_| joints.len() == count && weights.len() == count);
                let targets = reader
                    .read_morph_targets()
                    .map(|(positions, normals, _)| {
                        [
                            positions.map_or_else(Vec::new, Iterator::collect),
                            normals.map_or_else(Vec::new, Iterator::collect),
                        ]
                    })
                    .collect();
                (positions.len() == count).then_some(Part {
                    drawn,
                    positions,
                    normals,
                    skin,
                    joints,
                    weights,
                    targets,
                })
            })
            .collect();

        let mut clips = Vec::new();
        let mut channels = Vec::new();
        for animation in document.animations() {
            let read: Vec<Channel> = animation
                .channels()
                .filter_map(|channel| Channel::read(&channel, &nodes, buffers))
                .collect();
            let ends = read.iter().flat_map(|c| c.times.iter().copied());
            let seconds = ends.filter(|t| t.is_finite()).fold(0.0, f32::max);
            if seconds > 0.0 {
                clips.push(Clip {
                    name: clip_name(animation.name().unwrap_or_default(), clips.len()),
                    seconds,
                });
                channels.push(read);
            }
        }
        let rig = Gltf {
            placed,
            nodes,
            skins,
            parts,
            clips: channels,
        };
        (clips, rig)
    }

    fn apply(
        &self,
        at: Option<(usize, f32)>,
        positions: &mut [[f32; 3]],
        normals: &mut [[f32; 3]],
    ) {
        let mut nodes = self.nodes.clone();
        if let Some((clip, time)) = at {
            let mut moved = vec![false; nodes.len()];
            for channel in &self.clips[clip] {
                use gltf::animation::Property;
                let value = channel.at(time);
                let node = &mut nodes[channel.node];
                match channel.path {
                    Property::Translation => node.translation.copy_from_slice(&value),
                    Property::Rotation => node.rotation.copy_from_slice(&value),
                    Property::Scale => node.scale.copy_from_slice(&value),
                    Property::MorphTargetWeights => node.weights = value,
                }
                moved[channel.node] |= channel.path != Property::MorphTargetWeights;
            }
            for (node, _) in nodes.iter_mut().zip(moved).filter(|n| n.1) {
                node.matrix = compose(node.translation, node.rotation, node.scale);
            }
        }

        let mut worlds: Vec<Matrix> = Vec::with_capacity(self.placed.len());
        for &(node, above) in &self.placed {
            let local = &nodes[node].matrix;
            worlds.push(above.map_or(*local, |above| multiply(&worlds[above], local)));
        }

        for part in &self.parts {
            let node = self.placed[part.drawn.placed].0;
            let world = worlds[part.drawn.placed];
            let joints: Vec<Matrix> = part.skin.map_or_else(Vec::new, |skin| {
                let joint = |(at, inverse): &(Option<usize>, Matrix)| {
                    multiply(&at.map_or(IDENTITY, |at| worlds[at]), inverse)
                };
                self.skins[skin].joints.iter().map(joint).collect()
            });
            let weights = &nodes[node].weights;
            let for_normals = normal_matrix(&world);
            let morphed = |mut v: [f32; 3], vertex: usize, stream: usize| {
                for (target, &weight) in part.targets.iter().zip(weights) {
                    if let Some(add) = target[stream].get(vertex).filter(|_| weight != 0.0) {
                        v = std::array::from_fn(|a| v[a] + add[a] * weight);
                    }
                }
                v
            };
            // none for a vertex no joint has a hold on, which stays with its node
            let blend = |vertex: usize| -> Option<Matrix> {
                let (j, w) = (part.joints.get(vertex)?, part.weights.get(vertex)?);
                let mut sum = [[0.0; 4]; 4];
                let mut total = 0.0;
                for k in 0..4 {
                    let Some(joint) = joints.get(usize::from(j[k])).filter(|_| w[k] > 0.0) else {
                        continue;
                    };
                    total += w[k];
                    for c in 0..4 {
                        for r in 0..3 {
                            sum[c][r] += joint[c][r] * w[k];
                        }
                    }
                }
                (total > 0.0 && part.skin.is_some())
                    .then(|| sum.map(|column| column.map(|v| v / total)))
            };

            let out = &mut positions[part.drawn.positions.clone()];
            let mut out_normals = match part.drawn.normals {
                Some(first) => &mut normals[first..first + part.normals.len()],
                None => &mut [],
            };
            for (i, out) in out.iter_mut().enumerate() {
                let skinned = blend(i);
                *out = point(
                    skinned.as_ref().unwrap_or(&world),
                    morphed(part.positions[i], i, 0),
                );
                if let Some((out, rest)) =
                    out_normals.split_off_first_mut().zip(part.normals.get(i))
                {
                    let matrix = skinned.map_or(for_normals, |m| normal_matrix(&m));
                    let [x, y, z] = morphed(*rest, i, 1);
                    // a direction, so the translation stays out
                    *out = normalize(std::array::from_fn(|r| {
                        matrix[0][r] * x + matrix[1][r] * y + matrix[2][r] * z
                    }));
                }
            }
        }
    }
}

impl Channel {
    fn read(
        channel: &gltf::animation::Channel,
        nodes: &[Node],
        buffers: &[Vec<u8>],
    ) -> Option<Channel> {
        use gltf::animation::Interpolation;
        use gltf::animation::util::ReadOutputs;
        let reader = channel.reader(|b| buffers.get(b.index()).map(Vec::as_slice));
        let node = channel.target().node().index();
        let path = channel.target().property();
        // the reader cannot take an empty one
        if channel.sampler().input().count() == 0 {
            return None;
        }
        let mut times: Vec<f32> = reader.read_inputs()?.collect();
        let (values, width): (Vec<f32>, usize) = match reader.read_outputs()? {
            ReadOutputs::Translations(v) => (v.flatten().collect(), 3),
            ReadOutputs::Scales(v) => (v.flatten().collect(), 3),
            ReadOutputs::Rotations(v) => (v.into_f32().flatten().collect(), 4),
            ReadOutputs::MorphTargetWeights(v) => {
                (v.into_f32().collect(), nodes.get(node)?.weights.len())
            }
        };
        let interpolation = channel.sampler().interpolation();
        let cubic = interpolation == Interpolation::CubicSpline;
        let each = width * if cubic { 3 } else { 1 };
        times.truncate(values.len().checked_div(each)?);
        (node < nodes.len() && !times.is_empty()).then_some(Channel {
            node,
            path,
            step: interpolation == Interpolation::Step,
            cubic,
            times,
            values,
            width,
        })
    }

    fn at(&self, time: f32) -> Vec<f32> {
        let turns = self.path == gltf::animation::Property::Rotation;
        // the value of a key, or with `part` 0 and 2 its tangents
        let key = |key: usize, part: usize| {
            let from = match self.cubic {
                true => (key * 3 + part) * self.width,
                false => key * self.width,
            };
            &self.values[from..from + self.width]
        };
        let next = self.times.partition_point(|&t| t <= time);
        let last = next.saturating_sub(1);
        let mut out = key(last, 1).to_vec();
        if next > 0 && next < self.times.len() && !self.step {
            let span = self.times[next] - self.times[last];
            let t = match span > 0.0 {
                true => ((time - self.times[last]) / span).clamp(0.0, 1.0),
                false => 0.0,
            };
            let (from, to) = (key(last, 1), key(next, 1));
            if self.cubic {
                let (t2, t3) = (t * t, t * t * t);
                let (leave, arrive) = (key(last, 2), key(next, 0));
                for (i, out) in out.iter_mut().enumerate() {
                    *out = (2.0 * t3 - 3.0 * t2 + 1.0) * from[i]
                        + (t3 - 2.0 * t2 + t) * span * leave[i]
                        + (3.0 * t2 - 2.0 * t3) * to[i]
                        + (t3 - t2) * span * arrive[i];
                }
            } else {
                let mut shares = [1.0 - t, t];
                if turns {
                    let cos: f32 = from.iter().zip(to).map(|(a, b)| a * b).sum();
                    // the short way round
                    let sign = if cos < 0.0 { -1.0 } else { 1.0 };
                    let angle = cos.abs().min(1.0).acos();
                    if angle > 0.01 {
                        shares = shares.map(|s| (s * angle).sin() / angle.sin());
                    }
                    shares[1] *= sign;
                }
                for (i, out) in out.iter_mut().enumerate() {
                    *out = from[i] * shares[0] + to[i] * shares[1];
                }
            }
        }
        if turns {
            let length = out.iter().map(|v| v * v).sum::<f32>().sqrt();
            match length > 0.0 {
                true => out.iter_mut().for_each(|v| *v /= length),
                false => out.copy_from_slice(&[0.0, 0.0, 0.0, 1.0]),
            }
        }
        out
    }
}

/// scale, then turn, then move
fn compose(t: [f32; 3], r: [f32; 4], s: [f32; 3]) -> Matrix {
    let [x, y, z, w] = r;
    let turn = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y + z * w),
            2.0 * (x * z - y * w),
        ],
        [
            2.0 * (x * y - z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z + x * w),
        ],
        [
            2.0 * (x * z + y * w),
            2.0 * (y * z - x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    let mut out = IDENTITY;
    for column in 0..3 {
        for row in 0..3 {
            out[column][row] = turn[column][row] * s[column];
        }
    }
    out[3] = [t[0], t[1], t[2], 1.0];
    out
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use serde_json::{Value, json};

    use super::super::mesh::{Mesh, load_whole};

    /// numbers for a glTF file, each list an accessor of its own
    #[derive(Default)]
    struct Data {
        bytes: Vec<u8>,
        views: Vec<Value>,
        accessors: Vec<Value>,
    }

    impl Data {
        fn floats(&mut self, kind: &str, values: &[f32]) -> usize {
            let width = match kind {
                "SCALAR" => 1,
                "VEC3" => 3,
                "VEC4" => 4,
                _ => 16,
            };
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            self.add(&bytes, 5126, kind, values.len() / width)
        }

        fn shorts(&mut self, kind: &str, values: &[u16]) -> usize {
            let width = if kind == "VEC4" { 4 } else { 1 };
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            self.add(&bytes, 5123, kind, values.len() / width)
        }

        fn add(&mut self, bytes: &[u8], component: u32, kind: &str, count: usize) -> usize {
            self.views.push(
                json!({"buffer": 0, "byteOffset": self.bytes.len(), "byteLength": bytes.len()}),
            );
            self.bytes.extend_from_slice(bytes);
            self.bytes.resize(self.bytes.len().next_multiple_of(4), 0);
            self.accessors
                .push(json!({"bufferView": self.views.len() - 1,
                "componentType": component, "type": kind, "count": count}));
            self.accessors.len() - 1
        }

        fn load(self, name: &str, mut file: Value) -> Mesh {
            let data = base64::engine::general_purpose::STANDARD.encode(&self.bytes);
            file["asset"] = json!({"version": "2.0"});
            file["buffers"] = json!([{"byteLength": self.bytes.len(),
                "uri": format!("data:application/octet-stream;base64,{data}")}]);
            file["bufferViews"] = self.views.into();
            file["accessors"] = self.accessors.into();
            load(name, file.to_string().as_bytes())
        }
    }

    fn load(name: &str, bytes: &[u8]) -> Mesh {
        let path = std::env::temp_dir().join(format!("yoink-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let mesh = load_whole(&path, false);
        std::fs::remove_file(path).unwrap();
        mesh.unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn near(a: [f32; 3], b: [f32; 3]) {
        assert!((0..3).all(|k| (a[k] - b[k]).abs() < 1e-4), "{a:?} {b:?}");
    }

    fn triangle(data: &mut Data) -> usize {
        data.floats("VEC3", &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0])
    }

    #[test]
    fn a_clip_moves_a_node_and_the_frame_holds_all_of_it() {
        let mut data = Data::default();
        let positions = triangle(&mut data);
        let times = data.floats("SCALAR", &[0.0, 2.0]);
        let moves = data.floats("VEC3", &[0.0, 0.0, 0.0, 100.0, 0.0, 0.0]);
        let mut mesh = data.load(
            "move.gltf",
            json!({
                "scenes": [{"nodes": [0]}],
                "nodes": [{"mesh": 0}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": positions}}]}],
                "animations": [{
                    "samplers": [{"input": times, "output": moves}],
                    "channels": [{"sampler": 0, "target": {"node": 0, "path": "translation"}}],
                }],
            }),
        );
        assert_eq!(mesh.clips()[0].name, "Clip 1");
        assert_eq!(mesh.clips()[0].seconds, 2.0);
        assert_eq!(mesh.unit, Some(1.0));
        let (rest, center, radius) = (mesh.positions.clone(), mesh.center, mesh.radius);

        mesh.pose(Some((0, 1.0)));
        near(mesh.positions[0], [50.0, 0.0, 0.0]);
        let framed = (mesh.center, mesh.radius);
        assert!(framed.1 > 50.0 && framed.1 < 52.0, "{}", framed.1);
        near(framed.0, [50.5, 0.5, 0.0]);
        // past the end is the end, and the frame stays put
        mesh.pose(Some((0, 9.0)));
        near(mesh.positions[0], [100.0, 0.0, 0.0]);
        assert_eq!((mesh.center, mesh.radius), framed);

        mesh.pose(None);
        assert_eq!(mesh.positions, rest);
        assert_eq!((mesh.center, mesh.radius), (center, radius));
    }

    #[test]
    fn a_skinned_strip_bends_at_its_second_joint() {
        let mut data = Data::default();
        let corners: Vec<f32> = (0..6)
            .flat_map(|i| [(i % 2) as f32, (i / 2) as f32, 0.0])
            .collect();
        let positions = data.floats("VEC3", &corners);
        let normals = data.floats("VEC3", &[1.0, 0.0, 0.0].repeat(6));
        let joints = data.shorts("VEC4", &[0, 1, 0, 0].repeat(6));
        let weights: Vec<f32> = [1.0, 0.5, 0.0]
            .iter()
            .flat_map(|&w| [w, 1.0 - w, 0.0, 0.0].repeat(2))
            .collect();
        let weights = data.floats("VEC4", &weights);
        let indices = data.shorts("SCALAR", &[0, 1, 3, 0, 3, 2, 2, 3, 5, 2, 5, 4]);
        #[rustfmt::skip]
        let inverse = data.floats("MAT4", &[
            1.0, 0.0, 0.0, 0.0,  0.0, 1.0, 0.0, 0.0,  0.0, 0.0, 1.0, 0.0,  0.0, 0.0, 0.0, 1.0,
            1.0, 0.0, 0.0, 0.0,  0.0, 1.0, 0.0, 0.0,  0.0, 0.0, 1.0, 0.0,  0.0, -1.0, 0.0, 1.0,
        ]);
        let times = data.floats("SCALAR", &[0.0, 1.0]);
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let turns = data.floats("VEC4", &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, half, half]);
        let mut mesh = data.load(
            "strip.gltf",
            json!({
                "scenes": [{"nodes": [0, 1]}],
                // the node of a skinned mesh does not move it
                "nodes": [{"mesh": 0, "skin": 0, "translation": [5, 0, 0]},
                    {"children": [2]}, {"translation": [0, 1, 0]}],
                "meshes": [{"primitives": [{"indices": indices, "attributes": {
                    "POSITION": positions, "NORMAL": normals,
                    "JOINTS_0": joints, "WEIGHTS_0": weights}}]}],
                "skins": [{"joints": [1, 2], "inverseBindMatrices": inverse}],
                "animations": [{"name": "bend",
                    "samplers": [{"input": times, "output": turns}],
                    "channels": [{"sampler": 0, "target": {"node": 2, "path": "rotation"}}],
                }],
            }),
        );
        near(mesh.positions[5], [1.0, 2.0, 0.0]);
        mesh.pose(Some((0, 1.0)));
        near(mesh.positions[1], [1.0, 0.0, 0.0]);
        near(mesh.positions[5], [-1.0, 2.0, 0.0]);
        near(mesh.normals[5], [0.0, 1.0, 0.0]);
        // half way round the joint turns 45 degrees
        mesh.pose(Some((0, 0.5)));
        near(mesh.positions[5], [0.0, 1.0 + 2.0 * half, 0.0]);
        assert_eq!(mesh.clips()[0].name, "bend");
    }

    #[test]
    fn a_morph_target_starts_at_its_weight_and_follows_its_clip() {
        let mut data = Data::default();
        let positions = triangle(&mut data);
        let up = data.floats("VEC3", &[0.0, 0.0, 4.0].repeat(3));
        // cubic, flat at both ends
        let times = data.floats("SCALAR", &[0.0, 1.0]);
        let weights = data.floats("SCALAR", &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let mut mesh = data.load(
            "morph.gltf",
            json!({
                "scenes": [{"nodes": [0]}],
                "nodes": [{"mesh": 0}],
                "meshes": [{"weights": [0.5], "primitives": [{
                    "attributes": {"POSITION": positions}, "targets": [{"POSITION": up}]}]}],
                "animations": [{
                    "samplers": [{"input": times, "output": weights,
                        "interpolation": "CUBICSPLINE"}],
                    "channels": [{"sampler": 0, "target": {"node": 0, "path": "weights"}}],
                }],
            }),
        );
        near(mesh.positions[0], [0.0, 0.0, 2.0]);
        mesh.pose(Some((0, 0.25)));
        near(mesh.positions[0], [0.0, 0.0, 4.0 * 0.15625]);
        mesh.pose(None);
        near(mesh.positions[0], [0.0, 0.0, 2.0]);
    }

    #[test]
    fn broken_animations_are_dropped_or_played_without_panic() {
        let mut data = Data::default();
        let positions = triangle(&mut data);
        let joints = data.shorts("VEC4", &[7, 9, 0, 0].repeat(3));
        let weights = data.floats("VEC4", &[0.0; 12]);
        let times = data.floats("SCALAR", &[3.0, 1.0, f32::NAN, 2.0]);
        let moves = data.floats("VEC3", &[1.0; 12]);
        let none = data.floats("SCALAR", &[]);
        let file = json!({
            "scenes": [{"nodes": [0]}],
            // the second node is its own child
            "nodes": [{"mesh": 0, "skin": 0}, {"children": [1]}],
            "meshes": [{"primitives": [{"attributes": {"POSITION": positions,
                "JOINTS_0": joints, "WEIGHTS_0": weights}}]}],
            "skins": [{"joints": [1]}],
            "animations": [{
                "samplers": [{"input": times, "output": moves},
                    {"input": none, "output": moves}],
                "channels": [{"sampler": 0, "target": {"node": 1, "path": "translation"}},
                    {"sampler": 1, "target": {"node": 1, "path": "scale"}}],
            }],
        });
        let mut mesh = data.load("broken.gltf", file);
        assert_eq!(mesh.clips().len(), 1);
        for step in 0..8 {
            mesh.pose(Some((0, step as f32 * 0.5)));
        }
        mesh.pose(Some((7, f32::NAN)));
        near(mesh.positions[1], [1.0, 0.0, 0.0]);
    }

    #[test]
    fn an_fbx_clip_moves_its_model() {
        fbx_quad("walk.fbx", "", "C: \"OP\",500,200, \"Lcl Translation\"");
    }

    #[test]
    fn a_skinned_fbx_follows_its_bone() {
        let cluster = r#"
    Model: 210, "Model::bone", "LimbNode" { }
    Deformer: 700, "Deformer::", "Skin" { }
    Deformer: 710, "SubDeformer::", "Cluster" {
        Indexes: *2 { a: 2,3 }
        Weights: *2 { a: 1,1 }
        Transform: *16 { a: 1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1 }
        TransformLink: *16 { a: 1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1 }
    }"#;
        let links = "C: \"OO\",210,0\n    C: \"OO\",700,100\n    C: \"OO\",710,700\n    \
            C: \"OO\",210,710\n    C: \"OP\",500,210, \"Lcl Translation\"";
        fbx_quad("skin.fbx", cluster, links);
    }

    /// a quad with one clip along x, on the model or on a bone that holds its top
    fn fbx_quad(name: &str, more: &str, moved: &str) {
        const SECOND: i64 = 46_186_158_000;
        let text = format!(
            r#"; FBX 7.4.0 project file
FBXHeaderExtension:  {{
    FBXVersion: 7400
}}
GlobalSettings:  {{
    Properties70:  {{
        P: "UnitScaleFactor", "double", "Number", "",1
    }}
}}
Objects:  {{
    Geometry: 100, "Geometry::", "Mesh" {{
        Vertices: *12 {{
            a: 0,0,0,1,0,0,1,1,0,0,1,0
        }}
        PolygonVertexIndex: *4 {{
            a: 0,1,2,-4
        }}
    }}
    Model: 200, "Model::quad", "Mesh" {{
    }}{more}
    AnimationStack: 300, "AnimStack::walk", "" {{
        Properties70:  {{
            P: "LocalStart", "KTime", "Time", "",0
            P: "LocalStop", "KTime", "Time", "",{end}
        }}
    }}
    AnimationLayer: 400, "AnimLayer::base", "" {{
    }}
    AnimationCurveNode: 500, "AnimCurveNode::T", "" {{
        Properties70:  {{
            P: "d|X", "Number", "", "A",0
        }}
    }}
    AnimationCurve: 600, "AnimCurve::", "" {{
        KeyTime: *2 {{
            a: 0,{end}
        }}
        KeyValueFloat: *2 {{
            a: 0,10
        }}
        KeyAttrFlags: *1 {{
            a: 4
        }}
        KeyAttrDataFloat: *4 {{
            a: 0,0,0,0
        }}
        KeyAttrRefCount: *1 {{
            a: 2
        }}
    }}
}}
Connections:  {{
    C: "OO",200,0
    C: "OO",100,200
    C: "OO",400,300
    C: "OO",500,400
    {moved}
    C: "OP",600,500, "d|X"
}}
"#,
            end = 2 * SECOND
        );
        let mut mesh = load(name, text.as_bytes());
        let clip = &mesh.clips()[0];
        assert_eq!((clip.name.as_str(), clip.seconds), ("walk", 2.0));
        assert_eq!(mesh.unit, Some(0.01));
        assert_eq!(mesh.cuts, [4, 4]);
        let rest = mesh.positions.clone();
        let normals = mesh.normals.clone();
        mesh.pose(Some((0, 0.0)));
        assert_eq!(mesh.positions, rest);
        for (&a, &b) in mesh.normals.iter().zip(&normals) {
            near(a, b);
        }
        mesh.pose(Some((0, 1.0)));
        // the whole model, or only the corners the bone holds
        let still = if more.is_empty() { 5.0 } else { 0.0 };
        near(mesh.positions[0], [still, 0.0, 0.0]);
        near(mesh.positions[3], [5.0, 1.0, 0.0]);
        mesh.pose(None);
        assert_eq!(mesh.positions, rest);
    }

    #[test]
    fn polygons_keep_which_edges_cut_them() {
        let quad = load(
            "quad.obj",
            b"v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n",
        );
        assert_eq!(quad.cuts.len(), 2);
        for (triangle, cuts) in quad.triangles.iter().zip(&quad.cuts) {
            assert_eq!(cuts.count_ones(), 1);
            // the cut is the diagonal, from the first corner of the quad to the third
            let k = cuts.trailing_zeros() as usize;
            let mut edge = [triangle.positions[k], triangle.positions[(k + 1) % 3]];
            edge.sort_unstable();
            assert!(edge == [0, 2] || edge == [1, 3], "{edge:?}");
        }
        assert_eq!(quad.unit, None);
        let one = load("one.obj", b"v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 3\n");
        assert_eq!(one.cuts, [0]);
    }
}

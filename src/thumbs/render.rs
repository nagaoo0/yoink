//! a small software rasteriser

use std::sync::{Mutex, OnceLock};
use std::thread;

use image::RgbaImage;
use serde::{Deserialize, Serialize};

use super::mesh::{Material, Mesh, NONE, cross, dot, normalize};
use super::sky::{Around, Sky, Spot};
use super::surface;

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct View {
    /// degrees round the model, 0 is the front, positive moves towards its +x side
    pub yaw: f32,
    /// degrees above the model
    pub pitch: f32,
    /// 1 fits the picture
    pub zoom: f32,
    /// fraction of the picture, right and down
    pub pan: [f32; 2],
    /// per pixel along each axis
    pub samples: u32,
    /// size by the sphere around the model, so it does not change while orbiting
    pub steady: bool,
    /// 0 textured, 1 clay, 2 uv checker, 3 the bare texture without light
    pub mode: u32,
    /// the edges of the polygons on top
    pub wire: bool,
    /// a floor grid under the model, its x and z axes coloured
    pub grid: bool,
    /// degrees the sky is turned round the model
    pub spin: f32,
    /// the sky behind the model too, not only its light
    pub backdrop: bool,
}

impl Default for View {
    fn default() -> View {
        View {
            yaw: 35.0,
            pitch: 24.0,
            zoom: 1.0,
            pan: [0.0; 2],
            samples: 2,
            steady: false,
            mode: 0,
            wire: false,
            grid: false,
            spin: 0.0,
            backdrop: false,
        }
    }
}

// the well the picture sits in, #242424
const BACKGROUND: u8 = 0x24;
const FILL: f32 = 0.88;
// camera distance in radii
const DISTANCE: f32 = 4.0;

pub(super) fn to_srgb(linear: f32) -> f32 {
    let v = linear.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

pub(super) fn to_linear(srgb: u8) -> f32 {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let v = i as f32 / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        })
    })[srgb as usize]
}

struct Camera {
    center: [f32; 3],
    distance: f32,
    right: [f32; 3],
    up: [f32; 3],
    back: [f32; 3],
}

impl Camera {
    fn turn(&self, v: [f32; 3]) -> [f32; 3] {
        [dot(self.right, v), dot(self.up, v), dot(self.back, v)]
    }

    /// view space, the camera at (0, 0, distance)
    fn place(&self, p: [f32; 3]) -> [f32; 3] {
        self.turn(std::array::from_fn(|a| p[a] - self.center[a]))
    }

    /// position on the image plane and 1 / depth, which is negative behind the near plane
    fn project(&self, p: [f32; 3]) -> [f32; 3] {
        let [x, y, z] = self.place(p);
        let depth = self.distance - z;
        if depth > self.distance * 0.05 {
            [x / depth, y / depth, 1.0 / depth]
        } else {
            [0.0, 0.0, -1.0]
        }
    }
}

pub fn render(mesh: &Mesh, view: &View, width: u32, height: u32) -> RgbaImage {
    render_on(mesh, view, None, width, height, 1)
}

/// the same picture, lit by `sky` if there is one, in horizontal bands by up to `threads` threads
pub fn render_on(
    mesh: &Mesh,
    view: &View,
    sky: Option<&Sky>,
    width: u32,
    height: u32,
    threads: usize,
) -> RgbaImage {
    if width == 0 || height == 0 {
        return RgbaImage::new(width, height);
    }
    let samples = view.samples.clamp(1, 4) as usize;
    let (wide, high) = (width as usize * samples, height as usize * samples);
    let threads = threads.max(1);

    let (sy, cy) = view.yaw.to_radians().sin_cos();
    let (sp, cp) = view.pitch.to_radians().sin_cos();
    let camera = Camera {
        center: mesh.center,
        distance: mesh.radius * DISTANCE,
        right: [cy, 0.0, -sy],
        up: [-sy * sp, cp, -cy * sp],
        back: [sy * cp, sp, cy * cp],
    };

    let mut points = vec![[0.0f32; 3]; mesh.positions.len()];
    let share = points.len().div_ceil(threads).max(1);
    thread::scope(|scope| {
        for (out, from) in points.chunks_mut(share).zip(mesh.positions.chunks(share)) {
            let camera = &camera;
            scope.spawn(move || {
                for (p, &position) in out.iter_mut().zip(from) {
                    *p = camera.project(position);
                }
            });
        }
    });

    // the part of the image plane the model takes up
    let (mut low, mut top) = ([f32::MAX; 2], [f32::MIN; 2]);
    if view.steady {
        let half = 1.0 / (DISTANCE * DISTANCE - 1.0).sqrt();
        (low, top) = ([-half; 2], [half; 2]);
    } else {
        for &i in &mesh.fit {
            let p = points[i as usize];
            if p[2] > 0.0 {
                for a in 0..2 {
                    low[a] = low[a].min(p[a]);
                    top[a] = top[a].max(p[a]);
                }
            }
        }
    }
    let scale = (FILL * wide as f32 / (top[0] - low[0]))
        .min(FILL * high as f32 / (top[1] - low[1]))
        * view.zoom;
    let middle = [(low[0] + top[0]) * 0.5, (low[1] + top[1]) * 0.5];
    let origin = [
        wide as f32 * (0.5 + view.pan[0]),
        high as f32 * (0.5 + view.pan[1]),
    ];
    thread::scope(|scope| {
        for out in points.chunks_mut(share) {
            scope.spawn(move || {
                for p in out {
                    p[0] = origin[0] + (p[0] - middle[0]) * scale;
                    p[1] = origin[1] - (p[1] - middle[1]) * scale;
                }
            });
        }
    });

    // more bands than threads, as the model is rarely spread evenly
    let bands = if threads == 1 { 1 } else { threads * 4 };
    let rows = (height as usize).div_ceil(bands);
    let bands = (height as usize).div_ceil(rows);

    // which triangles reach into which band, in their order
    let share = mesh.triangles.len().div_ceil(threads).max(1);
    let lists: Vec<Vec<Vec<u32>>> = thread::scope(|scope| {
        let parts: Vec<_> = mesh
            .triangles
            .chunks(share)
            .enumerate()
            .map(|(part, triangles)| {
                let points = &points;
                scope.spawn(move || {
                    let mut lists = vec![Vec::new(); bands];
                    for (i, triangle) in triangles.iter().enumerate() {
                        let corners = triangle.positions.map(|i| points[i as usize]);
                        if let Some([_, _, first, last]) = covered(corners, wide, 0, high) {
                            for list in &mut lists[first / samples / rows..=last / samples / rows] {
                                list.push((part * share + i) as u32);
                            }
                        }
                    }
                    lists
                })
            })
            .collect();
        parts.into_iter().map(|part| part.join().unwrap()).collect()
    });

    let table: Vec<u8> = (0..4096)
        .map(|i| (to_srgb(i as f32 / 4095.0) * 255.0).round() as u8)
        .collect();
    let background = [to_linear(BACKGROUND); 3];
    let around = sky.map(|sky| sky.around([camera.right, camera.up, camera.back], view.spin));
    let pale: Vec<bool> = match view.wire {
        true => mesh.materials.iter().map(|m| pale(m, view.mode)).collect(),
        false => Vec::new(),
    };
    let frame = Frame {
        mesh,
        camera: &camera,
        points: &points,
        mode: view.mode,
        wire: view.wire.then_some((samples as f32, pale.as_slice())),
        around: around.as_ref(),
    };
    // a plain picture does not pay for the rest
    let plain = frame.wire.is_none() && frame.around.is_none() && view.mode != 3;
    // from a sample to the image plane and back again
    let plane = Plane {
        middle,
        origin,
        scale,
    };
    let behind = around.as_ref().filter(|_| view.backdrop && view.mode != 3);
    let floor = (view.grid && view.mode != 3).then(|| Floor::under(mesh));
    let mut pixels = vec![255u8; width as usize * height as usize * 4];
    let queue = Mutex::new(pixels.chunks_mut(rows * width as usize * 4).enumerate());
    let work = || {
        let mut target = Target {
            wide,
            top: 0,
            bottom: 0,
            depth: Vec::new(),
            color: Vec::new(),
        };
        loop {
            let next = queue.lock().unwrap().next();
            let Some((band, out)) = next else { break };
            target.top = band * rows * samples;
            target.bottom = target.top + out.len() / (width as usize * 4) * samples;
            let size = (target.bottom - target.top) * wide;
            target.depth.clear();
            target.depth.resize(size, 0.0);
            target.color.clear();
            target.color.resize(size, background);
            for list in &lists {
                for &i in &list[band] {
                    if plain {
                        draw::<false>(&frame, i as usize, &mut target);
                    } else {
                        draw::<true>(&frame, i as usize, &mut target);
                    }
                }
            }
            if let Some(around) = behind {
                backdrop(around, &plane, samples, &mut target);
            }
            if let Some(floor) = &floor {
                floor.draw(&camera, &plane, samples as f32, &mut target);
            }
            resolve(&target, samples, &table, out);
        }
    };
    thread::scope(|scope| {
        for _ in 1..threads.min(bands) {
            scope.spawn(work);
        }
        work();
    });
    RgbaImage::from_raw(width, height, pixels).unwrap()
}

/// where a sample sits on the image plane at depth 1
struct Plane {
    middle: [f32; 2],
    origin: [f32; 2],
    scale: f32,
}

impl Plane {
    fn at(&self, x: usize, y: usize) -> [f32; 2] {
        [
            self.middle[0] + (x as f32 + 0.5 - self.origin[0]) / self.scale,
            self.middle[1] - (y as f32 + 0.5 - self.origin[1]) / self.scale,
        ]
    }
}

/// the sky where nothing was drawn, looked up once for all samples of a pixel
fn backdrop(around: &Around, plane: &Plane, samples: usize, target: &mut Target) {
    let wide = target.wide;
    for row in (0..target.bottom - target.top).step_by(samples) {
        for column in (0..wide).step_by(samples) {
            let mut sky = None;
            for i in 0..samples * samples {
                let at = (row + i / samples) * wide + column + i % samples;
                if target.depth[at] == 0.0 {
                    target.color[at] = *sky.get_or_insert_with(|| {
                        let [x, y] = plane.at(column, target.top + row);
                        around.behind([x, y, -1.0])
                    });
                }
            }
        }
    }
}

/// the grid under the model
struct Floor {
    height: f32,
    /// x and z of the middle of the model, where the two axes cross
    middle: [f32; 2],
    /// between two lines
    step: f32,
    /// how far from the middle it is gone
    reach: f32,
}

impl Floor {
    fn under(mesh: &Mesh) -> Floor {
        let lowest = mesh
            .fit
            .iter()
            .map(|&i| mesh.positions[i as usize][1])
            .fold(f32::MAX, f32::min);
        // a metre when the file says how long that is, else a unit
        let metre = mesh
            .unit
            .filter(|unit| unit.is_finite() && *unit > 0.0)
            .map_or(1.0, |unit| 1.0 / unit);
        // ten to the power that puts 4 to 40 lines across the model
        let across = 2.0 * mesh.radius;
        let step = metre * 10f32.powf((across / metre / 4.0).log10().floor());
        Floor {
            height: lowest,
            middle: [mesh.center[0], mesh.center[2]],
            step,
            reach: 3.0 * mesh.radius,
        }
    }

    fn draw(&self, camera: &Camera, plane: &Plane, samples: f32, target: &mut Target) {
        let from: [f32; 3] =
            std::array::from_fn(|a| camera.center[a] + camera.back[a] * camera.distance);
        let drop = self.height - from[1];
        // from below the floor is mostly seen through
        let faint = if drop > 0.0 { 0.45 } else { 1.0 };
        let wide = target.wide;
        for row in target.top..target.bottom {
            // the camera never rolls, so a row of samples meets the floor at one depth
            let y = plane.at(0, row)[1];
            let fall = camera.up[1] * y - camera.back[1];
            let t = drop / fall;
            if !(t > camera.distance * 0.05 && t.is_finite()) {
                continue;
            }
            let near = 1.0 / t;
            // right is level, so along a row the floor point is `base + x * t * right`
            let base = [0, 2]
                .map(|a| from[a] + t * (camera.up[a] * y - camera.back[a]) - self.middle[a / 2]);
            let along = base[0] * camera.right[0] + base[1] * camera.right[2];
            let room =
                (self.reach * self.reach - base[0] * base[0] - base[1] * base[1]) + along * along;
            if room <= 0.0 {
                continue;
            }
            // only the columns within reach
            let column_at = |out: f32| {
                let x = (out - along) / t;
                (plane.origin[0] + (x - plane.middle[0]) * plane.scale).clamp(0.0, wide as f32)
            };
            let columns = column_at(-room.sqrt()) as usize..column_at(room.sqrt()).ceil() as usize;
            let start = (row - target.top) * wide;
            // samples from the middle of a line to where it stops showing
            let limit = (0.5 * samples + 0.5) * t / plane.scale;
            for column in columns {
                // what lies flat on the floor stays in front of it
                if near <= target.depth[start + column] * 1.0001 {
                    continue;
                }
                let x = plane.at(column, row)[0];
                let out = [0, 2].map(|a| base[a / 2] + x * t * camera.right[a]);
                let line = [0, 1].map(|k| (out[k] / self.step).round_ties_even());
                let off = [0, 1].map(|k| (out[k] - line[k] * self.step).abs());
                let ray: [f32; 3] = std::array::from_fn(|a| {
                    camera.right[a] * x + camera.up[a] * y - camera.back[a]
                });
                // how far the floor moves from one sample to the next, in x and z
                let moved = [0, 2].map(|a| {
                    let across = camera.right[a];
                    let down = camera.up[a] - ray[a] * camera.up[1] / fall;
                    across * across + down * down
                });
                if off[0] * off[0] >= limit * limit * moved[0]
                    && off[1] * off[1] >= limit * limit * moved[1]
                {
                    continue;
                }
                // for x and z: how much of a line covers the sample, and whether it is an axis
                let lines = [0, 1].map(|k| {
                    let moved = t * moved[k].sqrt() / plane.scale;
                    let covers = (0.5 * samples + 0.5 - off[k] / moved).clamp(0.0, 1.0);
                    // lines closer than a few pixels would only be a grey sheet
                    let apart = self.step / moved / samples;
                    let axis = line[k] == 0.0;
                    let room = if axis {
                        1.0
                    } else {
                        ((apart - 3.0) / 9.0).clamp(0.0, 1.0)
                    };
                    (covers * room, axis)
                });
                // full near the model, gone at the reach, and gone when seen edge on
                let far = (out[0] * out[0] + out[1] * out[1]).sqrt();
                let steep = fall.abs() / dot(ray, ray).sqrt();
                let fade =
                    faint * (2.0 - 2.0 * far / self.reach).clamp(0.0, 1.0) * (steep * 8.0).min(1.0);
                let color = &mut target.color[start + column];
                let mut blend = |line: [f32; 3], a: f32| {
                    for c in 0..3 {
                        color[c] += (line[c] - color[c]) * a;
                    }
                };
                // lines along z show x, the one through the middle is the z axis
                let [(along_z, z_axis), (along_x, x_axis)] = lines;
                for (covers, axis, tint) in [(along_z, z_axis, AXIS_Z), (along_x, x_axis, AXIS_X)] {
                    if axis {
                        blend(tint, 0.9 * fade * covers);
                    } else {
                        blend(GRID, 0.6 * fade * covers);
                    }
                }
            }
        }
    }
}

// linear: a middle grey that shows on the well and on a bright sky
const GRID: [f32; 3] = [0.22; 3];
const AXIS_X: [f32; 3] = [0.72, 0.06, 0.06];
const AXIS_Z: [f32; 3] = [0.08, 0.19, 0.87];

/// averages the samples of a band into its rows of the picture
fn resolve(target: &Target, samples: usize, table: &[u8], out: &mut [u8]) {
    let wide = target.wide;
    let share = 1.0 / (samples * samples) as f32;
    for (y, line) in out.chunks_mut(wide / samples * 4).enumerate() {
        for (x, pixel) in line.chunks_mut(4).enumerate() {
            let mut sum = [0.0f32; 3];
            for row in 0..samples {
                let at = (y * samples + row) * wide + x * samples;
                for color in &target.color[at..at + samples] {
                    for c in 0..3 {
                        sum[c] += color[c];
                    }
                }
            }
            for c in 0..3 {
                pixel[c] = table[((sum[c] * share).clamp(0.0, 1.0) * 4095.0) as usize];
            }
        }
    }
}

/// the rows `top..bottom` of the sample grid
struct Target {
    wide: usize,
    top: usize,
    bottom: usize,
    /// 1 / depth, larger is nearer
    depth: Vec<f32>,
    color: Vec<[f32; 3]>,
}

/// first and last column and row whose centres can be inside the triangle
fn covered([a, b, c]: [[f32; 3]; 3], wide: usize, top: usize, bottom: usize) -> Option<[usize; 4]> {
    if !(a[2] > 0.0 && b[2] > 0.0 && c[2] > 0.0) {
        return None;
    }
    // most triangles of a dense mesh have none
    let first_x = (a[0].min(b[0]).min(c[0]) - 0.5).ceil().max(0.0);
    let last_x = (a[0].max(b[0]).max(c[0]) - 0.5)
        .floor()
        .min(wide as f32 - 1.0);
    let first_y = (a[1].min(b[1]).min(c[1]) - 0.5).ceil().max(top as f32);
    let last_y = (a[1].max(b[1]).max(c[1]) - 0.5)
        .floor()
        .min(bottom as f32 - 1.0);
    (first_x <= last_x && first_y <= last_y)
        .then(|| [first_x, last_x, first_y, last_y].map(|v| v as usize))
}

/// what all triangles of a picture are drawn with
struct Frame<'a> {
    mesh: &'a Mesh,
    camera: &'a Camera,
    points: &'a [[f32; 3]],
    mode: u32,
    /// when the edges are drawn: samples to a pixel, and by material whether it is light
    wire: Option<(f32, &'a [bool])>,
    around: Option<&'a Around<'a>>,
}

fn draw<const MORE: bool>(frame: &Frame, index: usize, target: &mut Target) {
    let &Frame {
        mesh,
        camera,
        points,
        mode,
        ..
    } = frame;
    let triangle = &mesh.triangles[index];
    let [a, b, c] = triangle.positions.map(|i| points[i as usize]);
    let Some([first_x, last_x, first_y, last_y]) =
        covered([a, b, c], target.wide, target.top, target.bottom)
    else {
        return;
    };
    let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if area == 0.0 {
        return;
    }

    let world = triangle.positions.map(|i| mesh.positions[i as usize]);
    let edge = |i: usize| std::array::from_fn(|k| world[i][k] - world[0][k]);
    let mut face = camera.turn(normalize(cross(edge(1), edge(2))));
    let seen = camera.place(world[0]);
    let eye = normalize([-seen[0], -seen[1], camera.distance - seen[2]]);
    // both sides are lit, so turn the face towards the camera
    if dot(face, eye) < 0.0 {
        face = face.map(|v| -v);
    }
    let smooth = triangle.normals.iter().all(|&i| i != NONE);
    let normals = triangle.normals.map(|i| match smooth {
        true => {
            let n = camera.turn(mesh.normals[i as usize]);
            if dot(n, face) < 0.0 { n.map(|v| -v) } else { n }
        }
        false => face,
    });

    let material = &mesh.materials[triangle.material as usize];
    let texture = material
        .texture
        .as_ref()
        .filter(|_| triangle.uvs.iter().all(|&i| i != NONE));
    let uvs = triangle
        .uvs
        .map(|i| mesh.uvs.get(i as usize).copied().unwrap_or_default());
    let tints = triangle.positions.map(|i| {
        mesh.colors
            .get(i as usize)
            .map_or([1.0; 3], |c| c.map(to_linear))
    });
    let flat = (!smooth).then(|| light(face, eye));
    // the other maps of a material are only worth their cost under a sky
    let worn = frame
        .around
        // they know nothing of vertex colours
        .filter(|_| mesh.colors.is_empty())
        .and_then(|_| mesh.worn.get(triangle.material as usize)?.as_ref());
    let surface = material
        .surface
        .as_ref()
        .or(worn)
        .filter(|_| mode == 0 && triangle.uvs.iter().all(|&i| i != NONE))
        .map(|surface| {
            let edges = [edge(1), edge(2)].map(|e| camera.turn(e));
            let corners = world.map(|p| camera.place(p));
            (surface, surface::axes(edges, uvs), corners)
        });
    let sky = frame
        .around
        .filter(|_| MORE && mode != 3)
        .map(|around| (around, world.map(|p| camera.place(p))));
    let wire = frame.wire.filter(|_| MORE).and_then(|(samples, pale)| {
        let dark_lines = pale[triangle.material as usize];
        Wire::of(mesh, index, [a, b, c], area.abs(), samples, dark_lines)
    });

    let inverse = 1.0 / area;
    // barycentric weights and how they change one pixel to the right
    let weight = |p: [f32; 3], q: [f32; 3], x: f32, y: f32| {
        ((q[0] - p[0]) * (y - p[1]) - (q[1] - p[1]) * (x - p[0])) * inverse
    };
    let steps = [
        -(c[1] - b[1]) * inverse,
        -(a[1] - c[1]) * inverse,
        -(b[1] - a[1]) * inverse,
    ];
    for y in first_y..=last_y {
        let (px, py) = (first_x as f32 + 0.5, y as f32 + 0.5);
        let mut w = [
            weight(b, c, px, py),
            weight(c, a, px, py),
            weight(a, b, px, py),
        ];
        for x in first_x..=last_x {
            let [u, v, s] = w;
            w = [u + steps[0], v + steps[1], s + steps[2]];
            if u < 0.0 || v < 0.0 || s < 0.0 {
                continue;
            }
            let at = (y - target.top) * target.wide + x;
            let near = u * a[2] + v * b[2] + s * c[2];
            if near <= target.depth[at] {
                continue;
            }
            // weights corrected for perspective
            let q = [u * a[2] / near, v * b[2] / near, s * c[2] / near];
            let mix = |values: &[[f32; 3]; 3]| -> [f32; 3] {
                std::array::from_fn(|k| {
                    q[0] * values[0][k] + q[1] * values[1][k] + q[2] * values[2][k]
                })
            };
            if let Some((surface, axes, corners)) = &surface {
                // reflections show one eye per triangle as steps
                let seen = mix(corners);
                let eye = normalize([-seen[0], -seen[1], camera.distance - seen[2]]);
                let uv =
                    std::array::from_fn(|k| q[0] * uvs[0][k] + q[1] * uvs[1][k] + q[2] * uvs[2][k]);
                if let Some(color) =
                    surface.shade(uv, normalize(mix(&normals)), *axes, eye, frame.around)
                {
                    target.depth[at] = near;
                    target.color[at] = match &wire {
                        Some(wire) => wire.over(color, [u, v, s]),
                        None => color,
                    };
                }
                continue;
            }
            let mut albedo = material.color;
            if mode == 1 {
                albedo = [0.62, 0.60, 0.58];
            } else if mode == 2 {
                let check = |k: usize| {
                    let v = q[0] * uvs[0][k] + q[1] * uvs[1][k] + q[2] * uvs[2][k];
                    ((v * 8.0).floor() as i32 & 1) as f32
                };
                albedo = [0.35 + 0.55 * check(0), 0.35 + 0.55 * check(1), 0.45];
            } else if let Some(texture) = texture {
                let spot: [f32; 2] = std::array::from_fn(|k| {
                    (q[0] * uvs[0][k] + q[1] * uvs[1][k] + q[2] * uvs[2][k]).rem_euclid(1.0)
                });
                let tx = ((spot[0] * texture.width() as f32) as u32).min(texture.width() - 1);
                let ty = ((spot[1] * texture.height() as f32) as u32).min(texture.height() - 1);
                let texel = texture.get_pixel(tx, ty).0;
                if material.cutout && texel[3] < 128 {
                    continue;
                }
                for k in 0..3 {
                    albedo[k] *= to_linear(texel[k]);
                }
            }
            if !mesh.colors.is_empty() {
                let tint = mix(&tints);
                for k in 0..3 {
                    albedo[k] *= tint[k];
                }
            }
            let color = if MORE && mode == 3 {
                albedo
            } else if let Some((around, corners)) = &sky {
                let seen = mix(corners);
                let spot = Spot {
                    base: albedo,
                    rough: 0.6,
                    metal: 0.0,
                    ao: 1.0,
                    normal: normalize(mix(&normals)),
                };
                around.light(
                    &spot,
                    normalize([-seen[0], -seen[1], camera.distance - seen[2]]),
                )
            } else {
                let (diffuse, shine) = flat.unwrap_or_else(|| light(normalize(mix(&normals)), eye));
                // a floor under the albedo keeps the shape of black parts readable
                albedo.map(|k| (0.025 + 0.975 * k) * diffuse + shine)
            };
            target.depth[at] = near;
            target.color[at] = match &wire {
                Some(wire) => wire.over(color, [u, v, s]),
                None => color,
            };
        }
    }
}

/// whether a material is light enough for dark lines
fn pale(material: &Material, mode: u32) -> bool {
    // clay and the checker are
    if mode == 1 || mode == 2 {
        return true;
    }
    let luminance = |c: [f32; 3]| 0.21 * c[0] + 0.72 * c[1] + 0.07 * c[2];
    let texture = material.texture.as_ref().map_or(1.0, |texture| {
        let (w, h) = texture.dimensions();
        let sum: f32 = (0..256)
            .map(|i| {
                let texel = texture.get_pixel(i % 16 * w / 16, i / 16 * h / 16).0;
                luminance([0, 1, 2].map(|k| to_linear(texel[k])))
            })
            .sum();
        sum / 256.0
    });
    luminance(material.color) * texture > 0.05
}

/// the edges of one triangle, drawn into its own samples, so what is hidden stays hidden
struct Wire {
    /// by weight, the samples from the opposite edge to a weight of 1. none for a cut
    height: [Option<f32>; 3],
    /// half the width of a line, in samples
    half: f32,
    /// linear grey of the line, and how much of it at full cover
    ink: f32,
    strength: f32,
}

impl Wire {
    fn of(
        mesh: &Mesh,
        index: usize,
        corners: [[f32; 3]; 3],
        area: f32,
        samples: f32,
        dark_lines: bool,
    ) -> Option<Wire> {
        // where triangles are a few pixels small their edges would fill the model
        let size = area.sqrt() / samples;
        let strength = ((size - 1.5) / 7.5).clamp(0.0, 1.0);
        if strength == 0.0 {
            return None;
        }
        let cut = mesh.cuts.get(index).copied().unwrap_or(0);
        // a weight belongs to the edge across from its corner
        let height = [1, 2, 0].map(|from| {
            let [p, q] = [corners[from], corners[(from + 1) % 3]];
            let length = (q[0] - p[0]).hypot(q[1] - p[1]);
            (cut & (1 << from) == 0).then(|| area / length)
        });
        // dark lines, and light ones where those would be lost
        let (ink, most) = if dark_lines {
            (0.004, 0.85)
        } else {
            (0.3, 0.7)
        };
        Some(Wire {
            height,
            half: 0.55 * samples,
            ink,
            strength: strength * most,
        })
    }

    fn over(&self, color: [f32; 3], weights: [f32; 3]) -> [f32; 3] {
        let mut off = f32::MAX;
        for (height, weight) in self.height.iter().zip(weights) {
            if let Some(height) = height {
                off = off.min(weight * height);
            }
        }
        let covers = (self.half + 0.5 - off).clamp(0.0, 1.0);
        if covers == 0.0 {
            return color;
        }
        color.map(|c| c + (self.ink - c) * covers * self.strength)
    }
}

// key from the upper left, fill from the right
pub(super) const KEY: [f32; 3] = [-0.55, 0.63, 0.55];
pub(super) const SIDE_FILL: [f32; 3] = [0.80, 0.05, 0.60];

/// how much a surface facing `n` (view space) reflects towards `eye`
fn light(n: [f32; 3], eye: [f32; 3]) -> (f32, f32) {
    let sky = 0.5 + 0.5 * n[1];
    let diffuse =
        1.0 * dot(n, KEY).max(0.0) + 0.28 * dot(n, SIDE_FILL).max(0.0) + 0.10 + 0.28 * sky;
    let half = normalize([KEY[0] + eye[0], KEY[1] + eye[1], KEY[2] + eye[2]]);
    let mut shine = dot(n, half).max(0.0);
    for _ in 0..5 {
        shine *= shine;
    }
    let edge = 1.0 - dot(n, eye).clamp(0.0, 1.0);
    (diffuse, 0.07 * shine + 0.16 * edge * edge * edge * sky)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thumbs::mesh::Triangle;

    /// a bumpy ball with a cut out texture, so that bands cross every kind of pixel
    fn ball() -> Mesh {
        let mut mesh = Mesh::new();
        let (around, down) = (60, 40);
        for y in 0..=down {
            for x in 0..=around {
                let a = x as f32 / around as f32 * std::f32::consts::TAU;
                let b = y as f32 / down as f32 * std::f32::consts::PI;
                let r = 1.0 + 0.2 * (5.0 * a).sin() * (7.0 * b).sin();
                mesh.positions
                    .push([r * b.sin() * a.sin(), r * b.cos(), r * b.sin() * a.cos()]);
                mesh.uvs.push([x as f32 / 7.0, y as f32 / 7.0]);
            }
        }
        let texture = RgbaImage::from_fn(8, 8, |x, y| {
            image::Rgba([x as u8 * 30, y as u8 * 30, 90, if x == y { 0 } else { 255 }])
        });
        let material = mesh.add_material(Material {
            color: [0.8; 3],
            texture: Some(texture.into()),
            cutout: true,
            surface: None,
        });
        for y in 0..down {
            for x in 0..around {
                let at = y * (around + 1) + x;
                let below = at + around + 1;
                for corners in [[at, below, at + 1], [at + 1, below, below + 1]] {
                    mesh.push(Triangle {
                        positions: corners,
                        normals: [NONE; 3],
                        uvs: corners,
                        material,
                    });
                }
            }
        }
        mesh.center = [0.0; 3];
        mesh.radius = 1.2;
        mesh.fit = (0..mesh.positions.len() as u32).collect();
        mesh
    }

    /// a cube of 1, its faces cut in two
    fn cube(cuts: bool) -> Mesh {
        let mut mesh = Mesh::new();
        for i in 0..8 {
            mesh.positions
                .push([0, 1, 2].map(|a| (i >> a & 1) as f32 - 0.5));
        }
        for [a, b, c, d] in [
            [0, 2, 3, 1],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 6, 7, 3],
            [0, 4, 6, 2],
            [1, 3, 7, 5],
        ] {
            for (corners, cut) in [([a, b, c], 4), ([a, c, d], 1)] {
                mesh.push(Triangle {
                    positions: corners,
                    normals: [NONE; 3],
                    uvs: [NONE; 3],
                    material: 0,
                });
                if cuts {
                    mesh.cuts.push(cut);
                }
            }
        }
        mesh.done().unwrap()
    }

    // a little off, so that no edge behind lies exactly under a diagonal in front
    const FRONT: View = View {
        yaw: 3.0,
        pitch: 2.0,
        zoom: 1.0,
        pan: [0.0; 2],
        samples: 2,
        steady: false,
        mode: 0,
        wire: false,
        grid: false,
        spin: 0.0,
        backdrop: false,
    };

    /// whether two pictures differ in the middle, well inside the front of the cube
    fn inside_differs(a: &RgbaImage, b: &RgbaImage) -> bool {
        (20..180).any(|y| (20..180).any(|x| a.get_pixel(x, y) != b.get_pixel(x, y)))
    }

    #[test]
    fn a_wire_hides_the_lines_behind() {
        // the back edges and the cut diagonals would all cross the middle
        let mesh = cube(true);
        let wired = View {
            wire: true,
            ..FRONT
        };
        let (plain, drawn) = (
            render(&mesh, &FRONT, 200, 200),
            render(&mesh, &wired, 200, 200),
        );
        assert!(!inside_differs(&plain, &drawn));
        assert_ne!(plain.as_raw(), drawn.as_raw());
        // a diagonal that is not a cut is drawn
        let drawn = render(&cube(false), &wired, 200, 200);
        assert!(inside_differs(&plain, &drawn));
    }

    #[test]
    fn the_grid_shows_under_the_model_and_not_through_it() {
        let mesh = cube(true);
        let view = View {
            pitch: 30.0,
            zoom: 0.6,
            ..FRONT
        };
        let plain = render(&mesh, &view, 200, 200);
        let grid = render(&mesh, &View { grid: true, ..view }, 200, 200);
        let changed = |top: u32, bottom: u32, left: u32, right: u32| {
            (top..bottom)
                .flat_map(|y| (left..right).map(move |x| (x, y)))
                .filter(|&(x, y)| plain.get_pixel(x, y) != grid.get_pixel(x, y))
                .count()
        };
        assert!(changed(150, 200, 0, 200) > 500);
        assert_eq!(changed(80, 120, 80, 120), 0);
    }

    #[test]
    fn a_far_off_point_does_not_stall_the_wireframe() {
        let mut mesh = ball();
        mesh.positions[0] = [1e12, 0.0, 0.0];
        let view = View {
            wire: true,
            yaw: 0.0,
            pitch: 0.0,
            steady: true,
            ..View::default()
        };
        render(&mesh, &view, 64, 64);
    }

    #[test]
    fn bands_draw_the_same_picture() {
        let mesh = ball();
        for (samples, width, height) in [(1, 301, 217), (2, 150, 101), (3, 64, 5)] {
            let view = View {
                samples,
                zoom: 1.7,
                pan: [0.1, -0.05],
                wire: true,
                grid: true,
                ..View::default()
            };
            let one = render(&mesh, &view, width, height);
            for threads in [2, 3, 8] {
                let many = render_on(&mesh, &view, None, width, height, threads);
                assert_eq!(
                    one.as_raw(),
                    many.as_raw(),
                    "{threads} threads, {samples} samples"
                );
            }
        }
    }
}

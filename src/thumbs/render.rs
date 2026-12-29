//! a small software rasteriser

use std::sync::{Mutex, OnceLock};
use std::thread;

use image::RgbaImage;

use super::mesh::{Mesh, NONE, Triangle, cross, dot, normalize};
use super::surface;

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
    /// 0 textured, 1 clay, 2 uv checker, 3 wireframe
    pub mode: u32,
    /// a floor grid and the three axes under the model
    pub grid: bool,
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
            grid: false,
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
    render_on(mesh, view, width, height, 1)
}

/// the same picture, drawn in horizontal bands by up to `threads` threads
pub fn render_on(mesh: &Mesh, view: &View, width: u32, height: u32, threads: usize) -> RgbaImage {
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

    if view.mode == 3 {
        let mut out = vec![0u8; width as usize * height as usize * 4];
        let (wi, hi) = (width as i32, height as i32);
        for p in out.chunks_mut(4) {
            p[3] = 255;
        }
        let mut line = |a: [f32; 2], b: [f32; 2], color: [u8; 4]| {
            // walking there pixel by pixel would never end. nan fails the test too
            if !a.iter().chain(&b).all(|v| v.abs() <= 100_000.0) {
                return;
            }
            let (mut x0, mut y0) = (a[0].round() as i32, a[1].round() as i32);
            let (x1, y1) = (b[0].round() as i32, b[1].round() as i32);
            let dx = (x1 - x0).abs();
            let sx = if x0 < x1 { 1 } else { -1 };
            let dy = -(y1 - y0).abs();
            let sy = if y0 < y1 { 1 } else { -1 };
            let mut err = dx + dy;
            loop {
                if x0 >= 0 && y0 >= 0 && x0 < wi && y0 < hi {
                    let at = ((y0 * wi + x0) * 4) as usize;
                    out[at..at + 4].copy_from_slice(&color);
                }
                if x0 == x1 && y0 == y1 {
                    break;
                }
                let e2 = 2 * err;
                if e2 >= dy {
                    err += dy;
                    x0 += sx;
                }
                if e2 <= dx {
                    err += dx;
                    y0 += sy;
                }
            }
        };
        for triangle in &mesh.triangles {
            let c = triangle.positions.map(|i| points[i as usize]);
            if c.iter().all(|p| p[2] > 0.0) {
                // the points are in the super-sampled space, the picture is not
                let px = |p: [f32; 3]| [p[0] / samples as f32, p[1] / samples as f32];
                for k in 0..3 {
                    line(px(c[k]), px(c[(k + 1) % 3]), [230, 230, 230, 255]);
                }
            }
        }
        return RgbaImage::from_raw(width, height, out)
            .unwrap_or_else(|| RgbaImage::new(width, height));
    }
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
                    let triangle = &mesh.triangles[i as usize];
                    draw(mesh, &camera, &points, triangle, &mut target, view.mode);
                }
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
    let mut picture = RgbaImage::from_raw(width, height, pixels).unwrap();
    if view.grid && view.mode != 3 {
        draw_grid(mesh, &camera, view, &points, width, height, &mut picture);
    }
    picture
}

/// a floor grid under the model and a coloured axis from the origin
fn draw_grid(
    mesh: &Mesh,
    camera: &Camera,
    view: &View,
    _points: &[[f32; 3]],
    width: u32,
    height: u32,
    picture: &mut RgbaImage,
) {
    let (wi, hi) = (width as i32, height as i32);
    let samples = view.samples.clamp(1, 4) as usize;
    let (wide, high) = (width as usize * samples, height as usize * samples);
    // the same fit as render_on uses, worked out from the model bounds
    let mut low = [f32::MAX; 2];
    let mut top = [f32::MIN; 2];
    let corners: Vec<[f32; 3]> = {
        let c = mesh.center;
        let r = mesh.radius;
        let mut out = Vec::new();
        for &x in &[-r, r] {
            for &y in &[-r, r] {
                for &z in &[-r, r] {
                    out.push([c[0] + x, c[1] + y, c[2] + z]);
                }
            }
        }
        out
    };
    let pts: Vec<[f32; 3]> = corners.iter().map(|&p| camera.project(p)).collect();
    for p in &pts {
        if p[2] > 0.0 {
            for a in 0..2 {
                low[a] = low[a].min(p[a]);
                top[a] = top[a].max(p[a]);
            }
        }
    }
    let scale = (FILL * wide as f32 / (top[0] - low[0]).max(1e-6))
        .min(FILL * high as f32 / (top[1] - low[1]).max(1e-6))
        * view.zoom;
    let middle = [(low[0] + top[0]) * 0.5, (low[1] + top[1]) * 0.5];
    let origin = [
        wide as f32 * (0.5 + view.pan[0]),
        high as f32 * (0.5 + view.pan[1]),
    ];
    let project = |p: [f32; 3]| -> Option<[f32; 2]> {
        let c = camera.project(p);
        if c[2] <= 0.0 {
            return None;
        }
        Some([
            (origin[0] + (c[0] - middle[0]) * scale) / samples as f32,
            (origin[1] - (c[1] - middle[1]) * scale) / samples as f32,
        ])
    };
    let floor = mesh.center[1] - mesh.radius;
    let reach = mesh.radius * 1.5;
    let steps = 8;
    let mut line = |a: [f32; 2], b: [f32; 2], color: [u8; 4]| {
        let (mut x0, mut y0) = (a[0].round() as i32, a[1].round() as i32);
        let (x1, y1) = (b[0].round() as i32, b[1].round() as i32);
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 4000 {
                break;
            }
            if x0 >= 0 && y0 >= 0 && x0 < wi && y0 < hi {
                let p = picture.get_pixel_mut(x0 as u32, y0 as u32);
                if p.0[3] == 0 {
                    *p = image::Rgba(color);
                }
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    };
    let grid_color = [64, 64, 64, 255];
    for i in 0..=steps {
        let t = -reach + 2.0 * reach * i as f32 / steps as f32;
        for (a, b) in [
            (
                [mesh.center[0] + t, floor, mesh.center[2] - reach],
                [mesh.center[0] + t, floor, mesh.center[2] + reach],
            ),
            (
                [mesh.center[0] - reach, floor, mesh.center[2] + t],
                [mesh.center[0] + reach, floor, mesh.center[2] + t],
            ),
        ] {
            if let (Some(pa), Some(pb)) = (project(a), project(b)) {
                line(pa, pb, grid_color);
            }
        }
    }
    // the three axes from the middle of the floor
    let o = [mesh.center[0], floor, mesh.center[2]];
    for (end, color) in [
        (
            [mesh.center[0] + reach * 0.5, floor, mesh.center[2]],
            [220, 70, 70, 255],
        ),
        (
            [mesh.center[0], floor + reach * 0.5, mesh.center[2]],
            [90, 200, 90, 255],
        ),
        (
            [mesh.center[0], floor, mesh.center[2] + reach * 0.5],
            [80, 120, 240, 255],
        ),
    ] {
        if let (Some(pa), Some(pb)) = (project(o), project(end)) {
            line(pa, pb, color);
        }
    }
}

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

fn draw(
    mesh: &Mesh,
    camera: &Camera,
    points: &[[f32; 3]],
    triangle: &Triangle,
    target: &mut Target,
    mode: u32,
) {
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
    let surface = material
        .surface
        .as_ref()
        .filter(|_| mode == 0 && triangle.uvs.iter().all(|&i| i != NONE))
        .map(|surface| {
            let edges = [edge(1), edge(2)].map(|e| camera.turn(e));
            let corners = world.map(|p| camera.place(p));
            (surface, surface::axes(edges, uvs), corners)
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
                if let Some(color) = surface.shade(uv, normalize(mix(&normals)), *axes, eye) {
                    target.depth[at] = near;
                    target.color[at] = color;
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
            let (diffuse, shine) = flat.unwrap_or_else(|| light(normalize(mix(&normals)), eye));
            target.depth[at] = near;
            // a floor under the albedo keeps the shape of black parts readable
            target.color[at] = albedo.map(|k| (0.025 + 0.975 * k) * diffuse + shine);
        }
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
    use crate::thumbs::mesh::Material;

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

    #[test]
    fn a_far_off_point_does_not_stall_the_wireframe() {
        let mut mesh = ball();
        mesh.positions[0] = [1e12, 0.0, 0.0];
        let view = View {
            mode: 3,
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
                ..View::default()
            };
            let one = render(&mesh, &view, width, height);
            for threads in [2, 3, 8] {
                let many = render_on(&mesh, &view, width, height, threads);
                assert_eq!(
                    one.as_raw(),
                    many.as_raw(),
                    "{threads} threads, {samples} samples"
                );
            }
        }
    }
}

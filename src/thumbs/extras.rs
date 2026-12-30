//! what the 3d preview can show besides the model: its uvs laid flat, and a person beside it

use std::f32::consts::TAU;

use super::mesh::{Material, Mesh, NONE, Triangle, cross};

/// how tall the person is, in metres
pub const PERSON: f32 = 1.8;
/// between the model and the person, in metres
const GAP: f32 = 0.35;
// more uv tiles than this is not a udim layout
const TILES: usize = 100;

/// the uvs of one material as a flat mesh over its texture, for a view with `mode` 3 and `wire`.
/// none when it has no uvs
pub fn unwrapped(mesh: &Mesh, material: u32) -> Option<Mesh> {
    let worn = mesh.materials.get(material as usize)?;
    let mut flat = Mesh::new();
    // u to the right and v down, so 0 to 1 is a unit square
    flat.positions = mesh.uvs.iter().map(|&[u, v]| [u, -v, 0.0]).collect();
    flat.uvs = mesh.uvs.clone();
    let texture = &worn.texture;
    let mut add = |color: f32, texture: &Option<_>| {
        flat.add_material(Material {
            color: [color; 3],
            texture: texture.clone(),
            cutout: false,
            surface: None,
        })
    };
    // the islands stand out: full strength on a dimmed or dark sheet
    let island = add(if texture.is_some() { 1.0 } else { 0.45 }, texture);
    let sheet = add(if texture.is_some() { 0.18 } else { 0.04 }, texture);

    let mut tiles = vec![[0i32; 2]];
    for (i, triangle) in mesh.triangles.iter().enumerate() {
        if triangle.material != material {
            continue;
        }
        let [Some(&a), Some(&b), Some(&c)] = triangle.uvs.map(|i| mesh.uvs.get(i as usize)) else {
            continue;
        };
        // also leaves out nan, and uvs so wild that there is nothing to see
        if ![a, b, c].iter().flatten().all(|v| v.abs() <= 1000.0) {
            continue;
        }
        flat.push(Triangle {
            positions: triangle.uvs,
            normals: [NONE; 3],
            uvs: triangle.uvs,
            material: island,
        });
        flat.cuts.push(mesh.cuts.get(i).copied().unwrap_or(0));

        // a corner on the border of a tile does not use the next one
        let [u, v] = [0, 1].map(|k| {
            let low = a[k].min(b[k]).min(c[k]);
            let high = a[k].max(b[k]).max(c[k]);
            let first = (low + 1e-4).floor() as i32;
            first..=((high - 1e-4).floor() as i32).min(first + 9)
        });
        for y in v {
            for x in u.clone() {
                if tiles.len() < TILES && !tiles.contains(&[x, y]) {
                    tiles.push([x, y]);
                }
            }
        }
    }
    if flat.triangles.is_empty() {
        return None;
    }

    let mut low = [f32::MAX; 2];
    let mut high = [f32::MIN; 2];
    for tile in &tiles {
        for k in 0..2 {
            low[k] = low[k].min(tile[k] as f32);
            high[k] = high[k].max(tile[k] as f32 + 1.0);
        }
    }
    // the steady view fits this sphere, so that the tiles fill the picture
    let radius = (high[0] - low[0]).max(high[1] - low[1]) * 0.5;
    flat.center = [(low[0] + high[0]) * 0.5, -(low[1] + high[1]) * 0.5, 0.0];
    flat.radius = radius;

    for [x, y] in tiles {
        let at = flat.positions.len() as u32;
        for [u, v] in [[0, 0], [1, 0], [1, 1], [0, 1]] {
            let uv = [(x + u) as f32, (y + v) as f32];
            flat.fit.push(flat.positions.len() as u32);
            flat.positions.push([uv[0], -uv[1], -0.01 * radius]);
            // the uvs of the islands have their own numbers
            flat.uvs.push(uv);
        }
        let uv = flat.uvs.len() as u32 - 4;
        // the diagonal of the square is no edge
        for (corners, cut) in [([0, 1, 2], 4), ([0, 2, 3], 1)] {
            flat.push(Triangle {
                positions: corners.map(|i| at + i),
                normals: [NONE; 3],
                uvs: corners.map(|i| uv + i),
                material: sheet,
            });
            flat.cuts.push(cut);
        }
    }
    Some(flat)
}

/// what `stand_beside` added, and how things were before
pub(super) struct Guest {
    positions: usize,
    normals: usize,
    triangles: usize,
    colors: usize,
    materials: usize,
    cuts: usize,
    fit: usize,
    /// center and radius, before and with the person
    before: ([f32; 3], f32),
    with: ([f32; 3], f32),
}

impl Mesh {
    /// puts a person beside the model, which has `unit` metres to a unit of the file, or takes
    /// them away again. the camera's frame holds both
    pub fn stand_beside(&mut self, unit: Option<f32>) {
        if let Some(guest) = self.guest.take() {
            self.positions.truncate(guest.positions);
            self.normals.truncate(guest.normals);
            self.triangles.truncate(guest.triangles);
            self.colors.truncate(guest.colors);
            self.materials.truncate(guest.materials);
            self.cuts.truncate(guest.cuts);
            self.fit.truncate(guest.fit);
            // a frame that was set since then stays
            if (self.center, self.radius) == guest.with {
                (self.center, self.radius) = guest.before;
            }
        }
        let Some(unit) = unit.filter(|unit| unit.is_finite() && *unit > 0.0) else {
            return;
        };
        let Some([low, high]) = self.bounds() else {
            return;
        };

        let mut guest = Guest {
            positions: self.positions.len(),
            normals: self.normals.len(),
            triangles: self.triangles.len(),
            colors: self.colors.len(),
            materials: self.materials.len(),
            cuts: self.cuts.len().min(self.triangles.len()),
            fit: self.fit.len(),
            before: (self.center, self.radius),
            with: (self.center, self.radius),
        };
        let (points, faces) = person();
        // the widest the person gets to either side
        let half = points.iter().map(|(p, _)| p[0].abs()).fold(0.0, f32::max);
        let feet = [
            high[0] + (GAP + half) / unit,
            low[1],
            (low[2] + high[2]) * 0.5,
        ];
        let material = self.add_material(Material {
            color: [0.30, 0.33, 0.37],
            texture: None,
            cutout: false,
            surface: None,
        });
        let [at, normal] = [self.positions.len(), self.normals.len()].map(|len| len as u32);
        for (p, n) in points {
            self.fit.push(self.positions.len() as u32);
            self.positions
                .push(std::array::from_fn(|a| feet[a] + p[a] / unit));
            self.normals.push(n);
        }
        if !self.colors.is_empty() {
            self.colors.resize(self.positions.len(), [255; 3]);
        }
        // every edge of theirs is a cut, so they have no wire
        self.cuts.truncate(guest.cuts);
        self.cuts.resize(self.triangles.len(), 0);
        self.cuts.resize(self.triangles.len() + faces.len(), 7);
        for corners in faces {
            self.triangles.push(Triangle {
                positions: corners.map(|i| at + i),
                normals: corners.map(|i| normal + i),
                uvs: [NONE; 3],
                material,
            });
        }

        // the sphere around the model's and one round the person
        let other = [feet[0], feet[1] + PERSON * 0.5 / unit, feet[2]];
        let distance =
            |a: [f32; 3], b: [f32; 3]| (0..3).map(|k| (a[k] - b[k]).powi(2)).sum::<f32>().sqrt();
        let round = self.positions[at as usize..]
            .iter()
            .map(|&p| distance(p, other))
            .fold(0.0, f32::max);
        let apart = distance(self.center, other);
        if apart + self.radius <= round {
            (self.center, self.radius) = (other, round);
        } else if apart + round > self.radius {
            let radius = (apart + self.radius + round) * 0.5;
            let along = (radius - self.radius) / apart;
            self.center =
                std::array::from_fn(|a| self.center[a] + (other[a] - self.center[a]) * along);
            self.radius = radius;
        }
        guest.with = (self.center, self.radius);
        self.guest = Some(guest);
    }

    /// width, height and depth in units of the file, without the person
    pub fn size(&self) -> [f32; 3] {
        self.bounds().map_or([0.0; 3], |[low, high]| {
            std::array::from_fn(|a| high[a] - low[a])
        })
    }

    /// lowest and highest of the model's own points
    fn bounds(&self) -> Option<[[f32; 3]; 2]> {
        let own = self
            .guest
            .as_ref()
            .map_or(self.fit.len(), |guest| guest.fit);
        let mut low = [f32::MAX; 3];
        let mut high = [f32::MIN; 3];
        for &i in self.fit.iter().take(own) {
            let p = self.positions.get(i as usize)?;
            for a in 0..3 {
                low[a] = low[a].min(p[a]);
                high[a] = high[a].max(p[a]);
            }
        }
        (low[0] <= high[0]).then_some([low, high])
    }
}

type Points = Vec<([f32; 3], [f32; 3])>;

/// height, centre to the side and to the front, half width and half depth
type Ring = [f32; 5];

/// a smooth body through level ellipses, from the bottom up
fn loft(rings: &[Ring], points: &mut Points, faces: &mut Vec<[u32; 3]>) {
    const ROUND: u32 = 20;
    let at = points.len() as u32;
    for &[y, x, z, wide, deep] in rings {
        for i in 0..ROUND {
            let (sin, cos) = (i as f32 / ROUND as f32 * TAU).sin_cos();
            points.push(([x + wide * cos, y.max(0.0), z + deep * sin], [0.0; 3]));
        }
    }
    let first = faces.len();
    for ring in 0..rings.len() as u32 - 1 {
        for i in 0..ROUND {
            let [a, c] = [i, (i + 1) % ROUND].map(|i| at + ring * ROUND + i);
            faces.extend([[a, a + ROUND, c], [c, a + ROUND, c + ROUND]]);
        }
    }
    for face in &faces[first..] {
        let [a, b, c] = face.map(|i| points[i as usize].0);
        let n = cross(
            std::array::from_fn(|k| b[k] - a[k]),
            std::array::from_fn(|k| c[k] - a[k]),
        );
        for &i in face {
            for (sum, n) in points[i as usize].1.iter_mut().zip(n) {
                *sum += n;
            }
        }
    }
    for (_, n) in &mut points[at as usize..] {
        *n = super::mesh::normalize(*n);
    }
}

/// an egg of half sizes `r` round `c`
fn egg(c: [f32; 3], r: [f32; 3], points: &mut Points, faces: &mut Vec<[u32; 3]>) {
    let rings: Vec<Ring> = (0..=10)
        .map(|i| {
            let (sin, cos) = (i as f32 / 10.0 * TAU * 0.5).sin_cos();
            // nothing is left of the ends
            let sin = if i % 10 == 0 { 0.0 } else { sin };
            [c[1] - r[1] * cos, c[0], c[2], r[0] * sin, r[2] * sin]
        })
        .collect();
    loft(&rings, points, faces);
}

/// someone standing at ease, in metres, the feet on the origin and facing +z
fn person() -> (Points, Vec<[u32; 3]>) {
    let (mut points, mut faces) = (Vec::new(), Vec::new());
    let (p, f) = (&mut points, &mut faces);
    // hips, waist, chest and shoulders
    loft(
        &[
            [0.84, 0.0, 0.0, 0.0, 0.0],
            [0.86, 0.0, 0.0, 0.100, 0.070],
            [0.91, 0.0, -0.005, 0.160, 0.105],
            [0.97, 0.0, -0.005, 0.168, 0.108],
            [1.04, 0.0, 0.0, 0.148, 0.095],
            [1.10, 0.0, 0.0, 0.132, 0.088],
            [1.19, 0.0, 0.0, 0.145, 0.095],
            [1.29, 0.0, 0.005, 0.168, 0.112],
            [1.37, 0.0, 0.005, 0.182, 0.112],
            [1.43, 0.0, 0.0, 0.192, 0.096],
            [1.47, 0.0, -0.005, 0.165, 0.080],
            [1.50, 0.0, -0.005, 0.095, 0.064],
            [1.52, 0.0, 0.0, 0.0, 0.0],
        ],
        p,
        f,
    );
    // neck, head and nose
    loft(
        &[
            [1.47, 0.0, 0.0, 0.0, 0.0],
            [1.48, 0.0, 0.0, 0.056, 0.056],
            [1.55, 0.0, 0.0, 0.047, 0.050],
            [1.62, 0.0, 0.005, 0.046, 0.050],
            [1.63, 0.0, 0.005, 0.0, 0.0],
        ],
        p,
        f,
    );
    egg([0.0, PERSON - 0.115, 0.008], [0.082, 0.115, 0.100], p, f);
    egg([0.0, 1.668, 0.104], [0.014, 0.026, 0.018], p, f);
    for side in [-1.0, 1.0] {
        let limb = |rings: &[Ring], p: &mut Points, f: &mut Vec<_>| {
            let rings: Vec<Ring> = rings
                .iter()
                .map(|&[y, x, z, wide, deep]| [y, side * x, z, wide, deep])
                .collect();
            loft(&rings, p, f);
        };
        // arm, hand, leg and foot, the arms a little away from the body
        limb(
            &[
                [0.83, 0.296, 0.022, 0.0, 0.0],
                [0.85, 0.296, 0.020, 0.022, 0.027],
                [0.96, 0.283, 0.012, 0.029, 0.034],
                [1.06, 0.268, 0.004, 0.039, 0.042],
                [1.13, 0.255, 0.0, 0.035, 0.038],
                [1.20, 0.245, 0.0, 0.039, 0.043],
                [1.30, 0.229, 0.0, 0.043, 0.048],
                [1.38, 0.214, 0.0, 0.049, 0.053],
                [1.43, 0.200, -0.003, 0.054, 0.056],
                [1.465, 0.186, -0.003, 0.045, 0.047],
                [1.485, 0.172, -0.003, 0.0, 0.0],
            ],
            p,
            f,
        );
        limb(
            &[
                [0.672, 0.305, 0.035, 0.0, 0.0],
                [0.685, 0.306, 0.035, 0.010, 0.018],
                [0.71, 0.307, 0.035, 0.015, 0.031],
                [0.76, 0.307, 0.032, 0.020, 0.040],
                [0.82, 0.300, 0.025, 0.021, 0.032],
                [0.85, 0.296, 0.021, 0.019, 0.024],
                [0.87, 0.294, 0.020, 0.0, 0.0],
            ],
            p,
            f,
        );
        limb(
            &[
                [0.03, 0.120, -0.005, 0.0, 0.0],
                [0.06, 0.120, -0.005, 0.035, 0.040],
                [0.14, 0.119, -0.008, 0.036, 0.040],
                [0.30, 0.115, -0.014, 0.055, 0.060],
                [0.40, 0.111, -0.008, 0.052, 0.055],
                [0.49, 0.107, 0.0, 0.049, 0.054],
                [0.55, 0.104, 0.002, 0.055, 0.058],
                [0.66, 0.100, 0.0, 0.067, 0.072],
                [0.78, 0.094, 0.0, 0.079, 0.086],
                [0.89, 0.087, -0.004, 0.084, 0.092],
                [0.96, 0.082, -0.005, 0.0, 0.0],
            ],
            p,
            f,
        );
        egg([side * 0.123, 0.040, 0.050], [0.052, 0.045, 0.128], p, f);
    }
    (points, faces)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a square of 1 in two triangles, with uvs over two tiles
    fn square() -> Mesh {
        let mut mesh = Mesh::new();
        for [x, y] in [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]] {
            mesh.positions.push([x, y, 0.0]);
            mesh.uvs.push([x * 2.0, y]);
        }
        for corners in [[0, 1, 2], [0, 2, 3]] {
            mesh.push(Triangle {
                positions: corners,
                normals: [NONE; 3],
                uvs: corners,
                material: 0,
            });
        }
        mesh.done().unwrap()
    }

    #[test]
    fn the_person_is_as_tall_as_a_person_and_leaves_no_trace() {
        let mut mesh = square();
        let (center, radius) = (mesh.center, mesh.radius);
        for unit in [1.0, 0.01] {
            mesh.stand_beside(Some(unit));
            let person = &mesh.positions[4..];
            let low = person.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
            let high = person.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
            assert!(low.abs() < 1e-3, "{low}");
            assert!(((high - low) * unit - PERSON).abs() < 0.01, "{low} {high}");
            // beside the model, not in it
            assert!(person.iter().all(|p| p[0] > 1.0 + 0.3 / unit));
            assert!(mesh.radius > radius);
            assert!(mesh.triangles.len() < 10_000);
            assert_eq!(mesh.cuts.len(), mesh.triangles.len());
            assert_eq!(mesh.size(), [1.0, 1.0, 0.0]);
        }
        mesh.stand_beside(None);
        assert_eq!((mesh.positions.len(), mesh.normals.len()), (4, 0));
        assert_eq!((mesh.triangles.len(), mesh.materials.len()), (2, 1));
        assert_eq!((mesh.fit.len(), mesh.cuts.len()), (4, 0));
        assert_eq!((mesh.center, mesh.radius), (center, radius));
    }

    #[test]
    fn uvs_are_laid_flat_over_their_tiles() {
        let flat = unwrapped(&square(), 0).unwrap();
        // the two of the square and two for each of its two tiles
        assert_eq!(flat.triangles.len(), 6);
        let [a, b, c] = flat.triangles[0]
            .positions
            .map(|i| flat.positions[i as usize]);
        assert_eq!(
            [a, b, c],
            [[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [2.0, -1.0, 0.0]]
        );
        assert_eq!((flat.center, flat.radius), ([1.0, -0.5, 0.0], 1.0));

        let mut broken = square();
        broken.uvs = vec![[f32::NAN; 2]; 4];
        assert!(unwrapped(&broken, 0).is_none());
        broken.uvs = vec![[1e9, -1e9]; 4];
        assert!(unwrapped(&broken, 0).is_none());
        assert!(unwrapped(&square(), 7).is_none());
    }
}

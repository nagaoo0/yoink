//! a texture set as a material on a sphere

use std::f32::consts::{PI, TAU};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use image::imageops::FilterType;
use image::{ColorType, DynamicImage, ImageDecoder, ImageReader, Rgba, RgbaImage};

use super::mesh::{self, Mesh, Triangle, cross, dot, normalize};
use super::picture;
use super::render::{self, KEY, SIDE_FILL};
use super::sky::{Around, Spot};
use crate::materials::{Map, Material, Role};
use crate::packed;

const MAP_SIDE: u32 = 1024;
/// an 8k map takes hundreds of MB while it is decoded
const AT_ONCE: usize = 3;
const AROUND: u32 = 128;
const DOWN: u32 = 64;
/// keeps white paint short of blown out
const EXPOSURE: f32 = 0.85;
const ROLES: usize = Role::Specular as usize + 1;

pub struct Surface {
    /// by role
    maps: [Option<Arc<RgbaImage>>; ROLES],
    directx: bool,
    /// times the map, or instead of it where there is none. colour and glow are linear
    pub(super) base: Option<[f32; 3]>,
    pub(super) rough: Option<f32>,
    pub(super) metal: Option<f32>,
    pub(super) glow: Option<[f32; 3]>,
    /// see-through texels of the colour map are holes
    pub(super) cutout: bool,
    /// the red of a packed map is not occlusion, as in a gltf that names none
    pub(super) no_packed_ao: bool,
}

/// a sphere that wears the material. fails only when no map could be read
pub fn sphere(material: &Material) -> Result<Mesh, String> {
    let surface = load(material)?;
    let mut mesh = Mesh::new();
    let worn = mesh.add_material(mesh::Material {
        color: mesh::plain(None),
        texture: None,
        cutout: false,
        surface: Some(Arc::new(surface)),
    });
    for y in 0..=DOWN {
        for x in 0..=AROUND {
            let [across, down] = [x as f32 / AROUND as f32, y as f32 / DOWN as f32];
            // the seam is at the back
            let (a, b) = (across * TAU - PI, down * PI);
            let p = [b.sin() * a.sin(), b.cos(), b.sin() * a.cos()];
            mesh.positions.push(p);
            mesh.normals.push(p);
            // twice as far round as from pole to pole
            mesh.uvs.push([across * 2.0, down]);
        }
    }
    for y in 0..DOWN {
        for x in 0..AROUND {
            let at = y * (AROUND + 1) + x;
            let below = at + AROUND + 1;
            for corners in [[at, below, at + 1], [at + 1, below, below + 1]] {
                mesh.push(Triangle {
                    positions: corners,
                    normals: corners,
                    uvs: corners,
                    material: worn,
                });
            }
        }
    }
    mesh.done()
}

fn load(material: &Material) -> Result<Surface, String> {
    let used: Vec<&Map> = material
        .maps
        .iter()
        .filter(|map| !matches!(map.role, Role::Height | Role::Specular))
        .collect();
    let mut maps = [const { None }; ROLES];
    let mut failed = None;
    for some in used.chunks(AT_ONCE) {
        let pictures: Vec<_> = thread::scope(|scope| {
            let running: Vec<_> = some
                .iter()
                .map(|&map| scope.spawn(move || read(map)))
                .collect();
            running.into_iter().map(|one| one.join()).collect()
        });
        for (map, picture) in some.iter().zip(pictures) {
            match picture.unwrap_or_else(|_| Err("could not be read".into())) {
                Ok(picture) => maps[map.role as usize] = Some(Arc::new(picture)),
                Err(reason) => {
                    let name = map.path.file_name().unwrap_or_default().to_string_lossy();
                    failed.get_or_insert(format!("{name}: {reason}"));
                }
            }
        }
    }
    if maps.iter().all(Option::is_none) {
        return Err(failed.unwrap_or_else(|| "no map to show".into()));
    }
    let mut surface = Surface::new([]);
    surface.maps = maps;
    surface.directx = material.directx;
    Ok(surface)
}

fn read(map: &Map) -> Result<RgbaImage, String> {
    let color = matches!(map.role, Role::Color | Role::Emissive);
    let real = packed::open(&map.path).map_err(|e| e.to_string())?;
    match floats(real.path(), color) {
        Some(picture) => Ok(picture),
        None => picture::picture(real.path(), MAP_SIDE).map(|(picture, _)| picture),
    }
}

/// a float picture, which the picture module would tone map. data is taken as it is
fn floats(path: &Path, color: bool) -> Option<RgbaImage> {
    let reader = ImageReader::open(path).ok()?.with_guessed_format();
    let mut reader = reader.ok()?;
    // the child's memory limit is the limit
    reader.no_limits();
    let decoder = reader.into_decoder().ok()?;
    if !matches!(decoder.color_type(), ColorType::Rgb32F | ColorType::Rgba32F) {
        return None;
    }
    let mut picture = DynamicImage::from_decoder(decoder).ok()?;
    if picture.width().max(picture.height()) > MAP_SIDE {
        picture = picture.resize(MAP_SIDE, MAP_SIDE, FilterType::Triangle);
    }
    let picture = picture.into_rgb32f();
    let encode = |v: f32| {
        let v = if color { render::to_srgb(v) } else { v };
        (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    };
    Some(RgbaImage::from_fn(
        picture.width(),
        picture.height(),
        |x, y| {
            let [r, g, b] = picture.get_pixel(x, y).0;
            Rgba([encode(r), encode(g), encode(b), 255])
        },
    ))
}

/// which way u and v grow across a triangle
pub(super) fn axes(edges: [[f32; 3]; 2], uvs: [[f32; 2]; 3]) -> [[f32; 3]; 2] {
    let [du1, dv1] = [uvs[1][0] - uvs[0][0], uvs[1][1] - uvs[0][1]];
    let [du2, dv2] = [uvs[2][0] - uvs[0][0], uvs[2][1] - uvs[0][1]];
    let sign = (du1 * dv2 - du2 * dv1).signum();
    let [a, b] = edges;
    [
        std::array::from_fn(|k| sign * (a[k] * dv2 - b[k] * dv1)),
        std::array::from_fn(|k| sign * (b[k] * du1 - a[k] * du2)),
    ]
}

impl Surface {
    /// of maps already decoded, normals as opengl has them and no factors
    pub(super) fn new(decoded: impl IntoIterator<Item = (Role, Arc<RgbaImage>)>) -> Surface {
        let mut maps = [const { None }; ROLES];
        for (role, map) in decoded {
            maps[role as usize] = Some(map);
        }
        Surface {
            maps,
            directx: false,
            base: None,
            rough: None,
            metal: None,
            glow: None,
            cutout: false,
            no_packed_ao: false,
        }
    }

    /// how many maps were read
    pub fn count(&self) -> usize {
        self.maps.iter().flatten().count()
    }

    /// linear colour of a spot seen from `eye`, or none for a hole. `normal`, the `axes`
    /// and `eye` are in view space. lit by the studio, or by a sky if there is one
    pub(super) fn shade(
        &self,
        uv: [f32; 2],
        normal: [f32; 3],
        axes: [[f32; 3]; 2],
        eye: [f32; 3],
        around: Option<&Around>,
    ) -> Option<[f32; 3]> {
        let (spot, glow) = self.spot(uv, normal, axes)?;
        let out = match around {
            Some(around) => around.light(&spot, eye),
            None => in_studio(&spot, eye),
        };
        Some(std::array::from_fn(|k| out[k] + glow[k]))
    }

    /// what the maps say about a spot, and the light it gives off itself
    fn spot(
        &self,
        uv: [f32; 2],
        normal: [f32; 3],
        axes: [[f32; 3]; 2],
    ) -> Option<(Spot, [f32; 3])> {
        let data = |role| self.sample(role, uv, |v| f32::from(v) / 255.0);
        let color = |role| self.sample(role, uv, render::to_linear);
        if data(Role::Opacity).is_some_and(|v| v[0] < 0.5)
            || self.cutout && data(Role::Color).is_some_and(|v| v[3] < 0.5)
        {
            return None;
        }
        let [orm, rma, mra] = [Role::Orm, Role::Rma, Role::Mra].map(data);
        // the channel of orm, rma and mra
        let packed = |at: [usize; 3]| {
            orm.map(|v| v[at[0]])
                .or(rma.map(|v| v[at[1]]))
                .or(mra.map(|v| v[at[2]]))
        };
        let first = |role| data(role).map(|v| v[0]);
        let gloss = first(Role::Gloss).map(|v| 1.0 - v);
        // what the maps give and the factor, either of which may be missing
        let times = |map: Option<f32>, factor: Option<f32>, default: f32| match (map, factor) {
            (Some(map), Some(factor)) => map * factor,
            (map, factor) => map.or(factor).unwrap_or(default),
        };
        let tint = |map: Option<[f32; 4]>, factor: Option<[f32; 3]>, default: f32| {
            std::array::from_fn(|k| times(map.map(|v| v[k]), factor.map(|v| v[k]), default))
        };
        let ao = match self.no_packed_ao {
            true => first(Role::Occlusion).unwrap_or(1.0),
            // a map of its own counts for more than a packed one
            false => first(Role::Occlusion).or(packed([0, 2, 2])).unwrap_or(1.0),
        };
        let rough = first(Role::Roughness).or(gloss);
        let rough = rough.or(packed([1, 0, 1]));
        let rough = times(rough, self.rough, 0.6).max(0.05);
        let metal = times(first(Role::Metal).or(packed([2, 1, 0])), self.metal, 0.0);
        let base = tint(color(Role::Color), self.base, 0.5);
        let glow = tint(color(Role::Emissive), self.glow, 0.0);

        let normal = match data(Role::Normal) {
            Some(texel) => self.bend(normal, axes, texel),
            None => normal,
        };
        let spot = Spot {
            base,
            rough,
            metal,
            ao,
            normal,
        };
        Some((spot, glow))
    }

    /// the normal as the normal map has it
    fn bend(&self, normal: [f32; 3], [u, v]: [[f32; 3]; 2], texel: [f32; 4]) -> [f32; 3] {
        let along = dot(normal, u);
        let right = normalize(std::array::from_fn(|k| u[k] - normal[k] * along));
        let mut up = cross(normal, right);
        // v grows down the picture, also where the uvs are mirrored
        if dot(up, v) > 0.0 {
            up = up.map(|c| -c);
        }
        let [x, mut y, z, _] = texel.map(|c| c * 2.0 - 1.0);
        if self.directx {
            y = -y;
        }
        normalize(std::array::from_fn(|k| {
            x * right[k] + y * up[k] + z * normal[k]
        }))
    }

    /// between the four nearest texels, and round the edges
    fn sample(&self, role: Role, uv: [f32; 2], value: impl Fn(u8) -> f32) -> Option<[f32; 4]> {
        let map = self.maps[role as usize].as_ref()?;
        let (w, h) = map.dimensions();
        let [u, v] = uv.map(|v| v - v.floor());
        let x = u * w as f32 + w as f32 - 0.5;
        let y = v * h as f32 + h as f32 - 0.5;
        let (left, top) = (x as u32, y as u32);
        let (fx, fy) = (x.fract(), y.fract());
        let texel = |dx, dy| map.get_pixel((left + dx) % w, (top + dy) % h).0;
        let [a, b, c, d] = [texel(0, 0), texel(1, 0), texel(0, 1), texel(1, 1)];
        Some(std::array::from_fn(|k| {
            let above = value(a[k]) + (value(b[k]) - value(a[k])) * fx;
            let below = value(c[k]) + (value(d[k]) - value(c[k])) * fx;
            above + (below - above) * fy
        }))
    }
}

/// a spot under the two lights of the studio
fn in_studio(spot: &Spot, eye: [f32; 3]) -> [f32; 3] {
    let Spot {
        base,
        rough,
        metal,
        ao,
        normal,
    } = *spot;
    let facing = dot(normal, eye).clamp(1e-3, 1.0);
    let diffuse = base.map(|c| c * (1.0 - metal));
    let f0 = base.map(|c| 0.04 + (c - 0.04) * metal);
    let schlick = |cos: f32| (1.0 - cos.clamp(0.0, 1.0)).powi(5);

    // the same ambient light as other models get
    let ambient = 0.10 + 0.28 * (0.5 + 0.5 * normal[1]);
    let bounce: [f32; 3] = std::array::from_fn(|k| 2.0 * facing * normal[k] - eye[k]);
    let around = studio(bounce, rough);
    let rim = schlick(facing);
    let mut out: [f32; 3] = std::array::from_fn(|k| {
        let mirror = f0[k] + ((1.0 - rough).max(f0[k]) - f0[k]) * rim;
        (diffuse[k] * ambient + around * mirror) * ao
    });

    // the two lights, with a ggx highlight
    let a2 = rough.powi(4);
    for (light, strength) in [(KEY, 1.0), (SIDE_FILL, 0.28)] {
        let lit = dot(normal, light).max(0.0);
        if lit == 0.0 {
            continue;
        }
        let half = normalize(std::array::from_fn(|k| light[k] + eye[k]));
        let spread = dot(normal, half).max(0.0).powi(2) * (a2 - 1.0) + 1.0;
        let shadowing = 0.5
            / (lit * (facing * facing * (1.0 - a2) + a2).sqrt()
                + facing * (lit * lit * (1.0 - a2) + a2).sqrt());
        let shine = a2 / (spread * spread) * shadowing;
        let steep = schlick(dot(eye, half));
        for k in 0..3 {
            let fresnel = f0[k] + (1.0 - f0[k]) * steep;
            out[k] += (diffuse[k] + shine * fresnel) * lit * strength;
        }
    }
    out.map(|v| soften(EXPOSURE * v))
}

/// a made up studio around the sphere: sky, floor and a soft box, blurred by roughness
fn studio(towards: [f32; 3], rough: f32) -> f32 {
    const BOX: [f32; 3] = [0.64, 0.51, 0.58];
    let step = |from: f32, to: f32, v: f32| {
        let t = ((v - from) / (to - from)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let blur = 0.05 + rough;
    let sky = 0.35 + 0.55 * towards[1].max(0.0);
    let ground = 0.06 + 0.12 * (-towards[1]).max(0.0);
    let around = ground + (sky - ground) * step(-blur, blur, towards[1]);
    let wide = 0.04 + 0.5 * rough;
    let lamp = step(0.88 - wide, 0.88 + wide, dot(towards, BOX));
    around + lamp * 1.5 * (1.0 - 0.8 * rough)
}

/// brings what is brighter than the screen back under it without a hard edge
pub(super) fn soften(v: f32) -> f32 {
    const FROM: f32 = 0.7;
    if v <= FROM {
        v
    } else {
        1.0 - (1.0 - FROM) * ((FROM - v) / (1.0 - FROM)).exp()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use image::{Rgb, RgbImage, RgbaImage};

    use super::*;
    use crate::materials::{Map, Material};
    use crate::thumbs::render::{View, render};

    const SIDE: u32 = 128;
    const FLAT: [u8; 3] = [128, 128, 255];

    fn folder() -> PathBuf {
        let folder = std::env::temp_dir().join(format!("yoink-surface-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// a map of one colour
    fn map(role: Role, [r, g, b]: [u8; 3]) -> Map {
        let path = folder().join(format!("{r}-{g}-{b}.png"));
        RgbImage::from_pixel(4, 4, Rgb([r, g, b]))
            .save(&path)
            .unwrap();
        Map { role, path }
    }

    fn gray(role: Role, v: u8) -> Map {
        map(role, [v; 3])
    }

    fn missing(role: Role, name: &str) -> Map {
        let path = folder().join(name);
        Map { role, path }
    }

    fn material(maps: Vec<Map>, directx: bool) -> Material {
        Material {
            name: "test".into(),
            maps,
            directx,
        }
    }

    /// seen from the front
    fn draw_as(maps: Vec<Map>, directx: bool) -> RgbaImage {
        let mesh = sphere(&material(maps, directx)).unwrap();
        let view = View {
            yaw: 0.0,
            pitch: 0.0,
            samples: 1,
            steady: true,
            ..View::default()
        };
        render(&mesh, &view, SIDE, SIDE)
    }

    fn draw(maps: Vec<Map>) -> RgbaImage {
        draw_as(maps, false)
    }

    fn worst(a: &RgbaImage, b: &RgbaImage) -> u8 {
        let pairs = a.as_raw().iter().zip(b.as_raw());
        pairs.map(|(a, b)| a.abs_diff(*b)).max().unwrap()
    }

    fn middle(picture: &RgbaImage) -> u32 {
        let [r, g, b, _] = picture.get_pixel(SIDE / 2, SIDE / 2).0;
        u32::from(r) + u32::from(g) + u32::from(b)
    }

    #[test]
    fn a_flat_normal_map_changes_nothing() {
        let color = || map(Role::Color, [180, 90, 60]);
        let plain = draw(vec![color()]);
        for directx in [false, true] {
            let flat = draw_as(vec![color(), map(Role::Normal, FLAT)], directx);
            assert!(worst(&plain, &flat) <= 2, "{}", worst(&plain, &flat));
        }
    }

    #[test]
    fn green_points_up_for_opengl_and_down_for_directx() {
        // light comes from above
        let tilted = |directx| middle(&draw_as(vec![map(Role::Normal, [128, 210, 220])], directx));
        let flat = middle(&draw(Vec::from([map(Role::Normal, FLAT)])));
        assert!(tilted(false) > flat + 20, "{} {flat}", tilted(false));
        assert!(tilted(true) + 20 < flat, "{} {flat}", tilted(true));
    }

    #[test]
    fn red_points_right() {
        // the main light comes from the left
        let tilted = |red| middle(&draw(vec![map(Role::Normal, [red, 128, 220])]));
        let flat = middle(&draw(vec![map(Role::Normal, FLAT)]));
        assert!(tilted(46) > flat, "{} {flat}", tilted(46));
        assert!(tilted(210) + 20 < flat, "{} {flat}", tilted(210));
    }

    #[test]
    fn roughness_shows_on_metal() {
        let metal = |rough| {
            draw(vec![
                map(Role::Color, [255, 195, 85]),
                gray(Role::Metal, 255),
                gray(Role::Roughness, rough),
            ])
        };
        assert!(worst(&metal(26), &metal(255)) > 30);
    }

    #[test]
    fn gloss_is_the_opposite_of_roughness() {
        let gloss = draw(vec![gray(Role::Gloss, 204)]);
        let rough = draw(vec![gray(Role::Roughness, 51)]);
        assert!(worst(&gloss, &rough) <= 1);
    }

    #[test]
    fn packed_maps_are_read_in_their_order() {
        let [ao, rough, metal] = [120, 60, 230];
        let apart = draw(vec![
            gray(Role::Occlusion, ao),
            gray(Role::Roughness, rough),
            gray(Role::Metal, metal),
        ]);
        for packed in [
            map(Role::Orm, [ao, rough, metal]),
            map(Role::Rma, [rough, metal, ao]),
            map(Role::Mra, [metal, rough, ao]),
        ] {
            let role = packed.role;
            assert_eq!(apart, draw(vec![packed]), "{role:?}");
        }
        // a map of its own counts for more
        let packed = map(Role::Orm, [ao, 255, 0]);
        let own = vec![
            gray(Role::Roughness, rough),
            gray(Role::Metal, metal),
            packed,
        ];
        assert_eq!(apart, draw(own));
    }

    #[test]
    fn low_opacity_is_a_hole() {
        let hole = draw(vec![gray(Role::Opacity, 100)]);
        assert_eq!(hole.get_pixel(SIDE / 2, SIDE / 2), hole.get_pixel(0, 0));
    }

    #[test]
    fn float_maps_keep_data_and_encode_colour() {
        let float = |role, v: f32| {
            let path = folder().join(format!("{v}.exr"));
            let picture = image::Rgb32FImage::from_pixel(4, 4, Rgb([v; 3]));
            picture.save(&path).unwrap();
            Map { role, path }
        };
        let data = draw(vec![float(Role::Roughness, 0.2)]);
        assert_eq!(data, draw(vec![gray(Role::Roughness, 51)]));
        // linear 0.5 is 188 on screen
        let color = draw(vec![float(Role::Color, 0.5)]);
        assert_eq!(color, draw(vec![gray(Role::Color, 188)]));
    }

    #[test]
    fn a_map_that_cannot_be_read_is_left_out() {
        let color = || map(Role::Color, [180, 90, 60]);
        let with = draw(vec![color(), missing(Role::Roughness, "gone.png")]);
        assert_eq!(with, draw(vec![color()]));

        let none = material(
            vec![
                missing(Role::Color, "first.png"),
                missing(Role::Normal, "second.png"),
            ],
            false,
        );
        let reason = sphere(&none).err().unwrap();
        assert!(reason.starts_with("first.png: "), "{reason}");
    }
}

//! a 360 degree HDR picture as the light around a model

use std::f32::consts::{PI, TAU};
use std::path::Path;
use std::thread;

use image::{ColorType, DynamicImage, ImageDecoder, ImageReader};

use super::mesh::{cross, dot, normalize};
use super::surface::soften;

/// the picture is kept at most this large
const LARGEST: [usize; 2] = [1024, 512];
/// size and roughness of the blurred copies for shiny spots
const GLOSSY: [([usize; 2], f32); 5] = [
    ([256, 128], 0.0),
    ([128, 64], 0.25),
    ([64, 32], 0.45),
    ([64, 32], 0.7),
    ([32, 16], 1.0),
];
/// rays per texel of a blurred copy
const RAYS: usize = 96;
/// the average luminance a sky is brought to, which lights a grey ball like the studio does
const LIGHT: f32 = 0.45;

/// what a spot of a model is made of, colours linear and directions in view space
pub(super) struct Spot {
    pub base: [f32; 3],
    pub rough: f32,
    pub metal: f32,
    pub ao: f32,
    pub normal: [f32; 3],
}

/// a picture all round: across is the way round, down is from straight up to straight down
struct Round {
    size: [usize; 2],
    texels: Vec<[f32; 3]>,
}

pub struct Sky {
    picture: Round,
    /// by GLOSSY
    glossy: Vec<Round>,
    /// what a matte spot gets, by the way it faces
    diffuse: Round,
}

/// a sky as the camera sees it
pub(super) struct Around<'a> {
    sky: &'a Sky,
    /// right, up and back of the camera, already turned by the spin
    axes: [[f32; 3]; 3],
}

impl Sky {
    pub fn load(path: &Path) -> Result<Sky, String> {
        const UNREADABLE: &str = "the picture could not be read";
        let reader = ImageReader::open(path).and_then(ImageReader::with_guessed_format);
        let mut reader = reader.map_err(|_| UNREADABLE)?;
        // the child's memory limit is the limit
        reader.no_limits();
        let decoder = reader.into_decoder().map_err(|_| UNREADABLE)?;
        if !matches!(decoder.color_type(), ColorType::Rgb32F | ColorType::Rgba32F) {
            return Err("not an HDR picture".into());
        }
        let (w, h) = decoder.dimensions();
        if h == 0 || (f64::from(w) / f64::from(h) - 2.0).abs() > 0.06 {
            return Err("not a 360 degree picture, those are twice as wide as high".into());
        }
        let size = [w as usize, h as usize];
        let target = [size[0].min(LARGEST[0]), size[1].min(LARGEST[1])];
        let picture = match DynamicImage::from_decoder(decoder).map_err(|_| UNREADABLE)? {
            DynamicImage::ImageRgb32F(floats) => average(floats.as_raw(), 3, size, target),
            DynamicImage::ImageRgba32F(floats) => average(floats.as_raw(), 4, size, target),
            _ => return Err("not an HDR picture".into()),
        };
        Ok(Sky::prepare(picture))
    }

    fn prepare(mut picture: Round) -> Sky {
        expose(&mut picture);

        // smaller and smaller, so that few rays do not miss a small bright sun
        let mut chain = vec![picture.shrunk([256, 128])];
        while chain[chain.len() - 1].size[1] > 4 {
            let [w, h] = chain[chain.len() - 1].size;
            let next = chain[chain.len() - 1].shrunk([w / 2, h / 2]);
            chain.push(next);
        }
        let glossy = GLOSSY
            .iter()
            .map(|&(size, rough)| match rough {
                0.0 => picture.shrunk(size),
                _ => blurred(&chain, size, rough),
            })
            .collect();
        let diffuse = matte(&picture.shrunk([128, 64]));
        Sky {
            picture,
            glossy,
            diffuse,
        }
    }

    /// `axes` are right, up and back of the camera, `spin` turns the sky round the model in degrees
    pub(super) fn around(&self, axes: [[f32; 3]; 3], spin: f32) -> Around<'_> {
        let spin = if spin.is_finite() { spin } else { 0.0 };
        let (s, c) = spin.to_radians().sin_cos();
        // turning the sky one way is looking the other way round
        let axes = axes.map(|[x, y, z]| [c * x - s * z, y, s * x + c * z]);
        Around { sky: self, axes }
    }
}

impl Around<'_> {
    /// view space to the sky's
    fn world(&self, v: [f32; 3]) -> [f32; 3] {
        let [right, up, back] = self.axes;
        std::array::from_fn(|k| right[k] * v[0] + up[k] * v[1] + back[k] * v[2])
    }

    /// linear light a spot sends towards `eye`, already fitted to the screen's range
    pub(super) fn light(&self, spot: &Spot, eye: [f32; 3]) -> [f32; 3] {
        let normal = spot.normal;
        let along = dot(normal, eye);
        let facing = along.clamp(1e-3, 1.0);
        let bounce = std::array::from_fn(|k| 2.0 * along * normal[k] - eye[k]);
        let irradiance = self.sky.diffuse.look(place(self.world(normal)));
        let shine = self.sky.shine(place(self.world(bounce)), spot.rough);

        // karis' fit of how much a rough surface reflects of what is around it
        let rough = spot.rough.clamp(0.0, 1.0);
        let r = [
            1.0 - rough,
            0.0425 - 0.0275 * rough,
            1.04 - 0.572 * rough,
            0.022 * rough - 0.04,
        ];
        let steep = (r[0] * r[0]).min((-9.28 * facing).exp2()) * r[0] + r[1];
        let [scale, add] = [-1.04 * steep + r[2], 1.04 * steep + r[3]];

        std::array::from_fn(|k| {
            let f0 = 0.04 + (spot.base[k] - 0.04) * spot.metal;
            let diffuse = spot.base[k] * (1.0 - spot.metal) * irradiance[k];
            let specular = shine[k] * (f0 * scale + add).max(0.0);
            soften((diffuse + specular) * spot.ao)
        })
    }

    /// what is behind the model in the view space direction `towards`, linear and for the screen
    pub(super) fn behind(&self, towards: [f32; 3]) -> [f32; 3] {
        let towards = self.world(normalize(towards));
        self.sky.picture.look(place(towards)).map(soften)
    }
}

impl Sky {
    /// between the two blurred copies nearest in roughness
    fn shine(&self, at: [f32; 2], rough: f32) -> [f32; 3] {
        let above = GLOSSY.iter().position(|&(_, r)| r >= rough);
        let above = above.unwrap_or(GLOSSY.len() - 1).max(1);
        let [low, high] = [GLOSSY[above - 1].1, GLOSSY[above].1];
        let t = ((rough - low) / (high - low)).clamp(0.0, 1.0);
        let [a, b] = [above - 1, above].map(|i| self.glossy[i].look(at));
        std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t)
    }
}

/// where a direction is in the picture, both from 0 to 1. the middle is towards -z
fn place([x, y, z]: [f32; 3]) -> [f32; 2] {
    let across = angle(x, -z) / TAU + 0.5;
    let down = angle((x * x + z * z).sqrt(), y) / PI;
    [across, down]
}

/// atan2 to about a thousandth of a degree. every lit pixel needs several, and the real one is slow
fn angle(y: f32, x: f32) -> f32 {
    let (wide, high) = (x.abs(), y.abs());
    let t = wide.min(high) / wide.max(high).max(f32::MIN_POSITIVE);
    let s = t * t;
    // abramowitz and stegun 4.4.49
    const FIT: [f32; 8] = [
        0.002_866_225_7,
        -0.016_165_737,
        0.042_909_614,
        -0.075_289_64,
        0.106_562_64,
        -0.142_089,
        0.199_935_51,
        -0.333_331_45,
    ];
    let a = t + t * s * FIT.iter().fold(0.0, |sum, k| sum * s + k);
    let a = if high > wide { PI / 2.0 - a } else { a };
    let a = if x < 0.0 { PI - a } else { a };
    a.copysign(y)
}

/// the direction of the middle of a texel
fn towards([x, y]: [usize; 2], [w, h]: [usize; 2]) -> [f32; 3] {
    let round = ((x as f32 + 0.5) / w as f32 - 0.5) * TAU;
    let (down, up) = ((y as f32 + 0.5) / h as f32 * PI).sin_cos();
    let (right, ahead) = round.sin_cos();
    [down * right, up, -down * ahead]
}

impl Round {
    /// every texel made by `value`, rows shared out between threads
    fn make(size: [usize; 2], value: impl Fn([usize; 2]) -> [f32; 3] + Sync) -> Round {
        let [w, h] = size;
        let mut texels = vec![[0.0; 3]; w * h];
        let threads = thread::available_parallelism().map_or(1, |n| n.get());
        let rows = h.div_ceil(threads).max(1);
        thread::scope(|scope| {
            for (part, out) in texels.chunks_mut(rows * w).enumerate() {
                let value = &value;
                scope.spawn(move || {
                    for (i, texel) in out.iter_mut().enumerate() {
                        *texel = value([i % w, part * rows + i / w]);
                    }
                });
            }
        });
        Round { size, texels }
    }

    fn shrunk(&self, [w, h]: [usize; 2]) -> Round {
        let size = [w.min(self.size[0]), h.min(self.size[1])];
        average(self.texels.as_flattened(), 3, self.size, size)
    }

    /// between the four nearest texels, round the sides and held at the poles
    fn look(&self, [across, down]: [f32; 2]) -> [f32; 3] {
        let [w, h] = self.size;
        let x = across * w as f32 + w as f32 - 0.5;
        let y = (down * h as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let (left, top) = (x as usize, y as usize);
        let (fx, fy) = (x.fract(), y.fract());
        let [a, b] = [left % w, (left + 1) % w];
        let [c, d] = [top.min(h - 1), (top + 1).min(h - 1)].map(|row| row * w);
        std::array::from_fn(|k| {
            let get = |at: usize| self.texels[at][k];
            let above = get(c + a) + (get(c + b) - get(c + a)) * fx;
            let below = get(d + a) + (get(d + b) - get(d + a)) * fx;
            above + (below - above) * fy
        })
    }
}

/// block averages of `data`, a picture of `from` texels, with nonsense taken as black.
/// `to` is no larger than `from`
fn average(data: &[f32], channels: usize, from: [usize; 2], to: [usize; 2]) -> Round {
    // nan is not above 0, and an infinite value would spoil every average
    let clean = |v: f32| if v > 0.0 { v.min(1e9) } else { 0.0 };
    Round::make(to, |[x, y]| {
        let span = |at: usize, k: usize| at * from[k] / to[k]..(at + 1) * from[k] / to[k];
        let (across, down) = (span(x, 0), span(y, 1));
        let count = (across.len() * down.len()) as f32;
        let mut sum = [0.0; 3];
        for row in down {
            let start = (row * from[0] + across.start) * channels;
            let end = (row * from[0] + across.end) * channels;
            for texel in data[start..end].chunks_exact(channels) {
                for k in 0..3 {
                    sum[k] += clean(texel[k]);
                }
            }
        }
        sum.map(|v| v / count)
    })
}

/// scales the picture so that every sky gives about the same light
fn expose(picture: &mut Round) {
    let [w, h] = picture.size;
    let luminance = |c: &[f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let mut all: Vec<f32> = picture.texels.iter().map(luminance).collect();
    let at = all.len() * 99 / 100;
    let (_, &mut bright, _) = all.select_nth_unstable_by(at, f32::total_cmp);
    // a sun covers far less than a hundredth, and would darken everything else if counted whole
    let cap = if bright > 0.0 { bright } else { f32::MAX };
    let (mut capped, mut full, mut whole) = (0.0, 0.0, 0.0);
    for (y, row) in picture.texels.chunks(w).enumerate() {
        let size = ((y as f32 + 0.5) / h as f32 * PI).sin();
        capped += row.iter().map(|c| luminance(c).min(cap)).sum::<f32>() * size;
        full += row.iter().map(luminance).sum::<f32>() * size;
        whole += w as f32 * size;
    }
    // nor more than eight times brighter for it, where all but a few lamps is near black
    let scale = LIGHT * whole / capped.max(full / 8.0);
    if scale.is_finite() {
        picture
            .texels
            .iter_mut()
            .for_each(|c| *c = c.map(|v| v * scale));
    }
}

/// what a shiny surface of this roughness reflects, by the way of the reflection.
/// rays are spread like its ggx highlight and read from a copy as coarse as their spacing
fn blurred(chain: &[Round], size: [usize; 2], rough: f32) -> Round {
    let a2 = rough.powi(4);
    let texel = 2.0 * TAU / (chain[0].size[0] * chain[0].size[1]) as f32;
    // in the frame of the reflection: direction, weight and which copy
    let rays: Vec<([f32; 3], f32, usize)> = (0..RAYS)
        .filter_map(|i| {
            let first = (i as f32 + 0.5) / RAYS as f32;
            let second = (i as u32).reverse_bits() as f32 / 4_294_967_296.0;
            let cos2 = (1.0 - first) / (1.0 + (a2 - 1.0) * first);
            let (cos, sin) = (cos2.sqrt(), (1.0 - cos2).max(0.0).sqrt());
            let (s, c) = (second * TAU).sin_cos();
            let weight = 2.0 * cos2 - 1.0;
            let ray = [2.0 * cos * sin * c, 2.0 * cos * sin * s, weight];
            let spread = cos2 * (a2 - 1.0) + 1.0;
            let density = a2 / (PI * spread * spread) / 4.0;
            let covered = 1.0 / (RAYS as f32 * density);
            let level = (0.5 * (covered / texel).log2() + 1.0).max(0.0).round();
            (weight > 0.0).then_some((ray, weight, (level as usize).min(chain.len() - 1)))
        })
        .collect();
    let total: f32 = rays.iter().map(|ray| ray.1).sum();
    Round::make(size, |at| {
        let n = towards(at, size);
        let aside = if n[1].abs() < 0.99 {
            [0.0, 1.0, 0.0]
        } else {
            [1.0, 0.0, 0.0]
        };
        let right = normalize(cross(aside, n));
        let up = cross(n, right);
        let mut sum = [0.0; 3];
        for &([x, y, z], weight, level) in &rays {
            let ray = std::array::from_fn(|k| x * right[k] + y * up[k] + z * n[k]);
            let light = chain[level].look(place(ray));
            for k in 0..3 {
                sum[k] += light[k] * weight;
            }
        }
        sum.map(|v| v / total)
    })
}

/// the average of the whole sky as a matte surface facing each way takes it in
fn matte(source: &Round) -> Round {
    let [w, h] = source.size;
    // direction and share of the sphere of every texel
    let parts: Vec<([f32; 3], f32)> = (0..w * h)
        .map(|i| {
            let at = [i % w, i / w];
            let size = ((at[1] as f32 + 0.5) / h as f32 * PI).sin();
            (towards(at, source.size), size)
        })
        .collect();
    let size = [32, 16];
    Round::make(size, |at| {
        let n = towards(at, size);
        let (mut sum, mut total) = ([0.0; 3], 0.0);
        for (&(d, share), light) in parts.iter().zip(&source.texels) {
            let weight = dot(n, d).max(0.0) * share;
            total += weight;
            for k in 0..3 {
                sum[k] += light[k] * weight;
            }
        }
        sum.map(|v| v / total)
    })
}

#[cfg(test)]
mod tests {
    use image::{Rgb, Rgb32FImage};

    use super::*;

    /// the camera in front of the model
    const FRONT: [[f32; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    const EYE: [f32; 3] = [0.0, 0.0, 1.0];

    fn sky(name: &str, size: [u32; 2], value: impl Fn([f32; 3]) -> f32) -> Result<Sky, String> {
        let file = format!("yoink-{}-{name}.exr", std::process::id());
        let path = std::env::temp_dir().join(file);
        let [w, h] = size;
        let picture = Rgb32FImage::from_fn(w, h, |x, y| {
            let way = towards([x as usize, y as usize], [w as usize, h as usize]);
            Rgb([value(way); 3])
        });
        picture.save(&path).unwrap();
        let sky = Sky::load(&path);
        std::fs::remove_file(path).unwrap();
        sky
    }

    #[test]
    fn the_quick_angle_is_close_enough() {
        for i in 0..=3600 {
            let turn = (i as f32 / 1800.0 - 1.0) * PI;
            let (y, x) = turn.sin_cos();
            assert!((angle(y, x) - y.atan2(x)).abs() < 1e-5, "at {turn}");
        }
        assert_eq!(angle(0.0, 0.0), 0.0);
    }

    fn spot(metal: f32, rough: f32, normal: [f32; 3]) -> Spot {
        Spot {
            base: [0.8; 3],
            rough,
            metal,
            ao: 1.0,
            normal: normalize(normal),
        }
    }

    #[test]
    fn a_bright_upper_half_lights_what_faces_up() {
        let sky = sky("upper", [64, 32], |d| if d[1] > 0.0 { 2.0 } else { 0.1 }).unwrap();
        let around = sky.around(FRONT, 0.0);
        let light = |y| around.light(&spot(0.0, 0.8, [0.0, y, 0.3]), EYE)[0];
        assert!(
            light(1.0) > 2.0 * light(-1.0),
            "{} {}",
            light(1.0),
            light(-1.0)
        );
    }

    #[test]
    fn a_mirror_shows_a_bright_spot_until_the_sky_is_turned() {
        // a spot to the right, +x
        let sky = sky(
            "spot",
            [256, 128],
            |d| if d[0] > 0.96 { 20.0 } else { 0.05 },
        )
        .unwrap();
        // turned half way to the right, the eye bounces off towards +x
        let mirror = spot(1.0, 0.05, [1.0, 0.0, 1.0]);
        let seen = |spin| sky.around(FRONT, spin).light(&mirror, EYE)[0];
        assert!(seen(0.0) > 0.7, "{}", seen(0.0));
        assert!(seen(180.0) < 0.2, "{}", seen(180.0));
        let behind = |spin| sky.around(FRONT, spin).behind([1.0, 0.0, 0.0])[0];
        assert!(behind(0.0) > 4.0 * behind(180.0));
    }

    #[test]
    fn other_pictures_are_refused() {
        let reason = sky("square", [32, 32], |_| 1.0).err().unwrap();
        assert!(reason.starts_with("not a 360"), "{reason}");

        let file = format!("yoink-{}-flat.png", std::process::id());
        let path = std::env::temp_dir().join(file);
        image::RgbImage::new(64, 32).save(&path).unwrap();
        let reason = Sky::load(&path).err();
        std::fs::remove_file(path).unwrap();
        assert_eq!(reason.as_deref(), Some("not an HDR picture"));
    }

    #[test]
    fn a_black_sky_and_nonsense_in_it_do_no_harm() {
        let nonsense = |d: [f32; 3]| if d[0] > 0.0 { f32::NAN } else { -1.0 };
        for sky in [sky("black", [8, 4], |_| 0.0), sky("nan", [8, 4], nonsense)] {
            let around = sky.as_ref().unwrap().around(FRONT, f32::NAN);
            let light = around.light(&spot(0.5, 0.5, [0.0; 3]), EYE);
            assert!(light.iter().all(|v| v.is_finite()), "{light:?}");
        }
    }
}

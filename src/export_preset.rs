//! Export presets: what is done to the copies before they are handed over.
//! Never touches the originals, see export_stage.rs.

use std::collections::HashSet;
use std::fs;
use std::io::Cursor;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::{gif::GifDecoder, webp::WebPDecoder};
use image::imageops::FilterType;
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};

use super::{Stage, extension, model, name_of};
use crate::thumbs::picture::picture as merged_picture;

/// what a converted picture is saved as
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Png,
    Jpeg,
    Tga,
}

/// a quarter turn around X, for models that arrive lying on their side
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Turn {
    #[default]
    Keep,
    /// what pointed along Y points along Z
    YToZ,
    ZToY,
}

impl Turn {
    /// degrees around X, right-handed
    pub fn degrees(self) -> i32 {
        match self {
            Turn::Keep => 0,
            Turn::YToZ => 90,
            Turn::ZToY => -90,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preset {
    pub name: String,
    /// name of the export target, as in the menu
    pub target: String,
    /// where the files go when the target is a folder
    pub folder: PathBuf,
    /// longest side of pictures in pixels, 0 leaves them
    pub side: u32,
    pub format: Option<Format>,
    pub scale: f64,
    pub turn: Turn,
}

impl Default for Preset {
    fn default() -> Preset {
        Preset {
            name: String::new(),
            target: String::new(),
            folder: PathBuf::new(),
            side: 0,
            format: None,
            scale: 1.0,
            turn: Turn::Keep,
        }
    }
}

const PICTURES: &[&str] = &[
    "png", "jpg", "jpeg", "tga", "bmp", "gif", "webp", "dds", "tif", "tiff", "psd", "psb", "exr",
    "hdr",
];
const MODELS: &[&str] = &[
    "blend", "fbx", "obj", "gltf", "glb", "stl", "ply", "dae", "usd", "usda", "usdc", "usdz",
    "abc", "ma", "mb", "bgeo", "geo", "sc",
];
const UNREADABLE: &str = "can't be read";
/// pictures changed at once, 8k ones at 16 bit are large
const THREADS: usize = 4;

/// the scale and the degrees of turn that an import script is told
pub fn placing(preset: Option<&Preset>) -> (f64, i32) {
    preset.map_or((1.0, 0), |p| (p.scale, p.turn.degrees()))
}

/// what could not be changed as one sentence, empty when there is nothing
pub fn left(notes: &[String]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    format!("Left as is: {}", notes.join(", "))
}

/// `left` as the end of a message
pub fn after(notes: &[String]) -> String {
    let left = left(notes);
    if left.is_empty() {
        return left;
    }
    format!(". {left}")
}

/// changes the staged copies. `models` also scales and turns them, for programs whose script
/// cannot. `dependencies` also shrinks the pictures that files name. returns what was not done
pub fn apply(stage: &mut Stage, preset: &Preset, models: bool, dependencies: bool) -> Vec<String> {
    let mains: HashSet<&Path> = stage.files.iter().map(PathBuf::as_path).collect();
    let key = |path: &Path| path.to_string_lossy().to_lowercase();
    let named: HashSet<String> = stage
        .entries()
        .iter()
        .filter(|(_, copy)| !mains.contains(copy.as_path()))
        .map(|(original, _)| key(original))
        .collect();
    // each picture with the format it may become: what a model names keeps its name
    let pictures: Vec<(PathBuf, Option<Format>)> = stage
        .entries()
        .iter()
        .filter(|(_, copy)| PICTURES.contains(&extension(copy).as_str()))
        .filter(|(_, copy)| dependencies || mains.contains(copy.as_path()))
        .map(|(original, copy)| {
            let free = mains.contains(copy.as_path()) && !named.contains(&key(original));
            (copy.clone(), preset.format.filter(|_| free))
        })
        .collect();
    let chunk = pictures.len().div_ceil(THREADS).max(1);
    let done: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = pictures
            .chunks(chunk)
            .map(|some| {
                scope.spawn(move || {
                    let change = |(copy, format): &(PathBuf, Option<Format>)| {
                        // a decoder that panics costs only its own picture
                        let done = catch_unwind(|| picture(copy, preset.side, *format));
                        (
                            copy.clone(),
                            done.unwrap_or_else(|_| Err(UNREADABLE.into())),
                        )
                    };
                    some.iter().map(change).collect::<Vec<_>>()
                })
            })
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().unwrap_or_default())
            .collect()
    });
    let mut notes = Vec::new();
    let mut note = |path: &Path, why: String| {
        let text = format!("{} ({why})", name_of(path));
        if !notes.contains(&text) {
            notes.push(text);
        }
    };
    for (copy, result) in done {
        match result {
            Ok(Some(new)) => stage.changed(&copy, new),
            Ok(None) => {}
            Err(why) => note(&copy, why),
        }
    }
    if models && (preset.scale != 1.0 || preset.turn != Turn::Keep) {
        for copy in stage.files.clone() {
            if !MODELS.contains(&extension(&copy).as_str()) {
                continue;
            }
            match model::adjust(&copy, preset.scale, preset.turn) {
                Ok(()) => stage.changed(&copy, copy.clone()),
                Err(why) => note(&copy, why),
            }
        }
    }
    notes
}

/// shrinks and converts one picture. returns where it is now, or none when nothing changed
fn picture(path: &Path, side: u32, format: Option<Format>) -> Result<Option<PathBuf>, String> {
    let kind = extension(path);
    if kind == "psd" || kind == "psb" {
        let Some(format) = format else {
            return Ok(None);
        };
        let side = if side == 0 { u32::MAX } else { side };
        let (image, [width, height]) = merged_picture(path, side)?;
        // without a merged picture only the small preview is there
        if image.width().max(image.height()) < width.max(height).min(side) {
            return Err("saved without its merged picture".into());
        }
        let image = DynamicImage::ImageRgba8(image);
        let target = format.saved(&image);
        return save(path, image, target).map(Some);
    }

    let reader = ImageReader::open(path).and_then(ImageReader::with_guessed_format);
    let mut reader = reader.map_err(|_| UNREADABLE)?;
    let current = reader.format().ok_or(UNREADABLE)?;
    if animated(path, current) {
        return Ok(None);
    }
    let mut limits = Limits::default();
    limits.max_alloc = Some(2 << 30);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| UNREADABLE)?;
    let (width, height) = decoder.dimensions();
    let large = side > 0 && width.max(height) > side;
    // these hold more than the other formats can
    let format = format.filter(|_| kind != "exr" && kind != "hdr");
    if !large && format.is_none_or(|f| f.image() == current) {
        return Ok(None);
    }
    if kind == "exr" && layered(path) {
        return Err("has layers that resizing would drop".into());
    }
    // the tag that says so is not written again
    let turn = decoder.orientation().ok();
    let mut image = DynamicImage::from_decoder(decoder).map_err(|_| UNREADABLE)?;
    if let Some(turn) = turn {
        image.apply_orientation(turn);
    }
    if large {
        image = shrunk(image, side);
    }
    let target = format.map_or(current, |f| f.saved(&image));
    if !large && target == current {
        return Ok(None);
    }
    save(path, image, target).map(Some)
}

impl Format {
    fn image(self) -> ImageFormat {
        match self {
            Format::Png => ImageFormat::Png,
            Format::Jpeg => ImageFormat::Jpeg,
            Format::Tga => ImageFormat::Tga,
        }
    }

    /// what this picture is saved as: jpeg would lose what alpha holds
    fn saved(self, image: &DynamicImage) -> ImageFormat {
        let see_through =
            || image.color().has_alpha() && image.to_rgba16().pixels().any(|p| p[3] < u16::MAX);
        match self {
            Format::Jpeg if see_through() => ImageFormat::Png,
            format => format.image(),
        }
    }
}

/// more than one picture inside, such as render passes: only the first would be kept
fn layered(path: &Path) -> bool {
    exr::meta::MetaData::read_from_file(path, false).is_ok_and(|meta| {
        let more = |h: &exr::meta::header::Header| h.channels.list.len() > 4;
        meta.headers.len() > 1 || meta.headers.iter().any(more)
    })
}

fn animated(path: &Path, format: ImageFormat) -> bool {
    let Ok(file) = fs::File::open(path).map(std::io::BufReader::new) else {
        return false;
    };
    match format {
        ImageFormat::Gif => {
            GifDecoder::new(file).is_ok_and(|d| d.into_frames().take(2).count() > 1)
        }
        ImageFormat::WebP => WebPDecoder::new(file).is_ok_and(|d| d.has_animation()),
        _ => false,
    }
}

/// at most `side` on the longest side, in the same depth and channels
fn shrunk(mut image: DynamicImage, side: u32) -> DynamicImage {
    fn floats(image: &mut DynamicImage) -> Option<&mut [f32]> {
        match image {
            DynamicImage::ImageRgb32F(pixels) => Some(pixels),
            DynamicImage::ImageRgba32F(pixels) => Some(pixels),
            _ => None,
        }
    }
    // the resize cuts floats off at 0 and 1, so they go into that range and back
    let (mut low, mut high) = (0f32, 1f32);
    if let Some(values) = floats(&mut image) {
        for v in values.iter_mut() {
            if !v.is_finite() {
                *v = 0.0;
            }
            (low, high) = (low.min(*v), high.max(*v));
        }
        values
            .iter_mut()
            .for_each(|v| *v = (*v - low) / (high - low));
    }
    let mut small = image.resize(side, side, FilterType::Triangle);
    if let Some(values) = floats(&mut small) {
        values.iter_mut().for_each(|v| *v = *v * (high - low) + low);
    }
    small
}

/// writes the picture in place of the copy, under the extension of its format
fn save(path: &Path, image: DynamicImage, format: ImageFormat) -> Result<PathBuf, String> {
    use DynamicImage as Image;
    if !format.writing_enabled() {
        return Err("cannot be written".into());
    }
    let image = match (format, image) {
        (ImageFormat::Jpeg, image) if image.color().has_color() => Image::from(image.to_rgb8()),
        (ImageFormat::Jpeg, image) => Image::from(image.to_luma8()),
        (ImageFormat::Tga, Image::ImageLuma16(p)) => Image::from(Image::from(p).to_luma8()),
        (ImageFormat::Tga, Image::ImageLumaA16(p)) => Image::from(Image::from(p).to_luma_alpha8()),
        (ImageFormat::Tga, image) if image.color().has_alpha() => Image::from(image.to_rgba8()),
        (ImageFormat::Tga, image) if image.color().has_color() => Image::from(image.to_rgb8()),
        (ImageFormat::Png, Image::ImageRgb32F(p)) => Image::from(Image::from(p).to_rgb16()),
        (ImageFormat::Png, Image::ImageRgba32F(p)) => Image::from(Image::from(p).to_rgba16()),
        (_, image) => image,
    };
    let mut bytes = Cursor::new(Vec::new());
    match format {
        ImageFormat::Jpeg => {
            image.write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 95))
        }
        _ => image.write_to(&mut bytes, format),
    }
    .map_err(|_| "could not be saved in its format")?;
    let extension = extension(path);
    let new = if ImageFormat::from_extension(&extension) == Some(format) {
        path.to_path_buf()
    } else {
        path.with_extension(format.extensions_str()[0])
    };
    model::replace(&new, &bytes.into_inner())?;
    if new != path {
        let _ = fs::remove_file(path);
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::super::{make, unique};
    use super::*;
    use image::{ImageBuffer, Rgb, Rgba};

    fn folder() -> PathBuf {
        let folder = std::env::temp_dir().join(format!("yoink-test-preset-{:x}", unique()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn preset(side: u32, format: Option<Format>) -> Preset {
        Preset {
            side,
            format,
            ..Preset::default()
        }
    }

    /// 16 bit, 64 by 32, with this alpha
    fn png(path: &Path, alpha: u16) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        ImageBuffer::from_pixel(64, 32, Rgba([1000u16, 2000, 3000, alpha]))
            .save(path)
            .unwrap();
    }

    fn open(path: &Path) -> DynamicImage {
        image::open(path).unwrap()
    }

    #[test]
    fn resized_pictures_keep_their_shape_and_depth() {
        let folder = folder();
        let source = folder.join("a.png");
        png(&source, 0);
        let before = fs::read(&source).unwrap();
        let made = make(std::slice::from_ref(&source), &preset(16, None)).unwrap();
        let image = open(&made.files[0]);
        assert_eq!((image.width(), image.height()), (16, 8));
        // alpha that is nothing holds data, so the colours stay
        assert_eq!(
            image.as_rgba16().unwrap().get_pixel(3, 3).0,
            [1000, 2000, 3000, 0]
        );
        assert_eq!(made.note, "");
        assert_eq!(fs::read(&source).unwrap(), before);
        made.remove();
        assert!(!made.files[0].exists());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn formats_change_only_where_nothing_is_lost() {
        let folder = folder();
        let [solid, clear] = ["solid.png", "clear.png"].map(|n| folder.join(n));
        png(&solid, u16::MAX);
        png(&clear, 100);
        let files = [solid.clone(), clear.clone()];
        for (format, extension) in [(Format::Jpeg, "jpg"), (Format::Tga, "tga")] {
            let made = make(&files, &preset(0, Some(format))).unwrap();
            assert_eq!(super::super::extension(&made.files[0]), extension);
            assert!(!made.files[0].with_extension("png").exists());
            assert_eq!(open(&made.files[0]).width(), 64);
            if format == Format::Jpeg {
                // see-through stays png, byte for byte
                assert_eq!(name_of(&made.files[1]), "clear.png");
                assert_eq!(fs::read(&made.files[1]).unwrap(), fs::read(&clear).unwrap());
            }
            made.remove();
        }
        let made = make(&files, &preset(64, Some(Format::Png))).unwrap();
        for (copy, source) in made.files.iter().zip(&files) {
            assert_eq!(fs::read(copy).unwrap(), fs::read(source).unwrap());
        }
        made.remove();
        let made = make(&files, &preset(8, Some(Format::Jpeg))).unwrap();
        assert_eq!(name_of(&made.files[1]), "clear.png");
        assert_eq!(open(&made.files[1]).width(), 8);
        made.remove();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_a_model_names_keeps_its_name() {
        let folder = folder();
        let [model, mtl, texture] = ["m.obj", "m.mtl", "wood.png"].map(|n| folder.join(n));
        fs::write(&model, "mtllib m.mtl\nv 0 0 0\n").unwrap();
        fs::write(&mtl, "newmtl a\nmap_Kd wood.png\n").unwrap();
        png(&texture, u16::MAX);
        let files = [model, texture.clone()];
        let mut stage = Stage::make(&files).unwrap();
        let notes = apply(&mut stage, &preset(16, Some(Format::Tga)), false, true);
        assert_eq!(notes, [""; 0]);
        // the one beside the model and the picked one are both still named by it
        let beside = stage.files[0].with_file_name("wood.png");
        for copy in [&beside, &stage.files[1]] {
            assert_eq!(name_of(copy), "wood.png");
            assert_eq!(open(copy).width(), 16);
        }
        // changed copies no longer stand for their originals, the model still does
        let originals: Vec<_> = stage.entries().iter().map(|(o, _)| name_of(o)).collect();
        assert_eq!(originals, ["m.obj", "m.mtl"]);
        assert_eq!(open(&texture).width(), 64);
        stage.remove();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn float_pictures_are_only_resized() {
        let folder = folder();
        let files = ["a.hdr", "b.exr"].map(|n| folder.join(n));
        for file in &files {
            let sky = ImageBuffer::from_pixel(64, 32, Rgb([8.0f32, 0.5, 0.25]));
            DynamicImage::ImageRgb32F(sky).save(file).unwrap();
        }
        let made = make(&files, &preset(16, Some(Format::Jpeg))).unwrap();
        assert_eq!(made.note, "");
        for (copy, source) in made.files.iter().zip(&files) {
            assert_eq!(copy.file_name(), source.file_name());
            let image = open(copy).into_rgb32f();
            assert_eq!(image.dimensions(), (16, 8));
            let [r, g, b] = image.get_pixel(5, 5).0;
            assert!(
                (r - 8.0).abs() < 0.1 && (g - 0.5).abs() < 0.05,
                "{r} {g} {b}"
            );
        }
        made.remove();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn render_passes_are_not_dropped() {
        use exr::prelude::*;
        let folder = folder();
        let file = folder.join("passes.exr");
        let names = ["R", "G", "B", "Z", "N.X"];
        let channels = names.map(|n| AnyChannel::new(n, FlatSamples::F32(vec![0.5; 64 * 32])));
        Image::from_channels((64, 32), AnyChannels::sort(channels.into_iter().collect()))
            .write()
            .to_file(&file)
            .unwrap();
        let made = make(std::slice::from_ref(&file), &preset(16, None)).unwrap();
        assert!(made.note.contains("has layers"), "{}", made.note);
        assert_eq!(fs::read(&made.files[0]).unwrap(), fs::read(&file).unwrap());
        made.remove();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn what_cannot_be_done_stays_and_is_named() {
        let folder = folder();
        let [dds, gif, broken, blend] =
            ["a.dds", "b.gif", "c.png", "d.blend"].map(|n| folder.join(n));
        // an 8 by 8 dxt1 picture
        let mut bytes = b"DDS ".to_vec();
        for word in [124, 0x1007, 8, 8, 32, 0, 0] {
            bytes.extend(u32::to_le_bytes(word));
        }
        bytes.resize(76, 0);
        bytes.extend([32, 4].into_iter().flat_map(u32::to_le_bytes));
        bytes.extend(b"DXT1");
        bytes.resize(108, 0);
        bytes.extend(u32::to_le_bytes(0x1000));
        bytes.resize(128 + 32, 0);
        fs::write(&dds, bytes).unwrap();
        let mut frames = Vec::new();
        image::codecs::gif::GifEncoder::new(&mut frames)
            .encode_frames([0, 255].map(|v| {
                image::Frame::new(image::RgbaImage::from_pixel(8, 8, Rgba([v, v, v, 255])))
            }))
            .unwrap();
        fs::write(&gif, &frames).unwrap();
        fs::write(&broken, "not a picture").unwrap();
        fs::write(&blend, "BLENDER").unwrap();
        let files = [dds, gif, broken, blend];
        let mut small = preset(4, None);
        small.scale = 0.01;
        let made = make(&files, &small).unwrap();
        assert_eq!(
            made.note,
            "Left as is: a.dds (cannot be written), c.png (can't be read), \
             d.blend (scale and turn need another format)"
        );
        for (copy, source) in made.files.iter().zip(&files) {
            assert_eq!(fs::read(copy).unwrap(), fs::read(source).unwrap());
        }
        made.remove();
        let made = make(&files[..1], &preset(4, Some(Format::Png))).unwrap();
        assert_eq!(name_of(&made.files[0]), "a.png");
        assert_eq!(open(&made.files[0]).width(), 4);
        made.remove();
        fs::remove_dir_all(folder).unwrap();
    }
}

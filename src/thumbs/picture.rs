//! thumbnails of image files

use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::error::ImageError;
use image::imageops::FilterType;
use image::{
    DynamicImage, ImageBuffer, ImageDecoder, ImageFormat, ImageReader, RgbaImage, imageops,
};

use super::SIDE;

const UNREADABLE: &str = "the file ends too early or can't be read";

pub fn thumbnail(path: &Path) -> Result<RgbaImage, String> {
    read(path, SIDE)
}

/// the picture at most `side` on its longest side, and how large the file says it is
pub fn picture(path: &Path, side: u32) -> Result<(RgbaImage, [u32; 2]), String> {
    let image = read(path, side)?;
    let drawn = [image.width(), image.height()];
    let [mut w, mut h] = original(path).unwrap_or(drawn);
    // turned by the camera's orientation tag
    if (w > h) != (drawn[0] > drawn[1]) {
        std::mem::swap(&mut w, &mut h);
    }
    Ok((image, [w, h]))
}

/// width and height from the header alone. none for an svg, which has no pixels of its own
pub(super) fn original(path: &Path) -> Option<[u32; 2]> {
    let mut head = [0; 22];
    let psd = fs::File::open(path).and_then(|mut f| f.read_exact(&mut head));
    if psd.is_ok() && head.starts_with(b"8BPS") {
        let number =
            |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().unwrap_or_default());
        return Some([number(18), number(14)]);
    }
    let reader = ImageReader::open(path).and_then(ImageReader::with_guessed_format);
    let (w, h) = reader.ok()?.into_dimensions().ok()?;
    Some([w, h])
}

fn read(path: &Path, side: u32) -> Result<RgbaImage, String> {
    let extension = super::extension(&path.to_string_lossy());
    let mut head = Vec::new();
    fs::File::open(path)
        .and_then(|f| f.take(64).read_to_end(&mut head))
        .map_err(|_| UNREADABLE)?;
    // the content counts, the extension only when the content says nothing
    if head.starts_with(b"8BPS") {
        let file = fs::File::open(path).map_err(|_| UNREADABLE)?;
        let length = file.metadata().map_err(|_| UNREADABLE)?.len();
        return psd(&mut BufReader::new(file), length, side);
    }
    if image::guess_format(&head).is_err() {
        match extension.as_str() {
            "psd" | "psb" => return Err("not a PSD file".into()),
            "svg" => return svg(path, side),
            _ => {}
        }
    }
    raster(path, side)
}

fn raster(path: &Path, side: u32) -> Result<RgbaImage, String> {
    let reader = ImageReader::open(path).and_then(ImageReader::with_guessed_format);
    let mut reader = reader.map_err(|_| UNREADABLE)?;
    let format = reader.format();
    // the child's memory limit is the limit
    reader.no_limits();
    let reason = |e| reason(e, format);
    let mut decoder = reader.into_decoder().map_err(reason)?;
    let turn = decoder.orientation().ok();
    let image = DynamicImage::from_decoder(decoder).map_err(reason)?;
    let small = match image {
        DynamicImage::ImageRgb32F(_) | DynamicImage::ImageRgba32F(_) => tone_map(image, side),
        _ => shrink(image.into_rgba8(), side),
    };
    let mut small = DynamicImage::ImageRgba8(small);
    if let Some(turn) = turn {
        small.apply_orientation(turn);
    }
    Ok(small.into_rgba8())
}

fn reason(error: ImageError, format: Option<ImageFormat>) -> String {
    let format = format.map_or("picture".into(), |f| {
        format!("{f:?}").to_uppercase().replace("OPENEXR", "EXR")
    });
    match error {
        ImageError::Unsupported(_) => format!("a kind of {format} file that can't be read"),
        ImageError::Limits(_) => "too large to read".into(),
        ImageError::IoError(e) if e.kind() == io::ErrorKind::UnexpectedEof => UNREADABLE.into(),
        _ => format!("damaged, or not a {format} file"),
    }
}

/// filtered down to at most `side`, weighting colours by how opaque they are
fn shrink(mut image: RgbaImage, side: u32) -> RgbaImage {
    // alpha that is nothing everywhere holds data, not transparency
    if image.pixels().all(|p| p[3] == 0) {
        image.pixels_mut().for_each(|p| p[3] = 255);
    }
    let (w, h) = image.dimensions();
    if w.max(h) <= side {
        return image;
    }
    let (w, h) = fitted(w, h, side);
    let see_through = image.pixels().any(|p| p[3] < 255);
    if see_through {
        for p in image.pixels_mut() {
            let a = u32::from(p[3]);
            for c in &mut p.0[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
    // not imageops::thumbnail, which leaves specks on soft edges at ratios below two
    let mut small = imageops::resize(&image, w, h, FilterType::Triangle);
    if see_through {
        for p in small.pixels_mut() {
            let a = u32::from(p[3]);
            for c in &mut p.0[..3] {
                *c = (u32::from(*c) * 255 + a / 2)
                    .checked_div(a)
                    .unwrap_or(0)
                    .min(255) as u8;
            }
        }
    }
    small
}

fn fitted(w: u32, h: u32, side: u32) -> (u32, u32) {
    let scale = f64::from(side) / f64::from(w.max(h));
    let fit = |v: u32| ((f64::from(v) * scale.min(1.0)).round() as u32).max(1);
    (fit(w), fit(h))
}

fn srgb(linear: f32) -> u8 {
    let v = linear.clamp(0.0, 1.0);
    let v = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (v * 255.0 + 0.5) as u8
}

/// linear light to the screen, exposed so that all but the brightest hundredth fits
fn tone_map(mut image: DynamicImage, side: u32) -> RgbaImage {
    let finite = |v: &mut f32| {
        if !v.is_finite() {
            *v = 0.0;
        }
    };
    match &mut image {
        DynamicImage::ImageRgb32F(floats) => floats.iter_mut().for_each(finite),
        DynamicImage::ImageRgba32F(floats) => floats.iter_mut().for_each(finite),
        _ => {}
    }
    // shrunk before anything copies it: a 19k sky is gigabytes as it is
    if image.width().max(image.height()) > side {
        // resize cuts floats off at 1, and the exposure below makes up for any scale
        match &mut image {
            DynamicImage::ImageRgb32F(floats) => under_one(floats),
            DynamicImage::ImageRgba32F(floats) => under_one(floats),
            _ => {}
        }
        image = image.resize(side, side, FilterType::Triangle);
    }
    let image = image.into_rgba32f();
    let mut peaks: Vec<f32> = image.pixels().map(|p| p[0].max(p[1]).max(p[2])).collect();
    let at = peaks.len() * 99 / 100;
    let (_, &mut high, _) = peaks.select_nth_unstable_by(at, f32::total_cmp);
    let exposure = if high > 0.0 { 1.0 / high } else { 1.0 };
    let opaque = image.pixels().all(|p| p[3] <= 0.0);
    RgbaImage::from_fn(image.width(), image.height(), |x, y| {
        let [r, g, b, a] = image.get_pixel(x, y).0;
        let a = if opaque { 1.0 } else { a.clamp(0.0, 1.0) };
        // exr colours come already multiplied by their alpha
        let e = if !opaque && a > 0.0 {
            exposure / a
        } else {
            exposure
        };
        image::Rgba([
            srgb(r * e),
            srgb(g * e),
            srgb(b * e),
            (a * 255.0 + 0.5) as u8,
        ])
    })
}

/// scales the colours, not the alpha, until the largest is at most 1
fn under_one<P: image::Pixel<Subpixel = f32>>(floats: &mut ImageBuffer<P, Vec<f32>>) {
    let colours = |p: &P| p.channels()[..3].iter().copied().fold(0.0, f32::max);
    let largest = floats.pixels().map(colours).fold(0.0, f32::max);
    if largest > 1.0 {
        for pixel in floats.pixels_mut() {
            pixel.channels_mut()[..3]
                .iter_mut()
                .for_each(|c| *c /= largest);
        }
    }
}

fn svg(path: &Path, side: u32) -> Result<RgbaImage, String> {
    let bytes = fs::read(path).map_err(|_| UNREADABLE)?;
    let options = rune::SvgRasterOptions::new(side);
    let drawn = rune::svg_rgba_with_options(&bytes, &options);
    drawn
        .ok()
        .and_then(|(w, h, rgba)| RgbaImage::from_raw(w, h, rgba))
        .ok_or_else(|| "an SVG that can't be drawn".into())
}

/// png when something shows through, jpeg otherwise
pub(super) fn encode(image: RgbaImage) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let written = if image.pixels().any(|p| p[3] < 255) {
        image.write_to(&mut io::Cursor::new(&mut bytes), ImageFormat::Png)
    } else {
        let opaque = DynamicImage::ImageRgba8(image).into_rgb8();
        opaque.write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, 85))
    };
    written.map_err(|_| "the thumbnail could not be saved")?;
    Ok(bytes)
}

/// a cached picture at the size it is shown, and whether something shows through
pub(super) fn decode(bytes: &[u8], side: u32) -> Result<(RgbaImage, bool), String> {
    let image = image::load_from_memory(bytes).map_err(|_| "the cached picture is damaged")?;
    let see_through = image.color().has_alpha();
    Ok((shrink(image.into_rgba8(), side), see_through))
}

// psd and psb, following adobe's file format description. only the merged picture
// that photoshop keeps after the layers is read, row by row, shrinking as it goes

struct Psd<'a, R> {
    file: &'a mut R,
    length: u64,
    /// psb has longer lengths
    big: bool,
}

impl<R: Read + Seek> Psd<'_, R> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut out = [0; N];
        self.file.read_exact(&mut out).map_err(|_| UNREADABLE)?;
        Ok(out)
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_be_bytes(self.bytes()?))
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.bytes()?))
    }

    /// a length that is 64 bits wide in psb
    fn long(&mut self) -> Result<u64, String> {
        if self.big {
            Ok(u64::from_be_bytes(self.bytes()?))
        } else {
            self.u32().map(u64::from)
        }
    }

    fn at(&mut self) -> Result<u64, String> {
        self.file.stream_position().map_err(|_| UNREADABLE.into())
    }

    fn go(&mut self, to: u64) -> Result<(), String> {
        if to > self.length {
            return Err(UNREADABLE.into());
        }
        let to = SeekFrom::Start(to);
        self.file.seek(to).map_err(|_| UNREADABLE)?;
        Ok(())
    }

    /// where a block of this many bytes from here ends
    fn end(&mut self, length: u64) -> Result<u64, String> {
        Ok(self.at()?.saturating_add(length))
    }

    fn read(&mut self, length: u64) -> Result<Vec<u8>, String> {
        if length > self.length {
            return Err(UNREADABLE.into());
        }
        let mut out = vec![0; length as usize];
        self.file.read_exact(&mut out).map_err(|_| UNREADABLE)?;
        Ok(out)
    }

    /// whether the merged picture is real, and the small jpeg kept next to it
    fn resources(&mut self) -> Result<(bool, Option<Vec<u8>>), String> {
        let length = u64::from(self.u32()?);
        let end = self.end(length)?;
        let (mut merged, mut small) = (true, None);
        while self.at()? + 12 <= end {
            if &self.bytes::<4>()? != b"8BIM" {
                break;
            }
            let id = self.u16()?;
            // a pascal name, padded to an even length together with its length byte
            let name = u64::from(self.bytes::<1>()?[0]);
            let skip = self.end(name | 1)?;
            self.go(skip)?;
            let size = u64::from(self.u32()?);
            let next = self.end(size + size % 2)?;
            match id {
                // version info: a u32 and then "has real merged data"
                1057 if size >= 5 => merged = self.bytes::<5>()?[4] != 0,
                // thumbnail: 28 bytes of header, then a jpeg
                1036 if size > 28 => small = Some(self.read(size)?.split_off(28)),
                _ => {}
            }
            self.go(next)?;
        }
        self.go(end)?;
        Ok((merged, small))
    }

    /// whether the first extra channel is the picture's transparency,
    /// rather than a mask the artist saved
    fn layers(&mut self) -> Result<bool, String> {
        let length = self.long()?;
        let end = self.end(length)?;
        let mut see_through = false;
        if length > 0 {
            let info = self.long()?;
            let after = self.end(info)?;
            // a negative layer count says so
            if info >= 2 {
                see_through = (self.u16()? as i16) < 0;
            }
            self.go(after)?;
            // the global mask, then tagged blocks, where 16 and 32 bit files keep theirs
            if self.at()? + 4 <= end {
                let mask = u64::from(self.u32()?);
                let after = self.end(mask)?;
                self.go(after)?;
            }
            while self.at()? + 12 <= end {
                let signature = self.bytes::<4>()?;
                if &signature != b"8BIM" && &signature != b"8B64" {
                    // some writers pad blocks, others do not
                    let back = self.at()? - 3;
                    self.go(back)?;
                    continue;
                }
                let key = self.bytes::<4>()?;
                let wide = matches!(&key, b"Lr16" | b"Lr32" | b"Layr" | b"LMsk" | b"Alph")
                    || matches!(&key, b"Mtrn" | b"Mt16" | b"Mt32" | b"lnk2" | b"FMsk");
                let size = if wide {
                    self.long()?
                } else {
                    self.u32()?.into()
                };
                let next = self.end(size)?;
                match &key {
                    b"Mtrn" | b"Mt16" | b"Mt32" => see_through = true,
                    b"Lr16" | b"Lr32" if size >= 2 => see_through |= (self.u16()? as i16) < 0,
                    _ => {}
                }
                self.go(next.min(end))?;
            }
        }
        self.go(end)?;
        Ok(see_through)
    }
}

fn unpack(packed: &[u8], out: &mut [u8]) -> Result<(), String> {
    let (mut from, mut to) = (0, 0);
    let damaged = || "damaged, or not a PSD file".to_owned();
    while to < out.len() {
        let n = *packed.get(from).ok_or_else(damaged)? as i8;
        from += 1;
        if n >= 0 {
            let n = n as usize + 1;
            let run = packed.get(from..from + n).ok_or_else(damaged)?;
            out.get_mut(to..to + n)
                .ok_or_else(damaged)?
                .copy_from_slice(run);
            from += n;
            to += n;
        } else if n != -128 {
            let n = 1 - n as isize;
            let byte = *packed.get(from).ok_or_else(damaged)?;
            out.get_mut(to..to + n as usize)
                .ok_or_else(damaged)?
                .fill(byte);
            from += 1;
            to += n as usize;
        }
    }
    Ok(())
}

/// lab as psd stores it, each 0 to 1, to linear srgb
fn lab([l, a, b]: [f32; 3]) -> [f32; 3] {
    let y = (l * 100.0 + 16.0) / 116.0;
    let x = y + (a * 255.0 - 128.0) / 500.0;
    let z = y - (b * 255.0 - 128.0) / 200.0;
    let cube = |t: f32| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (t - 4.0 / 29.0) * (108.0 / 841.0)
        }
    };
    // photoshop's white point is d50
    let (x, y, z) = (0.9642 * cube(x), cube(y), 0.8249 * cube(z));
    [
        3.1339 * x - 1.6169 * y - 0.4906 * z,
        -0.9788 * x + 1.9161 * y + 0.0335 * z,
        0.0719 * x - 0.2290 * y + 1.4052 * z,
    ]
}

fn psd<R: Read + Seek>(file: &mut R, length: u64, side: u32) -> Result<RgbaImage, String> {
    let mut psd = Psd {
        file,
        length,
        big: false,
    };
    if &psd.bytes::<4>()? != b"8BPS" {
        return Err("not a PSD file".into());
    }
    psd.big = match psd.u16()? {
        1 => false,
        2 => true,
        _ => return Err("not a PSD file".into()),
    };
    psd.bytes::<6>()?;
    let channels = usize::from(psd.u16()?);
    let (height, width) = (psd.u32()?, psd.u32()?);
    let (depth, mode) = (psd.u16()?, psd.u16()?);
    let limit = 1..=300_000;
    if !limit.contains(&width) || !limit.contains(&height) || channels > 56 {
        return Err("damaged, or not a PSD file".into());
    }
    // how the colour channels are shown. multichannel holds inks without saying which,
    // so their number has to do
    let shown = match (mode, channels) {
        (7, 1 | 2) => 1,
        (7, 3) => 3,
        (7, _) => 4,
        _ => mode,
    };
    // bitmap, grayscale, indexed, rgb, cmyk, duotone, lab
    let colors = match shown {
        0 | 1 | 2 | 8 => 1,
        3 | 9 => 3,
        4 => 4,
        _ => return Err("a PSD colour mode that can't be shown".into()),
    };
    if !matches!((mode, depth), (0, 1) | (1..=9, 8 | 16 | 32)) || channels < colors {
        return Err("a kind of PSD file that can't be read".into());
    }

    let palette_length = u64::from(psd.u32()?);
    let palette = psd.read(palette_length)?;
    if mode == 2 && palette.len() < 768 {
        return Err("damaged, or not a PSD file".into());
    }
    let (merged, small) = psd.resources()?;
    if !merged {
        // the merged picture is blank in this case
        let small = small.and_then(|jpeg| image::load_from_memory(&jpeg).ok());
        return small
            .map(|image| image.into_rgba8())
            .ok_or_else(|| "saved without a preview picture".into());
    }
    let see_through = psd.layers()? && channels > colors && mode != 7;
    let used = colors + usize::from(see_through);

    let rle = match psd.u16()? {
        0 => false,
        1 => true,
        _ => return Err("compressed in an unsupported way".into()),
    };
    let stride = (width as usize * usize::from(depth)).div_ceil(8);
    let rows = channels * height as usize;
    let counts: Vec<u32> = if rle {
        let wide = if psd.big { 4 } else { 2 };
        let table = psd.read(rows as u64 * wide as u64)?;
        table
            .chunks_exact(wide)
            .map(|c| c.iter().fold(0, |n, &b| n << 8 | u32::from(b)))
            .collect()
    } else {
        Vec::new()
    };

    let (w, h) = fitted(width, height, side);
    let across: Vec<usize> = (0..u64::from(width))
        .map(|x| (x * u64::from(w) / u64::from(width)) as usize)
        .collect();
    // one plane per colour, sums of the source samples that land on each pixel
    let planes = if mode == 2 { 3 } else { used };
    let area = w as usize * h as usize;
    let mut sums = vec![vec![0f32; area]; planes];
    let mut counted = vec![0f32; area];
    let mut row = vec![0; stride];
    let mut samples = vec![0f32; width as usize];
    for channel in 0..used {
        for y in 0..height as usize {
            if rle {
                let count = u64::from(counts[channel * height as usize + y]);
                unpack(&psd.read(count)?, &mut row)?;
            } else {
                psd.file.read_exact(&mut row).map_err(|_| UNREADABLE)?;
            }
            for (x, sample) in samples.iter_mut().enumerate() {
                *sample = match depth {
                    8 => f32::from(row[x]) / 255.0,
                    16 => f32::from(u16::from_be_bytes([row[2 * x], row[2 * x + 1]])) / 65535.0,
                    32 => {
                        let v = f32::from_be_bytes(row[4 * x..4 * x + 4].try_into().unwrap());
                        if v.is_finite() { v } else { 0.0 }
                    }
                    // one bit, set means black
                    _ => f32::from(row[x / 8] >> (7 - x % 8) & 1 ^ 1),
                };
            }
            let start = y * h as usize / height as usize * w as usize;
            for (&sample, &x) in samples.iter().zip(&across) {
                let at = start + x;
                if channel == 0 {
                    counted[at] += 1.0;
                }
                if mode == 2 {
                    let index = (sample * 255.0).round() as usize;
                    for (c, plane) in sums.iter_mut().enumerate() {
                        plane[at] += f32::from(palette[c * 256 + index]) / 255.0;
                    }
                } else {
                    sums[channel][at] += sample;
                }
            }
        }
    }

    Ok(RgbaImage::from_fn(w, h, |x, y| {
        let at = (y * w + x) as usize;
        let n = counted[at].max(1.0);
        let alpha = if see_through {
            (sums[colors][at] / n).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let value = |c: usize| {
            let v = sums[c][at] / n;
            // where it is see-through, the merged colours are mixed with white
            if see_through && alpha > 0.0 {
                (v - (1.0 - alpha)) / alpha
            } else {
                v
            }
        };
        let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        let color = |v: f32| if depth == 32 { srgb(v) } else { byte(v) };
        let [r, g, b] = match shown {
            // cmyk is stored upside down: 1 is no ink
            4 => [0, 1, 2].map(|c| color(value(c) * value(3))),
            2 | 3 => [0, 1, 2].map(|c| color(value(c))),
            9 => lab([value(0), value(1), value(2)]).map(srgb),
            _ => [color(value(0)); 3],
        };
        image::Rgba([r, g, b, byte(alpha)])
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_keep_apart_when_a_float_picture_is_shrunk() {
        let halves = image::Rgb32FImage::from_fn(64, 16, |x, _| {
            image::Rgb([if x < 32 { 2.0 } else { 8.0 }; 3])
        });
        let small = tone_map(DynamicImage::ImageRgb32F(halves), 16);
        let [left, right] = [small.get_pixel(2, 2)[0], small.get_pixel(13, 2)[0]];
        assert!(left + 50 < right, "{left} {right}");
    }

    /// a psd of 4 by 2 pixels; `planes` holds the channels one after another
    fn build(
        big: bool,
        channels: u16,
        depth: u16,
        mode: u16,
        see_through: bool,
        rle: bool,
        planes: &[u8],
    ) -> Vec<u8> {
        let long = |out: &mut Vec<u8>, v: u32| {
            if big {
                out.extend([0; 4]);
            }
            out.extend(v.to_be_bytes());
        };
        let mut out = b"8BPS".to_vec();
        out.extend((1 + u16::from(big)).to_be_bytes());
        out.extend([0; 6]);
        out.extend(channels.to_be_bytes());
        out.extend(2u32.to_be_bytes());
        out.extend(4u32.to_be_bytes());
        out.extend(depth.to_be_bytes());
        out.extend(mode.to_be_bytes());
        if mode == 2 {
            out.extend(768u32.to_be_bytes());
            let mut palette = [0u8; 768];
            // colour 1 is orange
            (palette[1], palette[257], palette[513]) = (250, 120, 10);
            out.extend(palette);
        } else {
            out.extend([0; 4]);
        }
        out.extend([0; 4]);
        if see_through {
            let section = 2 + if big { 8 } else { 4 };
            long(&mut out, section);
            long(&mut out, 2);
            out.extend((-1i16).to_be_bytes());
        } else {
            long(&mut out, 0);
        }
        out.extend(u16::from(rle).to_be_bytes());
        if rle {
            let stride = planes.len() / usize::from(channels) / 2;
            let rows: Vec<&[u8]> = planes.chunks(stride).collect();
            for _ in &rows {
                if big {
                    out.extend([0; 2]);
                }
                out.extend((stride as u16 + 1).to_be_bytes());
            }
            for row in rows {
                out.push(stride as u8 - 1);
                out.extend(row);
            }
        } else {
            out.extend(planes);
        }
        out
    }

    fn pixel(psd_file: Vec<u8>) -> [u8; 4] {
        let length = psd_file.len() as u64;
        let image = psd(&mut io::Cursor::new(psd_file), length, SIDE).unwrap();
        assert_eq!(image.dimensions(), (4, 2));
        image.get_pixel(0, 0).0
    }

    fn planes(values: &[u8]) -> Vec<u8> {
        values.iter().flat_map(|&v| [v; 8]).collect()
    }

    #[test]
    fn psd_colour_modes_and_depths() {
        let rgb = planes(&[10, 20, 30]);
        for big in [false, true] {
            for rle in [false, true] {
                let file = build(big, 3, 8, 3, false, rle, &rgb);
                assert_eq!(pixel(file), [10, 20, 30, 255], "{big} {rle}");
            }
        }
        assert_eq!(
            pixel(build(false, 1, 8, 1, false, false, &planes(&[77]))),
            [77, 77, 77, 255]
        );
        // no cyan, full magenta, no yellow, no black
        let cmyk = planes(&[255, 0, 255, 255]);
        assert_eq!(
            pixel(build(false, 4, 8, 4, false, true, &cmyk)),
            [255, 0, 255, 255]
        );
        assert_eq!(
            pixel(build(false, 1, 8, 2, false, false, &planes(&[1]))),
            [250, 120, 10, 255]
        );
        let half = [0x80, 0].repeat(8 * 3);
        assert_eq!(
            pixel(build(false, 3, 16, 3, false, true, &half)),
            [128, 128, 128, 255]
        );
        let linear = 0.5f32.to_be_bytes().repeat(8 * 3);
        assert_eq!(
            pixel(build(false, 3, 32, 3, false, false, &linear)),
            [188, 188, 188, 255]
        );
    }

    #[test]
    fn psd_extra_channel_is_transparency_only_when_the_layers_say_so() {
        // red at half opacity, mixed with white as photoshop stores it
        let rgba = planes(&[255, 127, 127, 128]);
        assert_eq!(
            pixel(build(false, 4, 8, 3, true, false, &rgba)),
            [255, 0, 0, 128]
        );
        // a saved selection
        assert_eq!(
            pixel(build(false, 4, 8, 3, false, false, &rgba)),
            [255, 127, 127, 255]
        );
    }

    #[test]
    fn psd_multichannel_and_lab() {
        let one = build(false, 1, 8, 7, false, true, &planes(&[90]));
        assert_eq!(pixel(one), [90, 90, 90, 255]);
        let three = build(false, 3, 8, 7, false, false, &planes(&[10, 20, 30]));
        assert_eq!(pixel(three), [10, 20, 30, 255]);
        let four = build(false, 4, 8, 7, false, false, &planes(&[255, 0, 255, 255]));
        assert_eq!(pixel(four), [255, 0, 255, 255]);
        // lightness 100 and no colour is white
        let white = build(false, 3, 8, 9, false, false, &planes(&[255, 128, 128]));
        assert!(pixel(white).iter().all(|&v| v >= 254));
    }

    #[test]
    fn shrinking_keeps_a_soft_edge_smooth() {
        let ramp = RgbaImage::from_fn(146, 1, |x, _| {
            let v = 255 - (x * 255 / 145) as u8;
            image::Rgba([v, v, v, 255])
        });
        let small = shrink(ramp, 128);
        let values: Vec<u8> = small.pixels().map(|p| p[0]).collect();
        assert!(values.windows(2).all(|w| w[1] <= w[0]), "{values:?}");
    }

    #[test]
    fn a_cut_off_psd_is_an_error() {
        let mut file = build(false, 3, 8, 3, false, true, &planes(&[1, 2, 3]));
        file.truncate(file.len() - 4);
        let length = file.len() as u64;
        assert!(psd(&mut io::Cursor::new(file), length, SIDE).is_err());
    }

    #[test]
    fn see_through_pixels_do_not_darken_the_edges() {
        let image = RgbaImage::from_fn(2, 1, |x, _| {
            image::Rgba(if x == 0 {
                [200, 0, 0, 255]
            } else {
                [0, 0, 0, 0]
            })
        });
        // not 100, which averaging with the hidden black would give
        assert_eq!(shrink(image, 1).get_pixel(0, 0).0, [199, 0, 0, 128]);
    }
}

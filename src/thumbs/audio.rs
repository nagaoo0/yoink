//! waveform pictures

use std::fs::File;
use std::path::Path;

use image::{Rgba, RgbaImage};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Timestamp;

use super::SIDE;

/// points along the waveform
const POINTS: usize = 96;
/// files longer than this are sampled in one window per point
const LONG_SECONDS: u64 = 12;
const WINDOW: usize = 2048;
/// packets dropped after a seek: mp3 frames lean on the ones before and come out silent
const WARM_UP: usize = 4;
/// frames per level when a whole file is decoded
const BLOCK: usize = 64;

#[derive(Clone, Copy, Default)]
struct Level {
    peak: f32,
    /// mean of the squares
    power: f32,
}

struct Audio {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track: u32,
    /// length in the track's time units, and in seconds
    length: Option<(u64, u64)>,
    rate: Option<u32>,
    samples: Vec<f32>,
}

pub fn thumbnail(path: &Path) -> Result<RgbaImage, String> {
    let mut audio = open(path)?;
    let mut levels = Vec::new();
    if let Some((units, seconds)) = audio.length
        && seconds > LONG_SECONDS
    {
        levels = audio.windows(units);
        if levels.is_empty() {
            // seeking failed, or the file is shorter than it says
            audio = open(path)?;
        }
    }
    if levels.is_empty() {
        while let Some(channels) = audio.decode() {
            levels.extend(audio.samples.chunks(BLOCK * channels).map(level));
        }
    }
    if levels.is_empty() {
        return Err("no sound in the file".into());
    }
    Ok(draw(&heights(&levels)))
}

/// the whole file as rate, channels and samples, without the packets that are damaged
pub fn samples(path: &Path, most: usize) -> Result<(u32, u16, Vec<f32>), String> {
    let mut audio = open(path)?;
    let rate = audio.rate.ok_or("no sound in the file")?;
    let (mut all, mut channels) = (Vec::new(), 0);
    while let Some(n) = audio.decode() {
        if channels != 0 && channels != n {
            return Err("the channel count changes halfway".into());
        }
        channels = n;
        if all.len() + audio.samples.len() > most {
            return Err("too long to play".into());
        }
        all.extend_from_slice(&audio.samples);
    }
    Ok((rate, channels as u16, all))
}

fn open(path: &Path) -> Result<Audio, String> {
    let file = File::open(path).map_err(|_| "cannot open the file")?;
    if file.metadata().is_ok_and(|m| m.len() == 0) {
        return Err("empty file".into());
    }
    let stream = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| match e {
            Error::Unsupported(_) => "unsupported audio format",
            _ => "damaged audio file",
        })?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or("no sound in the file")?;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or("no sound in the file")?;
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|_| "compressed in an unsupported way")?;
    let length = match (track.duration, track.num_frames, params.sample_rate) {
        (Some(units), Some(frames), Some(rate)) if rate > 0 => {
            Some((units.get(), frames / u64::from(rate)))
        }
        _ => None,
    };
    Ok(Audio {
        track: track.id,
        decoder,
        length,
        rate: params.sample_rate,
        format,
        samples: Vec::new(),
    })
}

impl Audio {
    /// decodes the next packet into `samples` and returns the channel count
    fn decode(&mut self) -> Option<usize> {
        loop {
            // a cut off file ends in a read error, keep what came before it
            let packet = self.format.next_packet().ok()??;
            if packet.track_id != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(buffer) if buffer.frames() > 0 => {
                    let channels = buffer.num_planes();
                    buffer.copy_to_vec_interleaved(&mut self.samples);
                    return Some(channels);
                }
                // a bad packet, common right after a seek in mp3
                Ok(_) | Err(Error::DecodeError(_) | Error::IoError(_)) => {}
                Err(_) => return None,
            }
        }
    }

    /// one level per point from evenly spread parts, empty if that does not work
    fn windows(&mut self, units: u64) -> Vec<Level> {
        let mut levels = Vec::with_capacity(POINTS);
        let mut window = Vec::with_capacity(WINDOW * 4);
        for point in 0..POINTS {
            let middle = (2 * point as u64 + 1) * units / (2 * POINTS as u64);
            let to = SeekTo::Timestamp {
                ts: Timestamp::new(middle as i64),
                track_id: self.track,
            };
            if self.format.seek(SeekMode::Coarse, to).is_err() {
                return Vec::new();
            }
            self.decoder.reset();
            for _ in 0..WARM_UP {
                self.decode();
            }
            window.clear();
            let mut frames = 0;
            while frames < WINDOW {
                let Some(channels) = self.decode() else {
                    break;
                };
                frames += self.samples.len() / channels;
                window.extend_from_slice(&self.samples);
            }
            if window.is_empty() {
                return Vec::new();
            }
            levels.push(level(&window));
        }
        levels
    }
}

fn level(samples: &[f32]) -> Level {
    let (mut peak, mut sum) = (0.0f32, 0.0f32);
    for &s in samples {
        // float files can hold anything
        let s = if s.is_finite() { s.abs().min(1.0) } else { 0.0 };
        peak = peak.max(s);
        sum += s * s;
    }
    Level {
        peak,
        power: sum / samples.len().max(1) as f32,
    }
}

/// heights from 0 to 1, all zero for silence
fn heights(levels: &[Level]) -> [f32; POINTS] {
    let n = levels.len();
    let mut heights = [0.0f32; POINTS];
    if levels.iter().all(|l| l.peak < 1e-4) {
        return heights;
    }
    for (i, height) in heights.iter_mut().enumerate() {
        let start = i * n / POINTS;
        let end = ((i + 1) * n / POINTS).max(start + 1);
        let part = &levels[start..end];
        let peak = part.iter().fold(0.0f32, |m, l| m.max(l.peak));
        let power = part.iter().map(|l| l.power).sum::<f32>() / part.len() as f32;
        // between peak and rms, so loud masters are not one solid block
        *height = (peak * power.sqrt()).sqrt();
    }
    let loudest = heights.iter().fold(0.0f32, |m, &h| m.max(h));
    // the loudest part nearly fills the picture, quiet files stay a bit smaller
    let scale = loudest.powf(0.15);
    heights.map(|h| (h / loudest).powf(0.9) * scale)
}

/// a solid shape mirrored around the middle
fn draw(heights: &[f32; POINTS]) -> RgbaImage {
    const WELL: [u8; 3] = [0x24, 0x24, 0x24];
    const COLOUR: [u8; 3] = [0xFF, 0x9A, 0x73];
    const MARGIN: u32 = 24;
    const TALLEST: f32 = 208.0;
    /// half of the line left where there is no sound
    const LINE: f32 = 3.0;

    let mut image = RgbaImage::from_pixel(SIDE, SIDE, Rgba([WELL[0], WELL[1], WELL[2], 255]));
    let middle = SIDE as f32 / 2.0;
    let pitch = (SIDE - 2 * MARGIN) as f32 / POINTS as f32;
    // half height at a position across the picture
    let half = |x: f32| {
        let at = ((x - MARGIN as f32) / pitch - 0.5).clamp(0.0, (POINTS - 1) as f32);
        let (i, part) = (at as usize, at.fract());
        let next = heights[(i + 1).min(POINTS - 1)];
        ((heights[i] * (1.0 - part) + next * part) * TALLEST).max(LINE)
    };
    for x in MARGIN..SIDE - MARGIN {
        // a few samples across each column smooth the steep edges
        let halves = [0.125, 0.375, 0.625, 0.875].map(|dx| half(x as f32 + dx));
        for y in 0..SIDE {
            let distance = (y as f32 + 0.5 - middle).abs();
            let cover = halves
                .iter()
                .map(|h| (h - distance + 0.5).clamp(0.0, 1.0))
                .sum::<f32>()
                / 4.0;
            let mixed: [u8; 3] = std::array::from_fn(|c| {
                (WELL[c] as f32 + (COLOUR[c] as f32 - WELL[c] as f32) * cover).round() as u8
            });
            image.put_pixel(x, y, Rgba([mixed[0], mixed[1], mixed[2], 255]));
        }
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 16 bit mono at 8 kHz
    fn wav(name: &str, samples: &[i16]) -> std::path::PathBuf {
        let len = samples.len() as u32 * 2;
        let mut b = b"RIFF".to_vec();
        b.extend((36 + len).to_le_bytes());
        b.extend(b"WAVEfmt ");
        for v in [16u32, 0x0001_0001, 8000, 16000, 0x0010_0002] {
            b.extend(v.to_le_bytes());
        }
        b.extend(b"data");
        b.extend(len.to_le_bytes());
        b.extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        let path = std::env::temp_dir().join(format!("yoink-{}-{name}", std::process::id()));
        std::fs::write(&path, b).unwrap();
        path
    }

    fn sine(len: usize) -> Vec<i16> {
        (0..len)
            .map(|i| ((i as f32 * 0.3).sin() * 20000.0) as i16)
            .collect()
    }

    /// painted pixels in one column
    fn height(image: &RgbaImage, x: u32) -> usize {
        (0..SIDE)
            .filter(|&y| image.get_pixel(x, y).0[0] > 0x80)
            .count()
    }

    /// where point `i` is drawn
    fn column(i: usize) -> u32 {
        (24.0 + (i as f32 + 0.5) * (SIDE as f32 - 48.0) / POINTS as f32) as u32
    }

    fn made(path: std::path::PathBuf) -> RgbaImage {
        let image = thumbnail(&path);
        std::fs::remove_file(path).unwrap();
        image.unwrap()
    }

    #[test]
    fn sine_fills_the_width() {
        // short, and long enough to be read in windows
        for len in [800, 8000 * 30] {
            let image = made(wav(&format!("sine{len}.wav"), &sine(len)));
            assert!(
                (0..POINTS).all(|i| height(&image, column(i)) > 250),
                "{len}"
            );
        }
    }

    #[test]
    fn windows_follow_the_file() {
        let mut samples = sine(8000 * 15);
        samples.extend(vec![0; 8000 * 15]);
        let image = made(wav("half.wav", &samples));
        assert!(height(&image, column(15)) > 250);
        assert!(height(&image, column(75)) < 20);
    }

    #[test]
    fn silence_is_a_thin_line() {
        let image = made(wav("silent.wav", &[0; 800]));
        assert!((24..SIDE - 24).all(|x| (1..10).contains(&height(&image, x))));
    }

    #[test]
    fn cut_off_file_shows_what_is_there() {
        for len in [800, 8000 * 30] {
            let path = wav(&format!("cut{len}.wav"), &sine(len));
            let file = File::options().write(true).open(&path).unwrap();
            file.set_len(44 + len as u64).unwrap();
            drop(file);
            assert!(height(&made(path), column(3)) > 250, "{len}");
        }
    }
}

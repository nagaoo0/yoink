//! the preview picture blender stores near the start of a .blend file

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use flate2::bufread::MultiGzDecoder;
use image::RgbaImage;
use ruzstd::decoding::StreamingDecoder;

use super::SIDE;

const NONE: &str = "no preview stored in the file";
const DAMAGED: &str = "damaged blend file";

pub fn thumbnail(path: &Path) -> Result<RgbaImage, String> {
    let file = File::open(path).map_err(|_| "cannot open the file")?;
    let mut file = BufReader::new(file);
    let start = file.fill_buf().map_err(|_| DAMAGED)?;
    if start.starts_with(&[0x1f, 0x8b]) {
        preview(MultiGzDecoder::new(file))
    } else if start.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        preview(Zstd::Between(file))
    } else {
        preview(file)
    }
}

/// blender writes many zstd frames in a row, the decoder reads only one
enum Zstd<R: Read> {
    Between(R),
    Inside(Box<StreamingDecoder<R, ruzstd::decoding::FrameDecoder>>),
    End,
}

impl<R: Read> Read for Zstd<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match std::mem::replace(self, Zstd::End) {
                // fails at the end of the file and at the seek table that closes it
                Zstd::Between(file) => match StreamingDecoder::new(file) {
                    Ok(frame) => *self = Zstd::Inside(Box::new(frame)),
                    Err(_) => return Ok(0),
                },
                Zstd::Inside(mut frame) => {
                    let n = frame.read(buf)?;
                    if n > 0 || buf.is_empty() {
                        *self = Zstd::Inside(frame);
                        return Ok(n);
                    }
                    *self = Zstd::Between(frame.into_inner());
                }
                Zstd::End => return Ok(0),
            }
        }
    }
}

fn bytes<const N: usize>(from: &mut impl Read) -> Result<[u8; N], &'static str> {
    let mut buf = [0; N];
    from.read_exact(&mut buf).map_err(|_| DAMAGED)?;
    Ok(buf)
}

fn preview(mut file: impl Read) -> Result<RgbaImage, String> {
    // "BLENDER_v280" or "BLENDER-v280": pointer size, byte order, version
    // blender 5: "BLENDER17-01v0500": header size, format version, version
    let head: [u8; 12] = bytes(&mut file)?;
    if !head.starts_with(b"BLENDER") {
        return Err("not a blend file".into());
    }
    let (block_header, little) = match head[7] {
        b'_' => (20, head[8] == b'v'),
        b'-' => (24, head[8] == b'v'),
        _ if &head[7..12] == b"17-01" => {
            bytes::<5>(&mut file)?;
            (32, true)
        }
        _ => return Err("made by a newer blender".into()),
    };
    let int = |b: &[u8]| {
        let b = [b[0], b[1], b[2], b[3]];
        if little {
            i32::from_le_bytes(b)
        } else {
            i32::from_be_bytes(b)
        }
    };

    loop {
        let mut block = [0; 32];
        file.read_exact(&mut block[..block_header])
            .map_err(|_| NONE)?;
        let len = if block_header == 32 {
            let b = block[16..24].try_into().unwrap();
            u64::try_from(i64::from_le_bytes(b)).map_err(|_| DAMAGED)?
        } else {
            u64::try_from(int(&block[4..])).map_err(|_| DAMAGED)?
        };
        match &block[..4] {
            // render info comes before the preview
            b"REND" => {
                io::copy(&mut (&mut file).take(len), &mut io::sink()).map_err(|_| DAMAGED)?;
            }
            b"TEST" => {
                let size: [u8; 8] = bytes(&mut file)?;
                let width = u32::try_from(int(&size)).map_err(|_| DAMAGED)?;
                let height = u32::try_from(int(&size[4..])).map_err(|_| DAMAGED)?;
                let fits = 1..=SIDE;
                if !fits.contains(&width) || !fits.contains(&height) {
                    return Err(DAMAGED.into());
                }
                let row = width as usize * 4;
                let mut pixels = vec![0; row * height as usize];
                if len < 8 + pixels.len() as u64 {
                    return Err(DAMAGED.into());
                }
                file.read_exact(&mut pixels).map_err(|_| DAMAGED)?;
                // rows are stored bottom up
                let pixels = pixels.chunks(row).rev().flatten().copied().collect();
                return RgbaImage::from_raw(width, height, pixels).ok_or_else(|| DAMAGED.into());
            }
            // the preview is always before everything else
            _ => return Err(NONE.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// a 2 x 2 preview, red row stored first so it must end up at the bottom
    fn blend() -> Vec<u8> {
        let mut b = b"BLENDER-v300".to_vec();
        for (code, data) in [
            (b"REND", vec![0; 12]),
            (b"TEST", {
                let mut d = [2i32.to_le_bytes(), 2i32.to_le_bytes()].concat();
                d.extend([255, 0, 0, 255].repeat(2));
                d.extend([0, 0, 255, 128].repeat(2));
                d
            }),
        ] {
            b.extend(code);
            b.extend((data.len() as i32).to_le_bytes());
            b.extend([0; 16]);
            b.extend(data);
        }
        b
    }

    fn made(name: &str, bytes: &[u8]) -> Result<RgbaImage, String> {
        let path = std::env::temp_dir().join(format!("yoink-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let image = thumbnail(&path);
        std::fs::remove_file(path).unwrap();
        image
    }

    fn check(image: RgbaImage) {
        assert_eq!(image.dimensions(), (2, 2));
        assert_eq!(image.get_pixel(0, 0).0, [0, 0, 255, 128]);
        assert_eq!(image.get_pixel(1, 1).0, [255, 0, 0, 255]);
    }

    #[test]
    fn plain_and_gzip() {
        check(made("plain.blend", &blend()).unwrap());
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), Default::default());
        gz.write_all(&blend()).unwrap();
        check(made("gzip.blend", &gz.finish().unwrap()).unwrap());
    }

    #[test]
    fn zstd_split_over_frames() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        let bytes = blend()
            .chunks(20)
            .flat_map(|c| compress_to_vec(c, CompressionLevel::Fastest))
            .collect::<Vec<u8>>();
        check(made("zstd.blend", &bytes).unwrap());
    }

    #[test]
    fn without_a_preview() {
        let mut b = b"BLENDER-v300GLOB".to_vec();
        b.extend([0; 20]);
        assert_eq!(made("none.blend", &b).unwrap_err(), NONE);
    }
}

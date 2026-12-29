//! what follows the pointer while tiles are dragged: a stack of thumbnails and their number

use image::imageops::{self, FilterType};
use image::{Rgba, RgbaImage};
use rune::{Color, DragImage};

use crate::state::State;
use crate::theme;

// the digits 0 to 9, five wide and seven high, a bit per dot
const DIGITS: [[u8; 7]; 10] = [
    [14, 17, 19, 21, 25, 17, 14],
    [4, 12, 4, 4, 4, 4, 14],
    [14, 17, 1, 2, 4, 8, 31],
    [31, 2, 4, 2, 1, 17, 14],
    [2, 6, 10, 18, 31, 2, 2],
    [31, 16, 30, 1, 1, 17, 14],
    [6, 8, 16, 30, 17, 17, 14],
    [31, 1, 2, 4, 8, 8, 8],
    [14, 17, 17, 14, 17, 17, 14],
    [14, 17, 17, 15, 1, 2, 12],
];

fn rgba(color: Color) -> Rgba<u8> {
    let n = u32::from_str_radix(&color.hex()[1..], 16).unwrap_or(0);
    Rgba(n.to_be_bytes())
}

fn fill(image: &mut RgbaImage, [x, y, w, h]: [u32; 4], color: Rgba<u8>) {
    for y in y..(y + h).min(image.height()) {
        for x in x..(x + w).min(image.width()) {
            image.put_pixel(x, y, color);
        }
    }
}

// one thumbnail on its well, or a bar in the colour of its kind while there is none
fn card(s: &State, path: &str, side: u32, line: u32) -> RgbaImage {
    let mut card = RgbaImage::from_pixel(side, side, rgba(theme::line_strong()));
    let inner = side - 2 * line;
    fill(&mut card, [line, line, inner, inner], rgba(theme::well()));
    let file = s
        .selection
        .get(path)
        .or_else(|| s.hits.iter().find(|f| f.path == path))
        .or_else(|| s.quick.hits.iter().find(|f| f.path == path));
    let Some(file) = file else {
        return card;
    };
    let thumb = s.thumbs.as_ref().map(|t| t.get(file, side));
    let picture = thumb
        .and_then(|t| t.picture)
        .and_then(|(pixels, _)| pixels.to_rgba())
        .and_then(|(w, h, data)| RgbaImage::from_raw(w, h, data));
    match picture {
        Some(picture) => {
            let fit = inner as f32 / picture.width().max(picture.height()) as f32;
            let size = |n: u32| ((n as f32 * fit).round() as u32).clamp(1, inner);
            let (w, h) = (size(picture.width()), size(picture.height()));
            let small = imageops::resize(&picture, w, h, FilterType::Triangle);
            let at = |n: u32| i64::from(line + (inner - n) / 2);
            imageops::overlay(&mut card, &small, at(w), at(h));
        }
        None => {
            let bar = [side / 4, side * 3 / 8, side / 2, side / 4];
            fill(&mut card, bar, rgba(theme::kind_color(file.kind)));
        }
    }
    card
}

// the number in a pill of the highlight colour, against the top right corner
fn badge(image: &mut RgbaImage, count: usize, scale: f32) {
    let dot = (theme::DRAG_DIGIT_DOT * scale).round().max(1.0) as u32;
    let height = (theme::DRAG_BADGE * scale).round() as u32;
    let digits = count.to_string();
    let text = digits.len() as u32 * 6 * dot - dot;
    let width = (text + height - 5 * dot).max(height);
    let left = image.width() - width;
    let radius = height as f32 / 2.0;
    for y in 0..height {
        for x in 0..width {
            // how far from the line through the middle of the pill
            let px = x as f32 + 0.5;
            let dx = px - px.clamp(radius, width as f32 - radius);
            if dx.hypot(y as f32 + 0.5 - radius) <= radius {
                image.put_pixel(left + x, y, rgba(theme::accent()));
            }
        }
    }
    let ink = rgba(theme::accent_ink());
    let (x, y) = (left + (width - text) / 2, (height - 7 * dot) / 2);
    for (i, c) in digits.bytes().enumerate() {
        for (row, bits) in DIGITS[usize::from(c - b'0')].iter().enumerate() {
            for column in 0..5 {
                if bits & (16 >> column) != 0 {
                    let at = [x + (i as u32 * 6 + column) * dot, y + row as u32 * dot];
                    fill(image, [at[0], at[1], dot, dot], ink);
                }
            }
        }
    }
}

/// the tile under the pointer in front of up to two more of the `count` dragged files
pub fn stack(s: &State, path: &str, count: usize, scale: f32) -> Option<DragImage> {
    let px = |points: f32| (points * scale).round() as u32;
    let (side, step, line) = (
        px(theme::DRAG_SIDE),
        px(theme::DRAG_STEP),
        px(theme::LINE_W),
    );
    let mut paths = vec![path.to_owned()];
    if count > 1 {
        let others = s.selection.sample(3).into_iter();
        let others = others.filter(|f| f.path != path && !f.missing);
        paths.extend(others.take(2).map(|f| f.path.clone()));
    }
    let behind = (paths.len() as u32 - 1) * step;
    // room for the badge above the front card
    let top = if count > 1 {
        px(theme::DRAG_BADGE) / 2
    } else {
        0
    };
    let width = side + behind.max(top);
    let mut image = RgbaImage::new(width, top + side + behind);
    for (i, path) in paths.iter().enumerate().rev() {
        let at = i as u32 * step;
        imageops::overlay(
            &mut image,
            &card(s, path, side, line),
            at.into(),
            (top + at).into(),
        );
    }
    if count > 1 {
        badge(&mut image, count, scale);
    }
    let points = |n: u32| n as f32 / scale;
    let (w, h) = image.dimensions();
    Some(
        DragImage::rgba(w, h, image.as_raw())?
            .size(points(w), points(h))
            .hotspot(theme::DRAG_HOTSPOT, theme::DRAG_HOTSPOT),
    )
}

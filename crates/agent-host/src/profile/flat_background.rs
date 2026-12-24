//! `clearFlatBackground` of `src/backend/workflows/flat-background.ts`: Grok cannot make a picture with a transparent
//! background, so it paints the subject on one flat color, and this makes that color clear.
use image::{DynamicImage, ImageFormat, RgbaImage};

/// A pixel this near to the background color is clear; from [`SOLID_DISTANCE`] on it belongs to the subject.
const CLEAR_DISTANCE: f64 = 48.0;
const SOLID_DISTANCE: f64 = 120.0;
/// The part of the edge that must have the background color.
const FLAT_EDGE_SHARE: f64 = 0.85;
/// How far from the background its color shines on the subject.
const SPILL_REACH: usize = 2;

type Color = [u8; 3];

fn distance(pixel: &[u8], key: Color) -> f64 {
    let squares: f64 = pixel.iter().zip(key).map(|(part, key)| (f64::from(*part) - f64::from(key)).powi(2)).sum();
    squares.sqrt()
}

fn edge_pixels(width: usize, height: usize) -> Vec<usize> {
    let rows = (0..width).flat_map(|x| [x, (height - 1) * width + x]);
    let sides = (1..height - 1).flat_map(|y| [y * width, y * width + width - 1]);
    rows.chain(sides).collect()
}

/// The pixels of the background: those with its color, and all that touch them without the subject between.
fn reached_pixels(colors: &[f64], width: usize, edge: &[usize]) -> Vec<bool> {
    let mut reached = vec![false; colors.len()];
    let near = (0..colors.len()).filter(|pixel| colors[*pixel] < CLEAR_DISTANCE);
    let mut queue: Vec<usize> = Vec::new();
    let mut seed = |pixel: usize, queue: &mut Vec<usize>| {
        if !reached[pixel] && colors[pixel] < SOLID_DISTANCE {
            reached[pixel] = true;
            queue.push(pixel);
        }
    };
    edge.iter().copied().chain(near).for_each(|pixel| seed(pixel, &mut queue));
    while let Some(pixel) = queue.pop() {
        let x = pixel % width;
        if x > 0 {
            seed(pixel - 1, &mut queue);
        }
        if x < width - 1 {
            seed(pixel + 1, &mut queue);
        }
        if pixel >= width {
            seed(pixel - width, &mut queue);
        }
        if pixel + width < colors.len() {
            seed(pixel + width, &mut queue);
        }
    }
    reached
}

/// Takes the shine of the background color from the edge of the subject.
fn remove_spill(picture: &mut RgbaImage, reached: &[bool], key: Color) {
    let (strong, weak): (Vec<usize>, Vec<usize>) = (0..3).partition(|part| key[*part] >= 128);
    if strong.is_empty() || weak.is_empty() {
        return;
    }
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    for (index, pixel) in picture.pixels_mut().enumerate() {
        let (x, y) = (index % width, index / width);
        let mut rows = y.saturating_sub(SPILL_REACH)..=(y + SPILL_REACH).min(height - 1);
        let columns = x.saturating_sub(SPILL_REACH)..=(x + SPILL_REACH).min(width - 1);
        if pixel.0[3] == 0 || !rows.any(|row| columns.clone().any(|column| reached[row * width + column])) {
            continue;
        }
        let low = strong.iter().map(|part| pixel.0[*part]).min().unwrap_or_default();
        let high = weak.iter().map(|part| pixel.0[*part]).max().unwrap_or_default();
        let spill = low.saturating_sub(high);
        strong.iter().for_each(|part| pixel.0[*part] -= spill);
    }
}

/// Whether the picture had a flat background: it is clear then.
fn clear(picture: &mut RgbaImage) -> bool {
    let (width, height) = (picture.width() as usize, picture.height() as usize);
    if width < 3 || height < 3 || picture.pixels().any(|pixel| pixel.0[3] < 250) {
        return false;
    }
    let edge = edge_pixels(width, height);
    let bytes = picture.as_raw();
    let key = [0, 1, 2].map(|part| {
        let mut values: Vec<u8> = edge.iter().map(|pixel| bytes[pixel * 4 + part]).collect();
        values.sort_unstable();
        values[values.len() / 2]
    });
    let colors: Vec<f64> = picture.pixels().map(|pixel| distance(&pixel.0[..3], key)).collect();
    let flat = edge.iter().filter(|pixel| colors[**pixel] < CLEAR_DISTANCE).count();
    if (flat as f64) < edge.len() as f64 * FLAT_EDGE_SHARE {
        return false;
    }
    let reached = reached_pixels(&colors, width, &edge);
    for (index, pixel) in picture.pixels_mut().enumerate().filter(|(index, _)| reached[*index]) {
        let alpha = ((colors[index] - CLEAR_DISTANCE) / (SOLID_DISTANCE - CLEAR_DISTANCE)).clamp(0.0, 1.0);
        for (part, key) in key.into_iter().enumerate() {
            let own = if alpha == 0.0 { 0.0 } else { (f64::from(pixel.0[part]) - (1.0 - alpha) * f64::from(key)) / alpha };
            pixel.0[part] = own.clamp(0.0, 255.0).round() as u8;
        }
        pixel.0[3] = (alpha * 255.0).round() as u8;
    }
    remove_spill(picture, &reached, key);
    true
}

/// The picture file with a clear background (PNG bytes). `None`: it has no flat background, or it is not readable.
pub fn clear_flat_background(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut picture = image::load_from_memory(bytes).ok()?.into_rgba8();
    if !clear(&mut picture) {
        return None;
    }
    let mut out = std::io::Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(picture).write_to(&mut out, ImageFormat::Png).ok()?;
    Some(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn png(picture: RgbaImage) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(picture).write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn only_a_flat_background_becomes_clear() {
        let subject = |x: u32, y: u32| (10..30).contains(&x) && (10..30).contains(&y);
        let green = RgbaImage::from_fn(40, 40, |x, y| match (x, y) {
            (9, 20) => Rgba([60, 200, 40, 255]),
            (x, y) if subject(x, y) => Rgba([200, 30, 30, 255]),
            _ => Rgba([0, 255, 0, 255]),
        });
        let cut = clear_flat_background(&png(green)).expect("the green is flat");
        let cut = image::load_from_memory(&cut).unwrap().into_rgba8();
        assert_eq!((cut.get_pixel(0, 0).0[3], cut.get_pixel(35, 20).0[3]), (0, 0));
        assert_eq!(cut.get_pixel(20, 20).0, [200, 30, 30, 255]);
        let half = cut.get_pixel(9, 20).0;
        assert!(half[3] > 0 && half[3] < 255 && half[1] <= half[0].max(half[2]), "the edge keeps no green: {half:?}");

        let stripes = RgbaImage::from_fn(40, 40, |x, _| if x % 2 == 0 { Rgba([0, 255, 0, 255]) } else { Rgba([255, 0, 0, 255]) });
        assert_eq!(clear_flat_background(&png(stripes)), None);
        let already_clear = RgbaImage::from_pixel(40, 40, Rgba([0, 255, 0, 0]));
        assert_eq!(clear_flat_background(&png(already_clear)), None);
        assert_eq!(clear_flat_background(b"not a picture"), None);
    }
}

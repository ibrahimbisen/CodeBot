use crate::Res;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{GenericImage, ImageFormat, RgbImage, imageops};

const MAX_PIXELS: f64 = 4_194_304.0;
const MIN_SIDE: u32 = 64;

pub(crate) type Clip = (f64, f64, f64, f64);

fn device_ratio(image_width: u32, page_width: f64) -> f64 {
    if page_width < 1.0 {
        return 1.0;
    }
    ((f64::from(image_width) / page_width * 4.0).round() / 4.0).max(0.25)
}

fn fitted_side(side: u32, scale: f64) -> u32 {
    ((f64::from(side) * scale).round() as u32).max(1)
}

fn padded(image: RgbImage) -> RgbImage {
    let (width, height) = (image.width().max(MIN_SIDE), image.height().max(MIN_SIDE));
    if (width, height) == image.dimensions() {
        return image;
    }
    let mut out = RgbImage::from_pixel(width, height, *image.get_pixel(0, 0));
    let _ = out.copy_from(&image, 0, 0);
    out
}

pub(crate) fn fit(png: Vec<u8>, page_width: f64, clip: Option<Clip>) -> Res<Vec<u8>> {
    let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(&png), ImageFormat::Png).into_dimensions()?;
    if width == 0 || height == 0 {
        return Err("Browser screenshot is empty: the page drew no image.".into());
    }
    let ratio = device_ratio(width, page_width);
    let part = clip.map(|(x, y, w, h)| {
        let (left, top) = (((x * ratio) as u32).min(width - 1), ((y * ratio) as u32).min(height - 1));
        (left, top, ((w * ratio) as u32).clamp(1, width - left), ((h * ratio) as u32).clamp(1, height - top))
    });
    let (part_width, part_height) = part.map_or((width, height), |(_, _, w, h)| (w, h));
    let area = f64::from(part_width) * f64::from(part_height) / (ratio * ratio);
    let scale = (MAX_PIXELS / area).sqrt().min(1.0) / ratio.max(1.0);
    let small = part_width.min(part_height) < MIN_SIDE;
    if part.is_none() && scale >= 1.0 && !small {
        return Ok(png);
    }
    let mut image = image::load_from_memory_with_format(&png, ImageFormat::Png)?.into_rgb8();
    if let Some((left, top, w, h)) = part {
        image = imageops::crop_imm(&image, left, top, w, h).to_image();
    }
    if scale < 1.0 {
        image = imageops::thumbnail(&image, fitted_side(part_width, scale), fitted_side(part_height, scale));
    }
    let mut out = Vec::new();
    padded(image).write_with_encoder(PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = RgbImage::from_fn(width, height, |x, _| if x < width / 2 { Rgb([200, 0, 0]) } else { Rgb([0, 0, 200]) });
        let mut out = Vec::new();
        image.write_with_encoder(PngEncoder::new(&mut out)).unwrap();
        out
    }

    fn read(png: &[u8]) -> RgbImage {
        image::load_from_memory_with_format(png, ImageFormat::Png).unwrap().into_rgb8()
    }

    #[test]
    fn a_page_on_a_sharp_display_gives_an_image_of_its_css_size() {
        assert_eq!(read(&fit(png(800, 600), 400.0, None).unwrap()).dimensions(), (400, 300));
        let plain = png(400, 300);
        assert_eq!(fit(plain.clone(), 385.0, None).unwrap(), plain);
    }

    #[test]
    fn a_large_page_stays_under_the_limit() {
        let (width, height) = read(&fit(png(4_000, 3_000), 4_000.0, None).unwrap()).dimensions();
        assert!(f64::from(width) * f64::from(height) <= MAX_PIXELS * 1.001, "{width}x{height}");
        assert!((f64::from(width) / f64::from(height) - 4.0 / 3.0).abs() < 0.01);
    }

    #[test]
    fn a_part_of_the_page_is_cut_out_and_never_too_small() {
        let part = read(&fit(png(800, 600), 400.0, Some((190.0, 10.0, 200.0, 100.0))).unwrap());
        assert_eq!(part.dimensions(), (200, 100));
        assert_eq!((part.get_pixel(5, 50), part.get_pixel(50, 50)), (&Rgb([200, 0, 0]), &Rgb([0, 0, 200])));
        let button = read(&fit(png(800, 600), 400.0, Some((300.0, 10.0, 40.0, 20.0))).unwrap());
        assert_eq!(button.dimensions(), (64, 64));
        assert_eq!(button.get_pixel(63, 63), &Rgb([0, 0, 200]));
    }
}

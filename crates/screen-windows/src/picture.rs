pub fn scaled_size(width: u32, height: u32, max_width: u32) -> (u32, u32) {
    let (width, height) = if width > max_width && max_width > 0 {
        (max_width, ((u64::from(height) * u64::from(max_width)) / u64::from(width.max(1))) as u32)
    } else {
        (width, height)
    };
    ((width & !1).max(2), (height & !1).max(2))
}

fn places(from: u32, to: u32) -> Vec<usize> {
    (0..to).map(|at| ((u64::from(at) * 2 + 1) * u64::from(from) / (u64::from(to) * 2)).min(u64::from(from.saturating_sub(1))) as usize).collect()
}

pub struct Nv12 {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    columns: Vec<usize>,
    rows: Vec<usize>,
    source: (u32, u32),
}

impl Nv12 {
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = ((width & !1).max(2), (height & !1).max(2));
        Self { width, height, bytes: vec![0; (width * height * 3 / 2) as usize], columns: Vec::new(), rows: Vec::new(), source: (0, 0) }
    }

    pub fn fill(&mut self, bgra: &[u8], pitch: usize, source: (u32, u32)) -> bool {
        if source.0 == 0 || source.1 == 0 || pitch < source.0 as usize * 4 || bgra.len() < pitch * (source.1 as usize - 1) + source.0 as usize * 4 {
            return false;
        }
        if self.source != source {
            self.columns = places(source.0, self.width);
            self.rows = places(source.1, self.height);
            self.source = source;
        }
        let (width, height) = (self.width as usize, self.height as usize);
        let (luma, chroma) = self.bytes.split_at_mut(width * height);
        for (row, line) in luma.chunks_exact_mut(width).enumerate() {
            let from = &bgra[self.rows[row] * pitch..];
            for (target, column) in line.iter_mut().zip(&self.columns) {
                let at = column * 4;
                let (blue, green, red) = (i32::from(from[at]), i32::from(from[at + 1]), i32::from(from[at + 2]));
                *target = (((47 * red + 157 * green + 16 * blue + 128) >> 8) + 16) as u8;
            }
        }
        for (row, line) in chroma.chunks_exact_mut(width).enumerate() {
            let upper = &bgra[self.rows[row * 2] * pitch..];
            let lower = &bgra[self.rows[row * 2 + 1] * pitch..];
            for (pair, columns) in line.chunks_exact_mut(2).zip(self.columns.chunks_exact(2)) {
                let (left, right) = (columns[0] * 4, columns[1] * 4);
                let sum = |offset: usize| i32::from(upper[left + offset]) + i32::from(upper[right + offset]) + i32::from(lower[left + offset]) + i32::from(lower[right + offset]);
                let (blue, green, red) = (sum(0), sum(1), sum(2));
                pair[0] = (((-26 * red - 86 * green + 112 * blue + 512) >> 10) + 128).clamp(0, 255) as u8;
                pair[1] = (((112 * red - 102 * green - 10 * blue + 512) >> 10) + 128).clamp(0, 255) as u8;
            }
        }
        true
    }
}

pub fn scaled_bgra(bgra: &[u8], pitch: usize, source: (u32, u32), target: (u32, u32)) -> Option<Vec<u8>> {
    if source.0 == 0 || source.1 == 0 || target.0 == 0 || target.1 == 0 || pitch < source.0 as usize * 4 {
        return None;
    }
    if bgra.len() < pitch * (source.1 as usize - 1) + source.0 as usize * 4 {
        return None;
    }
    let columns = places(source.0, target.0);
    let rows = places(source.1, target.1);
    let mut scaled = Vec::with_capacity(target.0 as usize * target.1 as usize * 4);
    for row in rows {
        let from = &bgra[row * pitch..];
        if source.0 == target.0 {
            scaled.extend_from_slice(&from[..source.0 as usize * 4]);
            continue;
        }
        for column in &columns {
            scaled.extend_from_slice(&from[column * 4..column * 4 + 4]);
        }
    }
    Some(scaled)
}

pub fn jpeg(bgra: &[u8], width: u32, height: u32, quality: u8) -> Option<Vec<u8>> {
    let (Ok(encoded_width), Ok(encoded_height)) = (u16::try_from(width), u16::try_from(height)) else { return None };
    let mut bytes = Vec::with_capacity(bgra.len() / 12);
    let mut encoder = jpeg_encoder::Encoder::new(&mut bytes, quality);
    encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::F_2_2);
    encoder.encode(bgra, encoded_width, encoded_height, jpeg_encoder::ColorType::Bgra).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(width: u32, height: u32, blue: u8, green: u8, red: u8) -> Vec<u8> {
        [blue, green, red, 255].repeat((width * height) as usize)
    }

    #[test]
    fn the_scaled_size_keeps_the_shape_and_is_even() {
        assert_eq!(scaled_size(3840, 2160, 2560), (2560, 1440));
        assert_eq!(scaled_size(1920, 1080, 2560), (1920, 1080));
        assert_eq!(scaled_size(1366, 768, 2560), (1366, 768));
        assert_eq!(scaled_size(1365, 767, 2560), (1364, 766));
        assert_eq!(scaled_size(3440, 1440, 1600), (1600, 668));
        assert_eq!(scaled_size(1, 1, 100), (2, 2));
    }

    #[test]
    fn white_black_and_the_main_colors_have_the_values_of_bt709_video_range() {
        let value = |blue: u8, green: u8, red: u8| {
            let mut frame = Nv12::new(4, 2);
            assert!(frame.fill(&plain(4, 2, blue, green, red), 16, (4, 2)));
            (frame.bytes[0], frame.bytes[8], frame.bytes[9])
        };
        assert_eq!(value(255, 255, 255), (235, 128, 128));
        assert_eq!(value(0, 0, 0), (16, 128, 128));
        let (luma, blue_part, red_part) = value(0, 0, 255);
        assert!((62..=64).contains(&luma) && (101..=103).contains(&blue_part) && (239..=240).contains(&red_part), "{luma} {blue_part} {red_part}");
        let (luma, blue_part, red_part) = value(255, 0, 0);
        assert!((31..=33).contains(&luma) && (239..=240).contains(&blue_part) && (117..=119).contains(&red_part), "{luma} {blue_part} {red_part}");
    }

    #[test]
    fn a_larger_picture_is_made_smaller_and_a_row_pitch_is_used() {
        let mut bgra = Vec::new();
        for _row in 0..4 {
            for column in 0..8u8 {
                let shade = if column < 4 { 0 } else { 255 };
                bgra.extend_from_slice(&[shade, shade, shade, 255]);
            }
            bgra.extend_from_slice(&[7; 8]);
        }
        let mut frame = Nv12::new(4, 2);
        assert!(frame.fill(&bgra, 40, (8, 4)));
        assert_eq!(&frame.bytes[..4], &[16, 16, 235, 235]);
        assert_eq!(frame.bytes.len(), 12);
        assert!(!frame.fill(&bgra[..50], 40, (8, 4)));
        let small = scaled_bgra(&bgra, 40, (8, 4), (2, 2)).expect("a picture");
        assert_eq!(small, vec![0, 0, 0, 255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn a_picture_becomes_a_jpeg_with_its_size() {
        let bytes = jpeg(&plain(16, 8, 10, 200, 30), 16, 8, 60).expect("a jpeg");
        assert_eq!(&bytes[..2], &[0xFF, 0xD8]);
        let at = bytes.windows(2).position(|pair| pair == [0xFF, 0xC0]).expect("a start of frame");
        assert_eq!(&bytes[at + 5..at + 9], &[0, 8, 0, 16]);
    }
}

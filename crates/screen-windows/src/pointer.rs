#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Monochrome,
    Color,
    MaskedColor,
}

impl Kind {
    pub fn of(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Monochrome),
            2 => Some(Self::Color),
            4 => Some(Self::MaskedColor),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pixels: Vec<Pixel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pixel {
    Clear,
    Blend { blue: u8, green: u8, red: u8, alpha: u8 },
    Invert { blue: u8, green: u8, red: u8 },
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Pointer {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub shape_number: u64,
}

impl Shape {
    pub fn read(kind: Kind, width: u32, height: u32, pitch: u32, hot: (i32, i32), bytes: &[u8]) -> Option<Self> {
        let pitch = pitch as usize;
        let shape_height = if kind == Kind::Monochrome { height / 2 } else { height };
        if width == 0 || shape_height == 0 || width > 1024 || shape_height > 1024 {
            return None;
        }
        let (columns, rows) = (width as usize, shape_height as usize);
        let mut pixels = Vec::with_capacity(columns * rows);
        match kind {
            Kind::Monochrome => {
                if pitch * rows * 2 > bytes.len() || pitch * 8 < columns {
                    return None;
                }
                let bit = |row: usize, column: usize| bytes[row * pitch + column / 8] & (0x80 >> (column % 8)) != 0;
                for row in 0..rows {
                    for column in 0..columns {
                        pixels.push(match (bit(row, column), bit(row + rows, column)) {
                            (false, false) => Pixel::Blend { blue: 0, green: 0, red: 0, alpha: 255 },
                            (false, true) => Pixel::Blend { blue: 255, green: 255, red: 255, alpha: 255 },
                            (true, false) => Pixel::Clear,
                            (true, true) => Pixel::Invert { blue: 255, green: 255, red: 255 },
                        });
                    }
                }
            }
            Kind::Color | Kind::MaskedColor => {
                if pitch < columns * 4 || pitch * rows > bytes.len() {
                    return None;
                }
                for row in 0..rows {
                    for column in 0..columns {
                        let at = row * pitch + column * 4;
                        let (blue, green, red, alpha) = (bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]);
                        pixels.push(match kind {
                            Kind::Color if alpha == 0 => Pixel::Clear,
                            Kind::Color => Pixel::Blend { blue, green, red, alpha },
                            _ if alpha == 0 => Pixel::Blend { blue, green, red, alpha: 255 },
                            _ if blue | green | red == 0 => Pixel::Clear,
                            _ => Pixel::Invert { blue, green, red },
                        });
                    }
                }
            }
        }
        Some(Self { width, height: shape_height, hot_x: hot.0, hot_y: hot.1, pixels })
    }

    pub fn draw(&self, picture: &mut [u8], pitch: usize, size: (u32, u32), left: i32, top: i32) {
        let (picture_width, picture_height) = (size.0 as i32, size.1 as i32);
        for row in 0..self.height as i32 {
            let y = top + row;
            if y < 0 || y >= picture_height {
                continue;
            }
            for column in 0..self.width as i32 {
                let x = left + column;
                if x < 0 || x >= picture_width {
                    continue;
                }
                let at = y as usize * pitch + x as usize * 4;
                let Some(target) = picture.get_mut(at..at + 3) else { continue };
                match self.pixels[row as usize * self.width as usize + column as usize] {
                    Pixel::Clear => {}
                    Pixel::Blend { blue, green, red, alpha } => {
                        let mix = |over: u8, under: u8| ((u32::from(over) * u32::from(alpha) + u32::from(under) * (255 - u32::from(alpha)) + 127) / 255) as u8;
                        target[0] = mix(blue, target[0]);
                        target[1] = mix(green, target[1]);
                        target[2] = mix(red, target[2]);
                    }
                    Pixel::Invert { blue, green, red } => {
                        target[0] ^= blue;
                        target[1] ^= green;
                        target[2] ^= red;
                    }
                }
            }
        }
    }

    pub fn rgba(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len() * 4);
        for pixel in &self.pixels {
            bytes.extend_from_slice(&match *pixel {
                Pixel::Clear => [0, 0, 0, 0],
                Pixel::Blend { blue, green, red, alpha } => [red, green, blue, alpha],
                Pixel::Invert { .. } => [128, 128, 128, 255],
            });
        }
        bytes
    }
}

/// What the viewer shows for the pointer that `GetCursorInfo` reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Show the pointer with the shape that Windows reports.
    Shape,
    /// Show the default arrow: Windows hides the pointer only because no mouse is connected
    /// (a PC with no monitor and no mouse, or touch input). The remote user moves a pointer, so
    /// the viewer must show one.
    DefaultArrow,
    /// A program hides the pointer, for example during a rotate in a CAD program.
    Hidden,
}

pub const CURSOR_SHOWING: u32 = 1;
pub const CURSOR_SUPPRESSED: u32 = 2;

/// `flags` and `handle` come from `CURSORINFO`, `mouse_present` from `SM_MOUSEPRESENT`.
/// With no mouse, Windows reports flags 0 or `CURSOR_SUPPRESSED` and no handle, the same as
/// a program that hides the pointer. A program that hides it while a mouse is connected stays
/// hidden. With no mouse the two cannot be told apart, so the viewer shows the arrow.
pub fn seen(flags: u32, handle: isize, mouse_present: bool) -> Seen {
    if flags & CURSOR_SHOWING != 0 {
        return if handle != 0 { Seen::Shape } else { Seen::Hidden };
    }
    if flags & CURSOR_SUPPRESSED != 0 || !mouse_present {
        return if handle != 0 { Seen::Shape } else { Seen::DefaultArrow };
    }
    Seen::Hidden
}

#[cfg(test)]
mod tests {
    #[test]
    fn pointer_is_seen_when_windows_hides_it_only_for_no_mouse() {
        use super::{CURSOR_SHOWING, CURSOR_SUPPRESSED, Seen, seen};
        // Measured on a PC with no monitor and no mouse: flags 0, no handle, SM_MOUSEPRESENT 0.
        assert_eq!(seen(0, 0, false), Seen::DefaultArrow);
        assert_eq!(seen(CURSOR_SUPPRESSED, 0, true), Seen::DefaultArrow);
        assert_eq!(seen(CURSOR_SUPPRESSED, 65539, true), Seen::Shape);
        assert_eq!(seen(CURSOR_SHOWING, 65539, true), Seen::Shape);
        assert_eq!(seen(CURSOR_SHOWING, 65539, false), Seen::Shape);
        // A program hides the pointer while a mouse is connected: ShowCursor(FALSE) or SetCursor(NULL).
        assert_eq!(seen(0, 65539, true), Seen::Hidden);
        assert_eq!(seen(0, 0, true), Seen::Hidden);
        assert_eq!(seen(CURSOR_SHOWING, 0, true), Seen::Hidden);
    }

    use super::*;

    #[test]
    fn a_color_pointer_is_mixed_with_the_picture_by_its_alpha() {
        let bytes = [0, 0, 255, 255, 0, 0, 255, 0, 255, 255, 255, 128, 9, 9, 9, 0];
        let shape = Shape::read(Kind::Color, 2, 2, 8, (1, 1), &bytes).expect("a shape");
        let mut picture = vec![100u8; 3 * 3 * 4];
        shape.draw(&mut picture, 12, (3, 3), 1, 1);
        assert_eq!(&picture[16..20], &[0, 0, 255, 100], "the opaque red pixel at 1,1");
        assert_eq!(&picture[20..24], &[100, 100, 100, 100], "a clear pixel changes nothing");
        assert_eq!(&picture[28..31], &[178, 178, 178], "half white on gray");
        assert_eq!(&picture[0..4], &[100, 100, 100, 100]);
        assert_eq!((shape.hot_x, shape.hot_y, shape.height), (1, 1, 2));
    }

    #[test]
    fn a_pointer_at_the_edge_draws_only_its_part_in_the_picture() {
        let shape = Shape::read(Kind::Color, 2, 2, 8, (0, 0), &[255; 16]).expect("a shape");
        let mut picture = vec![0u8; 2 * 2 * 4];
        shape.draw(&mut picture, 8, (2, 2), -1, -1);
        assert_eq!(&picture[0..3], &[255, 255, 255]);
        assert_eq!(&picture[4..7], &[0, 0, 0]);
        shape.draw(&mut picture, 8, (2, 2), 5, 5);
        shape.draw(&mut picture, 8, (2, 2), -9, 1);
    }

    #[test]
    fn a_monochrome_pointer_has_black_white_clear_and_inverted_pixels() {
        let bytes = [0b0011_0000, 0, 0, 0, 0b0101_0000, 0, 0, 0];
        let shape = Shape::read(Kind::Monochrome, 4, 2, 4, (0, 0), &bytes).expect("a shape");
        assert_eq!((shape.width, shape.height), (4, 1));
        let mut picture = [200u8, 100, 50, 0].repeat(4);
        shape.draw(&mut picture, 16, (4, 1), 0, 0);
        assert_eq!(&picture[0..3], &[0, 0, 0]);
        assert_eq!(&picture[4..7], &[255, 255, 255]);
        assert_eq!(&picture[8..11], &[200, 100, 50]);
        assert_eq!(&picture[12..15], &[55, 155, 205]);
        assert_eq!(shape.rgba().len(), 16);
    }

    #[test]
    fn a_masked_color_pointer_replaces_or_inverts() {
        let bytes = [10, 20, 30, 0, 255, 255, 255, 255, 0, 0, 0, 255];
        let shape = Shape::read(Kind::MaskedColor, 3, 1, 12, (0, 0), &bytes).expect("a shape");
        let mut picture = vec![1u8; 12];
        shape.draw(&mut picture, 12, (3, 1), 0, 0);
        assert_eq!(&picture[0..3], &[10, 20, 30]);
        assert_eq!(&picture[4..7], &[254, 254, 254]);
        assert_eq!(&picture[8..11], &[1, 1, 1]);
    }

    #[test]
    fn a_shape_with_too_few_bytes_is_refused() {
        assert_eq!(Shape::read(Kind::Color, 4, 4, 16, (0, 0), &[0; 20]), None);
        assert_eq!(Shape::read(Kind::Monochrome, 32, 64, 4, (0, 0), &[0; 100]), None);
        assert_eq!(Shape::read(Kind::Color, 0, 4, 16, (0, 0), &[]), None);
        assert_eq!(Kind::of(3), None);
    }
}

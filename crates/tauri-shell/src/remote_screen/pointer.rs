use std::ffi::c_void;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_host::remote_screen::PointerShape;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{Encoding, RefEncode, class, msg_send};
use objc2_foundation::{NSPoint, NSRect, NSSize};

const SHAPE_AGE: Duration = Duration::from_millis(33);
const LARGEST_SIDE: f64 = 256.0;
const PREMULTIPLIED_LAST: u32 = 1;
const SMALLEST_SIDE: u32 = 4;

#[repr(C)]
struct CgImage {
    opaque: [u8; 0],
}

// SAFETY: `CGImageRef` is a pointer to the opaque struct `CGImage`.
unsafe impl RefEncode for CgImage {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGColorSpaceRelease(space: *mut c_void);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits: usize,
        row: usize,
        space: *mut c_void,
        info: u32,
    ) -> *mut c_void;
    fn CGContextDrawImage(context: *mut c_void, rect: NSRect, image: *mut c_void);
    fn CGContextRelease(context: *mut c_void);
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *mut c_void) -> NSPoint;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

pub fn location() -> Option<(f64, f64)> {
    // SAFETY: a new event without a source holds the pointer position; it is released after the read.
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        if event.is_null() {
            return None;
        }
        let point = CGEventGetLocation(event);
        CFRelease(event);
        Some((point.x, point.y))
    }
}

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub rgba: Vec<u8>,
}

pub fn straight(premultiplied: &mut [u8]) {
    for pixel in premultiplied.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        if alpha == 0 {
            pixel[..3].fill(0);
        } else if alpha < 255 {
            for color in &mut pixel[..3] {
                *color = ((u32::from(*color) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}

pub fn usable(picture: &Picture) -> bool {
    picture.width >= SMALLEST_SIDE
        && picture.height >= SMALLEST_SIDE
        && picture.rgba.chunks_exact(4).filter(|pixel| pixel[3] >= 128).count() >= SMALLEST_SIDE as usize
}

pub fn read(scale: f64) -> Option<Picture> {
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: the messages have the types of the AppKit methods; the bitmap holds `width * height * 4` bytes for
        // the context that draws into it, and each CoreGraphics object is released once.
        unsafe {
            let cursor: Option<Retained<AnyObject>> = msg_send![class!(NSCursor), currentSystemCursor];
            let cursor = cursor?;
            let image: Option<Retained<AnyObject>> = msg_send![&*cursor, image];
            let image = image?;
            let hot: NSPoint = msg_send![&*cursor, hotSpot];
            let size: NSSize = msg_send![&*image, size];
            let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
            let side = |points: f64| (points * scale).round();
            let (width, height) = (side(size.width), side(size.height));
            if !(1.0..=LARGEST_SIDE).contains(&width) || !(1.0..=LARGEST_SIDE).contains(&height) {
                return None;
            }
            let mut area = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height));
            let picture: *mut CgImage = msg_send![
                &*image,
                CGImageForProposedRect: &mut area as *mut NSRect,
                context: std::ptr::null::<AnyObject>(),
                hints: std::ptr::null::<AnyObject>()
            ];
            if picture.is_null() {
                return None;
            }
            let (columns, rows) = (width as usize, height as usize);
            let mut rgba = vec![0u8; columns * rows * 4];
            let space = CGColorSpaceCreateDeviceRGB();
            let context = CGBitmapContextCreate(rgba.as_mut_ptr().cast(), columns, rows, 8, columns * 4, space, PREMULTIPLIED_LAST);
            CGColorSpaceRelease(space);
            if context.is_null() {
                return None;
            }
            CGContextDrawImage(context, NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, height)), picture.cast());
            CGContextRelease(context);
            straight(&mut rgba);
            let picture = Picture {
                width: columns as u32,
                height: rows as u32,
                hot_x: (hot.x * scale).round() as i32,
                hot_y: (hot.y * scale).round() as i32,
                rgba,
            };
            usable(&picture).then_some(picture)
        }
    })
}

#[derive(Default)]
struct Seen {
    read: Option<Instant>,
    number: u64,
    shape: Option<Arc<PointerShape>>,
}

#[derive(Default)]
pub struct Shapes {
    seen: Mutex<Seen>,
}

impl Shapes {
    pub fn readable(&self, read: impl FnOnce(f64) -> Option<Picture>) -> bool {
        read(1.0).is_some()
    }

    pub fn current(&self, display_width: u32, scale: f64, read: impl FnOnce(f64) -> Option<Picture>) -> (u64, Option<Arc<PointerShape>>) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.read.is_some_and(|read| read.elapsed() < SHAPE_AGE) {
            return (seen.number, seen.shape.clone());
        }
        seen.read = Some(Instant::now());
        if let Some(picture) = read(scale) {
            let same = seen.shape.as_ref().is_some_and(|shape| {
                (shape.width, shape.height, shape.hot_x, shape.hot_y, shape.display_width)
                    == (picture.width, picture.height, picture.hot_x, picture.hot_y, display_width)
                    && shape.rgba == picture.rgba
            });
            if !same {
                seen.number += 1;
                seen.shape = Some(Arc::new(PointerShape {
                    width: picture.width,
                    height: picture.height,
                    hot_x: picture.hot_x,
                    hot_y: picture.hot_y,
                    display_width,
                    rgba: picture.rgba,
                    name: None,
                }));
            }
        }
        (seen.number, seen.shape.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_picture_gets_a_new_number() {
        let shapes = Shapes::default();
        let picture = |red: u8| Some(Picture { width: 1, height: 1, hot_x: 0, hot_y: 0, rgba: vec![red, 0, 0, 255] });
        assert!(!shapes.readable(|_| None));
        assert!(shapes.readable(|_| picture(1)));
        let (first, shape) = shapes.current(1920, 2.0, |_| picture(1));
        assert_eq!((first, shape.map(|shape| shape.display_width)), (1, Some(1920)));
        assert_eq!(shapes.current(1920, 2.0, |_| picture(9)).0, 1, "the shape is read again only after some time");
        std::thread::sleep(SHAPE_AGE);
        assert_eq!(shapes.current(1920, 2.0, |_| picture(1)).0, 1);
        std::thread::sleep(SHAPE_AGE);
        assert_eq!(shapes.current(1920, 2.0, |_| picture(9)).0, 2);
        std::thread::sleep(SHAPE_AGE);
        assert_eq!(shapes.current(1920, 2.0, |_| None).0, 2, "a failed read keeps the last shape");
    }

    #[test]
    fn an_empty_picture_is_not_a_pointer() {
        assert!(!usable(&Picture { width: 1, height: 1, hot_x: 0, hot_y: 0, rgba: vec![0; 4] }));
        assert!(!usable(&Picture { width: 16, height: 16, hot_x: 0, hot_y: 0, rgba: vec![0; 16 * 16 * 4] }));
        assert!(usable(&Picture { width: 4, height: 4, hot_x: 0, hot_y: 0, rgba: vec![255; 4 * 4 * 4] }));
    }

    #[test]
    fn the_colours_lose_the_alpha_that_was_multiplied_in() {
        let mut pixels = [128, 64, 0, 128, 9, 9, 9, 0, 10, 20, 30, 255];
        straight(&mut pixels);
        assert_eq!(pixels, [255, 128, 0, 128, 0, 0, 0, 0, 10, 20, 30, 255]);
    }
}

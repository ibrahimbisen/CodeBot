//! The parts of `crates/tauri-shell/src/remote_screen/stream.rs` that the app's `video.rs` uses, copied without a
//! change: `Cf`, `CmTime`, `sample_bytes`, and the two fields of `Context` that `video.rs` reads. One addition for the
//! measurement: `sample_bytes` puts the presentation time of the frame (8 bytes) before the data, so the bench knows
//! which picture an encoded frame is, also when the encoder drops a picture.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::atomic::AtomicBool;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CmTime {
    pub value: i64,
    pub timescale: i32,
    pub flags: u32,
    pub epoch: i64,
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetDataBuffer(buffer: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetPresentationTimeStamp(buffer: *mut c_void) -> CmTime;
    fn CMBlockBufferGetDataLength(buffer: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(buffer: *mut c_void, offset: usize, length: usize, destination: *mut c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

pub struct Cf(pub *mut c_void);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

pub fn sample_bytes(sample: *mut c_void) -> Option<Vec<u8>> {
    unsafe {
        let block = CMSampleBufferGetDataBuffer(sample);
        if block.is_null() {
            return None;
        }
        let length = CMBlockBufferGetDataLength(block);
        let mut bytes = vec![0u8; 8 + length];
        bytes[..8].copy_from_slice(&CMSampleBufferGetPresentationTimeStamp(sample).value.to_be_bytes());
        (CMBlockBufferCopyDataBytes(block, 0, length, bytes.as_mut_ptr().add(8).cast()) == 0 && length > 0).then_some(bytes)
    }
}

pub struct Context {
    pub video: Option<super::video::Video>,
    pub stopped: AtomicBool,
}

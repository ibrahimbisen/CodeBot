use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource};
use windows::core::Interface;

use super::displays::{Monitor, find};
use super::failure;
use super::second::{SecondCapture, only_second};
use crate::pointer::{Kind, Shape};

/// With no first picture after this time, the second capture starts.
const FIRST_PICTURE_PATIENCE: Duration = Duration::from_millis(300);
/// With no new picture for this time the display can be asleep, so the second capture starts too.
const QUIET_PATIENCE: Duration = Duration::from_secs(3);

#[derive(Clone, Default)]
pub(crate) struct PointerState {
    pub visible: bool,
    pub x: i32,
    pub y: i32,
    pub shape: Option<Arc<Shape>>,
    pub shape_number: u64,
}

pub(crate) struct Duplication {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub monitor: Monitor,
    pub size: (u32, u32),
    pub video_support: bool,
    pub pointer: PointerState,
    duplication: Option<IDXGIOutputDuplication>,
    holding: bool,
    shape_bytes: Vec<u8>,
    output: IDXGIOutput1,
    second: Option<SecondCapture>,
    second_tried: bool,
    only_second: bool,
    has_picture: bool,
    last_picture: Instant,
}

pub(crate) enum Reopened {
    NotYet,
    Same,
    Changed,
}

pub(crate) enum Next {
    Picture { texture: ID3D11Texture2D, picture_changed: bool, pointer_changed: bool },
    Nothing,
    Lost,
}

impl Duplication {
    pub fn open(monitor_id: &str) -> Result<Self, String> {
        let found = find(monitor_id).ok_or_else(|| "That display is not connected now.".to_string())?;
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
        let create = |flags| {
            let mut device = None;
            let mut context = None;
            let made = unsafe {
                D3D11CreateDevice(&found.adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, Some(&levels), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
            };
            made.map(|()| device.zip(context))
        };
        let (video_support, pair) = match create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT) {
            Ok(pair) => (true, pair),
            Err(_) => (false, create(D3D11_CREATE_DEVICE_BGRA_SUPPORT).map_err(|error| failure("The start of the graphics card", &error))?),
        };
        let (device, context) = pair.ok_or_else(|| "The graphics card gave no device.".to_string())?;
        if let Ok(threads) = context.cast::<ID3D11Multithread>() {
            let _ = unsafe { threads.SetMultithreadProtected(true) };
        }
        let duplication = unsafe { found.output.DuplicateOutput(&device) }.map_err(|error| failure("The screen capture of the display", &error))?;
        let description = unsafe { duplication.GetDesc() };
        let size = (description.ModeDesc.Width, description.ModeDesc.Height);
        if size.0 == 0 || size.1 == 0 {
            return Err("The display has no size.".into());
        }
        Ok(Self { device, context, monitor: found.monitor, size, video_support, pointer: PointerState::default(), duplication: Some(duplication), holding: false, shape_bytes: Vec::new(), output: found.output, second: None, second_tried: false, only_second: only_second(), has_picture: false, last_picture: Instant::now() })
    }

    pub fn reopen(&mut self) -> Result<Reopened, String> {
        self.release();
        self.duplication = None;
        self.second = None;
        self.second_tried = false;
        self.has_picture = false;
        self.last_picture = Instant::now();
        let found = find(&self.monitor.id).ok_or_else(|| "That display is not connected now.".to_string())?;
        if found.monitor.adapter.luid != self.monitor.adapter.luid {
            let id = self.monitor.id.clone();
            *self = Self::open(&id)?;
            return Ok(Reopened::Changed);
        }
        let duplication = unsafe { found.output.DuplicateOutput(&self.device) }.map_err(|error| failure("The screen capture of the display", &error))?;
        let description = unsafe { duplication.GetDesc() };
        let size = (description.ModeDesc.Width, description.ModeDesc.Height);
        if size.0 == 0 || size.1 == 0 {
            return Err("The display has no size.".into());
        }
        let changed = size != self.size;
        self.duplication = Some(duplication);
        self.size = size;
        self.monitor = found.monitor;
        self.output = found.output;
        Ok(if changed { Reopened::Changed } else { Reopened::Same })
    }

    pub fn release(&mut self) {
        if self.holding
            && let Some(duplication) = &self.duplication
        {
            let _ = unsafe { duplication.ReleaseFrame() };
        }
        self.holding = false;
    }

    /// Starts the second capture when Desktop Duplication gives no pictures.
    fn watch(&mut self) {
        let patience = if self.has_picture { QUIET_PATIENCE } else { FIRST_PICTURE_PATIENCE };
        if self.second_tried || (!self.only_second && self.last_picture.elapsed() < patience) {
            return;
        }
        self.second_tried = true;
        self.second = SecondCapture::start(&self.output, &self.device, self.size, !self.has_picture);
    }

    fn took_picture(&mut self) {
        self.has_picture = true;
        self.last_picture = Instant::now();
    }

    pub fn next(&mut self, timeout_ms: u32) -> Next {
        self.release();
        self.watch();
        if let Some(texture) = self.second.as_mut().and_then(SecondCapture::next) {
            self.took_picture();
            return Next::Picture { texture, picture_changed: true, pointer_changed: false };
        }
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let Some(duplication) = self.duplication.clone() else { return Next::Lost };
        if let Err(error) = unsafe { duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            return if error.code() == DXGI_ERROR_WAIT_TIMEOUT { Next::Nothing } else { Next::Lost };
        }
        self.holding = true;
        let pointer_changed = self.read_pointer(&duplication, &info);
        let Some(texture) = resource.and_then(|resource| resource.cast::<ID3D11Texture2D>().ok()).filter(|_| !self.only_second) else {
            self.release();
            return Next::Nothing;
        };
        self.took_picture();
        Next::Picture { texture, picture_changed: info.LastPresentTime != 0 || info.AccumulatedFrames > 0, pointer_changed }
    }

    fn read_pointer(&mut self, duplication: &IDXGIOutputDuplication, info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
        if info.LastMouseUpdateTime == 0 {
            return false;
        }
        let before = (self.pointer.visible, self.pointer.x, self.pointer.y, self.pointer.shape_number);
        self.pointer.visible = info.PointerPosition.Visible.as_bool();
        if self.pointer.visible {
            self.pointer.x = info.PointerPosition.Position.x;
            self.pointer.y = info.PointerPosition.Position.y;
        }
        if info.PointerShapeBufferSize > 0 {
            self.shape_bytes.resize(info.PointerShapeBufferSize as usize, 0);
            let mut needed = 0u32;
            let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
            let read = unsafe { duplication.GetFramePointerShape(info.PointerShapeBufferSize, self.shape_bytes.as_mut_ptr().cast(), &mut needed, &mut shape) };
            if read.is_ok()
                && let Some(kind) = Kind::of(shape.Type)
                && let Some(found) = Shape::read(kind, shape.Width, shape.Height, shape.Pitch, (shape.HotSpot.x, shape.HotSpot.y), &self.shape_bytes)
            {
                self.pointer.shape = Some(Arc::new(found));
                self.pointer.shape_number += 1;
            }
        }
        before != (self.pointer.visible, self.pointer.x, self.pointer.y, self.pointer.shape_number)
    }
}

impl Drop for Duplication {
    fn drop(&mut self) {
        self.release();
    }
}

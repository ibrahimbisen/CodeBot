//! The second capture of a display: Windows.Graphics.Capture. Desktop Duplication gives no pictures while Windows
//! shows the desktop on no real display (the monitor is off, asleep or not connected). This capture does.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Foundation::Metadata::ApiInformation;
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIOutput1};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{Interface, factory, h};

const PICTURES: i32 = 2;

static USED: AtomicBool = AtomicBool::new(false);

/// Whether a capture since the start of the app used this method.
pub fn second_capture_used() -> bool {
    USED.load(Ordering::SeqCst)
}

/// `CODEBOT_REMOTE_CAPTURE=graphics`: the pictures come only from this capture.
pub(crate) fn only_second() -> bool {
    std::env::var("CODEBOT_REMOTE_CAPTURE").is_ok_and(|value| value.trim() == "graphics")
}

pub(crate) struct SecondCapture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: (u32, u32),
    /// The picture in use: Windows can draw in it again after it is closed.
    held: Option<Direct3D11CaptureFrame>,
}

/// Keeps the Windows Runtime loaded while the app runs. Without this it unloads when the last capture thread ends, and
/// the factories that the `windows` crate keeps point to nothing at the next capture.
fn keep_runtime() {
    static KEPT: OnceLock<()> = OnceLock::new();
    KEPT.get_or_init(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

fn has(property: &windows::core::HSTRING) -> bool {
    ApiInformation::IsPropertyPresent(h!("Windows.Graphics.Capture.GraphicsCaptureSession"), property).unwrap_or(false)
}

impl SecondCapture {
    /// `None` when Windows does not support it, or (without `border_allowed`) when Windows would draw its yellow border.
    pub fn start(output: &IDXGIOutput1, device: &ID3D11Device, size: (u32, u32), border_allowed: bool) -> Option<Self> {
        keep_runtime();
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return None;
        }
        let monitor = unsafe { output.GetDesc() }.ok()?.Monitor;
        let items = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().ok()?;
        let item: GraphicsCaptureItem = unsafe { items.CreateForMonitor(monitor) }.ok()?;
        let device: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>().ok()?) }.ok()?.cast().ok()?;
        let area = item.Size().ok()?;
        if (u32::try_from(area.Width).ok()?, u32::try_from(area.Height).ok()?) != size {
            return None;
        }
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, PICTURES, area).ok()?;
        let session = pool.CreateCaptureSession(&item).ok()?;
        let made = Self { pool, session, size, held: None };
        let borderless = has(h!("IsBorderRequired")) && made.session.SetIsBorderRequired(false).is_ok();
        if !borderless && !border_allowed {
            return None;
        }
        if has(h!("IsCursorCaptureEnabled")) {
            let _ = made.session.SetIsCursorCaptureEnabled(false);
        }
        made.session.StartCapture().ok()?;
        USED.store(true, Ordering::SeqCst);
        Some(made)
    }

    /// The newest picture, if there is a new one. It stays valid until the next call.
    pub fn next(&mut self) -> Option<ID3D11Texture2D> {
        let mut newest = None;
        self.close_held();
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            self.close_held();
            newest = frame
                .Surface()
                .and_then(|surface| surface.cast::<IDirect3DDxgiInterfaceAccess>())
                .and_then(|access| unsafe { access.GetInterface::<ID3D11Texture2D>() })
                .ok();
            self.held = Some(frame);
        }
        newest.filter(|texture| {
            let mut description = D3D11_TEXTURE2D_DESC::default();
            unsafe { texture.GetDesc(&mut description) };
            (description.Width, description.Height) == self.size
        })
    }

    fn close_held(&mut self) {
        if let Some(frame) = self.held.take() {
            let _ = frame.Close();
        }
    }
}

impl Drop for SecondCapture {
    fn drop(&mut self) {
        self.close_held();
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::core::Interface;

use super::failure;
use crate::pointer::Shape;

const TARGETS: usize = 6;
const FULL_RANGE_RGB: u32 = 0;
const BT709_VIDEO_RANGE: u32 = 0b01_0100;

fn texture(device: &ID3D11Device, size: (u32, u32), format: DXGI_FORMAT, staging: bool, bind: u32) -> Result<ID3D11Texture2D, String> {
    let description = D3D11_TEXTURE2D_DESC {
        Width: size.0,
        Height: size.1,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
        BindFlags: bind,
        CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
        MiscFlags: 0,
    };
    let mut made = None;
    unsafe { device.CreateTexture2D(&description, None, Some(&mut made)) }.map_err(|error| failure("A texture of the graphics card", &error))?;
    made.ok_or_else(|| "The graphics card gave no texture.".to_string())
}

fn read_rows(context: &ID3D11DeviceContext, staging: &ID3D11Texture2D, size: (u32, u32), into: &mut Vec<u8>) -> bool {
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    if unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() || mapped.pData.is_null() {
        return false;
    }
    let row = size.0 as usize * 4;
    let pitch = mapped.RowPitch as usize;
    into.clear();
    into.reserve(row * size.1 as usize);
    if pitch >= row {
        for line in 0..size.1 as usize {
            let from = unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(line * pitch), row) };
            into.extend_from_slice(from);
        }
    }
    unsafe { context.Unmap(staging, 0) };
    into.len() == row * size.1 as usize
}

pub(crate) struct Readback {
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    size: (u32, u32),
    pub bytes: Vec<u8>,
}

impl Readback {
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, size: (u32, u32)) -> Result<Self, String> {
        Ok(Self { context: context.clone(), staging: texture(device, size, DXGI_FORMAT_B8G8R8A8_UNORM, true, 0)?, size, bytes: Vec::new() })
    }

    pub fn copy(&mut self, desktop: &ID3D11Texture2D) {
        unsafe { self.context.CopyResource(&self.staging, desktop) };
    }

    pub fn read(&mut self) -> bool {
        read_rows(&self.context, &self.staging, self.size, &mut self.bytes)
    }

    pub fn pitch(&self) -> usize {
        self.size.0 as usize * 4
    }
}

pub(crate) struct Converter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    work: ID3D11Texture2D,
    work_view: ID3D11VideoProcessorInputView,
    targets: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    patch: Option<(ID3D11Texture2D, (u32, u32))>,
    patch_bytes: Vec<u8>,
    source: (u32, u32),
    target: (u32, u32),
}

impl Converter {
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, source: (u32, u32), target: (u32, u32), fps: u32) -> Result<Self, String> {
        let video_device = device.cast::<ID3D11VideoDevice>().map_err(|error| failure("The video part of the graphics card", &error))?;
        let video_context = context.cast::<ID3D11VideoContext>().map_err(|error| failure("The video part of the graphics card", &error))?;
        let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: source.0,
            InputHeight: source.1,
            OutputFrameRate: rate,
            OutputWidth: target.0,
            OutputHeight: target.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = unsafe { video_device.CreateVideoProcessorEnumerator(&content) }.map_err(|error| failure("The video processor list", &error))?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }.map_err(|error| failure("The video processor", &error))?;
        let bind = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        let work = texture(device, source, DXGI_FORMAT_B8G8R8A8_UNORM, false, bind)?;
        let input = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut work_view = None;
        unsafe { video_device.CreateVideoProcessorInputView(&work, &enumerator, &input, Some(&mut work_view)) }
            .map_err(|error| failure("The input of the video processor", &error))?;
        let work_view = work_view.ok_or_else(|| "The video processor gave no input.".to_string())?;
        unsafe {
            video_context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            video_context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: FULL_RANGE_RGB });
            video_context.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: BT709_VIDEO_RANGE });
        }
        let mut converter = Self {
            device: device.clone(),
            context: context.clone(),
            video_device,
            video_context,
            enumerator,
            processor,
            work,
            work_view,
            targets: Vec::new(),
            next: 0,
            patch: None,
            patch_bytes: Vec::new(),
            source,
            target,
        };
        for _ in 0..TARGETS {
            let made = converter.new_target()?;
            converter.targets.push(made);
        }
        Ok(converter)
    }

    fn new_target(&self) -> Result<(ID3D11Texture2D, ID3D11VideoProcessorOutputView), String> {
        let target = texture(&self.device, self.target, DXGI_FORMAT_NV12, false, D3D11_BIND_RENDER_TARGET.0 as u32)?;
        let output = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        unsafe { self.video_device.CreateVideoProcessorOutputView(&target, &self.enumerator, &output, Some(&mut view)) }
            .map_err(|error| failure("The output of the video processor", &error))?;
        Ok((target, view.ok_or_else(|| "The video processor gave no output.".to_string())?))
    }

    pub fn take(&mut self, desktop: &ID3D11Texture2D) {
        unsafe { self.context.CopyResource(&self.work, desktop) };
    }

    pub fn draw_pointer(&mut self, shape: &Shape, x: i32, y: i32) {
        let left = x.max(0);
        let top = y.max(0);
        let right = (x + shape.width as i32).min(self.source.0 as i32);
        let bottom = (y + shape.height as i32).min(self.source.1 as i32);
        if right <= left || bottom <= top {
            return;
        }
        let size = ((right - left) as u32, (bottom - top) as u32);
        if self.patch.as_ref().is_none_or(|(_, made)| *made != size) {
            let Ok(staging) = texture(&self.device, size, DXGI_FORMAT_B8G8R8A8_UNORM, true, 0) else { return };
            self.patch = Some((staging, size));
        }
        let Some((staging, _)) = self.patch.as_ref() else { return };
        let area = D3D11_BOX { left: left as u32, top: top as u32, front: 0, right: right as u32, bottom: bottom as u32, back: 1 };
        unsafe { self.context.CopySubresourceRegion(staging, 0, 0, 0, 0, &self.work, 0, Some(&area)) };
        if !read_rows(&self.context, staging, size, &mut self.patch_bytes) {
            return;
        }
        let pitch = size.0 as usize * 4;
        shape.draw(&mut self.patch_bytes, pitch, size, x - left, y - top);
        unsafe { self.context.UpdateSubresource(&self.work, 0, Some(&area), self.patch_bytes.as_ptr().cast(), pitch as u32, 0) };
    }

    pub fn convert(&mut self) -> Result<ID3D11Texture2D, String> {
        let (target, view) = &self.targets[self.next];
        self.next = (self.next + 1) % self.targets.len();
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(self.work_view.clone())),
            ..Default::default()
        };
        let mut streams = [stream];
        let drawn = unsafe { self.video_context.VideoProcessorBlt(&self.processor, view, 0, &streams) };
        unsafe { ManuallyDrop::drop(&mut streams[0].pInputSurface) };
        drawn.map_err(|error| failure("The change of the picture to video colors", &error))?;
        Ok(target.clone())
    }
}

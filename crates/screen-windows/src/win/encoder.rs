use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264EncoderMFT, CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer, IMFActivate, IMFAsyncCallback, IMFAsyncCallback_Impl,
    IMFAsyncResult, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform, METransformHaveOutput,
    METransformNeedInput, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY, MF_MT_ALL_SAMPLES_INDEPENDENT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_LEVEL, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_LITE, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_HARDWARE_VENDOR_ID_Attribute,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnum2, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoTransferMatrix_BT709,
    eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_High, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, IUnknownImpl, Interface, PWSTR, Ref, implement};

use super::displays::Adapter;
use super::failure;
use crate::h264;

const KEY_PICTURE_SECONDS: u32 = 60;
const SMALLEST_KBPS: u32 = 500;
const SMALLEST_BUFFER_BYTES: u32 = 160_000;
const LARGEST_BUFFER_BYTES: u32 = 700_000;
const LEVEL_NEEDED_KBPS: u32 = 60_000;
const LEVEL_5_1: u32 = 51;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EncoderKind {
    Hardware,
    Software,
}

pub struct EncodedFrame {
    pub width: u32,
    pub height: u32,
    pub key: bool,
    pub description: Option<Arc<Vec<u8>>>,
    pub data: Vec<u8>,
}

pub(crate) type FrameSink = Box<dyn FnMut(EncodedFrame) -> bool + Send>;

pub(crate) fn start_media() -> bool {
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.is_ok())
}

#[derive(Clone, Copy)]
pub(crate) struct Settings {
    pub size: (u32, u32),
    pub fps: u32,
    pub kbps: u32,
}

struct Parameters {
    sequence: Option<Vec<u8>>,
    picture: Option<Vec<u8>>,
    description: Option<Arc<Vec<u8>>>,
    sink: FrameSink,
}

pub(crate) struct Output {
    width: AtomicU32,
    height: AtomicU32,
    parameters: Mutex<Parameters>,
    open: AtomicBool,
    key_missing: AtomicBool,
    frames: AtomicU32,
}

impl Output {
    pub fn new(sink: FrameSink) -> Arc<Self> {
        Arc::new(Self {
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            parameters: Mutex::new(Parameters { sequence: None, picture: None, description: None, sink }),
            open: AtomicBool::new(true),
            key_missing: AtomicBool::new(false),
            frames: AtomicU32::new(0),
        })
    }

    pub fn resize(&self, size: (u32, u32)) {
        let mut parameters = self.parameters.lock().unwrap_or_else(PoisonError::into_inner);
        parameters.sequence = None;
        parameters.picture = None;
        parameters.description = None;
        self.width.store(size.0, Ordering::SeqCst);
        self.height.store(size.1, Ordering::SeqCst);
        self.frames.store(0, Ordering::SeqCst);
    }

    fn size(&self) -> (u32, u32) {
        (self.width.load(Ordering::SeqCst), self.height.load(Ordering::SeqCst))
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }

    pub fn frames(&self) -> u32 {
        self.frames.load(Ordering::SeqCst)
    }

    pub fn take_key_missing(&self) -> bool {
        self.key_missing.swap(false, Ordering::SeqCst)
    }

    fn stream(&self, bytes: &[u8]) {
        let found = h264::picture(bytes);
        let mut parameters = self.parameters.lock().unwrap_or_else(PoisonError::into_inner);
        let mut changed = false;
        if let Some(sequence) = found.sequence
            && parameters.sequence.as_ref() != Some(&sequence)
        {
            parameters.sequence = Some(sequence);
            changed = true;
        }
        if let Some(picture) = found.parameters
            && parameters.picture.as_ref() != Some(&picture)
        {
            parameters.picture = Some(picture);
            changed = true;
        }
        if changed && let (Some(sequence), Some(picture)) = (&parameters.sequence, &parameters.picture) {
            parameters.description = h264::description(sequence, picture).map(Arc::new);
        }
        if found.data.is_empty() {
            return;
        }
        let description = if found.key { parameters.description.clone() } else { None };
        if found.key && description.is_none() {
            self.key_missing.store(true, Ordering::SeqCst);
            return;
        }
        self.frames.fetch_add(1, Ordering::SeqCst);
        let (width, height) = self.size();
        let frame = EncodedFrame { width, height, key: found.key, description, data: found.data };
        if !(parameters.sink)(frame) {
            self.open.store(false, Ordering::SeqCst);
        }
    }

    fn sample(&self, sample: &IMFSample) {
        let Ok(buffer) = (unsafe { sample.ConvertToContiguousBuffer() }) else { return };
        let mut bytes = std::ptr::null_mut();
        let mut length = 0u32;
        if unsafe { buffer.Lock(&mut bytes, None, Some(&mut length)) }.is_err() {
            return;
        }
        if !bytes.is_null() && length > 0 {
            self.stream(unsafe { std::slice::from_raw_parts(bytes, length as usize) });
        }
        let _ = unsafe { buffer.Unlock() };
    }
}

fn buffer_bytes(bits_per_second: u32) -> u32 {
    let quarter_second = bits_per_second / 8 / 4;
    (bits_per_second / 8 / 20).clamp(SMALLEST_BUFFER_BYTES, LARGEST_BUFFER_BYTES).min(quarter_second)
}

fn pair(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

fn media_type(subtype: &GUID, settings: &Settings) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(settings.size.0, settings.size.1))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(settings.fps, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(kind)
    }
}

fn output_type(settings: &Settings, profile: u32) -> windows::core::Result<IMFMediaType> {
    let kind = media_type(&MFVideoFormat_H264, settings)?;
    unsafe {
        kind.SetUINT32(&MF_MT_AVG_BITRATE, settings.kbps.max(SMALLEST_KBPS) * 1_000)?;
        kind.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
    }
    Ok(kind)
}

fn input_type(settings: &Settings) -> windows::core::Result<IMFMediaType> {
    let kind = media_type(&MFVideoFormat_NV12, settings)?;
    unsafe {
        kind.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        let _ = kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    }
    Ok(kind)
}

struct AsyncState {
    transform: IMFTransform,
    generator: IMFMediaEventGenerator,
    output: Arc<Output>,
    credits: AtomicU32,
    stopped: AtomicBool,
    failed: AtomicBool,
}

unsafe impl Send for AsyncState {}
unsafe impl Sync for AsyncState {}

#[implement(IMFAsyncCallback)]
struct Events {
    state: Arc<AsyncState>,
}

impl IMFAsyncCallback_Impl for Events_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(windows::Win32::Foundation::E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Ref<'_, IMFAsyncResult>) -> windows::core::Result<()> {
        let state = &self.state;
        let event = match unsafe { state.generator.EndGetEvent(result.as_ref()) } {
            Ok(event) => event,
            Err(_) => {
                state.failed.store(true, Ordering::SeqCst);
                return Ok(());
            }
        };
        let kind = unsafe { event.GetType() }.unwrap_or(0);
        if kind == METransformNeedInput.0 as u32 {
            state.credits.fetch_add(1, Ordering::SeqCst);
        } else if kind == METransformHaveOutput.0 as u32 && take_output(&state.transform, &state.output, true).is_err() {
            state.failed.store(true, Ordering::SeqCst);
        }
        if !state.stopped.load(Ordering::SeqCst) {
            let callback: IMFAsyncCallback = self.to_interface();
            if unsafe { state.generator.BeginGetEvent(&callback, None) }.is_err() {
                state.failed.store(true, Ordering::SeqCst);
            }
        }
        Ok(())
    }
}

fn take_output(transform: &IMFTransform, output: &Output, once: bool) -> windows::core::Result<()> {
    loop {
        let info = unsafe { transform.GetOutputStreamInfo(0) }?;
        let provides = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32 != 0;
        let sample = if provides {
            None
        } else {
            let sample = unsafe { MFCreateSample() }?;
            let (width, height) = output.size();
            let room = info.cbSize.max(width * height * 2).max(64 * 1024);
            unsafe { sample.AddBuffer(&MFCreateMemoryBuffer(room)?) }?;
            Some(sample)
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
        let mut status = 0u32;
        let result = unsafe { transform.ProcessOutput(0, &mut buffers, &mut status) };
        let sample = unsafe { ManuallyDrop::take(&mut buffers[0].pSample) };
        unsafe { ManuallyDrop::drop(&mut buffers[0].pEvents) };
        match result {
            Ok(()) => {
                if let Some(sample) = sample {
                    output.sample(&sample);
                }
                if once {
                    return Ok(());
                }
            }
            Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
            Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let kind = unsafe { transform.GetOutputAvailableType(0, 0) }?;
                unsafe { transform.SetOutputType(0, &kind, 0) }?;
                read_header(transform, output);
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_header(transform: &IMFTransform, output: &Output) {
    let Ok(kind) = (unsafe { transform.GetOutputCurrentType(0) }) else { return };
    let Ok(size) = (unsafe { kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }) else { return };
    let mut bytes = vec![0u8; size as usize];
    if size > 0 && unsafe { kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut bytes, None) }.is_ok() {
        output.stream(&bytes);
    }
}

pub(crate) enum Picture<'a> {
    Texture(&'a ID3D11Texture2D),
    Nv12(&'a [u8]),
}

pub(crate) struct Encoder {
    pub name: String,
    pub kind: EncoderKind,
    transform: IMFTransform,
    codec: Option<ICodecAPI>,
    activate: Option<IMFActivate>,
    _manager: Option<IMFDXGIDeviceManager>,
    asynchronous: Option<Arc<AsyncState>>,
    output: Arc<Output>,
    settings: Settings,
    kbps: u32,
    started: Instant,
    last_time: i64,
}

fn set(codec: &ICodecAPI, name: &GUID, value: VARIANT) -> bool {
    unsafe { codec.SetValue(name, &value) }.is_ok()
}

fn friendly_name(attributes: &IMFAttributes) -> Option<String> {
    let mut text = PWSTR::null();
    let mut length = 0u32;
    unsafe { attributes.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length) }.ok()?;
    if text.is_null() {
        return None;
    }
    let name = unsafe { text.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(text.0.cast())) };
    name.filter(|name| !name.trim().is_empty())
}

fn enumerate(flags: MFT_ENUM_FLAG, adapter: Option<&Adapter>) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    let mut by_card = false;
    if let Some(adapter) = adapter {
        let mut attributes = None;
        let mut luid = [0u8; 8];
        luid[..4].copy_from_slice(&adapter.luid.0.to_le_bytes());
        luid[4..].copy_from_slice(&adapter.luid.1.to_le_bytes());
        by_card = unsafe { MFCreateAttributes(&mut attributes, 1) }.is_ok()
            && attributes.as_ref().is_some_and(|attributes| unsafe { attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid) }.is_ok())
            && unsafe { MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), attributes.as_ref(), &mut list, &mut count) }.is_ok();
    }
    if !by_card {
        list = std::ptr::null_mut();
        count = 0;
        if unsafe { MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count) }.is_err() {
            return Vec::new();
        }
    }
    let mut found = Vec::new();
    if !list.is_null() {
        for index in 0..count as usize {
            if let Some(activate) = unsafe { list.add(index).read() } {
                found.push(activate);
            }
        }
        unsafe { CoTaskMemFree(Some(list.cast())) };
    }
    if !by_card && let Some(adapter) = adapter {
        let vendor = format!("VEN_{:04X}", adapter.vendor);
        found.retain(|activate| {
            let mut text = [0u16; 64];
            let read = unsafe { activate.GetString(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, &mut text, None) };
            read.is_err() || super::text_of(&text).eq_ignore_ascii_case(&vendor)
        });
    }
    found
}

pub fn hardware_encoders() -> Vec<String> {
    if !start_media() {
        return Vec::new();
    }
    enumerate(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, None)
        .iter()
        .map(|activate| activate.cast::<IMFAttributes>().ok().and_then(|attributes| friendly_name(&attributes)).unwrap_or_else(|| "Hardware H.264 encoder".into()))
        .collect()
}

pub fn software_encoder_present() -> bool {
    start_media() && unsafe { CoCreateInstance::<_, IMFTransform>(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) }.is_ok()
}

impl Encoder {
    pub fn hardware(adapter: &Adapter, device: &ID3D11Device, settings: Settings, output: &Arc<Output>) -> Result<Self, String> {
        if !start_media() {
            return Err("Media Foundation is not installed on this Windows.".into());
        }
        if adapter.software {
            return Err("the display is not on a graphics card".into());
        }
        let candidates = enumerate(MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, Some(adapter));
        if candidates.is_empty() {
            return Err(format!("{} has no hardware H.264 encoder", adapter.name));
        }
        let mut problem = String::new();
        for activate in candidates {
            let name = activate.cast::<IMFAttributes>().ok().and_then(|attributes| friendly_name(&attributes)).unwrap_or_else(|| "Hardware H.264 encoder".into());
            let made = unsafe { activate.ActivateObject::<IMFTransform>() }
                .map_err(|error| failure("The start of the hardware encoder", &error))
                .and_then(|transform| Self::build(transform, Some(activate.clone()), Some(device), name.clone(), settings, output));
            match made {
                Ok(encoder) => return Ok(encoder),
                Err(error) => {
                    let _ = unsafe { activate.ShutdownObject() };
                    problem = format!("{name}: {error}");
                }
            }
        }
        Err(problem)
    }

    pub fn software(settings: Settings, output: &Arc<Output>) -> Result<Self, String> {
        if !start_media() {
            return Err("Media Foundation is not installed on this Windows.".into());
        }
        let transform = unsafe { CoCreateInstance::<_, IMFTransform>(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| failure("The start of the software H.264 encoder of Windows", &error))?;
        Self::build(transform, None, None, "Microsoft H.264 software encoder".into(), settings, output)
    }

    fn build(transform: IMFTransform, activate: Option<IMFActivate>, device: Option<&ID3D11Device>, name: String, settings: Settings, output: &Arc<Output>) -> Result<Self, String> {
        let attributes = unsafe { transform.GetAttributes() }.ok();
        let asynchronous = attributes.as_ref().is_some_and(|attributes| unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0);
        if let Some(attributes) = &attributes {
            if asynchronous {
                unsafe { attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }.map_err(|error| failure("The unlock of the encoder", &error))?;
            }
            let _ = unsafe { attributes.SetUINT32(&MF_LOW_LATENCY, 1) };
        }
        let mut manager = None;
        if let Some(device) = device {
            let mut token = 0u32;
            unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager) }.map_err(|error| failure("The device manager of the encoder", &error))?;
            let made = manager.as_ref().ok_or_else(|| "Windows gave no device manager.".to_string())?;
            unsafe { made.ResetDevice(device, token) }.map_err(|error| failure("The device of the encoder", &error))?;
            unsafe { transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, made.as_raw() as usize) }
                .map_err(|error| failure("The graphics card of the encoder", &error))?;
        }
        let codec = transform.cast::<ICodecAPI>().ok();
        let bits = settings.kbps.max(SMALLEST_KBPS) * 1_000;
        if let Some(codec) = &codec {
            set(codec, &CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
            set(codec, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(bits));
            set(codec, &CODECAPI_AVEncCommonBufferSize, VARIANT::from(buffer_bytes(bits)));
            set(codec, &CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
            set(codec, &CODECAPI_AVEncMPVGOPSize, VARIANT::from(settings.fps * KEY_PICTURE_SECONDS));
            set(codec, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
        }
        let levels = if settings.kbps > LEVEL_NEEDED_KBPS { [Some(LEVEL_5_1), None] } else { [None, None] };
        let typed = [eAVEncH264VProfile_High.0 as u32, eAVEncH264VProfile_Main.0 as u32].into_iter().any(|profile| {
            levels.into_iter().any(|level| {
                output_type(&settings, profile)
                    .and_then(|kind| {
                        if let Some(level) = level {
                            unsafe { kind.SetUINT32(&MF_MT_MPEG2_LEVEL, level) }?;
                        }
                        unsafe { transform.SetOutputType(0, &kind, 0) }
                    })
                    .is_ok()
            })
        });
        if !typed {
            return Err("the encoder does not take this picture size".into());
        }
        input_type(&settings)
            .and_then(|kind| unsafe { transform.SetInputType(0, &kind, 0) })
            .map_err(|error| failure("The input format of the encoder", &error))?;
        if let Some(codec) = &codec {
            set(codec, &CODECAPI_AVLowLatencyMode, VARIANT::from(true));
        }
        read_header(&transform, output);
        unsafe {
            let _ = transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
            let _ = transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
        let state = if asynchronous {
            let generator = transform.cast::<IMFMediaEventGenerator>().map_err(|error| failure("The events of the encoder", &error))?;
            let state = Arc::new(AsyncState {
                transform: transform.clone(),
                generator: generator.clone(),
                output: Arc::clone(output),
                credits: AtomicU32::new(0),
                stopped: AtomicBool::new(false),
                failed: AtomicBool::new(false),
            });
            let callback: IMFAsyncCallback = Events { state: Arc::clone(&state) }.into();
            unsafe { generator.BeginGetEvent(&callback, None) }.map_err(|error| failure("The events of the encoder", &error))?;
            Some(state)
        } else {
            None
        };
        let kind = if device.is_some() { EncoderKind::Hardware } else { EncoderKind::Software };
        Ok(Self { name, kind, transform, codec, activate, _manager: manager, asynchronous: state, output: Arc::clone(output), settings, kbps: settings.kbps, started: Instant::now(), last_time: -1 })
    }

    pub fn ready(&self) -> bool {
        self.asynchronous.as_ref().is_none_or(|state| state.credits.load(Ordering::SeqCst) > 0)
    }

    pub fn failed(&self) -> bool {
        self.asynchronous.as_ref().is_some_and(|state| state.failed.load(Ordering::SeqCst))
    }

    pub fn encode(&mut self, picture: Picture<'_>, key: bool, kbps: u32) -> Result<(), String> {
        let kbps = kbps.max(SMALLEST_KBPS);
        if kbps != self.kbps {
            self.kbps = kbps;
            if let Some(codec) = &self.codec {
                set(codec, &CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(kbps * 1_000));
                set(codec, &CODECAPI_AVEncCommonBufferSize, VARIANT::from(buffer_bytes(kbps * 1_000)));
            }
        }
        if key && let Some(codec) = &self.codec {
            set(codec, &CODECAPI_AVEncVideoForceKeyFrame, VARIANT::from(1u32));
        }
        let buffer = match picture {
            Picture::Texture(texture) => {
                let buffer = unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false) }.map_err(|error| failure("The picture for the encoder", &error))?;
                if let Ok(flat) = buffer.cast::<IMF2DBuffer>()
                    && let Ok(length) = unsafe { flat.GetContiguousLength() }
                {
                    let _ = unsafe { buffer.SetCurrentLength(length) };
                }
                buffer
            }
            Picture::Nv12(bytes) => {
                let length = u32::try_from(bytes.len()).map_err(|_| "The picture is too large.".to_string())?;
                let buffer = unsafe { MFCreateMemoryBuffer(length) }.map_err(|error| failure("The picture for the encoder", &error))?;
                let mut target = std::ptr::null_mut();
                unsafe { buffer.Lock(&mut target, None, None) }.map_err(|error| failure("The picture for the encoder", &error))?;
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len()) };
                let _ = unsafe { buffer.Unlock() };
                unsafe { buffer.SetCurrentLength(length) }.map_err(|error| failure("The picture for the encoder", &error))?;
                buffer
            }
        };
        let time = (self.started.elapsed().as_nanos() / 100).min(i64::MAX as u128) as i64;
        let time = time.max(self.last_time + 1);
        self.last_time = time;
        let sample = unsafe { MFCreateSample() }.map_err(|error| failure("The picture for the encoder", &error))?;
        unsafe {
            sample.AddBuffer(&buffer).map_err(|error| failure("The picture for the encoder", &error))?;
            let _ = sample.SetSampleTime(time);
            let _ = sample.SetSampleDuration(10_000_000 / i64::from(self.settings.fps.max(1)));
        }
        if let Some(state) = &self.asynchronous {
            let _ = state.credits.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |credits| credits.checked_sub(1));
        }
        unsafe { self.transform.ProcessInput(0, &sample, 0) }.map_err(|error| failure("The encoder", &error))?;
        if self.asynchronous.is_none() {
            take_output(&self.transform, &self.output, false).map_err(|error| failure("The output of the encoder", &error))?;
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(state) = &self.asynchronous {
            state.stopped.store(true, Ordering::SeqCst);
        }
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Some(activate) = &self.activate {
                let _ = activate.ShutdownObject();
            } else if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

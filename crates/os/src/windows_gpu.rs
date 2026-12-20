//! The GPUs of Windows: the DXGI adapters (`CreateDXGIFactory1`, `EnumAdapters1`) and their use from the
//! "GPU Engine(*)\Utilization Percentage" counters (PDH), as Task Manager shows them. The rules (which adapter
//! counts, the busiest engine) are in machine_devices.rs; here only the calls. Each `unsafe` block has a SAFETY note.
#![allow(unsafe_code)]

use crate::machine_devices::{Adapter, GpuUse, adapter_gpus, engine_use};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::Win32::System::Performance::{
    PDH_FMT, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::core::{PCWSTR, w};

/// The open counter query: a rate counter needs the previous collection, so it lives as long as the sampler.
pub struct EngineCounters {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
}

// SAFETY: a PDH query handle may be used from any thread; the sampler uses it from one thread at a time (a mutex).
unsafe impl Send for EngineCounters {}

impl EngineCounters {
    /// Opens the query and takes its first collection. `None` when the counters do not exist.
    pub fn open() -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: the out pointer is a valid local.
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != 0 {
            return None;
        }
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: `query` is open; the path is a static NUL-terminated string; the out pointer is a valid local.
        let added =
            unsafe { PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut counter) };
        let counters = Self { query, counter };
        // SAFETY: `query` is open.
        (added == 0 && unsafe { PdhCollectQueryData(query) } == 0).then_some(counters)
    }

    /// Collects again and gives each instance's value since the previous collection.
    pub fn sample(&mut self) -> Option<Vec<(String, f64)>> {
        // SAFETY: `query` is open.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return None;
        }
        let (mut size, mut count) = (0u32, 0u32);
        // PDH_FMT_NOCAP100 (0x8000): the sum over the processes is capped later, not each value.
        let format = PDH_FMT(PDH_FMT_DOUBLE.0 | 0x8000);
        // SAFETY: a first call with no buffer asks for the size.
        let status = unsafe { PdhGetFormattedCounterArrayW(self.counter, format, &mut size, &mut count, None) };
        if status != PDH_MORE_DATA || size == 0 {
            return (status == 0).then(Vec::new);
        }
        // u64 words keep the items (with an f64 and pointers) aligned; the names follow them in the same buffer.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let items = buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
        // SAFETY: `buffer` has at least `size` bytes, aligned for the items.
        if unsafe { PdhGetFormattedCounterArrayW(self.counter, format, &mut size, &mut count, Some(items)) } != 0 {
            return None;
        }
        let mut samples = Vec::with_capacity(count as usize);
        for index in 0..count as usize {
            // SAFETY: the call wrote `count` items at `items`; their names point into `buffer`, which still lives.
            let item = unsafe { &*items.add(index) };
            if item.FmtValue.CStatus != 0 {
                continue;
            }
            // SAFETY: `szName` is a NUL-terminated string in `buffer`.
            let Ok(name) = (unsafe { item.szName.to_string() }) else {
                continue;
            };
            // SAFETY: PDH_FMT_DOUBLE fills `doubleValue`.
            samples.push((name, unsafe { item.FmtValue.Anonymous.doubleValue }));
        }
        Some(samples)
    }
}

impl Drop for EngineCounters {
    fn drop(&mut self) {
        // SAFETY: `query` is open and closed once.
        unsafe { PdhCloseQuery(self.query) };
    }
}

/// The DXGI adapters (all of them; `adapter_gpus` drops the software ones).
pub fn adapters() -> Vec<Adapter> {
    // SAFETY: plain COM factory creation; the interface is released when dropped.
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else {
        return Vec::new();
    };
    let mut adapters = Vec::new();
    for index in 0..32 {
        // SAFETY: `factory` is valid; an index past the end gives DXGI_ERROR_NOT_FOUND.
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        // SAFETY: `adapter` is valid.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let end = desc.Description.iter().position(|unit| *unit == 0).unwrap_or(desc.Description.len());
        adapters.push(Adapter {
            name: String::from_utf16_lossy(&desc.Description[..end]),
            luid: (desc.AdapterLuid.HighPart as u32, desc.AdapterLuid.LowPart),
            software: desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0,
            vendor: desc.VendorId,
            device: desc.DeviceId,
        });
    }
    adapters
}

/// The GPUs with their use (`None` when the counters cannot be read). `counters` is opened on the first
/// call only (`Some(None)`: they do not exist here).
pub fn gpus(counters: &mut Option<Option<EngineCounters>>) -> Vec<GpuUse> {
    let adapters = adapters();
    if adapters.is_empty() {
        return Vec::new();
    }
    if counters.is_none() {
        // A rate counter needs two collections: the first reading waits a second, like the CPU one.
        let open = EngineCounters::open();
        if open.is_some() {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        *counters = Some(open);
    }
    let used =
        counters.as_mut().and_then(Option::as_mut).and_then(EngineCounters::sample).map(|samples| engine_use(&samples));
    adapter_gpus(&adapters, used.as_ref())
}

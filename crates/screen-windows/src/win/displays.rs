use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1};
use windows::core::Interface;

use super::text_of;
use crate::mouse::Rect;

const MICROSOFT: u32 = 0x1414;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub luid: (u32, i32),
    pub name: String,
    pub vendor: u32,
    pub software: bool,
}

impl Adapter {
    pub fn vendor_name(&self) -> &'static str {
        match self.vendor {
            0x10DE => "NVIDIA",
            0x1002 | 0x1022 => "AMD",
            0x8086 => "Intel",
            MICROSOFT => "Microsoft",
            _ => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    pub id: String,
    pub label: String,
    pub rect: Rect,
    pub primary: bool,
    pub adapter: Adapter,
    pub rotated: bool,
}

pub(crate) struct Found {
    pub monitor: Monitor,
    pub adapter: IDXGIAdapter1,
    pub output: IDXGIOutput1,
}

fn adapter_of(adapter: &IDXGIAdapter1) -> Option<Adapter> {
    let description = unsafe { adapter.GetDesc1() }.ok()?;
    let software = description.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
    Some(Adapter {
        luid: (description.AdapterLuid.LowPart, description.AdapterLuid.HighPart),
        name: text_of(&description.Description).trim().to_string(),
        vendor: description.VendorId,
        software,
    })
}

fn each_adapter() -> Vec<(IDXGIAdapter1, Adapter)> {
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return Vec::new() };
    let mut found = Vec::new();
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else { break };
        if let Some(described) = adapter_of(&adapter) {
            found.push((adapter, described));
        }
    }
    found
}

pub fn adapters() -> Vec<Adapter> {
    each_adapter().into_iter().map(|(_, adapter)| adapter).collect()
}

pub(crate) fn find_all() -> Vec<Found> {
    let mut found = Vec::new();
    for (adapter, described) in each_adapter() {
        for index in 0.. {
            let Ok(output) = (unsafe { adapter.EnumOutputs(index) }) else { break };
            let Ok(description) = (unsafe { output.GetDesc() }) else { continue };
            if !description.AttachedToDesktop.as_bool() {
                continue;
            }
            let Ok(output) = output.cast::<IDXGIOutput1>() else { continue };
            let area = description.DesktopCoordinates;
            let rect = Rect { x: area.left, y: area.top, width: area.right - area.left, height: area.bottom - area.top };
            if rect.width <= 0 || rect.height <= 0 {
                continue;
            }
            let name = text_of(&description.DeviceName);
            let id = name.trim_start_matches(['\\', '.']).to_string();
            found.push(Found {
                monitor: Monitor {
                    id: if id.is_empty() { format!("OUTPUT{}", found.len() + 1) } else { id },
                    label: String::new(),
                    rect,
                    primary: rect.x == 0 && rect.y == 0,
                    adapter: described.clone(),
                    rotated: description.Rotation.0 > 1,
                },
                adapter: adapter.clone(),
                output,
            });
        }
    }
    found.sort_by_key(|entry| (!entry.monitor.primary, entry.monitor.id.clone()));
    let mut cards: Vec<(u32, i32)> = found.iter().map(|entry| entry.monitor.adapter.luid).collect();
    cards.sort_unstable();
    cards.dedup();
    for (index, entry) in found.iter_mut().enumerate() {
        entry.monitor.label = if cards.len() > 1 {
            format!("Display {} ({})", index + 1, entry.monitor.adapter.name)
        } else {
            format!("Display {}", index + 1)
        };
    }
    found
}

pub(crate) fn find(id: &str) -> Option<Found> {
    find_all().into_iter().find(|entry| entry.monitor.id == id)
}

pub fn monitors() -> Vec<Monitor> {
    find_all().into_iter().map(|entry| entry.monitor).collect()
}

pub fn desk() -> Rect {
    monitors().iter().fold(Rect::default(), |desk, monitor| desk.union(monitor.rect))
}

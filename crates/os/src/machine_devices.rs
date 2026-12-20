//! Every GPU and every real drive of this computer, for the rows of the My computers page (`gpus` and `disks` of
//! `MachineMetrics` / `MachineLoadReading`). The single `gpuPercent` and `disk*` numbers stay for older apps.
//!
//! - GPUs: macOS one `IOAccelerator` of `ioreg` each (its `model` and its "Device Utilization %"); Windows the DXGI
//!   adapters without the software ones (Microsoft Basic Render Driver), their use from the "GPU Engine" counters
//!   (windows_gpu.rs), else `nvidia-smi`; Linux `nvidia-smi`, one line per GPU.
//! - Drives: `sysinfo` lists only local, visible volumes (macOS: browsable, so no snapshots and no hidden system
//!   volumes; Windows: fixed and removable drives). Here also: Windows only drives with a letter and a size (an empty
//!   card reader has none); macOS only `/` and `/Volumes/*`, without the disk images of `hdiutil`.
use serde::Serialize;
use std::collections::BTreeMap;

/// At most this many GPUs and drives in one reading, and this many characters of a name.
pub const MAX_DEVICES: usize = 16;
pub const MAX_NAME: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GpuUse {
    pub name: String,
    pub percent: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveSpace {
    /// The volume name (may be empty on Windows).
    pub name: String,
    /// `C:` on Windows, the mount point elsewhere.
    pub mount: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

fn short_name(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME).collect()
}

fn percent(value: f64) -> Option<u32> {
    (value.is_finite() && value >= 0.0).then(|| value.min(100.0).round() as u32)
}

/// The average of the known percents (the old single `gpuPercent`).
pub fn average_gpu_percent(gpus: &[GpuUse]) -> Option<u32> {
    let known: Vec<u32> = gpus.iter().filter_map(|gpu| gpu.percent).collect();
    if known.is_empty() {
        return None;
    }
    Some((known.iter().map(|value| f64::from(*value)).sum::<f64>() / known.len() as f64).round() as u32)
}

/// `nvidia-smi --query-gpu=name,utilization.gpu --format=csv,noheader,nounits`: `name, percent` per line.
pub fn nvidia_gpus(text: &str) -> Vec<GpuUse> {
    text.lines()
        .filter_map(|line| {
            let (name, value) = line.trim().rsplit_once(',')?;
            let name = short_name(name);
            (!name.is_empty()).then(|| GpuUse { name, percent: value.trim().parse::<f64>().ok().and_then(percent) })
        })
        .take(MAX_DEVICES)
        .collect()
}

/// `ioreg -r -d 1 -w 0 -c IOAccelerator`: one `+-o` block per accelerator, with `"model" = "Apple M4"` (Apple
/// silicon; else the class name) and `"Device Utilization %"=N`.
pub fn darwin_gpus(text: &str) -> Vec<GpuUse> {
    let mut gpus = Vec::new();
    for block in text.split("+-o ").skip(1) {
        let class = block.split_whitespace().next().unwrap_or_default();
        let model = quoted_value(block, "\"model\"");
        let used = number_after(block, "\"Device Utilization %\"");
        if model.is_none() && used.is_none() {
            continue;
        }
        let name = short_name(model.as_deref().unwrap_or(class));
        gpus.push(GpuUse {
            name: if name.is_empty() { "GPU".to_owned() } else { name },
            percent: used.and_then(percent),
        });
    }
    gpus.truncate(MAX_DEVICES);
    gpus
}

fn quoted_value(text: &str, key: &str) -> Option<String> {
    let rest = text[text.find(key)? + key.len()..].trim_start().strip_prefix('=')?.trim_start();
    // `"model" = "Apple M4"` or `<"Apple M4">` (data written as a string).
    let rest = rest.strip_prefix('<').unwrap_or(rest).strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_owned())
}

fn number_after(text: &str, key: &str) -> Option<f64> {
    let rest = text[text.find(key)? + key.len()..].trim_start().strip_prefix('=')?.trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// The LUID of one "GPU Engine" counter instance
/// (`pid_1234_luid_0x00000000_0x0000D1B2_phys_0_eng_3_engtype_3D`) and its engine (`phys_0_eng_3`).
pub fn engine_instance(instance: &str) -> Option<((u32, u32), &str)> {
    let at = instance.find("luid_0x")?;
    let rest = &instance[at + "luid_0x".len()..];
    let high = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    let rest = rest.get(8..)?.strip_prefix("_0x")?;
    let low = u32::from_str_radix(rest.get(..8)?, 16).ok()?;
    let rest = rest.get(8..)?.strip_prefix('_')?;
    let engine = rest.find("_engtype").map_or(rest, |end| &rest[..end]);
    Some(((high, low), engine))
}

/// The use of each adapter, as Task Manager shows it: the busiest engine, each engine the sum over the processes.
pub fn engine_use(samples: &[(String, f64)]) -> BTreeMap<(u32, u32), f64> {
    let mut engines: BTreeMap<((u32, u32), String), f64> = BTreeMap::new();
    for (instance, value) in samples {
        if let (Some((luid, engine)), true) = (engine_instance(instance), value.is_finite() && *value >= 0.0) {
            *engines.entry((luid, engine.to_owned())).or_default() += value;
        }
    }
    let mut adapters: BTreeMap<(u32, u32), f64> = BTreeMap::new();
    for ((luid, _), value) in engines {
        let busiest = adapters.entry(luid).or_default();
        *busiest = busiest.max(value);
    }
    adapters
}

/// One adapter of DXGI: its name, its LUID (high, low) and whether it is a software one.
#[derive(Debug, Clone, PartialEq)]
pub struct Adapter {
    pub name: String,
    pub luid: (u32, u32),
    pub software: bool,
    pub vendor: u32,
    pub device: u32,
}

/// The Microsoft Basic Render Driver (vendor 0x1414, device 0x8c) and every software adapter are no GPU.
pub fn real_adapter(adapter: &Adapter) -> bool {
    !adapter.software && !(adapter.vendor == 0x1414 && adapter.device == 0x8c)
}

/// The real adapters with their use (`None` while the counters have no reading), one per LUID.
pub fn adapter_gpus(adapters: &[Adapter], used: Option<&BTreeMap<(u32, u32), f64>>) -> Vec<GpuUse> {
    let mut seen = Vec::new();
    let mut gpus = Vec::new();
    for adapter in adapters.iter().filter(|adapter| real_adapter(adapter)) {
        if seen.contains(&adapter.luid) {
            continue;
        }
        seen.push(adapter.luid);
        let value = used.map(|used| used.get(&adapter.luid).copied().unwrap_or(0.0));
        gpus.push(GpuUse { name: short_name(&adapter.name), percent: value.and_then(percent) });
    }
    gpus.truncate(MAX_DEVICES);
    gpus
}

/// One volume as `sysinfo` reports it (after its own local and visible filter).
#[derive(Debug, Clone, PartialEq)]
pub struct Volume {
    pub name: String,
    pub mount: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// `C:\` → `C:`; any other mount point (a folder, a volume without letter) is no drive of the list.
pub fn windows_letter(mount: &str) -> Option<String> {
    let mut chars = mount.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':') && matches!(chars.as_str(), "" | "\\"))
        .then(|| format!("{}:", letter.to_ascii_uppercase()))
}

/// The drives of the list on Windows: a letter and a size.
pub fn windows_drives(volumes: &[Volume]) -> Vec<DriveSpace> {
    let mut drives: Vec<DriveSpace> = volumes
        .iter()
        .filter(|volume| volume.total_bytes > 0)
        .filter_map(|volume| {
            Some(DriveSpace {
                name: short_name(&volume.name),
                mount: windows_letter(&volume.mount)?,
                free_bytes: volume.free_bytes.min(volume.total_bytes),
                total_bytes: volume.total_bytes,
            })
        })
        .collect();
    drives.sort_by(|a, b| a.mount.cmp(&b.mount));
    drives.dedup_by(|a, b| a.mount == b.mount);
    drives.truncate(MAX_DEVICES);
    drives
}

/// The volumes of the list on macOS: `/` and `/Volumes/*`, without the ones in `images` (mount points of disk
/// images). `sysinfo` already dropped the network shares, the snapshots and the hidden system volumes.
pub fn darwin_drives(volumes: &[Volume], is_image: impl Fn(&str) -> bool) -> Vec<DriveSpace> {
    let mut drives: Vec<DriveSpace> = volumes
        .iter()
        .filter(|volume| volume.total_bytes > 0)
        .filter(|volume| {
            volume.mount == "/" || volume.mount.strip_prefix("/Volumes/").is_some_and(|rest| !rest.is_empty())
        })
        .filter(|volume| !is_image(&volume.mount))
        .map(|volume| DriveSpace {
            name: short_name(&volume.name),
            mount: volume.mount.chars().take(MAX_NAME * 2).collect(),
            free_bytes: volume.free_bytes.min(volume.total_bytes),
            total_bytes: volume.total_bytes,
        })
        .collect();
    // `/` first, then by name.
    drives.sort_by(|a, b| (a.mount != "/", &a.name).cmp(&(b.mount != "/", &b.name)));
    drives.dedup_by(|a, b| a.mount == b.mount);
    drives.truncate(MAX_DEVICES);
    drives
}

/// The mount points of the disk images that `hdiutil info` lists (`/dev/disk5s1<TAB>Apple_HFS<TAB>/Volumes/X`).
pub fn hdiutil_image_mounts(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.trim_start().starts_with("/dev/disk"))
        .filter_map(|line| {
            line.split('\t').map(str::trim).find(|part| part.starts_with('/') && !part.starts_with("/dev/"))
        })
        .map(str::to_owned)
        .collect()
}

/// The volumes of `sysinfo` now (local and visible ones only).
pub fn sysinfo_volumes() -> Vec<Volume> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .map(|disk| Volume {
            name: disk.name().to_string_lossy().into_owned(),
            mount: disk.mount_point().to_string_lossy().into_owned(),
            free_bytes: disk.available_space(),
            total_bytes: disk.total_space(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_lines() {
        let gpus = nvidia_gpus("NVIDIA GeForce RTX 4070 Ti, 12\nNVIDIA GeForce RTX 5060, [N/A]\n\n, 4\n");
        assert_eq!(
            gpus,
            vec![
                GpuUse { name: "NVIDIA GeForce RTX 4070 Ti".into(), percent: Some(12) },
                GpuUse { name: "NVIDIA GeForce RTX 5060".into(), percent: None },
            ]
        );
        assert_eq!(average_gpu_percent(&gpus), Some(12));
        assert_eq!(nvidia_gpus("Card, 250"), vec![GpuUse { name: "Card".into(), percent: Some(100) }]);
        assert!(nvidia_gpus("no comma").is_empty());
    }

    #[test]
    fn ioreg_blocks() {
        let text = r#"+-o AGXAcceleratorG16X  <class AGXAcceleratorG16X, id 0x1>
    {
      "model" = "Apple M4 Pro"
      "PerformanceStatistics" = {"Device Utilization %"=15,"Renderer Utilization %"=3}
    }
+-o AMDRadeonX6000_AMDNavi14GraphicsAccelerator  <class AMDRadeonX6000_AMDNavi14GraphicsAccelerator>
    {
      "PerformanceStatistics" = {"Device Utilization %" = 40}
    }
+-o IntelAccelerator  <class IntelAccelerator>
    {
      "IOClass" = "IntelAccelerator"
    }
"#;
        assert_eq!(
            darwin_gpus(text),
            vec![
                GpuUse { name: "Apple M4 Pro".into(), percent: Some(15) },
                GpuUse { name: "AMDRadeonX6000_AMDNavi14GraphicsAccelerator".into(), percent: Some(40) },
            ]
        );
        assert!(darwin_gpus("nothing").is_empty());
    }

    #[test]
    fn engine_counters_per_adapter() {
        assert_eq!(
            engine_instance("pid_1234_luid_0x00000000_0x0000D1B2_phys_0_eng_3_engtype_VideoDecode"),
            Some(((0, 0xD1B2), "phys_0_eng_3"))
        );
        assert_eq!(engine_instance("pid_1_luid_0x0_0x1_phys_0"), None);
        let samples = vec![
            ("pid_1_luid_0x00000000_0x0000AAAA_phys_0_eng_0_engtype_3D".to_owned(), 20.0),
            ("pid_2_luid_0x00000000_0x0000AAAA_phys_0_eng_0_engtype_3D".to_owned(), 15.0),
            ("pid_2_luid_0x00000000_0x0000AAAA_phys_0_eng_1_engtype_Copy".to_owned(), 30.0),
            ("pid_3_luid_0x00000000_0x0000BBBB_phys_0_eng_0_engtype_3D".to_owned(), 90.0),
            ("pid_3_luid_0x00000000_0x0000BBBB_phys_0_eng_0_engtype_3D".to_owned(), 30.0),
            ("bad".to_owned(), 50.0),
        ];
        let used = engine_use(&samples);
        assert_eq!(used.get(&(0, 0xAAAA)), Some(&35.0));
        assert_eq!(used.get(&(0, 0xBBBB)), Some(&120.0));
        let adapters = vec![
            Adapter { name: "Card A".into(), luid: (0, 0xAAAA), software: false, vendor: 0x10de, device: 1 },
            Adapter { name: "Card A".into(), luid: (0, 0xAAAA), software: false, vendor: 0x10de, device: 1 },
            Adapter { name: "Card B".into(), luid: (0, 0xBBBB), software: false, vendor: 0x10de, device: 2 },
            Adapter { name: "Idle card".into(), luid: (0, 0xCCCC), software: false, vendor: 0x8086, device: 3 },
            Adapter {
                name: "Microsoft Basic Render Driver".into(),
                luid: (0, 0xDDDD),
                software: false,
                vendor: 0x1414,
                device: 0x8c,
            },
            Adapter { name: "Software".into(), luid: (0, 0xEEEE), software: true, vendor: 1, device: 1 },
        ];
        assert_eq!(
            adapter_gpus(&adapters, Some(&used)),
            vec![
                GpuUse { name: "Card A".into(), percent: Some(35) },
                GpuUse { name: "Card B".into(), percent: Some(100) },
                GpuUse { name: "Idle card".into(), percent: Some(0) },
            ]
        );
        assert!(adapter_gpus(&adapters, None).iter().all(|gpu| gpu.percent.is_none()));
    }

    fn volume(name: &str, mount: &str, total: u64) -> Volume {
        Volume { name: name.into(), mount: mount.into(), free_bytes: total / 4, total_bytes: total }
    }

    #[test]
    fn windows_drive_filter() {
        assert_eq!(windows_letter("c:\\"), Some("C:".into()));
        assert_eq!(windows_letter("D:"), Some("D:".into()));
        assert_eq!(windows_letter("C:\\Mount\\Data"), None);
        assert_eq!(windows_letter("\\\\?\\Volume{x}\\"), None);
        let drives = windows_drives(&[
            volume("Data", "D:\\", 2000),
            volume("", "C:\\", 1000),
            volume("Card", "E:\\", 0),
            volume("Folder", "C:\\Mount\\", 500),
        ]);
        assert_eq!(
            drives,
            vec![
                DriveSpace { name: "".into(), mount: "C:".into(), free_bytes: 250, total_bytes: 1000 },
                DriveSpace { name: "Data".into(), mount: "D:".into(), free_bytes: 500, total_bytes: 2000 },
            ]
        );
    }

    #[test]
    fn darwin_drive_filter() {
        let drives = darwin_drives(
            &[
                volume("Backup", "/Volumes/Backup", 4000),
                volume("System", "/", 1000),
                volume("Installer", "/Volumes/Installer", 300),
                volume("Data", "/System/Volumes/Data", 1000),
                volume("Empty", "/Volumes/Empty", 0),
                volume("Odd", "/private/var/odd", 10),
            ],
            |mount| mount == "/Volumes/Installer",
        );
        assert_eq!(drives.iter().map(|d| d.mount.as_str()).collect::<Vec<_>>(), vec!["/", "/Volumes/Backup"]);
        assert_eq!(
            hdiutil_image_mounts(
                "image-path : /x.dmg\n/dev/disk6\tGUID_partition_scheme\t\n/dev/disk6s1\tApple_HFS\t/Volumes/Install Me\n"
            ),
            vec!["/Volumes/Install Me".to_owned()]
        );
    }
}

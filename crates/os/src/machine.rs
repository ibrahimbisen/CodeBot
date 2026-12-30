//! Machine load for the storage page and the load alerts: port of `MachineMetricsSampler` (src/main/machine-metrics.ts)
//! and `machineLoadReading` (packages/contracts/src/ipc-machine-resources.ts).
//!
//! What is read, per platform, as in the TypeScript code:
//! - disk: the file system that holds the app data folder (`statfs`; Windows `GetDiskFreeSpaceExW`, free = the
//!   volume's free bytes, as libuv reports `bavail` there);
//! - memory: macOS `vm_stat` (anonymous - purgeable + wired + compressed pages are "used"), Linux `/proc/meminfo`
//!   limited by the cgroup v2 memory limit, Windows the free physical memory;
//! - CPU: busy share since the previous reading (the first reading waits one second), on Linux the cgroup v2 CPU
//!   quota when it is lower than the machine;
//! - GPU: macOS `ioreg` "Device Utilization %", Windows DXGI and the GPU Engine counters, elsewhere `nvidia-smi`; the
//!   old single `gpuPercent` is the average of the list. A missing command is remembered and not started again.
//! - `gpus` and `disks`: every GPU and every real drive (machine_devices.rs), for the My computers page.
//!
//! One deliberate difference: the machine CPU share comes from `sysinfo` (the same kernel counters as Node's
//! `os.cpus()`), so a reading is the busy share between two refreshes of the sampler's own `System`.
pub use crate::machine_devices::{DriveSpace, GpuUse};
use crate::machine_devices;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const VM_STAT_TIMEOUT: Duration = Duration::from_secs(5);
const GPU_READ_TIMEOUT: Duration = Duration::from_secs(3);
const CPU_FIRST_SAMPLE: Duration = Duration::from_secs(1);
/// `Number.MAX_SAFE_INTEGER`: the TypeScript reader drops disk numbers above it.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// `MachineMetrics` of the IPC contract. Every field is always present (`null` when unknown).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineMetrics {
    pub disk_used_bytes: Option<u64>,
    pub disk_free_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub cpu_percent: Option<u32>,
    pub cpu_millicores: u64,
    pub gpu_percent: Option<u32>,
    pub gpus: Vec<GpuUse>,
    pub disks: Vec<DriveSpace>,
    pub checked_at: String,
}

/// `MachineLoadReading` of the IPC contract.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineLoadReading {
    pub cpu_percent: Option<u32>,
    pub cpu_millicores: u64,
    pub memory_available_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub gpu_percent: Option<u32>,
    pub gpus: Vec<GpuUse>,
    pub disks: Vec<DriveSpace>,
}

/// Port of `machineLoadReading`.
pub fn load_reading(metrics: &MachineMetrics) -> MachineLoadReading {
    MachineLoadReading {
        cpu_percent: metrics.cpu_percent,
        cpu_millicores: metrics.cpu_millicores,
        memory_available_bytes: metrics.memory_available_bytes,
        memory_total_bytes: metrics.memory_total_bytes,
        gpu_percent: metrics.gpu_percent,
        gpus: metrics.gpus.clone(),
        disks: metrics.disks.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiskReading {
    pub used_bytes: u64,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MemoryReading {
    pub available_bytes: u64,
    pub total_bytes: u64,
}

/// One CPU reading. `Machine` is a refresh of the sampler's `System`; `Cgroup` is `usage_usec` of a limited unit.
#[derive(Debug, Clone, Copy, PartialEq)]
enum CpuSample {
    Machine { at: Instant, cores: f64 },
    Cgroup { at: Instant, busy_usec: f64, cores: f64 },
}

impl CpuSample {
    fn at(&self) -> Instant {
        match self {
            Self::Machine { at, .. } | Self::Cgroup { at, .. } => *at,
        }
    }

    fn cores(&self) -> f64 {
        match self {
            Self::Machine { cores, .. } | Self::Cgroup { cores, .. } => *cores,
        }
    }

    fn limited(&self) -> bool {
        matches!(self, Self::Cgroup { .. })
    }

    fn same_kind(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Machine { .. }, Self::Machine { .. }) | (Self::Cgroup { .. }, Self::Cgroup { .. })
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CpuShare {
    pub share: Option<f64>,
    pub cores: f64,
    pub limited: bool,
}

struct CpuState {
    system: sysinfo::System,
    previous: Option<CpuSample>,
}

/// Port of `MachineMetricsSampler`. Keep one per caller that wants its own CPU deltas (the TypeScript app has one for
/// the storage page and one for the alerts). Readings of one sampler run one at a time.
pub struct MachineSampler {
    data_path: PathBuf,
    cpu: Mutex<CpuState>,
    gpu_missing: Mutex<bool>,
    #[cfg(windows)]
    gpu_counters: std::sync::Arc<std::sync::Mutex<Option<Option<crate::windows_gpu::EngineCounters>>>>,
    /// macOS: the mount points of disk images, by the list of `/Volumes` mount points they were read for.
    images: Mutex<(Vec<String>, Vec<String>)>,
}

impl MachineSampler {
    pub fn new(data_path: impl Into<PathBuf>) -> Self {
        Self {
            data_path: data_path.into(),
            cpu: Mutex::new(CpuState { system: sysinfo::System::new(), previous: None }),
            gpu_missing: Mutex::new(false),
            #[cfg(windows)]
            gpu_counters: Default::default(),
            images: Mutex::new((Vec::new(), Vec::new())),
        }
    }

    pub fn data_path(&self) -> &Path {
        &self.data_path
    }

    /// Port of `MachineMetricsSampler.read`: the four readings run at the same time.
    pub async fn read(&self) -> MachineMetrics {
        let path = self.data_path.clone();
        let disk = async move { tokio::task::spawn_blocking(move || read_disk(&path)).await.ok().flatten() };
        let (disk, memory, (cpu_percent, cores), gpus, disks) =
            tokio::join!(disk, read_memory(), self.cpu(), self.gpus(), self.disks());
        MachineMetrics {
            disk_used_bytes: disk.map(|d| d.used_bytes),
            disk_free_bytes: disk.map(|d| d.free_bytes),
            disk_total_bytes: disk.map(|d| d.total_bytes),
            memory_available_bytes: memory.map(|m| m.available_bytes),
            memory_total_bytes: memory.map(|m| m.total_bytes),
            cpu_percent,
            cpu_millicores: (cores * 1000.0).round() as u64,
            gpu_percent: machine_devices::average_gpu_percent(&gpus),
            gpus,
            disks,
            checked_at: iso_time(SystemTime::now()),
        }
    }

    async fn gpus(&self) -> Vec<GpuUse> {
        #[cfg(windows)]
        {
            let counters = std::sync::Arc::clone(&self.gpu_counters);
            let gpus = tokio::task::spawn_blocking(move || {
                let mut counters = counters.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                crate::windows_gpu::gpus(&mut counters)
            })
            .await
            .unwrap_or_default();
            if !gpus.is_empty() {
                return gpus;
            }
        }
        let mut missing = self.gpu_missing.lock().await;
        if *missing {
            return Vec::new();
        }
        match read_gpus().await {
            GpuReading::Gpus(gpus) => gpus,
            GpuReading::Failed => Vec::new(),
            GpuReading::Missing => {
                *missing = true;
                Vec::new()
            }
        }
    }

    /// Every real drive (machine_devices.rs). macOS asks `hdiutil` for the disk images only when the `/Volumes`
    /// mount points changed; a failed `hdiutil` is asked again next time.
    async fn disks(&self) -> Vec<DriveSpace> {
        let volumes = tokio::task::spawn_blocking(machine_devices::sysinfo_volumes).await.unwrap_or_default();
        if cfg!(windows) {
            return machine_devices::windows_drives(&volumes);
        }
        if !cfg!(target_os = "macos") {
            return Vec::new();
        }
        let mut mounted: Vec<String> =
            volumes.iter().filter(|v| v.mount.starts_with("/Volumes/")).map(|v| v.mount.clone()).collect();
        mounted.sort();
        let mut images = self.images.lock().await;
        if images.0 != mounted {
            let found = if mounted.is_empty() {
                Some(Vec::new())
            } else {
                let text = run_text("hdiutil", &["info"], GPU_READ_TIMEOUT).await.ok();
                text.map(|text| machine_devices::hdiutil_image_mounts(&text))
            };
            if let Some(found) = found {
                *images = (mounted, found);
            }
        }
        machine_devices::darwin_drives(&volumes, |mount| images.1.iter().any(|image| image == mount))
    }

    async fn cpu(&self) -> (Option<u32>, f64) {
        let read = self.cpu_share().await;
        (read.share.map(share_percent), read.cores)
    }

    pub async fn start_cpu_share(&self) {
        let mut state = self.cpu.lock().await;
        let current = read_cpu(&mut state.system).await;
        state.previous = Some(current);
    }

    pub async fn cpu_share(&self) -> CpuShare {
        let mut state = self.cpu.lock().await;
        let mut previous = state.previous;
        let mut current = read_cpu(&mut state.system).await;
        let fresh = match previous {
            None => true,
            Some(prev) => {
                current.at().duration_since(prev.at()) < CPU_FIRST_SAMPLE
                    || current.cores() != prev.cores()
                    || !current.same_kind(&prev)
            }
        };
        if fresh {
            previous = Some(current);
            tokio::time::sleep(CPU_FIRST_SAMPLE).await;
            current = read_cpu(&mut state.system).await;
            if previous.is_some_and(|prev| !current.same_kind(&prev)) {
                // The cgroup limit appeared or went away between the two readings: no share this time.
                state.previous = Some(current);
                return CpuShare { share: None, cores: current.cores(), limited: current.limited() };
            }
        }
        state.previous = Some(current);
        let share = match (previous.expect("set above"), current) {
            (_, CpuSample::Machine { .. }) => {
                let usage = f64::from(state.system.global_cpu_usage());
                usage.is_finite().then(|| (usage / 100.0).clamp(0.0, 1.0))
            }
            (
                CpuSample::Cgroup { at: before, busy_usec: busy_before, .. },
                CpuSample::Cgroup { at, busy_usec, cores },
            ) => {
                let capacity = at.duration_since(before).as_secs_f64() * 1_000_000.0 * cores;
                (capacity > 0.0).then(|| ((busy_usec - busy_before) / capacity).clamp(0.0, 1.0))
            }
            (CpuSample::Machine { .. }, CpuSample::Cgroup { .. }) => None,
        };
        CpuShare { share, cores: current.cores(), limited: current.limited() }
    }
}

/// `Math.round(Math.min(1, Math.max(0, share)) * 100)`.
fn share_percent(share: f64) -> u32 {
    (share.clamp(0.0, 1.0) * 100.0).round() as u32
}

async fn read_cpu(system: &mut sysinfo::System) -> CpuSample {
    if cfg!(target_os = "linux")
        && let Some(sample) = read_cgroup_cpu(system).await
    {
        return sample;
    }
    machine_cpu(system)
}

fn machine_cpu(system: &mut sysinfo::System) -> CpuSample {
    system.refresh_cpu_usage();
    CpuSample::Machine { at: Instant::now(), cores: system.cpus().len().max(1) as f64 }
}

fn machine_cores(system: &mut sysinfo::System) -> usize {
    if system.cpus().is_empty() {
        system.refresh_cpu_usage();
    }
    system.cpus().len()
}

/// Port of `readCgroupCpu`: the unit's CPU time when its quota or cpuset is below the machine, else `None`.
async fn read_cgroup_cpu(system: &mut sysinfo::System) -> Option<CpuSample> {
    let root = read_cgroup_root().await.ok()??;
    let machine = machine_cores(system);
    let cpuset =
        tokio::fs::read_to_string(root.join("cpuset.cpus.effective")).await.ok().and_then(|t| cpu_list_size(&t));
    let cpu_max = tokio::fs::read_to_string(root.join("cpu.max")).await.ok()?;
    let stat = tokio::fs::read_to_string(root.join("cpu.stat")).await.ok();
    let (cores, busy) = cgroup_cpu(machine, cpuset, &cpu_max, stat.as_deref())?;
    Some(CpuSample::Cgroup { at: Instant::now(), busy_usec: busy, cores })
}

/// The rules of `readCgroupCpu` on the file texts: `(cores, usage_usec)`, or `None` when the unit is not limited.
fn cgroup_cpu(
    machine_cores: usize,
    cpuset: Option<usize>,
    cpu_max: &str,
    cpu_stat: Option<&str>,
) -> Option<(f64, f64)> {
    let machine = if machine_cores == 0 { f64::INFINITY } else { machine_cores as f64 };
    let allowed = cpuset.map_or(f64::INFINITY, |n| n as f64).min(machine);
    let mut parts = cpu_max.split_whitespace();
    let quota = parts.next()?;
    let period = parts.next();
    let quota_cores =
        if quota == "max" { f64::INFINITY } else { js_number(quota) / period.map_or(f64::NAN, js_number) };
    let limit = quota_cores.min(allowed);
    if !limit.is_finite() || limit <= 0.0 || (quota_cores == f64::INFINITY && limit >= machine_cores as f64) {
        return None;
    }
    let usage = cpu_stat?.lines().find_map(|line| line.strip_prefix("usage_usec "))?;
    if usage.is_empty() || !usage.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((limit, js_number(usage)))
}

/// `Number(text)` for the plain decimal texts of the cgroup files (NaN when it is not a number).
fn js_number(text: &str) -> f64 {
    text.trim().parse::<f64>().unwrap_or(f64::NAN)
}

/// Port of `cpuListSize` (`0-3,8` is 5).
fn cpu_list_size(list: &str) -> Option<usize> {
    let mut size = 0usize;
    for part in list.trim().split(',') {
        let mut ends = part.split('-');
        let first: usize = ends.next()?.parse().ok()?;
        let last: usize = match ends.next() {
            Some(end) => end.parse().ok()?,
            None => first,
        };
        if last < first {
            return None;
        }
        size += last - first + 1;
    }
    (size > 0).then_some(size)
}

/// `/sys/fs/cgroup<path>` of the `0::` line of `/proc/self/cgroup` (cgroup v2), `None` without one.
async fn read_cgroup_root() -> std::io::Result<Option<PathBuf>> {
    let text = tokio::fs::read_to_string("/proc/self/cgroup").await?;
    Ok(cgroup_root(&text))
}

fn cgroup_root(text: &str) -> Option<PathBuf> {
    text.split('\n')
        .find_map(|line| line.strip_prefix("0::"))
        .map(|rest| PathBuf::from(format!("/sys/fs/cgroup{rest}")))
}

// ---- disk ----

/// Port of `readDisk`: `None` when the folder cannot be read or a number is too large for JavaScript.
pub fn read_disk(path: &Path) -> Option<DiskReading> {
    let reading = disk_numbers(path)?;
    [reading.used_bytes, reading.free_bytes, reading.total_bytes]
        .iter()
        .all(|n| *n <= MAX_SAFE_INTEGER)
        .then_some(reading)
}

/// `statfs(2)` with `f_bsize`, as libuv's `uv_fs_statfs` (Node's `statfs`) reads it.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast, clippy::cast_sign_loss)]
fn disk_numbers(path: &Path) -> Option<DiskReading> {
    let stat = nix::sys::statfs::statfs(path).ok()?;
    let size = u64::try_from(stat.block_size() as i128).ok()?;
    let (blocks, free, available) = (stat.blocks() as u64, stat.blocks_free() as u64, stat.blocks_available() as u64);
    Some(DiskReading {
        used_bytes: blocks.checked_sub(free)?.checked_mul(size)?,
        free_bytes: available.checked_mul(size)?,
        total_bytes: blocks.checked_mul(size)?,
    })
}

#[cfg(windows)]
fn disk_numbers(path: &Path) -> Option<DiskReading> {
    let space = crate::windows::disk_free_space(path)?;
    // libuv reports the free clusters as both `bfree` and `bavail` on Windows.
    Some(DiskReading {
        used_bytes: space.total.checked_sub(space.total_free)?,
        free_bytes: space.total_free,
        total_bytes: space.total,
    })
}

#[cfg(not(any(unix, windows)))]
fn disk_numbers(_path: &Path) -> Option<DiskReading> {
    None
}

// ---- memory ----

/// Port of `readMemory`: `None` when the platform reading fails.
pub async fn read_memory() -> Option<MemoryReading> {
    if cfg!(target_os = "linux") {
        return read_linux_memory().await;
    }
    let total = {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        system
    };
    if cfg!(target_os = "macos") {
        let text = run_text("vm_stat", &[], VM_STAT_TIMEOUT).await.ok()?;
        return darwin_memory(&text, total.total_memory());
    }
    Some(MemoryReading { available_bytes: total.available_memory(), total_bytes: total.total_memory() })
}

pub fn free_memory_percent(memory: &MemoryReading) -> Option<u64> {
    if memory.total_bytes == 0 {
        return None;
    }
    let free = memory.available_bytes.saturating_mul(100) / memory.total_bytes;
    #[cfg(windows)]
    let free = crate::windows::free_commit_percent().map_or(free, |commit| commit.min(free));
    Some(free)
}

/// Port of `darwinMemory` on the text of `vm_stat`.
pub fn darwin_memory(text: &str, total_bytes: u64) -> Option<MemoryReading> {
    // `/page size of (\d+) bytes/`
    let page_size = text.match_indices("page size of ").find_map(|(at, key)| {
        let after = &text[at + key.len()..];
        let digits = leading_digits(after)?;
        after[digits.len()..].starts_with(" bytes").then(|| digits.parse::<f64>().ok()).flatten()
    })?;
    // `/^<label>:\s+(\d+)\./m`
    let pages = |label: &str| -> Option<f64> {
        text.lines().find_map(|line| {
            let after_colon = line.strip_prefix(label)?.strip_prefix(':')?;
            let rest = after_colon.trim_start_matches([' ', '\t']);
            if rest.len() == after_colon.len() {
                return None;
            }
            let digits = leading_digits(rest)?;
            rest[digits.len()..].starts_with('.').then(|| digits.parse::<f64>().ok()).flatten()
        })
    };
    let used = (pages("Anonymous pages")? - pages("Pages purgeable")?
        + pages("Pages wired down")?
        + pages("Pages occupied by compressor")?)
        * page_size;
    if !used.is_finite() || used < 0.0 || total_bytes == 0 {
        return None;
    }
    Some(MemoryReading { available_bytes: (total_bytes as f64 - used).round().max(0.0) as u64, total_bytes })
}

fn leading_digits(text: &str) -> Option<&str> {
    let end = text.bytes().take_while(u8::is_ascii_digit).count();
    (end > 0).then(|| &text[..end])
}

/// Port of `readLinuxMemory`: `/proc/meminfo`, limited by the cgroup v2 memory limit of this process.
async fn read_linux_memory() -> Option<MemoryReading> {
    let meminfo = tokio::fs::read_to_string("/proc/meminfo").await.ok()?;
    let machine = parse_meminfo(&meminfo)?;
    let unit = match read_cgroup_root().await.ok()? {
        None => UnitMemory::Unknown,
        Some(root) => match tokio::fs::read_to_string(root.join("memory.max")).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => UnitMemory::Unknown,
            Err(_) => return None,
            Ok(max) => {
                let max = max.trim().to_owned();
                if max == "max" {
                    UnitMemory::Unlimited
                } else {
                    let current = tokio::fs::read_to_string(root.join("memory.current")).await.ok()?;
                    let stat = tokio::fs::read_to_string(root.join("memory.stat")).await.ok()?;
                    unit_memory(&max, &current, &stat)?
                }
            }
        },
    };
    Some(limit_memory(machine, unit))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum UnitMemory {
    Unknown,
    Unlimited,
    Limited { max: f64, current: f64 },
}

fn unit_memory(max: &str, current: &str, stat: &str) -> Option<UnitMemory> {
    let max = js_number(max);
    let current = js_number(current);
    if !max.is_finite() || !current.is_finite() {
        return None;
    }
    let stat_bytes = |name: &str| -> f64 {
        stat.lines()
            .find_map(|line| {
                line.strip_prefix(name)?
                    .strip_prefix(' ')
                    .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            })
            .map_or(0.0, js_number)
    };
    let reclaimable = stat_bytes("inactive_file") + (stat_bytes("active_file") / 2.0).floor();
    Some(UnitMemory::Limited { max, current: current - reclaimable })
}

fn limit_memory(machine: MemoryReading, unit: UnitMemory) -> MemoryReading {
    match unit {
        UnitMemory::Unknown | UnitMemory::Unlimited => machine,
        UnitMemory::Limited { max, current } => MemoryReading {
            total_bytes: (machine.total_bytes as f64).min(max) as u64,
            available_bytes: (machine.available_bytes as f64).min((max - current).max(0.0)) as u64,
        },
    }
}

/// Port of `parseMeminfo`: `MemTotal` and `MemAvailable` (kB lines).
fn parse_meminfo(text: &str) -> Option<MemoryReading> {
    let kib = |name: &str| -> Option<u64> {
        text.lines().find_map(|line| {
            let rest =
                line.strip_prefix(name)?.strip_prefix(':')?.trim_start_matches([' ', '\t']).strip_suffix(" kB")?;
            (!rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())).then(|| rest.parse::<u64>().ok()).flatten()
        })
    };
    Some(MemoryReading { total_bytes: kib("MemTotal")? * 1024, available_bytes: kib("MemAvailable")? * 1024 })
}

// ---- GPU ----

#[derive(Debug, Clone, PartialEq)]
enum GpuReading {
    Gpus(Vec<GpuUse>),
    /// The command ran but failed (or timed out): no GPU this time.
    Failed,
    /// The command does not exist, or printed no reading: never asked again.
    Missing,
}

/// The command that reads the GPUs on this platform, its arguments and the parser of its output.
type GpuCommand = (&'static str, &'static [&'static str], fn(&str) -> Vec<GpuUse>);

async fn read_gpus() -> GpuReading {
    let (command, args, parse): GpuCommand = if cfg!(target_os = "macos") {
        ("ioreg", &["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"], machine_devices::darwin_gpus)
    } else {
        ("nvidia-smi", &["--query-gpu=name,utilization.gpu", "--format=csv,noheader,nounits"], machine_devices::nvidia_gpus)
    };
    match run_text(command, args, GPU_READ_TIMEOUT).await {
        Ok(text) => {
            let gpus = parse(&text);
            if gpus.is_empty() { GpuReading::Missing } else { GpuReading::Gpus(gpus) }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => GpuReading::Missing,
        Err(_) => GpuReading::Failed,
    }
}

/// Port of `darwinGpuPercent`: the average of every `"Device Utilization %" = N` of `ioreg`.
pub fn darwin_gpu_percent(text: &str) -> Option<u32> {
    const KEY: &str = "\"Device Utilization %\"";
    let values = text.match_indices(KEY).filter_map(|(at, _)| {
        let rest = text[at + KEY.len()..].trim_start();
        let rest = rest.strip_prefix('=')?.trim_start();
        leading_digits(rest).and_then(|digits| digits.parse::<f64>().ok())
    });
    average_percent(values)
}

/// Port of `nvidiaGpuPercent`: one number per line (one line per GPU).
pub fn nvidia_gpu_percent(text: &str) -> Option<u32> {
    average_percent(text.lines().map(str::trim).filter(|line| !line.is_empty()).map(js_number))
}

/// Port of `averagePercent`: finite values from 0 up, averaged, capped at 100.
fn average_percent(values: impl Iterator<Item = f64>) -> Option<u32> {
    let valid: Vec<f64> = values.filter(|v| v.is_finite() && *v >= 0.0).collect();
    if valid.is_empty() {
        return None;
    }
    let average = valid.iter().sum::<f64>() / valid.len() as f64;
    Some(average.min(100.0).round() as u32)
}

/// `execFile(command, args, { timeout })`: the standard output, or an error for a missing command (`NotFound`),
/// a non-zero exit or the time limit.
async fn run_text(command: &str, args: &[&str], timeout: Duration) -> std::io::Result<String> {
    let mut child = tokio::process::Command::new(command);
    child.args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW, like `windowsHide: true`.
        child.creation_flags(0x0800_0000);
    }
    let output = tokio::time::timeout(timeout, child.output())
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, format!("{command} took too long")))??;
    if !output.status.success() {
        return Err(std::io::Error::other(format!("{command} exited with {}", output.status)));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `Date.prototype.toISOString()`: `2026-12-09T21:05:03.042Z`.
pub fn iso_time(time: SystemTime) -> String {
    let since = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let millis = since.subsec_millis();
    let seconds = since.as_secs();
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rest / 3_600,
        (rest % 3_600) / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const VM_STAT: &str = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
Pages free:                               12345.\n\
Pages active:                            200000.\n\
Anonymous pages:                         300000.\n\
Pages purgeable:                          10000.\n\
Pages wired down:                        100000.\n\
Pages occupied by compressor:             50000.\n";

    #[test]
    fn darwin_memory_counts_anonymous_wired_and_compressed_pages() {
        let total = 16 * 1024 * 1024 * 1024u64;
        let used = (300_000.0 - 10_000.0 + 100_000.0 + 50_000.0) * 16_384.0;
        let reading = darwin_memory(VM_STAT, total).unwrap();
        assert_eq!(reading, MemoryReading { available_bytes: (total as f64 - used) as u64, total_bytes: total });
        // More used than installed: available is 0, not negative.
        assert_eq!(darwin_memory(VM_STAT, 1).unwrap().available_bytes, 0);
        // A missing label or page size gives no reading.
        assert_eq!(darwin_memory(&VM_STAT.replace("Pages wired down", "Wired"), total), None);
        assert_eq!(darwin_memory(&VM_STAT.replace("page size of", "pages of"), total), None);
        assert_eq!(darwin_memory(VM_STAT, 0), None);
    }

    #[test]
    fn meminfo_and_cgroup_limit() {
        let meminfo = "MemTotal:       16000000 kB\nMemFree:          100000 kB\nMemAvailable:    8000000 kB\n";
        let machine = parse_meminfo(meminfo).unwrap();
        assert_eq!(machine, MemoryReading { total_bytes: 16_000_000 * 1024, available_bytes: 8_000_000 * 1024 });
        assert_eq!(parse_meminfo("MemTotal: 1 kB\n"), None);
        // A 2 GiB unit using 1.5 GiB of which 512 MiB inactive file cache and 512 MiB active file cache.
        let gib = 1024.0 * 1024.0 * 1024.0;
        let stat = format!("anon 1\ninactive_file {}\nactive_file {}\n", 512 * 1024 * 1024, 512 * 1024 * 1024);
        let unit =
            unit_memory(&format!("{}", 2 * 1024 * 1024 * 1024u64), &format!("{}", (1.5 * gib) as u64), &stat).unwrap();
        let limited = limit_memory(machine, unit);
        assert_eq!(limited.total_bytes, 2 * 1024 * 1024 * 1024);
        // current = 1.5 GiB - (512 MiB + 256 MiB) = 0.75 GiB; available = 2 - 0.75 = 1.25 GiB.
        assert_eq!(limited.available_bytes, (1.25 * gib) as u64);
        assert_eq!(limit_memory(machine, UnitMemory::Unlimited), machine);
        assert_eq!(limit_memory(machine, UnitMemory::Unknown), machine);
        assert_eq!(
            cgroup_root("1:name=systemd:/x\n0::/user.slice/app.scope\n"),
            Some(PathBuf::from("/sys/fs/cgroup/user.slice/app.scope"))
        );
        assert_eq!(cgroup_root("1:cpu:/x\n"), None);
    }

    #[test]
    fn cgroup_cpu_follows_the_quota_and_the_cpuset() {
        let stat = Some("usage_usec 123456\nuser_usec 1\n");
        // 1.5 cores of quota on an 8 core machine.
        assert_eq!(cgroup_cpu(8, None, "150000 100000\n", stat), Some((1.5, 123_456.0)));
        // No quota but a cpuset of 2 cores.
        assert_eq!(cgroup_cpu(8, Some(2), "max 100000\n", stat), Some((2.0, 123_456.0)));
        // No quota and the whole machine: not limited.
        assert_eq!(cgroup_cpu(8, Some(8), "max 100000\n", stat), None);
        assert_eq!(cgroup_cpu(8, None, "max 100000\n", stat), None);
        // No usage line.
        assert_eq!(cgroup_cpu(8, None, "150000 100000\n", Some("user_usec 1\n")), None);
        assert_eq!(cpu_list_size("0-3,8\n"), Some(5));
        assert_eq!(cpu_list_size("3-1"), None);
        assert_eq!(cpu_list_size("a"), None);
    }

    #[test]
    fn gpu_readings() {
        let ioreg = r#"| "PerformanceStatistics" = {"Device Utilization %"=12,"Renderer Utilization %"=3}
| "PerformanceStatistics" = {"Device Utilization %" = 31}"#;
        assert_eq!(darwin_gpu_percent(ioreg), Some(22));
        assert_eq!(darwin_gpu_percent("nothing here"), None);
        assert_eq!(nvidia_gpu_percent("40\n60\n\n"), Some(50));
        assert_eq!(nvidia_gpu_percent("[N/A]\n"), None);
        assert_eq!(nvidia_gpu_percent("250\n"), Some(100));
    }

    #[test]
    fn iso_time_matches_javascript() {
        assert_eq!(iso_time(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        // new Date(1765314303042).toISOString()
        assert_eq!(iso_time(UNIX_EPOCH + Duration::from_millis(1_765_314_303_042)), "2025-12-09T21:05:03.042Z");
        assert_eq!(iso_time(UNIX_EPOCH + Duration::from_millis(951_782_400_000)), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn load_reading_keeps_the_load_fields() {
        let metrics = MachineMetrics {
            disk_used_bytes: Some(1),
            disk_free_bytes: Some(2),
            disk_total_bytes: Some(3),
            memory_available_bytes: Some(4),
            memory_total_bytes: Some(5),
            cpu_percent: Some(6),
            cpu_millicores: 7000,
            gpu_percent: None,
            gpus: vec![GpuUse { name: "Card".into(), percent: Some(1) }],
            disks: vec![DriveSpace { name: "".into(), mount: "C:".into(), free_bytes: 1, total_bytes: 2 }],
            checked_at: "x".into(),
        };
        let reading = serde_json::to_value(load_reading(&metrics)).unwrap();
        assert_eq!(
            reading,
            serde_json::json!({"cpuPercent": 6, "cpuMillicores": 7000, "memoryAvailableBytes": 4, "memoryTotalBytes": 5, "gpuPercent": null,
                "gpus": [{"name": "Card", "percent": 1}], "disks": [{"name": "", "mount": "C:", "freeBytes": 1, "totalBytes": 2}]})
        );
    }

    #[tokio::test]
    async fn a_real_reading_of_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let sampler = MachineSampler::new(dir.path());
        let first = sampler.read().await;
        let value = serde_json::to_value(&first).unwrap();
        eprintln!("machine reading: {value}");
        for key in [
            "diskUsedBytes",
            "diskFreeBytes",
            "diskTotalBytes",
            "memoryAvailableBytes",
            "memoryTotalBytes",
            "cpuPercent",
            "gpuPercent",
        ] {
            assert!(value.get(key).is_some(), "{key} missing in {value}");
        }
        assert!(first.disk_total_bytes.unwrap() > 0);
        assert!(first.disk_total_bytes >= first.disk_used_bytes);
        assert!(first.memory_total_bytes.unwrap() > 0);
        assert!(first.cpu_percent.unwrap() <= 100);
        assert!(first.cpu_millicores >= 1000);
        assert!(first.checked_at.ends_with('Z'));
        if cfg!(target_os = "macos") {
            let registry = std::process::Command::new("ioreg").args(["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"]).output().unwrap();
            let registry = String::from_utf8_lossy(&registry.stdout);
            let has_gpu = registry.contains("\"model\"") || registry.contains("\"Device Utilization %\"");
            assert_eq!(!first.gpus.is_empty(), has_gpu, "{value}\n{registry}");
            assert_eq!(first.disks.first().map(|disk| disk.mount.as_str()), Some("/"), "{value}");
        }
        // The second reading uses the first one as its start when it is at least a second old.
        let second = sampler.read().await;
        assert!(second.cpu_percent.is_some());
    }
}

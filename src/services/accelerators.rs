//! Read-only host accelerator (GPU) availability and utilisation probe.
//!
//! Runs strictly outside the `Store` lock with bounded subprocess timeouts and
//! short-lived caching so operator status reads stay fast and never block.

use serde::Serialize;
#[cfg(not(test))]
use std::process::{Command, Stdio};
#[cfg(not(test))]
use std::sync::{Mutex, OnceLock};
#[cfg(not(test))]
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(test))]
const CACHE_TTL: Duration = Duration::from_secs(15);
#[cfg(not(test))]
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct AcceleratorDevice {
    /// Canonical Control device ID (`"nvidia:0"`, `"drm:renderD128"`, or `"metal:0"`).
    pub(crate) id: String,
    pub(crate) vendor: String,
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) memory_total_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) memory_used_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) utilization_pct: Option<u8>,
    /// Whether Linux containers on this host can directly attach this device via
    /// an explicit non-privileged grant (`--gpus device=...` or `/dev/dri/renderD*`).
    pub(crate) container_attachable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct AcceleratorInventory {
    pub(crate) probed_unix: u64,
    pub(crate) devices: Vec<AcceleratorDevice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<String>,
}

/// Return cached host accelerator availability and utilisation (never shells out
/// during unit tests).
#[cfg(test)]
pub(crate) fn inventory() -> AcceleratorInventory {
    AcceleratorInventory::default()
}

#[cfg(not(test))]
pub(crate) fn inventory() -> AcceleratorInventory {
    static CACHE: OnceLock<Mutex<Option<(Instant, AcceleratorInventory)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((at, inv)) = guard.as_ref()
        && at.elapsed() < CACHE_TTL
    {
        return inv.clone();
    }
    let fresh = probe_host();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), fresh.clone()));
    }
    fresh
}

#[cfg(not(test))]
fn probe_host() -> AcceleratorInventory {
    let probed_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut devices = Vec::new();
    #[cfg(not(target_os = "macos"))]
    let note = None;
    #[cfg(target_os = "macos")]
    let mut note = None;

    if let Some(output) = run_bounded(
        "nvidia-smi",
        &[
            "--query-gpu=index,uuid,name,memory.total,memory.used,utilization.gpu",
            "--format=csv,noheader,nounits",
        ],
    ) {
        devices.extend(parse_nvidia_smi_csv(&output));
    }

    #[cfg(target_os = "linux")]
    {
        devices.extend(scan_linux_drm_render_nodes());
    }

    #[cfg(target_os = "macos")]
    {
        if devices.is_empty()
            && let Some(brand) = run_bounded("sysctl", &["-n", "machdep.cpu.brand_string"])
        {
            let name = brand.trim();
            if !name.is_empty() {
                devices.push(AcceleratorDevice {
                    id: "metal:0".into(),
                    vendor: "apple".into(),
                    name: format!("{name} (Metal)"),
                    uuid: None,
                    memory_total_mib: None,
                    memory_used_mib: None,
                    utilization_pct: None,
                    container_attachable: false,
                });
                note = Some(
                    "Apple Metal GPU detected on host; Linux container services require a Linux NVIDIA or DRM GPU runtime."
                        .into(),
                );
            }
        }
    }

    AcceleratorInventory {
        probed_unix,
        devices,
        note,
    }
}

#[cfg(not(test))]
fn run_bounded(program: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => {
                let output = child.wait_with_output().ok()?;
                return String::from_utf8(output.stdout).ok();
            }
            Some(_) => return None,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

#[cfg(all(not(test), target_os = "linux"))]
fn scan_linux_drm_render_nodes() -> Vec<AcceleratorDevice> {
    let Ok(entries) = std::fs::read_dir("/dev/dri") else {
        return Vec::new();
    };
    let mut nodes: Vec<u16> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let s = name.to_str()?;
            let num: u16 = s.strip_prefix("renderD")?.parse().ok()?;
            (128..=255).contains(&num).then_some(num)
        })
        .collect();
    nodes.sort_unstable();
    nodes
        .into_iter()
        .map(|num| AcceleratorDevice {
            id: format!("drm:renderD{num}"),
            vendor: "drm".into(),
            name: format!("/dev/dri/renderD{num}"),
            uuid: None,
            memory_total_mib: None,
            memory_used_mib: None,
            utilization_pct: None,
            container_attachable: true,
        })
        .collect()
}

/// Parse `nvidia-smi --query-gpu=index,uuid,name,memory.total,memory.used,utilization.gpu --format=csv,noheader,nounits`.
pub(crate) fn parse_nvidia_smi_csv(csv: &str) -> Vec<AcceleratorDevice> {
    let mut out = Vec::new();
    for line in csv.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        if cols.len() < 6 {
            continue;
        }
        let idx = cols[0];
        if !control_isolation::valid_nvidia_device_id(idx) {
            continue;
        }
        let uuid = cols[1]
            .strip_prefix("GPU-")
            .map(|rest| format!("GPU-{}", rest.to_ascii_lowercase()))
            .filter(|normalized| control_isolation::valid_nvidia_device_id(normalized));
        let name = cols[2].to_owned();
        let memory_total_mib = cols[3].parse::<u64>().ok();
        let memory_used_mib = cols[4].parse::<u64>().ok();
        let utilization_pct = cols[5].parse::<u8>().ok().filter(|v| *v <= 100);
        out.push(AcceleratorDevice {
            id: format!("nvidia:{idx}"),
            vendor: "nvidia".into(),
            name,
            uuid,
            memory_total_mib,
            memory_used_mib,
            utilization_pct,
            container_attachable: true,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nvidia_smi_csv_availability_vram_and_utilization() {
        let sample = "\
0, GPU-11112222-3333-4444-5555-666677778888, NVIDIA RTX 4090, 24564, 1024, 37\n\
1, GPU-aaaa1111-2222-3333-4444-555566667777, NVIDIA RTX 4090, 24564, 12000, 91\n\
bad, line\n";
        let devices = parse_nvidia_smi_csv(sample);
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, "nvidia:0");
        assert_eq!(devices[0].memory_total_mib, Some(24564));
        assert_eq!(devices[0].memory_used_mib, Some(1024));
        assert_eq!(devices[0].utilization_pct, Some(37));
        assert!(devices[0].container_attachable);
        assert_eq!(devices[1].id, "nvidia:1");
        assert_eq!(devices[1].utilization_pct, Some(91));
    }
}

//! Adapter policy for named compute requests; independent of image capabilities
//! and the pure resource lifecycle. Admission runs under the State lock.
use super::*;

pub(super) const MIB: u64 = 1024 * 1024;
pub(super) const GIB: u64 = 1024 * MIB;
const SPOT_MIN_MEMORY: u64 = 64 * MIB;
const SPOT_MEMORY_DIVISOR: u64 = 4;
/// Hard ceiling on concurrent `Reservation::Dynamic` services per node.
/// Dynamic services charge 0 against the memory/CPU reservation pool while
/// keeping a hard `Shape::Tiny` (256 MiB, 1 CPU) cgroup cap per container.
pub(super) const MAX_DYNAMIC_SERVICES: usize = 16;
/// The service admission budget. Memory is a strict sum of container limits.
/// CPU limits are caps, not reservations: idle services use little, and excess
/// demand is throttled rather than killed, so CPU is admitted against
/// `cpus * cpu_oversubscription` while every container keeps its hard cap.
/// Process limits are per-container caps, not budgeted; see [`pids_limit`].
/// `gpu_devices` is the opt-in node allowlist of canonical GPU IDs (such as
/// `nvidia:0` or `drm:renderD128`) configured via `service-gpu-devices`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Capacity {
    pub memory_bytes: u64,
    pub cpus: u64,
    pub cpu_oversubscription: u64,
    pub pids_per_gib: u64,
    pub pids_max: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gpu_devices: Vec<String>,
}
impl Default for Capacity {
    fn default() -> Self {
        Self {
            memory_bytes: 20 * GIB,
            cpus: 8,
            cpu_oversubscription: 2,
            pids_per_gib: 64,
            pids_max: 1024,
            gpu_devices: Vec::new(),
        }
    }
}
impl Capacity {
    /// Node settings `service-memory-gib`, `service-cpus`,
    /// `service-cpu-oversubscription`, `service-pids-per-gib`,
    /// `service-pids-max`, and `service-gpu-devices`; invalid or absent
    /// values keep defaults.
    pub(super) fn from_settings(setting: impl Fn(&str) -> Option<String>) -> Self {
        let defaults = Self::default();
        let read = |name: &str, range: std::ops::RangeInclusive<u64>| {
            setting(name)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .filter(|value| range.contains(value))
        };
        let gpu_devices = setting("service-gpu-devices")
            .map(|raw| parse_configured_gpu_devices(&raw))
            .unwrap_or_default();
        Self {
            memory_bytes: read("service-memory-gib", 1..=4096).map_or(defaults.memory_bytes, |gib| gib * GIB),
            cpus: read("service-cpus", 1..=1024).unwrap_or(defaults.cpus),
            cpu_oversubscription: read("service-cpu-oversubscription", 1..=8).unwrap_or(defaults.cpu_oversubscription),
            pids_per_gib: read("service-pids-per-gib", 1..=4096).unwrap_or(defaults.pids_per_gib),
            pids_max: read("service-pids-max", 128..=65536).unwrap_or(defaults.pids_max),
            gpu_devices,
        }
    }
    pub(super) fn admitted_cpus(&self) -> u64 {
        self.cpus.saturating_mul(self.cpu_oversubscription)
    }
}
const MAX_CONFIGURED_GPU_DEVICES: usize = 64;
fn parse_configured_gpu_devices(raw: &str) -> Vec<String> {
    let mut devices = Vec::new();
    for token in raw.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            continue;
        }
        let valid = if let Some(id) = trimmed.strip_prefix("nvidia:") {
            control_isolation::valid_nvidia_device_id(id).then(|| format!("nvidia:{id}"))
        } else if let Some(node) = trimmed.strip_prefix("drm:renderD") {
            node.parse::<u16>()
                .ok()
                .filter(|n| (128..=255).contains(n))
                .map(|n| format!("drm:renderD{n}"))
        } else {
            None
        };
        if let Some(canonical) = valid {
            devices.push(canonical);
            if devices.len() >= MAX_CONFIGURED_GPU_DEVICES {
                break;
            }
        }
    }
    devices.sort();
    devices.dedup();
    devices
}
#[cfg(not(test))]
pub(super) fn capacity() -> Capacity {
    let directory = crate::config::directory().ok();
    Capacity::from_settings(|name| std::fs::read_to_string(directory.as_ref()?.join(name)).ok())
}
/// Unit tests never read the operator's node configuration.
#[cfg(test)]
pub(super) fn capacity() -> Capacity {
    Capacity::default()
}
pub(super) const SHAPES: [Shape; 4] = [Shape::Tiny, Shape::Small, Shape::Medium, Shape::Large];

/// These identifiers have immutable limits; a future preset needs a new name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Shape {
    Tiny,
    Small,
    Medium,
    Large,
}

/// How a service's hard container caps count against the node's admission budget.
/// All tiers enforce full hard Docker `--memory` and `--cpus` caps on the container.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reservation {
    /// Counts 100% of hard memory and CPU caps against the node budget.
    #[default]
    Reserved,
    /// Keeps full hard cgroup caps while charging a lightweight memory weight
    /// (25%, min 64 MiB) and oversubscribable CPU (0 reserved cores) so mostly-idle
    /// scripts and pollers pack densely without risking host OOM.
    Spot,
    /// Zero memory and CPU reservation weight against the node pool, bounded by
    /// `MAX_DYNAMIC_SERVICES` live containers per node and capped at `Shape::Tiny`
    /// (256 MiB, 1 CPU) hard cgroup limits. Intended for lightweight routers,
    /// tiny proxies, and short-lived utilities that should not consume reserved RAM.
    Dynamic,
}

impl Reservation {
    pub(super) fn is_reserved(&self) -> bool {
        *self == Self::Reserved
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Spot => "spot",
            Self::Dynamic => "dynamic",
        }
    }
    pub(super) fn default_for(shape: Option<Shape>) -> Self {
        match shape {
            Some(Shape::Tiny) => Self::Spot,
            Some(Shape::Small | Shape::Medium | Shape::Large) | None => Self::Reserved,
        }
    }
    /// Admission budget weight for a service with hard container `limits`.
    pub(super) fn weight(self, limits: Limits) -> Limits {
        match self {
            Self::Reserved => limits,
            Self::Spot => Limits {
                memory_bytes: (limits.memory_bytes / SPOT_MEMORY_DIVISOR)
                    .max(SPOT_MIN_MEMORY)
                    .min(limits.memory_bytes),
                cpus: 0,
            },
            Self::Dynamic => Limits {
                memory_bytes: 0,
                cpus: 0,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Limits {
    pub memory_bytes: u64,
    pub cpus: u64,
}

impl Shape {
    pub(super) fn limits(self) -> Limits {
        match self {
            Self::Tiny => Limits {
                memory_bytes: 256 * MIB,
                cpus: 1,
            },
            Self::Small => Limits {
                memory_bytes: 2 * GIB,
                cpus: 1,
            },
            Self::Medium => Limits {
                memory_bytes: 4 * GIB,
                cpus: 2,
            },
            Self::Large => Limits {
                memory_bytes: 8 * GIB,
                cpus: 2,
            },
        }
    }
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Tiny => "tiny",
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }
    pub(super) fn default_reservation(self) -> Reservation {
        Reservation::default_for(Some(self))
    }
}

/// The container process (pids cgroup) limit for a service with this memory
/// limit: `pids_per_gib` per GiB, capped at `pids_max`, never below the image
/// profile's historical default. Threads count as processes, so JVMs and Node
/// clients need headroom that grows with the RAM they are given. Admission
/// captures the result (`Service::pids_limit`) so the Docker flag and the drift
/// check share one recorded value and setting changes never touch live services.
pub(super) fn pids_limit(memory_bytes: u64, profile: crate::worker_profile::Profile, capacity: &Capacity) -> u64 {
    let scaled = u128::from(memory_bytes) * u128::from(capacity.pids_per_gib) / u128::from(GIB);
    u64::try_from(scaled)
        .unwrap_or(u64::MAX)
        .min(capacity.pids_max)
        .max(profile.service_pids())
}

pub(super) fn limits(shape: Option<Shape>, profile: crate::worker_profile::Profile) -> Limits {
    shape.map(Shape::limits).unwrap_or(Limits {
        memory_bytes: profile.service_memory(),
        cpus: 1,
    })
}

const MIN_RAW_MEMORY_MB: u64 = 64;

/// Resolves hard container limits from either a named `shape` preset or explicit
/// raw `memory_mb` / `cpus` bounds (mutually exclusive).
pub(super) fn resolve_limits(
    shape: Option<Shape>,
    memory_mb: Option<u64>,
    cpus: Option<u64>,
    profile: crate::worker_profile::Profile,
    capacity: &Capacity,
) -> io::Result<Limits> {
    if shape.is_some() && (memory_mb.is_some() || cpus.is_some()) {
        return Err(fail("Specify either shape or raw memory_mb/cpus, not both."));
    }
    let base = limits(shape, profile);
    let memory_bytes = match memory_mb {
        Some(mb) => {
            if mb < MIN_RAW_MEMORY_MB {
                return Err(fail(format!("memory_mb must be at least {MIN_RAW_MEMORY_MB} MiB.")));
            }
            let bytes = mb
                .checked_mul(MIB)
                .ok_or_else(|| fail("memory_mb exceeds representable byte capacity."))?;
            if bytes > capacity.memory_bytes {
                return Err(fail(format!(
                    "memory_mb ({mb} MiB) exceeds node service memory capacity ({} MiB).",
                    capacity.memory_bytes / MIB
                )));
            }
            bytes
        }
        None => base.memory_bytes,
    };
    let cpus = match cpus {
        Some(requested) => {
            if requested == 0 || requested > capacity.cpus {
                return Err(fail(format!(
                    "cpus must be between 1 and node service CPU capacity ({}).",
                    capacity.cpus
                )));
            }
            requested
        }
        None => base.cpus,
    };
    Ok(Limits { memory_bytes, cpus })
}

/// Canonical GPU device IDs currently held by live services.
pub(super) fn gpu_in_use(services: &[Service]) -> Vec<String> {
    let mut used = Vec::new();
    for service in services {
        if service.resource.phase.reserves_capacity()
            && let Some(gpu) = &service.gpu
        {
            used.extend(gpu.canonical_devices());
        }
    }
    used.sort();
    used.dedup();
    used
}

fn is_nvidia_numeric(selector: &str) -> bool {
    selector
        .strip_prefix("nvidia:")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn is_nvidia_uuid(selector: &str) -> bool {
    selector
        .strip_prefix("nvidia:")
        .is_some_and(|id| id.starts_with("GPU-"))
}

/// Resolves a canonical GPU selector (`nvidia:0`, `nvidia:GPU-...`, or `drm:renderD128`)
/// to its stable physical identity using host accelerator inventory when available.
/// Returns `None` if an NVIDIA numeric index cannot be resolved while UUID aliases exist.
fn resolve_physical_gpu_id(selector: &str, inventory: Option<&accelerators::AcceleratorInventory>) -> Option<String> {
    if is_nvidia_numeric(selector) {
        if let Some(inv) = inventory
            && let Some(dev) = inv.devices.iter().find(|d| d.id == selector)
            && let Some(uuid) = &dev.uuid
        {
            return Some(format!("nvidia:{uuid}"));
        }
        return None;
    }
    Some(selector.to_owned())
}

/// Validates a GPU grant against the node's opt-in `service-gpu-devices` allowlist
/// and exclusive per-device leases held by live services, resolving NVIDIA index/UUID
/// aliases to physical device identity so aliases can never bypass exclusivity.
pub(super) fn admit_gpu_within(
    services: &[Service],
    gpu: &control_isolation::GpuGrant,
    capacity: &Capacity,
    inventory: Option<&accelerators::AcceleratorInventory>,
) -> io::Result<Vec<String>> {
    gpu.validate().map_err(fail)?;
    let requested = gpu.canonical_devices();
    for device in &requested {
        if !capacity.gpu_devices.iter().any(|allowed| allowed == device) {
            return Err(fail(format!(
                "GPU device {device} is not enabled on this node. Add it to the node config file service-gpu-devices (e.g. nvidia:0 or drm:renderD128) to allow explicit GPU grants."
            )));
        }
    }

    // Detect mixed NVIDIA numeric-index and UUID selectors across allowlist,
    // request, and live services; require physical UUID resolution whenever both
    // selector styles are present so aliases cannot reserve the same GPU twice.
    let mut has_numeric =
        capacity.gpu_devices.iter().any(|d| is_nvidia_numeric(d)) || requested.iter().any(|d| is_nvidia_numeric(d));
    let mut has_uuid =
        capacity.gpu_devices.iter().any(|d| is_nvidia_uuid(d)) || requested.iter().any(|d| is_nvidia_uuid(d));
    for service in services {
        if service.resource.phase.reserves_capacity()
            && let Some(existing) = &service.gpu
        {
            for dev in existing.canonical_devices() {
                has_numeric |= is_nvidia_numeric(&dev);
                has_uuid |= is_nvidia_uuid(&dev);
            }
        }
    }
    let mixed_nvidia = has_numeric && has_uuid;

    let mut requested_physical: Vec<(&str, String)> = Vec::with_capacity(requested.len());
    for device in &requested {
        let physical = match resolve_physical_gpu_id(device, inventory) {
            Some(id) => id,
            None if mixed_nvidia => {
                return Err(fail(format!(
                    "Cannot guarantee exclusive GPU accounting for {device} when NVIDIA indices and UUIDs are mixed without host GPU inventory; configure one selector style in service-gpu-devices."
                )));
            }
            None => device.clone(),
        };
        if requested_physical.iter().any(|(_, seen)| seen == &physical) {
            return Err(fail(format!(
                "GPU grant references the same physical device ({physical}) multiple times."
            )));
        }
        requested_physical.push((device.as_str(), physical));
    }

    for service in services {
        if !service.resource.phase.reserves_capacity() {
            continue;
        }
        let Some(existing) = &service.gpu else {
            continue;
        };
        for held_sel in existing.canonical_devices() {
            let held_physical = match resolve_physical_gpu_id(&held_sel, inventory) {
                Some(id) => id,
                None if mixed_nvidia => {
                    return Err(fail(format!(
                        "Cannot verify exclusive GPU ownership against live service {} ({held_sel}) without host GPU inventory.",
                        service.resource.id.as_str()
                    )));
                }
                None => held_sel.clone(),
            };
            for (req_sel, req_physical) in &requested_physical {
                if held_physical == *req_physical {
                    return Err(fail(format!(
                        "GPU device {req_sel} (physical {req_physical}) is already allocated to live service {} ({}); stop that service and wait for Stopped before requesting it.",
                        service.resource.id.as_str(),
                        service.phase_name()
                    )));
                }
            }
        }
    }
    Ok(requested)
}

pub(super) fn reserved(services: &[Service]) -> Limits {
    services.iter().filter(|s| s.resource.phase.reserves_capacity()).fold(
        Limits {
            memory_bytes: 0,
            cpus: 0,
        },
        |total, service| {
            let weight = service.reservation_weight();
            Limits {
                memory_bytes: total.memory_bytes.saturating_add(weight.memory_bytes),
                cpus: total.cpus.saturating_add(weight.cpus),
            }
        },
    )
}

pub(super) fn dynamic_active(services: &[Service]) -> usize {
    services
        .iter()
        .filter(|s| s.resource.phase.reserves_capacity() && s.reservation() == Reservation::Dynamic)
        .count()
}

/// Admits a service with its requested `reservation` tier and hard container `limits`.
/// `Dynamic` services charge 0 against the reservation pool, but fail closed if they
/// exceed `Shape::Tiny` hard caps or `MAX_DYNAMIC_SERVICES` live containers.
pub(super) fn admit_reservation(
    services: &[Service],
    reservation: Reservation,
    limits: Limits,
    capacity: &Capacity,
) -> io::Result<()> {
    if reservation == Reservation::Dynamic {
        let cap = Shape::Tiny.limits();
        if limits.memory_bytes > cap.memory_bytes || limits.cpus > cap.cpus {
            return Err(fail(
                "Dynamic reservation requires shape \"tiny\" (256 MiB, 1 CPU max); use spot or reserved for larger shapes.",
            ));
        }
        if dynamic_active(services) >= MAX_DYNAMIC_SERVICES {
            return Err(fail(format!(
                "Dynamic service limit reached ({MAX_DYNAMIC_SERVICES} live dynamic services per node); stop a dynamic service or use spot/reserved."
            )));
        }
        return Ok(());
    }
    admit_within(services, reservation.weight(limits), capacity)
}

/// Stopping and fenced resources keep capacity until cleanup releases it.
pub(super) fn admit_within(services: &[Service], requested: Limits, capacity: &Capacity) -> io::Result<()> {
    let used = reserved(services);
    if used.memory_bytes.saturating_add(requested.memory_bytes) > capacity.memory_bytes
        || used.cpus.saturating_add(requested.cpus) > capacity.admitted_cpus()
    {
        // Reservations that are not running are easy to miss: name their phases.
        let pending = services
            .iter()
            .filter(|s| s.resource.phase.reserves_capacity() && !matches!(s.resource.phase, Phase::Running(_)))
            .map(|s| s.phase_name())
            .collect::<Vec<_>>();
        let held = if pending.is_empty() {
            String::new()
        } else {
            format!(
                " {} reserving service(s) are not running ({}); control_service_status shows yours and their diagnostics.",
                pending.len(),
                pending.join(", ")
            )
        };
        return Err(fail(format!(
            "Service compute capacity reached ({} GiB, {} CPUs x{} oversubscription per node); stop a service and wait for Stopped, or request a smaller shape.{held}",
            capacity.memory_bytes / GIB,
            capacity.cpus,
            capacity.cpu_oversubscription,
        )));
    }
    Ok(())
}

pub(super) fn status(services: &[Service]) -> Value {
    status_with(services, &capacity())
}

pub(super) fn status_with(services: &[Service], capacity: &Capacity) -> Value {
    let used = reserved(services);
    let gpus_in_use = gpu_in_use(services);
    let gpus_available: Vec<String> = capacity
        .gpu_devices
        .iter()
        .filter(|dev| !gpus_in_use.iter().any(|held| held == *dev))
        .cloned()
        .collect();
    // Shape process limits use the Lite floor; Full images never go below 128.
    json!({"shapes":SHAPES.map(|shape|json!({"shape":shape,"limits":shape.limits(),
            "default_reservation":shape.default_reservation(),
            "pids_limit":pids_limit(shape.limits().memory_bytes, crate::worker_profile::Profile::Lite, capacity)})),
        "pids":{"per_gib":capacity.pids_per_gib,"max":capacity.pids_max,
            "floor":{"lite":crate::worker_profile::Profile::Lite.service_pids(),"full":crate::worker_profile::Profile::Full.service_pids()}},
        "capacity":{"limit":{"memory_bytes":capacity.memory_bytes,"cpus":capacity.cpus},
            "cpu_oversubscription":capacity.cpu_oversubscription,"admitted_cpus":capacity.admitted_cpus(),"reserved":used,
            "available":{"memory_bytes":capacity.memory_bytes.saturating_sub(used.memory_bytes),"cpus":capacity.admitted_cpus().saturating_sub(used.cpus)},
            "dynamic":{"active":dynamic_active(services),"limit":MAX_DYNAMIC_SERVICES,"max_memory_bytes":Shape::Tiny.limits().memory_bytes},
            "gpu":{"configured":capacity.gpu_devices,"in_use":gpus_in_use,"available":gpus_available}}})
}

#[cfg(test)]
mod tests;

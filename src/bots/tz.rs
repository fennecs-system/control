//! Safe host timezone loader resolving UTC, fixed offsets (`+10:00`), and
//! IANA TZif v2/v3 names (`Australia/Sydney`, `America/New_York`, etc.) from
//! system zoneinfo into pure [`control_bot::Timezone`] data.

use control_bot::Timezone;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_TZIF_BYTES: u64 = 64 * 1024;
const ZONEINFO_ROOTS: [&str; 2] = ["/var/db/timezone/zoneinfo", "/usr/share/zoneinfo"];

/// Validate an IANA timezone name (`Area/Location` or `Area/Region/Location`).
pub(crate) fn valid_iana_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.is_empty() || parts.len() > 3 {
        return false;
    }
    parts.iter().all(|part| {
        !part.is_empty()
            && *part != "."
            && *part != ".."
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
    })
}

/// Resolve an operator-supplied timezone specification (`timezone` or
/// `utc_offset_minutes`, falling back to `default_offset`) into pure
/// [`Timezone`] rules plus its canonical display name.
pub(crate) fn load_timezone(
    spec: Option<&str>,
    utc_offset_minutes: Option<i16>,
    default_offset: i16,
) -> Result<(Timezone, String), &'static str> {
    if let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) {
        if utc_offset_minutes.is_some() {
            return Err("Specify either timezone or utc_offset_minutes, not both.");
        }
        if let Some(fixed) = Timezone::parse_fixed(raw) {
            let name = fixed.name();
            return Ok((fixed, name));
        }
        if !valid_iana_name(raw) {
            return Err("Invalid timezone; use UTC, ±HH:MM, or an IANA zone like Australia/Sydney.");
        }
        let bytes = read_system_tzif(raw).ok_or("Unknown IANA timezone name on this host.")?;
        let tz = Timezone::parse_tzif(raw.to_owned(), &bytes)?;
        return Ok((tz, raw.to_owned()));
    }
    let offset = utc_offset_minutes.unwrap_or(default_offset);
    let tz = Timezone::fixed_offset(offset)?;
    let name = tz.name();
    Ok((tz, name))
}

fn read_system_tzif(iana: &str) -> Option<Vec<u8>> {
    for root_str in ZONEINFO_ROOTS {
        let root = Path::new(root_str);
        let Ok(canon_root) = root.canonicalize() else {
            continue;
        };
        let candidate: PathBuf = canon_root.join(iana);
        let Ok(canon_file) = candidate.canonicalize() else {
            continue;
        };
        // Ensure canonicalized zoneinfo aliases stay strictly inside zoneinfo root.
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&canon_file) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_TZIF_BYTES {
            continue;
        }
        let Ok(file) = File::open(&canon_file) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.take(MAX_TZIF_BYTES + 1).read_to_end(&mut bytes).is_ok() && (bytes.len() as u64) <= MAX_TZIF_BYTES {
            return Some(bytes);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_utc_fixed_offsets_and_host_iana_zones() {
        let (utc, name) = load_timezone(Some("UTC"), None, 0).unwrap();
        assert_eq!(utc, Timezone::Utc);
        assert_eq!(name, "UTC");

        let (fixed, name) = load_timezone(Some("+10:30"), None, 0).unwrap();
        assert_eq!(fixed, Timezone::FixedOffset { minutes: 630 });
        assert_eq!(name, "+10:30");

        // Rejects conflict and traversal.
        assert!(load_timezone(Some("UTC"), Some(60), 0).is_err());
        assert!(load_timezone(Some("../../etc/passwd"), None, 0).is_err());

        // On macOS / standard Linux, Australia/Sydney and America/New_York exist in zoneinfo.
        if ZONEINFO_ROOTS.iter().any(|r| Path::new(r).exists()) {
            let (syd, name) = load_timezone(Some("Australia/Sydney"), None, 0).unwrap();
            assert_eq!(name, "Australia/Sydney");
            // Jan 1 2026 is AEDT (+11:00 = +39600s); Jul 1 2026 is AEST (+10:00 = +36000s).
            assert_eq!(syd.offset_at(1_767_225_600), 11 * 3600);
            assert_eq!(syd.offset_at(1_782_864_000), 10 * 3600);
        }
    }
}

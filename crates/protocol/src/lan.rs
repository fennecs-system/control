//! Pure private LAN host/IP predicates shared by server admission policy and
//! client address parsing (RFC1918, loopback, link-local, ULA, CGNAT/Tailscale
//! `100.64.0.0/10`, and `.local` mDNS hostnames).
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

fn is_private_lan_v4(v4: Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    v4.is_loopback() || v4.is_private() || v4.is_link_local() || (a == 100 && (64..=127).contains(&b))
}

fn is_private_lan_v6(v6: Ipv6Addr) -> bool {
    let seg0 = v6.segments()[0];
    v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
}

/// Whether `ip` belongs to loopback or a private local/overlay network.
pub fn is_private_lan_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_lan_v4(v4),
        IpAddr::V6(v6) => is_private_lan_v6(v6),
    }
}

/// Whether a bare hostname or IP literal (without port or brackets) is eligible
/// for same-network plain HTTP when LAN access is explicitly enabled.
pub fn is_private_lan_host(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return is_private_lan_ip(ip);
    }
    let lower = trimmed.to_ascii_lowercase();
    lower == "localhost"
        || (lower.ends_with(".local")
            && lower.len() > ".local".len()
            && !lower.contains("..")
            && lower
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.')))
}

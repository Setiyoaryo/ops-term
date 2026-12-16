//! Unified NOC Network Toolbox logic: IPv4/IPv6 subnetting + CIDR splitting,
//! ISO / IS-IS NET encoding & decoding, and non-blocking TCP port probing.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToolTab {
    #[default]
    SubnetV4,
    SubnetV6,
    IsoNet,
    TcpProbe,
    Ping,
    Traceroute,
    Dns,
}

impl ToolTab {
    pub const ALL: [(Self, &'static str); 7] = [
        (Self::SubnetV4, "IPv4"),
        (Self::SubnetV6, "IPv6"),
        (Self::IsoNet, "ISO/NET"),
        (Self::TcpProbe, "TCP Probe"),
        (Self::Ping, "Ping"),
        (Self::Traceroute, "Trace"),
        (Self::Dns, "DNS"),
    ];
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ipv4Summary {
    pub cidr: String,
    pub network: String,
    pub broadcast: String,
    pub netmask: String,
    pub wildcard: String,
    pub first_usable: String,
    pub last_usable: String,
    pub usable_hosts: u64,
    pub total_addresses: u64,
    pub scope: &'static str,
}

pub fn ipv4_subnet(ip: &str, prefix: u32) -> Option<Ipv4Summary> {
    if prefix > 32 {
        return None;
    }
    let trimmed = ip.trim();
    let (addr_str, effective_prefix) = if let Some((a, p)) = trimmed.split_once('/') {
        let parsed = p.trim().parse::<u32>().ok()?;
        if parsed > 32 {
            return None;
        }
        (a.trim(), parsed)
    } else {
        (trimmed, prefix)
    };
    let addr: Ipv4Addr = addr_str.parse().ok()?;
    let ip_u = u32::from(addr);
    let mask: u32 = if effective_prefix == 0 {
        0
    } else {
        !0u32 << (32 - effective_prefix)
    };
    let wildcard = !mask;
    let net = ip_u & mask;
    let bcast = net | wildcard;
    let total = 1u64 << (32 - effective_prefix);
    let (first, last, usable) = match effective_prefix {
        32 => (net, net, 1),
        31 => (net, bcast, 2), // RFC 3021 PTP
        _ => (net + 1, bcast - 1, total.saturating_sub(2)),
    };
    let scope = if addr.is_loopback() {
        "Loopback (RFC 1122)"
    } else if addr.is_private() {
        "Private (RFC 1918)"
    } else if (ip_u & 0xFFC0_0000) == 0x6440_0000 {
        "CGNAT (RFC 6598)"
    } else if addr.is_link_local() {
        "Link-Local (RFC 3927)"
    } else if addr.is_multicast() {
        "Multicast"
    } else {
        "Public / Global"
    };
    Some(Ipv4Summary {
        cidr: format!("{}/{effective_prefix}", Ipv4Addr::from(net)),
        network: Ipv4Addr::from(net).to_string(),
        broadcast: Ipv4Addr::from(bcast).to_string(),
        netmask: Ipv4Addr::from(mask).to_string(),
        wildcard: Ipv4Addr::from(wildcard).to_string(),
        first_usable: Ipv4Addr::from(first).to_string(),
        last_usable: Ipv4Addr::from(last).to_string(),
        usable_hosts: usable,
        total_addresses: total,
        scope,
    })
}

/// Split an IPv4 CIDR into smaller subnets of `new_prefix`, capped at `limit` rows.
pub fn ipv4_split(
    ip: &str,
    prefix: u32,
    new_prefix: u32,
    limit: usize,
) -> Result<Vec<String>, String> {
    if prefix > 32 || new_prefix > 32 {
        return Err("Prefix must be between 0 and 32".into());
    }
    if new_prefix <= prefix {
        return Err(format!(
            "Split prefix /{new_prefix} must be larger than /{prefix}"
        ));
    }
    let addr: Ipv4Addr = ip
        .trim()
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
        .parse()
        .map_err(|_| "Invalid IPv4 address".to_string())?;
    let mask = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    let base = u32::from(addr) & mask;
    let shift = new_prefix - prefix;
    let total: u64 = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
    let step: u64 = 1u64 << (32 - new_prefix);
    let count = (total as usize).min(limit);
    let mut rows = Vec::with_capacity(count);
    for i in 0..count {
        let net = base.wrapping_add((i as u64 * step) as u32);
        let bcast = net.wrapping_add((step - 1) as u32);
        rows.push(format!(
            "{}/{new_prefix}   ({} – {})",
            Ipv4Addr::from(net),
            Ipv4Addr::from(net),
            Ipv4Addr::from(bcast)
        ));
    }
    Ok(rows)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ipv6Summary {
    pub compressed: String,
    pub expanded: String,
    pub network: String,
    pub last: String,
    pub slash64_blocks: String,
    pub scope: &'static str,
}

pub fn expand_ipv6(addr: Ipv6Addr) -> String {
    let segs = addr.segments();
    format!(
        "{:04x}:{:04x}:{:04x}:{:04x}:{:04x}:{:04x}:{:04x}:{:04x}",
        segs[0], segs[1], segs[2], segs[3], segs[4], segs[5], segs[6], segs[7]
    )
}

pub fn ipv6_subnet(ip: &str, prefix: u32) -> Option<Ipv6Summary> {
    if prefix > 128 {
        return None;
    }
    let trimmed = ip.trim();
    let (addr_str, p) = if let Some((a, pr)) = trimmed.split_once('/') {
        let parsed = pr.trim().parse::<u32>().ok()?;
        if parsed > 128 {
            return None;
        }
        (a.trim(), parsed)
    } else {
        (trimmed, prefix)
    };
    let addr: Ipv6Addr = addr_str.parse().ok()?;
    let val = u128::from(addr);
    let mask: u128 = if p == 0 { 0 } else { !0u128 << (128 - p) };
    let net = val & mask;
    let last = net | !mask;
    let blocks = if p <= 64 {
        let shift = 64 - p;
        if shift >= 64 {
            "2^64".to_string()
        } else {
            format!("{}", 1u64 << shift)
        }
    } else {
        format!("1 / 2^{}", p - 64)
    };
    let scope = if addr.is_loopback() {
        "Loopback (::1)"
    } else if (val >> 120) == 0xfc || (val >> 120) == 0xfd {
        "ULA (fc00::/7)"
    } else if (val >> 118) == 0x3fa {
        "Link-Local (fe80::/10)"
    } else if addr.is_multicast() {
        "Multicast (ff00::/8)"
    } else if (val >> 125) == 0x1 {
        "Global Unicast (2000::/3)"
    } else {
        "Reserved / Special"
    };
    Some(Ipv6Summary {
        compressed: format!("{addr}/{p}"),
        expanded: expand_ipv6(addr),
        network: format!("{}/{p}", Ipv6Addr::from(net)),
        last: Ipv6Addr::from(last).to_string(),
        slash64_blocks: blocks,
        scope,
    })
}

/// Encode an IS-IS ISO NET address from Area ID (e.g. `49.0001`), Loopback IPv4
/// (e.g. `10.255.0.1`), and optional NSEL (default `00`).
pub fn encode_iso_net(area: &str, loopback: &str, nsel: &str) -> Result<String, String> {
    let area_hex: String = area
        .trim()
        .chars()
        .filter(|c| *c != '.' && !c.is_whitespace())
        .collect();
    if area_hex.len() < 2
        || !area_hex.len().is_multiple_of(2)
        || !area_hex.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err("Area ID must be even-length hex (e.g. 49.0001)".into());
    }
    let ip: Ipv4Addr = loopback
        .trim()
        .parse()
        .map_err(|_| "Loopback must be a valid IPv4 address (e.g. 10.255.0.1)".to_string())?;
    let nsel_clean = nsel.trim();
    let nsel_hex = if nsel_clean.is_empty() {
        "00"
    } else {
        nsel_clean
    };
    if nsel_hex.len() != 2 || !nsel_hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("NSEL must be 2 hex digits (typically 00)".into());
    }
    let octets = ip.octets();
    let digits = format!(
        "{:03}{:03}{:03}{:03}",
        octets[0], octets[1], octets[2], octets[3]
    );
    let sys_id = format!("{}.{}.{}", &digits[0..4], &digits[4..8], &digits[8..12]);
    let formatted_area = if area_hex.len() == 6 {
        format!("{}.{}", &area_hex[0..2], &area_hex[2..6])
    } else {
        area_hex
    };
    Ok(format!(
        "{}.{}.{}",
        formatted_area.to_ascii_lowercase(),
        sys_id,
        nsel_hex.to_ascii_lowercase()
    ))
}

/// Decode an IS-IS ISO NET (e.g. `49.0001.0102.5500.0001.00`) back into
/// `(area, system_id, decoded_ipv4, nsel)`.
pub fn decode_iso_net(net: &str) -> Result<(String, String, Option<String>, String), String> {
    let hex: String = net
        .trim()
        .chars()
        .filter(|c| *c != '.' && !c.is_whitespace())
        .collect();
    if hex.len() < 16 || !hex.len().is_multiple_of(2) || !hex.chars().all(|c| c.is_ascii_hexdigit())
    {
        return Err("ISO NET must contain area + 12-char System ID + 2-char NSEL".into());
    }
    let nsel = hex[hex.len() - 2..].to_string();
    let sys_raw = &hex[hex.len() - 14..hex.len() - 2];
    let area_raw = &hex[..hex.len() - 14];
    let sys_id = format!("{}.{}.{}", &sys_raw[0..4], &sys_raw[4..8], &sys_raw[8..12]);
    let area = if area_raw.len() == 6 {
        format!("{}.{}", &area_raw[0..2], &area_raw[2..6])
    } else {
        area_raw.to_string()
    };
    let ipv4 = if sys_raw.chars().all(|c| c.is_ascii_digit()) {
        let a = sys_raw[0..3].parse::<u16>().ok();
        let b = sys_raw[3..6].parse::<u16>().ok();
        let c = sys_raw[6..9].parse::<u16>().ok();
        let d = sys_raw[9..12].parse::<u16>().ok();
        match (a, b, c, d) {
            (Some(a), Some(b), Some(c), Some(d))
                if a <= 255 && b <= 255 && c <= 255 && d <= 255 =>
            {
                Some(format!("{a}.{b}.{c}.{d}"))
            }
            _ => None,
        }
    } else {
        None
    };
    Ok((area, sys_id, ipv4, nsel))
}

/// Parse a comma/space-separated port list (e.g. `22, 23, 179, 443, 830`).
pub fn parse_ports(input: &str) -> Result<Vec<u16>, String> {
    let mut ports = Vec::new();
    for token in input.split(|c: char| c == ',' || c.is_whitespace()) {
        let t = token.trim();
        if t.is_empty() {
            continue;
        }
        let port: u16 = t.parse().map_err(|_| format!("Invalid port: {t}"))?;
        if port == 0 {
            return Err("Port 0 is not valid".into());
        }
        if !ports.contains(&port) {
            ports.push(port);
        }
    }
    if ports.is_empty() {
        return Err("Enter at least one port (e.g. 22, 23, 179, 443)".into());
    }
    if ports.len() > 24 {
        return Err("Limit probe to 24 ports at a time".into());
    }
    Ok(ports)
}

/// Probe TCP ports directly with bounded timeout (no shell invocation).
pub fn probe_tcp(host: &str, ports: &[u16], timeout_ms: u64) -> String {
    let host = host.trim();
    if host.is_empty() {
        return "Host is required.".into();
    }
    let timeout = Duration::from_millis(timeout_ms.clamp(200, 5000));
    let mut lines = Vec::with_capacity(ports.len() + 1);
    lines.push(format!(
        "TCP probe {host} (timeout {} ms):",
        timeout.as_millis()
    ));
    for &port in ports {
        let addr_str = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let resolved: Vec<SocketAddr> = match addr_str.to_socket_addrs() {
            Ok(iter) => iter.collect(),
            Err(error) => {
                lines.push(format!("  {port:<5}  RESOLVE ERR  ({error})"));
                continue;
            }
        };
        let Some(&target) = resolved.first() else {
            lines.push(format!("  {port:<5}  NO ADDRESS"));
            continue;
        };
        let started = Instant::now();
        match TcpStream::connect_timeout(&target, timeout) {
            Ok(_) => {
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                lines.push(format!("  {port:<5}  OPEN         {ms:6.1} ms  ({target})"));
            }
            Err(error) => {
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                lines.push(format!("  {port:<5}  CLOSED/FAIL  {ms:6.1} ms  ({error})"));
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_summary_handles_ptp_and_standard_subnets() {
        let s = ipv4_subnet("10.255.0.5", 30).unwrap();
        assert_eq!(s.network, "10.255.0.4");
        assert_eq!(s.broadcast, "10.255.0.7");
        assert_eq!(s.first_usable, "10.255.0.5");
        assert_eq!(s.last_usable, "10.255.0.6");
        assert_eq!(s.usable_hosts, 2);
        assert_eq!(s.wildcard, "0.0.0.3");

        let ptp = ipv4_subnet("100.64.1.1/31", 24).unwrap();
        assert_eq!(ptp.usable_hosts, 2);
        assert_eq!(ptp.first_usable, "100.64.1.0");
        assert_eq!(ptp.last_usable, "100.64.1.1");
        assert!(ptp.scope.contains("CGNAT"));
    }

    #[test]
    fn ipv4_splitter_generates_subnetworks() {
        let rows = ipv4_split("192.168.10.0", 24, 26, 16).unwrap();
        assert_eq!(rows.len(), 4);
        assert!(rows[0].starts_with("192.168.10.0/26"));
        assert!(rows[3].starts_with("192.168.10.192/26"));
        assert!(ipv4_split("192.168.10.0", 24, 24, 16).is_err());
    }

    #[test]
    fn ipv6_summary_expands_and_counts_blocks() {
        let s = ipv6_subnet("2001:db8:abcd::1", 48).unwrap();
        assert_eq!(s.network, "2001:db8:abcd::/48");
        assert_eq!(s.slash64_blocks, "65536");
        assert_eq!(s.expanded, "2001:0db8:abcd:0000:0000:0000:0000:0001");
    }

    #[test]
    fn iso_net_round_trips_loopback_address() {
        let net = encode_iso_net("49.0001", "10.255.0.1", "00").unwrap();
        assert_eq!(net, "49.0001.0102.5500.0001.00");
        let (area, sys_id, ip, nsel) = decode_iso_net(&net).unwrap();
        assert_eq!(area, "49.0001");
        assert_eq!(sys_id, "0102.5500.0001");
        assert_eq!(ip.as_deref(), Some("10.255.0.1"));
        assert_eq!(nsel, "00");
    }

    #[test]
    fn parse_ports_deduplicates_and_rejects_bad_input() {
        assert_eq!(parse_ports("22, 179 22, 443").unwrap(), vec![22, 179, 443]);
        assert!(parse_ports("").is_err());
        assert!(parse_ports("0").is_err());
        assert!(parse_ports("abc").is_err());
    }
}

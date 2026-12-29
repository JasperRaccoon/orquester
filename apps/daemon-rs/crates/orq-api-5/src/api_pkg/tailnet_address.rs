//! Port of packages/api/src/tailnet-address.ts
//!
//! Whether a host a client dials is on the tailnet: a `*.ts.net` MagicDNS name or an address in `fd7a:115c:a1e0::/48`.
//! `100.64.0.0/10` alone is NOT enough: other VPNs (Cloudflare WARP) and carrier NAT share it.

/// Tailscale's IPv6 ULA prefix (`fd7a:115c:a1e0::/48`), as its first three 16-bit groups.
const TAILSCALE_IPV6_GROUPS: [u16; 3] = [0xfd7a, 0x115c, 0xa1e0];

/// The 8 groups of an IPv6 address (brackets and a `%zone` allowed), or null when it is not one.
fn ipv6_groups(text: &str) -> Option<Vec<u16>> {
    let mut value = rt::str16::trim(text);
    if let Some(inner) = value.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
        value = inner;
    }
    if let Some((address, _zone)) = value.split_once('%') {
        value = address;
    }
    if !value.contains(':') {
        return None;
    }
    // An embedded IPv4 tail (`::ffff:1.2.3.4`) counts as two groups.
    let mut value = value.to_owned();
    let v4 = rt::re!(r"(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$").exec(&value).map(|found| {
        let bytes = [1, 2, 3, 4].map(|group| found.str(group).parse::<u16>().unwrap_or(u16::MAX));
        (found.start(), bytes)
    });
    if let Some((start, bytes)) = v4 {
        if bytes.iter().any(|&byte| byte > 255) {
            return None;
        }
        value.truncate(start);
        value.push_str(&format!("{:x}:{:x}", (bytes[0] << 8) | bytes[1], (bytes[2] << 8) | bytes[3]));
    }
    let halves: Vec<&str> = value.split("::").collect();
    let parse = |part: &str| -> Option<Vec<u16>> {
        if part.is_empty() {
            return Some(Vec::new());
        }
        let group = |group: &str| rt::re!(r"^[0-9a-f]{1,4}$", "i").test(group).then(|| u16::from_str_radix(group, 16).ok()).flatten();
        part.split(':').map(group).collect()
    };
    match halves[..] {
        [whole] => parse(whole).filter(|groups| groups.len() == 8),
        [head, tail] => {
            let (mut groups, tail) = (parse(head)?, parse(tail)?);
            if groups.len() + tail.len() > 7 {
                return None;
            }
            groups.resize(8 - tail.len(), 0);
            groups.extend(tail);
            Some(groups)
        }
        _ => None,
    }
}

/// Whether `address` is in Tailscale's IPv6 range `fd7a:115c:a1e0::/48`.
pub fn is_tailscale_ipv6(address: &str) -> bool {
    ipv6_groups(address).is_some_and(|groups| groups.starts_with(&TAILSCALE_IPV6_GROUPS))
}

/// Whether a host a client dials (a URL's hostname, bracketed IPv6 allowed) is on the tailnet: a MagicDNS name (`*.ts.net`)
/// or a Tailscale IPv6 address. A bare `100.x.y.z` is not enough (see the module note).
pub fn is_tailnet_host(host: &str) -> bool {
    let name = rt::str16::trim(host).to_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name);
    name.ends_with(".ts.net") || is_tailscale_ipv6(name)
}

#[cfg(test)]
#[path = "tailnet_address_test.rs"]
mod tailnet_address_test;

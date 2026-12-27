//! `trustProxy`: which hops of `x-forwarded-for` are believed (`proxy-addr`, `forwarded`, `ipaddr.js`).
use rt::{Error, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::rc::Rc;

/// `trustProxy` as a function.
pub type TrustFn = Rc<dyn Fn(&str, usize) -> bool>;
/// `Fastify({ trustProxy })`.
#[derive(Clone, Default)]
pub enum TrustProxy {
    /// `false`: `request.ip` is the peer.
    #[default]
    None,
    /// `true`: everyone is trusted, so `request.ip` is the leftmost address.
    All,
    /// Addresses, subnets and `loopback`, `linklocal`, `uniquelocal`, separated by commas.
    Subnets(String),
    /// How many hops.
    Hops(usize),
    /// `(address, hop) => boolean`.
    Fn(TrustFn),
}
impl From<bool> for TrustProxy {
    fn from(on: bool) -> Self {
        if on { Self::All } else { Self::None }
    }
}
impl From<&str> for TrustProxy {
    fn from(list: &str) -> Self {
        Self::Subnets(list.into())
    }
}
impl TrustProxy {
    /// `getTrustProxyFn(trustProxy)`: fails for a text that is no address.
    pub(crate) fn compile(&self) -> Result<Option<TrustFn>> {
        Ok(Some(match self {
            Self::None => return Ok(None),
            Self::All => Rc::new(|_, _| true),
            Self::Hops(n) => {
                let n = *n;
                Rc::new(move |_, i| i < n)
            }
            Self::Fn(f) => f.clone(),
            Self::Subnets(list) if list.is_empty() => return Ok(None),
            Self::Subnets(list) => {
                let subnets = compile(&list.split(',').map(rt::str16::trim).collect::<Vec<_>>())?;
                Rc::new(move |addr, _| parse_ip(addr).is_some_and(|ip| subnets.iter().any(|(net, bits)| matches(ip, *net, *bits))))
            }
        }))
    }
}

/// `ipaddr.parse(text)`: also the short, hexadecimal and octal IPv4 forms it takes. A zone is dropped.
pub(crate) fn parse_ip(text: &str) -> Option<IpAddr> {
    if text.contains(':') { parse_v6(text).map(IpAddr::V6) } else { parse_v4(text).map(IpAddr::V4) }
}
/// `ipv4Part` as `parseInt` reads it; with `octal`, a leading zero makes it octal, up to its first 8 or 9.
fn v4_part(text: &str, octal: bool) -> Option<u64> {
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return if hex.is_empty() { None } else { u64::from_str_radix(hex, 16).ok() };
    }
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if octal && text.starts_with('0') {
        let end = text.find(['8', '9']).unwrap_or(text.len());
        return u64::from_str_radix(&text[..end], 8).ok();
    }
    text.parse().ok()
}
fn v4_parts(text: &str, octal: bool) -> Option<Ipv4Addr> {
    let parts = text.split('.').map(|t| v4_part(t, octal).and_then(|n| u8::try_from(n).ok())).collect::<Option<Vec<_>>>()?;
    <[u8; 4]>::try_from(parts).ok().map(Ipv4Addr::from)
}
fn parse_v4(text: &str) -> Option<Ipv4Addr> {
    if text.contains('.') { v4_parts(text, true) } else { v4_part(text, true).and_then(|n| u32::try_from(n).ok()).map(Ipv4Addr::from) }
}
fn parse_v6(text: &str) -> Option<Ipv6Addr> {
    if rt::re!(r"^(::)?((?:[0-9a-f]+::?)+)?([0-9a-f]+)?(::)?(%[0-9a-z]{1,})?$", "i").test(text) {
        return expand_v6(text, 8);
    }
    let m = rt::re!(r"^((?:(?:[0-9a-f]+::?)+)|(?:::)(?:(?:[0-9a-f]+::?)+)?)([0-9a-fx.]+)(%[0-9a-z]{1,})?$", "i").exec(text)?;
    let v4 = v4_parts(m.str(2), false)?;
    // As there, one colon is cut even of a `::`: such an address has too few parts.
    let head = m.str(1);
    let mut parts = expand_parts(&head[..head.len() - 1], 6)?;
    let [a, b, c, d] = v4.octets();
    parts.extend([u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])]);
    <[u16; 8]>::try_from(parts).ok().map(Ipv6Addr::from)
}
fn expand_v6(text: &str, parts: usize) -> Option<Ipv6Addr> {
    let text = text.split_once('%').map_or(text, |(a, _)| a);
    <[u16; 8]>::try_from(expand_parts(text, parts)?).ok().map(Ipv6Addr::from)
}
/// `expandIPv6(string, parts)`: `::` becomes the zeros that are missing.
fn expand_parts(text: &str, parts: usize) -> Option<Vec<u16>> {
    if text.find("::") != text.rfind("::") {
        return None;
    }
    let colons = text.matches(':').count() - usize::from(text.starts_with("::")) - usize::from(text.ends_with("::"));
    let missing = parts.checked_sub(colons)?;
    let text = text.replacen("::", &format!(":{}", "0:".repeat(missing)), 1);
    let text = text.strip_prefix(':').unwrap_or(&text);
    let text = text.strip_suffix(':').unwrap_or(text);
    text.split(':').map(|p| u16::from_str_radix(p, 16).ok()).collect()
}
fn compile(list: &[&str]) -> Result<Vec<(IpAddr, u32)>> {
    let mut out = vec![];
    for item in list {
        let ranges: &[&str] = match *item {
            "linklocal" => &["169.254.0.0/16", "fe80::/10"],
            "loopback" => &["127.0.0.1/8", "::1/128"],
            "uniquelocal" => &["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "fc00::/7"],
            _ => std::slice::from_ref(item),
        };
        for r in ranges {
            out.push(notation(r)?);
        }
    }
    Ok(out)
}
fn notation(note: &str) -> Result<(IpAddr, u32)> {
    let (address, range) = note.rsplit_once('/').map_or((note, None), |(a, r)| (a, Some(r)));
    let mut ip = parse_ip(address).ok_or_else(|| Error::type_error(format!("invalid IP address: {address}")))?;
    if let (None, IpAddr::V6(v6)) = (range, ip) {
        ip = mapped(v6).map_or(ip, IpAddr::V4);
    }
    let max = if ip.is_ipv6() { 128 } else { 32 };
    let bits = match range {
        None => Some(max),
        Some(r) if !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()) => r.parse().ok(),
        Some(r) if ip.is_ipv4() => match parse_ip(r) {
            Some(IpAddr::V4(mask)) => {
                let bits = u32::from(mask).leading_ones();
                (u32::from(mask) == u32::MAX.checked_shl(32 - bits).unwrap_or(0)).then_some(bits)
            }
            _ => None,
        },
        Some(_) => None,
    };
    bits.filter(|b| (1..=max).contains(b)).map(|b| (ip, b)).ok_or_else(|| Error::type_error(format!("invalid range on address: {note}")))
}
/// `ip.isIPv4MappedAddress() ? ip.toIPv4Address()`.
fn mapped(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    ip.to_ipv4_mapped()
}
fn matches(ip: IpAddr, net: IpAddr, bits: u32) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => prefix(u32::from(a) as u128, u32::from(n) as u128, 32, bits),
        (IpAddr::V6(a), IpAddr::V4(n)) => mapped(a).is_some_and(|a| prefix(u32::from(a) as u128, u32::from(n) as u128, 32, bits)),
        (IpAddr::V6(a), IpAddr::V6(n)) => prefix(a.into(), n.into(), 128, bits),
        (IpAddr::V4(a), IpAddr::V6(n)) => prefix(a.to_ipv6_mapped().into(), n.into(), 128, bits),
    }
}
fn prefix(a: u128, b: u128, width: u32, bits: u32) -> bool {
    (a ^ b) >> (width - bits) == 0
}

/// `forwarded(req)`: the peer, then `x-forwarded-for` from its end.
pub(crate) fn forwarded(peer: Option<String>, header: Option<&str>) -> Vec<Option<String>> {
    let mut out = vec![peer];
    let header = header.unwrap_or_default();
    // Only spaces are cut, and an empty entry is none.
    out.extend(header.rsplit(',').map(|p| p.trim_matches(' ')).filter(|p| !p.is_empty()).map(|p| Some(p.to_string())));
    out
}
/// `proxyAddr.all(req, trust)`: from the peer to the first address nobody vouches for.
pub(crate) fn all(peer: Option<String>, header: Option<&str>, trust: &TrustFn) -> Vec<Option<String>> {
    let mut addrs = forwarded(peer, header);
    let last = addrs.len() - 1;
    if let Some(i) = (0..last).find(|i| !trust(addrs[*i].as_deref().unwrap_or(""), *i)) {
        addrs.truncate(i + 1);
    }
    addrs
}

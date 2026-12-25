//! `isIP`, `isIPv4`, `isIPv6` and `net.BlockList`.
use crate::errors::coded;
use rt_core::Result;
use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// `net.isIPv4(s)`.
pub fn is_ipv4(s: &str) -> bool {
    s.parse::<Ipv4Addr>().is_ok()
}
/// `net.isIPv6(s)`: a `%zone` is allowed, brackets are not.
pub fn is_ipv6(s: &str) -> bool {
    let (addr, zone) = match s.split_once('%') {
        Some((a, z)) => (a, Some(z)),
        None => (s, None),
    };
    addr.parse::<Ipv6Addr>().is_ok() && zone.is_none_or(|z| !z.is_empty() && z.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b)))
}
/// `net.isIP(s)`: 4, 6, or 0.
pub fn is_ip(s: &str) -> u8 {
    if is_ipv4(s) {
        4
    } else if is_ipv6(s) {
        6
    } else {
        0
    }
}

/// `"ipv4"` / `"ipv6"`, as `BlockList` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Ipv4,
    Ipv6,
}

#[derive(Clone, Copy, Debug)]
enum Rule {
    Address(IpAddr),
    Range(IpAddr, IpAddr),
    Subnet(IpAddr, u8),
}

/// `net.BlockList`. IPv4-mapped IPv6 addresses match IPv4 rules, and the reverse.
#[derive(Clone, Debug, Default)]
pub struct BlockList {
    rules: RefCell<Vec<Rule>>,
}

impl BlockList {
    /// `new BlockList()`.
    pub fn new() -> Self {
        Self::default()
    }
    /// `addAddress(address, family)`; `ERR_INVALID_ADDRESS` for text that is not one.
    pub fn add_address(&self, address: &str, family: Family) -> Result<()> {
        let a = parse(address, family)?;
        self.rules.borrow_mut().push(Rule::Address(a));
        Ok(())
    }
    /// `addRange(start, end, family)`, both ends included.
    pub fn add_range(&self, start: &str, end: &str, family: Family) -> Result<()> {
        let (a, b) = (parse(start, family)?, parse(end, family)?);
        if number(a) > number(b) {
            return Err(coded("TypeError", "ERR_INVALID_ARG_VALUE", format!("The argument 'start' must come before end. Received '{start}'")));
        }
        self.rules.borrow_mut().push(Rule::Range(a, b));
        Ok(())
    }
    /// `addSubnet(network, prefix, family)`.
    pub fn add_subnet(&self, network: &str, prefix: u8, family: Family) -> Result<()> {
        let net = parse(network, family)?;
        let max = if family == Family::Ipv4 { 32 } else { 128 };
        if prefix > max {
            return Err(coded("RangeError", "ERR_OUT_OF_RANGE", format!("The value of \"prefix\" is out of range. It must be >= 0 && <= {max}. Received {prefix}")));
        }
        self.rules.borrow_mut().push(Rule::Subnet(net, prefix));
        Ok(())
    }
    /// `check(address, family)`: whether a rule covers it. False for text that is not an address.
    pub fn check(&self, address: &str, family: Family) -> bool {
        parse(address, family).is_ok_and(|a| self.check_addr(a))
    }
    /// `check` for an address already parsed.
    pub fn check_addr(&self, address: IpAddr) -> bool {
        let at = number(address);
        self.rules.borrow().iter().rev().any(|rule| match rule {
            Rule::Address(a) => number(*a) == at,
            Rule::Range(a, b) => (number(*a)..=number(*b)).contains(&at),
            // An IPv4 network of /n is the mapped network of /(96+n).
            Rule::Subnet(net, prefix) => {
                let bits = if net.is_ipv4() { 96 + *prefix as u32 } else { *prefix as u32 };
                bits == 0 || (number(*net) ^ at) >> (128 - bits) == 0
            }
        })
    }
}

fn number(a: IpAddr) -> u128 {
    match a {
        IpAddr::V4(a) => a.to_ipv6_mapped().to_bits(),
        IpAddr::V6(a) => a.to_bits(),
    }
}
fn parse(s: &str, family: Family) -> Result<IpAddr> {
    let parsed = match family {
        Family::Ipv4 => s.parse::<Ipv4Addr>().ok().map(IpAddr::V4),
        Family::Ipv6 => s.split('%').next().and_then(|s| s.parse::<Ipv6Addr>().ok()).map(IpAddr::V6),
    };
    parsed.ok_or_else(|| coded("Error", "ERR_INVALID_ADDRESS", "Invalid socket address"))
}

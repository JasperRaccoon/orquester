//! JavaScript numbers. `f64::is_finite`, `is_nan`, `floor`, `ceil`, `trunc`, `abs`, `sqrt` already behave as JS's.
use serde_json::Value;

/// `Number.MAX_SAFE_INTEGER`.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
/// `Number.MIN_SAFE_INTEGER`.
pub const MIN_SAFE_INTEGER: i64 = -MAX_SAFE_INTEGER;

/// `String(n)`, `n.toString()`, `${n}`. For an `i64` use its own `to_string()`.
pub fn to_string(n: f64) -> String {
    ryu_js::Buffer::new().format(n).to_owned()
}
/// `n.toString(radix)` (2 to 36), fractions included.
pub fn to_string_radix(n: f64, radix: u32) -> String {
    if radix == 10 || !n.is_finite() {
        return to_string(n);
    }
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let base = radix.clamp(2, 36) as f64;
    // V8's DoubleToRadixCString.
    let value = n.abs();
    let mut integer = value.floor();
    let mut fraction = value - integer;
    let mut delta = (0.5 * (f64::from_bits(value.to_bits() + 1) - value)).max(f64::from_bits(1));
    let mut decimals: Vec<u8> = Vec::new();
    if fraction >= delta {
        loop {
            fraction *= base;
            delta *= base;
            let digit = fraction as usize;
            decimals.push(digit as u8);
            fraction -= digit as f64;
            if (fraction > 0.5 || (fraction == 0.5 && digit & 1 == 1)) && fraction + delta > 1.0 {
                // Round up, propagating the carry.
                loop {
                    match decimals.pop() {
                        None => {
                            integer += 1.0;
                            break;
                        }
                        Some(d) if (d as u32) + 1 < radix => {
                            decimals.push(d + 1);
                            break;
                        }
                        Some(_) => {}
                    }
                }
                break;
            }
            if fraction < delta {
                break;
            }
        }
    }
    let mut whole: Vec<u8> = Vec::new();
    // Above 2^53 the low digits carry no information: V8 prints zeros.
    while integer.to_bits() >> 52 & 0x7ff >= 0x3ff + 53 {
        integer /= base;
        whole.push(b'0');
    }
    loop {
        let rest = integer % base;
        whole.push(DIGITS[rest as usize]);
        integer = (integer - rest) / base;
        if integer <= 0.0 {
            break;
        }
    }
    if n < 0.0 {
        whole.push(b'-');
    }
    whole.reverse();
    if !decimals.is_empty() {
        whole.push(b'.');
        whole.extend(decimals.iter().map(|d| DIGITS[*d as usize]));
    }
    whole.into_iter().map(char::from).collect()
}
/// `n.toFixed(digits)`: exact ties round away from zero.
pub fn to_fixed(n: f64, digits: usize) -> String {
    if !n.is_finite() || n.abs() >= 1e21 {
        return to_string(n);
    }
    let digits = digits.min(100);
    // Every double has a finite decimal expansion; 1074 places are always enough, 60 past the cut decide a tie.
    let exact = format!("{:.*}", digits + 1080, n.abs());
    let cut = exact.len() - 1080;
    let up = exact.as_bytes()[cut] >= b'5';
    let mut kept: Vec<u8> = exact.as_bytes()[..cut].to_vec();
    if kept.last() == Some(&b'.') {
        kept.pop();
    }
    if up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, b'1');
                break;
            }
            i -= 1;
            match kept[i] {
                b'.' => {}
                b'9' => kept[i] = b'0',
                _ => {
                    kept[i] += 1;
                    break;
                }
            }
        }
    }
    let text: String = kept.into_iter().map(char::from).collect();
    if n < 0.0 { format!("-{text}") } else { text }
}

/// `parseInt(s, radix)`: the leading integer, `NaN` when there is none. Radix 0 or 10 also reads `0x…` when 0.
pub fn parse_int(s: &str, radix: u32) -> f64 {
    let mut t = crate::str16::trim_start(s);
    let mut sign = 1.0;
    if let Some(rest) = t.strip_prefix('-') {
        sign = -1.0;
        t = rest;
    } else if let Some(rest) = t.strip_prefix('+') {
        t = rest;
    }
    let mut radix = radix;
    if radix == 0 || radix == 16 {
        match t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
            Some(rest) => {
                t = rest;
                radix = 16;
            }
            None if radix == 0 => radix = 10,
            None => {}
        }
    }
    if !(2..=36).contains(&radix) {
        return f64::NAN;
    }
    let end = t.bytes().position(|b| !(b as char).is_digit(radix)).unwrap_or(t.len());
    let digits = &t[..end];
    if digits.is_empty() {
        return f64::NAN;
    }
    if radix == 10 {
        return sign * digits.parse::<f64>().unwrap_or(f64::NAN);
    }
    if let Ok(n) = u64::from_str_radix(digits, radix) {
        if n <= MAX_SAFE_INTEGER as u64 {
            return sign * n as f64;
        }
    }
    let digits = digits.bytes().map(|b| (b as char).to_digit(radix).unwrap_or(0));
    if radix.is_power_of_two() {
        // The leading 64 bits, their last one set when anything after them is: rounds as the whole number does.
        let (mut lead, mut dropped, mut sticky) = (0u64, 0, false);
        for bit in digits.flat_map(|d| (0..radix.trailing_zeros()).rev().map(move |i| u64::from(d >> i & 1))) {
            if lead >> 63 == 0 {
                lead = lead << 1 | bit;
            } else {
                dropped += 1;
                sticky |= bit == 1;
            }
        }
        return sign * (lead | sticky as u64) as f64 * 2f64.powi(dropped);
    }
    // V8 adds up runs of digits that fit 32 bits, and rounds after each.
    let (mut n, mut part, mut scale) = (0.0, 0u32, 1u32);
    for d in digits {
        if scale * radix > u32::MAX / 36 {
            n = n * f64::from(scale) + f64::from(part);
            (part, scale) = (0, 1);
        }
        part = part * radix + d;
        scale *= radix;
    }
    sign * (n * f64::from(scale) + f64::from(part))
}
/// `parseFloat(s)`.
pub fn parse_float(s: &str) -> f64 {
    let t = crate::str16::trim_start(s);
    let unsigned = t.strip_prefix(['-', '+']).unwrap_or(t);
    if unsigned.starts_with("Infinity") {
        return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let end = t.len() - unsigned.len() + decimal_len(unsigned);
    t[..end].parse().unwrap_or(f64::NAN)
}
/// The length of the longest decimal literal `s` starts with.
fn decimal_len(s: &str) -> usize {
    let b = s.as_bytes();
    let digits = |from: usize| b[from.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
    let whole = digits(0);
    let mut end = whole;
    let mut any = whole > 0;
    if b.get(end) == Some(&b'.') {
        let frac = digits(end + 1);
        if any || frac > 0 {
            end += 1 + frac;
            any = true;
        }
    }
    if any && matches!(b.get(end), Some(b'e' | b'E')) {
        let sign = matches!(b.get(end + 1), Some(b'+' | b'-')) as usize;
        let exp = digits(end + 1 + sign);
        if exp > 0 {
            end += 1 + sign + exp;
        }
    }
    if any { end } else { 0 }
}
/// `Number(s)` of a string: `""` is 0, anything not wholly a number is `NaN`.
pub fn number(s: &str) -> f64 {
    let t = crate::str16::trim(s);
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(d) = t.strip_prefix(prefix) {
            return if !d.is_empty() && d.chars().all(|c| c.is_digit(radix)) { parse_int(d, radix) } else { f64::NAN };
        }
    }
    let unsigned = t.strip_prefix(['-', '+']).unwrap_or(t);
    if unsigned == "Infinity" {
        return if t.starts_with('-') { f64::NEG_INFINITY } else { f64::INFINITY };
    }
    let n = decimal_len(unsigned);
    if n == 0 || n != unsigned.len() { f64::NAN } else { t.parse().unwrap_or(f64::NAN) }
}
/// `Number(value)` of any JSON value: null is 0, booleans 0 and 1, arrays and objects through `String(value)`.
pub fn number_value(value: &Value) -> f64 {
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => *b as u8 as f64,
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => number(s),
        Value::Array(_) => number(&crate::json::string(value)),
        Value::Object(_) => f64::NAN,
    }
}

/// `Math.round(n)`: halves go up, also below zero (`-2.5` gives `-2`).
pub fn round(n: f64) -> f64 {
    if !n.is_finite() || n.abs() >= 4503599627370496.0 {
        return n;
    }
    let f = n.floor();
    if n - f >= 0.5 { f + 1.0 } else { f }
}
/// `Math.round(n)` as an integer (0 for `NaN`).
pub fn round_i64(n: f64) -> i64 {
    round(n) as i64
}
/// `Math.max(a, b)`: `NaN` if either is.
pub fn max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
/// `Math.min(a, b)`: `NaN` if either is.
pub fn min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
/// `Math.random()`.
pub fn random() -> f64 {
    rand::random()
}
/// `Math.imul(a, b)`.
pub fn imul(a: i32, b: i32) -> i32 {
    a.wrapping_mul(b)
}
/// `n | 0`.
pub fn to_int32(n: f64) -> i32 {
    to_uint32(n) as i32
}
/// `n >>> 0`.
pub fn to_uint32(n: f64) -> u32 {
    if n.is_finite() { n.trunc().rem_euclid(4294967296.0) as u32 } else { 0 }
}
/// `Number.isInteger(n)`.
pub fn is_integer(n: f64) -> bool {
    n.is_finite() && n.trunc() == n
}
/// `Number.isSafeInteger(n)`.
pub fn is_safe_integer(n: f64) -> bool {
    is_integer(n) && n.abs() <= MAX_SAFE_INTEGER as f64
}
/// `n` as an integer when `Number.isSafeInteger(n)`: `parseInt` plus its check in one step.
pub fn safe_int(n: f64) -> Option<i64> {
    is_safe_integer(n).then_some(n as i64)
}

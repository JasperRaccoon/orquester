//! Port of apps/daemon/src/agent-host/support/minimum-version.ts
use rt::{num, re};

/// Whether the dotted `version` is at least `minimum`, segment by segment. A segment that is no number counts as 0, and a version that could
/// not be read (`None`) fails.
pub fn meets_minimum_version(version: Option<&str>, minimum: &str) -> bool {
    let Some(version) = version else { return false };
    let parse = |value: &str| -> Vec<f64> {
        let parts = re!(r"[.+-]").split(value).into_iter().map(|part| num::parse_int(part, 10));
        parts.map(|part| if part.is_finite() { part } else { 0.0 }).collect()
    };
    let (left, right) = (parse(version), parse(minimum));
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0.0);
        let b = right.get(index).copied().unwrap_or(0.0);
        if a != b {
            return a > b;
        }
    }
    true
}

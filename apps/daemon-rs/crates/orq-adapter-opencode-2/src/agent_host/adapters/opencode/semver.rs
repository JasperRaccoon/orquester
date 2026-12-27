//! Port of apps/daemon/src/agent-host/adapters/opencode/semver.ts
//!
//! Agent host: the tiny semver comparison the OpenCode version gate needs (spec §3.2 "Each adapter gates on a minimum CLI version at
//! session start").
//!
//! The gate compares two `major.minor.patch` triples and nothing else. Pre-release and build metadata are parsed off and ignored:
//! `1.18.5-rc.1` is treated as `1.18.5`, which is the permissive direction and matches T3's `compareSemverVersions`.
//!
//! The gate matters more than it looks: `1.18.5` vs `1.18.31` is exactly the case a lexicographic compare gets wrong.

use rt::{num, str16};

/// An `x.y.z` version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Semver {
    pub major: i64,
    pub minor: i64,
    pub patch: i64,
}

/// The first `x.y.z` in `value`. `None` when none can be read, which the gate treats as unsupported.
pub fn parse_semver(value: Option<&str>) -> Option<Semver> {
    let found = rt::re!(r"(\d+)\.(\d+)\.(\d+)").exec(str16::trim(value?))?;
    let part = |index| num::number(found.str(index)) as i64;
    Some(Semver { major: part(1), minor: part(2), patch: part(3) })
}

/// The minimum this adapter was validated against (§4.1). An out-of-range CLI is **refused with the required version in the message**,
/// never started and allowed to fail on the first unrecognised frame (§10).
pub const MINIMUM_OPENCODE_VERSION: &str = "1.14.19";

/// Whether `version` can be read and is at least [`MINIMUM_OPENCODE_VERSION`].
pub fn meets_minimum_open_code_version(version: Option<&str>) -> bool {
    match (parse_semver(version), parse_semver(Some(MINIMUM_OPENCODE_VERSION))) {
        (Some(version), Some(minimum)) => version >= minimum,
        _ => false,
    }
}

/// What the user reads when the gate refuses `version`; `None` is a version that could not be read.
pub fn too_old_message(version: Option<&str>) -> String {
    match version {
        None => format!("Could not read an OpenCode version. Orquester requires OpenCode v{MINIMUM_OPENCODE_VERSION} or newer."),
        Some(version) => format!("OpenCode v{version} is too old. Upgrade to v{MINIMUM_OPENCODE_VERSION} or newer."),
    }
}

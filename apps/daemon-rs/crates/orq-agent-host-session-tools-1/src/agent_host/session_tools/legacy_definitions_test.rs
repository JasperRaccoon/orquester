//! Port of apps/daemon/src/agent-host/session-tools/legacy-definitions.test.ts
//!
//! The copy is pinned by its hash: an old daemon's handlers match only the exact names and argument shapes it was built with, so
//! it must never change.
use super::*;

/// SHA-256 of the copy as verified equal to the old toolkits' `tools/list` (integration branch c11be4ef).
const FROZEN_SHA256: &str = "a2ebf7debbc25253f569fefc1259e7d230ae21925c6e593ed0759d7afe49e68b";

/// the frozen copy is the old server's tools/list, instruction block and secret keys, unchanged
#[test]
fn the_frozen_copy_is_unchanged() {
    let copy = rt::json::stringify(&(&*LEGACY_SESSION_TOOL_DEFINITIONS, LEGACY_SESSION_TOOL_INSTRUCTIONS, &*LEGACY_SECRET_RESULT_KEYS));
    assert_eq!(rt::crypto::sha256_hex(copy), FROZEN_SHA256, "the legacy definitions are frozen: an old daemon runs handlers for exactly these");
}

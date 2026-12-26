//! Port of apps/daemon/src/agent-host/support/code-stamp.ts
//!
//! The identity of the code the agent host RUNS. The host survives a deploy on purpose (§3.1), so it reports the stamp it
//! started from in `/health`; the daemon computes its own at boot; a difference is the §3.1 case-3 drain-restart.
//!
//! With an `entry`, the stamp names the STATIC import graph reachable from that TypeScript entry (relative imports and the
//! workspace packages' `exports`; a literal `import("…")` is followed too): every reached file's path and bytes,
//! `pnpm-lock.yaml` and the Node major. A specifier that resolves to nothing is skipped. Anything unreadable yields `None`,
//! and a `None` on either side never triggers a restart (the protocol version still does).
//!
//! In Rust the host runs the daemon's own binary, so without an `entry` the code IS the running executable: its bytes take the
//! place of the graph.

/// What [`compute_code_stamp`] stamps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeStampInput {
    /// The host entry of a TypeScript checkout; the running executable by default.
    pub entry: Option<String>,
    /// The Node major the host runs under; `rt::process::node_version()`'s by default.
    pub node_major: Option<i64>,
}

/// The stamp of the code `input` names, or `None` when it cannot be computed. Deterministic: the same files, lockfile and
/// Node major always give the same stamp, whatever order the graph was walked in. Files are cached per process by mtime and
/// size.
pub fn compute_code_stamp(input: &CodeStampInput) -> Option<String> {
    let _ = input;
    todo!()
}

/// The stamp of the agent-host code this process runs (see [`compute_code_stamp`]).
pub fn read_code_stamp() -> Option<String> {
    compute_code_stamp(&CodeStampInput::default())
}

/// True when two stamps are both known and differ. Unknown on either side is never a mismatch: the protocol version remains
/// the hard gate.
pub fn code_stamps_differ(a: Option<&str>, b: Option<&str>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if a != b)
}

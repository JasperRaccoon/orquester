//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ExecPolicyAmendment.ts

/// Proposed execpolicy change to allow commands starting with this prefix.
///
/// The `command` tokens form the prefix that would be added as an execpolicy
/// `prefix_rule(..., decision="allow")`, letting the agent bypass approval for
/// commands that start with this token sequence.
pub type ExecPolicyAmendment = Vec<String>;

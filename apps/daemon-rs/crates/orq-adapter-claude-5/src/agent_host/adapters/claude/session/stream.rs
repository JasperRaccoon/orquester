//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 786-914, 2928-3036): the message loop, its end, and what is read off a raw
//! frame before it is normalised. Started by `start` only.
use super::ClaudeSession;

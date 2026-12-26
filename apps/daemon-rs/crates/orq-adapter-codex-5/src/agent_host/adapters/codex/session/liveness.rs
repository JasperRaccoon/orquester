//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 2917-3031): the liveness watchdog (§3.1), 10 minutes with no activity,
//! widened to 30 while a tool call is open.
use super::CodexSession;

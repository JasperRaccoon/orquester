//! Tests of `agent-host/adapters`: Antigravity against a scripted ACP CLI, Claude's session life and session tools, Grok through the real fold.
#[path = "antigravity/index_test.rs"]
mod antigravity_index_test;
mod claude_lifecycle_test;
#[path = "claude/session_tools_test.rs"]
mod claude_session_tools_test;
#[path = "grok/fold_seam_test.rs"]
mod grok_fold_seam_test;
mod support;

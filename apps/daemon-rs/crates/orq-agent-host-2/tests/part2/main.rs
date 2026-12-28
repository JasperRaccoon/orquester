//! The tests of `orq-agent-host-2`, second group: the Grok adapter through its real spawn path and its recorded captures, an OpenCode fork's session
//! tools, the pre-turn baseline, the masking of streamed secrets, and what a host restart and a crash keep, and regressions. (`main.test.ts`, the
//! boot itself, is beside `main.rs`: `src/agent_host/main_test.rs`.)
mod support;

mod baseline_dispatch_test;
mod continuation_revival_test;
mod crash_resume_test;
mod fix_wave_test;
mod fork_session_tools_test;
mod lifecycle_test;
mod replay_test;
mod secret_masking_test;
mod session_replay_test;
mod work_replay_test;

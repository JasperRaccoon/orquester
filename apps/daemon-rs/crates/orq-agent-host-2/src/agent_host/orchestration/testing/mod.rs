//! Port of apps/daemon/src/agent-host/orchestration/testing/index.ts
//!
//! Agent host: the test kit every host package may use.
//!
//! `ScriptedAdapter` plus in-memory `ThreadStore` / `Ingestion` / `CheckpointService` fakes and a manual event clock. Elapsed-time tests use the
//! runtime's paused clock; none of this support is reachable from `main`.
//!
//! A TS test replaces a method on a double (`host.adapter.sendTurn = …`); here it fills the [`Override`] of that method
//! (`host.adapter.overrides.send_turn.set(…)`), and reaches the replaced one through the double's `original()`.
pub mod fakes;
pub mod harness;
pub mod scripted_adapter;

pub use fakes::{
    FakeCheckpointService, FakeIngestion, FakeThreadStore, MemoryLaunchConfigStore, Override, RecordingLogger, TestClock, TestIdGen,
    create_fake_checkpoint_service, create_fake_ingestion, create_fake_thread_store, create_memory_launch_config_store, create_recording_logger,
    create_test_clock, create_test_id_gen, translate_turns,
};
pub use harness::{
    TestHost, TestHostOptions, TestThreadInput, complete_turn, create_test_host, create_test_host_on, domain_event, history_events, open_approval,
    push_activity, session_set,
};
pub use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{LaunchConfigStore, ThreadLaunchConfig};
pub use scripted_adapter::{ScriptedAdapter, ScriptedAdapterOptions, ScriptedCall, ScriptedCallKind, ScriptedFailure, count_calls, create_scripted_adapter};

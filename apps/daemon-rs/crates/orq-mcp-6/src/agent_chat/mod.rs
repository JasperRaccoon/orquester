//! Tests of the chat services that act through the [`DaemonApi`](orq_contracts_1::mcp::daemon_api_contract::DaemonApi); the services
//! themselves are orq-agent-chat-3's.
mod busy_switch_test;
mod idle_compaction_test;
mod limit_recovery_test;
mod support;

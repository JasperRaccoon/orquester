//! orq-mcp-6: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
pub mod mcp;

// The TS tests of lower modules that need `InjectDaemonApi`, the principal tokens, or (agent_chat) the `FakeDaemonApi` of orq-mcp-3.
#[cfg(test)]
mod agent_chat;
#[cfg(test)]
mod push_test;
#[cfg(test)]
mod workflows;

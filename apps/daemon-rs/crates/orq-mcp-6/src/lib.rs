//! orq-mcp-6: port of 2 TypeScript modules (see plan/PORTMAP.tsv).
pub mod mcp;

// The TS tests of lower modules that need `InjectDaemonApi` or the principal tokens too.
#[cfg(test)]
mod agent_chat;
#[cfg(test)]
mod push_test;
#[cfg(test)]
mod workflows;

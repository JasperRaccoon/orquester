//! Processes and sockets as Node has them: `node:child_process` and `process` ([`process`]), `node:net`
//! ([`net`]), `node:dgram` ([`dgram`]), `node:dns` ([`dns`]). See PORTING.md.
pub mod dgram;
pub mod dns;
pub mod errors;
pub mod net;
pub mod process;

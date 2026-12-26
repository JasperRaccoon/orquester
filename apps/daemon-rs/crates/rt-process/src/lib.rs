//! Processes and sockets as Node has them: `node:child_process` and `process` ([`process`]), `node:net`
//! ([`net`]), `node:dgram` ([`dgram`]), `node:dns` ([`dns`]); and `console` with
//! the injected loggers ([`console`]). See PORTING.md.
pub mod console;
pub mod dgram;
pub mod dns;
pub mod errors;
mod inspect;
pub mod net;
pub mod process;

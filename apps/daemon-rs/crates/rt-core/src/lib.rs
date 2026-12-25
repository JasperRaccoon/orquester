//! The JavaScript/Node execution semantics the port is written against. See PORTING.md.
pub mod abort;
pub mod assets;
pub mod error;
pub mod events;
pub mod promise;
pub mod runtime;
pub mod time;

pub use error::{Error, ErrorClass, Result};
pub use futures::future::LocalBoxFuture;
pub use promise::{Deferred, Promise, spawn};
pub use runtime::blocking;

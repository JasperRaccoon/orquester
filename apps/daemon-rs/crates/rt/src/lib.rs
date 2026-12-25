//! Facade over the Node/JS runtime crates. See PORTING.md.
pub use rt_core::*;
pub use rt_macros::test;
pub use rt_zlib as zlib;
pub use rt_fs::{stream, string_decoder};

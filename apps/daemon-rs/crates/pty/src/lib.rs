//! node-pty 1.1 for Linux and macOS: a child process on its own pseudo-terminal.
//!
//! ```no_run
//! # async fn f() -> rt_core::Result<()> {
//! use pty::{IPtyForkOptions, spawn};
//! let args = ["-l".to_owned()];
//! let shell = spawn("bash", &args, IPtyForkOptions { name: Some("xterm-256color".into()), ..Default::default() })?;
//! shell.on_data(|text| print!("{text}"));
//! shell.on_exit(|e| println!("exited {}", e.exit_code));
//! shell.write("echo hi\n");
//! # Ok(()) }
//! ```
//!
//! Must be used on the event loop (`rt::spawn` works there). Output that arrives while nobody listens is lost, but
//! none arrives before the code that called [`spawn`] yields. As in Node, a terminal lives on until its process exits,
//! whether or not anyone still holds the [`IPty`].
mod fork;
mod terminal;

pub use terminal::{Encoding, IExitEvent, IPty, IPtyForkOptions, spawn};

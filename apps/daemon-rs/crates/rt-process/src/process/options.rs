//! What `spawn`, `execFile` and their sync forms take, and Node's argument checks.
use super::signal::Signal;
use super::sys::Launch;
use crate::errors::{coded, invalid_arg_value};
use rt_core::abort::AbortSignal;
use rt_core::{Env, Result, env};
use std::ffi::CString;
use std::os::fd::{AsRawFd, RawFd};

/// One entry of `stdio`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stdio {
    /// A pipe to the child (duplex, as Node's: a socket pair).
    #[default]
    Pipe,
    /// `/dev/null` (nothing at all from descriptor 3 on).
    Ignore,
    /// This process's own descriptor of the same number.
    Inherit,
    /// An open descriptor of ours; the child gets a duplicate, ours stays open.
    Fd(RawFd),
}
impl Stdio {
    /// The descriptor of an open file, socket or pipe.
    pub fn fd(of: &impl AsRawFd) -> Self {
        Self::Fd(of.as_raw_fd())
    }
}
/// The `stdio` option: `Stdio::Ignore.into()` for `"ignore"`, `[Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into()` for a list. Default `"pipe"`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StdioOptions(pub(crate) Vec<Stdio>);
impl StdioOptions {
    /// At least three, as Node pads it.
    pub(crate) fn list(&self) -> Vec<Stdio> {
        let mut v = self.0.clone();
        while v.len() < 3 {
            v.push(Stdio::Pipe);
        }
        v
    }
}
impl From<Stdio> for StdioOptions {
    fn from(one: Stdio) -> Self {
        Self(vec![one; 3])
    }
}
impl From<Vec<Stdio>> for StdioOptions {
    fn from(list: Vec<Stdio>) -> Self {
        Self(list)
    }
}
impl<const N: usize> From<[Stdio; N]> for StdioOptions {
    fn from(list: [Stdio; N]) -> Self {
        Self(list.to_vec())
    }
}

/// The `shell` option.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Shell {
    /// `false`: the file is run directly.
    #[default]
    No,
    /// `true`: `/bin/sh -c "file args…"`.
    Default,
    /// `<path> -c "file args…"`.
    Path(String),
}

/// `spawn` options. `windowsHide` has no counterpart here.
#[derive(Clone, Default)]
pub struct SpawnOptions {
    pub cwd: Option<String>,
    /// The complete environment; `None` is this process's own.
    pub env: Option<Env>,
    pub stdio: StdioOptions,
    /// A new session and process group: `kill(-pid, …)` then reaches all of it.
    pub detached: bool,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub argv0: Option<String>,
    pub shell: Shell,
    /// Its abort kills the child with `kill_signal` and emits an `AbortError`.
    pub signal: Option<AbortSignal>,
    /// For `timeout` and `signal`; SIGTERM by default.
    pub kill_signal: Option<Signal>,
    /// Milliseconds until the child is killed; 0 is never.
    pub timeout: i64,
}

/// `execFile` / `exec` options.
#[derive(Clone, Default)]
pub struct ExecFileOptions {
    pub cwd: Option<String>,
    /// The complete environment; `None` is this process's own.
    pub env: Option<Env>,
    /// Milliseconds until the child is killed; 0 is never.
    pub timeout: i64,
    /// Most of each stream, in bytes, before the child is killed; `None` is Node's 1 MiB, `usize::MAX` is `Infinity`.
    pub max_buffer: Option<usize>,
    /// SIGTERM by default.
    pub kill_signal: Option<Signal>,
    pub signal: Option<AbortSignal>,
    pub shell: Shell,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// `spawnSync` / `execFileSync` options.
#[derive(Clone, Default)]
pub struct SpawnSyncOptions {
    pub cwd: Option<String>,
    /// The complete environment; `None` is this process's own.
    pub env: Option<Env>,
    pub stdio: StdioOptions,
    /// Written to the child's stdin.
    pub input: Option<Vec<u8>>,
    /// Milliseconds until the child is killed; 0 is never.
    pub timeout: i64,
    /// Most of both streams together, in bytes; `None` is Node's 1 MiB, `usize::MAX` is `Infinity`.
    pub max_buffer: Option<usize>,
    /// SIGTERM by default.
    pub kill_signal: Option<Signal>,
    pub shell: Shell,
    pub argv0: Option<String>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// Node's default `maxBuffer`.
pub(crate) const MAX_BUFFER: usize = 1024 * 1024;

pub(crate) struct Normalized {
    /// What is really started (the shell, with `shell`).
    pub file: String,
    /// Its arguments, without `argv[0]`.
    pub args: Vec<String>,
    /// All of a launch but its `stdio`.
    pub launch: Launch,
}

fn null_check(name: &str, value: &str) -> Result<()> {
    if value.contains('\0') { Err(invalid_arg_value(name, value, "must be a string without null bytes")) } else { Ok(()) }
}

/// `normalizeSpawnArguments`: the checks, the shell wrapping and the environment pairs.
pub(crate) fn normalize(file: &str, args: &[String], cwd: Option<&str>, environment: Option<&Env>, shell: &Shell, argv0: Option<&str>) -> Result<Normalized> {
    null_check("file", file)?;
    if file.is_empty() {
        return Err(invalid_arg_value("file", file, "cannot be empty"));
    }
    for (i, a) in args.iter().enumerate() {
        null_check(&format!("args[{i}]"), a)?;
    }
    if let Some(cwd) = cwd.filter(|c| c.contains('\0')) {
        return Err(invalid_arg_value("options.cwd", cwd, "must be a string, Uint8Array, or URL without null bytes"));
    }
    if let Some(a) = argv0 {
        null_check("options.argv0", a)?;
    }
    let (file, args) = match shell {
        Shell::No => (file.to_string(), args.to_vec()),
        shell => {
            let program = if let Shell::Path(p) = shell { p.as_str() } else { "/bin/sh" };
            null_check("options.shell", program)?;
            let command = if args.is_empty() { file.to_string() } else { format!("{file} {}", args.join(" ")) };
            (program.to_string(), vec!["-c".into(), command])
        }
    };
    let own;
    let environment = match environment {
        Some(e) => e,
        None => {
            own = env::all();
            &own
        }
    };
    let mut pairs = Vec::with_capacity(environment.len());
    for (k, v) in environment {
        let name = format!("options.env['{k}']");
        null_check(&name, k)?;
        null_check(&name, v)?;
        pairs.push(c(&format!("{k}={v}")));
    }
    let argv = std::iter::once(argv0.unwrap_or(&file)).chain(args.iter().map(String::as_str)).map(c).collect();
    let launch = Launch { file: c(&file), argv, cwd: cwd.map(c), env: pairs, stdio: vec![], detached: false, uid: None, gid: None };
    Ok(Normalized { file, args, launch })
}
/// Never fails here: every text was checked for NUL.
fn c(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

pub(crate) fn check_timeout(timeout: i64) -> Result<()> {
    if timeout >= 0 {
        return Ok(());
    }
    Err(coded("RangeError", "ERR_OUT_OF_RANGE", format!("The value of \"timeout\" is out of range. It must be an unsigned integer. Received {timeout}")))
}

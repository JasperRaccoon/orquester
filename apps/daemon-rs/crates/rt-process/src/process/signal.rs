//! `NodeJS.Signals`, `process.kill` and `process.on("SIG…")`.
use crate::errors::{errno_exception, unknown_signal};
use rt_core::events::{Emitter, Subscription};
use rt_core::{Error, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;

/// A signal number that prints, serialises and compares as its name (`"SIGTERM"`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Signal(i32);

macro_rules! signals {
    ($($name:ident)*) => {
        $(pub const $name: Signal = Signal(libc::$name);)*
        /// Name and number, in Node's `os.constants.signals` order.
        const TABLE: &[(&str, i32)] = &[$((stringify!($name), libc::$name)),*];
    };
}
#[cfg(target_os = "linux")]
signals!(SIGHUP SIGINT SIGQUIT SIGILL SIGTRAP SIGABRT SIGIOT SIGBUS SIGFPE SIGKILL SIGUSR1 SIGSEGV SIGUSR2 SIGPIPE SIGALRM SIGTERM SIGCHLD SIGSTKFLT
    SIGCONT SIGSTOP SIGTSTP SIGTTIN SIGTTOU SIGURG SIGXCPU SIGXFSZ SIGVTALRM SIGPROF SIGWINCH SIGIO SIGPOLL SIGPWR SIGSYS);
#[cfg(not(target_os = "linux"))]
signals!(SIGHUP SIGINT SIGQUIT SIGILL SIGTRAP SIGABRT SIGIOT SIGBUS SIGFPE SIGKILL SIGUSR1 SIGSEGV SIGUSR2 SIGPIPE SIGALRM SIGTERM SIGCHLD
    SIGCONT SIGSTOP SIGTSTP SIGTTIN SIGTTOU SIGURG SIGXCPU SIGXFSZ SIGVTALRM SIGPROF SIGWINCH SIGIO SIGINFO SIGSYS);

impl Signal {
    /// Signal 0: checks that the process exists, sends nothing.
    pub const NONE: Signal = Signal(0);

    /// `"SIGTERM"` → the signal; else `Unknown signal: X` (`ERR_UNKNOWN_SIGNAL`).
    pub fn parse(name: &str) -> Result<Signal> {
        Self::from_name(name).ok_or_else(|| unknown_signal(name))
    }
    /// `"SIGTERM"` → the signal, or `None`.
    pub fn from_name(name: &str) -> Option<Signal> {
        TABLE.iter().find(|(n, _)| *n == name).map(|(_, s)| Signal(*s))
    }
    /// The number.
    pub fn number(self) -> i32 {
        self.0
    }
    /// The name, `""` for 0 or a number without one (real-time signals).
    pub fn name(self) -> &'static str {
        TABLE.iter().find(|(_, s)| *s == self.0).map_or("", |(n, _)| n)
    }
}
impl From<i32> for Signal {
    fn from(n: i32) -> Self {
        Signal(n)
    }
}
impl fmt::Display for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
impl fmt::Debug for Signal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.name().is_empty() { write!(f, "Signal({})", self.0) } else { f.write_str(self.name()) }
    }
}
impl PartialEq<str> for Signal {
    fn eq(&self, other: &str) -> bool {
        self.name() == other
    }
}
impl PartialEq<&str> for Signal {
    fn eq(&self, other: &&str) -> bool {
        self.name() == *other
    }
}
impl std::str::FromStr for Signal {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}
impl Serialize for Signal {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(self.name())
    }
}
impl<'de> Deserialize<'de> for Signal {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let name = String::deserialize(d)?;
        Signal::from_name(&name).ok_or_else(|| serde::de::Error::custom(format!("Unknown signal: {name}")))
    }
}

/// `process.kill(pid, signal)`. A negative pid is a process group, `0` / `Signal::NONE` only probes.
/// Fails with `kill ESRCH` / `kill EPERM`.
pub fn kill(pid: i64, signal: impl Into<Signal>) -> Result<()> {
    let Ok(pid) = i32::try_from(pid) else {
        return Err(crate::errors::coded("TypeError", "ERR_INVALID_ARG_TYPE", format!("The \"pid\" argument must be of type number. Received type number ({pid})")));
    };
    match raw_kill(pid, signal.into().0) {
        0 => Ok(()),
        errno => Err(errno_exception(errno, "kill")),
    }
}

/// `kill(2)`: 0, or the errno.
pub(crate) fn raw_kill(pid: i32, signal: i32) -> i32 {
    if unsafe { libc::kill(pid, signal) } == 0 { 0 } else { std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL) }
}

thread_local!(static LISTENERS: RefCell<HashMap<i32, Emitter<Signal>>> = RefCell::default());

/// `process.on("SIGTERM", f)`: from now on the signal calls `f` on the event loop instead of ending the process.
/// After the last listener's `off()` an arriving signal gets its default action again. `Err` for SIGKILL and SIGSTOP.
pub fn on_signal(signal: Signal, f: impl Fn(Signal) + 'static) -> Result<Subscription> {
    if let Some(e) = LISTENERS.with_borrow(|l| l.get(&signal.0).cloned()) {
        return Ok(e.on(move |s| f(*s)));
    }
    let mut stream = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::from_raw(signal.0)).map_err(|_| errno_exception(libc::EINVAL, "uv_signal_start"))?;
    let listeners = Emitter::new();
    let subscription = listeners.on(move |s| f(*s));
    LISTENERS.with_borrow_mut(|l| l.insert(signal.0, listeners.clone()));
    let forget = Forget(signal.0);
    tokio::task::spawn_local(async move {
        let _forget = forget;
        while stream.recv().await.is_some() {
            // Signals that do nothing by default keep their handler: SIGCHLD's reaps the children.
            if !listeners.emit(&signal) && ![SIGCHLD, SIGCONT, SIGURG, SIGWINCH].contains(&signal) {
                // Node restores the default action; the handler stays installed here, so raise it by hand.
                unsafe {
                    libc::signal(signal.0, libc::SIG_DFL);
                    libc::raise(signal.0);
                }
            }
        }
    });
    Ok(subscription)
}
/// `process.listenerCount("SIG…")`.
pub fn signal_listener_count(signal: Signal) -> usize {
    LISTENERS.with_borrow(|l| l.get(&signal.0).map_or(0, Emitter::listener_count))
}
/// The listeners end with the event loop that called them.
struct Forget(i32);
impl Drop for Forget {
    fn drop(&mut self) {
        let _ = LISTENERS.try_with(|l| l.borrow_mut().remove(&self.0));
    }
}

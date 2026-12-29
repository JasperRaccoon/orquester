//! Port of apps/daemon/src/agent-host/support/leftover-processes.testing.ts
//!
//! A fake process table behind `leftover_processes`: raw Linux kernel files and signals, never selection or sweep policy.
use super::leftover_processes::{Kernel, set_kernel};
use async_trait::async_trait;
use indexmap::IndexMap;
use rt::fs::sync;
use rt::process::{SIGKILL, Signal};
use rt::{Error, Result, num, re};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One row of the fake process table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KernelProcess {
    pub environ: String,
    pub starttime: i64,
    pub sid: i64,
    /// 1 when `None`.
    pub ppid: Option<i64>,
    /// The process group; the pid when `None` (each fake process leads its own).
    pub pgid: Option<i64>,
    /// The executable's name, `/proc/<pid>/stat` field 2.
    pub comm: Option<String>,
    /// `/proc/<pid>/cmdline` (NUL-separated); `None` reads as unreadable.
    pub cmdline: Option<String>,
    /// The signal that ends it, beside SIGKILL.
    pub dies_on: Option<Signal>,
    pub zombie: bool,
}

/// What a test runs inside a read or a signal. No borrow of the mock is held while one runs, so it may edit the table.
#[derive(Default)]
pub struct MockProcHooks {
    /// After a process's environment was copied for its reader, before the reader gets it.
    pub environ: RefCell<Option<Rc<dyn Fn(i64)>>>,
    /// After a signal was recorded, before it takes effect.
    pub signal: RefCell<Option<Rc<dyn Fn(i64, Signal)>>>,
}

impl MockProcHooks {
    /// `hooks.environ = f`.
    pub fn on_environ(&self, f: impl Fn(i64) + 'static) {
        *self.environ.borrow_mut() = Some(Rc::new(f));
    }
    /// `hooks.signal = f`.
    pub fn on_signal(&self, f: impl Fn(i64, Signal) + 'static) {
        *self.signal.borrow_mut() = Some(Rc::new(f));
    }
}

/// [`mock_proc`]'s answer. The real kernel is back when it is dropped, so keep it bound for the whole test. Clone `table` into
/// a hook that edits it.
pub struct MockProc {
    pub table: Rc<RefCell<IndexMap<i64, KernelProcess>>>,
    /// Every signal sent, in order.
    pub signals: Rc<RefCell<Vec<(i64, Signal)>>>,
    /// Every path under `/proc` read, in order.
    pub reads: Rc<RefCell<Vec<String>>>,
    pub hooks: Rc<MockProcHooks>,
    platform: Rc<Cell<&'static str>>,
    previous: Option<Rc<dyn Kernel>>,
}

impl MockProc {
    /// `Object.defineProperty(process, "platform", { value })`; `linux` until then.
    pub fn set_platform(&self, platform: &'static str) {
        self.platform.set(platform);
    }
}

impl Drop for MockProc {
    fn drop(&mut self) {
        set_kernel(self.previous.take());
    }
}

/// The kernel [`mock_proc`] puts in force; shares its state with the [`MockProc`].
struct MockKernel {
    table: Rc<RefCell<IndexMap<i64, KernelProcess>>>,
    signals: Rc<RefCell<Vec<(i64, Signal)>>>,
    reads: Rc<RefCell<Vec<String>>>,
    hooks: Rc<MockProcHooks>,
    platform: Rc<Cell<&'static str>>,
}

#[async_trait(?Send)]
impl Kernel for MockKernel {
    fn platform(&self) -> &'static str {
        self.platform.get()
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        if !path.starts_with("/proc") {
            return rt::fs::readdir(path).await;
        }
        self.reads.borrow_mut().push(path.to_owned());
        if path == "/proc" {
            return Ok(self.table.borrow().keys().map(i64::to_string).collect());
        }
        let task = re!(r"^\/proc\/(\d+)\/task$").exec(path);
        let pid = task.and_then(|found| pid_of(found.get(1)?)).ok_or_else(missing)?;
        if self.table.borrow().contains_key(&pid) { Ok(vec![pid.to_string()]) } else { Err(missing()) }
    }
    async fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        if !path.starts_with("/proc/") {
            return rt::fs::read_file(path).await;
        }
        self.reads.borrow_mut().push(path.to_owned());
        let pid = path.split('/').nth(2).and_then(pid_of).ok_or_else(missing)?;
        let row = self.table.borrow().get(&pid).cloned().ok_or_else(missing)?;
        let text = if path.ends_with("/environ") {
            let hook = self.hooks.environ.borrow().clone();
            if let Some(hook) = hook {
                hook(pid);
            }
            row.environ
        } else if path.ends_with("/stat") {
            // Linux proc_pid_stat(5): state/ppid/pgrp/session are fields 3 to 6; starttime is field 22.
            let mut fields = vec!["0".to_owned(); 20];
            fields[0] = if row.zombie { "Z" } else { "S" }.to_owned();
            fields[1] = row.ppid.unwrap_or(1).to_string();
            fields[2] = row.pgid.unwrap_or(pid).to_string();
            fields[3] = row.sid.to_string();
            fields[19] = row.starttime.to_string();
            format!("{pid} ({}) {}\n", row.comm.as_deref().unwrap_or("provider (child)"), fields.join(" "))
        } else if path.ends_with("/cmdline") {
            row.cmdline.ok_or_else(missing)?
        } else if path.ends_with("/children") {
            let table = self.table.borrow();
            table.iter().filter(|(_, child)| child.ppid == Some(pid)).map(|(child, _)| child.to_string()).collect::<Vec<_>>().join(" ")
        } else {
            return Err(missing());
        };
        Ok(text.into_bytes())
    }
    fn kill(&self, pid: i64, signal: Signal) -> Result<()> {
        self.signals.borrow_mut().push((pid, signal));
        let hook = self.hooks.signal.borrow().clone();
        if let Some(hook) = hook {
            hook(pid, signal);
        }
        let mut table = self.table.borrow_mut();
        let dies_on = table.get(&pid).ok_or_else(missing)?.dies_on;
        if signal == SIGKILL || dies_on == Some(signal) {
            table.shift_remove(&pid);
        }
        Ok(())
    }
}

fn missing() -> Error {
    Error::new("process vanished").with_code("ENOENT")
}

fn pid_of(text: &str) -> Option<i64> {
    num::safe_int(num::number(text))
}

/// Puts a process table of `initial` (in pid order) in the kernel's place for `leftover_processes` on this thread, until the
/// answer is dropped.
#[must_use = "the real kernel is back once this is dropped"]
pub fn mock_proc(initial: impl IntoIterator<Item = (i64, KernelProcess)>) -> MockProc {
    let mut table: IndexMap<i64, KernelProcess> = initial.into_iter().collect();
    table.sort_keys();
    let kernel = MockKernel {
        table: Rc::new(RefCell::new(table)),
        signals: Rc::default(),
        reads: Rc::default(),
        hooks: Rc::default(),
        platform: Rc::new(Cell::new("linux")),
    };
    let MockKernel { table, signals, reads, hooks, platform } = &kernel;
    let (table, signals, reads, hooks, platform) = (table.clone(), signals.clone(), reads.clone(), hooks.clone(), platform.clone());
    MockProc { table, signals, reads, hooks, platform, previous: Some(set_kernel(Some(Rc::new(kernel)))) }
}

/// [`observe_signals`]'s answer. The kernel before it is back when it is dropped.
pub struct ObservedSignals(Option<Rc<dyn Kernel>>);

impl Drop for ObservedSignals {
    fn drop(&mut self) {
        set_kernel(self.0.take());
    }
}

/// The kernel in force, with `told` run after each signal it was sent.
struct ObservingKernel<F> {
    kernel: Rc<dyn Kernel>,
    told: F,
}

#[async_trait(?Send)]
impl<F: Fn(i64, Signal)> Kernel for ObservingKernel<F> {
    fn platform(&self) -> &'static str {
        self.kernel.platform()
    }
    async fn readdir(&self, path: &str) -> Result<Vec<String>> {
        self.kernel.readdir(path).await
    }
    async fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        self.kernel.read_file(path).await
    }
    fn kill(&self, pid: i64, signal: Signal) -> Result<()> {
        let sent = self.kernel.kill(pid, signal);
        (self.told)(pid, signal);
        sent
    }
}

/// `t.mock.method(process, "kill", …)` over the real one: every signal `leftover_processes` sends on this thread still reaches its
/// process, and `told` hears of it right after, until the answer is dropped.
#[must_use = "nothing is observed once this is dropped"]
pub fn observe_signals(told: impl Fn(i64, Signal) + 'static) -> ObservedSignals {
    let kernel = set_kernel(None);
    set_kernel(Some(Rc::new(ObservingKernel { kernel: kernel.clone(), told })));
    ObservedSignals(Some(kernel))
}

fn proc_file(pid: i64, file: &str) -> Option<String> {
    sync::read_file(&format!("/proc/{pid}/{file}")).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether `pid` still runs on the real `/proc` (a zombie is gone).
pub fn is_running(pid: i64) -> bool {
    let state = proc_file(pid, "stat").and_then(|stat| stat[stat.rfind(')')? + 2..].chars().next());
    state.is_some_and(|state| state != 'Z' && state != 'X')
}

/// Every other live process whose environment carries `entry` (`NAME=value`) exactly, with its NUL-separated `cmdline`; none where there is no
/// `/proc`.
pub fn processes_with(entry: &str) -> Vec<(i64, String)> {
    let pids = sync::readdir("/proc").unwrap_or_default().into_iter().filter_map(|name| name.parse::<i64>().ok());
    pids.filter(|pid| *pid > 1 && *pid != rt::process::pid())
        .filter(|pid| proc_file(*pid, "environ").is_some_and(|environ| environ.split('\0').any(|it| it == entry)) && is_running(*pid))
        .filter_map(|pid| Some((pid, proc_file(pid, "cmdline")?)))
        .collect()
}

/// What the Grok mock's `leftover` scenarios left running, by role.
#[derive(Debug, Default)]
pub struct GrokMockLeftovers {
    pub helper: Vec<i64>,
    pub shell: Vec<i64>,
    pub member: Vec<i64>,
    pub daemon: Vec<i64>,
}

/// What they left running under `GROK_RIG_MARK=<mark>`.
pub fn grok_mock_leftovers(mark: &str) -> GrokMockLeftovers {
    let mut found = GrokMockLeftovers::default();
    for (pid, cmdline) in processes_with(&format!("GROK_RIG_MARK={mark}")) {
        let argv: Vec<&str> = cmdline.split('\0').filter(|arg| !arg.is_empty()).collect();
        match argv.join(" ").as_str() {
            "sleep 301" => found.helper.push(pid),
            "sleep 302" => found.member.push(pid),
            "sleep 303" => found.daemon.push(pid),
            line if argv.first() == Some(&"sh") && line.contains("sleep 302 &") => found.shell.push(pid),
            _ => {}
        }
    }
    found
}

/// Kill whatever carries `entry`, so nothing a test started outlives the suite.
pub fn kill_processes_with(entry: &str) {
    for (pid, _) in processes_with(entry) {
        let _ = rt::process::kill(pid, SIGKILL);
    }
}

/// Drain promise continuations after a timer tick or a mocked OS reply (`setImmediate`). No timer advances meanwhile.
pub async fn drain() {
    for _ in 0..8 {
        rt::promise::tick().await;
    }
}

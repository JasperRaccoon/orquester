//! Port of apps/daemon/src/agent-host/support/leftover-processes.testing.ts
//!
//! A fake process table behind `leftover_processes`: raw Linux kernel files and signals, never selection or sweep policy.
use super::leftover_processes::{Kernel, set_kernel};
use async_trait::async_trait;
use indexmap::IndexMap;
use rt::Result;
use rt::process::Signal;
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
        todo!()
    }
    async fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        todo!()
    }
    fn kill(&self, pid: i64, signal: Signal) -> Result<()> {
        todo!()
    }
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

/// Drain promise continuations after a timer tick or a mocked OS reply (`setImmediate`). No timer advances meanwhile.
pub async fn drain() {
    todo!()
}

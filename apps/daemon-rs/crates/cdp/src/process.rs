//! The browser's process, from `@puppeteer/browsers` `launch.ts`: its output, its end, and ending it with the daemon.
use crate::Async;
use crate::errors::TimeoutError;
use crate::events::Subscriptions;
use crate::util::this;
use rt::events::Emitter;
use rt::process::{self, ChildProcess, SIGHUP, SIGINT, SIGKILL, SIGTERM, Signal, SpawnOptions, Stdio};
use rt::stream::Readable;
use rt::{Deferred, Env, Error, LocalBoxFuture, Regex, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

const MAX_LOG_LINES: usize = 1000;

pub(crate) struct ProcessOptions<'a> {
    pub executable_path: &'a str,
    pub args: &'a [String],
    pub env: Env,
    pub pipe: bool,
    pub handle_sigint: bool,
    pub handle_sigterm: bool,
    pub handle_sighup: bool,
    /// Runs once: when the process ended, or before it is closed.
    pub on_exit: OnExit,
}
type OnExit = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

pub(crate) struct Process {
    this: Weak<Self>,
    child: ChildProcess,
    exited: Cell<bool>,
    on_exit: RefCell<Option<OnExit>>,
    exiting: Deferred<Result<()>>,
    logs: RefCell<VecDeque<String>>,
    lines: Emitter<String>,
    /// To this process's own signals and exit.
    listeners: Subscriptions,
}
impl Process {
    pub(crate) fn launch(o: ProcessOptions) -> Result<Rc<Self>> {
        let stdio = vec![Stdio::Pipe; if o.pipe { 5 } else { 3 }];
        // A process group of its own, so that all of it can be killed.
        let options = SpawnOptions { env: Some(o.env), stdio: stdio.into(), detached: true, ..Default::default() };
        let child = process::spawn(o.executable_path, o.args, options)?;
        let p = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            child,
            exited: Cell::new(false),
            on_exit: RefCell::new(Some(o.on_exit)),
            exiting: Deferred::new(),
            logs: RefCell::default(),
            lines: Emitter::default(),
            listeners: Subscriptions::default(),
        });
        p.record(p.child.stderr());
        p.record(p.child.stdout());
        let own = p.clone();
        p.listeners.add(process::on_exit(move |_| _ = own.kill()));
        for (signal, handle) in [(SIGINT, o.handle_sigint), (SIGTERM, o.handle_sigterm), (SIGHUP, o.handle_sighup)] {
            if handle {
                let own = p.clone();
                p.listeners.add(process::on_signal(signal, move |s| own.on_own_signal(s))?);
            }
        }
        let own = p.clone();
        p.child.once_exit(move |_, _| {
            own.listeners.dispose();
            own.exited.set(true);
            let p = own.clone();
            rt::spawn(async move {
                let result = p.run_hooks().await;
                p.exiting.resolve(result);
            })
            .detach();
        });
        Ok(p)
    }
    fn run_hooks(&self) -> impl Future<Output = Result<()>> + use<> {
        let hook = self.on_exit.take();
        async move {
            match hook {
                Some(hook) => hook().await,
                None => Ok(()),
            }
        }
    }
    fn on_own_signal(&self, signal: Signal) {
        if signal == SIGINT {
            _ = self.kill();
            process::exit(130);
        }
        self.close().detach();
    }
    pub(crate) fn child(&self) -> &ChildProcess {
        &self.child
    }
    /// Kills it, and waits for its end.
    pub(crate) fn close(&self) -> Async<()> {
        let process = this(&self.this);
        rt::spawn(async move {
            process.run_hooks().await?;
            if !process.exited.get() {
                process.kill()?;
            }
            process.exiting.promise().await
        })
    }
    /// Its end, whatever made it end. Never, for one that did not start.
    pub(crate) fn has_closed(&self) -> Async<()> {
        self.exiting.promise()
    }
    fn kill(&self) -> Result<()> {
        if let Some(pid) = self.child.pid.filter(|pid| *pid != 0) {
            let exists = match process::kill(pid, Signal::NONE) {
                Err(e) if e.code() == Some("ESRCH") => false,
                other => other.map(|_| true)?,
            };
            if exists && process::kill(-pid, SIGKILL).is_err() {
                self.child.kill(SIGKILL);
            }
        }
        self.listeners.dispose();
        Ok(())
    }
    fn record(&self, stream: Readable) {
        let lines = rt::readline::create_interface(&stream);
        let p = self.this.clone();
        lines.on_line(move |line| {
            let Some(p) = p.upgrade().filter(|_| !rt::str16::trim(line).is_empty()) else { return };
            {
                let mut logs = p.logs.borrow_mut();
                logs.push_back(line.to_owned());
                if logs.len() > MAX_LOG_LINES {
                    logs.pop_front();
                }
            }
            p.lines.emit(&line.to_owned());
        });
    }
    /// The last lines of its stderr and stdout, blank ones left out.
    pub(crate) fn recent_logs(&self) -> String {
        self.logs.borrow().iter().map(String::as_str).collect::<Vec<_>>().join("\n")
    }
    /// What `regex` captures in the first line it matches, of those there are and those that come.
    pub(crate) async fn wait_for_line_output(&self, regex: &Regex, timeout: i64) -> Result<String> {
        let matching = |line: &str| regex.exec(line).map(|m| m.str(1).to_owned());
        let now = self.logs.borrow().iter().find_map(|l| matching(l));
        if let Some(found) = now {
            return Ok(found);
        }
        let found = Deferred::<Result<String>>::new();
        let listeners = Subscriptions::default();
        let (f, regex) = (found.clone(), regex.clone());
        listeners.add(self.lines.on(move |line| {
            if let Some(m) = regex.exec(line) {
                f.resolve(Ok(m.str(1).to_owned()));
            }
        }));
        let (f, p) = (found.clone(), self.this.clone());
        listeners.add(self.child.on_exit(move |code, _| {
            let code = code.map_or("null".to_owned(), |c| c.to_string());
            _ = p.upgrade().map(|p| f.reject(p.not_launched(&format!("Code: {code}"))));
        }));
        let (f, p) = (found.clone(), self.this.clone());
        listeners.add(self.child.on_error(move |e| _ = p.upgrade().map(|p| f.reject(p.not_launched(e.message())))));
        let timer = (timeout > 0).then(|| {
            let found = found.clone();
            let message = format!("Timed out after {timeout} ms while waiting for the WS endpoint URL to appear in stdout!");
            rt::time::set_timeout(timeout, move || _ = found.reject(TimeoutError(message).into()))
        });
        let result = found.promise().await;
        if let Some(t) = timer {
            t.clear();
        }
        result
    }
    fn not_launched(&self, why: &str) -> Error {
        let logs = self.recent_logs();
        Error::new(format!("Failed to launch the browser process:  {why}\n\nstderr:\n{logs}\n\nTROUBLESHOOTING: https://pptr.dev/troubleshooting\n"))
    }
}

#[cfg(test)]
#[path = "process_test.rs"]
mod process_test;

//! Port of apps/daemon/src/speech/engine.ts
use super::models::{SpeechFiles, SpeechProgress, speech_files};
use super::worker::{FrameReader, SPEECH_WORKER_COMMAND, WorkerRequest, decode_reply, encode_request};
use async_trait::async_trait;
use orq_api_5::api_pkg::{SpeechModel, SpeechOptions};
use rt::abort::{AbortController, AbortSignal};
use rt::process::{self, ChildProcess, SIGKILL, SpawnOptions, Stdio};
use rt::promise::Deferred;
use rt::time::{Timer, set_timeout};
use rt::{Error, ErrorClass, Promise};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Another dictation is using the model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeechBusy;
impl ErrorClass for SpeechBusy {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        String::new()
    }
    fn class_name(&self) -> Cow<'static, str> {
        "SpeechBusy".into()
    }
}

/// What [`SpeechEngine::start`] returns: `Awaited<ReturnType<SpeechEngine["start"]>>`.
#[async_trait(?Send)]
pub trait SpeechRecording {
    /// Decodes the next samples (16 kHz mono, -1 to 1); the text so far, when it changed.
    async fn feed(&self, pcm: Vec<f32>) -> rt::Result<Option<String>>;
    /// Decodes what is left and frees the engine: the whole text.
    async fn finish(&self) -> rt::Result<String>;
}

/// `Pick<SpeechEngine, "prepare" | "start">`: what [`super::socket::serve_speech`] takes. An `Rc<SpeechEngine>` is one.
#[async_trait(?Send)]
pub trait SpeechSessions {
    /// See [`SpeechEngine::prepare`].
    async fn prepare(self: Rc<Self>, model: SpeechModel, cpu_only: bool, download: bool, signal: AbortSignal, progress: SpeechProgress) -> rt::Result<()>;
    /// See [`SpeechEngine::start`].
    async fn start(self: Rc<Self>, options: SpeechOptions, signal: AbortSignal) -> rt::Result<Rc<dyn SpeechRecording>>;
}

/// The child process that holds the model (`createWorker`'s object).
struct SpeechWorker {
    child: ChildProcess,
    pending: RefCell<Option<Deferred<rt::Result<Option<String>>>>>,
    stopped: Cell<bool>,
}
impl SpeechWorker {
    fn create(cpu_only: bool) -> rt::Result<Rc<Self>> {
        // TS's `ELECTRON_RUN_AS_NODE` has no meaning for this binary.
        let mut env = rt::env::all();
        if cpu_only {
            env.insert("TRANSCRIBE_BACKENDS".to_owned(), "cpu".to_owned());
        }
        let options =
            SpawnOptions { stdio: [Stdio::Ignore, Stdio::Ignore, Stdio::Ignore, Stdio::Pipe].into(), env: Some(env), ..SpawnOptions::default() };
        let child = process::spawn(&process::exec_path(), &[SPEECH_WORKER_COMMAND], options)?;
        let worker = Rc::new(Self { child: child.clone(), pending: RefCell::default(), stopped: Cell::new(false) });
        let failed = worker.clone();
        child.on_error(move |_| failed.stop());
        let gone = worker.clone();
        child.on_exit(move |_, _| gone.stop());
        if let Some(Some(pipe)) = child.stdio.get(3) {
            let frames = RefCell::new(FrameReader::default());
            let listening = worker.clone();
            // The child's exit follows.
            pipe.on_error(|_| {});
            pipe.on_data(move |chunk| {
                let received = frames.borrow_mut().push(chunk);
                for (_, payload) in received {
                    let reply = decode_reply(&payload).unwrap_or_default();
                    let result = if reply.ok { Ok(reply.text) } else { Err(Error::new("Speech recognition failed.")) };
                    let pending = listening.pending.take();
                    if let Some(pending) = pending {
                        pending.resolve(result);
                    }
                }
            });
        }
        Ok(worker)
    }
    fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.child.kill(SIGKILL);
        let pending = self.pending.take();
        if let Some(pending) = pending {
            pending.reject(Error::new("Speech worker stopped."));
        }
    }
    async fn send(self: &Rc<Self>, request: &WorkerRequest) -> rt::Result<Option<String>> {
        if self.stopped.get() || self.pending.borrow().is_some() {
            return Err(Error::new("Speech worker unavailable."));
        }
        let late = self.clone();
        let timeout = set_timeout(120_000, move || late.stop());
        let answer = Deferred::new();
        *self.pending.borrow_mut() = Some(answer.clone());
        match self.child.stdio.get(3) {
            Some(Some(pipe)) => {
                let worker = self.clone();
                pipe.write_cb(encode_request(request), move |sent| {
                    if sent.is_err() {
                        worker.stop();
                    }
                });
            }
            // It never started.
            _ => self.stop(),
        }
        let result = answer.promise().await;
        timeout.clear();
        result
    }
}

/// A single warm model shared by both transports. A recording owns it until finish or disconnect. Shared as `Rc<SpeechEngine>`.
///
/// `active` is the owning recording: TS keeps its signal and compares by identity. Here each `start` takes a number, and its own
/// `prepare` says which it is.
pub struct SpeechEngine {
    dir: String,
    worker: RefCell<Option<Rc<SpeechWorker>>>,
    /// `<model>:<cpuOnly>` of the loaded (or loading) worker.
    key: RefCell<Option<String>>,
    loading: RefCell<Option<Promise<rt::Result<()>>>>,
    loader: RefCell<Option<AbortController>>,
    /// How many wait for the load: it goes on until the last of them leaves.
    waiting: Cell<usize>,
    idle: RefCell<Option<Timer>>,
    active: Cell<Option<u64>>,
    next_recording: Cell<u64>,
    gpu: Cell<bool>,
}

impl SpeechEngine {
    /// `dir`: where the models are kept.
    pub fn new(dir: &str) -> Rc<Self> {
        Rc::new(Self {
            dir: dir.to_owned(),
            worker: RefCell::default(),
            key: RefCell::default(),
            loading: RefCell::default(),
            loader: RefCell::default(),
            waiting: Cell::new(0),
            idle: RefCell::default(),
            active: Cell::new(None),
            next_recording: Cell::new(0),
            gpu: Cell::new(false),
        })
    }

    /// Stops a load in progress and kills the worker.
    pub fn shutdown(&self) {
        self.clear_idle();
        let loader = self.loader.borrow().clone();
        if let Some(loader) = loader {
            loader.abort();
        }
        let worker = self.worker.borrow().clone();
        if let Some(worker) = worker {
            worker.stop();
        }
    }

    /// The load in progress, when it was aborted and has not settled yet.
    fn dying(&self) -> Option<Promise<rt::Result<()>>> {
        let aborted = self.loader.borrow().as_ref().is_some_and(|loader| loader.signal().aborted());
        self.loading.borrow().clone().filter(|_| aborted)
    }

    fn unload_later(self: &Rc<Self>) {
        self.clear_idle();
        let engine = Rc::downgrade(self);
        let unload = move || {
            if let Some(engine) = engine.upgrade() {
                engine.shutdown();
            }
        };
        *self.idle.borrow_mut() = Some(set_timeout(5 * 60_000, unload).unref());
    }
    fn clear_idle(&self) {
        if let Some(timer) = self.idle.take() {
            timer.clear();
        }
    }
    /// `this.worker!`.
    fn current(&self) -> rt::Result<Rc<SpeechWorker>> {
        self.worker.borrow().clone().ok_or_else(|| Error::new("Speech worker unavailable."))
    }
    async fn load(self: Rc<Self>, model: SpeechModel, cpu_only: bool, download: bool, loader: AbortSignal, progress: SpeechProgress) -> rt::Result<()> {
        let files = speech_files(&self.dir, model, &loader, download, progress).await?;
        // Auto placement can fail during driver initialization. Retry once without GPU drivers.
        for cpu in if cpu_only { &[true][..] } else { &[false, true] } {
            loader.throw_if_aborted()?;
            let worker = SpeechWorker::create(*cpu)?;
            *self.worker.borrow_mut() = Some(worker.clone());
            let SpeechFiles { path, vad_path } = files.clone();
            match worker.send(&WorkerRequest::Load { path, vad_path, cpu_only: *cpu }).await {
                Ok(backend) => {
                    self.gpu.set(!cpu && backend.is_none_or(|backend| backend.to_lowercase() != "cpu"));
                    return Ok(());
                }
                Err(error) => {
                    worker.stop();
                    if *cpu {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }

    async fn wait(self: &Rc<Self>, loading: Promise<rt::Result<()>>, signal: &AbortSignal) -> rt::Result<()> {
        self.waiting.set(self.waiting.get() + 1);
        let engine = self.clone();
        let leave = signal.on_abort(move |_| {
            engine.waiting.set(engine.waiting.get() - 1);
            if engine.waiting.get() == 0 {
                engine.shutdown();
            }
        });
        let loaded = loading.await;
        if !signal.aborted() {
            signal.off(leave);
            self.waiting.set(self.waiting.get() - 1);
        }
        loaded
    }

    /// Loads the model into a warm worker, downloading its files when `download`. [`SpeechBusy`] while a recording, or a load of
    /// another model, holds the engine. An idle worker is unloaded after five minutes.
    pub async fn prepare(
        self: &Rc<Self>,
        model: SpeechModel,
        cpu_only: bool,
        download: bool,
        signal: &AbortSignal,
        progress: SpeechProgress,
    ) -> rt::Result<()> {
        self.prepare_for(None, model, cpu_only, download, signal, progress).await
    }

    async fn prepare_for(
        self: &Rc<Self>,
        owner: Option<u64>,
        model: SpeechModel,
        cpu_only: bool,
        download: bool,
        signal: &AbortSignal,
        progress: SpeechProgress,
    ) -> rt::Result<()> {
        // A load that its last waiter left is still ending: the next one starts after it.
        while let Some(dying) = self.dying() {
            let _ = dying.await;
        }
        signal.throw_if_aborted()?;
        let key = format!("{model}:{cpu_only}");
        if self.active.get().is_some() && self.active.get() != owner {
            return Err(SpeechBusy.into());
        }
        let loading = self.loading.borrow().clone();
        if let Some(loading) = loading {
            if self.key.borrow().as_ref() != Some(&key) || download {
                return Err(SpeechBusy.into());
            }
            return self.wait(loading, signal).await;
        }
        let warm = self.worker.borrow().as_ref().is_some_and(|worker| !worker.stopped.get());
        if warm && self.key.borrow().as_ref() == Some(&key) {
            if self.active.get().is_none() {
                self.unload_later();
            }
            return Ok(());
        }
        self.shutdown();
        *self.key.borrow_mut() = Some(key);
        let loader = AbortController::new();
        *self.loader.borrow_mut() = Some(loader.clone());
        let engine = self.clone();
        let loading = rt::spawn(async move {
            let loaded = engine.clone().load(model, cpu_only, download, loader.signal(), progress).await;
            *engine.loader.borrow_mut() = None;
            *engine.loading.borrow_mut() = None;
            loaded
        });
        *self.loading.borrow_mut() = Some(loading.clone()).filter(|loading| !loading.is_settled());
        let loaded = self.wait(loading, signal).await;
        if loaded.is_ok() && self.active.get().is_none() {
            self.unload_later();
        }
        loaded
    }

    /// Starts a recording, which owns the engine until it finishes or `signal` aborts. A GPU worker that fails is replaced once by
    /// a CPU one, with the whole utterance replayed.
    pub async fn start(self: &Rc<Self>, options: SpeechOptions, signal: &AbortSignal) -> rt::Result<Rc<dyn SpeechRecording>> {
        let key = format!("{}:{}", options.model, options.cpu_only);
        if self.active.get().is_some() || (self.loading.borrow().is_some() && self.dying().is_none() && self.key.borrow().as_ref() != Some(&key)) {
            return Err(SpeechBusy.into());
        }
        signal.throw_if_aborted()?;
        let owner = self.next_recording.get();
        self.next_recording.set(owner + 1);
        self.active.set(Some(owner));
        self.clear_idle();
        let engine = self.clone();
        let cancel = signal.on_abort(move |_| {
            // A load others may wait for too is stopped by the last of them.
            if engine.loading.borrow().is_none() {
                engine.shutdown();
            }
            engine.active.set(None);
        });
        let recording = Recording { engine: self.clone(), options: options.clone(), signal: signal.clone(), owner, cancel, replay: RefCell::default() };
        let ready = async {
            self.prepare_for(Some(owner), options.model, options.cpu_only, false, signal, Rc::new(|_| {})).await?;
            recording.send(&WorkerRequest::Start(options)).await
        };
        let ready = ready.await;
        if let Err(error) = ready {
            signal.off(cancel);
            if self.active.get() == Some(owner) {
                self.shutdown();
                self.active.set(None);
            }
            return Err(error);
        }
        Ok(Rc::new(recording))
    }
}

/// The recording `start` returns.
struct Recording {
    engine: Rc<SpeechEngine>,
    options: SpeechOptions,
    signal: AbortSignal,
    owner: u64,
    /// Its listener on `signal`.
    cancel: u64,
    /// What a GPU worker acknowledged.
    replay: RefCell<Vec<Vec<f32>>>,
}
impl Recording {
    async fn send(&self, request: &WorkerRequest) -> rt::Result<Option<String>> {
        let (engine, options) = (&self.engine, &self.options);
        self.signal.throw_if_aborted()?;
        let error = match engine.current()?.send(request).await {
            Ok(text) => return Ok(text),
            Err(error) => error,
        };
        if !engine.gpu.get() || self.signal.aborted() {
            return Err(error);
        }
        // Restart once on CPU and replay acknowledged frames, preserving the whole utterance.
        engine.shutdown();
        engine.prepare_for(Some(self.owner), options.model, true, false, &self.signal, Rc::new(|_| {})).await?;
        *engine.key.borrow_mut() = Some(format!("{}:{}", options.model, options.cpu_only));
        if !matches!(request, WorkerRequest::Start(_)) {
            engine.current()?.send(&WorkerRequest::Start(options.clone())).await?;
        }
        let replay = self.replay.borrow().clone();
        for pcm in replay {
            engine.current()?.send(&WorkerRequest::Audio { pcm }).await?;
        }
        engine.current()?.send(request).await
    }
}
#[async_trait(?Send)]
impl SpeechRecording for Recording {
    async fn feed(&self, pcm: Vec<f32>) -> rt::Result<Option<String>> {
        let request = WorkerRequest::Audio { pcm };
        let preview = self.send(&request).await?;
        if self.engine.gpu.get()
            && let WorkerRequest::Audio { pcm } = request
        {
            self.replay.borrow_mut().push(pcm);
        }
        Ok(preview)
    }
    async fn finish(&self) -> rt::Result<String> {
        let text = self.send(&WorkerRequest::Finish).await?;
        self.signal.throw_if_aborted()?;
        self.signal.off(self.cancel);
        self.engine.active.set(None);
        self.engine.unload_later();
        Ok(text.unwrap_or_default())
    }
}

#[async_trait(?Send)]
impl SpeechSessions for SpeechEngine {
    async fn prepare(self: Rc<Self>, model: SpeechModel, cpu_only: bool, download: bool, signal: AbortSignal, progress: SpeechProgress) -> rt::Result<()> {
        SpeechEngine::prepare(&self, model, cpu_only, download, &signal, progress).await
    }
    async fn start(self: Rc<Self>, options: SpeechOptions, signal: AbortSignal) -> rt::Result<Rc<dyn SpeechRecording>> {
        SpeechEngine::start(&self, options, &signal).await
    }
}

#[cfg(test)]
#[path = "engine_test.rs"]
mod engine_test;

//! Port of apps/daemon/src/speech/engine.ts
use super::models::SpeechProgress;
use async_trait::async_trait;
use orq_api_5::api_pkg::{SpeechModel, SpeechOptions};
use rt::abort::{AbortController, AbortSignal};
use rt::time::Timer;
use rt::{ErrorClass, Promise};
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
    stopped: Cell<bool>,
}

/// A single warm model shared by both transports. A recording owns it until finish or disconnect. Shared as `Rc<SpeechEngine>`.
///
/// `active` is the owning recording's signal. TS compares it by identity in `prepare`: only `start`'s own `prepare` passes the
/// owner's signal, so that call says so instead.
pub struct SpeechEngine {
    dir: String,
    worker: RefCell<Option<Rc<SpeechWorker>>>,
    /// `<model>:<cpuOnly>` of the loaded (or loading) worker.
    key: RefCell<Option<String>>,
    loading: RefCell<Option<Promise<rt::Result<()>>>>,
    loader: RefCell<Option<AbortController>>,
    idle: RefCell<Option<Timer>>,
    active: RefCell<Option<AbortSignal>>,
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
            idle: RefCell::default(),
            active: RefCell::default(),
            gpu: Cell::new(false),
        })
    }

    /// Stops a load in progress and kills the worker.
    pub fn shutdown(&self) {
        todo!()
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
        todo!("{model} {cpu_only} {download} {signal:?} {}", Rc::strong_count(&progress))
    }

    /// Starts a recording, which owns the engine until it finishes or `signal` aborts. A GPU worker that fails is replaced once by
    /// a CPU one, with the whole utterance replayed.
    pub async fn start(self: &Rc<Self>, options: SpeechOptions, signal: &AbortSignal) -> rt::Result<Rc<dyn SpeechRecording>> {
        todo!("{options:?} {signal:?}")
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

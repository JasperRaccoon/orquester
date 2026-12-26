//! Port of apps/daemon/src/speech/socket.ts
use super::engine::{SpeechBusy, SpeechRecording, SpeechSessions};
use super::models::ModelMissing;
use orq_api_5::api_pkg::{SPEECH_FRAME_BYTES, SPEECH_LANGUAGES, SPEECH_MAX_SECONDS, SPEECH_RATE, SpeechCommand, SpeechEvent, SpeechModel};
use rt::abort::AbortController;
use rt::time::{Timer, set_timeout};
use rt::{Error, Promise, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use ws::WebSocket;
use zod::{Schema, z};

fn model() -> Schema {
    z::enum_(SpeechModel::ALL.iter().map(|model| model.as_str()))
}

zod::schema! {
    /// A `SpeechCommand`, strictly.
    static COMMAND = z::discriminated_union("type", [
        z::object([("type", z::literal("prepare")), ("model", model()), ("cpuOnly", z::boolean()), ("download", z::boolean())]).strict(),
        z::object([
            ("type", z::literal("start")),
            ("model", model()),
            ("cpuOnly", z::boolean()),
            ("language", z::enum_(SPEECH_LANGUAGES.iter().map(|language| language.as_str()))),
            ("filterSilence", z::boolean()),
        ])
        .strict(),
        z::object([("type", z::literal("finish"))]).strict(),
    ]);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Initial,
    Preparing,
    Recording,
    Finishing,
}

fn error(message: &str) -> SpeechEvent {
    SpeechEvent::Error { message: message.to_owned(), needs_download: None, busy: None }
}

struct Dictation {
    socket: WebSocket,
    engine: Rc<dyn SpeechSessions>,
    controller: AbortController,
    timer: RefCell<Option<Timer>>,
    state: Cell<State>,
    recording: RefCell<Option<Rc<dyn SpeechRecording>>>,
    queued: Cell<usize>,
    bytes: Cell<usize>,
    frames: Cell<usize>,
    pending: RefCell<Promise<()>>,
}
impl Dictation {
    fn aborted(&self) -> bool {
        self.controller.signal().aborted()
    }
    fn clear_timer(&self) {
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
    }
    fn dispose(&self) {
        self.clear_timer();
        self.controller.abort();
    }
    fn send(&self, event: &SpeechEvent) {
        if !self.aborted() && self.socket.is_open() {
            // It fails only while connecting.
            let _ = self.socket.send(json::stringify(event));
        }
    }
    fn end(&self, event: &SpeechEvent) {
        if self.aborted() {
            return;
        }
        self.send(event);
        self.dispose();
        self.socket.close();
    }
    fn arm(self: &Rc<Self>, ms: i64) {
        self.clear_timer();
        let this = self.clone();
        *self.timer.borrow_mut() = Some(set_timeout(ms, move || this.end(&error("Dictation timed out. Try again."))).unref());
    }
    fn fail(&self, failure: &Error) {
        if failure.is::<ModelMissing>() {
            self.end(&SpeechEvent::Error { message: "Download the voice model first.".to_owned(), needs_download: Some(true), busy: None });
        } else if failure.is::<SpeechBusy>() {
            let message = "Another dictation is using the model. Try again shortly.".to_owned();
            self.end(&SpeechEvent::Error { message, needs_download: None, busy: Some(true) });
        } else {
            self.end(&error(if self.state.get() == State::Preparing {
                "Could not prepare the voice model. Check the server connection and disk space."
            } else {
                "Transcription failed. Retry or select CPU in Agent chat settings."
            }));
        }
    }
    fn invalid(&self) {
        self.end(&error("Invalid dictation stream."));
    }
    async fn begin(self: &Rc<Self>, request: SpeechCommand) -> rt::Result<()> {
        let signal = self.controller.signal();
        match request {
            SpeechCommand::Prepare { model, cpu_only, download } => {
                let this = self.clone();
                let progress = Rc::new(move |percent| {
                    this.arm(120_000);
                    this.send(&SpeechEvent::Progress { percent });
                });
                self.engine.clone().prepare(model, cpu_only, download, signal, progress).await?;
                self.end(&SpeechEvent::Prepared);
            }
            SpeechCommand::Start(options) => {
                let recording = self.engine.clone().start(options, signal).await?;
                *self.recording.borrow_mut() = Some(recording);
                if self.aborted() {
                    return Ok(());
                }
                self.state.set(State::Recording);
                self.arm(30_000);
                self.send(&SpeechEvent::Ready);
            }
            // `message` never passes it.
            SpeechCommand::Finish => {}
        }
        Ok(())
    }
    fn recording(&self) -> rt::Result<Rc<dyn SpeechRecording>> {
        self.recording.borrow().clone().ok_or_else(|| Error::type_error("recording is undefined"))
    }
    async fn feed(self: &Rc<Self>, raw: &[u8]) -> rt::Result<()> {
        if self.aborted() {
            return Ok(());
        }
        let pcm = raw.chunks_exact(2).map(|sample| f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32768.0).collect();
        let preview = self.recording()?.feed(pcm).await?;
        if self.aborted() {
            return Ok(());
        }
        self.queued.set(self.queued.get() - 1);
        if self.queued.get() == 0 && self.state.get() == State::Recording {
            self.arm(30_000);
        }
        self.send(&SpeechEvent::Ack { preview });
        Ok(())
    }
    async fn finish(&self) -> rt::Result<()> {
        if !self.aborted() {
            let text = self.recording()?.finish().await?;
            self.end(&SpeechEvent::Result { text });
        }
        Ok(())
    }
    /// Counts one binary frame; `false`: it breaks a limit.
    fn accept(&self, length: usize) -> bool {
        self.bytes.set(self.bytes.get() + length);
        if self.state.get() != State::Recording
            || length == 0
            || !length.is_multiple_of(2)
            || length > SPEECH_FRAME_BYTES
            || self.bytes.get() > SPEECH_MAX_SECONDS * SPEECH_RATE * 2
        {
            return false;
        }
        self.frames.set(self.frames.get() + 1);
        if self.frames.get() > 3200 {
            return false;
        }
        self.queued.set(self.queued.get() + 1);
        self.queued.get() <= 16
    }
    fn message(self: &Rc<Self>, raw: &bytes::Bytes, binary: bool) {
        if self.aborted() {
            return;
        }
        if binary {
            if !self.accept(raw.len()) {
                return self.invalid();
            }
            self.arm(120_000);
            let (this, raw, before) = (self.clone(), raw.clone(), self.pending.borrow().clone());
            let pending = rt::spawn(async move {
                before.await;
                if let Err(failure) = this.feed(&raw).await {
                    this.fail(&failure);
                }
            });
            *self.pending.borrow_mut() = pending;
            return;
        }
        if raw.len() > 1024 {
            return self.invalid();
        }
        let Ok(request) = json::parse_bytes(raw).and_then(|value| COMMAND.parse_as::<SpeechCommand>(&value)) else {
            return self.invalid();
        };
        let finish = request == SpeechCommand::Finish;
        let this = self.clone();
        if self.state.get() == State::Initial && !finish {
            self.state.set(State::Preparing);
            self.arm(120_000);
            rt::spawn(async move {
                if let Err(failure) = this.begin(request).await {
                    this.fail(&failure);
                }
            })
            .detach();
        } else if self.state.get() == State::Recording && finish {
            self.state.set(State::Finishing);
            self.arm(120_000);
            let pending = self.pending.borrow().clone();
            rt::spawn(async move {
                pending.await;
                if let Err(failure) = this.finish().await {
                    this.fail(&failure);
                }
            })
            .detach();
        } else {
            self.invalid();
        }
    }
}

/// Serves one dictation over `socket`: a [`super::engine::SpeechEngine`] is the `engine`. The client may pipeline frames up to the
/// acknowledgement window; they are decoded, and the recording finished, in order.
pub fn serve_speech(socket: &WebSocket, engine: Rc<dyn SpeechSessions>) {
    let dictation = Rc::new(Dictation {
        socket: socket.clone(),
        engine,
        controller: AbortController::new(),
        timer: RefCell::default(),
        state: Cell::default(),
        recording: RefCell::default(),
        queued: Cell::new(0),
        bytes: Cell::new(0),
        frames: Cell::new(0),
        pending: RefCell::new(Promise::resolved(())),
    });
    dictation.arm(15_000);
    let (closed, failed) = (dictation.clone(), dictation.clone());
    socket.on_message(move |raw, binary| dictation.message(raw, binary));
    socket.once_close(move |_, _| closed.dispose());
    socket.once_error(move |_| failed.dispose());
}

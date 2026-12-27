//! Port of apps/daemon/src/speech/worker.ts
//!
//! Adapted from T3 Code's native speech worker (MIT), see LICENSE-T3Code. The native library lives only in this killable child,
//! never in the daemon.
//!
//! TS forks this module with an IPC channel; here it is the subcommand [`SPEECH_WORKER_COMMAND`] of the daemon's own binary, over a
//! duplex pipe at fd 3 (stdin, stdout and stderr ignored).
use super::audio::{SpeechAudio, SpeechAudioConfig, create_speech_audio};
use futures::future::LocalBoxFuture;
use orq_api_5::api_pkg::{SpeechLanguage, SpeechOptions};
use rt::net::{Socket, SocketOptions};
use rt::process::{self, SIGKILL};
use rt::{Error, Result, json, os};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::Rc;
use transcribe::{Backend, DeviceType, FamilyExtension, Feature, ModelOptions, Session, SessionOptions, Stream, TimestampKind, TranscribeModel, TranscribeOptions,
    VadSession, VadSessionOptions};

/// The `orquester-daemon` subcommand that runs [`run_speech_worker`].
pub const SPEECH_WORKER_COMMAND: &str = "speech-worker";

/// What the engine asks of the worker, one at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum WorkerRequest {
    Load {
        path: String,
        vad_path: String,
        cpu_only: bool,
    },
    Start(SpeechOptions),
    Audio {
        pcm: Vec<f32>,
    },
    Finish,
}

/// What the worker answers, once per request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WorkerReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// The worker's end of the pipe.
const WORKER_FD: i32 = 3;

// A frame of the pipe is a 32-bit length, a kind and that many bytes: JSON, or the little-endian samples of an audio request (TS's
// "advanced" serialization passes the `Float32Array` as it is).
const JSON_FRAME: u8 = 0;
const PCM_FRAME: u8 = 1;
const FRAME_HEADER: usize = 5;

fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.push(kind);
    frame.extend_from_slice(payload);
    frame
}
/// One request as it goes over the pipe.
pub(super) fn encode_request(request: &WorkerRequest) -> Vec<u8> {
    match request {
        WorkerRequest::Audio { pcm } => frame(PCM_FRAME, &pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect::<Vec<u8>>()),
        request => frame(JSON_FRAME, json::stringify(request).as_bytes()),
    }
}
fn encode_reply(reply: &WorkerReply) -> Vec<u8> {
    frame(JSON_FRAME, json::stringify(reply).as_bytes())
}
fn decode_request(kind: u8, payload: &[u8]) -> Result<WorkerRequest> {
    if kind == PCM_FRAME {
        let pcm = payload.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        return Ok(WorkerRequest::Audio { pcm });
    }
    json::parse_bytes_as(payload)
}
pub(super) fn decode_reply(payload: &[u8]) -> Result<WorkerReply> {
    json::parse_bytes_as(payload)
}

/// Cuts what arrives on the pipe into frames.
#[derive(Default)]
pub(super) struct FrameReader {
    buffer: Vec<u8>,
}
impl FrameReader {
    /// The frames `chunk` completed: each one's kind and payload.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<(u8, Vec<u8>)> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut at = 0;
        while let Some(&[a, b, c, d, kind]) = self.buffer.get(at..at + FRAME_HEADER) {
            let start = at + FRAME_HEADER;
            let end = start + u32::from_le_bytes([a, b, c, d]) as usize;
            let Some(payload) = self.buffer.get(start..end) else { break };
            frames.push((kind, payload.to_vec()));
            at = end;
        }
        self.buffer.drain(..at);
        frames
    }
}

fn threads() -> Option<i32> {
    let cores = os::available_parallelism();
    i32::try_from(8.min(cores).min(2.max(cores / 2))).ok()
}

/// The recording in progress: `begin`'s closure.
struct Recording {
    model: TranscribeModel,
    vad: Rc<VadSession>,
    params: TranscribeOptions,
    audio: RefCell<SpeechAudio>,
    live: Option<(Session, Stream)>,
    texts: RefCell<Vec<String>>,
    heard: std::cell::Cell<bool>,
}

async fn begin(model: TranscribeModel, vad: Rc<VadSession>, options: SpeechOptions) -> Result<Recording> {
    let caps = model.capabilities()?;
    let audio = create_speech_audio(SpeechAudioConfig {
        frame_samples: 512,
        filter_silence: options.filter_silence,
        native_streaming: caps.supports_streaming,
        max_audio_ms: caps.max_audio_ms,
        long_form: model.supports(Feature::LongForm)?,
    });
    let language = (options.language != SpeechLanguage::Auto).then(|| {
        let wanted = options.language.as_str();
        let spoken = caps.languages.iter().find(|tag| tag.to_lowercase().split(['-', '_']).next() == Some(wanted));
        spoken.cloned().unwrap_or_else(|| wanted.to_owned())
    });
    let params = TranscribeOptions { timestamps: Some(TimestampKind::None), language, ..TranscribeOptions::default() };
    vad.stream_reset().await?;
    let mut live = None;
    if caps.supports_streaming {
        let session = model.create_session(&SessionOptions { n_threads: threads(), ..SessionOptions::default() })?;
        let buffered = FamilyExtension::ParakeetBuffered { left_ms: None, chunk_ms: Some(560), right_ms: Some(560) };
        let mut params = params.clone();
        if model.device()?.device_type == DeviceType::Gpu && model.accepts(&buffered)? {
            params.family = Some(buffered);
        }
        let stream = session.stream(params).await?;
        live = Some((session, stream));
    }
    Ok(Recording { model, vad, params, audio: RefCell::new(audio), live, texts: RefCell::default(), heard: std::cell::Cell::new(false) })
}

impl Recording {
    /// Decodes one chunk; one too long for the decoder is halved until it fits.
    fn offline<'a>(&'a self, chunk: &'a [f32]) -> LocalBoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let decoder = self.model.create_session(&SessionOptions { n_threads: threads(), ..SessionOptions::default() })?;
            let decoded = match decoder.run(chunk, self.params.clone()).await {
                Ok(result) => {
                    self.texts.borrow_mut().push(rt::str16::trim(&result.text).to_owned());
                    Ok(())
                }
                Err(error) if !["OutputTruncated", "InputTooLong"].contains(&error.name()) || chunk.len() <= 4000 => Err(error),
                Err(_) => {
                    let (left, right) = chunk.split_at(chunk.len() / 2);
                    match self.offline(left).await {
                        Ok(()) => self.offline(right).await,
                        failed => failed,
                    }
                }
            };
            decoder.dispose();
            decoded
        })
    }

    /// `Some`: the next samples, answered with the text so far when it changed. `None`: the end, answered with the whole text.
    async fn step(&self, pcm: Option<Vec<f32>>) -> Result<Option<String>> {
        let last = pcm.is_none();
        let scores = match pcm {
            Some(pcm) => {
                self.audio.borrow_mut().append(pcm.clone());
                self.vad.stream_feed(&pcm).await?
            }
            None => self.vad.stream_flush().await?,
        };
        self.audio.borrow_mut().score(scores.first_frame, &scores.probs)?;
        let mut preview = None;
        let chunks = self.audio.borrow_mut().take(last);
        for chunk in chunks {
            self.heard.set(true);
            if let Some((_, stream)) = &self.live {
                let update = stream.feed(&chunk).await?;
                if update.committed_changed || update.tentative_changed {
                    preview = Some(stream.text()?.full);
                }
            } else {
                self.offline(&chunk).await?;
                preview = Some(self.texts.borrow().join(" "));
            }
        }
        if !last {
            return Ok(preview);
        }
        let text = match &self.live {
            Some((_, stream)) if self.heard.get() => {
                stream.finalize().await?;
                stream.text()?.full
            }
            Some(_) => String::new(),
            None => self.texts.borrow().join(" "),
        };
        if let Some((session, stream)) = &self.live {
            stream.reset();
            session.dispose();
        }
        Ok(Some(rt::str16::trim(&text).to_owned()))
    }
}

/// The module's state.
#[derive(Default)]
struct Worker {
    loaded: RefCell<Option<(TranscribeModel, Rc<VadSession>)>>,
    recording: RefCell<Option<Rc<Recording>>>,
}
impl Worker {
    async fn run(&self, message: WorkerRequest) -> Result<Option<String>> {
        match message {
            // TS also points `TRANSCRIBE_LIBRARY` out of Electron's asar here, which this binary is never in.
            WorkerRequest::Load { path, vad_path, cpu_only } => {
                let backend = if cpu_only { Backend::Cpu } else { Backend::Auto };
                let model = TranscribeModel::load(&path, ModelOptions { backend: Some(backend), ..ModelOptions::default() }).await?;
                let detector = TranscribeModel::load(&vad_path, ModelOptions { backend: Some(Backend::Cpu), ..ModelOptions::default() }).await?;
                let vad = detector.create_vad_session(&VadSessionOptions { n_threads: Some(1) })?;
                let backend = model.backend()?;
                *self.loaded.borrow_mut() = Some((model, Rc::new(vad)));
                Ok(Some(backend))
            }
            WorkerRequest::Start(options) => {
                let Some((model, vad)) = self.loaded.borrow().clone() else { return Err(Error::type_error("no model is loaded")) };
                let recording = begin(model, vad, options).await?;
                *self.recording.borrow_mut() = Some(Rc::new(recording));
                Ok(None)
            }
            WorkerRequest::Audio { pcm } => self.current()?.step(Some(pcm)).await,
            WorkerRequest::Finish => {
                let result = self.current()?.step(None).await?;
                *self.recording.borrow_mut() = None;
                Ok(result)
            }
        }
    }
    fn current(&self) -> Result<Rc<Recording>> {
        self.recording.borrow().clone().ok_or_else(|| Error::type_error("recording is not a function"))
    }
}

/// The worker's `main`: answers requests on fd 3 until the daemon closes it. Then it kills its own process, because native teardown
/// during inference is unsafe.
pub async fn run_speech_worker() -> rt::Result<()> {
    let pipe = Socket::from_fd(WORKER_FD, SocketOptions::default())?;
    let worker = Rc::new(Worker::default());
    let frames = RefCell::new(FrameReader::default());
    let answers = pipe.clone();
    // Native teardown during inference is unsafe.
    let disconnect = || {
        let _ = process::kill(process::pid(), SIGKILL);
    };
    pipe.on_end(disconnect);
    pipe.on_close(disconnect);
    // `close` follows.
    pipe.on_error(|_| {});
    pipe.on_data(move |chunk| {
        let received = frames.borrow_mut().push(chunk);
        for (kind, payload) in received {
            let (worker, pipe) = (worker.clone(), answers.clone());
            rt::spawn(async move {
                let text = match decode_request(kind, &payload) {
                    Ok(message) => worker.run(message).await,
                    Err(error) => Err(error),
                };
                let reply = text.map_or_else(|_| WorkerReply::default(), |text| WorkerReply { ok: true, text });
                pipe.write(encode_reply(&reply));
            })
            .detach();
        }
    });
    std::future::pending().await
}

#[cfg(test)]
#[path = "worker_test.rs"]
mod worker_test;

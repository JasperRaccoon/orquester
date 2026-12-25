//! `Session` and `Stream`.
use crate::compute::{Core, samples};
use crate::errors::{self, ERR_ABORTED, ERR_OUTPUT_REPETITION, ERR_OUTPUT_TRUNCATED, OK, error};
use crate::family::{Params, Slot};
use crate::ffi::{self, Lib, Ptr, init, string};
use crate::model::{Disposable, TranscribeModel};
use crate::native::NativeSession;
use crate::types::*;
use rt_core::{Error, Result};
use std::cell::{Cell, RefCell};
use std::ffi::c_int;
use std::rc::{Rc, Weak};
use std::sync::Arc;

/// `Session`: transcribes for its model. Clones are the same session; the last one dropped disposes it.
#[derive(Clone)]
pub struct Session(Rc<SessionInner>);
struct SessionInner {
    lib: &'static Lib,
    core: Rc<Core>,
    /// Keeps the model alive as long as the session.
    model: TranscribeModel,
    /// The one that owns the session's native stream.
    stream: RefCell<Option<Rc<Lease>>>,
}
impl Disposable for SessionInner {
    fn dispose(&self) {
        // The lease goes only after the native session, so nothing begins on the model before that.
        let lease = self.stream.take();
        if let Some(l) = &lease {
            l.active.set(false);
        }
        let lock = self.core.lock.clone();
        self.core.dispose(move || {
            if let Some(l) = lease {
                l.release(&lock);
            }
        });
    }
}
impl Drop for SessionInner {
    fn drop(&mut self) {
        self.dispose();
    }
}

// SAFETY, for the `unsafe` blocks of this module: `h.ptr` is a live session (held by `h`), every struct
// passed was initialised by the library's own `_init`, and results are read inside the session's turn.
impl Session {
    pub(crate) fn new(model: TranscribeModel, lib: &'static Lib, native: NativeSession) -> Self {
        let core = Core::new(native, model.0.lock.clone(), lib.f.set_abort_callback);
        Self(Rc::new(SessionInner { lib, core, model, stream: RefCell::new(None) }))
    }
    pub(crate) fn weak(&self) -> Weak<dyn Disposable> {
        let weak: Weak<SessionInner> = Rc::downgrade(&self.0);
        weak
    }

    /// `session.run(pcm, options)`: transcribes one clip of mono samples at the model's rate, off the
    /// event loop. A run cut short fails with `Aborted`, `OutputTruncated` or `OutputRepetition`, whose
    /// `partial_result` has what was recovered.
    pub async fn run(&self, pcm: &[f32], options: TranscribeOptions) -> Result<TranscriptionResult> {
        let (lib, core) = (self.0.lib, self.0.core.clone());
        let h = core.handle()?;
        let pcm = samples(pcm)?;
        let params = Params::new(&*self.0.model.handle()?, &options, Slot::Run)?;
        let body = async move {
            let run = move |ptr: Ptr| {
                // The whole of `params`, not a field: it owns what the struct points at.
                let params = params;
                unsafe { (lib.f.run)(ptr, pcm.as_ptr(), pcm.len() as c_int, &params.run) }
            };
            let status = core.call("run()", options.signal.as_ref(), &h, run).await?;
            let result = || -> Result<TranscriptionResult> {
                let transcript = materialize(lib, h.ptr)?;
                let (aborted, truncated) = unsafe { ((lib.f.was_aborted)(h.ptr), (lib.f.was_truncated)(h.ptr)) };
                Ok(TranscriptionResult { transcript, aborted, truncated })
            };
            let (class, text) = match status {
                ERR_ABORTED => ("Aborted", "run aborted"),
                ERR_OUTPUT_TRUNCATED => ("OutputTruncated", "run output truncated"),
                ERR_OUTPUT_REPETITION => ("OutputRepetition", "run stopped: output began repeating"),
                _ => {
                    lib.check(status, "transcribe_run")?;
                    return result();
                }
            };
            Err(errors::with_status(class, text, status, Some(Arc::new(result()?))))
        };
        self.0.core.exclusive(Some("run"), body).await
    }

    /// `session.stream(options)`: begins a stream, which occupies the model (other runs and streams fail
    /// with `Busy`) until it is finalized or reset.
    pub async fn stream(&self, options: TranscribeOptions) -> Result<Stream> {
        let lib = self.0.lib;
        let h = self.0.core.handle()?;
        let params = Params::new(&*self.0.model.handle()?, &options, Slot::Stream)?;
        let session = self.0.clone();
        let body = async move {
            let stream = params.stream.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            lib.check(unsafe { (lib.f.stream_begin)(h.ptr, &params.run, stream) }, "transcribe_stream_begin")?;
            session.core.lock.stream_active.set(true);
            let lease = Rc::new(Lease { active: Cell::new(true), stale: Cell::new(false), held: Cell::new(true) });
            if let Some(old) = session.stream.replace(Some(lease.clone())) {
                old.stale.set(true);
            }
            Ok(lease)
        };
        let lease = self.0.core.exclusive(Some("begin a stream"), body).await?;
        Ok(Stream { session: self.0.clone(), lease })
    }

    /// `session.limits`.
    pub fn limits(&self) -> Result<SessionLimits> {
        self.0.core.assert_not_computing("session limits")?;
        let (lib, h) = (self.0.lib, self.0.core.handle()?);
        let mut l = init(lib.f.session_limits_init);
        lib.check(unsafe { (lib.f.session_get_limits)(h.ptr, &mut l) }, "reading session limits")?;
        Ok(SessionLimits { effective_n_ctx: l.effective_n_ctx, effective_max_audio_ms: l.effective_max_audio_ms, max_kv_bytes: l.max_kv_bytes })
    }
    /// `session.wasAborted`, of the last run.
    pub fn was_aborted(&self) -> Result<bool> {
        self.0.core.assert_not_computing("session wasAborted")?;
        let h = self.0.core.handle()?;
        Ok(unsafe { (self.0.lib.f.was_aborted)(h.ptr) })
    }
    /// `session.dispose()`: later calls fail; the memory goes after the calls in flight. Ends its stream.
    pub fn dispose(&self) {
        self.0.dispose();
    }
}

/// What a stream holds of its session and model.
struct Lease {
    active: Cell<bool>,
    /// The session has begun a newer stream.
    stale: Cell<bool>,
    /// The model's one compute slot is this stream's.
    held: Cell<bool>,
}
impl Lease {
    /// Once only, so a late reset cannot free a slot another stream has taken since.
    fn release(&self, lock: &crate::compute::Lock) {
        if self.held.replace(false) {
            lock.stream_active.set(false);
        }
    }
}

/// `Stream`: live transcription. End it with `reset` (or dispose the session); dropping it does not.
pub struct Stream {
    session: Rc<SessionInner>,
    lease: Rc<Lease>,
}
impl Stream {
    /// The session, unless it was disposed or this stream is no longer its own.
    fn current(&self, what: &str) -> Result<Arc<NativeSession>> {
        let h = self.session.core.handle()?;
        match self.lease.stale.get() {
            true => Err(error("TranscribeError", format!("cannot {what}: stream is no longer current for this session"))),
            false => Ok(h),
        }
    }
    fn assert_active(&self) -> Result<()> {
        match self.lease.active.get() {
            true => Ok(()),
            false => Err(error("TranscribeError", "stream has been reset")),
        }
    }

    /// `stream.feed(pcm)`: appends a chunk and decodes, off the event loop.
    pub async fn feed(&self, pcm: &[f32]) -> Result<StreamUpdate> {
        let (lib, core, lease) = (self.session.lib, self.session.core.clone(), self.lease.clone());
        let h = self.current("feed")?;
        self.assert_active()?;
        let pcm = samples(pcm)?;
        let body = async move {
            let feed = move |ptr: Ptr| {
                let mut u = init(lib.f.stream_update_init);
                (unsafe { (lib.f.stream_feed)(ptr, pcm.as_ptr(), pcm.len() as c_int, &mut u) }, u)
            };
            let (status, u) = core.call("feed()/finalize()", None, &h, feed).await?;
            // A refused chunk leaves the stream live and the slot taken; a failure in the model ends both.
            if status != OK && unsafe { (lib.f.stream_get_state)(h.ptr) } != StreamState::Active.raw() {
                lease.release(&core.lock);
            }
            lib.check(status, "transcribe_stream_feed")?;
            Ok(stream_update(&u))
        };
        self.session.core.exclusive(None, body).await
    }
    /// `stream.finalize()`: decodes what is buffered and commits the text. The model is free after it;
    /// the text stays readable until `reset`.
    pub async fn finalize(&self) -> Result<StreamUpdate> {
        let (lib, core, lease) = (self.session.lib, self.session.core.clone(), self.lease.clone());
        let h = self.current("finalize stream")?;
        self.assert_active()?;
        let body = async move {
            let finalize = move |ptr: Ptr| {
                let mut u = init(lib.f.stream_update_init);
                (unsafe { (lib.f.stream_finalize)(ptr, &mut u) }, u)
            };
            let done = core.call("feed()/finalize()", None, &h, finalize).await;
            lease.release(&core.lock);
            let (status, u) = done?;
            lib.check(status, "transcribe_stream_finalize")?;
            Ok(stream_update(&u))
        };
        self.session.core.exclusive(None, body).await
    }
    /// `stream.text`.
    pub fn text(&self) -> Result<StreamText> {
        let h = self.current("read stream text")?;
        self.session.core.assert_not_computing("stream text")?;
        let lib = self.session.lib;
        let mut t = init(lib.f.stream_text_init);
        lib.check(unsafe { (lib.f.stream_get_text)(h.ptr, &mut t) }, "transcribe_stream_get_text")?;
        Ok(StreamText { full: string(t.full_text), committed: string(t.committed_text), tentative: string(t.tentative_text) })
    }
    /// `stream.snapshot`: the current hypothesis with its segments, words and tokens.
    pub fn snapshot(&self) -> Result<Transcript> {
        let h = self.current("read stream snapshot")?;
        self.assert_active()?;
        self.session.core.assert_not_computing("stream snapshot")?;
        materialize(self.session.lib, h.ptr)
    }
    /// `stream.state`.
    pub fn state(&self) -> Result<StreamState> {
        let h = self.current("read stream state")?;
        if !self.lease.active.get() {
            return Ok(StreamState::Idle);
        }
        self.session.core.assert_not_computing("stream state")?;
        let raw = unsafe { (self.session.lib.f.stream_get_state)(h.ptr) };
        Ok(StreamState::from_raw(raw).unwrap_or(StreamState::Idle))
    }
    /// `stream.revision`.
    pub fn revision(&self) -> Result<i32> {
        let h = self.current("read stream revision")?;
        self.session.core.assert_not_computing("stream revision")?;
        Ok(unsafe { (self.session.lib.f.stream_revision)(h.ptr) })
    }
    /// `stream.lastStatus`: what ended the stream, when `state` is `Failed`.
    pub fn last_status(&self) -> Result<Option<Error>> {
        let h = self.current("read stream lastStatus")?;
        self.session.core.assert_not_computing("stream lastStatus")?;
        let status = unsafe { (self.session.lib.f.stream_last_status)(h.ptr) };
        Ok((status != OK).then(|| self.session.lib.error(status, "stream")))
    }
    /// `stream.reset()`: ends the stream once the calls in flight have ended, and frees the model.
    /// Does nothing the second time.
    pub fn reset(&self) {
        if self.lease.stale.get() || !self.lease.active.replace(false) {
            return;
        }
        // Active, so the session is not disposed: `dispose` ends its stream first.
        let Ok(h) = self.session.core.handle() else { return };
        let (session, lease) = (Rc::downgrade(&self.session), self.lease.clone());
        let (lib, lock) = (self.session.lib, self.session.core.lock.clone());
        self.session.core.lock.after_calls(move || {
            if let Some(session) = session.upgrade() {
                let current = session.stream.borrow().as_ref().is_some_and(|l| Rc::ptr_eq(l, &lease));
                if current {
                    unsafe { (lib.f.stream_reset)(h.ptr) };
                    session.stream.take();
                }
            }
            drop(h);
            lease.release(&lock);
        });
    }
}

fn stream_update(u: &ffi::StreamUpdate) -> StreamUpdate {
    StreamUpdate {
        result_changed: u.result_changed,
        is_final: u.is_final,
        revision: u.revision,
        input_received_ms: u.input_received_ms,
        audio_committed_ms: u.audio_committed_ms,
        buffered_ms: u.buffered_ms,
        committed_changed: u.committed_changed,
        tentative_changed: u.tentative_changed,
    }
}

/// Copies the session's current result out.
fn materialize(lib: &'static Lib, h: Ptr) -> Result<Transcript> {
    let f = &lib.f;
    let mut segments = Vec::new();
    for i in 0..unsafe { (f.n_segments)(h) } {
        let mut s = init(f.segment_init);
        lib.check(unsafe { (f.get_segment)(h, i, &mut s) }, &format!("reading segment {i}"))?;
        segments.push(Segment {
            text: string(s.text),
            t0_ms: s.t0_ms,
            t1_ms: s.t1_ms,
            first_word: s.first_word,
            n_words: s.n_words,
            first_token: s.first_token,
            n_tokens: s.n_tokens,
            speaker_id: s.speaker_id,
        });
    }
    let mut words = Vec::new();
    for i in 0..unsafe { (f.n_words)(h) } {
        let mut w = init(f.word_init);
        lib.check(unsafe { (f.get_word)(h, i, &mut w) }, &format!("reading word {i}"))?;
        words.push(Word { text: string(w.text), t0_ms: w.t0_ms, t1_ms: w.t1_ms, seg_index: w.seg_index, first_token: w.first_token, n_tokens: w.n_tokens });
    }
    let mut tokens = Vec::new();
    for i in 0..unsafe { (f.n_tokens)(h) } {
        let mut t = init(f.token_init);
        lib.check(unsafe { (f.get_token)(h, i, &mut t) }, &format!("reading token {i}"))?;
        tokens.push(Token { text: string(t.text), id: t.id, p: t.p.into(), t0_ms: t.t0_ms, t1_ms: t.t1_ms, seg_index: t.seg_index, word_index: t.word_index });
    }
    let mut speaker_segments = Vec::new();
    for i in 0..unsafe { (f.n_speaker_segments)(h) } {
        let mut s = init(f.speaker_segment_init);
        lib.check(unsafe { (f.get_speaker_segment)(h, i, &mut s) }, &format!("reading speaker segment {i}"))?;
        speaker_segments.push(SpeakerSegment { t0_ms: s.t0_ms, t1_ms: s.t1_ms, speaker_id: s.speaker_id, p: s.p.into() });
    }
    Ok(Transcript {
        text: string(unsafe { (f.full_text)(h) }),
        raw_text: string(unsafe { (f.raw_text)(h) }),
        language: string(unsafe { (f.detected_language)(h) }),
        timestamp_kind: TimestampKind::from_raw(unsafe { (f.returned_timestamp_kind)(h) }).unwrap_or(TimestampKind::None),
        segments,
        speaker_segments,
        words,
        tokens,
        timings: read_timings(lib, |t| unsafe { (f.get_timings)(h, t) })?,
    })
}
pub(crate) fn read_timings(lib: &'static Lib, get: impl FnOnce(*mut ffi::Timings) -> c_int) -> Result<Timings> {
    let mut t = init(lib.f.timings_init);
    lib.check(get(&mut t), "reading timings")?;
    Ok(Timings { load_ms: t.load_ms.into(), mel_ms: t.mel_ms.into(), encode_ms: t.encode_ms.into(), decode_ms: t.decode_ms.into() })
}

//! `VadSession`.
use crate::compute::{Core, samples};
use crate::errors::error;
use crate::ffi::{Lib, Ptr, init};
use crate::model::{Disposable, TranscribeModel};
use crate::native::NativeSession;
use crate::session::read_timings;
use crate::types::{Timings, VadOptions, VadResult, VadSegment};
use rt_core::Result;
use rt_core::abort::AbortSignal;
use std::ffi::c_int;
use std::rc::{Rc, Weak};

/// `VadSession`: where there is speech. Its stream is the session's own state and does not occupy the
/// model. Clones are the same session; the last one dropped disposes it.
#[derive(Clone)]
pub struct VadSession(Rc<VadInner>);
struct VadInner {
    lib: &'static Lib,
    core: Rc<Core>,
    /// Keeps the model alive as long as the session.
    _model: TranscribeModel,
}
impl Disposable for VadInner {
    fn dispose(&self) {
        self.core.dispose(|| ());
    }
}
impl Drop for VadInner {
    fn drop(&mut self) {
        self.dispose();
    }
}

// SAFETY, for the `unsafe` blocks here: as in `session.rs`.
impl VadSession {
    pub(crate) fn new(model: TranscribeModel, lib: &'static Lib, native: NativeSession) -> Self {
        let core = Core::new(native, model.0.lock.clone(), lib.f.vad_set_abort_callback);
        Self(Rc::new(VadInner { lib, core, _model: model }))
    }
    pub(crate) fn weak(&self) -> Weak<dyn Disposable> {
        let weak: Weak<VadInner> = Rc::downgrade(&self.0);
        weak
    }
    async fn call(
        &self,
        busy_op: &'static str,
        kind: &'static str,
        context: &'static str,
        signal: Option<AbortSignal>,
        f: impl FnOnce(Ptr) -> c_int + Send + 'static,
    ) -> Result<VadResult> {
        let (lib, core, h) = (self.0.lib, self.0.core.clone(), self.0.core.handle()?);
        let body = async move {
            let status = core.call(kind, signal.as_ref(), &h, f).await?;
            lib.check(status, context)?;
            read_result(lib, h.ptr)
        };
        self.0.core.exclusive(Some(busy_op), body).await
    }

    /// `vad.run(pcm, options)`: scores one clip from a fresh state and cuts it into speech segments.
    /// Ends a stream in progress.
    pub async fn run(&self, pcm: &[f32], options: VadOptions) -> Result<VadResult> {
        let lib = self.0.lib;
        self.0.core.handle()?;
        let pcm = samples(pcm)?;
        let mut p = init(lib.f.vad_params_init);
        p.threshold = options.threshold.unwrap_or(p.threshold);
        p.neg_threshold = options.neg_threshold.unwrap_or(p.neg_threshold);
        p.min_speech_ms = options.min_speech_ms.unwrap_or(p.min_speech_ms);
        p.min_silence_ms = options.min_silence_ms.unwrap_or(p.min_silence_ms);
        p.speech_pad_ms = options.speech_pad_ms.unwrap_or(p.speech_pad_ms);
        p.max_speech_ms = options.max_speech_ms.unwrap_or(p.max_speech_ms);
        let run = move |ptr: Ptr| unsafe { (lib.f.vad_run)(ptr, pcm.as_ptr(), pcm.len() as c_int, &p) };
        self.call("run VAD", "run()", "transcribe_vad_run", options.signal, run).await
    }
    /// `vad.streamFeed(pcm)`: appends audio and scores every frame it completes; the rest waits for the
    /// next feed. Empty audio scores nothing.
    pub async fn stream_feed(&self, pcm: &[f32]) -> Result<VadResult> {
        self.stream_feed_with(pcm, None).await
    }
    /// `vad.streamFeed(pcm, { signal })`; an abort resets the stream.
    pub async fn stream_feed_with(&self, pcm: &[f32], signal: Option<AbortSignal>) -> Result<VadResult> {
        let (lib, pcm) = (self.0.lib, pcm.to_vec());
        let feed = move |ptr: Ptr| {
            let data = if pcm.is_empty() { std::ptr::null() } else { pcm.as_ptr() };
            unsafe { (lib.f.vad_stream_feed)(ptr, data, pcm.len() as c_int) }
        };
        self.call("feed the VAD stream", "streamFeed()", "transcribe_vad_stream_feed", signal, feed).await
    }
    /// `vad.streamFlush()`: scores the buffered part of a frame, zero padded, and ends the stream.
    pub async fn stream_flush(&self) -> Result<VadResult> {
        let lib = self.0.lib;
        let flush = move |ptr: Ptr| unsafe { (lib.f.vad_stream_flush)(ptr) };
        self.call("flush the VAD stream", "streamFlush()", "transcribe_vad_stream_flush", None, flush).await
    }
    /// `vad.streamReset()`: drops the stream; the next feed's `first_frame` is 0.
    pub async fn stream_reset(&self) -> Result<()> {
        let (lib, h) = (self.0.lib, self.0.core.handle()?);
        let body = async move {
            unsafe { (lib.f.vad_stream_reset)(h.ptr) };
            Ok(())
        };
        self.0.core.exclusive(None, body).await
    }
    /// `vad.timings`.
    pub fn timings(&self) -> Result<Timings> {
        self.0.core.assert_not_computing("session timings")?;
        let (lib, h) = (self.0.lib, self.0.core.handle()?);
        read_timings(lib, |t| unsafe { (lib.f.vad_get_timings)(h.ptr, t) })
    }
    /// `vad.dispose()`: later calls fail; the memory goes after the calls in flight.
    pub fn dispose(&self) {
        self.0.dispose();
    }
}

fn read_result(lib: &'static Lib, h: Ptr) -> Result<VadResult> {
    let mut r = init(lib.f.vad_result_init);
    lib.check(unsafe { (lib.f.vad_get_result)(h, &mut r) }, "transcribe_vad_get_result")?;
    let probs = match usize::try_from(r.n_probs) {
        Ok(n @ 1..) => {
            let probs = unsafe { (lib.f.vad_probs)(h) };
            if probs.is_null() {
                return Err(error("TranscribeError", "vad result has probabilities but no buffer"));
            }
            // SAFETY: the session holds `n` floats there until its next call.
            unsafe { std::slice::from_raw_parts(probs, n) }.iter().map(|p| f64::from(*p)).collect()
        }
        _ => Vec::new(),
    };
    let mut segments = Vec::new();
    for i in 0..r.n_segments {
        let mut s = init(lib.f.vad_segment_init);
        lib.check(unsafe { (lib.f.vad_get_segment)(h, i, &mut s) }, "transcribe_vad_get_segment")?;
        segments.push(VadSegment { start_sample: s.start_sample, end_sample: s.end_sample });
    }
    Ok(VadResult { probs, first_frame: r.first_frame, segments })
}

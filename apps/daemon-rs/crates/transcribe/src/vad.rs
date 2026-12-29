//! `VadSession`.
use crate::compute::Core;
use crate::errors::error;
use crate::ffi::{Lib, Ptr, init};
use crate::model::{Disposable, TranscribeModel};
use crate::native::NativeSession;
use crate::session::read_timings;
use crate::types::{Timings, VadResult};
use rt_core::Result;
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
        let core = Core::new(native, model.0.lock.clone());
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
        f: impl FnOnce(Ptr) -> c_int + Send + 'static,
    ) -> Result<VadResult> {
        let (lib, core, h) = (self.0.lib, self.0.core.clone(), self.0.core.handle()?);
        let body = async move {
            let status = core.call(kind, &h, f).await?;
            lib.check(status, context)?;
            read_result(lib, h.ptr)
        };
        self.0.core.exclusive(Some(busy_op), body).await
    }

    /// `vad.streamFeed(pcm)`: appends audio and scores every frame it completes; the rest waits for the
    /// next feed. Empty audio scores nothing.
    pub async fn stream_feed(&self, pcm: &[f32]) -> Result<VadResult> {
        let (lib, pcm) = (self.0.lib, pcm.to_vec());
        let feed = move |ptr: Ptr| {
            let data = if pcm.is_empty() { std::ptr::null() } else { pcm.as_ptr() };
            unsafe { (lib.f.vad_stream_feed)(ptr, data, pcm.len() as c_int) }
        };
        self.call("feed the VAD stream", "streamFeed()", "transcribe_vad_stream_feed", feed).await
    }
    /// `vad.streamFlush()`: scores the buffered part of a frame, zero padded, and ends the stream.
    pub async fn stream_flush(&self) -> Result<VadResult> {
        let lib = self.0.lib;
        let flush = move |ptr: Ptr| unsafe { (lib.f.vad_stream_flush)(ptr) };
        self.call("flush the VAD stream", "streamFlush()", "transcribe_vad_stream_flush", flush).await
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
    Ok(VadResult { probs, first_frame: r.first_frame })
}

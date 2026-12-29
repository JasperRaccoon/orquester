//! The family extension and the run parameters as C structs, with what they point at.
use crate::errors::error;
use crate::ffi::{self, Lib, init};
use crate::native::NativeModel;
use crate::types::{FamilyExtension, Mode, Task, TimestampKind, TranscribeOptions, TranscriptStyle};
use rt_core::Result;
use std::ffi::{CString, c_char};
use std::ptr;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    Run = 0,
    Stream = 1,
}
impl Slot {
    pub fn raw(self) -> i32 {
        self as i32
    }
}
impl FamilyExtension {
    /// `TRANSCRIBE_EXT_KIND_*`.
    pub(crate) fn ext_kind(&self) -> u32 {
        match self {
            Self::ParakeetBuffered { .. } => 1396853584,
        }
    }
}

/// Keeps strings alive for the pointers handed to C.
#[derive(Default)]
struct Strings(Vec<CString>);
impl Strings {
    fn add(&mut self, value: &Option<String>, name: &str, to: &mut *const c_char) -> Result<()> {
        if let Some(value) = value {
            let c = CString::new(value.as_str()).map_err(|_| error("InvalidArgument", format!("{name} contains a NUL character")))?;
            *to = c.as_ptr();
            self.0.push(c);
        }
        Ok(())
    }
}

fn set<T: Copy>(to: &mut T, value: Option<T>) {
    if let Some(v) = value {
        *to = v;
    }
}

/// `buildFamily`, at a fixed address: refuses a call that is no stream, and a model that does not take the extension.
fn build_family(model: &NativeModel, family: &FamilyExtension, slot: Slot) -> Result<Box<ffi::ParakeetBufferedStreamExt>> {
    let f = &model.lib.f;
    if slot != Slot::Stream {
        return Err(error("InvalidArgument", "family \"parakeet_buffered\" is a stream extension, not valid for a run call"));
    }
    // SAFETY: the model is alive.
    if !unsafe { (f.model_accepts_ext_kind)(model.ptr, slot.raw(), family.ext_kind()) } {
        return Err(error("UnsupportedRequest", "this model does not accept the \"parakeet_buffered\" stream extension"));
    }
    let FamilyExtension::ParakeetBuffered { left_ms, chunk_ms, right_ms } = family;
    let mut e = Box::new(init(f.parakeet_buffered_stream_ext_init));
    set(&mut e.left_ms, *left_ms);
    set(&mut e.chunk_ms, *chunk_ms);
    set(&mut e.right_ms, *right_ms);
    Ok(e)
}

/// A call's parameters with all they point at; the pointers survive a move.
pub(crate) struct Params {
    pub run: ffi::RunParams,
    /// For `stream_begin` only.
    pub stream: Option<ffi::StreamParams>,
    _strings: Strings,
    _family: Option<Box<ffi::ParakeetBufferedStreamExt>>,
}
// SAFETY: every pointer inside leads to memory this value owns.
unsafe impl Send for Params {}

impl Params {
    /// For `run` or for `stream`, whose differences the package fixes: a stream takes no
    /// draft count, and only a stream takes an extension, in its own struct.
    pub fn new(model: &NativeModel, o: &TranscribeOptions, slot: Slot) -> Result<Self> {
        let lib: &Lib = model.lib;
        let mut p = init(lib.f.run_params_init);
        let mut strings = Strings::default();
        p.task = o.task.unwrap_or(Task::Transcribe).raw();
        p.timestamps = o.timestamps.unwrap_or(TimestampKind::Auto).raw();
        p.pnc = o.pnc.unwrap_or(Mode::Default).raw();
        p.itn = o.itn.unwrap_or(Mode::Default).raw();
        p.diarize = o.diarize.unwrap_or(Mode::Default).raw();
        p.transcript_style = o.transcript_style.unwrap_or(TranscriptStyle::Default).raw();
        strings.add(&o.language, "language", &mut p.language)?;
        strings.add(&o.target_language, "targetLanguage", &mut p.target_language)?;
        set(&mut p.keep_special_tags, o.keep_special_tags);
        set(&mut p.spec_k_drafts, if slot == Slot::Stream { Some(-1) } else { o.spec_k_drafts });
        let family = o.family.as_ref().map(|f| build_family(model, f, slot)).transpose()?;
        let stream = match slot {
            Slot::Run => None,
            Slot::Stream => {
                let mut s = init(lib.f.stream_params_init);
                set(&mut s.commit_policy, o.commit_policy.map(|c| c.raw()));
                set(&mut s.stable_prefix_agreement_n, o.stable_prefix_agreement_n);
                s.family = family.as_deref().map_or(ptr::null(), |f| ptr::from_ref(f).cast());
                Some(s)
            }
        };
        Ok(Self { run: p, stream, _strings: strings, _family: family })
    }
}

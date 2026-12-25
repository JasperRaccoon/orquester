//! Family extensions and the run parameters as C structs, with what they point at.
use crate::errors::error;
use crate::ffi::{self, Lib, init};
use crate::native::NativeModel;
use crate::types::{FamilyExtension, Mode, Task, TimestampKind, TranscribeOptions, TranscriptStyle};
use rt_core::Result;
use std::ffi::{CString, c_char, c_void};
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
    fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Stream => "stream",
        }
    }
}
impl FamilyExtension {
    pub(crate) fn slot(&self) -> Slot {
        match self {
            Self::Whisper(_) => Slot::Run,
            _ => Slot::Stream,
        }
    }
    /// `TRANSCRIBE_EXT_KIND_*`.
    pub(crate) fn ext_kind(&self) -> u32 {
        match self {
            Self::Whisper(_) => 1314015319,
            Self::Moonshine { .. } => 1414746957,
            Self::Parakeet { .. } => 1414744912,
            Self::ParakeetBuffered { .. } => 1396853584,
            Self::Voxtral { .. } => 1414746710,
        }
    }
    /// Its `kind` in JavaScript.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Whisper(_) => "whisper",
            Self::Moonshine { .. } => "moonshine",
            Self::Parakeet { .. } => "parakeet",
            Self::ParakeetBuffered { .. } => "parakeet_buffered",
            Self::Voxtral { .. } => "voxtral",
        }
    }
}

/// Keeps strings alive for the pointers handed to C.
#[derive(Default)]
struct Strings(Vec<CString>);
impl Strings {
    fn add(&mut self, value: &str, name: &str) -> Result<*const c_char> {
        let c = CString::new(value).map_err(|_| error("InvalidArgument", format!("{name} contains a NUL character")))?;
        let ptr = c.as_ptr();
        self.0.push(c);
        Ok(ptr)
    }
    fn add_optional(&mut self, value: &Option<String>, name: &str, to: &mut *const c_char) -> Result<()> {
        if let Some(v) = value {
            *to = self.add(v, name)?;
        }
        Ok(())
    }
}

/// An extension struct at a fixed address.
enum Ext {
    Whisper(Box<ffi::WhisperRunExt>),
    Moonshine(Box<ffi::MoonshineStreamExt>),
    Parakeet(Box<ffi::ParakeetStreamExt>),
    ParakeetBuffered(Box<ffi::ParakeetBufferedStreamExt>),
    Voxtral(Box<ffi::VoxtralStreamExt>),
}
impl Ext {
    fn as_ptr(&self) -> *const c_void {
        match self {
            Self::Whisper(e) => ptr::from_ref(&**e).cast(),
            Self::Moonshine(e) => ptr::from_ref(&**e).cast(),
            Self::Parakeet(e) => ptr::from_ref(&**e).cast(),
            Self::ParakeetBuffered(e) => ptr::from_ref(&**e).cast(),
            Self::Voxtral(e) => ptr::from_ref(&**e).cast(),
        }
    }
}
fn set<T: Copy>(to: &mut T, value: Option<T>) {
    if let Some(v) = value {
        *to = v;
    }
}

/// `buildFamily`: refuses an extension of the other slot, and one the model does not take.
fn build_family(model: &NativeModel, family: &FamilyExtension, slot: Slot, strings: &mut Strings) -> Result<Ext> {
    let (kind, own, f) = (family.kind(), family.slot(), &model.lib.f);
    if own != slot {
        let text = format!("family \"{kind}\" is a {} extension, not valid for a {} call", own.as_str(), slot.as_str());
        return Err(error("InvalidArgument", text));
    }
    // SAFETY: the model is alive.
    if !unsafe { (f.model_accepts_ext_kind)(model.ptr, own.raw(), family.ext_kind()) } {
        return Err(error("UnsupportedRequest", format!("this model does not accept the \"{kind}\" {} extension", own.as_str())));
    }
    Ok(match family {
        FamilyExtension::Whisper(o) => {
            let mut e = Box::new(init(f.whisper_run_ext_init));
            strings.add_optional(&o.initial_prompt, "initialPrompt", &mut e.initial_prompt)?;
            set(&mut e.condition_on_prev_tokens, o.condition_on_prev_tokens);
            set(&mut e.temperature, o.temperature);
            set(&mut e.temperature_inc, o.temperature_inc);
            set(&mut e.compression_ratio_thold, o.compression_ratio_thold);
            set(&mut e.logprob_thold, o.logprob_thold);
            set(&mut e.no_speech_thold, o.no_speech_thold);
            set(&mut e.max_prev_context_tokens, o.max_prev_context_tokens);
            set(&mut e.seed, o.seed);
            set(&mut e.max_initial_timestamp, o.max_initial_timestamp);
            Ext::Whisper(e)
        }
        FamilyExtension::Moonshine { min_decode_interval_ms } => {
            let mut e = Box::new(init(f.moonshine_stream_ext_init));
            set(&mut e.min_decode_interval_ms, *min_decode_interval_ms);
            Ext::Moonshine(e)
        }
        FamilyExtension::Parakeet { att_context_right } => {
            let mut e = Box::new(init(f.parakeet_stream_ext_init));
            set(&mut e.att_context_right, *att_context_right);
            Ext::Parakeet(e)
        }
        FamilyExtension::ParakeetBuffered { left_ms, chunk_ms, right_ms } => {
            let mut e = Box::new(init(f.parakeet_buffered_stream_ext_init));
            set(&mut e.left_ms, *left_ms);
            set(&mut e.chunk_ms, *chunk_ms);
            set(&mut e.right_ms, *right_ms);
            Ext::ParakeetBuffered(e)
        }
        FamilyExtension::Voxtral { num_delay_tokens, min_decode_interval_ms } => {
            let mut e = Box::new(init(f.voxtral_stream_ext_init));
            set(&mut e.num_delay_tokens, *num_delay_tokens);
            set(&mut e.min_decode_interval_ms, *min_decode_interval_ms);
            Ext::Voxtral(e)
        }
    })
}

/// A call's parameters with all they point at; the pointers survive a move.
pub(crate) struct Params {
    pub run: ffi::RunParams,
    /// For `stream_begin` only.
    pub stream: Option<ffi::StreamParams>,
    _strings: Strings,
    _terms: Vec<*const c_char>,
    _family: Option<Ext>,
}
// SAFETY: every pointer inside leads to memory this value owns.
unsafe impl Send for Params {}

impl Params {
    /// For `run` or for `stream`, whose differences the package fixes: a stream takes no prefix, no
    /// draft count, and its extension goes in the stream's own struct.
    pub fn new(model: &NativeModel, o: &TranscribeOptions, slot: Slot) -> Result<Self> {
        let lib: &Lib = model.lib;
        let mut p = init(lib.f.run_params_init);
        let (mut strings, mut terms) = (Strings::default(), Vec::new());
        p.task = o.task.unwrap_or(Task::Transcribe).raw();
        p.timestamps = o.timestamps.unwrap_or(TimestampKind::Auto).raw();
        p.pnc = o.pnc.unwrap_or(Mode::Default).raw();
        p.itn = o.itn.unwrap_or(Mode::Default).raw();
        p.diarize = o.diarize.unwrap_or(Mode::Default).raw();
        p.transcript_style = o.transcript_style.unwrap_or(TranscriptStyle::Default).raw();
        strings.add_optional(&o.language, "language", &mut p.language)?;
        strings.add_optional(&o.target_language, "targetLanguage", &mut p.target_language)?;
        set(&mut p.keep_special_tags, o.keep_special_tags);
        set(&mut p.spec_k_drafts, if slot == Slot::Stream { Some(-1) } else { o.spec_k_drafts });
        for term in &o.vocabulary {
            terms.push(strings.add(term, "vocabulary")?);
        }
        if !terms.is_empty() {
            p.vocabulary = terms.as_ptr();
            p.n_vocabulary = terms.len() as i32;
        }
        strings.add_optional(&o.prompt, "prompt", &mut p.prompt)?;
        if slot == Slot::Run {
            strings.add_optional(&o.prefix, "prefix", &mut p.prefix)?;
        }
        let family = o.family.as_ref().map(|f| build_family(model, f, slot, &mut strings)).transpose()?;
        let family_ptr = family.as_ref().map_or(ptr::null(), Ext::as_ptr);
        let stream = match slot {
            Slot::Run => {
                p.family = family_ptr;
                None
            }
            Slot::Stream => {
                let mut s = init(lib.f.stream_params_init);
                set(&mut s.commit_policy, o.commit_policy.map(|c| c.raw()));
                set(&mut s.stable_prefix_agreement_n, o.stable_prefix_agreement_n);
                s.family = family_ptr;
                Some(s)
            }
        };
        Ok(Self { run: p, stream, _strings: strings, _terms: terms, _family: family })
    }
}

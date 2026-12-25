//! The C API of `libtranscribe` 0.6.0 (`transcribe.h`), as far as the binding uses it.
use crate::errors::{self, ERR_BAD_STRUCT_SIZE};
use rt_core::{Error, Result};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;

/// `PUBLIC_HEADER_HASH`: the header these declarations were written from.
pub(crate) const PUBLIC_HEADER_HASH: &str = "bbf5386cbd965136";
/// The version of the npm package, which the library must match.
pub(crate) const OUR_VERSION: &str = "0.6.0";

pub(crate) type Ptr = *mut c_void;
type Str = *const c_char;

/// A struct's layout here, compared with the header's in a test and with the library's when loading.
pub(crate) struct Layout {
    pub name: &'static str,
    /// Its `transcribe_abi_struct` id; the family extensions have none.
    pub id: Option<c_int>,
    pub size: usize,
    pub align: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    pub offsets: &'static [(&'static str, usize)],
}
macro_rules! structs {
    ($($rust:ident $name:literal $id:expr, { $($field:ident: $ty:ty,)* })*) => {
        $(#[repr(C)] #[derive(Clone, Copy)] pub(crate) struct $rust { $(pub $field: $ty,)* })*
        pub(crate) const LAYOUTS: &[Layout] = &[$(Layout {
            name: $name, id: $id, size: size_of::<$rust>(), align: align_of::<$rust>(),
            offsets: &[$((stringify!($field), std::mem::offset_of!($rust, $field)),)*],
        },)*];
    };
}
structs! {
    Ext "transcribe_ext" Some(12), { size: u64, kind: u32, }
    DeviceInfo "transcribe_device_info" Some(13), {
        struct_size: u64, name: Str, description: Str, kind: Str, device_id: Str, memory_total: u64, memory_free: u64, device_type: c_int, device_uuid: Str,
    }
    ModelLoadParams "transcribe_model_load_params" Some(0), { struct_size: u64, backend: c_int, device: Ptr, no_mmap: bool, metadata_only: bool, }
    SessionParams "transcribe_session_params" Some(1), { struct_size: u64, n_threads: c_int, kv_type: c_int, n_ctx: i32, }
    RunParams "transcribe_run_params" Some(2), {
        struct_size: u64, task: c_int, timestamps: c_int, pnc: c_int, itn: c_int, diarize: c_int, language: Str, target_language: Str, keep_special_tags: bool,
        family: *const c_void, spec_k_drafts: i32, vocabulary: *const Str, n_vocabulary: i32, prompt: Str, prefix: Str, transcript_style: c_int,
    }
    Capabilities "transcribe_capabilities" Some(4), {
        struct_size: u64, native_sample_rate: i32, n_languages: c_int, languages: *const Str, max_timestamp_kind: c_int, supports_language_detect: bool,
        supports_translate: bool, supports_streaming: bool, supports_spec_decode: bool, max_audio_ms: i64, n_translate_target_languages: c_int,
        translate_target_languages: *const Str,
    }
    SessionLimits "transcribe_session_limits" Some(11), { struct_size: u64, effective_n_ctx: i32, effective_max_audio_ms: i64, max_kv_bytes: i64, }
    StreamParams "transcribe_stream_params" Some(3), { struct_size: u64, family: *const c_void, commit_policy: c_int, stable_prefix_agreement_n: u32, }
    StreamUpdate "transcribe_stream_update" Some(9), {
        struct_size: u64, result_changed: bool, is_final: bool, revision: i32, input_received_ms: i64, audio_committed_ms: i64, buffered_ms: i64,
        committed_changed: bool, tentative_changed: bool,
    }
    StreamText "transcribe_stream_text" Some(10), {
        struct_size: u64, full_text: Str, full_text_bytes: u64, committed_text: Str, committed_text_bytes: u64, tentative_text: Str, tentative_text_bytes: u64,
        raw_tentative_start_bytes: u64,
    }
    Timings "transcribe_timings" Some(5), { struct_size: u64, load_ms: f32, mel_ms: f32, encode_ms: f32, decode_ms: f32, }
    Segment "transcribe_segment" Some(6), {
        struct_size: u64, t0_ms: i64, t1_ms: i64, first_word: c_int, n_words: c_int, first_token: c_int, n_tokens: c_int, text: Str, speaker_id: i32,
    }
    Word "transcribe_word" Some(7), { struct_size: u64, t0_ms: i64, t1_ms: i64, seg_index: c_int, first_token: c_int, n_tokens: c_int, text: Str, }
    Token "transcribe_token" Some(8), { struct_size: u64, id: c_int, p: f32, t0_ms: i64, t1_ms: i64, seg_index: c_int, word_index: c_int, text: Str, }
    SpeakerSegment "transcribe_speaker_segment" Some(14), { struct_size: u64, t0_ms: i64, t1_ms: i64, speaker_id: i32, p: f32, }
    MoonshineStreamExt "transcribe_moonshine_streaming_stream_ext" None, { ext: Ext, min_decode_interval_ms: i32, }
    ParakeetStreamExt "transcribe_parakeet_stream_ext" None, { ext: Ext, att_context_right: i32, }
    ParakeetBufferedStreamExt "transcribe_parakeet_buffered_stream_ext" None, { ext: Ext, left_ms: i32, chunk_ms: i32, right_ms: i32, }
    VoxtralStreamExt "transcribe_voxtral_realtime_stream_ext" None, { ext: Ext, num_delay_tokens: i32, min_decode_interval_ms: i32, }
    WhisperRunExt "transcribe_whisper_run_ext" None, {
        ext: Ext, initial_prompt: Str, prompt_tokens: *const i32, n_prompt_tokens: usize, prompt_condition: c_int, condition_on_prev_tokens: bool,
        max_prev_context_tokens: i32, temperature: f32, temperature_inc: f32, compression_ratio_thold: f32, logprob_thold: f32, no_speech_thold: f32,
        seed: u32, max_initial_timestamp: f32,
    }
    VadInfo "transcribe_vad_info" Some(24), { struct_size: u64, sample_rate: i32, frame_samples: i32, }
    VadSessionParams "transcribe_vad_session_params" Some(25), { struct_size: u64, n_threads: i32, }
    VadParams "transcribe_vad_params" Some(26), {
        struct_size: u64, threshold: f64, neg_threshold: f64, min_speech_ms: i32, min_silence_ms: i32, speech_pad_ms: i32, max_speech_ms: i32,
    }
    VadResult "transcribe_vad_result" Some(27), { struct_size: u64, n_probs: i32, first_frame: i64, n_segments: i32, }
    VadSegment "transcribe_vad_segment" Some(28), { struct_size: u64, start_sample: i64, end_sample: i64, }
}

pub(crate) type AbortCallback = Option<unsafe extern "C" fn(Ptr) -> bool>;
type LogCallback = Option<unsafe extern "C" fn(c_int, Str, Ptr)>;
pub(crate) type SetAbort = unsafe extern "C" fn(Ptr, AbortCallback, Ptr);

macro_rules! functions {
    ($($field:ident = $symbol:literal ($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        pub(crate) struct Functions { $(pub $field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)* }
        impl Functions {
            fn load(lib: &libloading::Library) -> Result<Self, libloading::Error> {
                // SAFETY: the signatures are the header's (`PUBLIC_HEADER_HASH`), and the library is never unloaded.
                unsafe { Ok(Self { $($field: *lib.get(concat!("transcribe_", $symbol, "\0").as_bytes())?,)* }) }
            }
        }
    };
}
functions! {
    version = "version" () -> Str;
    status_string = "status_string" (c_int) -> Str;
    abi_struct_size = "abi_struct_size" (c_int) -> usize;
    abi_struct_align = "abi_struct_align" (c_int) -> usize;
    init_backends = "init_backends" (Str) -> c_int;
    init_backends_default = "init_backends_default" () -> c_int;
    device_count = "device_count" () -> c_int;
    device_info_init = "device_info_init" (*mut DeviceInfo);
    device_get_info = "device_get_info" (Ptr, *mut DeviceInfo) -> c_int;
    log_set = "log_set" (LogCallback, Ptr);
    model_load_params_init = "model_load_params_init" (*mut ModelLoadParams);
    model_load_file = "model_load_file" (Str, *const ModelLoadParams, *mut Ptr) -> c_int;
    model_free = "model_free" (Ptr);
    model_arch = "model_arch_string" (Ptr) -> Str;
    model_variant = "model_variant_string" (Ptr) -> Str;
    model_backend = "model_backend" (Ptr) -> Str;
    model_device = "model_device" (Ptr) -> Ptr;
    model_supports = "model_supports" (Ptr, c_int) -> bool;
    model_roles = "model_roles" (Ptr) -> u32;
    model_accepts_ext_kind = "model_accepts_ext_kind" (Ptr, c_int, u32) -> bool;
    capabilities_init = "capabilities_init" (*mut Capabilities);
    model_get_capabilities = "model_get_capabilities" (Ptr, *mut Capabilities) -> c_int;
    session_params_init = "session_params_init" (*mut SessionParams);
    session_init = "session_init" (Ptr, *const SessionParams, *mut Ptr) -> c_int;
    session_free = "session_free" (Ptr);
    session_limits_init = "session_limits_init" (*mut SessionLimits);
    session_get_limits = "session_get_limits" (Ptr, *mut SessionLimits) -> c_int;
    set_abort_callback = "set_abort_callback" (Ptr, AbortCallback, Ptr);
    was_aborted = "was_aborted" (Ptr) -> bool;
    was_truncated = "was_truncated" (Ptr) -> bool;
    run_params_init = "run_params_init" (*mut RunParams);
    run = "run" (Ptr, *const f32, c_int, *const RunParams) -> c_int;
    full_text = "full_text" (Ptr) -> Str;
    raw_text = "raw_text" (Ptr) -> Str;
    detected_language = "detected_language" (Ptr) -> Str;
    returned_timestamp_kind = "returned_timestamp_kind" (Ptr) -> c_int;
    n_segments = "n_segments" (Ptr) -> c_int;
    n_words = "n_words" (Ptr) -> c_int;
    n_tokens = "n_tokens" (Ptr) -> c_int;
    n_speaker_segments = "n_speaker_segments" (Ptr) -> c_int;
    segment_init = "segment_init" (*mut Segment);
    word_init = "word_init" (*mut Word);
    token_init = "token_init" (*mut Token);
    speaker_segment_init = "speaker_segment_init" (*mut SpeakerSegment);
    get_segment = "get_segment" (Ptr, c_int, *mut Segment) -> c_int;
    get_word = "get_word" (Ptr, c_int, *mut Word) -> c_int;
    get_token = "get_token" (Ptr, c_int, *mut Token) -> c_int;
    get_speaker_segment = "get_speaker_segment" (Ptr, c_int, *mut SpeakerSegment) -> c_int;
    timings_init = "timings_init" (*mut Timings);
    get_timings = "get_timings" (Ptr, *mut Timings) -> c_int;
    whisper_run_ext_init = "whisper_run_ext_init" (*mut WhisperRunExt);
    moonshine_stream_ext_init = "moonshine_streaming_stream_ext_init" (*mut MoonshineStreamExt);
    parakeet_stream_ext_init = "parakeet_stream_ext_init" (*mut ParakeetStreamExt);
    parakeet_buffered_stream_ext_init = "parakeet_buffered_stream_ext_init" (*mut ParakeetBufferedStreamExt);
    voxtral_stream_ext_init = "voxtral_realtime_stream_ext_init" (*mut VoxtralStreamExt);
    stream_params_init = "stream_params_init" (*mut StreamParams);
    stream_update_init = "stream_update_init" (*mut StreamUpdate);
    stream_text_init = "stream_text_init" (*mut StreamText);
    stream_begin = "stream_begin" (Ptr, *const RunParams, *const StreamParams) -> c_int;
    stream_feed = "stream_feed" (Ptr, *const f32, c_int, *mut StreamUpdate) -> c_int;
    stream_finalize = "stream_finalize" (Ptr, *mut StreamUpdate) -> c_int;
    stream_get_text = "stream_get_text" (Ptr, *mut StreamText) -> c_int;
    stream_reset = "stream_reset" (Ptr);
    stream_get_state = "stream_get_state" (Ptr) -> c_int;
    stream_revision = "stream_revision" (Ptr) -> c_int;
    stream_last_status = "stream_last_status" (Ptr) -> c_int;
    vad_info_init = "vad_info_init" (*mut VadInfo);
    vad_get_info = "vad_get_info" (Ptr, *mut VadInfo) -> c_int;
    vad_session_params_init = "vad_session_params_init" (*mut VadSessionParams);
    vad_session_init = "vad_session_init" (Ptr, *const VadSessionParams, *mut Ptr) -> c_int;
    vad_session_free = "vad_session_free" (Ptr);
    vad_set_abort_callback = "vad_set_abort_callback" (Ptr, AbortCallback, Ptr);
    vad_params_init = "vad_params_init" (*mut VadParams);
    vad_run = "vad_run" (Ptr, *const f32, c_int, *const VadParams) -> c_int;
    vad_stream_feed = "vad_stream_feed" (Ptr, *const f32, c_int) -> c_int;
    vad_stream_flush = "vad_stream_flush" (Ptr) -> c_int;
    vad_stream_reset = "vad_stream_reset" (Ptr);
    vad_result_init = "vad_result_init" (*mut VadResult);
    vad_get_result = "vad_get_result" (Ptr, *mut VadResult) -> c_int;
    vad_probs = "vad_probs" (Ptr) -> *const f32;
    vad_segment_init = "vad_segment_init" (*mut VadSegment);
    vad_get_segment = "vad_get_segment" (Ptr, c_int, *mut VadSegment) -> c_int;
    vad_get_timings = "vad_get_timings" (Ptr, *mut Timings) -> c_int;
}

/// The loaded library; `Send + Sync` since it is only function pointers.
pub(crate) struct Lib {
    pub f: Functions,
}
impl Lib {
    /// `loadLibrary` from the `dlopen` on: binds, checks the ABI and version, silences the log.
    pub fn open(path: &Path) -> Result<Self> {
        let failed = |e: libloading::Error| Error::new(format!("Failed to load shared library: {e}"));
        // SAFETY: the file is libtranscribe by contract; its initialisers have no preconditions.
        let library = unsafe { libloading::Library::new(path) }.map_err(failed)?;
        let f = Functions::load(&library).map_err(failed)?;
        // Kept for the process's life: worker threads of the library may still run at any time.
        std::mem::forget(library);
        let lib = Self { f };
        lib.verify_layouts()?;
        // SAFETY: no preconditions; the string is static.
        let native = string(unsafe { (lib.f.version)() });
        if base_version(&native) != OUR_VERSION {
            let text = format!("native library is version {native} but this binding is {OUR_VERSION} (pre-1.0 requires an exact base-version match)");
            return Err(errors::error("VersionMismatch", text));
        }
        unsafe extern "C" fn quiet(_: c_int, _: Str, _: Ptr) {}
        // Without a callback the library writes to stderr; the package always installs one, before any backend starts.
        // SAFETY: the callback is static and takes no data.
        unsafe { (lib.f.log_set)(Some(quiet), std::ptr::null_mut()) };
        Ok(lib)
    }
    fn verify_layouts(&self) -> Result<()> {
        let mut wrong = Vec::new();
        for l in LAYOUTS {
            let Some(id) = l.id else { continue };
            // SAFETY: no preconditions; an unknown id gives 0.
            let (size, align) = unsafe { ((self.f.abi_struct_size)(id), (self.f.abi_struct_align)(id)) };
            if size == 0 {
                wrong.push(format!("{}: native size 0 (loaded library is older than this binding)", l.name));
                continue;
            }
            if l.size != size {
                wrong.push(format!("{}: size {} != native {size}", l.name, l.size));
            }
            if l.align != align {
                wrong.push(format!("{}: align {} != native {align}", l.name, l.align));
            }
        }
        if wrong.is_empty() {
            return Ok(());
        }
        let text = "transcribe_cpp ABI layout check failed — this is a version/build skew between the binding and the native library:\n  ";
        Err(errors::with_status("AbiError", format!("{text}{}", wrong.join("\n  ")), ERR_BAD_STRUCT_SIZE, None))
    }
    /// The mapped error unless the status is OK.
    pub fn check(&self, status: c_int, context: &str) -> Result<()> {
        match status {
            errors::OK => Ok(()),
            _ => Err(self.error(status, context)),
        }
    }
    pub fn error(&self, status: c_int, context: &str) -> Error {
        errors::for_status(status, &self.status_string(status), context)
    }
    pub fn status_string(&self, status: c_int) -> String {
        // SAFETY: any number is accepted; the string is static.
        string(unsafe { (self.f.status_string)(status) })
    }
}

/// A params or result struct with the library's defaults (and `struct_size`) filled in.
pub(crate) fn init<T: Copy>(f: unsafe extern "C" fn(*mut T)) -> T {
    // SAFETY: every struct of `structs!` is numbers, bools and nullable pointers, for which zeros are
    // valid, and its `_init` only writes it.
    unsafe {
        let mut value = std::mem::zeroed();
        f(&mut value);
        value
    }
}

/// Copies a C string of the library's; `""` for null.
pub(crate) fn string(s: Str) -> String {
    optional(s).unwrap_or_default()
}
pub(crate) fn optional(s: Str) -> Option<String> {
    // SAFETY: the library returns null or a NUL-terminated string that lives until the next call on the
    // same object, and callers copy before making one.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}
/// Copies `n` C strings.
pub(crate) fn strings(list: *const Str, n: c_int) -> Vec<String> {
    let n = usize::try_from(n).unwrap_or(0);
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: the library reports `n` pointers at `list`.
    unsafe { std::slice::from_raw_parts(list, n) }.iter().map(|s| string(*s)).collect()
}

/// The leading `1.2.3` of a version.
pub(crate) fn base_version(v: &str) -> &str {
    let v = v.trim();
    let mut end = 0;
    for part in v.split('.') {
        let digits = part.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            break;
        }
        end += digits + usize::from(end > 0);
        if digits < part.len() {
            break;
        }
    }
    if end == 0 { v } else { &v[..end] }
}

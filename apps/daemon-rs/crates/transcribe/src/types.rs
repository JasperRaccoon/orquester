//! The binding's value types (`types.d.ts`).
use rt_core::abort::AbortSignal;

/// Declares a string union as an enum, with each value's number in the C API.
macro_rules! unions {
    ($($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $text:literal, $value:literal;)* })*) => { $(
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vdoc])* $variant,)* }
        impl $name {
            /// The JavaScript value.
            pub fn as_str(self) -> &'static str { match self { $(Self::$variant => $text,)* } }
            #[allow(dead_code)]
            pub(crate) fn raw(self) -> i32 { match self { $(Self::$variant => $value,)* } }
            #[allow(dead_code)]
            pub(crate) fn from_raw(raw: i32) -> Option<Self> { match raw { $($value => Some(Self::$variant),)* _ => None } }
            #[allow(dead_code)]
            pub(crate) const ALL: &'static [Self] = &[$(Self::$variant),*];
        }
    )* };
}
unions! {
    /// The compute backend asked for.
    Backend { Auto = "auto", 0; Cpu = "cpu", 1; Metal = "metal", 2; Vulkan = "vulkan", 3; CpuAccel = "cpu_accel", 4; Cuda = "cuda", 5; Rocm = "rocm", 6; }
    KvType { Auto = "auto", 0; F32 = "f32", 1; F16 = "f16", 2; }
    /// `Instruct`: `prompt` replaces the task instruction and the output is free text.
    Task { Transcribe = "transcribe", 0; Translate = "translate", 1; Instruct = "instruct", 2; }
    TimestampKind { None = "none", 0; Auto = "auto", 1; Segment = "segment", 2; Word = "word", 3; Token = "token", 4; }
    /// A control left to the model's default, or forced (`Pnc`, `Itn`, `Diarize`).
    Mode { Default = "default", 0; Off = "off", 1; On = "on", 2; }
    TranscriptStyle { Default = "default", 0; Verbatim = "verbatim", 1; Clean = "clean", 2; }
    /// What `model.supports` asks about.
    Feature {
        InitialPrompt = "initial_prompt", 0; TemperatureFallback = "temperature_fallback", 1; LongForm = "long_form", 2; Cancellation = "cancellation", 3;
        Pnc = "pnc", 4; Itn = "itn", 5; Diarization = "diarization", 6; Vocabulary = "vocabulary", 7; ContextPrompt = "context_prompt", 8;
        Instruct = "instruct", 9; TranscriptPrefix = "transcript_prefix", 10; TranscriptStyle = "transcript_style", 11;
    }
    /// What a model serves (the numbers are bits).
    Role { Asr = "asr", 1; Diarize = "diarize", 2; Langid = "langid", 4; Vad = "vad", 8; Turn = "turn", 16; }
    /// `Unknown` is a kind of device newer than this binding.
    DeviceType { Cpu = "cpu", 0; Gpu = "gpu", 1; Igpu = "igpu", 2; Accel = "accel", 3; Unknown = "unknown", -1; }
    CommitPolicy { Auto = "auto", 0; OnFinalize = "on_finalize", 1; StablePrefix = "stable_prefix", 2; }
    StreamState { Idle = "idle", 0; Active = "active", 1; Finished = "finished", 2; Failed = "failed", 3; }
}

/// `TranscribeModel.load`'s options.
#[derive(Clone, Debug, Default)]
pub struct ModelOptions {
    /// `None` is `Backend::Auto`.
    pub backend: Option<Backend>,
    /// Copy the weights instead of mapping the file.
    pub no_mmap: bool,
    /// Read only the header: the getters answer, opening a session fails with `InvalidArgument`.
    pub metadata_only: bool,
}
/// `model.createSession`'s options; `None` keeps the library's default.
#[derive(Clone, Debug, Default)]
pub struct SessionOptions {
    pub n_threads: Option<i32>,
    pub kv_type: Option<KvType>,
    pub n_ctx: Option<i32>,
}
/// `model.createVadSession`'s options.
#[derive(Clone, Debug, Default)]
pub struct VadSessionOptions {
    pub n_threads: Option<i32>,
}

/// The options `run` and `stream` share; `None` keeps the package's default.
#[derive(Clone, Debug, Default)]
pub struct TranscribeOptions {
    pub task: Option<Task>,
    pub language: Option<String>,
    pub target_language: Option<String>,
    /// Default `Auto`, the richest the model supports.
    pub timestamps: Option<TimestampKind>,
    pub pnc: Option<Mode>,
    pub itn: Option<Mode>,
    pub diarize: Option<Mode>,
    pub transcript_style: Option<TranscriptStyle>,
    pub keep_special_tags: Option<bool>,
    pub vocabulary: Vec<String>,
    pub prompt: Option<String>,
    /// `run` only.
    pub prefix: Option<String>,
    /// `run` only: speculative draft count, -1 for the family's default.
    pub spec_k_drafts: Option<i32>,
    /// `run` only: cancels it cooperatively, as an `Aborted` error.
    pub signal: Option<AbortSignal>,
    /// A run-slot extension for `run`, a stream-slot one for `stream`.
    pub family: Option<FamilyExtension>,
    /// `stream` only.
    pub commit_policy: Option<CommitPolicy>,
    /// `stream` only.
    pub stable_prefix_agreement_n: Option<u32>,
}

/// Options of one model family; `None` keeps the family's default.
#[derive(Clone, Debug, PartialEq)]
pub enum FamilyExtension {
    Whisper(WhisperRunOptions),
    Moonshine { min_decode_interval_ms: Option<i32> },
    Parakeet { att_context_right: Option<i32> },
    ParakeetBuffered { left_ms: Option<i32>, chunk_ms: Option<i32>, right_ms: Option<i32> },
    Voxtral { num_delay_tokens: Option<i32>, min_decode_interval_ms: Option<i32> },
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WhisperRunOptions {
    pub initial_prompt: Option<String>,
    pub condition_on_prev_tokens: Option<bool>,
    pub temperature: Option<f32>,
    pub temperature_inc: Option<f32>,
    pub compression_ratio_thold: Option<f32>,
    pub logprob_thold: Option<f32>,
    pub no_speech_thold: Option<f32>,
    pub max_prev_context_tokens: Option<i32>,
    pub seed: Option<u32>,
    pub max_initial_timestamp: Option<f32>,
}

/// `model.capabilities`.
#[derive(Clone, Debug, PartialEq)]
pub struct Capabilities {
    pub native_sample_rate: i32,
    pub languages: Vec<String>,
    pub translate_target_languages: Vec<String>,
    pub max_timestamp_kind: TimestampKind,
    pub supports_language_detect: bool,
    pub supports_translate: bool,
    pub supports_streaming: bool,
    pub supports_spec_decode: bool,
    pub max_audio_ms: i64,
}
/// `model.device`.
#[derive(Clone, Debug, PartialEq)]
pub struct BackendInfo {
    pub name: String,
    pub description: String,
    pub kind: String,
    pub device_type: DeviceType,
    pub device_id: Option<String>,
    pub device_uuid: Option<String>,
    /// Bytes, 0 when not reported.
    pub memory_total: u64,
    /// Bytes at the time of the call.
    pub memory_free: u64,
}
/// `session.limits`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionLimits {
    pub effective_n_ctx: i32,
    pub effective_max_audio_ms: i64,
    pub max_kv_bytes: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub text: String,
    pub t0_ms: i64,
    pub t1_ms: i64,
    pub first_word: i32,
    pub n_words: i32,
    pub first_token: i32,
    pub n_tokens: i32,
    /// From 1; 0 is no attribution.
    pub speaker_id: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct SpeakerSegment {
    pub t0_ms: i64,
    pub t1_ms: i64,
    pub speaker_id: i32,
    /// NaN when the family has no confidence.
    pub p: f64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub t0_ms: i64,
    pub t1_ms: i64,
    pub seg_index: i32,
    pub first_token: i32,
    pub n_tokens: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub text: String,
    pub id: i32,
    pub p: f64,
    pub t0_ms: i64,
    pub t1_ms: i64,
    pub seg_index: i32,
    pub word_index: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Timings {
    pub load_ms: f64,
    pub mel_ms: f64,
    pub encode_ms: f64,
    pub decode_ms: f64,
}
/// `stream.snapshot`, and the transcript part of a run's result.
#[derive(Clone, Debug, PartialEq)]
pub struct Transcript {
    pub text: String,
    /// The decoder's output before the family's clean-up.
    pub raw_text: String,
    /// Detected by the model; empty when none was.
    pub language: String,
    pub timestamp_kind: TimestampKind,
    pub segments: Vec<Segment>,
    pub speaker_segments: Vec<SpeakerSegment>,
    pub words: Vec<Word>,
    pub tokens: Vec<Token>,
    pub timings: Timings,
}
/// What `run` resolves to; the transcript's fields read through (`result.text`).
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptionResult {
    pub transcript: Transcript,
    pub aborted: bool,
    pub truncated: bool,
}
impl std::ops::Deref for TranscriptionResult {
    type Target = Transcript;
    fn deref(&self) -> &Transcript {
        &self.transcript
    }
}

/// What `feed` and `finalize` resolve to.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamUpdate {
    pub result_changed: bool,
    pub is_final: bool,
    pub revision: i32,
    pub input_received_ms: i64,
    pub audio_committed_ms: i64,
    pub buffered_ms: i64,
    pub committed_changed: bool,
    pub tentative_changed: bool,
}
/// `stream.text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamText {
    pub full: String,
    /// The stable, append-only prefix.
    pub committed: String,
    /// The rest, which may still change.
    pub tentative: String,
}

/// `model.vadInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VadInfo {
    pub sample_rate: i32,
    /// Samples per probability.
    pub frame_samples: i32,
}
/// `vad.run`'s options; `None` keeps Silero's default.
#[derive(Clone, Debug, Default)]
pub struct VadOptions {
    pub signal: Option<AbortSignal>,
    pub threshold: Option<f64>,
    pub neg_threshold: Option<f64>,
    pub min_speech_ms: Option<i32>,
    pub min_silence_ms: Option<i32>,
    pub speech_pad_ms: Option<i32>,
    pub max_speech_ms: Option<i32>,
}
/// In samples of the run's input, the end excluded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VadSegment {
    pub start_sample: i64,
    pub end_sample: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct VadResult {
    /// The speech probability of each frame this call completed.
    pub probs: Vec<f64>,
    /// The stream's frame index of `probs[0]`.
    pub first_frame: i64,
    /// After `run` only.
    pub segments: Vec<VadSegment>,
}

//! Port of apps/daemon/src/speech/audio.ts
//!
//! Adapted from T3 Code (MIT), see LICENSE-T3Code.

/// What [`create_speech_audio`] cuts by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpeechAudioConfig {
    pub frame_samples: usize,
    pub filter_silence: bool,
    pub native_streaming: bool,
    pub long_form: bool,
    /// 0: no fixed input window.
    pub max_audio_ms: i64,
}

/// Samples appended from `start` on.
struct Block {
    start: usize,
    pcm: Vec<f32>,
}

/// `createSpeechAudio`'s object: one recording's 16 kHz mono samples, their Silero scores, and what is left to decode.
pub struct SpeechAudio {
    config: SpeechAudioConfig,
    blocks: Vec<Block>,
    probs: Vec<f64>,
    keep: Vec<bool>,
    length: usize,
    start: usize,
    stream_at: usize,
    in_speech: bool,
    onset_count: usize,
    hangover: usize,
}

/// A new recording.
pub fn create_speech_audio(config: SpeechAudioConfig) -> SpeechAudio {
    SpeechAudio {
        config,
        blocks: Vec::new(),
        probs: Vec::new(),
        keep: Vec::new(),
        length: 0,
        start: 0,
        stream_at: 0,
        in_speech: false,
        onset_count: 0,
        hangover: 0,
    }
}

impl SpeechAudio {
    /// Adds samples at the end.
    pub fn append(&mut self, pcm: Vec<f32>) {
        todo!("{}", pcm.len())
    }

    /// The speech probability of the frames from `first_frame` on, which must be the next unscored one.
    pub fn score(&mut self, first_frame: i64, scores: &[f64]) -> rt::Result<()> {
        todo!("{first_frame} {}", scores.len())
    }

    /// The chunks ready to decode; `r#final` (TS's default: `false`): everything that is left.
    pub fn take(&mut self, r#final: bool) -> Vec<Vec<f32>> {
        todo!("{final}")
    }
}

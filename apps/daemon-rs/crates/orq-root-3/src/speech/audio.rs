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

const RATE: usize = 16_000;

/// The pause candidate a chunk may end at.
struct Pause {
    cut: usize,
    gap: f64,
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
    prefill: usize,
    onset: usize,
    tail: usize,
    eligible: bool,
    maximum: usize,
    minimum: usize,
    target: f64,
}

/// A new recording.
pub fn create_speech_audio(config: SpeechAudioConfig) -> SpeechAudio {
    let frames = |ms: usize| (ms * RATE).div_ceil(1000 * config.frame_samples);
    // Leave headroom for output tokens on decoders with a fixed input window.
    let window = usize::try_from(config.max_audio_ms).unwrap_or(0);
    let maximum = (40 * RATE).min(if window > 0 { (window.saturating_mul(RATE) / 2000).max(1) } else { 40 * RATE });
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
        prefill: frames(450),
        onset: frames(60),
        tail: frames(if config.native_streaming { 1650 } else { 450 }),
        eligible: !config.native_streaming && !config.long_form,
        maximum,
        minimum: (5 * RATE).min(maximum / 4),
        target: ((30 * RATE) as f64).min(maximum as f64 * 0.75),
    }
}

impl SpeechAudio {
    fn raw(&self, from: usize, to: usize) -> Vec<f32> {
        let mut output = vec![0.0; to - from];
        for block in &self.blocks {
            let left = from.max(block.start);
            let right = to.min(block.start + block.pcm.len());
            if left < right {
                output[left - from..right - from].copy_from_slice(&block.pcm[left - block.start..right - block.start]);
            }
        }
        output
    }
    fn read(&self, from: usize, to: usize) -> Vec<f32> {
        let mut pcm = self.raw(from, to);
        if !self.config.filter_silence {
            return pcm;
        }
        let frame = self.config.frame_samples;
        let mut count = 0;
        let mut at = from;
        while at < to {
            let end = to.min((at / frame + 1) * frame);
            if self.keep.get(at / frame) == Some(&true) {
                pcm.copy_within(at - from..end - from, count);
                count += end - at;
            }
            at = end;
        }
        pcm.truncate(count);
        pcm
    }
    /// Silero timestamp hysteresis is separate from the capture filter's 0.3 threshold.
    fn pauses(&self, samples: usize, r#final: bool) -> Vec<Pause> {
        let mut segments: Vec<(usize, usize)> = Vec::new();
        let mut speech_start: Option<usize> = None;
        let mut silence_start: Option<usize> = None;
        for (i, prob) in self.probs.iter().enumerate() {
            let at = i * self.config.frame_samples;
            if *prob >= 0.5 {
                silence_start = None;
                speech_start.get_or_insert(at);
            } else if *prob < 0.35
                && let Some(speech) = speech_start
            {
                let silence = *silence_start.get_or_insert(at);
                // 0.1 s, then 0.25 s.
                if at - silence >= RATE / 10 {
                    if silence - speech > RATE / 4 {
                        segments.push((speech, silence));
                    }
                    speech_start = None;
                    silence_start = None;
                }
            }
        }
        if let Some(speech) = speech_start.filter(|speech| samples.saturating_sub(*speech) > RATE / 4) {
            segments.push((speech, samples));
        }
        let mut candidates = Vec::new();
        let mut end = 0;
        for (start, stop) in segments {
            if start > end {
                candidates.push(Pause { cut: usize::midpoint(end, start), gap: (start - end) as f64 / RATE as f64 });
            }
            end = stop;
        }
        // An open pause's midpoint can still move, so only final audio uses it.
        if r#final && samples > end {
            candidates.push(Pause { cut: usize::midpoint(end, samples), gap: (samples - end) as f64 / RATE as f64 });
        }
        candidates
    }

    /// Forgets the leading blocks that end at or before `until`.
    fn drop_blocks(&mut self, until: usize) {
        let consumed = self.blocks.iter().take_while(|block| block.start + block.pcm.len() <= until).count();
        self.blocks.drain(..consumed);
    }

    /// Adds samples at the end.
    pub fn append(&mut self, pcm: Vec<f32>) {
        let start = self.length;
        self.length += pcm.len();
        self.blocks.push(Block { start, pcm });
    }

    /// The speech probability of the frames from `first_frame` on, which must be the next unscored one.
    pub fn score(&mut self, first_frame: i64, scores: &[f64]) -> rt::Result<()> {
        if first_frame != self.probs.len() as i64 || scores.iter().any(|p| !p.is_finite() || *p < 0.0 || *p > 1.0) {
            return Err(rt::Error::new("Invalid Silero frame sequence."));
        }
        for probability in scores {
            let i = self.probs.len();
            self.probs.push(*probability);
            self.keep.push(false);
            let voiced = *probability > 0.3;
            if !self.in_speech && voiced {
                self.onset_count += 1;
                if self.onset_count >= self.onset {
                    self.in_speech = true;
                    self.hangover = self.tail;
                    self.onset_count = 0;
                    self.keep[i.saturating_sub(self.prefill)..=i].fill(true);
                }
            } else if self.in_speech && voiced {
                self.hangover = self.tail;
                self.keep[i] = true;
            } else if self.in_speech && self.hangover > 0 {
                self.hangover -= 1;
                self.keep[i] = true;
            } else {
                self.in_speech = false;
                self.onset_count = 0;
            }
        }
        Ok(())
    }

    /// The chunks ready to decode; `r#final` (TS's default: `false`): everything that is left.
    pub fn take(&mut self, r#final: bool) -> Vec<Vec<f32>> {
        let frame = self.config.frame_samples;
        let samples = self.length.min(self.probs.len() * frame);
        // Preserve a very short utterance or syllable stopped before onset confirms.
        if r#final && self.onset_count > 0 {
            let from = self.probs.len().saturating_sub(1 + self.prefill);
            self.keep[from..].fill(true);
        }
        if self.config.native_streaming {
            let output = self.read(self.stream_at, samples);
            let mut last_kept = self.stream_at;
            for i in self.stream_at / frame..self.probs.len() {
                if !self.config.filter_silence || self.keep[i] {
                    last_kept = samples.min((i + 1) * frame);
                }
            }
            self.stream_at = last_kept.max(samples.saturating_sub(self.prefill * frame));
            // Only the onset lookback and the unscored tail are needed again. Avoid scanning
            // or retaining five minutes of old audio on every 100 ms streaming update.
            self.drop_blocks(self.stream_at);
            return if output.is_empty() { Vec::new() } else { vec![output] };
        }
        let mut chunks = Vec::new();
        let lookahead = self.minimum.max((self.prefill + self.onset) * frame);
        let limit = self.maximum + if r#final { 0 } else { lookahead };
        if self.eligible && samples - self.start > limit {
            let candidates = self.pauses(samples, r#final);
            while samples - self.start > limit {
                let mut best: Option<(usize, f64)> = None;
                let mut fallback: Option<(usize, f64)> = None;
                for candidate in &candidates {
                    let Some(position) = candidate.cut.checked_sub(self.start) else { continue };
                    if position < self.minimum || position > self.maximum {
                        continue;
                    }
                    let off_target = (position as f64 - self.target) / RATE as f64;
                    let score = candidate.gap.min(1.0) - off_target.abs() * if off_target > 0.0 { 0.1 } else { 0.05 };
                    if fallback.is_none_or(|(_, other)| score > other) {
                        fallback = Some((candidate.cut, score));
                    }
                    if samples.saturating_sub(candidate.cut) >= self.minimum && best.is_none_or(|(_, other)| score > other) {
                        best = Some((candidate.cut, score));
                    }
                }
                let left = samples - self.start;
                let hard = self.start + if left < self.maximum + self.minimum { left / 2 } else { self.maximum };
                let cut = best.or(fallback).map_or(hard, |(cut, _)| cut);
                let chunk = self.read(self.start, cut);
                if !chunk.is_empty() {
                    chunks.push(chunk);
                }
                self.start = cut;
            }
            self.drop_blocks(self.start);
        }
        if r#final && samples > self.start {
            let chunk = self.read(self.start, samples);
            if !chunk.is_empty() {
                chunks.push(chunk);
            }
            self.start = samples;
        }
        chunks
    }
}

#[cfg(test)]
#[path = "audio_test.rs"]
mod audio_test;

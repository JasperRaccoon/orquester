//! Port of packages/api/src/speech.ts
//!
//! One authenticated socket per recording. Audio is little-endian mono PCM16 at 16 kHz.

use serde::{Deserialize, Serialize};

/// One authenticated socket per recording. Audio is little-endian mono PCM16 at 16 kHz.
pub const SPEECH_SOCKET: &str = "/ws-speech";

pub const SPEECH_RATE: usize = 16_000;

pub const SPEECH_MAX_SECONDS: usize = 300;

/// At most one second per binary frame.
pub const SPEECH_FRAME_BYTES: usize = SPEECH_RATE * 2;

/// A model's name and download size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct SpeechModelInfo {
    pub name: &'static str,
    pub mb: i64,
}

/// The type of [`SPEECH_MODELS`].
pub struct SpeechModels(());
/// TS `speechModels`, a `Record<SpeechModel, { name, mb }>`: `SPEECH_MODELS[SpeechModel::Turbo].name`. Its keys: [`SpeechModel::ALL`].
pub static SPEECH_MODELS: SpeechModels = SpeechModels(());
impl std::ops::Index<SpeechModel> for SpeechModels {
    type Output = SpeechModelInfo;
    fn index(&self, model: SpeechModel) -> &SpeechModelInfo {
        match model {
            SpeechModel::Nemotron => &SpeechModelInfo { name: "Nemotron Streaming 3.5", mb: 751 },
            SpeechModel::Turbo => &SpeechModelInfo { name: "Whisper Large v3 Turbo", mb: 886 },
            SpeechModel::Small => &SpeechModelInfo { name: "Whisper Small", mb: 270 },
        }
    }
}

rt::string_enum! {
    pub enum SpeechModel { Nemotron = "nemotron", Turbo = "turbo", Small = "small" }
}
default_is!(SpeechModel::Nemotron);

/// TS `speechLanguages`.
pub const SPEECH_LANGUAGES: &[SpeechLanguage] = SpeechLanguage::ALL;

rt::string_enum! {
    pub enum SpeechLanguage {
        Auto = "auto",
        Es = "es",
        En = "en",
        Fr = "fr",
        It = "it",
        Pt = "pt",
        Nl = "nl",
        De = "de",
        Tr = "tr",
        Ru = "ru",
        Ar = "ar",
        Hi = "hi",
        Ja = "ja",
        Ko = "ko",
        Vi = "vi",
        Uk = "uk",
        Pl = "pl",
        Sv = "sv",
        Cs = "cs",
        Da = "da",
        Bg = "bg",
        Fi = "fi",
        Hr = "hr",
        Sk = "sk",
        Zh = "zh",
        Hu = "hu",
        Ro = "ro",
        Et = "et",
    }
}
default_is!(SpeechLanguage::Auto);

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpeechOptions {
    pub model: SpeechModel,
    pub language: SpeechLanguage,
    pub filter_silence: bool,
    pub cpu_only: bool,
}

/// What the client sends as text. The daemon validates it strictly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SpeechCommand {
    Prepare { model: SpeechModel, cpu_only: bool, download: bool },
    Start(SpeechOptions),
    Finish,
}

/// What the daemon sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SpeechEvent {
    Progress {
        percent: f64,
    },
    Prepared,
    Ready,
    Ack {
        #[serde(skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
    },
    Result {
        text: String,
    },
    Error {
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        needs_download: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        busy: Option<bool>,
    },
}

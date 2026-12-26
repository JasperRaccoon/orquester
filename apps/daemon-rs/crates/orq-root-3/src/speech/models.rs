//! Port of apps/daemon/src/speech/models.ts
use orq_api_5::api_pkg::SpeechModel;
use rt::ErrorClass;
use rt::abort::AbortSignal;
use std::borrow::Cow;
use std::rc::Rc;

/// A pinned GGUF artifact.
struct ModelFile {
    id: &'static str,
    revision: &'static str,
    filename: &'static str,
    size: i64,
    sha256: &'static str,
}

/// Pinned GGUF artifacts from T3 Code's Handy catalog. Paths and URLs never come from the client.
const fn model_file(model: SpeechModel) -> &'static ModelFile {
    match model {
        SpeechModel::Nemotron => &ModelFile {
            id: "handy-computer/nemotron-3.5-asr-streaming-0.6b-gguf",
            revision: "6d44e540bc31b0de1dbe174a3cea87f53a7f22fb",
            filename: "nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf",
            size: 751_094_240,
            sha256: "b94545b313b3223fda7b2857a52681da813935c2127643d1e9ff0c23d988089c",
        },
        SpeechModel::Turbo => &ModelFile {
            id: "handy-computer/whisper-large-v3-turbo-gguf",
            revision: "5eaf945c7978e564bae5b28a5b1639dd93c2bfb1",
            filename: "whisper-large-v3-turbo-Q8_0.gguf",
            size: 886_381_760,
            sha256: "b2e30cc286bc9f3aba4db9099fc7403543497c05ce7100d0d83091ddfd25a183",
        },
        SpeechModel::Small => &ModelFile {
            id: "handy-computer/whisper-small-gguf",
            revision: "c0214bd34be9296695486f838e0142f900803159",
            filename: "whisper-small-Q8_0.gguf",
            size: 269_751_136,
            sha256: "9b9c8811bbcc82a7766f0fb0925614bdacb0923b2cc630daeac17108b655b860",
        },
    }
}
/// The voice detector every model runs with.
const VAD: ModelFile = ModelFile {
    id: "handy-computer/silero-vad-v6.2-gguf",
    revision: "97bbd75179f535e4708bccdf61e9278b8b60dfc7",
    filename: "silero-vad-v6.2-F32.gguf",
    size: 1_241_056,
    sha256: "0d871a800c420fdd5d1b17a3aea4296d1c39608f0ff4a9295eb76457eb1c88e6",
};

/// The model is not on disk, and downloading it was not asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModelMissing;
impl ErrorClass for ModelMissing {
    fn name(&self) -> Cow<'static, str> {
        "Error".into()
    }
    fn message(&self) -> String {
        String::new()
    }
}

/// Where a model's verified files are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechFiles {
    pub path: String,
    pub vad_path: String,
}

/// Download progress, 0 to 100, each whole percent once.
pub type SpeechProgress = Rc<dyn Fn(f64)>;

/// The model's files in `dir`, each checked by size and hash. A missing or wrong one is [`ModelMissing`] unless `download`: then it
/// is fetched to a temporary file beside it, and moved into place once verified.
pub async fn speech_files(dir: &str, model: SpeechModel, signal: &AbortSignal, download: bool, progress: SpeechProgress) -> rt::Result<SpeechFiles> {
    todo!("{dir} {model} {signal:?} {download} {}", Rc::strong_count(&progress))
}

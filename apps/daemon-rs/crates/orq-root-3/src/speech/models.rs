//! Port of apps/daemon/src/speech/models.ts
use orq_api_5::api_pkg::SpeechModel;
use rt::abort::AbortSignal;
use rt::crypto::sha256;
use rt::fetch::RequestInit;
use rt::fs::{MkdirOptions, ReadStreamOptions, RmOptions, WriteStreamOptions};
use rt::stream::{PipelineOptions, Readable, Writable, generator, pipeline_with};
use rt::{Error, ErrorClass, Result, fs, path};
use futures::StreamExt;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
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
    fn class_name(&self) -> Cow<'static, str> {
        "ModelMissing".into()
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

struct Download<'a> {
    dir: &'a str,
    signal: &'a AbortSignal,
    download: bool,
    progress: SpeechProgress,
    total: i64,
    received: Rc<Cell<i64>>,
    last_percent: Rc<Cell<i64>>,
}
impl Download<'_> {
    fn options(&self) -> PipelineOptions {
        PipelineOptions { signal: Some(self.signal.clone()), ..PipelineOptions::default() }
    }
    async fn ensure(&self, file: &'static ModelFile) -> Result<String> {
        let path = path::join(&[self.dir, file.filename]);
        let valid_size = fs::stat(&path).await.is_ok_and(|stat| stat.size == file.size);
        if valid_size {
            let hash = Rc::new(RefCell::new(sha256()));
            let into = hash.clone();
            let sink = Writable::sink(move |chunk| into.borrow_mut().push(chunk));
            pipeline_with(&[&fs::create_read_stream(&path, ReadStreamOptions::default()), &sink], self.options()).await?;
            if hash.replace(sha256()).digest_hex() == file.sha256 {
                self.received.set(self.received.get() + file.size);
                return Ok(path);
            }
        }
        if !self.download {
            return Err(ModelMissing.into());
        }
        fs::mkdir(self.dir, MkdirOptions::new().recursive(true).mode(0o700)).await?;
        let temp = format!("{path}.{}.part", rt::crypto::random_uuid());
        let fetched = self.fetch(file, &temp, &path).await;
        fs::rm(&temp, RmOptions::FORCE).await?;
        fetched.map(|()| path)
    }
    async fn fetch(&self, file: &'static ModelFile, temp: &str, path: &str) -> Result<()> {
        let url = format!("https://huggingface.co/{}/resolve/{}/{}", file.id, file.revision, file.filename);
        let response = rt::fetch(url, RequestInit { signal: Some(self.signal.clone()), ..RequestInit::default() }).await?;
        let body = match response.body() {
            Some(body) if response.ok() => body,
            body => {
                if let Some(body) = body {
                    body.cancel(None).await?;
                }
                return Err(Error::new("Speech model download failed."));
            }
        };
        let (total, received, last_percent, progress) = (self.total, self.received.clone(), self.last_percent.clone(), self.progress.clone());
        let verified = generator(move |out| async move {
            let mut hash = sha256();
            let mut size = 0;
            let mut chunks = body.iter();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk?;
                size += chunk.len() as i64;
                if size > file.size {
                    return Err(Error::new("Oversized speech model."));
                }
                hash.push(&chunk);
                let percent = (received.get() + size) * 100 / total;
                if percent != last_percent.replace(percent) {
                    progress(percent as f64);
                }
                out.put(chunk).await;
            }
            if size != file.size || hash.digest_hex() != file.sha256 {
                return Err(Error::new("Invalid speech model."));
            }
            received.set(received.get() + size);
            Ok(())
        });
        let target = fs::create_write_stream(temp, WriteStreamOptions { flags: Some("wx"), mode: Some(0o600), ..WriteStreamOptions::default() });
        pipeline_with(&[&Readable::from_stream(verified), &target], self.options()).await?;
        fs::rename(temp, path).await
    }
}

/// The model's files in `dir`, each checked by size and hash. A missing or wrong one is [`ModelMissing`] unless `download`: then it
/// is fetched to a temporary file beside it, and moved into place once verified.
pub async fn speech_files(dir: &str, model: SpeechModel, signal: &AbortSignal, download: bool, progress: SpeechProgress) -> rt::Result<SpeechFiles> {
    let file = model_file(model);
    let files = Download {
        dir,
        signal,
        download,
        progress,
        total: file.size + VAD.size,
        received: Rc::default(),
        last_percent: Rc::new(Cell::new(-1)),
    };
    Ok(SpeechFiles { path: files.ensure(file).await?, vad_path: files.ensure(&VAD).await? })
}

#[cfg(test)]
#[path = "models_test.rs"]
mod models_test;

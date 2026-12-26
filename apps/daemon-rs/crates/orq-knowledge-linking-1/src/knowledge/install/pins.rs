//! Port of apps/daemon/src/knowledge/install/pins.ts
//!
//! What the Knowledge Graph runtime installs, pinned (spec "Install and updates"). Moving a pin means re-checking it here: the uv release's
//! published sha256 files, the myKG prompts against `assets/knowledge/mykg-prompts/<line>/`, the lock under
//! `assets/knowledge/install/locks/`, the tiktoken encodings, and the model files' hashes.
use crate::knowledge::ports::KnowledgeVectorThresholds;
use orq_agent_host_checkpoints_1::plugins::ts_rust::installer::HostLibc;
use std::borrow::Cow;
use std::sync::LazyLock;

// uv (astral-sh/uv)

pub const UV_VERSION: &str = "0.13.4";

/// One entry of [`UV_BUILDS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UvBuildPin {
    pub target: &'static str,
    pub sha256: &'static str,
}

/// The standalone uv build of each supported host (`<platform>-<arch>[-<libc>]`), and its archive's sha256 (as the release's `.sha256` publishes
/// it). Not Intel macOS: the pinned lock's cryptography 49.0.0 has no wheel for it, and the install builds nothing from source.
pub const UV_BUILDS: &[(&str, UvBuildPin)] = &[
    (
        "linux-x64-glibc",
        UvBuildPin { target: "x86_64-unknown-linux-gnu", sha256: "2b428396f12572d4429cf210ca234dd599a33b3af0958a4d5ed569d63e3f344f" },
    ),
    (
        "linux-x64-musl",
        UvBuildPin { target: "x86_64-unknown-linux-musl", sha256: "28d4385f9f9d1d1c7654d85b3855e0e2615b2f6cc13136a2edff858bbdc16ff1" },
    ),
    (
        "linux-arm64-glibc",
        UvBuildPin { target: "aarch64-unknown-linux-gnu", sha256: "1ae72b4718729e2ccc4f1ae2c6d1e531ca8467800e0546e9130b3886023a60ab" },
    ),
    (
        "linux-arm64-musl",
        UvBuildPin { target: "aarch64-unknown-linux-musl", sha256: "253a17cadcb659ae77a0fe3b9a2f1c14297528d480c421899e61e64d64f24e8f" },
    ),
    ("darwin-arm64", UvBuildPin { target: "aarch64-apple-darwin", sha256: "e0b1d4743ce64c55d9f0f4a444afa6b81125680070ee04e853fcd0f6c1ebf8f1" }),
];

/// A uv release archive to download.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UvBuild {
    pub version: String,
    /// e.g. "x86_64-unknown-linux-gnu"; the archive holds `uv-<target>/uv`.
    pub target: String,
    pub sha256: String,
    pub url: String,
    pub sha256_url: String,
}

/// The pinned uv build for this host, or `None` where uv ships none (the plugin is unsupported there). `platform` and `arch` are Node's names.
pub fn uv_build_for(platform: &str, arch: &str, libc: HostLibc) -> Option<UvBuild> {
    let key = match platform {
        "linux" => format!("linux-{arch}-{}", libc.as_str()),
        "darwin" => format!("darwin-{arch}"),
        _ => return None,
    };
    let (_, build) = UV_BUILDS.iter().find(|(name, _)| *name == key)?;
    let url = format!("https://github.com/astral-sh/uv/releases/download/{UV_VERSION}/uv-{}.tar.gz", build.target);
    Some(UvBuild {
        version: UV_VERSION.to_owned(),
        target: build.target.to_owned(),
        sha256: build.sha256.to_owned(),
        sha256_url: format!("{url}.sha256"),
        url,
    })
}

// Python and myKG

/// The managed CPython uv installs (its newest 3.12 build, fixed by the uv pin).
pub const PYTHON_VERSION: &str = "3.12";

pub const MYKG_PACKAGE: &str = "mykg";
/// The tested myKG release Orquester ships with.
pub const MYKG_PINNED_VERSION: &str = "0.4.10";
/// Its wheel's sha256 on PyPI.
pub const MYKG_PINNED_WHEEL_SHA256: &str = "f91e2636f3dcb44164487ba749f36ddb1579858159df8f9150280e5de7e804cd";
/// "Check for updates" offers newer patch releases of this minor line only; larger jumps come with Orquester.
pub const MYKG_LINE: &str = "0.4";

pub const PYPI: &str = "https://pypi.org/pypi";

/// The hashed lock of each shipped myKG version, `(version, file name)` (`uv pip compile --universal --python-version 3.12 --generate-hashes`,
/// constrained to the versions in myKG's own uv.lock of that release). A newer patch installs with these as version constraints and its own wheel
/// hash from PyPI.
pub const MYKG_LOCKS: &[(&str, &str)] = &[("0.4.10", "mykg-0.4.10.txt")];

// tiktoken's encodings

/// A tiktoken BPE file the runtime holds, so myKG never downloads it on first use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TiktokenEncodingSpec {
    /// e.g. "cl100k_base" (what `chunking.tiktoken_encoding` names).
    pub name: Cow<'static, str>,
    /// The URL tiktoken loads it from; its cache file is named by the sha1 of this exact string.
    pub url: Cow<'static, str>,
    /// sha256 hex of the file: the `expected_hash` tiktoken checks a cached copy against.
    pub sha256: Cow<'static, str>,
    pub size: i64,
}

/// The encodings myKG loads (tiktoken 0.13.0 `tiktoken_ext/openai_public.py`). myKG 0.4.10 calls `tiktoken.get_encoding` only with
/// `chunking.tiktoken_encoding` (`chunker.py`; the `context_calculator` utility, which linking never runs, defaults to the same), and the
/// generated config sets `MYKG_TIKTOKEN_ENCODING` (cl100k_base). No other package in the lock loads an encoding.
pub static TIKTOKEN_ENCODINGS: &[TiktokenEncodingSpec] = &[TiktokenEncodingSpec {
    name: Cow::Borrowed("cl100k_base"),
    url: Cow::Borrowed("https://openaipublic.blob.core.windows.net/encodings/cl100k_base.tiktoken"),
    sha256: Cow::Borrowed("223921b76ee99bde995b7ff738513eef100fb51d18c93597a113bcffe865b2a7"),
    size: 1_681_126,
}];

/// tiktoken's cache file name for `url` (`tiktoken/load.py` `read_file_cached`: sha1 of the URL).
pub fn tiktoken_cache_key(url: &str) -> String {
    rt::crypto::sha1().update(url).digest_hex()
}

// the embedding model

/// multilingual-e5-small (retrieval spec P0.1): 384-d like the all-MiniLM-L6-v2 it replaces, but multilingual (the knowledge base mixes English
/// and Spanish), asymmetric ("query: " / "passage: ") and trained on 512 tokens. Xenova's repo is intfloat/multilingual-e5-small exported to ONNX,
/// with an XLM-R tokenizer (`<s>`, `</s>`, `<pad>`).
pub const EMBEDDING_MODEL_ID: &str = "Xenova/multilingual-e5-small";
/// The Hugging Face commit the files below were hashed at.
pub const EMBEDDING_MODEL_REVISION: &str = "761b726dd34fb83930e26aab4e9ac3899aa1fa78";
pub const EMBEDDING_DIMENSIONS: i64 = 384;
/// e5's input limit (`max_position_embeddings`), special tokens included.
pub const EMBEDDING_MAX_TOKENS: i64 = 512;

/// A model file, by its path in the model's repo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddingModelFile {
    pub path: Cow<'static, str>,
    pub sha256: Cow<'static, str>,
    pub size: i64,
}
const fn file(path: &'static str, sha256: &'static str, size: i64) -> EmbeddingModelFile {
    EmbeddingModelFile { path: Cow::Borrowed(path), sha256: Cow::Borrowed(sha256), size }
}

/// The files the embedder loads, laid out under `<embeddingModelDir>/<EMBEDDING_MODEL_ID>/`, with their sha256 (the quantized ONNX export is
/// ~113 MiB: the 250k-token vocabulary is most of it).
pub static EMBEDDING_MODEL_FILES: &[EmbeddingModelFile] = &[
    file("config.json", "cb99455288675345e1a4f411438d5d0adbba5fbd3a67ea4fb03c015433b996c1", 658),
    file("tokenizer.json", "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39", 17_082_730),
    file("tokenizer_config.json", "a1d6bc8734a6f635dc158508bef000f8e2e5a759c7d92f984b2c86e5ff53425b", 443),
    file("special_tokens_map.json", "d05497f1da52c5e09554c0cd874037a083e1dc1b9cfd48034d1c717f1afc07a7", 167),
    file("onnx/model_quantized.onnx", "f80102d3f2a1229f387d3c81909990d8945513e347b0eab049f7de3c6f98c193", 118_308_185),
];

/// The model's cosine cut-offs, calibrated on the evaluation set (`search/eval/`, 30 entries, 22 queries) with this pin, embedding as search does:
/// queries as "query: " + text, passages as "passage: " + `embedding_passage(embedding_header(meta), chunk)`. Measured 2026-10-27
/// (`calibration_data`, printed by the eval test with ORQUESTER_KG_MODEL_DIR set):
///
/// ```text
/// query → answer's best chunk      n=24   min 0.789  p10 0.822  p50 0.881  p90 0.913  max 0.916
/// query → non-answer's best chunk  n=636  min 0.731  p10 0.754  p50 0.785  p90 0.818  max 0.874
/// query → hardest non-answer       n=22   min 0.808  p10 0.814  p50 0.836  p90 0.848  max 0.874
/// entry ↔ entry, near-copies       n=2    min 0.987                                   max 0.993
/// entry ↔ entry, same topic        n=57   min 0.779  p10 0.789  p50 0.827  p90 0.862  max 0.885
/// entry ↔ entry, other topics      n=376  min 0.734  p10 0.767  p50 0.799  p90 0.833  max 0.883
/// ```
///
/// minimum 0.78: under every answer, over about half the non-answers. good 0.83: about 85% of answers, under 10% of non-answers. strong 0.87:
/// about half the answers, only the hardest non-answer or two. duplicate 0.95: well above any two distinct entries (≤ 0.885), below every near-copy
/// (≥ 0.987).
pub const EMBEDDING_MODEL_THRESHOLDS: KnowledgeVectorThresholds =
    KnowledgeVectorThresholds { minimum: 0.78, good: 0.83, strong: 0.87, duplicate: 0.95 };

/// Where a file of the pinned model is downloaded from.
pub fn embedding_model_file_url(path: &str) -> String {
    format!("https://huggingface.co/{EMBEDDING_MODEL_ID}/resolve/{EMBEDDING_MODEL_REVISION}/{path}")
}

/// The model the installer fetches and the embedder runs (the pinned one; tests pass a fixture).
#[derive(Clone, Debug, PartialEq)]
pub struct EmbeddingModelSpec {
    pub id: String,
    pub revision: String,
    pub dimensions: i64,
    pub files: Vec<EmbeddingModelFile>,
    /// What [`file_url`](Self::file_url) puts a file's path after, "/" included.
    pub base_url: String,
    /// Put before a search query when it is embedded ("" for a symmetric model).
    pub query_prefix: String,
    /// Put before every stored chunk when it is embedded.
    pub passage_prefix: String,
    /// Tokens per input, special tokens included; a longer input is truncated (and counted).
    pub max_tokens: i64,
    pub thresholds: KnowledgeVectorThresholds,
}
impl EmbeddingModelSpec {
    /// Where `path` is downloaded from.
    pub fn file_url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }
}

/// The pinned model.
pub static EMBEDDING_MODEL: LazyLock<EmbeddingModelSpec> = LazyLock::new(|| EmbeddingModelSpec {
    id: EMBEDDING_MODEL_ID.to_owned(),
    revision: EMBEDDING_MODEL_REVISION.to_owned(),
    dimensions: EMBEDDING_DIMENSIONS,
    files: EMBEDDING_MODEL_FILES.to_vec(),
    base_url: embedding_model_file_url(""),
    query_prefix: "query: ".to_owned(),
    passage_prefix: "passage: ".to_owned(),
    max_tokens: EMBEDDING_MAX_TOKENS,
    thresholds: EMBEDDING_MODEL_THRESHOLDS,
});

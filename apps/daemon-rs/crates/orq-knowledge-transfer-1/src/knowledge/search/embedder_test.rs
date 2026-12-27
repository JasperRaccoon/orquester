//! Port of apps/daemon/src/knowledge/search/embedder.test.ts
use super::{
    KnowledgeEmbedKind, KnowledgeEmbedder, KnowledgeEmbedderSource, OnnxEmbedderOptions, OnnxSentenceEmbedder, RuntimeEmbedderOptions, runtime_embedder_source,
};
use async_trait::async_trait;
use indexmap::IndexMap;
use onnx::testing::{MockGuard, mock_create};
use onnx::{InferenceSession, InferenceSessionHandler, RunOptions, Tensor};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRuntime, KnowledgeRuntimePort, KnowledgeVectorThresholds};
use rt::Result;
use rt::console::{Logger, silent};
use rt::events::{Emitter, Subscription};
use rt::fs::{MkdirOptions, sync};
use rt::json;
use rt::testing::{TempDir, temp_dir};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

// A real tokenizer with XLM-R's <s>/</s>/<pad> ids. Only the native inference dependency is replaced: inputs remain observable at its protocol
// boundary and pooling runs in production.
const VOCAB: [&str; 11] = ["<s>", "<pad>", "</s>", "<unk>", "query:", "passage:", "hello", "world", "paywall", "ads", "tiktok"];

fn id(token: &str) -> i64 {
    VOCAB.iter().position(|entry| *entry == token).unwrap() as i64
}

fn tokenizer_json() -> Value {
    let special = |content: &str, id: i64| {
        json!({ "id": id, "content": content, "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true })
    };
    let bos = json!({ "SpecialToken": { "id": "<s>", "type_id": 0 } });
    let eos = json!({ "SpecialToken": { "id": "</s>", "type_id": 0 } });
    let sequence = |name: &str| json!({ "Sequence": { "id": name, "type_id": 0 } });
    json!({
        "version": "1.0",
        "truncation": null,
        "padding": null,
        "added_tokens": VOCAB[..4].iter().map(|token| special(token, id(token))).collect::<Vec<_>>(),
        "normalizer": null,
        "pre_tokenizer": { "type": "WhitespaceSplit" },
        "post_processor": {
            "type": "TemplateProcessing",
            "single": [bos, sequence("A"), eos],
            "pair": [bos, sequence("A"), eos, sequence("B"), eos],
            "special_tokens": { "<s>": { "id": "<s>", "ids": [0], "tokens": ["<s>"] }, "</s>": { "id": "</s>", "ids": [2], "tokens": ["</s>"] } }
        },
        "decoder": null,
        "model": {
            "type": "WordPiece",
            "unk_token": "<unk>",
            "continuing_subword_prefix": "##",
            "max_input_chars_per_word": 100,
            "vocab": VOCAB.iter().map(|token| ((*token).to_owned(), id(token).into())).collect::<serde_json::Map<_, _>>()
        }
    })
}

fn model_dir() -> TempDir {
    let root = temp_dir("kg-embedder-");
    sync::mkdir(&root.join("Fixture/xlmr-tiny"), MkdirOptions::RECURSIVE).unwrap();
    root.write("Fixture/xlmr-tiny/tokenizer.json", json::stringify(&tokenizer_json()));
    let config = json!({
        "bos_token": "<s>", "cls_token": "<s>", "eos_token": "</s>", "sep_token": "</s>", "pad_token": "<pad>", "unk_token": "<unk>", "model_max_length": 512
    });
    root.write("Fixture/xlmr-tiny/tokenizer_config.json", json::stringify(&config));
    root
}

#[derive(Clone)]
struct Row {
    ids: Vec<i64>,
    mask: Vec<i64>,
}
impl Row {
    fn real_tokens(&self) -> Vec<i64> {
        self.ids.iter().zip(&self.mask).filter(|(_, mask)| **mask == 1).map(|(id, _)| *id).collect()
    }
}
#[derive(Default)]
struct Native {
    batches: RefCell<Vec<Row>>,
    released: Cell<usize>,
}
impl Native {
    fn tokens(&self, row: usize) -> Vec<i64> {
        self.batches.borrow()[row].real_tokens()
    }
}
struct FakeSession(Rc<Native>);
#[async_trait(?Send)]
impl InferenceSessionHandler for FakeSession {
    fn input_names(&self) -> Vec<String> {
        vec!["input_ids".into(), "attention_mask".into()]
    }
    fn output_names(&self) -> Vec<String> {
        vec!["last_hidden_state".into()]
    }
    async fn run(&self, feeds: IndexMap<String, Tensor>, _fetches: Vec<String>, _options: RunOptions) -> Result<IndexMap<String, Tensor>> {
        assert_eq!(feeds.len(), 2);
        let [rows, width] = feeds["input_ids"].dims[..] else { panic!("not a matrix") };
        let ids = feeds["input_ids"].data.as_i64().unwrap();
        let masks = feeds["attention_mask"].data.as_i64().unwrap();
        for (ids, mask) in ids.chunks(width as usize).zip(masks.chunks(width as usize)) {
            self.0.batches.borrow_mut().push(Row { ids: ids.to_vec(), mask: mask.to_vec() });
        }
        // The 3-4-5 triangle gives literal normalized outputs. Large padding states make an unmasked mean fail, while distinct rows expose
        // losing the caller's input order.
        let hidden: Vec<f32> = ids
            .iter()
            .flat_map(|token| match VOCAB[*token as usize] {
                "hello" | "world" => [3.0, 4.0],
                "ads" => [4.0, 3.0],
                "tiktok" => [-2.0, 0.0],
                "<pad>" => [100.0, 100.0],
                _ => [0.0, 0.0],
            })
            .collect();
        Ok(IndexMap::from([("last_hidden_state".to_owned(), Tensor::new("float32", hidden, &[rows, width, 2])?)]))
    }
    async fn dispose(&self) -> Result<()> {
        self.0.released.set(self.0.released.get() + 1);
        Ok(())
    }
}
fn native_session() -> (Rc<Native>, MockGuard) {
    let native = Rc::<Native>::default();
    let state = native.clone();
    let guard = mock_create(move |_, _| {
        let session = InferenceSession::from_handler(FakeSession(state.clone()));
        Box::pin(async move { Ok(session) })
    });
    (native, guard)
}

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}
fn embedder(dir: &TempDir) -> (Rc<OnnxSentenceEmbedder>, Rc<Warnings>) {
    let warnings = Rc::<Warnings>::default();
    let options = OnnxEmbedderOptions {
        model_dir: dir.path().to_owned(),
        model_id: "Fixture/xlmr-tiny".into(),
        dimensions: 2,
        query_prefix: Some("query: ".into()),
        passage_prefix: Some("passage: ".into()),
        max_tokens: Some(8),
        logger: Some(warnings.clone()),
        ..Default::default()
    };
    (OnnxSentenceEmbedder::new(options), warnings)
}

async fn embed(embedder: &(impl KnowledgeEmbedder + ?Sized), texts: &[&str], kind: KnowledgeEmbedKind) -> Result<Vec<Rc<[f32]>>> {
    embedder.embed(&texts.iter().map(ToString::to_string).collect::<Vec<_>>(), kind).await
}

#[track_caller]
fn close(actual: &[f32], expected: &[f64]) {
    assert_eq!(actual.len(), expected.len());
    assert!(actual.iter().zip(expected).all(|(actual, expected)| (f64::from(*actual) - expected).abs() < 1e-6), "{actual:?} != {expected:?}");
}
use KnowledgeEmbedKind::{Passage, Query};

#[rt::test]
async fn embed_preserves_input_order_prefixes_and_tokenizer_framing_and_normalizes_a_masked_mean() {
    let (native, _guard) = native_session();
    let dir = model_dir();
    let (e, warnings) = embedder(&dir);
    let q = embed(&*e, &["hello world"], Query).await.unwrap();
    let p = embed(&*e, &["hello world paywall", "ads"], Passage).await.unwrap();
    let plain = embed(&*e, &["tiktok"], KnowledgeEmbedKind::default()).await.unwrap();

    assert_eq!(native.tokens(0), [0, 4, 6, 7, 2]);
    let passage_rows = native.batches.borrow()[1..3].to_vec();
    let row_of = |token: &str| passage_rows.iter().find(|row| row.ids.contains(&id(token))).unwrap();
    assert_eq!(row_of("paywall").real_tokens(), [0, 5, 6, 7, 8, 2]);
    let ads = row_of("ads");
    assert_eq!(ads.real_tokens(), [0, 5, 9, 2]);
    assert!(ads.ids.iter().zip(&ads.mask).all(|(token, mask)| *mask != 0 || *token == 1));
    assert_eq!(native.tokens(3), [0, 5, 10, 2]);
    close(&q[0], &[0.6, 0.8]);
    close(&p[0], &[0.6, 0.8]);
    close(&p[1], &[0.8, 0.6]);
    close(&plain[0], &[-1.0, 0.0]);
    assert!(warnings.0.borrow().is_empty());
    e.dispose().await;
}

#[rt::test]
async fn oversize_inputs_close_at_max_tokens_and_log_only_a_truncation_count() {
    let (native, _guard) = native_session();
    let dir = model_dir();
    let (e, warnings) = embedder(&dir);
    let secret = "hello world paywall ads tiktok hello world";
    embed(&*e, &[secret, "ads", &format!("{secret} tiktok")], Passage).await.unwrap();
    let long: Vec<_> = native.batches.borrow().iter().map(Row::real_tokens).filter(|row| row.len() > 4).collect();
    assert_eq!(long, [[0, 5, 6, 7, 8, 9, 10, 2], [0, 5, 6, 7, 8, 9, 10, 2]]);
    assert_eq!(
        *warnings.0.borrow(),
        ["knowledge: 2 of 3 passage text(s) exceeded 8 tokens for Fixture/xlmr-tiny and were truncated"],
        "a count, and nothing of the texts"
    );
    embed(&*e, &["ads"], Query).await.unwrap();
    assert_eq!(warnings.0.borrow().len(), 1);
    e.dispose().await;
}

#[rt::test]
async fn legacy_symmetric_model_inputs_are_unprefixed_and_limited_to_256_tokens_by_default() {
    let (native, _guard) = native_session();
    let dir = model_dir();
    let options = OnnxEmbedderOptions {
        model_dir: dir.path().to_owned(),
        model_id: "Fixture/xlmr-tiny".into(),
        dimensions: 2,
        logger: Some(silent()),
        ..Default::default()
    };
    let e = OnnxSentenceEmbedder::new(options);
    embed(&*e, &["hello"], Query).await.unwrap();
    assert_eq!(native.tokens(0), [0, 6, 2]);
    embed(&*e, &[&"hello ".repeat(300)], KnowledgeEmbedKind::default()).await.unwrap();
    assert_eq!(native.tokens(1).len(), 256);
    assert_eq!(native.tokens(1).last(), Some(&2));
    e.dispose().await;
}

#[rt::test]
async fn dispose_releases_the_native_session_and_refuses_further_embedding() {
    let (native, _guard) = native_session();
    let dir = model_dir();
    let (e, _) = embedder(&dir);
    embed(&*e, &["hello"], Passage).await.unwrap();
    e.dispose().await;
    assert_eq!(native.released.get(), 1);
    assert!(embed(&*e, &["hello"], Passage).await.unwrap_err().message().contains("disposed"));
}

#[derive(Default)]
struct FakeRuntime {
    current: RefCell<Option<KnowledgeRuntime>>,
    listeners: Emitter<Option<KnowledgeRuntime>>,
}
impl KnowledgeRuntimePort for FakeRuntime {
    fn current(&self) -> Option<KnowledgeRuntime> {
        self.current.borrow().clone()
    }
    fn on_change(&self, listener: Rc<dyn Fn(Option<&KnowledgeRuntime>)>) -> Subscription {
        self.listeners.on(move |runtime| listener(runtime.as_ref()))
    }
}
fn legacy_runtime(dir: &TempDir) -> KnowledgeRuntime {
    KnowledgeRuntime {
        mykg_version: "0.4.10".into(),
        mykg_bin: "/x/mykg".into(),
        python_bin: "/x/python".into(),
        tiktoken_cache_dir: "/x/tiktoken".into(),
        embedding_model_dir: dir.path().to_owned(),
        embedding_model_id: "Fixture/xlmr-tiny".into(),
        embedding_dimensions: 2,
        embedding_model_ready: None,
        embedding_query_prefix: None,
        embedding_passage_prefix: None,
        embedding_max_tokens: None,
        embedding_thresholds: None,
    }
}
fn fake_runtime(dir: &TempDir) -> KnowledgeRuntime {
    KnowledgeRuntime {
        embedding_model_ready: Some(true),
        embedding_query_prefix: Some("query: ".into()),
        embedding_passage_prefix: Some("passage: ".into()),
        embedding_max_tokens: Some(8),
        embedding_thresholds: Some(THRESHOLDS),
        ..legacy_runtime(dir)
    }
}
const THRESHOLDS: KnowledgeVectorThresholds = KnowledgeVectorThresholds { minimum: 0.8, good: 0.84, strong: 0.88, duplicate: 0.95 };

#[rt::test]
async fn runtime_availability_and_model_changes_configure_actual_embedding_and_preserve_legacy_defaults() {
    let (native, _guard) = native_session();
    let dir = model_dir();
    let runtime = Rc::<FakeRuntime>::default();
    let source = runtime_embedder_source(runtime.clone(), RuntimeEmbedderOptions { logger: Some(silent()), ..Default::default() });
    let changes = Rc::new(Cell::new(0));
    let seen = changes.clone();
    source.on_change(Rc::new(move || seen.set(seen.get() + 1)));
    assert!(source.current().is_none());
    let unready = KnowledgeRuntime { embedding_model_ready: Some(false), ..fake_runtime(&dir) };
    *runtime.current.borrow_mut() = Some(unready.clone());
    runtime.listeners.emit(&Some(unready));
    assert_eq!(changes.get(), 1);
    assert!(source.current().is_none());

    *runtime.current.borrow_mut() = Some(fake_runtime(&dir));
    let ready = source.current().unwrap();
    embed(&*ready, &[&"hello ".repeat(20)], Query).await.unwrap();
    assert_eq!(native.tokens(0), [0, 4, 6, 6, 6, 6, 6, 2]);
    assert_eq!(ready.thresholds(), THRESHOLDS);
    assert!(Rc::ptr_eq(&source.current().unwrap(), &ready));

    // Persisted runtimes written before the new embedding fields remain usable.
    *runtime.current.borrow_mut() = Some(legacy_runtime(&dir));
    let legacy = source.current().unwrap();
    embed(&*legacy, &["hello"], Query).await.unwrap();
    assert_eq!(native.tokens(1), [0, 6, 2]);
    assert_eq!(native.released.get(), 1);
    assert!(embed(&*ready, &["hello"], Passage).await.unwrap_err().message().contains("disposed"));
    source.dispose().await;
}

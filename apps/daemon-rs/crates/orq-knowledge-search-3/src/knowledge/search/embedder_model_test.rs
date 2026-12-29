//! Port of apps/daemon/src/knowledge/search/embedder.model.test.ts
//!
//! Runs only with real model files: ORQUESTER_KG_MODEL_DIR is a transformers.js `localModelPath` holding the pinned model (`install/pins.rs`), i.e.
//! Xenova/multilingual-e5-small/{config.json, tokenizer.json, tokenizer_config.json, special_tokens_map.json, onnx/model_quantized.onnx} (an
//! installed runtime's `versions/<mykg>/models` is one).
use super::test_fakes::thread_cpu;
use super::test_kit::{model_dir, pinned, strings};
use onnx::tokenizers::Tokenizer;
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL;
use orq_knowledge_search_2::knowledge::search::similarity::dot;
use orq_knowledge_transfer_1::knowledge::search::embedder::{KnowledgeEmbedKind, KnowledgeEmbedder};
use orq_knowledge_transfer_1::knowledge::search::text::{EmbeddingHeaderFields, chunk_body, embedding_header, embedding_passage};
use rt::{base64, fs, json, path, str16};
use serde_json::{Value, json};

/// the pinned model on onnxruntime-node: 384-d normalized vectors, semantically ordered across languages, fast when warm
#[rt::test]
#[ignore = "needs ORQUESTER_KG_MODEL_DIR"]
async fn the_pinned_model_on_onnxruntime() {
    let dir = model_dir();
    let embedder = pinned(dir);
    let load_started = thread_cpu();
    embedder.warm().await.unwrap();
    let load_ms = thread_cpu() - load_started;

    let queries = strings(["Ranking in ChatGPT", "Cómo aparecer en las respuestas de ChatGPT"]);
    let queries = embedder.embed(&queries, KnowledgeEmbedKind::Query).await.unwrap();
    let passages = strings([
        "How Cloudflare got cited by AI answer engines like Perplexity and Gemini",
        "Cap the daily budget while an ads campaign is in its learning phase",
    ]);
    let passages = embedder.embed(&passages, KnowledgeEmbedKind::Passage).await.unwrap();
    let (query, query_es, close, far) = (&queries[0], &queries[1], &passages[0], &passages[1]);
    assert_eq!(query.len(), 384);
    assert!((dot(query, query) - 1.0).abs() < 1e-4);
    assert!(dot(query, close) > dot(query, far), "close {} far {}", dot(query, close), dot(query, far));
    assert!(dot(query_es, close) > dot(query_es, far), "es: close {} far {}", dot(query_es, close), dot(query_es, far));

    let short = strings(["Alternatives pages convert well. Write one per competitor: [competitor] vs [you], with honest comparison tables."]);
    let mut timings = Vec::new();
    for _ in 0..20 {
        let started = thread_cpu();
        embedder.embed(&short, KnowledgeEmbedKind::Passage).await.unwrap();
        timings.push(thread_cpu() - started);
    }
    timings.sort_by(f64::total_cmp);
    let median = timings[10];
    assert!(median < load_ms, "warm median {median:.1} CPU ms must stay below cold model load {load_ms:.1} CPU ms");
    embedder.dispose().await;
}

/// contextual passages fit the pinned tokenizer's 512-token limit, including prefix and special tokens
#[rt::test]
#[ignore = "needs ORQUESTER_KG_MODEL_DIR"]
async fn contextual_passages_fit_the_token_limit() {
    let dir = model_dir();
    let read = |name: &str| path::join(&[&dir, &EMBEDDING_MODEL.id, name]);
    let definition = fs::read_file_to_string(&read("tokenizer.json")).await.unwrap();
    let config = fs::read_file_to_string(&read("tokenizer_config.json")).await.unwrap();
    let tokenizer = Tokenizer::new(&json::parse(&definition).unwrap(), &json::parse(&config).unwrap()).unwrap();
    let header_of = |title: &str, author: &str| {
        embedding_header(EmbeddingHeaderFields { title, author: Some(author), handle: Some("mariajose_growth"), kind: "article" })
    };
    let header = header_of("A fairly long title about paywalls, TikTok ads and landing pages that convert in 2026", "María José Fernández");
    let base36 = |mut n: u32| {
        let mut digits = Vec::new();
        loop {
            digits.push(char::from_digit(n % 36, 36).unwrap());
            n /= 36;
            if n == 0 {
                return digits.iter().rev().collect::<String>();
            }
        }
    };
    let bytes: Vec<u8> = (0..4_000_u64).map(|i| ((i * 2_654_435_761) % 256) as u8).collect();
    let hex = |i: u128| format!("{:0>16}", format!("{:x}", i * 0x9e37_79b9_7f4a_7c15)).repeat(4);
    let bodies = [
        (
            "minifiedJson",
            json::stringify(&Value::Array(
                (0..300_u32).map(|i| json!({ "id": format!("ke_{}", base36(i)), "v": f64::from(i) * 1.234, "ok": i % 3 == 0 })).collect(),
            )),
        ),
        ("base64", base64::encode(bytes)),
        ("hex", (1..=60).map(hex).collect::<Vec<_>>().join(" ")),
        ("chinese", "付费墙测试显示年度订阅的转化率更高。我们在抖音上投放广告，并优化了落地页。用户留存是关键指标。".repeat(40)),
        ("japanese", "ペイウォールのテストでは年間プランの転換率が高かった。TikTokで広告を出し、ランディングページを最適化した。".repeat(40)),
        ("symbols", "∑∫∂√∞≈≠≤≥±×÷∆∇∈∉∩∪⊂⊃⊆⊇∧∨¬⇒⇔∀∃".repeat(60)),
        ("emoji", "🚀🔥💯 Launch day! 🎉🎉🎉 👉 link in bio 🙏✨😂🤣❤️👍 ".repeat(60)),
        (
            "code",
            (0..120)
                .map(|i| format!("const v{i} = items.filter((x) => x.id !== {i}).map((x) => ({{ ...x, rank: x.rank * 2 }}));"))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        ("prose", "Las páginas de alternativas convierten bien. Write one per competitor, with honest comparison tables. ".repeat(80)),
    ];
    // A header at its cap: a 200-character CJK title and a 120-character author.
    let long_header = header_of(
        &str16::slice(&"付费墙测试显示年度订阅的转化率更高我们在抖音上投放广告并优化了落地页".repeat(7), 0, 200),
        &str16::slice(&"María José Fernández de la Cruz y Montenegro, Growth Lead at Example Corporation International ".repeat(2), 0, 120),
    );
    for (label, head) in [("header", &header), ("long header", &long_header)] {
        for (name, body) in &bodies {
            for span in chunk_body(body) {
                let passage = embedding_passage(head, &str16::slice(body, span.start as i64, span.end as i64));
                let tokens = tokenizer.encode(&format!("passage: {passage}")).unwrap().len();
                assert!(tokens <= 512, "{label}, {name}: {tokens} tokens");
            }
        }
    }
}

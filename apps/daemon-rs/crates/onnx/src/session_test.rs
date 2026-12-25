//! Against onnxruntime-node's own output (`tests/oracle/session.mjs`).
use super::*;
use rt_core::runtime::run_test;
use serde_json::{Value, json};

fn golden(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(format!("{}/tests/golden/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()).unwrap()
}
fn list(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
fn model(g: &Value, name: &str) -> Vec<u8> {
    let hex = g["models"][name].as_str().unwrap();
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect()
}
fn options() -> SessionOptions {
    SessionOptions {
        execution_providers: vec!["cpu".into()],
        intra_op_num_threads: Some(1),
        inter_op_num_threads: Some(1),
        graph_optimization_level: Some(GraphOptimizationLevel::All),
        ..Default::default()
    }
}
/// `[type, data, dims]` → a tensor.
fn tensor(v: &Value) -> Result<Tensor> {
    let (kind, data, dims) = (v[0].as_str().unwrap(), list(&v[1]), list(&v[2]).iter().map(|d| d.as_i64().unwrap()).collect::<Vec<_>>());
    macro_rules! ints {
        ($t:ty) => {
            data.iter().map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_owned).parse::<$t>().unwrap()).collect::<Vec<$t>>().into()
        };
    }
    let data: TensorData = match kind {
        "float32" => data.iter().map(|x| x.as_f64().unwrap() as f32).collect::<Vec<_>>().into(),
        "float64" => data.iter().map(|x| x.as_f64().unwrap()).collect::<Vec<_>>().into(),
        "string" => data.iter().map(|x| x.as_str().unwrap().to_owned()).collect::<Vec<_>>().into(),
        "int8" => ints!(i8),
        "int16" => ints!(i16),
        "uint16" | "float16" => ints!(u16),
        "int32" => ints!(i32),
        "uint32" => ints!(u32),
        "int64" => ints!(i64),
        "uint64" => ints!(u64),
        _ => ints!(u8),
    };
    Tensor::new(kind, data, &dims)
}
/// `Name: message`, as the generator records errors.
fn failure(e: Error) -> String {
    format!("{}: {}", e.name(), e.message())
}
fn metadata(values: Vec<ValueMetadata>) -> Value {
    let one = |v: ValueMetadata| match v.tensor {
        None => json!({ "name": v.name, "isTensor": false }),
        Some((kind, shape)) => {
            let dim = |d: Dimension| match d {
                Dimension::Fixed(n) => json!(n),
                Dimension::Symbolic(s) => json!(s),
            };
            json!({ "name": v.name, "isTensor": true, "type": kind, "shape": shape.into_iter().map(dim).collect::<Vec<_>>() })
        }
    };
    values.into_iter().map(one).collect()
}

#[test]
fn models_load_with_the_bindings_metadata_and_errors() {
    run_test(false, async {
        let g = golden("session.json");
        for (name, want) in g["loaded"].as_object().unwrap() {
            let got = match InferenceSession::create(model(&g, name), options()).await {
                Ok(s) => json!({ "inputs": metadata(s.input_metadata()), "outputs": metadata(s.output_metadata()) }),
                Err(e) => json!({ "error": failure(e) }),
            };
            assert_eq!(&got, want, "{name}");
        }
    });
}

#[test]
fn runs_give_the_bindings_results_and_errors() {
    run_test(false, async {
        let g = golden("session.json");
        for case in list(&g["runs"]) {
            let session = InferenceSession::create(model(&g, case["model"].as_str().unwrap()), options()).await.unwrap();
            let feeds = list(&case["feeds"]).iter().map(|f| (f[0].as_str().unwrap().to_owned(), tensor(&f[1]).unwrap())).collect();
            let fetches: Option<Vec<&str>> = case.get("fetches").map(|f| list(f).iter().map(|n| n.as_str().unwrap()).collect());
            let run_options = RunOptions {
                log_severity_level: case["options"]["logSeverityLevel"].as_u64().map(|n| n as u8),
                tag: case["options"]["tag"].as_str().map(str::to_owned),
            };
            match session.run_with(feeds, fetches.as_deref(), run_options).await {
                Ok(result) => {
                    let want: Vec<(String, Tensor)> =
                        list(&case["result"]).iter().map(|r| (r[0].as_str().unwrap().to_owned(), tensor(&r[1]).unwrap())).collect();
                    assert_eq!(result.into_iter().collect::<Vec<_>>(), want, "{}", case["model"]);
                }
                Err(e) => assert_eq!(json!(failure(e)), case["error"], "{}", case["model"]),
            }
        }
    });
}

#[test]
fn create_and_release_fail_as_the_package_does() {
    run_test(false, async {
        let g = golden("session.json");
        let want = &g["errors"];
        let quiet = || SessionOptions { log_severity_level: Some(4), ..Default::default() };
        let create = |options: SessionOptions| {
            let bytes = model(&g, "scalar");
            async move { InferenceSession::create(bytes, options).await.err().map(failure) }
        };
        let missing = InferenceSession::create("/nonexistent/model.onnx", quiet()).await.err().map(failure);
        assert_eq!(json!(missing), want["missingFile"]);
        let providers = |names: &[&str]| SessionOptions { execution_providers: names.iter().map(|s| s.to_string()).collect(), ..quiet() };
        assert_eq!(json!(create(providers(&["nope", "neither"])).await), want["providers"]);
        assert_eq!(json!(create(providers(&["nope", "cpu"])).await), want["someProviders"]);
        let extra = |key: &str, value: &str| SessionOptions { extra: IndexMap::from([(key.to_owned(), value.to_owned())]), ..quiet() };
        assert_eq!(json!(create(extra("a.b", "1")).await), want["severity"]);
        assert_eq!(json!(create(extra("", "1")).await), want["extraEmptyKey"]);

        let session = InferenceSession::create(model(&g, "scalar"), SessionOptions::default()).await.unwrap();
        session.release().await.unwrap();
        let feeds = IndexMap::from([("x".to_owned(), Tensor::new("float32", vec![1f32], &[]).unwrap())]);
        assert_eq!(json!(session.run(feeds).await.err().map(failure)), want["runAfterRelease"]);
        assert_eq!(json!(session.release().await.err().map(failure)), want["releaseTwice"]);
    });
}

#[test]
fn every_option_reaches_the_library() {
    run_test(false, async {
        let g = golden("session.json");
        let dir = tempfile::tempdir().unwrap();
        let (saved, source) = (dir.path().join("optimised.onnx"), dir.path().join("modèle.onnx"));
        std::fs::write(&source, model(&g, "scalar")).unwrap();
        let all = SessionOptions {
            enable_cpu_mem_arena: Some(false),
            enable_mem_pattern: Some(false),
            execution_mode: Some(ExecutionMode::Parallel),
            graph_optimization_level: Some(GraphOptimizationLevel::Basic),
            log_id: Some("test".into()),
            log_severity_level: Some(4),
            optimized_model_file_path: Some(saved.to_string_lossy().into_owned()),
            extra: IndexMap::from([("session.intra_op.allow_spinning".to_owned(), "0".to_owned())]),
            ..options()
        };
        let session = InferenceSession::create(source.as_path(), all).await.unwrap();
        assert!(saved.is_file());
        let feeds = IndexMap::from([("x".to_owned(), Tensor::new("float32", vec![2.5f32], &[]).unwrap())]);
        assert_eq!(session.run(feeds).await.unwrap()["y"].data.as_f32(), Some(&[-2.5f32][..]));
    });
}

#[test]
fn a_run_in_flight_survives_release() {
    run_test(false, async {
        let g = golden("session.json");
        let session = InferenceSession::create(model(&g, "scalar"), options()).await.unwrap();
        let feeds = IndexMap::from([("x".to_owned(), Tensor::new("float32", vec![1f32], &[]).unwrap())]);
        let same = session.clone();
        let running = rt_core::spawn(async move { same.run(feeds).await });
        session.release().await.unwrap();
        assert_eq!(running.await.unwrap()["y"].data.as_f32(), Some(&[-1f32][..]));
    });
}

#[test]
fn tensors_are_checked_as_the_package_does() {
    let g = golden("session.json");
    for case in list(&g["constructed"]) {
        let (input, want) = (&case[0], &case[1]);
        match (tensor(input), want.as_str()) {
            (Ok(got), None) => assert_eq!(got, tensor(want).unwrap()),
            (Err(e), Some(want)) => assert_eq!(failure(e), want),
            (got, _) => panic!("{input}: {got:?}, not {want}"),
        }
    }
    for (kind, want) in g["wrongArrays"].as_object().unwrap() {
        let data: TensorData = if kind == "float32" { vec![0u8].into() } else { vec![0f32].into() };
        assert_eq!(Tensor::new(kind, data, &[1]).err().map(failure).as_deref(), want.as_str());
    }
}

/// Node's binding cannot do this one (see the generator), so there is no golden.
#[test]
fn half_floats_pass_as_bits() {
    run_test(false, async {
        let session = InferenceSession::create(model(&golden("session.json"), "half"), options()).await.unwrap();
        let x = Tensor::new("float16", vec![0u16, 15360, 31743], &[3]).unwrap();
        assert_eq!(session.run(IndexMap::from([("x".to_owned(), x.clone())])).await.unwrap()["y"], x);
    });
}

/// `t.mock.method(InferenceSession, "create", …)`, as `embedder.test.ts` does.
#[test]
fn create_can_be_replaced_on_this_thread() {
    struct Fake;
    #[async_trait(?Send)]
    impl InferenceSessionHandler for Fake {
        fn input_names(&self) -> Vec<String> {
            vec!["input_ids".into()]
        }
        fn output_names(&self) -> Vec<String> {
            vec!["last_hidden_state".into()]
        }
        async fn run(&self, feeds: IndexMap<String, Tensor>, _: Vec<String>, _: RunOptions) -> Result<IndexMap<String, Tensor>> {
            let dims = &feeds["input_ids"].dims;
            Ok(IndexMap::from([("last_hidden_state".into(), Tensor::new("float32", vec![0.5f32; 2], dims)?)]))
        }
        async fn dispose(&self) -> Result<()> {
            Ok(())
        }
    }
    run_test(false, async {
        {
            let _guard = crate::testing::mock_create(|_, options| {
                assert_eq!(options.execution_providers, ["cpu"]);
                Box::pin(async { Ok(InferenceSession::from_handler(Fake)) })
            });
            let session = InferenceSession::create("/nowhere", options()).await.unwrap();
            let feeds = IndexMap::from([("input_ids".to_owned(), Tensor::new("int64", vec![1i64, 2], &[1, 2]).unwrap())]);
            assert_eq!(session.run(feeds).await.unwrap()["last_hidden_state"].dims, [1, 2]);
            assert!(session.run(IndexMap::new()).await.is_err());
        }
        assert!(InferenceSession::create("/nowhere", options()).await.is_err());
    });
}

/// With `ORQUESTER_KG_MODEL_DIR` (as the TS suite's model tests): the embedding model, text to numbers.
#[test]
fn the_real_model_gives_nodes_numbers() {
    let Some(dir) = std::env::var_os("ORQUESTER_KG_MODEL_DIR") else { return };
    let dir = std::path::Path::new(&dir).join("Xenova/multilingual-e5-small");
    let path = dir.join("onnx/model_quantized.onnx");
    if !path.is_file() {
        return;
    }
    run_test(false, async move {
        let g = golden("multilingual-e5-small.hidden.json");
        let read = |f: &str| serde_json::from_slice::<Value>(&std::fs::read(dir.join(f)).unwrap()).unwrap();
        let tokenizer = crate::tokenizers::Tokenizer::new(&read("tokenizer.json"), &read("tokenizer_config.json")).unwrap();
        let session = InferenceSession::create(path, options()).await.unwrap();
        assert_eq!(metadata(session.input_metadata()), g["inputs"]);
        assert_eq!(metadata(session.output_metadata()), g["outputs"]);
        for case in list(&g["texts"]) {
            let ids = tokenizer.encode(case["text"].as_str().unwrap()).unwrap().ids;
            assert_eq!(json!(ids), case["ids"]);
            let (n, dims) = (ids.len(), [1, ids.len() as i64]);
            let feeds = IndexMap::from([
                ("input_ids".to_owned(), Tensor::new("int64", ids, &dims).unwrap()),
                ("attention_mask".to_owned(), Tensor::new("int64", vec![1i64; n], &dims).unwrap()),
                ("token_type_ids".to_owned(), Tensor::new("int64", vec![0i64; n], &dims).unwrap()),
            ]);
            let hidden = &session.run(feeds).await.unwrap()["last_hidden_state"];
            assert_eq!(json!(hidden.dims), case["shape"]);
            let got = hidden.data.as_f32().unwrap();
            // Equal on the CPU that made the golden; another picks other kernels, so allow rounding.
            for (got, want) in got.iter().zip(list(&case["first"])) {
                assert!((f64::from(*got) - want.as_f64().unwrap()).abs() < 1e-3, "{got} {want}");
            }
            let sum: f64 = got.iter().map(|x| f64::from(*x)).sum();
            assert!((sum - case["sum"].as_f64().unwrap()).abs() < 0.5, "{sum}");
        }
    });
}

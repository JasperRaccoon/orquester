//! Against what the npm package gives for the same tiny models (`tests/oracle/generate.mjs`).
use super::*;
use crate::ffi::LAYOUTS;
use rt_core::abort::AbortController;
use rt_core::promise::tick;
use rt_core::runtime::run_test;
use rt_core::{Error, Result, spawn};
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

fn golden(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(golden_path(name)).unwrap()).unwrap()
}
fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name)
}
fn list(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
/// The tiny models, unpacked.
struct Models(tempfile::TempDir);
impl Models {
    fn unpack() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["vad", "whisper", "transducer"] {
            let mut bytes = Vec::new();
            let packed = std::fs::read(golden_path(&format!("{name}.gguf.gz"))).unwrap();
            flate2::read::GzDecoder::new(&packed[..]).read_to_end(&mut bytes).unwrap();
            std::fs::write(dir.path().join(format!("{name}.gguf")), bytes).unwrap();
        }
        std::fs::write(dir.path().join("garbage.gguf"), "not a model").unwrap();
        Self(dir)
    }
    fn dir(&self) -> String {
        self.0.path().to_string_lossy().into_owned()
    }
    async fn load(&self, name: &str) -> Result<TranscribeModel> {
        self.load_with(name, false).await
    }
    async fn load_with(&self, name: &str, metadata_only: bool) -> Result<TranscribeModel> {
        let options = ModelOptions { backend: Some(Backend::Cpu), metadata_only, no_mmap: false };
        TranscribeModel::load(&format!("{}/{name}.gguf", self.dir()), options).await
    }
}
/// Silence, a tone, silence: the generator's clip.
fn clip(n: usize) -> Vec<f32> {
    (0..n).map(|i| if (8000..20000).contains(&i) { ((i as f64 * 0.05).sin() * 0.3) as f32 } else { 0. }).collect()
}

fn transcript(t: &Transcript) -> Value {
    json!({
        "text": t.text, "rawText": t.raw_text, "language": t.language, "timestampKind": t.timestamp_kind.as_str(),
        "segments": t.segments.iter().map(|s| json!({
            "text": s.text, "t0Ms": s.t0_ms, "t1Ms": s.t1_ms, "firstWord": s.first_word, "nWords": s.n_words, "firstToken": s.first_token, "nTokens": s.n_tokens, "speakerId": s.speaker_id,
        })).collect::<Vec<_>>(),
        "speakerSegments": t.speaker_segments.iter().map(|s| json!({ "t0Ms": s.t0_ms, "t1Ms": s.t1_ms, "speakerId": s.speaker_id, "p": s.p })).collect::<Vec<_>>(),
        "words": t.words.iter().map(|w| json!({ "text": w.text, "t0Ms": w.t0_ms, "t1Ms": w.t1_ms, "segIndex": w.seg_index, "firstToken": w.first_token, "nTokens": w.n_tokens })).collect::<Vec<_>>(),
        "tokens": t.tokens.iter().map(|t| json!({ "text": t.text, "id": t.id, "p": t.p, "t0Ms": t.t0_ms, "t1Ms": t.t1_ms, "segIndex": t.seg_index, "wordIndex": t.word_index })).collect::<Vec<_>>(),
    })
}
fn result(r: TranscriptionResult) -> Value {
    let mut v = transcript(&r);
    v["aborted"] = r.aborted.into();
    v["truncated"] = r.truncated.into();
    v
}
fn failure(e: &Error, dir: &str) -> Value {
    let e = e.downcast_ref::<TranscribeError>().expect("a TranscribeError");
    let message = if dir.is_empty() { e.message.clone() } else { e.message.replace(dir, "<dir>") };
    let mut v = json!({ "error": e.class, "message": message, "status": e.status });
    if let Some(p) = &e.partial_result {
        v["partial"] = result((**p).clone());
    }
    v
}
/// The value, or the error as the generator records it.
fn outcome<T>(r: Result<T>, dir: &str, f: impl FnOnce(T) -> Value) -> Value {
    r.map_or_else(|e| failure(&e, dir), f)
}
fn nothing<T>(_: T) -> Value {
    Value::Null
}
fn update(u: StreamUpdate) -> Value {
    json!({
        "resultChanged": u.result_changed, "isFinal": u.is_final, "revision": u.revision, "inputReceivedMs": u.input_received_ms, "audioCommittedMs": u.audio_committed_ms,
        "bufferedMs": u.buffered_ms, "committedChanged": u.committed_changed, "tentativeChanged": u.tentative_changed,
    })
}
fn text(t: StreamText) -> Value {
    json!({ "full": t.full, "committed": t.committed, "tentative": t.tentative })
}
fn vad_result(r: VadResult) -> Value {
    json!({
        "probs": r.probs, "firstFrame": r.first_frame, "segments": r.segments.iter().map(|s| json!({ "startSample": s.start_sample, "endSample": s.end_sample })).collect::<Vec<_>>(),
    })
}
/// Equal, but for the rounding another CPU's kernels give.
#[track_caller]
fn same(got: &Value, want: &Value, what: &str) {
    fn close(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Number(a), Value::Number(b)) => (a.as_f64().unwrap() - b.as_f64().unwrap()).abs() < 1e-3,
            (Value::Array(a), Value::Array(b)) => a.len() == b.len() && a.iter().zip(b).all(|(a, b)| close(a, b)),
            (Value::Object(a), Value::Object(b)) => a.len() == b.len() && a.iter().all(|(k, v)| b.get(k).is_some_and(|w| close(v, w))),
            _ => a == b,
        }
    }
    assert!(close(got, want), "{what}\n got  {got}\n want {want}");
}

/// The JavaScript value of a string union.
fn parse<T: Copy>(v: &Value, all: &[T], name: fn(T) -> &'static str) -> Option<T> {
    v.as_str().map(|s| *all.iter().find(|t| name(**t) == s).unwrap_or_else(|| panic!("{s}")))
}
fn string(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}
fn family(v: &Value) -> Option<FamilyExtension> {
    let (int, float) = (|k: &str| v[k].as_i64().map(|n| n as i32), |k: &str| v[k].as_f64().map(|n| n as f32));
    Some(match v["kind"].as_str()? {
        "whisper" => FamilyExtension::Whisper(WhisperRunOptions {
            initial_prompt: string(&v["initialPrompt"]),
            condition_on_prev_tokens: v["conditionOnPrevTokens"].as_bool(),
            temperature: float("temperature"),
            temperature_inc: float("temperatureInc"),
            compression_ratio_thold: float("compressionRatioThold"),
            logprob_thold: float("logprobThold"),
            no_speech_thold: float("noSpeechThold"),
            max_prev_context_tokens: int("maxPrevContextTokens"),
            seed: int("seed").map(|n| n as u32),
            max_initial_timestamp: float("maxInitialTimestamp"),
        }),
        "moonshine" => FamilyExtension::Moonshine { min_decode_interval_ms: int("minDecodeIntervalMs") },
        "parakeet" => FamilyExtension::Parakeet { att_context_right: int("attContextRight") },
        "parakeet_buffered" => FamilyExtension::ParakeetBuffered { left_ms: int("leftMs"), chunk_ms: int("chunkMs"), right_ms: int("rightMs") },
        "voxtral" => FamilyExtension::Voxtral { num_delay_tokens: int("numDelayTokens"), min_decode_interval_ms: int("minDecodeIntervalMs") },
        other => panic!("{other}"),
    })
}
fn options(o: &Value) -> TranscribeOptions {
    TranscribeOptions {
        task: parse(&o["task"], Task::ALL, Task::as_str),
        language: string(&o["language"]),
        target_language: string(&o["targetLanguage"]),
        timestamps: parse(&o["timestamps"], TimestampKind::ALL, TimestampKind::as_str),
        pnc: parse(&o["pnc"], Mode::ALL, Mode::as_str),
        itn: parse(&o["itn"], Mode::ALL, Mode::as_str),
        diarize: parse(&o["diarize"], Mode::ALL, Mode::as_str),
        transcript_style: parse(&o["transcriptStyle"], TranscriptStyle::ALL, TranscriptStyle::as_str),
        keep_special_tags: o["keepSpecialTags"].as_bool(),
        vocabulary: o["vocabulary"].as_array().into_iter().flatten().filter_map(string).collect(),
        prompt: string(&o["prompt"]),
        prefix: string(&o["prefix"]),
        spec_k_drafts: o["specKDrafts"].as_i64().map(|n| n as i32),
        family: family(&o["family"]),
        commit_policy: parse(&o["commitPolicy"], CommitPolicy::ALL, CommitPolicy::as_str),
        stable_prefix_agreement_n: o["stablePrefixAgreementN"].as_u64().map(|n| n as u32),
        signal: None,
    }
}
fn plain() -> TranscribeOptions {
    options(&json!({ "timestamps": "none" }))
}

#[test]
fn structs_and_numbers_are_the_headers() {
    let g = golden("layout.json");
    for l in LAYOUTS {
        let want = &g["layouts"][l.name];
        assert_eq!(json!({ "size": l.size, "align": l.align }), json!({ "size": want["size"], "align": want["align"] }), "{}", l.name);
        let offsets: serde_json::Map<String, Value> = l.offsets.iter().map(|(f, o)| ((*f).to_owned(), json!(o))).collect();
        assert_eq!(&Value::Object(offsets), &want["offsets"], "{}", l.name);
        assert_eq!(l.id.map(Value::from), g["ids"].get(l.name).cloned(), "{}", l.name);
    }
    let constants = &g["constants"];
    let check = |prefix: &str, name: &str, raw: i64| {
        let name = format!("TRANSCRIBE_{prefix}_{}", name.to_uppercase());
        assert_eq!(constants[&name], raw, "{name}");
    };
    macro_rules! unions {
        ($($t:ident $($prefix:literal)*;)*) => { $($(<$t>::ALL.iter().for_each(|v| check($prefix, v.as_str(), v.raw().into()));)*)* };
    }
    unions! {
        Backend "BACKEND"; KvType "KV_TYPE"; Task "TASK"; TimestampKind "TIMESTAMPS"; Mode "PNC_MODE" "ITN_MODE" "DIARIZE_MODE"; TranscriptStyle "TRANSCRIPT_STYLE";
        Feature "FEATURE"; Role "ROLE"; CommitPolicy "STREAM_COMMIT"; StreamState "STREAM";
    }
    DeviceType::ALL.iter().filter(|d| **d != DeviceType::Unknown).for_each(|d| check("DEVICE_TYPE", d.as_str(), d.raw().into()));
    for (kind, name) in [
        ("whisper", "WHISPER_RUN"),
        ("moonshine", "MOONSHINE_STREAMING_STREAM"),
        ("parakeet", "PARAKEET_STREAM"),
        ("parakeet_buffered", "PARAKEET_BUFFERED_STREAM"),
        ("voxtral", "VOXTRAL_REALTIME_STREAM"),
    ] {
        check("EXT_KIND", name, family(&json!({ "kind": kind })).unwrap().ext_kind().into());
    }
    assert_eq!(constants["PUBLIC_HEADER_HASH"], ffi::PUBLIC_HEADER_HASH);
}

#[test]
fn models_describe_themselves_as_in_javascript() {
    run_test(false, async {
        let (g, models) = (golden("results.json"), Models::unpack());
        let dir = models.dir();
        for (name, want) in g["info"].as_object().unwrap() {
            let m = match name.as_str() {
                "metadataOnly" => models.load_with("whisper", true).await,
                _ => models.load(name).await,
            }
            .unwrap();
            let capabilities = |c: Capabilities| {
                json!({
                    "nativeSampleRate": c.native_sample_rate, "languages": c.languages, "translateTargetLanguages": c.translate_target_languages, "maxTimestampKind": c.max_timestamp_kind.as_str(),
                    "supportsLanguageDetect": c.supports_language_detect, "supportsTranslate": c.supports_translate, "supportsStreaming": c.supports_streaming,
                    "supportsSpecDecode": c.supports_spec_decode, "maxAudioMs": c.max_audio_ms,
                })
            };
            let kinds = ["whisper", "moonshine", "parakeet", "parakeet_buffered", "voxtral"];
            let got = json!({
                "capabilities": outcome(m.capabilities(), &dir, capabilities),
                "roles": m.roles().unwrap().into_iter().map(Role::as_str).collect::<Vec<_>>(),
                "arch": m.arch().unwrap(), "variant": m.variant().unwrap(), "backend": m.backend().unwrap(),
                "device": outcome(m.device(), &dir, |d| json!({ "deviceType": d.device_type.as_str(), "name": d.name, "kind": d.kind })),
                "vadInfo": outcome(m.vad_info(), &dir, |i| json!({ "sampleRate": i.sample_rate, "frameSamples": i.frame_samples })),
                "supports": Feature::ALL.iter().filter(|f| m.supports(**f).unwrap()).map(|f| f.as_str()).collect::<Vec<_>>(),
                "accepts": kinds.into_iter().filter(|k| m.accepts(&family(&json!({ "kind": k })).unwrap()).unwrap()).collect::<Vec<_>>(),
                "session": outcome(m.create_session(&SessionOptions::default()), &dir, nothing),
                "vadSession": outcome(m.create_vad_session(&VadSessionOptions::default()), &dir, nothing),
            });
            same(&got, want, name);
        }
    });
}

#[test]
fn runs_give_the_packages_transcripts_and_errors() {
    run_test(false, async {
        let (g, models, pcm) = (golden("results.json"), Models::unpack(), clip(32000));
        let dir = models.dir();
        for case in list(&g["runs"]) {
            let m = models.load(case["model"].as_str().unwrap()).await.unwrap();
            let got = outcome(m.transcribe(&pcm, options(&case["options"])).await, &dir, result);
            same(&got, &case["result"], &format!("{} {}", case["model"], case["options"]));
        }
        let e = &g["errors"];
        assert_eq!(outcome(models.load("nope").await, &dir, nothing), e["missing"]);
        assert_eq!(outcome(models.load("garbage").await, &dir, nothing), e["garbage"]);
        let m = models.load("whisper").await.unwrap();
        let aborted = AbortController::new();
        aborted.abort();
        let options = TranscribeOptions { signal: Some(aborted.signal()), ..Default::default() };
        assert_eq!(outcome(m.transcribe(&pcm, options).await, &dir, result), e["aborted"]);
        assert_eq!(outcome(m.transcribe(&[], plain()).await, &dir, result), e["empty"]);
        assert_eq!(outcome(m.transcribe(&[f32::NAN, 1.], TranscribeOptions::default()).await, &dir, result), e["notFinite"]);

        let limits = |l: SessionLimits| json!({ "effectiveNCtx": l.effective_n_ctx, "effectiveMaxAudioMs": l.effective_max_audio_ms, "maxKvBytes": l.max_kv_bytes });
        let session = m.create_session(&SessionOptions::default()).unwrap();
        session.dispose();
        let got = [outcome(session.run(&pcm, plain()).await, &dir, result), outcome(session.limits(), &dir, limits), Value::Null];
        session.dispose();
        assert_eq!(json!(got), e["disposedSession"]);
        let other = m.create_session(&SessionOptions { kv_type: Some(KvType::F32), n_ctx: Some(32), n_threads: None }).unwrap();
        assert_eq!(outcome(other.limits(), &dir, limits), g["limits"]);
        m.dispose();
        let got = [
            outcome(m.capabilities(), &dir, nothing),
            outcome(m.create_session(&SessionOptions::default()), &dir, nothing),
            outcome(other.run(&pcm, plain()).await, &dir, result),
            Value::Null,
        ];
        m.dispose();
        assert_eq!(json!(got), e["disposedModel"]);
    });
}

fn state(s: &Stream) -> Value {
    let last = s.last_status().unwrap().map(|e| failure(&e, ""));
    json!({ "text": text(s.text().unwrap()), "state": s.state().unwrap().as_str(), "revision": s.revision().unwrap(), "lastStatus": last })
}

#[test]
fn streams_give_the_packages_updates() {
    run_test(false, async {
        let (g, models, pcm) = (golden("results.json"), Models::unpack(), clip(32000));
        let run = async |model: &str, options: TranscribeOptions, chunk: usize| -> Result<Value> {
            let session = models.load(model).await?.create_session(&SessionOptions { n_threads: Some(1), ..Default::default() })?;
            let s = session.stream(options).await?;
            let mut steps = vec![state(&s)];
            for part in pcm.chunks(chunk) {
                steps.push(json!([update(s.feed(part).await?), state(&s)]));
            }
            steps.push(json!([update(s.finalize().await?), state(&s)]));
            steps.push(transcript(&s.snapshot()?));
            steps.push(outcome(s.feed(&pcm).await, "", update));
            Ok(steps.into())
        };
        let cases = [
            ("plain", "transducer", json!({ "timestamps": "none" }), 8000),
            ("right", "transducer", json!({ "timestamps": "none", "language": "en", "family": { "kind": "parakeet", "attContextRight": 3 } }), 2560),
            ("stable", "transducer", json!({ "commitPolicy": "on_finalize", "stablePrefixAgreementN": 3 }), 16000),
            ("buffered", "transducer", json!({ "family": { "kind": "parakeet_buffered", "chunkMs": 560, "rightMs": 560 } }), 16000),
            ("wrongSlot", "transducer", json!({ "family": { "kind": "whisper" } }), 16000),
            ("unsupported", "whisper", json!({}), 16000),
        ];
        assert_eq!(cases.len(), g["streams"].as_object().unwrap().len());
        for (name, model, o, chunk) in cases {
            same(&outcome(run(model, options(&o), chunk).await, "", |v| v), &g["streams"][name], name);
        }
    });
}

#[test]
fn speech_is_found_where_the_package_finds_it() {
    run_test(false, async {
        let (g, models, pcm) = (golden("results.json"), Models::unpack(), clip(32000));
        let want = &g["vad"];
        let vad = models.load("vad").await.unwrap().create_vad_session(&VadSessionOptions { n_threads: Some(1) }).unwrap();
        same(&vad_result(vad.run(&pcm, VadOptions::default()).await.unwrap()), &want["run"], "run");
        let options = VadOptions {
            signal: None,
            threshold: Some(0.55),
            neg_threshold: Some(0.5),
            min_speech_ms: Some(32),
            min_silence_ms: Some(32),
            speech_pad_ms: Some(0),
            max_speech_ms: Some(320),
        };
        same(&vad_result(vad.run(&pcm, options).await.unwrap()), &want["options"], "options");
        let mut stream = Vec::new();
        for n in [500, 100, 0, 4000, 1] {
            stream.push(vad.stream_feed(&pcm[7000..7000 + n]).await.unwrap());
        }
        stream.push(vad.stream_flush().await.unwrap());
        stream.push(vad.stream_feed(&pcm[..600]).await.unwrap());
        vad.stream_reset().await.unwrap();
        stream.push(vad.stream_feed(&pcm[..600]).await.unwrap());
        stream.push(vad.stream_flush().await.unwrap());
        stream.push(vad.stream_flush().await.unwrap());
        same(&stream.into_iter().map(vad_result).collect(), &want["stream"], "stream");
        assert!(vad.timings().unwrap().load_ms > 0.);
        assert_eq!(outcome(vad.stream_feed(&[1., f32::NAN]).await, "", vad_result), want["notFinite"]);
        let aborted = AbortController::new();
        aborted.abort();
        assert_eq!(outcome(vad.stream_feed_with(&pcm, Some(aborted.signal())).await, "", vad_result), want["aborted"]);
        assert_eq!(outcome(vad.run(&[], VadOptions::default()).await, "", vad_result), want["empty"]);
    });
}

/// Who goes first, what is refused meanwhile, and what a disposal does to calls already asked for.
#[test]
fn calls_queue_and_end_as_in_the_package() {
    run_test(false, async {
        let (g, models, pcm) = (golden("results.json"), Models::unpack(), clip(32000));
        let want = &g["order"];
        let m = models.load("transducer").await.unwrap();
        let session = || m.create_session(&SessionOptions::default()).unwrap();
        let start = |s: &Session, o: TranscribeOptions| {
            let (s, pcm) = (s.clone(), pcm.clone());
            spawn(async move { s.run(&pcm, o).await })
        };
        let feed = |s: &std::rc::Rc<Stream>| {
            let (s, pcm) = (s.clone(), pcm.clone());
            spawn(async move { s.feed(&pcm).await })
        };
        let stream = async |s: &Session, o: TranscribeOptions| std::rc::Rc::new(s.stream(o).await.unwrap());
        let (a, b) = (session(), session());

        let s = stream(&a, plain()).await;
        let busy = [
            outcome(b.run(&pcm, plain()).await, "", result),
            outcome(b.stream(plain()).await, "", nothing),
            outcome(a.run(&pcm, plain()).await, "", result),
        ];
        assert_eq!(json!(busy), want["busy"]);

        let feeding = feed(&s);
        while a.limits().is_ok() {
            tick().await;
        }
        let refused = "cannot read stream text while feed()/finalize() is in flight; await it first";
        assert_eq!(s.text().unwrap_err().message(), refused);
        s.reset();
        let after = start(&b, plain());
        let got = [
            outcome(feeding.await, "", update),
            outcome(after.await, "", result),
            s.state().unwrap().as_str().into(),
            s.text().unwrap().full.into(),
            outcome(s.feed(&pcm).await, "", update),
            outcome(s.snapshot(), "", |t| transcript(&t)),
        ];
        assert_eq!(json!(got), want["fedThenReset"]);

        let s1 = stream(&a, TranscribeOptions::default()).await;
        let first = update(s1.finalize().await.unwrap());
        let s2 = stream(&a, TranscribeOptions::default()).await;
        s1.reset();
        let got = [first, outcome(s1.text(), "", text), outcome(s1.feed(&pcm).await, "", update), Value::Null, s2.state().unwrap().as_str().into()];
        assert_eq!(json!(got), want["replaced"]);

        let (last, late) = (feed(&s2), start(&b, TranscribeOptions::default()));
        a.dispose();
        let got = [
            outcome(last.await, "", update),
            outcome(late.await, "", result),
            outcome(s2.text(), "", text),
            outcome(b.run(&pcm, plain()).await, "", result),
        ];
        assert_eq!(json!(got), want["disposed"]);

        let running = start(&b, plain());
        b.dispose();
        assert_eq!(outcome(running.await, "", result), want["disposedBeforeItsTurn"]);
        let c = session();
        let still_runs = start(&c, plain());
        while c.limits().is_ok() {
            tick().await;
        }
        m.dispose();
        assert_eq!(outcome(still_runs.await, "", result), want["disposedDuring"]);
    });
}

/// A caller that stops waiting does not let the next call in early, nor leave the model locked.
#[test]
fn a_dropped_call_still_holds_its_turn() {
    run_test(false, async {
        let (models, pcm) = (Models::unpack(), clip(32000));
        let session = models.load("transducer").await.unwrap().create_session(&SessionOptions::default()).unwrap();
        {
            let mut call = std::pin::pin!(session.run(&pcm, plain()));
            while session.limits().is_ok() {
                assert!(std::future::poll_fn(|cx| std::task::Poll::Ready(call.as_mut().poll(cx))).await.is_pending());
                tick().await;
            }
        }
        assert!(session.limits().is_err());
        assert_eq!(session.run(&pcm, plain()).await.unwrap().text, "Hello live wörld.");
    });
}

#[test]
fn a_signal_stops_a_run_in_flight() {
    run_test(false, async {
        let models = Models::unpack();
        let session = models.load("whisper").await.unwrap().create_session(&SessionOptions::default()).unwrap();
        let controller = AbortController::new();
        let options = TranscribeOptions { signal: Some(controller.signal()), ..plain() };
        // Ten half-minute windows: the first poll of the callback after the abort is long before the end.
        let (same, pcm) = (session.clone(), clip(16000 * 300));
        let running = spawn(async move { same.run(&pcm, options).await });
        while session.was_aborted().is_ok() {
            tick().await;
        }
        controller.abort();
        let e = running.await.unwrap_err();
        assert_eq!((e.name(), e.message()), ("Aborted", "run aborted"));
        assert!(e.downcast_ref::<TranscribeError>().unwrap().partial_result.as_ref().unwrap().aborted);
        assert!(session.was_aborted().unwrap());
    });
}

#[test]
fn the_library_is_found_as_the_package_does() {
    use crate::loader::resolve_provider;
    let installed = PathBuf::from(artifact_dir().unwrap());
    assert!(installed.join("contract.json").is_file());

    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("lib.so").to_string_lossy().into_owned();
    rt_core::env::set("TRANSCRIBE_LIBRARY", missing.clone());
    assert_eq!(artifact_dir().unwrap_err().message(), format!("TRANSCRIBE_LIBRARY points at a missing file: {missing}"));
    std::fs::write(&missing, "").unwrap();
    assert_eq!(artifact_dir().unwrap(), dir.path().to_string_lossy());
    rt_core::env::delete("TRANSCRIBE_LIBRARY");

    let resolve = |contract: Option<&str>| {
        if let Some(c) = contract {
            std::fs::write(dir.path().join("contract.json"), c).unwrap();
        }
        let e = resolve_provider(dir.path().to_owned(), "@transcribe-cpp/x").err().unwrap();
        (e.name().to_owned(), e.message().replace(&*dir.path().to_string_lossy(), "<dir>"))
    };
    let unreadable = "provider @transcribe-cpp/x is missing a readable contract.json at <dir>/contract.json: \
                      Error: ENOENT: no such file or directory, open '<dir>/contract.json'";
    assert_eq!(resolve(None), ("BackendError".into(), unreadable.into()));
    let hash = "provider @transcribe-cpp/x was built against header hash abc but this binding expects bbf5386cbd965136. Reinstall matching packages.";
    assert_eq!(resolve(Some(r#"{"header_hash":"abc"}"#)), ("AbiError".into(), hash.into()));
    let version = "provider @transcribe-cpp/x is version 0.7.0 but this binding is 0.6.0. Pre-1.0 requires an exact base-version match.";
    assert_eq!(resolve(Some(r#"{"header_hash":"bbf5386cbd965136","version":"0.7.0"}"#)), ("VersionMismatch".into(), version.into()));
    assert_eq!(resolve(Some(r#"{"header_hash":"bbf5386cbd965136","version":"0.6.0.post1"}"#)).0, "BackendError");
}

/// With `ORQUESTER_SPEECH_MODEL_DIR` (the files of `speech/models.ts` and whisper.cpp's `jfk.wav`).
#[test]
fn real_models_say_what_they_say_in_node() {
    let Some(dir) = std::env::var_os("ORQUESTER_SPEECH_MODEL_DIR").map(PathBuf::from) else { return };
    let Ok(wav) = std::fs::read(dir.join("jfk.wav")) else { return };
    run_test(false, async move {
        let g = golden("real.json");
        let start = wav.windows(4).position(|w| w == b"data").unwrap() + 8;
        let pcm: Vec<f32> = wav[start..].chunks_exact(2).map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.).collect();
        let load = async |name: &str| {
            let options = ModelOptions { backend: Some(Backend::Cpu), ..Default::default() };
            TranscribeModel::load(&dir.join(name).to_string_lossy(), options).await.unwrap()
        };
        let vad = load("silero-vad-v6.2-F32.gguf").await.create_vad_session(&VadSessionOptions { n_threads: Some(1) }).unwrap();
        same(&vad_result(vad.run(&pcm, VadOptions::default()).await.unwrap()), &g["vad"], "vad");
        let small = load("whisper-small-Q8_0.gguf").await;
        let english = || TranscribeOptions { language: Some("en".into()), ..plain() };
        same(&result(small.transcribe(&pcm, english()).await.unwrap()), &g["small"], "small");
        let nemotron = load("nemotron-3.5-asr-streaming-0.6b-Q8_0.gguf").await;
        assert_eq!(json!(nemotron.capabilities().unwrap().languages), g["nemotron"]["capabilities"]["languages"]);
        let session = nemotron.create_session(&SessionOptions { n_threads: Some(4), ..Default::default() }).unwrap();
        let stream = session.stream(english()).await.unwrap();
        for (part, want) in pcm.chunks(16000).zip(list(&g["nemotron"]["texts"])) {
            stream.feed(part).await.unwrap();
            assert_eq!(&text(stream.text().unwrap()), want);
        }
        stream.finalize().await.unwrap();
        assert_eq!(text(stream.text().unwrap()), g["nemotron"]["final"]);
    });
}

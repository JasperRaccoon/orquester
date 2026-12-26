//! The pipe between engine and worker (TS uses Node's IPC channel). The worker itself needs the native library and its models.
use super::*;

/// Requests survive the pipe however it cuts them.
#[test]
fn frames_survive_any_cut() {
    let requests = [
        WorkerRequest::Load { path: "/m/small.gguf".into(), vad_path: "/m/vad.gguf".into(), cpu_only: true },
        WorkerRequest::Start(SpeechOptions::default()),
        WorkerRequest::Audio { pcm: vec![0.5, -1.0, f32::MIN_POSITIVE] },
        WorkerRequest::Audio { pcm: vec![] },
        WorkerRequest::Finish,
    ];
    let bytes: Vec<u8> = requests.iter().flat_map(encode_request).collect();
    for size in [1, 2, 7, bytes.len()] {
        let mut reader = FrameReader::default();
        let frames: Vec<_> = bytes.chunks(size).flat_map(|chunk| reader.push(chunk)).collect();
        let read: Vec<_> = frames.iter().map(|(kind, payload)| decode_request(*kind, payload).unwrap()).collect();
        assert_eq!(read, requests, "chunks of {size} bytes");
    }
    let reply = WorkerReply { ok: true, text: Some("hola".into()) };
    assert_eq!(decode_reply(&FrameReader::default().push(&encode_reply(&reply))[0].1).unwrap(), reply);
}

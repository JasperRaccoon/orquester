//! Port of apps/daemon/src/speech/socket.ts
use super::engine::SpeechSessions;
use orq_api_5::api_pkg::{SPEECH_LANGUAGES, SpeechModel};
use std::rc::Rc;
use ws::WebSocket;
use zod::{Schema, z};

fn model() -> Schema {
    z::enum_(SpeechModel::ALL.iter().map(|model| model.as_str()))
}

zod::schema! {
    /// A `SpeechCommand`, strictly.
    static COMMAND = z::discriminated_union("type", [
        z::object([("type", z::literal("prepare")), ("model", model()), ("cpuOnly", z::boolean()), ("download", z::boolean())]).strict(),
        z::object([
            ("type", z::literal("start")),
            ("model", model()),
            ("cpuOnly", z::boolean()),
            ("language", z::enum_(SPEECH_LANGUAGES.iter().map(|language| language.as_str()))),
            ("filterSilence", z::boolean()),
        ])
        .strict(),
        z::object([("type", z::literal("finish"))]).strict(),
    ]);
}

/// Serves one dictation over `socket`: a [`super::engine::SpeechEngine`] is the `engine`. The client may pipeline frames up to the
/// acknowledgement window; they are decoded, and the recording finished, in order.
pub fn serve_speech(socket: &WebSocket, engine: Rc<dyn SpeechSessions>) {
    todo!("{:?} {}", socket.ready_state(), Rc::strong_count(&engine))
}

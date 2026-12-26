//! orq-adapter-grok-2: port of 9 TypeScript modules (see plan/PORTMAP.tsv): the Grok normaliser (provider frames to runtime events)
//! and its concerns, the history projection and the session-tool wiring. The ACP catalog and the readers are in
//! `orq-adapter-grok-1`, the session and the process in `-3`.
//!
//! Frames enter as the JSON they came as (`&Value`): `raw.payload` hands on the whole frame, which the typed catalog would trim.
//!
//! The normaliser's state is shared by plain functions over `&GrokNormalizerState`, each field its own `Cell` or `RefCell`. What a
//! TS function reaches by reference (a track, a launch, a child) is an `Rc` taken out of its map: copy it out, drop the map's
//! borrow, and only then build an event, because `event` calls the host's `stamp` and `active_turn_id`.
pub mod agent_host {
    pub mod adapters {
        pub mod grok {
            pub mod background_tasks;
            pub mod history;
            pub mod loops;
            pub mod normalize;
            pub mod normalizer_state;
            pub mod segments;
            pub mod session_tools;
            pub mod subagents;
            pub mod tool_calls;
        }
    }
}

//! orq-adapter-grok-1: port of 12 TypeScript modules (see plan/PORTMAP.tsv): the ACP catalog, errors and peer, and the Grok
//! adapter's goal, plan, tool-output, usage and `_meta` readers. The rest of the adapter is in `orq-adapter-grok-2` and `-3`.
//!
//! `acp/generated/*.rs` are written by `generate.mjs` from the TypeScript catalog. How those types read a frame: the daemon never
//! validates one (TS only casts), so a present field of the wrong shape, like an absent one, is its type's default, and
//! only a frame that is no object fails. Further:
//! - an unknown string is kept in `Other(String)`, an unknown tag in `Unrecognized(Value)`;
//! - `x?: T | null` is `Option<Option<T>>`, `x?: unknown` an `Option<Value>` where a `null` is `Some(Value::Null)`;
//! - `_meta` is `meta: Option<Value>`, for the readers in `xai_meta`; a tool call's `content` and `locations` and every
//!   `configOptions` are `Value`, as they came, because they are handed on with keys the schema does not name;
//! - every other key the schema does not name is dropped. What must be handed on whole (`raw.payload`) is the frame's own `Value`.
pub mod agent_host {
    pub mod adapters {
        pub mod grok {
            pub mod acp {
                pub mod errors;
                pub mod generated;
                pub mod peer;
            }
            pub mod goal;
            pub mod plan;
            pub mod tool_output;
            pub mod usage;
            pub mod xai_meta;
        }
    }
}

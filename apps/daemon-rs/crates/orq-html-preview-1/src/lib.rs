//! orq-html-preview-1: port of 22 TypeScript modules (see plan/PORTMAP.tsv): the headless browser behind `html_preview` and `html_render`, the
//! plugins service and its routes, the GPT Image plugin, the workflow sandbox runner, and the Grok adapter itself (its parts are in
//! `orq-adapter-grok-1` to `-3`).
pub mod agent_host {
    pub mod adapters {
        pub mod grok;
    }
}
pub mod gpt_image {
    pub mod accounts;
    pub mod errors;
    pub mod routes;
    pub mod service;
    pub mod storage;
    pub mod tool_port;
    pub mod upstream;
}
pub mod html_preview;
#[cfg(test)]
mod knowledge {
    mod install {
        mod plugin_test;
    }
}
pub mod plugins {
    pub mod plugins_service;
    pub mod routes;
    pub mod session_env;
    pub mod ts_rust {
        pub mod updater;
    }
}
pub mod slot_gate;
pub mod workflows {
    pub mod sandbox {
        pub mod env;
        pub mod proc;
        pub mod sandbox;
    }
}

//! orq-agent-host-index-1: port of 10 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the thread index, the thread event stream with the host-local routes, and the doubles for agent CLIs in boxes.
pub mod agent_host {
    pub mod boxes {
        pub mod testing;

        #[cfg(test)]
        mod box_tools_test;
        #[cfg(test)]
        mod claude_process_test;
        #[cfg(test)]
        mod remote_child_test;
    }
    pub mod index;
    pub mod server {
        pub mod extra_routes;
        pub mod stream;
    }
}

#[cfg(test)]
mod agent_chat {
    mod host_client_test;
}

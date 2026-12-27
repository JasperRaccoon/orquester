//! orq-adapter-opencode-3: port of 3 TypeScript modules (see plan/PORTMAP.tsv): the ref-counted `opencode serve` pool, a server's launch
//! into a box, and the user's autocompact limits as a server takes them.
pub mod agent_host {
    pub mod adapters {
        pub mod opencode {
            pub mod box_launch;
            pub mod context_limits;
            pub mod server;
        }
    }
}
// The preparer's own crate cannot name the server pool.
#[cfg(test)]
mod session_profiles {
    mod preparers {
        mod opencode_test;
    }
}

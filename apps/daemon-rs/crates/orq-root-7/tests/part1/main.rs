//! The tests of `orq-root-7`, first group: the routes of `create_server` over stubbed services, and the agent chat service over a fake host.
//! A file sits where its TypeScript test does under `src`.
mod chat_fixture;
mod support;

mod agent_accounts_routes_test;
mod agent_chat {
    mod owner_test;
    mod service_test;
}
mod agent_timeout_env_test;
mod agent_tools {
    mod routes_test;
}
mod auth {
    mod routes_test;
}
mod boxes {
    pub mod remote {
        pub mod fs {
            pub mod routes_test;
        }
    }
    mod service {
        mod routes_test;
    }
}
mod desktops {
    mod http_routes_automation_test;
    pub mod http_routes_test;
}
mod devtools_routes_test;
mod fs_path_query_test;
mod fs_upload_test;
mod github_links {
    mod routes_test;
}

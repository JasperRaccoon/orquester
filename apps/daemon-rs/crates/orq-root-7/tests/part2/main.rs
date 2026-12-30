//! The tests of `orq-root-7`, second group: `create_server`'s routes, and the route files, tool families and MCP transport that stand on
//! the whole daemon. A file sits where its TypeScript test does under `src`.
mod support;

mod config_routes_test;
mod git_routes_test;
mod health_route_test;
mod http_routing_test;
mod knowledge {
    mod e2e_tools_test;
}
mod library_routes_test;
mod machines {
    mod routes_test;
}
mod mcp {
    mod principal_test;
    mod server_test;
    mod todo_tools_test;
    mod tools {
        mod devices_test;
        mod saved_prompts_test;
        mod todos_test;
    }
}
mod plugins {
    mod plugins_routes_test;
}
mod project_clone_ref_route_test;
mod project_create_routes_test;
mod project_list_routes_test;
mod repo_identities {
    mod routes_test;
}
mod saved_prompts_routes_test;
mod secret_files {
    mod routes_test;
}
mod stream_socket_test;
mod subagent_cache_ttl_route_test;
mod tailnet {
    mod routes_test;
}
mod usage_aggregate_test;
mod usage_history_route_test;

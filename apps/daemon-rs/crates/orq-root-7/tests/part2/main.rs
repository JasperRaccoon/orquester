//! The tests of `orq-root-7`, second group: `create_server`'s routes, and the route files, tool families and MCP transport that stand on
//! the whole daemon.
mod support;

mod health_route_test;
mod http_routing_test;
mod knowledge_e2e_tools_test;
mod machines_routes_test;
mod mcp_principal_test;
mod mcp_server_test;
mod mcp_todo_tools_test;
mod mcp_tools_devices_test;
mod mcp_tools_saved_prompts_test;
mod mcp_tools_todos_test;
mod plugins_routes_test;
mod project_clone_ref_route_test;
mod project_create_routes_test;
mod project_list_routes_test;
mod repo_identities_routes_test;
mod saved_prompts_routes_test;
mod secret_files_routes_test;
mod subagent_cache_ttl_route_test;
mod tailnet_routes_test;
mod usage_aggregate_test;
mod usage_history_route_test;

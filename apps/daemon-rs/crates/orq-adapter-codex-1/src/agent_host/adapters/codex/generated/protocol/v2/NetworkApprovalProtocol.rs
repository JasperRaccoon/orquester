//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/NetworkApprovalProtocol.ts

crate::string_enum! {
    pub enum NetworkApprovalProtocol {
        Http = "http",
        Https = "https",
        Socks5Tcp = "socks5Tcp",
        Socks5Udp = "socks5Udp",
    }
}

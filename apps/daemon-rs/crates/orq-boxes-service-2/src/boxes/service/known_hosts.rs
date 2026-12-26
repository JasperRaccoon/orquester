//! Port of apps/daemon/src/boxes/service/known-hosts.ts
//!
//! The known_hosts lines a box trusts for its git remote (spec §7 "Git"): the daemon-owned `<keys>/known_hosts` (Bitbucket pins, TOFU'd Data Center
//! hosts) plus the daemon user's own `~/.ssh/known_hosts` entries for that one host: GitHub's, which the host's git trusts there. Public keys only;
//! nothing here is secret. A host neither file knows is accepted on first use in the box, as on the host (`StrictHostKeyChecking=accept-new`).

/// Options of [`known_hosts_for_box`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownHostsForBoxOptions {
    pub keys_dir: String,
    /// The daemon user's home.
    pub home: String,
    pub host: String,
    pub port: Option<u16>,
}

/// The lines, each once, ending with a line break; "" for none. Never fails: a file that does not read has none.
pub async fn known_hosts_for_box(options: KnownHostsForBoxOptions) -> String {
    todo!()
}

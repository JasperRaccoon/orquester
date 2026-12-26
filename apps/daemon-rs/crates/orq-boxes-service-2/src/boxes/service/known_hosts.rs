//! Port of apps/daemon/src/boxes/service/known-hosts.ts
//!
//! The known_hosts lines a box trusts for its git remote (spec §7 "Git"): the daemon-owned `<keys>/known_hosts` (Bitbucket pins, TOFU'd Data Center
//! hosts) plus the daemon user's own `~/.ssh/known_hosts` entries for that one host: GitHub's, which the host's git trusts there. Public keys only;
//! nothing here is secret. A host neither file knows is accepted on first use in the box, as on the host (`StrictHostKeyChecking=accept-new`).
use indexmap::IndexSet;
use orq_root_6::known_hosts::{EnsureKnownHostsOptions, ensure_known_hosts};
use rt::process::{ExecFileOptions, exec_file};

/// `host` or `[host]:port`, as known_hosts names a host.
fn host_pattern(host: &str, port: Option<u16>) -> String {
    match port {
        Some(port) if port != 22 => format!("[{host}]:{port}"),
        _ => host.to_owned(),
    }
}

fn add_entries(lines: &mut IndexSet<String>, text: &str) {
    for line in text.split('\n') {
        let entry = rt::str16::trim(line);
        if !entry.is_empty() && !line.starts_with('#') {
            lines.insert(entry.to_owned());
        }
    }
}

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
    let mut lines = IndexSet::new();
    if let Ok(daemon_file) = ensure_known_hosts(&options.keys_dir, EnsureKnownHostsOptions { refresh: Some(false), ..Default::default() }).await {
        add_entries(&mut lines, &rt::fs::read_file_to_string(&daemon_file).await.unwrap_or_default());
    }
    // `ssh-keygen -F` matches hashed entries too, and prints only the matching lines.
    let user_file = rt::path::join(&[&options.home, ".ssh", "known_hosts"]);
    let pattern = host_pattern(&options.host, options.port);
    let found = exec_file("ssh-keygen", &["-F", pattern.as_str(), "-f", user_file.as_str()], ExecFileOptions { timeout: 10_000, ..Default::default() }).await;
    // Failed: no such file, no entry (exit 1), or no ssh-keygen; the daemon's own file is all there is.
    if let Ok(output) = found {
        add_entries(&mut lines, &output.stdout);
    }
    if lines.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = lines.into_iter().collect();
    format!("{}\n", lines.join("\n"))
}

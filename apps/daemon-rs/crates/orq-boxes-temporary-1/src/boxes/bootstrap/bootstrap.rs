//! Port of apps/daemon/src/boxes/bootstrap/bootstrap.ts
//!
//! Box bootstraps (spec §5, §6, §8.2): the first thing a new box runs. Every variant does the same four things:
//!
//! 1. Puts the single-use bootstrap token (and the Tailscale auth key, if any) in mode-0600 files in `orq-agent`'s data dir:
//!    never in argv, never in a log.
//! 2. Optionally joins the tailnet (`tailscale up --auth-key file:…`; containers run `tailscaled` in userspace-networking mode
//!    and point `orq-agent` at its proxy).
//! 3. Downloads `orq-agent` from `<daemonUrl>/api/boxes/agent/<platform>` with `Authorization: Bearer <bootstrap token>` and
//!    checks that it runs.
//! 4. Starts it: `orq-agent install-service` where a service manager can own it (systemd as root; Windows), otherwise
//!    `exec orq-agent run` in the foreground.
//!
//! The staged POSIX variant (for size-capped startup scripts) splits this after step 2: the per-box first stage then downloads
//! the generic second stage (steps 3 and 4, [`bootstrap_second_stage`]) from `<daemonUrl>/api/boxes/bootstrap/<variant>` with
//! the same bearer token and runs it, handing it the URL, box id, token file path and proxy in its environment.
//!
//! What `orq-agent` receives ([`ORQ_AGENT_ENV`]): the daemon URL, the box id, the PATH of the token file (it deletes the file
//! after its first connect and prefers its stored box credential from then on), and `ORQ_PROXY` when it must dial through
//! tailscaled's userspace proxy. It never gets the token itself in its environment.
//!
//! Data dir (shared with `orq-agent`): `/var/lib/orq-agent` as root, else `~/.orq-agent`; Windows `C:\orq\agent`. The
//! executable lands in `<dir>/bin/`.
use indexmap::IndexMap;
use orq_api_5::api_pkg::ByoMachineKind;
use orq_boxes_1::boxes::contracts::{BootstrapInput, BoxBootstrap};
use rt::url::Url;
use rt::{Error, Result};

/// The type of [`ORQ_AGENT_ENV`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OrqAgentEnv {
    /// Origin (optionally with a base path) `orq-agent` downloads itself from and dials.
    pub daemon_url: &'static str,
    pub box_id: &'static str,
    /// Path of the mode-0600 file holding the bootstrap token; `orq-agent` deletes it after its first connect.
    pub bootstrap_token_file: &'static str,
    /// `http://127.0.0.1:1055` when the box reaches the daemon through tailscaled's userspace networking (containers):
    /// `orq-agent` must open its daemon connections (binary download and the connect WebSocket) through this HTTP CONNECT
    /// proxy. Nothing else in the box uses it.
    pub proxy: &'static str,
    /// `1` on GitHub Actions macOS runners: authenticate with an Actions OIDC token (see `github/oidc.rs`).
    pub github_oidc: &'static str,
    /// Container env only: read by the start command, written to the token file, then unset.
    pub bootstrap_token: &'static str,
    /// Container env only: read by the start command, written to a 0600 file for `tailscale up`, then unset.
    pub tailscale_auth_key: &'static str,
}

/// Environment variables of the bootstrap ↔ `orq-agent` contract.
pub const ORQ_AGENT_ENV: OrqAgentEnv = OrqAgentEnv {
    daemon_url: "ORQ_DAEMON_URL",
    box_id: "ORQ_BOX_ID",
    bootstrap_token_file: "ORQ_BOOTSTRAP_TOKEN_FILE",
    proxy: "ORQ_PROXY",
    github_oidc: "ORQ_GITHUB_OIDC",
    bootstrap_token: "ORQ_BOOTSTRAP_TOKEN",
    tailscale_auth_key: "ORQ_TAILSCALE_AUTHKEY",
};

/// Where tailscaled's userspace SOCKS5 and HTTP proxies listen inside containers.
pub const TAILSCALE_USERSPACE_PROXY: &str = "http://127.0.0.1:1055";

/// POSIX data dir when the bootstrap runs as root (cloud-init always does).
pub const POSIX_ROOT_DATA_DIR: &str = "/var/lib/orq-agent";
pub const WINDOWS_DATA_DIR: &str = "C:\\orq\\agent";

/// How long the bootstrap keeps retrying the `orq-agent` download (daemon briefly down, DNS not up yet).
const DOWNLOAD_DEADLINE_SECONDS: i64 = 15 * 60;
/// Pairing over SSH: the owner is waiting on the result, so a daemon the machine can't reach fails sooner.
const UNATTENDED_DOWNLOAD_DEADLINE_SECONDS: i64 = 3 * 60;

/// OOM protection (tailnet machines spec §4.9): the file name of every systemd drop-in Orquester writes for it, so removal
/// finds exactly its own ([`byo_unpair_cleanup_script`]).
pub const OOM_DROPIN_NAME: &str = "orquester-oom.conf";
/// Strongly negative, not -1000: -1000 makes a process unkillable, so a runaway leak in one of these services would leave the
/// kernel nothing to free; at -900 it is still the last resort.
pub const OOM_SCORE_ADJUST: i64 = -900;
/// The drop-in itself (a `[Service]` section, valid for system and user units). Its last line carries [`OOM_SCORE_ADJUST`].
pub const OOM_DROPIN_LINES: &[&str] = &[
    "# Written by Orquester: the kernel's OOM killer must not pick this service, or the machine",
    "# drops off the network. Removed when the machine is removed from Orquester.",
    "[Service]",
    "OOMScoreAdjust=-900",
];
const SYSTEMD_SYSTEM_DIR: &str = "/etc/systemd/system";
const SYSTEMD_USER_CONF_DIR: &str = "/etc/systemd/user.conf.d";
/// `systemd-user.conf` `DefaultOOMScoreAdjust=` exists from systemd 250 on.
const MIN_SYSTEMD_FOR_USER_OOM: i64 = 250;

/// Lines the pairing script prints in unattended mode (pairing over SSH), one fact each: `orq-probe: <key>=<value>`. Parsed by
/// `machines/pairing/probe.rs`; never carries a secret.
pub const PAIRING_PROBE_PREFIX: &str = "orq-probe:";

/// The scheduled task `orq-agent install-desktop-helper` registers (`apps/box-agent/internal/agent/desktop_task.go`
/// `desktopTaskName`): the pairing script ends it before replacing the executable.
pub const WINDOWS_DESKTOP_HELPER_TASK: &str = "Orquester desktop helper";

/// How pairing over SSH runs the Windows pairing script on a Windows machine: the script on stdin (Win32-OpenSSH hands the
/// command to cmd.exe or PowerShell alike), never in an argument.
pub const WINDOWS_PAIRING_COMMAND: &str = "powershell -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command -";

/// The second stage's variants (`box_routes::bootstrap_script(variant)`): VMs, and containers (no service manager).
const BOOTSTRAP_STAGE2_VARIANTS: &[&str] = &["posix", "container"];

/// Where a bring-your-own machine keeps `orq-agent` when the pairing script runs as its user.
const BYO_MACOS_AGENT_PATH: &str = "$HOME/Library/Application Support/Orquester/orq-agent";
const BYO_LINUX_ROOT_AGENT_PATH: &str = "/usr/local/bin/orq-agent";
const BYO_LINUX_USER_AGENT_PATH: &str = "$HOME/.local/bin/orq-agent";

/// What a bring-your-own machine's pairing script needs (`service/byo.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByoPairingScriptInput {
    pub box_id: String,
    pub daemon_url: String,
    /// The single-use bootstrap token minted when the pairing code was spent.
    pub bootstrap_token: String,
    /// `windows`: a PowerShell script; otherwise POSIX sh.
    pub kind: ByoMachineKind,
    /// The owner's name for the machine (only shown in the script's messages).
    pub name: String,
    /// Pairing over SSH (`machines/pairing`): nobody is at a terminal, so the script never asks for a sudo password, gives up on
    /// an unreachable daemon sooner, and reports each probe as a [`PAIRING_PROBE_PREFIX`] line. TS's optional: `false`.
    pub unattended: bool,
}

/// Whether `id` may stand in a script.
fn is_box_id(id: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9-]{8,64}$").test(id)
}
/// Bootstrap tokens and Tailscale keys are URL-safe; anything else is refused before it reaches a script.
fn is_secret(secret: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9._~+/=-]{16,512}$").test(secret)
}

/// The constants the script templates name, `ORQ_AGENT_ENV`'s as `env.<field>`.
fn constant(name: &str) -> Option<String> {
    let value = match name {
        "env.daemonUrl" => ORQ_AGENT_ENV.daemon_url,
        "env.boxId" => ORQ_AGENT_ENV.box_id,
        "env.bootstrapTokenFile" => ORQ_AGENT_ENV.bootstrap_token_file,
        "env.proxy" => ORQ_AGENT_ENV.proxy,
        "env.bootstrapToken" => ORQ_AGENT_ENV.bootstrap_token,
        "env.tailscaleAuthKey" => ORQ_AGENT_ENV.tailscale_auth_key,
        "POSIX_ROOT_DATA_DIR" => POSIX_ROOT_DATA_DIR,
        "WINDOWS_DATA_DIR" => WINDOWS_DATA_DIR,
        "SYSTEMD_SYSTEM_DIR" => SYSTEMD_SYSTEM_DIR,
        "SYSTEMD_USER_CONF_DIR" => SYSTEMD_USER_CONF_DIR,
        "OOM_DROPIN_NAME" => OOM_DROPIN_NAME,
        "PAIRING_PROBE_PREFIX" => PAIRING_PROBE_PREFIX,
        "BYO_MACOS_AGENT_PATH" => BYO_MACOS_AGENT_PATH,
        "BYO_LINUX_ROOT_AGENT_PATH" => BYO_LINUX_ROOT_AGENT_PATH,
        "BYO_LINUX_USER_AGENT_PATH" => BYO_LINUX_USER_AGENT_PATH,
        "OOM_SCORE_ADJUST" => return Some(OOM_SCORE_ADJUST.to_string()),
        "MIN_SYSTEMD_FOR_USER_OOM" => return Some(MIN_SYSTEMD_FOR_USER_OOM.to_string()),
        _ => return None,
    };
    Some(value.to_owned())
}

/// `template` with each `«name»` replaced by its value (`values`, else a [`constant`]). A value is never read as a template.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('«') {
        let (name, after) = after.split_once('»').unwrap_or((after, ""));
        out.push_str(before);
        match values.iter().find(|(key, _)| *key == name) {
            Some((_, value)) => out.push_str(value),
            None => {
                let value = constant(name);
                debug_assert!(value.is_some(), "no value for «{name}» in a script template");
                out.push_str(&value.unwrap_or_default());
            }
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Validate and normalise the daemon URL: https (http only for loopback), no credentials, query or fragment, no trailing slash.
pub fn normalize_daemon_url(raw: &str) -> Result<String> {
    let url = Url::parse(raw).map_err(|_| Error::new("The daemon URL is not a valid URL"))?;
    let loopback = matches!(url.hostname(), "127.0.0.1" | "localhost" | "[::1]");
    if url.protocol() != "https:" && !(url.protocol() == "http:" && loopback) {
        return Err(Error::new("The daemon URL must use https"));
    }
    if !url.username().is_empty() || !url.password().is_empty() || !url.search().is_empty() || !url.hash().is_empty() {
        return Err(Error::new("The daemon URL must not carry credentials, a query or a fragment"));
    }
    let href = url.href().trim_end_matches('/');
    if rt::re!(r#"[\s'"`\\$;&|<>()]"#).test(href) {
        return Err(Error::new("The daemon URL contains characters a bootstrap cannot carry"));
    }
    Ok(href.to_owned())
}

/// The normalised daemon URL of a valid input.
fn validate_input(input: &BootstrapInput) -> Result<String> {
    if !is_box_id(&input.box_id) {
        return Err(Error::new("Invalid box id for a bootstrap"));
    }
    if !is_secret(&input.bootstrap_token) {
        return Err(Error::new("Invalid bootstrap token format"));
    }
    if input.tailscale_auth_key.as_deref().is_some_and(|key| !is_secret(key)) {
        return Err(Error::new("Invalid Tailscale auth key format"));
    }
    normalize_daemon_url(&input.daemon_url)
}

/// Single-quote a value for POSIX sh.
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}
/// Each value single-quoted for POSIX sh, as separate words.
fn sh_words(values: &[&str]) -> String {
    values.iter().map(|value| sh_quote(value)).collect::<Vec<_>>().join(" ")
}

/// Single-quote a value for PowerShell.
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Where the POSIX script gets its secrets from.
#[derive(Clone, Copy)]
enum SecretSource<'a> {
    /// Embedded in the script (user data / startup scripts, readable only by root).
    Literal { token: &'a str, tailscale_auth_key: Option<&'a str> },
    /// The container's environment ([`OrqAgentEnv::bootstrap_token`]), unset before exec.
    Env,
    /// Already written by cloud-init `write_files` at the data dir paths.
    Files,
}

#[derive(Clone, Copy)]
struct PosixOptions<'a> {
    daemon_url: &'a str,
    box_id: &'a str,
    container: bool,
    /// Whether the box joins the tailnet (the key itself comes from `secrets`).
    tailscale: bool,
    secrets: SecretSource<'a>,
}

fn posix_secrets_prologue(secrets: SecretSource<'_>, tailscale: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    match secrets {
        SecretSource::Literal { token, tailscale_auth_key } => {
            lines.extend([format!("T={}", sh_quote(token)), r#"printf '%s' "$T" >"$TF""#.into(), "T=".into()]);
            if let Some(key) = tailscale_auth_key.filter(|_| tailscale) {
                lines.extend([format!("K={}", sh_quote(key)), r#"printf '%s' "$K" >"$KF""#.into(), "K=".into()]);
            }
        }
        SecretSource::Env => {
            lines.extend([
                fill("T=${«env.bootstrapToken»:-}", &[]),
                if tailscale { fill("K=${«env.tailscaleAuthKey»:-}", &[]) } else { String::new() },
                fill("unset «env.bootstrapToken» «env.tailscaleAuthKey»", &[]),
                fill(r#"[ -n "$T" ] || die "«env.bootstrapToken» is not set""#, &[]),
                r#"printf '%s' "$T" >"$TF""#.into(),
                "T=".into(),
            ]);
            if tailscale {
                lines.extend([
                    fill(r#"[ -n "$K" ] || die "«env.tailscaleAuthKey» is not set""#, &[]),
                    r#"printf '%s' "$K" >"$KF""#.into(),
                    "K=".into(),
                ]);
            }
        }
        SecretSource::Files => lines.push(r#"[ -s "$TF" ] || die "missing bootstrap token file $TF""#.into()),
    }
    lines.join("\n")
}

/// Joins the tailnet when a key file exists. Containers: userspace tailscaled + proxy for orq-agent.
fn posix_tailscale(container: bool) -> String {
    if container {
        return fill(
            r#"if [ -s "$KF" ]; then
  say "joining the tailnet (userspace networking)"
  TD="$D/tailscale"
  mkdir -p "$TD"
  case "$A" in x64) TA=amd64 ;; *) TA=arm64 ;; esac
  code=$(fetch "https://pkgs.tailscale.com/stable/tailscale_latest_$TA.tgz" "$TD/ts.tgz" 0) || code=000
  [ "$code" = 200 ] || die "could not download Tailscale (HTTP $code)"
  tar -xzf "$TD/ts.tgz" -C "$TD"
  mv -f "$TD"/tailscale_*/tailscale "$TD"/tailscale_*/tailscaled "$TD"/
  rm -rf "$TD"/tailscale_* "$TD/ts.tgz"
  nohup "$TD/tailscaled" --tun=userspace-networking --socks5-server=127.0.0.1:1055 \
    --outbound-http-proxy-listen=127.0.0.1:1055 --statedir="$TD/state" \
    --socket="$TD/tailscaled.sock" >"$TD/tailscaled.log" 2>&1 &
  n=0
  until [ -S "$TD/tailscaled.sock" ]; do
    n=$((n + 1)); [ "$n" -le 60 ] || die "tailscaled did not start (see $TD/tailscaled.log)"
    sleep 1
  done
  "$TD/tailscale" --socket="$TD/tailscaled.sock" up --auth-key="file:$KF" --hostname="orq-$ORQ_BOX_ID" --timeout=180s >&2 \
    || { rm -f "$KF"; die "tailscale up failed"; }
  rm -f "$KF"
  PX=«proxy»
  «env.proxy»=$PX
  export «env.proxy»
fi"#,
            &[("proxy", &sh_quote(TAILSCALE_USERSPACE_PROXY))],
        );
    }
    r#"if [ -s "$KF" ]; then
  say "joining the tailnet"
  if ! command -v tailscale >/dev/null 2>&1; then
    [ "$OS" = linux ] || die "Tailscale is not installed on this machine"
    [ "$ROOT" = 1 ] || die "installing Tailscale needs root"
    code=$(fetch https://tailscale.com/install.sh "$D/ts-install.sh" 0) || code=000
    [ "$code" = 200 ] || die "could not download the Tailscale installer (HTTP $code)"
    sh "$D/ts-install.sh" >&2 || die "the Tailscale installer failed"
    rm -f "$D/ts-install.sh"
  fi
  if [ "$OS" = linux ] && [ "$ROOT" = 1 ]; then
    if [ "$SYSTEMD" = 1 ]; then
      systemctl enable --now tailscaled >&2 || die "could not start tailscaled"
    elif ! tailscale status >/dev/null 2>&1 && [ ! -S /var/run/tailscale/tailscaled.sock ]; then
      mkdir -p /var/lib/tailscale
      nohup tailscaled --state=/var/lib/tailscale/tailscaled.state >/var/log/tailscaled.log 2>&1 &
      n=0
      until [ -S /var/run/tailscale/tailscaled.sock ]; do
        n=$((n + 1)); [ "$n" -le 60 ] || die "tailscaled did not start"
        sleep 1
      done
    fi
  fi
  tailscale up --auth-key="file:$KF" --hostname="orq-$ORQ_BOX_ID" --timeout=180s >&2 \
    || { rm -f "$KF"; die "tailscale up failed"; }
  rm -f "$KF"
fi"#
    .into()
}

/// What [`posix::download`] fetches, and where to.
struct PosixDownload<'a> {
    what: &'a str,
    path: &'a str,
    out: &'a str,
    /// Runs on 401/403 before giving up: it may `break` to keep what a restarted box already has (its token was spent on first
    /// connect).
    spent: &'a str,
    missing: &'a str,
    deadline_seconds: i64,
}

/// The POSIX pieces every script below is assembled from. Order matters: each piece uses the shell variables the ones before it
/// set (`D`, `TF`, `KF`, `PX`, `ROOT`, `OS`, `A`, `P`, `SYSTEMD`).
mod posix {
    use super::{DOWNLOAD_DEADLINE_SECONDS, PosixDownload, fill, sh_quote};

    /// Shebang, strict mode, `say`/`die`. With `vars` (daemon URL, box id), assigns and exports them.
    pub fn header(comment: &str, vars: Option<(&str, &str)>) -> String {
        let assign = vars.map_or_else(String::new, |(daemon_url, box_id)| {
            fill(
                "«env.daemonUrl»=«daemonUrl»
«env.boxId»=«boxId»
export «env.daemonUrl» «env.boxId»
",
                &[("daemonUrl", &sh_quote(daemon_url)), ("boxId", &sh_quote(box_id))],
            )
        });
        fill(
            r#"#!/bin/sh
«comment»
set +x
set -eu
umask 077
«assign»say() { printf 'orq-bootstrap: %s\n' "$*" >&2; }
die() { say "error: $*"; exit 1; }
"#,
            &[("comment", comment), ("assign", &assign)],
        )
    }

    /// The data dir `D`, the token file `TF`, the key file `KF` and the proxy `PX`. `from_env`: the second stage, which takes the
    /// token file, URL, box id and proxy from the first stage's env.
    pub fn data_dir(tailscale: bool, from_env: bool) -> String {
        let paths = if from_env {
            fill(
                r#"TF=${«env.bootstrapTokenFile»:-}
[ -n "${«env.daemonUrl»:-}" ] && [ -n "${«env.boxId»:-}" ] && [ -s "$TF" ] \
  || die "«env.daemonUrl», «env.boxId» and «env.bootstrapTokenFile» must be set (by the first stage)"
PX=${«env.proxy»:-}"#,
                &[],
            )
        } else {
            fill(
                r#"TF="$D/bootstrap-token"
«keyFile»PX="#,
                &[("keyFile", if tailscale { "KF=\"$D/ts-authkey\"\n" } else { "" })],
            )
        };
        fill(
            r#"if [ "$(id -u)" = 0 ]; then ROOT=1; D=«POSIX_ROOT_DATA_DIR»; else ROOT=0; D="$HOME/.orq-agent"; fi
mkdir -p "$D/bin"
chmod 700 "$D"
«paths»
"#,
            &[("paths", &paths)],
        )
    }

    /// VMs: `SYSTEMD`.
    fn systemd(container: bool) -> &'static str {
        if container {
            return "";
        }
        "SYSTEMD=0
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then SYSTEMD=1; fi
"
    }

    /// `OS`, `A` and `orq-agent`'s platform `P` (musl detection); VMs: `SYSTEMD`.
    pub fn platform(container: bool) -> String {
        fill(
            r#"OS=$(uname -s)
M=$(uname -m)
case "$OS" in Linux) OS=linux ;; Darwin) OS=darwin ;; *) die "unsupported OS: $OS" ;; esac
case "$M" in x86_64 | amd64) A=x64 ;; aarch64 | arm64) A=arm64 ;; *) die "unsupported CPU: $M" ;; esac
if [ "$OS" = darwin ] && [ "$A" = x64 ] && [ "$(sysctl -n hw.optional.arm64 2>/dev/null || true)" = 1 ]; then A=arm64; fi
P="$OS-$A"
if [ "$OS" = linux ]; then
  if ls /lib/ld-musl-* >/dev/null 2>&1 || ldd --version 2>&1 | grep -qi musl; then P="$P-musl"; fi
fi
«systemd»"#,
            &[("systemd", systemd(container))],
        )
    }

    /// Only what the tailnet join reads, for the first stage: containers (always Linux) need the CPU for the Tailscale download
    /// (`A`); VMs need `OS` and `SYSTEMD`.
    pub fn tailnet_platform(container: bool) -> String {
        if container {
            return r#"case "$(uname -m)" in x86_64 | amd64) A=x64 ;; aarch64 | arm64) A=arm64 ;; *) die "unsupported CPU: $(uname -m)" ;; esac
"#
            .into();
        }
        fill(
            r#"case "$(uname -s)" in Linux) OS=linux ;; Darwin) OS=darwin ;; *) die "unsupported OS: $(uname -s)" ;; esac
«systemd»"#,
            &[("systemd", systemd(false))],
        )
    }

    /// curl, else GNU wget, else curl from apk (Alpine as root); `fetch URL OUT AUTH`.
    pub fn fetch() -> String {
        r#"# fetch URL OUT AUTH -> prints the HTTP status. AUTH=1: the daemon (bearer token, ORQ proxy, no redirects).
if command -v curl >/dev/null 2>&1; then
  FETCH=curl
elif wget --help 2>&1 | grep -q -- '--config'; then
  FETCH=wget
elif [ "$ROOT" = 1 ] && command -v apk >/dev/null 2>&1 && apk add --no-cache curl >/dev/null 2>&1; then
  FETCH=curl
else
  die "curl or GNU wget is required"
fi
fetch() {
  if [ "$FETCH" = curl ]; then
    if [ "$3" = 1 ]; then
      {
        printf 'header = "Authorization: Bearer %s"\n' "$(cat "$TF")"
        if [ -n "$PX" ]; then printf 'proxy = "%s"\n' "$PX"; fi
      } | curl -K - -sS -o "$2" -w '%{http_code}' --connect-timeout 20 --max-time 900 "$1"
    else
      curl -sS -L -o "$2" -w '%{http_code}' --connect-timeout 20 --max-time 900 "$1"
    fi
  else
    rc="$D/wgetrc.$$"
    : >"$rc"
    if [ "$3" = 1 ]; then
      # Never follow a redirect with the bearer token (curl above does not either).
      printf 'header = Authorization: Bearer %s\nmax_redirect = 0\n' "$(cat "$TF")" >>"$rc"
      if [ -n "$PX" ]; then printf 'use_proxy = on\nhttps_proxy = %s\nhttp_proxy = %s\n' "$PX" "$PX" >>"$rc"; fi
    fi
    wget --config="$rc" -q -S -T 20 -O "$2" "$1" 2>&1 | awk '/^  HTTP\//{c=$2} END{if (c == "") c = "000"; print c}'
    rm -f "$rc"
  fi
}
"#
        .into()
    }

    /// Downloads `$ORQ_DAEMON_URL<path>` to `<out>.download` with the bearer token, retrying with a backoff until the deadline.
    pub fn download(options: &PosixDownload<'_>) -> String {
        fill(
            r#"say "downloading «what»"
end=$(($(date +%s) + «deadlineSeconds»))
n=0
while :; do
  code=$(fetch "$«env.daemonUrl»«path»" "«out».download" 1) || code=000
  case "$code" in
    200) break ;;
    401 | 403)
      # A restarted box whose token was already spent keeps what it has.
      «spent»
      die "the daemon refused the bootstrap token (HTTP $code)" ;;
    404) die "«missing»" ;;
  esac
  [ "$(date +%s)" -lt "$end" ] || die "could not download «what» (last HTTP status $code)"
  n=$((n + 1)); w=$((n * 2)); [ "$w" -le 30 ] || w=30
  say "download failed (HTTP $code); retrying in $w s"
  sleep "$w"
done
"#,
            &[
                ("what", options.what),
                ("deadlineSeconds", &options.deadline_seconds.to_string()),
                ("path", options.path),
                ("out", options.out),
                ("spent", options.spent),
                ("missing", options.missing),
            ],
        )
    }

    /// Downloads `orq-agent` for `P` to `B` and checks that it runs.
    pub fn agent(deadline_seconds: Option<i64>) -> String {
        let download = download(&PosixDownload {
            deadline_seconds: deadline_seconds.unwrap_or(DOWNLOAD_DEADLINE_SECONDS),
            what: "orq-agent ($P)",
            path: "/api/boxes/agent/$P",
            out: "$B",
            spent: r#"if [ -x "$B" ] && "$B" --version >/dev/null 2>&1; then say "token already used; keeping the installed orq-agent"; rm -f "$B.download"; break; fi"#,
            missing: "the daemon has no orq-agent build for $P",
        });
        fill(
            r#"B="$D/bin/orq-agent"
«download»if [ -f "$B.download" ]; then
  chmod 755 "$B.download"
  "$B.download" --version >/dev/null 2>&1 || die "the downloaded orq-agent does not run here ($P)"
  mv -f "$B.download" "$B"
fi
"#,
            &[("download", &download)],
        )
    }

    /// Hands `orq-agent` the token file and starts it (as a systemd service on VMs where it can).
    pub fn start(container: bool) -> String {
        let service = if container {
            ""
        } else {
            r#"if [ "$OS" = linux ] && [ "$ROOT" = 1 ] && [ "$SYSTEMD" = 1 ]; then
  say "installing the orq-agent service"
  exec "$B" install-service
fi
"#
        };
        fill(
            r#"«env.bootstrapTokenFile»=$TF
export «env.bootstrapTokenFile»
«service»say "starting orq-agent"
exec "$B" run
"#,
            &[("service", service)],
        )
    }
}

/// OOM protection (tailnet machines spec §4.9) for a Linux VM bootstrapped as root under systemd: `tailscaled` and `orq-agent` get
/// [`OOM_DROPIN_NAME`] drop-ins, so the kernel's OOM killer never picks them and the box stays reachable (`orq-agent` gives every
/// process it starts the neutral score back, `apps/box-agent/internal/agent/oom_linux.go`, so its work stays killable).
/// `orq-agent`'s is written before `install-service`, whose restart applies it; the running `tailscaled` gets the value at once
/// (never restarted: the box may be reached through it). `sshd` needs nothing: see [`posix_machine_fixes`].
fn posix_box_oom_protection() -> String {
    fill(
        r#"if [ "$OS" = linux ] && [ "$ROOT" = 1 ] && [ "$SYSTEMD" = 1 ]; then
  R=
«oomHelpers»
  if [ "$(systemctl show -p LoadState --value tailscaled.service 2>/dev/null)" = loaded ]; then
    oom_service tailscaled.service || say "could not protect tailscaled from the OOM killer"
  fi
  oom_dropin «SYSTEMD_SYSTEM_DIR»/orq-agent.service.d || say "could not protect orq-agent from the OOM killer"
fi
"#,
        &[("oomHelpers", &posix_oom_helpers())],
    )
}

/// Shell functions writing OOM drop-ins as root: `$R` is empty when the script runs as root, else `sudo -n` (never a prompt).
/// `oom_dropin DIR` writes [`OOM_DROPIN_NAME`] into a unit's drop-in dir, `oom_pid PID` applies [`OOM_SCORE_ADJUST`] to a running
/// process, and `oom_service UNIT` does both for a system unit's main process (no restart).
fn posix_oom_helpers() -> String {
    fill(
        r#"oom_lines() { printf '%s\n' «oomLines»; }
oom_dropin() { $R mkdir -p "$1" && oom_lines | $R tee "$1/«OOM_DROPIN_NAME»" >/dev/null; }
oom_pid() { [ -n "$1" ] && [ "$1" != 0 ] && printf '%s\n' «OOM_SCORE_ADJUST» | $R tee "/proc/$1/oom_score_adj" >/dev/null; }
oom_service() {
  oom_dropin "«SYSTEMD_SYSTEM_DIR»/$1.d" && $R systemctl daemon-reload || return 1
  p=$(systemctl show -p MainPID --value "$1" 2>/dev/null) || p=0
  [ -z "$p" ] || [ "$p" = 0 ] || oom_pid "$p"
}"#,
        &[("oomLines", &sh_words(OOM_DROPIN_LINES))],
    )
}

/// The pairing run's probes and fixes on the owner's machine (tailnet machines spec §4.2.5, §4.9), after `orq-agent` is downloaded
/// and before `install-service`. Fixes use root or `sudo -n` only (never a prompt); what can't be fixed is said in the output, and
/// in unattended mode each fact is also a [`PAIRING_PROBE_PREFIX`] line for the daemon. Sets `R` and `ELEVATE` for later steps.
///
/// Linux:
/// - **linger** (`loginctl enable-linger`), so the user service survives logout and starts at boot;
/// - **`/dev/kvm`**: the user joins the device's group (often access comes only from the desktop login's ACL); it applies to
///   orq-agent after the machine restarts (the user manager keeps the groups it started with);
/// - **OOM protection**:
///   - `tailscaled`: a system drop-in, applied at once to the running daemon (never restarted: this SSH session may run through
///     it). Its Tailscale SSH sessions inherit the value.
///   - `sshd`: OpenSSH protects its listener itself (-1000) and gives each login session the value it started with, so a unit-level
///     `OOMScoreAdjust` would leak into every session: we only check the listener (or the systemd socket that re-spawns it) and
///     report it otherwise.
///   - `orq-agent` as root: a drop-in beside `install-service`'s own system unit (its uninstall removes the whole drop-in dir).
///   - `orq-agent` as the user (a systemd user unit): the user manager is unprivileged and can't lower a unit's score below its
///     own. So, as root, the manager itself (`user@<uid>.service`) gets the drop-in (and its running process the value), which
///     makes the unit's own drop-in take effect. Every user unit would then inherit the manager's score plus 100, so
///     `DefaultOOMScoreAdjust=` (systemd 250+, in `user.conf.d`) puts them back where they were: the manager's stock score plus
///     100 (an unprivileged manager's default). The alternatives were worse: a system unit with `User=` is not what
///     `orq-agent install-service` installs or uninstalls, and the user manager can't be restarted under a live desktop session.
///
/// macOS: developer mode (`DevToolsSecurity`), and `xcode-select` pointing at Xcode.
fn posix_machine_fixes(unattended: bool) -> String {
    let probe = if unattended { fill(r#"printf '«PAIRING_PROBE_PREFIX» %s\n' "$*" >&2"#, &[]) } else { ":".into() };
    let manager_conf = [
        "# Written by Orquester: user services keep their usual OOM score while the user manager",
        "# (and orq-agent) are protected from the OOM killer. Removed with the machine.",
    ];
    fill(
        r#"probe() { «probe»; }
U=$(id -un)
if [ "$ROOT" = 1 ]; then R=; ELEVATE=1
elif command -v sudo >/dev/null 2>&1 && sudo -n true </dev/null >/dev/null 2>&1; then R="sudo -n"; ELEVATE=1
else R=; ELEVATE=0
fi
if [ "$ELEVATE" = 1 ]; then probe sudo=yes; else probe sudo=no; fi
«oomHelpers»
if [ "$OS" = linux ]; then
  if [ "$ROOT" = 0 ] && [ "$SYSTEMD" = 1 ] && command -v loginctl >/dev/null 2>&1; then
    if [ -e "/var/lib/systemd/linger/$U" ] || [ "$(loginctl show-user "$U" -p Linger --value 2>/dev/null)" = yes ]; then
      probe linger=on
    elif [ "$ELEVATE" = 1 ] && $R loginctl enable-linger "$U" </dev/null >/dev/null 2>&1; then
      say "turned on linger for $U: orq-agent keeps running after logout and starts at boot"
      probe linger=enabled
    else
      say "linger is off for $U: run 'sudo loginctl enable-linger $U' so orq-agent keeps running after logout"
      probe linger=off
    fi
  fi
  if [ "$ROOT" = 0 ] && [ -c /dev/kvm ]; then
    KG=$(stat -c %G /dev/kvm 2>/dev/null) || KG=kvm
    case "$(stat -c %a /dev/kvm 2>/dev/null)" in
      *[67]) probe kvm=ok ;;
      *)
        if id -nG "$U" 2>/dev/null | tr ' ' '\n' | grep -qx "$KG"; then
          if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then probe kvm=ok; else probe kvm=pending; fi
        elif [ "$KG" != root ] && [ "$ELEVATE" = 1 ] && { $R usermod -aG "$KG" "$U" || $R gpasswd -a "$U" "$KG"; } </dev/null >/dev/null 2>&1; then
          say "added $U to the $KG group for /dev/kvm (orq-agent gets it after this machine restarts)"
          probe kvm=added
        else
          say "$U is not in the $KG group, so orq-agent can't use /dev/kvm: run 'sudo usermod -aG $KG $U' and restart"
          probe "kvm=missing:$KG"
        fi ;;
    esac
  fi
  if [ "$SYSTEMD" = 1 ]; then
    if [ "$(systemctl show -p LoadState --value tailscaled.service 2>/dev/null)" = loaded ]; then
      if [ "$ELEVATE" = 1 ] && oom_service tailscaled.service; then probe oom.tailscaled=applied; else probe oom.tailscaled=missing; fi
    fi
    S=absent
    for u in ssh.service sshd.service; do
      [ "$(systemctl show -p LoadState --value "$u" 2>/dev/null)" = loaded ] || continue
      p=$(systemctl show -p MainPID --value "$u" 2>/dev/null) || p=0
      if [ -n "$p" ] && [ "$p" != 0 ]; then
        a=$(cat "/proc/$p/oom_score_adj" 2>/dev/null) || a=0
        if [ "$a" -le -900 ] 2>/dev/null; then S=ok; else S=missing; fi
        break
      fi
      if systemctl is-active -q "${u%.service}.socket" 2>/dev/null; then S=ok; break; fi
    done
    probe "oom.sshd=$S"
    if [ "$ROOT" = 1 ]; then
      if oom_dropin «SYSTEMD_SYSTEM_DIR»/orq-agent.service.d; then probe oom.orq-agent=applied; else probe oom.orq-agent=missing; fi
    elif [ -n "${XDG_RUNTIME_DIR:-}" ] && [ -d "${XDG_RUNTIME_DIR:-}/systemd" ]; then
      SV=$(systemctl --version 2>/dev/null | awk 'NR == 1 { print $2 }')
      case "$SV" in '' | *[!0-9]*) SV=0 ;; esac
      N=$(id -u)
      M=$(systemctl show -p MainPID --value "user@$N.service" 2>/dev/null) || M=0
      if [ "$ELEVATE" != 1 ]; then
        probe oom.orq-agent=missing
      elif [ "$SV" -lt «MIN_SYSTEMD_FOR_USER_OOM» ] || [ -z "$M" ] || [ "$M" = 0 ]; then
        probe oom.orq-agent=unsupported
      else
        MA=$(systemctl show -p OOMScoreAdjust --value "user@$N.service" 2>/dev/null) || MA=100
        case "$MA" in '' | *[!0-9-]*) MA=100 ;; esac
        # Already lowered by an earlier pairing: start from the stock score.
        [ "$MA" -ge 0 ] || MA=100
        DEF=$((MA + 100)); [ "$DEF" -le 1000 ] || DEF=1000
        UD="$HOME/.config/systemd/user/orq-agent.service.d"
        if $R mkdir -p «SYSTEMD_USER_CONF_DIR» \
          && printf '%s\n' «managerConf» '[Manager]' "DefaultOOMScoreAdjust=$DEF" | $R tee «SYSTEMD_USER_CONF_DIR»/«OOM_DROPIN_NAME» >/dev/null \
          && systemctl --user daemon-reload \
          && oom_pid "$M" \
          && oom_dropin "«SYSTEMD_SYSTEM_DIR»/user@$N.service.d" \
          && $R systemctl daemon-reload \
          && (umask 022 && mkdir -p "$UD" && oom_lines >"$UD/«OOM_DROPIN_NAME»"); then
          probe oom.orq-agent=applied
        else
          probe oom.orq-agent=missing
        fi
      fi
    fi
  fi
fi
if [ "$OS" = darwin ]; then
  if DevToolsSecurity -status 2>/dev/null | grep -q 'currently enabled'; then
    probe devtools=on
  elif [ "$ELEVATE" = 1 ] && $R DevToolsSecurity -enable </dev/null >/dev/null 2>&1; then
    say "turned on developer mode (DevToolsSecurity)"
    probe devtools=enabled
  else
    say "developer mode is off: run 'sudo DevToolsSecurity -enable'"
    probe devtools=off
  fi
  XP=$(xcode-select -p 2>/dev/null) || XP=
  case "$XP" in
    */Xcode*.app/Contents/Developer) probe xcode=ok ;;
    *)
      XA=
      for x in /Applications/Xcode.app /Applications/Xcode*.app; do
        if [ -d "$x" ]; then XA=$x; break; fi
      done
      if [ -z "$XA" ]; then
        say "Xcode is not installed: iOS simulators need it (install it from the App Store)"
        probe xcode=none
      elif [ "$ELEVATE" = 1 ] && $R xcode-select -s "$XA" </dev/null >/dev/null 2>&1; then
        say "pointed xcode-select at $XA"
        probe xcode=fixed
      else
        say "xcode-select does not point at Xcode: run 'sudo xcode-select -s $XA'"
        probe xcode=cli
      fi ;;
  esac
fi
"#,
        &[("probe", &probe), ("oomHelpers", &posix_oom_helpers()), ("managerConf", &sh_words(&manager_conf))],
    )
}

/// Removes what pairing added on a Linux machine (tailnet machines spec §4.2.7), run through `orq-agent` just before it
/// uninstalls itself: the OOM drop-ins ([`OOM_DROPIN_NAME`]) for `tailscaled`, the user manager and the user unit, and the
/// `user.conf.d` default, after which the running processes get their units' scores back. `orq-agent install-service`'s own
/// system drop-in dir is removed by its uninstall. Linger and `kvm` group membership stay: they are fixes to the machine itself
/// that other software may rely on, not Orquester's.
///
/// Exits 3 and prints `orq-leftover: <path>` for each file it could not remove (no root or passwordless sudo); never prompts.
pub fn byo_unpair_cleanup_script() -> String {
    fill(
        r#"set -u
R=; LEFT=0
if [ "$(id -u)" != 0 ]; then
  if command -v sudo >/dev/null 2>&1 && sudo -n true </dev/null >/dev/null 2>&1; then R="sudo -n"; else R=none; fi
fi
N=$(id -u)
UD="$HOME/.config/systemd/user/orq-agent.service.d"
rm -f "$UD/«OOM_DROPIN_NAME»" && rmdir "$UD" 2>/dev/null
CHANGED=0
for f in «SYSTEMD_SYSTEM_DIR»/tailscaled.service.d/«OOM_DROPIN_NAME» "«SYSTEMD_SYSTEM_DIR»/user@$N.service.d/«OOM_DROPIN_NAME»" «SYSTEMD_USER_CONF_DIR»/«OOM_DROPIN_NAME»; do
  if [ "$R" = none ]; then
    [ -e "$f" ] || continue
  else
    $R test -e "$f" </dev/null || continue
  fi
  if [ "$R" != none ] && $R rm -f "$f" </dev/null; then
    CHANGED=1
    $R rmdir "$(dirname "$f")" </dev/null 2>/dev/null
  else
    printf 'orq-leftover: %s\n' "$f"; LEFT=1
  fi
done
if [ "$CHANGED" = 1 ]; then
  $R systemctl daemon-reload </dev/null
  for u in tailscaled.service "user@$N.service"; do
    p=$(systemctl show -p MainPID --value "$u" 2>/dev/null) || p=0
    a=$(systemctl show -p OOMScoreAdjust --value "$u" 2>/dev/null) || a=
    if [ -n "$p" ] && [ "$p" != 0 ] && [ -n "$a" ]; then printf '%s\n' "$a" | $R tee "/proc/$p/oom_score_adj" >/dev/null; fi
  done
fi
[ "$LEFT" = 0 ] || exit 3
exit 0
"#,
        &[],
    )
}

fn posix_script(options: PosixOptions<'_>) -> String {
    [
        posix::header(
            "# Orquester box bootstrap (Ephemeral AI VMs). Downloads orq-agent from the
# Orquester daemon and starts it. Secrets stay in mode-0600 files; never in argv
# or this script's output.",
            Some((options.daemon_url, options.box_id)),
        ),
        posix::data_dir(options.tailscale, false),
        posix_secrets_prologue(options.secrets, options.tailscale),
        String::new(),
        posix::platform(options.container),
        posix::fetch(),
        if options.tailscale { posix_tailscale(options.container) } else { String::new() },
        String::new(),
        posix::agent(None),
        if options.container { String::new() } else { posix_box_oom_protection() },
        posix::start(options.container),
    ]
    .join("\n")
}

/// The second stage of a staged bootstrap: everything after the tailnet join (download `orq-agent`, start it). Generic per
/// variant (no box id, URL or secret in it): the first stage's environment supplies the daemon URL, the box id, the token file
/// path and, behind tailscaled's userspace proxy, `ORQ_PROXY` ([`ORQ_AGENT_ENV`]). `None` for an unknown variant.
pub fn bootstrap_second_stage(variant: &str) -> Option<String> {
    if !BOOTSTRAP_STAGE2_VARIANTS.contains(&variant) {
        return None;
    }
    let container = variant == "container";
    let script = [
        posix::header(
            "# Orquester box bootstrap, second stage (Ephemeral AI VMs). Run by the first
# stage, which wrote the bootstrap token file and joined the tailnet. Downloads
# orq-agent from the Orquester daemon and starts it.",
            None,
        ),
        posix::data_dir(false, true),
        posix::platform(container),
        posix::fetch(),
        posix::agent(None),
        if container { String::new() } else { posix_box_oom_protection() },
        posix::start(container),
    ];
    Some(script.join("\n"))
}

/// The first stage of a staged bootstrap, for providers that cap the script's size (vast.ai's `onstart`): writes the secrets to
/// 0600 files, joins the tailnet, then downloads the second stage for its variant (`box_routes::bootstrap_script`, authenticated
/// with the same bootstrap token, which downloading does not spend) and runs it. A restarted box whose token is spent runs the
/// copy it saved the first time. Compacted like the container command.
fn staged_posix_script(options: PosixOptions<'_>) -> String {
    let variant = if options.container { "container" } else { "posix" };
    let script = [
        posix::header("# Orquester box bootstrap, first stage (Ephemeral AI VMs).", Some((options.daemon_url, options.box_id))),
        posix::data_dir(options.tailscale, false),
        posix_secrets_prologue(options.secrets, options.tailscale),
        // Only the tailnet join needs to know the machine.
        if options.tailscale { posix::tailnet_platform(options.container) } else { String::new() },
        posix::fetch(),
        if options.tailscale { posix_tailscale(options.container) } else { String::new() },
        r#"S="$D/bootstrap-stage2.sh""#.into(),
        posix::download(&PosixDownload {
            what: "the bootstrap",
            path: &format!("/api/boxes/bootstrap/{variant}"),
            out: "$S",
            spent: r#"if [ -s "$S" ]; then say "token already used; running the saved bootstrap"; rm -f "$S.download"; break; fi"#,
            missing: "the daemon does not serve the bootstrap's second stage",
            deadline_seconds: DOWNLOAD_DEADLINE_SECONDS,
        }),
        r#"if [ -f "$S.download" ]; then mv -f "$S.download" "$S"; fi"#.into(),
        fill("«env.bootstrapTokenFile»=$TF", &[]),
        fill("export «env.bootstrapTokenFile»", &[]),
        r#"exec sh "$S""#.into(),
    ];
    compact_shell(&script.join("\n"))
}

fn powershell_script(input: &BootstrapInput, daemon_url: &str) -> String {
    let tailscale = input.tailscale_auth_key.as_deref().map_or_else(String::new, |key| {
        fill(
            r#"
# Join the tailnet first: the daemon is reached at its tailnet address.
$TsKeyFile = Join-Path $Dir 'ts-authkey'
[IO.File]::WriteAllText($TsKeyFile, «tailscaleAuthKey»)
$Ts = Join-Path $env:ProgramFiles 'Tailscale\tailscale.exe'
try {
  if (-not (Test-Path $Ts)) {
    Say 'installing Tailscale'
    $TsArch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'amd64' }
    $Msi = Join-Path $Dir 'tailscale.msi'
    Invoke-WebRequest -UseBasicParsing -Uri "https://pkgs.tailscale.com/stable/tailscale-setup-latest-$TsArch.msi" -OutFile $Msi
    $p = Start-Process -FilePath msiexec.exe -ArgumentList @('/i', ('"' + $Msi + '"'), '/quiet', '/norestart', 'TS_UNATTENDEDMODE=always') -Wait -PassThru
    Remove-Item -Force $Msi
    if ($p.ExitCode -ne 0) { throw "the Tailscale installer failed ($($p.ExitCode))" }
  }
  $Until = (Get-Date).AddMinutes(2)
  while ((Get-Service -Name Tailscale -ErrorAction SilentlyContinue).Status -ne 'Running') {
    if ((Get-Date) -gt $Until) { throw 'the Tailscale service did not start' }
    Start-Service -Name Tailscale -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 2
  }
  Say 'joining the tailnet'
  & $Ts up "--auth-key=file:$TsKeyFile" "--hostname=orq-$BoxId" --unattended --timeout=180s
  if ($LASTEXITCODE -ne 0) { throw "tailscale up failed ($LASTEXITCODE)" }
} finally {
  Remove-Item -Force -ErrorAction SilentlyContinue $TsKeyFile
}
"#,
            &[("tailscaleAuthKey", &ps_quote(key))],
        )
    });
    fill(
        r#"#ps1_sysnative
# Orquester box bootstrap (Ephemeral AI VMs, Windows). Downloads orq-agent from the
# Orquester daemon and installs it as a service. Secrets stay in files only
# SYSTEM and Administrators can read; never in arguments or this script's output.
Set-PSDebug -Off
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$DaemonUrl = «daemonUrl»
$BoxId = «boxId»
function Say([string]$Message) { Write-Host "orq-bootstrap: $Message" }

$Dir = '«WINDOWS_DATA_DIR»'
New-Item -ItemType Directory -Force -Path $Dir | Out-Null
# Only SYSTEM (S-1-5-18) and Administrators (S-1-5-32-544) may read the agent directory.
& icacls.exe $Dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE -ne 0) { throw 'could not restrict the agent directory' }
$TokenFile = Join-Path $Dir 'bootstrap-token'
[IO.File]::WriteAllText($TokenFile, «bootstrapToken»)
«tailscale»
$Exe = Join-Path $Dir 'orq-agent.exe'
# Ends in .exe: PowerShell runs only PATHEXT files as programs (any other name is a document).
$Download = Join-Path $Dir 'orq-agent.download.exe'
Say 'downloading orq-agent (win32-x64)'
$Until = (Get-Date).AddSeconds(«deadlineSeconds»)
$Attempt = 0
while ($true) {
  try {
    $Headers = @{ Authorization = 'Bearer ' + [IO.File]::ReadAllText($TokenFile) }
    Invoke-WebRequest -UseBasicParsing -Uri "$DaemonUrl/api/boxes/agent/win32-x64" -Headers $Headers -OutFile $Download -TimeoutSec 900
    $Headers = $null
    break
  } catch {
    $Headers = $null
    $Status = 0
    if ($_.Exception.Response) { $Status = [int]$_.Exception.Response.StatusCode }
    if ($Status -eq 401 -or $Status -eq 403) {
      # A restarted box whose token was already spent keeps the orq-agent it has.
      if (Test-Path $Exe) { Say 'token already used; keeping the installed orq-agent'; break }
      throw "the daemon refused the bootstrap token (HTTP $Status)"
    }
    if ($Status -eq 404) { throw 'the daemon has no orq-agent build for win32-x64' }
    if ((Get-Date) -gt $Until) { throw "could not download orq-agent (HTTP $Status)" }
    $Attempt++
    $Wait = [Math]::Min(30, 2 * $Attempt)
    Say "download failed (HTTP $Status); retrying in $Wait s"
    Start-Sleep -Seconds $Wait
  }
}
if (Test-Path $Download) {
  & $Download --version | Out-Null
  if ($LASTEXITCODE -ne 0) { throw 'the downloaded orq-agent does not run here' }
  Move-Item -Force $Download $Exe
}

$env:«env.daemonUrl» = $DaemonUrl
$env:«env.boxId» = $BoxId
$env:«env.bootstrapTokenFile» = $TokenFile
$Admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ($Admin) {
  Say 'installing the orq-agent service'
  & $Exe install-service
} else {
  Say 'starting orq-agent'
  & $Exe run
}
exit $LASTEXITCODE
"#,
        &[
            ("daemonUrl", &ps_quote(daemon_url)),
            ("boxId", &ps_quote(&input.box_id)),
            ("bootstrapToken", &ps_quote(&input.bootstrap_token)),
            ("tailscale", &tailscale),
            ("deadlineSeconds", &DOWNLOAD_DEADLINE_SECONDS.to_string()),
        ],
    )
}

fn cloud_init(input: &BootstrapInput, script: &str) -> String {
    let mut files = vec![fill(
        "  - path: «POSIX_ROOT_DATA_DIR»/bootstrap-token
    owner: root:root
    permissions: '0600'
    content: '«bootstrapToken»'",
        &[("bootstrapToken", &input.bootstrap_token)],
    )];
    if let Some(key) = &input.tailscale_auth_key {
        files.push(fill(
            "  - path: «POSIX_ROOT_DATA_DIR»/ts-authkey
    owner: root:root
    permissions: '0600'
    content: '«tailscaleAuthKey»'",
            &[("tailscaleAuthKey", key)],
        ));
    }
    files.push(fill(
        "  - path: «POSIX_ROOT_DATA_DIR»/bootstrap.sh
    owner: root:root
    permissions: '0700'
    encoding: b64
    content: «script»",
        &[("script", &rt::base64::encode(script))],
    ));
    fill(
        "#cloud-config
write_files:
«files»
runcmd:
  - [/bin/sh, «POSIX_ROOT_DATA_DIR»/bootstrap.sh]
",
        &[("files", &files.join("\n"))],
    )
}

/// The container start command travels as one argv string, and some providers cap its length (vast.ai's on-start script: 4 KB):
/// drop indentation, comments and blank lines.
fn compact_shell(script: &str) -> String {
    let lines = script.split('\n').map(rt::str16::trim_start).enumerate();
    let kept: Vec<&str> = lines.filter(|(index, line)| !line.is_empty() && (*index == 0 || !line.starts_with('#'))).map(|(_, line)| line).collect();
    kept.join("\n")
}

/// The script `curl -fsSL <daemon>/api/boxes/pair/<code> | sh` runs on the owner's own machine: the POSIX bootstrap's pieces
/// (token file, platform, download), then `orq-agent` installed where its user can update it (macOS
/// `~/Library/Application Support/Orquester/orq-agent`; Linux `/usr/local/bin/orq-agent` as root, else
/// `~/.local/bin/orq-agent`, linked into `/usr/local/bin` with sudo when sudo is there: the service runs the real file, which
/// the user can replace on updates) and `orq-agent install-service`: a LaunchAgent in the user's GUI session on macOS, a systemd
/// (user) service on Linux. The bootstrap token goes into a 0600 file in the data dir and is exchanged for the machine's
/// credential (also 0600) on its first connect. No tailnet join: the machine dials the configured URL as it is. Before
/// `install-service` it probes and fixes the machine (linger, `/dev/kvm`, OOM protection; developer mode and Xcode on macOS)
/// with root or `sudo -n` only. Windows gets the PowerShell variant. Fails on an input that must not reach a script.
pub fn byo_pairing_script(input: &ByoPairingScriptInput) -> Result<String> {
    let daemon_url = normalize_daemon_url(&input.daemon_url)?;
    if !is_box_id(&input.box_id) {
        return Err(Error::new("Invalid box id for a bootstrap"));
    }
    if !is_secret(&input.bootstrap_token) {
        return Err(Error::new("Invalid bootstrap token format"));
    }
    if input.kind == ByoMachineKind::Windows {
        return Ok(byo_windows_pairing_script(input, &daemon_url));
    }
    let macos = input.kind == ByoMachineKind::Macos;
    let os = if macos { "darwin" } else { "linux" };
    let os_label = if macos { "macOS" } else { "Linux" };
    // Only printed: keep it to plain characters so it can sit in single quotes.
    let name = rt::re!(r"[^\p{L}\p{N} ._()+-]", "gu").replace(&input.name, "");
    let name = machine_name(rt::str16::slice(&name, 0, 60).into_owned());
    let installed = format!(
        "done: this machine connects to Orquester as \"{name}\". Remove it in Orquester (Settings → Plugins → Ephemeral AI VMs) to uninstall."
    );
    let script = [
        posix::header(
            &fill(
                "# Orquester: pair this machine as a bring-your-own «osLabel» box (Ephemeral AI VMs).
# Downloads orq-agent from the Orquester daemon, installs it for this user and starts
# it as a service. The one-time token stays in a mode-0600 file; never in argv or output.",
                &[("osLabel", os_label)],
            ),
            Some((&daemon_url, &input.box_id)),
        ),
        posix::data_dir(false, false),
        posix_secrets_prologue(SecretSource::Literal { token: &input.bootstrap_token, tailscale_auth_key: None }, false),
        String::new(),
        posix::platform(false),
        fill(
            r#"[ "$OS" = «os» ] || { rm -f "$TF"; die "this pairing command is for a «osLabel» machine, but this one runs $OS"; }"#,
            &[("os", os), ("osLabel", os_label)],
        ),
        if macos {
            r#"[ "$ROOT" = 0 ] || { rm -f "$TF"; die "run the pairing command as the user who stays logged in (not with sudo): orq-agent runs in that user's session"; }"#
            .into()
        } else {
            String::new()
        },
        posix::fetch(),
        posix::agent(input.unattended.then_some(UNATTENDED_DOWNLOAD_DEADLINE_SECONDS)),
        posix_machine_fixes(input.unattended),
        fill(
            r#"case "$OS" in
  darwin) T="«BYO_MACOS_AGENT_PATH»" ;;
  *) if [ "$ROOT" = 1 ]; then T=«BYO_LINUX_ROOT_AGENT_PATH»; else T="«BYO_LINUX_USER_AGENT_PATH»"; fi ;;
esac
(umask 022 && mkdir -p "$(dirname "$T")")
cp "$B" "$T.new" && chmod 755 "$T.new" && mv -f "$T.new" "$T" || die "could not install orq-agent at $T"
rm -f "$B"
say "installed orq-agent at $T"
if [ "$OS" = linux ] && [ "$ROOT" = 0 ]; then
  if [ "$ELEVATE" = 1 ] && $R ln -sf "$T" «BYO_LINUX_ROOT_AGENT_PATH» </dev/null 2>/dev/null; then
    say "linked «BYO_LINUX_ROOT_AGENT_PATH»"
  elif «mayPrompt»     && sudo -p 'orq-bootstrap: sudo password to link orq-agent into /usr/local/bin: ' ln -sf "$T" «BYO_LINUX_ROOT_AGENT_PATH» </dev/null 2>/dev/null; then
    say "linked «BYO_LINUX_ROOT_AGENT_PATH»"
  else
    say "orq-agent stays in $T (no sudo)"
  fi
fi
«env.bootstrapTokenFile»=$TF
export «env.bootstrapTokenFile»
say "installing the orq-agent service"
"$T" install-service || die "orq-agent install-service failed"
say «done»
"#,
            &[
                ("mayPrompt", if input.unattended { "false" } else { r#"[ "$ELEVATE" = 0 ] && command -v sudo >/dev/null 2>&1"# }),
                ("done", &sh_quote(&installed)),
            ],
        ),
    ];
    Ok(script.join("\n"))
}

/// What the scripts call a machine whose name has nothing they can print.
fn machine_name(name: String) -> String {
    if name.is_empty() { "this machine".into() } else { name }
}

/// The Windows pairing command for the owner's PowerShell or cmd window: a child `powershell` fetches the one-time script and
/// runs it (its `exit` ends the child, not the owner's window; the execution policy does not apply to a script that never
/// touches the disk). Fails on a URL a command cannot carry.
pub fn byo_windows_pairing_command(pair_url: &str) -> Result<String> {
    if rt::re!(r#"[\s'"`$;&|<>()\\]"#).test(pair_url) {
        return Err(Error::new("The pairing URL contains characters a command cannot carry"));
    }
    Ok(fill(
        r#"powershell -NoProfile -ExecutionPolicy Bypass -Command "[Net.ServicePointManager]::SecurityProtocol = 'Tls12'; irm '«pairUrl»' | iex""#,
        &[("pairUrl", pair_url)],
    ))
}

/// The PowerShell `irm <daemon>/api/boxes/pair/<code> | iex` and pairing over SSH run on the owner's Windows machine (tailnet
/// machines spec §4.2.6). One `& { … }` block, because `-Command -` runs its input statement by statement: as one statement,
/// `$ErrorActionPreference = 'Stop'`, `try`/`catch` and `exit` work as in a script file. Output is ASCII only (`Say`): the
/// console's code page (850 on the owner's mini PC) would garble anything else. Steps:
///
/// 1. Refuses to run unless elevated (an Administrator: a service is installed; over SSH an administrator's session is elevated).
///    That is the machine's `sudo=yes`: orq-agent runs as LocalSystem, so it is passwordless "sudo" on Windows.
/// 2. Like the rented-box script ([`powershell_script`]): `C:\orq\agent` readable only by SYSTEM and Administrators, the token in
///    a file there, `orq-agent.exe` (`win32-x64`) downloaded with the bearer token and checked with `--version`. An earlier
///    install's service, helper and executable are stopped and moved aside first (a running .exe can be renamed, not replaced).
/// 3. Probes (also `orq-probe:` lines when unattended): `whpx` (the Windows Hypervisor Platform feature and the hypervisor
///    running: the Android emulator's acceleration; never turned on here, it needs a restart and can disturb other hypervisors),
///    `autologon` (Winlogon's `AutoAdminLogon`/`DefaultUserName`, read by value name; `DefaultPassword` is never read) and
///    `desktop` (whether the desktop user is signed in at the console now).
/// 4. `orq-agent install-desktop-helper --user <desktop user>`: the auto-logon user when automatic sign-in is on, else whoever
///    runs the pairing. Its logon task runs the desktop-session helper there, for programs that need the desktop or the GPU. A
///    failure is reported, not fatal.
/// 5. `orq-agent install-service`: the OrqAgent service, LocalSystem, automatic start. Services can't run as a password-less
///    account (Windows refuses blank passwords for service logons), and LocalSystem is what rented Windows boxes use: the desktop
///    session is the helper's job.
///
/// No OOM protection: Windows has no OOM killer that picks services (§4.9.3).
fn byo_windows_pairing_script(input: &ByoPairingScriptInput, daemon_url: &str) -> String {
    // Only printed, and the console is not UTF-8: plain ASCII in single quotes.
    let name = rt::re!(r"[^A-Za-z0-9 ._()+-]", "g").replace(&input.name, "");
    let name = machine_name(rt::str16::slice(rt::str16::trim(&name), 0, 60).into_owned());
    let deadline = if input.unattended { UNATTENDED_DOWNLOAD_DEADLINE_SECONDS } else { DOWNLOAD_DEADLINE_SECONDS };
    let installed = format!("done: this machine connects to Orquester as \"{name}\". Remove it in Orquester (Settings -> Machines) to uninstall.");
    fill(
        r#"& {
# Orquester: pair this Windows machine as a bring-your-own box (Ephemeral AI VMs). Downloads
# orq-agent from the Orquester daemon, installs it as the OrqAgent service and registers its
# desktop-session helper. The one-time token stays in a file only SYSTEM and Administrators can
# read; never in arguments or this script's output.
Set-PSDebug -Off
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$DaemonUrl = «daemonUrl»
$BoxId = «boxId»
$Unattended = «unattended»
$Task = «desktopHelperTask»
function Say([string]$Message) { [Console]::Error.WriteLine('orq-bootstrap: ' + ($Message -replace '[^\x20-\x7E]', '?')) }
function Probe([string]$Fact) { if ($Unattended) { [Console]::Error.WriteLine('«PAIRING_PROBE_PREFIX» ' + $Fact) } }
# A native program's exit code and last output line; what it prints never stops the script.
function Run([string]$Exe, [string[]]$Arguments, [switch]$Quiet) {
  $ErrorActionPreference = 'Continue'
  $Lines = @(& $Exe @Arguments 2>&1 | ForEach-Object { "$_".Trim() } | Where-Object { $_ })
  if (-not $Quiet) { foreach ($Line in $Lines) { Say $Line } }
  [pscustomobject]@{ Code = $LASTEXITCODE; Last = ($Lines | Select-Object -Last 1) }
}
$TokenFile = $null
try {
  if ($env:OS -ne 'Windows_NT') { throw 'this pairing command is for a Windows machine' }
  $Me = [Security.Principal.WindowsIdentity]::GetCurrent()
  if (([Security.Principal.WindowsPrincipal]$Me).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Probe 'sudo=yes'
  } else {
    Probe 'sudo=no'
    throw 'run the pairing command in PowerShell as Administrator: orq-agent installs a Windows service'
  }
  $Arch = $env:PROCESSOR_ARCHITECTURE
  if ($env:PROCESSOR_ARCHITEW6432) { $Arch = $env:PROCESSOR_ARCHITEW6432 }
  if ($Arch -ne 'AMD64') { throw "orq-agent has no build for this processor ($Arch): it needs 64-bit x86 Windows" }
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

  $Dir = '«WINDOWS_DATA_DIR»'
  New-Item -ItemType Directory -Force -Path $Dir | Out-Null
  # Only SYSTEM (S-1-5-18) and Administrators (S-1-5-32-544) may read the agent directory.
  if ((Run icacls.exe @($Dir, '/inheritance:r', '/grant:r', '*S-1-5-18:(OI)(CI)F', '*S-1-5-32-544:(OI)(CI)F') -Quiet).Code -ne 0) { throw 'could not restrict the agent directory' }
  $TokenFile = Join-Path $Dir 'bootstrap-token'
  [IO.File]::WriteAllText($TokenFile, «bootstrapToken»)

  $Exe = Join-Path $Dir 'orq-agent.exe'
  # Ends in .exe: PowerShell runs only PATHEXT files as programs.
  $Download = Join-Path $Dir 'orq-agent.download.exe'
  Say 'downloading orq-agent (win32-x64)'
  $Until = (Get-Date).AddSeconds(«deadlineSeconds»)
  $Attempt = 0
  while ($true) {
    try {
      $Headers = @{ Authorization = 'Bearer ' + [IO.File]::ReadAllText($TokenFile) }
      Invoke-WebRequest -UseBasicParsing -Uri "$DaemonUrl/api/boxes/agent/win32-x64" -Headers $Headers -OutFile $Download -TimeoutSec 900 -MaximumRedirection 0
      $Headers = $null
      break
    } catch {
      $Headers = $null
      $Status = 0
      if ($_.Exception.Response) { $Status = [int]$_.Exception.Response.StatusCode }
      if ($Status -eq 401 -or $Status -eq 403) { throw "the daemon refused the bootstrap token (HTTP $Status): create a new pairing command" }
      if ($Status -eq 404) { throw 'the daemon has no orq-agent build for win32-x64' }
      if ((Get-Date) -gt $Until) { throw "could not download orq-agent (last HTTP status $Status)" }
      $Attempt++
      $Wait = [Math]::Min(30, 2 * $Attempt)
      Say "download failed (HTTP $Status); retrying in $Wait s"
      Start-Sleep -Seconds $Wait
    }
  }
  if ((Run $Download @('--version') -Quiet).Code -ne 0) { throw 'the downloaded orq-agent does not run here' }

  # An earlier install (a machine removed while it was offline): stop it and move its executable aside.
  if ((Run schtasks.exe @('/Query', '/TN', $Task) -Quiet).Code -eq 0) { Run schtasks.exe @('/End', '/TN', $Task) -Quiet | Out-Null }
  if (Get-Service -Name OrqAgent -ErrorAction SilentlyContinue) {
    Say 'stopping the orq-agent service of an earlier pairing'
    Stop-Service -Name OrqAgent -Force -ErrorAction SilentlyContinue
  }
  if (Test-Path -LiteralPath $Exe) {
    Remove-Item -LiteralPath "$Exe.old" -Force -ErrorAction SilentlyContinue
    Rename-Item -LiteralPath $Exe -NewName 'orq-agent.exe.old' -Force
  }
  Move-Item -LiteralPath $Download -Destination $Exe -Force
  Say "installed orq-agent at $Exe"

  # Android emulator acceleration: the Windows Hypervisor Platform, and the hypervisor running.
  $Feature = $null
  try { $Feature = "$((Get-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform).State)" } catch { }
  $Hypervisor = $false
  try { $Hypervisor = [bool](Get-CimInstance -ClassName Win32_ComputerSystem).HypervisorPresent } catch { }
  if ($Feature -eq 'Enabled' -and $Hypervisor) {
    Probe 'whpx=on'
  } elseif ($Feature -eq 'Enabled' -or $Feature -eq 'EnablePending') {
    Say 'the Windows Hypervisor Platform is on but not running yet: restart this PC'
    Probe 'whpx=pending'
  } elseif ($Feature) {
    Say 'the Windows Hypervisor Platform is off, so Android emulators get no acceleration: Enable-WindowsOptionalFeature -Online -FeatureName HypervisorPlatform, then restart'
    Probe 'whpx=off'
  } else {
    Probe 'whpx=unknown'
  }

  # The desktop session: automatic sign-in (value names only; DefaultPassword is never read).
  $Winlogon = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
  $AutoLogon = "$((Get-ItemProperty -Path $Winlogon -Name AutoAdminLogon -ErrorAction SilentlyContinue).AutoAdminLogon)"
  $AutoUser = "$((Get-ItemProperty -Path $Winlogon -Name DefaultUserName -ErrorAction SilentlyContinue).DefaultUserName)"
  $AutoDomain = "$((Get-ItemProperty -Path $Winlogon -Name DefaultDomainName -ErrorAction SilentlyContinue).DefaultDomainName)"
  if ($AutoLogon -eq '1' -and $AutoUser) {
    $DesktopUser = $AutoUser
    if ($AutoDomain -and $AutoUser -notmatch '[\\@]') { $DesktopUser = "$AutoDomain\$AutoUser" }
    Probe 'autologon=on'
  } else {
    $DesktopUser = $Me.Name
    Say "automatic sign-in is off: the desktop-session helper runs only while $DesktopUser is signed in at this PC"
    Probe 'autologon=off'
  }
  $Console = $null
  try { $Console = "$((Get-CimInstance -ClassName Win32_ComputerSystem).UserName)" } catch { }
  $Short = ($DesktopUser -split '\\')[-1]
  if (-not $Console) {
    Probe 'desktop=none'
  } elseif ($Console -eq $DesktopUser -or ($Console -split '\\')[-1] -eq $Short) {
    Probe 'desktop=signed-in'
  } else {
    Probe 'desktop=other'
  }
  $Helper = Run $Exe @('install-desktop-helper', '--user', $DesktopUser, '--data-dir', $Dir)
  if ($Helper.Code -eq 0) {
    Probe 'desktop-helper=installed'
  } else {
    Say "could not register the desktop-session helper: $($Helper.Last)"
    Probe 'desktop-helper=failed'
  }

  $env:«env.daemonUrl» = $DaemonUrl
  $env:«env.boxId» = $BoxId
  $env:«env.bootstrapTokenFile» = $TokenFile
  Say 'installing the orq-agent service'
  $Service = Run $Exe @('install-service', '--data-dir', $Dir)
  if ($Service.Code -ne 0) { throw "orq-agent install-service failed: $($Service.Last)" }
  Say «done»
} catch {
  Say "error: $($_.Exception.Message)"
  if ($TokenFile) { Remove-Item -LiteralPath $TokenFile -Force -ErrorAction SilentlyContinue }
  exit 1
}
exit 0
}

"#,
        &[
            ("daemonUrl", &ps_quote(daemon_url)),
            ("boxId", &ps_quote(&input.box_id)),
            ("unattended", if input.unattended { "$true" } else { "$false" }),
            ("desktopHelperTask", &ps_quote(WINDOWS_DESKTOP_HELPER_TASK)),
            ("bootstrapToken", &ps_quote(&input.bootstrap_token)),
            ("deadlineSeconds", &deadline.to_string()),
            ("done", &ps_quote(&installed)),
        ],
    )
}

/// Build every bootstrap variant for one box: a [`BuildBootstrap`](orq_boxes_1::boxes::contracts::BuildBootstrap) once in an
/// `Rc` (`Rc::new(build_bootstrap)`). Fails on invalid input.
pub fn build_bootstrap(input: &BootstrapInput) -> Result<BoxBootstrap> {
    let daemon_url = validate_input(input)?;
    let key = input.tailscale_auth_key.as_deref();
    let literal = PosixOptions {
        daemon_url: &daemon_url,
        box_id: &input.box_id,
        container: input.container,
        tailscale: key.is_some(),
        secrets: SecretSource::Literal { token: &input.bootstrap_token, tailscale_auth_key: key },
    };
    let mut env = IndexMap::from([
        (ORQ_AGENT_ENV.daemon_url.to_owned(), daemon_url.clone()),
        (ORQ_AGENT_ENV.box_id.to_owned(), input.box_id.clone()),
        (ORQ_AGENT_ENV.bootstrap_token.to_owned(), input.bootstrap_token.clone()),
    ]);
    if let Some(key) = key {
        env.insert(ORQ_AGENT_ENV.tailscale_auth_key.to_owned(), key.to_owned());
    }
    // The container's argv is visible to `ps` and in provider dashboards: the secrets come from `env`.
    let container = posix_script(PosixOptions { container: true, secrets: SecretSource::Env, ..literal });
    Ok(BoxBootstrap {
        posix_script: posix_script(literal),
        staged_posix_script: Some(staged_posix_script(literal)),
        powershell_script: powershell_script(input, &daemon_url),
        container_command: vec!["/bin/sh".into(), "-c".into(), compact_shell(&container)],
        env,
        cloud_init: cloud_init(input, &posix_script(PosixOptions { secrets: SecretSource::Files, ..literal })),
    })
}

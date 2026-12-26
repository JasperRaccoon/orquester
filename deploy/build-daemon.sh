#!/usr/bin/env bash
# Build the daemon (apps/daemon-rs, Rust) of one release into <release>/apps/daemon-rs/bin/orquester-daemon,
# the program orquester.service starts. Run as root from the release, after deploy/install-rust.sh:
#
#     [sudo] bash deploy/build-daemon.sh <release-dir>
#
# remote-update.sh and remote-provision.sh run it before a release goes live; it never touches the
# running daemon. A failure exits 1 and leaves no binary behind.
#
# Compiling happens outside the release, in $DAEMON_BUILD_DIR, which is kept: cargo reuses a crate only
# while its path and its files' mtimes stay the same, and every release has its own directory.
#   src/     a linked worktree of the release's git dir, moved from commit to commit (git rewrites only
#            the files that changed), so an update compiles what it changed and what depends on it
#   target/  cargo's output (~2.5 GB), deleted when it grows past DAEMON_TARGET_MAX_MB
#   cargo/   CARGO_HOME: the crates.io sources, checked against Cargo.lock (--locked)
# Losing the directory only costs a full build.
#
# Environment:
#   DAEMON_BUILD_JOBS        parallel compilers (default: one per CPU, at most one per 1.5 GB of free memory)
#   DAEMON_BUILD_DIR, RUST_ROOT, DAEMON_TARGET_MAX_MB, DAEMON_BUILD_MIN_FREE_MB   for local testing only
set -euo pipefail

log() { printf '[build-daemon] %s\n' "$*"; }
fail() { printf '[build-daemon] ERROR: %s\n' "$*" >&2; exit 1; }

[ $# -eq 1 ] || fail "usage: build-daemon.sh <release-dir>"
release="$(cd "$1" 2>/dev/null && pwd -P)" || fail "no release directory at $1"
[ -f "$release/apps/daemon-rs/Cargo.lock" ] || fail "$release has no apps/daemon-rs"
version="$(sed -n 's/^RUST_VERSION=//p' "$release/deploy/install-rust.sh")"
rust="${RUST_ROOT:-/opt/orquester-tools/rust}/$version"
[ -x "$rust/bin/cargo" ] || fail "no Rust toolchain at $rust — run deploy/install-rust.sh"
build="${DAEMON_BUILD_DIR:-/opt/orquester-tools/daemon-build}"
mkdir -p -- "$build" 2>/dev/null && [ -w "$build" ] || fail "cannot write $build: must run as root (use sudo)"
build="$(cd "$build" && pwd -P)"
src="$build/src"
target="$build/target"

max_mb="${DAEMON_TARGET_MAX_MB:-8192}"
if [ -d "$target" ] && [ "$(du -sm -- "$target" | cut -f1)" -gt "$max_mb" ]; then
  log "$target is over $max_mb MB: starting it over"
  rm -rf -- "$target"
fi
min_mb="${DAEMON_BUILD_MIN_FREE_MB:-}"
if [ -z "$min_mb" ]; then
  if [ -d "$target/release" ]; then min_mb=2048; else min_mb=5120; fi
fi
free_mb="$(df -Pm -- "$build" | awk 'NR == 2 { print $4 }')"
[ "$free_mb" -ge "$min_mb" ] || fail "not enough disk space to build the daemon: $free_mb MB free on $build, $min_mb MB needed"

# The sources: this release's commit in the kept worktree. One that belongs to another git dir (a plain
# checkout converted to releases since) or is damaged is made again.
sha="$(git -C "$release" rev-parse HEAD)"
git_dir="$(git -C "$release" rev-parse --path-format=absolute --git-common-dir)"
if [ "$(git -C "$src" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)" != "$git_dir" ] \
   || ! git -C "$src" reset --hard -q "$sha" 2>/dev/null; then
  rm -rf -- "$src"
  git --git-dir="$git_dir" worktree prune
  git --git-dir="$git_dir" worktree add -q -f --detach "$src" "$sha"
fi
git -C "$src" clean -fdxq

jobs="${DAEMON_BUILD_JOBS:-}"
if [ -z "$jobs" ]; then
  jobs="$(nproc)"
  by_memory="$(awk '/^MemAvailable:/ { print int($2 / 1024 / 1536) }' /proc/meminfo 2>/dev/null || true)"
  if [ -n "$by_memory" ] && [ "$by_memory" -lt "$jobs" ]; then jobs="$by_memory"; fi
  [ "$jobs" -ge 1 ] || jobs=1
fi

if [ -d "$target/release" ]; then log "building ${sha:0:12} on the last build ($jobs jobs)"; else log "first build on this host, every crate ($jobs jobs): this takes a while"; fi
started="$(date +%s)"
# A clean environment: a caller's RUSTFLAGS or CARGO_* would rebuild everything, or build another program.
# From apps/daemon-rs, whose .cargo/config.toml holds SQLite's build options.
(cd "$src/apps/daemon-rs" && env -i HOME="$build" CARGO_HOME="$build/cargo" CARGO_TARGET_DIR="$target" CARGO_TERM_COLOR=never \
  PATH="$rust/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
  ${HTTPS_PROXY:+HTTPS_PROXY="$HTTPS_PROXY"} ${https_proxy:+https_proxy="$https_proxy"} \
  nice -n 10 cargo build --release --locked -q -j "$jobs" -p orq-root-8 --bin orquester-daemon) || fail "cargo build failed"

# Proven where it will run, before it gets its name: it finds the release's assets and a node.
bin="$release/apps/daemon-rs/bin"
mkdir -p -- "$bin"
trap 'rm -f -- "$bin/.orquester-daemon.new"' EXIT
install -m 0755 -- "$target/release/orquester-daemon" "$bin/.orquester-daemon.new"
checked="$("$bin/.orquester-daemon.new" self-check </dev/null)" || fail "the built daemon does not run here"
case "$checked" in
  *"$release/apps/daemon-rs/assets"*) ;;
  *) fail "the built daemon does not find this release's files: $checked" ;;
esac
mv -f -- "$bin/.orquester-daemon.new" "$bin/orquester-daemon"
log "built ${sha:0:12} in $(($(date +%s) - started))s: $bin/orquester-daemon ($(du -m -- "$bin/orquester-daemon" | cut -f1) MB)"

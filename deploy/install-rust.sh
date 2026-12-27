#!/usr/bin/env bash
# Install the pinned Rust toolchain that builds the daemon (apps/daemon-rs) into
# /opt/orquester-tools/rust/<version>, and a C compiler when the host has none (SQLite, zlib, zstd and
# ring are compiled from source). It touches no other Rust on the host: nothing goes on PATH, and
# deploy/build-daemon.sh names it by path. Idempotent: does nothing when the pinned version is
# already there. Run as root:
#
#     [sudo] bash deploy/install-rust.sh
#
# remote-provision.sh and remote-update.sh run it before deploy/build-daemon.sh.
# To bump: set RUST_VERSION and the six sha256 values, each from
# https://static.rust-lang.org/dist/<component>-<version>-<arch>-unknown-linux-gnu.tar.xz.sha256.
# Environment: RUST_ROOT (default /opt/orquester-tools/rust), for local testing only.
set -euo pipefail

RUST_VERSION=1.96.0
RUSTC_SHA256_X86_64=7d7fa1d0cfb0fab71a956bb78f41107202c17f30ab56c45288e869a37fd9633d
CARGO_SHA256_X86_64=dee75c3c8f9f600ad75bc0c93249e767d3047845a4dd668327ce43ab039ba266
RUST_STD_SHA256_X86_64=c09c7c646248f14f473f5f7a029af15ee57c3a9f9bc93dfa72d9621938586b82
RUSTC_SHA256_AARCH64=76b1a6e8dd1636e364d4bbba685485ff44eee5ff6434add089bab4c703c7e19d
CARGO_SHA256_AARCH64=09ea03e74aa94e07db7bc00bd2ec1ad86d90a7348c89fde3909a8922543b949f
RUST_STD_SHA256_AARCH64=538e85452709687797d990579a491ff9b02f8bffba4a5d54cfa945e28868053e
RUST_ROOT="${RUST_ROOT:-/opt/orquester-tools/rust}"

log() { printf '[install-rust] %s\n' "$*"; }
fail() { printf '[install-rust] ERROR: %s\n' "$*" >&2; exit 1; }

case "$(uname -m)" in
  x86_64|amd64)  arch=x86_64;  rustc_sha=$RUSTC_SHA256_X86_64;  cargo_sha=$CARGO_SHA256_X86_64;  std_sha=$RUST_STD_SHA256_X86_64 ;;
  aarch64|arm64) arch=aarch64; rustc_sha=$RUSTC_SHA256_AARCH64; cargo_sha=$CARGO_SHA256_AARCH64; std_sha=$RUST_STD_SHA256_AARCH64 ;;
  *) fail "unsupported architecture $(uname -m)" ;;
esac
mkdir -p -- "$RUST_ROOT" 2>/dev/null && [ -w "$RUST_ROOT" ] || fail "cannot write $RUST_ROOT: must run as root (use sudo)"

missing=()
command -v cc >/dev/null 2>&1 || missing+=(gcc libc6-dev)
command -v xz >/dev/null 2>&1 || missing+=(xz-utils)
if [ "${#missing[@]}" -gt 0 ]; then
  log "installing ${missing[*]}"
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq || true
  apt-get install -y "${missing[@]}" || fail "could not install ${missing[*]}"
fi

version_of() { "$1/bin/rustc" --version 2>/dev/null | awk '{ print $2 }' || true; }
dir="$RUST_ROOT/$RUST_VERSION"
if [ "$(version_of "$dir")" = "$RUST_VERSION" ] && [ -x "$dir/bin/cargo" ]; then
  log "rust $RUST_VERSION already installed at $dir"
  exit 0
fi

log "installing rust $RUST_VERSION ($arch) -> $dir"
# Beside the final place, so the last step is one rename and a half-done install is never used.
work="$(mktemp -d "$RUST_ROOT/.install.XXXXXX")"
trap 'rm -rf "$work"' EXIT
triple="$arch-unknown-linux-gnu"
for part in "rustc $rustc_sha" "cargo $cargo_sha" "rust-std $std_sha"; do
  read -r component sha <<<"$part"
  name="$component-$RUST_VERSION-$triple"
  curl -fsSL --retry 3 -o "$work/$name.tar.xz" "https://static.rust-lang.org/dist/$name.tar.xz"
  printf '%s  %s\n' "$sha" "$work/$name.tar.xz" | sha256sum -c --quiet - || fail "sha256 mismatch for $name.tar.xz — not installing"
  tar -C "$work" -xJf "$work/$name.tar.xz"
  bash "$work/$name/install.sh" --prefix="$work/rust" --disable-ldconfig --without=rust-docs >/dev/null
  rm -rf -- "${work:?}/$name" "$work/$name.tar.xz"
done
[ "$(version_of "$work/rust")" = "$RUST_VERSION" ] || fail "the installed rustc does not report $RUST_VERSION"
chmod 0755 "$work/rust"
rm -rf -- "$dir"
mv -T -- "$work/rust" "$dir"
# Earlier pinned versions (~600 MB each); a rollback that rebuilds an old release installs its own again.
for old in "$RUST_ROOT"/[0-9]*; do
  [ "$old" = "$dir" ] || { rm -rf -- "$old"; log "removed $old"; }
done
log "rust $RUST_VERSION at $dir"

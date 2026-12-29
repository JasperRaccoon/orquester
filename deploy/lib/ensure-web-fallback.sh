#!/usr/bin/env bash
# Runs ON the VPS (from a release, called by remote-provision.sh and remote-update.sh, as root).
# Makes the daemon env file name the previous release's web build, from which the daemon serves the
# hashed assets (lazily loaded chunks) the live build no longer has — so pages opened before an
# update keep working after the switch:
#   ORQUESTER_WEB_FALLBACK_DIR=/opt/orquester-previous/apps/web/dist
# Adds the line only when the file has no ORQUESTER_WEB_FALLBACK_DIR= line yet — an existing value,
# even one set by hand (or set empty to turn the fallback off), is never overwritten. The file keeps
# its owner and stays 0600.
# usage: ensure-web-fallback.sh <env-file>
set -euo pipefail
# shellcheck source=deploy/lib/env-line.sh
. "$(dirname "$0")/env-line.sh"

env_file="${1:?usage: ensure-web-fallback.sh <env-file>}"
ensure_env_line web-fallback "$env_file" ORQUESTER_WEB_FALLBACK_DIR /opt/orquester-previous/apps/web/dist \
  "The previous release's web build: hashed assets the live build lacks are served from it (added by deploy)."

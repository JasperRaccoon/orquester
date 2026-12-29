#!/usr/bin/env bash
# Runs ON the VPS (from the checkout, called by remote-provision.sh and remote-update.sh, as root).
# Makes the daemon env file name the daemon's public origin, which boxes (macOS runners
# especially) dial and the boxes Connection settings use by default:
#   ORQUESTER_PUBLIC_URL=https://<domain>
# Adds the line only when the file has no ORQUESTER_PUBLIC_URL= line yet — an existing value,
# even one set by hand, is never overwritten. The file keeps its owner and stays 0600.
# usage: ensure-public-url.sh <env-file> <domain>   (an empty domain does nothing)
set -euo pipefail
# shellcheck source=deploy/lib/env-line.sh
. "$(dirname "$0")/env-line.sh"

env_file="${1:?usage: ensure-public-url.sh <env-file> <domain>}"
domain="${2:-}"

if [ -z "$domain" ]; then
  echo "[public-url] no domain configured — ORQUESTER_PUBLIC_URL not managed"
  exit 0
fi
case "$domain" in
  *[!0-9A-Za-z.-]*) echo "[public-url] invalid domain '$domain'" >&2; exit 1 ;;
esac
ensure_env_line public-url "$env_file" ORQUESTER_PUBLIC_URL "https://$domain" \
  "The daemon's public origin (boxes dial it; added by deploy from the target's domain)."

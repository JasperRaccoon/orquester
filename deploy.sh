#!/usr/bin/env bash
# Orquester VPS lifecycle tool: deploy, provision, verify, rollback, logs,
# rotate-password, reset-2fa. Targets: deploy/targets.conf (gitignored — copy
# deploy/targets.conf.example).
# -E: without errtrace bash does not inherit the ERR trap into functions, and
# everything below runs inside main()/cmd_* — the trap would be dead code.
set -Eeuo pipefail
trap 'printf "[deploy] failed at %s:%s\n" "${BASH_SOURCE[0]}" "$LINENO" >&2' ERR

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=deploy/lib/common.sh
. "$here/deploy/lib/common.sh"

CONF="${ORQ_TARGETS_CONF:-$here/deploy/targets.conf}"
DRY_RUN=0
STEP=""

usage() {
  cat <<'EOF'
usage: ./deploy.sh [--dry-run|-n] <command> [args]

commands:
  deploy [target|all]        update + restart + verify each target (default: all);
                             a release that fails its health check is rolled back
  provision <target>         first-time setup of a fresh Ubuntu VPS
  verify [target|all]        read-only: HEAD, live/previous/kept releases, version stamp, health,
                             service, which daemon runs, bundle hash, orq-agent, Go, Rust
  rollback <target> <sha>    switch the target to <sha> (a kept release without a rebuild,
                             otherwise built beside the live one first), restart, verify
  logs <target> [-n N]       tail the daemon journal (default 50 lines)
  rotate-password <target>   generate + install a new HTTP password (shown once)
  reset-2fa <target> [--yes] turn the login second factor OFF (lost phone and recovery
                             codes): deletes it on the server and restarts the daemon;
                             asks for confirmation unless --yes

targets: deploy/targets.conf — copy deploy/targets.conf.example and fill it in.
EOF
}

sudo_word() { # prints "sudo" (or nothing) for the current target
  if [ "$T_SUDO" = "yes" ]; then printf 'sudo'; fi
}

# Anything that ends up inside a remote command string must be validated first —
# an unchecked argument is arbitrary code execution on the VPS.
require_safe_ref() { # <value> <what>
  case "$1" in
    ""|*[!0-9A-Za-z._/-]*) die "$2 must match [0-9A-Za-z._/-]+ (got '$1')" ;;
  esac
}
require_number() { # <value> <what>
  case "$1" in
    ""|*[!0-9]*) die "$2 must be a number (got '$1')" ;;
  esac
}

# preflight: refuse to deploy anything that isn't pushed. Under --dry-run,
# failures degrade to warnings so the command chain can still be inspected.
preflight_pushed() { # <branch>
  local branch="$1" msg="" head remote
  if [ -n "$(git -C "$here" status --porcelain)" ]; then
    msg="working tree is dirty — commit or stash first"
  else
    git -C "$here" fetch origin -q
    head="$(git -C "$here" rev-parse HEAD)"
    if ! remote="$(git -C "$here" rev-parse "origin/$branch" 2>/dev/null)"; then
      msg="origin/$branch not found — push first: git push origin $branch"
    elif [ "$head" != "$remote" ]; then
      msg="local HEAD is not origin/$branch — push first: git push origin $branch"
    fi
  fi
  [ -z "$msg" ] && return 0
  if [ "$DRY_RUN" -eq 1 ]; then warn "$msg (continuing: dry-run)"; return 0; fi
  warn "$msg"
  return 1
}

find_chrome() {
  if [ -n "${SMOKE_CHROME:-}" ]; then printf '%s' "$SMOKE_CHROME"; return 0; fi
  local c
  for c in google-chrome google-chrome-stable chromium chromium-browser; do
    if command -v "$c" >/dev/null 2>&1; then command -v "$c"; return 0; fi
  done
  for c in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
           "/Applications/Chromium.app/Contents/MacOS/Chromium"; do
    if [ -x "$c" ]; then printf '%s' "$c"; return 0; fi
  done
  return 1
}

smoke_test() { # uses T_DOMAIN; a smoke failure fails the target's deploy
  if [ -z "$T_DOMAIN" ]; then
    info "no domain configured — skipping browser smoke test"
    return 0
  fi
  local chrome
  if ! chrome="$(find_chrome)"; then
    warn "SKIPPED smoke test for https://$T_DOMAIN — no Chrome/Chromium found (set SMOKE_CHROME=/path/to/chrome)"
    return 0
  fi
  if [ "$DRY_RUN" -eq 1 ]; then
    info "DRY-RUN local: SMOKE_CHROME=$chrome node scripts/smoke-web.mjs https://$T_DOMAIN"
    return 0
  fi
  info "smoke test: https://$T_DOMAIN"
  SMOKE_CHROME="$chrome" node "$here/scripts/smoke-web.mjs" "https://$T_DOMAIN"
}

# remote_update <name> <payload> [KEY=VAL ...]: runs remote-update.sh; on failure names what
# happened from its exit code (an automatic revert to the previous release, or a
# revert that failed too) in STEP and in a loud warning.
remote_update() {
  local name="$1" rc=0
  shift
  STEP="remote-update"
  run_payload "$@" || rc=$?
  case "$rc" in
    0) return 0 ;;
    3)
      STEP="remote-update: unhealthy, AUTO-REVERTED to the previous release"
      warn "$name: the new release failed its health check and was ROLLED BACK — the previous release is running. The deploy FAILED." ;;
    5)
      STEP="remote-update: another update is running on the host"
      warn "$name: another update (a deploy or the self-update unit) is running there — nothing was changed. Retry when it ends." ;;
    4)
      STEP="remote-update: unhealthy, and the AUTO-REVERT FAILED — daemon not healthy"
      warn "$name: the new release failed its health check and the previous release did not come back either — the daemon is NOT healthy. Act now: ./deploy.sh logs $name" ;;
  esac
  return 1
}

cmd_deploy_target() {
  local name="$1" s
  load_target "$CONF" "$name"
  build_ssh_args
  s="$(sudo_word)"
  info "=== deploy $name ($T_USER@$T_HOST) ==="
  STEP="preflight";     preflight_pushed "$T_BRANCH" || return 1
  remote_update "$name" "$here/deploy/lib/remote-update.sh" "SUDO=$s" "BRANCH=$T_BRANCH" "DOMAIN=$T_DOMAIN" || return 1
  STEP="smoke-test";    smoke_test || return 1
  ok "$name deployed"
}

cmd_rollback() {
  local name="$1" sha="$2" s
  require_safe_ref "$sha" "rollback ref"
  load_target "$CONF" "$name"
  build_ssh_args
  s="$(sudo_word)"
  info "=== rollback $name -> $sha ($T_USER@$T_HOST) ==="
  remote_update "$name" "$here/deploy/lib/remote-update.sh" "SUDO=$s" "BRANCH=$T_BRANCH" "RESET_REF=$sha" "DOMAIN=$T_DOMAIN" || return 1
  STEP="smoke-test";    smoke_test || return 1
  ok "$name rolled back to $sha"
}

cmd_rotate_password() {
  local name="$1" s
  load_target "$CONF" "$name"
  build_ssh_args
  s="$(sudo_word)"
  info "=== rotate-password $name ($T_USER@$T_HOST) ==="
  # The daemon hashes ORQUESTER_HTTP_PASSWORD only when daemon.json has no
  # passwordHash yet (migrateHttpPassword, apps/daemon/src/daemon-config.ts) — a restart
  # alone leaves the OLD password valid. So: patch daemon.env, delete the stale
  # hash, restart, then PROVE the rotation by comparing daemon.json's stored
  # hash across the restart before printing anything. The new hash signs every
  # device out on boot (apps/daemon/src/auth/sessions.ts); API tokens stay.
  remote_run "set -e
env_file=/etc/orquester/daemon.env
cfg=/var/lib/orquester/daemon/daemon.json
stored_hash() { ${s:+$s }node -e \"const c=JSON.parse(require('fs').readFileSync(process.argv[1],'utf8'));process.stdout.write(String(((c.transports||{}).http||{}).passwordHash||''))\" \"\$cfg\" 2>/dev/null; }
${s:+$s }grep -q '^ORQUESTER_HTTP_PASSWORD=' \"\$env_file\" || { echo \"rotate-password: no ORQUESTER_HTTP_PASSWORD= line in \$env_file — nothing rotated\" >&2; exit 1; }
before=\$(stored_hash || true)
new=\$(openssl rand -base64 32)
${s:+$s }sed -i \"s|^ORQUESTER_HTTP_PASSWORD=.*|ORQUESTER_HTTP_PASSWORD=\$new|\" \"\$env_file\"
# From here the new password exists only on this box. If anything below aborts
# (restart fails, /health never comes up) \`set -e\` would exit silently and the
# operator would never see it — always leave the recovery hint behind.
trap 'echo \"rotate-password: FAILED after the new password was written — the daemon may be down (${s:+$s }systemctl status orquester).\" >&2; echo \"rotate-password: read the installed value with: ${s:+$s }grep ORQUESTER_HTTP_PASSWORD \$env_file\" >&2' ERR
if ${s:+$s }test -f \"\$cfg\"; then
  ${s:+$s }node -e \"const fs=require('fs'),f=process.argv[1],c=JSON.parse(fs.readFileSync(f,'utf8'));if(c.transports&&c.transports.http)delete c.transports.http.passwordHash;fs.writeFileSync(f,JSON.stringify(c,null,2)+'\n')\" \"\$cfg\"
fi
${s:+$s }systemctl restart orquester
curl -fsS --max-time 10 --retry 600 --retry-delay 1 --retry-max-time 600 --retry-connrefused http://127.0.0.1:47831/health 2>/dev/null \
  || curl -fsS --max-time 10 http://127.0.0.1:47831/health; echo
after=\$(stored_hash || true)
if [ \"\$after\" = \"\$before\" ] && [ -n \"\$after\" ]; then
  echo 'rotate-password: FAILED — the stored hash did not change, the OLD password is still valid' >&2
  echo \"rotate-password: read the installed value with: ${s:+$s }grep ORQUESTER_HTTP_PASSWORD \$env_file\" >&2
  exit 1
fi
if [ -z \"\$after\" ]; then
  # The health check passed, so the daemon is up and has already re-hashed the
  # NEW password — it is live even though the hash read came back empty. Never
  # swallow it here or the operator is locked out of a password only the VPS knows.
  echo 'rotate-password: WARNING — could not read the stored hash in daemon.json to confirm the rotation.' >&2
  echo 'The new password below is most likely already ACTIVE. Verify by logging in.' >&2
  echo \"If it is not, read the installed value with: ${s:+$s }grep ORQUESTER_HTTP_PASSWORD \$env_file\" >&2
  echo '============================================================'
  echo 'NEW PASSWORD (shown once — save it now):'
  echo \"\$new\"
  echo '============================================================'
  exit 1
fi
echo '============================================================'
echo 'NEW PASSWORD (shown once — save it now):'
echo \"\$new\"
echo '============================================================'"
}

cmd_reset_2fa() {
  local name="$1" yes="$2" s answer
  load_target "$CONF" "$name"
  build_ssh_args
  s="$(sudo_word)"
  info "=== reset-2fa $name ($T_USER@$T_HOST) ==="
  # Nothing changes under --dry-run, so there is nothing to confirm.
  if [ "$yes" -ne 1 ] && [ "$DRY_RUN" -ne 1 ]; then
    [ -t 0 ] || die "reset-2fa: refusing to turn off the second factor without confirmation — run it in a terminal or pass --yes"
    warn "this turns OFF two-step sign-in on '$name': the password alone will sign in again."
    warn "it deletes the authenticator secret and every recovery code, and restarts the daemon."
    warn "signed-in devices and API tokens stay valid. Set the factor up again in Settings → Server."
    printf 'Type the target name (%s) to continue: ' "$name"
    read -r answer || answer=""
    [ "$answer" = "$name" ] || die "reset-2fa: not confirmed — nothing changed"
  fi
  # The daemon rewrites the factor file while it runs (lastUsedStep, failed-challenge
  # state), so stop it before deleting — an rm before a plain restart could be undone
  # by a write in between. An absent file means the second factor is off.
  # auth-sessions.json and daemon.env are deliberately left alone.
  remote_run "set -e
f=/var/lib/orquester/daemon/auth-second-factor.json
if ! ${s:+$s }test -e \"\$f\"; then
  echo \"reset-2fa: no second factor is set up on this server (\$f is absent) — nothing to do, daemon not restarted\"
  exit 0
fi
trap 'echo \"reset-2fa: FAILED — the daemon may be stopped. Check: ${s:+$s }systemctl status orquester; start it: ${s:+$s }systemctl start orquester\" >&2' ERR
${s:+$s }systemctl stop orquester
${s:+$s }rm -f \"\$f\"
${s:+$s }systemctl start orquester
curl -fsS --max-time 10 --retry 600 --retry-delay 1 --retry-max-time 600 --retry-connrefused http://127.0.0.1:47831/health 2>/dev/null \
  || curl -fsS --max-time 10 http://127.0.0.1:47831/health; echo
echo 'reset-2fa: second factor removed and the daemon is healthy — the password alone signs in now'"
}

cmd_provision() {
  local name="$1"
  load_target "$CONF" "$name"
  build_ssh_args
  [ -n "$T_DOMAIN" ] || die "target '$name': provision requires 'domain' in targets.conf"
  [ -n "$T_REPO" ]   || die "target '$name': provision requires 'repo' in targets.conf"
  info "=== provision $name ($T_USER@$T_HOST, domain $T_DOMAIN) ==="
  info "prerequisite: a DNS A record for $T_DOMAIN must already point at $T_HOST"
  RUN_AS_ROOT=1 run_payload "$here/deploy/lib/remote-provision.sh" \
    "DOMAIN=$T_DOMAIN" "REPO=$T_REPO" "BRANCH=$T_BRANCH" || die "provision failed"
  if [ "$DRY_RUN" -eq 1 ]; then return 0; fi
  info "checking https://$T_DOMAIN/api/auth/info (TLS issuance can take a moment)"
  curl -fsS --retry 10 --retry-delay 3 "https://$T_DOMAIN/api/auth/info"; echo
  ok "$name provisioned"
}

# run_for_targets <fn> <selector>: per-target, continue on failure, summarize.
# Each target runs in a SUBSHELL so a config-level `die` (missing key, bad ssh
# key path) kills only that target instead of the whole run; the subshell's EXIT
# trap hands STEP back through a temp file, since it can't set the parent's var.
run_for_targets() {
  local fn="$1" sel="$2" t rc=0 names results=""
  # Same actionable message as load_target's: the `all` selector (the default for
  # deploy/verify) must not fall through to a raw sed error on a first run.
  [ -f "$CONF" ] || die "no targets file at $CONF — copy deploy/targets.conf.example to deploy/targets.conf and fill in your hosts"
  if [ "$sel" = "all" ]; then
    names="$(list_targets "$CONF")"
    [ -n "$names" ] || die "no targets defined in $CONF"
  else
    names="$sel"
  fi
  STEPFILE="$(mktemp "${TMPDIR:-/tmp}/orq-deploy-step.XXXXXX")"
  for t in $names; do
    STEP=""
    : > "$STEPFILE"
    if ( trap 'printf "%s" "$STEP" > "$STEPFILE"' EXIT; "$fn" "$t" ); then
      results="${results}  $t: OK\n"
    else
      STEP="$(cat "$STEPFILE")"
      results="${results}  $t: FAILED${STEP:+ (step: $STEP)}\n"
      rc=1
    fi
  done
  rm -f "$STEPFILE"
  info "=== summary ==="
  printf '%b' "$results"
  return "$rc"
}

cmd_verify_target() {
  local name="$1" s
  load_target "$CONF" "$name"
  build_ssh_args
  s="$(sudo_word)"
  info "=== verify $name ($T_USER@$T_HOST) ==="
  STEP="verify"
  # /opt/orquester is a symlink to the live release (a linked worktree of
  # /opt/orquester-releases/repo.git; git -C and the paths below go through it), or a plain
  # checkout on a host no layout-aware update has converted yet.
  remote_run "set -e
echo \"HEAD=\$(${s:+$s }git -C /opt/orquester rev-parse --short HEAD)\"
if [ -L /opt/orquester ]; then live=\$(readlink -f /opt/orquester); echo \"release=\${live##*/}\"; else echo 'release=none (a plain checkout: the next deploy converts it)'; fi
prev=\$(readlink -e /opt/orquester-previous 2>/dev/null || echo none); echo \"previous=\${prev##*/}\"
kept=''
for d in /opt/orquester-releases/*/; do
  [ -d \"\$d\" ] || continue
  n=\$(basename \"\$d\")
  case \"\$n\" in repo.git|tooling) continue ;; esac
  [ -f \"\$d.orq-release-complete\" ] || n=\"\$n(incomplete)\"
  kept=\"\${kept:+\$kept }\$n\"
done
echo \"releases=\${kept:-none}\"
echo \"stamp=\$(cat /opt/orquester/.orquester-version.json 2>/dev/null || echo 'none')\"
curl -fsS http://127.0.0.1:47831/health; echo
echo \"service=\$(systemctl is-active orquester)\"
exe=\$(${s:+$s }readlink \"/proc/\$(systemctl show -p MainPID --value orquester)/exe\" || true)
case \"\$exe\" in */orquester-daemon*) echo \"daemon=rust (\$exe)\" ;; */node*) echo 'daemon=node (TypeScript)' ;; *) echo 'daemon=unknown' ;; esac
echo \"update-path=\$(systemctl is-active orquester-update.path || true)\"
echo \"bundle=\$(curl -s http://127.0.0.1:47831/ | grep -o 'index-[^.]*\.js' | head -n1)\"
echo \"box-agent=\$(node -p \"require('/opt/orquester/apps/box-agent/dist/manifest.json').version\" 2>/dev/null || echo 'not prebuilt')\"
echo \"go=\$(/usr/local/go/bin/go version 2>/dev/null || echo missing)\"
echo \"rust=\$(ls /opt/orquester-tools/rust 2>/dev/null | paste -sd ' ' | grep . || echo missing)\""
}

cmd_logs() {
  local name="$1" n="$2" s
  load_target "$CONF" "$name"
  build_ssh_args
  s="$(sudo_word)"
  remote_run "${s:+$s }journalctl -u orquester -n $n --no-pager"
}

main() {
  local cmd target n
  if [ "${1:-}" = "--dry-run" ] || [ "${1:-}" = "-n" ]; then DRY_RUN=1; shift; fi
  if [ $# -eq 0 ]; then usage; exit 2; fi
  cmd="$1"; shift
  case "$cmd" in
    # `|| exit 1`: a recorded per-target failure is an expected outcome, not a
    # crash — keep the ERR trap's "failed at <line>" noise out of the summary.
    deploy) run_for_targets cmd_deploy_target "${1:-all}" || exit 1 ;;
    provision)
      [ $# -eq 1 ] || die "usage: ./deploy.sh provision <target>"
      cmd_provision "$1" ;;
    verify) run_for_targets cmd_verify_target "${1:-all}" || exit 1 ;;
    rollback)
      [ $# -eq 2 ] || die "usage: ./deploy.sh rollback <target> <sha>"
      cmd_rollback "$1" "$2" || die "rollback failed${STEP:+ (step: $STEP)}" ;;
    rotate-password)
      [ $# -eq 1 ] || die "usage: ./deploy.sh rotate-password <target>"
      cmd_rotate_password "$1" ;;
    reset-2fa)
      if [ $# -eq 2 ] && [ "$2" = "--yes" ]; then
        cmd_reset_2fa "$1" 1
      else
        [ $# -eq 1 ] || die "usage: ./deploy.sh reset-2fa <target> [--yes]"
        cmd_reset_2fa "$1" 0
      fi ;;
    logs)
      [ $# -ge 1 ] || die "usage: ./deploy.sh logs <target> [-n N]"
      target="$1"; shift
      n=50
      if [ "${1:-}" = "-n" ]; then
        n="${2:-}"; require_number "$n" "logs: -n"
      fi
      cmd_logs "$target" "$n" ;;
    -h|--help|help) usage ;;
    *) usage; die "unknown command: $cmd" ;;
  esac
}

main "$@"

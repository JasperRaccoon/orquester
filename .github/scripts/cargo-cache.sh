#!/usr/bin/env bash
# Lets cargo reuse a target directory that came from a cache, in a checkout that is new. Cargo takes a
# file changed after its crate was compiled for a changed file, and a checkout writes every file now:
#
#     cargo-cache.sh restored    after the checkout and the cache: the files that are as they were when
#                                the cache was made get an old date, so only what changed is compiled
#     cargo-cache.sh built       after a build that succeeded: notes which files it was made from
#
# Run from the repository's root. Cache apps/daemon-rs/target only after "built": without its note
# (a build that failed), "restored" leaves every file new and cargo compiles all of them again.
set -euo pipefail
export LC_ALL=C

note=apps/daemon-rs/target/.built-from
sources() { git -c core.quotePath=false ls-files -s -- apps/daemon-rs | sort; }

case "${1:-}" in
  restored)
    [ -f "$note" ] || { echo "no earlier build to start from"; exit 0; }
    # A line is "mode hash stage<TAB>path": the same line is the same content at the same path.
    sources | comm -12 - "$note" | cut -f2- | tr '\n' '\0' | xargs -0 touch -t 200001010000
    echo "$(sources | comm -23 - "$note" | wc -l | tr -d ' ') files of the daemon changed since the cached build"
    rm -f "$note"
    ;;
  built) sources > "$note" ;;
  *) echo "usage: cargo-cache.sh restored|built" >&2; exit 2 ;;
esac

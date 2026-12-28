# Sourced by the packages' `test` scripts, from the package's directory: a temporary directory for this run,
# removed with the shell. It holds what the tests leave behind and the transpile and compile caches the run's
# processes share (every test file is a process of its own), so the shared tsx cache never grows.
# Short, for the sockets the tests make; no dot, which paths derived from it would have to escape.
TMPDIR=$(mktemp -d /tmp/oqtXXXXXX) || exit 1
trap 'rm -rf "$TMPDIR"' EXIT
export TMPDIR NODE_COMPILE_CACHE="$TMPDIR/v8"

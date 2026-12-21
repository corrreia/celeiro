#!/usr/bin/env bash
# Checks a workerd binary for celeiro's couplings to workerd internals
# (docs/scope.md): the bundled Workers' source is embedded in it as text.
# The list lives in crates/celeiro-runtime/src/couplings.rs; every node runs
# the same check before it takes a new workerd. Run it after bumping
# PINNED_WORKERD:
#   ./scripts/fetch-workerd.sh && ./scripts/check-workerd.sh
# What it cannot see (the bucket layout in workerd's Rust code) is covered by
# the tests of crates/celeiro-node/src/sys/ids.rs and inventory.rs.
set -euo pipefail
BIN="${1:-$(dirname "$0")/../bin/workerd}"
[ -x "$BIN" ] || { echo "no workerd at $BIN (run scripts/fetch-workerd.sh)" >&2; exit 1; }
"$BIN" --version
BIN="$(realpath "$BIN")"
cd "$(dirname "$0")/.."
exec cargo run -q -p celeiro-cli -- check-workerd "$BIN"

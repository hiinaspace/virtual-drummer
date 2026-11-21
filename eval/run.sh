#!/usr/bin/env bash
# One-command tracker evaluation. Run on the devbox (cc-dev exec -s -- eval/run.sh ...):
# builds drumeval, simulates players, runs every case, scores, writes eval/out/.
#   eval/run.sh [--split tune|heldout|all] [--quick] [--no-plots]
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -q -p drumrender --bin drumeval
# Public corpus (downloaded once into eval/data/asap; needs network the first time).
if [ ! -f eval/out/asap/SOURCE.json ]; then
  uv run --no-project --python python3 python3 -I eval/fetch_asap.py || echo "asap: fetch failed; corpus section skipped" >&2
fi
exec uv run --no-project --python python3 python3 -I eval/run.py "$@"

#!/usr/bin/env bash
# Build the CLAP bundle on the cc-dev devbox, make it load on the Ubuntu desktop, install it.
# Run from the repo root. Heredocs/ssh: this script already redirects stdin.
set -euo pipefail
cd "$(dirname "$0")/.."
cc-dev up --flake . >/dev/null
cc-dev exec -s -- sh -c '
  cargo xtask bundle virtual-drummer --release &&
  cp target/bundled/virtual-drummer.clap target/bundled/virtual-drummer-sys.clap &&
  patchelf --remove-rpath target/bundled/virtual-drummer-sys.clap' </dev/null
cc-dev fetch target/bundled/virtual-drummer-sys.clap </dev/null
mkdir -p ~/.clap
cp .cc-dev/virtual-drummer-sys.clap ~/.clap/virtual-drummer.clap
ldd ~/.clap/virtual-drummer.clap
# The validator activates the plugin dozens of times with random input; keep those session logs
# out of the real state dir (~/.local/state/virtual-drummer).
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
XDG_STATE_HOME="$scratch" clap-validator validate ~/.clap/virtual-drummer.clap | tail -1

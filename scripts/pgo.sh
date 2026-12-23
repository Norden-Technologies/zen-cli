#!/usr/bin/env bash
# LLVM profile-guided optimization workflow for the zen-cli Rust port.
#
# 1. build an instrumented release binary (-Cprofile-generate)
# 2. run the deterministic MCP session workload against it
# 3. merge the raw profiles with llvm-profdata
# 4. rebuild with -Cprofile-use and fat LTO (profile release-pgo)
#
# Requires: cargo, rustc, llvm-profdata, uv. Run from the workspace root; the
# caller is responsible for having those tools on PATH (e.g. through
# `nix shell nixpkgs#cargo nixpkgs#rustc nixpkgs#llvm`).
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

PGO_DIR=${PGO_DIR:-$ROOT/artifacts/pgo}
ITERATIONS=${ITERATIONS:-5}
PROFDATA=${PROFDATA:-$(command -v llvm-profdata || true)}

if [ -z "$PROFDATA" ]; then
  echo "llvm-profdata not found; falling back to -Ctarget-cpu=native (documented fallback)" >&2
  RUSTFLAGS="-Ctarget-cpu=native" cargo build --profile release-pgo --bin zen-cli
  exit 0
fi

rm -rf "$PGO_DIR"
mkdir -p "$PGO_DIR"

echo "==> instrumented build"
RUSTFLAGS="-Cprofile-generate=$PGO_DIR" cargo build --release --bin zen-cli

echo "==> representative workload ($ITERATIONS sessions)"
uv run scripts/baseline_harness.py --mode bench --server rust \
  --rust-binary target/release/zen-cli --iterations "$ITERATIONS"

echo "==> merging profiles"
"$PROFDATA" merge -o "$PGO_DIR/merged.profdata" "$PGO_DIR"

echo "==> PGO + fat LTO build"
RUSTFLAGS="-Cprofile-use=$PGO_DIR/merged.profdata" \
  cargo build --profile release-pgo --bin zen-cli

echo "PGO binary: target/release-pgo/zen-cli"

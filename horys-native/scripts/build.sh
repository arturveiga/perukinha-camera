#!/usr/bin/env bash
set -euo pipefail

if ! command -v cargo >/dev/null 2>&1; then
  echo "Cargo não encontrado. Instale o Rust estável em https://rustup.rs/" >&2
  exit 1
fi

cargo fmt --all -- --check
cargo test --workspace


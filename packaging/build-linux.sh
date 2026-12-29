#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p target/linux
docker run --rm --platform linux/amd64 -v "$PWD:/src:ro" -v "$PWD/target/linux:/out" \
  -w /src -e CARGO_TARGET_DIR=/build rust:1.99.1-bookworm bash -euo pipefail -c '
  rev=e110812fe1b6726459ce709ec11e7cb4f59c9643
  target=x86_64-unknown-linux-gnu
  grep -Fq "rev = \"$rev\"" Cargo.toml
  cargo build --locked --release --target "$target" --bin cpr-carpool-plus
  sdk=("$CARGO_HOME"/git/checkouts/codex-proxy-rs-*/"${rev:0:7}"*)
  test "$(git -C "${sdk[0]}" rev-parse HEAD)" = "$rev"
  cargo build --locked --release --target "$target" --manifest-path "${sdk[0]}/backend/apps/plugin-cli/Cargo.toml" --bin cpr-plugin
  "/build/$target/release/cpr-plugin" package --manifest plugin.json \
    --binary "/build/$target/release/cpr-carpool-plus" --target "$target" --output-dir /out
  ls /out/*.tar.gz /out/*.sha256
'

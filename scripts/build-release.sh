#!/usr/bin/env bash
# 发布构建（release + strip + lto）。
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --locked
ls -lh target/release/my-tty

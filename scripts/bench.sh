#!/usr/bin/env bash
# 对已启动的 my-tty 和已配置的 SSH 别名跑基准。
# BASE=http://127.0.0.1:8099 MYTTY_PASSWORD=... SSH_ALIAS=test SSH_PASSWORD=... ./scripts/bench.sh
set -euo pipefail
cd "$(dirname "$0")/.."
: "${BASE:?set BASE}"
: "${MYTTY_PASSWORD:?set MYTTY_PASSWORD}"
: "${SSH_ALIAS:?set SSH_ALIAS}"
: "${SSH_PASSWORD:?set SSH_PASSWORD}"
export BASE MYTTY_PASSWORD SSH_ALIAS SSH_PASSWORD
node bench/terminal.mjs
node bench/sftp.mjs

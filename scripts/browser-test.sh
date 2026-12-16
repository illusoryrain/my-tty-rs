#!/usr/bin/env bash
# 浏览器回归：需要先在 tests/browser 里 npm ci 并安装 chromium。
set -euo pipefail
cd "$(dirname "$0")/.."

# SSH 层完全由 src/ssh 实现；出现对系统 ssh 的依赖直接失败。
if grep -rn "/usr/bin/ssh" src/ >/dev/null 2>&1; then
  echo "src/ 中不应出现系统 ssh 依赖" >&2
  exit 1
fi

PORT="${PORT:-17389}"
PASSWORD="browser-$(date +%s)"
ROOT="$(mktemp -d)"
LOG="$(mktemp)"
CONFIG="$(mktemp)"
echo '{}' >"$CONFIG"
PID=""

cleanup() {
  if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
    kill "$PID" 2>/dev/null || true
    wait "$PID" 2>/dev/null || true
  fi
  rm -rf "$ROOT" "$LOG" "$CONFIG"
}
trap cleanup EXIT

if curl -fsS "http://127.0.0.1:$PORT/" >/dev/null 2>&1; then
  echo "端口 $PORT 已被占用，请换一个 PORT" >&2
  exit 2
fi

if [ ! -d tests/browser/node_modules ]; then
  echo "缺少 tests/browser/node_modules，请先执行：npm --prefix tests/browser ci" >&2
  exit 2
fi

cargo build
HOME="$ROOT" ./target/debug/my-tty --config "$CONFIG" --port "$PORT" --password "$PASSWORD" >"$LOG" 2>&1 &
PID=$!

for _ in $(seq 1 50); do
  curl -fsS "http://127.0.0.1:$PORT/" >/dev/null 2>&1 && break
  sleep 0.1
done
kill -0 "$PID" 2>/dev/null || { echo "my-tty 启动失败，见 $LOG" >&2; cat "$LOG" >&2; exit 1; }

export BASE="http://127.0.0.1:$PORT"
export PASSWORD ROOT

failures=0

run_test() {
  local name="$1"
  local output
  if output=$(timeout 180 node "tests/browser/$name.cjs" 2>&1); then
    printf '%s\n' "$output"
    return 0
  fi
  printf '%s\n' "$output"
  # 把失败测试名和最后一行错误写进 GitHub annotation：公开 API 也能看到，
  # 不必登录下载 Actions 日志。
  local msg
  msg=$(printf '%s\n' "$output" | tr -d '\r' | awk 'NF { line = $0 } END { print line }' | sed 's/%/%25/g')
  echo "::error title=browser:$name::$msg"
  # 不在第一个失败处退出：一次跑完，避免一个失败掩盖后面的失败。
  failures=$((failures + 1))
  return 0
}

run_test app-shell
run_test theme-toggle
run_test tab-bar
run_test terminal-interactions
run_test mobile-input
run_test pane-bar
run_test terminal-clipboard
run_test terminal-session
run_test file-manager
run_test cwd-sync
run_test ssh-remote
run_test text-editor

if [ "$failures" -ne 0 ]; then
  echo "browser tests: $failures failed" >&2
  exit 1
fi

echo "browser tests: ALL PASS"

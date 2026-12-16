// 文件面板当前操作的数据源：本地，或某个终端会话的远程主机。
// 单独成模块，避免 terminal-pane 与 file-browser 互相 import。

let current = { kind: "local" };
const listeners = new Set();

export function fileSource() {
  return current;
}

export function setFileSource(next) {
  const value = next && next.kind === "ssh" && next.conn ? next : { kind: "local", path: next && next.path };
  if (
    current.kind === value.kind &&
    current.conn === value.conn &&
    current.path === value.path
  ) {
    return;
  }
  current = value;
  for (const fn of listeners) fn(value);
}

export function onFileSource(fn) {
  listeners.add(fn);
}

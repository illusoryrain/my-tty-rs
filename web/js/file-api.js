import { noticeEl } from "./app-state.js";
import { authEpoch, showLogin } from "./authentication.js";
import { fetchJsonWithTimeout } from "./http-client.js";
import { markAuthStopped } from "./terminal-pane.js";
import { fileSource } from "./file-source.js";

// 文件 API 与路径/通知辅助；file-browser、file-transfer、file-actions、text-editor 共用。
const API_TIMEOUT_MS = 30000;

export async function api(method, action, query, body, src = fileSource()) {
  const epoch = authEpoch;
  const params = { ...(query || {}) };
  let base = "/api/fs";
  if (src.kind === "ssh") {
    base = "/api/ssh/fs";
    params.conn = src.conn;
  }
  const qs = Object.keys(params).length ? `?${new URLSearchParams(params)}` : "";
  const headers = {};
  if (body !== undefined) headers["Content-Type"] = "text/plain; charset=utf-8";
  const { res, data } = await fetchJsonWithTimeout(
    `${base}/${action}${qs}`,
    { method, headers, body },
    API_TIMEOUT_MS
  );
  if (res.status === 401) {
    // 请求发出后用户可能已经重新登录；旧的 401 不能把登录框再弹出来。
    if (epoch === authEpoch) {
      markAuthStopped();
      showLogin("登录已失效，请重新登录");
    }
    throw new Error("unauthorized");
  }
  if (!res.ok) {
    const err = new Error(data.error || `HTTP ${res.status}`);
    err.code = data.error || "";
    throw err;
  }
  return data;
}

export function joinPath(dir, name) {
  return dir ? `${dir}/${name}` : name;
}

export function parentOf(path) {
  const i = path.lastIndexOf("/");
  return i === -1 ? "" : path.slice(0, i);
}

export function notice(text, isError) {
  noticeEl.textContent = text || "";
  noticeEl.className = isError ? "error" : "";
  if (text) clearTimeout(notice._t);
  if (text) notice._t = setTimeout(() => (noticeEl.textContent = ""), 4000);
}

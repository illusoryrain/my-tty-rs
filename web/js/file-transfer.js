import { fileList, uploadProgress, uprogFill, uprogText } from "./app-state.js";
import { authEpoch, showLogin } from "./authentication.js";
import { api, joinPath, notice } from "./file-api.js";
import { currentDir, refreshFiles, revealTreeDir } from "./file-browser.js";
import { fileSource } from "./file-source.js";

// 下载、归档与上传进度。
export let uploader = null; // { xhr, url, cancelled }

function download(url, name) {
  const a = document.createElement("a");
  a.href = url;
  a.download = name;
  document.body.appendChild(a);
  a.click();
  a.remove();
}

function downloadUrl(path) {
  const src = fileSource();
  if (src.kind === "ssh") {
    return `/api/ssh/fs/download?conn=${encodeURIComponent(src.conn)}&path=${encodeURIComponent(path)}`;
  }
  return `/api/fs/download?path=${encodeURIComponent(path)}`;
}

export function downloadFile(path, name) {
  download(downloadUrl(path), name);
}

export function downloadArchive(path, name) {
  if (fileSource().kind === "ssh") {
    notice("远程目录暂不支持打包下载，请进入目录后逐个下载", true);
    return;
  }
  download(`/api/fs/archive?path=${encodeURIComponent(path)}`, `${name}.tar`);
}

const upload_limit = 64 * 1024 * 1024;

/// 与服务端上传截止时间同一量级：120s + 每 32 KiB 1s，最多 1 小时。
function uploadTimeoutMs(file) {
  const seconds = Math.min(3600, 120 + Math.ceil(file.size / (32 * 1024)));
  return Math.max(30000, seconds * 1000);
}

function showUploadProgress(show, fraction, text) {
  uploadProgress.hidden = !show;
  if (!show) return;
  uprogFill.style.width = `${Math.max(0, Math.min(1, fraction)) * 100}%`;
  uprogText.textContent = text;
}

// 整文件一次 PUT：服务端写临时文件后原子替换，断线不会留下半截目标文件。
function uploadOne(file, targetDir, batch) {
  return new Promise((resolve, reject) => {
    const epoch = authEpoch;
    const xhr = new XMLHttpRequest();
    const src = fileSource();
    const rel = joinPath(targetDir, file.name);
    const url =
      src.kind === "ssh"
        ? `/api/ssh/fs/upload?conn=${encodeURIComponent(src.conn)}&path=${encodeURIComponent(rel)}`
        : `/api/fs/upload?path=${encodeURIComponent(rel)}`;
    batch.xhr = xhr;
    xhr.open("PUT", url);
    xhr.responseType = "text";
    xhr.timeout = uploadTimeoutMs(file);
    const total = file.size || 1; // 0 字节文件也不能让进度变成 NaN%
    xhr.upload.onprogress = (ev) => {
      if (!ev.lengthComputable) return;
      const pct = Math.round((ev.loaded / total) * 100);
      showUploadProgress(true, ev.loaded / total, `${file.name} ${pct}%`);
    };
    xhr.onload = () => {
      let data = {};
      try {
        data = JSON.parse(xhr.responseText || "{}");
      } catch (_) {}
      if (xhr.status >= 200 && xhr.status < 300) return resolve(data);
      if (xhr.status === 401) {
        if (epoch === authEpoch) showLogin("登录已失效，请重新登录");
        return reject(new Error("unauthorized"));
      }
      reject(new Error(data.error || `HTTP ${xhr.status}`));
    };
    xhr.onerror = () => reject(new Error("network"));
    xhr.ontimeout = () => reject(new Error("timeout"));
    xhr.onabort = () => reject(new Error("cancelled"));
    xhr.send(file);
  });
}

export async function uploadFiles(fileList, targetDir = currentDir) {
  const files = Array.from(fileList || []);
  if (files.length === 0) return;
  if (uploader) {
    notice("已有一个上传任务在进行", true);
    return;
  }

  const batch = { xhr: null, cancelled: false };
  uploader = batch;
  let done = 0;
  let failed = 0;
  showUploadProgress(true, 0, "准备上传…");

  try {
    for (const file of files) {
      if (batch.cancelled) break;
      if (file.size > upload_limit) {
        failed++;
        notice(`${file.name} 超过 64 MiB 上限`, true);
        continue;
      }
      try {
        await uploadOne(file, targetDir, batch);
        done++;
      } catch (err) {
        failed++;
        if (err.message !== "cancelled") notice(`上传 ${file.name} 失败: ${err.message}`, true);
        if (batch.cancelled) break;
      }
    }
  } finally {
    uploader = null;
    showUploadProgress(false, 0, "");
    if (batch.cancelled) notice("上传已取消", true);
    else if (failed === 0) notice(`已上传 ${done} 个文件`);
    else if (done > 0) notice(`上传完成 ${done} 个，失败 ${failed} 个`, true);
    revealTreeDir(targetDir);
    refreshFiles([targetDir]);
  }
}

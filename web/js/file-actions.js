import { fileList, promptCancel, promptError, promptForm, promptInput, promptMessage, promptOk, promptOverlay, promptTitle } from "./app-state.js";
import { api, joinPath, notice, parentOf } from "./file-api.js";
import { applyDir, currentDir, dropTreePath, rebaseTree, refreshFiles, selectDir, toggleDir } from "./file-browser.js";
import { downloadArchive, downloadFile, uploadFiles } from "./file-transfer.js";
import { closeTab, tabs } from "./tab-bar.js";
import { baseName, openEditor } from "./text-editor.js";

// 文件重命名、删除、拖放、对话框与新建操作。
async function renameEntry(path, name, isDir) {
  const next = await askText("重命名", name);
  if (!next || next === name) return;
  const parentPath = parentOf(path);
  const newPath = joinPath(parentPath, next);
  try {
    await api("POST", "rename", { from: path, to: newPath });
  } catch (err) {
    if (err.code === "not_empty") {
      notice("重命名失败: 目标目录不是空的", true);
      return;
    }
    if (err.code === "cross_device") {
      notice("重命名失败: 不能跨文件系统移动", true);
      return;
    }
    if (err.code !== "already_exists") {
      notice(`重命名失败: ${err.message}`, true);
      return;
    }
    if (!(await askConfirm("目标已存在", `${newPath} 已存在，要覆盖吗？`, "覆盖", true))) return;
    try {
      await api("POST", "rename", { from: path, to: newPath, overwrite: "1" });
    } catch (err2) {
      notice(`重命名失败: ${err2.message}`, true);
      return;
    }
  }
  if (isDir) rebaseTree(path, newPath);
  for (const tab of tabs) {
    if (tab.kind !== "editor" || !tab.editor) continue;
    const old = tab.editor.path;
    if (old !== path && !(isDir && old.startsWith(`${path}/`))) continue;
    const moved = newPath + old.slice(path.length);
    tab.editor.path = moved;
    tab.editor.name = baseName(moved);
    tab.editor.pathEl.textContent = moved;
    tab.editor.pathEl.title = moved;
    tab.label.textContent = tab.editor.name;
    tab.label.title = moved;
  }
  refreshFiles([parentPath]);
}

async function deleteEntry(path, name, isDir) {
  if (!(await askConfirm(`删除 ${name}？`, "此操作不可撤销。", "删除", true))) return;
  // 先处理受影响的编辑器；用户只要保留一个未保存标签，就放弃删除，
  // 避免标签在删除后还指向一个已经不存在的路径。
  for (const tab of [...tabs]) {
    if (tab.kind !== "editor" || !tab.editor) continue;
    const p = tab.editor.path;
    if (p !== path && !(isDir && p.startsWith(`${path}/`))) continue;
    await closeTab(tab);
    if (tabs.includes(tab)) return;
  }
  const parentPath = parentOf(path);
  try {
    await api("DELETE", "delete", { path });
    if (isDir) dropTreePath(path);
    refreshFiles([parentPath]);
  } catch (err) {
    notice(`删除失败: ${err.message}`, true);
  }
}

// 文件树的所有点击都委托到 #file-list；拖放同理，只标记当前悬停的目录行。
fileList.addEventListener("click", (ev) => {
  const actEl = ev.target.closest("[data-act]");
  if (!actEl) return;
  const row = actEl.closest(".entry");
  if (!row) return;
  const path = row.dataset.path;
  const name = row.dataset.name || "";
  const isDir = row.classList.contains("directory");
  switch (actEl.dataset.act) {
    case "toggle":
      ev.stopPropagation();
      toggleDir(path);
      break;
    case "open":
      if (isDir) selectDir(path);
      else openEditor(path);
      break;
    case "download":
      ev.stopPropagation();
      if (isDir) downloadArchive(path, name);
      else downloadFile(path, name);
      break;
    case "rename":
      ev.stopPropagation();
      renameEntry(path, name, isDir);
      break;
    case "delete":
      ev.stopPropagation();
      deleteEntry(path, name, isDir);
      break;
  }
});

let dropRow = null;
function markDropRow(row) {
  if (dropRow === row) return;
  if (dropRow) dropRow.classList.remove("drop-target");
  dropRow = row;
  if (dropRow) dropRow.classList.add("drop-target");
}
fileList.addEventListener("dragover", (ev) => {
  const row = ev.target.closest?.(".entry.directory") || null;
  if (!row) return;
  ev.preventDefault();
  ev.stopPropagation();
  markDropRow(row);
});
fileList.addEventListener("dragleave", (ev) => {
  const row = ev.target.closest?.(".entry.directory");
  if (row && !row.contains(ev.relatedTarget)) markDropRow(null);
});
fileList.addEventListener("drop", (ev) => {
  const row = ev.target.closest?.(".entry.directory") || null;
  markDropRow(null);
  if (!row) return;
  ev.preventDefault();
  ev.stopPropagation();
  if (ev.dataTransfer && ev.dataTransfer.files.length) {
    uploadFiles(ev.dataTransfer.files, row.dataset.path);
  }
});

// 应用内弹窗：value 为 null 时是确认框，否则是文本输入框。
// 文本输入返回输入值，取消返回 null；确认返回 true，取消返回 false。
function showPrompt({ title, message = "", value = null, okLabel = "确定", danger = false, secret = false }) {
  return new Promise((resolve) => {
    const previous = document.activeElement;
    const isInput = value !== null;
    const cancelValue = isInput ? null : false;

    promptTitle.textContent = title;
    promptMessage.textContent = message;
    promptMessage.hidden = !message;
    promptInput.hidden = !isInput;
    promptOk.textContent = okLabel;
    promptOk.classList.toggle("danger", danger);
    promptInput.type = secret ? "password" : "text";
    promptInput.value = isInput ? value : "";
    promptError.textContent = "";
    promptOverlay.hidden = false;
    (isInput ? promptInput : promptOk).focus();
    if (isInput) promptInput.select();

    const finish = (result) => {
      promptOverlay.hidden = true;
      promptForm.removeEventListener("submit", onSubmit);
      promptForm.removeEventListener("keydown", onKey);
      promptCancel.removeEventListener("click", onCancel);
      if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
      resolve(result);
    };
    const onSubmit = (event) => {
      event.preventDefault();
      if (!isInput) return finish(true);
      if (!promptInput.value) {
        promptError.textContent = secret ? "不能为空" : "名字不能为空";
        promptInput.focus();
        return;
      }
      finish(promptInput.value);
    };
    const onCancel = () => finish(cancelValue);
    const onKey = (event) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        finish(cancelValue);
      }
    };

    promptForm.addEventListener("submit", onSubmit);
    promptForm.addEventListener("keydown", onKey);
    promptCancel.addEventListener("click", onCancel);
  });
}

function askText(title, initial = "") {
  return showPrompt({ title, value: initial });
}

// 替代原生 confirm()：风格一致，也不会被移动端/iframe 拦截。
export function askConfirm(title, message, okLabel = "确定", danger = false) {
  return showPrompt({ title, message, okLabel, danger });
}

/// 私钥口令输入：同一套弹窗，输入框遮蔽。
export function askSecret(title, message = "") {
  return showPrompt({ title, message, value: "", secret: true });
}

/// 明文输入（keyboard-interactive 里 echo=true 的提示）。
export function askLine(title, message = "", value = "") {
  return showPrompt({ title, message, value, secret: false });
}

export async function newFile() {
  const name = await askText("新建文件");
  if (!name) return;
  const path = joinPath(currentDir, name);
  try {
    await api("PUT", "write", { path, exclusive: "1" }, "");
  } catch (err) {
    if (err.code !== "already_exists") {
      notice(`新建失败: ${err.message}`, true);
      return;
    }
    if (!(await askConfirm("文件已存在", `${path} 已存在，要覆盖吗？`, "覆盖", true))) return;
    try {
      await api("PUT", "write", { path }, "");
    } catch (err2) {
      notice(`新建失败: ${err2.message}`, true);
      return;
    }
  }
  await refreshFiles();
  openEditor(path);
}

export async function newDir() {
  const name = await askText("新建目录");
  if (!name) return;
  const path = joinPath(currentDir, name);
  try {
    await api("POST", "mkdir", { path });
    // 允许在名字里输入多级路径；applyDir 会展开并加载所有祖先目录，
    // 否则新目录在树里不可达。
    applyDir(path, true, true);
  } catch (err) {
    notice(`新建目录失败: ${err.message}`, true);
  }
}

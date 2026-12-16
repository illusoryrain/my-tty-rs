import { crumbEl, cwdSyncBtn, fileList, filesEl, filesResizeEl, store } from "./app-state.js";
import { api, joinPath, notice, parentOf } from "./file-api.js";
import { requestCwd } from "./terminal-connection.js";
import { activePane } from "./terminal-pane.js";
import { baseName } from "./text-editor.js";
import { onFileSource } from "./file-source.js";

export let currentDir = "";
export const treeExpanded = new Set([""]);
const treeChildren = new Map();
const treeLoading = new Set();
/// 正在加载的目录 -> 该次加载的 Promise；同一目录被同时点开时只发一个请求，
/// 并且调用方（例如 applyDir）能等它真正结束再判断成功与否。
const treeLoads = new Map();
let treeRootError = false;
let cachedEntries = 0;
let cachedBytes = 0;

// 缓存按目录数、条目总数和名字字节数三重限制；只看目录数时，几个万项目录
// 就能吃掉大量内存。字节数按名字长度加一个固定对象开销估算，不需要精确 GC 大小。
const MAX_CACHED_DIRS = 256;
const MAX_CACHED_ENTRIES = 100_000;
const MAX_CACHED_BYTES = 32 * 1024 * 1024;

function entryCost(entry) {
  return 64 + (typeof entry.name === "string" ? entry.name.length : 0);
}

function dataCost(data) {
  let bytes = 0;
  for (const entry of data.entries) bytes += entryCost(entry);
  return bytes;
}

onFileSource((src) => {
  // 换了数据源：旧树的缓存全部作废，回到该源的 cwd（或根）。
  for (const key of [...treeChildren.keys()]) cacheDelete(key);
  treeExpanded.clear();
  treeExpanded.add("");
  treeLoads.clear();
  treeLoading.clear();
  treeRootError = false;
  currentDir = "";
  resetTreeViewport();
  if (!filesEl.hidden) applyDir(src.path || "", true, true);
});

function cacheDelete(path) {
  const prev = treeChildren.get(path);
  if (!prev) return;
  cachedEntries -= prev.entries.length;
  cachedBytes -= dataCost(prev);
  treeChildren.delete(path);
}

function cacheSet(path, data) {
  cacheDelete(path);
  treeChildren.set(path, data);
  cachedEntries += data.entries.length;
  cachedBytes += dataCost(data);
}

function evictTreePath(path) {
  for (const p of [...treeChildren.keys()]) {
    if (p === path || p.startsWith(`${path}/`)) cacheDelete(p);
  }
  for (const p of [...treeExpanded]) {
    if (p === path || p.startsWith(`${path}/`)) treeExpanded.delete(p);
  }
  treeDirty = true;
}

// 删除 key 会不会连带删掉 path 自己或它的祖先。
function coversPath(key, path) {
  return key !== "" && (path === key || path.startsWith(`${key}/`));
}

function evictTreeCache(keepPath) {
  while (
    treeChildren.size > MAX_CACHED_DIRS ||
    cachedEntries > MAX_CACHED_ENTRIES ||
    cachedBytes > MAX_CACHED_BYTES
  ) {
    let victim = null;
    for (const key of treeChildren.keys()) {
      // 当前目录和刚加载的目录必须保留：一次 applyDir 会并发加载多个前缀，
      // 先到的结果不能把还有请求在路上的 currentDir 判成“已消失”。祖先目录
      // 也要保留，否则 evictTreePath 会连带删掉整条当前路径。
      if (
        key !== "" &&
        !coversPath(key, keepPath) &&
        !coversPath(key, currentDir) &&
        !treeExpanded.has(key)
      ) {
        victim = key;
        break;
      }
    }
    if (!victim) {
      for (const key of treeChildren.keys()) {
        if (key !== "" && !coversPath(key, keepPath) && !coversPath(key, currentDir)) {
          victim = key;
          break;
        }
      }
    }
    if (!victim) break;
    evictTreePath(victim);
  }
}
export let cwdSyncEnabled = store.get("myttty.cwdSync") !== "0";
export let filesWidth = parseInt(store.get("myttty.filesWidth") || "300", 10);
if (!Number.isFinite(filesWidth)) filesWidth = 300;

export function resetTreeViewport() {
  rowHeightCache = 0;
  windowStart = -1;
  windowEnd = -1;
}

export function revealTreeDir(path) {
  if (!path) return;
  treeExpanded.add(path);
  treeDirty = true;
}

export function setFilesWidth(next, persist = false) {
  const body = filesEl.parentElement;
  const max = Math.max(200, body.clientWidth - 320);
  filesWidth = Math.round(Math.min(Math.max(next, 180), max));
  filesEl.style.setProperty("--files-width", `${filesWidth}px`);
  if (persist) store.set("myttty.filesWidth", String(filesWidth));
}

export function setCwdSync(enabled, persist = true) {
  cwdSyncEnabled = enabled;
  cwdSyncBtn.classList.toggle("off", !enabled);
  cwdSyncBtn.setAttribute("aria-pressed", enabled ? "true" : "false");
  cwdSyncBtn.title = enabled ? "目录跟随：开（点击关闭）" : "目录跟随：关（点击开启）";
  if (persist) store.set("myttty.cwdSync", enabled ? "1" : "0");
  if (!enabled || !activePane) return;
  // 重新开启时立即对齐；请求一次 cwd 覆盖关闭期间发生的 cd。
  if (activePane.cwd) syncFilesToCwd(activePane.cwd);
  requestCwd(activePane);
}

export function startFilesResize(ev) {
  ev.preventDefault();
  const el = filesResizeEl;
  el.setPointerCapture(ev.pointerId);
  el.classList.add("dragging");
  const bodyLeft = filesEl.parentElement.getBoundingClientRect().left;

  const move = (e) => setFilesWidth(e.clientX - bodyLeft);
  const up = () => {
    el.classList.remove("dragging");
    el.removeEventListener("pointermove", move);
    el.removeEventListener("pointerup", up);
    el.removeEventListener("pointercancel", up);
    setFilesWidth(filesWidth, true);
  };

  el.addEventListener("pointermove", move);
  el.addEventListener("pointerup", up);
  el.addEventListener("pointercancel", up);
}

/// 重新读取树根、当前目录，以及调用方明确改动过的目录。
///
/// 以前这里会把所有展开过的目录都重读一遍：浏览过十几个目录之后，一次上传
/// 就会重新拉取十几份列表（可能几 MB JSON）。终端里的 cwd 变化已经由
/// applyDir(force) 处理，这里只需要覆盖 UI 操作真正影响到的目录。
export async function refreshFiles(touched) {
  const cwdAtStart = currentDir;
  const dirs = new Set(["", currentDir]);
  for (const dir of touched || []) {
    if (typeof dir === "string") dirs.add(dir);
  }
  const failed = [];
  let truncated = false;

  await Promise.all(
    [...dirs].map(async (dir) => {
      try {
        const data = await loadDir(dir);
        if (data.truncated) truncated = true;
      } catch (err) {
        failed.push({ dir, err });
      }
    })
  );

  for (const item of failed) {
    if (item.dir === "") {
      treeRootError = true;
    } else if (item.err.code === "not_found") {
      removeMissingDir(item.dir);
    } else {
      treeExpanded.delete(item.dir);
      cacheDelete(item.dir);
      treeDirty = true;
    }
    notice(
      item.err.code === "not_found"
        ? `目录已不存在: ${item.dir || "/"}`
        : `列目录失败: ${item.err.message}`,
      true
    );
  }
  if (!failed.some((item) => item.dir === "")) treeRootError = false;
  // 刷新期间如果用户已经切到别的 pane/cwd，不能把新位置退回旧祖先。
  if (currentDir === cwdAtStart) currentDir = loadedAncestor(currentDir);

  renderCrumbs();
  renderTree();
  if (truncated) notice("部分目录条目过多，仅显示前 1 万项");
}

function sameEntries(a, b) {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i].name !== b[i].name || a[i].kind !== b[i].kind || a[i].size !== b[i].size) {
      return false;
    }
  }
  return true;
}

async function loadDir(path) {
  const data = await api("GET", "list", { path });
  const result = { entries: data.entries || [], truncated: !!data.truncated };
  const prev = treeChildren.get(path);
  if (!prev || prev.truncated !== result.truncated || !sameEntries(prev.entries, result.entries)) {
    treeDirty = true;
  }
  cacheSet(path, result);
  evictTreeCache(path);
  return result;
}

function expandPath(path) {
  treeDirty = true;
  treeExpanded.add("");
  let acc = "";
  for (const part of path.split("/")) {
    if (!part) continue;
    acc = joinPath(acc, part);
    treeExpanded.add(acc);
  }
}

function pathPrefixes(path) {
  const list = [""];
  let acc = "";
  for (const part of path.split("/")) {
    if (!part) continue;
    acc = joinPath(acc, part);
    list.push(acc);
  }
  return list;
}

/// 从 path 开始往上找第一个已经有缓存的目录；root 没加载时返回 ""。
function loadedAncestor(path) {
  let p = path;
  while (p && !treeChildren.has(p)) p = parentOf(p);
  return p;
}

/// 目录在列出后消失（/proc 的 PID、被其他进程删掉的目录）：把父目录里的
/// 旧行和它自己的缓存一起清掉，并把当前位置退回最近的已加载祖先，
/// 不要停在一条永远打不开的路径上。
function removeMissingDir(path) {
  if (!path) return;
  const parent = parentOf(path);
  const data = treeChildren.get(parent);
  if (data) {
    const name = baseName(path);
    const entries = data.entries.filter((entry) => entry.name !== name);
    if (entries.length !== data.entries.length) {
      cacheSet(parent, { entries, truncated: data.truncated });
    }
  }
  dropTreePath(path);
  currentDir = loadedAncestor(currentDir);
  renderCrumbs();
}

async function ensureTreeLoaded(path, force = false) {
  const pending = treeLoads.get(path);
  if (pending) return await pending;
  if (!force && treeChildren.has(path)) return true;

  treeLoading.add(path);
  if (!treeChildren.has(path)) scheduleRender();
  const task = (async () => {
    try {
      const data = await loadDir(path);
      if (data.truncated) notice(`目录 ${path || "/"} 条目过多，仅显示前 1 万项`);
      return true;
    } catch (err) {
      if (err.code === "not_found") {
        removeMissingDir(path);
        notice(`目录已不存在: ${path || "/"}`, true);
      } else {
        if (!treeChildren.has(path)) treeExpanded.delete(path);
        treeDirty = true;
        notice(`列目录失败: ${err.message}`, true);
      }
      return false;
    }
  })();
  treeLoads.set(path, task);
  try {
    return await task;
  } finally {
    treeLoading.delete(path);
    treeLoads.delete(path);
    scheduleRenderWhenIdle();
  }
}

export function applyDir(path, force = false, alignTop = false) {
  currentDir = path;
  expandPath(path);
  // 面板关着时只记住位置，等打开时 refreshFiles() 一次性加载。
  if (filesEl.hidden) return;
  renderCrumbs();
  renderTree();
  scrollTreeToSelected(alignTop);
  const pending = pathPrefixes(path).map((prefix) => ensureTreeLoaded(prefix, force));
  Promise.all(pending).then(() => {
    if (currentDir !== path || filesEl.hidden) return;
    if (!treeChildren.has(path)) {
      // 目标目录没加载成功；ensureTreeLoaded 已经提示过了，这里只负责
      // 把当前位置退回到最近一个能显示的祖先。
      currentDir = loadedAncestor(parentOf(path));
      renderCrumbs();
      renderTree();
      scrollTreeToSelected(alignTop);
      return;
    }
    scrollTreeToSelected(alignTop);
  });
}

export function selectDir(path) {
  if (path === currentDir && treeExpanded.has(path)) return;
  applyDir(path);
}

/// shell 的 cwd 变化或用户按回车后，把文件树跳到对应目录。
/// 强制重读路径上的目录，终端里新建的目录也能立即出现在树里。
export function syncFilesToCwd(path) {
  if (typeof path !== "string") return;
  if (path === currentDir) {
    // 终端里执行 touch/mkdir 后 cwd 不变，但目录内容可能变了；回车会主动
    // 请求一次 cwd，这里强制重读当前目录，而不是因为路径相同直接返回。
    if (!filesEl.hidden) ensureTreeLoaded(path, true);
    return;
  }
  applyDir(path, true, true);
}

export function toggleDir(path) {
  treeDirty = true;
  if (treeExpanded.has(path)) {
    treeExpanded.delete(path);
    renderTree();
    return;
  }
  treeExpanded.add(path);
  ensureTreeLoaded(path, true);
  renderTree();
}

export function dropTreePath(path) {
  treeDirty = true;
  for (const p of [...treeExpanded]) {
    if (p === path || p.startsWith(`${path}/`)) treeExpanded.delete(p);
  }
  for (const p of [...treeChildren.keys()]) {
    if (p === path || p.startsWith(`${path}/`)) cacheDelete(p);
  }
  if (currentDir === path || currentDir.startsWith(`${path}/`)) {
    currentDir = parentOf(path);
  }
}

export function rebaseTree(oldPath, newPath) {
  treeDirty = true;
  const mapped = (p) =>
    p === oldPath
      ? newPath
      : p.startsWith(`${oldPath}/`)
        ? newPath + p.slice(oldPath.length)
        : p;

  for (const p of [...treeExpanded]) {
    if (p === oldPath || p.startsWith(`${oldPath}/`)) {
      treeExpanded.delete(p);
      treeExpanded.add(mapped(p));
    }
  }
  // 把已经加载过的子树跟着目录一起搬走，否则重命名后展开状态还在、
  // 子节点却被删掉，界面会显示“未加载”。覆盖目标目录的旧缓存也一并丢弃。
  // 先删目标、再搬来源：否则来源的缓存可能搬进目标后又被目标清理删掉。
  const cached = [...treeChildren];
  for (const [p] of cached) {
    if (p === newPath || p.startsWith(`${newPath}/`)) cacheDelete(p);
  }
  for (const [p, data] of cached) {
    if (p === oldPath || p.startsWith(`${oldPath}/`)) {
      cacheDelete(p);
      cacheSet(mapped(p), data);
    }
  }
  if (currentDir === oldPath || currentDir.startsWith(`${oldPath}/`)) {
    currentDir = mapped(currentDir);
  }
}

function renderCrumbs() {
  crumbEl.innerHTML = "";
  const rootBtn = document.createElement("button");
  rootBtn.type = "button";
  rootBtn.textContent = "/";
  rootBtn.classList.toggle("active", currentDir === "");
  rootBtn.addEventListener("click", () => selectDir(""));
  crumbEl.appendChild(rootBtn);

  if (!currentDir) return;
  let acc = "";
  const parts = currentDir.split("/").filter(Boolean);
  for (let i = 0; i < parts.length; i += 1) {
    const part = parts[i];
    acc = joinPath(acc, part);
    // 根按钮本身已经是“/”，第一级前不要再加分隔符。
    if (i > 0) {
      const sep = document.createElement("span");
      sep.textContent = "/";
      sep.className = "sep";
      crumbEl.appendChild(sep);
    }

    const btn = document.createElement("button");
    btn.type = "button";
    btn.textContent = part;
    if (i === parts.length - 1) btn.classList.add("active");
    const target = acc;
    btn.addEventListener("click", () => selectDir(target));
    crumbEl.appendChild(btn);
  }
}

/// 合并同一轮里的多次渲染请求。
///
/// 一次 cd 会同时加载 /、/tmp、/tmp/x… 多个目录，旧代码每加载完一个就整树
/// 重建一次；几千项的目录会因此重绘五到九次。这里用 20ms 防抖合并成一次。
let renderTimer = null;
/// 树的内容是否真的变了；flatRows 和已渲染的树都以它为唯一失效标志。
let treeDirty = true;
function scheduleRender() {
  if (renderTimer) clearTimeout(renderTimer);
  renderTimer = setTimeout(() => {
    renderTimer = null;
    renderTree();
  }, 20);
}

/// 一次操作通常会并行加载好几个目录；等最后一批都结束再重绘，避免
/// 每份列表回来都重建一次整棵树（3000 项时每次约 200ms）。
function scheduleRenderWhenIdle() {
  if (treeLoading.size > 0) return;
  if (!treeDirty) return;
  scheduleRender();
}

// 文件树：把展开后的树拍平成行，只渲染视口附近的一段。
// 3000 项的目录若整棵插入要 4 万个 DOM 节点（约 400ms）；这里固定只渲染
// 几十行，滚动时换窗口，总高度用上下两个等高占位行撑起来。

/// 展开后的可见行；treeDirty 为真时重建。
let flatRows = [];
let windowStart = -1;
let windowEnd = -1;

const htmlEscapes = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
function htmlEscape(text) {
  return String(text).replace(/[&<>"']/g, (c) => htmlEscapes[c]);
}

function ensureFlat() {
  if (!treeDirty) return;
  treeDirty = false;
  const rows = [];
  const root = treeChildren.get("");
  if (!root) {
    rows.push({ kind: "status", text: treeRootError ? "无法读取目录" : "加载中…", depth: 0 });
  } else if (root.entries.length === 0) {
    rows.push({ kind: "status", text: "（空目录）", depth: 0 });
  } else {
    flatten(rows, "", 0);
  }
  flatRows = rows;
}

function flatten(rows, parentPath, depth) {
  const data = treeChildren.get(parentPath);
  if (!data) return;
  for (const entry of data.entries) {
    const isDir = entry.kind === "directory";
    const path = joinPath(parentPath, entry.name);
    const open = isDir && treeExpanded.has(path);
    rows.push({ kind: "entry", path, name: entry.name, size: entry.size, isDir, open, depth });
    if (!open) continue;
    const children = treeChildren.get(path);
    if (!children) {
      rows.push({
        kind: "status",
        text: treeLoading.has(path) ? "加载中…" : "（未加载）",
        depth: depth + 1,
      });
    } else if (children.entries.length === 0) {
      rows.push({ kind: "status", text: "（空目录）", depth: depth + 1 });
    } else {
      flatten(rows, path, depth + 1);
    }
  }
}

// 行高由 CSS 变量决定（桌面 24px、窄屏 30px）；每行同高，滚动高度才能精确。
let rowHeightCache = 0;
function treeRowHeight() {
  if (!rowHeightCache) {
    const value = parseFloat(getComputedStyle(fileList).getPropertyValue("--tree-row-height"));
    rowHeightCache = value > 0 ? value : 24;
  }
  return rowHeightCache;
}

/// 当前选中的目录在 flatRows 里的下标；没有就返回 -1。
function selectedIndex() {
  for (let i = 0; i < flatRows.length; i += 1) {
    const row = flatRows[i];
    if (row.kind === "entry" && row.isDir && row.path === currentDir) return i;
  }
  return -1;
}

function renderTree() {
  rowCache.clear();
  // 结构变化会改变视口上方的行数（例如另一个大目录的列表晚到），只保留
  // scrollTop 会让内容整体跳走。选中行还在视口附近时，记住它当时的位置，
  // 重建后按新下标补回去。
  const rowHeight = treeRowHeight();
  const oldIndex = selectedIndex();
  const offset = oldIndex >= 0 ? oldIndex * rowHeight - fileList.scrollTop : 0;
  const visible = oldIndex >= 0 && offset >= -rowHeight && offset <= fileList.clientHeight;
  ensureFlat();
  if (visible) {
    const newIndex = selectedIndex();
    if (newIndex >= 0) fileList.scrollTop = Math.max(0, newIndex * rowHeight - offset);
  }
  renderWindow(true);
}

/// 渲染 [start, end) 这一段行；上下用等高占位行补齐总高度。
export function renderWindow(force) {
  ensureFlat();
  const rowHeight = treeRowHeight();
  const total = flatRows.length;
  const viewport = fileList.clientHeight;
  const overscan = 20;
  const start = Math.max(0, Math.min(total, Math.floor(fileList.scrollTop / rowHeight) - overscan));
  const end = Math.max(
    start,
    Math.min(total, Math.ceil((fileList.scrollTop + viewport) / rowHeight) + overscan)
  );
  if (!force && start === windowStart && end === windowEnd) return;
  windowStart = start;
  windowEnd = end;

  const scrollTop = fileList.scrollTop;
  const fragment = document.createDocumentFragment();
  if (start > 0) fragment.append(spacerNode(start * rowHeight));
  for (let i = start; i < end; i += 1) fragment.append(rowNode(flatRows[i]));
  if (end < total) fragment.append(spacerNode((total - end) * rowHeight));
  fileList.replaceChildren(fragment);
  fileList.scrollTop = scrollTop;
  pruneRowCache();
}

// 复用节点是为了减少滚动时的 DOM 分配，但滚动浏览一个万项目录不能把所有
// 见过的行节点都留在 Map 里。超过上限后裁掉一半，旧节点交给 GC。
const MAX_CACHED_ROWS = 512;
const ROW_CACHE_KEEP = 256;
function pruneRowCache() {
  if (rowCache.size <= MAX_CACHED_ROWS) return;
  const excess = rowCache.size - ROW_CACHE_KEEP;
  let removed = 0;
  for (const key of rowCache.keys()) {
    rowCache.delete(key);
    removed += 1;
    if (removed >= excess) break;
  }
}

function spacerNode(height) {
  const li = document.createElement("li");
  li.className = "tree-spacer";
  li.setAttribute("aria-hidden", "true");
  li.style.height = `${height}px`;
  return li;
}

const rowCache = new Map();

function rowNode(row) {
  if (row.kind === "status") return statusNode(row);
  const key = `${row.isDir ? "d" : "f"}:${row.path}`;
  let node = rowCache.get(key);
  if (!node) {
    node = makeEntryNode(row);
    rowCache.set(key, node);
  }
  updateEntryNode(node, row);
  return node;
}

function statusNode(row) {
  const li = document.createElement("li");
  li.className = "empty";
  li.style.paddingLeft = `${4 + row.depth * 17}px`;
  li.textContent = row.text;
  return li;
}

function makeEntryNode(row) {
  const li = document.createElement("li");
  li.className = "tree-node";

  const entry = document.createElement("div");
  entry.className = "entry";
  entry.dataset.path = row.path;
  entry.dataset.name = row.name;

  const caret = row.isDir ? document.createElement("button") : document.createElement("span");
  if (row.isDir) {
    caret.type = "button";
    caret.className = "caret";
    caret.dataset.act = "toggle";
  } else {
    caret.className = "caret-spacer";
  }

  const name = document.createElement("button");
  name.type = "button";
  name.className = "name";
  name.dataset.act = "open";
  name.textContent = row.name;

  const size = document.createElement("span");
  size.className = "size";

  const actions = document.createElement("span");
  actions.className = "actions";
  for (const act of ["download", "rename", "delete"]) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "icon";
    button.dataset.act = act;
    actions.append(button);
  }

  entry.append(caret, name, size, actions);
  li.append(entry);
  return li;
}

function updateEntryNode(li, row) {
  const entry = li.firstChild;
  const indent = 4 + row.depth * 17;
  entry.className = `entry ${row.isDir ? "directory" : "file"}${row.isDir && row.path === currentDir ? " selected" : ""}`;
  entry.dataset.path = row.path;
  entry.dataset.name = row.name;
  entry.style.paddingLeft = `${indent}px`;
  entry.style.setProperty("--indent", `${indent}px`);

  if (row.isDir) {
    const caret = entry.firstChild;
    caret.className = `caret${row.open ? " open" : ""}`;
    const title = row.open ? "折叠" : "展开";
    caret.title = title;
    caret.setAttribute("aria-label", title);
  }

  const name = entry.children[1];
  name.textContent = row.name;
  name.title = row.name;
  const size = entry.children[2];
  size.hidden = row.isDir;
  size.textContent = row.isDir ? "" : humanSize(row.size);

  const actions = entry.children[3];
  const download = actions.children[0];
  const downloadTitle = row.isDir ? "下载目录（tar）" : "下载";
  download.title = downloadTitle;
  download.setAttribute("aria-label", downloadTitle);
  actions.children[1].title = "重命名";
  actions.children[1].setAttribute("aria-label", "重命名");
  actions.children[2].title = "删除";
  actions.children[2].setAttribute("aria-label", "删除");
}

export function scrollTreeToSelected(alignTop = false) {
  ensureFlat();
  const rowHeight = treeRowHeight();
  const index = selectedIndex();
  if (index < 0) return;
  const padTop = parseFloat(getComputedStyle(fileList).paddingTop) || 0;
  const top = padTop + index * rowHeight;
  if (alignTop) {
    // cwd 同步时把目标放到列表最顶部，下面直接露出目录内容。
    fileList.scrollTop = top;
  } else {
    const viewTop = fileList.scrollTop;
    const viewBottom = viewTop + fileList.clientHeight;
    if (top < viewTop) fileList.scrollTop = top;
    else if (top + rowHeight > viewBottom) {
      fileList.scrollTop = top + rowHeight - fileList.clientHeight;
    }
  }
  renderWindow(true);
}

// 滚动只换窗口；同一个动画帧里的多次滚动事件只处理一次。
let scrollFrame = 0;
fileList.addEventListener(
  "scroll",
  () => {
    if (scrollFrame) return;
    scrollFrame = requestAnimationFrame(() => {
      scrollFrame = 0;
      renderWindow(false);
    });
  },
  { passive: true }
);

function humanSize(n) {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KiB`;
  return `${(n / 1024 / 1024).toFixed(1)} MiB`;
}

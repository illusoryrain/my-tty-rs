import { MAX_PANES, addPaneBtn, store, workspace } from "./app-state.js";
import { activeTab } from "./tab-bar.js";
import { sendResize } from "./terminal-connection.js";
import { positionPaneBar, saveSessions, updateSummary } from "./terminal-pane.js";

// 分屏尺寸、分隔条拖拽与网格布局。
export let splitX = parseFloat(store.get("myttty.splitX") || "0.5") || 0.5;
export let splitY = parseFloat(store.get("myttty.splitY") || "0.5") || 0.5;

export function setTabSplit(tab, x, y) {
  if (Number.isFinite(x)) tab.splitX = clampSplit(x);
  if (Number.isFinite(y)) tab.splitY = clampSplit(y);
}

export function captureSplit(tab) {
  if (!tab || tab.kind !== "terminal") return;
  tab.splitX = splitX;
  tab.splitY = splitY;
}

export function restoreSplit(tab) {
  splitX = tab.splitX;
  splitY = tab.splitY;
}

export function hideSplitters() {
  if (splitters.v) splitters.v.hidden = true;
  if (splitters.h) splitters.h.hidden = true;
}

export function fitPane(pane) {
  // 后台标签页 / 被隐藏的 pane 量不到尺寸，强行 fit 会把终端缩成 2x1。
  if (!pane.el.isConnected || pane.el.offsetParent === null) return;
  try {
    fitTerminal(pane);
  } catch (_) {
    return;
  }
  sendResize(pane);
  positionPaneBar(pane);
}

const SCROLLBAR_WIDTH = 14;

/// 终端只能按整格取行列。把取整后剩下的像素并进 pane 自身的 padding，
/// 左右、上下各分一半，四条边就一样宽；不要把它们全留在右/下。
///
/// 右侧留出滚动条的宽度，滚动条不会盖住最后一列；左侧留同样宽，四边仍然
/// 对称。普通缓冲区和 alternate 缓冲区用同一套尺寸，进出全屏 TUI 不跳动。
function fitTerminal(pane) {
  const { term, termEl } = pane;
  const cell = term._core._renderService.dimensions.css.cell;
  if (!cell.width || !cell.height) return;

  const style = getComputedStyle(termEl);
  const padX = parseFloat(style.getPropertyValue("--pane-pad-x")) || 0;
  const padY = parseFloat(style.getPropertyValue("--pane-pad-y")) || 0;
  const width = termEl.clientWidth - 2 * padX;
  const height = termEl.clientHeight - 2 * padY;

  const bar = term.element && term.element.querySelector(".scrollbar.vertical");
  const lane = bar ? bar.offsetWidth : SCROLLBAR_WIDTH;
  const cols = Math.max(2, Math.floor((width - 2 * lane) / cell.width));
  const rows = Math.max(1, Math.floor(height / cell.height));
  if (cols !== term.cols || rows !== term.rows) term.resize(cols, rows);

  const spareX = Math.max(0, width - 2 * lane - cols * cell.width);
  const spareY = Math.max(0, height - rows * cell.height);
  termEl.style.padding =
    `${padY + Math.floor(spareY / 2)}px ` +
    `${padX + Math.ceil(spareX / 2)}px ` +
    `${padY + Math.ceil(spareY / 2)}px ` +
    `${padX + lane + Math.floor(spareX / 2)}px`;
}

const splitters = { v: null, h: null };

function ensureSplitters() {
  if (!splitters.v) {
    const v = document.createElement("div");
    v.className = "splitter v";
    v.hidden = true;
    v.addEventListener("pointerdown", (ev) => startSplitDrag(ev, "x"));
    workspace.appendChild(v);
    splitters.v = v;
  }
  if (!splitters.h) {
    const h = document.createElement("div");
    h.className = "splitter h";
    h.hidden = true;
    h.addEventListener("pointerdown", (ev) => startSplitDrag(ev, "y"));
    workspace.appendChild(h);
    splitters.h = h;
  }
}

function clampSplit(v) {
  return Math.min(0.85, Math.max(0.15, v));
}

function startSplitDrag(ev, axis) {
  if (!activeTab) return;
  ev.preventDefault();
  const el = ev.currentTarget;
  el.setPointerCapture(ev.pointerId);
  el.classList.add("dragging");

  const move = (e) => {
    const r = workspace.getBoundingClientRect();
    if (axis === "x") {
      splitX = clampSplit((e.clientX - r.left) / r.width);
    } else {
      splitY = clampSplit((e.clientY - r.top) / r.height);
    }
    captureSplit(activeTab);
    applyGrid(activeTab);
  };
  const up = () => {
    el.classList.remove("dragging");
    el.removeEventListener("pointermove", move);
    el.removeEventListener("pointerup", up);
    el.removeEventListener("pointercancel", up);
    // localStorage 是同步写盘：拖动过程中只改内存，松手时写一次。
    store.set(axis === "x" ? "myttty.splitX" : "myttty.splitY", String(axis === "x" ? splitX : splitY));
    saveSessions();
  };
  el.addEventListener("pointermove", move);
  el.addEventListener("pointerup", up);
  el.addEventListener("pointercancel", up);
}

function positionSplitters(tab) {
  const n = tab.panes.length;
  if (splitters.v) {
    splitters.v.hidden = n < 2;
    splitters.v.style.left = `${tab.splitX * 100}%`;
  }
  if (splitters.h) {
    // 3 屏时只有右列上下分，横把手从竖直分栏处开始，避免切到左边整高的 pane。
    splitters.h.hidden = n < 3;
    splitters.h.style.top = `${tab.splitY * 100}%`;
    splitters.h.style.left = n === 3 ? `${tab.splitX * 100}%` : "0";
  }
}

function applyGrid(tab) {
  const n = tab.panes.length;
  for (const p of tab.panes) p.el.style.gridArea = "";

  const cols = n >= 2 ? `${tab.splitX}fr ${1 - tab.splitX}fr` : "1fr";
  if (n === 3) {
    tab.el.style.gridTemplateColumns = cols;
    tab.el.style.gridTemplateRows = `${tab.splitY}fr ${1 - tab.splitY}fr`;
    tab.panes[0].el.style.gridArea = "1 / 1 / span 2 / span 1";
  } else if (n === 4) {
    tab.el.style.gridTemplateColumns = cols;
    tab.el.style.gridTemplateRows = `${tab.splitY}fr ${1 - tab.splitY}fr`;
  } else if (n === 2) {
    tab.el.style.gridTemplateColumns = cols;
    tab.el.style.gridTemplateRows = "1fr";
  } else {
    tab.el.style.gridTemplateColumns = "1fr";
    tab.el.style.gridTemplateRows = "1fr";
  }

  if (tab !== activeTab) return;
  positionSplitters(tab);
  requestAnimationFrame(() => {
    for (const p of tab.panes) fitPane(p);
  });
}

export function layout(tab = activeTab) {
  if (!tab) return;
  if (tab.kind === "editor") {
    tab.el.dataset.count = "";
    if (splitters.v) splitters.v.hidden = true;
    if (splitters.h) splitters.h.hidden = true;
    if (tab === activeTab) {
      addPaneBtn.disabled = true;
      updateSummary();
    }
    return;
  }
  tab.el.dataset.count = String(tab.panes.length);
  ensureSplitters();
  applyGrid(tab);
  if (tab !== activeTab) return;
  addPaneBtn.disabled = tab.panes.length >= MAX_PANES;
  updateSummary();
}

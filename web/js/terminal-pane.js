import { MAX_PANES, clampFont, coarsePointer, interruptBtn, keysBar, statusEl, store } from "./app-state.js";
import { started } from "./authentication.js";
import { copyText } from "./clipboard.js";
import { cwdSyncEnabled, syncFilesToCwd } from "./file-browser.js";
import { fitPane, layout } from "./pane-layout.js";
import { setFileSource } from "./file-source.js";
import { activateTab, activeTab, closeTab, tabs } from "./tab-bar.js";
import { connectPane, sendInput, sendResize, stopHeartbeat } from "./terminal-connection.js";
import { closePaneSearch, openPaneSearch, runPaneSearch } from "./terminal-search.js";
import { currentMinContrast, currentTerminalTheme, theme } from "./theme.js";

export let panes = [];
export let activePane = null;
// 终端内悬浮状态栏的位置（0..1，按可移动空间归一化），所有分屏共用。
let paneBarPos = (() => {
  try {
    const v = JSON.parse(store.get("myttty.paneBar") || "null");
    if (!v || !Number.isFinite(v.x) || !Number.isFinite(v.y)) return { x: 1, y: 0 };
    return { x: Math.min(1, Math.max(0, v.x)), y: Math.min(1, Math.max(0, v.y)) };
  } catch (_) {
    return { x: 1, y: 0 };
  }
})();
export let fontsize = clampFont(parseInt(store.get("myttty.fontsize") || "14", 10) || 14);

/// 切标签时由 tab-bar 调用：只在这里改 panes/activePane。
export function switchPanes(tab) {
  panes = tab ? tab.panes : [];
  activePane = tab
    ? tab.activePane && tab.panes.includes(tab.activePane)
      ? tab.activePane
      : tab.panes[tab.panes.length - 1] || null
    : null;
}

/// 文件面板跟随当前分屏：远程分屏（已完成握手）操作远程文件，其余操作本地。
export function syncFileSource() {
  const pane = activePane;
  // 恢复出来的远程会话要等 WebSocket 确认存活后再绑定文件源，否则会拿旧会话 id 去请求。
  if (pane && pane.remoteTarget && pane.sessionId && pane.alive) {
    setFileSource({ kind: "ssh", conn: pane.sessionId, path: pane.cwd || "" });
  } else {
    setFileSource({ kind: "local" });
  }
}

export function captureActivePane(tab) {
  if (tab && tab.kind === "terminal") tab.activePane = activePane;
}

/// 恢复保存的标签页时使用：按索引取回 activePane，越界或未保存时落到最后一个分屏。
export function restoreActivePane(tab, index) {
  if (!tab) return;
  const i = Number.isInteger(index) ? index : tab.panes.length - 1;
  tab.activePane = tab.panes[Math.min(Math.max(i, 0), tab.panes.length - 1)] || null;
}

export function clearPanes() {
  panes = [];
  activePane = null;
}

export function createPane(initialSession = "", tab = activeTab, remoteTarget = "", remotePassword = undefined) {
  if (!tab || tab.panes.length >= MAX_PANES) return;

  const el = document.createElement("section");
  el.className = "pane";
  el.innerHTML = `
    <div class="pane-bar">
      <span class="pane-grip" title="拖动调整位置" aria-hidden="true"></span>
      <span class="pane-dot"></span>
      <span class="pane-status">连接中…</span>
      <button class="pane-search-toggle" type="button" title="搜索当前分屏" aria-label="搜索当前分屏" aria-expanded="false"><svg class="ico" viewBox="0 0 16 16" aria-hidden="true"><circle cx="7" cy="7" r="3.5"/><path d="M9.6 9.6 13 13"/></svg></button>
      <div class="pane-search" hidden>
        <input class="pane-search-input" type="text" placeholder="搜索" autocomplete="off" spellcheck="false" aria-label="搜索当前分屏" />
        <span class="pane-search-status"></span>
        <button class="pane-search-prev" type="button" title="上一个" aria-label="上一个"><svg class="ico" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 12.5v-9"/><path d="M4.5 7 8 3.5 11.5 7"/></svg></button>
        <button class="pane-search-next" type="button" title="下一个" aria-label="下一个"><svg class="ico" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 3.5v9"/><path d="M4.5 9 8 12.5 11.5 9"/></svg></button>
        <button class="pane-search-close" type="button" title="关闭搜索" aria-label="关闭搜索"><svg class="ico" viewBox="0 0 16 16" aria-hidden="true"><path d="M4 4l8 8"/><path d="M12 4l-8 8"/></svg></button>
      </div>
      <button class="pane-close" type="button" title="关闭此分屏" aria-label="关闭此分屏"><svg class="ico" viewBox="0 0 16 16" aria-hidden="true"><path d="M4 4l8 8"/><path d="M12 4l-8 8"/></svg></button>
    </div>
    <div class="pane-term"></div>`;
  tab.el.appendChild(el);

  const termEl = el.querySelector(".pane-term");
  const bar = el.querySelector(".pane-bar");
  const status = el.querySelector(".pane-status");
  const dot = el.querySelector(".pane-dot");
  const searchToggle = bar.querySelector(".pane-search-toggle");
  const searchBox = bar.querySelector(".pane-search");
  const searchInput = bar.querySelector(".pane-search-input");
  const searchStatus = bar.querySelector(".pane-search-status");

  const term = new Terminal({
    cursorBlink: true,
    cursorStyle: "block",
    fontFamily:
      '"JetBrains Mono", "JetBrainsMono Nerd Font Mono", "JuliaMono", ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace',
    fontSize: fontsize,
    scrollback: 5000,
    allowProposedApi: true,
    macOptionIsMeta: true,
    minimumContrastRatio: currentMinContrast(),
    theme: currentTerminalTheme(),
  });
  const search = new SearchAddon.SearchAddon();
  term.loadAddon(search);
  term.loadAddon(new WebLinksAddon.WebLinksAddon());
  term.open(termEl);

  // xterm 的 DOM renderer 把 .xterm-screen 和 .xterm-viewport 放在同一层，
  // 触摸落在 screen 上不会滚动 viewport。把单指纵向拖动换算成滚动。
  let touchY = 0;
  let touchScrolling = false;
  termEl.addEventListener(
    "touchstart",
    (ev) => {
      touchScrolling = false;
      if (ev.touches.length === 1) touchY = ev.touches[0].clientY;
    },
    { passive: true }
  );
  termEl.addEventListener(
    "touchmove",
    (ev) => {
      if (ev.touches.length !== 1) return;
      const screen = termEl.querySelector(".xterm-screen");
      const cell = screen && term.rows ? screen.getBoundingClientRect().height / term.rows : 0;
      if (!cell) return;
      const y = ev.touches[0].clientY;
      if (!touchScrolling) {
        if (Math.abs(y - touchY) < 4) return;
        touchScrolling = true;
      }
      const lines = Math.trunc((touchY - y) / cell);
      if (lines === 0) return;
      touchY -= lines * cell;
      if (term.buffer.active.type === "alternate") {
        // TUI 没有本地回滚，scrollLines 不会有反应。合成滚轮事件交给 xterm：
        // 开了鼠标模式的应用收到滚轮，没开的收到上下方向键。
        for (let i = 0; i < Math.abs(lines); i += 1) {
          screen.dispatchEvent(
            new WheelEvent("wheel", {
              deltaY: lines > 0 ? 1 : -1,
              deltaMode: WheelEvent.DOM_DELTA_LINE,
              bubbles: true,
              cancelable: true,
              clientX: ev.touches[0].clientX,
              clientY: y,
            })
          );
        }
      } else {
        term.scrollLines(lines);
      }
      ev.preventDefault();
    },
    { passive: false }
  );

  // 一个字符只能有一个发送者。
  //
  // 键盘事件（keydown/keypress）正常时 xterm 已经发过字符；随后浏览器可能再派发
  // 一次 composed 的 insertText，input 就必须挡掉，否则 l 会变成 ll。
  //
  // 软键盘的 keydown 是 229/Process，xterm 不会发字符，而是给 textarea 的后续
  // 变化安排一次宏任务差分发送。另一个 channel 是随后的 input 事件。两者都发就
  // 重复，靠定时器先后决定谁发就会偶发丢字。这里固定让 input 发送：在 229 的
  // keydown 时记下 textarea 内容，input 到达时恢复成这个内容，差分随后看到长度
  // 没变就不会再发，不依赖任何计时窗口。
  const helperTextarea = term.textarea;
  if (helperTextarea && term._core) {
    const core = term._core;
    const composing = () => Boolean(core._compositionHelper?.isComposing);

    // 键盘路径在这一键里实际发出的数据。
    let keyEventActive = false;
    let keySent = null;
    let keySentAt = 0;
    // 229 keydown 时 textarea 的内容，也就是 xterm 差分的比较基准。
    let imeBefore = null;
    let imePending = false;

    term.onData((data) => {
      if (!keyEventActive) return;
      keySent = data;
      keySentAt = performance.now();
    });

    termEl.addEventListener(
      "keydown",
      (event) => {
        keyEventActive = true;
        keySent = null;
        if (event.keyCode === 229 && !composing()) {
          imeBefore = helperTextarea.value;
          imePending = true;
        }
      },
      true
    );
    termEl.addEventListener(
      "keypress",
      () => {
        keyEventActive = true;
      },
      true
    );
    // keydown/keypress 必须挂在 textarea 本身且用捕获阶段：xterm 处理 Enter 等
    // 键时会 stopPropagation()，挂在上层冒泡阶段收不到；同阶段的捕获仍会执行。
    const endKey = (event) => {
      keyEventActive = false;
      // keydown 已经发过字符时压掉紧随其后的 keypress，避免第二条键盘路径重复。
      if (event.type === "keydown" && keySent) core._keyDownHandled = true;
    };
    helperTextarea.addEventListener("keydown", endKey, true);
    helperTextarea.addEventListener("keypress", endKey, true);
    helperTextarea.addEventListener("keyup", () => {
      keyEventActive = false;
    }, true);
    // 229 可能是输入法的开头，后面的组合文本交给 xterm 的 composition 流程。
    helperTextarea.addEventListener("compositionstart", () => {
      imePending = false;
    });

    // 捕获阶段挂在终端祖先上，一定先于 xterm 自己的 textarea input 监听器执行。
    termEl.addEventListener(
      "input",
      (event) => {
        if (event.target !== helperTextarea) return;
        if (!event.data || event.inputType !== "insertText" || event.isComposing) return;

        // 只匹配刚发生的那一键；处理过就清掉，避免影响下一键的 input。
        const alreadySent =
          keySent !== null &&
          event.data === keySent &&
          performance.now() - keySentAt < 500;
        keySent = null;

        if (alreadySent) {
          // 键盘路径已经发过这个字符：挡掉 xterm 的 _inputEvent。229 差分也要
          // 失效，否则 textarea 里多出来的文本会被它再发一次。
          event.stopPropagation();
          if (imePending) {
            helperTextarea.value = imeBefore;
            imePending = false;
          }
          return;
        }

        if (imePending) {
          // 让这个 input 成为唯一发送者：恢复 textarea 后，xterm 在宏任务里的
          // 差分看到内容没变，不会再发。
          imePending = false;
          helperTextarea.value = imeBefore;
          core._keyDownSeen = false;
          core._keyPressHandled = false;
          return;
        }

        // 普通 input（keydown 没发字符，或设备只发 input）：清掉 xterm 的去重
        // 标记，让它的 _inputEvent 发这一次。
        core._keyDownSeen = false;
      },
      true
    );

    // 排查用：URL 加 ?debug-input=1 时把原始事件打到控制台，默认不输出。
    if (new URLSearchParams(location.search).has("debug-input")) {
      const types = [
        "keydown",
        "keypress",
        "beforeinput",
        "input",
        "compositionstart",
        "compositionend",
      ];
      for (const type of types) {
        helperTextarea.addEventListener(
          type,
          (event) => {
            console.log("[my-tty input]", type, {
              key: event.key,
              code: event.code,
              keyCode: event.keyCode,
              charCode: event.charCode,
              data: event.data,
              inputType: event.inputType,
              composed: event.composed,
              isComposing: event.isComposing,
            });
          },
          true
        );
      }
    }
  }

  const pane = {
    el,
    tab,
    termEl,
    term,
    search,
    bar,
    status,
    dot,
    searchToggle,
    searchBox,
    searchInput,
    searchStatus,
    sessionId: initialSession,
    remoteTarget,
    remotePassword,
    offset: 0,
    cwd: null,
    ws: null,
    alive: false,
    opens: 0,
    reconnect: null,
    // 心跳/自动重连状态。
    lastRx: 0,
    hbTimer: null,
    retryTimer: null,
    retryAttempt: 0,
    retryable: true,
    authStopped: false,
    // 终端输出写队列：xterm 还在解析上一批时到达的帧先攒起来，下一批合成一次 write。
    outQueue: [],
    outHead: 0,
    outQueued: 0,
    dropping: false,
    outWriting: false,
  };
  tab.panes.push(pane);
  tab.activePane = pane;
  if (tab === activeTab) panes = tab.panes;
  if (remoteTarget) {
    tab.label.textContent = remoteTarget;
    tab.label.title = `远程 ${remoteTarget}`;
  }

  term.attachCustomKeyEventHandler((event) => handleTermKey(event, pane));
  term.onData((data) => sendInput(pane, data));
  term.onResize(() => sendResize(pane));

  el.addEventListener("mousedown", (ev) => {
    // 拖动悬浮状态栏时不要把焦点打到终端上（移动端会弹出软键盘）。
    if (ev.target.closest(".pane-bar")) return;
    // padding 不是可聚焦元素，默认动作会在事件之后把焦点移到 body；先挡掉，
    // 焦点才会留在终端里（xterm 自己也对 mousedown 做 preventDefault）。
    ev.preventDefault();
    focusPane(pane);
  });
  termEl.addEventListener("focusin", () => focusPane(pane));
  el.querySelector(".pane-close").addEventListener("click", (ev) => {
    ev.stopPropagation();
    removePane(pane);
  });
  searchToggle.addEventListener("click", () => {
    focusPane(pane);
    openPaneSearch(pane);
  });
  searchInput.addEventListener("input", () => runPaneSearch(pane, false, true));
  searchInput.addEventListener("keydown", (ev) => {
    if (ev.key !== "Escape") return;
    ev.preventDefault();
    ev.stopPropagation();
    closePaneSearch(pane);
    pane.term.focus();
  });
  bar.querySelector(".pane-search-prev").addEventListener("click", () => runPaneSearch(pane, true, false));
  bar.querySelector(".pane-search-next").addEventListener("click", () => runPaneSearch(pane, false, false));
  bar.querySelector(".pane-search-close").addEventListener("click", () => {
    closePaneSearch(pane);
    pane.term.focus();
  });
  el.querySelector(".pane-grip").addEventListener("pointerdown", (ev) => startPaneBarDrag(ev, pane));
  status.addEventListener("click", () => {
    if (!pane.alive && pane.reconnect) pane.reconnect();
  });

  connectPane(pane);
  layout(tab);
  if (tab === activeTab) focusPane(pane);
  requestAnimationFrame(() => positionPaneBar(pane));
  saveSessions();
}

function focusPane(pane) {
  if (!pane) return;
  if (pane.tab && pane.tab !== activeTab) activateTab(pane.tab);
  activePane = pane;
  if (pane.tab) pane.tab.activePane = pane;
  for (const p of panes) p.el.classList.toggle("active", p === pane);
  syncFileSource();
  if (cwdSyncEnabled && pane.cwd) syncFilesToCwd(pane.cwd);
  pane.term.focus();
}

export function removePane(pane, respawn = true) {
  const tab = pane.tab;
  const list = tab ? tab.panes : panes;
  const idx = list.indexOf(pane);
  if (idx === -1) return;
  const closing_remote = Boolean(pane.remoteTarget);
  pane.retryable = false;
  stopHeartbeat(pane);
  if (pane.retryTimer) {
    clearTimeout(pane.retryTimer);
    pane.retryTimer = null;
  }
  if (pane.ws) {
    // 显式关闭分屏 = 结束这个会话；页面刷新/断网不会发这条消息。
    try {
      if (pane.ws.readyState === WebSocket.OPEN) {
        pane.ws.send(JSON.stringify({ t: "close" }));
      }
    } catch (_) {}
    try {
      pane.ws.close();
    } catch (_) {}
    pane.ws = null;
  }
  closePaneSearch(pane);
  pane.term.dispose();
  pane.el.remove();
  list.splice(idx, 1);

  if (tab && tab.activePane === pane) tab.activePane = null;
  if (tab === activeTab && activePane === pane) {
    activePane = list[Math.min(idx, list.length - 1)] || null;
    if (tab) tab.activePane = activePane;
    if (activePane) focusPane(activePane);
    else for (const p of panes) p.el.classList.remove("active");
  }

  pane.sessionId = "";
  saveSessions();
  if (list.length === 0) {
    if (respawn && started && tab) {
      if (closing_remote) closeTab(tab);
      else createPane("", tab);
    }
  } else if (tab === activeTab) {
    layout(tab);
  }
  if (tab === activeTab) updateSummary();
}

export function saveSessions() {
  try {
    // 只持久化终端标签；文件编辑标签不恢复内容，刷新后重新打开即可。
    const termTabs = tabs.filter((t) => t.kind === "terminal");
    sessionStorage.setItem(
      "myttty.tabs",
      JSON.stringify({
        active: Math.max(0, termTabs.indexOf(activeTab)),
        tabs: termTabs.map((t) => ({
          x: t.splitX,
          y: t.splitY,
          a: Math.max(0, t.panes.indexOf(t.activePane)),
          s: t.panes.map((p) => p.sessionId || ""),
          r: t.panes.map((p) => p.remoteTarget || ""),
        })),
      })
    );
  } catch (_) {}
}

export function markAuthStopped() {
  for (const t of tabs) for (const p of t.panes) p.authStopped = true;
}
export function positionPaneBar(pane) {
  const bar = pane.bar;
  if (!bar || !pane.el.isConnected) return;
  const w = pane.el.clientWidth;
  const h = pane.el.clientHeight;
  const bw = bar.offsetWidth;
  const bh = bar.offsetHeight;
  if (!w || !h || !bw || !bh) return;
  // 状态栏位置按“可移动空间”归一化（0..1），窗口/分屏尺寸变化后仍然成立。
  const maxX = Math.max(0, w - bw - 6);
  const maxY = Math.max(0, h - bh - 6);
  const x = Math.min(maxX, Math.max(0, paneBarPos.x * maxX));
  const y = Math.min(maxY, Math.max(0, paneBarPos.y * maxY));
  bar.style.left = `${Math.round(x)}px`;
  bar.style.top = `${Math.round(y)}px`;
  bar.style.right = "auto";
}

function startPaneBarDrag(ev, pane) {
  if (ev.button !== 0 || !pane.bar) return;
  // 触摸布局里状态栏固定在 pane 顶部（position: static），不需要也不能拖。
  if (getComputedStyle(pane.bar).position === "static") return;
  const handle = ev.currentTarget;
  const bar = pane.bar;
  const pr = pane.el.getBoundingClientRect();
  const br = bar.getBoundingClientRect();
  const grabX = ev.clientX - br.left;
  const grabY = ev.clientY - br.top;
  let moved = false;

  const move = (e) => {
    if (!moved && Math.hypot(e.clientX - ev.clientX, e.clientY - ev.clientY) < 3) return;
    moved = true;
    bar.classList.add("dragging");
    const maxX = Math.max(0, pr.width - bar.offsetWidth - 6);
    const maxY = Math.max(0, pr.height - bar.offsetHeight - 6);
    const left = Math.min(maxX, Math.max(0, e.clientX - pr.left - grabX));
    const top = Math.min(maxY, Math.max(0, e.clientY - pr.top - grabY));
    bar.style.left = `${Math.round(left)}px`;
    bar.style.top = `${Math.round(top)}px`;
    bar.style.right = "auto";
    paneBarPos = { x: maxX ? left / maxX : 0, y: maxY ? top / maxY : 0 };
  };
  const up = () => {
    handle.removeEventListener("pointermove", move);
    handle.removeEventListener("pointerup", up);
    handle.removeEventListener("pointercancel", up);
    bar.classList.remove("dragging");
    try {
      handle.releasePointerCapture(ev.pointerId);
    } catch (_) {}
    if (!moved) return;
    store.set("myttty.paneBar", JSON.stringify(paneBarPos));
    for (const t of tabs) {
      for (const p of t.panes) positionPaneBar(p);
    }
  };

  try {
    handle.setPointerCapture(ev.pointerId);
  } catch (_) {}
  handle.addEventListener("pointermove", move);
  handle.addEventListener("pointerup", up);
  handle.addEventListener("pointercancel", up);
}

export function setPaneStatus(pane, text, kind) {
  pane.status.textContent = text;
  pane.status.className = `pane-status ${kind || ""}`;
  pane.dot.className = `pane-dot ${kind || ""}`;
  // 悬浮标题栏默认隐藏；出错时常驻，方便点击重连/关闭。
  pane.bar.classList.toggle("attention", kind === "error");
  positionPaneBar(pane);
  if (pane.tab) {
    pane.tab.btn.classList.toggle(
      "down",
      pane.tab.panes.some((p) => p.status.classList.contains("error"))
    );
  }
  updateSummary();
}

export function updateSummary() {
  if (activeTab && activeTab.kind === "editor") {
    const ed = activeTab.editor;
    keysBar.hidden = true;
    interruptBtn.disabled = true;
    statusEl.textContent = ed ? (ed.dirty ? `${ed.name} · 未保存` : ed.name) : "文件";
    statusEl.title = ed ? ed.path : "";
    statusEl.className = ed && ed.dirty ? "pending" : "";
    return;
  }
  keysBar.hidden = false;
  interruptBtn.disabled = false;
  const total = panes.length;
  const alive = panes.filter((p) => p.alive).length;
  // 全部正常时只显示“已连接”；只有分屏掉线时才显示 alive/total，
  // 避免出现 1/1、2/2 这种没有信息量的分数。
  statusEl.textContent =
    total === 0 ? "无会话" : alive === total ? "已连接" : `${alive}/${total} 已连接`;
  statusEl.title = statusEl.textContent;
  statusEl.className = alive === total && total > 0 ? "ok" : total ? "pending" : "";
}

function consumeKey(event) {
  event.preventDefault();
  event.stopPropagation();
}

// 可打印字符（不含 Ctrl/Alt/Meta、组合输入和功能键）。
function isPrintableKeyEvent(event) {
  if (event.ctrlKey || event.altKey || event.metaKey) return false;
  if (event.isComposing || event.keyCode === 229) return false;
  if (event.key && event.key.length === 1) return true;
  const code = event.keyCode || event.charCode;
  return (
    (code >= 48 && code <= 57) ||
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    code === 32
  );
}

// 复制/粘贴只处理 Ctrl（Linux/Windows）：
//   Ctrl+C  有选区 → 复制；没有选区 → 原样交给 shell（SIGINT）
//   Ctrl+Insert → 复制
//   Ctrl+Shift+C → 挡掉，不再作为复制快捷键。
//   Ctrl+V / Shift+Insert → 不拦，交给浏览器原生 paste 事件，
//   xterm 自己处理 bracketed paste，也不需要 clipboard-read 权限。
//   Ctrl+Shift+V → 挡掉，不再作为粘贴快捷键。
// macOS 的 Cmd+C / Cmd+V 不在这里处理：xterm 本来就不会拦截它们，浏览器的
// 原生 copy/paste 事件会照常触发，由 xterm 自己完成复制和粘贴。
function handleTermKey(event, pane) {
  // 触摸设备：可打印字符只走 input 路径；keydown/keypress 交给浏览器默认行为
  // 产生 input，避免 xterm 在键盘事件里先发一次、input 再发一次。
  if (coarsePointer && event.type !== "keyup" && isPrintableKeyEvent(event)) {
    return false;
  }
  if (event.type !== "keydown") return true;

  // 系统注入的快捷键可能没有 event.code，用 key/keyCode 兜底识别。
  const key = event.key && event.key.toLowerCase();
  const isC = event.code === "KeyC" || key === "c" || event.keyCode === 67;
  const isInsert = event.code === "Insert" || key === "insert" || event.keyCode === 45;

  // Ctrl+C 有选区复制，无选区交回 xterm 发送 SIGINT；Ctrl+Insert 始终复制。
  if (event.ctrlKey && !event.altKey && !event.shiftKey && (isC || isInsert)) {
    const selection = pane.term.getSelection();
    if (!isInsert && !selection) return true;
    consumeKey(event);
    // 写成功才清选区；失败保留，下一次可以重试。
    if (copyText(selection)) pane.term.clearSelection();
    return false;
  }
  if (event.ctrlKey && !event.altKey && event.shiftKey && isC) {
    consumeKey(event);
    return false;
  }

  // 粘贴交回浏览器原生 paste；系统注入的 Ctrl+V 可能没有 code，也要识别。
  if (event.ctrlKey && (event.code === "KeyV" || key === "v" || event.keyCode === 86)) {
    if (event.shiftKey) consumeKey(event);
    return false;
  }
  if (event.shiftKey && !event.ctrlKey && !event.altKey && isInsert) return false;
  return true;
}

export function setFontSize(next) {
  fontsize = clampFont(next);
  store.set("myttty.fontsize", String(fontsize));
  for (const tab of tabs) {
    for (const p of tab.panes) {
      p.term.options.fontSize = fontsize;
      if (tab === activeTab) fitPane(p);
    }
  }
}

import { loginOverlay, promptOverlay, store, wsBase } from "./app-state.js";
import { fetchWithTimeout } from "./http-client.js";
import { showLogin, started, stopAuthKeepalive } from "./authentication.js";
import { api, notice } from "./file-api.js";
import { askConfirm, askLine, askSecret } from "./file-actions.js";
import { cwdSyncEnabled, syncFilesToCwd } from "./file-browser.js";
import { takeCtrlSticky } from "./mobile-key-bar.js";
import { fitPane } from "./pane-layout.js";
import { activeTab, tabs } from "./tab-bar.js";
import { activePane, markAuthStopped, saveSessions, setPaneStatus, syncFileSource, updateSummary } from "./terminal-pane.js";

function requestRemotePassword(pane) {
  window.dispatchEvent(new CustomEvent("myttty:ssh-connect", { detail: pane }));
}

// WebSocket 连接、输出队列、心跳与重连。
export function connectPane(pane) {
  if (!pane.el.isConnected) return;
  if (pane.retryTimer) {
    clearTimeout(pane.retryTimer);
    pane.retryTimer = null;
  }
  const current = pane.ws;
  if (current && (current.readyState === WebSocket.OPEN || current.readyState === WebSocket.CONNECTING)) {
    return;
  }
  setPaneStatus(pane, "连接中…", "pending");
  pane.reconnect = () => connectPane(pane);

  // 浏览器会在同源 WebSocket 握手里自动带 HttpOnly Cookie，把票据从 URL
  // 里去掉，代理日志和网络抓包就看不到任何可用凭据。
  let url = `${wsBase}?offset=${pane.offset}`;
  if (pane.remoteTarget) {
    if (pane.sessionId) url += `&session=${encodeURIComponent(pane.sessionId)}&remote=1`;
    else url += `&ssh=${encodeURIComponent(pane.remoteTarget)}`;
  } else if (pane.sessionId) {
    url += `&session=${encodeURIComponent(pane.sessionId)}`;
  }

  // 刷新页面后远程会话可能已经随着服务端重启消失；没有密码就不能重连，
  // 直接回到主机列表，不在后台新建本地 shell。
  if (pane.remoteTarget && !pane.sessionId && pane.remotePassword === undefined) {
    pane.retryable = false;
    pane.reconnect = () => requestRemotePassword(pane);
    setPaneStatus(pane, "远程会话已失效（点击重连）", "error");
    return;
  }

  let ws;
  try {
    ws = new WebSocket(url);
  } catch (err) {
    scheduleReconnect(pane);
    return;
  }
  ws.binaryType = "arraybuffer";
  pane.ws = ws;

  ws.onopen = () => {
    if (pane.ws !== ws) return;
    pane.alive = true;
    pane.opens += 1;
    pane.authStopped = false;
    pane.dropping = false;
    pane.retryAttempt = 0;
    pane.retryable = true;
    // 新远程连接的第一帧就是密码；密钥认证传空字符串。
    if (pane.remoteTarget && !pane.sessionId) {
      try {
        ws.send(JSON.stringify({ t: "password", password: pane.remotePassword || "" }));
      } catch (_) {}
    }
    startHeartbeat(pane);
    setPaneStatus(pane, "已连接", "ok");
    fitPane(pane);
    // 自动重连不能抢焦点/切活动分屏；只有本来就是当前分屏、且没有弹窗时才恢复焦点。
    if (pane.tab === activeTab && activePane === pane && promptOverlay.hidden && loginOverlay.hidden) {
      pane.term.focus();
    }
    updateSummary();
  };
  ws.onmessage = (event) => {
    if (pane.ws !== ws) return;
    pane.lastRx = Date.now();
    if (typeof event.data !== "string") {
      // 已经决定丢弃队列并重连时，后续帧不能再计入 offset，
      // 否则服务端回放会从错误的位置开始，丢掉的字节就补不回来了。
      if (pane.dropping) return;
      const bytes = new Uint8Array(event.data);
      pane.offset += bytes.byteLength;
      queueOutput(pane, bytes);
      return;
    }
    let msg;
    try {
      msg = JSON.parse(event.data);
    } catch (_) {
      return;
    }
    if (msg.t === "hostkey") {
      // 未知/变化的主机密钥必须由用户确认；拒绝就断开，不写 known_hosts。
      const changed = !!msg.changed;
      const message = changed
        ? `警告：${msg.host} 的主机密钥已变化。\n新指纹：${msg.fingerprint}\n继续可能连到冒充的服务器。`
        : `首次连接 ${msg.host}\n指纹：${msg.fingerprint}`;
      askConfirm("确认主机密钥", message, changed ? "仍然信任" : "信任并连接", changed).then((ok) => {
        if (pane.ws !== ws) return;
        try {
          ws.send(JSON.stringify({ t: "hostkey", accept: ok }));
        } catch (_) {}
        if (!ok) setPaneStatus(pane, "已拒绝主机密钥", "error");
      });
      return;
    }
    if (msg.t === "authprompt") {
      if (msg.kind === "keyboard") {
        const message = msg.prompt || msg.instruction || "";
        const ask = msg.echo ? askLine("SSH 认证", message) : askSecret("SSH 认证", message);
        ask.then((value) => {
          if (pane.ws !== ws) return;
          // 取消时也必须回一条，服务端在等这个提示。
          const answer = typeof value === "string" ? value : "";
          try {
            ws.send(JSON.stringify({ t: "password", password: answer }));
          } catch (_) {}
        });
        return;
      }
      if (msg.kind === "newpassword") {
        askSecret("设置新密码", msg.prompt || "密码已过期，请输入新密码").then(async (first) => {
          if (pane.ws !== ws || typeof first !== "string") {
            try {
              ws.send(JSON.stringify({ t: "password", password: "" }));
            } catch (_) {}
            return;
          }
          const second = await askSecret("再次输入新密码");
          if (pane.ws !== ws) return;
          if (typeof second !== "string" || second !== first) {
            notice("两次输入的新密码不一致", true);
            try {
              ws.send(JSON.stringify({ t: "password", password: "" }));
            } catch (_) {}
            return;
          }
          try {
            ws.send(JSON.stringify({ t: "password", password: first }));
          } catch (_) {}
        });
        return;
      }
      if (msg.kind === "passphrase") {
        askSecret("私钥口令", msg.path || "").then((pass) => {
          if (pane.ws !== ws) return;
          // 取消也要回一条，否则服务端会一直等这个口令；空口令会让它跳过该密钥。
          const value = typeof pass === "string" ? pass : "";
          try {
            ws.send(JSON.stringify({ t: "password", password: value }));
          } catch (_) {}
        });
        return;
      }
      // 服务器要求密码：有已输入的密码就直接回答；否则（密钥模式或第二因子）弹窗。
      if (pane.remotePassword) {
        try {
          ws.send(JSON.stringify({ t: "password", password: pane.remotePassword }));
        } catch (_) {}
      } else {
        const who = [msg.user, msg.host].filter(Boolean).join("@");
        askSecret("SSH 密码", who ? `输入 ${who} 的密码` : "请输入密码").then((value) => {
          if (pane.ws !== ws) return;
          const password = typeof value === "string" ? value : "";
          try {
            ws.send(JSON.stringify({ t: "password", password }));
          } catch (_) {}
        });
      }
      return;
    }
    if (msg.t === "ready") {
      // 服务端会在回放前给出权威起点；换会话（如服务端重启）时重置偏移。
      if (typeof msg.offset === "number") pane.offset = msg.offset;
      if (msg.session) {
        if (msg.session !== pane.sessionId) {
          const replaced = !!pane.sessionId;
          pane.sessionId = msg.session;
          if (pane.remoteTarget) pane.remotePassword = "";
          // 新会话意味着旧 PTY 已经没了。TUI 应用可能把终端留在备用屏幕
          // （或残留滚动区域），新 shell 的提示符只写在顶部，底部会空一块。
          // 这里直接重置终端状态，让新会话从正常的全屏缓冲开始。
          pane.term.reset();
          saveSessions();
          if (replaced) setPaneStatus(pane, "已连接 · 原会话已失效", "pending");
        } else {
          pane.sessionId = msg.session;
        }
      }
      // 连接确认存活后才绑定文件源；恢复的会话也要在这里补一次。
      if (pane === activePane) syncFileSource();
      sendResize(pane);
    } else if (msg.t === "cwd") {
      if (typeof msg.path === "string") {
        pane.cwd = msg.path;
        if (cwdSyncEnabled && pane === activePane) syncFilesToCwd(msg.path);
      }
    } else if (msg.t === "gap") {
      notice(`缓冲区已满，丢弃了 ${msg.lost} 字节历史输出`, true);
    } else if (msg.t === "exit") {
      pane.sessionId = "";
      pane.offset = 0;
      pane.retryable = false;
      if (pane.remoteTarget) {
        pane.remotePassword = undefined;
        pane.reconnect = () => requestRemotePassword(pane);
      }
      if (pane === activePane) syncFileSource();
      saveSessions();
      setPaneStatus(pane, "Shell 已退出（点击重连）", "error");
    } else if (msg.t === "error") {
      if (msg.reason === "remote_session_expired") {
        pane.retryable = false;
        pane.sessionId = "";
        pane.remotePassword = undefined;
        saveSessions();
        if (pane === activePane) syncFileSource();
        pane.reconnect = () => requestRemotePassword(pane);
        setPaneStatus(pane, "远程会话已失效（点击重连）", "error");
        return;
      }
      // 会话数满了、ssh 不可用或启动失败，再自动重连只会一直撞墙。
      if (
        msg.reason === "too_many_sessions" ||
        msg.reason === "ssh_unavailable" ||
        msg.reason === "ssh_failed" ||
        msg.reason === "ssh_kex_failed" ||
        msg.reason === "ssh_channel_failed"
      ) {
        pane.retryable = false;
      }
      setPaneStatus(
        pane,
        msg.reason === "too_many_sessions"
          ? "会话数已满（点击重试）"
          : msg.reason === "session_busy"
            ? "会话正忙（点击重试）"
            : msg.reason === "ssh_unavailable"
              ? "服务器没有可用的 ssh（点击重试）"
              : msg.reason === "ssh_kex_failed"
                ? "SSH 算法不兼容（服务器版本过旧）"
                : msg.reason === "ssh_channel_failed"
                  ? "远程通道打开失败（服务器可能未启用 SFTP/PTY）"
                  : msg.reason === "ssh_failed"
                    ? "SSH 启动失败（点击重试）"
                    : "会话异常（点击重连）",
        "error"
      );
    }
  };
  ws.onclose = async (event) => {
    if (pane.ws !== ws) return; // 已经有新连接接管这个 pane，别动它的心跳
    stopHeartbeat(pane);
    pane.ws = null;
    pane.alive = false;
    updateSummary();
    // 4001 = 服务端说“另一个窗口接管了这个会话”。这时不能自动重连，
    // 否则两个页面会互相踢来踢去。
    if (event && event.code === 4001) {
      pane.retryable = false;
      setPaneStatus(pane, "已被其他窗口接管（点击重连）", "error");
      return;
    }
    if (!pane.el.isConnected || !started) return;
    // WebSocket 握手 401 在浏览器里只会变成 1006；用状态接口区分“掉线”和
    // “登录过期”，避免过期后无限重连。
    try {
      const res = await fetchWithTimeout("/api/auth/status", { cache: "no-store" }, 5000);
      if (pane.ws && pane.ws !== ws) return;
      if (!started || !pane.el.isConnected) return;
      if (res.status === 401) {
        markAuthStopped();
        stopAuthKeepalive();
        showLogin("登录已失效，请重新登录");
        return;
      }
    } catch (_) {}
    // 状态请求是异步的；期间用户可能已经点了重连并建立了新连接，或者
    // 已经注销/关闭了分屏。旧连接的收尾不能改动新连接/已移除的分屏。
    if (pane.ws && pane.ws !== ws) return;
    if (!started || !pane.el.isConnected) return;
    if (pane.retryable) {
      scheduleReconnect(pane);
    } else if (pane.status.textContent === "连接中…" || pane.status.textContent === "已连接") {
      setPaneStatus(pane, "已断开（点击重连）", "error");
    }
  };
  ws.onerror = () => {
    if (pane.ws !== ws) return;
    if (!pane.alive) setPaneStatus(pane, "连接被拒绝", "error");
  };
}

// 刷屏（cat 大文件、编译日志）时服务端每次 PTY 读取就是一帧；逐帧 term.write
// 会让 xterm 排起成千上万个小任务。这里同一时间只让一批在 xterm 里解析，
// 期间到达的帧在完成回调里合并成一次 write。顺序不变，也不丢字节。
// 单次 write 的上限：刷屏时待写帧可能很多，按块合并，避免一次分配几 MB
// 的连续缓冲；xterm 内部仍会按自己的节奏解析。
const MAX_WRITE_BATCH = 256 * 1024;
// 后台标签不解析输出；队列超过这个量就断开重连，靠服务端环形缓冲回放，
// 避免低端设备被一条刷屏命令拖到 OOM。
const MAX_OUT_QUEUE = 8 * 1024 * 1024;

function queueOutput(pane, bytes) {
  if (pane.outQueued + bytes.byteLength > MAX_OUT_QUEUE) {
    // offset 已经在 onmessage 里按收到顺序前进；把还没交给 xterm 的部分退回去，
    // 重连后从服务端环形缓冲重新回放。正在 write 的那一块不计入 outQueued，
    // 它会正常显示，所以也不能退回。
    pane.offset = Math.max(0, pane.offset - pane.outQueued - bytes.byteLength);
    pane.outQueue = [];
    pane.outHead = 0;
    pane.outQueued = 0;
    pane.dropping = true;
    setPaneStatus(pane, "输出过快，正在重连", "pending");
    try {
      pane.ws?.close();
    } catch (_) {}
    return;
  }
  pane.outQueue.push(bytes);
  pane.outQueued += bytes.byteLength;
  if (pane.tab === activeTab && !document.hidden && !pane.outWriting) flushOutput(pane);
}

export function flushOutput(pane) {
  // 同一时刻只允许一个 write 在 xterm 里排队；完成回调会再触发下一批。
  // 切标签/回到前台时可以直接调用，不必关心是否已有 write 在途。
  if (pane.outWriting) return;
  if (pane.tab !== activeTab || document.hidden) return;
  if (pane.outHead >= pane.outQueue.length || !pane.el.isConnected) {
    pane.outQueue = [];
    pane.outHead = 0;
    pane.outQueued = 0;
    return;
  }
  let end = pane.outHead;
  let bytes = 0;
  while (end < pane.outQueue.length) {
    const size = pane.outQueue[end].byteLength;
    if (end > pane.outHead && bytes + size > MAX_WRITE_BATCH) break;
    bytes += size;
    end += 1;
  }
  let chunk;
  if (end - pane.outHead === 1) {
    chunk = pane.outQueue[pane.outHead];
  } else {
    chunk = new Uint8Array(bytes);
    let at = 0;
    for (let i = pane.outHead; i < end; i += 1) {
      chunk.set(pane.outQueue[i], at);
      at += pane.outQueue[i].byteLength;
    }
  }
  pane.outHead = end;
  pane.outQueued -= bytes;
  if (pane.outHead === pane.outQueue.length) {
    pane.outQueue = [];
    pane.outHead = 0;
  } else if (pane.outHead > 1024 && pane.outHead * 2 > pane.outQueue.length) {
    pane.outQueue = pane.outQueue.slice(pane.outHead);
    pane.outHead = 0;
  }
  pane.outWriting = true;
  pane.term.write(chunk, () => {
    pane.outWriting = false;
    flushOutput(pane);
  });
}

// 半开连接（手机锁屏、掉 Wi-Fi、笔记本睡眠）不会触发 onclose，只能靠心跳发现。
const HEARTBEAT_MS = 20000;
const STALE_MS = 55000;

function sendControl(pane, msg) {
  const ws = pane.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  try {
    ws.send(JSON.stringify(msg));
  } catch (_) {}
}

export function sendPing(pane) {
  sendControl(pane, { t: "ping" });
}

function startHeartbeat(pane) {
  stopHeartbeat(pane);
  pane.lastRx = Date.now();
  pane.hbTimer = setInterval(() => {
    const ws = pane.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    // 后台标签页的定时器会被浏览器限流；这时不做超时判断，
    // 否则在后台放一会儿就会被误判成掉线。
    if (document.hidden) return;
    if (Date.now() - pane.lastRx > STALE_MS) {
      // 发得出去、但一个心跳应答都收不到：连接已经是半开的，主动关掉重连。
      try {
        ws.close();
      } catch (_) {}
      return;
    }
    sendPing(pane);
  }, HEARTBEAT_MS);
}

export function stopHeartbeat(pane) {
  if (pane.hbTimer) {
    clearInterval(pane.hbTimer);
    pane.hbTimer = null;
  }
}

function scheduleReconnect(pane) {
  if (!pane.el.isConnected || !started || !pane.retryable || pane.retryTimer) return;
  const attempt = pane.retryAttempt || 0;
  pane.retryAttempt = attempt + 1;
  const delay = Math.min(30000, 1000 * 2 ** Math.min(attempt, 5));
  setPaneStatus(pane, "已断开，正在重连…", "pending");
  pane.retryTimer = setTimeout(() => {
    pane.retryTimer = null;
    if (!pane.el.isConnected || !started || !pane.retryable) return;
    const ws = pane.ws;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return;
    connectPane(pane);
  }, delay);
}

/// 网络恢复或页面回到前台时，正在退避等待的分屏立即重连，而不是等完
/// 剩下的（最长 30 秒）退避时间。被接管/shell 已退出的分屏不自动重连。
function resumePane(pane) {
  pane.retryAttempt = 0;
  if (pane.retryTimer) {
    clearTimeout(pane.retryTimer);
    pane.retryTimer = null;
  }
  connectPane(pane);
}

export function reconnectWaitingPanes() {
  if (!started) return;
  for (const tab of tabs) {
    for (const pane of tab.panes) {
      if (pane.alive || !pane.retryable || !pane.el.isConnected) continue;
      const ws = pane.ws;
      if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) continue;
      resumePane(pane);
    }
  }
}

window.addEventListener("online", reconnectWaitingPanes);

/// 登录成功后把因为 401 停下来的分屏全部重新拉起来。
export function retryDeadPanes() {
  for (const tab of tabs) {
    for (const pane of tab.panes) {
      if (pane.alive || !pane.el.isConnected || !pane.authStopped) continue;
      pane.authStopped = false;
      pane.retryable = true;
      resumePane(pane);
    }
  }
}

export function requestCwd(pane) {
  const ws = pane.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  try {
    ws.send(JSON.stringify({ t: "cwd" }));
  } catch (_) {}
}

const textEncoder = new TextEncoder();

export function sendInput(pane, data) {
  if (data.length === 1 && takeCtrlSticky()) {
    const code = data.toUpperCase().charCodeAt(0);
    if (code >= 64 && code <= 95) data = String.fromCharCode(code - 64);
  }
  const ws = pane.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  const bytes = textEncoder.encode(data);
  const CHUNK = 8192;
  for (let i = 0; i < bytes.length; i += CHUNK) {
    try {
      ws.send(bytes.subarray(i, i + CHUNK));
    } catch (_) {
      return;
    }
  }
  // 用户执行完一条命令（回车）后主动对一次 cwd：pwd/cd 都能立刻同步文件树，
  // 不需要等服务端 500ms 的轮询。
  if (data.includes("\r") || data.includes("\n")) {
    setTimeout(() => requestCwd(pane), 100);
  }
}

export function sendResize(pane) {
  const ws = pane.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  try {
    ws.send(JSON.stringify({ t: "resize", cols: pane.term.cols, rows: pane.term.rows }));
  } catch (_) {}
}

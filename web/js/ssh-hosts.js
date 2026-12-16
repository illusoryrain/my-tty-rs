import {
  filesEl,
  filesResizeEl,
  remoteAdd,
  remoteEdit,
  remoteEl,
  remoteEmpty,
  remoteError,
  remoteList,
  remoteRefresh,
  sshAddError,
  sshAddForm,
  sshAddHost,
  sshAddPort,
  sshAddSave,
  sshAddUser,
  sshAuthKey,
  sshAuthPassword,
  sshCancel,
  sshConnect,
  sshConnectError,
  sshConnectForm,
  sshConnectStatus,
  sshHostsBtn,
  sshOverlay,
  sshPassword,
  sshPasswordRow,
  sshTest,
  sshTitle,
  iconNode,
} from "./app-state.js";
import { askConfirm } from "./file-actions.js";
import { fetchJsonWithTimeout } from "./http-client.js";
import { connectPane } from "./terminal-connection.js";
import { newRemoteTab } from "./tab-bar.js";
import { openEditor } from "./text-editor.js";

let hosts = [];
let configPath = "";
let selectedHost = "";
let reconnectPane = null;
let busy = false;

function renderHosts() {
  remoteList.replaceChildren();
  for (const host of hosts) {
    const row = document.createElement("div");
    row.className = "remote-host-row";

    const button = document.createElement("button");
    button.type = "button";
    button.className = "remote-host";
    button.textContent = host;
    button.addEventListener("click", () => showConnect(host));

    const del = document.createElement("button");
    del.type = "button";
    del.className = "icon remote-delete";
    del.title = "删除主机";
    del.setAttribute("aria-label", "删除主机");
    del.append(iconNode("trash"));
    del.addEventListener("click", async (event) => {
      event.stopPropagation();
      const ok = await askConfirm("删除主机", `删除 ${host}？`, "删除", true);
      if (!ok) return;
      try {
        const { res } = await fetchJsonWithTimeout(
          `/api/ssh/hosts?name=${encodeURIComponent(host)}`,
          { method: "DELETE" },
          15000
        );
        if (res.status === 404) {
          remoteError.textContent = "主机已不存在。";
        } else if (!res.ok) {
          remoteError.textContent = `删除失败（HTTP ${res.status}）。`;
        }
        await loadHosts();
      } catch (_) {
        remoteError.textContent = "删除失败，请检查网络。";
      }
    });

    row.append(button, del);
    remoteList.append(row);
  }
  remoteEmpty.hidden = hosts.length > 0;
}

async function loadHosts() {
  remoteError.textContent = "";
  try {
    const { res, data } = await fetchJsonWithTimeout(
      "/api/ssh/hosts",
      { cache: "no-store" },
      10000
    );
    if (res.status === 401) {
      remoteError.textContent = "登录已失效，请刷新页面后重试。";
      return;
    }
    if (!res.ok || !data || !Array.isArray(data.hosts)) {
      remoteError.textContent = `读取 ~/.ssh/config 失败（HTTP ${res.status}）。`;
      return;
    }
    configPath = typeof data.path === "string" ? data.path : "";
    hosts = data.hosts.filter((host) => typeof host === "string" && host.length > 0);
    renderHosts();
  } catch (_) {
    remoteError.textContent = "读取 ~/.ssh/config 失败，请检查网络。";
  }
}

function openSidebar() {
  remoteEl.hidden = false;
  filesEl.hidden = true;
  filesResizeEl.hidden = true;
  loadHosts();
}

function closeSidebar() {
  remoteEl.hidden = true;
}

function updateConnectButtons() {
  const keyAuth = sshAuthKey.checked;
  const ready = keyAuth || sshPassword.value.length > 0;
  sshTest.disabled = busy || !ready;
  sshConnect.disabled = busy || !ready;
}

function updatePasswordMode() {
  const keyAuth = sshAuthKey.checked;
  sshPasswordRow.hidden = keyAuth;
  if (keyAuth) sshPassword.value = "";
  updateConnectButtons();
}

function showAdd() {
  selectedHost = "";
  reconnectPane = null;
  sshTitle.textContent = "添加连接";
  sshAddForm.hidden = false;
  sshConnectForm.hidden = true;
  sshAddSave.hidden = false;
  sshTest.hidden = true;
  sshConnect.hidden = true;
  sshOverlay.hidden = false;
  sshAddHost.value = "";
  sshAddUser.value = "";
  sshAddPort.value = "";
  sshAddError.textContent = "";
  sshAddHost.focus();
}

function showConnect(host, pane = null) {
  selectedHost = host;
  reconnectPane = pane;
  sshTitle.textContent = `连接到 ${host}`;
  sshAddForm.hidden = true;
  sshConnectForm.hidden = false;
  sshAddSave.hidden = true;
  sshTest.hidden = false;
  sshConnect.hidden = false;
  sshOverlay.hidden = false;
  sshAuthPassword.checked = true;
  sshPassword.value = "";
  sshConnectError.textContent = "";
  sshConnectStatus.textContent = "";
  sshConnectStatus.className = "ssh-status";
  updatePasswordMode();
  sshPassword.focus();
}

function closeModal() {
  sshOverlay.hidden = true;
  sshPassword.value = "";
  selectedHost = "";
  reconnectPane = null;
  busy = false;
}

async function saveAdd(event) {
  event.preventDefault();
  const host = sshAddHost.value.trim();
  const user = sshAddUser.value.trim();
  const port = sshAddPort.value.trim() || "22";
  if (!host) {
    sshAddError.textContent = "请输入主机。";
    sshAddHost.focus();
    return;
  }

  let command = `ssh ${user ? `${user}@` : ""}${host}`;
  if (port !== "22") command += ` -p ${port}`;

  sshAddSave.disabled = true;
  sshAddError.textContent = "";
  try {
    const { res } = await fetchJsonWithTimeout(
      "/api/ssh/hosts",
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ command }),
      },
      15000
    );
    if (res.status === 401) {
      sshAddError.textContent = "登录已失效，请刷新页面后重试。";
      return;
    }
    if (res.status === 400) {
      sshAddError.textContent = "主机、用户或端口不合法。";
      return;
    }
    if (res.status === 409) {
      sshAddError.textContent = "该主机已存在。";
      return;
    }
    if (!res.ok) {
      sshAddError.textContent = "写入 ~/.ssh/config 失败。";
      return;
    }
    closeModal();
    await loadHosts();
  } catch (_) {
    sshAddError.textContent = "保存失败，请检查网络。";
  } finally {
    sshAddSave.disabled = false;
  }
}

// 返回 "ok" | "hostkey" | "failed"。主机密钥未知/变化时测试接口无法弹窗，
// 但连接流程要继续走到 WebSocket，由它把指纹交给用户确认。
async function testConnection() {
  if (busy || !selectedHost) return "failed";
  const keyAuth = sshAuthKey.checked;
  const password = keyAuth ? "" : sshPassword.value;
  if (!keyAuth && password.length === 0) {
    sshConnectError.textContent = "请输入密码。";
    return "failed";
  }

  busy = true;
  updateConnectButtons();
  sshConnectError.textContent = "";
  sshConnectStatus.textContent = "正在测试连接…";
  sshConnectStatus.className = "ssh-status";
  try {
    const { res, data } = await fetchJsonWithTimeout(
      "/api/ssh/test",
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ host: selectedHost, password }),
      },
      20000
    );
    if (res.status === 401) {
      sshConnectError.textContent = "登录已失效，请刷新页面后重试。";
      sshConnectStatus.textContent = "";
      return "failed";
    }
    if (!res.ok) {
      sshConnectError.textContent = `测试失败（HTTP ${res.status}）。`;
      sshConnectStatus.textContent = "";
      return "failed";
    }
    if (data && data.ok === true) {
      sshConnectStatus.textContent = "连接成功";
      sshConnectStatus.className = "ssh-status ok";
      return "ok";
    }
    sshConnectStatus.textContent = "";
    sshConnectError.textContent =
      data && typeof data.error === "string" ? data.error : "连接失败。";
    if (
      data &&
      (data.reason === "unknown_host_key" ||
        data.reason === "changed_host_key" ||
        data.reason === "auth_prompt_required" ||
        data.reason === "auth_interactive_required" ||
        data.reason === "password_change_required" ||
        data.reason === "auth_ok_exec_failed" ||
        data.reason === "proxy_jump_untested")
    ) {
      return "interactive";
    }
    return "failed";
  } catch (_) {
    sshConnectError.textContent = "测试失败，请检查网络。";
    sshConnectStatus.textContent = "";
    return "failed";
  } finally {
    busy = false;
    updateConnectButtons();
  }
}

async function connect(event) {
  event.preventDefault();
  if (!selectedHost) return;
  const host = selectedHost;
  const pane = reconnectPane;
  const password = sshAuthKey.checked ? "" : sshPassword.value;
  if ((await testConnection()) === "failed") return;
  closeModal();
  if (pane && pane.el && pane.el.isConnected) {
    pane.sessionId = "";
    pane.offset = 0;
    pane.remotePassword = password;
    pane.retryable = true;
    connectPane(pane);
  } else {
    newRemoteTab(host, password);
  }
}

sshHostsBtn.addEventListener("click", () => {
  if (remoteEl.hidden) openSidebar();
  else closeSidebar();
});
remoteRefresh.addEventListener("click", loadHosts);
remoteEdit.addEventListener("click", () => {
  if (configPath) openEditor(configPath);
});
remoteAdd.addEventListener("click", showAdd);
sshCancel.addEventListener("click", closeModal);
sshAddForm.addEventListener("submit", saveAdd);
sshConnectForm.addEventListener("submit", connect);
sshTest.addEventListener("click", testConnection);
sshAuthPassword.addEventListener("change", updatePasswordMode);
sshAuthKey.addEventListener("change", updatePasswordMode);
sshPassword.addEventListener("input", updateConnectButtons);
sshOverlay.addEventListener("click", (event) => {
  if (event.target === sshOverlay) closeModal();
});

document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  if (!sshOverlay.hidden) {
    event.preventDefault();
    event.stopPropagation();
    closeModal();
  } else if (!remoteEl.hidden) {
    event.preventDefault();
    event.stopPropagation();
    closeSidebar();
  }
});

// “+ 分屏”打开侧栏；失效会话的状态点击直接打开该主机的密码弹窗。
window.addEventListener("myttty:ssh-connect", (event) => {
  const pane = event.detail;
  if (pane && typeof pane.remoteTarget === "string" && pane.remoteTarget) {
    showConnect(pane.remoteTarget, pane);
  } else {
    openSidebar();
  }
});

export const MAX_PANES = 4;

export const workspace = document.getElementById("workspace");
export const tabStripEl = document.getElementById("tab-strip");
export const tabListEl = document.getElementById("tab-list");
export const tabMoreBtn = document.getElementById("tab-more");
export const tabMenuEl = document.getElementById("tab-menu");
export const tabAddBtn = document.getElementById("tab-add");
export const addPaneBtn = document.getElementById("add-pane");
export const sshHostsBtn = document.getElementById("ssh-hosts");
export const remoteEl = document.getElementById("remote");
export const remoteRefresh = document.getElementById("remote-refresh");
export const remoteEdit = document.getElementById("remote-edit");
export const remoteAdd = document.getElementById("remote-add");
export const remoteList = document.getElementById("remote-list");
export const remoteEmpty = document.getElementById("remote-empty");
export const remoteError = document.getElementById("remote-error");
export const sshOverlay = document.getElementById("ssh-overlay");
export const sshTitle = document.getElementById("ssh-title");
export const sshAddForm = document.getElementById("ssh-add-form");
export const sshAddHost = document.getElementById("ssh-add-host");
export const sshAddUser = document.getElementById("ssh-add-user");
export const sshAddPort = document.getElementById("ssh-add-port");
export const sshAddError = document.getElementById("ssh-add-error");
export const sshAddSave = document.getElementById("ssh-add-save");
export const sshCancel = document.getElementById("ssh-cancel");
export const sshConnectForm = document.getElementById("ssh-connect-form");
export const sshAuthPassword = document.getElementById("ssh-auth-password");
export const sshAuthKey = document.getElementById("ssh-auth-key");
export const sshPasswordRow = document.getElementById("ssh-password-row");
export const sshPassword = document.getElementById("ssh-password");
export const sshConnectError = document.getElementById("ssh-connect-error");
export const sshConnectStatus = document.getElementById("ssh-connect-status");
export const sshTest = document.getElementById("ssh-test");
export const sshConnect = document.getElementById("ssh-connect");
export const filesBtn = document.getElementById("toggle-files");
export const filesEl = document.getElementById("files");
export const filesResizeEl = document.getElementById("files-resize");
export const cwdSyncBtn = document.getElementById("files-cwd-sync");
export const crumbEl = document.getElementById("crumb");
export const uploadBtn = document.getElementById("files-upload");
export const uploadInput = document.getElementById("upload-input");
export const fileList = document.getElementById("file-list");
export const noticeEl = document.getElementById("notice");
export const statusEl = document.getElementById("status");

export const themeBtn = document.getElementById("toggle-theme");
export const logoutBtn = document.getElementById("logout");
export const loginOverlay = document.getElementById("login-overlay");
export const loginForm = document.getElementById("login-form");
export const loginPassword = document.getElementById("login-password");
export const loginError = document.getElementById("login-error");
export const loginSubmit = document.getElementById("login-submit");
export const promptOverlay = document.getElementById("prompt-overlay");
export const promptForm = document.getElementById("prompt-form");
export const promptTitle = document.getElementById("prompt-title");
export const promptInput = document.getElementById("prompt-input");
export const promptError = document.getElementById("prompt-error");
export const promptCancel = document.getElementById("prompt-cancel");
export const promptOk = document.getElementById("prompt-ok");
export const promptMessage = document.getElementById("prompt-message");
export const interruptBtn = document.getElementById("send-interrupt");
export const fontSizeBtn = document.getElementById("font-size");
export const fontPopover = document.getElementById("font-popover");
export const fontDecBtn = document.getElementById("font-dec");
export const fontIncBtn = document.getElementById("font-inc");
export const fontSlider = document.getElementById("font-slider");
export const fontValue = document.getElementById("font-value");
export const keysBar = document.getElementById("keys");
export const uploadProgress = document.getElementById("upload-progress");
export const uprogFill = document.getElementById("uprog-fill");
export const uprogText = document.getElementById("uprog-text");
export const uprogCancel = document.getElementById("uprog-cancel");

export const scheme = location.protocol === "https:" ? "wss:" : "ws:";
export const wsBase = `${scheme}//${location.host}/ws`;

// 触摸设备把可打印字符统一交给浏览器的 input 事件：xterm 的 keydown/keypress
// 和 input 各发一次，是手机端 ls → llss 的根因。桌面（细指针）完全不受影响。
export const coarsePointer =
  typeof window.matchMedia === "function" &&
  window.matchMedia("(pointer: coarse)").matches;

// localStorage 在隐私模式、禁用站点数据或配额满时会抛异常；偏好设置
// 只是锦上添花，读写失败一律当作“没有存过”，绝不能让页面启动失败。
export const store = {
  get(key) {
    try {
      return localStorage.getItem(key);
    } catch (_) {
      return null;
    }
  },
  set(key, value) {
    try {
      localStorage.setItem(key, value);
    } catch (_) {}
  },
};

export function clampFont(n) {
  return Math.min(24, Math.max(10, n));
}

// 共享 SVG 图标。
const actionIcons = {
  download: ["M8 2.5v8", "M4.5 7 8 10.5 11.5 7", "M3.5 13h9"],
  rename: ["M3 13l1-3 7-7 2 2-7 7z", "M9.5 3.5l2 2"],
  delete: ["M4 4l8 8", "M12 4l-8 8"],
  trash: ["M3 4.5h10", "M6.5 4.5V3h3v1.5", "M5 4.5l.6 8.5h4.8l.6-8.5", "M7 7v3.5M9 7v3.5"],
  chevron: ["M6 4l4 4-4 4"],
};

export function iconNode(name) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("class", "ico");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("aria-hidden", "true");
  for (const d of actionIcons[name] || []) {
    const p = document.createElementNS(ns, "path");
    p.setAttribute("d", d);
    svg.appendChild(p);
  }
  return svg;
}

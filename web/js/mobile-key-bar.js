import { keysBar } from "./app-state.js";
import { sendInput } from "./terminal-connection.js";
import { activePane } from "./terminal-pane.js";

let ctrlSticky = false;

// 粘滞 Ctrl 只应消费一次：由终端输入路径调用，读走状态并清掉按钮高亮。
export function takeCtrlSticky() {
  if (!ctrlSticky) return false;
  ctrlSticky = false;
  keysBar.querySelector('[data-key="ctrl"]').classList.remove("active");
  return true;
}

const keySequences = {
  esc: "\x1b",
  tab: "\t",
  up: "\x1b[A",
  down: "\x1b[B",
  right: "\x1b[C",
  left: "\x1b[D",
  ctrlc: "\x03",
  ctrld: "\x04",
  ctrll: "\x0c",
};

export function sendKey(name) {
  const pane = activePane;
  if (!pane) return;
  if (name === "ctrl") {
    ctrlSticky = !ctrlSticky;
    keysBar.querySelector('[data-key="ctrl"]').classList.toggle("active", ctrlSticky);
    pane.term.focus();
    return;
  }
  const seq = keySequences[name];
  if (seq == null) return;
  sendInput(pane, seq);
  takeCtrlSticky();
  pane.term.focus();
}

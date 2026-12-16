// ES module 入口：加载模块图，等全部模块求值完再应用主题。
import "./js/app-state.js";
import "./js/http-client.js";
import "./js/tab-bar.js";
import "./js/terminal-pane.js";
import "./js/terminal-connection.js";
import "./js/pane-layout.js";
import "./js/file-api.js";
import "./js/file-browser.js";
import "./js/file-transfer.js";
import "./js/file-actions.js";
import "./js/text-editor.js";
import "./js/app-events.js";
import "./js/clipboard.js";
import "./js/mobile-key-bar.js";
import "./js/editor-line-numbers.js";
import "./js/ssh-hosts.js";
import "./js/authentication.js";

import { applyTheme } from "./js/theme.js";
applyTheme(false);

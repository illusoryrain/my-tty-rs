import { scheme, store, themeBtn } from "./app-state.js";
import { tabs } from "./tab-bar.js";

// 主题色板只定义在 CSS 变量里；JS 读取变量，避免两套颜色定义漂移。
const schemeMeta = document.querySelector('meta[name="color-scheme"]');
export let theme = store.get("myttty.theme") === "light" ? "light" : "dark";

function cssVar(name) {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

export function currentTerminalTheme() {
  return {
    background: cssVar("--term-bg"),
    foreground: cssVar("--fg"),
    cursor: cssVar("--term-cursor"),
    cursorAccent: cssVar("--term-bg"),
    selectionBackground: cssVar("--term-selection"),
    black: cssVar("--ansi-black"),
    red: cssVar("--ansi-red"),
    green: cssVar("--ansi-green"),
    yellow: cssVar("--ansi-yellow"),
    blue: cssVar("--ansi-blue"),
    magenta: cssVar("--ansi-magenta"),
    cyan: cssVar("--ansi-cyan"),
    white: cssVar("--ansi-white"),
    brightBlack: cssVar("--ansi-bright-black"),
    brightRed: cssVar("--ansi-bright-red"),
    brightGreen: cssVar("--ansi-bright-green"),
    brightYellow: cssVar("--ansi-bright-yellow"),
    brightBlue: cssVar("--ansi-bright-blue"),
    brightMagenta: cssVar("--ansi-bright-magenta"),
    brightCyan: cssVar("--ansi-bright-cyan"),
    brightWhite: cssVar("--ansi-bright-white"),
  };
}

export function currentMinContrast() {
  const value = Number.parseFloat(cssVar("--term-min-contrast"));
  return Number.isFinite(value) ? value : 1;
}

export function currentSearchDecorations() {
  return {
    matchBackground: cssVar("--search-match-bg"),
    matchBorder: cssVar("--search-match-border"),
    matchOverviewRuler: cssVar("--search-match-border"),
    activeMatchBackground: cssVar("--search-active-bg"),
    activeMatchBorder: cssVar("--search-active-border"),
    activeMatchColorOverviewRuler: cssVar("--search-active-border"),
  };
}

export function applyTheme(persist) {
  document.documentElement.dataset.theme = theme;
  if (schemeMeta) schemeMeta.content = theme;
  const palette = currentTerminalTheme();
  const contrast = currentMinContrast();
  for (const tab of tabs) {
    for (const pane of tab.panes) {
      if (!pane.term) continue;
      pane.term.options.theme = palette;
      pane.term.options.minimumContrastRatio = contrast;
    }
  }
  if (themeBtn) {
    const light = theme === "light";
    themeBtn.title = light ? "切换主题：当前浅色" : "切换主题：当前深色";
    themeBtn.setAttribute("aria-pressed", light ? "true" : "false");
  }
  window.dispatchEvent(new Event("myttty:theme"));
  if (persist) store.set("myttty.theme", theme);
}

function setTheme(next, persist = true) {
  theme = next === "light" ? "light" : "dark";
  applyTheme(persist);
}

function toggleTheme() {
  setTheme(theme === "light" ? "dark" : "light");
}

if (themeBtn) themeBtn.addEventListener("click", toggleTheme);

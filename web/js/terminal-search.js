import { fontPopover, loginOverlay, promptOverlay, remoteEl, sshOverlay } from "./app-state.js";
import { positionPaneBar } from "./terminal-pane.js";
import { currentSearchDecorations } from "./theme.js";

let searchingPane = null;

export function openPaneSearch(pane) {
  if (searchingPane === pane) return;
  if (searchingPane) closePaneSearch(searchingPane);
  searchingPane = pane;
  pane.bar.classList.add("searching");
  pane.searchBox.hidden = false;
  pane.searchToggle.setAttribute("aria-expanded", "true");
  positionPaneBar(pane);
  pane.searchInput.focus();
  pane.searchInput.select();
  if (pane.searchInput.value) runPaneSearch(pane, false, false);
}

export function closePaneSearch(pane) {
  if (searchingPane === pane) searchingPane = null;
  pane.search.clearDecorations();
  pane.term.clearSelection();
  pane.searchStatus.textContent = "";
  pane.searchBox.hidden = true;
  pane.bar.classList.remove("searching");
  pane.searchToggle.setAttribute("aria-expanded", "false");
  positionPaneBar(pane);
}

export function runPaneSearch(pane, backwards, incremental) {
  const query = pane.searchInput.value;
  if (!query) {
    pane.search.clearDecorations();
    pane.term.clearSelection();
    pane.searchStatus.textContent = "";
    return;
  }
  const options = {
    caseSensitive: false,
    incremental,
    decorations: currentSearchDecorations(),
  };
  const found = backwards
    ? pane.search.findPrevious(query, options)
    : pane.search.findNext(query, options);
  pane.searchStatus.textContent = found ? "" : "无结果";
}

// decorations 在创建时就把颜色定死了；主题切换后重建高亮，并保持当前匹配。
function refreshPaneSearch(pane) {
  const query = pane.searchInput.value;
  if (!query) return;
  const decorations = currentSearchDecorations();
  const match = pane.search._resultTracker._selectedDecoration?.match;
  pane.search._highlightAllMatches(query, {
    caseSensitive: false,
    incremental: false,
    decorations,
  });
  if (!match) return;
  const active = pane.search._decorationManager.createActiveDecoration(match, decorations);
  if (active) pane.search._resultTracker.selectedDecoration = active;
}

window.addEventListener("myttty:theme", () => {
  if (searchingPane) refreshPaneSearch(searchingPane);
});

// 搜索输入框之外的 Esc 也关闭搜索；焦点在终端里时仍然把 Esc 留给 shell/TUI。
document.addEventListener("keydown", (ev) => {
  if (ev.key !== "Escape" || !searchingPane) return;
  if (!sshOverlay.hidden || !promptOverlay.hidden || !loginOverlay.hidden || !fontPopover.hidden || !remoteEl.hidden) return;
  if (searchingPane.tab.el.hidden) return;
  if (ev.target instanceof Element && ev.target.closest(".pane-term")) return;
  ev.preventDefault();
  ev.stopPropagation();
  closePaneSearch(searchingPane);
});

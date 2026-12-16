/// 同步写剪贴板，返回是否真的写成功。不经过异步 Clipboard API，避免
/// 写失败时选区已经被清掉。
export function copyText(text) {
  if (!text) return false;
  const previous = document.activeElement;
  const ta = document.createElement("textarea");
  ta.value = text;
  ta.setAttribute("readonly", "");
  ta.style.position = "fixed";
  ta.style.opacity = "0";
  document.body.appendChild(ta);
  ta.select();
  let ok = false;
  try {
    ok = document.execCommand("copy");
  } catch (_) {}
  ta.remove();
  if (previous instanceof HTMLElement && previous.isConnected) previous.focus();
  return ok;
}

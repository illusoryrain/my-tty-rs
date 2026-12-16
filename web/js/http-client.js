// 浏览器请求的统一超时。fetch 默认会在半开 TCP 上挂很久；
// 终端重连、登录和文件操作都不能无限等。
const DEFAULT_TIMEOUT_MS = 15000;

function requestController(timeoutMs, externalSignal) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), timeoutMs);
  let onAbort = null;
  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort(externalSignal.reason);
    } else {
      onAbort = () => controller.abort(externalSignal.reason);
      externalSignal.addEventListener("abort", onAbort, { once: true });
    }
  }
  return {
    signal: controller.signal,
    done() {
      clearTimeout(timer);
      if (onAbort) externalSignal.removeEventListener("abort", onAbort);
    },
  };
}

export async function fetchWithTimeout(url, options = {}, timeoutMs = DEFAULT_TIMEOUT_MS) {
  const { signal, ...rest } = options;
  const request = requestController(timeoutMs, signal);
  try {
    return await fetch(url, { ...rest, signal: request.signal });
  } finally {
    request.done();
  }
}

/// fetch 只看响应头；要覆盖 body 读取，JSON 解析也必须在超时窗口内完成。
export async function fetchJsonWithTimeout(url, options = {}, timeoutMs = DEFAULT_TIMEOUT_MS) {
  const { signal, ...rest } = options;
  const request = requestController(timeoutMs, signal);
  try {
    const res = await fetch(url, { ...rest, signal: request.signal });
    let data = {};
    try {
      data = await res.json();
    } catch (err) {
      // 响应头已经到了但 body 读超时：必须把超时抛出去，不能伪装成空对象。
      if (request.signal.aborted) throw err;
    }
    return { res, data };
  } finally {
    request.done();
  }
}

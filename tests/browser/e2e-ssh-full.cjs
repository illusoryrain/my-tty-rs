// 远程 SSH 全流程功能测试（opt-in，需要本机 sshd）：
// 首次主机密钥确认 → 远程终端 cwd → 文件树 → 新建/重命名/删除 →
// 上传/下载 → 编辑保存冲突 → 关闭远程标签后文件面板回到本地。
//
// 运行环境变量：BASE、PASSWORD（my-tty 登录密码）、ROOT（my-tty 的 HOME）、
// SSH_PASSWORD（sshtest 的密码，默认 P@ssw0rd123）、SSH_PORT（默认 2223）。
const fs = require("fs");
const os = require("os");
const path = require("path");
const { BASE, launch, login, watchErrors, assert } = require("./test-harness.cjs");

const SSH_PORT = Number(process.env.SSH_PORT || 2223);
const SSH_PASSWORD = process.env.SSH_PASSWORD || "P@ssw0rd123";
const ALIAS = "fulltest";
const remoteDir = "/tmp/mytty-full";

function entry(name) {
  return `#file-list [data-name="${name}"]`;
}

async function waitEntry(page, name) {
  await page.waitForSelector(entry(name), { timeout: 15000 });
}

async function refresh(page) {
  await page.click("#files-refresh");
}

async function waitPath(target, exists, timeout = 10000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    if (fs.existsSync(target) === exists) return;
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  throw new Error(`${target} exists=${exists} timeout`);
}

async function clickAction(page, name, act) {
  // 操作按钮只在行 hover 时 display，且树每秒可能重绘；直接派发点击更稳定。
  await page.evaluate(
    ({ name, act }) => {
      const row = [...document.querySelectorAll("#file-list [data-name]")].find(
        (n) => n.dataset.name === name
      );
      if (!row) throw new Error("missing row " + name);
      const button = row.querySelector(`[data-act="${act}"]`);
      if (!button) throw new Error("missing action " + act);
      button.click();
    },
    { name, act }
  );
}

async function promptValue(page, value) {
  await page.waitForSelector("#prompt-overlay:not([hidden])");
  await page.fill("#prompt-input", value);
  await page.click("#prompt-ok");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });
}

(async () => {
  fs.rmSync(remoteDir, { recursive: true, force: true });
  fs.mkdirSync(path.join(remoteDir, "sub"), { recursive: true });
  fs.writeFileSync(path.join(remoteDir, "hello.txt"), "hello\n");
  fs.writeFileSync(path.join(remoteDir, "sub", "child.txt"), "child\n");
  fs.chmodSync(remoteDir, 0o777);
  fs.chmodSync(path.join(remoteDir, "sub"), 0o777);

  fs.mkdirSync(path.join(process.env.ROOT, ".ssh"), { recursive: true, mode: 0o700 });
  const encryptedKey = "/root/.ssh/test_enc_ed25519";
  const keyHost = fs.existsSync(encryptedKey)
    ? `\nHost keytest\n    HostName 127.0.0.1\n    Port ${SSH_PORT}\n    User sshtest\n    IdentityFile ${encryptedKey}\n`
    : "";
  fs.writeFileSync(path.join(process.env.ROOT, ".ssh", "config"),
    `Host ${ALIAS}\n    HostName 127.0.0.1\n    Port ${SSH_PORT}\n    User sshtest\n` +
      `\nHost rejecttest\n    HostName 127.0.0.1\n    Port ${SSH_PORT}\n    User sshtest\n    HostKeyAlias rejecttest\n` +
      keyHost);
  try {
    fs.unlinkSync(path.join(process.env.ROOT, ".ssh", "known_hosts"));
  } catch (_) {}

  const browser = await launch();
  const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 }, acceptDownloads: true });
  const page = await ctx.newPage();
  const errors = watchErrors(page, {
    allow: (text) => text.includes("status of 409") || text.includes("status of 404"),
  });
  const notFound = [];
  page.on("response", (r) => {
    if (r.status() === 404) notFound.push(r.url());
  });

  await login(page, BASE + "/?debug=1");
  await page.click("#ssh-hosts");
  await page.waitForSelector(".remote-host");
  await page.locator(".remote-host", { hasText: ALIAS }).click();
  await page.waitForSelector("#ssh-connect-form:not([hidden])");
  await page.fill("#ssh-password", SSH_PASSWORD);

  // 1. 首次连接：测试接口不能弹窗，但必须提示去“连接”里确认。
  await page.click("#ssh-test");
  await page.waitForFunction(
    () => document.getElementById("ssh-connect-error").textContent.includes("尚未确认"),
    null,
    { timeout: 20000 }
  );

  // 2. 连接走 WebSocket，弹出指纹确认。
  await page.click("#ssh-connect");
  await page.waitForSelector("#prompt-overlay:not([hidden])", { timeout: 20000 });
  const hostkeyMsg = await page.textContent("#prompt-message");
  assert(hostkeyMsg.includes("SHA256:"), "host key dialog must show fingerprint: " + hostkeyMsg);
  assert(hostkeyMsg.includes("首次连接"), "first-connect message: " + hostkeyMsg);
  assert((await page.textContent("#prompt-title")).includes("主机密钥"), "host key title");
  await page.click("#prompt-ok");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });

  await page.waitForFunction(
    (alias) => {
      const p = window.__myttyDebug?.panes.find((item) => item.remoteTarget === alias);
      return p && p.sessionId && p.status.textContent.includes("已连接");
    },
    ALIAS,
    { timeout: 30000 }
  );
  const knownHosts = fs.readFileSync(path.join(process.env.ROOT, ".ssh", "known_hosts"), "utf8");
  assert(knownHosts.includes(`[127.0.0.1]:${SSH_PORT}`), "known_hosts entry must be written");

  // 3. 远程终端 cd 后，cwd 驱动文件树。
  await page.locator(".tab-workspace:not([hidden]) .pane.active .xterm").first().click();
  await page.keyboard.type(`cd ${remoteDir} && touch term-created.txt && ln -s hello.txt link.txt\n`);
  await page.waitForFunction(
    () => window.__myttyDebug?.panes.some((p) => p.cwd === "tmp/mytty-full"),
    null,
    { timeout: 20000 }
  );
  assert(fs.existsSync(path.join(remoteDir, "term-created.txt")), "terminal command must run remotely");

  if (await page.evaluate(() => document.getElementById("files").hidden)) {
    await page.click("#toggle-files");
  }
  await waitEntry(page, "hello.txt");
  await waitEntry(page, "term-created.txt");
  await waitEntry(page, "sub");
  const crumbs = await page.textContent("#crumb");
  assert(crumbs.replace(/\s+/g, "").includes("/tmp/mytty-full"), "crumbs: " + crumbs);

  // 4. 新建文件 + 编辑器保存。
  await page.click("#files-new-file");
  await promptValue(page, "new-ui.txt");
  await page.waitForFunction(
    () => {
      const el = document.querySelector(".tab-workspace:not([hidden]) .editor-text");
      return el && !el.readOnly;
    },
    null,
    { timeout: 10000 }
  );
  await page.locator(".tab-workspace:not([hidden]) .editor-text").click();
  await page.keyboard.type("created-in-ui\n");
  await page.keyboard.press("Control+S");
  try {
    await page.waitForFunction(
      () => document.querySelector(".editor-state")?.textContent?.includes("已保存"),
      null,
      { timeout: 15000 }
    );
  } catch (e) {
    console.log("SAVE-FAIL state=", JSON.stringify(await page.textContent(".editor-state")),
      "value=", JSON.stringify(await page.inputValue(".editor-text")),
      "fs=", fs.existsSync(path.join(remoteDir, "new-ui.txt")) ? fs.readFileSync(path.join(remoteDir, "new-ui.txt"), "utf8") : "<missing>");
    throw e;
  }
  assert(fs.readFileSync(path.join(remoteDir, "new-ui.txt"), "utf8") === "created-in-ui\n", "new file content");
  await page.click(".tab.active .tab-close");
  await page.waitForSelector(".tab-workspace:not([hidden]) .editor-text", { state: "detached" });

  // 5. 新建目录；UI 会进入新目录，点面包屑回到测试目录。
  await page.click("#files-new-dir");
  await promptValue(page, "ui-dir");
  await waitEntry(page, "ui-dir");
  await page.locator("#crumb button", { hasText: "mytty-full" }).click();
  await page.waitForFunction(() => !document.querySelector("#crumb")?.textContent?.includes("ui-dir"));


  // 6. 重命名。
  await clickAction(page, "new-ui.txt", "rename");
  await page.waitForSelector("#prompt-overlay:not([hidden])");
  assert((await page.inputValue("#prompt-input")) === "new-ui.txt", "rename prompt prefilled");
  await page.fill("#prompt-input", "renamed.txt");
  await page.click("#prompt-ok");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });
  await waitPath(path.join(remoteDir, "renamed.txt"), true);
  await waitPath(path.join(remoteDir, "new-ui.txt"), false);


  // 7. 删除。
  await refresh(page);
  await waitEntry(page, "renamed.txt");
  await clickAction(page, "renamed.txt", "delete");
  await page.waitForSelector("#prompt-overlay:not([hidden])");
  assert((await page.textContent("#prompt-title")).includes("删除"), "delete prompt");
  await page.click("#prompt-ok");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });
  await page.waitForFunction(
    () => !document.querySelector('#file-list [data-name="renamed.txt"]'),
    null,
    { timeout: 10000 }
  );
  await waitPath(path.join(remoteDir, "renamed.txt"), false);
  assert(!fs.existsSync(path.join(remoteDir, "renamed.txt")), "deleted remote file");

  // 8. 上传。
  const localUpload = path.join(os.tmpdir(), `mytty-upload-${process.pid}.txt`);
  fs.writeFileSync(localUpload, "uploaded-content\n");
  await page.setInputFiles("#upload-input", localUpload);
  await page.waitForFunction(
    (name) => [...document.querySelectorAll("#file-list [data-name]")].some((n) => n.dataset.name === name),
    "mytty-upload-" + process.pid + ".txt",
    { timeout: 20000 }
  );
  assert(
    fs.readFileSync(path.join(remoteDir, `mytty-upload-${process.pid}.txt`), "utf8") === "uploaded-content\n",
    "uploaded content"
  );
  fs.rmSync(localUpload, { force: true });

  // 9. 下载远程文件。
  await waitEntry(page, "hello.txt");
  const downloadPromise = page.waitForEvent("download", { timeout: 15000 });
  await clickAction(page, "hello.txt", "download");
  const download = await downloadPromise;
  const downloaded = await download.path();
  assert(fs.readFileSync(downloaded, "utf8") === "hello\n", "downloaded content");

  // 9b. 1 MiB 二进制上传/下载，覆盖分块与窗口推进。
  const big = Buffer.alloc(1024 * 1024);
  for (let i = 0; i < big.length; i += 1) big[i] = (i * 31) & 0xff;
  const bigLocal = path.join(os.tmpdir(), `mytty-big-${process.pid}.bin`);
  fs.writeFileSync(bigLocal, big);
  await page.setInputFiles("#upload-input", bigLocal);
  await waitPath(path.join(remoteDir, `mytty-big-${process.pid}.bin`), true, 30000);
  assert(fs.readFileSync(path.join(remoteDir, `mytty-big-${process.pid}.bin`)).equals(big), "big upload content");
  await refresh(page);
  await waitEntry(page, `mytty-big-${process.pid}.bin`);
  const bigDownloadPromise = page.waitForEvent("download", { timeout: 30000 });
  await clickAction(page, `mytty-big-${process.pid}.bin`, "download");
  const bigDownload = await bigDownloadPromise;
  assert(fs.readFileSync(await bigDownload.path()).equals(big), "big download content");
  fs.rmSync(bigLocal, { force: true });

  // 10. 编辑冲突：外部改文件后保存，必须提示并允许强制覆盖。
  await page.locator(entry("hello.txt")).locator(".name").click();
  await page.waitForFunction(
    () => document.querySelector(".tab-workspace:not([hidden]) .editor-text")?.value === "hello\n",
    null,
    { timeout: 15000 }
  );
  fs.writeFileSync(path.join(remoteDir, "hello.txt"), "external-change\n");
  await page.click(".editor-text");
  await page.keyboard.press("Control+End");
  await page.keyboard.type("local-edit\n");
  await page.keyboard.press("Control+S");
  await page.waitForSelector("#prompt-overlay:not([hidden])", { timeout: 15000 });
  assert((await page.textContent("#prompt-title")).includes("别处被修改"), "conflict prompt");
  await page.click("#prompt-ok");
  await page.waitForFunction(
    () => document.querySelector(".editor-state")?.textContent?.includes("已保存"),
    null,
    { timeout: 15000 }
  );
  assert(
    fs.readFileSync(path.join(remoteDir, "hello.txt"), "utf8") === "hello\nlocal-edit\n",
    "forced save content"
  );
  await page.click(".tab.active .tab-close");
  await page.waitForSelector(".tab-workspace:not([hidden]) .editor-text", { state: "detached" });
  await page.waitForTimeout(500);

  // 11. 远程 chmod。
  const connId = await page.evaluate(() => {
    const pane = window.__myttyDebug.panes.find((p) => p.remoteTarget === "fulltest");
    return pane && pane.sessionId;
  });
  const chmodStatus = await page.evaluate(async (conn) => {
    const url = new URL("/api/ssh/fs/chmod", location.origin);
    url.searchParams.set("conn", conn);
    url.searchParams.set("path", "tmp/mytty-full/hello.txt");
    url.searchParams.set("mode", "600");
    return (await fetch(url, { method: "POST" })).status;
  }, connId);
  assert(chmodStatus === 200, "remote chmod status " + chmodStatus);
  assert((fs.statSync(path.join(remoteDir, "hello.txt")).mode & 0o777) === 0o600, "remote chmod mode");
  fs.chmodSync(path.join(remoteDir, "hello.txt"), 0o644);

  // 12. 反复刷新并改变窗口大小，确认能接回同一个远程会话且不会在
  // detach/reattach 与 resize 命令并发时崩溃。
  for (let i = 0; i < 3; i += 1) {
    await page.setViewportSize({ width: 1440 + i * 20, height: 900 - i * 10 });
    await page.reload();
    await page.waitForFunction(
      () => {
        const pane = window.__myttyDebug?.panes.find((p) => p.remoteTarget === "fulltest");
        return pane && pane.sessionId && pane.status.textContent.includes("已连接");
      },
      null,
      { timeout: 30000 }
    );
    await page.waitForTimeout(300);
  }
  if (await page.evaluate(() => document.getElementById("files").hidden)) {
    await page.click("#toggle-files");
  }
  await waitEntry(page, "hello.txt");
  await waitEntry(page, "ui-dir");
  await waitEntry(page, "link.txt");

  // 13. 删除符号链接不影响目标，删除目录走 RMDIR。
  await clickAction(page, "link.txt", "delete");
  await page.waitForSelector("#prompt-overlay:not([hidden])");
  await page.click("#prompt-ok");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });
  await waitPath(path.join(remoteDir, "link.txt"), false);
  assert(fs.existsSync(path.join(remoteDir, "hello.txt")), "symlink target must survive");
  await clickAction(page, "ui-dir", "delete");
  await page.waitForSelector("#prompt-overlay:not([hidden])");
  await page.click("#prompt-ok");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });
  await waitPath(path.join(remoteDir, "ui-dir"), false);

  // 14. 关闭远程标签后，文件面板回到本地。
  fs.writeFileSync(path.join(process.env.ROOT, "marker-local.txt"), "local\n");
  await page.evaluate(() => {
    const tab = [...document.querySelectorAll(".tab")].find(
      (item) => item.querySelector(".tab-label")?.textContent === "fulltest"
    );
    if (!tab) throw new Error("remote tab not found");
    tab.querySelector(".tab-close").click();
  });
  await page.waitForFunction(
    () => window.__myttyDebug.panes.every((p) => !p.remoteTarget),
    null,
    { timeout: 10000 }
  );
  await page.waitForTimeout(500);
  await refresh(page);
  await page.waitForSelector(entry("marker-local.txt"), { timeout: 15000 });
  const localCrumbs = await page.textContent("#crumb");
  assert(!localCrumbs.includes("mytty-full"), "file panel must leave remote dir: " + localCrumbs);

  // 15. 拒绝主机密钥：取消后不能建出可用的远程会话。
  if (await page.locator("#remote").isHidden()) await page.click("#ssh-hosts");
  await page.locator(".remote-host", { hasText: "rejecttest" }).click();
  await page.waitForSelector("#ssh-connect-form:not([hidden])");
  await page.fill("#ssh-password", SSH_PASSWORD);
  await page.click("#ssh-connect");
  await page.waitForSelector("#prompt-overlay:not([hidden])", { timeout: 20000 });
  await page.click("#prompt-cancel");
  await page.waitForSelector("#prompt-overlay", { state: "hidden" });
  await page.waitForFunction(
    () => {
      const pane = window.__myttyDebug?.panes.find((p) => p.remoteTarget === "rejecttest");
      return pane && !pane.sessionId && !pane.status.textContent.includes("已连接");
    },
    null,
    { timeout: 20000 }
  );
  await page.evaluate(() => {
    const tab = [...document.querySelectorAll(".tab")].find(
      (item) => item.querySelector(".tab-label")?.textContent === "rejecttest"
    );
    if (tab) tab.querySelector(".tab-close").click();
  });

  // 16. 加密私钥：测试接口提示需要口令，连接流程里弹出口令输入并完成认证。
  if (fs.existsSync(encryptedKey)) {
    if (await page.locator("#remote").isHidden()) await page.click("#ssh-hosts");
    await page.locator(".remote-host", { hasText: "keytest" }).click();
    await page.waitForSelector("#ssh-connect-form:not([hidden])");
    await page.check("#ssh-auth-key");
    await page.click("#ssh-test");
    await page.waitForFunction(
      () => document.getElementById("ssh-connect-error").textContent.includes("私钥已加密"),
      null,
      { timeout: 20000 }
    );
    await page.click("#ssh-connect");
    await page.waitForSelector("#prompt-overlay:not([hidden])", { timeout: 20000 });
    assert((await page.inputValue("#prompt-input")) === "", "passphrase starts empty");
    assert((await page.getAttribute("#prompt-input", "type")) === "password", "passphrase input masked");
    await page.fill("#prompt-input", "secret-pass");
    await page.click("#prompt-ok");
    await page.waitForSelector("#prompt-overlay", { state: "hidden" });
    await page.waitForFunction(
      () => {
        const pane = window.__myttyDebug?.panes.find((p) => p.remoteTarget === "keytest");
        return pane && pane.sessionId && pane.status.textContent.includes("已连接");
      },
      null,
      { timeout: 30000 }
    );
    await page.evaluate(() => {
      const tab = [...document.querySelectorAll(".tab")].find(
        (item) => item.querySelector(".tab-label")?.textContent === "keytest"
      );
      if (!tab) throw new Error("keytest tab not found");
      tab.querySelector(".tab-close").click();
    });
    await page.waitForFunction(
      () => window.__myttyDebug.panes.every((p) => !p.remoteTarget),
      null,
      { timeout: 10000 }
    );
  } else {
    console.log("skip encrypted-key phase: " + encryptedKey + " missing");
  }

  assert(
    notFound.every((url) => url.includes("/api/ssh/fs/")),
    "unexpected 404: " + notFound.join(", ")
  );
  assert(errors.length === 0, "page errors: " + JSON.stringify(errors));
  console.log("E2E-SSH-FULL: PASS");
  await browser.close();
})().catch((err) => {
  console.error(err);
  process.exit(1);
});

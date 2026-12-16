// 远程文件面板：连接 127.0.0.1 上的 sshd，确认终端 cwd 驱动文件树、
// 编辑器读写的是远程文件。
const fs = require("fs");
const { BASE, launch, login, watchErrors, assert } = require("./test-harness.cjs");

(async () => {
  // 远程与本地是同一台机器，测试文件两边都可见。
  fs.mkdirSync("/tmp/mytty-ui", { recursive: true });
  fs.chmodSync("/tmp/mytty-ui", 0o777);
  fs.writeFileSync("/tmp/mytty-ui/remote-file.txt", "remote-content\n");
  fs.chmodSync("/tmp/mytty-ui/remote-file.txt", 0o666);

  const browser = await launch();
  const ctx = await browser.newContext({ viewport: { width: 1400, height: 900 } });
  const page = await ctx.newPage();
  const errors = watchErrors(page);

  await login(page, BASE + "/?debug=1");

  await page.click("#ssh-hosts");
  await page.waitForSelector("#remote:not([hidden])");
  await page.click(".remote-host");
  await page.waitForSelector("#ssh-connect-form:not([hidden])");
  await page.fill("#ssh-password", "P@ssw0rd123");
  await page.click("#ssh-connect");
  await page.waitForSelector("#ssh-overlay", { state: "hidden", timeout: 15000 });

  // 首次连接可能要确认主机密钥；已有记录时不会出现。
  if (await page.locator("#prompt-overlay:not([hidden])").count()) {
    await page.click("#prompt-ok");
  }

  await page.waitForFunction(
    () => window.__myttyDebug?.panes.some((p) => p.remoteTarget && p.sessionId),
    null,
    { timeout: 25000 }
  );

  await page.locator(".tab-workspace:not([hidden]) .pane.active .xterm").first().click();
  await page.keyboard.type("cd /tmp/mytty-ui\n");
  await page.waitForFunction(
    () => window.__myttyDebug?.panes.some((p) => p.cwd === "tmp/mytty-ui"),
    null,
    { timeout: 15000 }
  );

  await page.click("#toggle-files");
  await page.waitForTimeout(2000);
  const crumbs = await page.textContent("#crumb").catch(() => "");
  const treeText = await page.textContent("#file-list");
  assert(crumbs.replace(/\s+/g, "").includes("tmp/mytty-ui"), "crumbs: " + crumbs);
  assert(treeText.includes("remote-file.txt"), "tree: " + treeText.slice(0, 300));

  await page.evaluate(() => {
    const entry = [...document.querySelectorAll("#file-list [data-path]")].find(
      (n) => n.getAttribute("data-name") === "remote-file.txt"
    );
    if (!entry) throw new Error("remote entry missing");
    entry.querySelector(".name").click();
  });
  await page.waitForFunction(
    () => document.querySelector(".editor-text")?.value === "remote-content\n",
    null,
    { timeout: 15000 }
  );

  await page.click(".editor-text");
  await page.keyboard.press("Control+End");
  await page.keyboard.type("edited-in-ui\n");
  await page.keyboard.press("Control+S");
  await page.waitForFunction(
    () => document.querySelector(".editor-state")?.textContent?.includes("已保存"),
    null,
    { timeout: 15000 }
  );

  const saved = fs.readFileSync("/tmp/mytty-ui/remote-file.txt", "utf8");
  assert(saved.includes("edited-in-ui"), "saved content: " + JSON.stringify(saved));
  console.log("OK crumbs=", crumbs.trim(), "saved=", JSON.stringify(saved));
  assert(errors.length === 0, "page errors: " + errors.join(" | "));
  await browser.close();
})().catch((err) => {
  console.error(err);
  process.exit(1);
});

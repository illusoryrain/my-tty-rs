// Remote SSH: add a host in the popup, then open the connect popup from the
// sidebar. The host points at 127.0.0.1:1 so ssh fails immediately; this
// checks the add flow, the password requirement, the test button and that a
// failed test never opens a terminal tab.
const fs = require("fs");
const { BASE, launch, login, watchErrors, assert } = require("./test-harness.cjs");

(async () => {
  const browser = await launch();
  const ctx = await browser.newContext({ viewport: { width: 1200, height: 800 } });
  const page = await ctx.newPage();
  const errors = watchErrors(page);

  await login(page, BASE + "/?debug=1");
  assert(await page.locator("#remote").isHidden(), "sidebar must stay closed after login");

  await page.click("#ssh-hosts");
  await page.waitForSelector("#remote:not([hidden])");
  await page.waitForSelector("#remote-empty:not([hidden])");

  await page.click("#remote-add");
  await page.waitForSelector("#ssh-overlay:not([hidden])");
  await page.fill("#ssh-add-host", "127.0.0.1");
  await page.fill("#ssh-add-user", "root");
  await page.fill("#ssh-add-port", "1");
  await page.click("#ssh-add-save");
  await page.waitForSelector(".remote-host");
  const host = await page.locator(".remote-host").textContent();
  assert(host === "127.0.0.1", "host list: " + host);

  const config = fs.readFileSync(process.env.ROOT + "/.ssh/config", "utf8");
  assert(config.includes("Host 127.0.0.1"), config);
  assert(config.includes("HostName 127.0.0.1"), config);
  assert(config.includes("User root"), config);
  assert(config.includes("Port 1"), config);

  // 编辑直接打开现有的文件编辑器，而不是另一套主机编辑接口。
  await page.click("#remote-edit");
  await page.waitForFunction(() => {
    const el = document.querySelector(".tab-workspace:not([hidden]) .editor-text");
    return el && !el.readOnly;
  });
  const editedText = await page.inputValue(".tab-workspace:not([hidden]) .editor-text");
  assert(editedText.includes("Host 127.0.0.1"), editedText);
  await page.click(".tab.active .tab-close");
  await page.waitForSelector(".tab-workspace:not([hidden]) .editor-text", { state: "detached" });

  await page.click(".remote-host");
  await page.waitForSelector("#ssh-connect-form:not([hidden])");
  assert(await page.locator("#ssh-connect").isDisabled(), "connect must be disabled without a password");
  assert(await page.locator("#ssh-test").isDisabled(), "test must be disabled without a password");

  await page.fill("#ssh-password", "wrong");
  assert(!(await page.locator("#ssh-connect").isDisabled()), "connect enabled after password");

  await page.click("#ssh-test");
  await page.waitForFunction(
    () => document.getElementById("ssh-connect-error").textContent.includes("连接失败"),
    null,
    { timeout: 15000 }
  );
  assert((await page.locator(".tab-label").count()) === 1, "failed test must not open a tab");

  await page.click("#ssh-connect");
  await page.waitForTimeout(1000);
  assert((await page.locator(".tab-label").count()) === 1, "failed connect must not open a tab");
  assert(!(await page.locator("#ssh-overlay").isHidden()), "failed connect stays in the popup");
  assert(
    !(await page.evaluate(() => window.__myttyDebug.panes.some((p) => p.remoteTarget))),
    "must not create a remote pane"
  );

  await page.click("#ssh-cancel");
  await page.waitForSelector("#ssh-overlay", { state: "hidden" });

  // 恢复一个已经失效的远程会话；点状态栏应直接打开该主机的密码弹窗，
  // 而不是先把 Remote Explorer 打开。
  await page.evaluate(() => {
    sessionStorage.setItem(
      "myttty.tabs",
      JSON.stringify({
        active: 0,
        tabs: [
          {
            x: 0.5,
            y: 0.5,
            a: 0,
            s: ["00000000000000000000000000000000"],
            r: ["127.0.0.1"],
          },
        ],
      })
    );
  });
  await page.reload();
  await page.waitForFunction(
    () => {
      const pane = window.__myttyDebug.panes.find((item) => item.remoteTarget === "127.0.0.1");
      return pane && pane.status.textContent.includes("远程会话已失效");
    },
    null,
    { timeout: 15000 }
  );
  assert(await page.locator("#remote").isHidden(), "sidebar stays closed on login");
  await page.click(".tab-workspace:not([hidden]) .pane-status");
  await page.waitForSelector("#ssh-overlay:not([hidden])");
  assert(
    (await page.locator("#ssh-title").textContent()) === "连接到 127.0.0.1",
    "expired pane opens the host password popup"
  );
  assert(await page.locator("#remote").isHidden(), "sidebar must stay closed for the password popup");

  // 重连必须复用原来的分屏，不能新开一个 tab。把测试接口 stub 成成功，
  // 这样不用真的连上一台 SSH 服务器也能走到重连分支。
  await page.evaluate(() => {
    const realFetch = window.fetch;
    window.fetch = (input, init) => {
      const url = typeof input === "string" ? input : input.url;
      if (url.startsWith("/api/ssh/test")) {
        return Promise.resolve(
          new Response(JSON.stringify({ ok: true }), {
            status: 200,
            headers: { "Content-Type": "application/json" },
          })
        );
      }
      return realFetch(input, init);
    };
    const pane = window.__myttyDebug.panes.find((item) => item.remoteTarget === "127.0.0.1");
    pane.el.dataset.reused = "1";
  });
  await page.fill("#ssh-password", "wrong");
  await page.click("#ssh-connect");
  await page.waitForSelector("#ssh-overlay", { state: "hidden" });
  await page.waitForFunction(
    () => {
      const pane = window.__myttyDebug.panes.find((item) => item.remoteTarget === "127.0.0.1");
      return pane && !pane.status.textContent.includes("远程会话已失效");
    },
    null,
    { timeout: 15000 }
  );
  assert((await page.locator(".tab-label").count()) === 1, "reconnect must not open a new tab");
  assert(
    await page.evaluate(() => {
      const panes = window.__myttyDebug.panes.filter((item) => item.remoteTarget === "127.0.0.1");
      return panes.length === 1 && panes[0].el.dataset.reused === "1";
    }),
    "reconnect must reuse the original pane"
  );

  await page.click("#ssh-hosts");
  await page.waitForSelector("#remote:not([hidden])");
  await page.click(".remote-delete");
  await page.waitForSelector("#prompt-overlay:not([hidden])");
  await page.click("#prompt-ok");
  await page.waitForSelector("#remote-empty:not([hidden])");
  const deleted = fs.readFileSync(process.env.ROOT + "/.ssh/config", "utf8");
  assert(!deleted.includes("Host 127.0.0.1"), deleted);

  assert(errors.length === 0, "page errors: " + JSON.stringify(errors));
  console.log("ssh-remote: PASS");
  await browser.close();
})().catch((err) => {
  console.error(err);
  process.exit(1);
});

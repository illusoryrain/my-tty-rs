// 主题切换：默认深色、切换浅色、终端同步、刷新后保持。
const { launch, login, waitConnected, watchErrors, assert } = require("./test-harness.cjs");

(async () => {
  const browser = await launch();
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  const errors = watchErrors(page);

  await login(page);

  const theme = () => page.evaluate(() => document.documentElement.dataset.theme);
  const bodyBg = () => page.evaluate(() => getComputedStyle(document.body).backgroundColor);
  const termBg = () => page.evaluate(() => getComputedStyle(document.querySelector(".pane .xterm")).backgroundColor);

  assert((await theme()) === "dark", "default theme is dark");
  assert((await bodyBg()) === "rgb(16, 19, 25)", "dark page background");
  assert((await termBg()) === "rgb(16, 19, 25)", "dark terminal background");

  await page.click("#toggle-theme");
  await page.waitForFunction(() => document.documentElement.dataset.theme === "light");
  assert((await bodyBg()) === "rgb(246, 245, 242)", "light page background");
  assert((await termBg()) === "rgb(251, 250, 248)", "light terminal background");

  await page.reload();
  await waitConnected(page);
  assert((await theme()) === "light", "light theme survives reload");
  assert((await termBg()) === "rgb(251, 250, 248)", "light terminal theme survives reload");

  await page.click("#toggle-theme");
  await page.waitForFunction(() => document.documentElement.dataset.theme === "dark");
  await page.reload();
  await waitConnected(page);
  assert((await theme()) === "dark", "dark theme survives reload");

  assert(errors.length === 0, "console errors: " + errors.join(" | "));
  console.log("theme-toggle: PASS");
  await browser.close();
})().catch((e) => { console.error(e.message || e); process.exit(1); });

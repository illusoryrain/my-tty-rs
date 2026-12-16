// 浏览器回归的公共启动流程：所有用例共用同一套登录、连接等待和错误收集，
// 避免每个文件各写一份固定 sleep，连接慢时过早输入导致随机超时。
const { chromium } = require("playwright");

const BASE = process.env.BASE;
const PASSWORD = process.env.PASSWORD;
const CHROME = process.env.CHROME || undefined;

function assert(condition, message) {
  if (!condition) throw new Error("ASSERT: " + message);
}

function near(a, b, tolerance = 10) {
  return Math.abs(a - b) <= tolerance;
}

function launch() {
  return chromium.launch({ executablePath: CHROME, args: ["--no-sandbox"] });
}

function watchErrors(page, { allow = () => false } = {}) {
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.stack || String(e)));
  page.on("console", (m) => {
    if (m.type() !== "error" || m.text().includes("401")) return;
    if (allow(m.text())) return;
    errors.push(m.text());
  });
  return errors;
}

async function waitConnected(page) {
  await page.waitForSelector(".pane .xterm");
  await page.waitForSelector("#status.ok", { timeout: 15000 });
}

async function login(page, url = BASE + "/") {
  await page.goto(url);
  await page.waitForSelector("#login-overlay:not([hidden])");
  await page.fill("#login-password", PASSWORD);
  await page.click("#login-submit");
  await waitConnected(page);
}

module.exports = {
  BASE,
  assert,
  near,
  launch,
  watchErrors,
  waitConnected,
  login,
};

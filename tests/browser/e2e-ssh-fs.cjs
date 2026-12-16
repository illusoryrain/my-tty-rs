const { chromium } = require("playwright");

const BASE = "http://127.0.0.1:8099";

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage();
  const errors = [];
  page.on("pageerror", (e) => errors.push(String(e)));

  await page.goto(BASE + "/");
  await page.evaluate(async (password) => {
    const res = await fetch("/api/auth/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ password }),
    });
    return res.status;
  }, "testpassword123");

  const hosts = await page.evaluate(async () => (await fetch("/api/ssh/hosts")).json());
  console.log("hosts:", JSON.stringify(hosts));

  const result = await page.evaluate(async () => {
    const wsUrl = `ws://${location.host}/ws?ssh=sshtest-local`;
    const ws = new WebSocket(wsUrl);
    ws.binaryType = "arraybuffer";
    const log = [];
    const session = await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("ready timeout")), 10000);
      ws.onopen = () => ws.send(JSON.stringify({ t: "password", password: "P@ssw0rd123" }));
      ws.onmessage = (ev) => {
        if (typeof ev.data !== "string") return;
        const msg = JSON.parse(ev.data);
        log.push(msg);
        if (msg.t === "ready") {
          clearTimeout(timer);
          resolve(msg.session);
        }
        if (msg.t === "error") {
          clearTimeout(timer);
          reject(new Error(msg.reason));
        }
      };
      ws.onerror = () => reject(new Error("ws error"));
    });

    const list = await (await fetch(`/api/ssh/fs/list?conn=${session}&path=`)).json();
    const read = await (await fetch(`/api/ssh/fs/read?conn=${session}&path=etc/hostname`)).json();
    const write = await fetch(`/api/ssh/fs/write?conn=${session}&path=tmp/mytty-e2e.txt`, {
      method: "PUT",
      headers: { "Content-Type": "text/plain; charset=utf-8" },
      body: "hello-remote\n",
    });
    const writeBody = await write.json();
    const readBack = await (await fetch(`/api/ssh/fs/read?conn=${session}&path=tmp/mytty-e2e.txt`)).json();
    const rename = await (await fetch(`/api/ssh/fs/rename?conn=${session}&from=tmp/mytty-e2e.txt&to=tmp/mytty-e2e-2.txt`, { method: "POST" })).json();
    const del = await (await fetch(`/api/ssh/fs/delete?conn=${session}&path=tmp/mytty-e2e-2.txt`, { method: "DELETE" })).json();

    ws.close();
    return {
      session,
      listOk: Array.isArray(list.entries),
      listCount: list.entries && list.entries.length,
      sample: list.entries && list.entries.slice(0, 5),
      readPath: read.path,
      readSize: read.size,
      writeStatus: write.status,
      writeBody,
      readBack: readBack.content,
      rename,
      del,
      log,
    };
  });

  console.log(JSON.stringify(result, null, 2));
  console.log("page errors:", errors);
  await browser.close();
})();

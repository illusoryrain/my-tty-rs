// SFTP 基准：2 MiB 上传/下载，走 /api/ssh/fs。
const BASE = process.env.BASE;
const MYTTY_PW = process.env.MYTTY_PASSWORD;
const SSH_ALIAS = process.env.SSH_ALIAS;
const SSH_PW = process.env.SSH_PASSWORD;
if (!BASE || !MYTTY_PW || !SSH_ALIAS || !SSH_PW) throw new Error('need BASE, MYTTY_PASSWORD, SSH_ALIAS, SSH_PASSWORD');
const login = await fetch(BASE + '/api/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: MYTTY_PW }) });
const cookie = login.headers.get('set-cookie').split(';')[0];
const { ticket } = await (await fetch(BASE + '/api/auth/ticket', { method: 'POST', headers: { cookie } })).json();
const ws = new WebSocket(`${BASE.replace('http', 'ws')}/ws?ticket=${ticket}&ssh=${encodeURIComponent(SSH_ALIAS)}&offset=0`);
ws.binaryType = 'arraybuffer';
const ready = await new Promise((resolve, reject) => {
  const timer = setTimeout(() => reject(new Error('ready timeout')), 20000);
  ws.onopen = () => ws.send(JSON.stringify({ t: 'password', password: SSH_PW }));
  ws.onmessage = (ev) => {
    if (typeof ev.data !== 'string') return;
    const m = JSON.parse(ev.data);
    if (m.t === 'hostkey') ws.send(JSON.stringify({ t: 'hostkey', accept: true }));
    else if (m.t === 'authprompt') ws.send(JSON.stringify({ t: 'password', password: SSH_PW }));
    else if (m.t === 'ready') { clearTimeout(timer); resolve(m); }
    else if (m.t === 'error') { clearTimeout(timer); reject(new Error(ev.data)); }
  };
  ws.onerror = () => reject(new Error('ws error'));
});
const size = 2 * 1024 * 1024;
const data = Buffer.alloc(size);
for (let i = 0; i < size; i++) data[i] = (i * 31 + 7) & 255;
const rel = `tmp/mytty-bench-${process.pid}-${Date.now()}.bin`;
let start = Date.now();
let r = await fetch(BASE + `/api/ssh/fs/upload?conn=${ready.session}&path=${encodeURIComponent(rel)}`, { method: 'PUT', headers: { cookie, 'content-type': 'application/octet-stream' }, body: data });
const up = Date.now() - start;
if (!r.ok) throw new Error('upload failed');
start = Date.now();
r = await fetch(BASE + `/api/ssh/fs/download?conn=${ready.session}&path=${encodeURIComponent(rel)}`, { headers: { cookie } });
const got = Buffer.from(await r.arrayBuffer());
const down = Date.now() - start;
if (got.length !== data.length || !got.equals(data)) throw new Error('download mismatch');
await fetch(BASE + `/api/ssh/fs/delete?conn=${ready.session}&path=${encodeURIComponent(rel)}`, { method: 'DELETE', headers: { cookie } });
ws.close();
console.log(JSON.stringify({ bytes: size, upload_ms: up, upload_mbps: +(size / 1048576 / (up / 1000)).toFixed(2), download_ms: down, download_mbps: +(size / 1048576 / (down / 1000)).toFixed(2) }));

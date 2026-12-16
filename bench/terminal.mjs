// 终端吞吐基准：BASE / MYTTY_PASSWORD / SSH_ALIAS / SSH_PASSWORD。
const BASE = process.env.BASE;
const MYTTY_PW = process.env.MYTTY_PASSWORD;
const SSH_ALIAS = process.env.SSH_ALIAS;
const SSH_PW = process.env.SSH_PASSWORD;
const MB = 10 * 1024 * 1024;
if (!BASE || !MYTTY_PW || !SSH_ALIAS || !SSH_PW) {
  throw new Error('need BASE, MYTTY_PASSWORD, SSH_ALIAS, SSH_PASSWORD');
}
const login = await fetch(BASE + '/api/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: MYTTY_PW }) });
const cookie = login.headers.get('set-cookie').split(';')[0];
const { ticket } = await (await fetch(BASE + '/api/auth/ticket', { method: 'POST', headers: { cookie } })).json();
const ws = new WebSocket(`${BASE.replace('http', 'ws')}/ws?ticket=${ticket}&ssh=${encodeURIComponent(SSH_ALIAS)}&offset=0`);
ws.binaryType = 'arraybuffer';
let bytes = 0, frames = 0;
const ready = new Promise((resolve, reject) => {
  const timer = setTimeout(() => reject(new Error('ready timeout')), 20000);
  ws.onopen = () => ws.send(JSON.stringify({ t: 'password', password: SSH_PW }));
  ws.onmessage = (ev) => {
    if (typeof ev.data !== 'string') { bytes += ev.data.byteLength; frames++; return; }
    const m = JSON.parse(ev.data);
    if (m.t === 'hostkey') ws.send(JSON.stringify({ t: 'hostkey', accept: true }));
    else if (m.t === 'authprompt') ws.send(JSON.stringify({ t: 'password', password: SSH_PW }));
    else if (m.t === 'ready') { clearTimeout(timer); resolve(m); }
    else if (m.t === 'error') { clearTimeout(timer); reject(new Error(ev.data)); }
  };
  ws.onerror = () => reject(new Error('ws error'));
});
const s = await ready;
ws.send(JSON.stringify({ t: 'resize', cols: 120, rows: 40 }));
await new Promise(r => setTimeout(r, 300));
bytes = 0; frames = 0;
const start = Date.now();
ws.send(new TextEncoder().encode('base64 /dev/zero | head -c ' + MB + '\n'));
const limit = Date.now() + 60000;
while (bytes < MB && Date.now() < limit) await new Promise(r => setTimeout(r, 20));
const sec = (Date.now() - start) / 1000;
console.log(JSON.stringify({ session: s.session, bytes, frames, seconds: +sec.toFixed(3), mbps: +(bytes / 1048576 / sec).toFixed(2) }));
ws.close();
if (bytes < MB) process.exit(1);

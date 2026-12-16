// 真实 sshd 矩阵：密码、主机密钥确认、PTY resize、SFTP、可选 ProxyJump。
const BASE = process.env.BASE;
const MYTTY_PW = process.env.MYTTY_PASSWORD;
const SSH_ALIAS = process.env.SSH_ALIAS;
const SSH_PW = process.env.SSH_PASSWORD;
const SSH_USER = process.env.SSH_USER || 'sshtest';
const JUMP_ALIAS = process.env.SSH_JUMP_ALIAS || '';
const enc = new TextEncoder(), dec = new TextDecoder();
if (!BASE || !MYTTY_PW || !SSH_ALIAS || !SSH_PW) throw new Error('need BASE, MYTTY_PASSWORD, SSH_ALIAS, SSH_PASSWORD');

const login = await fetch(BASE + '/api/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ password: MYTTY_PW }) });
if (!login.ok) throw new Error('login failed');
const cookie = login.headers.get('set-cookie').split(';')[0];
const ticket = async () => (await (await fetch(BASE + '/api/auth/ticket', { method: 'POST', headers: { cookie } })).json()).ticket;

async function connect(alias, password) {
  const t = await ticket();
  const ws = new WebSocket(`${BASE.replace('http', 'ws')}/ws?ticket=${t}&ssh=${encodeURIComponent(alias)}&offset=0`);
  ws.binaryType = 'arraybuffer';
  let text = '', hostkeys = 0;
  const ready = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('ready timeout')), 25000);
    ws.onopen = () => ws.send(JSON.stringify({ t: 'password', password }));
    ws.onmessage = (ev) => {
      if (typeof ev.data !== 'string') { text += dec.decode(new Uint8Array(ev.data)); return; }
      const m = JSON.parse(ev.data);
      if (m.t === 'hostkey') { hostkeys++; ws.send(JSON.stringify({ t: 'hostkey', accept: true })); }
      else if (m.t === 'authprompt') ws.send(JSON.stringify({ t: 'password', password }));
      else if (m.t === 'ready') { clearTimeout(timer); resolve(m); }
      else if (m.t === 'error') { clearTimeout(timer); reject(new Error(m.reason || 'error')); }
    };
    ws.onerror = () => reject(new Error('ws error'));
  });
  return { ws, session: ready.session, hostkeys, text: () => text };
}

async function waitFor(fn, ms = 10000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { if (fn()) return true; await new Promise(r => setTimeout(r, 50)); }
  return false;
}

const c1 = await connect(SSH_ALIAS, SSH_PW);
if (c1.hostkeys !== 1) throw new Error('unknown host key should prompt once');
let r = await fetch(BASE + '/api/ssh/test', { method: 'POST', headers: { 'content-type': 'application/json', cookie }, body: JSON.stringify({ host: SSH_ALIAS, password: 'wrong-password' }) });
let j = await r.json();
if (j.reason !== 'auth_failed') throw new Error('wrong password probe: ' + JSON.stringify(j));
r = await fetch(BASE + '/api/ssh/test', { method: 'POST', headers: { 'content-type': 'application/json', cookie }, body: JSON.stringify({ host: SSH_ALIAS, password: SSH_PW }) });
j = await r.json();
if (j.ok !== true) throw new Error('correct password probe: ' + JSON.stringify(j));
console.log('probe password: PASS');

c1.ws.send(JSON.stringify({ t: 'resize', cols: 120, rows: 40 }));
await new Promise(r => setTimeout(r, 300));
c1.ws.send(enc.encode('stty size; id -un\n'));
if (!await waitFor(() => /\b40\s+120\b/.test(c1.text()) && c1.text().includes(SSH_USER), 10000)) throw new Error('resize/user missing');
console.log('resize/auth: PASS');

const size = 2 * 1024 * 1024;
const data = Buffer.alloc(size);
for (let i = 0; i < size; i++) data[i] = (i * 17 + 3) & 255;
const rel = `tmp/mytty-matrix-${process.pid}-${Date.now()}.bin`;
r = await fetch(BASE + `/api/ssh/fs/upload?conn=${c1.session}&path=${encodeURIComponent(rel)}`, { method: 'PUT', headers: { cookie, 'content-type': 'application/octet-stream' }, body: data });
if (!r.ok) throw new Error('sftp upload failed');
r = await fetch(BASE + `/api/ssh/fs/download?conn=${c1.session}&path=${encodeURIComponent(rel)}`, { headers: { cookie } });
const got = Buffer.from(await r.arrayBuffer());
if (got.length !== data.length || !got.equals(data)) throw new Error('sftp download mismatch');
await fetch(BASE + `/api/ssh/fs/delete?conn=${c1.session}&path=${encodeURIComponent(rel)}`, { method: 'DELETE', headers: { cookie } });
console.log('SFTP 2MiB: PASS');
c1.ws.close();

const c2 = await connect(SSH_ALIAS, SSH_PW);
if (c2.hostkeys !== 0) throw new Error('known host key should not prompt');
c2.ws.close();
console.log('host key persistence: PASS');

if (JUMP_ALIAS) {
  r = await fetch(BASE + '/api/ssh/test', { method: 'POST', headers: { 'content-type': 'application/json', cookie }, body: JSON.stringify({ host: JUMP_ALIAS, password: SSH_PW }) });
  j = await r.json();
  if (j.reason !== 'proxy_jump_untested') throw new Error('proxy jump probe: ' + JSON.stringify(j));
  const cj = await connect(JUMP_ALIAS, SSH_PW);
  cj.ws.send(enc.encode('id -un\n'));
  if (!await waitFor(() => cj.text().includes(SSH_USER), 10000)) throw new Error('proxy jump auth missing');
  cj.ws.close();
  console.log('ProxyJump: PASS');
}

console.log('SSH MATRIX: PASS');

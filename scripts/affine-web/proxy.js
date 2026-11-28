// 录请求的反向代理：转发到一个 AFFiNE 兼容的服务端，记下网页版真实发出的请求，每秒写一次 JSON（键是请求，值是次数）。
// HTTP 记方法和路径（id 换成 :id、:k），GraphQL 记操作名，4xx、5xx 单记一行；
// WebSocket 上解 socket.io 的文字帧，记事件名，`realtime:*` 再记它的 op（0.27.5 起网页版的一套新的请求和订阅）。
//
//   node scripts/affine-web/proxy.js 3011 http://127.0.0.1:3010 requests.json
const http = require('http'), net = require('net'), fs = require('fs');
const [listen, target, out] = [Number(process.argv[2]), new URL(process.argv[3]), process.argv[4]];
const seen = new Map();
const note = k => seen.set(k, (seen.get(k) || 0) + 1);
const dump = () => fs.writeFileSync(out, JSON.stringify(Object.fromEntries([...seen].sort()), null, 1));
setInterval(dump, 1000);
const norm = p => p.replace(/[0-9a-f]{8}-[0-9a-f-]{27}/g, ':id').replace(/\/(docs|blobs\/v1|public-docs)\/[^/?]+/g, '/$1/:k');
const skip = p => /^\/(js|assets|fonts|imgs)\/|\.(css|js|ico|png|woff2?|ttf)$/.test(p);
http.createServer((req, res) => {
  const chunks = [];
  req.on('data', c => chunks.push(c));
  req.on('end', () => {
    const body = Buffer.concat(chunks);
    const u = new URL(req.url, 'http://x');
    if (!skip(u.pathname)) {
      let k = req.method + ' ' + norm(u.pathname);
      if (u.pathname === '/graphql') {
        const ct = req.headers['content-type'] || '';
        let op = u.searchParams.get('op');
        if (!op && ct.includes('json')) { try { op = JSON.parse(body).operationName; } catch {} }
        if (!op && ct.includes('multipart')) { const m = /"operationName"\s*:\s*"([^"]+)"/.exec(body.toString()); op = m && m[1]; }
        if (!op) { const m = /(mutation|query)\s+(\w+)/.exec(body.toString('utf8', 0, 4000)); op = m && m[2]; }
        k += ' ' + (op || '?');
      }
      if (u.pathname.startsWith('/socket.io')) k = req.method + ' /socket.io (' + (u.searchParams.get('transport')) + ')';
      note(k);
    }
    const p = http.request({ host: target.hostname, port: target.port, path: req.url, method: req.method, headers: { ...req.headers, host: target.host } }, r => {
      if (!skip(u.pathname) && r.statusCode >= 400) note(`  -> ${r.statusCode} ${req.method} ${norm(u.pathname)}`);
      res.writeHead(r.statusCode, r.headers); r.pipe(res);
    });
    p.on('error', () => res.destroy());
    p.end(body);
  });
}).on('upgrade', (req, sock, head) => {
  note('UPGRADE ' + new URL(req.url, 'http://x').pathname);
  const up = net.connect(target.port, target.hostname, () => {
    up.write(`${req.method} ${req.url} HTTP/1.1\r\n` + Object.entries(req.headers).map(([k, v]) => `${k}: ${k === 'host' ? target.host : v}`).join('\r\n') + '\r\n\r\n');
    up.write(head);
    tap(sock, 'WS-> '); tap(up, 'WS<- ');
    sock.pipe(up); up.pipe(sock);
  });
  up.on('error', () => sock.destroy()); sock.on('error', () => up.destroy());
}).listen(listen);
// 简单解 WebSocket 帧，只看文字帧里 socket.io 的事件名（42["事件", ...] 或带命名空间、回执号的）。
function tap(stream, dir) {
  let buf = Buffer.alloc(0), handshake = dir === 'WS<- ';
  stream.on('data', d => {
    buf = Buffer.concat([buf, d]);
    if (handshake) { const i = buf.indexOf('\r\n\r\n'); if (i < 0) return; buf = buf.subarray(i + 4); handshake = false; }
    for (;;) {
      if (buf.length < 2) return;
      const op = buf[0] & 15, masked = buf[1] & 128; let len = buf[1] & 127, off = 2;
      if (len === 126) { if (buf.length < 4) return; len = buf.readUInt16BE(2); off = 4; }
      else if (len === 127) { if (buf.length < 10) return; len = Number(buf.readBigUInt64BE(2)); off = 10; }
      const mk = masked ? buf.subarray(off, off + 4) : null; if (masked) off += 4;
      if (buf.length < off + len) return;
      let pl = Buffer.from(buf.subarray(off, off + len)); buf = buf.subarray(off + len);
      if (mk) for (let i = 0; i < pl.length; i++) pl[i] ^= mk[i % 4];
      if (op === 1) { const m = /^4[23]\d*(?:\/[^,]*,)?\d*\["([^"]+)"/.exec(pl.toString('utf8', 0, 200)); if (m) { let k = dir + m[1]; if (m[1].startsWith('realtime:')) { const t = pl.toString('utf8', 0, 400); const n = /"(?:op|method|name|type|event|topic|channel)"\s*:\s*"([^"]+)"/.exec(t) || /^[^\[]*\["[^"]+"\s*,\s*"([^"]+)"/.exec(t); k += ' ' + (n ? n[1] : '?'); } note(k); } else if (/^43/.test(pl.toString('utf8',0,3))) note(dir + '(回执)'); }
    }
  });
}

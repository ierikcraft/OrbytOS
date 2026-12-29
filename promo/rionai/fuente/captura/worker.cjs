// OrbytOS en Node con reloj virtual: cada fotograma dura exactamente 1/60 s.
const { parentPort, workerData: m } = require('worker_threads'); const fs = require('fs'), crypto = require('crypto');
const EI = 4, RE = 1024; let memory = m.memory, tid = m.id || 0; const dec = new TextDecoder();
const clk = new Float64Array(m.clock, 0, 1), sig = new Int32Array(m.clock, 8, 4); // sig0: fotogramas
const u8 = () => new Uint8Array(memory.buffer), str = (p, n) => dec.decode(u8().slice(p, p + n));
const cell = new Int32Array(new SharedArrayBuffer(4)), nap = ms => Atomics.wait(cell, 0, 0, ms);
const kernel = tid === 0; let fb = 0, fd = -1, events = m.script || [], ei = 0, frame = 0, next = 0, base = -1, rec = false, out = null, spins = 0;
const FR = 1000 / 60; let real0 = Date.now(), lastlog = 0, idx = [], offs = [], lastHash = '';
function present() {
  frame++; next += FR; Atomics.store(sig, 0, frame); Atomics.notify(sig, 0);
  if (rec) { const src = Buffer.from(memory.buffer, fb, m.w * m.h * 4); // SharedArrayBuffer: copia
    const c = Buffer.from(src); const h = crypto.createHash('md5').update(c).digest('hex');
    if (h !== lastHash) { const z = require('zlib').deflateRawSync(c, { level: 1 }); fs.writeSync(fd, z); offs.push(z.length); lastHash = h; idx.push(1); } else idx.push(0); }
  if (tid === 0) nap(m.slow || 1); // deja respirar a los otros hilos
}
let q = [];
function due() { while (ei < events.length && clk[0] - base >= events[ei].t) { const e = events[ei++];
  if (e.k === 'rec') { if (e.on) { fd = fs.openSync(m.out + '/' + e.on + '.raw', 'w'); idx = []; offs = []; lastHash = ''; rec = e.on; } else if (rec) { fs.closeSync(fd); fs.writeFileSync(m.out + '/' + rec + '.json', JSON.stringify({ w: m.w, h: m.h, idx, offs })); parentPort.postMessage({ log: 'rec ' + rec + ' ' + idx.length + ' fot, ' + idx.filter(x => x).length + ' distintos' }); rec = false; } }
  else if (e.k === 'shot') { fs.writeFileSync(m.out + '/' + e.n + '.rgba', Buffer.from(Buffer.from(memory.buffer, fb, m.w * m.h * 4))); }
  else if (e.k === 'end') { parentPort.postMessage({ end: 1 }); for (;;) nap(1000); }
  else q.push(e.v); } }
const imp = { orbyt: {
  now_ms: () => { if (kernel) { if (++spins > 400) { clk[0] += 0.05; } } return clk[0]; },
  local_ms: () => m.date + clk[0],
  wait(ms) { spins = 0; if (!kernel) { const t = clk[0] + ms; if (!ms) return nap(0.2); while (clk[0] < t) { const f = Atomics.load(sig, 0); Atomics.wait(sig, 0, f, 20); } return; }
    if (base < 0 && sig[2]) { base = clk[0]; } if (base >= 0) due(); if (q.length) { if (clk[0] >= next) { clk[0] = Math.max(clk[0], next); present(); } return; }
    const t = Math.min(clk[0] + Math.max(ms, 1), Math.max(next, clk[0] + 0.01)); clk[0] = t; if (t >= next - 1e-6) { present(); } },
  input(p, max) { if (!kernel) return 0; const o = new Int32Array(memory.buffer, p, max * EI); let n = 0; while (q.length && n < Math.min(max, 1)) { o.set(q.shift(), n * EI); n++; } return n; },
  log(p, n) { const l = str(p, n); if (l.includes('Desktop ready')) sig[2] = 1; parentPort.postMessage({ log: l }); },
  random(p, n) { u8().set(crypto.randomBytes(n), p); }, disk_sectors: () => 8388608, disk_chunks: () => 0, disk_chunk: () => 0, disk_written() {},
  power() { for (;;) nap(1000); }, thread_id: () => tid, thread_spawn(job, stackTop, id) { parentPort.postMessage({ spawn: { job, stackTop, id } }); return 0; },
  thread_exit() { parentPort.postMessage({ exit: tid }); for (;;) nap(1000); }, net_available: () => 0, net_fetch: () => -1, net_take() {}, net_dns: () => -1,
  demo_answer(qp, qn, o, max) { const s = str(qp, qn), a = m.answers.find(a => s.startsWith(a.q)); if (!a) return 0; const parts = []; for (const [ms, t] of a.p) { const b = Buffer.from(t), h = Buffer.alloc(8); h.writeUInt32LE(Math.round(ms), 0); h.writeUInt32LE(b.length, 4); parts.push(h, b); } const all = Buffer.concat(parts); u8().set(all, o); return all.length; },
  demo_wait(ms) { const f = Atomics.load(sig, 0); Atomics.wait(sig, 0, f, 20); return 0; },
}, env: { memory } };
for (const i of WebAssembly.Module.imports(m.wasm)) if (i.kind === 'function') { const ns = (imp[i.module] ||= {}); if (!(i.name in ns)) ns[i.name] = () => 0; }
const inst = new WebAssembly.Instance(m.wasm, imp);
try { if (kernel) { fb = inst.exports.orbyt_web_prepare(m.w, m.h, 640, 4); parentPort.postMessage({ log: 'fb ' + fb }); inst.exports.orbyt_web_run(); }
else { inst.exports.__stack_pointer.value = m.stackTop; inst.exports.orbyt_web_thread_main(m.job); } } catch (e) { parentPort.postMessage({ log: 'CRASH ' + tid + ' ' + e.stack }); if (kernel) parentPort.postMessage({ end: 1 }); }

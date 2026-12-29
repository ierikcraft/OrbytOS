const { Worker } = require('worker_threads'); const fs = require('fs'), path = require('path');
const S = require(path.resolve(process.argv[2])); const out = path.resolve(process.argv[3] || 'cap/out'); fs.mkdirSync(out, { recursive: true });
const wasm = new WebAssembly.Module(fs.readFileSync(path.join(__dirname, 'orbytos.wasm'))); const memory = new WebAssembly.Memory({ initial: 1024, maximum: 65536, shared: true });
const clock = new SharedArrayBuffer(64); const af = path.join(__dirname, '../aero/answers.json'); const answers = fs.existsSync(af) ? JSON.parse(fs.readFileSync(af)) : [];
const date = Date.UTC(2026, 11, 23, 9, 41, 0) - 20000; const base = { wasm, memory, clock, w: S.w || 1280, h: S.h || 800, date, out, answers, slow: S.slow }; const quiet = process.argv[4] !== 'v';
function go(x) { const w = new Worker(path.join(__dirname, 'worker.cjs'), { workerData: { ...base, ...x } }); w.on('error', e => console.log('ERR', e.message));
  w.on('message', m => { if (m.log && (!quiet || /rec |CRASH|panic|PANIC|ready|DEMO/.test(m.log))) console.log(m.log.trimEnd()); if (m.spawn) go(m.spawn); if (m.exit) w.terminate(); if (m.end) { console.log('fin', ((Date.now() - t0) / 1000).toFixed(1) + 's'); process.exit(0); } }); }
const t0 = Date.now(); go({ id: 0, script: S.events }); setTimeout(() => { console.log('TIEMPO AGOTADO'); process.exit(1); }, (S.limit || 110) * 1000);

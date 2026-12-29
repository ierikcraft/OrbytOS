// Guion de entrada: ratón con movimiento suave, clics, texto y teclas (set 1).
module.exports = function (o = {}) { const ev = []; let t = o.start || 1000, x = o.x ?? 640, y = o.y ?? 760; const FR = 1000 / 60;
  const ease = p => p < .5 ? 4 * p ** 3 : 1 - (-2 * p + 2) ** 3 / 2; const K = {}; 'qwertyuiop'.split('').forEach((c, i) => K[c] = 0x10 + i); 'asdfghjkl'.split('').forEach((c, i) => K[c] = 0x1e + i); 'zxcvbnm'.split('').forEach((c, i) => K[c] = 0x2c + i); '1234567890'.split('').forEach((c, i) => K[c] = 2 + i); K[' '] = 0x39; K['\n'] = 0x1c; K['\b'] = 0x0e; K.esc = 1; K.f12 = 0x58;
  const E = (v, dt = 0) => ev.push({ t: t + dt, k: 'in', v }); const A = { ev, get t() { return t; }, set t(v) { t = v; },
    wait(ms) { t += ms; return A; }, rec(n) { ev.push({ t, k: 'rec', on: n }); return A; }, stop() { ev.push({ t, k: 'rec' }); return A; }, shot(n) { ev.push({ t, k: 'shot', n }); return A; },
    move(nx, ny, ms = 650) { const n = Math.max(1, Math.round(ms / FR)), x0 = x, y0 = y; for (let i = 1; i <= n; i++) { const p = ease(i / n); E([2, Math.round(x0 + (nx - x0) * p), Math.round(y0 + (ny - y0) * p + Math.sin(p * Math.PI) * -Math.min(18, Math.abs(nx - x0) * .04)), 0], i * FR); } t += n * FR; x = nx; y = ny; return A; },
    click(nx, ny, ms) { if (nx !== undefined) A.move(nx, ny, ms); t += 90; E([2, x, y, 1]); t += 80; E([2, x, y, 0]); t += 40; return A; },
    drag(nx, ny, ms = 700) { E([2, x, y, 1]); const n = Math.round(ms / FR), x0 = x, y0 = y; for (let i = 1; i <= n; i++) { const p = ease(i / n); E([2, Math.round(x0 + (nx - x0) * p), Math.round(y0 + (ny - y0) * p), 1], i * FR + 40); } t += n * FR + 80; x = nx; y = ny; E([2, x, y, 0]); return A; },
    wheel(n, ms = 300) { for (let i = 0; i < Math.abs(n); i++) { E([3, Math.sign(n), 0, 0], i * ms / Math.abs(n)); } t += ms; return A; },
    key(c, mods = []) { const M = { ctrl: 0x1d, shift: 0x2a, alt: 0x38 }; mods.forEach(k => E([1, M[k], 0, 0])); t += 10; const s = typeof c === 'number' ? c : K[c]; E([1, s, 0, 0]); t += 25; E([1, s | 0x80, 0, 0]); mods.forEach(k => E([1, M[k] | 0x80, 0, 0])); t += 10; return A; },
    type(s, cps = 22) { let r = 7; for (const c of s) { r = (r * 73 + 19) % 101; E([4, c.codePointAt(0), 0, 0]); t += 1000 / cps * (.5 + r / 100); } return A; },
    end() { ev.push({ t: t + 50, k: 'end' }); return ev.sort((a, b) => a.t - b.t); } }; return A; };

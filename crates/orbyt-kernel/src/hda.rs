//! Intel High Definition Audio (HDA) driver: speakers/headphones and microphone.
//!
//! - Controller: reset, CORB/RIRB command rings (immediate-command fallback).
//! - Codec: walks the audio function group, then routes every connected output pin to a
//!   DAC and one microphone (or line-in) pin to an ADC, powering and unmuting each widget.
//! - Streams: one output and one input stream, 48 kHz 16-bit stereo, running forever over
//!   a cyclic DMA ring. The PIT tick (every 4 ms) refills the output ring from a sample
//!   queue and reads what the microphone captured, so sound keeps flowing while the UI is
//!   busy. Polled, no HDA interrupts. Physical addresses equal virtual ones (identity map).

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::memory::SpinLock;
use crate::{pci, timer};

pub const RATE: u32 = 48_000;
/// 48 kHz, 16 bits, 2 channels.
const FMT: u16 = 0x0011;
const ENTRY_BYTES: usize = 16 * 1024;
const ENTRIES: usize = 8;
/// ~683 ms of audio in each DMA ring.
const RING_BYTES: usize = ENTRY_BYTES * ENTRIES;
/// How far ahead of the play position the output ring is kept filled (~85 ms).
const TARGET_AHEAD: usize = 16 * 1024;
/// Silence put in front of new sound after the queue ran dry (~5 ms).
const LEAD: usize = 1024;
/// Most microphone audio kept by a recording (mono samples, 30 s).
const MIC_MAX: usize = RATE as usize * 30;
const OUT_TAG: u8 = 1;
const IN_TAG: u8 = 2;

static READY: AtomicBool = AtomicBool::new(false);
static MIC_READY: AtomicBool = AtomicBool::new(false);
static VOLUME: AtomicU32 = AtomicU32::new(80);
/// Stereo frames handed to the hardware since start-up.
static PLAYED: AtomicU64 = AtomicU64::new(0);
/// Peak microphone level, 0..=100 (decays).
static MIC_LEVEL: AtomicU32 = AtomicU32::new(0);

struct Ctrl {
    mmio: u64,
    codec: u32,
    corb: *mut u32,
    rirb: *mut u64,
    entries: u16,
    rirb_rp: u16,
    use_corb: bool,
    afg: u8,
    dacs: Vec<u8>,
    out_amps: Vec<(u8, u8)>,
    summary: String,
}
unsafe impl Send for Ctrl {}

struct Stream {
    sd: u64,
    ring: *mut u8,
    last_lpib: usize,
    fill: usize,
    queued: usize,
}
unsafe impl Send for Stream {}

struct Streams {
    out: Option<Stream>,
    inp: Option<Stream>,
}

struct Mic {
    on: bool,
    buf: Vec<i16>,
}

static CTRL: SpinLock<Option<Ctrl>> = SpinLock::new(None);
static STREAMS: SpinLock<Streams> = SpinLock::new(Streams { out: None, inp: None });
/// Interleaved stereo 48 kHz samples waiting for the output ring.
static PENDING: SpinLock<VecDeque<i16>> = SpinLock::new(VecDeque::new());
static MIC: SpinLock<Mic> = SpinLock::new(Mic { on: false, buf: Vec::new() });

// ── MMIO ───────────────────────────────────────────────────────────────────────

fn rd8(a: u64) -> u8 {
    unsafe { core::ptr::read_volatile(a as *const u8) }
}
fn rd16(a: u64) -> u16 {
    unsafe { core::ptr::read_volatile(a as *const u16) }
}
fn rd32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn wr8(a: u64, v: u8) {
    unsafe { core::ptr::write_volatile(a as *mut u8, v) }
}
fn wr16(a: u64, v: u16) {
    unsafe { core::ptr::write_volatile(a as *mut u16, v) }
}
fn wr32(a: u64, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}

/// Spins until `f` is true, at most `limit` polls (counts, not time: callers may hold a
/// lock with interrupts off, when the clock does not advance).
fn wait(limit: u32, mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..limit {
        if f() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn alloc_dma(bytes: usize) -> Option<*mut u8> {
    let layout = Layout::from_size_align(bytes, 4096).ok()?;
    let p = unsafe { alloc_zeroed(layout) };
    if p.is_null() { None } else { Some(p) }
}

// ── Codec commands ─────────────────────────────────────────────────────────────

impl Ctrl {
    /// Sends one verb and returns the codec's answer.
    fn cmd(&mut self, nid: u8, verb: u32, payload: u32) -> Option<u32> {
        let word = (self.codec << 28) | ((nid as u32) << 20) | if verb >= 0x100 {
            (verb << 8) | (payload & 0xFF)
        } else {
            (verb << 16) | (payload & 0xFFFF)
        };
        if self.use_corb {
            let n = self.entries;
            let wp = (rd16(self.mmio + 0x48) & 0xFF).wrapping_add(1) % n;
            unsafe { core::ptr::write_volatile(self.corb.add(wp as usize), word) };
            wr16(self.mmio + 0x48, wp);
            let m = self.mmio;
            let rp = self.rirb_rp;
            if !wait(2_000_000, || rd16(m + 0x58) & 0xFF != rp) {
                return None;
            }
            self.rirb_rp = (self.rirb_rp + 1) % n;
            let r = unsafe { core::ptr::read_volatile(self.rirb.add(self.rirb_rp as usize)) };
            wr8(self.mmio + 0x5D, 0x05); // clear RIRB status
            return Some(r as u32);
        }
        // Immediate command interface.
        let m = self.mmio;
        if !wait(1_000_000, || rd16(m + 0x68) & 1 == 0) {
            return None;
        }
        wr16(m + 0x68, 2); // clear "result valid"
        wr32(m + 0x60, word);
        wr16(m + 0x68, 1);
        if !wait(2_000_000, || rd16(m + 0x68) & 2 != 0) {
            return None;
        }
        let r = rd32(m + 0x64);
        wr16(m + 0x68, 2);
        Some(r)
    }

    fn param(&mut self, nid: u8, p: u32) -> u32 {
        self.cmd(nid, 0xF00, p).unwrap_or(0)
    }

    /// Connection list of a widget (node ids, ranges expanded).
    fn connections(&mut self, nid: u8) -> Vec<u8> {
        let len = self.param(nid, 0x0E);
        let count = (len & 0x7F) as usize;
        let long = len & 0x80 != 0;
        let mut out: Vec<u8> = Vec::new();
        let per = if long { 2 } else { 4 };
        let mut prev: u16 = 0;
        let mut i = 0;
        while i < count {
            let r = self.cmd(nid, 0xF02, i as u32).unwrap_or(0);
            for k in 0..per {
                if i + k >= count {
                    break;
                }
                let e = if long { (r >> (16 * k)) & 0xFFFF } else { (r >> (8 * k)) & 0xFF };
                let range = if long { e & 0x8000 != 0 } else { e & 0x80 != 0 };
                let id = (if long { e & 0x7FFF } else { e & 0x7F }) as u16;
                if range && prev != 0 && id > prev {
                    for x in prev + 1..=id {
                        out.push(x as u8);
                    }
                } else {
                    out.push(id as u8);
                }
                prev = id;
            }
            i += per;
        }
        out
    }
}

#[derive(Clone)]
struct Widget {
    nid: u8,
    ty: u32,
    caps: u32,
    pin_caps: u32,
    config: u32,
    conns: Vec<u8>,
}

/// Depth-first search from `from` along connection lists to a widget accepted by `goal`.
/// Returns the path as (node, index of the connection taken to the next node).
fn find_path(ws: &[Widget], from: u8, goal: &dyn Fn(&Widget) -> bool, depth: u32, seen: &mut Vec<u8>) -> Option<Vec<(u8, usize)>> {
    let w = ws.iter().find(|w| w.nid == from)?;
    if goal(w) {
        return Some(alloc::vec![(from, 0)]);
    }
    if depth == 0 || seen.contains(&from) {
        return None;
    }
    seen.push(from);
    for (i, &c) in w.conns.iter().enumerate() {
        if let Some(mut rest) = find_path(ws, c, goal, depth - 1, seen) {
            rest.insert(0, (from, i));
            return Some(rest);
        }
    }
    None
}

/// Powers, unmutes and selects every node of a path (pin → … → converter).
fn enable_path(c: &mut Ctrl, ws: &[Widget], path: &[(u8, usize)]) {
    for (k, &(nid, idx)) in path.iter().enumerate() {
        let Some(w) = ws.iter().find(|w| w.nid == nid) else { continue };
        c.cmd(nid, 0x705, 0); // power state D0
        let last = k + 1 == path.len();
        // Selector-like nodes (pins, selectors) pick the connection; mixers sum them all.
        if !last && w.conns.len() > 1 && w.ty != 2 {
            c.cmd(nid, 0x701, idx as u32);
        }
        if w.caps & (1 << 2) != 0 {
            // Output amp: unmute at 0 dB (offset step); volume is applied in software.
            let ac = if w.caps & (1 << 3) != 0 { c.param(nid, 0x12) } else { c.param(c.afg, 0x12) };
            let gain = ac & 0x7F; // the step that is 0 dB
            c.cmd(nid, 0x3, 0xB000 | gain);
            c.out_amps.push((nid, gain as u8));
        }
        if w.caps & (1 << 1) != 0 && !last {
            let ac = if w.caps & (1 << 3) != 0 { c.param(nid, 0x0D) } else { c.param(c.afg, 0x0D) };
            // Input amp (mixers: the input being used), unmuted at 0 dB.
            c.cmd(nid, 0x3, 0x7000 | ((idx as u32 & 0xF) << 8) | (ac & 0x7F));
        }
    }
}

// ── Streams ────────────────────────────────────────────────────────────────────

fn setup_stream(mmio: u64, index: u32, tag: u8) -> Option<Stream> {
    let sd = mmio + 0x80 + 0x20 * index as u64;
    wr8(sd, rd8(sd) & !0x02); // stop
    wait(200_000, || rd8(sd) & 0x02 == 0);
    wr8(sd, 0x01); // reset
    wait(200_000, || rd8(sd) & 0x01 != 0);
    wr8(sd, 0x00);
    wait(200_000, || rd8(sd) & 0x01 == 0);
    let ring = alloc_dma(RING_BYTES)?;
    let bdl = alloc_dma(ENTRIES * 16)? as *mut u32;
    for i in 0..ENTRIES {
        let addr = ring as u64 + (i * ENTRY_BYTES) as u64;
        unsafe {
            *bdl.add(i * 4) = addr as u32;
            *bdl.add(i * 4 + 1) = (addr >> 32) as u32;
            *bdl.add(i * 4 + 2) = ENTRY_BYTES as u32;
            *bdl.add(i * 4 + 3) = 0;
        }
    }
    wr32(sd + 0x18, bdl as u64 as u32);
    wr32(sd + 0x1C, (bdl as u64 >> 32) as u32);
    wr32(sd + 0x08, RING_BYTES as u32);
    wr16(sd + 0x0C, (ENTRIES - 1) as u16);
    wr16(sd + 0x12, FMT);
    wr8(sd + 2, (rd8(sd + 2) & 0x0F) | (tag << 4));
    wr8(sd + 3, 0x1C); // clear status bits
    wr8(sd, 0x02); // run
    Some(Stream { sd, ring, last_lpib: 0, fill: 0, queued: 0 })
}

fn lpib(s: &Stream) -> usize {
    rd32(s.sd + 0x04) as usize % RING_BYTES
}

/// Refills the output ring and reads the microphone. Runs on every PIT tick.
fn pump() {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    let mut st = STREAMS.lock();
    if let Some(o) = st.out.as_mut() {
        let pos = lpib(o);
        let consumed = (pos + RING_BYTES - o.last_lpib) % RING_BYTES;
        // What was just played becomes silence, so a late refill never replays it.
        zero_ring(o.ring, o.last_lpib, consumed);
        o.last_lpib = pos;
        PLAYED.fetch_add((consumed / 4) as u64, Ordering::Relaxed);
        o.queued = o.queued.saturating_sub(consumed);
        let mut q = PENDING.lock();
        if !q.is_empty() {
            if o.queued == 0 {
                o.fill = (pos + LEAD) % RING_BYTES;
                o.queued = LEAD;
            }
            let vol = VOLUME.load(Ordering::Relaxed) as i32;
            // Perceptual curve: volume² feels linear.
            let k = vol * vol; // 0..10000
            while o.queued < TARGET_AHEAD {
                let Some(s) = q.pop_front() else { break };
                let v = ((s as i32 * k) / 10_000) as i16;
                unsafe { core::ptr::write_volatile(o.ring.add(o.fill) as *mut i16, v) };
                o.fill = (o.fill + 2) % RING_BYTES;
                o.queued += 2;
            }
        }
    }
    if let Some(i) = st.inp.as_mut() {
        let pos = lpib(i);
        let got = (pos + RING_BYTES - i.last_lpib) % RING_BYTES;
        if got >= 4 {
            let mut peak = 0i32;
            let mut mic = MIC.lock();
            let mut off = i.last_lpib & !3;
            let mut left = got & !3;
            while left > 0 {
                let l = unsafe { core::ptr::read_volatile(i.ring.add(off) as *const i16) } as i32;
                let r = unsafe { core::ptr::read_volatile(i.ring.add(off + 2) as *const i16) } as i32;
                let m = (l + r) / 2;
                peak = peak.max(m.abs());
                if mic.on && mic.buf.len() < mic.buf.capacity() {
                    mic.buf.push(m as i16);
                }
                off = (off + 4) % RING_BYTES;
                left -= 4;
            }
            i.last_lpib = pos;
            let lvl = (peak * 100 / 32768) as u32;
            let prev = MIC_LEVEL.load(Ordering::Relaxed);
            MIC_LEVEL.store(lvl.max(prev.saturating_sub(2)), Ordering::Relaxed);
        }
    }
}

fn zero_ring(ring: *mut u8, start: usize, len: usize) {
    let first = len.min(RING_BYTES - start);
    unsafe {
        core::ptr::write_bytes(ring.add(start), 0, first);
        if len > first {
            core::ptr::write_bytes(ring, 0, len - first);
        }
    }
}

// ── Set-up ─────────────────────────────────────────────────────────────────────

pub fn init() -> bool {
    let Some(dev) = pci::devices().into_iter().find(|d| d.class_code == 0x04 && d.subclass == 0x03) else {
        return false;
    };
    pci::enable_bus_master_mmio(&dev);
    let mmio = pci::read_bar0(&dev) & !0xF;
    if mmio == 0 || !crate::paging::is_mapped(mmio) {
        crate::serial_println!("[HDA] BAR0 {:#x} no está mapeado", mmio);
        return false;
    }
    match setup(mmio) {
        Ok(()) => {
            timer::set_tick_hook(pump);
            self_test();
            true
        }
        Err(e) => {
            crate::serial_println!("[HDA] {}", e);
            false
        }
    }
}

/// Checks that the DMA engines really move: queues 250 ms of silence and watches the
/// output and input positions advance (nothing audible).
fn self_test() {
    let in_before = STREAMS.lock().inp.as_ref().map(lpib);
    let before = played_ms();
    play(&[0i16; 2 * 12_000], RATE, 2);
    timer::sleep_ms(400);
    let moved = played_ms().saturating_sub(before);
    let in_after = STREAMS.lock().inp.as_ref().map(lpib);
    crate::serial_println!(
        "[{}] Audio HDA: salida {} ms reproducidos en 400 ms; micrófono {}",
        if moved > 0 { "OK" } else { "WARN" },
        moved,
        match (in_before, in_after) {
            (Some(a), Some(b)) if a != b => "capturando",
            (Some(_), Some(_)) => "sin datos (¿micro del anfitrión desactivado?)",
            _ => "no disponible",
        }
    );
}

fn setup(mmio: u64) -> Result<(), &'static str> {
    // Controller reset.
    wr32(mmio + 0x08, rd32(mmio + 0x08) & !1);
    if !wait(2_000_000, || rd32(mmio + 0x08) & 1 == 0) {
        return Err("el controlador no entra en reset");
    }
    wr32(mmio + 0x08, rd32(mmio + 0x08) | 1);
    if !wait(2_000_000, || rd32(mmio + 0x08) & 1 != 0) {
        return Err("el controlador no sale del reset");
    }
    // Codecs announce themselves within ~521 µs.
    timer::sleep_ms(8);
    let statests = rd16(mmio + 0x0E);
    if statests == 0 {
        return Err("no hay ningún codec de audio");
    }
    let codec = statests.trailing_zeros();
    let gcap = rd16(mmio + 0x00);
    let iss = ((gcap >> 8) & 0xF) as u32;
    let oss = ((gcap >> 12) & 0xF) as u32;
    if oss == 0 {
        return Err("el controlador no tiene streams de salida");
    }
    wr32(mmio + 0x20, 0); // no interrupts: everything is polled

    let mut c = Ctrl {
        mmio,
        codec,
        corb: core::ptr::null_mut(),
        rirb: core::ptr::null_mut(),
        entries: 2,
        rirb_rp: 0,
        use_corb: false,
        afg: 0,
        dacs: Vec::new(),
        out_amps: Vec::new(),
        summary: String::new(),
    };
    setup_corb_rirb(&mut c);

    // Audio function group.
    let sub = c.param(0, 0x04);
    let (start, count) = (((sub >> 16) & 0xFF) as u8, (sub & 0xFF) as u8);
    let mut afg = 0u8;
    for n in start..start.saturating_add(count) {
        if c.param(n, 0x05) & 0xFF == 0x01 {
            afg = n;
            break;
        }
    }
    if afg == 0 {
        return Err("el codec no tiene grupo de audio");
    }
    c.afg = afg;
    let vendor = c.param(0, 0x00);
    c.cmd(afg, 0x7FF, 0); // function group reset
    timer::sleep_ms(2);
    c.cmd(afg, 0x705, 0);

    let sub = c.param(afg, 0x04);
    let (ws_start, ws_count) = (((sub >> 16) & 0xFF) as u8, (sub & 0xFF) as u8);
    let mut ws: Vec<Widget> = Vec::new();
    for n in ws_start..ws_start.saturating_add(ws_count) {
        let caps = c.param(n, 0x09);
        let ty = (caps >> 20) & 0xF;
        let conns = if caps & (1 << 8) != 0 { c.connections(n) } else { Vec::new() };
        let (pin_caps, config) = if ty == 4 { (c.param(n, 0x0C), c.cmd(n, 0xF1C, 0).unwrap_or(0)) } else { (0, 0) };
        ws.push(Widget { nid: n, ty, caps, pin_caps, config, conns });
    }

    // Outputs: every connected output pin, routed to a DAC.
    let mut pins_out = 0;
    let mut outs: Vec<&Widget> = ws
        .iter()
        .filter(|w| w.ty == 4 && w.pin_caps & (1 << 4) != 0 && (w.config >> 30) != 1 && matches!((w.config >> 20) & 0xF, 0 | 1 | 2))
        .collect();
    // Speakers first, then line out, then headphones.
    outs.sort_by_key(|w| match (w.config >> 20) & 0xF {
        1 => 0,
        0 => 1,
        _ => 2,
    });
    let outs: Vec<Widget> = outs.into_iter().cloned().collect();
    for p in &outs {
        let mut seen = Vec::new();
        if let Some(path) = find_path(&ws, p.nid, &|w: &Widget| w.ty == 0, 6, &mut seen) {
            enable_path(&mut c, &ws, &path);
            let hp = (p.config >> 20) & 0xF == 2 && p.pin_caps & (1 << 3) != 0;
            c.cmd(p.nid, 0x707, if hp { 0xC0 } else { 0x40 });
            if p.pin_caps & (1 << 16) != 0 {
                c.cmd(p.nid, 0x70C, 0x02); // external amplifier on
            }
            let dac = path.last().unwrap().0;
            if !c.dacs.contains(&dac) {
                c.dacs.push(dac);
            }
            pins_out += 1;
        }
    }
    if c.dacs.is_empty() {
        // No pin description (some virtual codecs): drive every DAC anyway.
        for w in ws.iter().filter(|w| w.ty == 0) {
            c.dacs.push(w.nid);
            enable_path(&mut c, &ws, &[(w.nid, 0)]);
        }
    }
    if c.dacs.is_empty() {
        return Err("el codec no tiene convertidores de salida");
    }
    for &d in &c.dacs.clone() {
        c.cmd(d, 0x2, FMT as u32);
        c.cmd(d, 0x706, (OUT_TAG as u32) << 4);
    }

    // Input: one microphone (else line-in) pin, routed from an ADC.
    let mut mic_desc = String::from("sin micrófono");
    if iss > 0 {
        let mut ins: Vec<&Widget> = ws
            .iter()
            .filter(|w| w.ty == 4 && w.pin_caps & (1 << 5) != 0 && (w.config >> 30) != 1 && matches!((w.config >> 20) & 0xF, 0xA | 0x8))
            .collect();
        ins.sort_by_key(|w| if (w.config >> 20) & 0xF == 0xA { 0 } else { 1 });
        let ins: Vec<Widget> = ins.into_iter().cloned().collect();
        let adcs: Vec<u8> = ws.iter().filter(|w| w.ty == 1).map(|w| w.nid).collect();
        'found: for pin in &ins {
            for &adc in &adcs {
                let target = pin.nid;
                let mut seen = Vec::new();
                if let Some(path) = find_path(&ws, adc, &|w: &Widget| w.nid == target, 6, &mut seen) {
                    enable_path(&mut c, &ws, &path);
                    // Pin: input on, mic bias (VRef 80 %) when the pin has it.
                    let vref = if pin.pin_caps & (1 << 12) != 0 { 0x04 } else { 0 };
                    c.cmd(pin.nid, 0x707, 0x20 | vref);
                    c.cmd(adc, 0x2, FMT as u32);
                    c.cmd(adc, 0x706, (IN_TAG as u32) << 4);
                    // ADC input amp (if any) at 0 dB.
                    let aw = ws.iter().find(|w| w.nid == adc).unwrap();
                    if aw.caps & (1 << 1) != 0 {
                        let ac = if aw.caps & (1 << 3) != 0 { c.param(adc, 0x0D) } else { c.param(afg, 0x0D) };
                        c.cmd(adc, 0x3, 0x7000 | ((path[0].1 as u32 & 0xF) << 8) | (ac & 0x7F));
                    }
                    mic_desc = format!("micro pin {:#x} → ADC {:#x}", pin.nid, adc);
                    break 'found;
                }
            }
        }
    }

    c.summary = format!(
        "codec {:04x}:{:04x}, {} salida(s) → DAC {:x?}, {}",
        vendor >> 16,
        vendor & 0xFFFF,
        pins_out,
        c.dacs,
        mic_desc
    );
    crate::serial_println!("[OK] Audio HDA: {}", c.summary);

    let out = setup_stream(mmio, iss, OUT_TAG).ok_or("sin memoria para el stream de salida")?;
    let inp = if iss > 0 && !mic_desc.starts_with("sin") { setup_stream(mmio, 0, IN_TAG) } else { None };
    MIC_READY.store(inp.is_some(), Ordering::Release);
    {
        let mut st = STREAMS.lock();
        st.out = Some(out);
        st.inp = inp;
    }
    *CTRL.lock() = Some(c);
    READY.store(true, Ordering::Release);
    Ok(())
}

fn setup_corb_rirb(c: &mut Ctrl) {
    let m = c.mmio;
    // Stop both DMA engines.
    wr8(m + 0x4C, 0);
    wr8(m + 0x5C, 0);
    wait(200_000, || rd8(m + 0x4C) & 2 == 0 && rd8(m + 0x5C) & 2 == 0);
    let cap = rd8(m + 0x4E);
    let (sel, n) = if cap & 0x40 != 0 {
        (2u8, 256u16)
    } else if cap & 0x20 != 0 {
        (1, 16)
    } else {
        (0, 2)
    };
    let (Some(corb), Some(rirb)) = (alloc_dma(4096), alloc_dma(4096)) else { return };
    wr32(m + 0x40, corb as u64 as u32);
    wr32(m + 0x44, (corb as u64 >> 32) as u32);
    wr8(m + 0x4E, (rd8(m + 0x4E) & !3) | sel);
    // Reset the read pointer.
    wr16(m + 0x4A, 0x8000);
    wait(200_000, || rd16(m + 0x4A) & 0x8000 != 0);
    wr16(m + 0x4A, 0);
    wait(200_000, || rd16(m + 0x4A) & 0x8000 == 0);
    wr16(m + 0x48, 0);
    wr32(m + 0x50, rirb as u64 as u32);
    wr32(m + 0x54, (rirb as u64 >> 32) as u32);
    let rcap = rd8(m + 0x5E);
    let rsel = if rcap & 0x40 != 0 { 2u8 } else if rcap & 0x20 != 0 { 1 } else { 0 };
    wr8(m + 0x5E, (rd8(m + 0x5E) & !3) | rsel);
    wr16(m + 0x58, 0x8000); // reset write pointer
    wr16(m + 0x5A, 1);
    wr8(m + 0x5C, 0x02); // RIRB DMA on
    wr8(m + 0x4C, 0x02); // CORB DMA on
    let ok = wait(200_000, || rd8(m + 0x4C) & 2 != 0 && rd8(m + 0x5C) & 2 != 0);
    c.corb = corb as *mut u32;
    c.rirb = rirb as *mut u64;
    c.entries = n.min(if rsel == 2 { 256 } else if rsel == 1 { 16 } else { 2 });
    c.rirb_rp = 0;
    c.use_corb = ok;
    // Probe: the root node's vendor id must answer; otherwise use immediate commands.
    if ok && c.cmd(0, 0xF00, 0).unwrap_or(0) == 0 {
        c.use_corb = false;
    }
}

// ── Public API ─────────────────────────────────────────────────────────────────

/// True when an HDA controller with a working output path was found.
pub fn present() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn mic_present() -> bool {
    MIC_READY.load(Ordering::Acquire)
}

/// One-line description of the codec and routing, for Settings / logs.
pub fn summary() -> String {
    CTRL.lock().as_ref().map(|c| c.summary.clone()).unwrap_or_else(|| String::from("sin audio HDA"))
}

pub fn set_volume(v: u32) {
    VOLUME.store(v.min(100), Ordering::Relaxed);
}

pub fn volume() -> u32 {
    VOLUME.load(Ordering::Relaxed)
}

/// Queues PCM for playback (any rate, 1 or 2 channels), converted to 48 kHz stereo.
pub fn play(samples: &[i16], rate: u32, channels: u16) {
    if !present() || samples.is_empty() || rate == 0 || channels == 0 {
        return;
    }
    let ch = channels as usize;
    let frames = samples.len() / ch;
    let out_frames = (frames as u64 * RATE as u64 / rate as u64) as usize;
    let mut buf: Vec<i16> = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        // Linear interpolation, 16.16 fixed point.
        let pos = (i as u64 * rate as u64 * 65536) / RATE as u64;
        let a = (pos >> 16) as usize;
        let f = (pos & 0xFFFF) as i32;
        let b = (a + 1).min(frames - 1);
        for c in 0..2 {
            let cc = c.min(ch - 1);
            let s0 = samples[a * ch + cc] as i32;
            let s1 = samples[b * ch + cc] as i32;
            buf.push((s0 + (((s1 - s0) * f) >> 16)) as i16);
        }
    }
    PENDING.lock().extend(buf);
    pump();
}

/// Stops playback: drops everything still queued.
pub fn stop() {
    PENDING.lock().clear();
}

/// Milliseconds of sound still waiting to be played.
pub fn queued_ms() -> u64 {
    let pending = PENDING.lock().len() as u64 / 2;
    let ahead = STREAMS.lock().out.as_ref().map(|o| o.queued as u64 / 4).unwrap_or(0);
    (pending + ahead) * 1000 / RATE as u64
}

/// Milliseconds of sound played since start-up.
pub fn played_ms() -> u64 {
    PLAYED.load(Ordering::Relaxed) * 1000 / RATE as u64
}

/// Plays a sine tone.
pub fn tone(freq: u32, ms: u32) {
    let n = (RATE as u64 * ms as u64 / 1000) as usize;
    let mut buf: Vec<i16> = Vec::with_capacity(n);
    // Sine by rotating a phasor (no libm): fixed-point recurrence, renormalized.
    let w = 2.0 * core::f32::consts::PI * freq as f32 / RATE as f32;
    let (cw, sw) = (cos_approx(w), sin_approx(w));
    let (mut x, mut y) = (1.0f32, 0.0f32);
    let fade = (RATE as usize / 200).min(n / 2).max(1); // 5 ms in/out, no clicks
    for i in 0..n {
        let env = if i < fade { i as f32 / fade as f32 } else if n - i < fade { (n - i) as f32 / fade as f32 } else { 1.0 };
        buf.push((y * 9000.0 * env) as i16);
        let nx = x * cw - y * sw;
        let ny = x * sw + y * cw;
        x = nx;
        y = ny;
        if i % 1024 == 0 {
            let m = 1.5 - 0.5 * (x * x + y * y);
            x *= m;
            y *= m;
        }
    }
    play(&buf, RATE, 1);
}

fn sin_approx(x: f32) -> f32 {
    // Small angles only (w < π/2): Taylor to x^7.
    let x2 = x * x;
    x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)))
}

fn cos_approx(x: f32) -> f32 {
    let x2 = x * x;
    1.0 - x2 / 2.0 * (1.0 - x2 / 12.0 * (1.0 - x2 / 30.0 * (1.0 - x2 / 56.0)))
}

/// Starts recording from the microphone (keeps at most 30 s).
pub fn mic_start() -> bool {
    if !mic_present() {
        return false;
    }
    let mut buf = Vec::new();
    if buf.try_reserve_exact(MIC_MAX).is_err() {
        return false;
    }
    let mut m = MIC.lock();
    m.buf = buf;
    m.on = true;
    true
}

/// Stops recording and returns what was captured (mono, 48 kHz).
pub fn mic_stop() -> Vec<i16> {
    let mut m = MIC.lock();
    m.on = false;
    core::mem::take(&mut m.buf)
}

pub fn mic_recording() -> bool {
    MIC.lock().on
}

/// Current microphone peak level, 0..=100.
pub fn mic_level() -> u32 {
    MIC_LEVEL.load(Ordering::Relaxed)
}

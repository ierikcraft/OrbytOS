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
/// Some controllers (VirtualBox) read a whole entry at once, so entries are short (~11 ms):
/// what is queued must always be longer than one.
const ENTRY_BYTES: usize = 2 * 1024;
const ENTRIES: usize = 64;
/// ~683 ms of audio in each DMA ring.
const RING_BYTES: usize = ENTRY_BYTES * ENTRIES;
/// How far ahead of the play position the output ring is kept filled (~85 ms).
const TARGET_AHEAD: usize = 16 * 1024;
/// Silence put in front of new sound after the queue ran dry (~5 ms).
const LEAD: usize = 1024;
/// The same while programs play through voices (~43 ms): they need to be heard soon.
const VOICE_AHEAD: usize = 8 * 1024;
/// Most microphone audio kept by a recording (mono samples, 30 s).
const MIC_MAX: usize = RATE as usize * 30;
const OUT_TAG: u8 = 1;
const IN_TAG: u8 = 2;

static READY: AtomicBool = AtomicBool::new(false);
/// Sound goes to a USB headset or speakers instead (see `usb::audio`).
static USB_SINK: AtomicBool = AtomicBool::new(false);
/// Or to Bluetooth headphones, before anything else.
static BT_SINK: AtomicBool = AtomicBool::new(false);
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
    /// Headphone sockets that notice a plug, and speakers: (pin, value of its pin control).
    jacks: Vec<u8>,
    speakers: Vec<u8>,
    plugged: bool,
    /// HDMI and DisplayPort sockets.
    displays: Vec<Display>,
    summary: String,
}
unsafe impl Send for Ctrl {}

/// A socket that takes sound to a monitor or television.
struct Display {
    codec: u32,
    pin: u8,
    /// Converters it can be fed from, and their place in its list.
    from: Vec<(u8, usize)>,
    /// The one that feeds it now.
    on: Option<u8>,
}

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
    /// The same sound for the monitors of other cards.
    more: Vec<Stream>,
}

struct Mic {
    on: bool,
    buf: Vec<i16>,
}

static CTRL: SpinLock<Option<Ctrl>> = SpinLock::new(None);
/// Graphics cards with sound of their own.
static CARDS: SpinLock<Vec<Ctrl>> = SpinLock::new(Vec::new());
static STREAMS: SpinLock<Streams> = SpinLock::new(Streams { out: None, inp: None, more: Vec::new() });
/// Interleaved stereo 48 kHz samples waiting for the output ring.
static PENDING: SpinLock<VecDeque<i16>> = SpinLock::new(VecDeque::new());
/// Frame (counted like `PLAYED`) at which the last queued sample of `PENDING` sounds.
static PENDING_END: AtomicU64 = AtomicU64::new(0);

/// A program's own sound, mixed with everybody else's: interleaved stereo at 48 kHz.
struct Voice {
    id: u32,
    q: VecDeque<i16>,
    /// Frame (counted like `PLAYED`) at which its last mixed sample sounds.
    end: u64,
    /// Its program is done with it: it goes once it has nothing left to play.
    closed: bool,
}
static VOICES: SpinLock<Vec<Voice>> = SpinLock::new(Vec::new());
static NEXT_VOICE: AtomicU32 = AtomicU32::new(1);
/// Most sound a voice may have waiting (samples, 2 s).
const VOICE_MAX: usize = RATE as usize * 4;

/// Listeners of the microphone besides the recording: what each has yet to read (at most 1 s).
static TAPS: SpinLock<Vec<(u32, VecDeque<i16>)>> = SpinLock::new(Vec::new());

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

/// The card being prepared reads memory without looking at what the processor still keeps in its
/// cache: what is for it goes in memory without cache.
static BLIND: AtomicBool = AtomicBool::new(false);

/// Makes a card see what the processor writes: each brand has its own switch for it, and with it
/// off there is no sound, or noise.
fn see_memory(d: &pci::PciDevice) {
    let rd = |at: u8| unsafe { pci::read_config(d.bus, d.slot, d.func, at & !3) };
    let byte = |at: u8, off: u32, on: u32| {
        let s = (at as u32 & 3) * 8;
        let v = rd(at) & !(off << s) | on << s;
        unsafe { pci::write_config(d.bus, d.slot, d.func, at & !3, v) };
    };
    // PCI Express: it may not ask for memory in the way that leaves the cache out.
    let mut at = rd(0x34) as u8 & 0xFC;
    for _ in 0..48 {
        if at < 0x40 {
            break;
        }
        let head = rd(at);
        if head & 0xFF == 0x10 && at < 0xF4 {
            // The other half is of notices that go off when written to with ones.
            let v = rd(at + 8) & 0xFFFF & !(1 << 11);
            unsafe { pci::write_config(d.bus, d.slot, d.func, at + 8, v) };
            break;
        }
        at = (head >> 8) as u8 & 0xFC;
    }
    match d.vendor_id {
        0x8086 => byte(0x44, 7, 0),
        // The boards of AMD, before and now.
        0x1022 => byte(0x42, 7, 2),
        0x1002 if matches!(d.device_id, 0x437B | 0x4383) => byte(0x42, 7, 2),
        0x10DE => {
            byte(0x4E, 0x0F, 0x0F);
            byte(0x4D, 1, 1);
            byte(0x4C, 1, 1);
        }
        _ => {}
    }
    // The graphics cards of AMD have none.
    BLIND.store(d.vendor_id == 0x1002 && !matches!(d.device_id, 0x437B | 0x4383), Ordering::Relaxed);
}

fn alloc_dma(bytes: usize) -> Option<*mut u8> {
    let layout = Layout::from_size_align(bytes, 4096).ok()?;
    let p = unsafe { alloc_zeroed(layout) };
    if p.is_null() {
        return None;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if BLIND.load(Ordering::Relaxed) {
        for at in (0..bytes).step_by(64) {
            unsafe { core::arch::x86_64::_mm_clflush(p.add(at)) };
        }
        unsafe { core::arch::x86_64::_mm_mfence() };
        crate::paging::set_uncached(p as u64, bytes as u64);
    }
    Some(p)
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

/// One stereo frame of everything that has sound, heard at frame `end`; `None` if nothing does.
fn mix_frame(q: &mut VecDeque<i16>, voices: &mut [Voice], end: u64) -> Option<[i32; 2]> {
    let mut mix = [0i32; 2];
    let mut any = false;
    if let Some(l) = q.pop_front() {
        mix = [l as i32, q.pop_front().unwrap_or(l) as i32];
        PENDING_END.store(end, Ordering::Relaxed);
        any = true;
    }
    for v in voices.iter_mut() {
        if let Some(l) = v.q.pop_front() {
            mix[0] += l as i32;
            mix[1] += v.q.pop_front().unwrap_or(l) as i32;
            v.end = end;
            any = true;
        }
    }
    any.then_some(mix)
}

/// Sends the sound to a USB device (`true`) or back to the sound card.
pub(crate) fn set_usb_sink(on: bool) {
    USB_SINK.store(on, Ordering::Release);
}

/// `n` more frames sounded on the USB device.
pub(crate) fn usb_played(n: u64) {
    if !BT_SINK.load(Ordering::Relaxed) {
        PLAYED.fetch_add(n, Ordering::Relaxed);
    }
}

/// Sends the sound to Bluetooth headphones (`true`) or back to where it was.
pub(crate) fn set_bt_sink(on: bool) {
    BT_SINK.store(on, Ordering::Release);
}

/// What sounds next in the Bluetooth headphones, `delay` frames from now. They count as played
/// when taken: nobody says when they really are.
pub(crate) fn pull_bt(out: &mut [[i16; 2]], delay: u64) {
    fill(out, delay);
    PLAYED.fetch_add(out.len() as u64, Ordering::Relaxed);
}

/// Fills `out` with what sounds next (silence if nothing), `ahead` frames from now.
pub(crate) fn pull(out: &mut [[i16; 2]], ahead: u64) {
    if BT_SINK.load(Ordering::Relaxed) {
        out.fill([0; 2]);
    } else {
        fill(out, ahead);
    }
}

fn fill(out: &mut [[i16; 2]], ahead: u64) {
    let vol = VOLUME.load(Ordering::Relaxed) as i32;
    let base = PLAYED.load(Ordering::Relaxed) + ahead + 1;
    let mut q = PENDING.lock();
    let mut voices = VOICES.lock();
    for (i, f) in out.iter_mut().enumerate() {
        let m = mix_frame(&mut q, &mut voices, base + i as u64).unwrap_or([0; 2]);
        *f = m.map(|s| (s.clamp(-32768, 32767) * (vol * vol) / 10_000) as i16);
    }
}

/// Speakers off while headphones are plugged in. Called from the UI loop, now and then.
pub fn poll_jacks() {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = timer::uptime_ms();
    if !READY.load(Ordering::Acquire) || now < NEXT.load(Ordering::Relaxed) {
        return;
    }
    NEXT.store(now + 700, Ordering::Relaxed);
    static TURN: AtomicU32 = AtomicU32::new(0);
    if TURN.fetch_add(1, Ordering::Relaxed) % 3 == 0 {
        // A monitor may have come or gone.
        for c in CARDS.lock().iter_mut() {
            c.update_displays();
        }
        if let Some(c) = CTRL.lock().as_mut() {
            c.update_displays();
        }
    }
    let mut g = CTRL.lock();
    let Some(c) = g.as_mut() else { return };
    if c.jacks.is_empty() || c.speakers.is_empty() {
        return;
    }
    let mut plugged = false;
    for j in c.jacks.clone() {
        match c.cmd(j, 0xF09, 0) {
            Some(v) => plugged |= v & (1 << 31) != 0,
            None => {
                c.jacks.clear(); // it does not answer: never wait for it again
                return;
            }
        }
    }
    if plugged != c.plugged {
        c.plugged = plugged;
        for s in c.speakers.clone() {
            c.cmd(s, 0x707, if plugged { 0 } else { 0x40 });
        }
    }
}

/// Refills the output ring and reads the microphone. Runs on every PIT tick.
fn pump() {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    let mut guard = STREAMS.lock();
    let st = &mut *guard;
    if let Some(o) = st.out.as_mut() {
        let pos = lpib(o);
        let consumed = (pos + RING_BYTES - o.last_lpib) % RING_BYTES;
        // What was just played becomes silence, so a late refill never replays it.
        zero_ring(o.ring, o.last_lpib, consumed);
        o.last_lpib = pos;
        let usb = USB_SINK.load(Ordering::Relaxed) || BT_SINK.load(Ordering::Relaxed);
        if !usb {
        PLAYED.fetch_add((consumed / 4) as u64, Ordering::Relaxed);
        }
        o.queued = o.queued.saturating_sub(consumed);
        for m in st.more.iter_mut() {
            let pos = lpib(m);
            let consumed = (pos + RING_BYTES - m.last_lpib) % RING_BYTES;
            zero_ring(m.ring, m.last_lpib, consumed);
            m.last_lpib = pos;
            m.queued = m.queued.saturating_sub(consumed);
            if m.queued == 0 {
                m.fill = (pos + LEAD) % RING_BYTES;
            }
        }
        let mut q = PENDING.lock();
        let mut voices = VOICES.lock();
        if usb {
            // Nothing: `pull` hands it out.
        } else if !q.is_empty() || voices.iter().any(|v| !v.q.is_empty()) {
            if o.queued == 0 {
                o.fill = (pos + LEAD) % RING_BYTES;
                o.queued = LEAD;
            }
            let vol = VOLUME.load(Ordering::Relaxed) as i32;
            // Perceptual curve: volume² feels linear.
            let k = vol * vol; // 0..10000
            let target = if voices.iter().all(|v| v.closed && v.q.is_empty()) { TARGET_AHEAD } else { VOICE_AHEAD };
            let played = PLAYED.load(Ordering::Relaxed);
            while o.queued < target {
                let Some(mix) = mix_frame(&mut q, &mut voices, played + (o.queued / 4) as u64 + 1) else { break };
                // Each card has its own clock: one that falls behind skips a little.
                for m in st.more.iter_mut().filter(|m| m.queued < RING_BYTES / 2) {
                    if m.queued == 0 {
                        m.queued = LEAD;
                    }
                    for s in mix {
                        let v = (s.clamp(-32768, 32767) * k / 10_000) as i16;
                        unsafe { core::ptr::write_volatile(m.ring.add(m.fill) as *mut i16, v) };
                        m.fill = (m.fill + 2) % RING_BYTES;
                        m.queued += 2;
                    }
                }
                for s in mix {
                    let v = (s.clamp(-32768, 32767) * k / 10_000) as i16;
                    unsafe { core::ptr::write_volatile(o.ring.add(o.fill) as *mut i16, v) };
                    o.fill = (o.fill + 2) % RING_BYTES;
                    o.queued += 2;
                }
            }
        }
    }
    if let Some(i) = st.inp.as_mut() {
        let pos = lpib(i);
        let got = (pos + RING_BYTES - i.last_lpib) % RING_BYTES;
        if got >= 4 {
            let mut peak = 0i32;
            let mut mic = MIC.lock();
            let mut taps = TAPS.lock();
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
                for (_, q) in taps.iter_mut() {
                    // Never beyond its room: this runs in the timer interrupt.
                    if q.len() == q.capacity() {
                        q.pop_front();
                    }
                    q.push_back(m as i16);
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
    // A PC usually has several: the board's own, and one in each graphics card that only
    // reaches a monitor. The first codec with speakers or headphones wins, and the monitors
    // sound with it; failing that, one with a monitor connected. Intel boards with
    // a sound processor call themselves "audio device" (04/01), as the old AC'97 did; that one
    // has no memory BAR.
    let cards: Vec<(pci::PciDevice, u64)> = pci::devices()
        .into_iter()
        .filter(|d| d.class_code == 0x04 && (d.subclass == 0x03 || (d.subclass == 0x01 && d.vendor_id == 0x8086)))
        .filter_map(|d| pci::open(&d, 0, 0x4000).map(|m| (d, m)))
        .collect();
    for want in [Want::Speakers, Want::Monitor, Want::Anything] {
        for (n, (d, mmio)) in cards.iter().enumerate() {
            // Skylake and later: the clock of the "misc" block must not be gated in the reset.
            let gating = unsafe { pci::read_config(d.bus, d.slot, d.func, 0x48) };
            let intel = d.vendor_id == 0x8086;
            if intel {
                unsafe { pci::write_config(d.bus, d.slot, d.func, 0x48, gating & !(1 << 6)) };
            }
            see_memory(d);
            let codecs = reset(*mmio);
            let mut done = false;
            for codec in 0..15 {
                if codecs & (1 << codec) == 0 {
                    continue;
                }
                match setup(*mmio, codec, codecs, want) {
                    Ok(()) => {
                        done = true;
                        break;
                    }
                    Err(e) if want == Want::Anything => crate::serial_println!("[HDA] {:04x}:{:04x} codec {}: {}", d.vendor_id, d.device_id, codec, e),
                    Err(_) => {}
                }
            }
            if intel {
                unsafe { pci::write_config(d.bus, d.slot, d.func, 0x48, gating) };
            }
            if done {
                for (_, (d, mmio)) in cards.iter().enumerate().filter(|&(k, _)| k != n) {
                    see_memory(d);
                    let displays = monitor_card(*mmio);
                    crate::serial_println!("[HDA] {:04x}:{:04x}: {} salida(s) HDMI/DisplayPort", d.vendor_id, d.device_id, displays);
                }
                timer::set_tick_hook(pump);
                self_test();
                return true;
            }
        }
    }
    false
}

/// What a codec needs to have to be the main one.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    Speakers,
    Monitor,
    Anything,
}

/// Starts a card that only has sockets for monitors, next to the main one.
fn monitor_card(mmio: u64) -> usize {
    let codecs = reset(mmio);
    let gcap = rd16(mmio);
    if codecs == 0 || gcap >> 12 == 0 {
        return 0;
    }
    wr32(mmio + 0x20, 0);
    let mut c = Ctrl::new(mmio, codecs.trailing_zeros());
    c.find_displays(codecs);
    let n = c.displays.len();
    if n > 0 {
        let Some(s) = setup_stream(mmio, (gcap >> 8 & 0xF) as u32, OUT_TAG) else { return 0 };
        c.update_displays();
        STREAMS.lock().more.push(s);
        CARDS.lock().push(c);
    }
    n
}

impl Ctrl {
    fn new(mmio: u64, codec: u32) -> Ctrl {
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
            jacks: Vec::new(),
            speakers: Vec::new(),
            plugged: false,
            displays: Vec::new(),
            summary: String::new(),
        };
        setup_corb_rirb(&mut c);
        c
    }

    /// The audio function group of the current codec and everything in it.
    fn explore(&mut self, restart: bool) -> Result<(u8, Vec<Widget>), &'static str> {
        let sub = self.param(0, 0x04);
        let (start, count) = (((sub >> 16) & 0xFF) as u8, (sub & 0xFF) as u8);
        let afg = (start..start.saturating_add(count))
            .find(|&n| self.param(n, 0x05) & 0xFF == 0x01)
            .ok_or("el codec no tiene grupo de audio")?;
        if restart {
            self.cmd(afg, 0x7FF, 0); // function group reset
            timer::sleep_ms(2);
        }
        self.cmd(afg, 0x705, 0);

        let sub = self.param(afg, 0x04);
        let (ws_start, ws_count) = (((sub >> 16) & 0xFF) as u8, (sub & 0xFF) as u8);
        let mut ws: Vec<Widget> = Vec::new();
        for n in ws_start..ws_start.saturating_add(ws_count) {
            let caps = self.param(n, 0x09);
            let ty = (caps >> 20) & 0xF;
            let conns = if caps & (1 << 8) != 0 { self.connections(n) } else { Vec::new() };
            let (pin_caps, config) = if ty == 4 { (self.param(n, 0x0C), self.cmd(n, 0xF1C, 0).unwrap_or(0)) } else { (0, 0) };
            ws.push(Widget { nid: n, ty, caps, pin_caps, config, conns });
        }
        Ok((afg, ws))
    }

    /// Notes the sockets for monitors of every codec in `codecs`.
    fn find_displays(&mut self, codecs: u16) {
        let main = self.codec;
        for codec in (0..15).filter(|c| codecs & (1 << c) != 0) {
            self.codec = codec;
            let id = self.param(0, 0);
            if id >> 16 == 0x8086 && (0x2807..0x2820).contains(&(id & 0xFFFF)) {
                intel_display_sound();
                // Since Haswell, all the sockets but one are hidden until asked for.
                for n in [0x08, 0x02] {
                    if self.param(n, 0x09) >> 20 & 0xF == 0xF {
                        let v = self.cmd(n, 0xF81, 0).unwrap_or(0);
                        self.cmd(n, 0x781, v | 1);
                    }
                }
            }
            let Ok((_, ws)) = self.explore(false) else { continue };
            for p in ws.iter().filter(|w| w.ty == 4 && w.pin_caps & (1 << 4) != 0 && w.pin_caps & (1 << 7 | 1 << 24) != 0) {
                let from: Vec<(u8, usize)> = p
                    .conns
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| ws.iter().any(|w| w.nid == **c && w.ty == 0 && w.caps & (1 << 9) != 0))
                    .map(|(i, &c)| (c, i))
                    .collect();
                if from.is_empty() || p.config >> 30 == 1 {
                    continue;
                }
                self.cmd(p.nid, 0x705, 0);
                if p.caps & (1 << 2) != 0 {
                    self.cmd(p.nid, 0x3, 0xB000);
                }
                self.displays.push(Display { codec, pin: p.nid, from, on: None });
            }
        }
        self.codec = main;
    }

    /// Sends the sound to the monitors that are connected. Returns how many there are.
    fn update_displays(&mut self) -> usize {
        let main = self.codec;
        let mut all = core::mem::take(&mut self.displays);
        let mut used: Vec<(u32, u8)> = Vec::new();
        let mut dead = false;
        for d in all.iter_mut() {
            self.codec = d.codec;
            let Some(sense) = self.cmd(d.pin, 0xF09, 0) else {
                dead = true; // never wait for it again
                break;
            };
            if sense & (1 << 31) == 0 {
                if d.on.take().is_some() {
                    self.cmd(d.pin, 0x707, 0);
                }
                continue;
            }
            if d.on.is_none() {
                d.on = d.from.iter().find(|f| !used.contains(&(d.codec, f.0))).map(|&(conv, at)| {
                    self.start_display(d.pin, conv, at);
                    conv
                });
            }
            used.extend(d.on.map(|c| (d.codec, c)));
        }
        self.codec = main;
        if !dead {
            self.displays = all;
        }
        used.len()
    }

    fn start_display(&mut self, pin: u8, conv: u8, at: usize) {
        self.cmd(conv, 0x705, 0);
        self.cmd(pin, 0x701, at as u32);
        self.cmd(conv, 0x2, FMT as u32);
        self.cmd(conv, 0x706, (OUT_TAG as u32) << 4);
        self.cmd(conv, 0x72D, 1); // two channels
        self.cmd(conv, 0x70D, 1); // digital output on
        for slot in 0..8 {
            self.cmd(pin, 0x734, if slot < 2 { slot << 4 | slot } else { 0xF0 | slot });
        }
        // The monitor described itself (ELD): byte 5 tells DisplayPort from HDMI.
        let eld = self.cmd(pin, 0xF2F, 5).unwrap_or(0);
        let port = eld >> 31 != 0 && eld >> 2 & 3 == 1;
        // The note that goes with the sound: "two channels, in front".
        let note: &[u8] = if port {
            &[0x84, 0x1B, 0x44, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        } else {
            &[0x84, 0x01, 0x0A, 0x70, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        };
        self.cmd(pin, 0x732, 0);
        self.cmd(pin, 0x730, 0);
        for &b in note {
            self.cmd(pin, 0x731, b as u32);
        }
        self.cmd(pin, 0x730, 0);
        self.cmd(pin, 0x732, 0xC0);
        self.cmd(pin, 0x707, 0x40);
        crate::serial_println!("[OK] Sonido por {} (salida {:#x})", if port { "DisplayPort" } else { "HDMI" }, pin);
    }
}

/// Intel graphics (Haswell and later) let the sound through only when told to. The firmware
/// lit the screen; this turns on the sound of each output that can carry it.
fn intel_display_sound() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(d) = pci::devices().into_iter().find(|d| d.vendor_id == 0x8086 && d.class_code == 3) else { return };
    let Some(m) = pci::mem_bar(&d, 0).filter(|&m| crate::paging::map_mmio(m + 0x60000, 0x6000)) else { return };
    const PIN_ELD: u64 = 0x650C0;
    let mut v = rd32(m + PIN_ELD);
    if v == u32::MAX {
        return;
    }
    for t in 0..4u64 {
        let ctl = rd32(m + 0x60400 + 0x1000 * t);
        if ctl == u32::MAX || ctl >> 31 == 0 {
            continue;
        }
        match ctl >> 24 & 7 {
            // HDMI and DisplayPort: description valid, output on.
            0 | 2 | 3 => v |= 0b101 << (4 * t),
            1 => crate::serial_println!("[INFO] HDMI: la gráfica lo usa como DVI, que no lleva sonido"),
            _ => {}
        }
    }
    wr32(m + PIN_ELD, v);
    timer::sleep_ms(10);
}

/// Resets the controller; returns a bit for each codec that announced itself.
fn reset(mmio: u64) -> u16 {
    wr32(mmio + 0x08, rd32(mmio + 0x08) & !1);
    if !wait(2_000_000, || rd32(mmio + 0x08) & 1 == 0) {
        return 0;
    }
    timer::sleep_ms(1);
    wr32(mmio + 0x08, rd32(mmio + 0x08) | 1);
    if !wait(2_000_000, || rd32(mmio + 0x08) & 1 != 0) {
        return 0;
    }
    // Codecs announce themselves within ~521 µs.
    timer::sleep_ms(8);
    rd16(mmio + 0x0E) & 0x7FFF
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

/// Starts codec `codec` if it has what is wanted. `codecs`: all those of the card.
fn setup(mmio: u64, codec: u32, codecs: u16, want: Want) -> Result<(), &'static str> {
    let gcap = rd16(mmio + 0x00);
    let iss = ((gcap >> 8) & 0xF) as u32;
    let oss = ((gcap >> 12) & 0xF) as u32;
    if oss == 0 {
        return Err("el controlador no tiene streams de salida");
    }
    wr32(mmio + 0x20, 0); // no interrupts: everything is polled

    let mut c = Ctrl::new(mmio, codec);
    let vendor = c.param(0, 0x00);
    let (afg, ws) = c.explore(true)?;
    c.afg = afg;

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
        if let Some(path) = find_path(&ws, p.nid, &|w: &Widget| w.ty == 0 && w.caps & (1 << 9) == 0, 6, &mut seen) {
            enable_path(&mut c, &ws, &path);
            let hp = (p.config >> 20) & 0xF == 2 && p.pin_caps & (1 << 3) != 0;
            c.cmd(p.nid, 0x707, if hp { 0xC0 } else { 0x40 });
            if p.pin_caps & (1 << 16) != 0 {
                c.cmd(p.nid, 0x70C, 0x02); // external amplifier on
            }
            match (p.config >> 20) & 0xF {
                1 => c.speakers.push(p.nid),
                // Bit 8 of the description: "this socket cannot tell".
                2 if p.pin_caps & (1 << 2) != 0 && p.config & (1 << 8) == 0 => c.jacks.push(p.nid),
                _ => {}
            }
            let dac = path.last().unwrap().0;
            if !c.dacs.contains(&dac) {
                c.dacs.push(dac);
            }
            pins_out += 1;
        }
    }
    if c.dacs.is_empty() && want == Want::Speakers {
        return Err("sin altavoces ni auriculares");
    }
    c.find_displays(codecs);
    let monitors = c.update_displays();
    if c.dacs.is_empty() && want == Want::Monitor && monitors == 0 {
        return Err("sin monitor con sonido");
    }
    if c.dacs.is_empty() && c.displays.is_empty() {
        // No pin description (some virtual codecs): drive every DAC anyway.
        for w in ws.iter().filter(|w| w.ty == 0) {
            c.dacs.push(w.nid);
            enable_path(&mut c, &ws, &[(w.nid, 0)]);
        }
    }
    if c.dacs.is_empty() && c.displays.is_empty() {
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
        "codec {:04x}:{:04x}, {} salida(s) → DAC {:x?}, {} HDMI/DP ({} con monitor), {}",
        vendor >> 16,
        vendor & 0xFFFF,
        pins_out,
        c.dacs,
        c.displays.len(),
        monitors,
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
    READY.load(Ordering::Acquire) || USB_SINK.load(Ordering::Acquire) || BT_SINK.load(Ordering::Acquire)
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
    // Only this queue's own sound: programs may keep the output busy forever.
    let ahead = PENDING_END.load(Ordering::Relaxed).saturating_sub(PLAYED.load(Ordering::Relaxed));
    (pending + ahead) * 1000 / RATE as u64
}

/// A new voice for a program's sound; 0 without a sound card.
pub fn voice_open() -> u32 {
    if !present() {
        return 0;
    }
    let id = NEXT_VOICE.fetch_add(1, Ordering::Relaxed);
    sweep_voices();
    VOICES.lock().push(Voice { id, q: VecDeque::with_capacity(RATE as usize / 4), end: 0, closed: false });
    id
}

/// Frees the voices that were closed and have played everything.
fn sweep_voices() {
    loop {
        let gone = {
            let mut v = VOICES.lock();
            v.iter().position(|v| v.closed && v.q.is_empty()).map(|i| v.swap_remove(i))
        };
        if gone.is_none() {
            return;
        }
    }
}

/// Ends a voice; what it already has still sounds.
pub fn voice_close(id: u32) {
    if let Some(v) = VOICES.lock().iter_mut().find(|v| v.id == id) {
        v.closed = true;
    }
    sweep_voices();
}

/// Adds stereo 48 kHz samples to a voice.
pub fn voice_write(id: u32, samples: &[i16]) {
    if let Some(v) = VOICES.lock().iter_mut().find(|v| v.id == id) {
        let room = VOICE_MAX.saturating_sub(v.q.len()) & !1;
        v.q.extend(&samples[..samples.len().min(room) & !1]);
    }
}

/// Frames of a voice not yet mixed.
pub fn voice_queued(id: u32) -> u64 {
    VOICES.lock().iter().find(|v| v.id == id).map_or(0, |v| v.q.len() as u64 / 2)
}

/// Frames until a voice's last sample has sounded.
pub fn voice_delay(id: u32) -> u64 {
    let played = PLAYED.load(Ordering::Relaxed);
    VOICES.lock().iter().find(|v| v.id == id).map_or(0, |v| v.q.len() as u64 / 2 + v.end.saturating_sub(played))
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

/// A listener of its own for the microphone, live (mono, 48 kHz), next to any others.
pub fn mic_open() -> Option<u32> {
    if !mic_present() {
        return None;
    }
    let id = NEXT_VOICE.fetch_add(1, Ordering::Relaxed);
    let mut q = VecDeque::new();
    q.try_reserve_exact(RATE as usize).ok()?;
    TAPS.lock().push((id, q));
    Some(id)
}

/// Takes what the listener has not read yet.
pub fn mic_read(id: u32, out: &mut Vec<i16>) {
    out.reserve(RATE as usize);
    if let Some(t) = TAPS.lock().iter_mut().find(|t| t.0 == id) {
        out.extend(t.1.drain(..));
    }
}

pub fn mic_close(id: u32) {
    let gone = {
        let mut t = TAPS.lock();
        t.iter().position(|t| t.0 == id).map(|i| t.swap_remove(i))
    };
    drop(gone);
}

pub fn mic_recording() -> bool {
    MIC.lock().on
}

/// Current microphone peak level, 0..=100.
pub fn mic_level() -> u32 {
    MIC_LEVEL.load(Ordering::Relaxed)
}

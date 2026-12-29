//! Soli's sound card: the ALSA device files Linux programs (and Wine) play through.
//!
//! `/dev/snd/controlC0` describes the card and `/dev/snd/pcmC0D0p` plays: every open is a
//! stream of its own, with a ring that is read by `mmap` or filled by `writei`. The samples
//! are converted to 48 kHz stereo here and handed to a voice of OrbytOS's mixer, which plays
//! all programs together. `/dev/snd/pcmC0D0c` records from the microphone (MicroKit): every
//! open listens on its own, if the user lets programs use the microphone.

use super::*;
use orbyt_kernel::hda;

const ENXIO: i64 = 6;
const EBADFD: i64 = 77;

// Stream states of the ALSA interface.
const OPEN: i32 = 0;
const SETUP: i32 = 1;
const PREPARED: i32 = 2;
const RUNNING: i32 = 3;
const XRUN: i32 = 4;
const DRAINING: i32 = 5;
const PAUSED: i32 = 6;

const S16: u32 = 2;
const S32: u32 = 10;
const FLOAT: u32 = 14;

/// Sound kept waiting for the mixer, in its frames (20 to 100 ms: a program with a large
/// buffer does not mind the delay, and then a busy thread of it cannot cut the sound), and
/// how little left to be heard means that the program was late (5 ms).
const AHEAD: u64 = 960;
const AHEAD_MAX: u64 = 4800;
const DRY: u64 = 240;

pub(crate) struct Pcm {
    voice: u32,
    pub(crate) nonblock: bool,
    state: i32,
    fmt: u32,
    ch: u32,
    rate: u32,
    /// Bytes of a frame; frames of a period and of the ring.
    frame: u64,
    period: u64,
    buffer: u64,
    /// The positions wrap here (a multiple of `buffer`).
    boundary: u64,
    /// Frames the program wrote, and frames taken from the ring.
    appl: u64,
    hw: u64,
    avail_min: u64,
    start: u64,
    stop: u64,
    /// Frames of an unfinished blocking `writei`.
    done: u64,
    /// The ring's bytes, as an unnamed file: that is what `mmap` maps.
    ring: Option<Rc<RefCell<Handle>>>,
    /// Resampling: position between two input frames (16.16) and the last input frame.
    pos: u64,
    last: [i32; 2],
    trigger: u64,
    /// A recording stream, its listener, and the samples (48 kHz) it has taken so far.
    rec: bool,
    tap: Option<u32>,
    heard: u64,
}

/// Test builds: a tone instead of the microphone.
const TONE: bool = option_env!("ORBYT_TK_FAKEMIC").is_some();

/// An open `/dev/snd/pcmC0D0p`; closing it ends its voice.
pub(crate) struct PcmFd(pub(crate) Rc<RefCell<Pcm>>);

static mut LIST: Vec<Rc<RefCell<Pcm>>> = Vec::new();

fn list() -> &'static mut Vec<Rc<RefCell<Pcm>>> {
    unsafe { &mut *core::ptr::addr_of_mut!(LIST) }
}

impl Drop for PcmFd {
    fn drop(&mut self) {
        list().retain(|p| !Rc::ptr_eq(p, &self.0));
        close(&self.0.borrow());
    }
}

/// A new session (or the end of one): nothing plays.
pub(crate) fn reset() {
    for p in core::mem::take(list()) {
        close(&p.borrow());
    }
}

fn close(p: &Pcm) {
    match p.tap {
        Some(t) => hda::mic_close(t),
        None if !p.rec => hda::voice_close(p.voice),
        None => {}
    }
}

fn can_record() -> bool {
    (TONE || hda::mic_present()) && kits::allowed(kits::Kit::Mic)
}

pub(crate) fn is_device(lp: &str) -> bool {
    hda::present() && (matches!(lp, "/dev/snd/controlC0" | "/dev/snd/pcmC0D0p") || (lp == "/dev/snd/pcmC0D0c" && can_record()))
}

pub(crate) fn is_dir(lp: &str) -> bool {
    hda::present() && lp == "/dev/snd"
}

pub(crate) fn open(lp: &str, nonblock: bool) -> Option<Handle> {
    if !is_device(lp) {
        return None;
    }
    if lp.ends_with("controlC0") {
        return Some(Handle::SndCtl);
    }
    let rec = lp.ends_with('c');
    let p = Rc::new(RefCell::new(Pcm {
        voice: if rec { 0 } else { hda::voice_open() },
        rec,
        tap: None,
        heard: 0,
        nonblock,
        state: OPEN,
        fmt: S16,
        ch: 2,
        rate: 48_000,
        frame: 4,
        period: 0,
        buffer: 0,
        boundary: 1,
        appl: 0,
        hw: 0,
        avail_min: 1,
        start: 1,
        stop: u64::MAX,
        done: 0,
        ring: None,
        pos: 0,
        last: [0; 2],
        trigger: 0,
    }));
    list().push(p.clone());
    Some(Handle::Pcm(PcmFd(p)))
}

/// Without a configuration file ALSA's default device wants its own mixer, which needs parts
/// of a real card; OrbytOS mixes, so the default is the card itself.
pub(crate) fn configure() {
    if hda::present() && fs::exists(&host_path("/usr/share/alsa/alsa.conf")) && !fs::exists(&host_path("/etc/asound.conf")) {
        let _ = fs::write_file(
            &host_path("/etc/asound.conf"),
            b"# Soli: OrbytOS mixes the sound of every program.\npcm.!default {\n  type plug\n  slave.pcm {\n    type hw\n    card 0\n  }\n}\nctl.!default {\n  type hw\n  card 0\n}\n",
        );
    }
}

impl Pcm {
    /// Frames waiting in the ring; negative when playback ran past the program.
    fn queued(&self) -> i64 {
        let d = (self.appl + self.boundary - self.hw) % self.boundary;
        if d > self.boundary / 2 {
            d as i64 - self.boundary as i64
        } else {
            d as i64
        }
    }

    fn avail(&self) -> u64 {
        if self.rec {
            // Recorded and not read yet.
            return (-self.queued()).clamp(0, self.buffer as i64) as u64;
        }
        (self.buffer as i64 - self.queued()).max(0) as u64
    }

    fn step(&self, at: u64, n: u64) -> u64 {
        (at + n) % self.boundary
    }

    /// Frames between what the program wrote and what is heard.
    fn delay(&self) -> i64 {
        if self.rec {
            return self.avail() as i64;
        }
        self.queued() + (hda::voice_delay(self.voice) * self.rate as u64 / hda::RATE as u64) as i64
    }

    /// Runs `f` on the ring's bytes (its shared memory once it is mapped).
    fn with_ring<R>(&self, f: impl FnOnce(&mut [u8]) -> R) -> Option<R> {
        let r = self.ring.as_ref()?;
        if let Some(b) = shared_block(r) {
            let s = unsafe { core::slice::from_raw_parts_mut(b.as_ptr() as *mut u8, b.len()) };
            return Some(f(s));
        }
        match &mut *r.borrow_mut() {
            Handle::File(o) => Some(f(&mut o.data)),
            _ => None,
        }
    }

    /// Takes `n` frames from the ring to the mixer.
    fn play(&mut self, n: u64) {
        let (from, buffer, frame, fmt, ch) = (self.hw % self.buffer, self.buffer, self.frame as usize, self.fmt, self.ch as usize);
        let mut input: Vec<[i32; 2]> = Vec::with_capacity(n as usize);
        self.with_ring(|b| {
            for i in 0..n {
                let at = ((from + i) % buffer) as usize * frame;
                let mut v = [0i32; 2];
                for c in 0..2 {
                    let k = at + c.min(ch - 1) * frame / ch;
                    v[c] = match fmt {
                        S16 => b.get(k..k + 2).map_or(0, |s| i16::from_le_bytes([s[0], s[1]]) as i32),
                        S32 => b.get(k..k + 4).map_or(0, |s| i32::from_le_bytes(s.try_into().unwrap()) >> 16),
                        _ => b.get(k..k + 4).map_or(0, |s| (f32::from_le_bytes(s.try_into().unwrap()).clamp(-1.0, 1.0) * 32767.0) as i32),
                    };
                }
                input.push(v);
            }
        });
        self.resample(&input);
        self.hw = self.step(self.hw, n);
    }

    fn silence(&mut self, n: u64) {
        let zeros = vec![[0i32; 2]; n as usize];
        self.resample(&zeros);
        self.hw = self.step(self.hw, n);
    }

    fn resample(&mut self, input: &[[i32; 2]]) {
        let mut out: Vec<i16> = Vec::with_capacity((input.len() as u64 * hda::RATE as u64 / self.rate as u64 + 2) as usize * 2);
        if self.rate == hda::RATE {
            for v in input {
                out.extend_from_slice(&[v[0] as i16, v[1] as i16]);
            }
        } else {
            let inc = ((self.rate as u64) << 16) / hda::RATE as u64;
            for v in input {
                while self.pos < 1 << 16 {
                    let f = self.pos as i64;
                    for c in 0..2 {
                        out.push((self.last[c] as i64 + (((v[c] - self.last[c]) as i64 * f) >> 16)) as i16);
                    }
                    self.pos += inc;
                }
                self.pos -= 1 << 16;
                self.last = *v;
            }
        }
        hda::voice_write(self.voice, &out);
    }

    /// Puts what the microphone heard in the ring.
    fn record(&mut self) -> bool {
        if self.state != RUNNING || self.buffer == 0 {
            return false;
        }
        let now = (timer::uptime_ms() - self.trigger) * 48;
        let mut new: Vec<i16> = Vec::new();
        if TONE {
            // 440 Hz, a third of the loudest.
            const STEP: u64 = 440 * 1024 / 480;
            for i in self.heard..now {
                let x = ((i * STEP / 100) % 1024) as i64 - 512;
                new.push((x * (512 - x.abs()) * 10_000 / 65_536) as i16);
            }
        } else if let Some(t) = self.tap {
            hda::mic_read(t, &mut new);
        }
        if !kits::allowed(kits::Kit::Mic) {
            new.fill(0);
        }
        // A microphone that gives nothing (none plugged in, or taken away) is silence.
        let missing = now.saturating_sub(self.heard + new.len() as u64);
        if missing > 9600 {
            new.resize(new.len() + missing.min(48_000) as usize, 0);
            self.heard = now - new.len() as u64;
        }
        self.heard += new.len() as u64;
        if new.is_empty() {
            return false;
        }
        let inc = ((self.rate as u64) << 16) / hda::RATE as u64;
        let mut out: Vec<i32> = Vec::with_capacity((new.len() as u64 * self.rate as u64 / hda::RATE as u64 + 2) as usize);
        let step = (1u64 << 32) / inc;
        for v in new {
            let v = v as i32;
            // `pos`: how far between the last sample and this one the next frame is.
            while self.pos < 1 << 16 {
                out.push(self.last[0] + (((v - self.last[0]) as i64 * self.pos as i64) >> 16) as i32);
                self.pos += step;
            }
            self.pos -= 1 << 16;
            self.last[0] = v;
        }
        let (at, buffer, frame, fmt, ch) = (self.hw % self.buffer, self.buffer, self.frame as usize, self.fmt, self.ch as usize);
        self.with_ring(|b| {
            for (i, v) in out.iter().enumerate() {
                let to = ((at + i as u64) % buffer) as usize * frame;
                for c in 0..ch {
                    let k = to + c * frame / ch;
                    match fmt {
                        S16 => b[k..k + 2].copy_from_slice(&(*v as i16).to_le_bytes()),
                        S32 => b[k..k + 4].copy_from_slice(&(*v << 16).to_le_bytes()),
                        _ => b[k..k + 4].copy_from_slice(&(*v as f32 / 32768.0).to_le_bytes()),
                    }
                }
            }
        });
        let n = out.len() as u64;
        let full = self.avail() + n;
        self.hw = self.step(self.hw, n);
        if full > self.buffer || full >= self.stop {
            self.state = XRUN;
            self.quiet();
        }
        true
    }

    pub(crate) fn is_mic(&self) -> bool {
        self.rec
    }

    /// Stops listening.
    fn quiet(&mut self) {
        if let Some(t) = self.tap.take() {
            hda::mic_close(t);
        }
    }

    /// Hands recorded frames over. Returns how many.
    fn take(&mut self, out: &mut [u8]) -> u64 {
        let n = self.avail().min(out.len() as u64 / self.frame);
        let (at, buffer, frame) = (self.appl % self.buffer, self.buffer, self.frame as usize);
        self.with_ring(|b| {
            for i in 0..n {
                let from = ((at + i) % buffer) as usize * frame;
                let to = i as usize * frame;
                if let Some(s) = b.get(from..from + frame) {
                    out[to..to + frame].copy_from_slice(s);
                }
            }
        });
        self.appl = self.step(self.appl, n);
        n
    }

    /// Keeps the mixer fed. Says whether somebody may be waiting for this.
    fn advance(&mut self) -> bool {
        if self.rec {
            return self.record();
        }
        if !matches!(self.state, RUNNING | DRAINING) || self.buffer == 0 {
            return false;
        }
        let ahead = hda::voice_queued(self.voice);
        if self.state == DRAINING && self.queued() <= 0 {
            let over = hda::voice_delay(self.voice) == 0;
            if over {
                self.state = SETUP;
            }
            return over;
        }
        let keep = (self.buffer * hda::RATE as u64 / self.rate as u64).saturating_sub(AHEAD).clamp(AHEAD, AHEAD_MAX);
        if ahead >= keep {
            return false;
        }
        let want = ((keep - ahead) * self.rate as u64).div_ceil(hda::RATE as u64);
        let have = self.queued().max(0) as u64;
        let n = want.min(have);
        if n > 0 {
            self.play(n);
        } else if hda::voice_delay(self.voice) < DRY {
            if self.avail() >= self.stop {
                self.state = XRUN;
            } else {
                self.silence(want);
            }
        } else {
            return false;
        }
        true
    }

    fn prepare(&mut self) {
        self.state = PREPARED;
        self.hw = 0;
        self.appl = 0;
        self.done = 0;
        self.pos = 0;
        self.last = [0; 2];
        self.quiet();
    }

    fn begin(&mut self) {
        self.state = RUNNING;
        self.trigger = timer::uptime_ms();
        if self.rec {
            self.heard = 0;
            self.quiet();
            self.tap = hda::mic_open();
            static mut TOLD: u64 = 0;
            let told = g!(TOLD);
            if *told == 0 || self.trigger > *told + 60_000 {
                kits::tell(&kits::who(), "Micrófono en uso", "Un programa está usando el micrófono. Puedes quitarle el permiso en TranslateKit › Kits.");
            }
            *told = self.trigger;
        }
        self.advance();
    }

    /// poll(): room for a period, or an error to collect.
    pub(crate) fn ready(&mut self) -> u32 {
        self.advance();
        if self.rec {
            return match self.state {
                PREPARED | RUNNING | PAUSED => (self.avail() >= self.avail_min.max(1)) as u32,
                _ => 1 | 8,
            };
        }
        match self.state {
            PREPARED | RUNNING | PAUSED if self.avail() >= self.avail_min.max(1) => 4,
            PREPARED | RUNNING | PAUSED | DRAINING => 0,
            _ => 4 | 8,
        }
    }

    fn write(&mut self, data: &[u8]) -> u64 {
        let n = self.avail().min(data.len() as u64 / self.frame);
        let (at, buffer, frame) = (self.appl % self.buffer, self.buffer, self.frame as usize);
        self.with_ring(|b| {
            for i in 0..n {
                let to = ((at + i) % buffer) as usize * frame;
                let from = i as usize * frame;
                if let Some(d) = b.get_mut(to..to + frame) {
                    d.copy_from_slice(&data[from..from + frame]);
                }
            }
        });
        self.appl = self.step(self.appl, n);
        n
    }
}

/// Moves every playing stream on (called every few milliseconds and before waiting).
pub(crate) fn tick() {
    for p in list().iter() {
        if let Ok(mut p) = p.try_borrow_mut() {
            if p.advance() {
                push_wake(KEY_POLL);
            }
        }
    }
}

/// When playing streams need attention again.
pub(crate) fn next_due() -> Option<u64> {
    let playing = list().iter().any(|p| p.try_borrow().map_or(false, |p| matches!(p.state, RUNNING | DRAINING)));
    playing.then(|| timer::uptime_ms() + 4)
}

/// The file behind an `mmap` of the stream's ring.
pub(crate) fn mapped(h: &Rc<RefCell<Handle>>, off: u64) -> Result<Rc<RefCell<Handle>>, i64> {
    let b = h.borrow();
    match &*b {
        // The status and control pages: programs ask with SYNC_PTR instead.
        Handle::Pcm(_) if off != 0 => Err(-ENXIO),
        Handle::Pcm(p) => p.0.borrow().ring.clone().ok_or(-EBADFD),
        _ => {
            drop(b);
            Ok(h.clone())
        }
    }
}

// ───────────── Hardware parameters ─────────────

#[derive(Clone, Copy, PartialEq)]
struct Iv {
    min: u32,
    max: u32,
    omin: bool,
    omax: bool,
    int: bool,
}

fn sat(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

impl Iv {
    fn new(min: u32, max: u32, int: bool) -> Iv {
        Iv { min, max, omin: false, omax: false, int }
    }

    /// Both ranges at once. None: nothing is left.
    fn meet(mut self, v: Iv) -> Option<Iv> {
        if self.min < v.min {
            self.min = v.min;
            self.omin = v.omin;
        } else if self.min == v.min {
            self.omin |= v.omin;
        }
        if self.max > v.max {
            self.max = v.max;
            self.omax = v.omax;
        } else if self.max == v.max {
            self.omax |= v.omax;
        }
        self.int |= v.int;
        if self.int {
            if self.omin {
                self.min = self.min.checked_add(1)?;
                self.omin = false;
            }
            if self.omax {
                self.max = self.max.checked_sub(1)?;
                self.omax = false;
            }
        } else if !self.omin && !self.omax && self.min == self.max {
            self.int = true;
        }
        (self.min < self.max || (self.min == self.max && !self.omin && !self.omax)).then_some(self)
    }

    /// a * b / k
    fn muldiv(a: Iv, b: Iv, k: u64) -> Iv {
        let (lo, hi) = (a.min as u64 * b.min as u64, a.max as u64 * b.max as u64);
        Iv {
            min: sat(lo / k),
            omin: lo % k != 0 || a.omin || b.omin,
            max: sat(hi.div_ceil(k)),
            omax: hi % k != 0 || a.omax || b.omax,
            int: k == 1 && a.int && b.int,
        }
    }

    /// a * k / b
    fn mulkdiv(a: Iv, k: u64, b: Iv) -> Iv {
        let (lo, hi) = (a.min as u64 * k, a.max as u64 * k);
        let (bl, bh) = (b.min as u64, (b.max as u64).max(1));
        let mut r = Iv { min: sat(lo / bh), omin: lo % bh != 0 || a.omin || b.omax, max: u32::MAX, omax: false, int: false };
        if bl > 0 {
            r.max = sat(hi.div_ceil(bl));
            r.omax = hi % bl != 0 || a.omax || b.omin;
        }
        r
    }
}

const SBITS: usize = 0;
const FBITS: usize = 1;
const CHANS: usize = 2;
const RATE: usize = 3;
const PTIME: usize = 4;
const PSIZE: usize = 5;
const PBYTES: usize = 6;
const PERIODS: usize = 7;
const BTIME: usize = 8;
const BSIZE: usize = 9;
const BBYTES: usize = 10;

/// `struct snd_pcm_hw_params` as ranges: access, format and subformat masks, 12 intervals.
struct Params {
    access: u32,
    format: u32,
    sub: u32,
    iv: [Iv; 12],
}

impl Params {
    fn read(b: &[u8]) -> Params {
        let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let mut iv = [Iv::new(0, 0, false); 12];
        for (i, v) in iv.iter_mut().enumerate() {
            let o = 260 + i * 12;
            let f = u(o + 8);
            *v = Iv { min: u(o), max: u(o + 4), omin: f & 1 != 0, omax: f & 2 != 0, int: f & 4 != 0 };
        }
        Params { access: u(4), format: u(36), sub: u(68), iv }
    }

    fn write(&self, b: &mut [u8]) {
        let mut w = |o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        for (o, v) in [(4, self.access), (36, self.format), (68, self.sub)] {
            w(o, v);
            for k in 1..8 {
                w(o + k * 4, 0);
            }
        }
        for (i, v) in self.iv.iter().enumerate() {
            let o = 260 + i * 12;
            w(o, v.min);
            w(o + 4, v.max);
            w(o + 8, v.omin as u32 | (v.omax as u32) << 1 | (v.int as u32) << 2);
        }
        w(516, u32::MAX); // cmask: anything may have changed
        w(512, 0);
        w(520, 0x1 | 0x2 | 0x100 | 0x1_0000 | 0x8_0000); // mmap, valid, interleaved, block, pause
        let one = |v: &Iv| if v.min == v.max { v.min } else { 0 };
        w(524, one(&self.iv[SBITS]));
        w(528, one(&self.iv[RATE]));
        w(532, (one(&self.iv[RATE]) != 0) as u32);
        w(536, 0);
        w(540, 0);
    }

    fn limit(&mut self, i: usize, v: Iv) -> Option<bool> {
        let n = self.iv[i].meet(v)?;
        let changed = n != self.iv[i];
        self.iv[i] = n;
        Some(changed)
    }

    /// Narrows everything to what the card can do, until nothing changes.
    fn refine(&mut self) -> Option<()> {
        // Interleaved, by writei or by mmap. Without its own memory a program only has a copy
        // of what it maps, so there the ring cannot be read while it plays.
        self.access &= if mm::on() { 1 << 0 | 1 << 3 } else { 1 << 3 };
        self.format &= 1 << S16 | 1 << S32 | 1 << FLOAT;
        self.sub &= 1;
        for (i, v) in [
            (SBITS, Iv::new(16, 32, true)),
            (FBITS, Iv::new(16, 64, true)),
            (CHANS, Iv::new(1, 2, true)),
            (RATE, Iv::new(8_000, 192_000, false)),
            (PSIZE, Iv::new(64, 1 << 16, true)),
            (PBYTES, Iv::new(128, 1 << 18, true)),
            (PERIODS, Iv::new(2, 1024, true)),
            (BSIZE, Iv::new(128, 1 << 17, true)),
            (BBYTES, Iv::new(256, 1 << 19, true)),
        ] {
            self.limit(i, v)?;
        }
        for _ in 0..64 {
            let mut changed = false;
            let bits = self.iv[SBITS];
            let keep = |f: u32, b: u32| if bits.min <= b && b <= bits.max { 1 << f } else { 0 };
            let f = self.format & (keep(S16, 16) | keep(S32, 32) | keep(FLOAT, 32));
            changed |= f != self.format;
            self.format = f;
            if self.format == 0 || self.access == 0 || self.sub == 0 {
                return None;
            }
            let lo = if f & 1 << S16 != 0 { 16 } else { 32 };
            let hi = if f & (1 << S32 | 1 << FLOAT) != 0 { 32 } else { 16 };
            changed |= self.limit(SBITS, Iv::new(lo, hi, true))?;
            let v = self.iv;
            let us = 1_000_000;
            for (i, r) in [
                (FBITS, Iv::muldiv(v[SBITS], v[CHANS], 1)),
                (SBITS, Iv::mulkdiv(v[FBITS], 1, v[CHANS])),
                (CHANS, Iv::mulkdiv(v[FBITS], 1, v[SBITS])),
                (RATE, Iv::mulkdiv(v[PSIZE], us, v[PTIME])),
                (RATE, Iv::mulkdiv(v[BSIZE], us, v[BTIME])),
                (PERIODS, Iv::mulkdiv(v[BSIZE], 1, v[PSIZE])),
                (PSIZE, Iv::mulkdiv(v[BSIZE], 1, v[PERIODS])),
                (PSIZE, Iv::mulkdiv(v[PBYTES], 8, v[FBITS])),
                (PSIZE, Iv::muldiv(v[PTIME], v[RATE], us)),
                (BSIZE, Iv::muldiv(v[PSIZE], v[PERIODS], 1)),
                (BSIZE, Iv::mulkdiv(v[BBYTES], 8, v[FBITS])),
                (BSIZE, Iv::muldiv(v[BTIME], v[RATE], us)),
                (PBYTES, Iv::muldiv(v[PSIZE], v[FBITS], 8)),
                (BBYTES, Iv::muldiv(v[BSIZE], v[FBITS], 8)),
                (PTIME, Iv::mulkdiv(v[PSIZE], us, v[RATE])),
                (BTIME, Iv::mulkdiv(v[BSIZE], us, v[RATE])),
            ] {
                changed |= self.limit(i, r)?;
            }
            if !changed {
                break;
            }
        }
        Some(())
    }

    /// Picks one value for everything, in the order ALSA does.
    fn choose(&mut self) -> Option<()> {
        let first = |m: u32| m & m.wrapping_neg();
        self.refine()?;
        self.access = first(self.access);
        self.format = first(self.format);
        self.refine()?;
        for (i, high) in [(CHANS, false), (RATE, false), (PTIME, false), (PSIZE, false), (BSIZE, true), (PERIODS, false)] {
            let v = self.iv[i];
            let n = if high { v.max - v.omax as u32 } else { v.min + v.omin as u32 };
            // A time between two whole microseconds stays a range; the sizes settle it.
            let one = if n < v.min || n > v.max || (n == v.max && v.omax) { v } else { Iv::new(n, n, true) };
            let old = self.iv;
            if self.limit(i, one).is_none() || self.refine().is_none() {
                self.iv = old;
            }
        }
        Some(())
    }
}

fn hw_params(p: &mut Pcm, arg: u64, set: bool) -> i64 {
    let Some(b) = uslice(arg, 608) else { return -EFAULT };
    let mut b = b.to_vec();
    let mut q = Params::read(&b);
    if set && !matches!(p.state, OPEN | SETUP | PREPARED) {
        return -EBADFD;
    }
    if (if set { q.choose() } else { q.refine() }).is_none() {
        return -EINVAL;
    }
    q.write(&mut b);
    if set {
        let (fmt, ch, rate) = (q.format.trailing_zeros(), q.iv[CHANS].min, q.iv[RATE].min);
        let frame = (if fmt == S16 { 2 } else { 4 }) * ch as u64;
        let (period, buffer) = (q.iv[PSIZE].min as u64, q.iv[BSIZE].min as u64);
        if period == 0 || buffer < period || rate == 0 {
            return -EINVAL;
        }
        (p.fmt, p.ch, p.rate, p.frame, p.period, p.buffer) = (fmt, ch, rate, frame, period, buffer);
        p.boundary = buffer;
        while p.boundary * 2 <= i64::MAX as u64 - buffer {
            p.boundary *= 2;
        }
        (p.avail_min, p.start, p.stop) = (period, 1, buffer);
        p.ring = Some(Rc::new(RefCell::new(unnamed_file("/dev/snd/pcmC0D0p", vec![0; (buffer * frame) as usize]))));
        p.prepare();
        p.state = SETUP;
        if option_env!("ORBYT_TK_CMDS").is_some() {
            orbyt_kernel::serial_println!("[TKTEST] sonido: formato {} canales {} a {} Hz, periodo {} de {}", fmt, ch, rate, period, buffer);
        }
    }
    if put(arg, &b) {
        0
    } else {
        -EFAULT
    }
}

// ───────────── Requests ─────────────

fn text(b: &mut [u8], at: usize, room: usize, s: &str) {
    let n = s.len().min(room - 1);
    b[at..at + n].copy_from_slice(&s.as_bytes()[..n]);
}

fn answer(arg: u64, b: &[u8]) -> i64 {
    if put(arg, b) {
        0
    } else {
        -EFAULT
    }
}

fn pcm_info(arg: u64, rec: bool) -> i64 {
    let mut b = [0u8; 288];
    b[8] = rec as u8;
    text(&mut b, 16, 64, "OrbytOS");
    text(&mut b, 80, 80, "OrbytOS");
    text(&mut b, 160, 32, "subdevice #0");
    b[200..204].copy_from_slice(&8u32.to_le_bytes());
    b[204..208].copy_from_slice(&8u32.to_le_bytes());
    answer(arg, &b)
}

/// ioctl on `/dev/snd/controlC0`.
pub(crate) fn control(req: u64, arg: u64) -> i64 {
    if (req >> 8) & 0xFF != 0x55 {
        return -ENOTTY;
    }
    match req & 0xFF {
        0x00 => answer(arg, &0x2_0009u32.to_le_bytes()),
        0x01 => {
            let mut b = [0u8; 376];
            text(&mut b, 8, 16, "OrbytOS");
            text(&mut b, 24, 16, "OrbytOS");
            text(&mut b, 40, 32, "OrbytOS");
            text(&mut b, 72, 80, "OrbytOS");
            text(&mut b, 168, 80, "OrbytOS");
            answer(arg, &b)
        }
        // No controls: the volume is OrbytOS's.
        0x10 => {
            put(arg + 8, &[0u8; 8]);
            0
        }
        0x16 => 0,
        0x20 | 0x40 => answer(arg, &(-1i32).to_le_bytes()),
        0x30 => {
            let Some(b) = uslice(arg, 4) else { return -EFAULT };
            let n = i32::from_le_bytes(b.try_into().unwrap());
            answer(arg, &(if n < 0 { 0i32 } else { -1 }).to_le_bytes())
        }
        0x31 => {
            let Some(b) = uslice(arg, 12) else { return -EFAULT };
            let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
            if u(0) != 0 {
                return -ENXIO;
            }
            if u(8) > 1 || (u(8) == 1 && !can_record()) {
                return -ENOENT;
            }
            pcm_info(arg, u(8) == 1)
        }
        0x32 => 0,
        0xD1 => answer(arg, &0u32.to_le_bytes()), // power: on
        _ => -ENOTTY,
    }
}

/// ioctl on a playback stream.
pub(crate) fn request(fd: &PcmFd, req: u64, arg: u64) -> i64 {
    if (req >> 8) & 0xFF != 0x41 {
        return -ENOTTY;
    }
    let mut p = fd.0.borrow_mut();
    let p = &mut *p;
    p.advance();
    let nr = req & 0xFF;
    if nr >= 0x20 && nr != 0x23 && p.state == OPEN {
        return -EBADFD;
    }
    match nr {
        0x00 => answer(arg, &0x2_0009u32.to_le_bytes()),
        0x01 => pcm_info(arg, p.rec),
        0x02..=0x04 => 0,
        0x10 => hw_params(p, arg, false),
        0x11 => hw_params(p, arg, true),
        0x12 => {
            p.quiet();
            p.state = OPEN;
            p.ring = None;
            p.buffer = 0;
            0
        }
        0x13 => {
            let Some(b) = uslice(arg, 72) else { return -EFAULT };
            let u = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            (p.avail_min, p.start, p.stop) = (u(16).max(1), u(32), u(40));
            answer(arg + 64, &p.boundary.to_le_bytes())
        }
        0x20 | 0x24 => {
            let now = timer::uptime_ms();
            let mut b = [0u8; 152];
            let mut w = |o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
            w(0, p.state as u64);
            w(8, p.trigger / 1000);
            w(16, p.trigger % 1000 * 1_000_000);
            w(24, now / 1000);
            w(32, now % 1000 * 1_000_000);
            w(40, p.appl);
            w(48, p.hw);
            w(56, p.delay().max(0) as u64);
            w(64, p.avail());
            w(72, p.avail());
            w(88, p.state as u64);
            answer(arg, &b)
        }
        0x21 => match p.state {
            XRUN => -EPIPE,
            _ => answer(arg, &p.delay().to_le_bytes()),
        },
        0x22 => {
            if p.state == XRUN {
                -EPIPE
            } else {
                0
            }
        }
        0x23 => {
            let Some(b) = uslice(arg, 136) else { return -EFAULT };
            let mut b = b.to_vec();
            let u = |b: &[u8], o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            let flags = b[0];
            if flags & 2 == 0 {
                p.appl = u(&b, 72) % p.boundary;
                p.advance();
            }
            if flags & 4 == 0 {
                p.avail_min = u(&b, 80).max(1);
            }
            if flags & 1 != 0 && p.state == XRUN {
                return -EPIPE;
            }
            let now = timer::uptime_ms();
            b[8..136].fill(0);
            let mut w = |o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
            w(8, p.state as u64);
            w(16, p.hw);
            w(24, now / 1000);
            w(32, now % 1000 * 1_000_000);
            w(40, p.state as u64);
            w(72, p.appl);
            w(80, p.avail_min);
            answer(arg, &b)
        }
        0x32 => {
            let Some(b) = uslice(arg, 4) else { return -EFAULT };
            let c = u32::from_le_bytes(b.try_into().unwrap());
            if c >= p.ch {
                return -EINVAL;
            }
            let mut b = [0u8; 24];
            b[0..4].copy_from_slice(&c.to_le_bytes());
            b[16..20].copy_from_slice(&(c * (p.frame as u32 / p.ch) * 8).to_le_bytes());
            b[20..24].copy_from_slice(&(p.frame as u32 * 8).to_le_bytes());
            answer(arg, &b)
        }
        0x40 => {
            p.prepare();
            0
        }
        0x41 => {
            p.appl = p.hw;
            0
        }
        0x42 => {
            if p.state != PREPARED {
                return -EBADFD;
            }
            if !p.rec && p.queued() <= 0 && p.avail() >= p.stop {
                return -EPIPE;
            }
            p.begin();
            0
        }
        0x43 => {
            // The program already counts what the mixer has as played: it sounds.
            p.quiet();
            p.state = SETUP;
            0
        }
        0x44 if p.rec => {
            p.quiet();
            p.state = SETUP;
            0
        }
        0x44 => match p.state {
            PREPARED if p.queued() <= 0 => {
                p.state = SETUP;
                0
            }
            PREPARED | RUNNING => {
                p.state = DRAINING;
                p.advance();
                if p.nonblock {
                    -EAGAIN
                } else {
                    would_block(KEY_POLL, Some(timer::uptime_ms() + 10))
                }
            }
            DRAINING if p.nonblock => -EAGAIN,
            DRAINING => would_block(KEY_POLL, Some(timer::uptime_ms() + 10)),
            PAUSED => -EBADFD,
            _ => {
                p.state = SETUP;
                0
            }
        },
        0x45 => match (p.state, arg != 0) {
            (RUNNING, true) => {
                p.state = PAUSED;
                0
            }
            (PAUSED, false) => {
                p.begin();
                0
            }
            _ => -EBADFD,
        },
        0x46 | 0x49 => {
            let Some(b) = uslice(arg, 8) else { return -EFAULT };
            let n = u64::from_le_bytes(b.try_into().unwrap());
            let n = if nr == 0x46 {
                let n = n.min(if p.rec { p.buffer - p.avail() } else { p.queued().max(0) as u64 });
                p.appl = (p.appl + p.boundary - n) % p.boundary;
                n
            } else {
                let n = n.min(p.avail());
                p.appl = p.step(p.appl, n);
                n
            };
            put(arg, &n.to_le_bytes());
            n as i64
        }
        0x47 => 0,
        0x48 => {
            p.state = XRUN;
            0
        }
        0x51 if p.rec => {
            let Some(b) = uslice(arg, 24) else { return -EFAULT };
            let u = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            let (buf, frames) = (u(8), u(16));
            match p.state {
                PREPARED => p.begin(),
                RUNNING | PAUSED => {}
                XRUN => {
                    p.done = 0;
                    return -EPIPE;
                }
                _ => return -EBADFD,
            }
            let Some(out) = uslice_mut(buf + p.done * p.frame, frames.saturating_sub(p.done) * p.frame) else { return -EFAULT };
            p.done += p.take(out);
            if p.done < frames && !p.nonblock {
                return would_block(KEY_POLL, Some(timer::uptime_ms() + 5));
            }
            let n = core::mem::take(&mut p.done);
            if n == 0 && frames > 0 {
                return -EAGAIN;
            }
            put(arg, &n.to_le_bytes());
            0
        }
        0x50 if !p.rec => {
            let Some(b) = uslice(arg, 24) else { return -EFAULT };
            let u = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
            let (buf, frames) = (u(8), u(16));
            match p.state {
                PREPARED | RUNNING | PAUSED => {}
                XRUN => {
                    p.done = 0;
                    return -EPIPE;
                }
                _ => return -EBADFD,
            }
            let Some(data) = uslice(buf + p.done * p.frame, frames.saturating_sub(p.done) * p.frame) else { return -EFAULT };
            p.done += p.write(data);
            if p.state == PREPARED && p.queued() as u64 >= p.start.min(p.buffer) && p.queued() > 0 {
                p.begin();
                // Room again at once: the mixer took the first milliseconds.
                if p.done < frames {
                    let Some(data) = uslice(buf + p.done * p.frame, (frames - p.done) * p.frame) else { return -EFAULT };
                    p.done += p.write(data);
                }
            }
            if p.done < frames && !p.nonblock {
                if p.state == PREPARED {
                    p.begin();
                }
                return would_block(KEY_POLL, Some(timer::uptime_ms() + 10));
            }
            let n = core::mem::take(&mut p.done);
            if n == 0 && frames > 0 {
                return -EAGAIN;
            }
            put(arg, &n.to_le_bytes());
            0
        }
        _ => -ENOTTY,
    }
}

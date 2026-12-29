//! Touchpads of laptops on the old PS/2 port: Synaptics, Elantech and ALPS.
//!
//! As they come they pretend to be a two button mouse: no scrolling with two fingers and no right
//! click with them. Each maker has its own way of asking who is there and its own packets with
//! where the fingers are; those go to the same gestures as the modern pads (`touchpad`). The
//! pointing stick many of these laptops have in the keyboard comes mixed in the same packets.
//!
//! A pad that is not known for sure, or that only sees one finger, stays as a mouse.
//!
//! No dependencies on the rest of the kernel but `touchpad`, so it can be tested on its own.

use crate::touchpad::{Layout, Out, Pad};
use alloc::vec::Vec;

/// The line to the pad.
pub trait Port {
    /// Sends a byte; whether the pad took it (FA).
    fn write(&mut self, b: u8) -> bool;
    /// One byte of an answer.
    fn read(&mut self) -> Option<u8>;
}

const SCALE11: u8 = 0xE6;
const SCALE21: u8 = 0xE7;
const RES: u8 = 0xE8;
const INFO: u8 = 0xE9;
const STREAM: u8 = 0xEA;
const WRAP: u8 = 0xEC;
const POLL: u8 = 0xF0;
const GET_ID: u8 = 0xF2;
const RATE: u8 = 0xF3;
const ENABLE: u8 = 0xF4;
const DISABLE: u8 = 0xF5;
const DEFAULTS: u8 = 0xF6;

fn all(p: &mut dyn Port, bytes: &[u8]) -> Option<()> {
    bytes.iter().all(|&b| p.write(b)).then_some(())
}

fn info(p: &mut dyn Port) -> Option<[u8; 3]> {
    p.write(INFO).then_some(())?;
    Some([p.read()?, p.read()?, p.read()?])
}

/// A byte hidden in four "set resolution", two bits each: how Synaptics takes its commands, and
/// others after it.
fn sliced(p: &mut dyn Port, b: u8) -> Option<()> {
    all(p, &[SCALE11, RES, b >> 6, RES, b >> 4 & 3, RES, b >> 2 & 3, RES, b & 3])
}

fn ask(p: &mut dyn Port, q: u8) -> Option<[u8; 3]> {
    sliced(p, q)?;
    info(p)
}

fn word(b: [u8; 3]) -> u32 {
    (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32
}

/// What a packet turned out to be.
enum Got {
    /// Fingers (number, x, y), and the buttons of the pad.
    Fingers(Vec<(i32, i32, i32)>, u8),
    /// The stick: motion (down is positive) and its buttons, if it tells them.
    Stick(i32, i32, Option<u8>),
    /// Nothing to do with it yet.
    Nothing,
    /// This is not where a packet starts.
    Bad,
}

/// `n` fingers of which only one place is known. The numbers depend on how many there are, so
/// that the jump when one more comes does not look like motion.
fn together(n: usize, x: i32, y: i32) -> Vec<(i32, i32, i32)> {
    (0..n as i32).map(|k| (n as i32 * 16 + k, x, y)).collect()
}

enum Kind {
    Synaptics(Synaptics),
    Elantech(Elantech),
    Alps(Alps),
}

pub struct Device {
    pub name: &'static str,
    /// Version, for the log.
    pub version: u32,
    kind: Kind,
    size: usize,
    buf: Vec<u8>,
    pad: Pad,
    /// Buttons held in the pad and in the stick.
    pad_buttons: u8,
    stick: u8,
    /// Packets start where it thinks: no byte has been lost since the last good one.
    sure: bool,
    /// Packets understood, and bytes thrown away.
    pub good: u32,
    pub lost: u32,
}

impl Device {
    /// Asks a pad that has just been reset who it is, and switches it to tell its fingers. If
    /// there is none of these, or something fails, it has to be set up again as a mouse.
    pub fn find(p: &mut dyn Port) -> Option<Device> {
        if let Some(d) = Synaptics::find(p) {
            return Some(d);
        }
        all(p, &[DEFAULTS]);
        if let Some(d) = Elantech::find(p) {
            return Some(d);
        }
        all(p, &[DEFAULTS]);
        let d = Alps::find(p);
        if d.is_none() {
            all(p, &[STREAM, DEFAULTS]);
        }
        d
    }

    fn new(name: &'static str, version: u32, kind: Kind, size: usize, layout: Layout) -> Device {
        Device {
            name,
            version,
            kind,
            size,
            buf: Vec::with_capacity(8),
            pad: Pad::new(layout),
            pad_buttons: 0,
            stick: 0,
            sure: true,
            good: 0,
            lost: 0,
        }
    }

    /// Half a packet that will not be finished.
    pub fn restart(&mut self) {
        self.lost += self.buf.len() as u32;
        self.buf.clear();
    }

    /// Whether the next byte starts a packet.
    pub fn at_start(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn byte(&mut self, now: u64, b: u8, out: &mut dyn FnMut(Out)) {
        self.buf.push(b);
        loop {
            let (got, used) = match &mut self.kind {
                // A mouse plugged into the laptop, or the stick as it comes, through the pad.
                Kind::Alps(a) if self.sure && a.mouse_too() && self.buf.first().is_some_and(|b| b & 0xC8 == 0x08) => {
                    if self.buf.len() < 3 {
                        return;
                    }
                    (stick(self.buf[0], self.buf[1], self.buf[2]), 3)
                }
                _ if self.buf.len() < self.size => return,
                Kind::Synaptics(s) => (s.packet(&self.buf), self.size),
                Kind::Elantech(e) => (e.packet(&self.buf), self.size),
                Kind::Alps(a) => (a.packet(&self.buf), self.size),
            };
            let used = if matches!(got, Got::Bad) { 1 } else { used };
            self.buf.drain(..used);
            match got {
                Got::Bad => {
                    self.lost += 1;
                    self.sure = false;
                    // What it holds may be a mistake too.
                    if core::mem::take(&mut self.stick) != 0 {
                        out(Out { buttons: self.pad_buttons, ..Out::default() });
                    }
                    if self.buf.is_empty() {
                        return;
                    }
                    continue;
                }
                Got::Nothing => {}
                Got::Fingers(f, raw) => {
                    let (held, stick) = (&mut self.pad_buttons, self.stick);
                    self.pad.fingers(now, &f, raw, &mut |o| {
                        *held = o.buttons;
                        out(Out { buttons: o.buttons | stick, ..o });
                    });
                }
                Got::Stick(dx, dy, b) => {
                    let b = b.unwrap_or(self.stick);
                    if (dx, dy, b) != (0, 0, self.stick) {
                        self.stick = b;
                        out(Out { dx, dy, buttons: b | self.pad_buttons, ..Out::default() });
                    }
                }
            }
            self.good += 1;
            self.sure = true;
            if self.buf.is_empty() {
                return;
            }
        }
    }

    pub fn tick(&mut self, now: u64, out: &mut dyn FnMut(Out)) {
        let (held, stick) = (&mut self.pad_buttons, self.stick);
        self.pad.tick(now, &mut |o| {
            *held = o.buttons;
            out(Out { buttons: o.buttons | stick, ..o });
        });
    }
}

/// A packet of a plain PS/2 mouse.
fn stick(b0: u8, b1: u8, b2: u8) -> Got {
    let x = b1 as i32 - (b0 as i32 & 0x10) * 16;
    let y = b2 as i32 - (b0 as i32 & 0x20) * 8;
    Got::Stick(x, -y, Some(b0 & 7))
}

// ---- Synaptics ----

struct Synaptics {
    /// Tells of the second finger in packets apart.
    second: bool,
    clickpad: bool,
    middle: bool,
    stick: bool,
    /// Pairs of extra buttons, and whether they are those of the stick.
    extra: u32,
    extra_stick: bool,
    x: (i32, i32),
    y: (i32, i32),
    other: Option<(i32, i32)>,
    many: usize,
}

impl Synaptics {
    fn find(p: &mut dyn Port) -> Option<Device> {
        all(p, &[RES, 0, RES, 0, RES, 0, RES, 0])?;
        let id = info(p)?;
        if id[1] != 0x47 {
            return None;
        }
        let major = id[2] & 0x0F;
        let version = (major as u32) << 8 | id[0] as u32;
        if major < 4 {
            return None;
        }
        let model = word(ask(p, 3)?);
        let caps = word(ask(p, 2)?);
        // Packets of the first pads were different.
        if model & 1 << 7 == 0 || caps & 1 << 23 == 0 {
            return None;
        }
        let more = caps >> 20 & 7;
        let ext = if more >= 1 { word(ask(p, 9)?) } else { 0 };
        let ext_c = if more >= 4 { word(ask(p, 0x0C)?) } else { 0 };
        // One finger only: as a mouse it does the same.
        let second = ext_c & (1 << 19 | 1 << 11) != 0;
        if caps & 2 == 0 && !second {
            return None;
        }
        let res = ask(p, 8)?;
        let corner = |r: [u8; 3]| {
            ((r[0] as i32) << 5 | (r[1] as i32 & 0x0F) << 1, (r[2] as i32) << 5 | (r[1] as i32 & 0xF0) >> 3)
        };
        let (mut x, mut y) = ((1472, 5472), (1408, 4448));
        if more >= 5 && ext_c & 1 << 17 != 0 {
            (x.1, y.1) = corner(ask(p, 0x0D)?);
        }
        if more >= 7 && ext_c & 1 << 13 != 0 {
            (x.0, y.0) = corner(ask(p, 0x0F)?);
        }
        if x.1 < x.0 + 500 || y.1 < y.0 + 500 {
            (x, y) = ((1472, 5472), (1408, 4448));
        }
        let mut extra_stick = false;
        if version >= 0x705 {
            let modes = ask(p, 1)?;
            if modes[0] & 2 != 0 {
                extra_stick = word(ask(p, 0x10)?) & 1 << 16 != 0;
            }
        }
        // Fingers, 80 packets a second, no gestures of its own, and how many fingers.
        sliced(p, 0x80 | 0x40 | 0x04 | 0x01)?;
        all(p, &[RATE, 0x14])?;
        if second {
            sliced(p, 3)?;
            all(p, &[RATE, 0xC8])?;
        }
        let has_stick = caps & 1 << 7 != 0;
        if has_stick {
            for c in [DEFAULTS, ENABLE] {
                let _ = sliced(p, c).and_then(|_| all(p, &[RATE, 0x28]));
            }
        }
        all(p, &[ENABLE])?;
        // With two switches below, each has its bit: those are ordinary buttons.
        let clickpad = ext_c & 1 << 20 != 0;
        let aspect = if res[1] & 0x80 != 0 && res[0] != 0 && res[2] != 0 { 256 * res[0] as i32 / res[2] as i32 } else { 256 };
        let s = Synaptics {
            second,
            clickpad,
            middle: caps & 1 << 18 != 0,
            stick: has_stick,
            extra: (ext >> 12 & 0xF).div_ceil(2),
            extra_stick,
            x,
            y,
            other: None,
            many: 3,
        };
        let layout = Layout::surface(x.1 - x.0, y.1 - y.0, aspect, !clickpad);
        Some(Device::new("Synaptics", version, Kind::Synaptics(s), 6, layout))
    }

    fn place(&self, x: i32, y: i32) -> (i32, i32) {
        // Below 0 comes as very high. It grows upwards.
        let near = |v: i32| if v > 6143 { v - 8192 } else { v };
        ((near(x) - self.x.0).clamp(0, self.x.1 - self.x.0), (self.y.1 - near(y)).clamp(0, self.y.1 - self.y.0))
    }

    fn packet(&mut self, b: &[u8]) -> Got {
        if b[0] & 0xC8 != 0x80 || b[3] & 0xC8 != 0xC0 {
            return Got::Bad;
        }
        if self.stick && b[0] & 0xFC == 0x84 && b[3] & 0xCC == 0xC4 {
            return stick(b[1], b[4], b[5]);
        }
        let w = (b[0] & 0x30) >> 2 | (b[0] & 4) >> 1 | (b[3] & 4) >> 2;
        let i = |k: usize| b[k] as i32;
        if self.second && w == 2 {
            match b[5] >> 4 & 3 {
                1 => {
                    let z = ((b[3] & 0x30) | (b[5] & 0x0F)) << 1;
                    let at = self.place(((i(4) & 0x0F) << 8 | i(1)) << 1, ((i(4) & 0xF0) << 4 | i(2)) << 1);
                    self.other = (z > 0).then_some(at);
                }
                2 => self.many = (b[1] as usize & 0x0F).clamp(3, 5),
                _ => {}
            }
            return Got::Nothing;
        }
        let mut x = (i(3) & 0x10) << 8 | (i(1) & 0x0F) << 8 | i(4);
        let mut y = (i(3) & 0x20) << 7 | (i(1) & 0xF0) << 4 | i(5);
        let mut buttons = b[0] & 3;
        let odd = b[0] ^ b[3];
        if self.clickpad {
            buttons = odd & 1;
        } else if self.middle && odd & 1 != 0 {
            buttons |= 4;
        }
        if self.extra > 0 && odd & 2 != 0 {
            let mask = (1 << self.extra) - 1;
            let keys = (i(4) & mask) | (i(5) & mask) << self.extra;
            (x, y) = (x & !mask, y & !mask);
            if self.extra_stick {
                buttons |= (keys & 1) as u8 | (keys >> 2 & 1) as u8 * 2 | (keys >> 1 & 1) as u8 * 4;
            }
        }
        // Below that, no finger touches it.
        let n = match (b[2] > 28, w) {
            (false, _) => 0,
            (_, 0) => 2,
            (_, 1) => self.many,
            _ => 1,
        };
        let (x, y) = self.place(x, y);
        let fingers = match (n, self.other) {
            (2, Some(o)) => alloc::vec![(20, x, y), (21, o.0, o.1)],
            _ => together(n, x, y),
        };
        if n < 2 {
            self.other = None;
            self.many = 3;
        }
        Got::Fingers(fingers, buttons)
    }
}

// ---- Elantech ----

struct Elantech {
    /// Generation, 1 to 4.
    hw: u8,
    fw: u32,
    crc: bool,
    clickpad: bool,
    stick: bool,
    /// Its checks are a little different.
    loose: bool,
    y_max: i32,
    /// First of two fingers, whose packet has come.
    first: Option<(i32, i32)>,
    /// Fingers of generation 4, which tells them one by one.
    slots: [Option<(i32, i32)>; 5],
    /// Those it says there are, one bit each.
    there: u8,
}

impl Elantech {
    /// Commands of generation 2 and later: each byte after an F8.
    fn custom(p: &mut dyn Port, bytes: &[u8]) -> Option<()> {
        bytes.iter().try_for_each(|&b| all(p, &[0xF8, b]))
    }

    fn query(p: &mut dyn Port, hw: u8, q: u8) -> Option<[u8; 3]> {
        if hw < 3 {
            return ask(p, q);
        }
        Self::custom(p, &[q])?;
        info(p)
    }

    fn set(p: &mut dyn Port, hw: u8, reg: u8, v: u8) -> Option<()> {
        match hw {
            1 => {
                sliced(p, 0x11)?;
                sliced(p, reg)?;
                sliced(p, v)?;
            }
            2 => Self::custom(p, &[0x11, reg, v])?,
            3 => Self::custom(p, &[0, reg, v])?,
            _ => Self::custom(p, &[0, reg, 0, v])?,
        }
        all(p, &[SCALE11])
    }

    fn find(p: &mut dyn Port) -> Option<Device> {
        all(p, &[DISABLE, SCALE11, SCALE11, SCALE11])?;
        let knock = info(p)?;
        if knock[0] != 0x3C || knock[1] != 0x03 || !matches!(knock[2], 0xC8 | 0) {
            return None;
        }
        let v = ask(p, 1)?;
        // Others answer with what a mouse would: settings and its rate.
        let real = v[0] != 0
            && (v[1] == 0
                || (v[0] & 0x0F >= 6 && v[1] & 0xAF == 0x0F && v[2] < 40)
                || !matches!(v[2], 200 | 100 | 80 | 60 | 40 | 20 | 10));
        if !real {
            return None;
        }
        let fw = word(v);
        let hw = if fw < 0x02_0030 || fw == 0x02_0600 {
            1
        } else {
            match v[0] & 0x0F {
                2 | 4 => 2,
                5 => 3,
                6..=15 => 4,
                _ => return None,
            }
        };
        // Two early ones whose pointer jumps.
        if matches!(fw, 0x02_0022 | 0x02_0600) {
            return None;
        }
        let caps = Self::query(p, hw, 2)?;
        let samples = if hw > 1 { Self::query(p, hw, 3)? } else { [0; 3] };
        if hw == 3 && samples[1] == 0x74 {
            return None;
        }
        let (mut x_max, mut y_max, mut aspect) = (576, 384, 256);
        match hw {
            1 => {}
            2 if matches!(fw, 0x02_0800 | 0x02_0B00 | 0x02_0030) => (x_max, y_max) = (1152, 768),
            2 => {
                let i = if fw > 0x02_0800 && fw < 0x02_0900 { 1 } else { 2 };
                let id = Self::query(p, hw, 0)?;
                let traces = (caps[1] as i32 - i, caps[2] as i32 - i);
                (x_max, y_max) = match fw {
                    _ if fw >> 16 == 0x14 && id[1] & 0x10 != 0 => {
                        (traces.0 * samples[1] as i32 / 2, traces.1 * samples[2] as i32 / 2)
                    }
                    0x04_0216 => (819, 405),
                    0x04_0219 | 0x04_0215 => (900, 500),
                    _ => (traces.0 * 64, traces.1 * 64),
                };
            }
            _ => {
                let id = Self::query(p, hw, 0)?;
                x_max = (id[0] as i32 & 0x0F) << 8 | id[1] as i32;
                y_max = (id[0] as i32 & 0xF0) << 4 | id[2] as i32;
            }
        }
        if x_max < 100 || y_max < 100 {
            return None;
        }
        let stick = caps[0] & 0x80 != 0;
        if hw == 4 {
            if let Some(r) = Self::query(p, hw, 4) {
                let dots = |v: u8| v as i32 * 10 + 790;
                aspect = 256 * dots(r[1] & 0x0F) / dots(r[1] >> 4);
            }
            // Some mix up the packets of the stick unless told otherwise.
            if stick && v[0] & 0x0F == 0x0F && v[2] <= 2 && v[2] != 0 {
                let body = Self::query(p, hw, 5)?;
                if body[..2] == [0x00, 0x11] && samples[0] == 0 && matches!(samples[1], 0x08 | 0x09 | 0x0D | 0x0E) {
                    Self::custom(p, &[0, 7, 0x10, 0x03])?;
                    all(p, &[SCALE11])?;
                }
            }
        }
        match hw {
            1 => {
                Self::set(p, hw, 0x10, 0x16)?;
                Self::set(p, hw, 0x11, 0x8F)?;
            }
            2 => {
                Self::set(p, hw, 0x10, 0x54)?;
                Self::set(p, hw, 0x11, 0x88)?;
                Self::set(p, hw, 0x21, 0x60)?;
            }
            3 => Self::set(p, hw, 0x10, 0x0B)?,
            _ => Self::set(p, hw, 0x07, 0x01)?,
        }
        all(p, &[ENABLE])?;
        let clickpad = hw >= 3 && fw & 0x1000 != 0;
        let e = Elantech {
            hw,
            fw,
            crc: fw & 0x4000 != 0,
            clickpad,
            stick,
            loose: v[0] & 0x0F == 7 && samples[1] == 0x2A,
            y_max,
            first: None,
            slots: [None; 5],
            there: 0,
        };
        let layout = Layout::surface(x_max, y_max, aspect, !clickpad);
        Some(Device::new("Elantech", fw, Kind::Elantech(e), if hw == 1 { 4 } else { 6 }, layout))
    }

    fn place(&self, b: &[u8]) -> (i32, i32) {
        let i = |k: usize| b[k] as i32;
        ((i(1) & 0x0F) << 8 | i(2), self.y_max - ((i(4) & 0x0F) << 8 | i(5)))
    }

    fn packet(&mut self, b: &[u8]) -> Got {
        // What they send to say that nothing has changed.
        if self.hw > 1 && b[1..] == [0xFF, 0xFF, 0x02, 0xFF, 0xFF] && matches!(b[0], 0x84 | 0xC4) {
            return Got::Nothing;
        }
        let i = |k: usize| b[k] as i32;
        let n = (b[0] >> 6) as usize;
        match self.hw {
            1 => {
                let old = self.fw < 0x02_0000;
                let (p1, p2) = if old { (b[0] >> 5 & 1, b[0] >> 4 & 1) } else { (b[0] >> 4 & 1, b[0] >> 5 & 1) };
                let odd = |v: u8, p: u8| v.count_ones() as u8 & 1 ^ 1 == p;
                if !odd(b[1], p1) || !odd(b[2], p2) || !odd(b[3], b[0] >> 2 & 1) {
                    return Got::Bad;
                }
                let n = if old { (b[1] >> 7) + (b[1] >> 4 & 3) } else { b[0] >> 6 };
                let (x, y) = ((i(1) & 0x0C) << 6 | i(2), self.y_max - ((i(1) & 3) << 8 | i(3)));
                Got::Fingers(together(n as usize, x, y), b[0] & 3)
            }
            2 => {
                let good = if self.fw >= 0x02_0800 {
                    b[0] & 0x0C == 0x04 && b[3] & 0x0F == 0x02
                } else if n == 2 {
                    b[0] & 0x0C == 0x0C && b[3] & 0x0E == 0x08
                } else {
                    b[0] & 0x3C == 0x3C && b[1] & 0xF0 == 0 && b[3] & 0x3E == 0x38 && b[4] & 0xF0 == 0
                };
                if !good {
                    return Got::Bad;
                }
                let fingers = if n == 2 {
                    let at = |k: usize| {
                        (((i(k) & 0x10) << 4 | i(k + 1)) << 2, self.y_max - (((i(k) & 0x20) << 3 | i(k + 2)) << 2))
                    };
                    let (p, q) = (at(0), at(3));
                    alloc::vec![(20, p.0, p.1), (21, q.0, q.1)]
                } else {
                    let (x, y) = self.place(b);
                    together(if n == 3 && b[3] & 0x80 != 0 { 4 } else { n }, x, y)
                };
                Got::Fingers(fingers, b[0] & 3)
            }
            3 => {
                let head = if self.crc {
                    match b[3] & 9 {
                        8 => true,
                        9 => false,
                        _ => return Got::Bad,
                    }
                } else if b[0] & 0x0C == 0x04 && b[3] & 0xCF == 0x02 {
                    true
                } else if b[0] & 0x0C == 0x0C && b[3] & 0xCE == 0x0C {
                    false
                } else if b[3] & 0x0F == 0x06 {
                    return self.stick_packet(b);
                } else {
                    return Got::Bad;
                };
                let at = self.place(b);
                let fingers = if n == 2 {
                    if head {
                        self.first = Some(at);
                        return Got::Nothing;
                    }
                    let Some(f) = self.first.take() else { return Got::Nothing };
                    alloc::vec![(20, f.0, f.1), (21, at.0, at.1)]
                } else {
                    together(n, at.0, at.1)
                };
                Got::Fingers(fingers, self.buttons(b[0]))
            }
            _ => {
                if self.stick && b[3] & 0x0F == 0x06 {
                    return self.stick_packet(b);
                }
                let good = if self.crc {
                    b[3] & 0x08 == 0
                } else {
                    b[3] & 0x1C == 0x10 && (self.loose || b[0] & 0x08 == 0)
                };
                if !good {
                    return Got::Bad;
                }
                match b[3] & 3 {
                    // Which fingers are there.
                    0 => {
                        self.there = b[1] & 0x1F;
                        for (k, s) in self.slots.iter_mut().enumerate() {
                            if b[1] >> k & 1 == 0 {
                                *s = None;
                            }
                        }
                    }
                    // Where one is.
                    1 => {
                        let at = self.place(b);
                        if let Some(s) = (b[3] as usize >> 5).checked_sub(1).and_then(|k| self.slots.get_mut(k)) {
                            *s = Some(at);
                        }
                    }
                    // How much one or two have moved.
                    2 => {
                        let weight = if b[0] & 0x10 != 0 { 5 } else { 1 };
                        for (who, k) in [(b[0], 1), (b[3], 4)] {
                            let slot = (who as usize >> 5).checked_sub(1).and_then(|k| self.slots.get_mut(k));
                            if let Some(Some(s)) = slot {
                                s.0 += b[k] as i8 as i32 * weight;
                                s.1 -= b[k + 1] as i8 as i32 * weight;
                            }
                        }
                    }
                    _ => return Got::Bad,
                }
                // Where the new ones are comes right after.
                if self.slots.iter().enumerate().any(|(k, s)| s.is_none() && self.there >> k & 1 != 0) {
                    return Got::Nothing;
                }
                let fingers = self.slots.iter().enumerate().filter_map(|(k, s)| s.map(|s| (k as i32, s.0, s.1))).collect();
                Got::Fingers(fingers, self.buttons(b[0]))
            }
        }
    }

    fn buttons(&self, b: u8) -> u8 {
        if self.clickpad {
            (b & 3 != 0) as u8
        } else {
            b & 7 & if self.hw == 4 { 7 } else { 3 }
        }
    }

    fn stick_packet(&self, b: &[u8]) -> Got {
        // The top bits of 1 and 2 are the opposite of the signs, in 4 and 5.
        let known = matches!([b[0] & !7, b[1], b[2], b[3]], [0x30, 0, 0, 0x06] | [0x20, 0x80, 0, 0x16] | [0x10, 0, 0x80, 0x26] | [0, 0x80, 0x80, 0x36]);
        if !known || b[4] == 0x80 || b[5] == 0x80 || b[1] >> 7 == b[4] >> 7 || b[2] >> 7 == b[5] >> 7 {
            return Got::Nothing;
        }
        let x = b[4] as i32 - (b[1] ^ 0x80) as i32 * 2;
        let down = (b[2] ^ 0x80) as i32 * 2 - b[5] as i32;
        Got::Stick(x, down, Some(b[0] & 7))
    }
}

// ---- ALPS ----

#[derive(Clone, Copy, PartialEq, Debug)]
enum Gen {
    V3,
    Rushmore,
    V5,
    V7,
    V8,
}

struct Alps {
    gen: Gen,
    /// The variant of V8 with finer sensors.
    plus: bool,
    clickpad: bool,
    stick: bool,
    /// Lines of the sensor each way, in the packets that count fingers.
    bits: (u32, u32),
    /// Packet that has to wait for the next one.
    held: Option<[u8; 6]>,
}

impl Alps {
    /// Three times the same, and what it says then.
    fn thrice(p: &mut dyn Port, c: u8) -> Option<[u8; 3]> {
        all(p, &[c, c, c])?;
        info(p)
    }

    fn enter(p: &mut dyn Port) -> Option<()> {
        let id = Self::thrice(p, WRAP)?;
        let known = id[0] == 0x73 || id[0] == 0x88 && (matches!(id[1], 7 | 8) || matches!(id[1] & 0xF0, 0xB0 | 0xC0));
        known.then_some(())
    }

    /// Four bits, each value a command.
    fn nibble(p: &mut dyn Port, n: u8) -> Option<()> {
        match n {
            0 => all(p, &[POLL]),
            1 => all(p, &[DEFAULTS]),
            2 => all(p, &[SCALE21]),
            3..=9 => all(p, &[RATE, [10, 20, 40, 60, 80, 100, 200][n as usize - 3]]),
            10 => {
                all(p, &[GET_ID])?;
                p.read().map(|_| ())
            }
            11..=14 => all(p, &[RES, n - 11]),
            _ => all(p, &[SCALE11]),
        }
    }

    fn at(p: &mut dyn Port, reg: u16) -> Option<()> {
        all(p, &[WRAP])?;
        (0..4).rev().try_for_each(|k| Self::nibble(p, (reg >> (4 * k) & 0xF) as u8))
    }

    fn get(p: &mut dyn Port, reg: u16) -> Option<u8> {
        Self::at(p, reg)?;
        let r = info(p)?;
        (u16::from_be_bytes([r[0], r[1]]) == reg).then_some(r[2])
    }

    /// Writes where it was left by `get` or `at`.
    fn put(p: &mut dyn Port, v: u8) -> Option<()> {
        Self::nibble(p, v >> 4)?;
        Self::nibble(p, v & 0xF)
    }

    fn set(p: &mut dyn Port, reg: u16, v: u8) -> Option<()> {
        Self::at(p, reg)?;
        Self::put(p, v)
    }

    fn change(p: &mut dyn Port, reg: u16, clear: u8, set: u8) -> Option<()> {
        let v = Self::get(p, reg)?;
        Self::put(p, v & !clear | set)
    }

    /// Runs commands with its registers open.
    fn inside<R>(p: &mut dyn Port, f: impl FnOnce(&mut dyn Port) -> Option<R>) -> Option<R> {
        let r = Self::enter(p).and_then(|_| f(p));
        all(p, &[STREAM])?;
        r
    }

    /// Switches the stick to the packets with its pressure, which come with those of the pad.
    fn start_stick(p: &mut dyn Port, base: u16) -> Option<()> {
        Self::inside(p, |p| Self::change(p, base + 8, 0, 1))?;
        let there = Self::thrice(p, SCALE21).is_some();
        let done = there.then(|| all(p, &[SCALE11, SCALE11, SCALE11, RATE, 0xC8, RATE, 0x14])).flatten();
        Self::inside(p, |p| Self::change(p, base + 8, 1, 0))?;
        done?;
        Self::inside(p, |p| Self::change(p, base + 8, 0, 2))
    }

    /// Size of the sensor, in tenths of a millimetre.
    fn size(p: &mut dyn Port, reg: u16) -> Option<(i32, i32)> {
        let low = |v: u8| ((v << 4) as i8 >> 4) as i32;
        let high = |v: u8| (v as i8 >> 4) as i32;
        let pitch = Self::get(p, reg)?;
        let lines = Self::get(p, reg + 1)?;
        Some(((50 + 2 * low(pitch)) * (16 + low(lines)), (36 + 2 * high(pitch)) * (12 + high(lines))))
    }

    fn find(p: &mut dyn Port) -> Option<Device> {
        all(p, &[RES, 0])?;
        let e6 = Self::thrice(p, SCALE11)?;
        if e6[0] & 0xF8 != 0 || e6[1] != 0 || !matches!(e6[2], 10 | 100) {
            return None;
        }
        all(p, &[RES, 0])?;
        let e7 = Self::thrice(p, SCALE21)?;
        all(p, &[RES, 0])?;
        let ec = Self::thrice(p, WRAP)?;
        all(p, &[STREAM])?;
        // The older ones only see one finger: as mice they even scroll by themselves.
        let gen = if e7 == [0x73, 0x03, 0x50] && ec[0] == 0x73 && matches!(ec[1], 1 | 2) {
            Gen::V5
        } else if ec[0] == 0x88 && matches!(ec[1] & 0xF0, 0xB0 | 0xC0) {
            Gen::V7
        } else if ec[0] == 0x88 && ec[1] == 8 {
            Gen::Rushmore
        } else if ec[0] == 0x88 && ec[1] == 7 && (0x90..=0x9D).contains(&ec[2]) {
            Gen::V3
        } else if matches!(e7, [0x73, 0x03, 0x14 | 0x28]) {
            Gen::V8
        } else {
            return None;
        };
        let version = word(ec);
        let mut a = Alps { gen, plus: e7[2] == 0x28, clickpad: false, stick: false, bits: (15, 11), held: None };
        let (mut x_max, mut y_max) = (2000, 1400);
        let mut size = (0, 0);
        let base = if gen == Gen::V3 { 0 } else { 0xC2C0 };
        if matches!(gen, Gen::V3 | Gen::Rushmore | Gen::V7) {
            a.stick = Self::inside(p, |p| Self::get(p, base + 8)).is_some_and(|v| v & 0x80 != 0);
            if a.stick && gen != Gen::V7 {
                // Without it, the pad still works.
                let _ = Self::start_stick(p, base);
            }
        }
        match gen {
            Gen::V3 => {
                Self::inside(p, |p| {
                    Self::change(p, 0x0004, 0, 0x06)?;
                    Self::change(p, 0x0006, 0, 0x01)?;
                    Self::change(p, 0x0007, 0, 0x01)?;
                    for (reg, v) in [(0x0144, 4), (0x0159, 3), (0x0163, 3), (0x0162, 4)] {
                        Self::change(p, reg, 0xFF, v)?;
                    }
                    Some(())
                })?;
                all(p, &[RATE, 100])?;
            }
            Gen::Rushmore => {
                a.bits = (16, 12);
                size = Self::inside(p, |p| {
                    Self::get(p, 0xC2D9)?;
                    Self::set(p, 0xC2CB, 0)?;
                    let size = Self::size(p, 0xC2DA)?;
                    Self::change(p, 0xC2C6, 0x02, 0)?;
                    Self::set(p, 0xC2C9, 0x64)?;
                    Self::change(p, 0xC2C4, 0, 0x02)?;
                    Some(size)
                })?;
            }
            Gen::V5 => {
                let lines = Self::inside(p, |p| {
                    all(p, &[WRAP, POLL, POLL, RATE, 10, RATE, 10])?;
                    info(p)
                })?[2] as u32;
                a.bits = (8 + (lines & 0xF), 1 + (lines >> 4));
                (x_max, y_max) = ((a.bits.0 as i32 - 1) * 64, (a.bits.1 as i32 - 1) * 64);
                all(p, &[STREAM, RATE, 0x64, RATE, 0x28])?;
            }
            Gen::V7 => {
                (x_max, y_max) = (0xFFF, 0x7FF);
                a.clickpad = ec[1] != 0xBA;
                size = Self::inside(p, |p| {
                    Self::get(p, 0xC2D9)?;
                    let size = Self::size(p, 0xC397)?;
                    Self::set(p, 0xC2C9, 0x64)?;
                    Self::change(p, 0xC2C4, 0, 0x02)?;
                    Some(size)
                })?;
            }
            Gen::V8 => {
                all(p, &[POLL, POLL])?;
                let one = info(p)?;
                all(p, &[STREAM, STREAM])?;
                let zero = info(p)?;
                let (lines, pitch);
                if a.plus {
                    lines = (15 + (zero[2] as i32 & 0xF), 4 + (zero[2] as i32 >> 4));
                    pitch = (37 + (zero[1] as i32 & 0xF), 37 + (zero[1] as i32 >> 4));
                    (x_max, y_max) = (lines.0 * 128, lines.1 * 128);
                    a.clickpad = one[0] & 2 != 0;
                    a.stick = zero[0] & 0x10 != 0;
                    if !a.stick {
                        a.stick = matches!(Self::inside(p, |p| Self::get(p, 0xD7)), Some(0x0C | 0x1D));
                    }
                } else {
                    lines = (6 + (one[0] as i32 & 0xF), 6 + (one[0] as i32 >> 4));
                    pitch = (50 + (one[2] as i32 >> 2 & 7), 50 + (one[2] as i32 >> 5));
                    (x_max, y_max) = (lines.0 * 256, lines.1 * 256);
                    a.clickpad = one[1] & 8 != 0;
                }
                size = (lines.0 * pitch.0, lines.1 * pitch.1);
                all(p, &[STREAM, STREAM, RATE, 0x64, RATE, 0x28, STREAM])?;
                Self::inside(p, |p| Self::set(p, 0x001D, 0x20))?;
            }
        }
        all(p, &[ENABLE])?;
        if x_max < 100 || y_max < 100 {
            return None;
        }
        let aspect = if size.0 > 0 && size.1 > 0 {
            (256 * size.1 as i64 * x_max as i64 / (size.0 as i64 * y_max as i64)) as i32
        } else {
            256
        };
        let layout = Layout::surface(x_max, y_max, aspect, !a.clickpad);
        Some(Device::new("ALPS", version, Kind::Alps(a), 6, layout))
    }

    fn mouse_too(&self) -> bool {
        self.gen != Gen::V8
    }

    fn packet(&mut self, b: &[u8]) -> Got {
        let b: [u8; 6] = [b[0], b[1], b[2], b[3], b[4], b[5]];
        let i = |k: usize| b[k] as i32;
        match self.gen {
            Gen::V3 | Gen::Rushmore => {
                if b[0] & 0x8F != 0x8F || b[1..].iter().any(|v| v & 0x80 != 0) {
                    return if self.gen == Gen::Rushmore && b[0] & 0x8F == 0x8F && !b[1..5].iter().any(|v| v & 0x80 != 0) {
                        Got::Nothing
                    } else {
                        Got::Bad
                    };
                }
                if b[5] == 0x3F {
                    if !self.stick || b[0] & 0x40 == 0 || (b[1], b[2], b[4]) == (0x7F, 0x7F, 0x7F) {
                        return Got::Nothing;
                    }
                    let x = ((b[0] & 0x20) << 2 | b[1] & 0x7F) as i8 as i32 / 8;
                    let y = ((b[0] & 0x10) << 3 | b[2] & 0x7F) as i8 as i32 / 8;
                    return Got::Stick(x, -y, Some(b[3] & 7));
                }
                self.counted(b)
            }
            Gen::V5 => {
                if b[0] & 0xD8 != 0xC8 {
                    return Got::Bad;
                }
                self.counted(b)
            }
            Gen::V7 => {
                if b[0] & 0x48 != 0x48 || b[2] & 0x40 == 0 || b[3] & 0x48 != 0x48 || b[5] & 0x40 != 0 {
                    return Got::Bad;
                }
                if b[0] == 0x48 && b[4] & 0x47 == 0x06 {
                    if !self.stick {
                        return Got::Nothing;
                    }
                    let x = (b[2] & 0xBF | (b[3] & 0x10) << 2) as i8 as i32;
                    let y = (b[3] & 7 | b[4] & 0xB8 | (b[3] & 0x20) << 1) as i8 as i32;
                    // Up is positive there, as in any PS/2 mouse.
                    return Got::Stick(x, -y, Some(b[1] & 7));
                }
                self.v7(b)
            }
            Gen::V8 => {
                if b[0] & 0x18 != 0x18 || b[3] & 0x08 == 0 || b[5] & 0x10 != 0 {
                    return Got::Bad;
                }
                let buttons = |b: &[u8; 6]| if self.clickpad { b[0] >> 5 & 1 } else { b[0] >> 5 & 7 };
                match b[3] & 0x30 {
                    0 => {
                        self.held = None;
                        if (b[0], b[1], b[2], b[3] & 0x88, b[4], b[5]) == (0x18, 0x10, 0, 8, 0x10, 0) {
                            return Got::Fingers(Vec::new(), 0);
                        }
                        let x = i(0) & 7 | i(1) << 3 & 0x78 | i(1) << 2 & 0x380 | i(2) << 5 & 0x1C00;
                        let y = i(2) & 0xF | i(3) >> 2 & 0x30 | i(4) << 6 & 0x3C0 | i(4) << 5 & 0xC00;
                        let z = i(5) & 0xF | i(5) >> 1 & 0x70 | i(4) & 0x80;
                        Got::Fingers(together((z * 2 & 0x7F != 0) as usize, x, y), buttons(&b))
                    }
                    0x20 => {
                        if !self.stick {
                            return Got::Nothing;
                        }
                        let x = ((b[0] & 1) << 7 | b[1] & 0x7F) as i8 as i32;
                        let y = ((b[3] & 1) << 7 | b[2] & 0x7F) as i8 as i32;
                        Got::Stick(x, -y, Some(b[0] >> 5 & 7))
                    }
                    0x10 => {
                        // With more than two, the rest come in the next packet.
                        if b[2] & 0x10 != 0 {
                            self.held = Some(b);
                            return Got::Nothing;
                        }
                        self.held = None;
                        let (p, q) = (self.v8(&b, 0), self.v8(&b, 3));
                        Got::Fingers(alloc::vec![(20, p.0, p.1), (21, q.0, q.1)], buttons(&b))
                    }
                    _ => {
                        let Some(h) = self.held.take() else { return Got::Nothing };
                        let mut f: Vec<(i32, i32, i32)> = Vec::new();
                        for (k, at) in [self.v8(&h, 0), self.v8(&h, 3), self.v8(&b, 0), self.v8(&b, 3)].into_iter().enumerate() {
                            // The fourth place says so when it is empty.
                            let none = match (self.plus, self.clickpad) {
                                (false, false) => (8160, 4080),
                                (false, true) => (8176, 4088),
                                (true, false) => (4080, 4080),
                                (true, true) => (4088, 4088),
                            };
                            if k < 3 || at != none {
                                f.push((30 + k as i32, at.0, at.1));
                            }
                        }
                        Got::Fingers(f, buttons(&b))
                    }
                }
            }
        }
    }

    /// One of the two fingers of a packet of V8.
    fn v8(&self, b: &[u8; 6], k: usize) -> (i32, i32) {
        let i = |n: usize| b[k + n] as i32;
        let mut y = i(1) << 3 & 0x10 | i(2) << 5 & 0x1E0 | i(2) << 4 & 0xE00;
        let mut x = if self.plus { i(0) << 4 & 0x70 | i(1) << 4 & 0xF80 } else { i(0) << 5 & 0xE0 | i(1) << 5 & 0x1F00 };
        if self.clickpad {
            x |= if self.plus { i(0) >> 4 & 8 } else { i(0) >> 3 & 0x10 };
            y |= i(0) >> 3 & 8;
        }
        (x, y)
    }

    fn v7(&mut self, b: [u8; 6]) -> Got {
        let i = |k: usize| b[k] as i32;
        let two = b[4] & 0x40 != 0;
        let more = !two && b[4] & 1 != 0;
        if !two && !more {
            return if b[0] & 0x10 != 0 && b[4] & 0x43 == 0 {
                Got::Nothing
            } else if b[1] == 0 && b[4] == 0 {
                Got::Fingers(Vec::new(), 0)
            } else {
                Got::Nothing
            };
        }
        let p = ((i(2) & 0x80) << 4 | (i(2) & 0x3F) << 5 | (i(3) & 0x30) >> 1 | i(3) & 7, i(1) << 3 | i(0) & 7);
        let mut q = ((i(3) & 0x80) << 4 | (i(4) & 0x80) << 3 | (i(4) & 0x3F) << 4, (i(5) & 0x80) << 3 | (i(5) & 0x3F) << 4);
        if two {
            q = (q.0 & !0xF, q.1 | 0xF);
            if q == (0xFF0, 0x7FF) {
                q.0 = 0;
            }
        } else {
            q = (q.0 & !0x3F, q.1 & !0x20 | (i(4) & 2) << 4 | 0x1F);
        }
        let turn = |a: (i32, i32)| (a.0, 0x7FF - a.1);
        let (p, q) = (turn(p), turn(q));
        // An empty place is all zeros.
        let seen: Vec<(i32, i32, i32)> =
            [(20, p.0, p.1), (21, q.0, q.1)].into_iter().filter(|f| (f.1, f.2) != (0, 0)).collect();
        let mut buttons = b[0] >> 7;
        let mut resting = 0;
        if self.clickpad {
            resting = (b[0] >> 5 & 1) + (b[0] >> 4 & 1);
        } else {
            buttons |= (b[0] >> 5 & 1) << 1 | (b[0] >> 4 & 1) << 2;
        }
        let n = if two { seen.len() } else { 3 + (b[5] & 3) as usize } + resting as usize;
        let fingers = match seen.first() {
            Some(f) if n > seen.len() => together(n.min(5), f.1, f.2),
            _ => seen,
        };
        Got::Fingers(fingers, buttons)
    }

    /// The generations that tell one place, and with more fingers, in a second packet, which lines
    /// of the sensor are touched.
    fn counted(&mut self, b: [u8; 6]) -> Got {
        let i = |k: usize| b[k] as i32;
        let (first, second) = match self.gen {
            Gen::V3 => (b[4] & 0x40 != 0, b[0] & 0x40 != 0),
            Gen::Rushmore => (b[4] & 0x40 != 0, b[5] & 0x40 != 0),
            _ => (b[0] & 2 != 0, b[0] & 0x20 != 0),
        };
        if second {
            // Its first half was lost: the next one tells it again.
            let Some(h) = self.held.take() else { return Got::Nothing };
            let (n, lines) = match self.gen {
                Gen::V5 => {
                    let v = i(1) as u64 & 0x7F
                        | (i(2) as u64 & 0x7F) << 7
                        | (i(4) as u64 & 0x7F) << 14
                        | (i(5) as u64 & 0x7F) << 21
                        | (i(3) as u64 & 7) << 28
                        | (i(3) as u64 & 0x70) << 27
                        | (i(0) as u64 & 1) << 34;
                    let y = v & ((1 << self.bits.1) - 1);
                    let x = v >> self.bits.1 & ((1 << self.bits.0) - 1);
                    ((b[0] & 6) >> 1 | (b[0] & 0x10) >> 2, x != 0 && y != 0)
                }
                _ => {
                    let x = i(4) & 0x7E | i(1) & 0x7F | i(0) & 0x30 | if self.gen == Gen::Rushmore { i(5) & 0x10 } else { 0 };
                    let y = i(3) & 0x70 | i(2) & 0x7F | i(4) & 1 | if self.gen == Gen::Rushmore { i(5) & 0x20 } else { 0 };
                    let n = if self.gen == Gen::V3 { b[5] & 3 } else { (b[5] & 3).max(b[5] >> 2 & 3) };
                    (n + 1, x != 0 && y != 0)
                }
            };
            return self.place(h, if lines { n as usize } else { 0 });
        }
        if first && self.held.is_none() {
            self.held = Some(b);
            return Got::Nothing;
        }
        self.held = None;
        self.place(b, 0)
    }

    /// `n` fingers where that packet says; 0 if it is not known how many.
    fn place(&self, b: [u8; 6], n: usize) -> Got {
        let i = |k: usize| b[k] as i32;
        let (x, y, z) = if self.gen == Gen::V5 {
            (i(1) & 0x7F | (i(4) & 0x0F) << 7, i(2) & 0x7F | (i(4) & 0xF0) << 3, if b[0] & 4 != 0 { 0 } else { i(5) & 0x7F })
        } else {
            ((i(1) & 0x7F) << 4 | (i(4) & 0x30) >> 2 | (i(0) & 0x30) >> 4, (i(2) & 0x7F) << 4 | i(4) & 0x0F, i(5) & 0x7F)
        };
        if x != 0 && y != 0 && z == 0 {
            // Left over from a finger that is leaving.
            return Got::Nothing;
        }
        let n = if z == 0 { 0 } else { n.clamp(1, 5) };
        // Those of the stick come apart, in the same byte.
        Got::Fingers(together(n, x, y), b[3] & 7 | b[3] >> 4 & 7)
    }
}

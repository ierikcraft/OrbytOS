//! USB HID keyboards, mice, tablets and touch screens.
//!
//! Mice are read with their own report descriptor when it makes sense; otherwise, and for
//! keyboards, the device is switched to the boot protocol (fixed 8-byte keyboard reports, 3-4 byte
//! mouse reports), one interrupt-IN transfer is kept queued and every report is turned
//! into the same input events as the PS/2 devices: keyboard usages become PS/2 set-1
//! scancodes (so keyboard layouts, Shift/Caps/AltGr all work the same), mouse reports
//! become relative motion. Keys held down repeat in software, as USB keyboards do not
//! repeat by themselves.

use alloc::vec::Vec;

use super::xhci::{DmaBuf, Event, UsbDevice, Xhci};
use crate::hid_keys::{KeyLayout, MediaLayout};
use crate::i2c_hid::Pointer;
use crate::{ps2, serial_println, timer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Keyboard,
    Mouse,
}

/// One keyboard or mouse. A device can hold several: a wireless receiver is usually both.
struct Unit {
    kind: Kind,
    dci: u8,
    /// Room for the reports asked for, `stride` bytes each, and the order for each one.
    buf: DmaBuf,
    stride: usize,
    asked: [u64; DEPTH],
    errors: u8,
    /// How to read a mouse's own reports; without it they are the fixed ones (boot protocol).
    layout: Option<Pointer>,
    /// Bytes to ask for.
    size: usize,
    keys: Keys,
    /// How to read a keyboard without the fixed reports.
    map: Option<KeyLayout>,
    /// Its volume and brightness keys.
    media: Option<MediaLayout>,
}

/// Reports asked for in advance. With only one, a mouse that moves while nobody looks loses the
/// motion, and the pointer feels heavy.
const DEPTH: usize = 8;

/// A keyboard: turns its fixed reports into key presses.
#[derive(Default)]
pub(crate) struct Keys {
    prev: [u8; 8],
    /// Key being auto-repeated: (usage, next repeat time).
    repeat: Option<(u8, u64)>,
}

pub struct HidDev {
    pub hc: usize,
    pub dev: UsbDevice,
    units: Vec<Unit>,
}

/// A HID interface found in a configuration descriptor.
pub struct HidIf {
    pub iface: u8,
    /// Kind it declares, if it has a boot protocol.
    pub boot: Option<Kind>,
    pub ep_addr: u8,
    pub mps: u16,
    pub interval: u8,
    /// Length of its report descriptor.
    pub report_len: u16,
}

/// Every HID interface with an interrupt-IN endpoint.
pub fn parse(config: &[u8]) -> Vec<HidIf> {
    let mut out: Vec<HidIf> = Vec::new();
    let mut cur: Option<(u8, Option<Kind>, u16)> = None;
    for d in super::descriptors(config) {
        match d[1] {
            4 if d.len() >= 9 => {
                cur = (d[5] == 3 && d[3] == 0).then(|| {
                    let boot = match (d[6], d[7]) {
                        (1, 1) => Some(Kind::Keyboard),
                        (1, 2) => Some(Kind::Mouse),
                        _ => None,
                    };
                    (d[2], boot, 0)
                });
            }
            0x21 if d.len() >= 9 => {
                if let Some(c) = cur.as_mut() {
                    c.2 = u16::from_le_bytes([d[7], d[8]]);
                }
            }
            5 if d.len() >= 7 && d[2] & 0x80 != 0 && d[3] & 3 == 3 => {
                if let Some((iface, boot, report_len)) = cur.take() {
                    let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                    out.push(HidIf { iface, boot, ep_addr: d[2], mps, interval: d[6], report_len });
                }
            }
            _ => {}
        }
    }
    out
}

/// xHCI endpoint interval (period = 2^n × 125 µs) from bInterval and the port speed.
pub fn xhci_interval(speed: u8, b_interval: u8) -> u8 {
    match speed {
        // full / low speed: bInterval in 1 ms frames
        1 | 2 => {
            let us = (b_interval.max(1) as u32) * 8;
            (31 - us.leading_zeros()).clamp(3, 10) as u8
        }
        // high / super speed: 2^(bInterval-1) microframes
        _ => b_interval.clamp(1, 16) - 1,
    }
}

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice, ifs: Vec<HidIf>) -> Result<HidDev, (UsbDevice, &'static str)> {
    let cfg = dev.config.get(5).copied().unwrap_or(1);
    if let Err(e) = hc.control_out(&mut dev, 0x00, 0x09, cfg as u16, 0, &[]) {
        return Err((dev, e));
    }
    let mut units: Vec<Unit> = Vec::new();
    for i in ifs {
        // Mice describe their reports: extra buttons, wheels and 16-bit motion only fit there.
        let mut layout = None;
        let mut map = None;
        let mut media = None;
        if i.boot != Some(Kind::Keyboard) && (1..=4096).contains(&i.report_len) {
            let mut desc = alloc::vec![0u8; i.report_len as usize];
            if let Ok(n) = hc.control_in(&mut dev, 0x81, 6, 0x2200, i.iface as u16, &mut desc) {
                let desc = &desc[..n.min(desc.len())];
                layout = Pointer::new(desc);
                map = if i.boot.is_none() { KeyLayout::new(desc) } else { None };
                media = MediaLayout::new(desc);
            }
        }
        let Some(kind) = i.boot.or(layout.as_ref().map(|_| Kind::Mouse)).or((map.is_some() || media.is_some()).then_some(Kind::Keyboard)) else { continue };
        if i.boot.is_some() {
            // SET_PROTOCOL: 0 = fixed reports, 1 = its own. Some devices refuse, harmlessly.
            let _ = hc.control_out(&mut dev, 0x21, 0x0B, layout.is_some() as u16, i.iface as u16, &[]);
        }
        let _ = hc.control_out(&mut dev, 0x21, 0x0A, 0, i.iface as u16, &[]); // SET_IDLE
        // What a precision touchpad needs to say where the fingers are.
        for (id, mut v) in layout.as_ref().map_or(Vec::new(), |l| l.settings()) {
            if id != 0 {
                v.insert(0, id);
            }
            if let Err(e) = hc.control_out(&mut dev, 0x21, 0x09, 0x0300 | id as u16, i.iface as u16, &v) {
                serial_println!("[USB] touchpad: ajuste {} no aceptado: {}", id, e);
            }
        }
        let mps = i.mps.clamp(3, 1024);
        let size = layout.as_ref().map_or(0, |l| l.bytes()).max(if map.is_some() || media.is_some() { 32 } else { 1 }).next_multiple_of(mps as usize).min(1024);
        let interval = xhci_interval(dev.speed, i.interval);
        let dci = match hc.add_endpoint(&mut dev, i.ep_addr, 7, mps, 0, interval, mps as u32, 16) {
            Ok(d) => d,
            Err(e) => {
                serial_println!("[USB] HID, interfaz {}: {}", i.iface, e);
                continue;
            }
        };
        let stride = size.next_power_of_two().max(64);
        let Some(buf) = DmaBuf::new(stride * DEPTH, stride * DEPTH) else { continue };
        serial_println!("[USB] HID, interfaz {}: informes de {} bytes cada {} us", i.iface, size, 125u32 << interval);
        units.push(Unit { kind, dci, buf, stride, asked: [0; DEPTH], errors: 0, layout, size, keys: Keys::default(), map, media });
    }
    if units.is_empty() {
        return Err((dev, "no es un teclado ni un ratón"));
    }
    let mut d = HidDev { hc: h, dev, units };
    for u in d.units.iter_mut() {
        u.queue_all(hc, &mut d.dev);
    }
    serial_println!("[USB] {} USB listo (puerto {})", d.what(), d.dev.port);
    Ok(d)
}

impl HidDev {
    pub fn what(&self) -> &'static str {
        let has = |k| self.units.iter().any(|u| u.kind == k);
        match (has(Kind::Keyboard), has(Kind::Mouse)) {
            (true, true) => "teclado y ratón",
            (true, false) => "teclado",
            _ => self.units.iter().find_map(|u| u.layout.as_ref()).map_or("ratón", |l| l.what()),
        }
    }

    /// Whether a transfer event belongs to this device.
    pub fn owns(&self, slot: u8, ep: u8) -> bool {
        self.dev.slot == slot && self.units.iter().any(|u| u.dci == ep)
    }

    /// Handles the completion of a queued report transfer and queues the next one.
    pub fn on_event(&mut self, hc: &mut Xhci, e: &Event) {
        let Some(u) = self.units.iter_mut().find(|u| u.dci == e.ep()) else { return };
        if quick(e) {
            u.errors = 0;
            if let Some(k) = u.asked.iter().position(|&a| a == e.ptr) {
                u.report(k * u.stride, u.size.saturating_sub(e.residual() as usize));
                u.queue(hc, &mut self.dev, k);
            }
        } else {
            // Unplugged devices fail like this until the port says so.
            u.errors = u.errors.saturating_add(1);
            if u.errors > 5 {
                return;
            }
            hc.recover_endpoint(&mut self.dev, u.dci);
            u.queue_all(hc, &mut self.dev);
        }
    }

    /// Software key repeat; call often.
    pub fn tick(&mut self) {
        for u in self.units.iter_mut() {
            u.tick();
        }
    }
}

/// A report that arrived well: handling it takes no time. Errors do.
pub(super) fn quick(e: &Event) -> bool {
    e.code() == 1 || e.code() == 13
}

impl Unit {
    fn queue_all(&mut self, hc: &mut Xhci, dev: &mut UsbDevice) {
        for k in 0..DEPTH {
            self.queue(hc, dev, k);
        }
    }

    fn queue(&mut self, hc: &mut Xhci, dev: &mut UsbDevice, k: usize) {
        let p = self.buf.phys() + (k * self.stride) as u64;
        let (dw2, dw3) = Xhci::trb_normal(self.size as u32);
        if let Some(r) = dev.rings[self.dci as usize].as_mut() {
            self.asked[k] = r.push(p as u32, (p >> 32) as u32, dw2, dw3);
            hc.ring_doorbell(dev.slot, self.dci);
        }
    }

    fn report(&mut self, at: usize, got: usize) {
        if let Some(m) = self.media.as_mut() {
            m.report(self.buf.slice(at, got)).into_iter().for_each(crate::laptop::press_usage);
        }
        if let Some(r) = self.map.as_mut().and_then(|m| m.report(self.buf.slice(at, got))) {
            self.keys.report(r);
            return;
        }
        if let Some(l) = self.layout.as_mut() {
            l.report(self.buf.slice(at, got));
            return;
        }
        if self.map.is_some() || self.media.is_some() {
            return;
        }
        let got = got.min(8);
        let mut r = [0u8; 8];
        r[..got].copy_from_slice(self.buf.slice(at, got));
        match self.kind {
            Kind::Keyboard if got >= 3 => self.keys.report(r),
            Kind::Mouse if got >= 3 => {
                let wheel = if got >= 4 { r[3] as i8 as i32 } else { 0 };
                ps2::inject_mouse(r[1] as i8 as i32, r[2] as i8 as i32, r[0], wheel);
            }
            _ => {}
        }
    }

    /// Software key repeat, and what touchpads leave for later; call often.
    pub fn tick(&mut self) {
        if let Some(l) = self.layout.as_mut() {
            l.tick();
        }
        self.keys.tick();
    }
}

impl Keys {
    pub(crate) fn report(&mut self, r: [u8; 8]) {
        // Rollover error report (all 0x01): ignore.
        if r[2] == 1 {
            return;
        }
        let mut out: Vec<u8> = Vec::new();
        // Modifiers: one bit per key.
        const MODS: [(u8, bool); 8] = [(0x1D, false), (0x2A, false), (0x38, false), (0x5B, true), (0x1D, true), (0x36, false), (0x38, true), (0x5C, true)];
        let changed = r[0] ^ self.prev[0];
        for (bit, &(sc, ext)) in MODS.iter().enumerate() {
            if changed & (1 << bit) != 0 {
                let down = r[0] & (1 << bit) != 0;
                if ext {
                    out.push(0xE0);
                }
                out.push(if down { sc } else { sc | 0x80 });
            }
        }
        // Released keys, then pressed ones.
        for &u in &self.prev[2..] {
            if u > 3 && !r[2..].contains(&u) {
                emit(&mut out, u, false);
                if self.repeat.map(|(k, _)| k) == Some(u) {
                    self.repeat = None;
                }
            }
        }
        for &u in &r[2..] {
            if u > 3 && !self.prev[2..].contains(&u) {
                emit(&mut out, u, true);
                self.repeat = Some((u, timer::uptime_ms() + 500));
            }
        }
        self.prev = r;
        if !out.is_empty() {
            ps2::inject_set1(&out);
        }
    }

    pub(crate) fn tick(&mut self) {
        if let Some((u, at)) = self.repeat {
            let now = timer::uptime_ms();
            if now >= at {
                let mut out = Vec::new();
                emit(&mut out, u, true);
                ps2::inject_set1(&out);
                self.repeat = Some((u, now + 33));
            }
        }
    }
}

fn emit(out: &mut Vec<u8>, usage: u8, down: bool) {
    if let Some((sc, ext)) = usage_to_set1(usage) {
        if ext {
            out.push(0xE0);
        }
        out.push(if down { sc } else { sc | 0x80 });
    }
}

/// USB HID keyboard usage (page 7) -> PS/2 set-1 scancode (and whether it has the E0 prefix).
fn usage_to_set1(u: u8) -> Option<(u8, bool)> {
    const LETTERS: [u8; 26] = [
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13, 0x1F,
        0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    let plain = |s: u8| Some((s, false));
    let ext = |s: u8| Some((s, true));
    match u {
        0x04..=0x1D => plain(LETTERS[(u - 0x04) as usize]),
        0x1E..=0x26 => plain(u - 0x1E + 0x02), // 1..9
        0x27 => plain(0x0B),                   // 0
        0x28 => plain(0x1C),
        0x29 => plain(0x01),
        0x2A => plain(0x0E),
        0x2B => plain(0x0F),
        0x2C => plain(0x39),
        0x2D => plain(0x0C),
        0x2E => plain(0x0D),
        0x2F => plain(0x1A),
        0x30 => plain(0x1B),
        0x31 | 0x32 => plain(0x2B),
        0x33 => plain(0x27),
        0x34 => plain(0x28),
        0x35 => plain(0x29),
        0x36 => plain(0x33),
        0x37 => plain(0x34),
        0x38 => plain(0x35),
        0x39 => plain(0x3A),
        0x3A..=0x43 => plain(u - 0x3A + 0x3B), // F1..F10
        0x44 => plain(0x57),
        0x45 => plain(0x58),
        0x47 => plain(0x46),
        0x49 => ext(0x52),
        0x4A => ext(0x47),
        0x4B => ext(0x49),
        0x4C => ext(0x53),
        0x4D => ext(0x4F),
        0x4E => ext(0x51),
        0x4F => ext(0x4D),
        0x50 => ext(0x4B),
        0x51 => ext(0x50),
        0x52 => ext(0x48),
        0x53 => plain(0x45),
        0x54 => ext(0x35),
        0x55 => plain(0x37),
        0x56 => plain(0x4A),
        0x57 => plain(0x4E),
        0x58 => ext(0x1C),
        0x59 => plain(0x4F),
        0x5A => plain(0x50),
        0x5B => plain(0x51),
        0x5C => plain(0x4B),
        0x5D => plain(0x4C),
        0x5E => plain(0x4D),
        0x5F => plain(0x47),
        0x60 => plain(0x48),
        0x61 => plain(0x49),
        0x62 => plain(0x52),
        0x63 => plain(0x53),
        0x64 => plain(0x56),
        0x65 => ext(0x5D),
        _ => None,
    }
}

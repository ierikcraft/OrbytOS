//! USB HID keyboards and mice (boot protocol).
//!
//! The device is switched to the boot protocol (fixed 8-byte keyboard reports, 3-4 byte
//! mouse reports), one interrupt-IN transfer is kept queued and every report is turned
//! into the same input events as the PS/2 devices: keyboard usages become PS/2 set-1
//! scancodes (so keyboard layouts, Shift/Caps/AltGr all work the same), mouse reports
//! become relative motion. Keys held down repeat in software, as USB keyboards do not
//! repeat by themselves.

use alloc::vec::Vec;

use super::xhci::{DmaBuf, UsbDevice, Xhci};
use crate::{ps2, serial_println, timer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Keyboard,
    Mouse,
}

pub struct HidDev {
    pub hc: usize,
    pub dev: UsbDevice,
    pub kind: Kind,
    dci: u8,
    mps: u16,
    buf: DmaBuf,
    trb: u64,
    prev: [u8; 8],
    /// Key being auto-repeated: (usage, next repeat time).
    repeat: Option<(u8, u64)>,
}

/// Interface of a boot keyboard or mouse found in a configuration descriptor.
pub struct BootIf {
    pub iface: u8,
    pub kind: Kind,
    pub ep_addr: u8,
    pub mps: u16,
    pub interval: u8,
}

/// Finds the first boot-protocol keyboard or mouse interface and its interrupt-IN endpoint.
pub fn parse(config: &[u8]) -> Option<BootIf> {
    let mut i = 0;
    let mut cur: Option<(u8, Kind)> = None;
    while i + 2 <= config.len() {
        let len = config[i] as usize;
        if len < 2 || i + len > config.len() {
            break;
        }
        let d = &config[i..i + len];
        match d[1] {
            4 if len >= 9 => {
                cur = match (d[5], d[6], d[7]) {
                    (3, 1, 1) => Some((d[2], Kind::Keyboard)),
                    (3, 1, 2) => Some((d[2], Kind::Mouse)),
                    _ => None,
                };
            }
            5 if len >= 7 => {
                if let Some((iface, kind)) = cur {
                    if d[2] & 0x80 != 0 && d[3] & 3 == 3 {
                        return Some(BootIf {
                            iface,
                            kind,
                            ep_addr: d[2],
                            mps: u16::from_le_bytes([d[4], d[5]]) & 0x7FF,
                            interval: d[6],
                        });
                    }
                }
            }
            _ => {}
        }
        i += len;
    }
    None
}

/// xHCI endpoint interval (period = 2^n × 125 µs) from bInterval and the port speed.
fn xhci_interval(speed: u8, b_interval: u8) -> u8 {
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

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice, b: BootIf) -> Result<HidDev, (UsbDevice, &'static str)> {
    let cfg = dev.config.get(5).copied().unwrap_or(1);
    if let Err(e) = hc.control_out(&mut dev, 0x00, 0x09, cfg as u16, 0, &[]) {
        return Err((dev, e));
    }
    // SET_PROTOCOL(boot) and SET_IDLE(0); some devices stall these harmlessly.
    let _ = hc.control_out(&mut dev, 0x21, 0x0B, 0, b.iface as u16, &[]);
    let _ = hc.control_out(&mut dev, 0x21, 0x0A, 0, b.iface as u16, &[]);
    let mps = b.mps.clamp(3, 64);
    let interval = xhci_interval(dev.speed, b.interval);
    let dci = match hc.add_endpoint(&mut dev, b.ep_addr, 7, mps, 0, interval, mps as u32, 16) {
        Ok(d) => d,
        Err(e) => return Err((dev, e)),
    };
    let Some(buf) = DmaBuf::new(64, 64) else {
        return Err((dev, "sin memoria"));
    };
    let mut h = HidDev { hc: h, dev, kind: b.kind, dci, mps, buf, trb: 0, prev: [0; 8], repeat: None };
    h.queue(hc);
    serial_println!("[USB] {} USB listo (puerto {})", if h.kind == Kind::Keyboard { "teclado" } else { "ratón" }, h.dev.port);
    Ok(h)
}

impl HidDev {
    fn queue(&mut self, hc: &mut Xhci) {
        let p = self.buf.phys();
        let (dw2, dw3) = Xhci::trb_normal(self.mps as u32);
        if let Some(r) = self.dev.rings[self.dci as usize].as_mut() {
            self.trb = r.push(p as u32, (p >> 32) as u32, dw2, dw3);
            hc.ring_doorbell(self.dev.slot, self.dci);
        }
    }

    /// Whether a transfer event belongs to this device.
    pub fn owns(&self, slot: u8, ep: u8) -> bool {
        self.dev.slot == slot && self.dci == ep
    }

    /// Handles the completion of the queued report transfer and queues the next one.
    pub fn on_event(&mut self, hc: &mut Xhci, code: u8, residual: u32) {
        if code == 1 || code == 13 {
            let got = (self.mps as usize).saturating_sub(residual as usize).min(8);
            let mut r = [0u8; 8];
            r[..got].copy_from_slice(self.buf.slice(0, got));
            match self.kind {
                Kind::Keyboard if got >= 3 => self.keyboard(r),
                Kind::Mouse if got >= 3 => {
                    let wheel = if got >= 4 { r[3] as i8 as i32 } else { 0 };
                    ps2::inject_mouse(r[1] as i8 as i32, r[2] as i8 as i32, r[0], wheel);
                }
                _ => {}
            }
        }
        self.queue(hc);
    }

    fn keyboard(&mut self, r: [u8; 8]) {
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

    /// Software key repeat; call often.
    pub fn tick(&mut self) {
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

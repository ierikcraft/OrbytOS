//! What the RTL8723DE does its own way: it is of an older family, with a small processor that takes
//! its program through a window, only 2.4 GHz, one radio with two ways out to the antennas, and a
//! radio that is measured from here and not by the program of the card.

use super::*;

/// Registers that turn on the converters, all with the same value while measuring.
const CONVERTERS: [u64; 16] = [
    0x85C, 0xE6C, 0xE70, 0xE74, 0xE78, 0xE7C, 0xE80, 0xE84, 0xE88, 0xE8C, 0xED0, 0xED4, 0xED8, 0xEDC, 0xEE0, 0xEEC,
];
const ALSO_KEPT: [u64; 10] = [0x40, 0xC04, 0xC08, 0x874, 0xB68, 0xB6C, 0x870, 0x860, 0x864, 0xA04];

/// One of its two ways out, and what changes when it is measured.
struct Way {
    switch: u32,
    door: u32,
    pad: u32,
    gain: u32,
    tank: u32,
    tone: u32,
    sel: (u32, u32),
    points: u32,
}
const WAYS: [Way; 2] = [
    Way { switch: 0x9900_0000, door: 0xEF, pad: 0xDF, gain: 0x56, tank: 0x54, tone: 0x8214_019F, sel: (0xE0D, 0x60D), points: 0xFA00_0000 },
    Way { switch: 0x9900_0280, door: 0xEE, pad: 0xDE, gain: 0x66, tank: 0x64, tone: 0x8214_018A, sel: (0xE6D, 0x66D), points: 0xF900_0000 },
];
/// Where the results of a measure are.
const RESULT: u32 = 0x3FF_0000;

/// Ten bits with sign.
fn signed(v: u32) -> i32 {
    (v as i32) << 22 >> 22
}

/// Two measures say the same. What both agree on goes to `mix` when they do not in everything.
fn alike(a: &[u32; 8], b: &[u32; 8], mix: &mut [u32; 8]) -> bool {
    let mut differ = 0u8;
    let mut better = [None; 2];
    for i in 0..8 {
        if (signed(a[i]) - signed(b[i])).abs() <= 5 {
            continue;
        }
        match i {
            2 | 6 if differ == 0 && a[i] + a[i + 1] == 0 => better[i / 4] = Some(b),
            2 | 6 if differ == 0 && b[i] + b[i + 1] == 0 => better[i / 4] = Some(a),
            _ => differ |= 1 << i,
        }
    }
    if differ != 0 {
        for i in (0..8).filter(|i| differ >> (i & 6) & 3 == 0) {
            mix[i] = a[i];
        }
        return false;
    }
    for (i, x) in better.iter().enumerate() {
        if let Some(x) = x {
            mix[i * 4..i * 4 + 2].copy_from_slice(&x[i * 4..i * 4 + 2]);
        }
    }
    better.iter().all(|x| x.is_none())
}

impl Chip {
    // ---- on ----

    pub(super) fn before_power_23(&self) {
        let r = &self.r;
        r.w8(0x1C, 0);
        r.w8(0x7C, if r.r32(0xF0) & 1 << 24 != 0 { 0xC3 } else { 0x83 });
    }

    pub(super) fn after_power_23(&self) {
        let r = &self.r;
        r.w8(0x100, 0xFF);
        thread::sleep_ms(2);
        r.w8(0x423, 0x7F);
        thread::sleep_ms(2);
        r.c8(8, 0, 8);
        r.w16(0x40, r.r16(0x40) & !0x1000);
        r.w16(0x100, 0x2FF);
        // It is looked at, it does not call.
        r.w32(0xB0, 0);
        r.w32(0xB8, 0);
    }

    fn processor_again(&self) {
        let r = &self.r;
        r.c8(3, 4, 0);
        r.c8(0x1D, 1, 0);
        r.c8(0x1D, 0, 1);
        r.c8(3, 0, 4);
    }

    /// Its program goes in through a window of 4 KB.
    pub(super) fn load_23(&mut self) -> Done {
        let r = self.r;
        self.processor_again();
        if !(0..10).any(|_| {
            r.c8(0x80, 0, 1);
            r.r8(0x80) & 1 != 0 || { thread::sleep_ms(20); false }
        }) {
            return Err(MUTE);
        }
        r.c32(0x80, 1 << 19, 0);
        r.c8(0x80, 0, 4);
        // The 32 first bytes only say what it is.
        for (n, page) in self.fw[32..].chunks(4096).enumerate() {
            r.c32(0x80, 7 << 16, (n as u32) << 16);
            for (i, w) in page.chunks(4).enumerate() {
                let mut b = [0; 4];
                b[..w.len()].copy_from_slice(w);
                r.w32(0x1000 + i as u64 * 4, u32::from_le_bytes(b));
            }
        }
        let good = (0..10).any(|_| r.wait(0x80, 4, 1));
        r.c8(0x80, 1, 0);
        if !good {
            return Err("el firmware de la tarjeta Wi-Fi ha llegado mal");
        }
        r.c32(0x80, 0x40, 2);
        self.processor_again();
        if !(0..20).any(|_| r.r32(0x80) & 0xC6 == 0xC6 || { thread::sleep_ms(20); false }) {
            serial_println!("[WIFI][ERR] el firmware no arranca: {:#x}", r.r32(0x80));
            return Err("el firmware de la tarjeta Wi-Fi no arranca");
        }
        self.rings();
        Ok(())
    }

    // ---- getting ready ----

    pub(super) fn prepare_23(&mut self) -> Done {
        let r = self.r;
        let m = &self.model;
        // Voice and video go by the normal way, the rest by the low one, and the talk by the extra.
        r.w16(0x10C, 2 << 4 | 2 << 6 | 1 << 8 | 1 << 10 | 3 << 14);
        r.w8(0x100, 0);
        r.w8(0x100, 0xFF);
        let edge = m.pages - m.ours;
        let [high, normal, small, extra] = m.share.map(|v| v as u32);
        r.w32(0x214, normal | extra << 16);
        r.w32(0x200, 1 << 31 | (edge as u32 - high - normal - small - extra - 1) << 16 | small << 8 | high);
        r.w8(0x114, edge as u8);
        r.w16(0x116, 16384 - 128 - 1);
        for at in [0x209, 0x424, 0x425, 0x45D] {
            r.w8(at, edge as u8);
        }
        r.c32(0x224, 0, 1 << 16);
        if !r.wait(0x224, 1 << 16, 0) {
            return Err(MUTE);
        }
        r.w32(0x604, 0x3200);
        r.w16(0x6A0, 0xFFFF);
        // No control frames: the card answers them by itself.
        r.w16(0x6A2, 0);
        r.w16(0x6A4, 0xFFFF);
        r.w32(0x608, 0x7000_60CE);
        r.w32(0x304, 0);
        r.w32(0x1C0, 0);
        r.w8(0x577, 3);
        r.w8(0x976, 0);
        r.w8(0x60F, 4);
        r.c32(0x7D4, 0x300, 0);
        self.link_wire(8, 0x4A22, true);
        if self.cut >= 2 {
            self.link_wire(9, 0x1000, true);
        }
        Ok(())
    }

    pub(super) fn radio_23(&mut self) -> Done {
        let r = self.r;
        r.w16(2, r.r16(2) | 0x2003);
        r.c8(0x1F, 0, 7);
        r.w8(0x25, 0x80);
        self.tables();
        r.c32(0x608, 1 << 11, 0);
        r.c8(0x5A7, 0, 1);
        r.w16(0x78, r.r16(0x78) | 0x8010);
        let x = self.fuses.crystal;
        r.put(0x2C, 0xFF_F000, x | x << 6);
        r.c32(0x800, 0, 3 << 24);
        if self.fuses.map[4] >> 4 == 14 {
            r.c32(0x2C, 0, 1 << 28);
            r.c32(0x24, 0xF0, 0);
            r.c32(0x7C, 1 << 28, 1 << 29);
        }
        // Times and limits of 802.11.
        r.w8(0x51B, 9);
        r.w8(0x421, 0x1F);
        r.w16(0x42A, 0x3030);
        r.w32(0x4CC, 0x0201_FFFF);
        r.w8(0x55A, 2);
        r.w8(0x550, 0x1C);
        r.w8(0x540, 4);
        r.w8(0x512, 0);
        r.w8(0x51A, 0x16);
        r.w16(0x546, 0x40);
        for at in [0x63A, 0x514, 0x516] {
            r.w16(at, 0x100A);
        }
        r.w8(0x4C7, 0x80);
        r.w8(0x60C, 0x17);
        r.w8(0x4CA, 0x0A);
        r.w8(0x456, 0x70);
        r.w8(0x4E, 0x82);
        for (at, v) in [(0x798, 0x9003_9003), (0x79C, 0x883C_883C), (0x7A4, 0xCB00_4010), (0x7A8, 0x0123_3425)] {
            r.w32(at, v);
        }
        r.w16(0x20C, r.r16(0x20C) | 0x200);
        // Does the radio answer?
        let v = self.rf(0, 0x18, RF);
        if v == 0 || v == RF {
            return Err("la radio de la tarjeta Wi-Fi no contesta");
        }
        self.synthesizer_23();
        r.put(0xC50, 0xFF, 0x50);
        r.put(0xC50, 0xFF, 0x20);
        Ok(())
    }

    /// Its synthesizer adjusts itself, with nothing on the air.
    fn synthesizer_23(&self) {
        let r = &self.r;
        let sends = r.r8(0xD03);
        if sends & 0x70 != 0 {
            r.w8(0xD03, sends & !0x70);
        } else {
            r.w8(0x522, 0xFF);
        }
        let v = self.rf(0, 0x18, RF);
        self.set_rf(0, 0x18, RF, v | 1 << 15);
        if !(0..100).any(|_| self.rf(0, 0x18, 1 << 15) == 0 || { thread::sleep_ms(10); false }) {
            serial_println!("[WIFI] {}: el sintetizador no termina de ajustarse", self.name);
        }
        self.set_rf(0, 0x18, RF, v);
        if sends & 0x70 != 0 {
            r.w8(0xD03, sends);
        } else {
            r.w8(0x522, 0);
        }
    }

    pub(super) fn rf_23(&self, path: usize, at: u32) -> u32 {
        let r = &self.r;
        let order = [0x824, 0x82C][path];
        r.put(order, 0x7F80_0000, at & 0xFF);
        let v = r.r32(0x824);
        r.w32(0x824, v & !(1 << 31));
        r.w32(0x824, v | 1 << 31);
        delay_us(120);
        let other = r.get([0x820, 0x828][path], 0x100) == 1;
        r.r32(if other { [0x8B8, 0x8BC] } else { [0x8A0, 0x8A4] }[path]) & RF
    }

    // ---- channels ----

    pub(super) fn channel_23(&self, ch: u8) {
        let r = &self.r;
        let v = [self.rf(0, 0x18, RF), self.rf(1, 0x18, RF)];
        self.set_rf(0, 0x18, RF, v[0] & !0xFF | 0xC00 | ch as u32);
        self.set_rf(1, 0x18, RF, v[1] & !0xFF | ch as u32);
        // On the two last ones there may be a note of its own clock: then it is taken out.
        let note = ch >= 13 && {
            let at = if ch == 13 { 0xFCCD } else { 0xFF9A };
            r.w32(0x88C, 0xCCF0_00C0);
            r.w32(0x808, at);
            r.w32(0x808, 0x40_0000 | at);
            thread::sleep_ms(30);
            let there = r.r32(0x8B4) >= 0x16;
            r.w32(0x808, at);
            r.w32(0x88C, 0xCCC0_00C0);
            there
        };
        r.put(0xC40, 0x1F00_0000, if !note { 0x1F } else if ch == 13 { 0x0B } else { 5 });
        r.put(0xC40, 0x200, note as u32);
        r.w32(0xD40, if note && ch == 13 { 0x400_0000 } else { 0 });
        r.w32(0xD44, 0);
        r.w32(0xD48, 0);
        r.w32(0xD4C, if note && ch == 14 { 0x8_0000 } else { 0 });
        r.put(0xD2C, 1 << 28, note as u32);

        let [a, b, c] = if ch == 14 { [0xB81C, 0, 0x3667] } else { [0x64B8_0C1C, 0x8810, 0x0123_5667] };
        r.w32(0xA24, a);
        r.w32(0xA28, b);
        r.w32(0xAAC, c);
        r.put(0x800, 1, 0);
        r.put(0x900, 1, 0);
        r.put(0x954, 1 << 19, 1);
        r.put(0x954, 0xF00_0000, 0xA);
    }

    pub(super) fn set_power_23(&self, v: [u8; 12]) {
        let r = &self.r;
        r.put(0xE08, 0xFF00, v[0] as u32);
        r.put(0x86C, 0xFFFF_FF00, u32::from_le_bytes([v[1], v[2], v[3], 0]));
        r.w32(0xE00, u32_at(&v, 4));
        r.w32(0xE04, u32_at(&v, 8));
    }

    pub(super) fn false_alarms_23(&self) -> u32 {
        let r = &self.r;
        // The counters stop, are read and go back to zero.
        r.put(0xC00, 1 << 31, 1);
        r.put(0xD00, 1 << 31, 1);
        r.c32(0xA2C, 0, 0x5000);
        let half = |at| (r.r32(at) & 0xFFFF) + (r.r32(at) >> 16);
        let n = r.get(0xA5C, 0xFF) + (r.get(0xA58, 0xFF00_0000) << 8)
            + half(0xCF0) + (r.r32(0xDA0) >> 16) + half(0xDA4) + (r.r32(0xDA8) & 0xFFFF);
        for (at, bit) in [(0xC0C, 31), (0xD00, 27)] {
            r.put(at, 1 << bit, 1);
            r.put(at, 1 << bit, 0);
        }
        r.put(0xC00, 1 << 31, 0);
        r.put(0xD00, 1 << 31, 0);
        for m in [0x3000, 0xC000] {
            r.put(0xA2C, m, 0);
            r.put(0xA2C, m, 2);
        }
        r.put(0xF14, 1 << 16, 1);
        r.put(0xF14, 1 << 16, 0);
        n
    }

    // ---- the Bluetooth beside it ----

    pub(super) fn share_air_23(&self) {
        let r = &self.r;
        r.c8(2, 0, 3);
        for (at, bits) in [(0x4E, 0x40), (0x67, 3), (0x4A, 0x10), (0x42, 2), (0x66, 0x80), (9, 2), (0x73, 8)] {
            r.c8(at, bits, 0);
        }
        r.c8(0x550, 0, 8);
        r.c8(0x790, 0x3F, 5);
        r.w8(0x778, 1);
        r.c32(0x40, 0, 0x220);
        r.c8(0x4C6, 0, 0x10);
        // Which antenna is ours.
        let other = self.fuses.map[0xC3] != 0xFF && self.fuses.map[0xC3] & 0x40 != 0;
        r.w16(0x948, match (self.fuses.one_antenna, other) {
            (true, true) => 0x80,
            (true, false) => 0x200,
            (false, true) => 0x280,
            (false, false) => 0,
        });
        r.set_shared(0x38, 0x80, 0);
        r.set_shared(0xA0, 0xFFFF, 0xFFFF);
        r.set_shared(0xA4, 0xFFFF, 0xFFFF);
        // Answers and beacons go first.
        r.c8(0x6CF, 0, 8);
        r.w8(0x883, 0xB2);
        // The Wi-Fi says it is here, and that it is on.
        r.w16(0xAA, 0x8003);
    }

    // ---- the measure of its radio ----

    /// Measures how unequal the two halves of its radio are, and tells it to make up for it.
    pub(super) fn calibrate_23(&mut self) {
        let r = self.r;
        let switch = r.r8(0x67);
        let shared = r.r32(0x70);
        let turns = r.shared(0x38).unwrap_or(0);
        let front = r.r32(0x948);
        let kept: Vec<(u64, u32)> = CONVERTERS.iter().chain(&ALSO_KEPT).map(|a| (*a, r.r32(*a))).collect();
        let small = [0x522, 0x550, 0x551].map(|a| (a, r.r8(a)));
        let gains = [0xC50, 0xC58].map(|a| (a, r.get(a, 0xFF)));
        // Three rounds, and what they agree on.
        let mut seen = [[0u32; 8]; 4];
        let mut best = None;
        'all: for n in 0..3 {
            r.c8(0x67, 0, 0x80);
            self.mine();
            seen[n] = self.round((turns, shared, front));
            if n > 0 {
                for (a, v) in &kept {
                    r.w32(*a, *v);
                }
                for (a, v) in small {
                    r.w8(a, v);
                }
                for (a, v) in gains {
                    r.put(a, 0xFF, 0x50);
                    r.put(a, 0xFF, v);
                }
                r.w32(0xE30, 0x0100_8C00);
                r.w32(0xE34, 0x0100_8C00);
            }
            self.not_mine(turns, shared);
            r.w8(0x67, switch);
            for m in 0..n {
                let (a, b) = (seen[m], seen[n]);
                if alike(&a, &b, &mut seen[3]) {
                    best = Some(m);
                    break 'all;
                }
            }
        }
        let best = best.or((seen[3] != [0; 8]).then_some(3));
        if let Some(b) = best {
            self.make_up(&seen[b]);
        }
        r.w32(0x948, front);
        serial_println!("[WIFI] ajuste de la radio en el canal {}: {}", self.channel, match best {
            Some(3) => "hecho a medias",
            Some(_) => "hecho",
            None => "no ha salido",
        });
    }

    /// The antenna is ours while measuring, and gives it back.
    fn mine(&self) {
        let r = &self.r;
        r.w32(0x7C4, 0xFF00);
        r.w32(0x7C0, 0xC002_0038);
        r.c32(0x70, 0, 1 << 26);
    }
    fn not_mine(&self, turns: u32, shared: u32) {
        let r = &self.r;
        r.w32(0x7C4, turns);
        r.w32(0x7C0, 0xC00F_0038);
        r.w32(0x70, shared);
    }

    fn measuring(&self, on: bool) {
        self.r.put(0xE28, 0xFFFF_FF00, if on { 0x80_8000 } else { 0 });
        if !on {
            thread::sleep_ms(1);
        }
    }

    fn converters_23(&self) {
        for a in CONVERTERS {
            self.r.w32(a, 0x03C0_0016);
        }
    }

    fn rest(&self, path: usize) {
        self.measuring(false);
        self.set_rf(path, 0, RF, 0x10000);
        self.measuring(true);
    }

    fn round(&self, back: (u32, u32, u32)) -> [u32; 8] {
        let r = &self.r;
        self.converters_23();
        r.w8(0x522, 0xFF);
        r.put(0xA04, 0xF00_0000, 0xF);
        r.w32(0xC04, 0x03A0_5611);
        r.w32(0xC08, 0x0008_00E4);
        r.w32(0x874, 0x2520_4200);
        let mut out = [0; 8];
        for (n, w) in WAYS.iter().enumerate() {
            if n == 1 {
                self.rest(0);
                self.converters_23();
            }
            self.measuring(true);
            r.w32(0xE40, 0x0100_7C00);
            r.w32(0xE44, 0x0100_4800);
            if n == 0 {
                self.rest(1);
                self.converters_23();
            }
            // Twice each if needed; if not, as if both halves were equal.
            let sends = (0..2).find_map(|_| self.sending(w, back)).unwrap_or((0x100, 0));
            let hears = (0..2).find_map(|_| self.hearing(w, back)).unwrap_or((0x100, 0));
            out[n * 4..n * 4 + 4].copy_from_slice(&[sends.0, sends.1, hears.0, hears.1]);
        }
        self.measuring(false);
        out
    }

    /// A small program for its radio, in the memory of this way out.
    fn teach(&self, w: &Way, at: u32, a: u32, b: u32) {
        self.set_rf(0, w.door, RF, 0x80000);
        self.set_rf(0, 0x33, RF, at);
        self.set_rf(0, 0x3E, RF, a);
        self.set_rf(0, 0x3F, RF, b);
        self.set_rf(0, w.door, RF, 0);
    }

    fn shot(&self, points: u32) {
        let r = &self.r;
        self.measuring(true);
        self.mine();
        r.w32(0x7C0, 0x800F_0054);
        thread::sleep_ms(1);
        r.w32(0xE48, points);
        r.w32(0xE48, 0xF800_0000);
        if !(0..3).any(|_| r.wait(0xEAC, 1 << 26, 1)) {
            serial_println!("[WIFI] {}: la medida de la radio no termina", self.name);
        }
    }

    fn after_shot(&self, w: &Way, (turns, shared, front): (u32, u32, u32)) {
        self.not_mine(turns, shared);
        self.r.w32(0x948, front);
        self.measuring(false);
        self.set_rf(0, w.pad, 0x800, 0);
        self.set_rf(0, 1, 1, 0);
        self.set_rf(0, 2, 1, 0);
    }

    fn sent(&self) -> Option<(u32, u32)> {
        let r = &self.r;
        let (x, y) = (r.get(0xE94, RESULT), r.get(0xE9C, RESULT));
        (r.get(0xEAC, 1 << 28) == 0 && x != 0x142 && y != 0x42).then_some((x, y))
    }

    fn sending(&self, w: &Way, back: (u32, u32, u32)) -> Option<(u32, u32)> {
        let r = &self.r;
        r.w32(0x948, w.switch);
        self.measuring(false);
        self.teach(w, 4, 0x5D, 0xBFFE0);
        for (at, v) in [
            (0xE30, 0x0800_8C0C), (0xE34, 0x3800_8C1C), (0xE38, w.tone), (0xE3C, 0x2816_0200), (0xE40, 0x0100_7C00),
            (0xE44, 0x0100_4800), (0xE4C, 0x0046_2911),
        ] {
            r.w32(at, v);
        }
        self.set_rf(0, w.pad, 0x800, 1);
        self.set_rf(0, w.gain, 0x600, 0);
        self.set_rf(0, w.gain, 0x1E0, 3);
        self.set_rf(0, 0x8D, 0x1F, 0xF);
        self.set_rf(0, w.door, 0x10, 1);
        self.set_rf(0, w.tank, 1, 1);
        self.set_rf(0, 1, RF, w.sel.0);
        self.set_rf(0, 2, RF, w.sel.1);
        self.shot(w.points);
        let v = self.sent();
        self.after_shot(w, back);
        v
    }

    fn hearing(&self, w: &Way, back: (u32, u32, u32)) -> Option<(u32, u32)> {
        let r = &self.r;
        const POINTS: u32 = 0xF900_0000;
        r.w32(0x948, w.switch);
        self.measuring(false);
        for (at, v) in [
            (0xE40, 0x0100_7C00), (0xE44, 0x0100_4800), (0xE30, 0x1800_8C1C), (0xE34, 0x3800_8C1C), (0xE50, 0x3800_8C1C),
            (0xE54, 0x3800_8C1C), (0xE38, 0x8216_0000), (0xE3C, 0x2816_0000), (0xE4C, 0x0046_A911),
        ] {
            r.w32(at, v);
        }
        self.teach(w, 6, 0x5F, 0xA7FFB);
        self.set_rf(0, w.pad, 0x800, 1);
        self.set_rf(0, w.gain, 0x600, 0);
        self.set_rf(0, 1, RF, w.sel.0);
        self.set_rf(0, 2, RF, w.sel.1);
        self.shot(POINTS);
        // First what is sent to itself, and with that made up for, what it hears.
        let out = self.sent().and_then(|(x, y)| {
            for (at, v) in [
                (0xE40, 0x8000_7C00 | x << 16 | y), (0xE44, 0x0100_4800), (0xE30, 0x3800_8C1C), (0xE34, 0x1800_8C1C),
                (0xE50, 0x3800_8C1C), (0xE54, 0x3800_8C1C), (0xE38, 0x8217_0000), (0xE3C, 0x2817_1400), (0xE4C, 0x0046_A8D1),
            ] {
                r.w32(at, v);
            }
            self.measuring(false);
            self.teach(w, 7, 0x5F, 0xB3FDB);
            self.shot(POINTS);
            let (x, y) = (r.get(0xEA4, RESULT), r.get(0xEAC, RESULT));
            (r.get(0xEAC, 1 << 27) == 0 && x > 0xE6 && x < 0x11A && signed(y).abs() < 0x1A).then_some((x, y))
        });
        self.after_shot(w, back);
        out
    }

    fn make_up(&self, v: &[u32; 8]) {
        let r = &self.r;
        // Times what it had, in 256ths; and the next bit.
        let times = |x: u32, had: u32| {
            let t = signed(x) * had as i32;
            ((t >> 8) as u32, (t >> 7) as u32 & 1)
        };
        if v[0] != 0 {
            let had = r.get(0xC80, 0xFFC0_0000);
            let ((a, more_a), (c, more_c)) = (times(v[0], had), times(v[1], had));
            r.put(0xC80, 0x3FF, a);
            r.put(0xC4C, 1 << 31, more_a);
            r.put(0xC94, 0xF000_0000, c >> 6 & 15);
            r.put(0xC80, 0x3F_0000, c & 0x3F);
            r.put(0xC4C, 1 << 29, more_c);
            if v[2] != 0 {
                r.put(0xC14, 0x3FF, v[2]);
                r.put(0xC14, 0xFC00, v[3] & 0x3F);
                r.put(0xCA0, 0xF000_0000, v[3] >> 6 & 15);
            }
        }
        if v[4] != 0 {
            let had = r.get(0xCD4, 0x7F_E000);
            let ((a, more_a), (c, more_c)) = (times(v[4], had), times(v[5], had));
            r.put(0xCD0, 0x7FE, a);
            r.put(0xCD0, 1, more_a);
            r.put(0xCD4, 0x7FE, c);
            r.put(0xCD4, 1, more_c);
            if v[6] != 0 {
                r.put(0xCD8, 0x3FF, v[6]);
                r.put(0xCD8, 0x3F_F000, v[7]);
            }
        }
    }
}

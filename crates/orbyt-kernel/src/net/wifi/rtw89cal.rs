//! The radio of the RTL8852AE and RTL8852BE: its tables, the channels, the powers, and the
//! measures it makes of itself so that what it sends is clean and as strong as it should be.

use super::*;
use alloc::format;

const RF: u32 = 0xF_FFFF;
const SIDES: [&str; 2] = ["a", "b"];

/// What each part of the receiver adds, as Realtek measured it. By band and side.
#[derive(Default)]
pub struct Gains {
    /// Seven of one amplifier and two of the other.
    steps: [[[i32; 9]; 2]; 4],
    /// For 20 MHz, 40 (3) and 80 (11).
    level: [[[i32; 15]; 2]; 4],
}

/// Which part of the air: 0 for 2.4 GHz, and three of 5 GHz.
fn part_of(ch: u8) -> usize {
    match ch {
        0..=14 => 0,
        15..=64 => 1,
        65..=144 => 2,
        _ => 3,
    }
}

/// How much its clock is off, in the units it wants.
fn drift(ch: u8) -> u32 {
    match ch {
        0..=1 => 109,
        2..=6 => 108,
        7..=10 => 107,
        11..=14 => 106,
        15..=38 => 51,
        39..=58 => 50,
        59..=64 => 49,
        65..=102 => 48,
        103..=126 => 47,
        127..=151 => 46,
        _ => 45,
    }
}

/// Where the power of a channel is, among those measured in the factory.
fn power_places(ch: u8) -> (usize, usize, usize) {
    let cck = match ch {
        0..=2 => 0,
        3..=5 => 1,
        6..=8 => 2,
        9..=11 => 3,
        12..=13 => 4,
        _ => 5,
    };
    let c = ch as usize;
    let fast = match ch {
        0..=11 => cck,
        12..=14 => 4,
        15..=64 => 5 + (c - 36) / 8,
        65..=144 => 9 + (c - 100) / 8,
        _ => 15 + (c - 149) / 8,
    };
    let trim = match ch {
        0..=8 => 0,
        9..=14 => 1,
        15..=48 => 2,
        49..=64 => 3,
        65..=112 => 4,
        113..=128 => 5,
        129..=144 => 6,
        _ => 7,
    };
    (cck, fast, trim)
}

fn signed(v: u8, bits: u32) -> i32 {
    ((v as i32) << (32 - bits)) >> (32 - bits)
}

impl Chip {
    // ---- its registers ----

    fn bb(&self, at: u32, mask: u32, v: u32) {
        self.r.put(0x1_0000 + at, mask, v);
    }
    fn bb_get(&self, at: u32, mask: u32) -> u32 {
        self.r.get(0x1_0000 + at, mask)
    }
    fn bb_wait(&self, at: u32, bit: u32, us: u64) -> bool {
        self.r.wait(0x1_0000 + at, bit, bit, us)
    }

    /// The radio itself is seen from here only in the 8852A, and part of it in the 8852B.
    fn rf_place(&self, side: usize, at: u32) -> Option<u32> {
        let base = if self.b { 0xE000 } else { 0xC000 };
        (!self.b || at & 0x1_0000 != 0).then_some(0x1_0000 + base + side as u32 * 0x1000 + (at & 0xFF) * 4)
    }
    /// The rest goes by a wire with one thing at a time.
    fn wire_free(&self) -> bool {
        self.r.wait(0x1_174C, 3 << 24, 0, 100)
    }
    fn rf(&self, side: usize, at: u32, mask: u32, v: u32) {
        let v = v << mask.trailing_zeros() & mask;
        if let Some(place) = self.rf_place(side, at) {
            let old = if mask == RF { 0 } else { self.r.r32(place) & RF & !mask };
            self.r.c32(place, RF, old | v);
            delay_us(1);
        } else if self.wire_free() {
            let some = mask != RF;
            if some {
                self.bb(0x374, RF, mask);
            }
            self.bb(0x370, ALL, (some as u32) << 31 | (side as u32) << 28 | (at & 0xFF) << 20 | v);
        }
    }
    fn rf_get(&self, side: usize, at: u32, mask: u32) -> u32 {
        let v = if let Some(place) = self.rf_place(side, at) {
            self.r.r32(place)
        } else {
            self.wire_free();
            self.bb(0x378, 0x7FF, (side as u32) << 8 | at & 0xFF);
            delay_us(2);
            self.bb_wait(0x174C, 1 << 26, 100);
            self.r.r32(0x1_174C)
        };
        (v & mask & RF) >> mask.trailing_zeros()
    }
    /// Until one bit of the radio is like that.
    fn rf_wait(&self, side: usize, at: u32, bit: u32, on: bool, us: u64) -> bool {
        let t0 = timer::now_ns();
        loop {
            if (self.rf_get(side, at, bit) != 0) == on {
                return true;
            }
            if timer::now_ns() - t0 > us * 1000 {
                return false;
            }
            delay_us(2);
        }
    }

    /// One of the lists of steps that come with the tables.
    fn list(&self, name: &str) {
        let d = self.part(name);
        if d.is_empty() {
            serial_println!("[WIFI][ERR] {}: falta la lista {}", self.name, name);
        }
        for s in d.chunks_exact(12) {
            let (a, mask, v) = (u32_at(s, 0), u32_at(s, 4), u32_at(s, 8));
            let (side, at) = ((a >> 24 & 15) as usize, 0x1_0000 + (a & 0xF_FFFF));
            match a >> 28 {
                0 => self.rf(side, a & 0xF_FFFF, mask, v),
                1 => self.r.put(at, mask, v),
                2 => self.r.c32(at, 0, mask),
                3 => self.r.c32(at, mask, 0),
                _ => delay_us(v as u64),
            }
        }
    }

    /// The lines of a table that are for this card: some are only for a cut of the chip or a kind
    /// of module.
    fn lines(&self, name: &str, cut: u8) -> Vec<(u32, u32)> {
        let all: Vec<(u32, u32)> = self.part(name).chunks_exact(8).map(|l| (u32_at(l, 0), u32_at(l, 4))).collect();
        let heads = all.iter().take_while(|l| l.0 >> 28 == 15).count();
        let target = |a: u32| a & 0xFFF_FFFF;
        let front = self.front() as u32;
        let of = |f: u32, c: u32| all[..heads].iter().find(|h| target(h.0) == f << 16 | c);
        let newest = |f: u32| all[..heads].iter().filter(|h| h.0 >> 16 & 0xFF == f).max_by_key(|h| h.0 & 0xFF);
        let mine = of(front, cut as u32).or(of(front, 0xFF)).or(newest(front)).or(newest(0xFF)).map(|h| target(h.0));
        let mut out = Vec::new();
        let (mut asked, mut now, mut done) = (0, true, false);
        for &(a, v) in &all[heads..] {
            match a >> 28 {
                8 | 9 => asked = target(a),
                10 => {
                    now = false;
                    if !done {
                        // None of them was for this card: the rest cannot be trusted.
                        serial_println!("[WIFI] {}: {} no conoce este módulo ({})", self.name, name, front);
                        break;
                    }
                }
                11 => (now, done) = (true, false),
                4 => {
                    now = !done && Some(asked) == mine;
                    done |= now;
                }
                _ if now => out.push((a, v)),
                _ => {}
            }
        }
        out
    }

    fn pause(at: u32) -> bool {
        match at {
            0xFE => thread::sleep_ms(50),
            0xFD => thread::sleep_ms(5),
            0xFC => delay_us(1000),
            0xFB => delay_us(50),
            0xFA => delay_us(5),
            0xF9 => delay_us(1),
            _ => return false,
        }
        true
    }

    fn table_bb(&self, name: &str) {
        for (a, v) in self.lines(name, self.cut) {
            if !Self::pause(a) && v != 0xBABE_CAFE {
                self.r.w32(0x1_0000 + a, v);
            }
        }
    }

    /// The radio, and a copy for the program of the card, which puts it back after sleeping.
    fn table_radio(&mut self, side: usize) -> Done {
        let mut copy = Vec::new();
        for (a, v) in self.lines(["radioa", "radiob"][side], if self.b { self.deep_cut } else { self.cut }) {
            if if self.b { a == 0xFE && Self::pause(a) } else { Self::pause(a) } {
                continue;
            }
            self.rf(side, a, RF, v);
            if !self.b || a >= 0x100 {
                copy.push(a << 20 | v);
            }
        }
        copy.truncate(1500);
        for (page, words) in copy.chunks(500).enumerate() {
            let d: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
            self.order((2, 8 + side as u32, page as u32), false, &d)?;
        }
        Ok(())
    }

    fn table_gains(&mut self) {
        for (a, v) in self.lines("gain", self.cut) {
            let [what, side, band, kind] = a.to_le_bytes();
            let (side, band) = (side as usize, band as usize);
            if side > 1 || band > 3 || (0xF9..=0xFE).contains(&a) {
                continue;
            }
            let v = v.to_le_bytes().map(|b| b as i8 as i32);
            let (to, first, n) = match (kind, what >> 4, what & 15) {
                (0, 0, t @ 0..=2) => (&mut self.gains.steps[band][side][..], [0, 4, 7][t as usize], [4, 3, 2][t as usize]),
                (1, 0, _) => (&mut self.gains.level[band][side][..], 0, 1),
                (1, 1, s @ 0..=1) => (&mut self.gains.level[band][side][..], 1 + s as usize, 1 + s as usize),
                (1, 2, s @ (0 | 1 | 9)) => {
                    (&mut self.gains.level[band][side][..], 4 + s as usize, [1, 4, 2][(s as usize).min(2)])
                }
                _ => continue,
            };
            to[first..first + n].copy_from_slice(&v[..n]);
        }
    }

    // ---- once ----

    pub fn set_up_radio(&mut self) -> Done {
        let r = self.r;
        self.measures = false;
        self.table_bb("bb");
        r.w32(0xD248, 0x0776_3333);
        r.w32(0xD220, if self.b { 0x01EB_F000 } else { 0x01EB_F004 });
        r.w32(0xD240, 0x0002_F8FF);
        if self.b {
            r.c32(0xD288, 0, 1 << 31);
            r.put(0xD28C, 0x1F, 0);
            r.put(0xD290, 0x1F, 0x1D);
            self.table_gains();
        }
        self.steady(true);
        self.shake();
        self.steady(false);
        // After the start.
        r.c32(0x1_0D7C, 2, 0);
        r.c32(0x1_2D7C, 2, 0);
        if !self.b {
            r.c32(0x1_000C, 0, 1);
            r.w32(0x1_0DC0, 0x864F_A000);
            r.w32(0x1_0DC4, 0x43F);
            r.w32(0x1_0DC8, 0x7FFF);
            r.c32(0x1_0D84, 0, 0x8000);
            r.c32(0x1_58DC, 0, 1 << 30);
            r.c32(0x1_78DC, 0, 1 << 30);
            r.c32(0x1_0738, 0, 0xF_0000);
            self.bb(0x4404, 0x7C00, 0x1F);
            self.bb(0x440C, 0x7C00, 0x0C);
            self.bb(0x9A4, 0x1C, 0);
            r.c32(0x1_0DA0, 1, 0);
            r.c32(0x1_0DA4, 0, 1);
        }
        for a in (0xD36C..=0xD568).step_by(4) {
            r.w32(a, 0);
        }
        if self.b {
            self.bases = (self.bb_get(0x49B0, 0xFF) as u8 as i8 as i32, self.bb_get(0x4A00, 0xFF) as u8 as i8 as i32);
        }
        for side in 0..2 {
            self.table_radio(side)?;
        }
        self.share_antenna();
        // Its clock, as measured in the factory.
        let clock = self.fuses.map[0x2B9] as u32 & 0x7F;
        if self.b {
            r.deep(5, clock, 0xFF);
            r.deep(4, clock, 0xFF);
        } else {
            r.put(0x280, 0xFE_0000, clock);
            r.put(0x280, 0x1_FC00, clock);
        }
        // Where the receiver begins, and what is noise.
        let start: [(u32, u32, u32); 17] = if self.b {
            [
                (0x4860, 1 << 30, 0),
                (0x4860, 0x7C0, 0),
                (0x472C, 7 << 24, 6),
                (0x4A80, 7 << 24, 6),
                (0x473C, 1 << 9, 1),
                (0x4AA8, 1 << 9, 1),
                (0x46A8, 0x7C00, 0x1F),
                (0x4A5C, 0x7C00, 0x1F),
                (0x46E8, 1 << 5, 0),
                (0x46EC, 1 << 5, 0),
                (0x47A8, 1 << 5, 0),
                (0x47AC, 1 << 5, 0),
                (0x4B74, 1 << 30, 0),
                (0x4B64, 0xFF << 24, 0x80),
                (0xC70, 0x3F0_0000, 0x29),
                (0x738, 1 << 2, 0),
                (0x738, 1 << 3, 0),
            ]
        } else {
            [
                (0x481C, 1 << 29, 0),
                (0x481C, 0x7C0, 0),
                (0x4668, 7 << 24, 6),
                (0x473C, 7 << 24, 6),
                (0x4674, 1 << 17, 1),
                (0x4748, 1 << 17, 1),
                (0x4658, 0x3E0, 0x1F),
                (0x472C, 0x3E0, 0x1F),
                (0x46A0, 1 << 5, 0),
                (0x46A4, 1 << 5, 0),
                (0x4774, 1 << 5, 0),
                (0x4778, 1 << 5, 0),
                (0x4B74, 1 << 30, 0),
                (0x4B64, 0xFF << 24, 0x80),
                (0xC70, 0x3F0_0000, 0x29),
                (0x738, 1 << 2, 0),
                (0x738, 1 << 3, 0),
            ]
        };
        for (at, mask, v) in start {
            self.bb(at, mask, v);
        }
        // The part that measures.
        r.c32(0x1_0C60, 0, 3);
        r.c32(0x1_0C6C, 0, 1);
        r.c32(0x1_58AC, 0, 1 << 27);
        r.c32(0x1_78AC, 0, 1 << 27);
        r.w32(0x1_8000, 8);
        let t0 = timer::now_ns();
        loop {
            r.w32(0x1_8080, 4);
            if r.r32(0x1_8080) == 4 {
                break;
            }
            if timer::now_ns() - t0 > 2_000_000 {
                serial_println!("[WIFI] {}: no se despierta lo que mide la radio", self.name);
                break;
            }
            delay_us(10);
        }
        self.table_bb("nctl");
        if self.b && self.bb_get(0x44A0, 0x1F000) + self.bb_get(0x44A0, 0x7F) >= 44 {
            self.bb(0x81BC, 0x7F_FFFF, 0x7F_7F7F);
            self.bb(0x82BC, 0x7F_FFFF, 0x7F_7F7F);
        }
        self.measure_filter();
        if self.b {
            self.measure_converters_b();
        } else {
            self.measure_converters_a();
        }
        self.measure_offset();
        self.reference();
        self.trims();
        self.paths();
        Ok(())
    }

    /// Keeps the power it has while other things change.
    fn steady(&self, on: bool) {
        for at in [0x58DC, 0x5818, 0x78DC, 0x7818] {
            self.bb(at, 1 << 30, on as u32);
        }
    }

    /// Its digital part, from the beginning.
    fn shake(&self) {
        if self.b {
            self.bb(0x1200, 7 << 28, 7);
            self.bb(0x3200, 7 << 28, 7);
            delay_us(1);
        }
        self.bb(0x704, 2, 1);
        self.bb(0x704, 2, 0);
        if self.b {
            self.bb(0x1200, 7 << 28, 0);
            self.bb(0x3200, 7 << 28, 0);
        }
        self.bb(0x704, 2, 1);
    }

    /// One antenna is also the one of Bluetooth: here Wi-Fi goes first, without silencing it.
    fn share_antenna(&self) {
        let r = &self.r;
        r.c8(0x40, 0, 0x20);
        r.c8(0xDA20, 0, 2);
        r.c8(0xDA35, 0, 1);
        r.c8(0xDA40, 0, 0xC);
        r.c8(0xDA42, 0, 1);
        r.c8(0xCC07, 2, 0);
        r.c16(0xC340, 0x200, 0x20);
        r.wait(0xDAF0, 1 << 29, 1 << 29, 50_000);
        r.w32(0xDAF0, 0x800F_003C);
        let v = r.r32(0xDAF8) & 0x100;
        let far = |at: u32, v: u32| {
            r.wait(0xDAF0, 1 << 29, 1 << 29, 50_000);
            r.w32(0xDAF4, v);
            r.w32(0xDAF0, 0xC00F_0000 | at);
        };
        far(0x3C, v);
        r.c8(0x40, 0xC0, 0);
        r.c8(0xDA4C, 0, 1);
        r.c8(0xDA6C, 0x3F, 5);
        r.c8(0x41, 4, 2);
        r.c32(0xDA30, 0, 8);
        r.c32(0xDA10, 0, 0x100);
        for side in 0..2 {
            self.rf(side, 2, RF, 0);
        }
        // What each side may do while the other one talks.
        let shared = self.shared();
        let one = if shared { 0x5FF } else { 0x5DF };
        let mut masks = alloc::vec![(0, 0, one), (1, 0, one)];
        if shared || self.b {
            masks.push((0, 1, 0x5FF));
        }
        if self.b {
            masks.push((1, 1, if shared { 0x55F } else { 0x5FF }));
        }
        for (side, group, v) in masks {
            self.rf(side, 0xEF, RF, 0x2_0000);
            self.rf(side, 0x33, RF, group);
            self.rf(side, 0x3F, RF, v);
            self.rf(side, 0xEF, RF, 0);
        }
        r.w32(0xDA2C, 0xF0FF_FFFF);
        r.c32(0xDA40, 0, 0x1_0004);
        far(0x38, 0x3300 | 0x4400);
        r.c8(0x73, 0, 4);
    }

    /// What was adjusted in the factory.
    fn trims(&self) {
        let cal = |at: usize| self.fuses.cal[at - 0x580];
        let some = |a: usize, b: usize| (cal(a) != 0xFF || cal(b) != 0xFF).then(|| [cal(a) as u32, cal(b) as u32]);
        if let Some(v) = some(0x5DF, 0x5DC) {
            for side in 0..2 {
                self.rf(side, 0x43, 0xF_0000, (v[side] & 1) << 3 | (v[side] & 0x1F) >> 1);
            }
        }
        if let Some(v) = some(0x5DE, 0x5DB) {
            for side in 0..2 {
                self.rf(side, 0x60, 0xF000, v[side] & 15);
                self.rf(side, 0x60, 0xF_0000, v[side] >> 4);
            }
        }
    }

    /// Both sides send and both listen.
    fn paths(&self) {
        if self.b {
            for (at, mask, v) in [
                (0x49C4, 15, 3),
                (0x49C0, 15 << 14, 3),
                (0x49C0, 15 << 18, 3),
                (0xD18, 0x300, 1),
                (0xD18, 0x60_0000, 1),
                (0xD80, 0x3FC0, 4),
                (0xD80, 0x1_C000, 1),
                (0xD80, 0x380_0000, 1),
                (0x78DC, 3 << 30, 1),
                (0x78DC, 3 << 30, 3),
                (0x12AC, 0xFFFF_FFF0, 0x123_3312),
                (0x12B0, 0xFFF, 0x333),
                (0x32AC, 0xFFFF_FFF0, 0x123_3312),
                (0x32B0, 0xFFF, 0x333),
            ] {
                self.bb(at, mask, v);
            }
        }
        self.bb(0x9A4, 0x1C, 7);
        self.bb(0x458C, 15 << 28, 3);
        self.bb(0x45B4, 0x1E_0000, 4);
        if self.b {
            self.bb(0x9A4, 0x1C, 0);
        } else {
            self.bb(0x78DC, 3 << 30, 1);
            self.bb(0x78DC, 3 << 30, 3);
        }
    }

    /// The side Bluetooth uses too listens in another way at 2.4 GHz.
    fn with_bluetooth(&self, on: bool) {
        let pick = |yes: u32, no: u32| if on { yes } else { no };
        if !self.b {
            self.bb(0x466C, 3 << 17, pick(1, 0));
            self.bb(0x4740, 3 << 17, pick(3, 0));
            self.bb(0x980, 0x1E_0000, pick(0, 15));
            if !on {
                self.bb(0x980, 0x3C00_0000, 4);
            }
            return;
        }
        for (at, mask, v) in [
            (0x4738, 1 << 19, pick(1, 0)),
            (0x4738, 1 << 22, 0),
            (0x476C, 0xFF << 24, pick(0x20, 0x1A)),
            (0x4778, 0xFF, pick(0x30, 0x2A)),
            (0x4AA4, 1 << 19, pick(1, 0)),
            (0x4AA4, 1 << 22, pick(1, 0)),
            (0x980, 0x1E_0000, pick(0, 12)),
            (0x49C4, 1 << 14, pick(1, 0)),
            (0x49C0, 15 << 22, pick(2, 0)),
            (0x4420, 1 << 31, 1),
            (0xC6C, 1 << 21, pick(1, 0)),
        ] {
            self.bb(at, mask, v);
        }
    }

    // ---- channels ----

    pub fn tune_to(&mut self, ch: u8) {
        let r = self.r;
        let near = ch <= 14;
        let moved = part_of(ch) != part_of(self.channel);
        // Quiet while it changes.
        self.hold(true);
        self.notes(false);
        if !self.b {
            self.bb(0, 1 << 31, 0);
        }
        self.steady(true);
        self.bb(0x20FC, 0xFF << 24, 15);
        delay_us(40);
        if self.b {
            self.bb(0x2344, 1 << 31, 1);
            self.bb(0xC3C, 1 << 9, 1);
            self.bb(0x1200, 7 << 28, 7);
            self.bb(0x3200, 7 << 28, 7);
            delay_us(1);
        }
        self.bb(0x704, 2, 0);

        r.c8(0xC010, 3, 0);
        r.w32(0xC088, 0);
        match (self.b, near) {
            (false, _) => r.c8(0xC628, 3, if near { 0 } else { 3 }),
            (true, true) => r.c8(0xC628, 3, 0x10),
            (true, false) => r.c8(0xC628, 0x10, 3),
        }
        if near {
            self.clock_of_cck(ch);
        }
        if self.b {
            self.channel_b(ch);
            self.shake();
            self.radio_channel_b(ch);
        } else {
            self.channel_a(ch);
            self.shake();
        }
        self.channel = ch;
        self.with_bluetooth(near && self.shared());

        self.notes(true);
        self.bb(0x20FC, 0xFF << 24, 0);
        if !self.b {
            self.bb(0, 1 << 31, 1);
        }
        self.steady(false);
        if self.b {
            self.bb(0x1200, 7 << 28, 0);
            self.bb(0x3200, 7 << 28, 0);
        }
        self.bb(0x704, 2, 1);
        if self.b {
            if near {
                self.bb(0x2344, 1 << 31, 0);
            }
            self.bb(0xC3C, 1 << 9, 0);
        }
        self.powers(ch);
        if self.measures && moved {
            self.power_meter(ch, false);
        }
        self.hold(false);
    }

    fn clock_of_cck(&self, ch: u8) {
        let c = ch as usize - 1;
        const FIRST: [u32; 14] = [
            0x1CFEA, 0x1D0E1, 0x1D1D7, 0x1D2CD, 0x1D3C3, 0x1D4B9, 0x1D5B0, 0x1D6A6, 0x1D79C, 0x1D892, 0x1D988, 0x1DA7F, 0x1DB75,
            0x1DDC4,
        ];
        const SECOND: [u32; 14] = [
            0x27DE3, 0x27F35, 0x28088, 0x281DA, 0x2832D, 0x2847F, 0x285D2, 0x28724, 0x28877, 0x289C9, 0x28B1C, 0x28C6E, 0x28DC1,
            0x290ED,
        ];
        self.bb(0x23B0, 0x7_FFFF, FIRST[c]);
        self.bb(0x23B4, 0x7_FFFF, SECOND[c]);
    }

    /// The shape of what it sends at the slow rates.
    fn shape(&self, ch: u8, mask: u32) {
        const USUAL: [u32; 8] = [0x023D_23FF, 0x29_B354, 0x0F_C1C8, 0xFD_B053, 0xF8_6F9A, 0x06FA_EF92, 0xFE_5FCC, 0xFF_DFF5];
        const LAST: [u32; 8] = [0x023B_13FF, 0x1C_42DE, 0xFD_B0AD, 0xF6_0F6E, 0xFD_8F92, 0x0602_D011, 0x01_C02C, 0xFF_F00A];
        for (i, v) in (if ch == 14 { LAST } else { USUAL }).into_iter().enumerate() {
            self.bb(0x2300 + i as u32 * 4, mask, v & mask);
        }
    }

    fn channel_a(&self, ch: u8) {
        let near = ch <= 14;
        for side in 0..2 {
            let v = self.rf_get(side, 0x18, RF) & !0x3_03FF | ch as u32 | if near { 0 } else { 0x1_0100 };
            self.rf(side, 0x18, RF, v);
            self.bb([0x4644, 0x4718][side], 3 << 30, near as u32);
        }
        self.bb(0x4974, 0x7F, drift(ch));
        self.bb(0x4498, 1 << 30, near as u32);
        self.shape(ch, 0xFF_FFFF);
        self.bb(0x4974, 3 << 30, 0);
        self.bb(0x4978, 3 << 12, 0);
        self.bb(0x4978, 15 << 8, 0);
        for side in 0..2 {
            let q = side as u32 * 0x2000;
            self.bb(0x12D0 + q, 0x6000, 0);
            self.bb(0x12EC + q, 0x30, 2);
            self.rf(side, 0x18, 3 << 10, 3);
        }
        self.bb(0x2344, 1 << 31, !near as u32);
        if !near {
            for on in [1, 0] {
                self.bb(0x5818, 1 << 30, on);
                self.bb(0x7818, 1 << 30, on);
                if on == 1 {
                    self.shake();
                }
            }
            delay_us(1);
        }
        // A noise of its own falls inside channel 153.
        let noisy = ch == 153;
        if noisy {
            self.bb(0x469C, 0xFFF, 0x210);
            self.bb(0x4770, 0xFFF, 0x210);
            self.bb(0x42AC, 0x7FF, 0x7C0);
        }
        self.bb(0x469C, 1 << 12, noisy as u32);
        self.bb(0x4770, 1 << 12, noisy as u32);
        self.bb(0x42C4, 1 << 23, noisy as u32);
        self.bb(0x734, 0xFF << 16, ch as u32);
    }

    fn channel_b(&self, ch: u8) {
        let near = ch <= 14;
        self.bb(0x4738, 1 << 17, near as u32);
        self.bb(0x4AA4, 1 << 17, near as u32);
        self.bb(0x49C0, 0x7F, drift(ch));
        self.shape(ch, 0xFF_FFFF);
        self.receiver(ch);
        self.bb(0x49C0, 3 << 30, 0);
        self.bb(0x49C4, 3 << 12, 0);
        self.bb(0x49C4, 15 << 8, 0);
        self.bb(0x12AC, 0xFF_F000, 0x333);
        self.bb(0x32AC, 0xFF_F000, 0x333);
        for q in [0, 0x100] {
            self.bb(0xC0EC + q, 0x6000, 0);
            self.bb(0xC0E4 + q, 0x30, 2);
        }
        self.bb(0x700, 1 << 5, near as u32);
        self.bb(0x2344, 1 << 31, !near as u32);
        let c = ch as u32;
        let (part, first) = match ch {
            0..=14 => (0, 0),
            15..=99 => (2, 36),
            100..=131 => (3, 100),
            132..=148 => (4, 132),
            _ => (5, 149),
        };
        self.bb(0x734, 0xFF << 16, if near { c } else { part << 4 | (c - first) >> 1 });
        self.bb(0x46F8, 1 << 12, 0);
        self.bb(0x47B8, 1 << 12, 0);
        self.bb(0x4440, 1 << 31, 0);
        if near {
            self.shape(ch, ALL);
        }
        self.bb(0x4494, 3 << 24, 0);
    }

    /// What its receiver adds, for it to know how strong things really are.
    fn receiver(&self, ch: u8) {
        let band = part_of(ch);
        let near = band == 0;
        let small = |v: i32| v.clamp(-128, 127) as u32;
        for side in 0..2 {
            let [a, b, c] = match (near, side) {
                (true, 0) => [0x4678, 0x467C, 0x4680],
                (true, _) => [0x475C, 0x4760, 0x4764],
                (false, 0) => [0x45DC, 0x4660, 0x4664],
                (false, _) => [0x4740, 0x4744, 0x4748],
            };
            let g = &self.gains.steps[band][side];
            let places = [(a, 16), (a, 24), (b, 0), (b, 8), (b, 16), (b, 24), (c, 0), (c, 16), (c, 24)];
            for ((at, bit), v) in places.into_iter().zip(g) {
                self.bb(at, 0xFF << bit, *v as u32);
            }
        }
        // What was measured of this very card.
        const EXTRA: [[usize; 4]; 2] = [[0x5BB, 0x5BA, 0x5B9, 0x5B8], [0x590, 0x58F, 0x58E, 0x58D]];
        let extra = |s: usize, b: usize| self.fuses.cal[EXTRA[s][b] - 0x580];
        if (0..2).any(|s| (0..4).any(|b| extra(s, b) != 0xFF)) {
            for side in 0..2 {
                let v = extra(side, band);
                let v = if v == 0xFF { 0 } else { signed(v & 15, 4) };
                self.bb([0x4ACC, 0x4AD8][side], 0xFF, small(v << 2));
            }
        }
        const FACTORY: [usize; 5] = [0x2D6, 0x2D4, 0x2D8, 0x2DA, 0x2DC];
        if FACTORY.iter().any(|a| self.fuses.map[*a] != 0xFF) {
            let of = |k: usize| match self.fuses.map[FACTORY[k]] {
                0xFF => (0, 0),
                v => (-signed(v >> 4, 4), -signed(v & 15, 4)),
            };
            let (a, b) = of(band + 1);
            let (base, level) = self.bases;
            self.bb(0x4694, 0xFF << 16, small(-((a << 2) + (base >> 2))));
            self.bb(0x4778, 0xFF << 16, small(-((b << 2) + (base >> 2))));
            self.bb(0x49B0, 0xFF, small((a << 4) + base));
            self.bb(0x4A00, 0xFF, small((a << 4) + level));
            if near {
                self.bb(0x23AC, 0x7F, ((of(0).0 << 3) + (base >> 1)).clamp(-64, 63) as u32);
            }
        }
        let l = &self.gains.level[band];
        let half = |i: usize| (l[0][i] + l[1][i] >> 1) as u32 & 0xFF;
        let four = |i: [usize; 4]| half(i[0]) | half(i[1]) << 8 | half(i[2]) << 16 | half(i[3]) << 24;
        let first = half(0) | half(1) << 8 | half(2) << 16;
        for at in [0x49B0, 0x4A00] {
            self.bb(at, 0xFFFF_FF00, first);
            self.bb(at + 4, ALL, four([3, 4, 5, 14]));
            self.bb(at + 8, ALL, four([6, 7, 8, 13]));
        }
    }

    fn radio_channel_b(&self, ch: u8) {
        let far = if ch > 14 { 0x1_0100 } else { 0 };
        let all = [(0, 0x18), (1, 0x18), (0, 0x1_0018), (1, 0x1_0018)];
        for (side, at) in all {
            let v = self.rf_get(side, at, RF) & !0x3_F3FF | ch as u32 | far | 0x1000;
            if (side, at) == (0, 0x18) {
                if self.lock_on(v) {
                    self.check_lock();
                }
            } else {
                self.rf(side, at, RF, v);
            }
            self.rf(side, 0xCF, 1, 0);
            self.rf(side, 0xCF, 1, 1);
        }
        for (side, at) in all {
            let v = self.rf_get(side, at, RF) & !0xFC00 | 0x1C00;
            self.rf(side, at, RF, v);
        }
        for side in 0..2 {
            self.rf(side, 0xEE, 4, 1);
            self.rf(side, 0x33, 0x1F, 0x12);
            self.rf(side, 0x3F, 0x3F, 0x1B);
            self.rf(side, 0xEE, 4, 0);
        }
    }

    fn lock_on(&self, v: u32) -> bool {
        let old = self.rf_get(0, 0xB1, RF);
        self.rf(0, 0xB1, 0x1C0, 1);
        self.rf(0, 0x18, RF, v);
        let ok = self.rf_wait(0, 0xB7, 1 << 8, false, 1000);
        if !ok {
            self.rf(0, 0xB1, RF, old);
        }
        ok
    }

    /// Whether it really got to its frequency; if not, a push.
    fn check_lock(&self) {
        let there = || self.rf_get(0, 0xC5, 1 << 15) != 0;
        let again = || {
            self.rf(0, 0xD3, 1 << 8, 1);
            self.lock_on(self.rf_get(0, 0x18, RF));
            self.rf(0, 0xD3, 1 << 8, 0);
        };
        if there() {
            return;
        }
        self.rf(0, 0xD5, 1 << 8, 1);
        self.rf(0, 0xD5, 1 << 6, 0);
        self.rf(0, 0xD5, 1 << 6, 1);
        self.rf(0, 0xD5, 1 << 8, 0);
        delay_us(10);
        if there() {
            return;
        }
        again();
        if there() {
            return;
        }
        for at in [0xA0, 0xAF] {
            self.rf(0, at, RF, self.rf_get(0, at, RF));
        }
        self.rf(0, 0xDD, 1 << 4, 1);
        self.rf(0, 0xA0, 0xC, 0);
        self.rf(0, 0xA0, 0xC, 3);
        self.rf(0, 0xDD, 1 << 4, 0);
        again();
    }

    // ---- powers ----

    fn reference(&self) {
        self.r.put(0xD200, 0xFFF_FC00, 0);
        for at in [0x5804, 0x5808, 0x7804, 0x7808] {
            self.bb(at, 0x7FF_FFFF, (0x12C - 128) << 18 | (0x27 << 3) << 9);
        }
    }

    /// What it may use here: the least of what the chip can and what is allowed in every country.
    fn powers(&self, ch: u8) {
        let r = &self.r;
        let four = |v: [i8; 4]| u32::from_le_bytes(v.map(|b| b as u8));
        let near = ch <= 14;
        // In the tables in quarters, and here in halves.
        let rate = |i: usize| self.part("rates").get(if near { 0 } else { 12 } + i).map_or(0, |v| *v as i8 / 2);
        let mcs = [rate(11); 4];
        let mut at = 0xD2C0;
        let mut one = |v: [i8; 4]| {
            r.w32(at, four(v));
            at += 4;
        };
        for i in 0..3 {
            one([rate(i * 4), rate(i * 4 + 1), rate(i * 4 + 2), rate(i * 4 + 3)]);
        }
        for _ in 0..8 {
            one(mcs);
        }
        r.put(0xD204, 0xF_FFFF, 0);
        let c = ch as usize;
        let place = match ch {
            0..=14 => c - 1,
            15..=64 => 14 + (c - 36) / 2,
            65..=144 => 14 + 15 + (c - 100) / 2,
            _ => 14 + 38 + (c - 149) / 2,
        };
        let most = |i: usize| self.part("limits").get(place * 4 + i).map_or(0, |v| *v as i8 / 2);
        for n in 0..2 {
            let (slow, fast) = (if near { most(n * 2) } else { 0 }, most(n * 2 + 1));
            let base = 0xD2EC + n as u32 * 0x28;
            r.w32(base, four([slow, slow, 0, 0]));
            r.w32(base + 4, four([fast; 4]));
            for k in 2..10 {
                r.w32(base + k * 4, 0);
            }
            for k in 0..6 {
                r.w32(0xD33C + n as u32 * 0x18 + k * 4, four([fast; 4]));
            }
        }
    }

    // ---- what it measures of itself ----

    /// Everything about the channel we are going to stay in.
    pub fn adjust(&mut self) {
        let t0 = timer::uptime_ms();
        self.hold(true);
        self.measure_offset();
        let bad = self.measure_balance();
        self.power_meter(self.channel, true);
        self.hold(false);
        serial_println!("[WIFI] {}: canal {} ajustado en {} ms ({:#x})", self.name, self.channel, timer::uptime_ms() - t0, bad);
    }

    fn until_listening(&self) {
        for side in 0..2 {
            let t0 = timer::now_ns();
            while self.rf_get(side, 0, 0xF_0000) == 2 && timer::now_ns() - t0 < 5_000_000 {
                delay_us(2);
            }
        }
    }

    fn measure_filter(&self) {
        for s in 0..2 {
            let old = self.rf_get(s, 5, RF);
            self.rf(s, 5, 1, 0);
            self.rf(s, 0, 0xF_0000, 3);
            self.rf(s, 0x1B, RF, 0x240);
            let ok = self.rf_wait(s, 0x1C, 8, true, 30);
            let v = if self.b || !ok { self.rf_get(s, 0x1B, 0x7C00) } else { 0 };
            self.rf(s, 0x1B, RF, v);
            if !self.b {
                self.rf(s, 0x1D, 0x3E00, 4);
                self.rf(s, 0xF0, 2, 1);
                self.rf(s, 0xF0, 2, 0);
            }
            self.rf(s, 5, RF, old);
        }
    }

    fn missed(&self, ok: bool, what: &str) {
        if !ok {
            serial_println!("[WIFI] {}: no termina de medir: {}", self.name, what);
        }
    }

    fn measure_converters_a(&self) {
        let r = &self.r;
        let old = [self.rf_get(0, 0, RF), self.rf_get(1, 0, RF)];
        let both = |at: u32, mask: u32, v: u32| (0..2).for_each(|s| self.rf(s, at, mask, v));
        self.list("afe_init");
        both(5, 1, 0);
        both(0, RF, 0x3_0001);
        for (s, n) in SIDES.into_iter().enumerate() {
            let q = s as u32 * 0x2000;
            self.list(&format!("addck_reset_{n}"));
            self.list(&format!("check_addc_{n}"));
            self.list(&format!("addck_trigger_{n}"));
            self.missed(self.bb_wait(0x1E00 + q, 1, 10_000), "entrada");
            self.list(&format!("check_addc_{n}"));
            self.list(&format!("addck_restore_{n}"));
        }
        for q in [0, 0x2000] {
            r.c32(0x1_12D8 + q, 0x300, 0);
            let (a, b) = (self.bb_get(0x1E00 + q, 0xF_FC00), self.bb_get(0x1E00 + q, 0x3FF));
            self.bb(0x12D4 + q, 0x3FF_0000, a);
            self.bb(0x12D8 + q, 15, b >> 6);
            self.bb(0x12D4 + q, 0xFC00_0000, b & 0x3F);
            r.c32(0x1_12D8 + q, 0, 0x30);
        }
        both(0, RF, 0x4_0001);
        both(1, RF, 0);
        for (s, n) in SIDES.into_iter().enumerate() {
            let q = s as u32 * 0x2000;
            self.list(&format!("dack_f_{n}"));
            let ok = self.bb_wait(0x5E28 + q, 1 << 15, 10_000) & self.bb_wait(0x5E78 + q, 1 << 15, 10_000);
            self.missed(ok, "salida");
            self.list(&format!("dack_m_{n}"));
            let ok = self.bb_wait(0x5E48 + q, 1 << 17, 10_000) & self.bb_wait(0x5E98 + q, 1 << 17, 10_000);
            self.missed(ok, "salida fina");
            self.list(&format!("dack_r_{n}"));
            self.list(&format!("check_dadc_f_{n}"));
            self.list(&format!("check_addc_{n}"));
            self.list(&format!("check_dadc_r_{n}"));
            // What it found, given back to it for always.
            r.c32(0x1_5E00 + q, 0, 8);
            r.c32(0x1_5E50 + q, 0, 8);
            r.c32(0x1_12B8 + q, 0, 1 << 30);
            for k in [0, 0x50] {
                let mut found = [0u8; 16];
                for (i, f) in found.iter_mut().enumerate() {
                    self.bb(0x5E00 + q + k, 15 << 28, i as u32);
                    *f = self.bb_get(0x5E44 + q + k, 0xFF00) as u8;
                }
                let bias = self.bb_get(0x5E30 + q + k, 0x3F_F000);
                let fine = (self.bb_get(0x5E48 + q + k, 0xFF00) as u8).wrapping_sub(8) as u32;
                for i in 0..4 {
                    r.w32(0x1_5E14 + q + k + i as u32 * 4, u32_at(&found, 12 - i * 4));
                }
                r.w32(0x1_5E24 + q + k, bias << 22 | fine << 14);
            }
            self.list(&format!("dack_reload_{n}"));
            r.c32(0x1_12B8 + q, 1 << 30, 0);
        }
        self.rf(0, 0, RF, old[0]);
        self.rf(1, 0, RF, old[1]);
        both(5, 1, 1);
    }

    fn measure_converters_b(&self) {
        let old = [self.rf_get(0, 0, RF), self.rf_get(1, 0, RF)];
        let both = |at: u32, mask: u32, v: u32| (0..2).for_each(|s| self.rf(s, at, mask, v));
        self.r.w32(0x8040, 15);
        self.list("afe_init");
        self.bb(0xC0CC, 1 << 6, 1);
        let ok = self.bb_wait(0xC0D0, 8, 10_000);
        self.missed(ok, "filtro");
        if !ok {
            self.bb(0xC0CC, 1 << 6, 0);
        }
        self.bb(0xC094, 1 << 9, 1);
        delay_us(1);
        self.bb(0xC094, 1 << 9, 0);
        let v = self.bb_get(0xC0D0, 0xF_8000);
        self.bb(0xC0CC, 1 << 9, 0);
        self.bb(0xC0CC, 0x1F, v);
        both(5, 1, 0);
        both(0, RF, 0x3_37E1);
        self.bb(0xC0F4, 0x30, 0);
        self.bb(0xC1D4, 0x30, 0);
        for (s, n) in SIDES.into_iter().enumerate() {
            let (q, c) = (s as u32 * 0x2000, s as u32 * 0x100);
            self.bb(0x12B8 + q, 1 << 30, 1);
            self.bb(0x32C, 1 << 30, 0);
            self.bb(0x32C, 1 << 22, 0);
            self.bb(0x32C, 1 << 22, 1);
            self.bb(0x30C, 15 << 24, 15);
            self.bb(0x32C, 1 << 16, 0);
            self.bb(0xC0D4 + c, 2, 1);
            self.bb(0x30C, 15 << 24, 3);
            self.list(&format!("check_addc_{n}"));
            self.bb(0xC0F4 + c, 1 << 11, 1);
            self.bb(0xC0F4 + c, 1 << 11, 0);
            delay_us(1);
            self.bb(0xC0F4 + c, 0x300, 1);
            self.missed(self.bb_wait(0xC0FC + c, 1, 10_000), "entrada");
            self.list(&format!("check_addc_{n}"));
            self.bb(0xC0D4 + c, 2, 0);
            self.bb(0x32C, 1 << 16, 1);
            self.bb(0x30C, 15 << 24, 12);
            self.bb(0x32C, 1 << 30, 1);
            self.bb(0x12B8 + q, 1 << 30, 0);
        }
        for c in [0, 0x100] {
            self.bb(0xC0F4 + c, 0x300, 0);
            let (a, b) = (self.bb_get(0xC0FC + c, 0xF_FC00), self.bb_get(0xC0FC + c, 0x3FF));
            self.bb(0xC0F0 + c, 0x3FF_0000, a);
            self.bb(0xC0F4 + c, 15, b >> 6);
            self.bb(0xC0F0 + c, 0xFC00_0000, b & 0x3F);
            self.bb(0xC0F4 + c, 0x30, 3);
        }
        both(1, RF, 0);
        for s in 0..2 {
            let c = s as u32 * 0x100;
            self.list(&format!("dack_s{s}_1"));
            let ok = self.bb_wait(0xC040 + c, 1 << 31, 10_000) & self.bb_wait(0xC064 + c, 1 << 31, 10_000);
            self.missed(ok, "salida");
            self.list(&format!("dack_s{s}_2"));
            let ok = self.bb_wait(0xC05C + c, 4, 10_000) & self.bb_wait(0xC080 + c, 4, 10_000);
            self.missed(ok, "salida fina");
            self.list(&format!("dack_s{s}_3"));
            if s == 1 {
                self.list("check_dadc_en_b");
                self.list("check_addc_b");
                self.list("check_dadc_dis_b");
            }
            self.bb(0x12B8 + s as u32 * 0x2000, 1 << 30, 0);
        }
        self.rf(0, 0, RF, old[0]);
        self.rf(1, 0, RF, old[1]);
        both(5, 1, 1);
    }

    /// What it hears when there is nothing.
    fn measure_offset(&self) {
        let r = &self.r;
        self.until_listening();
        for s in 0..2 {
            let q = s as u32 * 0x2000;
            let (old, tune) = (self.rf_get(s, 5, RF), self.rf_get(s, 0x92, 2));
            if self.measures {
                self.bb(0x5818 + q, 1 << 30, 1);
            }
            self.rf(s, 5, 1, 0);
            self.rf(s, 0x92, 2, 0);
            self.rf(s, 0, 0xF_0000, 3);
            if self.b {
                self.rf(s, 0x93, 15, 0);
                self.rf(s, 0x92, 1, 0);
                self.rf(s, 0x92, 1, 1);
                delay_us(1000);
            } else {
                let keep = r.r32(0x1_12A0 + q);
                self.bb(0x12B8 + q, 1 << 30, 1);
                self.bb(0x12A0 + q, 1 << 19, 1);
                self.bb(0x12A0 + q, 7 << 16, 3);
                self.bb(0x12D8 + q, 0x30, 3);
                self.bb(0x12D8 + q, 0xC0, 3);
                self.bb(0x30C, 15 << 24, 3);
                self.bb(0x32C, 1 << 30, 0);
                self.bb(0x32C, 1 << 22, 0);
                self.bb(0x32C, 1 << 22, 1);
                self.bb(0x32C, 7 << 16, 1);
                self.rf(s, 0x94, 0xFC, 0x3F);
                self.rf(s, 0x93, 8, 1);
                self.rf(s, 0x92, 1, 0);
                self.rf(s, 0x92, 1, 1);
                delay_us(600);
                self.rf(s, 0x92, 1, 0);
                self.bb(0x12B8 + q, 1 << 30, 0);
                r.w32(0x1_12A0 + q, keep);
            }
            self.rf(s, 0x92, 2, tune);
            self.rf(s, 5, RF, old);
            if self.measures {
                self.bb(0x5818 + q, 1 << 30, 0);
            }
        }
    }

    /// The two halves of each signal, equal. Returns what did not come out well, a bit for each.
    fn measure_balance(&self) -> u32 {
        self.until_listening();
        let (digital, analog): (&[u32], &[u32]) = if self.b {
            (&[0x2344, 0x5800, 0x7800], &[0xDE, 0xDF, 0x8B, 0x90, 0x97, 0x85, 0x1E, 0, 2, 5, 0x1_0005])
        } else {
            (&[0x2344, 0x58F0, 0x78F0], &[0xEF, 0xDE, 0, 0x1E, 2, 0x85, 0x90, 5])
        };
        self.bb(0x9FE0, ALL, 0);
        let near = self.channel <= 14;
        let mut bad = 0;
        for s in 0..2 {
            let kept: Vec<u32> = digital.iter().map(|a| self.bb_get(*a, ALL)).collect();
            let kept_rf: Vec<u32> = analog.iter().map(|a| self.rf_get(s, *a, RF)).collect();
            self.list("iqk_set_nondbcc_path01");
            let b = if self.b { self.balance_b(s, near) } else { self.balance_a(s, near) };
            bad |= b << (16 * s);
            self.list("iqk_restore_nondbcc_path01");
            digital.iter().zip(kept).for_each(|(a, v)| self.bb(*a, ALL, v));
            analog.iter().zip(kept_rf).for_each(|(a, v)| self.rf(s, *a, RF, v));
        }
        bad
    }

    /// One order for the part that measures; true if it failed.
    fn shot(&self, s: usize, order: u32, listening: bool) -> bool {
        // The 8852B always asks its first side.
        let gate = 0x5864 + if self.b { 0 } else { s as u32 * 0x2000 };
        self.bb(gate, 1 << 29, listening as u32);
        self.bb(0x8000, ALL, (order << 8 | 8 | 1 << (4 + s)) + 1);
        if !self.b {
            self.bb(0x80B0, 1 << 28, 1);
        }
        delay_us(1);
        let ok = self.r.wait(0x1_BFF8, 0xFF, 0x55, 8200);
        let bad = !ok || self.b && self.bb_get(0x8008, 1 << 26) != 0;
        if self.b || !ok {
            self.bb(0x8010, 0xFF, 0);
        }
        self.bb(gate, 1 << 29, 0);
        bad
    }

    fn leak_table(&self, s: usize, near: bool, step: u32) {
        self.rf(s, 0xEF, RF, 2);
        self.rf(s, 0x33, RF, !near as u32);
        self.rf(s, 0x3F, RF, step);
        self.rf(s, 0xEF, RF, 0);
        if self.b {
            self.rf(s, 0x7C, 1 << 5, 1);
        }
    }

    fn leak_ok(&self, s: usize) -> bool {
        let v = self.rf_get(s, 0x58, RF);
        let mut ok = [v >> 15 & 31, v >> 10 & 31].iter().all(|x| (2..=0x1D).contains(x));
        if self.b {
            let v = self.rf_get(s, 0xA, RF);
            ok &= [v >> 14 & 63, v >> 4 & 63].iter().all(|x| (2..=0x3D).contains(x));
        }
        ok
    }

    fn balance_a(&self, s: usize, near: bool) -> u32 {
        let r = &self.r;
        let (q, n) = (s as u32 * 0x2000, s as u32 * 0x100);
        let other = (self.bb_get(0x35C, 0xC00) == 1) as u32;
        let mut bad = 0;
        self.bb(0x8104 + n, 1, 0);
        self.bb(0x8154 + n, 4, 0);
        self.rf(s, 5, 1, 0);
        for (at, v) in [(0x8008, 0x80), (0x8080, 0), (0x8088, 0x81FF_010A), (0x80D0, 0x20_0000), (0x8074, 1 << 31), (0x81DC + n, 0)]
        {
            self.bb(at, ALL, v);
        }
        self.bb(0x8120 + n, ALL, 0xCE00_0A08);
        for step in 1..=3 {
            self.leak_table(s, near, step);
            // Ready to send to itself.
            self.bb(0x12B8 + q, 1 << 30, 1);
            self.bb(0x30C, 0xFF00_0000, 0x1F);
            delay_us(1);
            self.bb(0x30C, 0xFF00_0000, 0x13);
            self.bb(0x32C, 0xFFFF_0000, 1);
            delay_us(1);
            self.bb(0x32C, 0xFFFF_0000, 0x41);
            delay_us(1);
            self.bb(0x20FC, 0xFFFF_0000, 0x303);
            self.bb(0x20FC, 0xFFFF_0000, 0);
            if near {
                self.rf(s, 0x90, 3, 0);
                self.rf(s, 0xDE, 0xF_E000, 0x3F);
                self.rf(s, 0x51, 1 << 19, 0);
                self.rf(s, 0x51, 1 << 11, 1);
                self.rf(s, 0x52, 1 << 11, 1);
            } else {
                self.rf(s, 0x85, 3, 0);
                self.rf(s, 0xDE, 0xF_E000, 0x3F);
                self.rf(s, 0x60, 7, 7);
            }
            self.rf(s, 0x55, 1, 0);
            self.rf(s, 0xEF, 4, 1);
            self.rf(s, 0xDF, 4, 0);
            self.rf(s, 0x33, 0x3FF, if near { 0 } else { 0x100 });
            self.rf(s, 9, RF, 0x8_0200);
            self.rf(s, 8, RF, 0x8_0200);
            if !near {
                self.rf(s, 0x3F, RF, 1);
                self.rf(s, 0x3F, RF, 0);
            }
            self.rf(s, 0, RF, 0x4_03E0 | other);
            delay_us(1);
            // What escapes without a signal.
            let tone = if near { 9 } else { 0x12 };
            self.rf(s, 0x56, 0xFFFF, if near { 0xE5E0 } else { 0xE4E0 });
            r.c32(0x1_8034, 0, 0x30);
            self.bb(0x8020, RF, self.rf_get(s, 0, RF) | other);
            self.bb(0x8124 + n, 0xF00, 0);
            self.bb(0x8154 + n, 0x100, 1);
            self.bb(0x8154 + n, 8, 1);
            self.bb(0x8154 + n, 3, 0);
            self.bb(0xC60, 2, 1);
            self.bb(0x8010, 0xFF, 0);
            self.bb(0x81CC + n, ALL, tone);
            self.bb(0x802C, 0xFFF, 9);
            bad &= !3;
            bad |= self.shot(s, 1, true) as u32;
            delay_us(10);
            self.bb(0x81CC + n, ALL, tone);
            self.bb(0x802C, 0xFFF, 9);
            bad |= (self.shot(s, 2, true) as u32) << 1;
            if self.leak_ok(s) {
                break;
            }
        }
        // Sending, at four strengths.
        let steps: [(u32, u32, u32); 4] = if near {
            [(0x60E8, 0, 9), (0x60F0, 1, 0x12), (0x61E8, 1, 0x12), (0x61ED, 1, 0x12)]
        } else {
            [(0xE466, 0, 0x12), (0x646D, 0, 0x12), (0xE4E2, 0, 0x12), (0x64ED, 0, 0x1B)]
        };
        for (i, (gain, weaker, tone)) in steps.into_iter().enumerate() {
            self.bb(0x8148 + n, 0x1F, if near { 8 } else { 4 });
            self.rf(s, 0x56, 0xFFFF, gain);
            if near {
                self.rf(s, 0x51, 1 << 11, weaker);
                self.rf(s, 0x52, 1 << 11, weaker);
            }
            self.bb(0x81CC + n, ALL, tone);
            self.bb(0x8124 + n, 0xF00, 0);
            self.bb(0x8154 + n, 0x100, 1);
            self.bb(0x8154 + n, 8, 1);
            self.bb(0x8154 + n, 3, i as u32);
            self.bb(0x8010, 0xFF, 0);
            self.bb(0x802C, 0xFFF, 0x25);
            bad |= (self.shot(s, 8, false) as u32) << (4 + i);
        }
        self.bb(0x8124 + n, 0xF00, 5);
        // Listening.
        self.bb(0x8120 + n, ALL, 0x4400_0A08);
        self.bb(0x12A0 + q, 7 << 16, 1);
        self.bb(0x12A0 + q, 1 << 19, 1);
        self.bb(0x700, 1 << 24, 1);
        self.bb(0x700, 3 << 25, 0);
        self.bb(0x12B8 + q, 1 << 30, 1);
        self.bb(0x30C, 0xFF00_0000, 3);
        self.bb(0x32C, 0xFFFF_0000, 0xA041);
        delay_us(1);
        self.bb(0x30C, 3 << 26, 3);
        self.bb(0x32C, 1 << 22, 0);
        delay_us(1);
        self.bb(0x32C, 1 << 22, 1);
        self.bb(0x30C, 3 << 26, 0);
        delay_us(1);
        self.bb(0x20FC, 0xFFFF_0000, 0x303);
        self.bb(0x20FC, 0xFFFF_0000, 0);
        self.rf(s, 0, 0xF_0000, 7);
        if !near {
            self.rf(s, 2, 7 << 16, 5);
        }
        self.rf(s, 0x20, if near { 0x100 } else { 0x80 }, 1);
        self.rf(s, 0x1F, RF, self.rf_get(s, 0x18, RF));
        self.rf(s, 0x1E, 0x3F, 0x13);
        self.rf(s, 0x1E, 1 << 19, 0);
        self.rf(s, 0x1E, 1 << 19, 1);
        delay_us(128);
        let steps: &[(u32, u32, u32)] =
            if near { &[(0x1E0, 0x15, 0)] } else { &[(0x18C, 0, 7), (0x1A0, 0, 5), (0x28C, 7, 1), (0x2A0, 0x30, 1)] };
        let mut found = 0x4000_0000;
        for (i, (gain, more, less)) in steps.iter().enumerate() {
            self.rf(s, 0, 0x3FF0, *gain);
            if near {
                self.rf(s, 0x83, 0x1_FC00, *more);
                self.rf(s, 0x83, 0x300, *less);
            } else {
                self.rf(s, 0x8C, 0x3F8, *more);
                self.rf(s, 0x8C, 0x1C00, *less);
            }
            r.c32(0x1_8034, 0, 0x30);
            self.bb(0x8024, RF, self.rf_get(s, 0, RF) | other);
            self.bb(0x8018, ALL, 0x4001_0100);
            self.bb(0x8124 + n, 15, 0);
            self.bb(0x8154 + n, 0x100, 1);
            self.bb(0x8154 + n, 8, 0);
            self.bb(0x8154 + n, 3, i as u32);
            self.bb(0xC60, 2, 1);
            self.bb(0x8010, 0xFF, 0);
            self.bb(0x802C, 0xFFF_0000, 0x11);
            let fail = self.shot(s, if near { 6 } else { 11 }, true);
            bad |= (fail as u32) << (8 + i);
            if near {
                found = if fail { 0x4000_0002 } else { self.bb_get(0x813C + n, ALL) | 2 };
            }
        }
        self.rf(s, 0x20, if near { 0x100 } else { 0x80 }, 0);
        self.rf(s, 0x1E, 1 << 19, 0);
        if !near {
            self.rf(s, 2, 7 << 16, 0);
            self.bb(0x8124 + n, 15, 5);
        }
        // As it was, with what it found.
        self.bb(0x8138 + n, ALL, 0x4000_0000);
        self.bb(0x813C + n, ALL, found);
        for (at, v) in [(0x8008, 0), (0x8074, 0), (0x8088, 1 << 31), (0x80D0, 0)] {
            self.bb(at, ALL, v);
        }
        self.bb(0x80E0, 1, 0);
        self.bb(0x8120 + n, ALL, 0x1001_0000);
        self.bb(0x8140 + n, 0x100, 0);
        self.bb(0x8150 + n, ALL, 0xE4E4_E4E4);
        self.bb(0x8154 + n, 0x100, 0);
        self.bb(0x81CC + n, 0x3F, 0);
        self.bb(0x81DC + n, ALL, 2);
        self.rf(s, 0xEF, 4, 0);
        self.rf(s, 0xDE, 0xF_E000, 0);
        self.rf(s, 0, 0xF_0000, 3);
        self.rf(s, 0x5C, 1 << 19, 0);
        self.rf(s, 0x5E, 1 << 19, 0);
        self.rf(s, 5, 1, 1);
        bad
    }

    fn balance_b(&self, s: usize, near: bool) -> u32 {
        let n = s as u32 * 0x100;
        let mut bad = 0;
        self.bb(0x8104 + n, 1, 0);
        self.bb(0x8154 + n, 8, 0);
        self.rf(s, 5, 1, 0);
        self.rf(s, 0x1_0005, 1, 0);
        self.bb(0x8008, ALL, 0x80);
        self.bb(0x8088, ALL, 0x81FF_010A);
        let clocks = |a: u32, b: u32, c: u32, d: u32| {
            self.bb(0x12B8, 1 << 30, 1);
            self.bb(0x32B8, 1 << 30, 1);
            delay_us(1);
            self.bb(0x30C, 0xFF00_0000, a);
            delay_us(1);
            self.bb(0x30C, 0xFF00_0000, b);
            self.bb(0x32C, 0xFFFF_0000, c);
            delay_us(1);
            self.bb(0x32C, 0xFFFF_0000, d);
        };
        clocks(0x1F, 0x13, 1, 0x41);
        for step in 1..=3 {
            self.leak_table(s, near, step);
            if near {
                self.rf(s, 0x90, 0x300, 0);
                self.rf(s, 0x51, 1 << 19, 0);
                self.rf(s, 0x51, 1 << 11, 0);
                self.rf(s, 0x52, 1 << 11, 1);
            } else {
                self.rf(s, 0x85, 3, 0);
                self.rf(s, 0x60, 7, 1);
            }
            self.rf(s, 0x55, 0x1F, 0);
            self.rf(s, 0xEF, 4, 1);
            self.rf(s, 0x33, 0xFF, if near { 0 } else { 0x80 });
            self.rf(s, 0, 0xF_FFF0, 0x403E);
            delay_us(1);
            // What escapes without a signal: roughly, and then finely.
            self.bb(0x802C, 0xFFF, 0x21);
            self.rf(s, 0x11, 3, 0);
            self.rf(s, 0x11, 0x70, if near { 6 } else { 4 });
            bad &= !3;
            for (bit, order) in [(0, 1), (1, 2)] {
                self.rf(s, 0x11, 0x1_F000, 0);
                self.bb(0x81CC + n, ALL, 9);
                if bit == 1 {
                    self.bb(0x802C, 0xFFF, 0x21);
                }
                bad |= (self.shot(s, order, true) as u32) << bit;
                self.rf(s, 0x11, 0x1_F000, 0x12);
                self.bb(0x81CC + n, ALL, 0x24);
                self.shot(s, 3, true);
            }
            if self.leak_ok(s) {
                break;
            }
        }
        // Sending, at four strengths.
        let steps: [(u32, u32, u32); 4] = if near {
            [(4, 8, 9), (4, 0xE, 0x12), (6, 6, 0x1B), (6, 0xE, 0x24)]
        } else {
            [(3, 8, 0x12), (3, 0xE, 0x12), (6, 6, 0x12), (6, 0xE, 0x1B)]
        };
        let mut fail = false;
        for (i, (track, gain, tone)) in steps.into_iter().enumerate() {
            self.rf(s, 0x11, 3, 0);
            self.rf(s, 0x11, 0x70, track);
            self.rf(s, 0x11, 0x1_F000, gain);
            self.bb(0x81CC + n, ALL, tone);
            self.bb(0x8154 + n, 0x100, 1);
            self.bb(0x8154 + n, 0x10, 1);
            self.bb(0x8154 + n, 4, 0);
            self.bb(0x8154 + n, 3, i as u32);
            self.bb(0x8010, 0xFF, 0);
            let f = self.shot(s, 8, false);
            bad |= (f as u32) << (4 + i);
            fail |= f;
        }
        self.bb(0x8124 + n, 0xF00, if fail { 0 } else { 5 });
        let sent = if fail { 0x4000_0002 } else { 0x4000_0000 };
        // Listening.
        clocks(0xF, 3, 0xA001, 0xA041);
        for q in [0, 0x2000] {
            self.bb(0x12A0 + q, 7 << 16, 1);
            self.bb(0x12A0 + q, 1 << 19, 1);
        }
        self.bb(0x700, 1 << 24, 1);
        self.bb(0x700, 3 << 25, 0);
        self.rf(s, 0, 0xF_0000, 12);
        self.rf(s, 0x20, if near { 0x100 } else { 0x80 }, 1);
        self.rf(s, 0x1F, RF, self.rf_get(s, 0x18, RF));
        let steps: [(u32, u32, u32); 4] = if near {
            [(0x212, 0, 3), (0x21C, 0, 3), (0x350, 0x28, 2), (0x360, 0x5F, 1)]
        } else {
            [(0x190, 0xF, 3), (0x198, 0xF, 1), (0x350, 0x3F, 0), (0x352, 0x7F, 0)]
        };
        let mut fail = false;
        for (i, (gain, more, less)) in steps.into_iter().enumerate() {
            self.rf(s, 0, 0x3FF0, gain);
            if near {
                self.rf(s, 0x83, 0x1_FC00, more);
                self.rf(s, 0x83, 0x300, less);
            } else {
                self.rf(s, 0x8C, 0x7F, more);
                self.rf(s, 0x8C, 0x180, less);
            }
            self.bb(0x8154 + n, 0x100, 1);
            self.bb(0x8154 + n, 0x10, 0);
            self.bb(0x8154 + n, 7, i as u32);
            let f = self.shot(s, 11, true);
            bad |= (f as u32) << (8 + i);
            fail |= f;
        }
        self.rf(s, 0x20, 0x80, 0);
        self.bb(0x8124 + n, 15, if fail { 0 } else { 5 });
        // As it was, with what it found.
        self.bb(0x8138 + n, ALL, sent);
        self.bb(0x813C + n, ALL, if fail { 0x4000_0002 } else { 0x4000_0000 });
        self.bb(0x8000, ALL, 0xE19 + (s as u32) * 16);
        self.r.wait(0x1_BFF8, 0xFF, 0x55, 8200);
        self.bb(0x8010, 0xFF, 0);
        self.bb(0x8008, ALL, 0);
        self.bb(0x8088, ALL, 1 << 31);
        self.bb(0x8120, 1 << 28, 0);
        self.bb(0x8220, 1 << 28, 0);
        self.bb(0x8220, 1 << 16, 0);
        self.rf(s, 0xEF, 4, 0);
        self.rf(s, 0, 0xF_0000, 3);
        self.rf(s, 5, 1, 1);
        self.rf(s, 0x1_0005, 1, 1);
        bad
    }

    // ---- the meter of its power ----

    /// It measures what it sends and corrects it. `all`: from the beginning, and not only what
    /// changes with the part of the air.
    fn power_meter(&mut self, ch: u8, all: bool) {
        let near = ch <= 14;
        let part = part_of(ch);
        let band = if near { "2g" } else { "5g" };
        if self.b {
            for q in [0, 0x2000] {
                self.bb(0x5820 + q, 1 << 31, 0);
                self.bb(0x5818 + q, 3 << 27, 1);
                self.bb(0x58E4 + q, 1 << 14, 1);
            }
        } else {
            self.list("tssi_disable");
        }
        for (s, n) in SIDES.into_iter().enumerate() {
            self.rf(s, 0x7F, if near { 2 } else { 0x100 }, 1);
            self.list("tssi_sys");
            if self.b {
                self.list(&format!("tssi_sys_{n}_{band}"));
                if all {
                    self.list(&format!("tssi_init_txpwr_{n}"));
                    self.list(&format!("tssi_init_txpwr_he_tb_{n}"));
                    self.list(&format!("tssi_dck_{n}"));
                }
                self.heat(s, part);
                if all {
                    self.list(&format!("tssi_dac_gain_{n}"));
                    self.list(&format!("tssi_slope_{n}_{band}"));
                }
                self.list(&format!("tssi_align_{n}_{}_all", ["2g", "5g1", "5g2", "5g3"][part]));
                if all {
                    self.list(&format!("tssi_slope_{n}"));
                }
            } else {
                self.list(&format!("tssi_sys_{band}"));
                if all {
                    self.list(&format!("tssi_txpwr_ctrl_bb_{n}"));
                    self.list(&format!("tssi_txpwr_ctrl_bb_{band}"));
                    self.list(&format!("tssi_txpwr_ctrl_bb_he_tb_{n}"));
                    self.list(&format!("tssi_dck_{n}"));
                }
                self.heat(s, part);
                if all {
                    self.list(&format!("tssi_dac_gain_tbl_{n}"));
                    self.list(&format!("tssi_slope_cal_org_{n}"));
                    self.list(&format!("tssi_rf_gap_tbl_{n}"));
                    self.list(&format!("tssi_slope_{n}"));
                }
                self.list(&format!("tssi_pak_{n}_{}", ["2g", "5g_1", "5g_3", "5g_4"][part]));
            }
        }
        for (s, n) in SIDES.into_iter().enumerate() {
            let q = s as u32 * 0x2000;
            if self.b {
                self.bb(0x5814 + q, 1 << 11, 0);
                self.bb(0x58E4 + q, 0xF_F800, 0x10);
                self.bb(0x58E4 + q, 1 << 14, 0);
                self.bb(0x5820 + q, 1 << 31, 0);
                self.bb(0x5820 + q, 1 << 31, 1);
                self.rf(s, 0x1_0055, 0x80, 1);
                self.bb(0x5818 + q, 3 << 27, 3);
                self.bb(0x5818 + q, 0xFF, 0xC0);
                self.bb(0x5818 + q, 1 << 28, 0);
                self.bb(0x5818 + q, 1 << 28, 1);
            } else {
                self.list(&format!("tssi_track_{n}"));
                self.list(&format!("tssi_txagc_ofst_mv_avg_{n}"));
                self.list(&format!("tssi_enable_{n}"));
            }
        }
        self.measures = true;
        // What the factory measured of this card.
        let (slow, fast, trim) = power_places(ch);
        let place = |s: usize| [0x210, 0x23A][s];
        for s in 0..2 {
            let cal: Vec<i32> = (0..8).map(|j| self.fuses.cal[[0x5D6, 0x5AB][s] - j - 0x580] as i8 as i32).collect();
            let trim = if cal.iter().all(|v| *v == -1) { 0 } else { cal[trim] };
            let map = |at: usize| self.fuses.map[place(s) + at] as i8 as i32;
            let (slow, fast) = (map(slow) + trim, map(if fast < 5 { 6 + fast } else { 18 + fast - 5 }) + trim);
            let q = s as u32 * 0x2000;
            for at in [0x5858, 0x5860] {
                self.bb(at + q, 0x3F_F000, slow as u32);
            }
            for at in [0x5838, 0x5840, 0x5848, 0x5850, 0x5828, 0x5830] {
                self.bb(at + q, 0x3F_F000, fast as u32);
            }
        }
        if !self.b && all {
            self.list("tssi_tracking");
        }
    }

    /// How its power changes as it warms up.
    fn heat(&self, s: usize, part: usize) {
        let q = s as u32 * 0x2000;
        let warm = self.fuses.map[0x2D0 + s];
        self.bb(0x5810 + q, 1 << 16, 0);
        self.bb(0x5810 + q, 1 << 24, 1);
        let start = if warm == 0xFF { 32 } else { warm as u32 };
        self.bb(0x5810 + q, 0xFC00, start);
        self.bb(0x5864 + q, 0x3F0_0000, start);
        let mut change = [0u8; 64];
        // Colder and hotter: of the second side first in the table.
        let (cold, hot) = if part == 0 { (2 - 2 * s, 3 - 2 * s) } else { (9 - 6 * s + part, 12 - 6 * s + part) };
        let row = |r: usize| self.part("heat").get(r * 30..r * 30 + 30);
        if let (true, Some(cold), Some(hot)) = (warm != 0xFF, row(cold), row(hot)) {
            for i in 0..32 {
                change[i] = cold[i.min(29)].wrapping_neg();
                change[63 - i] = hot[(i + 1).min(29)];
            }
        }
        for (i, w) in change.chunks_exact(4).enumerate() {
            self.r.w32(0x1_5C00 + q + i as u32 * 4, u32_at(w, 0));
        }
        self.bb(0x5864 + q, 1 << 26, 1);
        self.bb(0x5864 + q, 1 << 26, 0);
    }
}

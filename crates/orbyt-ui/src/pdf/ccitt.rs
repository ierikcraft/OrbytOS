//! CCITT fax decoder (T.4 one- and two-dimensional, T.6 / Group 4) for scanned PDFs.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use super::Dict;

const WHITE_TERM: [&str; 64] = [
    "00110101", "000111", "0111", "1000", "1011", "1100", "1110", "1111", "10011", "10100", "00111", "01000", "001000", "000011", "110100", "110101", "101010",
    "101011", "0100111", "0001100", "0001000", "0010111", "0000011", "0000100", "0101000", "0101011", "0010011", "0100100", "0011000", "00000010", "00000011",
    "00011010", "00011011", "00010010", "00010011", "00010100", "00010101", "00010110", "00010111", "00101000", "00101001", "00101010", "00101011", "00101100",
    "00101101", "00000100", "00000101", "00001010", "00001011", "01010010", "01010011", "01010100", "01010101", "00100100", "00100101", "01011000", "01011001",
    "01011010", "01011011", "01001010", "01001011", "00110010", "00110011", "00110100",
];

const WHITE_MAKEUP: [&str; 27] = [
    "11011", "10010", "010111", "0110111", "00110110", "00110111", "01100100", "01100101", "01101000", "01100111", "011001100", "011001101", "011010010",
    "011010011", "011010100", "011010101", "011010110", "011010111", "011011000", "011011001", "011011010", "011011011", "010011000", "010011001", "010011010",
    "011000", "010011011",
];

const BLACK_TERM: [&str; 64] = [
    "0000110111", "010", "11", "10", "011", "0011", "0010", "00011", "000101", "000100", "0000100", "0000101", "0000111", "00000100", "00000111", "000011000",
    "0000010111", "0000011000", "0000001000", "00001100111", "00001101000", "00001101100", "00000110111", "00000101000", "00000010111", "00000011000",
    "000011001010", "000011001011", "000011001100", "000011001101", "000001101000", "000001101001", "000001101010", "000001101011", "000011010010",
    "000011010011", "000011010100", "000011010101", "000011010110", "000011010111", "000001101100", "000001101101", "000011011010", "000011011011",
    "000001010100", "000001010101", "000001010110", "000001010111", "000001100100", "000001100101", "000001010010", "000001010011", "000000100100",
    "000000110111", "000000111000", "000000100111", "000000101000", "000001011000", "000001011001", "000000101011", "000000101100", "000001011010",
    "000001100110", "000001100111",
];

const BLACK_MAKEUP: [&str; 27] = [
    "0000001111", "000011001000", "000011001001", "000001011011", "000000110011", "000000110100", "000000110101", "0000001101100", "0000001101101",
    "0000001001010", "0000001001011", "0000001001100", "0000001001101", "0000001110010", "0000001110011", "0000001110100", "0000001110101", "0000001110110",
    "0000001110111", "0000001010010", "0000001010011", "0000001010100", "0000001010101", "0000001011010", "0000001011011", "0000001100100", "0000001100101",
];

const EXT_MAKEUP: [&str; 13] = [
    "00000001000", "00000001100", "00000001101", "000000010010", "000000010011", "000000010100", "000000010101", "000000010110", "000000010111", "000000011100",
    "000000011101", "000000011110", "000000011111",
];

type Table = BTreeMap<(u8, u16), u16>;

fn code(s: &str) -> (u8, u16) {
    (s.len() as u8, s.bytes().fold(0u16, |a, b| (a << 1) | (b - b'0') as u16))
}

fn build(term: &[&str], makeup: &[&str]) -> Table {
    let mut t = BTreeMap::new();
    for (i, s) in term.iter().enumerate() {
        t.insert(code(s), i as u16);
    }
    for (i, s) in makeup.iter().enumerate() {
        t.insert(code(s), (i as u16 + 1) * 64);
    }
    for (i, s) in EXT_MAKEUP.iter().enumerate() {
        t.insert(code(s), 1792 + i as u16 * 64);
    }
    t
}

struct Bits<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Bits<'a> {
    fn bit(&mut self) -> Option<u16> {
        let byte = *self.d.get(self.p / 8)?;
        let b = (byte >> (7 - self.p % 8)) & 1;
        self.p += 1;
        Some(b as u16)
    }
    fn peek(&self, n: usize) -> u32 {
        let mut v = 0u32;
        for i in 0..n {
            let q = self.p + i;
            let b = self.d.get(q / 8).map(|x| (x >> (7 - q % 8)) & 1).unwrap_or(0);
            v = (v << 1) | b as u32;
        }
        v
    }
    fn align(&mut self) {
        self.p = (self.p + 7) / 8 * 8;
    }
    fn done(&self) -> bool {
        self.p / 8 >= self.d.len()
    }
}

fn run(b: &mut Bits, t: &Table) -> Option<usize> {
    let mut total = 0usize;
    loop {
        let mut v = 0u16;
        let mut found = None;
        for len in 1..=13u8 {
            v = (v << 1) | b.bit()?;
            if let Some(&r) = t.get(&(len, v)) {
                found = Some(r);
                break;
            }
        }
        let r = found? as usize;
        total += r;
        if r < 64 {
            return Some(total);
        }
    }
}

enum Mode {
    Pass,
    Horiz,
    V(i32),
    Eol,
}

fn mode(b: &mut Bits) -> Option<Mode> {
    if b.bit()? == 1 {
        return Some(Mode::V(0));
    }
    // 0…
    let x = b.bit()?;
    let y = b.bit()?;
    match (x, y) {
        (1, 1) => return Some(Mode::V(1)),
        (1, 0) => return Some(Mode::V(-1)),
        (0, 1) => return Some(Mode::Horiz),
        _ => {}
    }
    // 000…
    if b.bit()? == 1 {
        return Some(Mode::Pass);
    }
    // 0000…
    let a = b.bit()?;
    let c = b.bit()?;
    match (a, c) {
        (1, 1) => return Some(Mode::V(2)),
        (1, 0) => return Some(Mode::V(-2)),
        _ => {}
    }
    if a == 0 && c == 1 {
        let e = b.bit()?;
        return Some(if e == 1 { Mode::V(3) } else { Mode::V(-3) });
    }
    // 000000… : EOL or extension
    let rest = b.peek(6);
    if rest == 1 {
        b.p += 6;
        return Some(Mode::Eol);
    }
    None
}

fn skip_eol(b: &mut Bits) -> bool {
    // EOL = 000000000001, possibly after fill zeros.
    let save = b.p;
    let mut zeros = 0;
    while !b.done() && b.peek(1) == 0 && zeros < 64 {
        b.p += 1;
        zeros += 1;
    }
    if zeros >= 11 && b.peek(1) == 1 {
        b.p += 1;
        return true;
    }
    b.p = save;
    false
}

/// Decodes to packed 1-bit rows (PDF sample convention: 0 = black unless /BlackIs1).
pub fn decode(data: &[u8], p: &Dict, w: usize, h: usize) -> Option<Vec<u8>> {
    let geti = |k: &str, d: i64| p.get(k).and_then(|o| o.as_int()).unwrap_or(d);
    let getb = |k: &str, d: bool| p.get(k).and_then(|o| o.as_bool()).unwrap_or(d);
    let k = geti("K", 0);
    let cols = geti("Columns", 1728).max(1) as usize;
    let rows = match geti("Rows", 0) {
        r if r > 0 => r as usize,
        _ => h,
    };
    let black1 = getb("BlackIs1", false);
    let align = getb("EncodedByteAlign", false);
    let cols = if w > 0 { w } else { cols };
    let rows = if h > 0 { h } else { rows };
    if cols == 0 || rows == 0 || cols * rows > 100_000_000 {
        return None;
    }
    let wt = build(&WHITE_TERM, &WHITE_MAKEUP);
    let bt = build(&BLACK_TERM, &BLACK_MAKEUP);
    let stride = (cols + 7) / 8;
    let mut out = vec![if black1 { 0u8 } else { 0xFFu8 }; stride * rows];
    let mut b = Bits { d: data, p: 0 };
    let mut refl: Vec<usize> = vec![cols, cols];
    for y in 0..rows {
        if b.done() {
            break;
        }
        if align && k < 0 {
            b.align();
        }
        let eol = if k >= 0 { skip_eol(&mut b) } else { false };
        if align && k >= 0 && !eol {
            b.align();
            skip_eol(&mut b);
        }
        let two_d = if k < 0 {
            true
        } else if k > 0 {
            b.bit().map(|v| v == 0).unwrap_or(false)
        } else {
            false
        };
        let mut cur: Vec<usize> = Vec::with_capacity(refl.len() + 4);
        let ok = if two_d { line_2d(&mut b, &refl, &mut cur, cols, &wt, &bt) } else { line_1d(&mut b, &mut cur, cols, &wt, &bt) };
        // Paint black runs.
        let row = &mut out[y * stride..(y + 1) * stride];
        let mut i = 0;
        while i + 1 < cur.len() + 1 {
            let s = *cur.get(i).unwrap_or(&cols);
            let e = *cur.get(i + 1).unwrap_or(&cols);
            for x in s.min(cols)..e.min(cols) {
                if black1 {
                    row[x / 8] |= 0x80 >> (x % 8);
                } else {
                    row[x / 8] &= !(0x80 >> (x % 8));
                }
            }
            i += 2;
        }
        if !ok {
            break;
        }
        cur.push(cols);
        cur.push(cols);
        refl = cur;
    }
    Some(out)
}

/// Runs of one line: `cur` gets the positions where the colour changes (white first).
fn line_1d(b: &mut Bits, cur: &mut Vec<usize>, cols: usize, wt: &Table, bt: &Table) -> bool {
    let mut x = 0usize;
    let mut white = true;
    while x < cols {
        let Some(r) = run(b, if white { wt } else { bt }) else { return false };
        x = (x + r).min(cols);
        if x < cols || !white {
            cur.push(x);
        }
        white = !white;
    }
    while cur.last() == Some(&cols) {
        cur.pop();
    }
    true
}

fn line_2d(b: &mut Bits, refl: &[usize], cur: &mut Vec<usize>, cols: usize, wt: &Table, bt: &Table) -> bool {
    let mut a0: isize = -1;
    let mut white = true;
    let mut guard = 0;
    while (a0 as i64) < cols as i64 {
        guard += 1;
        if guard > cols * 4 + 16 {
            return false;
        }
        // b1: first change on the reference line right of a0 with the opposite colour of a0.
        let mut i = 0;
        while i < refl.len() && (refl[i] as isize <= a0 || (i % 2 == 0) != white) {
            i += 1;
        }
        let b1 = *refl.get(i).unwrap_or(&cols);
        let b2 = *refl.get(i + 1).unwrap_or(&cols);
        let Some(m) = mode(b) else { return false };
        match m {
            Mode::Pass => {
                a0 = b2 as isize;
            }
            Mode::Horiz => {
                let start = a0.max(0) as usize;
                let Some(r1) = run(b, if white { wt } else { bt }) else { return false };
                let Some(r2) = run(b, if white { bt } else { wt }) else { return false };
                let a1 = (start + r1).min(cols);
                let a2 = (a1 + r2).min(cols);
                cur.push(a1);
                cur.push(a2);
                a0 = a2 as isize;
            }
            Mode::V(d) => {
                let a1 = (b1 as isize + d as isize).clamp(0, (cols as isize).max(0));
                cur.push(a1 as usize);
                a0 = a1;
                white = !white;
            }
            Mode::Eol => return false,
        }
    }
    while cur.last() == Some(&cols) {
        cur.pop();
    }
    true
}

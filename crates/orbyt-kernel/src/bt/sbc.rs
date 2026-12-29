//! SBC, the sound format every Bluetooth headset understands (A2DP specification, appendix B):
//! 48 kHz, two channels, 8 bands, 16 blocks. Each frame carries 128 samples of each channel.

use alloc::vec::Vec;

pub const SAMPLES: usize = 128;
const BANDS: usize = 8;
const BLOCKS: usize = 16;

/// Window of the filter that splits the sound into bands.
#[rustfmt::skip]
const WINDOW: [f32; 80] = [
    0.00000000E+00, 1.56575398E-04, 3.43256425E-04, 5.54620202E-04, 8.23919506E-04, 1.13992507E-03, 1.47640169E-03, 1.78371725E-03,
    2.01182542E-03, 2.10371989E-03, 1.99454554E-03, 1.61656283E-03, 9.02154502E-04, -1.78805361E-04, -1.64973098E-03, -3.49717454E-03,
    5.65949473E-03, 8.02941163E-03, 1.04584443E-02, 1.27472335E-02, 1.46525263E-02, 1.59045603E-02, 1.62208471E-02, 1.53184106E-02,
    1.29371806E-02, 8.85757540E-03, 2.92408442E-03, -4.91578024E-03, -1.46404076E-02, -2.61098752E-02, -3.90751381E-02, -5.31873032E-02,
    6.79989431E-02, 8.29847578E-02, 9.75753918E-02, 1.11196689E-01, 1.23264548E-01, 1.33264415E-01, 1.40753505E-01, 1.45389847E-01,
    1.46955068E-01, 1.45389847E-01, 1.40753505E-01, 1.33264415E-01, 1.23264548E-01, 1.11196689E-01, 9.75753918E-02, 8.29847578E-02,
    -6.79989431E-02, -5.31873032E-02, -3.90751381E-02, -2.61098752E-02, -1.46404076E-02, -4.91578024E-03, 2.92408442E-03, 8.85757540E-03,
    1.29371806E-02, 1.53184106E-02, 1.62208471E-02, 1.59045603E-02, 1.46525263E-02, 1.27472335E-02, 1.04584443E-02, 8.02941163E-03,
    -5.65949473E-03, -3.49717454E-03, -1.64973098E-03, -1.78805361E-04, 9.02154502E-04, 1.61656283E-03, 1.99454554E-03, 2.10371989E-03,
    2.01182542E-03, 1.78371725E-03, 1.47640169E-03, 1.13992507E-03, 8.23919506E-04, 5.54620202E-04, 3.43256425E-04, 1.56575398E-04,
];

/// Cosines of 0 to 8 sixteenths of half a turn.
const COS: [f32; 9] = [1.0, 0.980_785_3, 0.923_879_5, 0.831_469_6, 0.707_106_77, 0.555_570_24, 0.382_683_43, 0.195_090_32, 0.0];

/// How much less each band is heard, at 48 kHz.
const OFFSET: [i32; BANDS] = [-4, 0, 0, 0, 0, 0, 1, 2];

/// `cos(n π / 16)`
fn cos(n: i32) -> f32 {
    let n = n.rem_euclid(32);
    let n = if n > 16 { 32 - n } else { n } as usize;
    if n <= 8 { COS[n] } else { -COS[16 - n] }
}

struct Bits {
    out: Vec<u8>,
    held: u32,
    n: u32,
}

impl Bits {
    fn put(&mut self, v: u32, n: u32) {
        for k in (0..n).rev() {
            self.held = self.held << 1 | (v >> k & 1);
            self.n += 1;
            if self.n == 8 {
                self.out.push(self.held as u8);
                (self.held, self.n) = (0, 0);
            }
        }
    }
}

fn crc(mut c: u8, v: u32, n: u32) -> u8 {
    for k in (0..n).rev() {
        let bit = (v >> k & 1) as u8;
        let top = c >> 7;
        c <<= 1;
        if top ^ bit != 0 {
            c ^= 0x1D;
        }
    }
    c
}

pub struct Encoder {
    past: [[f32; 80]; 2],
    turn: [[f32; 16]; BANDS],
    /// Both channels share what they have in common.
    joint: bool,
    pool: i32,
}

/// Bytes of each frame.
pub fn size(joint: bool, pool: u8) -> usize {
    4 + BANDS + (joint as usize * BANDS + BLOCKS * pool as usize).div_ceil(8)
}

impl Encoder {
    pub fn new(joint: bool, pool: u8) -> Encoder {
        let turn = core::array::from_fn(|i| core::array::from_fn(|k| cos((2 * i as i32 + 1) * (k as i32 - 4))));
        Encoder { past: [[0.0; 80]; 2], turn, joint, pool: pool as i32 }
    }

    /// The bands of 8 new samples of a channel.
    fn split(&mut self, ch: usize, new: impl Iterator<Item = i16>) -> [f32; BANDS] {
        let x = &mut self.past[ch];
        x.copy_within(0..72, 8);
        for (i, s) in new.enumerate() {
            x[7 - i] = s as f32;
        }
        let y: [f32; 16] = core::array::from_fn(|i| (0..5).map(|k| WINDOW[i + 16 * k] * x[i + 16 * k]).sum());
        core::array::from_fn(|b| self.turn[b].iter().zip(&y).map(|(c, y)| c * y).sum())
    }

    /// Encodes `SAMPLES` stereo samples, adding the frame to `out`.
    pub fn frame(&mut self, pcm: &[[i16; 2]; SAMPLES], out: &mut Vec<u8>) {
        let mut s = [[[0f32; BANDS]; 2]; BLOCKS];
        for (block, new) in s.iter_mut().zip(pcm.chunks_exact(BANDS)) {
            for ch in 0..2 {
                block[ch] = self.split(ch, new.iter().map(|f| f[ch]));
            }
        }
        // Scale of each band: the smallest power of two above everything in it.
        let scale = |m: f32| -> u32 {
            let mut k = 0;
            while k < 15 && m >= (2u32 << k) as f32 {
                k += 1;
            }
            k
        };
        let top = |s: &[[[f32; BANDS]; 2]; BLOCKS], f: &dyn Fn(f32, f32) -> f32, b: usize| {
            s.iter().fold(0f32, |m, x| {
                let v = f(x[0][b], x[1][b]);
                m.max(if v < 0.0 { -v } else { v })
            })
        };
        let mut sf = [[0u32; BANDS]; 2];
        let mut shared = 0u32;
        for b in 0..BANDS {
            (sf[0][b], sf[1][b]) = (scale(top(&s, &|l, _| l, b)), scale(top(&s, &|_, r| r, b)));
            if self.joint && b < BANDS - 1 {
                let (m, d) = (scale(top(&s, &|l, r| (l + r) / 2.0, b)), scale(top(&s, &|l, r| (l - r) / 2.0, b)));
                if m + d < sf[0][b] + sf[1][b] {
                    (sf[0][b], sf[1][b]) = (m, d);
                    shared |= 0x80 >> b;
                    for x in s.iter_mut() {
                        (x[0][b], x[1][b]) = ((x[0][b] + x[1][b]) / 2.0, (x[0][b] - x[1][b]) / 2.0);
                    }
                }
            }
        }
        let bits = self.share(&sf);

        // 48 kHz, 16 blocks, stereo or joint, by loudness, 8 bands.
        let kind = 0xC0 | 0x30 | if self.joint { 0x0C } else { 0x08 } | 1;
        let mut c = crc(crc(0x0F, kind, 8), self.pool as u32, 8);
        let mut w = Bits { out: core::mem::take(out), held: 0, n: 0 };
        for v in [0x9C, kind, self.pool as u32] {
            w.put(v, 8);
        }
        let at = w.out.len();
        w.put(0, 8);
        if self.joint {
            c = crc(c, shared, 8);
            w.put(shared, 8);
        }
        for v in sf.iter().flatten() {
            c = crc(c, *v, 4);
            w.put(*v, 4);
        }
        w.out[at] = c;
        for x in &s {
            for ch in 0..2 {
                for b in 0..BANDS {
                    let n = bits[ch][b] as u32;
                    if n > 0 {
                        let levels = ((1u32 << n) - 1) as f32;
                        let v = (x[ch][b] / (2u32 << sf[ch][b]) as f32 + 1.0) * levels / 2.0;
                        w.put((v.max(0.0) as u32).min((1 << n) - 1), n);
                    }
                }
            }
        }
        if w.n > 0 {
            w.put(0, 8 - w.n);
        }
        *out = w.out;
    }

    /// How many bits each band gets; the headset works out the same.
    fn share(&self, sf: &[[u32; BANDS]; 2]) -> [[i32; BANDS]; 2] {
        let mut need = [[0i32; BANDS]; 2];
        let mut most = 0;
        for ch in 0..2 {
            for b in 0..BANDS {
                let n = sf[ch][b] as i32 - OFFSET[b];
                need[ch][b] = if sf[ch][b] == 0 { -5 } else if n > 0 { n / 2 } else { n };
                most = most.max(need[ch][b]);
            }
        }
        let (mut used, mut step, mut slice) = (0, 0, most + 1);
        loop {
            slice -= 1;
            used += step;
            step = 0;
            for &n in need.iter().flatten() {
                if n > slice + 1 && n < slice + 16 {
                    step += 1;
                } else if n == slice + 1 {
                    step += 2;
                }
            }
            if used + step >= self.pool {
                break;
            }
        }
        if used + step == self.pool {
            used += step;
            slice -= 1;
        }
        let mut bits = need.map(|c| c.map(|n| if n < slice + 2 { 0 } else { (n - slice).min(16) }));
        // What is left over, one at a time from the lowest band.
        for b in 0..BANDS {
            for ch in 0..2 {
                if used < self.pool {
                    if (2..16).contains(&bits[ch][b]) {
                        bits[ch][b] += 1;
                        used += 1;
                    } else if need[ch][b] == slice + 1 && self.pool > used + 1 {
                        bits[ch][b] = 2;
                        used += 2;
                    }
                }
            }
        }
        for b in 0..BANDS {
            for ch in 0..2 {
                if used < self.pool && bits[ch][b] < 16 {
                    bits[ch][b] += 1;
                    used += 1;
                }
            }
        }
        bits
    }
}

//! ASIX network adapters (AX88179/178A gigabit and AX88772 of 100 Mb): the usual ones that do not
//! speak a standard protocol. Here, what is different in them: how they start, how they follow the
//! cable and how they wrap frames. The rest is that of `net`.

use alloc::vec::Vec;

use super::net::{le16, le32, wait, NetIf};
use super::xhci::{UsbDevice, Xhci};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chip {
    /// Gigabit.
    G179,
    /// 100 Mb; with the MAC in the EEPROM or not.
    M772(bool),
}

pub fn chip(vendor: u16, product: u16) -> Option<Chip> {
    Some(match (vendor, product) {
        (0x0B95, 0x1790 | 0x178A)
        | (0x04B4, 0x3610)
        | (0x2001, 0x4A00)
        | (0x0DF6, 0x0072)
        | (0x04E8, 0xA100)
        | (0x17EF, 0x304B)
        | (0x050D, 0x0128)
        | (0x0930, 0x0A13)
        | (0x0711, 0x0179)
        | (0x07C9, 0x000E..=0x0010) => Chip::G179,
        (0x17EF, 0x7203) | (0x0B95, 0x772B | 0x7E2B) | (0x066B, 0x20F9) => Chip::M772(true),
        (0x0B95, 0x7720 | 0x772A)
        | (0x13B1, 0x0018)
        | (0x1557, 0x7720)
        | (0x07D1, 0x3C05)
        | (0x2001, 0x3C05 | 0x1A02)
        | (0x05AC, 0x1402)
        | (0x0DB0, 0xA877) => Chip::M772(false),
        _ => return None,
    })
}

type Done = Result<(), &'static str>;

struct Talk<'a>(&'a mut Xhci, &'a mut UsbDevice);

impl Talk<'_> {
    fn get(&mut self, cmd: u8, value: u16, index: u16, b: &mut [u8]) -> Done {
        match self.0.control_in(self.1, 0xC0, cmd, value, index, b)? {
            n if n == b.len() => Ok(()),
            _ => Err("ASIX: respuesta corta"),
        }
    }
    fn set(&mut self, cmd: u8, value: u16, index: u16, b: &[u8]) -> Done {
        self.0.control_out(self.1, 0x40, cmd, value, index, b).map(|_| ())
    }

    // The gigabit one: registers of the MAC (1) and of the cable's chip (2).
    fn mac(&mut self, r: u16, b: &[u8]) -> Done {
        self.set(1, r, b.len() as u16, b)
    }
    fn phy(&mut self, r: u16) -> u16 {
        let mut b = [0; 2];
        let _ = self.get(2, 3, r, &mut b);
        u16::from_le_bytes(b)
    }
    fn phy_set(&mut self, r: u16, v: u16) -> Done {
        self.set(2, 3, r, &v.to_le_bytes())
    }

    // The one of 100 Mb.
    fn mii<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        for _ in 0..30 {
            let mut s = [0];
            let _ = self.set(0x06, 0, 0, &[]);
            if self.get(0x09, 0, 0, &mut s).is_ok() && s[0] & 1 != 0 {
                break;
            }
            wait(1);
        }
        let r = f(self);
        let _ = self.set(0x0A, 0, 0, &[]);
        r
    }
    fn mii_get(&mut self, phy: u16, r: u16) -> u16 {
        self.mii(|t| {
            let mut b = [0; 2];
            let _ = t.get(0x07, phy, r, &mut b);
            u16::from_le_bytes(b)
        })
    }
    fn mii_set(&mut self, phy: u16, r: u16, v: u16) -> Done {
        self.mii(|t| t.set(0x08, phy, r, &v.to_le_bytes()))
    }
    fn cable_chip(&mut self) -> Result<u16, &'static str> {
        let mut b = [0; 2];
        self.get(0x19, 0, 0, &mut b)?;
        Ok(b[1] as u16 & 0x1F)
    }
}

/// Starts it, and says its address.
pub fn start(hc: &mut Xhci, dev: &mut UsbDevice, chip: Chip) -> Result<[u8; 6], &'static str> {
    let mut t = Talk(hc, dev);
    let mut mac = [0; 6];
    match chip {
        Chip::G179 => {
            t.mac(0x26, &[0, 0])?;
            t.mac(0x26, &[0x20, 0])?;
            wait(200);
            t.mac(0x33, &[3])?;
            wait(100);
            t.get(1, 0x10, 6, &mut mac)?;
            t.mac(0x2E, &[7, 0x4F, 0, 14, 0xFF])?;
            t.mac(0x55, &[0x34])?;
            t.mac(0x54, &[0x52])?;
            // The sums are already done by the system.
            t.mac(0x34, &[0])?;
            t.mac(0x35, &[0])?;
            t.mac(0x0B, &0x03AAu16.to_le_bytes())?;
            t.mac(0x24, &[0x64])?;
            t.mac(0x22, &0x0133u16.to_le_bytes())?;
            // Without the energy saving, that cuts the connection with many switches.
            t.phy_set(0x1F, 3)?;
            t.phy_set(0x19, 0x3246)?;
            t.phy_set(0x1F, 0)?;
            t.phy_set(0, 0x1200)?;
        }
        Chip::M772(eeprom) => {
            let phy = t.cable_chip()?;
            let inside = (phy == 0x10) as u16;
            let mut kind = [0];
            t.get(0x09, 0, 0, &mut kind)?;
            let from = |t: &mut Talk| -> Option<[u8; 6]> {
                let mut m = [0; 6];
                for i in 0..3 {
                    t.get(0x0B, 4 + i as u16, 0, &mut m[2 * i..2 * i + 2]).ok()?;
                }
                super::net::good(m).then_some(m)
            };
            match from(&mut t).filter(|_| eeprom) {
                Some(m) => mac = m,
                None => t.get(0x13, 0, 0, &mut mac)?,
            }
            let steps: &[(u16, u64)] = if kind[0] & 0x70 == 0 {
                t.set(0x1F, 0xB0, 0, &[])?;
                wait(5);
                t.set(0x22, inside, 0, &[])?;
                if inside == 1 { &[(0x40, 10), (0, 60), (0x28, 150)] } else { &[(0x48, 150)] }
            } else {
                t.set(0x1F, 0x80, 0, &[])?;
                wait(5);
                t.set(0x22, inside | 0x10, 0, &[])?;
                wait(10);
                &[(0x60, 10), (0x20, 160), (0, 0), (0x20, 200)]
            };
            for &(v, ms) in steps {
                t.set(0x20, v, 0, &[])?;
                wait(ms);
            }
            if kind[0] & 0x70 == 0x20 {
                t.set(0x2A, 0x8000, 0x8001, &[])?;
            }
            t.set(0x12, 0x15 | 0x0C << 8, 0x12, &[])?;
            t.set(0x14, 0, 0, &mac)?;
            t.set(0x10, 0x8A, 0, &[])?;
            t.set(0x1B, 0x0306, 0, &[])?;
            t.mii_set(phy, 4, 0x01E1)?;
            t.mii_set(phy, 0, 0x1200)?;
        }
    }
    if super::net::good(mac) { Ok(mac) } else { Err("ASIX: dirección MAC no válida") }
}

/// The cable came or changed: the adapter has to be told the speed that was agreed.
pub fn follow(hc: &mut Xhci, dev: &mut UsbDevice, chip: Chip) -> bool {
    let mut t = Talk(hc, dev);
    match chip {
        Chip::G179 => {
            let s = t.phy(0x11);
            if s & 0x400 == 0 {
                return false;
            }
            let mut usb = [0];
            let _ = t.get(1, 0x02, 1, &mut usb);
            // How long it waits to fill a transfer, by the speed of the cable and of the USB.
            let (mode, q) = match (s >> 14, usb[0]) {
                (2, u) if u & 4 != 0 => (0x0139, [7, 0x4F, 0, 14, 0xFF]),
                (2, u) if u & 2 != 0 => (0x0139, [7, 0x20, 3, 14, 0xFF]),
                (2, _) => (0x0139, [7, 0xCC, 0x4C, 14, 8]),
                (1, u) if u & 6 != 0 => (0x0330, [7, 0xAE, 7, 14, 0xFF]),
                (1, _) => (0x0330, [7, 0xCC, 0x4C, 14, 8]),
                _ => (0x0130, [7, 0xCC, 0x4C, 14, 8]),
            };
            let mode: u16 = mode | if s & 0x2000 != 0 { 2 } else { 0 };
            t.mac(0x2E, &q).and_then(|_| t.mac(0x22, &mode.to_le_bytes())).is_ok()
        }
        Chip::M772(_) => {
            let Ok(phy) = t.cable_chip() else { return false };
            t.mii_get(phy, 1);
            if t.mii_get(phy, 1) & 4 == 0 {
                return false;
            }
            let both = t.mii_get(phy, 4) & t.mii_get(phy, 5);
            let mode = match both {
                b if b & 0x100 != 0 => 0x306,
                b if b & 0x80 != 0 => 0x304,
                b if b & 0x40 != 0 => 0x106,
                _ => 0x104,
            };
            t.set(0x1B, mode, 0, &[]).is_ok()
        }
    }
}

/// The endpoints, in an adapter that describes nothing else.
pub fn parse(config: &[u8]) -> Option<NetIf> {
    let (mut i, mut o, mut int, mut ifc) = (None, None, None, None);
    for d in super::descriptors(config) {
        match d[1] {
            4 if d.len() >= 9 => {
                if ifc.is_some() {
                    break;
                }
                ifc = Some((d[2], d[3]));
            }
            5 if d.len() >= 7 => {
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                match (d[3] & 3, d[2] & 0x80 != 0) {
                    (3, true) => int = Some((d[2], mps, d[6])),
                    (2, true) => i = i.or(Some((d[2], mps))),
                    (2, false) => o = o.or(Some((d[2], mps))),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Some(NetIf {
        kind: super::net::Kind::Asix,
        config: *config.get(5)?,
        ctrl: ifc?.0,
        data: ifc?,
        mac_string: 0,
        ep_in: i?,
        ep_out: o?,
        ep_int: int,
    })
}

/// The frames of a transfer. In the one of 100 Mb a frame can go on in the next: `rest` keeps it.
pub fn unpack(chip: Chip, rest: &mut Vec<u8>, b: &[u8], mut each: impl FnMut(&[u8])) {
    if chip == Chip::G179 {
        let Some(end) = b.len().checked_sub(4) else { return };
        let (count, list) = (le16(b, end), le16(b, end + 2));
        if list + 4 * count > end {
            return;
        }
        let mut at = 0;
        for i in 0..count {
            let h = le32(b, list + 4 * i);
            let n = h >> 16 & 0x1FFF;
            if at + n > list {
                return;
            }
            if n > 16 && h & (1 << 29 | 1 << 31) == 0 {
                each(&b[at + 2..at + n]);
            }
            at += (n + 7) & !7;
        }
        return;
    }
    for fresh in [false, true] {
        if fresh {
            rest.clear();
        }
        rest.extend_from_slice(b);
        let mut at = 0;
        let mut lost = false;
        while at + 4 <= rest.len() {
            let (n, not) = (le16(rest, at) & 0x7FF, le16(rest, at + 2) & 0x7FF);
            if n != !not & 0x7FF || n > 1522 {
                lost = true;
                break;
            }
            if at + 4 + n > rest.len() {
                break;
            }
            each(&rest[at + 4..at + 4 + n]);
            at += (4 + n + 1) & !1;
        }
        if !lost {
            rest.drain(..at.min(rest.len()));
            return;
        }
    }
    rest.clear();
}

/// Writes the transfer that carries `f`; returns its length.
pub fn pack(chip: Chip, mps: usize, f: &[u8], out: &mut [u8]) -> usize {
    let n = f.len();
    if chip == Chip::G179 {
        let spare = (n + 8) % mps == 0;
        out[..4].copy_from_slice(&(n as u32).to_le_bytes());
        out[4..8].copy_from_slice(&if spare { 0x8000_8000u32 } else { 0 }.to_le_bytes());
        out[8..8 + n].copy_from_slice(f);
        out[8 + n] = 0;
        return 8 + n + spare as usize;
    }
    out[..2].copy_from_slice(&(n as u16).to_le_bytes());
    out[2..4].copy_from_slice(&(!(n as u16)).to_le_bytes());
    out[4..4 + n].copy_from_slice(f);
    if (n + 4) % mps != 0 {
        return n + 4;
    }
    out[4 + n..8 + n].copy_from_slice(&0xFFFF_0000u32.to_le_bytes());
    n + 8
}

pub fn self_test() -> bool {
    let frame: Vec<u8> = (0..101u8).collect();
    let (mut a, mut b) = (Vec::new(), [0u8; 2048]);
    let mut seen = 0;
    // Of 100 Mb: two frames, cut anywhere a USB packet may end (they are of an even size).
    let chip = Chip::M772(false);
    let n = pack(chip, 64, &frame, &mut b);
    let mut two = b[..n].to_vec();
    two.push(0);
    two.extend_from_slice(&b[..n]);
    let ok = (0..two.len()).step_by(2).all(|cut| {
        seen = 0;
        a.clear();
        for part in [&two[..cut], &two[cut..]] {
            unpack(chip, &mut a, part, |f| seen += (f == &frame[..]) as u32);
        }
        seen == 2
    });
    // Gigabit: two frames with their list at the end.
    let mut g = Vec::new();
    for _ in 0..2 {
        g.extend_from_slice(&[0; 2]);
        g.extend_from_slice(&frame);
        g.resize(g.len().next_multiple_of(8), 0);
    }
    let list = g.len() as u16;
    for _ in 0..2 {
        g.extend_from_slice(&(103u32 << 16).to_le_bytes());
    }
    g.extend_from_slice(&2u16.to_le_bytes());
    g.extend_from_slice(&list.to_le_bytes());
    seen = 0;
    unpack(Chip::G179, &mut a, &g, |f| seen += (f == &frame[..]) as u32);
    ok && seen == 2 && pack(chip, 64, &[0; 60], &mut b) == 68 && pack(Chip::G179, 64, &[0; 56], &mut b) == 65
}

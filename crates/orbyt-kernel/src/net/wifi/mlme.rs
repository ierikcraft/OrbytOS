//! Wi-Fi itself (IEEE 802.11), apart from any chip: what a network announces, how to join it,
//! and the four messages of WPA2. No hardware here, so that it can be tried on any computer.

use alloc::string::String;
use alloc::vec::Vec;

use super::crypto;

pub type Mac = [u8; 6];
const ALL: Mac = [0xFF; 6];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Security {
    Open,
    /// WPA2 with a password (also networks that accept both WPA2 and WPA3).
    Wpa2,
    /// Only WPA3.
    Wpa3,
    /// WEP, the first WPA, or networks with a user name.
    Other,
}

/// What a network announces.
#[derive(Clone, Debug, PartialEq)]
pub struct Bss {
    pub ssid: String,
    /// As it is on the air (it need not be text).
    pub raw: Vec<u8>,
    pub bssid: Mac,
    pub channel: u8,
    pub signal: i8,
    pub security: Security,
    /// In units of 500 kbit/s; the high bit marks those everybody must understand.
    pub rates: Vec<u8>,
    pub interval: u16,
    pub dtim_period: u8,
    pub dtim_count: u8,
    /// Clock of the network, and that of the card when it was heard.
    pub tsf: u64,
    pub heard: u32,
    pub short_slot: bool,
    pub protect: bool,
    /// Its security element, to compare with what the handshake says.
    pub rsn: Vec<u8>,
}

fn elements(mut b: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let n = *b.get(1)? as usize;
        let e = (b[0], b.get(2..2 + n)?);
        b = &b[2 + n..];
        Some(e)
    })
}

/// Length of the header of a frame.
pub fn header(f: &[u8]) -> usize {
    match f.first().map(|t| t >> 2 & 3) {
        Some(2) => 24 + if f[0] & 0x80 != 0 { 2 } else { 0 } + if f.get(1).is_some_and(|x| x & 3 == 3) { 6 } else { 0 },
        _ => 24,
    }
}

fn security(privacy: bool, rsn: Option<&[u8]>, wpa1: bool) -> Security {
    let Some(r) = rsn else {
        return if privacy || wpa1 { Security::Other } else { Security::Open };
    };
    // Version, cipher for all, list of ciphers, list of ways to prove the password, capabilities.
    let list = |at: usize| -> Option<(Vec<[u8; 4]>, usize)> {
        let n = u16::from_le_bytes([*r.get(at)?, *r.get(at + 1)?]) as usize;
        let l = r.get(at + 2..at + 2 + 4 * n)?;
        Some((l.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(), at + 2 + 4 * n))
    };
    let suite = |n: u8| [0x00, 0x0F, 0xAC, n];
    let go = || -> Option<Security> {
        let all = r.get(2..6)?;
        let (one, at) = list(6)?;
        let (ways, at) = list(at)?;
        let caps = r.get(at).copied().unwrap_or(0);
        Some(if !one.contains(&suite(4)) || all != suite(4) {
            Security::Other
        } else if ways.contains(&suite(2)) && caps & 0x40 == 0 {
            Security::Wpa2
        } else if ways.contains(&suite(8)) || ways.contains(&suite(2)) {
            Security::Wpa3
        } else {
            Security::Other
        })
    };
    go().unwrap_or(Security::Other)
}

/// A beacon or an answer to a search.
pub fn announcement(f: &[u8], channel: u8, signal: i8, heard: u32) -> Option<Bss> {
    if f.len() < 36 || !matches!(f[0], 0x80 | 0x50) {
        return None;
    }
    let caps = u16::from_le_bytes([f[34], f[35]]);
    // Only access points.
    if caps & 3 != 1 {
        return None;
    }
    let mut b = Bss {
        ssid: String::new(),
        raw: Vec::new(),
        bssid: f[16..22].try_into().unwrap(),
        channel,
        signal,
        security: Security::Open,
        rates: Vec::new(),
        interval: u16::from_le_bytes([f[32], f[33]]).max(20),
        dtim_period: 1,
        dtim_count: 0,
        tsf: u64::from_le_bytes(f[24..32].try_into().unwrap()),
        heard,
        short_slot: caps & 0x400 != 0,
        protect: false,
        rsn: Vec::new(),
    };
    let mut wpa1 = false;
    for (id, v) in elements(&f[36..]) {
        match id {
            0 if v.len() <= 32 => b.raw = v.to_vec(),
            1 | 50 => b.rates.extend_from_slice(v),
            // The channel it is on: neighbours are also heard.
            3 | 61 if !v.is_empty() => b.channel = v[0],
            5 if v.len() >= 2 => (b.dtim_count, b.dtim_period) = (v[0], v[1].max(1)),
            42 if !v.is_empty() => b.protect = v[0] & 2 != 0,
            48 => b.rsn = v.to_vec(),
            221 if v.starts_with(&[0x00, 0x50, 0xF2, 1]) => wpa1 = true,
            _ => {}
        }
    }
    if b.raw.iter().all(|&c| c == 0) {
        b.raw.clear();
    }
    b.ssid = String::from_utf8_lossy(&b.raw).into_owned();
    b.security = security(caps & 0x10 != 0, (!b.rsn.is_empty()).then_some(&b.rsn[..]), wpa1);
    Some(b)
}

/// Our own security element: AES for everything and a password.
const RSN: [u8; 22] = [
    48, 20, 1, 0, 0x00, 0x0F, 0xAC, 4, 1, 0, 0x00, 0x0F, 0xAC, 4, 1, 0, 0x00, 0x0F, 0xAC, 2, 0, 0,
];
const SNAP: [u8; 6] = [0xAA, 0xAA, 3, 0, 0, 0];
const EAPOL: [u8; 2] = [0x88, 0x8E];
/// The rates this driver works with: 1 to 11 Mbit/s (only at 2.4 GHz) and 6 to 54.
pub const SLOW: [u8; 4] = [2, 4, 11, 22];
pub const FAST: [u8; 8] = [12, 18, 24, 36, 48, 72, 96, 108];

/// The question of who is there: to all, or to the network called `name`.
pub fn probe(me: &Mac, name: &[u8], channel: u8) -> Vec<u8> {
    let mut f = Vec::from([0x40, 0, 0, 0]);
    for m in [&[0xFF; 6], me, &[0xFF; 6]] {
        f.extend_from_slice(m);
    }
    f.extend_from_slice(&[0, 0, 0, name.len() as u8]);
    f.extend_from_slice(name);
    f.extend_from_slice(&[1, 8]);
    if channel <= 14 {
        f.extend_from_slice(&SLOW);
        f.extend_from_slice(&FAST[..4]);
        f.extend_from_slice(&[50, 4]);
        f.extend_from_slice(&FAST[4..]);
        f.extend_from_slice(&[3, 1, channel]);
    } else {
        f.extend_from_slice(&FAST);
    }
    f
}

pub struct Key {
    pub id: u8,
    pub key: [u8; 16],
    /// Counter it starts from.
    pub seq: [u8; 6],
    pub group: bool,
}

pub enum Act {
    /// A frame to send as it is, without encrypting it.
    Send(Vec<u8>),
    /// An answer to a key change, which does go encrypted.
    SendSecret(Vec<u8>),
    /// The network accepted us, with this number.
    Accepted(u16),
    Key(Key),
    /// Data can go through.
    Up,
    Failed(&'static str),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Step {
    Auth,
    Assoc,
    Keys,
    Up,
    Over,
}

pub const BAD_PASSWORD: &str = "La contraseña no es correcta";

pub struct Join {
    pub bss: Bss,
    me: Mac,
    pmk: Option<[u8; 32]>,
    nonce: [u8; 32],
    ptk: Option<[u8; 48]>,
    /// The counter of the last message with a good signature.
    replay: Option<u64>,
    installed: bool,
    groups: [Option<[u8; 16]>; 4],
    step: Step,
    since: u64,
    tries: u8,
    seen_first: u8,
    /// What the network has said, for the log.
    pub said: Vec<(&'static str, u16)>,
}

impl Join {
    /// `key`: the one of the password (`crypto::pmk`), not looked at in open networks.
    pub fn new(bss: Bss, me: Mac, key: Option<[u8; 32]>, nonce: [u8; 32], now: u64) -> (Self, Vec<Act>) {
        let pmk = key.filter(|_| bss.security == Security::Wpa2);
        let mut j = Self {
            bss,
            me,
            pmk,
            nonce,
            ptk: None,
            replay: None,
            installed: false,
            groups: [None; 4],
            step: Step::Auth,
            since: now,
            tries: 0,
            seen_first: 0,
            said: Vec::new(),
        };
        let a = j.again(now);
        (j, a)
    }

    pub fn up(&self) -> bool {
        self.step == Step::Up
    }

    fn management(&self, kind: u8) -> Vec<u8> {
        let mut f = alloc::vec![kind, 0, 0, 0];
        for a in [&self.bss.bssid, &self.me, &self.bss.bssid] {
            f.extend_from_slice(a);
        }
        f.extend_from_slice(&[0, 0]);
        f
    }

    /// Sends (once more) what this step waits an answer to.
    fn again(&mut self, now: u64) -> Vec<Act> {
        self.since = now;
        self.tries += 1;
        let f = if self.step == Step::Auth {
            let mut f = self.management(0xB0);
            f.extend_from_slice(&[0, 0, 1, 0, 0, 0]);
            f
        } else {
            let mut f = self.management(0x00);
            let mut caps = 1u16;
            if self.pmk.is_some() {
                caps |= 0x10;
            }
            if self.bss.channel <= 14 {
                caps |= 0x20;
                if self.bss.short_slot {
                    caps |= 0x400;
                }
            }
            f.extend_from_slice(&caps.to_le_bytes());
            f.extend_from_slice(&[10, 0]);
            f.push(0);
            f.push(self.bss.raw.len() as u8);
            f.extend_from_slice(&self.bss.raw);
            // Those of ours it knows, as it marks them.
            let ours: &[&[u8]] = if self.bss.channel <= 14 { &[&SLOW, &FAST] } else { &[&FAST] };
            let mut r: Vec<u8> =
                self.bss.rates.iter().copied().filter(|r| ours.iter().any(|o| o.contains(&(r & 0x7F)))).collect();
            if r.is_empty() {
                r = ours.concat();
            }
            let (a, b) = r.split_at(r.len().min(8));
            f.extend_from_slice(&[1, a.len() as u8]);
            f.extend_from_slice(a);
            if !b.is_empty() {
                f.extend_from_slice(&[50, b.len() as u8]);
                f.extend_from_slice(b);
            }
            if self.pmk.is_some() {
                f.extend_from_slice(&RSN);
            }
            f
        };
        alloc::vec![Act::Send(f)]
    }

    fn fail(&mut self, why: &'static str) -> Vec<Act> {
        self.step = Step::Over;
        alloc::vec![Act::Failed(why)]
    }

    /// Time goes by: what got no answer is asked again.
    pub fn tick(&mut self, now: u64) -> Vec<Act> {
        let late = now.saturating_sub(self.since);
        match self.step {
            Step::Auth | Step::Assoc if late >= 250 && self.tries < 5 => self.again(now),
            Step::Auth | Step::Assoc if late >= 600 => self.fail("La red no contesta. Acércate un poco más"),
            // With a wrong password the network just repeats itself, or goes silent.
            Step::Keys if late >= 5000 => {
                let w = if self.seen_first > 0 { BAD_PASSWORD } else { "La red no terminó de conectar" };
                self.fail(w)
            }
            _ => Vec::new(),
        }
    }

    /// A frame for us, without encryption header. `secret`: it came encrypted and was good.
    pub fn frame(&mut self, now: u64, f: &[u8], secret: bool) -> Vec<Act> {
        if f.len() < 24 || self.step == Step::Over || f[10..16] != self.bss.bssid {
            return Vec::new();
        }
        let to_me = f[4..10] == self.me;
        let word = |at: usize| f.get(at..at + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        if to_me && self.said.len() < 40 {
            match f[0] {
                0xB0 => self.said.push(("respuesta a la entrada, estado", word(28).unwrap_or(999))),
                0x10 => self.said.push(("respuesta a la unión, estado", word(26).unwrap_or(999))),
                0xA0 | 0xC0 => self.said.push(("la red nos despide, motivo", word(24).unwrap_or(999))),
                _ => {}
            }
        }
        match f[0] {
            0xB0 if to_me && self.step == Step::Auth => match (word(26), word(28)) {
                (Some(2), Some(0)) => {
                    (self.step, self.tries) = (Step::Assoc, 0);
                    self.again(now)
                }
                (Some(2), Some(_)) => self.fail("La red no deja entrar a este equipo"),
                _ => Vec::new(),
            },
            0x10 if to_me && self.step == Step::Assoc => match (word(26), word(28)) {
                (Some(0), Some(id)) => {
                    let mut a = alloc::vec![Act::Accepted(id & 0x3FFF)];
                    self.since = now;
                    if self.pmk.is_some() {
                        self.step = Step::Keys;
                    } else {
                        self.step = Step::Up;
                        a.push(Act::Up);
                    }
                    a
                }
                (Some(17), _) => self.fail("La red está llena"),
                (Some(18), _) => self.fail("La red solo admite velocidades que OrbytOS todavía no tiene"),
                (Some(31), _) => self.fail("La red exige WPA3, que OrbytOS todavía no tiene"),
                (Some(_), _) => self.fail("La red rechaza a este equipo"),
                _ => Vec::new(),
            },
            0xA0 | 0xC0 if to_me || f[4..10] == ALL => match (self.step, word(24)) {
                // Leftovers of an earlier visit.
                (Step::Auth, _) => Vec::new(),
                (Step::Keys, Some(2 | 14 | 15 | 23)) => self.fail(BAD_PASSWORD),
                (Step::Keys, _) if self.seen_first > 1 => self.fail(BAD_PASSWORD),
                _ => self.fail("La red ha cerrado la conexión"),
            },
            0x08 | 0x88 if self.pmk.is_some() && matches!(self.step, Step::Keys | Step::Up) => {
                let p = &f[header(f).min(f.len())..];
                if p.starts_with(&SNAP) && p.get(6..8) == Some(&EAPOL) {
                    self.eapol(now, &p[8..], secret)
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn answer(&self, info: u16, counter: &[u8], nonce: Option<&[u8; 32]>, data: &[u8]) -> Vec<u8> {
        let mut k = alloc::vec![2, 3];
        k.extend_from_slice(&(95 + data.len() as u16).to_be_bytes());
        k.push(2);
        k.extend_from_slice(&info.to_be_bytes());
        k.extend_from_slice(&[0, 0]);
        k.extend_from_slice(counter);
        k.extend_from_slice(nonce.unwrap_or(&[0; 32]));
        k.resize(99 - 2, 0);
        k.extend_from_slice(&(data.len() as u16).to_be_bytes());
        k.extend_from_slice(data);
        if let Some(p) = &self.ptk {
            let m = crypto::Hmac::new(&p[..16]).mac(&k);
            k[81..97].copy_from_slice(&m[..16]);
        }
        let mut f = alloc::vec![0x08, 0x01, 0, 0];
        for a in [&self.bss.bssid, &self.me, &self.bss.bssid] {
            f.extend_from_slice(a);
        }
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&SNAP);
        f.extend_from_slice(&EAPOL);
        f.extend_from_slice(&k);
        f
    }

    /// The four messages (and the two of later key changes). Layout of a message: version, type 3,
    /// length, kind, flags (5), key length (7), counter (9), nonce (17), iv (49), rsc (65), id (73),
    /// signature (81), length of data (97), data (99).
    fn eapol(&mut self, now: u64, p: &[u8], secret: bool) -> Vec<Act> {
        let nothing = Vec::new;
        let Some(len) = p.get(2..4).map(|l| 4 + u16::from_be_bytes([l[0], l[1]]) as usize) else { return nothing() };
        let Some(p) = p.get(..len).filter(|p| p.len() >= 99 && p[1] == 3 && p[4] == 2) else { return nothing() };
        let info = u16::from_be_bytes([p[5], p[6]]);
        let (pair, ack, signed, sealed) = (info & 8 != 0, info & 0x80 != 0, info & 0x100 != 0, info & 0x1000 != 0);
        let Some(data) = p.get(99..99 + u16::from_be_bytes([p[97], p[98]]) as usize) else { return nothing() };
        let counter = &p[9..17];
        let count = u64::from_be_bytes(counter.try_into().unwrap());
        // Kind 2: HMAC-SHA1 and AES, the only one with AES and a password.
        if !ack || info & 7 != 2 {
            return nothing();
        }
        if self.said.len() < 40 {
            self.said.push(("mensaje de claves", info));
        }
        let theirs: [u8; 32] = p[17..49].try_into().unwrap();
        if !signed {
            // First: its number. Once connected, only a sealed one could start over; the network
            // that wants to does so by letting us go.
            if !pair || self.step != Step::Keys || self.installed {
                return nothing();
            }
            self.seen_first = self.seen_first.saturating_add(1);
            if self.seen_first > 3 {
                return self.fail(BAD_PASSWORD);
            }
            let pmk = self.pmk.unwrap();
            self.ptk = Some(crypto::ptk(&pmk, &self.bss.bssid, &self.me, &theirs, &self.nonce));
            return alloc::vec![Act::Send(self.answer(0x010A, counter, Some(&self.nonce), &RSN))];
        }
        let Some(ptk) = self.ptk else { return nothing() };
        let mut clean = p.to_vec();
        clean[81..97].fill(0);
        let good = crypto::Hmac::new(&ptk[..16]).mac(&clean);
        if good[..16].iter().zip(&p[81..97]).fold(0, |d, (a, b)| d | (a ^ b)) != 0 {
            return nothing();
        }
        if self.replay.is_some_and(|r| count <= r) || (self.step == Step::Up && !secret) && !pair {
            return nothing();
        }
        self.replay = Some(count);
        let open = if sealed { crypto::unwrap(ptk[16..32].try_into().unwrap(), data) } else { Some(data.to_vec()) };
        let Some(open) = open else { return nothing() };
        let mut group = None;
        let mut rsn = None;
        for (id, v) in elements(&open) {
            match id {
                48 if rsn.is_none() => rsn = Some(v),
                0xDD if sealed && v.len() == 22 && v.starts_with(&[0x00, 0x0F, 0xAC, 1]) => {
                    group = Some((v[4] & 3, <[u8; 16]>::try_from(&v[6..22]).unwrap()));
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        if pair {
            // Third: the network knows the password too. Its element has to be the one it announces.
            if rsn.is_some_and(|r| r != &self.bss.rsn[..]) {
                return self.fail("La red no es la que dice ser");
            }
            out.push(Act::Send(self.answer(0x030A, counter, None, &[])));
        } else {
            out.push(Act::SendSecret(self.answer(0x0302, counter, None, &[])));
        }
        // Never the same key twice: its counters would start again.
        if pair && !self.installed {
            self.installed = true;
            out.push(Act::Key(Key { id: 0, key: ptk[32..48].try_into().unwrap(), seq: [0; 6], group: false }));
        }
        if let Some((id, key)) = group.filter(|(id, key)| self.groups[*id as usize] != Some(*key)) {
            self.groups[id as usize] = Some(key);
            out.push(Act::Key(Key { id, key, seq: p[65..71].try_into().unwrap(), group: true }));
        }
        if self.step == Step::Keys {
            if self.groups.iter().all(|g| g.is_none()) {
                return self.fail("La red no terminó de conectar");
            }
            self.step = Step::Up;
            out.push(Act::Up);
        }
        self.since = now;
        out
    }

    /// Good manners on leaving.
    pub fn goodbye(&self) -> Vec<u8> {
        let mut f = self.management(0xC0);
        f.extend_from_slice(&[3, 0]);
        f
    }

    /// An Ethernet frame as a Wi-Fi one. `None` while it cannot be sent.
    pub fn to_air(&self, eth: &[u8]) -> Option<Vec<u8>> {
        if !self.up() || eth.len() < 14 {
            return None;
        }
        let mut f = Vec::with_capacity(eth.len() + 18);
        f.extend_from_slice(&[0x08, if self.pmk.is_some() { 0x41 } else { 0x01 }, 0, 0]);
        f.extend_from_slice(&self.bss.bssid);
        f.extend_from_slice(&self.me);
        f.extend_from_slice(&eth[..6]);
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&SNAP);
        f.extend_from_slice(&eth[12..]);
        Some(f)
    }

    /// The Ethernet frame inside a Wi-Fi one that came from our network.
    pub fn from_air(&self, f: &[u8], secret: bool) -> Option<Vec<u8>> {
        let h = header(f);
        // Data from the network, whole (not in pieces) and encrypted if it has to be.
        if !self.up() || f.len() < h + 8 || !matches!(f[0], 0x08 | 0x88) || f[1] & 3 != 2 || f[10..16] != self.bss.bssid
            || f[1] & 4 != 0 || f[22] & 0xF != 0 || (self.pmk.is_some() && !secret)
        {
            return None;
        }
        let (to, from) = (&f[4..10], &f[16..22]);
        // Ours repeated to everybody, or not for us.
        if from == self.me || (to != self.me && to[0] & 1 == 0) {
            return None;
        }
        let p = &f[h..];
        if !(p.starts_with(&SNAP) || p.starts_with(&[0xAA, 0xAA, 3, 0, 0, 0xF8])) || p[6..8] == EAPOL {
            return None;
        }
        let mut e = Vec::with_capacity(p.len() + 6);
        e.extend_from_slice(to);
        e.extend_from_slice(from);
        e.extend_from_slice(&p[6..]);
        Some(e)
    }
}

/// Puts aside the encryption header (CCMP) of a frame the card has already opened: the header of
/// the frame and its data, and the counter that must grow. `None` if it has none.
pub fn strip(f: &[u8]) -> Option<(Vec<u8>, u64, u8)> {
    let h = header(f);
    let iv = f.get(h..h + 8).filter(|iv| iv[3] & 0x20 != 0)?;
    let n = [iv[0], iv[1], iv[4], iv[5], iv[6], iv[7], 0, 0];
    let mut out = f[..h].to_vec();
    out.extend_from_slice(&f[h + 8..]);
    Some((out, u64::from_le_bytes(n), iv[3] >> 6))
}

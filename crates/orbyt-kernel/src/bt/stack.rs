//! The Bluetooth host: finds, pairs and uses keyboards and mice, both the classic kind (HID over
//! L2CAP) and low energy (HID over GATT), and headphones (`av`).
//!
//! It only turns packets from the radio into packets for the radio and [`Act`]s for the system,
//! without any I/O of its own: `bt` does that, and tests can put a simulated device in its place.
//!
//! Only devices the user chose are ever paired, and only those can connect afterwards.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::crypto::Crypto;

mod av;
pub use av::Sound;

pub struct Env {
    pub crypto: Crypto,
    pub random: fn(&mut [u8]),
    /// `k` times a point of P-256, or times its generator; `None` if the point is not on the curve.
    pub p256: fn(k: &[u8; 32], point: Option<&[u8; 64]>) -> Option<[u8; 64]>,
}

/// Address as the air has it: last byte first.
pub type Addr = [u8; 6];

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Kind {
    #[default]
    Classic,
    /// Low energy, with the type of its address: 0 public, 1 random.
    Le(u8),
}

impl Kind {
    pub fn le(self) -> bool {
        self != Kind::Classic
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    Keyboard,
    Mouse,
    Gamepad,
    Audio,
    Phone,
    Computer,
    Other,
}

impl What {
    fn from_class(c: u32) -> What {
        match (c >> 8 & 0x1F, c >> 2 & 0x3F) {
            (5, m) if m & 0x10 != 0 => What::Keyboard,
            (5, m) if m & 0x20 != 0 => What::Mouse,
            (5, _) => What::Gamepad,
            (4, _) => What::Audio,
            (2, _) => What::Phone,
            (1, _) => What::Computer,
            _ => What::Other,
        }
    }
    fn from_appearance(a: u16) -> What {
        match a {
            0x3C1 => What::Keyboard,
            0x3C2 | 0x3C9 => What::Mouse,
            0x3C3 | 0x3C4 => What::Gamepad,
            _ => match a >> 6 {
                1 => What::Phone,
                2 => What::Computer,
                0x21 | 0x22 | 0x25 | 0x26 => What::Audio,
                _ => What::Other,
            },
        }
    }
    /// Whether this system can use it.
    pub fn usable(self) -> bool {
        matches!(self, What::Keyboard | What::Mouse | What::Audio)
    }
}

/// A device in range.
#[derive(Clone, Debug)]
pub struct Found {
    pub addr: Addr,
    pub kind: Kind,
    pub name: String,
    pub what: What,
    pub rssi: i8,
    /// Says it is a keyboard, mouse or the like.
    pub hid: bool,
    seen: u64,
    /// What a classic device needs to be asked its name.
    page: (u8, u16),
    named: bool,
}

/// What is kept of a paired device.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Bond {
    pub addr: Addr,
    pub kind: Kind,
    pub name: String,
    pub keyboard: bool,
    pub audio: bool,
    /// Link key (classic) or long-term key, as the radio takes it.
    pub key: [u8; 16],
    pub ediv: u16,
    pub rand: [u8; 8],
    /// Identity key (big-endian), of devices whose address changes.
    pub irk: Option<[u8; 16]>,
    /// Report descriptor of a classic device.
    pub desc: Vec<u8>,
}

/// What the system has to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Log(String),
    /// A device is ready: its handle, name and report descriptor.
    Ready(u16, String, Vec<u8>),
    Report(u16, Vec<u8>),
    Gone(u16),
    /// Headphones or a speaker can sound.
    Sound(u16, String),
    /// A button of theirs.
    Button(u8),
    /// The list of paired devices changed.
    Bonds,
    /// Digits to type on the keyboard being paired.
    Passkey(String),
    PairingDone(Result<String, String>),
}

/// Packets for the radio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Out {
    Command(Vec<u8>),
    Data(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Use {
    Sdp,
    Control,
    Interrupt,
    /// Its questions about our services.
    Serve,
    /// Headphones: orders, sound, and their buttons.
    Signal,
    Media,
    Remote,
}

struct Channel {
    what: Use,
    /// Identifiers here and there.
    here: u16,
    there: u16,
    /// Configured by us and by the other side.
    ours: bool,
    theirs: bool,
    /// Largest packet it takes.
    mtu: u16,
    /// The other side asked for it, and waits until the link is encrypted.
    waiting: Option<u8>,
}

enum Pair {
    No,
    /// Asked; waiting for the answer.
    Asked,
    /// Secure pairing.
    New {
        private: [u8; 32],
        ours: [u8; 64],
        theirs: Option<[u8; 64]>,
        dh: [u8; 32],
        na: [u8; 16],
        nb: [u8; 16],
        commit: [u8; 16],
        round: u8,
        passkey: Option<u32>,
        mac: [u8; 16],
        ltk: [u8; 16],
    },
    /// The pairing of Bluetooth 4.0.
    Old { tk: [u8; 16], mrand: [u8; 16], sconfirm: [u8; 16] },
    /// Encrypted; waiting for these keys (bits: 1 long-term, 2 identity).
    Keys(u8),
}

/// What is being asked to a low energy device.
#[derive(Clone, Debug)]
enum Step {
    Mtu,
    Service(u16),
    Chars(u16, u16),
    Map(u16, usize),
    /// Descriptors of one of the reports.
    Descs(usize, u16, u16),
    Reference(usize, u16),
    Subscribe(u16),
}

struct Report {
    value: u16,
    end: u16,
    id: u8,
    input: bool,
    notify: Option<u16>,
}

struct Link {
    handle: u16,
    addr: Addr,
    kind: Kind,
    encrypted: bool,
    /// The user asked to pair it now.
    pairing: bool,
    ready: bool,
    opened: u64,
    rx: Vec<u8>,
    chans: Vec<Channel>,
    // Classic.
    sdp: Vec<u8>,
    // Low energy.
    pair: Pair,
    preq: [u8; 7],
    pres: [u8; 7],
    bond: Bond,
    steps: VecDeque<Step>,
    asking: bool,
    services: Vec<(u16, u16)>,
    chars: Vec<(u16, u8, u16, u16)>, // declaration, properties, value, UUID
    reports: Vec<Report>,
    map: Vec<u8>,
    av: av::Av,
}

struct Target {
    addr: Addr,
    kind: Kind,
    since: u64,
    pairing: bool,
}

pub struct Stack {
    env: Env,
    pub out: VecDeque<Out>,
    pub acts: Vec<Act>,
    pub bonds: Vec<Bond>,
    pub found: Vec<Found>,
    pub addr: Addr,
    commands: VecDeque<Vec<u8>>,
    /// Command under way: its code and when it was sent.
    busy: Option<(u16, u64)>,
    data: VecDeque<Vec<u8>>,
    credits: u16,
    /// Largest data packet, and packets each link has on their way.
    mtu: usize,
    flying: Vec<(u16, u16)>,
    links: Vec<Link>,
    target: Option<Target>,
    now: u64,
    pub ready: bool,
    has_le: bool,
    /// Looking for new devices until then.
    search: Option<u64>,
    scanning: bool,
    next_id: u8,
    next_cid: u16,
    /// When a device was asked its name.
    asked_name: Option<u64>,
}

const SEARCH_MS: u64 = 25_000;
const PAIR_MS: u64 = 45_000;

fn op(ogf: u16, ocf: u16) -> u16 {
    ogf << 10 | ocf
}

const DISCONNECT: u16 = 0x0406;
const LE_SCAN: u16 = 0x200C;

fn rev<const N: usize>(b: &[u8]) -> [u8; N] {
    core::array::from_fn(|i| b[N - 1 - i])
}

fn le16(b: &[u8], o: usize) -> u16 {
    b.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
}

fn addr_of(b: &[u8], o: usize) -> Addr {
    b.get(o..o + 6).map_or([0; 6], |b| b.try_into().unwrap())
}

pub fn show(a: &Addr) -> String {
    format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", a[5], a[4], a[3], a[2], a[1], a[0])
}

/// Why a link ended or a command failed.
fn reason(code: u8) -> &'static str {
    match code {
        0x04 | 0x3C => "no responde; acércalo y ponlo en modo de emparejamiento",
        0x05 => "ha rechazado el emparejamiento",
        0x06 => "ha olvidado este equipo; bórralo aquí y vuelve a emparejarlo",
        0x08 | 0x22 => "ha dejado de responder",
        0x13 | 0x14 | 0x15 => "ha cortado la conexión",
        0x3E => "no se ha podido establecer la conexión",
        _ => "error de Bluetooth",
    }
}

impl Stack {
    pub fn new(env: Env, bonds: Vec<Bond>) -> Stack {
        Stack {
            env,
            out: VecDeque::new(),
            acts: Vec::new(),
            bonds,
            found: Vec::new(),
            addr: [0; 6],
            commands: VecDeque::new(),
            busy: None,
            data: VecDeque::new(),
            credits: 0,
            mtu: 27,
            flying: Vec::new(),
            links: Vec::new(),
            target: None,
            now: 0,
            ready: false,
            has_le: false,
            search: None,
            scanning: false,
            next_id: 0,
            next_cid: 0x40,
            asked_name: None,
        }
    }

    fn log(&mut self, s: String) {
        self.acts.push(Act::Log(s));
    }

    // ---- commands and data to the radio ----

    fn cmd(&mut self, code: u16, params: &[u8]) {
        let mut v = Vec::with_capacity(3 + params.len());
        v.extend_from_slice(&code.to_le_bytes());
        v.push(params.len() as u8);
        v.extend_from_slice(params);
        self.commands.push_back(v);
    }

    fn pump(&mut self) {
        if self.busy.is_none() {
            if let Some(c) = self.commands.pop_front() {
                self.busy = Some((le16(&c, 0), self.now));
                self.out.push_back(Out::Command(c));
            }
        }
        while self.credits > 0 {
            let Some(d) = self.data.pop_front() else { break };
            let h = le16(&d, 0) & 0xFFF;
            match self.flying.iter_mut().find(|f| f.0 == h) {
                Some(f) => f.1 += 1,
                None => self.flying.push((h, 1)),
            }
            self.credits -= 1;
            self.out.push_back(Out::Data(d));
        }
    }

    /// One L2CAP packet, in as many pieces as the radio needs.
    fn l2cap(&mut self, handle: u16, cid: u16, body: &[u8]) {
        let mut p = Vec::with_capacity(4 + body.len());
        p.extend_from_slice(&(body.len() as u16).to_le_bytes());
        p.extend_from_slice(&cid.to_le_bytes());
        p.extend_from_slice(body);
        for (i, part) in p.chunks(self.mtu).enumerate() {
            let mut d = Vec::with_capacity(4 + part.len());
            let flags = if i == 0 { 0 } else { 0x1000 };
            d.extend_from_slice(&(handle | flags).to_le_bytes());
            d.extend_from_slice(&(part.len() as u16).to_le_bytes());
            d.extend_from_slice(part);
            self.data.push_back(d);
        }
    }

    fn signal(&mut self, handle: u16, le: bool, code: u8, id: u8, body: &[u8]) {
        let mut v = alloc::vec![code, id];
        v.extend_from_slice(&(body.len() as u16).to_le_bytes());
        v.extend_from_slice(body);
        self.l2cap(handle, if le { 5 } else { 1 }, &v);
    }

    fn new_id(&mut self) -> u8 {
        self.next_id = self.next_id % 250 + 1;
        self.next_id
    }

    // ---- what the system asks ----

    pub fn start(&mut self, now: u64) {
        self.now = now;
        self.cmd(op(3, 3), &[]); // reset
        self.cmd(op(4, 9), &[]); // address
        self.cmd(op(4, 5), &[]); // buffers
        self.cmd(op(4, 3), &[]); // features
        self.cmd(op(3, 1), &[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x3F]);
        self.pump();
    }

    fn configure(&mut self) {
        self.cmd(op(3, 0x56), &[1]); // simple pairing
        let mut name = [0u8; 248];
        name[..7].copy_from_slice(b"OrbytOS");
        self.cmd(op(3, 0x13), &name);
        self.cmd(op(3, 0x24), &[0x0C, 0x01, 0x00]); // a laptop
        self.cmd(op(3, 0x45), &[2]); // names while searching
        self.cmd(op(2, 0x0F), &[0x05, 0x00]); // changing roles, saving power
        // Visible to nobody, but paired devices can connect.
        self.cmd(op(3, 0x1A), &[if self.bonds.iter().any(|b| !b.kind.le()) { 2 } else { 0 }]);
        if self.has_le {
            self.cmd(op(3, 0x6D), &[1, 0]);
            self.cmd(op(8, 1), &[0x1F, 0, 0, 0, 0, 0, 0, 0]);
            self.cmd(op(8, 2), &[]);
        }
        self.ready = true;
        self.log(format!("Bluetooth listo: {}{}", show(&self.addr), if self.has_le { ", con baja energía" } else { "" }));
    }

    pub fn searching(&self) -> bool {
        self.search.is_some()
    }

    pub fn search(&mut self, on: bool) {
        if !self.ready || on == self.search.is_some() {
            return;
        }
        if on {
            self.found.clear();
            self.search = Some(self.now + SEARCH_MS);
            self.le_scan(false);
            self.cmd(op(1, 1), &[0x33, 0x8B, 0x9E, 8, 0]);
        } else {
            self.search = None;
            self.cmd(op(1, 2), &[]);
            self.le_scan(false);
        }
        self.pump();
    }

    /// Low energy scanning: with questions while searching, quietly to see paired devices come back.
    fn le_scan(&mut self, on: bool) {
        if !self.has_le {
            return;
        }
        if self.scanning {
            self.cmd(LE_SCAN, &[0, 0]);
            self.scanning = false;
        }
        if on {
            let active = self.search.is_some();
            let (every, during) = if active { (0x60u16, 0x30u16) } else { (0x100, 0x20) };
            let (e, d) = (every.to_le_bytes(), during.to_le_bytes());
            self.cmd(op(8, 0x0B), &[active as u8, e[0], e[1], d[0], d[1], 0, 0]);
            self.cmd(LE_SCAN, &[1, 0]);
            self.scanning = true;
        }
    }

    fn wants_scan(&self) -> bool {
        let away = |b: &&Bond| b.kind.le() && !self.links.iter().any(|l| l.bond.addr == b.addr);
        self.ready && self.has_le && self.target.is_none() && (self.search.is_some() || self.bonds.iter().find(away).is_some())
    }

    /// Pairs a device that was found, or connects to one already paired.
    pub fn connect(&mut self, addr: Addr) -> Result<(), &'static str> {
        if self.target.is_some() || self.links.iter().any(|l| l.pairing) {
            return Err("ya se está conectando otro dispositivo");
        }
        if self.links.iter().any(|l| l.addr == addr || l.bond.addr == addr) {
            return Err("ya está conectado");
        }
        let bond = self.bonds.iter().find(|b| b.addr == addr);
        let found = self.found.iter().find(|f| f.addr == addr);
        let kind = found.map(|f| f.kind).or(bond.map(|b| b.kind)).ok_or("ya no está a la vista")?;
        let page = found.map_or((1, 0), |f| f.page);
        let pairing = bond.is_none();
        self.search(false);
        self.target = Some(Target { addr, kind, since: self.now, pairing });
        self.open(addr, kind, page);
        self.pump();
        Ok(())
    }

    fn open(&mut self, addr: Addr, kind: Kind, page: (u8, u16)) {
        let mut p = Vec::new();
        match kind {
            Kind::Classic => {
                p.extend_from_slice(&addr);
                p.extend_from_slice(&[0x18, 0xCC, page.0, 0]);
                // Its clock helps to find it, only if it was heard.
                p.extend_from_slice(&if page.1 == 0 { 0 } else { page.1 | 0x8000 }.to_le_bytes());
                p.push(1);
                self.cmd(op(1, 5), &p);
            }
            Kind::Le(t) => {
                self.le_scan(false);
                p.extend_from_slice(&[0x60, 0, 0x60, 0, 0, t]);
                p.extend_from_slice(&addr);
                // Every 7.5 to 15 ms, and lost after 4 s.
                p.extend_from_slice(&[0, 6, 0, 12, 0, 0, 0, 0x90, 1, 0, 0, 0, 0]);
                self.cmd(op(8, 0x0D), &p);
            }
        }
    }

    pub fn forget(&mut self, addr: Addr) {
        self.bonds.retain(|b| b.addr != addr);
        let handles: Vec<u16> = self.links.iter().filter(|l| l.bond.addr == addr || l.addr == addr).map(|l| l.handle).collect();
        for h in handles {
            self.drop_link(h);
        }
        self.acts.push(Act::Bonds);
        self.pump();
    }

    pub fn connected(&self, addr: &Addr) -> bool {
        self.links.iter().any(|l| l.ready && l.bond.addr == *addr)
    }

    /// Address of the device being connected.
    pub fn connecting(&self) -> Option<Addr> {
        self.target.as_ref().map(|t| t.addr).or(self.links.iter().find(|l| l.pairing).map(|l| l.addr))
    }

    fn drop_link(&mut self, handle: u16) {
        let h = handle.to_le_bytes();
        self.cmd(DISCONNECT, &[h[0], h[1], 0x13]);
    }

    /// The pairing ended badly.
    fn failed(&mut self, handle: u16, why: &str) {
        self.drop_link(handle);
        if let Some(l) = self.links.iter_mut().find(|l| l.handle == handle) {
            if core::mem::take(&mut l.pairing) {
                self.acts.push(Act::PairingDone(Err(String::from(why))));
            }
        }
    }

    // ---- time ----

    pub fn tick(&mut self, now: u64) {
        self.now = now;
        if let Some((code, at)) = self.busy {
            if now > at + 3000 {
                self.log(format!("la radio no contesta a la orden {code:04x}"));
                self.busy = None;
            }
        }
        if self.search.is_some_and(|t| now > t) {
            self.search(false);
        }
        if self.asked_name.is_some_and(|t| now > t + 6000) {
            self.asked_name = None;
        }
        if self.search.is_some() && self.asked_name.is_none() {
            // Names of the classic devices that did not say them, once the search leaves room.
            let ask = self.found.iter_mut().find(|f| f.kind == Kind::Classic && !f.named && now > f.seen + 300);
            if let Some(f) = ask {
                f.named = true;
                let (a, page) = (f.addr, f.page);
                let mut p = a.to_vec();
                p.extend_from_slice(&[page.0, 0]);
                p.extend_from_slice(&(page.1 | 0x8000).to_le_bytes());
                self.asked_name = Some(now);
                self.cmd(op(1, 0x19), &p);
            }
        }
        if self.target.as_ref().is_some_and(|t| now > t.since + 15_000) {
            let t = self.target.take().unwrap();
            match t.kind {
                Kind::Classic => self.cmd(op(1, 8), &t.addr),
                Kind::Le(_) => self.cmd(op(8, 0x0E), &[]),
            }
            if t.pairing {
                self.acts.push(Act::PairingDone(Err(String::from(reason(4)))));
            }
        }
        let late: Vec<u16> = self.links.iter().filter(|l| !l.ready && now > l.opened + PAIR_MS).map(|l| l.handle).collect();
        for h in late {
            if let Some(l) = self.links.iter_mut().find(|l| l.handle == h) {
                l.opened = now;
            }
            self.failed(h, "no ha terminado de emparejarse a tiempo");
        }
        self.av_tick();
        let want = self.wants_scan();
        if want != self.scanning {
            self.le_scan(want);
        }
        self.pump();
    }

    // ---- events ----

    pub fn event(&mut self, now: u64, e: &[u8]) {
        self.now = now;
        let (Some(&code), Some(p)) = (e.first(), e.get(2..)) else { return };
        match code {
            0x0E if p.len() >= 3 => {
                let c = le16(p, 1);
                if self.busy.is_some_and(|b| b.0 == c) {
                    self.busy = None;
                }
                self.completed(c, &p[3..]);
            }
            0x0F if p.len() >= 4 => {
                let c = le16(p, 2);
                if self.busy.is_some_and(|b| b.0 == c) {
                    self.busy = None;
                }
                if p[0] != 0 {
                    self.refused(c, p[0]);
                }
            }
            0x02 | 0x22 => {
                // Search results: one after another, all of the same size.
                let n = p.first().copied().unwrap_or(0) as usize;
                for r in p.get(1..).unwrap_or(&[]).chunks_exact(14).take(n) {
                    // (address, page mode, reserved(1 or 2), class, clock, [rssi])
                    let at = if code == 0x02 { 9 } else { 8 };
                    let rssi = if code == 0x22 { r[13] as i8 } else { -70 };
                    self.saw_classic(r, at, rssi, &[]);
                }
            }
            0x2F if p.len() >= 15 => {
                let r = &p[1..];
                self.saw_classic(r, 8, r[13] as i8, r.get(14..).unwrap_or(&[]));
            }
            0x07 if p.len() >= 7 => {
                self.asked_name = None;
                let a = addr_of(p, 1);
                if p[0] == 0 {
                    let raw = p[7..].split(|&c| c == 0).next().unwrap_or(&[]);
                    let name = String::from_utf8_lossy(raw).into_owned();
                    if let Some(f) = self.found.iter_mut().find(|f| f.addr == a) {
                        f.name = name;
                    }
                }
            }
            0x03 if p.len() >= 11 => self.connected_now(p[0], le16(p, 1), addr_of(p, 3), Kind::Classic),
            0x04 if p.len() >= 10 => {
                let a = addr_of(p, 0);
                let known = self.bonds.iter().any(|b| b.addr == a && !b.kind.le());
                let mut v = a.to_vec();
                if known && p[9] == 1 {
                    v.push(0); // as the one that sets the pace
                    self.cmd(op(1, 9), &v);
                } else {
                    v.push(0x0F);
                    self.cmd(op(1, 0x0A), &v);
                }
            }
            0x05 if p.len() >= 4 && p[0] == 0 => self.closed(le16(p, 1), p[3]),
            0x06 if p.len() >= 3 => {
                let h = le16(p, 1);
                if p[0] == 0 {
                    let h = h.to_le_bytes();
                    self.cmd(op(1, 0x13), &[h[0], h[1], 1]);
                } else {
                    self.key_problem(h, p[0]);
                }
            }
            0x08 if p.len() >= 4 => self.encrypted(p[0], le16(p, 1), p[3] != 0),
            0x30 if p.len() >= 3 => self.encrypted(p[0], le16(p, 1), true),
            0x13 => {
                for r in p.get(1..).unwrap_or(&[]).chunks_exact(4) {
                    let (h, n) = (le16(r, 0) & 0xFFF, le16(r, 2));
                    self.credits += n;
                    if let Some(f) = self.flying.iter_mut().find(|f| f.0 == h) {
                        f.1 = f.1.saturating_sub(n);
                    }
                }
            }
            0x17 if p.len() >= 6 => {
                // Link key?
                let a = addr_of(p, 0);
                let new = self.links.iter().any(|l| l.addr == a && l.pairing);
                match self.bonds.iter().find(|b| b.addr == a && !new).map(|b| b.key) {
                    Some(k) => {
                        let mut v = a.to_vec();
                        v.extend_from_slice(&k);
                        self.cmd(op(1, 0x0B), &v);
                    }
                    None => self.cmd(op(1, 0x0C), &a),
                }
            }
            0x16 if p.len() >= 6 => self.old_pin(addr_of(p, 0)),
            0x18 if p.len() >= 23 => {
                let a = addr_of(p, 0);
                if let Some(l) = self.links.iter_mut().find(|l| l.addr == a && l.pairing) {
                    l.bond.key = p[6..22].try_into().unwrap();
                }
            }
            0x31 if p.len() >= 6 => {
                let a = addr_of(p, 0);
                let mut v = a.to_vec();
                if self.links.iter().any(|l| l.addr == a && l.pairing) {
                    // A screen to show digits; keep the key, protected against impostors if possible.
                    // Headphones have nothing to type them with.
                    let sound = self.links.iter().any(|l| l.addr == a && l.bond.audio);
                    v.extend_from_slice(if sound { &[3, 0, 4] } else { &[0, 0, 3] });
                    self.cmd(op(1, 0x2B), &v);
                } else {
                    v.push(0x18);
                    self.cmd(op(1, 0x34), &v);
                }
            }
            0x33 if p.len() >= 6 => {
                // A device without keys nor screen: the user already chose it.
                let a = addr_of(p, 0);
                let ok = self.links.iter().any(|l| l.addr == a && l.pairing);
                self.cmd(op(1, if ok { 0x2C } else { 0x2D }), &a);
            }
            0x34 if p.len() >= 6 => self.cmd(op(1, 0x2F), &addr_of(p, 0)),
            0x3B if p.len() >= 10 => {
                let n = u32::from_le_bytes([p[6], p[7], p[8], p[9]]);
                self.acts.push(Act::Passkey(format!("{n:06}")));
            }
            0x3E => self.le_event(p),
            _ => {}
        }
        self.pump();
    }

    fn completed(&mut self, c: u16, p: &[u8]) {
        let ok = p.first() == Some(&0);
        match c {
            0x1009 if ok && p.len() >= 7 => self.addr = addr_of(p, 1),
            0x1005 if ok && p.len() >= 8 => {
                self.mtu = (le16(p, 1) as usize).clamp(27, 1021);
                self.credits = le16(p, 4).max(1);
            }
            0x1003 => {
                // Byte 4, bit 6 of the features: low energy.
                self.has_le = ok && p.get(5).is_some_and(|b| b & 0x40 != 0);
                self.configure();
            }
            0x2002 if ok && p.len() >= 4 => {
                // One pool is simpler: the smaller size, the smaller count.
                let (size, n) = (le16(p, 1) as usize, p[3] as u16);
                if size >= 27 && n > 0 {
                    self.mtu = self.mtu.min(size);
                    self.credits = self.credits.min(n);
                }
            }
            0x200C if !ok && self.scanning => self.scanning = false,
            _ => {}
        }
    }

    /// The radio refused to start something.
    fn refused(&mut self, c: u16, status: u8) {
        self.log(format!("la radio rechaza la orden {c:04x}: {status:02x}"));
        match c {
            0x0405 | 0x200D => {
                if let Some(t) = self.target.take() {
                    if t.pairing {
                        self.acts.push(Act::PairingDone(Err(String::from(reason(status)))));
                    }
                }
            }
            0x0419 => self.asked_name = None,
            _ => {}
        }
    }

    fn saw(&mut self, f: Found, name: Option<String>) {
        let room = self.found.len() < 64;
        match self.found.iter_mut().find(|x| x.addr == f.addr) {
            Some(x) => {
                (x.rssi, x.page) = (f.rssi, f.page);
                x.hid |= f.hid;
                if x.what == What::Other {
                    x.what = f.what;
                }
                if let Some(n) = name {
                    (x.name, x.named) = (n, true);
                }
            }
            None if room => {
                let named = name.is_some();
                self.found.push(Found { name: name.unwrap_or_default(), named, ..f });
            }
            None => {}
        }
    }

    fn saw_classic(&mut self, r: &[u8], at: usize, rssi: i8, more: &[u8]) {
        if self.search.is_none() {
            return;
        }
        let class = r[at] as u32 | (r[at + 1] as u32) << 8 | (r[at + 2] as u32) << 16;
        let what = What::from_class(class);
        let page = (r[6], le16(r, at + 3) & 0x7FFF);
        let name = fields(more).find(|f| f.0 == 9 || f.0 == 8).map(|f| String::from_utf8_lossy(f.1).into_owned());
        let f = Found {
            addr: addr_of(r, 0),
            kind: Kind::Classic,
            name: String::new(),
            what,
            rssi,
            hid: class >> 8 & 0x1F == 5,
            seen: self.now,
            page,
            named: false,
        };
        self.saw(f, name);
    }

    fn le_event(&mut self, p: &[u8]) {
        match p.first() {
            Some(1) if p.len() >= 12 => self.connected_now(p[1], le16(p, 2), addr_of(p, 6), Kind::Le(p[5] & 1)),
            Some(2) => {
                let mut at = 2;
                for _ in 0..p.get(1).copied().unwrap_or(0) {
                    let Some(h) = p.get(at..at + 9) else { return };
                    let n = h[8] as usize;
                    let Some(d) = p.get(at + 9..at + 9 + n + 1) else { return };
                    self.advert(h[0], Kind::Le(h[1] & 1), addr_of(h, 2), &d[..n], d[n] as i8);
                    at += 10 + n;
                }
            }
            Some(6) if p.len() >= 11 => {
                // Another pace, as the device asks.
                let mut v = p[1..11].to_vec();
                v.extend_from_slice(&[0; 4]);
                self.cmd(op(8, 0x20), &v);
            }
            _ => {}
        }
    }

    fn advert(&mut self, ty: u8, kind: Kind, addr: Addr, data: &[u8], rssi: i8) {
        // A paired one that came back?
        let be: Addr = rev(&addr);
        let c = &self.env.crypto;
        let bond = self.bonds.iter().find(|b| b.kind.le() && (b.addr == addr || b.irk.is_some_and(|k| c.resolves(&k, &be))));
        if let Some(b) = bond {
            let away = !self.links.iter().any(|l| l.bond.addr == b.addr);
            if ty < 2 && away && self.target.is_none() && self.search.is_none() {
                self.target = Some(Target { addr, kind, since: self.now, pairing: false });
                self.open(addr, kind, (0, 0));
            }
            return;
        }
        if self.search.is_none() || ty == 2 || ty == 3 {
            return;
        }
        let mut what = What::Other;
        let (mut hid, mut name) = (false, None);
        for (t, v) in fields(data) {
            match t {
                2 | 3 => hid |= v.chunks_exact(2).any(|u| le16(u, 0) == 0x1812),
                8 | 9 => name = Some(String::from_utf8_lossy(v).into_owned()),
                0x19 if v.len() >= 2 => what = What::from_appearance(le16(v, 0)),
                _ => {}
            }
        }
        hid |= what.usable() || what == What::Gamepad;
        let f = Found { addr, kind, name: String::new(), what, rssi, hid, seen: self.now, page: (0, 0), named: true };
        self.saw(f, name);
    }

    // ---- links ----

    fn connected_now(&mut self, status: u8, handle: u16, addr: Addr, kind: Kind) {
        let mine = self.target.take_if(|t| t.addr == addr || (status != 0 && t.kind.le() == kind.le()));
        let pairing = mine.as_ref().is_some_and(|t| t.pairing);
        if status != 0 {
            if pairing {
                self.acts.push(Act::PairingDone(Err(String::from(reason(status)))));
            }
            return;
        }
        let c = &self.env.crypto;
        let be: Addr = rev(&addr);
        let known = |b: &&Bond| b.kind.le() == kind.le() && (b.addr == addr || (kind.le() && b.irk.is_some_and(|k| c.resolves(&k, &be))));
        let bond = self.bonds.iter().find(known).cloned();
        if bond.is_none() && !pairing {
            self.drop_link(handle);
            return;
        }
        let bond = bond.unwrap_or_else(|| {
            let f = self.found.iter().find(|f| f.addr == addr);
            let name = f.map(|f| f.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| show(&addr));
            let is = |w| f.is_some_and(|f| f.what == w);
            Bond { addr, kind, name, keyboard: is(What::Keyboard), audio: is(What::Audio) && !kind.le(), ..Bond::default() }
        });
        self.links.retain(|l| l.handle != handle);
        self.links.push(Link {
            handle,
            addr,
            kind,
            encrypted: false,
            pairing,
            ready: false,
            opened: self.now,
            rx: Vec::new(),
            chans: Vec::new(),
            sdp: Vec::new(),
            pair: Pair::No,
            preq: [0; 7],
            pres: [0; 7],
            bond,
            steps: VecDeque::new(),
            asking: false,
            services: Vec::new(),
            chars: Vec::new(),
            reports: Vec::new(),
            map: Vec::new(),
            av: av::Av::default(),
        });
        let i = self.links.len() - 1;
        let h = handle.to_le_bytes();
        match (kind, pairing) {
            (Kind::Classic, _) => self.cmd(op(1, 0x11), &h),
            (_, false) => {
                let b = &self.links[i].bond;
                let (key, rand, ediv) = (b.key, b.rand, b.ediv);
                self.le_encrypt(handle, rand, ediv, key);
            }
            (_, true) => {
                // A screen; bonded, against impostors, secure; up to 16 bytes; its keys.
                let req = [1, 0, 0, 0x0D, 16, 0, 3];
                self.links[i].preq = req;
                self.links[i].pair = Pair::Asked;
                self.l2cap(handle, 6, &req);
            }
        }
    }

    fn closed(&mut self, handle: u16, why: u8) {
        // What was on its way is not coming back.
        if let Some(i) = self.flying.iter().position(|f| f.0 == handle) {
            self.credits += self.flying.remove(i).1;
        }
        self.data.retain(|d| le16(d, 0) & 0xFFF != handle);
        let Some(i) = self.links.iter().position(|l| l.handle == handle) else { return };
        let l = self.links.remove(i);
        if l.ready {
            self.acts.push(Act::Gone(handle));
        }
        self.log(format!("{}: {}", l.bond.name, reason(why)));
        if l.pairing {
            self.acts.push(Act::PairingDone(Err(String::from(reason(why)))));
        }
    }

    fn le_encrypt(&mut self, handle: u16, rand: [u8; 8], ediv: u16, key: [u8; 16]) {
        let mut v = handle.to_le_bytes().to_vec();
        v.extend_from_slice(&rand);
        v.extend_from_slice(&ediv.to_le_bytes());
        v.extend_from_slice(&key);
        self.cmd(op(8, 0x19), &v);
    }

    fn key_problem(&mut self, handle: u16, status: u8) {
        if let Some(l) = self.links.iter().find(|l| l.handle == handle) {
            let s = format!("{}: {}", l.bond.name, reason(status));
            self.log(s);
        }
        self.failed(handle, reason(status));
    }

    fn encrypted(&mut self, status: u8, handle: u16, on: bool) {
        let Some(i) = self.links.iter().position(|l| l.handle == handle) else { return };
        if status != 0 || !on {
            self.key_problem(handle, if status != 0 { status } else { 5 });
            return;
        }
        let l = &mut self.links[i];
        if core::mem::replace(&mut l.encrypted, true) {
            return;
        }
        if l.kind.le() {
            if !l.pairing {
                self.gatt_start(i);
                return;
            }
            let secure = matches!(l.pair, Pair::New { .. });
            if let Pair::New { ltk, .. } = &l.pair {
                l.bond.key = rev(ltk);
            }
            let want = l.pres[6] & if secure { 2 } else { 3 };
            l.pair = Pair::Keys(want);
            if want == 0 {
                self.bonded(i);
            }
            return;
        }
        if l.bond.audio {
            // When they come back by themselves they usually begin.
            let ms = if l.pairing { 200 } else { 1200 };
            self.av_later(i, ms);
        } else if l.pairing {
            // What does it send? Its description says so.
            self.open_channel(i, Use::Sdp);
        }
        // Channels that waited for this.
        let waiting: Vec<(u8, u16, u16)> =
            self.links[i].chans.iter_mut().filter_map(|c| c.waiting.take().map(|id| (id, c.here, c.there))).collect();
        for (id, here, there) in waiting {
            self.accept(handle, id, here, there);
        }
    }

    // ---- classic: L2CAP channels, SDP and HID ----

    fn open_channel(&mut self, i: usize, what: Use) {
        let id = self.new_id();
        self.next_cid = if self.next_cid >= 0x7FFF { 0x40 } else { self.next_cid + 1 };
        let here = self.next_cid;
        let psm: u16 = match what {
            Use::Sdp => 1,
            Use::Control => 0x11,
            Use::Interrupt => 0x13,
            Use::Signal | Use::Media => 0x19,
            Use::Remote => 0x17,
            Use::Serve => return,
        };
        let l = &mut self.links[i];
        l.chans.push(Channel { what, here, there: 0, ours: false, theirs: false, mtu: 672, waiting: None });
        let h = l.handle;
        let (p, c) = (psm.to_le_bytes(), here.to_le_bytes());
        self.signal(h, false, 2, id, &[p[0], p[1], c[0], c[1]]);
    }

    fn accept(&mut self, handle: u16, id: u8, here: u16, there: u16) {
        let (h, t) = (here.to_le_bytes(), there.to_le_bytes());
        self.signal(handle, false, 3, id, &[h[0], h[1], t[0], t[1], 0, 0, 0, 0]);
        self.ask_config(handle, there);
    }

    fn ask_config(&mut self, handle: u16, there: u16) {
        let id = self.new_id();
        let t = there.to_le_bytes();
        // Packets of up to 1024 bytes.
        self.signal(handle, false, 4, id, &[t[0], t[1], 0, 0, 1, 2, 0, 4]);
    }

    /// Data from the radio.
    pub fn data(&mut self, now: u64, d: &[u8]) {
        self.now = now;
        let (head, Some(body)) = (le16(d, 0), d.get(4..)) else { return };
        let body = &body[..body.len().min(le16(d, 2) as usize)];
        let Some(i) = self.links.iter().position(|l| l.handle == head & 0xFFF) else { return };
        let l = &mut self.links[i];
        if head >> 12 & 3 != 1 {
            l.rx.clear();
        } else if l.rx.is_empty() {
            return;
        }
        l.rx.extend_from_slice(body);
        if l.rx.len() < 4 {
            return;
        }
        let n = le16(&l.rx, 0) as usize + 4;
        if l.rx.len() < n {
            return;
        }
        let p = core::mem::take(&mut l.rx);
        let (cid, body) = (le16(&p, 2), &p[4..n]);
        match cid {
            1 => self.signals(i, body),
            4 => self.att(i, body),
            5 => self.le_signal(i, body),
            6 => self.smp(i, body),
            _ => {
                let l = &self.links[i];
                match l.chans.iter().find(|c| c.here == cid).map(|c| c.what) {
                    Some(Use::Sdp) => self.sdp_answer(i, body),
                    Some(Use::Serve) => {
                        if let Some(r) = av::sdp_reply(body) {
                            self.answer(i, cid, &r);
                        }
                    }
                    Some(Use::Signal) => self.av_signal(i, body),
                    Some(Use::Remote) => {
                        if let Some((r, key)) = av::control_reply(body) {
                            self.answer(i, cid, &r);
                            self.acts.extend(key.map(Act::Button));
                        }
                    }
                    Some(Use::Media) => {}
                    // Input reports.
                    Some(_) if body.len() > 1 && body[0] == 0xA1 && l.ready => {
                        self.acts.push(Act::Report(l.handle, body[1..].to_vec()));
                    }
                    _ => {}
                }
            }
        }
        self.pump();
    }

    /// By the channel a question came from.
    fn answer(&mut self, i: usize, cid: u16, body: &[u8]) {
        let l = &self.links[i];
        if let Some(there) = l.chans.iter().find(|c| c.here == cid).map(|c| c.there) {
            self.l2cap(l.handle, there, body);
        }
    }

    fn signals(&mut self, i: usize, mut p: &[u8]) {
        while p.len() >= 4 {
            let n = le16(p, 2) as usize;
            let Some(b) = p.get(4..4 + n) else { return };
            self.one_signal(i, p[0], p[1], b);
            p = &p[4 + n..];
        }
    }

    fn one_signal(&mut self, i: usize, code: u8, id: u8, b: &[u8]) {
        if i >= self.links.len() {
            return;
        }
        let h = self.links[i].handle;
        match code {
            2 if b.len() >= 4 => {
                // It opens a channel: only the ones of what it was paired as.
                let (psm, there) = (le16(b, 0), le16(b, 2));
                let l = &self.links[i];
                let signal = l.chans.iter().any(|c| c.what == Use::Signal && c.ours && c.theirs);
                let what = match psm {
                    1 => Some(Use::Serve),
                    0x11 if !l.bond.audio => Some(Use::Control),
                    0x13 if !l.bond.audio => Some(Use::Interrupt),
                    0x17 if l.bond.audio => Some(Use::Remote),
                    0x19 if l.bond.audio => Some(if signal { Use::Media } else { Use::Signal }),
                    _ => None,
                };
                let t = there.to_le_bytes();
                let Some(what) = what.filter(|_| there >= 0x40) else {
                    self.signal(h, false, 3, id, &[0, 0, t[0], t[1], 2, 0, 0, 0]);
                    return;
                };
                self.next_cid = if self.next_cid >= 0x7FFF { 0x40 } else { self.next_cid + 1 };
                let here = self.next_cid;
                let l = &mut self.links[i];
                l.chans.retain(|c| c.what != what);
                if what == Use::Signal {
                    l.av = av::Av::led();
                }
                // Our services are no secret; the rest is.
                let wait = !l.encrypted && what != Use::Serve;
                l.chans.push(Channel { what, here, there, ours: false, theirs: false, mtu: 672, waiting: wait.then_some(id) });
                if wait {
                    let c = here.to_le_bytes();
                    self.signal(h, false, 3, id, &[c[0], c[1], t[0], t[1], 1, 0, 1, 0]);
                } else {
                    self.accept(h, id, here, there);
                }
            }
            3 if b.len() >= 8 => {
                let (there, here, result) = (le16(b, 0), le16(b, 2), le16(b, 4));
                let Some(c) = self.links[i].chans.iter_mut().find(|c| c.here == here) else { return };
                match result {
                    0 => {
                        c.there = there;
                        self.ask_config(h, there);
                    }
                    1 => {}
                    _ => {
                        let what = c.what;
                        self.links[i].chans.retain(|c| c.here != here);
                        if what == Use::Sdp {
                            self.failed(h, "no explica qué es");
                        } else if matches!(what, Use::Signal | Use::Media) {
                            self.failed(h, "no es un teclado, un ratón ni unos auriculares");
                        } else {
                            self.failed(h, "no acepta usarse como teclado o ratón");
                        }
                    }
                }
            }
            4 if b.len() >= 4 => {
                let here = le16(b, 0);
                let Some(c) = self.links[i].chans.iter_mut().find(|c| c.here == here) else { return };
                c.theirs = true;
                // (what, length, value): only the size matters.
                let mut o = &b[4..];
                while let Some(v) = o.get(2..2 + o.get(1).copied().unwrap_or(0) as usize) {
                    if o[0] & 0x7F == 1 && v.len() == 2 {
                        c.mtu = le16(v, 0).max(48);
                    }
                    o = &o[2 + v.len()..];
                }
                let t = c.there.to_le_bytes();
                self.signal(h, false, 5, id, &[t[0], t[1], 0, 0, 0, 0]);
                self.channel_ready(i, here);
            }
            5 if b.len() >= 6 => {
                let here = le16(b, 0);
                let Some(c) = self.links[i].chans.iter_mut().find(|c| c.here == here) else { return };
                if le16(b, 4) == 0 {
                    c.ours = true;
                    self.channel_ready(i, here);
                } else if le16(b, 4) != 4 {
                    // It does not like the size: with nothing said, the usual one.
                    let (t, id) = (c.there.to_le_bytes(), self.new_id());
                    self.signal(h, false, 4, id, &[t[0], t[1], 0, 0]);
                }
            }
            6 if b.len() >= 4 => {
                self.signal(h, false, 7, id, &b[..4]);
                let here = le16(b, 0);
                let was = self.links[i].chans.iter().find(|c| c.here == here).map(|c| c.what);
                self.links[i].chans.retain(|c| c.here != here);
                if let Some(w @ (Use::Signal | Use::Media)) = was {
                    self.av_closed(i, w);
                } else if matches!(was, Some(Use::Control | Use::Interrupt)) && self.links[i].chans.is_empty() {
                    self.drop_link(h);
                }
            }
            8 => self.signal(h, false, 9, id, b),
            0x0A if b.len() >= 2 => {
                // Nothing beyond the basics.
                let k = le16(b, 0).to_le_bytes();
                match k[0] {
                    2 => self.signal(h, false, 0x0B, id, &[2, 0, 0, 0, 0, 0, 0, 0]),
                    3 => self.signal(h, false, 0x0B, id, &[3, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]),
                    _ => self.signal(h, false, 0x0B, id, &[k[0], k[1], 1, 0]),
                }
            }
            1 | 7 | 9 | 0x0B => {}
            _ => self.signal(h, false, 1, id, &[0, 0]),
        }
    }

    fn channel_ready(&mut self, i: usize, here: u16) {
        let l = &self.links[i];
        let Some(c) = l.chans.iter().find(|c| c.here == here && c.ours && c.theirs) else { return };
        match c.what {
            Use::Sdp => self.sdp_ask(i, &[0]),
            Use::Serve | Use::Remote => {}
            w @ (Use::Signal | Use::Media) => self.av_channel(i, w),
            _ => {
                let up = |w| l.chans.iter().any(|c| c.what == w && c.ours && c.theirs);
                let asked = l.chans.iter().any(|c| c.what == Use::Interrupt);
                if up(Use::Control) && up(Use::Interrupt) {
                    if !l.ready {
                        self.now_ready(i);
                    }
                } else if c.what == Use::Control && !asked && l.pairing {
                    self.open_channel(i, Use::Interrupt);
                }
            }
        }
    }

    /// Asks for everything about its HID service; `more` is where the last answer stopped.
    fn sdp_ask(&mut self, i: usize, more: &[u8]) {
        let l = &self.links[i];
        let Some(c) = l.chans.iter().find(|c| c.what == Use::Sdp) else { return };
        let (h, there) = (l.handle, c.there);
        // Service 1124, up to 1000 bytes, attributes 0 to FFFF.
        let mut q = alloc::vec![0x35, 3, 0x19, 0x11, 0x24, 3, 0xE8, 0x35, 5, 0x0A, 0, 0, 0xFF, 0xFF];
        q.extend_from_slice(more);
        let mut p = alloc::vec![6, 0, 1, 0, q.len() as u8];
        p.extend_from_slice(&q);
        self.l2cap(h, there, &p);
    }

    fn sdp_answer(&mut self, i: usize, p: &[u8]) {
        let n = p.get(5..7).map_or(0, |b| (b[0] as usize) << 8 | b[1] as usize);
        let (Some(7), Some(d)) = (p.first(), p.get(7..7 + n)) else {
            let h = self.links[i].handle;
            self.failed(h, "no explica qué es");
            return;
        };
        let l = &mut self.links[i];
        l.sdp.extend_from_slice(d);
        let more = p[7 + n..].to_vec();
        if more.first().is_some_and(|&k| k > 0 && k <= 16) && l.sdp.len() < 16_384 && n > 0 {
            self.sdp_ask(i, &more);
            return;
        }
        let l = &mut self.links[i];
        let all = core::mem::take(&mut l.sdp);
        l.bond.desc = hid_descriptor(&all).unwrap_or_default();
        let h = l.handle;
        let sdp = l.chans.iter().find(|c| c.what == Use::Sdp).map(|c| (c.here, c.there));
        if l.bond.desc.is_empty() {
            // Then headphones that do not say so.
            l.bond.audio = true;
            self.av_later(i, 0);
            return;
        }
        if let Some((here, there)) = sdp {
            let (a, b, id) = (there.to_le_bytes(), here.to_le_bytes(), self.new_id());
            self.signal(h, false, 6, id, &[a[0], a[1], b[0], b[1]]);
            self.links[i].chans.retain(|c| c.here != here);
        }
        self.open_channel(i, Use::Control);
    }

    /// Works: keep it if it is new, and hand it over.
    fn now_ready(&mut self, i: usize) {
        let l = &mut self.links[i];
        l.ready = true;
        if l.bond.audio {
            self.acts.push(Act::Sound(l.handle, l.bond.name.clone()));
        }
        let desc = if l.kind.le() { core::mem::take(&mut l.map) } else { l.bond.desc.clone() };
        if !l.bond.audio {
            self.acts.push(Act::Ready(l.handle, l.bond.name.clone(), desc));
        }
        if core::mem::take(&mut l.pairing) {
            let (b, name) = (l.bond.clone(), l.bond.name.clone());
            self.bonds.retain(|x| x.addr != b.addr);
            let classic = !b.kind.le();
            self.bonds.push(b);
            if classic {
                self.cmd(op(3, 0x1A), &[2]);
            }
            self.acts.push(Act::Bonds);
            self.acts.push(Act::PairingDone(Ok(name)));
        }
    }

    /// Classic devices from before 2.1: a few digits.
    fn old_pin(&mut self, a: Addr) {
        let Some(l) = self.links.iter().find(|l| l.addr == a && l.pairing) else {
            self.cmd(op(1, 0x0E), &a);
            return;
        };
        let mut pin = *b"0000\0\0";
        let mut n = 4;
        if l.bond.keyboard {
            let mut r = [0u8; 4];
            (self.env.random)(&mut r);
            let mut v = u32::from_le_bytes(r) % 1_000_000;
            for d in pin.iter_mut().rev() {
                *d = b'0' + (v % 10) as u8;
                v /= 10;
            }
            n = 6;
            self.acts.push(Act::Passkey(String::from_utf8_lossy(&pin).into_owned()));
        }
        let mut v = a.to_vec();
        v.push(n);
        v.extend_from_slice(&pin);
        v.resize(23, 0);
        self.cmd(op(1, 0x0D), &v);
    }

    // ---- low energy: pairing ----

    fn le_signal(&mut self, i: usize, p: &[u8]) {
        let h = self.links[i].handle;
        match p.first() {
            Some(0x12) if p.len() >= 12 => {
                let v = &p[4..12];
                let (min, max, lat, sup) = (le16(v, 0), le16(v, 2), le16(v, 4), le16(v, 6));
                let ok = min >= 6 && min <= max && max <= 3200 && lat < 500 && (10..=3200).contains(&sup);
                self.signal(h, true, 0x13, p[1], &[!ok as u8, 0]);
                if ok {
                    let mut c = h.to_le_bytes().to_vec();
                    c.extend_from_slice(v);
                    c.extend_from_slice(&[0; 4]);
                    self.cmd(op(8, 0x13), &c);
                }
            }
            Some(1 | 0x13) | None => {}
            Some(_) if p.len() >= 2 => self.signal(h, true, 1, p[1], &[0, 0]),
            _ => {}
        }
    }

    fn smp_fail(&mut self, i: usize, code: u8, why: &str) {
        let h = self.links[i].handle;
        self.l2cap(h, 6, &[5, code]);
        self.links[i].pair = Pair::No;
        self.failed(h, why);
    }

    /// (this computer, the device), as pairing wants them: type and address, big-endian.
    fn both(&self, i: usize) -> ([u8; 7], [u8; 7]) {
        let l = &self.links[i];
        let full = |t: u8, a: &Addr| [t, a[5], a[4], a[3], a[2], a[1], a[0]];
        let t = if let Kind::Le(t) = l.kind { t } else { 0 };
        (full(0, &self.addr), full(t, &l.addr))
    }

    fn smp(&mut self, i: usize, p: &[u8]) {
        const BAD: &str = "el emparejamiento no cuadra; inténtalo de nuevo";
        let Some(&code) = p.first() else { return };
        let h = self.links[i].handle;
        let (a, b) = self.both(i);
        let l = &mut self.links[i];
        let wide = p.get(1..17).map(rev::<16>);
        match (code, core::mem::replace(&mut l.pair, Pair::No)) {
            (5, _) => {
                let why = match p.get(1) {
                    Some(1) => "no se han escrito bien los números",
                    Some(9) => "demasiados intentos; espera un momento",
                    _ => "ha rechazado el emparejamiento",
                };
                self.failed(h, why);
            }
            (2, Pair::Asked) if p.len() >= 7 => {
                l.pres = p[..7].try_into().unwrap();
                if p[4] != 16 {
                    self.smp_fail(i, 6, "usa una clave demasiado corta");
                    return;
                }
                // It has keys and wants digits: we show them.
                let digits = matches!(p[1], 2 | 4);
                let mut r = [0u8; 4];
                (self.env.random)(&mut r);
                let passkey = digits.then_some(u32::from_le_bytes(r) % 1_000_000);
                if let Some(n) = passkey {
                    self.acts.push(Act::Passkey(format!("{n:06}")));
                }
                if p[3] & 8 != 0 {
                    let mut private = [0u8; 32];
                    let ours = loop {
                        (self.env.random)(&mut private);
                        private[0] &= 0x7F; // below the order of the curve
                        if let Some(q) = (self.env.p256)(&private, None) {
                            break q;
                        }
                    };
                    let mut v = alloc::vec![0x0C];
                    v.extend(ours[..32].iter().rev().chain(ours[32..].iter().rev()));
                    let z = [0; 16];
                    self.links[i].pair =
                        Pair::New { private, ours, theirs: None, dh: [0; 32], na: z, nb: z, commit: z, round: 0, passkey, mac: z, ltk: z };
                    self.l2cap(h, 6, &v);
                } else {
                    let mut tk = [0u8; 16];
                    tk[12..].copy_from_slice(&passkey.unwrap_or(0).to_be_bytes());
                    let mut mrand = [0u8; 16];
                    (self.env.random)(&mut mrand);
                    let l = &mut self.links[i];
                    let c = self.env.crypto.c1(&tk, &mrand, &rev(&l.preq), &rev(&l.pres), &a, &b);
                    l.pair = Pair::Old { tk, mrand, sconfirm: [0; 16] };
                    let mut v = alloc::vec![3];
                    v.extend(c.iter().rev());
                    self.l2cap(h, 6, &v);
                }
            }
            (3, Pair::Old { tk, mrand, .. }) if wide.is_some() => {
                l.pair = Pair::Old { tk, mrand, sconfirm: wide.unwrap() };
                let mut v = alloc::vec![4];
                v.extend(mrand.iter().rev());
                self.l2cap(h, 6, &v);
            }
            (4, Pair::Old { tk, mrand, sconfirm }) if wide.is_some() => {
                let srand = wide.unwrap();
                let c = self.env.crypto.c1(&tk, &srand, &rev(&l.preq), &rev(&l.pres), &a, &b);
                if c != sconfirm || srand == mrand {
                    self.smp_fail(i, 4, BAD);
                    return;
                }
                let stk = self.env.crypto.s1(&tk, &srand, &mrand);
                l.pair = Pair::Old { tk, mrand, sconfirm };
                self.le_encrypt(h, [0; 8], 0, rev(&stk));
            }
            (0x0C, Pair::New { private, ours, theirs: None, na, nb, commit, passkey, mac, ltk, .. }) if p.len() >= 65 => {
                let mut t = [0u8; 64];
                t[..32].copy_from_slice(&rev::<32>(&p[1..33]));
                t[32..].copy_from_slice(&rev::<32>(&p[33..65]));
                // Our own key sent back is an attack, and so is a point off the curve.
                let shared = if t[..32] == ours[..32] { None } else { (self.env.p256)(&private, Some(&t)) };
                let Some(s) = shared else {
                    self.smp_fail(i, 0x0B, BAD);
                    return;
                };
                let dh = s[..32].try_into().unwrap();
                l.pair = Pair::New { private: [0; 32], ours, theirs: Some(t), dh, na, nb, commit, round: 0, passkey, mac, ltk };
                if passkey.is_some() {
                    self.commit(i);
                }
            }
            (3, Pair::New { private, ours, theirs, dh, mut na, nb, round, passkey, mac, ltk, .. }) if wide.is_some() && theirs.is_some() => {
                if passkey.is_none() {
                    (self.env.random)(&mut na);
                }
                l.pair = Pair::New { private, ours, theirs, dh, na, nb, commit: wide.unwrap(), round, passkey, mac, ltk };
                let mut v = alloc::vec![4];
                v.extend(na.iter().rev());
                self.l2cap(h, 6, &v);
            }
            (4, Pair::New { private, ours, theirs: Some(t), dh, na, commit, round, passkey, .. }) if wide.is_some() => {
                let nb = wide.unwrap();
                let c = &self.env.crypto;
                let z = passkey.map_or(0, |n| 0x80 | (n >> round & 1) as u8);
                let x = |k: &[u8; 64]| -> [u8; 32] { k[..32].try_into().unwrap() };
                if c.f4(&x(&t), &x(&ours), &nb, z) != commit {
                    self.smp_fail(i, 4, BAD);
                    return;
                }
                if passkey.is_some() && round < 19 {
                    let zero = [0; 16];
                    l.pair = Pair::New { private, ours, theirs: Some(t), dh, na, nb, commit, round: round + 1, passkey, mac: zero, ltk: zero };
                    self.commit(i);
                    return;
                }
                let (mac, ltk) = c.f5(&dh, &na, &nb, &a, &b);
                let io = [l.preq[3], l.preq[2], l.preq[1]];
                let check = c.f6(&mac, &na, &nb, &digits(passkey), &io, &a, &b);
                l.pair = Pair::New { private, ours, theirs: Some(t), dh, na, nb, commit, round, passkey, mac, ltk };
                let mut v = alloc::vec![0x0D];
                v.extend(check.iter().rev());
                self.l2cap(h, 6, &v);
            }
            (0x0D, Pair::New { private, ours, theirs, dh, na, nb, commit, round, passkey, mac, ltk }) if wide.is_some() && mac != [0; 16] => {
                let io = [l.pres[3], l.pres[2], l.pres[1]];
                if self.env.crypto.f6(&mac, &nb, &na, &digits(passkey), &io, &b, &a) != wide.unwrap() {
                    self.smp_fail(i, 0x0B, BAD);
                    return;
                }
                l.pair = Pair::New { private, ours, theirs, dh, na, nb, commit, round, passkey, mac, ltk };
                self.le_encrypt(h, [0; 8], 0, rev(&ltk));
            }
            // Keys, once encrypted.
            (6, Pair::Keys(k)) if wide.is_some() => {
                l.bond.key = p[1..17].try_into().unwrap();
                l.pair = Pair::Keys(k);
            }
            (7, Pair::Keys(k)) if p.len() >= 11 => {
                l.bond.ediv = le16(p, 1);
                l.bond.rand = p[3..11].try_into().unwrap();
                self.key_came(i, k & !1);
            }
            (8, Pair::Keys(k)) if wide.is_some() => {
                l.bond.irk = wide;
                l.pair = Pair::Keys(k);
            }
            (9, Pair::Keys(k)) if p.len() >= 8 => {
                l.bond.addr = addr_of(p, 2);
                l.bond.kind = Kind::Le(p[1] & 1);
                self.key_came(i, k & !2);
            }
            // It asks for what is already under way.
            (0x0B, Pair::No) => {}
            (0x0B | 0x0E | 0x0A, was) => l.pair = was,
            (_, Pair::No) => self.l2cap(h, 6, &[5, 8]),
            _ => self.smp_fail(i, 8, BAD),
        }
    }

    /// Next round of the digits: one bit each.
    fn commit(&mut self, i: usize) {
        let l = &mut self.links[i];
        let Pair::New { ours, theirs: Some(t), na, round, passkey: Some(n), .. } = &mut l.pair else { return };
        (self.env.random)(na);
        let z = 0x80 | (*n >> *round & 1) as u8;
        let c = self.env.crypto.f4(ours[..32].try_into().unwrap(), t[..32].try_into().unwrap(), na, z);
        let mut v = alloc::vec![3];
        v.extend(c.iter().rev());
        let h = l.handle;
        self.l2cap(h, 6, &v);
    }

    fn key_came(&mut self, i: usize, left: u8) {
        self.links[i].pair = Pair::Keys(left);
        if left == 0 {
            self.bonded(i);
        }
    }

    fn bonded(&mut self, i: usize) {
        self.links[i].pair = Pair::No;
        self.gatt_start(i);
    }

    // ---- low energy: what the device has (GATT) and its reports ----

    fn gatt_start(&mut self, i: usize) {
        let l = &mut self.links[i];
        l.steps = [Step::Mtu, Step::Service(1)].into();
        l.asking = false;
        self.next_step(i);
    }

    fn next_step(&mut self, i: usize) {
        let l = &mut self.links[i];
        if l.asking || l.ready {
            return;
        }
        let Some(s) = l.steps.front().cloned() else {
            let h = l.handle;
            if l.map.is_empty() || !l.reports.iter().any(|r| r.input && r.notify.is_some()) {
                self.failed(h, "no es un teclado ni un ratón");
            } else {
                self.now_ready(i);
            }
            return;
        };
        let w = |v: u16| v.to_le_bytes();
        let q: Vec<u8> = match s {
            Step::Mtu => alloc::vec![2, 0, 2],
            Step::Service(from) => {
                let f = w(from);
                alloc::vec![6, f[0], f[1], 0xFF, 0xFF, 0x00, 0x28, 0x12, 0x18]
            }
            Step::Chars(from, to) => {
                let (f, t) = (w(from), w(to));
                alloc::vec![8, f[0], f[1], t[0], t[1], 0x03, 0x28]
            }
            Step::Map(at, 0) => alloc::vec![0x0A, w(at)[0], w(at)[1]],
            Step::Map(at, n) => alloc::vec![0x0C, w(at)[0], w(at)[1], w(n as u16)[0], w(n as u16)[1]],
            Step::Descs(_, from, to) => {
                let (f, t) = (w(from), w(to));
                alloc::vec![4, f[0], f[1], t[0], t[1]]
            }
            Step::Reference(_, at) => alloc::vec![0x0A, w(at)[0], w(at)[1]],
            Step::Subscribe(at) => alloc::vec![0x12, w(at)[0], w(at)[1], 1, 0],
        };
        l.asking = true;
        let h = l.handle;
        self.l2cap(h, 4, &q);
    }

    fn att(&mut self, i: usize, p: &[u8]) {
        let l = &mut self.links[i];
        let h = l.handle;
        let Some(&code) = p.first() else { return };
        match code {
            0x1B | 0x1D => {
                if code == 0x1D {
                    self.l2cap(h, 4, &[0x1E]);
                }
                let l = &self.links[i];
                let at = le16(p, 1);
                if let Some(r) = l.reports.iter().find(|r| r.value == at && l.ready && p.len() > 3) {
                    let mut v = Vec::with_capacity(p.len() - 2);
                    if r.id != 0 {
                        v.push(r.id);
                    }
                    v.extend_from_slice(&p[3..]);
                    self.acts.push(Act::Report(h, v));
                }
                return;
            }
            // Its own questions: we have nothing to offer.
            2 => return self.l2cap(h, 4, &[3, 0, 2]),
            4 | 6 | 8 | 0x0A | 0x0C | 0x0E | 0x10 | 0x12 | 0x16 | 0x18 | 0x20 => {
                return self.l2cap(h, 4, &[1, code, p.get(1).copied().unwrap_or(0), p.get(2).copied().unwrap_or(0), 0x0A]);
            }
            _ => {}
        }
        if !l.asking {
            return;
        }
        l.asking = false;
        let Some(s) = l.steps.pop_front() else { return };
        let refused = code == 1;
        match s {
            Step::Mtu | Step::Subscribe(_) => {}
            Step::Service(_) => {
                if !refused {
                    let mut last = 0;
                    for g in p[1..].chunks_exact(4) {
                        last = le16(g, 2);
                        l.services.push((le16(g, 0), last));
                    }
                    if last != 0 && last != 0xFFFF && l.services.len() < 8 {
                        l.steps.push_front(Step::Service(last + 1));
                    }
                }
                if !l.steps.iter().any(|s| matches!(s, Step::Service(_))) {
                    for &(from, to) in &l.services {
                        l.steps.push_back(Step::Chars(from, to));
                    }
                }
            }
            Step::Chars(_, to) => {
                let n = p.get(1).copied().unwrap_or(0) as usize;
                let mut last = 0;
                if !refused && n >= 7 {
                    for c in p[2..].chunks_exact(n) {
                        last = le16(c, 0);
                        l.chars.push((last, c[2], le16(c, 3), if n == 7 { le16(c, 5) } else { 0 }));
                    }
                }
                if last != 0 && last < to && l.chars.len() < 128 {
                    l.steps.push_front(Step::Chars(last + 1, to));
                } else {
                    // The service is complete: what is worth asking about it.
                    let from = l.services.iter().find(|s| s.1 == to).map_or(1, |s| s.0);
                    let mine: Vec<_> = l.chars.iter().filter(|c| c.0 >= from && c.0 <= to).copied().collect();
                    for (k, c) in mine.iter().enumerate() {
                        let end = mine.get(k + 1).map_or(to, |n| n.0 - 1);
                        match c.3 {
                            0x2A4B if l.map.is_empty() => l.steps.push_back(Step::Map(c.2, 0)),
                            0x2A4D if c.1 & 0x30 != 0 && c.2 < end => {
                                l.reports.push(Report { value: c.2, end, id: 0, input: true, notify: None });
                                l.steps.push_back(Step::Descs(l.reports.len() - 1, c.2 + 1, end));
                            }
                            _ => {}
                        }
                    }
                }
            }
            Step::Map(at, _) => {
                // An error at the end only means there is no more.
                if !refused && p.len() > 1 && l.map.len() < 4096 {
                    l.map.extend_from_slice(&p[1..]);
                    l.steps.push_front(Step::Map(at, l.map.len()));
                }
            }
            Step::Descs(r, _, _) => {
                let mut last = 0;
                if !refused && p.get(1) == Some(&1) {
                    for d in p[2..].chunks_exact(4) {
                        last = le16(d, 0);
                        match le16(d, 2) {
                            0x2902 => l.reports[r].notify = Some(last),
                            0x2908 => l.steps.push_front(Step::Reference(r, last)),
                            _ => {}
                        }
                    }
                }
                let end = l.reports[r].end;
                if last != 0 && last < end {
                    l.steps.push_back(Step::Descs(r, last + 1, end));
                } else if l.reports[r].notify.is_none() {
                    l.reports[r].input = false;
                }
                if let Some(n) = l.reports[r].notify.filter(|_| last == 0 || last >= end) {
                    l.steps.push_back(Step::Subscribe(n));
                }
            }
            Step::Reference(r, _) => {
                if !refused && p.len() >= 3 {
                    l.reports[r].id = p[1];
                    l.reports[r].input &= p[2] == 1;
                }
            }
        }
        self.next_step(i);
    }
}

/// The digits as the checks take them.
fn digits(n: Option<u32>) -> [u8; 16] {
    let mut r = [0; 16];
    r[12..].copy_from_slice(&n.unwrap_or(0).to_be_bytes());
    r
}

/// (type, contents) of what an announcement carries.
fn fields(mut d: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let n = *d.first()? as usize;
        if n == 0 {
            return None;
        }
        let f = d.get(1..1 + n)?;
        d = &d[1 + n..];
        Some((f[0], &f[1..]))
    })
}

/// A piece of an SDP answer: (type, contents, what follows).
fn element(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let h = *b.first()?;
    let (start, n): (usize, usize) = match h & 7 {
        0 if h == 0 => (1, 0),
        k @ 0..=4 => (1, 1usize << k),
        5 => (2, *b.get(1)? as usize),
        6 => (3, (*b.get(1)? as usize) << 8 | *b.get(2)? as usize),
        _ => (5, u32::from_be_bytes(b.get(1..5)?.try_into().ok()?) as usize),
    };
    let end = start.checked_add(n)?;
    Some((h >> 3, b.get(start..end)?, &b[end..]))
}

/// The report descriptor inside the answer about the HID service (attribute 0206).
fn hid_descriptor(all: &[u8]) -> Option<Vec<u8>> {
    let (_, mut services, _) = element(all)?;
    while let Some((6, mut attrs, next)) = element(services) {
        while let Some((1, id, rest)) = element(attrs) {
            let (_, value, rest) = element(rest)?;
            if id == [2, 6] {
                let mut list = value;
                while let Some((6, one, next)) = element(list) {
                    let (_, kind, text) = element(one)?;
                    let (ty, text, _) = element(text)?;
                    if kind == [0x22] && ty == 4 {
                        return Some(text.to_vec());
                    }
                    list = next;
                }
            }
            attrs = rest;
        }
        services = next;
    }
    None
}

//! Ethernet over USB: adapters, docks and phones sharing their connection by cable.
//!
//! Three standard protocols, enough for most of them:
//! * CDC-ECM: plain frames (Realtek RTL8152/8153 in their second configuration, many docks);
//! * CDC-NCM: several frames per transfer (recent adapters and phones);
//! * RNDIS: Android phones and modems.
//!
//! And that of ASIX, in `asix`.
//!
//! Received frames wait in `RX` until the network stack asks for them.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::asix::{self, Chip};
use super::xhci::{DmaBuf, Event, UsbDevice, Xhci};
use crate::memory::SpinLock;
use crate::{serial_println, timer};

const BUF: usize = 16 * 1024;
const RX_BUFS: usize = 16;
const TX_BUFS: usize = 16;
const TX_SIZE: usize = 2048;
/// Frames kept for the network stack (about 750 KB, as the Intel card's ring).
const RX_MAX: usize = 512;

static READY: AtomicBool = AtomicBool::new(false);
static LINK: AtomicBool = AtomicBool::new(false);
static KIND: AtomicU8 = AtomicU8::new(0);
static IDS: AtomicU32 = AtomicU32::new(0);
static MAC: SpinLock<[u8; 6]> = SpinLock::new([0; 6]);
static SENT: AtomicU64 = AtomicU64::new(0);
static RECEIVED: AtomicU64 = AtomicU64::new(0);
static RX: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Ecm = 1,
    Ncm = 2,
    Rndis = 3,
    /// The maker's own protocol (`asix`).
    Asix = 4,
}

/// What a configuration descriptor says about a network function.
#[derive(Clone, Copy, Debug)]
pub struct NetIf {
    pub kind: Kind,
    pub config: u8,
    pub(super) ctrl: u8,
    /// Data interface and the setting that has its endpoints.
    pub(super) data: (u8, u8),
    pub(super) mac_string: u8,
    pub(super) ep_in: (u8, u16),
    pub(super) ep_out: (u8, u16),
    pub(super) ep_int: Option<(u8, u16, u8)>,
}

pub fn parse(config: &[u8]) -> Option<NetIf> {
    let mut kind = None;
    let (mut ctrl, mut mac_string, mut ep_int) = (0u8, 0u8, None);
    let (mut data, mut ep_in, mut ep_out) = (None, None, None);
    let mut cur = (0u8, 0u8, 0u8); // interface, setting, class
    let mut in_ctrl = false;
    for d in super::descriptors(config) {
        match d[1] {
            4 if d.len() >= 9 => {
                if ep_in.is_some() && ep_out.is_some() {
                    break;
                }
                (ep_in, ep_out) = (None, None);
                cur = (d[2], d[3], d[5]);
                let k = match (d[5], d[6], d[7]) {
                    (2, 6, _) => Some(Kind::Ecm),
                    (2, 0x0D, _) => Some(Kind::Ncm),
                    (0xE0, 1, 3) | (2, 2, 0xFF) | (0xEF, 4, 1) => Some(Kind::Rndis),
                    _ => None,
                };
                in_ctrl = k.is_some() && kind.is_none();
                if in_ctrl {
                    kind = k;
                    ctrl = d[2];
                }
            }
            0x24 if in_ctrl && d.len() >= 13 && d[2] == 0x0F => mac_string = d[3],
            5 if d.len() >= 7 => {
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                if in_ctrl && d[3] & 3 == 3 && d[2] & 0x80 != 0 {
                    ep_int = Some((d[2], mps, d[6]));
                } else if kind.is_some() && cur.2 == 0x0A && d[3] & 3 == 2 {
                    data = Some((cur.0, cur.1));
                    if d[2] & 0x80 != 0 {
                        ep_in = Some((d[2], mps));
                    } else {
                        ep_out = Some((d[2], mps));
                    }
                }
            }
            _ => {}
        }
    }
    Some(NetIf {
        kind: kind?,
        config: *config.get(5)?,
        ctrl,
        data: data?,
        mac_string,
        ep_in: ep_in?,
        ep_out: ep_out?,
        ep_int,
    })
}

pub struct Nic {
    pub hc: usize,
    pub dev: UsbDevice,
    kind: Kind,
    dci_in: u8,
    dci_out: u8,
    dci_int: u8,
    mps_out: u16,
    /// Buffers in the order the controller fills them.
    rx: VecDeque<(DmaBuf, u64)>,
    tx: Vec<(DmaBuf, u64)>,
    int: Option<DmaBuf>,
    seq: u16,
    errors: u8,
    asix: Option<Chip>,
    /// What is left of a transfer, and whether the cable has changed (ASIX).
    rest: Vec<u8>,
    changed: bool,
}

fn mac_from(text: &str) -> Option<[u8; 6]> {
    let h: Vec<u8> = text.chars().filter_map(|c| c.to_digit(16)).map(|d| d as u8).collect();
    let mut m = [0u8; 6];
    (h.len() == 12).then(|| (0..6).for_each(|i| m[i] = h[2 * i] << 4 | h[2 * i + 1]))?;
    good(m).then_some(m)
}

pub(super) fn good(m: [u8; 6]) -> bool {
    m != [0; 6] && m[0] & 1 == 0
}

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice, n: NetIf) -> Result<Nic, (UsbDevice, &'static str)> {
    match prepare(hc, &mut dev, &n) {
        Ok((mac, dci_in, dci_out, dci_int)) => {
            let (vendor, product) = (dev.vendor(), dev.product());
            let mut nic = Nic {
                hc: h,
                dev,
                kind: n.kind,
                dci_in,
                dci_out,
                dci_int,
                mps_out: n.ep_out.1.max(8),
                rx: VecDeque::new(),
                tx: Vec::new(),
                int: DmaBuf::new(64, 64),
                seq: 0,
                errors: 0,
                asix: asix::chip(vendor, product).filter(|_| n.kind == Kind::Asix),
                rest: Vec::new(),
                changed: false,
            };
            for _ in 0..RX_BUFS {
                let Some(b) = DmaBuf::new(BUF, BUF) else { break };
                nic.give(hc, b);
            }
            for _ in 0..TX_BUFS {
                let Some(b) = DmaBuf::new(TX_SIZE, TX_SIZE) else { break };
                nic.tx.push((b, 0));
            }
            if nic.rx.is_empty() || nic.tx.is_empty() {
                return Err((nic.dev, "sin memoria"));
            }
            nic.listen(hc);
            *MAC.lock() = mac;
            RX.lock().clear();
            IDS.store((nic.dev.vendor() as u32) << 16 | nic.dev.product() as u32, Ordering::Relaxed);
            KIND.store(n.kind as u8, Ordering::Relaxed);
            // Some never say it; the ones without a cable do so at once.
            LINK.store(n.kind != Kind::Asix, Ordering::Relaxed);
            READY.store(true, Ordering::Release);
            serial_println!("[OK] Red por USB ({}): MAC {}", kind_name(), crate::net::format_mac(mac));
            Ok(nic)
        }
        Err(e) => Err((dev, e)),
    }
}

/// Configures the function and its endpoints: (MAC, in, out, notifications).
fn prepare(hc: &mut Xhci, dev: &mut UsbDevice, n: &NetIf) -> Result<([u8; 6], u8, u8, u8), &'static str> {
    hc.control_out(dev, 0x00, 0x09, n.config as u16, 0, &[])?;
    let mut mac = None;
    match n.kind {
        Kind::Rndis => mac = Some(rndis_start(hc, dev, n.ctrl)?),
        Kind::Asix => {
            let chip = asix::chip(dev.vendor(), dev.product()).ok_or("adaptador desconocido")?;
            mac = Some(asix::start(hc, dev, chip)?);
        }
        _ => {
            if n.mac_string != 0 {
                mac = super::read_string(hc, dev, n.mac_string).and_then(|s| mac_from(&s));
            }
            if n.kind == Kind::Ncm {
                let mut p = [0u8; 28];
                // The transfers it sends must fit in our buffers.
                let _ = hc.control_in(dev, 0xA1, 0x80, 0, n.ctrl as u16, &mut p);
                hc.control_out(dev, 0x21, 0x86, 0, n.ctrl as u16, &(BUF as u32).to_le_bytes())?;
            }
        }
    }
    // Without one of its own, a locally administered address made from what identifies it.
    let mac = mac.unwrap_or_else(|| {
        let (v, p) = (dev.vendor().to_be_bytes(), dev.product().to_be_bytes());
        [0x02, 0x4F, v[0], v[1], p[0], p[1]]
    });
    let dci_in = hc.add_endpoint(dev, n.ep_in.0, 6, n.ep_in.1, 0, 0, 0, 64)?;
    let dci_out = hc.add_endpoint(dev, n.ep_out.0, 2, n.ep_out.1, 0, 0, 0, 64)?;
    let mut dci_int = 0;
    if let Some((ep, mps, interval)) = n.ep_int {
        let mps = mps.clamp(1, 64);
        let i = super::hid::xhci_interval(dev.speed, interval);
        dci_int = hc.add_endpoint(dev, ep, 7, mps, 0, i, mps as u32, 16)?;
    }
    if n.data.1 != 0 {
        hc.control_out(dev, 0x01, 0x0B, n.data.1 as u16, n.data.0 as u16, &[])?;
    }
    if matches!(n.kind, Kind::Ecm | Kind::Ncm) {
        // Own, broadcast and multicast frames.
        let _ = hc.control_out(dev, 0x21, 0x43, 0x0E, n.ctrl as u16, &[]);
    }
    Ok((mac, dci_in, dci_out, dci_int))
}

// ---- RNDIS control messages ----

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub(super) fn le32(b: &[u8], o: usize) -> usize {
    b.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

pub(super) fn le16(b: &[u8], o: usize) -> usize {
    b.get(o..o + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

pub(super) fn wait(ms: u64) {
    let t = timer::uptime_ms();
    while timer::uptime_ms() < t + ms {
        core::hint::spin_loop();
    }
}

/// Sends a message and waits for its answer.
fn rndis_ask(hc: &mut Xhci, dev: &mut UsbDevice, ifc: u8, msg: &[u8]) -> Result<Vec<u8>, &'static str> {
    hc.control_out(dev, 0x21, 0, 0, ifc as u16, msg)?;
    for _ in 0..50 {
        wait(10);
        let mut b = alloc::vec![0u8; 1024];
        let n = hc.control_in(dev, 0xA1, 1, 0, ifc as u16, &mut b)?;
        b.truncate(n);
        if n >= 16 && le32(&b, 0) == (le32(msg, 0) | 0x8000_0000) && le32(&b, 8) == le32(msg, 8) {
            return if le32(&b, 12) == 0 { Ok(b) } else { Err("RNDIS: petición rechazada") };
        }
    }
    Err("RNDIS: sin respuesta")
}

fn rndis_start(hc: &mut Xhci, dev: &mut UsbDevice, ifc: u8) -> Result<[u8; 6], &'static str> {
    rndis_ask(hc, dev, ifc, &words(&[2, 24, 1, 1, 0, BUF as u32]))?;
    // OID_802_3_PERMANENT_ADDRESS
    let r = rndis_ask(hc, dev, ifc, &words(&[4, 28, 2, 0x0101_0101, 0, 0, 0]))?;
    let (len, off) = (le32(&r, 16), 8 + le32(&r, 20));
    let mut mac = [0u8; 6];
    match r.get(off..off + 6) {
        Some(b) if len >= 6 => mac.copy_from_slice(b),
        _ => return Err("RNDIS: sin dirección MAC"),
    }
    // OID_GEN_CURRENT_PACKET_FILTER: own, multicast and broadcast; this starts the flow.
    rndis_ask(hc, dev, ifc, &words(&[5, 32, 3, 0x0001_010E, 4, 20, 0, 0x0F]))?;
    if good(mac) { Ok(mac) } else { Err("RNDIS: dirección MAC no válida") }
}

// ---- frames inside transfers ----

/// The frames of one received transfer.
fn unpack(kind: Kind, b: &[u8], mut each: impl FnMut(&[u8])) {
    let mut each = |f: Option<&[u8]>| {
        if let Some(f) = f {
            if (14..=1522).contains(&f.len()) {
                each(f);
            }
        }
    };
    match kind {
        Kind::Ecm | Kind::Asix => each(Some(b)),
        Kind::Rndis => {
            let mut at = 0;
            while at + 44 <= b.len() {
                let (ty, len) = (le32(b, at), le32(b, at + 4));
                if ty != 1 || len < 44 || len > b.len() - at {
                    break;
                }
                let (off, n) = (le32(b, at + 8), le32(b, at + 12));
                if let Some(from) = off.checked_add(at + 8) {
                    each(from.checked_add(n).and_then(|to| b.get(from..to)));
                }
                at += len;
            }
        }
        Kind::Ncm => {
            if b.get(..4) != Some(b"NCMH") {
                return;
            }
            let mut ndp = le16(b, 10);
            for _ in 0..32 {
                if ndp == 0 || ndp + 16 > b.len() || b[ndp..ndp + 3] != *b"NCM" {
                    break;
                }
                let end = (ndp + le16(b, ndp + 4)).min(b.len());
                let mut p = ndp + 8;
                while p + 4 <= end {
                    let (from, n) = (le16(b, p), le16(b, p + 2));
                    if from == 0 || n == 0 {
                        break;
                    }
                    each(b.get(from..from + n));
                    p += 4;
                }
                ndp = le16(b, ndp + 6);
            }
        }
    }
}

/// Writes `frame` as a transfer into `out`; returns its length.
fn pack(kind: Kind, seq: u16, mps: u16, frame: &[u8], out: &mut [u8]) -> usize {
    let n = frame.len();
    let head: Vec<u8> = match kind {
        Kind::Ecm | Kind::Asix => Vec::new(),
        Kind::Rndis => words(&[1, 44 + n as u32, 36, n as u32, 0, 0, 0, 0, 0, 0, 0]),
        Kind::Ncm => {
            let mut h = Vec::with_capacity(28);
            h.extend_from_slice(b"NCMH");
            for v in [12, seq, 28 + n as u16, 12] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            h.extend_from_slice(b"NCM0");
            for v in [16, 0, 28, n as u16, 0, 0] {
                h.extend_from_slice(&v.to_le_bytes());
            }
            h
        }
    };
    let len = head.len() + n;
    out[..head.len()].copy_from_slice(&head);
    out[head.len()..len].copy_from_slice(frame);
    if kind == Kind::Rndis && len % mps as usize == 0 {
        // A spare byte ends the transfer (in the others, an empty packet does).
        out[len] = 0;
        return len + 1;
    }
    len
}

impl Nic {
    fn give(&mut self, hc: &mut Xhci, b: DmaBuf) {
        let p = b.phys();
        let (x, y) = Xhci::trb_normal(BUF as u32);
        if let Some(r) = self.dev.rings[self.dci_in as usize].as_mut() {
            let trb = r.push(p as u32, (p >> 32) as u32, x, y);
            hc.ring_doorbell(self.dev.slot, self.dci_in);
            self.rx.push_back((b, trb));
        }
    }

    fn listen(&mut self, hc: &mut Xhci) {
        if self.dci_int == 0 {
            return;
        }
        if let (Some(b), Some(r)) = (&self.int, self.dev.rings[self.dci_int as usize].as_mut()) {
            let p = b.phys();
            let (x, y) = Xhci::trb_normal(64);
            r.push(p as u32, (p >> 32) as u32, x, y);
            hc.ring_doorbell(self.dev.slot, self.dci_int);
        }
    }

    pub fn owns(&self, slot: u8, ep: u8) -> bool {
        self.dev.slot == slot && ep > 1 && [self.dci_in, self.dci_out, self.dci_int].contains(&ep)
    }

    pub fn on_event(&mut self, hc: &mut Xhci, e: &Event) {
        let ok = e.code() == 1 || e.code() == 13;
        if ok {
            self.errors = 0;
        } else {
            self.errors = self.errors.saturating_add(1);
            if self.errors > 5 {
                LINK.store(false, Ordering::Relaxed);
                return; // unplugged, most likely
            }
            hc.recover_endpoint(&mut self.dev, e.ep());
        }
        if e.ep() == self.dci_in {
            if !ok {
                // The endpoint was set to go on from the end of the ring: queue them all again.
                for (b, _) in core::mem::take(&mut self.rx) {
                    self.give(hc, b);
                }
                return;
            }
            if !self.rx.iter().any(|r| r.1 == e.ptr) {
                return;
            }
            while let Some((b, trb)) = self.rx.pop_front() {
                if trb == e.ptr {
                    let n = BUF - (e.residual() as usize).min(BUF);
                    let mut q = RX.lock();
                    let each = |f: &[u8]| {
                        if q.len() < RX_MAX {
                            q.push_back(f.to_vec());
                            RECEIVED.fetch_add(1, Ordering::Relaxed);
                        }
                    };
                    match self.asix {
                        Some(chip) => asix::unpack(chip, &mut self.rest, b.slice(0, n), each),
                        None => unpack(self.kind, b.slice(0, n), each),
                    }
                    drop(q);
                    self.give(hc, b);
                    break;
                }
                self.give(hc, b);
            }
        } else if e.ep() == self.dci_out {
            for t in self.tx.iter_mut() {
                if t.1 == e.ptr || !ok {
                    t.1 = 0;
                }
            }
        } else {
            if ok {
                if let Some(b) = &self.int {
                    let m = b.slice(0, 8);
                    // NETWORK_CONNECTION: the cable. (RNDIS says "answer ready" here instead.)
                    if self.asix.is_some() {
                        let up = m[2] & 1 != 0;
                        self.changed |= up != LINK.load(Ordering::Relaxed);
                        if !up {
                            LINK.store(false, Ordering::Relaxed);
                        }
                    } else if m[0] == 0xA1 && m[1] == 0 {
                        LINK.store(m[2] != 0, Ordering::Relaxed);
                    }
                }
            }
            self.listen(hc);
        }
    }

    /// What cannot be done while attending events: to agree with the new cable.
    pub fn tend(&mut self, hc: &mut Xhci) {
        if let Some(chip) = self.asix.filter(|_| core::mem::take(&mut self.changed)) {
            LINK.store(asix::follow(hc, &mut self.dev, chip), Ordering::Relaxed);
        }
    }

    pub fn send(&mut self, hc: &mut Xhci, frame: &[u8]) -> bool {
        let Some(t) = self.tx.iter_mut().find(|t| t.1 == 0) else { return false };
        let out = t.0.slice_mut(0, TX_SIZE);
        let len = match self.asix {
            Some(chip) => asix::pack(chip, self.mps_out as usize, frame, out),
            None => pack(self.kind, self.seq, self.mps_out, frame, out),
        };
        self.seq = self.seq.wrapping_add(1);
        let p = t.0.phys();
        let Some(r) = self.dev.rings[self.dci_out as usize].as_mut() else { return false };
        let (x, y) = Xhci::trb_normal(len as u32);
        t.1 = r.push(p as u32, (p >> 32) as u32, x, y);
        if len % self.mps_out as usize == 0 {
            let (x, y) = Xhci::trb_normal(0);
            r.push(p as u32, (p >> 32) as u32, x, y);
        }
        hc.ring_doorbell(self.dev.slot, self.dci_out);
        SENT.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// The adapter was unplugged.
pub fn gone() {
    READY.store(false, Ordering::Release);
    LINK.store(false, Ordering::Relaxed);
    RX.lock().clear();
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn link_up() -> bool {
    is_ready() && LINK.load(Ordering::Relaxed)
}

pub fn mac_addr() -> [u8; 6] {
    *MAC.lock()
}

/// (vendor, product)
pub fn ids() -> (u16, u16) {
    let v = IDS.load(Ordering::Relaxed);
    ((v >> 16) as u16, v as u16)
}

pub fn stats() -> (u64, u64, u16, usize) {
    (SENT.load(Ordering::Relaxed), RECEIVED.load(Ordering::Relaxed), ids().1, 0)
}

pub fn kind_name() -> &'static str {
    match KIND.load(Ordering::Relaxed) {
        1 => "Ethernet USB (CDC-ECM)",
        2 => "Ethernet USB (CDC-NCM)",
        3 => "Móvil o módem USB (RNDIS)",
        4 => "Ethernet USB (ASIX)",
        _ => "Ethernet USB",
    }
}

pub fn send_frame(data: &[u8]) -> bool {
    let t0 = timer::uptime_ms();
    loop {
        let r = super::with_wait(|st| {
            super::dispatch(st);
            let Some(n) = st.nic.as_mut() else { return Some(false) };
            n.send(&mut st.hcs[n.hc], data).then_some(true)
        });
        match r {
            Some(Some(sent)) => return sent,
            None => return false,
            // Every buffer is on its way.
            Some(None) if timer::uptime_ms() > t0 + 50 => return false,
            _ => core::hint::spin_loop(),
        }
    }
}

pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut f = RX.lock().pop_front();
    if f.is_none() {
        super::with(super::dispatch);
        f = RX.lock().pop_front();
    }
    let f = f?;
    let n = f.len().min(out.len());
    out[..n].copy_from_slice(&f[..n]);
    Some(n)
}

/// Checks of what does not need hardware (`ORBYT_HW_SELFTEST` builds): each protocol's
/// packing against its unpacking, and descriptors as real devices send them.
pub fn self_test() -> bool {
    let frame: Vec<u8> = (0..100u8).collect();
    let packs = [Kind::Ecm, Kind::Ncm, Kind::Rndis].into_iter().all(|k| {
        let mut b = [0u8; TX_SIZE];
        let n = pack(k, 7, 64, &frame, &mut b);
        let mut seen = 0;
        unpack(k, &b[..n], |f| seen += (f == &frame[..]) as u32);
        seen == 1
    });
    // Android phone: communications interface E0/01/03 and data interface 0A.
    let phone: [u8; 9 + 9 + 7 + 9 + 7 + 7] = [
        9, 2, 48, 0, 2, 1, 0, 0x80, 250, 9, 4, 0, 0, 1, 0xE0, 1, 3, 0, 7, 5, 0x82, 3, 8, 0, 9, 9, 4, 1, 0, 2, 0x0A, 0, 0, 0,
        7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x01, 2, 0, 2, 0,
    ];
    let p = parse(&phone);
    packs
        && asix::self_test()
        && p.is_some_and(|p| p.kind == Kind::Rndis && p.ep_in == (0x81, 512) && p.ep_out == (1, 512) && p.data == (1, 0))
        && mac_from("0050B6123456") == Some([0, 0x50, 0xB6, 0x12, 0x34, 0x56])
}

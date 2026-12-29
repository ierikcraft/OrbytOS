//! Bluetooth radios on USB (the ones inside laptops too): moves packets between the radio and `bt`.
//!
//! Commands go by the control endpoint, events come by an interrupt one, and data uses a bulk pair.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::xhci::{DmaBuf, Event, UsbDevice, Xhci};
use crate::memory::SpinLock;

const TX_SIZE: usize = 1100;
const RX_MAX: usize = 512;

pub(crate) enum Packet {
    Event(Vec<u8>),
    Data(Vec<u8>),
}

static RX: SpinLock<VecDeque<Packet>> = SpinLock::new(VecDeque::new());
static PRESENT: AtomicBool = AtomicBool::new(false);
/// Grows with every radio plugged in or out.
static TURN: AtomicU32 = AtomicU32::new(0);
/// Intel's loader sends its events by the data endpoint, and takes its orders there.
static LOADER: AtomicBool = AtomicBool::new(false);

pub struct BtIf {
    iface: u8,
    int: (u8, u16, u8),
    bulk_in: (u8, u16),
    bulk_out: (u8, u16),
}

pub fn parse(dev: &UsbDevice) -> Option<BtIf> {
    let whole = dev.dev_desc[4..7] == [0xE0, 1, 1];
    let (mut iface, mut int, mut bulk_in, mut bulk_out) = (None, None, None, None);
    for d in super::descriptors(&dev.config) {
        match d[1] {
            4 if d.len() >= 9 => {
                if bulk_out.is_some() {
                    break;
                }
                let ours = d[3] == 0 && (d[5..8] == [0xE0, 1, 1] || (whole && d[2] == 0 && d[5] == 0xFF));
                iface = ours.then_some(d[2]);
            }
            5 if d.len() >= 7 && iface.is_some() => {
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                match (d[3] & 3, d[2] & 0x80 != 0) {
                    (3, true) => int = Some((d[2], mps, d[6])),
                    (2, true) => bulk_in = Some((d[2], mps)),
                    (2, false) => bulk_out = Some((d[2], mps)),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Some(BtIf { iface: iface?, int: int?, bulk_in: bulk_in?, bulk_out: bulk_out? })
}

/// One direction in: buffers as they are filled, and the packet being put together.
struct In {
    dci: u8,
    mps: usize,
    bufs: VecDeque<(DmaBuf, u64)>,
    part: Vec<u8>,
}

pub struct Radio {
    pub hc: usize,
    pub dev: UsbDevice,
    int: In,
    bulk: In,
    dci_out: u8,
    tx: Vec<(DmaBuf, u64)>,
    errors: u8,
}

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice, b: BtIf) -> Result<Radio, (UsbDevice, &'static str)> {
    let cfg = dev.config.get(5).copied().unwrap_or(1);
    let _ = b.iface;
    let mut prepare = |dev: &mut UsbDevice| -> Result<(u8, u8, u8), &'static str> {
        hc.control_out(dev, 0x00, 0x09, cfg as u16, 0, &[])?;
        let i = super::hid::xhci_interval(dev.speed, b.int.2);
        let int = hc.add_endpoint(dev, b.int.0, 7, b.int.1, 0, i, b.int.1 as u32, 32)?;
        let bulk = hc.add_endpoint(dev, b.bulk_in.0, 6, b.bulk_in.1, 0, 0, 0, 64)?;
        let out = hc.add_endpoint(dev, b.bulk_out.0, 2, b.bulk_out.1, 0, 0, 0, 64)?;
        Ok((int, bulk, out))
    };
    let (int, bulk, dci_out) = match prepare(&mut dev) {
        Ok(d) => d,
        Err(e) => return Err((dev, e)),
    };
    let new = |dci, mps: u16| In { dci, mps: mps.clamp(8, 1024) as usize, bufs: VecDeque::new(), part: Vec::new() };
    let tx = (0..8).filter_map(|_| DmaBuf::new(TX_SIZE, 2048)).map(|b| (b, 0)).collect();
    let mut r = Radio { hc: h, dev, int: new(int, b.int.1), bulk: new(bulk, b.bulk_in.1), dci_out, tx, errors: 0 };
    // A transfer for each USB packet: a message that fills its last one says nothing else.
    for (n, event) in [(8, true), (24, false)] {
        for _ in 0..n {
            if let Some(b) = DmaBuf::new(1024, 1024) {
                r.give(hc, event, b);
            }
        }
    }
    RX.lock().clear();
    LOADER.store(false, Ordering::Relaxed);
    PRESENT.store(true, Ordering::Release);
    TURN.fetch_add(1, Ordering::AcqRel);
    Ok(r)
}

impl Radio {
    fn give(&mut self, hc: &mut Xhci, event: bool, b: DmaBuf) {
        let i = if event { &mut self.int } else { &mut self.bulk };
        let p = b.phys();
        let (x, y) = Xhci::trb_normal(i.mps as u32);
        if let Some(r) = self.dev.rings[i.dci as usize].as_mut() {
            let trb = r.push(p as u32, (p >> 32) as u32, x, y);
            i.bufs.push_back((b, trb));
            hc.ring_doorbell(self.dev.slot, i.dci);
        }
    }

    pub fn owns(&self, slot: u8, ep: u8) -> bool {
        self.dev.slot == slot && [self.int.dci, self.bulk.dci, self.dci_out].contains(&ep)
    }

    pub fn on_event(&mut self, hc: &mut Xhci, e: &Event) {
        let ok = e.code() == 1 || e.code() == 13;
        if ok {
            self.errors = 0;
        } else {
            self.errors = self.errors.saturating_add(1);
            if self.errors > 5 {
                return; // unplugged, most likely
            }
            hc.recover_endpoint(&mut self.dev, e.ep());
        }
        if e.ep() == self.dci_out {
            for t in self.tx.iter_mut() {
                if t.1 == e.ptr || !ok {
                    t.1 = 0;
                }
            }
            return;
        }
        let event = e.ep() == self.int.dci;
        let i = if event { &mut self.int } else { &mut self.bulk };
        if !ok {
            i.part.clear();
            for (b, _) in core::mem::take(&mut i.bufs) {
                self.give(hc, event, b);
            }
            return;
        }
        if !i.bufs.iter().any(|b| b.1 == e.ptr) {
            return;
        }
        while let Some((b, trb)) = if event { self.int.bufs.pop_front() } else { self.bulk.bufs.pop_front() } {
            let hit = trb == e.ptr;
            if hit {
                let i = if event { &mut self.int } else { &mut self.bulk };
                let n = i.mps.saturating_sub(e.residual() as usize);
                i.part.extend_from_slice(b.slice(0, n));
                i.sort(event || LOADER.load(Ordering::Relaxed));
            }
            self.give(hc, event, b);
            if hit {
                break;
            }
        }
    }

    fn send_data(&mut self, hc: &mut Xhci, data: &[u8]) -> bool {
        let Some(t) = self.tx.iter_mut().find(|t| t.1 == 0) else { return false };
        let Some(r) = self.dev.rings[self.dci_out as usize].as_mut() else { return false };
        t.0.slice_mut(0, data.len()).copy_from_slice(data);
        let p = t.0.phys();
        let (x, y) = Xhci::trb_normal(data.len() as u32);
        t.1 = r.push(p as u32, (p >> 32) as u32, x, y);
        hc.ring_doorbell(self.dev.slot, self.dci_out);
        true
    }
}

impl In {
    /// Takes out the complete packets.
    fn sort(&mut self, event: bool) {
        loop {
            let p = &self.part;
            let n = match event {
                true if p.len() >= 2 => 2 + p[1] as usize,
                false if p.len() >= 4 => 4 + u16::from_le_bytes([p[2], p[3]]) as usize,
                _ => return,
            };
            if n > 4096 {
                self.part.clear();
                return;
            }
            if self.part.len() < n {
                return;
            }
            let rest = self.part.split_off(n);
            let whole = core::mem::replace(&mut self.part, rest);
            let mut q = RX.lock();
            if q.len() < RX_MAX {
                q.push_back(if event { Packet::Event(whole) } else { Packet::Data(whole) });
            }
        }
    }
}

pub(super) fn gone() {
    PRESENT.store(false, Ordering::Release);
    TURN.fetch_add(1, Ordering::AcqRel);
    RX.lock().clear();
}

pub(crate) fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}

pub(crate) fn turn() -> u32 {
    TURN.load(Ordering::Acquire)
}

pub(crate) fn set_loader(on: bool) {
    LOADER.store(on, Ordering::Relaxed);
}

/// (vendor, product)
pub(crate) fn ids() -> Option<(u16, u16)> {
    super::with_wait(|st| st.bt.as_ref().map(|r| (r.dev.vendor(), r.dev.product()))).flatten()
}

pub(crate) fn command(c: &[u8]) -> bool {
    super::with_wait(|st| {
        let Some(r) = st.bt.as_mut() else { return false };
        st.hcs[r.hc].control_out(&mut r.dev, 0x20, 0, 0, 0, c).is_ok()
    })
    .unwrap_or(false)
}

/// Requests of the maker, by the control endpoint.
pub(crate) fn control_in(kind: u8, req: u8, value: u16, index: u16, buf: &mut [u8]) -> Option<usize> {
    super::with_wait(|st| {
        let r = st.bt.as_mut()?;
        st.hcs[r.hc].control_in(&mut r.dev, kind, req, value, index, buf).ok()
    })
    .flatten()
}

pub(crate) fn control_out(kind: u8, req: u8, value: u16, index: u16, data: &[u8]) -> bool {
    super::with_wait(|st| {
        let Some(r) = st.bt.as_mut() else { return false };
        st.hcs[r.hc].control_out(&mut r.dev, kind, req, value, index, data).is_ok()
    })
    .unwrap_or(false)
}

pub(crate) fn data(d: &[u8]) -> bool {
    if d.len() > TX_SIZE {
        return false;
    }
    let t0 = crate::timer::uptime_ms();
    loop {
        let r = super::with_wait(|st| {
            super::dispatch(st);
            let Some(r) = st.bt.as_mut() else { return Some(false) };
            r.send_data(&mut st.hcs[r.hc], d).then_some(true)
        });
        match r {
            Some(Some(sent)) => return sent,
            None => return false,
            Some(None) if crate::timer::uptime_ms() > t0 + 500 => return false,
            _ => crate::thread::yield_now(),
        }
    }
}

pub(crate) fn receive() -> Option<Packet> {
    if let Some(p) = RX.lock().pop_front() {
        return Some(p);
    }
    super::with(super::dispatch);
    RX.lock().pop_front()
}

//! USB 2.0 and 1.1 controllers: EHCI, OHCI and UHCI, in PCs up to about 2014.
//!
//! The rest of the USB code talks to xHCI: commands, rings of transfer blocks (TRB) and
//! events. This module understands that same language and carries it out on the old hardware,
//! so hubs, keyboards, disks and network adapters need nothing of their own for it.
//!
//! Each endpoint has a queue in the controller's schedule. One TRB at a time is cut into
//! transfer descriptors and put in that queue; `next_event` looks at how they did. There is
//! no isochronous transfer (USB 1.1/2.0 cameras and speakers).

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::xhci::{self, DmaBuf, Event};
use crate::io::{inw, outb, outl, outw};
use crate::pci::{self, PciDevice};
use crate::{serial_println, timer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Uhci,
    Ohci,
    Ehci,
}

const OUT: u8 = 0;
const IN: u8 = 1;
const SETUP: u8 = 2;

/// Transfer descriptors of each endpoint. One is always empty: the end of the queue.
const TDS: usize = 64;
/// Layout of an endpoint's memory: queue head, set-up packet, descriptors.
const O_SETUP: usize = 0x60;
const O_TD: usize = 0x100;

struct Xfer {
    trb: u64,
    ctl: u32,
    pid: u8,
    buf: u64,
    len: u32,
    done: u32,
    /// Descriptors being worked on: the first, and the bytes of each.
    first: usize,
    lens: Vec<u32>,
}

struct Ep {
    slot: u8,
    dci: u8,
    /// 0 control, 2 bulk, 3 interrupt.
    ty: u8,
    addr: u8,
    mps: u32,
    speed: u8,
    /// USB 2 hub that translates for a slower device: (its address, port).
    tt: (u8, u8),
    /// Asked for every 2^level ms.
    level: usize,
    deq: u64,
    cycle: u32,
    toggle: u32,
    halted: bool,
    hw: DmaBuf,
    /// The empty descriptor at the end.
    tail: usize,
    xfer: Option<Xfer>,
}

struct Slot {
    port: u8,
    speed: u8,
    tt: (u8, u8),
    out_ctx: u64,
}

pub struct Old {
    kind: Kind,
    /// Operational registers: memory address, or I/O port in UHCI.
    op: usize,
    pub ports: u8,
    slots: Vec<Option<Slot>>,
    eps: Vec<Ep>,
    events: VecDeque<Event>,
    /// Frame list (HCCA in OHCI).
    _frames: DmaBuf,
    /// Fixed queues the others hang from: [0] bulk and control, [1 + n] every 2^n ms, and in
    /// OHCI [7] control.
    heads: DmaBuf,
}

const HEAD: usize = 128;

fn rd(a: u64) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn wr(a: u64, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}

fn wait(ms: u64) {
    let t = timer::uptime_ms();
    while timer::uptime_ms() < t + ms {
        core::hint::spin_loop();
    }
}

fn until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let t = timer::uptime_ms();
    while !f() {
        if timer::uptime_ms() > t + ms {
            return f();
        }
        core::hint::spin_loop();
    }
    true
}

/// USB 2.0 controllers first: they hand their slow devices to the others.
pub fn find_all() -> Vec<PciDevice> {
    let mut v: Vec<PciDevice> = pci::devices()
        .into_iter()
        .filter(|d| d.class_code == 0x0C && d.subclass == 0x03 && matches!(d.prog_if, 0x00 | 0x10 | 0x20))
        .collect();
    v.sort_by_key(|d| core::cmp::Reverse(d.prog_if));
    v
}

impl Old {
    pub fn init(d: &PciDevice) -> Result<Old, &'static str> {
        let kind = match d.prog_if {
            0x20 => Kind::Ehci,
            0x10 => Kind::Ohci,
            _ => Kind::Uhci,
        };
        let base = if kind == Kind::Uhci {
            pci::power_d0(d);
            let bar = unsafe { pci::read_config(d.bus, d.slot, d.func, 0x20) };
            if bar & 1 == 0 || bar & 0xFFE0 == 0 {
                return Err("sin registros");
            }
            unsafe {
                let cmd = pci::read_config(d.bus, d.slot, d.func, 4) & 0xFFFF;
                pci::write_config(d.bus, d.slot, d.func, 4, cmd | 5);
            }
            (bar & 0xFFE0) as usize
        } else {
            pci::open(d, 0, 0x1000).ok_or("sin registros")? as usize
        };
        let mut o = Old {
            kind,
            op: base,
            ports: 0,
            slots: (0..64).map(|_| None).collect(),
            eps: Vec::new(),
            events: VecDeque::new(),
            _frames: DmaBuf::new(4096, 4096).ok_or("sin memoria")?,
            heads: DmaBuf::new(HEAD * 8, 4096).ok_or("sin memoria")?,
        };
        o.schedule();
        match kind {
            Kind::Ehci => o.init_ehci(d)?,
            Kind::Ohci => o.init_ohci()?,
            Kind::Uhci => o.init_uhci(d)?,
        }
        serial_println!(
            "[USB] {:?} {:02x}:{:02x}.{} [{:04x}:{:04x}]: {} puertos",
            kind, d.bus, d.slot, d.func, d.vendor_id, d.device_id, o.ports
        );
        Ok(o)
    }

    fn head(&self, i: usize) -> u64 {
        self.heads.phys() + (i * HEAD) as u64
    }

    /// Link to a queue as the schedule writes it.
    fn link(&self, q: u64) -> u32 {
        q as u32 | if self.kind == Kind::Ohci { 0 } else { 2 }
    }

    /// Where a queue keeps the link to the next one.
    fn next_at(&self, q: u64) -> u64 {
        q + if self.kind == Kind::Ohci { 12 } else { 0 }
    }

    /// The empty schedule: frame i starts at the queue for its period and goes on through all
    /// the more frequent ones.
    fn schedule(&mut self) {
        let end = if self.kind == Kind::Ohci { 0 } else { 1 };
        for i in 0..8 {
            let h = self.head(i);
            match self.kind {
                Kind::Ehci => {
                    wr(h + 4, 2 << 12 | 64 << 16 | ((i == 0) as u32) << 15);
                    wr(h + 8, 1 << 30 | (i != 0) as u32);
                    wr(h + 16, 1);
                    wr(h + 20, 1);
                    wr(h + 24, 0x40); // never runs
                }
                Kind::Ohci => wr(h, 1 << 14), // "skip"
                Kind::Uhci => wr(h + 4, 1),
            }
            let next = match (i, self.kind) {
                (0, Kind::Ehci) => self.link(h),
                (0 | 7, _) => end,
                (1, Kind::Uhci) => self.link(self.head(0)),
                (1, _) => end,
                _ => self.link(self.head(i - 1)),
            };
            wr(self.next_at(h), next);
        }
        let n = if self.kind == Kind::Ohci { 32 } else { 1024 };
        for i in 0..n {
            let level = (i as u32 | 32).trailing_zeros() as usize;
            self._frames.w32(i * 4, self.link(self.head(1 + level)));
        }
    }

    // ---- registers ----

    fn r(&self, off: usize) -> u32 {
        rd((self.op + off) as u64)
    }
    fn w(&self, off: usize, v: u32) {
        wr((self.op + off) as u64, v)
    }
    fn uport(&self, p: u8) -> u16 {
        (self.op + 0x10 + 2 * (p as usize - 1)) as u16
    }

    fn init_ehci(&mut self, d: &PciDevice) -> Result<(), &'static str> {
        let base = self.op;
        let (hcs, hcc) = (self.r(4), self.r(8));
        self.op = base + (self.r(0) & 0xFF) as usize;
        // The BIOS uses it for keyboards: ask for it.
        let mut cap = (hcc >> 8) as u8;
        for _ in 0..8 {
            if cap < 0x40 {
                break;
            }
            let get = |o| unsafe { pci::read_config(d.bus, d.slot, d.func, o) };
            let put = |o, v| unsafe { pci::write_config(d.bus, d.slot, d.func, o, v) };
            let v = get(cap);
            if v & 0xFF == 1 {
                put(cap, v | 1 << 24);
                if !until(1000, || get(cap) & 1 << 16 == 0) {
                    put(cap, 1 << 24);
                }
                put(cap + 4, 0xE000_0000);
            }
            cap = (v >> 8) as u8;
        }
        self.w(0, self.r(0) & !1);
        until(50, || self.r(4) & 1 << 12 != 0);
        self.w(0, 2);
        if !until(500, || self.r(0) & 2 == 0) {
            return Err("el reset no termina");
        }
        if hcc & 1 != 0 {
            self.w(0x10, 0);
        }
        self.w(8, 0);
        self.w(0x14, self._frames.phys() as u32);
        self.w(0x18, self.head(0) as u32);
        self.w(0, 8 << 16 | 0x31);
        if !until(100, || self.r(4) & 1 << 12 == 0) {
            return Err("no arranca");
        }
        self.w(0x40, 1);
        self.ports = (hcs & 0xF) as u8;
        for p in 1..=self.ports {
            let a = 0x40 + 4 * p as usize;
            self.w(a, self.r(a) & !0x2A | 1 << 12);
        }
        wait(120);
        Ok(())
    }

    fn init_ohci(&mut self) -> Result<(), &'static str> {
        if self.r(4) & 1 << 8 != 0 {
            self.w(8, 1 << 3);
            until(1000, || self.r(4) & 1 << 8 == 0);
        }
        self.w(0x14, u32::MAX);
        let fi = match self.r(0x34) & 0x3FFF {
            0 => 0x2EDF,
            v => v,
        };
        self.w(4, 0);
        wait(50);
        self.w(8, 1);
        if !until(50, || self.r(8) & 1 == 0) {
            return Err("el reset no termina");
        }
        // Within 2 ms it has to be told to run, or it goes to sleep.
        self.w(0x18, self._frames.phys() as u32);
        self.w(0x20, self.head(7) as u32);
        self.w(0x28, self.head(0) as u32);
        self.w(0x34, (self.r(0x34) ^ 1 << 31) & 1 << 31 | ((fi - 210) * 6 / 7) << 16 | fi);
        self.w(0x40, fi * 9 / 10);
        self.w(4, 0x3 | 1 << 2 | 1 << 4 | 1 << 5 | 2 << 6);
        self.w(0x50, 1 << 16);
        let a = self.r(0x48);
        self.ports = (a & 0xFF).min(15) as u8;
        for p in 1..=self.ports {
            self.w(0x50 + 4 * p as usize, 1 << 8);
        }
        wait(((a >> 24) as u64 * 2).clamp(100, 510));
        Ok(())
    }

    fn init_uhci(&mut self, d: &PciDevice) -> Result<(), &'static str> {
        unsafe {
            // No more keyboard emulation by the BIOS.
            pci::write_config(d.bus, d.slot, d.func, 0xC0, 0x8F00);
            let io = self.op as u16;
            outw(io, 4); // global reset
            wait(12);
            outw(io, 0);
            wait(4);
            outw(io, 2);
            if !until(50, || inw(io) & 2 == 0) {
                return Err("el reset no termina");
            }
            outw(io + 4, 0);
            outw(io + 6, 0);
            outl(io + 8, self._frames.phys() as u32);
            outb(io + 0xC, 0x40);
            outw(io, 0xC1);
        }
        // Bit 7 of a port register always reads as one.
        while self.ports < 8 && unsafe { inw(self.uport(self.ports + 1)) } != 0xFFFF && unsafe { inw(self.uport(self.ports + 1)) } & 0x80 != 0 {
            self.ports += 1;
        }
        wait(110);
        Ok(())
    }

    // ---- root ports ----

    pub fn connected(&self, p: u8) -> bool {
        match self.kind {
            Kind::Ehci => self.r(0x40 + 4 * p as usize) & (1 | 1 << 13) == 1,
            Kind::Ohci => self.r(0x50 + 4 * p as usize) & 1 != 0,
            Kind::Uhci => unsafe { inw(self.uport(p)) & 1 != 0 },
        }
    }

    /// Acknowledges the changes of a port; true if something was plugged in or out.
    pub fn take_change(&self, p: u8) -> bool {
        match self.kind {
            Kind::Ehci => {
                let a = 0x40 + 4 * p as usize;
                let v = self.r(a);
                if v & 0x2A != 0 {
                    self.w(a, v);
                }
                v & 2 != 0
            }
            Kind::Ohci => {
                let a = 0x50 + 4 * p as usize;
                let v = self.r(a);
                if v & 0x1F << 16 != 0 {
                    self.w(a, v & 0x1F << 16);
                }
                v & 1 << 16 != 0
            }
            Kind::Uhci => unsafe {
                let v = inw(self.uport(p));
                if v & 0xA != 0 {
                    outw(self.uport(p), v);
                }
                v & 2 != 0
            },
        }
    }

    /// Resets a port. Returns the speed of the device on it (1 full, 2 low, 3 high).
    pub fn reset(&mut self, p: u8) -> Result<u8, &'static str> {
        if !self.connected(p) {
            return Err("puerto sin dispositivo");
        }
        let speed = match self.kind {
            Kind::Ehci => {
                let a = 0x40 + 4 * p as usize;
                let v = self.r(a) & !0x2A;
                let slow = v >> 10 & 3 == 1;
                if !slow {
                    self.w(a, v & !4 | 1 << 8);
                    wait(50);
                    self.w(a, self.r(a) & !(0x2A | 1 << 8));
                    until(10, || self.r(a) & 1 << 8 == 0);
                    wait(4);
                }
                if self.r(a) & 4 == 0 {
                    // Not a USB 2.0 device: its place is the USB 1.1 controller next to this one.
                    self.w(a, self.r(a) & !0x2A | 1 << 13);
                    wait(120);
                    return Err("pasa al controlador USB 1.1");
                }
                3
            }
            Kind::Ohci => {
                let a = 0x50 + 4 * p as usize;
                self.w(a, 1 << 4);
                if !until(500, || self.r(a) & 1 << 20 != 0) {
                    return Err("el reset del puerto no termina");
                }
                self.w(a, 1 << 20);
                if self.r(a) & 2 == 0 {
                    self.w(a, 2);
                    wait(4);
                }
                1 + (self.r(a) >> 9 & 1) as u8
            }
            Kind::Uhci => unsafe {
                let a = self.uport(p);
                outw(a, 1 << 9);
                wait(50);
                outw(a, 0);
                wait(1);
                for _ in 0..10 {
                    outw(a, 4 | 0xA);
                    wait(4);
                    if inw(a) & 4 != 0 {
                        break;
                    }
                }
                if inw(a) & 4 == 0 {
                    return Err("el puerto no se habilita");
                }
                1 + (inw(a) >> 8 & 1) as u8
            },
        };
        wait(20);
        Ok(speed)
    }

    // ---- commands, as xHCI has them ----

    pub fn command(&mut self, ptr: u64, dw3: u32) -> Result<Event, &'static str> {
        let (ty, slot, dci) = (dw3 >> 10 & 0x3F, (dw3 >> 24) as u8, (dw3 >> 16 & 0x1F) as u8);
        let at = |eps: &Vec<Ep>| eps.iter().position(|e| e.slot == slot && e.dci == dci).ok_or("endpoint desconocido");
        let mut answer = slot;
        match ty {
            xhci::TRB_ENABLE_SLOT => {
                let i = (1..self.slots.len()).find(|&i| self.slots[i].is_none()).ok_or("demasiados dispositivos")?;
                self.slots[i] = Some(Slot { port: 0, speed: 1, tt: (0, 0), out_ctx: 0 });
                answer = i as u8;
            }
            xhci::TRB_DISABLE_SLOT => {
                while let Some(i) = self.eps.iter().position(|e| e.slot == slot) {
                    self.remove(i);
                }
                if let Some(s) = self.slots.get_mut(slot as usize) {
                    *s = None;
                }
            }
            xhci::TRB_ADDRESS_DEVICE => self.address(slot, ptr)?,
            xhci::TRB_CONFIGURE_EP => {
                let (drop, add) = (rd(ptr), rd(ptr + 4));
                for i in 1..32u8 {
                    if drop & 1 << i != 0 {
                        if let Some(e) = self.eps.iter().position(|e| e.slot == slot && e.dci == i) {
                            self.remove(e);
                        }
                    }
                }
                let out = self.slots.get(slot as usize).and_then(|s| s.as_ref()).ok_or("sin dispositivo")?.out_ctx;
                if add & 1 != 0 {
                    for w in 0..3 {
                        wr(out + 4 * w, rd(ptr + 32 + 4 * w));
                    }
                }
                for i in 2..32u8 {
                    if add & 1 << i != 0 {
                        self.add(slot, i, slot, ptr + 32 * (i as u64 + 1))?;
                        for w in 0..5 {
                            wr(out + 32 * i as u64 + 4 * w, rd(ptr + 32 * (i as u64 + 1) + 4 * w));
                        }
                    }
                }
            }
            xhci::TRB_EVALUATE_CTX => {
                if let Some(i) = self.eps.iter().position(|e| e.slot == slot && e.dci == 1) {
                    self.eps[i].mps = rd(ptr + 64 + 4) >> 16;
                    self.describe(i);
                }
            }
            xhci::TRB_RESET_EP => {
                let i = at(&self.eps)?;
                if !self.eps[i].halted {
                    return Err("no estaba parado");
                }
                self.eps[i].halted = false;
                self.eps[i].toggle = 0;
            }
            xhci::TRB_STOP_EP => {
                let i = at(&self.eps)?;
                self.cancel(i);
            }
            xhci::TRB_SET_TR_DEQ => {
                let i = at(&self.eps)?;
                self.cancel(i);
                (self.eps[i].deq, self.eps[i].cycle) = (ptr & !0xF, ptr as u32 & 1);
            }
            _ => {}
        }
        Ok(Event { kind: xhci::EVT_CMD_COMPLETE, ptr: 0, status: 1 << 24, control: (answer as u32) << 24 })
    }

    /// The device output context of a slot, as `xhci` allocated it.
    pub fn set_context(&mut self, slot: u8, out: u64) {
        if let Some(Some(s)) = self.slots.get_mut(slot as usize) {
            s.out_ctx = out;
        }
    }

    fn address(&mut self, slot: u8, ptr: u64) -> Result<(), &'static str> {
        let (d0, d1, d2) = (rd(ptr + 32), rd(ptr + 36), rd(ptr + 40));
        let s = self.slots.get_mut(slot as usize).and_then(|s| s.as_mut()).ok_or("sin dispositivo")?;
        s.port = (d1 >> 16) as u8;
        s.speed = (d0 >> 20 & 0xF) as u8;
        s.tt = (d2 as u8, (d2 >> 8) as u8);
        for w in 0..3 {
            wr(s.out_ctx + 4 * w, rd(ptr + 32 + 4 * w));
        }
        self.add(slot, 1, 0, ptr + 64)?;
        let i = self.eps.len() - 1;
        // SET_ADDRESS, by hand: the slot number is as good an address as any.
        let mut setup = [0u8; 8];
        setup[1] = 5;
        setup[2] = slot;
        self.eps[i].hw.slice_mut(O_SETUP, 8).copy_from_slice(&setup);
        let buf = self.eps[i].hw.phys() + O_SETUP as u64;
        let r = self.now(i, SETUP, buf, 8).and_then(|_| {
            self.eps[i].toggle = 1;
            self.now(i, IN, 0, 0)
        });
        if let Err(e) = r {
            self.remove(i);
            return Err(e);
        }
        wait(4);
        self.eps[i].addr = slot;
        self.describe(i);
        Ok(())
    }

    /// Runs one transfer to its end.
    fn now(&mut self, i: usize, pid: u8, buf: u64, len: u32) -> Result<(), &'static str> {
        self.eps[i].xfer = Some(Xfer { trb: 0, ctl: 0, pid, buf, len, done: 0, first: 0, lens: Vec::new() });
        self.launch(i);
        let t = timer::uptime_ms();
        loop {
            match self.check(i) {
                Some(Ok(_)) => {
                    self.eps[i].xfer = None;
                    return Ok(());
                }
                Some(Err(_)) => return Err("el dispositivo no acepta su dirección"),
                None if timer::uptime_ms() > t + 500 => {
                    self.cancel(i);
                    return Err("el dispositivo no responde");
                }
                None => core::hint::spin_loop(),
            }
        }
    }

    // ---- endpoints ----

    fn add(&mut self, slot: u8, dci: u8, addr: u8, ctx: u64) -> Result<(), &'static str> {
        let s = self.slots[slot as usize].as_ref().ok_or("sin dispositivo")?;
        let (d0, d1) = (rd(ctx), rd(ctx + 4));
        let ty = (d1 >> 3 & 3) as u8;
        if ty == 1 {
            return Err("los controladores USB 2.0 y 1.1 aún no admiten vídeo ni sonido");
        }
        let hw = DmaBuf::new(O_TD + TDS * 64, 8192).ok_or("sin memoria")?;
        let deq = rd(ctx + 8) as u64 | (rd(ctx + 12) as u64) << 32;
        let mut e = Ep {
            slot,
            dci,
            ty,
            addr,
            mps: (d1 >> 16).max(1),
            speed: s.speed,
            tt: (0, 0),
            level: ((d0 >> 16 & 0xFF) as usize).saturating_sub(3).min(5),
            deq: deq & !0xF,
            cycle: deq as u32 & 1,
            toggle: 0,
            halted: false,
            hw,
            tail: 0,
            xfer: None,
        };
        if self.kind == Kind::Ehci && s.speed != 3 {
            e.tt = s.tt;
        }
        self.eps.push(e);
        let i = self.eps.len() - 1;
        self.empty_td(i, 0);
        self.describe(i);
        self.rest(i);
        self.enlist(i);
        Ok(())
    }

    fn remove(&mut self, i: usize) {
        self.delist(i);
        self.eps.remove(i);
    }

    /// The fixed queue an endpoint hangs from.
    fn parent(&self, i: usize) -> u64 {
        let e = &self.eps[i];
        self.head(match e.ty {
            3 => 1 + e.level,
            0 if self.kind == Kind::Ohci => 7,
            _ => 0,
        })
    }

    fn enlist(&mut self, i: usize) {
        let (h, q) = (self.next_at(self.parent(i)), self.eps[i].hw.phys());
        wr(self.next_at(q), rd(h));
        fence(Ordering::SeqCst);
        wr(h, self.link(q));
    }

    /// Takes a queue out and waits until the controller has forgotten it.
    fn delist(&mut self, i: usize) {
        let q = self.eps[i].hw.phys();
        let mut at = self.next_at(self.parent(i));
        for _ in 0..256 {
            let n = rd(at);
            if n & !0xF == q as u32 {
                wr(at, rd(self.next_at(q)));
                break;
            }
            if n & !0xF == 0 {
                break;
            }
            at = self.next_at((n & !0xF) as u64);
        }
        fence(Ordering::SeqCst);
        if self.kind == Kind::Ehci && self.eps[i].ty != 3 {
            self.w(4, 1 << 5);
            self.w(0, self.r(0) | 1 << 6);
            until(20, || self.r(4) & 1 << 5 != 0);
            self.w(4, 1 << 5);
        } else {
            wait(3);
            if self.kind == Kind::Ohci {
                // It may hold on to a queue it was in the middle of.
                for cur in [0x24, 0x2C] {
                    if self.r(cur) & !0xF == q as u32 {
                        self.w(cur, 0);
                    }
                }
            }
        }
    }

    fn td(&self, i: usize, n: usize) -> u64 {
        self.eps[i].hw.phys() + (O_TD + n % TDS * 64) as u64
    }

    /// Makes descriptor `n` the end of the queue.
    fn empty_td(&self, i: usize, n: usize) {
        let t = self.td(i, n);
        match self.kind {
            Kind::Ehci => {
                wr(t + 8, 0);
                wr(t, 1);
                wr(t + 4, 1);
            }
            Kind::Ohci => (0..4).for_each(|w| wr(t + 4 * w, 0)),
            Kind::Uhci => {
                wr(t + 4, 0);
                wr(t, 1);
            }
        }
    }

    /// Tells the controller about the device: address, packet size, speed.
    fn describe(&self, i: usize) {
        let e = &self.eps[i];
        let (q, num) = (e.hw.phys(), (e.dci >> 1) as u32);
        match self.kind {
            Kind::Ehci => {
                let eps = match e.speed {
                    3 => 2,
                    2 => 1,
                    _ => 0,
                };
                let c = (e.ty == 0 && e.speed != 3) as u32;
                // The toggle comes from each descriptor (bit 14).
                wr(q + 4, e.addr as u32 | num << 8 | eps << 12 | 1 << 14 | e.mps << 16 | c << 27);
                let masks = match (e.ty, e.speed) {
                    (3, 3) => 1,
                    (3, _) => 1 | 0x1C << 8,
                    _ => 0,
                };
                wr(q + 8, masks | (e.tt.0 as u32) << 16 | (e.tt.1 as u32) << 23 | 1 << 30);
            }
            Kind::Ohci => wr(q, e.addr as u32 | num << 7 | ((e.speed == 2) as u32) << 13 | e.mps << 16),
            Kind::Uhci => {}
        }
    }

    /// Points a queue at its empty end. Only while the controller leaves it alone.
    fn rest(&mut self, i: usize) {
        let (q, t) = (self.eps[i].hw.phys(), self.td(i, self.eps[i].tail) as u32);
        match self.kind {
            Kind::Ehci => {
                wr(q + 20, 1);
                wr(q + 16, t);
                fence(Ordering::SeqCst);
                wr(q + 24, 0);
            }
            Kind::Ohci => {
                wr(q + 4, t);
                fence(Ordering::SeqCst);
                wr(q + 8, t);
            }
            Kind::Uhci => wr(q + 4, 1),
        }
    }

    /// Gives up what an endpoint is doing.
    fn cancel(&mut self, i: usize) {
        if self.eps[i].xfer.take().is_some() || self.eps[i].halted {
            self.delist(i);
            self.empty_td(i, self.eps[i].tail);
            self.rest(i);
            self.enlist(i);
        }
    }

    /// Queues as much of the current transfer as fits.
    fn launch(&mut self, i: usize) {
        let first = self.eps[i].tail;
        let e = &mut self.eps[i];
        let (mps, mut toggle, low) = (e.mps, e.toggle, e.speed == 2);
        let target = e.addr as u32 | ((e.dci >> 1) as u32) << 7;
        let Some(x) = e.xfer.as_mut() else { return };
        x.first = first;
        x.lens.clear();
        let mut left = x.len - x.done;
        let mut buf = x.buf + x.done as u64;
        let from = buf;
        loop {
            let most = match self.kind {
                Kind::Ehci => 16384,
                Kind::Ohci => 8192 - (buf as u32 & 0xFFF),
                Kind::Uhci => mps,
            };
            let n = if left <= most { left } else { most - most % mps };
            x.lens.push(n);
            left -= n;
            buf += n as u64;
            if left == 0 || x.lens.len() == TDS - 2 {
                break;
            }
        }
        let (pid, lens, count) = (x.pid, core::mem::take(&mut x.lens), 0u32);
        let _ = count;
        let end = (first + lens.len()) % TDS;
        self.empty_td(i, end);
        let end_at = self.td(i, end) as u32;
        let mut go = 0;
        let mut buf = from;
        for (k, &n) in lens.iter().enumerate() {
            let (t, next) = (self.td(i, first + k), self.td(i, first + k + 1) as u32);
            // The descriptor that starts it all is switched on last.
            let hold = k == 0;
            let word;
            match self.kind {
                Kind::Ehci => {
                    let code = [0, 1, 2][pid as usize];
                    word = 0x80 | code << 8 | 3 << 10 | n << 16 | toggle << 31;
                    wr(t + 8, if hold { 0 } else { word });
                    wr(t, next);
                    wr(t + 4, end_at);
                    for p in 0..5u64 {
                        let a = if p == 0 { buf } else { (buf & !0xFFF) + p * 4096 };
                        wr(t + 12 + 4 * p, a as u32);
                        wr(t + 32 + 4 * p, 0);
                    }
                }
                Kind::Ohci => {
                    let code = [1, 2, 0][pid as usize];
                    word = code << 19 | 7 << 21 | (2 | toggle) << 24 | 0xF << 28;
                    wr(t, word);
                    wr(t + 4, if n == 0 { 0 } else { buf as u32 });
                    wr(t + 8, next);
                    wr(t + 12, if n == 0 { 0 } else { buf as u32 + n - 1 });
                }
                Kind::Uhci => {
                    let code = [0xE1, 0x69, 0x2D][pid as usize];
                    word = 1 << 23 | 3 << 27 | (low as u32) << 26 | ((pid == IN) as u32) << 29;
                    wr(t + 4, if hold { 0 } else { word });
                    // Bit 2: go on with the next one in the same frame.
                    wr(t, if k + 1 == lens.len() { 1 } else { next | 4 });
                    wr(t + 8, code | target << 8 | toggle << 19 | (n.wrapping_sub(1) & 0x7FF) << 21);
                    wr(t + 12, buf as u32);
                }
            }
            if hold {
                go = word;
            }
            toggle ^= n.div_ceil(mps).max(1) & 1;
            buf += n as u64;
        }
        fence(Ordering::SeqCst);
        let (q, t) = (self.eps[i].hw.phys(), self.td(i, first));
        match self.kind {
            Kind::Ehci => wr(t + 8, go),
            Kind::Ohci => {
                wr(q + 4, end_at);
                fence(Ordering::SeqCst);
                match self.eps[i].ty {
                    0 => self.w(8, 2),
                    2 => self.w(8, 4),
                    _ => {}
                }
            }
            Kind::Uhci => {
                wr(t + 4, go);
                wr(q + 4, t as u32);
            }
        }
        self.eps[i].tail = end;
        if let Some(x) = self.eps[i].xfer.as_mut() {
            x.lens = lens;
        }
    }

    /// How the current descriptors did: `None` while they run, then whether the data ended
    /// early, or an error code of xHCI.
    fn check(&mut self, i: usize) -> Option<Result<bool, u8>> {
        let e = &self.eps[i];
        let x = e.xfer.as_ref()?;
        let q = e.hw.phys();
        let (mut done, mut toggle) = (0u32, e.toggle);
        let mut result = Ok(false);
        for (k, &n) in x.lens.iter().enumerate() {
            let t = self.td(i, x.first + k);
            let got = match self.kind {
                Kind::Ehci => {
                    let v = rd(t + 8);
                    if v & 0x80 != 0 {
                        return None;
                    }
                    if v & 0x40 != 0 {
                        result = Err(if v & 0x10 != 0 { 3 } else if v & 0x28 != 0 || v >> 10 & 3 == 0 { 4 } else { 6 });
                    }
                    n - (v >> 16 & 0x7FFF).min(n)
                }
                Kind::Ohci => match rd(t) >> 28 {
                    14 | 15 => return None,
                    0 => n,
                    code => {
                        // The queue stops at any error, and "less data" counts as one.
                        if rd(q + 8) & 1 == 0 {
                            return None;
                        }
                        if code != 9 {
                            result = Err(if code == 4 { 6 } else if code == 8 { 3 } else { 4 });
                        }
                        match rd(t + 4) {
                            0 => n,
                            at => n - (rd(t + 12) + 1).wrapping_sub(at).min(n),
                        }
                    }
                },
                Kind::Uhci => {
                    let v = rd(t + 4);
                    if v & 1 << 23 != 0 {
                        return None;
                    }
                    if v & 0x7E << 16 & !(1 << 19) != 0 && v & 1 << 22 != 0 {
                        result = Err(if v & 1 << 20 != 0 { 3 } else if v & 0x26 << 16 != 0 { 4 } else { 6 });
                    }
                    ((v + 1) & 0x7FF).min(n)
                }
            };
            done += got;
            if result.is_err() {
                break;
            }
            // A short packet, even an empty one, is a packet too.
            toggle ^= if got < n { got / e.mps + 1 } else { n.div_ceil(e.mps).max(1) } & 1;
            if got < n {
                result = Ok(true);
                break;
            }
        }
        let stopped = self.kind == Kind::Uhci || (self.kind == Kind::Ohci && rd(q + 8) & 1 != 0) || result.is_err();
        let e = &mut self.eps[i];
        e.toggle = toggle;
        e.halted = result.is_err();
        if let Some(x) = e.xfer.as_mut() {
            x.done += done;
        }
        if stopped {
            self.rest(i);
        }
        Some(result)
    }

    /// Starts the next block of the endpoint's ring, if it is free and there is one.
    fn advance(&mut self, i: usize) {
        let e = &mut self.eps[i];
        if e.halted || e.xfer.is_some() {
            return;
        }
        for _ in 0..2 {
            let t = e.deq;
            let ctl = rd(t + 12);
            if ctl & 1 != e.cycle {
                return;
            }
            fence(Ordering::SeqCst);
            let ptr = rd(t) as u64 | (rd(t + 4) as u64) << 32;
            let ty = ctl >> 10 & 0x3F;
            if ty == xhci::TRB_LINK {
                e.deq = ptr & !0xF;
                e.cycle ^= ctl >> 1 & 1;
                continue;
            }
            e.deq = t + 16;
            let mut x = Xfer { trb: t, ctl, pid: OUT, buf: ptr, len: rd(t + 8) & 0x1_FFFF, done: 0, first: 0, lens: Vec::new() };
            let dir = (ctl >> 16 & 1) as u8;
            match ty {
                xhci::TRB_SETUP => {
                    // Its 8 bytes come in the block itself.
                    let b = [rd(t), rd(t + 4)];
                    e.hw.w32(O_SETUP, b[0]);
                    e.hw.w32(O_SETUP + 4, b[1]);
                    (x.pid, x.buf, x.len) = (SETUP, e.hw.phys() + O_SETUP as u64, 8);
                    e.toggle = 0;
                }
                xhci::TRB_DATA => x.pid = dir,
                xhci::TRB_STATUS => {
                    (x.pid, x.len) = (dir, 0);
                    e.toggle = 1;
                }
                _ => x.pid = e.dci & 1,
            }
            e.xfer = Some(x);
            self.launch(i);
            return;
        }
    }

    pub fn doorbell(&mut self, slot: u8, dci: u8) {
        if let Some(i) = self.eps.iter().position(|e| e.slot == slot && e.dci == dci) {
            self.advance(i);
        }
    }

    pub fn next_event(&mut self) -> Option<Event> {
        for i in 0..self.eps.len() {
            let Some(r) = self.check(i) else { continue };
            let e = &mut self.eps[i];
            let Some(x) = e.xfer.take() else { continue };
            if r == Ok(false) && x.done < x.len {
                e.xfer = Some(x);
                self.launch(i);
                continue;
            }
            let short = r == Ok(true);
            // Interrupt on completion, or on short packet.
            if r.is_err() || x.ctl & 1 << 5 != 0 || (short && x.ctl & 1 << 2 != 0) {
                let code = match r {
                    Err(c) => c,
                    Ok(true) => xhci::CC_SHORT_PACKET,
                    Ok(false) => xhci::CC_SUCCESS,
                };
                self.events.push_back(Event {
                    kind: xhci::EVT_TRANSFER,
                    ptr: x.trb,
                    status: (code as u32) << 24 | (x.len - x.done),
                    control: (e.slot as u32) << 24 | (e.dci as u32) << 16,
                });
            }
            self.advance(i);
        }
        self.events.pop_front()
    }
}

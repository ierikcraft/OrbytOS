//! Driver del controlador USB 3 (xHCI) por sondeo, sin interrupciones.
//!
//! Hace lo mínimo para hablar con dispositivos conectados directamente a los
//! puertos raíz: traspaso del BIOS, reset, anillos de comandos/eventos,
//! direccionamiento de dispositivos, transferencias de control y anillos de
//! streaming (isócronos o bulk) que se recargan solos.
//!
//! El kernel usa el mapa identidad de UEFI, así que dirección virtual = física.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use crate::pci::{self, PciDevice};
use crate::serial_println;
use crate::timer;

// ─────────────────────────── Memoria DMA ───────────────────────────

/// Algún controlador solo alcanza los primeros 4 GiB.
static ONLY_32: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Bloque de memoria física contigua, alineada, a cero y al alcance de los controladores.
pub struct DmaBuf {
    ptr: *mut u8,
    layout: Layout,
}

unsafe impl Send for DmaBuf {}

impl DmaBuf {
    pub fn new(size: usize, align: usize) -> Option<Self> {
        let layout = Layout::from_size_align(size.max(16), align.max(16)).ok()?;
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            serial_println!("[USB][ERR] sin memoria DMA ({} B)", size);
            return None;
        }
        if (ptr as u64) + size as u64 > 0x1_0000_0000 && ONLY_32.load(Ordering::Relaxed) {
            serial_println!("[USB][ERR] buffer DMA por encima de 4 GiB");
            unsafe { dealloc(ptr, layout) };
            return None;
        }
        Some(Self { ptr, layout })
    }
    #[inline]
    pub fn phys(&self) -> u64 {
        self.ptr as u64
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.layout.size()
    }
    #[inline]
    pub fn r32(&self, off: usize) -> u32 {
        unsafe { read_volatile(self.ptr.add(off) as *const u32) }
    }
    #[inline]
    pub fn w32(&self, off: usize, v: u32) {
        unsafe { write_volatile(self.ptr.add(off) as *mut u32, v) }
    }
    #[inline]
    pub fn w64(&self, off: usize, v: u64) {
        self.w32(off, v as u32);
        self.w32(off + 4, (v >> 32) as u32);
    }
    pub fn slice(&self, off: usize, len: usize) -> &[u8] {
        let len = len.min(self.len().saturating_sub(off));
        unsafe { core::slice::from_raw_parts(self.ptr.add(off), len) }
    }
    pub fn slice_mut(&mut self, off: usize, len: usize) -> &mut [u8] {
        let len = len.min(self.len().saturating_sub(off));
        unsafe { core::slice::from_raw_parts_mut(self.ptr.add(off), len) }
    }
    pub fn zero(&mut self) {
        unsafe { core::ptr::write_bytes(self.ptr, 0, self.len()) };
    }
}

impl Drop for DmaBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

// ─────────────────────────── TRBs y anillos ───────────────────────────

pub const TRB_NORMAL: u32 = 1;
pub const TRB_SETUP: u32 = 2;
pub const TRB_DATA: u32 = 3;
pub const TRB_STATUS: u32 = 4;
pub const TRB_ISOCH: u32 = 5;
pub const TRB_LINK: u32 = 6;
pub const TRB_ENABLE_SLOT: u32 = 9;
pub const TRB_DISABLE_SLOT: u32 = 10;
pub const TRB_ADDRESS_DEVICE: u32 = 11;
pub const TRB_CONFIGURE_EP: u32 = 12;
pub const TRB_EVALUATE_CTX: u32 = 13;
pub const TRB_RESET_EP: u32 = 14;
pub const TRB_STOP_EP: u32 = 15;
pub const TRB_SET_TR_DEQ: u32 = 16;
pub const TRB_NOOP_CMD: u32 = 23;

pub const EVT_TRANSFER: u8 = 32;
pub const EVT_CMD_COMPLETE: u8 = 33;
pub const EVT_PORT_CHANGE: u8 = 34;

pub const CC_SUCCESS: u8 = 1;
pub const CC_STALL: u8 = 6;
pub const CC_SHORT_PACKET: u8 = 13;

const TRB_IOC: u32 = 1 << 5;
const TRB_ISP: u32 = 1 << 2;
const TRB_IDT: u32 = 1 << 6;

/// Anillo de transferencia o de comandos (productor = software).
pub struct Ring {
    pub buf: DmaBuf,
    pub n: usize,
    pub enq: usize,
    pub cycle: bool,
}

impl Ring {
    pub fn new(n: usize) -> Option<Self> {
        let bytes = n * 16;
        // Alineado a su tamaño (potencia de 2) → nunca cruza un límite de 64 KiB.
        let buf = DmaBuf::new(bytes, bytes.next_power_of_two().max(64))?;
        let r = Self { buf, n, enq: 0, cycle: true };
        r.write_link();
        Some(r)
    }

    fn write_link(&self) {
        let off = (self.n - 1) * 16;
        self.buf.w64(off, self.buf.phys());
        self.buf.w32(off + 8, 0);
        // Toggle Cycle; el bit de ciclo se fija al dar la vuelta.
        self.buf.w32(off + 12, (TRB_LINK << 10) | (1 << 1) | (if self.cycle { 0 } else { 1 }));
    }

    #[inline]
    pub fn trb_phys(&self, idx: usize) -> u64 {
        self.buf.phys() + (idx * 16) as u64
    }

    /// Índice del TRB que ocupa la dirección física `p` (o `None`).
    pub fn index_of(&self, p: u64) -> Option<usize> {
        let base = self.buf.phys();
        if p < base || p >= base + (self.n * 16) as u64 {
            return None;
        }
        Some(((p - base) / 16) as usize)
    }

    /// Escribe un TRB en la posición de encolado y avanza. Devuelve su dirección física.
    pub fn push(&mut self, dw0: u32, dw1: u32, dw2: u32, dw3: u32) -> u64 {
        let off = self.enq * 16;
        let phys = self.trb_phys(self.enq);
        self.buf.w32(off, dw0);
        self.buf.w32(off + 4, dw1);
        self.buf.w32(off + 8, dw2);
        fence(Ordering::SeqCst);
        self.buf.w32(off + 12, (dw3 & !1) | (self.cycle as u32));
        fence(Ordering::SeqCst);
        self.enq += 1;
        if self.enq == self.n - 1 {
            // Activa el Link TRB con el ciclo actual y da la vuelta.
            let loff = (self.n - 1) * 16;
            let link = self.buf.r32(loff + 12);
            self.buf.w32(loff + 12, (link & !1) | (self.cycle as u32));
            fence(Ordering::SeqCst);
            self.enq = 0;
            self.cycle = !self.cycle;
        }
        phys
    }
}

/// Evento leído del anillo de eventos.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub kind: u8,
    pub ptr: u64,
    pub status: u32,
    pub control: u32,
}

impl Event {
    #[inline]
    pub fn code(&self) -> u8 {
        (self.status >> 24) as u8
    }
    #[inline]
    pub fn slot(&self) -> u8 {
        (self.control >> 24) as u8
    }
    #[inline]
    pub fn ep(&self) -> u8 {
        ((self.control >> 16) & 0x1F) as u8
    }
    #[inline]
    pub fn residual(&self) -> u32 {
        self.status & 0x00FF_FFFF
    }
    #[inline]
    pub fn port(&self) -> u8 {
        (self.ptr >> 24) as u8
    }
}

// ─────────────────────────── Dispositivo ───────────────────────────

/// Dónde está conectado un dispositivo: puerto raíz y camino de hubs hasta él.
#[derive(Clone, Copy, Debug, Default)]
pub struct Place {
    /// Puerto raíz del controlador.
    pub port: u8,
    /// Puerto en cada hub del camino, 4 bits por hub, el más cercano a la raíz primero.
    pub route: u32,
    /// Hubs que hay por medio.
    pub depth: u8,
    pub speed: u8,
    /// Hub USB 2 (slot, puerto) que traduce para un dispositivo de baja velocidad.
    pub tt: Option<(u8, u8)>,
}

impl Place {
    /// Si este sitio cuelga de `top` (o es el mismo).
    pub fn under(&self, top: &Place) -> bool {
        let mask = (1u32 << (4 * top.depth as u32)) - 1;
        self.port == top.port && self.depth >= top.depth && self.route & mask == top.route
    }
}

pub struct UsbDevice {
    pub slot: u8,
    pub port: u8,
    pub place: Place,
    pub speed: u8,
    pub mps0: u16,
    in_ctx: DmaBuf,
    out_ctx: DmaBuf,
    ep0: Ring,
    pub rings: Vec<Option<Ring>>,
    pub dev_desc: [u8; 18],
    pub config: Vec<u8>,
}

impl UsbDevice {
    pub fn vendor(&self) -> u16 {
        u16::from_le_bytes([self.dev_desc[8], self.dev_desc[9]])
    }
    pub fn product(&self) -> u16 {
        u16::from_le_bytes([self.dev_desc[10], self.dev_desc[11]])
    }
}

pub fn speed_name(s: u8) -> &'static str {
    match s {
        1 => "Full-Speed (12 Mb/s)",
        2 => "Low-Speed (1,5 Mb/s)",
        3 => "High-Speed (480 Mb/s)",
        4 => "SuperSpeed (5 Gb/s)",
        5 => "SuperSpeed+ (10 Gb/s)",
        _ => "desconocida",
    }
}

// ─────────────────────────── Controlador ───────────────────────────

pub struct Xhci {
    pub pci: PciDevice,
    base: usize,
    op: usize,
    rt: usize,
    db: usize,
    pub max_slots: u8,
    pub max_ports: u8,
    ctx_size: usize,
    _dcbaa: DmaBuf,
    _scratch: Vec<DmaBuf>,
    _scratch_arr: Option<DmaBuf>,
    cmd: Ring,
    evt: DmaBuf,
    _erst: DmaBuf,
    evt_n: usize,
    evt_deq: usize,
    evt_cycle: bool,
    evt_unacked: usize,
    /// Puertos (1-based) que son USB 3.
    usb3_ports: Vec<bool>,
    /// Controlador USB 2.0 o 1.1 que hace de xHCI (ver `old`).
    old: Option<super::old::Old>,
    /// Eventos de transferencia recibidos mientras se esperaba otra cosa.
    pub backlog: VecDeque<Event>,
    /// Keyboards and mice of this controller, lent while a disk keeps it busy: they cannot wait.
    pub guests: Vec<super::hid::HidDev>,
}

unsafe impl Send for Xhci {}

#[inline]
fn r32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
#[inline]
fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
#[inline]
fn w64(a: usize, v: u64) {
    w32(a, v as u32);
    w32(a + 4, (v >> 32) as u32);
}

fn spin_until(timeout_ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let start = timer::uptime_ms();
    loop {
        if f() {
            return true;
        }
        if timer::uptime_ms().saturating_sub(start) >= timeout_ms {
            return f();
        }
        core::hint::spin_loop();
    }
}

fn delay_ms(ms: u64) {
    let start = timer::uptime_ms();
    while timer::uptime_ms().saturating_sub(start) < ms {
        core::hint::spin_loop();
    }
}

// Bits de PORTSC
const PORT_CCS: u32 = 1 << 0;
const PORT_PED: u32 = 1 << 1;
const PORT_PR: u32 = 1 << 4;
const PORT_PP: u32 = 1 << 9;
const PORT_CSC: u32 = 1 << 17;
const PORT_PRC: u32 = 1 << 21;
const PORT_WPR: u32 = 1 << 31;
/// Bits que se pueden volver a escribir sin efectos (RO + RWS), sin RW1C.
const PORT_NEUTRAL: u32 = 0x4F00_FFE9 & !PORT_PED;
const PORT_CHANGE_BITS: u32 = 0x00FE_0000;

impl Xhci {
    /// Encuentra todos los controladores xHCI del bus PCI.
    pub fn find_all() -> Vec<PciDevice> {
        pci::devices()
            .into_iter()
            .filter(|d| d.class_code == 0x0C && d.subclass == 0x03 && d.prog_if == 0x30)
            .collect()
    }

    pub fn init(dev: PciDevice) -> Result<Self, &'static str> {
        let base = pci::open(&dev, 0, 0x1_0000).ok_or("BAR0 no utilizable")? as usize;
        if r32(base) == u32::MAX {
            return Err("el controlador no responde");
        }
        if dev.vendor_id == 0x8086 && matches!(dev.device_id, 0x1E31 | 0x8C31 | 0x9C31 | 0x8CB1 | 0x9CB1) {
            // Placas Intel de 2012-2014: sus puertos van al controlador USB 2 (EHCI) mientras
            // no se pidan para este.
            unsafe {
                for (to, mask) in [(0xD8, 0xDC), (0xD0, 0xD4)] {
                    let m = pci::read_config(dev.bus, dev.slot, dev.func, mask);
                    pci::write_config(dev.bus, dev.slot, dev.func, to, m);
                }
            }
        }
        let caplen = (r32(base) & 0xFF) as usize;
        let hcs1 = r32(base + 0x04);
        let hcs2 = r32(base + 0x08);
        let hcc1 = r32(base + 0x10);
        if hcc1 & 1 == 0 {
            ONLY_32.store(true, Ordering::Relaxed);
        }
        let dboff = (r32(base + 0x14) & !0x3) as usize;
        let rtsoff = (r32(base + 0x18) & !0x1F) as usize;
        let op = base + caplen;
        let rt = base + rtsoff;
        let db = base + dboff;
        let max_slots_hw = (hcs1 & 0xFF) as u8;
        let max_ports = ((hcs1 >> 24) & 0xFF) as u8;
        let ctx_size = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };

        serial_println!(
            "[USB] xHCI {:02x}:{:02x}.{} [{:04x}:{:04x}] MMIO {:#x}: {} slots, {} puertos, contexto {} B",
            dev.bus, dev.slot, dev.func, dev.vendor_id, dev.device_id, base, max_slots_hw, max_ports, ctx_size
        );

        // Capacidades extendidas: traspaso del BIOS y protocolos de cada puerto.
        let mut usb3_ports = vec![false; max_ports as usize + 1];
        let mut xecp = ((hcc1 >> 16) as usize) << 2;
        let mut guard = 0;
        while xecp != 0 && guard < 64 {
            guard += 1;
            let a = base + xecp;
            let v = r32(a);
            let id = v & 0xFF;
            if id == 1 {
                // USB Legacy Support: pide la propiedad al firmware.
                if v & (1 << 16) != 0 {
                    unsafe { write_volatile((a + 3) as *mut u8, 1) };
                    let ok = spin_until(1000, || r32(a) & (1 << 16) == 0);
                    serial_println!("[USB] traspaso BIOS→SO {}", if ok { "completado" } else { "forzado (sin respuesta)" });
                    if !ok {
                        unsafe { write_volatile((a + 2) as *mut u8, 0) };
                    }
                }
                // Desactiva las SMI del firmware y limpia sus eventos.
                let ctl = r32(a + 4);
                w32(a + 4, (ctl & !((0x7 << 1) | (0xFF << 5) | (0x7 << 17))) | (0x7 << 29));
            } else if id == 2 {
                let major = (v >> 24) as u8;
                let w2 = r32(a + 8);
                let off = (w2 & 0xFF) as usize;
                let cnt = ((w2 >> 8) & 0xFF) as usize;
                for p in off..off + cnt {
                    if p >= 1 && p <= max_ports as usize {
                        usb3_ports[p] = major >= 3;
                    }
                }
            }
            let next = ((v >> 8) & 0xFF) as usize;
            if next == 0 {
                break;
            }
            xecp += next << 2;
        }

        // Para y resetea el controlador.
        let cmd = r32(op);
        if cmd & 1 != 0 {
            w32(op, cmd & !1);
            spin_until(100, || r32(op + 0x04) & 1 != 0);
        }
        w32(op, r32(op) | (1 << 1));
        if !spin_until(1000, || r32(op) & (1 << 1) == 0) {
            return Err("el reset del controlador no termina");
        }
        if !spin_until(1000, || r32(op + 0x04) & (1 << 11) == 0) {
            return Err("el controlador no queda listo (CNR)");
        }

        let max_slots = max_slots_hw.clamp(1, 64);
        w32(op + 0x38, (r32(op + 0x38) & !0xFF) | max_slots as u32);

        let dcbaa = DmaBuf::new(2048, 4096).ok_or("sin memoria (DCBAA)")?;

        // Scratchpad
        let page_size = ((r32(op + 0x08) & 0xFFFF).trailing_zeros() as usize + 12).min(16);
        let page_bytes = 1usize << page_size;
        let n_scratch = ((((hcs2 >> 21) & 0x1F) << 5) | ((hcs2 >> 27) & 0x1F)) as usize;
        let mut scratch = Vec::new();
        let mut scratch_arr = None;
        if n_scratch > 0 {
            let arr = DmaBuf::new(n_scratch * 8, 64).ok_or("sin memoria (scratchpad)")?;
            for i in 0..n_scratch {
                let pg = DmaBuf::new(page_bytes, page_bytes).ok_or("sin memoria (scratchpad)")?;
                arr.w64(i * 8, pg.phys());
                scratch.push(pg);
            }
            dcbaa.w64(0, arr.phys());
            scratch_arr = Some(arr);
        }
        w64(op + 0x30, dcbaa.phys());

        let cmd_ring = Ring::new(256).ok_or("sin memoria (anillo de comandos)")?;
        w64(op + 0x18, cmd_ring.buf.phys() | 1);

        let evt_n = 4096usize;
        let evt = DmaBuf::new(evt_n * 16, evt_n * 16).ok_or("sin memoria (anillo de eventos)")?;
        let erst = DmaBuf::new(64, 64).ok_or("sin memoria (ERST)")?;
        erst.w64(0, evt.phys());
        erst.w32(8, evt_n as u32);
        let ir0 = rt + 0x20;
        w32(ir0 + 0x00, r32(ir0) & !0x2 | 0x1); // IMAN: limpia IP, no habilita IE
        w32(ir0 + 0x04, 0);
        w32(ir0 + 0x08, 1);
        w64(ir0 + 0x18, evt.phys() | (1 << 3));
        w64(ir0 + 0x10, erst.phys());

        // Arranca (sin interrupciones: el driver funciona por sondeo).
        w32(op + 0x04, r32(op + 0x04) | (1 << 3) | (1 << 4) | (1 << 10));
        w32(op, (r32(op) & !(1 << 2)) | 1);
        if !spin_until(500, || r32(op + 0x04) & 1 == 0) {
            return Err("el controlador no arranca");
        }

        let mut hc = Self {
            pci: dev,
            base,
            op,
            rt,
            db,
            max_slots,
            max_ports,
            ctx_size,
            _dcbaa: dcbaa,
            _scratch: scratch,
            _scratch_arr: scratch_arr,
            cmd: cmd_ring,
            evt,
            _erst: erst,
            evt_n,
            evt_deq: 0,
            evt_cycle: true,
            evt_unacked: 0,
            usb3_ports,
            old: None,
            backlog: VecDeque::new(), guests: Vec::new(),
        };

        // Encendido de puertos (si el controlador tiene control de alimentación).
        for p in 1..=max_ports {
            let v = hc.portsc(p);
            if v & PORT_PP == 0 {
                hc.write_portsc(p, (v & PORT_NEUTRAL) | PORT_PP);
            }
        }
        delay_ms(20);
        // Comprueba que el anillo de comandos funciona.
        match hc.command(0, 0, 0, TRB_NOOP_CMD << 10, 300) {
            Ok(_) => {}
            Err(e) => serial_println!("[USB][WARN] No-Op: {}", e),
        }
        let _ = hc.base;
        Ok(hc)
    }

    /// Un controlador USB 2.0 o 1.1, con el mismo trato que los xHCI.
    pub fn init_old(dev: PciDevice) -> Result<Self, &'static str> {
        // Todos ellos se quedan en los primeros 4 GiB.
        ONLY_32.store(true, Ordering::Relaxed);
        let old = super::old::Old::init(&dev)?;
        let small = || DmaBuf::new(64, 64).ok_or("sin memoria");
        Ok(Self {
            pci: dev,
            base: 0,
            op: 0,
            rt: 0,
            db: 0,
            max_slots: 63,
            max_ports: old.ports,
            ctx_size: 32,
            _dcbaa: DmaBuf::new(2048, 4096).ok_or("sin memoria")?,
            _scratch: Vec::new(),
            _scratch_arr: None,
            cmd: Ring::new(4).ok_or("sin memoria")?,
            evt: small()?,
            _erst: small()?,
            evt_n: 1,
            evt_deq: 0,
            evt_cycle: true,
            evt_unacked: 0,
            usb3_ports: Vec::new(),
            old: Some(old),
            backlog: VecDeque::new(), guests: Vec::new(),
        })
    }

    // ── Registros de puerto ──

    pub fn portsc(&self, port: u8) -> u32 {
        r32(self.op + 0x400 + 0x10 * (port as usize - 1))
    }
    fn write_portsc(&self, port: u8, v: u32) {
        w32(self.op + 0x400 + 0x10 * (port as usize - 1), v);
    }
    pub fn port_connected(&self, port: u8) -> bool {
        if let Some(o) = &self.old {
            return o.connected(port);
        }
        self.portsc(port) & PORT_CCS != 0
    }
    pub fn is_usb3_port(&self, port: u8) -> bool {
        self.usb3_ports.get(port as usize).copied().unwrap_or(false)
    }
    /// Devuelve y borra los bits de cambio del puerto. `true` si cambió la conexión.
    pub fn take_port_change(&self, port: u8) -> bool {
        if let Some(o) = &self.old {
            return o.take_change(port);
        }
        let v = self.portsc(port);
        if v & PORT_CHANGE_BITS != 0 {
            self.write_portsc(port, (v & PORT_NEUTRAL) | (v & PORT_CHANGE_BITS));
        }
        v & PORT_CSC != 0
    }

    /// Resetea el puerto y devuelve la velocidad del dispositivo conectado.
    pub fn reset_port(&mut self, port: u8) -> Result<u8, &'static str> {
        if let Some(o) = &mut self.old {
            return o.reset(port);
        }
        let v = self.portsc(port);
        if v & PORT_CCS == 0 {
            return Err("puerto sin dispositivo");
        }
        let usb3 = self.is_usb3_port(port);
        if !(usb3 && v & PORT_PED != 0) {
            let bit = if usb3 { PORT_WPR } else { PORT_PR };
            self.write_portsc(port, (v & PORT_NEUTRAL) | bit);
            if !spin_until(600, || self.portsc(port) & PORT_PRC != 0) {
                // Algunos puertos USB3 no levantan PRC; basta con que quede habilitado.
                if self.portsc(port) & PORT_PED == 0 {
                    return Err("el reset del puerto no termina");
                }
            }
            let v2 = self.portsc(port);
            self.write_portsc(port, (v2 & PORT_NEUTRAL) | (v2 & PORT_CHANGE_BITS));
            delay_ms(20);
        }
        let v = self.portsc(port);
        if v & PORT_PED == 0 {
            return Err("el puerto no se habilita tras el reset");
        }
        Ok(((v >> 10) & 0xF) as u8)
    }

    // ── Eventos y comandos ──

    /// Lee el siguiente evento del anillo, si hay.
    pub fn next_event(&mut self) -> Option<Event> {
        if let Some(o) = &mut self.old {
            return o.next_event();
        }
        let off = self.evt_deq * 16;
        let dw3 = self.evt.r32(off + 12);
        if (dw3 & 1 != 0) != self.evt_cycle {
            if self.evt_unacked > 0 {
                self.ack_events();
            }
            return None;
        }
        fence(Ordering::SeqCst);
        let lo = self.evt.r32(off) as u64;
        let hi = self.evt.r32(off + 4) as u64;
        let status = self.evt.r32(off + 8);
        let ev = Event {
            kind: ((dw3 >> 10) & 0x3F) as u8,
            ptr: lo | (hi << 32),
            status,
            control: dw3,
        };
        self.evt_deq += 1;
        if self.evt_deq == self.evt_n {
            self.evt_deq = 0;
            self.evt_cycle = !self.evt_cycle;
        }
        self.evt_unacked += 1;
        if self.evt_unacked >= 256 {
            self.ack_events();
        }
        Some(ev)
    }

    fn ack_events(&mut self) {
        let p = self.evt.phys() + (self.evt_deq * 16) as u64;
        w64(self.rt + 0x20 + 0x18, p | (1 << 3));
        self.evt_unacked = 0;
    }

    /// Siguiente evento de transferencia (primero los guardados en `backlog`).
    pub fn next_transfer_event(&mut self) -> Option<Event> {
        if let Some(e) = self.backlog.pop_front() {
            return Some(e);
        }
        loop {
            let e = self.next_event()?;
            if e.kind == EVT_TRANSFER {
                return Some(e);
            }
        }
    }

    /// A report of one of the `guests`: dealt with at once. False if it is something else.
    pub fn serve_guest(&mut self, e: &Event) -> bool {
        if !super::hid::quick(e) || !self.guests.iter().any(|d| d.owns(e.slot(), e.ep())) {
            return false;
        }
        let mut guests = core::mem::take(&mut self.guests);
        if let Some(d) = guests.iter_mut().find(|d| d.owns(e.slot(), e.ep())) {
            d.on_event(self, e);
        }
        self.guests = guests;
        true
    }

    fn stash(&mut self, e: Event) {
        if e.kind == EVT_TRANSFER {
            if self.backlog.len() > 8192 {
                self.backlog.pop_front();
            }
            self.backlog.push_back(e);
        }
    }

    #[inline]
    pub fn ring_doorbell(&mut self, slot: u8, target: u8) {
        fence(Ordering::SeqCst);
        if let Some(o) = &mut self.old {
            return o.doorbell(slot, target);
        }
        w32(self.db + 4 * slot as usize, target as u32);
    }

    pub fn command(&mut self, dw0: u32, dw1: u32, dw2: u32, dw3: u32, timeout_ms: u64) -> Result<Event, &'static str> {
        if let Some(o) = &mut self.old {
            return o.command(dw0 as u64 | (dw1 as u64) << 32, dw3);
        }
        let p = self.cmd.push(dw0, dw1, dw2, dw3);
        self.ring_doorbell(0, 0);
        let start = timer::uptime_ms();
        loop {
            while let Some(e) = self.next_event() {
                if e.kind == EVT_CMD_COMPLETE && e.ptr == p {
                    if e.code() == CC_SUCCESS {
                        return Ok(e);
                    }
                    // Reiniciar o parar un endpoint que ya lo estaba (código 19) es lo normal
                    // al recuperarse de un error.
                    let ty = (dw3 >> 10) & 0x3F;
                    if e.code() != 19 || !matches!(ty, TRB_RESET_EP | TRB_STOP_EP) {
                        serial_println!("[USB] comando tipo {} falló con código {}", ty, e.code());
                    }
                    return Err("el controlador rechazó el comando");
                }
                self.stash(e);
            }
            if timer::uptime_ms().saturating_sub(start) > timeout_ms {
                return Err("tiempo de espera agotado (comando)");
            }
            core::hint::spin_loop();
        }
    }

    // ── Contextos ──

    fn ctx_off(&self, dci: usize) -> usize {
        dci * self.ctx_size
    }

    /// Direcciona el dispositivo que hay en `place` (con su puerto ya reseteado) y lee sus
    /// descriptores.
    pub fn address_device(&mut self, place: Place) -> Result<UsbDevice, &'static str> {
        let mut dev = self.address(place)?;
        match self.read_descriptors(&mut dev) {
            Ok(()) => Ok(dev),
            Err(e) => {
                self.release_device(dev);
                Err(e)
            }
        }
    }

    fn read_descriptors(&mut self, dev: &mut UsbDevice) -> Result<(), &'static str> {
        let mut dd = [0u8; 18];
        self.control_in(dev, 0x80, 6, 0x0100, 0, &mut dd)?;
        dev.dev_desc = dd;
        dev.config = self.read_config(dev, 0)?;
        Ok(())
    }

    /// Descriptor completo de la configuración número `index`.
    pub fn read_config(&mut self, dev: &mut UsbDevice, index: u8) -> Result<Vec<u8>, &'static str> {
        let mut c9 = [0u8; 9];
        self.control_in(dev, 0x80, 6, 0x0200 | index as u16, 0, &mut c9)?;
        let total = u16::from_le_bytes([c9[2], c9[3]]) as usize;
        let mut cfg = vec![0u8; total.clamp(9, 16384)];
        let n = self.control_in(dev, 0x80, 6, 0x0200 | index as u16, 0, &mut cfg)?;
        cfg.truncate(n);
        Ok(cfg)
    }

    fn address(&mut self, place: Place) -> Result<UsbDevice, &'static str> {
        let Place { port, speed, .. } = place;
        let ev = self.command(0, 0, 0, TRB_ENABLE_SLOT << 10, 500)?;
        let slot = ev.slot();
        if slot == 0 || slot > self.max_slots {
            return Err("slot inválido");
        }
        let cs = self.ctx_size;
        let out_ctx = DmaBuf::new(32 * cs, 4096).ok_or("sin memoria (contexto)")?;
        let in_ctx = DmaBuf::new(33 * cs, 4096).ok_or("sin memoria (contexto)")?;
        let ep0 = Ring::new(64).ok_or("sin memoria (EP0)")?;
        self._dcbaa.w64(slot as usize * 8, out_ctx.phys());
        if let Some(o) = &mut self.old {
            o.set_context(slot, out_ctx.phys());
        }

        let mps0: u16 = match speed {
            2 | 1 => 8,
            3 => 64,
            _ => 512,
        };
        // Contexto de entrada: control (A0|A1), slot y EP0.
        in_ctx.w32(4, 0b11);
        let s = cs; // slot ctx
        in_ctx.w32(s, place.route | ((speed as u32) << 20) | (1 << 27));
        in_ctx.w32(s + 4, (port as u32) << 16);
        if let Some((hub, hub_port)) = place.tt {
            in_ctx.w32(s + 8, hub as u32 | (hub_port as u32) << 8);
        }
        let e = cs * 2; // EP0 ctx
        in_ctx.w32(e + 4, (3 << 1) | (4 << 3) | ((mps0 as u32) << 16));
        in_ctx.w64(e + 8, ep0.buf.phys() | 1);
        in_ctx.w32(e + 16, 8);

        let mut dev = UsbDevice {
            slot,
            port,
            place,
            speed,
            mps0,
            in_ctx,
            out_ctx,
            ep0,
            rings: (0..32).map(|_| None).collect(),
            dev_desc: [0; 18],
            config: Vec::new(),
        };

        let ip = dev.in_ctx.phys();
        if let Err(e) = self.command(ip as u32, (ip >> 32) as u32, 0, (TRB_ADDRESS_DEVICE << 10) | ((slot as u32) << 24), 1000) {
            self.disable_slot(slot);
            return Err(e);
        }
        delay_ms(5);

        // Primeros 8 bytes del descriptor → tamaño real de paquete de EP0.
        let mut d8 = [0u8; 8];
        if let Err(e) = self.control_in(&mut dev, 0x80, 6, 0x0100, 0, &mut d8) {
            self.disable_slot(slot);
            return Err(e);
        }
        let real = if speed >= 4 { 1u16 << d8[7].min(9) } else { d8[7] as u16 };
        if real != 0 && real != dev.mps0 {
            dev.mps0 = real;
            dev.in_ctx.zero();
            dev.in_ctx.w32(4, 0b10);
            dev.in_ctx.w32(e + 4, (3 << 1) | (4 << 3) | ((real as u32) << 16));
            dev.in_ctx.w64(e + 8, dev.ep0.trb_phys(dev.ep0.enq) | dev.ep0.cycle as u64);
            dev.in_ctx.w32(e + 16, 8);
            let ip = dev.in_ctx.phys();
            let _ = self.command(ip as u32, (ip >> 32) as u32, 0, (TRB_EVALUATE_CTX << 10) | ((slot as u32) << 24), 500);
        }

        Ok(dev)
    }

    /// Dice al controlador que este dispositivo es un hub, para que sepa llegar a lo que cuelga
    /// de él. `ttt`: tiempo de reacción de su traductor (USB 2).
    pub fn mark_hub(&mut self, dev: &mut UsbDevice, ports: u8, ttt: u8) -> Result<(), &'static str> {
        let cs = self.ctx_size;
        dev.in_ctx.zero();
        dev.in_ctx.w32(4, 1);
        for i in 0..(cs / 4) {
            let v = dev.out_ctx.r32(i * 4);
            dev.in_ctx.w32(cs + i * 4, v);
        }
        dev.in_ctx.w32(cs, dev.in_ctx.r32(cs) | 1 << 26);
        dev.in_ctx.w32(cs + 4, (dev.in_ctx.r32(cs + 4) & 0x00FF_FFFF) | (ports as u32) << 24);
        dev.in_ctx.w32(cs + 8, (dev.in_ctx.r32(cs + 8) & !(3 << 16)) | (ttt as u32 & 3) << 16);
        dev.in_ctx.w32(cs + 12, 0);
        let ip = dev.in_ctx.phys();
        self.command(ip as u32, (ip >> 32) as u32, 0, (TRB_CONFIGURE_EP << 10) | ((dev.slot as u32) << 24), 1000)?;
        Ok(())
    }

    /// Tras un STALL u otro error el endpoint se queda parado: lo pone en marcha otra vez.
    pub fn recover_endpoint(&mut self, dev: &mut UsbDevice, dci: u8) {
        let id = ((dci as u32) << 16) | ((dev.slot as u32) << 24);
        let halted = self.command(0, 0, 0, (TRB_RESET_EP << 10) | id, 300).is_ok();
        let _ = self.command(0, 0, 0, (TRB_STOP_EP << 10) | id, 300);
        if !halted {
            self.renew_endpoint(dev, dci);
        } else if let Some(r) = dev.rings[dci as usize].as_ref() {
            let p = r.trb_phys(r.enq) | r.cycle as u64;
            let _ = self.command(p as u32, (p >> 32) as u32, 0, (TRB_SET_TR_DEQ << 10) | id, 300);
        }
        let ep = (dci >> 1) as u16 | if dci & 1 != 0 { 0x80 } else { 0 };
        let _ = self.control_out(dev, 0x02, 0x01, 0, ep, &[]);
        let slot = dev.slot;
        self.backlog.retain(|e| !(e.slot() == slot && e.ep() == dci));
    }

    /// Quita y vuelve a poner un endpoint: así el controlador y el dispositivo (al que se le
    /// manda CLEAR_FEATURE) empiezan a contar paquetes desde cero los dos.
    fn renew_endpoint(&mut self, dev: &mut UsbDevice, dci: u8) {
        let Some(r) = dev.rings[dci as usize].as_ref() else { return };
        let (cs, deq) = (self.ctx_size, r.trb_phys(r.enq) | r.cycle as u64);
        dev.in_ctx.zero();
        dev.in_ctx.w32(0, 1 << dci);
        dev.in_ctx.w32(4, 1 | 1 << dci);
        let ep = self.ctx_off(dci as usize);
        for i in 0..(cs / 4) {
            dev.in_ctx.w32(cs + i * 4, dev.out_ctx.r32(i * 4));
            dev.in_ctx.w32(cs + ep + i * 4, dev.out_ctx.r32(ep + i * 4));
        }
        dev.in_ctx.w32(cs + 12, 0);
        // Su estado lo pone el controlador.
        dev.in_ctx.w32(cs + ep, dev.in_ctx.r32(cs + ep) & !7);
        dev.in_ctx.w64(cs + ep + 8, deq);
        let ip = dev.in_ctx.phys();
        let _ = self.command(ip as u32, (ip >> 32) as u32, 0, (TRB_CONFIGURE_EP << 10) | ((dev.slot as u32) << 24), 500);
    }

    pub fn disable_slot(&mut self, slot: u8) {
        let _ = self.command(0, 0, 0, (TRB_DISABLE_SLOT << 10) | ((slot as u32) << 24), 300);
        self._dcbaa.w64(slot as usize * 8, 0);
    }

    pub fn release_device(&mut self, dev: UsbDevice) {
        self.disable_slot(dev.slot);
        // Libera la cola de eventos pendientes de este slot.
        let s = dev.slot;
        self.backlog.retain(|e| e.slot() != s);
        drop(dev);
    }

    // ── Transferencias de control ──

    pub fn control_in(&mut self, dev: &mut UsbDevice, rt: u8, req: u8, value: u16, index: u16, buf: &mut [u8]) -> Result<usize, &'static str> {
        self.control(dev, rt | 0x80, req, value, index, Some(buf), None)
    }

    pub fn control_out(&mut self, dev: &mut UsbDevice, rt: u8, req: u8, value: u16, index: u16, data: &[u8]) -> Result<usize, &'static str> {
        self.control(dev, rt & 0x7F, req, value, index, None, Some(data))
    }

    fn control(
        &mut self,
        dev: &mut UsbDevice,
        rtype: u8,
        req: u8,
        value: u16,
        index: u16,
        inbuf: Option<&mut [u8]>,
        outdata: Option<&[u8]>,
    ) -> Result<usize, &'static str> {
        let len = inbuf.as_ref().map(|b| b.len()).or(outdata.map(|d| d.len())).unwrap_or(0);
        let dir_in = rtype & 0x80 != 0;
        let mut bounce = DmaBuf::new(len.max(8), 64).ok_or("sin memoria")?;
        if let Some(d) = outdata {
            bounce.slice_mut(0, d.len()).copy_from_slice(d);
        }
        let setup_lo = (rtype as u32) | ((req as u32) << 8) | ((value as u32) << 16);
        let setup_hi = (index as u32) | ((len as u32) << 16);
        let trt = if len == 0 { 0 } else if dir_in { 3 } else { 2 };
        dev.ep0.push(setup_lo, setup_hi, 8, (TRB_SETUP << 10) | TRB_IDT | (trt << 16));
        let mut data_trb = 0u64;
        if len > 0 {
            let p = bounce.phys();
            data_trb = dev.ep0.push(
                p as u32,
                (p >> 32) as u32,
                len as u32,
                (TRB_DATA << 10) | TRB_ISP | TRB_IOC | ((dir_in as u32) << 16),
            );
        }
        let status_in = len == 0 || !dir_in;
        let st = dev.ep0.push(0, 0, 0, (TRB_STATUS << 10) | TRB_IOC | ((status_in as u32) << 16));
        self.ring_doorbell(dev.slot, 1);

        let mut got = len;
        let start = timer::uptime_ms();
        let slot = dev.slot;
        loop {
            while let Some(e) = self.next_event() {
                if e.kind == EVT_TRANSFER && e.slot() == slot && e.ep() == 1 {
                    let c = e.code();
                    if c != CC_SUCCESS && c != CC_SHORT_PACKET {
                        serial_println!("[USB] control {:02x}/{:02x} v={:04x} i={:04x}: código {}", rtype, req, value, index, c);
                        self.recover_ep0(dev);
                        return Err(if c == CC_STALL { "el dispositivo rechazó la petición (STALL)" } else { "error en la transferencia de control" });
                    }
                    if e.ptr == data_trb && data_trb != 0 {
                        got = len.saturating_sub(e.residual() as usize);
                    }
                    if e.ptr == st {
                        if let Some(b) = inbuf {
                            let n = got.min(b.len());
                            b[..n].copy_from_slice(bounce.slice(0, n));
                        }
                        return Ok(got);
                    }
                } else {
                    self.stash(e);
                }
            }
            if timer::uptime_ms().saturating_sub(start) > 1500 {
                self.recover_ep0(dev);
                return Err("tiempo de espera agotado (control)");
            }
            core::hint::spin_loop();
        }
    }

    /// Tras un STALL/error, EP0 queda en Halted: lo resetea y recoloca el anillo.
    fn recover_ep0(&mut self, dev: &mut UsbDevice) {
        let slot = dev.slot as u32;
        let _ = self.command(0, 0, 0, (TRB_RESET_EP << 10) | (1 << 16) | (slot << 24), 300);
        let _ = self.command(0, 0, 0, (TRB_STOP_EP << 10) | (1 << 16) | (slot << 24), 300);
        let p = dev.ep0.trb_phys(dev.ep0.enq) | dev.ep0.cycle as u64;
        let _ = self.command(p as u32, (p >> 32) as u32, 0, (TRB_SET_TR_DEQ << 10) | (1 << 16) | (slot << 24), 300);
    }

    // ── Endpoints de datos ──

    /// Configura (añade) un endpoint IN periódico o bulk con un anillo nuevo de `ring_n` TRBs.
    /// `ep_type`: 5 = isócrono IN, 6 = bulk IN, 7 = interrupción IN.
    pub fn add_endpoint(
        &mut self,
        dev: &mut UsbDevice,
        ep_addr: u8,
        ep_type: u32,
        mps: u16,
        burst: u8,
        interval: u8,
        esit: u32,
        ring_n: usize,
    ) -> Result<u8, &'static str> {
        let dci = (((ep_addr & 0x0F) as usize) * 2 + if ep_addr & 0x80 != 0 { 1 } else { 0 }) as u8;
        let ring = Ring::new(ring_n).ok_or("sin memoria (anillo)")?;
        let cs = self.ctx_size;
        dev.in_ctx.zero();
        let had = dev.rings[dci as usize].is_some();
        dev.in_ctx.w32(0, if had { 1 << dci } else { 0 });
        dev.in_ctx.w32(4, 1 | (1 << dci));
        // Copia el slot context actual y amplía Context Entries.
        for i in 0..(cs / 4) {
            let v = dev.out_ctx.r32(i * 4);
            dev.in_ctx.w32(cs + i * 4, v);
        }
        let s0 = dev.in_ctx.r32(cs);
        let entries = ((s0 >> 27) & 0x1F).max(dci as u32);
        dev.in_ctx.w32(cs, (s0 & !(0x1F << 27)) | (entries << 27));
        dev.in_ctx.w32(cs + 12, 0); // slot state/dir: reservado en la entrada
        let e = self.ctx_off(dci as usize + 1);
        let cerr = if ep_type == 5 || ep_type == 1 { 0 } else { 3 };
        dev.in_ctx.w32(e, ((interval as u32) << 16) | ((esit >> 16) << 24));
        dev.in_ctx.w32(e + 4, (cerr << 1) | (ep_type << 3) | ((burst as u32) << 8) | ((mps as u32) << 16));
        dev.in_ctx.w64(e + 8, ring.buf.phys() | 1);
        let avg = if ep_type == 6 { 3072 } else { esit.max(1) };
        dev.in_ctx.w32(e + 16, (avg & 0xFFFF) | ((esit & 0xFFFF) << 16));
        let ip = dev.in_ctx.phys();
        self.command(ip as u32, (ip >> 32) as u32, 0, (TRB_CONFIGURE_EP << 10) | ((dev.slot as u32) << 24), 1000)?;
        dev.rings[dci as usize] = Some(ring);
        Ok(dci)
    }

    /// Quita un endpoint configurado (el dispositivo deja de tenerlo en su contexto).
    pub fn drop_endpoint(&mut self, dev: &mut UsbDevice, dci: u8) {
        if dev.rings[dci as usize].is_none() {
            return;
        }
        let slot = dev.slot as u32;
        let _ = self.command(0, 0, 0, (TRB_STOP_EP << 10) | ((dci as u32) << 16) | (slot << 24), 300);
        let cs = self.ctx_size;
        dev.in_ctx.zero();
        dev.in_ctx.w32(0, 1 << dci);
        dev.in_ctx.w32(4, 1);
        for i in 0..(cs / 4) {
            let v = dev.out_ctx.r32(i * 4);
            dev.in_ctx.w32(cs + i * 4, v);
        }
        dev.in_ctx.w32(cs + 12, 0);
        let ip = dev.in_ctx.phys();
        let _ = self.command(ip as u32, (ip >> 32) as u32, 0, (TRB_CONFIGURE_EP << 10) | (slot << 24), 500);
        dev.rings[dci as usize] = None;
        self.backlog.retain(|e| !(e.slot() == dev.slot as u8 && e.ep() == dci));
    }

    pub fn trb_isoch(len: u32, mult: u8) -> (u32, u32) {
        // TBC = 0 (USB 2), TLBPC = paquetes del último burst - 1, SIA = 1.
        let dw2 = len & 0x1_FFFF;
        let dw3 = (TRB_ISOCH << 10) | TRB_ISP | TRB_IOC | ((mult as u32 & 0xF) << 16) | (1 << 31);
        (dw2, dw3)
    }

    pub fn trb_normal(len: u32) -> (u32, u32) {
        (len & 0x1_FFFF, (TRB_NORMAL << 10) | TRB_ISP | TRB_IOC)
    }
}

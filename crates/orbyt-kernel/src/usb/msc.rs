//! USB mass storage (pen drives, card readers, external disks): Bulk-Only Transport with
//! SCSI commands (INQUIRY, READ CAPACITY, READ(10), WRITE(10)). Synchronous: every
//! command waits for its own transfer events; events for other devices are kept for them.

use alloc::string::String;
use alloc::vec::Vec;

use super::xhci::{DmaBuf, Event, UsbDevice, Xhci};
use crate::{serial_println, timer};

const CC_SUCCESS: u8 = 1;
const CC_SHORT_PACKET: u8 = 13;
const REFUSED: &str = "el dispositivo rechazó el comando SCSI";
const MAX_XFER: usize = 64 * 1024;

pub struct Storage {
    /// Number that names this disk while it is connected (never 0).
    pub id: u32,
    pub hc: usize,
    pub dev: UsbDevice,
    iface: u8,
    dci_in: u8,
    dci_out: u8,
    buf: DmaBuf,
    tag: u32,
    /// The last transfer was refused (STALL): normal for a command it does not know.
    stalled: bool,
    pub vendor: String,
    pub product: String,
    pub blocks: u64,
    pub block_size: u32,
}

pub struct BotIf {
    iface: u8,
    ep_in: (u8, u16),
    ep_out: (u8, u16),
}

/// Finds a mass-storage interface (class 8, SCSI transparent, bulk-only) and its endpoints.
pub fn parse(config: &[u8]) -> Option<BotIf> {
    let mut i = 0;
    let mut cur: Option<u8> = None;
    let mut ep_in = None;
    let mut ep_out = None;
    while i + 2 <= config.len() {
        let len = config[i] as usize;
        if len < 2 || i + len > config.len() {
            break;
        }
        let d = &config[i..i + len];
        match d[1] {
            4 if len >= 9 => {
                if cur.is_some() && ep_in.is_some() && ep_out.is_some() {
                    break;
                }
                cur = if d[5] == 8 && d[6] == 6 && d[7] == 0x50 { Some(d[2]) } else { None };
                ep_in = None;
                ep_out = None;
            }
            5 if len >= 7 && cur.is_some() && d[3] & 3 == 2 => {
                let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                if d[2] & 0x80 != 0 {
                    ep_in = Some((d[2], mps));
                } else {
                    ep_out = Some((d[2], mps));
                }
            }
            _ => {}
        }
        i += len;
    }
    Some(BotIf { iface: cur?, ep_in: ep_in?, ep_out: ep_out? })
}

fn trim_ascii(b: &[u8]) -> String {
    String::from_utf8_lossy(b).trim().into()
}

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice, b: BotIf) -> Result<Storage, (UsbDevice, &'static str)> {
    let cfg = dev.config.get(5).copied().unwrap_or(1);
    if let Err(e) = hc.control_out(&mut dev, 0x00, 0x09, cfg as u16, 0, &[]) {
        return Err((dev, e));
    }
    let dci_in = match hc.add_endpoint(&mut dev, b.ep_in.0, 6, b.ep_in.1, 0, 0, 0, 32) {
        Ok(d) => d,
        Err(e) => return Err((dev, e)),
    };
    let dci_out = match hc.add_endpoint(&mut dev, b.ep_out.0, 2, b.ep_out.1, 0, 0, 0, 32) {
        Ok(d) => d,
        Err(e) => return Err((dev, e)),
    };
    let Some(buf) = DmaBuf::new(MAX_XFER, 4096) else {
        return Err((dev, "sin memoria"));
    };
    let mut s = Storage {
        id: 0,
        hc: h,
        dev,
        iface: b.iface,
        dci_in,
        dci_out,
        buf,
        tag: 1,
        stalled: false,
        vendor: String::new(),
        product: String::new(),
        blocks: 0,
        block_size: 512,
    };
    // INQUIRY
    let mut inq = [0u8; 36];
    if let Err(e) = s.scsi_in(hc, &[0x12, 0, 0, 0, 36, 0], &mut inq) {
        return Err((s.dev, e));
    }
    s.vendor = trim_ascii(&inq[8..16]);
    s.product = trim_ascii(&inq[16..32]);
    // The medium may need a moment (card readers): retry READ CAPACITY.
    let mut cap = [0u8; 8];
    let mut ok = false;
    for _ in 0..10 {
        let _ = s.scsi_in(hc, &[0x00, 0, 0, 0, 0, 0], &mut []); // TEST UNIT READY
        if s.scsi_in(hc, &[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], &mut cap).is_ok() {
            ok = true;
            break;
        }
        // REQUEST SENSE clears the "unit attention" condition.
        let mut sense = [0u8; 18];
        let _ = s.scsi_in(hc, &[0x03, 0, 0, 0, 18, 0], &mut sense);
        let t = timer::uptime_ms();
        while timer::uptime_ms() < t + 100 {
            core::hint::spin_loop();
        }
    }
    if !ok {
        return Err((s.dev, "el dispositivo no informa de su capacidad (¿sin tarjeta?)"));
    }
    s.blocks = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64 + 1;
    s.block_size = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
    if s.blocks > u32::MAX as u64 {
        // Over 2 TB: READ CAPACITY(16).
        let mut c = [0u8; 32];
        let cb = [0x9E, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 32, 0, 0];
        if s.scsi_in(hc, &cb, &mut c).is_ok() {
            s.blocks = u64::from_be_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]).saturating_add(1);
            s.block_size = u32::from_be_bytes([c[8], c[9], c[10], c[11]]);
        }
    }
    if !(512..=4096).contains(&s.block_size) {
        return Err((s.dev, "tamaño de bloque no admitido"));
    }
    serial_println!(
        "[USB] almacenamiento: {} {} ({} MiB, bloques de {} B)",
        s.vendor,
        s.product,
        s.blocks * s.block_size as u64 / (1024 * 1024),
        s.block_size
    );
    Ok(s)
}

impl Storage {
    /// One bulk transfer of `len` bytes through the DMA buffer. Returns bytes moved.
    fn bulk(&mut self, hc: &mut Xhci, dci: u8, len: usize) -> Result<usize, &'static str> {
        self.stalled = false;
        let p = self.buf.phys();
        let (dw2, dw3) = Xhci::trb_normal(len as u32);
        let trb = match self.dev.rings[dci as usize].as_mut() {
            Some(r) => r.push(p as u32, (p >> 32) as u32, dw2, dw3),
            None => return Err("endpoint no configurado"),
        };
        hc.ring_doorbell(self.dev.slot, dci);
        let start = timer::uptime_ms();
        let mut others: Vec<Event> = Vec::new();
        let result = loop {
            if let Some(e) = hc.next_transfer_event() {
                if e.slot() == self.dev.slot && e.ep() == dci && e.ptr == trb {
                    let c = e.code();
                    break if c == CC_SUCCESS || c == CC_SHORT_PACKET {
                        Ok(len.saturating_sub(e.residual() as usize))
                    } else {
                        self.stalled = c == super::xhci::CC_STALL;
                        if !self.stalled {
                            serial_println!("[USB] almacenamiento: transferencia con código {}", c);
                        }
                        Err("error en la transferencia USB")
                    };
                }
                // What is left of an older transfer of this disk is of no use to anyone.
                if e.slot() != self.dev.slot && !hc.serve_guest(&e) {
                    others.push(e);
                }
                continue;
            }
            if timer::uptime_ms() > start + 5000 {
                break Err("el dispositivo USB no respondió");
            }
            core::hint::spin_loop();
        };
        for e in others {
            hc.backlog.push_back(e);
        }
        if result.is_err() {
            hc.recover_endpoint(&mut self.dev, dci);
        }
        result
    }

    /// Runs a SCSI command. When the conversation breaks (not when the disk says no), the
    /// device is reset, so that the next command starts clean.
    fn scsi(&mut self, hc: &mut Xhci, cb: &[u8], data_in: Option<&mut [u8]>, data_out: Option<&[u8]>) -> Result<(), &'static str> {
        let r = self.transact(hc, cb, data_in, data_out);
        if r.is_err_and(|e| e != REFUSED) {
            let _ = hc.control_out(&mut self.dev, 0x21, 0xFF, 0, self.iface as u16, &[]);
            hc.recover_endpoint(&mut self.dev, self.dci_in);
            hc.recover_endpoint(&mut self.dev, self.dci_out);
        }
        r
    }

    /// CBW, optional data stage, CSW.
    fn transact(&mut self, hc: &mut Xhci, cb: &[u8], data_in: Option<&mut [u8]>, data_out: Option<&[u8]>) -> Result<(), &'static str> {
        let len = data_in.as_ref().map(|d| d.len()).or(data_out.map(|d| d.len())).unwrap_or(0);
        if len > MAX_XFER {
            return Err("transferencia demasiado grande");
        }
        // A read that brought less than asked for is only fine when the caller says so.
        let mut whole = true;
        let tag = self.tag;
        self.tag = self.tag.wrapping_add(1);
        let mut cbw = [0u8; 31];
        cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes());
        cbw[4..8].copy_from_slice(&tag.to_le_bytes());
        cbw[8..12].copy_from_slice(&(len as u32).to_le_bytes());
        cbw[12] = if data_in.is_some() && len > 0 { 0x80 } else { 0 };
        cbw[14] = cb.len() as u8;
        cbw[15..15 + cb.len()].copy_from_slice(cb);
        self.buf.slice_mut(0, 31).copy_from_slice(&cbw);
        self.bulk(hc, self.dci_out, 31)?;

        if let Some(d) = data_out {
            self.buf.slice_mut(0, d.len()).copy_from_slice(d);
            if let Err(e) = self.bulk(hc, self.dci_out, d.len()) {
                if !self.stalled {
                    return Err(e);
                }
            }
        }
        if let Some(d) = data_in {
            if !d.is_empty() {
                let got = match self.bulk(hc, self.dci_in, d.len()) {
                    Ok(n) => n,
                    Err(_) if self.stalled => 0, // the status comes all the same
                    Err(e) => return Err(e),
                };
                let n = got.min(d.len());
                whole = n == d.len();
                d[..n].copy_from_slice(self.buf.slice(0, n));
            }
        }
        let got = match self.bulk(hc, self.dci_in, 13) {
            Err(_) if self.stalled => self.bulk(hc, self.dci_in, 13)?,
            r => r?,
        };
        let csw = self.buf.slice(0, 13);
        if got < 13 || u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]) != 0x5342_5355 {
            return Err("respuesta SCSI no válida");
        }
        if u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]) != tag {
            return Err("respuesta SCSI de otro comando");
        }
        match csw[12] {
            0 if !whole && matches!(cb[0], 0x28 | 0x88) => Err("lectura incompleta"),
            0 => Ok(()),
            1 => Err(REFUSED),
            _ => Err("error de fase SCSI"),
        }
    }

    fn scsi_in(&mut self, hc: &mut Xhci, cb: &[u8], out: &mut [u8]) -> Result<(), &'static str> {
        self.scsi(hc, cb, Some(out), None)
    }

    /// READ or WRITE: the 10-byte form, or the 16-byte one (`op` + 0x60) beyond 2^32 blocks.
    fn rw(op: u8, lba: u64, n: u32) -> ([u8; 16], usize) {
        let mut b = [0u8; 16];
        if lba + n as u64 <= u32::MAX as u64 {
            b[0] = op;
            b[2..6].copy_from_slice(&(lba as u32).to_be_bytes());
            b[7..9].copy_from_slice(&(n as u16).to_be_bytes());
            return (b, 10);
        }
        b[0] = op + 0x60;
        b[2..10].copy_from_slice(&lba.to_be_bytes());
        b[10..14].copy_from_slice(&n.to_be_bytes());
        (b, 16)
    }

    /// A read or a write, tried again when it fails: after a reset or a change of power, disks
    /// refuse the first command to tell about it.
    fn insist(&mut self, hc: &mut Xhci, cb: &[u8], mut data_in: Option<&mut [u8]>, data_out: Option<&[u8]>) -> Result<(), &'static str> {
        let mut r = Ok(());
        for _ in 0..3 {
            r = self.scsi(hc, cb, data_in.as_deref_mut(), data_out);
            match r {
                Ok(()) => break,
                Err(REFUSED) => {
                    let mut sense = [0u8; 18];
                    let _ = self.scsi_in(hc, &[0x03, 0, 0, 0, 18, 0], &mut sense);
                }
                // Nobody there any more.
                Err(_) if !hc.port_connected(self.dev.place.port) => break,
                Err(_) => {}
            }
        }
        r
    }

    pub fn read(&mut self, hc: &mut Xhci, lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
        let bs = self.block_size as usize;
        if buf.len() < count as usize * bs || lba + count as u64 > self.blocks {
            return Err("lectura fuera de rango");
        }
        let per = (MAX_XFER / bs) as u32;
        let mut done = 0;
        while done < count {
            let n = (count - done).min(per);
            let off = done as usize * bs;
            let (cb, l) = Self::rw(0x28, lba + done as u64, n);
            self.insist(hc, &cb[..l], Some(&mut buf[off..off + n as usize * bs]), None)?;
            done += n;
        }
        Ok(())
    }

    pub fn write(&mut self, hc: &mut Xhci, lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
        let bs = self.block_size as usize;
        if data.len() < count as usize * bs || lba + count as u64 > self.blocks {
            return Err("escritura fuera de rango");
        }
        let per = (MAX_XFER / bs) as u32;
        let mut done = 0;
        while done < count {
            let n = (count - done).min(per);
            let off = done as usize * bs;
            let (cb, l) = Self::rw(0x2A, lba + done as u64, n);
            self.insist(hc, &cb[..l], None, Some(&data[off..off + n as usize * bs]))?;
            // Test builds only: a slow stick, like the cheap ones.
            if option_env!("ORBYT_SLOW_USB").is_some() {
                let t = timer::uptime_ms();
                while timer::uptime_ms() < t + 150 {
                    core::hint::spin_loop();
                }
            }
            done += n;
        }
        Ok(())
    }
}

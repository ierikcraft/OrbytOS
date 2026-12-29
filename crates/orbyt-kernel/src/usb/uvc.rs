//! Driver de clase de vídeo USB (UVC 1.0/1.1/1.5) para webcams.
//!
//! Lee los descriptores de la cámara, negocia formato (MJPEG o YUY2) con
//! PROBE/COMMIT, activa el alt setting isócrono adecuado (o el endpoint bulk)
//! y reconstruye los frames a partir de los payloads UVC.

use alloc::string::String;
use alloc::vec::Vec;

use super::xhci::{DmaBuf, UsbDevice, Xhci, CC_SHORT_PACKET, CC_SUCCESS};
use crate::serial_println;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixFmt {
    Mjpeg,
    Yuy2,
    /// These three are turned into YUY2 as each frame ends: nobody else sees them.
    Uyvy,
    Nv12,
    I420,
}

impl PixFmt {
    fn named(guid: &[u8]) -> Option<PixFmt> {
        match guid {
            b"YUY2" | b"YUYV" => Some(PixFmt::Yuy2),
            b"UYVY" => Some(PixFmt::Uyvy),
            b"NV12" => Some(PixFmt::Nv12),
            b"I420" | b"IYUV" => Some(PixFmt::I420),
            _ => None,
        }
    }

    /// Bytes of a whole frame, if it is not compressed.
    fn size(self, w: usize, h: usize) -> Option<usize> {
        match self {
            PixFmt::Mjpeg => None,
            PixFmt::Yuy2 | PixFmt::Uyvy => Some(w * h * 2),
            PixFmt::Nv12 | PixFmt::I420 => Some(w * h * 3 / 2),
        }
    }
}

/// An uncompressed frame, as YUY2. `None` if it is short.
fn to_yuy2(fmt: PixFmt, w: usize, h: usize, d: Vec<u8>) -> Option<Vec<u8>> {
    if fmt.size(w, h).is_some_and(|n| d.len() < n) || w < 2 || h < 2 {
        return None;
    }
    match fmt {
        PixFmt::Mjpeg | PixFmt::Yuy2 => Some(d),
        PixFmt::Uyvy => {
            let mut d = d;
            d.chunks_exact_mut(2).for_each(|p| p.swap(0, 1));
            Some(d)
        }
        // The brightness of every point, and then a colour for each four.
        PixFmt::Nv12 | PixFmt::I420 => {
            let (light, colour) = d.split_at(w * h);
            let mut out = Vec::with_capacity(w * h * 2);
            for y in 0..h {
                let row = &light[y * w..][..w];
                for x in 0..w / 2 {
                    let (u, v) = if fmt == PixFmt::Nv12 {
                        let at = y / 2 * w + 2 * x;
                        (at, at + 1)
                    } else {
                        let at = y / 2 * (w / 2) + x;
                        (at, at + w / 2 * (h / 2))
                    };
                    let c = |k: usize| colour.get(k).copied().unwrap_or(128);
                    out.extend_from_slice(&[row[2 * x], c(u), row[2 * x + 1], c(v)]);
                }
            }
            Some(out)
        }
    }
}

/// Checks of what does not need a camera (`ORBYT_HW_SELFTEST` builds).
pub fn self_test() -> bool {
    // 4 x 2: brightness 1 to 8, colours 10, 20 on the left and 30, 40 on the right.
    let want = [1, 10, 2, 20, 3, 30, 4, 40, 5, 10, 6, 20, 7, 30, 8, 40];
    let uyvy: Vec<u8> = want.chunks(2).flat_map(|p| [p[1], p[0]]).collect();
    let light = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let nv12 = [&light[..], &[10, 20, 30, 40]].concat();
    let i420 = [&light[..], &[10, 30, 20, 40]].concat();
    [(PixFmt::Uyvy, uyvy), (PixFmt::Nv12, nv12), (PixFmt::I420, i420)]
        .into_iter()
        .all(|(f, d)| to_yuy2(f, 4, 2, d).as_deref() == Some(&want[..]))
        && to_yuy2(PixFmt::Nv12, 4, 2, light.to_vec()).is_none()
}

#[derive(Clone, Debug)]
pub struct FrameDesc {
    pub fmt: PixFmt,
    pub format_index: u8,
    pub frame_index: u8,
    pub width: u16,
    pub height: u16,
    pub default_interval: u32,
    pub intervals: Vec<u32>,
    pub max_buf: u32,
}

#[derive(Clone, Copy, Debug)]
struct AltEp {
    alt: u8,
    ep_addr: u8,
    attrs: u8,
    wmps: u16,
    interval: u8,
}

impl AltEp {
    fn bytes_per_interval(&self) -> u32 {
        let mps = (self.wmps & 0x7FF) as u32;
        let mult = ((self.wmps >> 11) & 3) as u32;
        mps * (mult + 1)
    }
}

/// Descripción de una webcam encontrada en el bus.
pub struct UvcInfo {
    pub vc_if: u8,
    pub vs_if: u8,
    pub bcd_uvc: u16,
    pub frames: Vec<FrameDesc>,
    alts: Vec<AltEp>,
    /// Endpoint bulk del alt 0 (cámaras que no usan isócrono).
    bulk_ep: Option<AltEp>,
}

fn le16(d: &[u8], o: usize) -> u16 {
    if o + 2 > d.len() {
        return 0;
    }
    u16::from_le_bytes([d[o], d[o + 1]])
}
fn le32(d: &[u8], o: usize) -> u32 {
    if o + 4 > d.len() {
        return 0;
    }
    u32::from_le_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]])
}

/// Analiza el descriptor de configuración. `None` si no es una cámara UVC usable.
pub fn parse(config: &[u8]) -> Option<UvcInfo> {
    // A camera for faces (infrared) often comes first, with formats of its own: the next one, then.
    (0..4).find_map(|skip| parse_from(config, skip))
}

/// The same, leaving out the first `skip` streams.
fn parse_from(config: &[u8], mut skip: usize) -> Option<UvcInfo> {
    let mut vc_if = None;
    let mut vs_if = None;
    let mut bcd = 0x0100u16;
    let mut frames = Vec::new();
    let mut alts = Vec::new();
    let mut bulk_ep = None;
    // Estado del recorrido
    let mut cur_if: Option<(u8, u8, u8, u8)> = None; // (num, alt, class, subclass)
    let mut cur_fmt: Option<(PixFmt, u8)> = None;
    let mut p = 0usize;
    while p + 2 <= config.len() {
        let len = config[p] as usize;
        if len < 2 || p + len > config.len() {
            break;
        }
        let d = &config[p..p + len];
        match d[1] {
            0x04 if len >= 9 => {
                let info = (d[2], d[3], d[5], d[6]);
                cur_if = Some(info);
                if info.2 == 0x0E && info.3 == 0x01 && vs_if.is_none() {
                    vc_if = Some(info.0);
                }
                if info.2 == 0x0E && info.3 == 0x02 && info.1 == 0 && vs_if.is_none() {
                    if skip == 0 {
                        vs_if = Some(info.0);
                    } else {
                        skip -= 1;
                    }
                }
            }
            0x05 if len >= 7 => {
                if let Some((num, alt, class, sub)) = cur_if {
                    if class == 0x0E && sub == 0x02 && Some(num) == vs_if && d[2] & 0x80 != 0 {
                        let ep = AltEp { alt, ep_addr: d[2], attrs: d[3], wmps: le16(d, 4), interval: d[6] };
                        match d[3] & 3 {
                            1 => alts.push(ep),
                            2 if bulk_ep.is_none() => bulk_ep = Some(ep),
                            _ => {}
                        }
                    }
                }
            }
            0x24 if len >= 3 => {
                if let Some((num, _alt, class, sub)) = cur_if {
                    if class == 0x0E && sub == 0x01 && d[2] == 0x01 && len >= 5 {
                        bcd = le16(d, 3);
                    }
                    if class == 0x0E && sub == 0x02 && Some(num) == vs_if {
                        match d[2] {
                            0x04 if len >= 21 => {
                                // VS_FORMAT_UNCOMPRESSED
                                cur_fmt = PixFmt::named(&d[5..9]).map(|f| (f, d[3]));
                            }
                            0x06 if len >= 5 => cur_fmt = Some((PixFmt::Mjpeg, d[3])),
                            0x05 | 0x07 if len >= 26 => {
                                if let Some((fmt, fidx)) = cur_fmt {
                                    let n = d[25] as usize;
                                    let mut intervals = Vec::new();
                                    if n > 0 {
                                        for i in 0..n {
                                            let v = le32(d, 26 + i * 4);
                                            if v != 0 {
                                                intervals.push(v);
                                            }
                                        }
                                    } else {
                                        // Continuo: min, max, paso
                                        let v = le32(d, 26);
                                        if v != 0 {
                                            intervals.push(v);
                                        }
                                    }
                                    frames.push(FrameDesc {
                                        fmt,
                                        format_index: fidx,
                                        frame_index: d[3],
                                        width: le16(d, 5),
                                        height: le16(d, 7),
                                        default_interval: le32(d, 21),
                                        intervals,
                                        max_buf: le32(d, 17),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        p += len;
    }
    let vc_if = vc_if?;
    let vs_if = vs_if?;
    if frames.is_empty() || (alts.is_empty() && bulk_ep.is_none()) {
        return None;
    }
    Some(UvcInfo { vc_if, vs_if, bcd_uvc: bcd, frames, alts, bulk_ep })
}

impl UvcInfo {
    /// Elige el frame más cercano a `want_w`×`want_h`, prefiriendo MJPEG.
    pub fn pick_frame(&self, want_w: u16, want_h: u16) -> Option<FrameDesc> {
        let score = |f: &FrameDesc| -> i64 {
            let dw = (f.width as i64 - want_w as i64).abs();
            let dh = (f.height as i64 - want_h as i64).abs();
            let mut s = dw + dh;
            // Mejor por encima que por debajo de lo pedido para fotos nítidas, pero no enorme.
            if (f.width as i64) < want_w as i64 {
                s += 400;
            }
            if f.fmt != PixFmt::Mjpeg {
                // YUY2 sin comprimir pesa mucho: sólo si no hay MJPEG razonable.
                s += 2000 + (f.width as i64 * f.height as i64) / 200;
            }
            s
        };
        self.frames.iter().min_by_key(|f| score(f)).cloned()
    }

    pub fn summary(&self) -> String {
        let mut s = String::new();
        let mut mj = 0;
        let mut yu = 0;
        for f in &self.frames {
            match f.fmt {
                PixFmt::Mjpeg => mj += 1,
                _ => yu += 1,
            }
        }
        let _ = core::fmt::Write::write_fmt(
            &mut s,
            format_args!(
                "UVC {}.{:02x}, {} modos MJPEG, {} modos sin comprimir, {} alt isócronos{}",
                self.bcd_uvc >> 8,
                self.bcd_uvc & 0xFF,
                mj,
                yu,
                self.alts.len(),
                if self.bulk_ep.is_some() { ", bulk" } else { "" }
            ),
        );
        s
    }
}

// ─────────────────────────── Streaming ───────────────────────────

const ISO_RING: usize = 1024;
const BULK_RING: usize = 64;
const MAX_FRAME: usize = 16 * 1024 * 1024;

pub struct Stream {
    pub frame: FrameDesc,
    pub interval: u32,
    dci: u8,
    ep_addr: u8,
    alt: u8,
    isoch: bool,
    mult: u8,
    td_len: u32,
    stride: usize,
    bufs: DmaBuf,
    pub asm: Assembler,
    pub errors: u64,
}

/// Reconstruye frames completos a partir de los payloads UVC.
pub struct Assembler {
    fmt: PixFmt,
    size: (usize, usize),
    min_len: usize,
    cur: Vec<u8>,
    cur_fid: Option<u8>,
    cur_err: bool,
    pub done: Option<Vec<u8>>,
    pub seq: u64,
    pub payloads: u64,
    pub bytes: u64,
}

fn probe_len(bcd: u16) -> usize {
    if bcd >= 0x0150 {
        48
    } else if bcd >= 0x0110 {
        34
    } else {
        26
    }
}

/// Negocia el formato con la cámara (VS_PROBE/VS_COMMIT) y arranca el streaming.
pub fn start(hc: &mut Xhci, dev: &mut UsbDevice, info: &UvcInfo, want_w: u16, want_h: u16) -> Result<Stream, &'static str> {
    let frame = info.pick_frame(want_w, want_h).ok_or("la cámara no ofrece ningún formato compatible (MJPEG/YUY2)")?;
    // ~30 fps si la cámara lo permite.
    let interval = frame
        .intervals
        .iter()
        .copied()
        .filter(|&i| i >= 333_333)
        .min()
        .unwrap_or(if frame.default_interval != 0 { frame.default_interval } else { 333_333 });
    let vs = info.vs_if as u16;

    // Asegura alt 0 antes de negociar.
    let _ = hc.control_out(dev, 0x01, 0x0B, 0, vs, &[]);

    let mut plen = probe_len(info.bcd_uvc);
    let mut probe = [0u8; 48];
    let mut negotiated = false;
    for _attempt in 0..3 {
        let mut p = [0u8; 48];
        p[0..2].copy_from_slice(&1u16.to_le_bytes()); // bmHint: dwFrameInterval fijo
        p[2] = frame.format_index;
        p[3] = frame.frame_index;
        p[4..8].copy_from_slice(&interval.to_le_bytes());
        match hc.control_out(dev, 0x21, 0x01, 0x0100, vs, &p[..plen]) {
            Ok(_) => {}
            Err(_) => {
                // Algunas cámaras declaran una versión pero usan otro tamaño de estructura.
                plen = match plen {
                    48 => 34,
                    34 => 26,
                    _ => 34,
                };
                continue;
            }
        }
        let mut back = [0u8; 48];
        if hc.control_in(dev, 0xA1, 0x81, 0x0100, vs, &mut back[..plen]).is_ok() {
            probe = back;
        } else {
            probe = p;
        }
        negotiated = true;
        break;
    }
    if !negotiated {
        return Err("la cámara rechazó la negociación de formato (PROBE)");
    }
    hc.control_out(dev, 0x21, 0x01, 0x0200, vs, &probe[..plen])
        .map_err(|_| "la cámara rechazó el formato (COMMIT)")?;

    let max_frame = le32(&probe, 18).max(frame.max_buf).max(frame.width as u32 * frame.height as u32 * 2);
    let max_payload = le32(&probe, 22);
    let frame_fmt = frame.fmt;
    let frame_min = frame.fmt.size(frame.width as usize, frame.height as usize).unwrap_or(128);
    let size = (frame.width as usize, frame.height as usize);
    serial_println!(
        "[UVC] {:?} {}x{} @ {} fps, frame máx {} B, payload máx {} B",
        frame.fmt,
        frame.width,
        frame.height,
        10_000_000 / interval.max(1),
        max_frame,
        max_payload
    );

    if !info.alts.is_empty() {
        // Isócrono: el alt más pequeño que admita el payload negociado (o el mayor).
        let mut alts = info.alts.clone();
        alts.sort_by_key(|a| a.bytes_per_interval());
        let need = max_payload.max(1);
        let ep = alts
            .iter()
            .find(|a| a.bytes_per_interval() >= need)
            .or(alts.last())
            .copied()
            .ok_or("sin endpoint isócrono")?;
        let mps = ep.wmps & 0x7FF;
        let mult = ((ep.wmps >> 11) & 3) as u8;
        let td_len = ep.bytes_per_interval();
        let interval_x = match dev.speed {
            1 => (ep.interval.clamp(1, 16) - 1) + 3, // FS: frames → microframes
            _ => ep.interval.clamp(1, 16) - 1,
        };
        let stride = (td_len as usize).next_power_of_two().max(1024);
        let bufs = DmaBuf::new(stride * ISO_RING, stride).ok_or("sin memoria para los buffers de vídeo")?;
        serial_println!(
            "[UVC] alt {} EP {:#04x}: {} B × {} por intervalo (2^{} µframes)",
            ep.alt,
            ep.ep_addr,
            mps,
            mult + 1,
            interval_x
        );
        let dci = hc.add_endpoint(dev, ep.ep_addr, 5, mps, mult, interval_x, td_len, ISO_RING)?;
        if let Err(e) = hc.control_out(dev, 0x01, 0x0B, ep.alt as u16, vs, &[]) {
            hc.drop_endpoint(dev, dci);
            return Err(e);
        }
        let mut st = Stream {
            frame,
            interval,
            dci,
            ep_addr: ep.ep_addr,
            alt: ep.alt,
            isoch: true,
            mult,
            td_len,
            stride,
            bufs,
            asm: Assembler::new(frame_fmt, size, frame_min, max_frame as usize),
            errors: 0,
        };
        st.prime(hc, dev);
        Ok(st)
    } else {
        let ep = info.bulk_ep.ok_or("sin endpoint de vídeo")?;
        let mps = ep.wmps & 0x7FF;
        let td_len = max_payload.clamp(mps as u32, 65536).max(512);
        let stride = (td_len as usize).next_power_of_two();
        let bufs = DmaBuf::new(stride * BULK_RING, stride).ok_or("sin memoria para los buffers de vídeo")?;
        let dci = hc.add_endpoint(dev, ep.ep_addr, 6, mps, 0, 0, 0, BULK_RING)?;
        serial_println!("[UVC] bulk EP {:#04x}: transferencias de {} B", ep.ep_addr, td_len);
        let mut st = Stream {
            frame,
            interval,
            dci,
            ep_addr: ep.ep_addr,
            alt: 0,
            isoch: false,
            mult: 0,
            td_len,
            stride,
            bufs,
            asm: Assembler::new(frame_fmt, size, frame_min, max_frame as usize),
            errors: 0,
        };
        st.prime(hc, dev);
        Ok(st)
    }
}

pub fn stop(hc: &mut Xhci, dev: &mut UsbDevice, info: &UvcInfo, st: Stream) {
    // Detiene primero el anillo para que el controlador deje de pedir datos.
    hc.drop_endpoint(dev, st.dci);
    if st.isoch {
        // Isócrono: volver al alt setting 0 apaga el flujo (UVC 1.5, §2.4.3).
        let _ = hc.control_out(dev, 0x01, 0x0B, 0, info.vs_if as u16, &[]);
    } else {
        // Bulk: el fin del flujo se indica con CLEAR_FEATURE(ENDPOINT_HALT) sobre el
        // endpoint de vídeo (UVC 1.5, §4.3.1.1). Sin esto la cámara sigue capturando.
        let _ = hc.control_out(dev, 0x02, 0x01, 0, st.ep_addr as u16, &[]);
        // Algunas cámaras bulk también esperan volver a alt 0.
        let _ = hc.control_out(dev, 0x01, 0x0B, 0, info.vs_if as u16, &[]);
    }
    let _ = st.alt;
    drop(st);
}

impl Stream {
    fn enqueue_one(&mut self, dev: &mut UsbDevice) {
        let ring = match dev.rings[self.dci as usize].as_mut() {
            Some(r) => r,
            None => return,
        };
        let idx = ring.enq;
        let p = self.bufs.phys() + (idx * self.stride) as u64;
        let (dw2, dw3) = if self.isoch {
            Xhci::trb_isoch(self.td_len, self.mult)
        } else {
            Xhci::trb_normal(self.td_len)
        };
        ring.push(p as u32, (p >> 32) as u32, dw2, dw3);
    }

    /// Llena el anillo (deja un hueco) y toca el timbre.
    fn prime(&mut self, hc: &mut Xhci, dev: &mut UsbDevice) {
        let n = dev.rings[self.dci as usize].as_ref().map(|r| r.n).unwrap_or(0);
        for _ in 0..n.saturating_sub(2) {
            self.enqueue_one(dev);
        }
        hc.ring_doorbell(dev.slot, self.dci);
    }

    /// Procesa los eventos de transferencia pendientes. Devuelve `true` si hay frame nuevo.
    pub fn pump(&mut self, hc: &mut Xhci, dev: &mut UsbDevice) -> bool {
        let before = self.asm.seq;
        let mut requeued = 0usize;
        let mut budget = 4096;
        while budget > 0 {
            budget -= 1;
            let e = match hc.next_transfer_event() {
                Some(e) => e,
                None => break,
            };
            if e.slot() != dev.slot || e.ep() != self.dci {
                continue;
            }
            let idx = match dev.rings[self.dci as usize].as_ref().and_then(|r| r.index_of(e.ptr)) {
                Some(i) => i,
                None => continue,
            };
            let code = e.code();
            if code == CC_SUCCESS || code == CC_SHORT_PACKET {
                let got = (self.td_len as usize).saturating_sub(e.residual() as usize);
                if got > 0 {
                    let off = idx * self.stride;
                    let data = self.bufs.slice(off, got);
                    self.asm.payload(data);
                }
            } else {
                self.errors += 1;
                // Missed service / overrun: el frame en curso queda corrupto.
                if code != 23 {
                    self.asm.cur_err = true;
                }
            }
            self.enqueue_one(dev);
            requeued += 1;
        }
        if requeued > 0 {
            hc.ring_doorbell(dev.slot, self.dci);
        }
        self.asm.seq != before
    }
}

impl Assembler {
    fn new(fmt: PixFmt, size: (usize, usize), min_len: usize, cap: usize) -> Self {
        Self { fmt, size, min_len, cur: Vec::with_capacity(cap), cur_fid: None, cur_err: false, done: None, seq: 0, payloads: 0, bytes: 0 }
    }

    fn payload(&mut self, d: &[u8]) {
        if d.len() < 2 {
            return;
        }
        let hl = d[0] as usize;
        if hl < 2 || hl > d.len() {
            return;
        }
        let info = d[1];
        let fid = info & 1;
        let eof = info & 2 != 0;
        let err = info & 0x40 != 0;
        self.payloads += 1;
        if let Some(prev) = self.cur_fid {
            if prev != fid && !self.cur.is_empty() {
                self.finish();
            }
        }
        self.cur_fid = Some(fid);
        if err {
            self.cur_err = true;
        }
        let body = &d[hl..];
        if !body.is_empty() {
            self.bytes += body.len() as u64;
            if self.cur.len() + body.len() > MAX_FRAME {
                self.cur.clear();
                self.cur_err = true;
            } else {
                self.cur.extend_from_slice(body);
            }
        }
        if eof {
            self.finish();
        }
    }

    fn finish(&mut self) {
        let ok = !self.cur_err
            && self.cur.len() >= self.min_len
            && match self.fmt {
                PixFmt::Mjpeg => self.cur[0] == 0xFF && self.cur[1] == 0xD8,
                _ => true,
            };
        if ok {
            let cap = self.cur.capacity();
            let frame = core::mem::replace(&mut self.cur, Vec::with_capacity(cap));
            if let Some(f) = to_yuy2(self.fmt, self.size.0, self.size.1, frame) {
                self.done = Some(f);
                self.seq += 1;
            }
        } else {
            self.cur.clear();
        }
        self.cur_err = false;
    }
}

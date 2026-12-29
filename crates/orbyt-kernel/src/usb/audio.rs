//! USB speakers and headsets (USB Audio Class 1 and 2), playback only.
//!
//! While one is plugged in it takes the place of the sound card: `hda` keeps mixing what
//! programs play and this driver carries it, 48 kHz stereo, over an isochronous endpoint. The
//! timer tick keeps some 50 ms queued, so the sound does not depend on the UI loop.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use super::xhci::{DmaBuf, Event, UsbDevice, Xhci};
use crate::{hda, serial_println};

pub(super) static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Whether the sound goes to a USB device.
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

const RING: usize = 1024;
/// Frames kept queued (48 per ms).
const AHEAD: usize = 48 * 50;

#[derive(Clone, Copy, Debug)]
pub struct AudioIf {
    v2: bool,
    ctrl: u8,
    iface: u8,
    alt: u8,
    ep: u8,
    mps: u16,
    interval: u8,
    channels: u8,
    /// Bytes per sample (2, 3 or 4).
    size: u8,
    clock: u8,
}

/// The best playback format of a device: 48 kHz, stereo if possible, 16 bits if possible.
pub fn parse(config: &[u8]) -> Option<AudioIf> {
    let mut found: Vec<AudioIf> = Vec::new();
    let mut clock = 0u8;
    let (mut ctrl, mut v2) = (0u8, false);
    // Interface being read: (number, setting), channels, bytes per sample, plays at 48 kHz.
    let mut cur = (0u8, 0u8);
    let (mut class, mut ch, mut size, mut ok) = ((0u8, 0u8), 0u8, 0u8, false);
    for d in super::descriptors(config) {
        match d[1] {
            4 if d.len() >= 9 => {
                cur = (d[2], d[3]);
                class = (d[5], d[6]);
                (ch, size, ok) = (0, 0, false);
                if class == (1, 1) {
                    (ctrl, v2) = (d[2], d[7] == 0x20);
                }
            }
            0x24 if class == (1, 1) && v2 && d.len() >= 8 && d[2] == 0x0A && clock == 0 => clock = d[3],
            0x24 if class == (1, 2) && v2 && d.len() >= 16 && d[2] == 1 => ch = d[10],
            0x24 if class == (1, 2) && v2 && d.len() >= 6 && d[2] == 2 && d[3] == 1 => (size, ok) = (d[4], true),
            0x24 if class == (1, 2) && !v2 && d.len() >= 8 && d[2] == 2 && d[3] == 1 => {
                (ch, size) = (d[4], d[5]);
                let rate = |i: usize| d.get(8 + 3 * i..11 + 3 * i).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], 0]));
                ok = match d[7] {
                    0 => (rate(0)..=rate(1)).contains(&hda::RATE),
                    n => (0..n as usize).any(|i| rate(i) == hda::RATE),
                };
            }
            // Isochronous, towards the device, for data (not feedback).
            5 if class == (1, 2) && d.len() >= 7 && d[2] & 0x80 == 0 && d[3] & 3 == 1 => {
                if ok && (1..=2).contains(&ch) && (2..=4).contains(&size) {
                    let mps = u16::from_le_bytes([d[4], d[5]]) & 0x7FF;
                    found.push(AudioIf { v2, ctrl, iface: cur.0, alt: cur.1, ep: d[2], mps, interval: d[6], channels: ch, size, clock });
                }
            }
            _ => {}
        }
    }
    found.into_iter().max_by_key(|a| (a.channels, core::cmp::Reverse(a.size)))
}

pub struct Speaker {
    pub hc: usize,
    pub dev: UsbDevice,
    dci: u8,
    fmt: AudioIf,
    /// Frames in each transfer, and transfers between completion events.
    frames: usize,
    every: usize,
    stride: usize,
    buf: DmaBuf,
    /// First transfer not yet known to be played, and how many are queued.
    tail: usize,
    queued: usize,
    errors: u32,
}

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice, a: AudioIf) -> Result<Speaker, (UsbDevice, &'static str)> {
    match prepare(hc, &mut dev, &a) {
        Ok((dci, frames, stride, buf)) => {
            serial_println!(
                "[OK] Audio USB {}: {} canal(es), {} bits, 48 kHz ({} muestras por envío)",
                if a.v2 { 2 } else { 1 }, a.channels, a.size * 8, frames
            );
            hda::set_usb_sink(true);
            ACTIVE.store(true, Ordering::Release);
            Ok(Speaker { hc: h, dev, dci, fmt: a, frames, every: (48 / frames).max(1), stride, buf, tail: 0, queued: 0, errors: 0 })
        }
        Err(e) => Err((dev, e)),
    }
}

fn prepare(hc: &mut Xhci, dev: &mut UsbDevice, a: &AudioIf) -> Result<(u8, usize, usize, DmaBuf), &'static str> {
    let cfg = dev.config.get(5).copied().unwrap_or(1);
    let step = a.interval.clamp(1, 8) - 1;
    // Low and full speed count milliseconds; the rest, eighths.
    let eighths = if dev.speed <= 2 { 8usize << step } else { 1 << step };
    let frames = 6 * eighths;
    let bytes = frames * a.channels as usize * a.size as usize;
    if bytes > a.mps as usize || frames > 480 {
        return Err("audio USB: 48 kHz no cabe en su endpoint");
    }
    hc.control_out(dev, 0x00, 0x09, cfg as u16, 0, &[])?;
    let rate = hda::RATE.to_le_bytes();
    if a.v2 {
        let _ = hc.control_out(dev, 0x21, 1, 0x0100, (a.clock as u16) << 8 | a.ctrl as u16, &rate);
    }
    let interval = eighths.trailing_zeros() as u8;
    let dci = hc.add_endpoint(dev, a.ep, 1, a.mps, 0, interval, bytes as u32, RING)?;
    hc.control_out(dev, 0x01, 0x0B, a.alt as u16, a.iface as u16, &[])?;
    if !a.v2 {
        // Devices with a single rate refuse this, harmlessly.
        let _ = hc.control_out(dev, 0x22, 1, 0x0100, a.ep as u16, &rate[..3]);
    }
    // Its own mute switches off; the volume is applied in software.
    let units: Vec<u8> = super::descriptors(&dev.config).filter(|d| d[1] == 0x24 && d.len() >= 7 && d[2] == 6).map(|d| d[3]).collect();
    for u in units.into_iter().take(8) {
        let _ = hc.control_out(dev, 0x21, 1, 0x0100, (u as u16) << 8 | a.ctrl as u16, &[0]);
    }
    let stride = bytes.next_power_of_two();
    let buf = DmaBuf::new(stride * RING, 64 * 1024).ok_or("sin memoria")?;
    Ok((dci, frames, stride, buf))
}

impl Speaker {
    pub fn owns(&self, slot: u8, ep: u8) -> bool {
        self.dev.slot == slot && self.dci == ep
    }

    pub fn on_event(&mut self, e: &Event) {
        let Some(i) = self.dev.rings[self.dci as usize].as_ref().and_then(|r| r.index_of(e.ptr)) else { return };
        if e.code() != 1 && e.code() != 13 {
            self.errors += 1;
        }
        // The ring's last entry is its link.
        let n = RING - 1;
        let done = (i + n - self.tail) % n + 1;
        if e.ptr != 0 && done <= self.queued {
            self.tail = (i + 1) % n;
            self.queued -= done;
            hda::usb_played((done * self.frames) as u64);
        }
    }

    /// Queues sound up to `AHEAD`. Runs on the timer tick.
    pub fn feed(&mut self, hc: &mut Xhci) {
        let mut pcm = [[0i16; 2]; 480];
        let mut any = false;
        while self.queued * self.frames < AHEAD && self.queued < RING - 8 {
            let pcm = &mut pcm[..self.frames];
            hda::pull(pcm, (self.queued * self.frames) as u64);
            let Some(r) = self.dev.rings[self.dci as usize].as_mut() else { return };
            let at = r.enq * self.stride;
            let (ch, size) = (self.fmt.channels as usize, self.fmt.size as usize);
            let out = self.buf.slice_mut(at, self.frames * ch * size);
            for (f, o) in pcm.iter().zip(out.chunks_exact_mut(ch * size)) {
                let one = [((f[0] as i32 + f[1] as i32) / 2) as i16];
                let s: &[i16] = if ch == 1 { &one } else { f };
                for (v, o) in s.iter().zip(o.chunks_exact_mut(size)) {
                    // Samples sit at the top of wider ones.
                    o.copy_from_slice(&((*v as i32) << 16).to_le_bytes()[4 - size..]);
                }
            }
            let p = self.buf.phys() + at as u64;
            let ioc = (r.enq % self.every == self.every - 1 || r.enq == RING - 2) as u32;
            // Isochronous, as soon as possible, event only now and then.
            r.push(p as u32, (p >> 32) as u32, (self.frames * ch * size) as u32, super::xhci::TRB_ISOCH << 10 | 1 << 31 | ioc << 5);
            self.queued += 1;
            any = true;
        }
        if any {
            hc.ring_doorbell(self.dev.slot, self.dci);
        }
    }
}

/// See `net::self_test`.
pub fn self_test() -> bool {
    // A headset: control interface 0, playback on interface 1 setting 1, 44.1 and 48 kHz.
    let headset: [u8; 9 + 9 + 9 + 9 + 7 + 14 + 9] = [
        9, 2, 66, 0, 2, 1, 0, 0x80, 50, 9, 4, 0, 0, 0, 1, 1, 0, 0, 9, 4, 1, 0, 0, 1, 2, 0, 0, 9, 4, 1, 1, 1, 1, 2, 0, 0,
        7, 0x24, 1, 1, 1, 1, 0, 14, 0x24, 2, 1, 2, 2, 16, 2, 0x44, 0xAC, 0, 0x80, 0xBB, 0, 9, 5, 0x01, 9, 192, 0, 1, 0, 0,
    ];
    parse(&headset).is_some_and(|a| !a.v2 && (a.iface, a.alt, a.ep, a.mps, a.channels, a.size) == (1, 1, 1, 192, 2, 2))
}

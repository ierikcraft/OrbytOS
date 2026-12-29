//! USB hubs (2.0 and 3.x). A hub is one more device: its ports are switched on, reset and
//! watched with control requests, and its interrupt endpoint says when something changed.

use super::xhci::{DmaBuf, Place, UsbDevice, Xhci};
use crate::timer;

const PORT_RESET: u16 = 4;
const PORT_POWER: u16 = 8;
const C_CONNECTION: u16 = 16;
const C_RESET: u16 = 20;

pub struct Hub {
    pub hc: usize,
    pub dev: UsbDevice,
    pub ports: u8,
    dci: u8,
    mps: u16,
    buf: DmaBuf,
    errors: u8,
    /// Some port changed: look at them all.
    pub dirty: bool,
}

pub fn start(hc: &mut Xhci, h: usize, mut dev: UsbDevice) -> Result<Hub, (UsbDevice, &'static str)> {
    match prepare(hc, &mut dev) {
        Ok((ports, dci, mps, buf)) => {
            // `listen` follows the first look at its ports.
            Ok(Hub { hc: h, dev, ports, dci, mps, buf, errors: 0, dirty: true })
        }
        Err(e) => Err((dev, e)),
    }
}

fn prepare(hc: &mut Xhci, dev: &mut UsbDevice) -> Result<(u8, u8, u16, DmaBuf), &'static str> {
    let cfg = dev.config.get(5).copied().unwrap_or(1);
    hc.control_out(dev, 0x00, 0x09, cfg as u16, 0, &[])?;
    let ss = dev.speed >= 4;
    let mut d = [0u8; 12];
    let n = hc.control_in(dev, 0xA0, 6, if ss { 0x2A00 } else { 0x2900 }, 0, &mut d)?;
    if n < 7 {
        return Err("descriptor de hub no válido");
    }
    let ports = d[2].clamp(1, 15);
    let ep = super::descriptors(&dev.config)
        .find(|e| e[1] == 5 && e.len() >= 7 && e[2] & 0x80 != 0 && e[3] & 3 == 3)
        .map(|e| (e[2], u16::from_le_bytes([e[4], e[5]]) & 0x7FF, e[6]))
        .ok_or("hub sin endpoint de avisos")?;
    let mps = ep.1.clamp(1, 64);
    let dci = hc.add_endpoint(dev, ep.0, 7, mps, 0, super::hid::xhci_interval(dev.speed, ep.2), mps as u32, 16)?;
    hc.mark_hub(dev, ports, if dev.speed == 3 { (d[3] >> 5) & 3 } else { 0 })?;
    if ss {
        // SET_HUB_DEPTH: which digit of the route string is this hub's.
        hc.control_out(dev, 0x20, 12, dev.place.depth as u16, 0, &[])?;
    }
    for p in 1..=ports {
        let _ = hc.control_out(dev, 0x23, 3, PORT_POWER, p as u16, &[]);
    }
    wait((d[5] as u64 * 2).clamp(100, 500));
    let buf = DmaBuf::new(64, 64).ok_or("sin memoria")?;
    Ok((ports, dci, mps, buf))
}

fn wait(ms: u64) {
    let t = timer::uptime_ms();
    while timer::uptime_ms() < t + ms {
        core::hint::spin_loop();
    }
}

impl Hub {
    fn queue(&mut self, hc: &mut Xhci) {
        let p = self.buf.phys();
        let (a, b) = Xhci::trb_normal(self.mps as u32);
        if let Some(r) = self.dev.rings[self.dci as usize].as_mut() {
            r.push(p as u32, (p >> 32) as u32, a, b);
            hc.ring_doorbell(self.dev.slot, self.dci);
        }
    }

    pub fn owns(&self, slot: u8, ep: u8) -> bool {
        self.dev.slot == slot && self.dci == ep
    }

    /// The hub answered: something changed. It is asked again once the ports were looked at.
    pub fn on_event(&mut self, code: u8) {
        if code == 1 || code == 13 {
            self.errors = 0;
            self.dirty = true;
        } else {
            self.errors = self.errors.saturating_add(1);
            self.dirty = self.errors < 5;
        }
    }

    pub fn listen(&mut self, hc: &mut Xhci) {
        self.dirty = false;
        if self.errors > 0 {
            hc.recover_endpoint(&mut self.dev, self.dci);
        }
        self.queue(hc);
    }

    /// (status, changes) of a port.
    fn status(&mut self, hc: &mut Xhci, port: u8) -> Option<(u16, u16)> {
        let mut b = [0u8; 4];
        let n = hc.control_in(&mut self.dev, 0xA3, 0, 0, port as u16, &mut b).ok()?;
        (n == 4).then(|| (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
    }

    fn clear(&mut self, hc: &mut Xhci, port: u8, feature: u16) {
        let _ = hc.control_out(&mut self.dev, 0x23, 1, feature, port as u16, &[]);
    }

    /// Acknowledges a port's changes. (something is connected, the connection changed)
    pub fn check(&mut self, hc: &mut Xhci, port: u8) -> Option<(bool, bool)> {
        let (st, ch) = self.status(hc, port)?;
        for bit in 0..8 {
            if ch & (1 << bit) != 0 {
                // USB 3 numbers the changes after the fifth differently.
                let f = match bit {
                    5 if self.dev.speed >= 4 => 29,
                    6 if self.dev.speed >= 4 => 25,
                    7 if self.dev.speed >= 4 => 26,
                    b => C_CONNECTION + b,
                };
                self.clear(hc, port, f);
            }
        }
        Some((st & 1 != 0, ch & 1 != 0))
    }

    /// Resets a port and tells where (and how fast) the device on it is.
    pub fn reset(&mut self, hc: &mut Xhci, port: u8) -> Result<Place, &'static str> {
        hc.control_out(&mut self.dev, 0x23, 3, PORT_RESET, port as u16, &[])?;
        let mut st = 0;
        for i in 0.. {
            wait(10);
            let (s, ch) = self.status(hc, port).ok_or("el hub no responde")?;
            st = s;
            if ch & (1 << 4) != 0 {
                break;
            }
            if i > 80 {
                return Err("el reset del puerto del hub no termina");
            }
        }
        self.clear(hc, port, C_RESET);
        wait(15);
        if st & 2 == 0 {
            return Err("el puerto del hub no se habilita");
        }
        let up = self.dev.place;
        let speed = if self.dev.speed >= 4 {
            self.dev.speed
        } else if st & (1 << 9) != 0 {
            2
        } else if st & (1 << 10) != 0 {
            3
        } else {
            1
        };
        Ok(Place {
            port: up.port,
            route: up.route | (port as u32) << (4 * up.depth as u32),
            depth: up.depth + 1,
            speed,
            tt: match (speed, self.dev.speed) {
                (1 | 2, 3) => Some((self.dev.slot, port)),
                (1 | 2, _) => up.tt,
                _ => None,
            },
        })
    }

    /// Where a device on `port` is, whatever it is.
    pub fn place_of(&self, port: u8) -> Place {
        let up = self.dev.place;
        Place { port: up.port, route: up.route | (port as u32) << (4 * up.depth as u32), depth: up.depth + 1, ..Place::default() }
    }
}

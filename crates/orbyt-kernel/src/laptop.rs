//! What makes a computer a laptop: battery, screen brightness, special keys, lid and power
//! button. Each maker wires them its own way and explains it in the ACPI tables, whose programs
//! run here (`aml.rs`), on a thread of their own. The same programs tell exactly where the
//! touchpad hangs, for `i2c_hid.rs`.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

use crate::aml::{self, Hw, Machine, Node, Val};
use crate::io::{inb, inl, inw, outb, outl, outw};
use crate::memory::SpinLock;
use crate::{acpi, backlight, pci, serial_println, thread, timer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Special {
    VolumeUp = 1,
    VolumeDown,
    Mute,
    BrightnessUp,
    BrightnessDown,
    Power,
    Wireless,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// Plugged into the wall.
    pub plugged: bool,
    /// Minutes left, to empty or to full, if they are known.
    pub minutes: Option<u32>,
}

/// A "HID over I2C" device: a touchpad or a touch screen.
#[derive(Clone, Debug)]
pub struct HidPlace {
    pub path: String,
    pub address: u16,
    /// Where its description is.
    pub register: Option<u16>,
    /// PCI slot and function of its I2C controller, or its address in memory.
    pub pci: Option<(u8, u8)>,
    pub base: Option<u32>,
}

static KEYS: [AtomicU8; 16] = [const { AtomicU8::new(0) }; 16];
static KEY_IN: AtomicU32 = AtomicU32::new(0);
static KEY_OUT: AtomicU32 = AtomicU32::new(0);
static BATTERY: SpinLock<Option<Battery>> = SpinLock::new(None);
static HIDS: SpinLock<Vec<HidPlace>> = SpinLock::new(Vec::new());
static HIDS_READY: AtomicBool = AtomicBool::new(false);
static SUMMARY: SpinLock<String> = SpinLock::new(String::new());
/// Brightness asked for, for the screens that only the firmware can dim.
static WANT: AtomicU8 = AtomicU8::new(0xFF);
static BY_FIRMWARE: AtomicBool = AtomicBool::new(false);
static CLOSED: AtomicBool = AtomicBool::new(false);

/// A special key was pressed. Also from interrupts.
pub fn press(k: Special) {
    let i = KEY_IN.fetch_add(1, Ordering::AcqRel) as usize % KEYS.len();
    KEYS[i].store(k as u8, Ordering::Release);
}

/// A key of the "consumer" page of a USB or Bluetooth keyboard.
pub fn press_usage(usage: u16) {
    press(match usage {
        0xE9 => Special::VolumeUp,
        0xEA => Special::VolumeDown,
        0xE2 => Special::Mute,
        0x6F => Special::BrightnessUp,
        0x70 => Special::BrightnessDown,
        _ => return,
    });
}

pub fn take_key() -> Option<Special> {
    let out = KEY_OUT.load(Ordering::Relaxed);
    if out == KEY_IN.load(Ordering::Acquire) {
        return None;
    }
    let k = KEYS[out as usize % KEYS.len()].swap(0, Ordering::AcqRel);
    KEY_OUT.store(out.wrapping_add(1), Ordering::Relaxed);
    use Special::*;
    [VolumeUp, VolumeDown, Mute, BrightnessUp, BrightnessDown, Power, Wireless].into_iter().find(|&x| x as u8 == k)
}

pub fn battery() -> Option<Battery> {
    *BATTERY.lock()
}

/// Whether the light of the screen can be changed, not only its colours.
pub fn has_brightness() -> bool {
    backlight::present() || BY_FIRMWARE.load(Ordering::Acquire)
}

/// 0 to 100; 0 is the lowest that can still be read.
pub fn set_brightness(percent: u8) {
    let p = percent.min(100);
    if WANT.swap(p, Ordering::AcqRel) != p && !CLOSED.load(Ordering::Acquire) {
        backlight::set(p);
    }
}

pub fn summary() -> String {
    SUMMARY.lock().clone()
}

/// Touchpads and touch screens the ACPI describes, waiting a little for its programs to say.
pub fn hid_places() -> Vec<HidPlace> {
    let t0 = timer::uptime_ms();
    while !HIDS_READY.load(Ordering::Acquire) && timer::uptime_ms() < t0 + 5_000 {
        thread::sleep_ms(5);
    }
    HIDS.lock().clone()
}

/// Starts reading the tables. Once, at boot.
pub fn init() {
    if thread::spawn("acpi", main).is_err() {
        HIDS_READY.store(true, Ordering::Release);
    }
}

// ---- the hardware the programs use ----

struct Ports {
    /// Ports of the keyboard controller: data and orders.
    ec: (u16, u16),
    ec_failures: u32,
}

const EC_FULL: u8 = 1;
const EC_BUSY: u8 = 2;
const EC_EVENT: u8 = 0x20;

impl Ports {
    fn ec_wait(&mut self, bit: u8, on: bool) -> bool {
        let t0 = timer::now_ns();
        loop {
            if (unsafe { inb(self.ec.1) } & bit != 0) == on {
                return true;
            }
            let t = timer::now_ns().saturating_sub(t0);
            if t > 200_000_000 {
                self.ec_failures += 1;
                return false;
            }
            if t > 1_000_000 {
                thread::sleep_ms(1);
            }
        }
    }
    fn ec_order(&mut self, order: u8, data: &[u8]) -> bool {
        if self.ec_failures > 20 || !self.ec_wait(EC_BUSY, false) {
            return false;
        }
        unsafe {
            // An answer nobody took.
            if inb(self.ec.1) & EC_FULL != 0 {
                inb(self.ec.0);
            }
            outb(self.ec.1, order);
        }
        for &d in data {
            if !self.ec_wait(EC_BUSY, false) {
                return false;
            }
            unsafe { outb(self.ec.0, d) };
        }
        true
    }
    fn ec_answer(&mut self) -> Option<u8> {
        self.ec_wait(EC_FULL, true).then(|| unsafe { inb(self.ec.0) })
    }
    fn ec_status(&self) -> u8 {
        unsafe { inb(self.ec.1) }
    }
    /// Which key or event it has.
    fn ec_event(&mut self) -> u8 {
        if self.ec_order(0x84, &[]) { self.ec_answer().unwrap_or(0) } else { 0 }
    }
}

fn reach(at: u64, bytes: u8) -> bool {
    crate::paging::is_mapped(at) && crate::paging::is_mapped(at + bytes as u64 - 1) || crate::paging::map_mmio(at, bytes as u64)
}

impl Hw for Ports {
    fn mem_read(&mut self, at: u64, bytes: u8) -> u64 {
        if at < 0x400 || !reach(at, bytes) {
            return 0;
        }
        unsafe {
            match bytes {
                1 => (at as *const u8).read_volatile() as u64,
                2 if at % 2 == 0 => (at as *const u16).read_volatile() as u64,
                4 if at % 4 == 0 => (at as *const u32).read_volatile() as u64,
                8 if at % 8 == 0 => (at as *const u64).read_volatile(),
                n => (0..n as u64).fold(0, |v, i| v | (((at + i) as *const u8).read_volatile() as u64) << (8 * i)),
            }
        }
    }
    fn mem_write(&mut self, at: u64, bytes: u8, v: u64) {
        if at < 0x400 || !reach(at, bytes) {
            return;
        }
        unsafe {
            match bytes {
                1 => (at as *mut u8).write_volatile(v as u8),
                2 if at % 2 == 0 => (at as *mut u16).write_volatile(v as u16),
                4 if at % 4 == 0 => (at as *mut u32).write_volatile(v as u32),
                8 if at % 8 == 0 => (at as *mut u64).write_volatile(v),
                n => (0..n as u64).for_each(|i| ((at + i) as *mut u8).write_volatile((v >> (8 * i)) as u8)),
            }
        }
    }
    fn io_read(&mut self, port: u16, bytes: u8) -> u32 {
        unsafe {
            match bytes {
                1 => inb(port) as u32,
                2 => inw(port) as u32,
                _ => inl(port),
            }
        }
    }
    fn io_write(&mut self, port: u16, bytes: u8, v: u32) {
        unsafe {
            match bytes {
                1 => outb(port, v as u8),
                2 => outw(port, v as u16),
                _ => outl(port, v),
            }
        }
    }
    fn pci_read(&mut self, bus: u8, dev: u8, func: u8, at: u16, bytes: u8) -> u32 {
        if at > 0xFF {
            return 0;
        }
        let v = unsafe { pci::read_config(bus, dev, func, at as u8 & 0xFC) } >> (8 * (at & 3));
        if bytes >= 4 { v } else { v & ((1 << (8 * bytes)) - 1) }
    }
    fn pci_write(&mut self, bus: u8, dev: u8, func: u8, at: u16, bytes: u8, v: u32) {
        if at > 0xFF {
            return;
        }
        let shift = 8 * (at & 3);
        let mask = if bytes >= 4 { u32::MAX } else { ((1 << (8 * bytes)) - 1) << shift };
        unsafe {
            let old = pci::read_config(bus, dev, func, at as u8 & 0xFC);
            pci::write_config(bus, dev, func, at as u8 & 0xFC, old & !mask | v << shift & mask);
        }
    }
    fn ec_read(&mut self, at: u8) -> u8 {
        if self.ec_order(0x80, &[at]) { self.ec_answer().unwrap_or(0xFF) } else { 0xFF }
    }
    fn ec_write(&mut self, at: u8, v: u8) {
        self.ec_order(0x81, &[at, v]);
    }
    fn cmos_read(&mut self, _: u8) -> u8 {
        // The clock is being read by others at the same time.
        0
    }
    fn sleep_us(&mut self, us: u64) {
        if us >= 1000 {
            return thread::sleep_ms(us / 1000);
        }
        let t0 = timer::now_ns();
        while timer::now_ns() < t0 + us * 1000 {
            core::hint::spin_loop();
        }
    }
    fn now_us(&mut self) -> u64 {
        timer::now_ns() / 1000
    }
}

// ---- the thread ----

type M = Machine<Ports>;

fn main() {
    let t0 = timer::uptime_ms();
    let mut m = Machine::new(Ports { ec: (0x62, 0x66), ec_failures: 0 });
    let tables = acpi::aml_tables();
    for t in &tables {
        m.load(t);
    }
    if m.errors > 0 {
        serial_println!("[INFO] ACPI: {} partes sin entender ({} {})", m.errors, m.last_error.unwrap_or(""), m.missing);
    }
    let found = Found::look(&mut m);
    prepare(&mut m, &found);
    find_hids(&mut m, &found);
    HIDS_READY.store(true, Ordering::Release);
    serial_println!(
        "[OK] ACPI: {} tablas, {} nombres; {} batería(s), {} HID en I2C, controlador {} ({} ms)",
        tables.len(),
        m.len(),
        found.batteries.len(),
        found.hids.len(),
        if found.ec.is_some() { "sí" } else { "no" },
        timer::uptime_ms() - t0
    );
    drop(tables);
    backlight::init();
    // What the settings asked for while this was not known yet.
    let want = WANT.load(Ordering::Acquire);
    if want <= 100 {
        backlight::set(want);
    }
    let mut light = Light::find(&mut m, &found);
    live(&mut m, &found, &mut light)
}

#[derive(Default)]
struct Found {
    ec: Option<Node>,
    batteries: Vec<Node>,
    mains: Option<Node>,
    lid: Option<Node>,
    button: Option<Node>,
    hids: Vec<Node>,
    screens: Vec<Node>,
    roots: Vec<Node>,
}

impl Found {
    fn look(m: &mut M) -> Self {
        let mut f = Self::default();
        for n in m.devices() {
            if m.child(n, "_BCM").is_some() && m.child(n, "_BCL").is_some() {
                f.screens.push(n);
            }
            if m.child(n, "_HID").is_none() && m.child(n, "_CID").is_none() {
                continue;
            }
            if m.is(n, &["PNP0A08", "PNP0A03"]) {
                f.roots.push(n);
            } else if m.is(n, &["PNP0C09"]) {
                f.ec = f.ec.or(Some(n));
            } else if m.is(n, &["PNP0C0A"]) {
                f.batteries.push(n);
            } else if m.is(n, &["ACPI0003"]) {
                f.mains = f.mains.or(Some(n));
            } else if m.is(n, &["PNP0C0D"]) {
                f.lid = f.lid.or(Some(n));
            } else if m.is(n, &["PNP0C0C"]) {
                f.button = f.button.or(Some(n));
            } else if m.is(n, &["PNP0C50", "ACPI0C50"]) {
                f.hids.push(n);
            }
        }
        f
    }
}

/// What a system does with the programs before asking them anything.
fn prepare(m: &mut M, f: &Found) {
    // They find out which Windows this is, and adapt.
    let mut first: Vec<Node> = m.find(aml::ROOT, "\\_SB").into_iter().collect();
    first.extend(&f.roots);
    for n in first {
        m.eval_in(n, "_INI", &[]);
    }
    let Some(ec) = f.ec.filter(|&n| m.status(n) & 1 != 0) else { return };
    // Its ports: two `IO` resources, data and orders.
    if let Some(r) = m.eval_in(ec, "_CRS", &[]).and_then(|v| M::bytes(&v)) {
        let ports: Vec<u16> = r.windows(8).filter(|w| w[0] == 0x47 && w[7] == 1).map(|w| u16::from_le_bytes([w[2], w[3]])).collect();
        if let [data, order, ..] = ports[..] {
            m.hw.ec = (data, order);
        }
    }
    if m.hw.ec_status() == 0xFF {
        serial_println!("[INFO] ACPI: el controlador del teclado no contesta en {:x?}", m.hw.ec);
        m.hw.ec_failures = 1000;
        return;
    }
    m.eval_in(ec, "_INI", &[]);
    // "The controller can be used now."
    m.eval_in(ec, "_REG", &[Val::Int(3), Val::Int(1)]);
}

fn find_hids(m: &mut M, f: &Found) {
    // HID over I2C: "give me the register of your description".
    const ASK: [u8; 16] = [0xF7, 0xF6, 0xDF, 0x3C, 0x67, 0x42, 0x55, 0x45, 0xAD, 0x05, 0xB3, 0x0A, 0x3D, 0x89, 0x38, 0xDE];
    let mut out = Vec::new();
    for &n in &f.hids {
        if m.status(n) & 1 == 0 {
            continue;
        }
        m.eval_in(n, "_INI", &[]);
        let path = m.name(n);
        // Power, on the machines that take it away.
        if let Some(v) = m.eval_in(n, "_PR0", &[]) {
            for r in m.targets(&v) {
                m.eval_in(r, "_ON_", &[]);
            }
        }
        m.eval_in(n, "_PS0", &[]);
        let Some((address, bus)) = m.eval_in(n, "_CRS", &[]).and_then(|v| M::bytes(&v)).and_then(|r| i2c_place(&r)) else {
            serial_println!("[INFO] ACPI: {} sin dirección I2C", path);
            continue;
        };
        let args = [M::buffer(&ASK), Val::Int(1), Val::Int(1), M::empty_package()];
        let register = m.eval_in(n, "_DSM", &args).and_then(|v| match v {
            Val::Int(i) if i <= 0xFFFF => Some(i as u16),
            _ => None,
        });
        let (mut pci, mut base) = (None, None);
        if let Some(c) = m.find(n, &bus) {
            m.eval_in(c, "_PS0", &[]);
            // On PCI, or at a fixed address (AMD).
            base = m.eval_in(c, "_CRS", &[]).and_then(|v| M::bytes(&v)).and_then(|r| {
                let at = r.windows(12).find(|w| w[0] == 0x86 && w[1] == 9 && w[2] == 0)?;
                Some(u32::from_le_bytes([at[4], at[5], at[6], at[7]])).filter(|&a| a != 0)
            });
            if m.child(c, "_ADR").is_some() {
                pci = m.pci_place(c).filter(|p| p.0 == 0).map(|p| (p.1, p.2));
            }
        }
        serial_println!("[ACPI] {}: I2C {:#04x} en {} (PCI {:x?}, memoria {:x?}), descripción en {:?}", path, address, bus, pci, base, register);
        out.push(HidPlace { path, address, register, pci, base });
    }
    *HIDS.lock() = out;
}

/// The I2C address in a list of resources, and the name of the controller.
fn i2c_place(r: &[u8]) -> Option<(u16, String)> {
    let mut at = 0;
    while at + 3 <= r.len() {
        // Small resources carry their size in the tag; the large ones, after it.
        let n = if r[at] & 0x80 == 0 { 1 + (r[at] & 7) as usize } else { 3 + u16::from_le_bytes([r[at + 1], r[at + 2]]) as usize };
        let d = r.get(at..at + n)?;
        if d[0] == 0x8E && n > 18 && d[5] == 1 {
            let own = u16::from_le_bytes([d[10], d[11]]) as usize;
            let name = d.get(12 + own..)?.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
            return Some((u16::from_le_bytes([d[16], d[17]]), name));
        }
        if d[0] & 0xF8 == 0x78 {
            break;
        }
        at += n;
    }
    None
}

/// Brightness through the firmware, where the graphics chip is not known.
struct Light {
    screen: Option<(Node, Vec<u64>)>,
    last: u8,
}

impl Light {
    fn find(m: &mut M, f: &Found) -> Self {
        let mut l = Self { screen: None, last: 0xFF };
        if backlight::present() {
            return l;
        }
        for &n in &f.screens {
            // The first two are those for the wall and for the battery; then, all there are.
            let Some(levels) = m.eval_in(n, "_BCL", &[]).and_then(|v| m.numbers(&v)) else { continue };
            let mut levels: Vec<u64> = levels.into_iter().skip(2).filter(|&x| x <= 100).collect();
            levels.sort_unstable();
            levels.dedup();
            // Is this one the screen that is there?
            let on = m.int_in(n, "_DCS").is_none_or(|s| s & 1 != 0);
            let now = m.int_in(n, "_BQC").is_none_or(|b| levels.contains(&b));
            if levels.len() >= 3 && on && now {
                let gpu = m.parent(n);
                // "I will look after the keys."
                m.eval_in(gpu, "_DOS", &[Val::Int(4)]);
                serial_println!("[OK] Brillo: {} niveles, por el firmware ({})", levels.len(), m.name(n));
                l.screen = Some((n, levels));
                BY_FIRMWARE.store(true, Ordering::Release);
                break;
            }
        }
        l
    }
    fn follow(&mut self, m: &mut M) {
        let want = WANT.load(Ordering::Acquire);
        let Some((n, levels)) = &self.screen else { return };
        if want == self.last || want > 100 {
            return;
        }
        self.last = want;
        // The very lowest is sometimes black.
        let i = 1 + (want as usize * (levels.len() - 2) + 50) / 100;
        m.eval_in(*n, "_BCM", &[Val::Int(levels[i])]);
    }
}

fn read_battery(m: &mut M, f: &Found) -> Option<Battery> {
    let (mut left, mut full, mut rate, mut charging, mut any) = (0u64, 0u64, 0u64, false, false);
    let mut emptying = false;
    for &b in &f.batteries {
        if m.status(b) & 0x10 == 0 {
            continue;
        }
        let known = |v: u64| v != 0 && v < 0x7FFF_FFFF;
        // Capacity: the one it has now, or the one it had when new.
        let caps = match m.eval_in(b, "_BIX", &[]).and_then(|v| m.numbers(&v)).filter(|v| v.len() > 3) {
            Some(v) => (v[3], v[2]),
            None => m.eval_in(b, "_BIF", &[]).and_then(|v| m.numbers(&v)).filter(|v| v.len() > 2).map(|v| (v[2], v[1]))?,
        };
        let cap = if known(caps.0) { caps.0 } else { caps.1 };
        let Some(s) = m.eval_in(b, "_BST", &[]).and_then(|v| m.numbers(&v)).filter(|v| v.len() >= 3) else { continue };
        if !known(cap) || s[2] >= 0x7FFF_FFFF {
            continue;
        }
        any = true;
        left += s[2].min(cap);
        full += cap;
        // Some give the current as a negative number of 16 bits.
        let r = if (0x8000..0x1_0000).contains(&s[1]) { 0x1_0000 - s[1] } else { s[1] };
        rate += if r < 0x8000_0000 { r } else { 0 };
        charging |= s[0] & 2 != 0;
        emptying |= s[0] & 1 != 0;
    }
    if !any {
        return None;
    }
    let plugged = f.mains.and_then(|n| m.int_in(n, "_PSR")).map_or(!emptying, |v| v != 0);
    let gap = if charging { full - left } else if emptying { left } else { 0 };
    Some(Battery {
        percent: ((left * 100 + full / 2) / full).min(100) as u8,
        charging,
        plugged,
        minutes: (rate > 0 && gap > 0).then(|| (gap * 60 / rate) as u32).filter(|&x| x < 48 * 60),
    })
}

fn live(m: &mut M, f: &Found, light: &mut Light) {
    let ec = f.ec.filter(|_| m.hw.ec_failures < 1000);
    // From now on the keys come to us, not to the firmware.
    let buttons = acpi::take_over();
    let mut next_battery = 0;
    let mut shown = None;
    let mut said = 0;
    let mut waiting = None;
    loop {
        // Keys and events of the keyboard controller.
        if let Some(ec) = ec {
            for _ in 0..8 {
                if m.hw.ec_failures > 20 || m.hw.ec_status() & EC_EVENT == 0 {
                    break;
                }
                let q = m.hw.ec_event();
                if q == 0 {
                    break;
                }
                let known = m.eval_in(ec, &alloc::format!("_Q{:02X}", q), &[]).is_some();
                if said < 40 {
                    said += 1;
                    let l: Vec<String> = m.notes.iter().map(|(n, v)| alloc::format!("{} {:#x}", m.name(*n), v)).collect();
                    serial_println!("[ACPI] suceso {:02X}{}: {}", q, if known { "" } else { " (con error)" }, l.join(", "));
                }
            }
        }
        for (n, v) in core::mem::take(&mut m.notes) {
            if f.batteries.contains(&n) || f.mains == Some(n) {
                next_battery = timer::uptime_ms() + 300;
            } else if f.lid == Some(n) {
                let closed = m.int_in(n, "_LID") == Some(0);
                if CLOSED.swap(closed, Ordering::AcqRel) != closed {
                    serial_println!("[ACPI] tapa {}", if closed { "cerrada" } else { "abierta" });
                    let want = WANT.load(Ordering::Acquire).min(100);
                    if closed { backlight::off() } else { backlight::set(want) }
                }
            } else if f.button == Some(n) && v == 0x80 {
                press(Special::Power);
            } else if f.screens.contains(&n) || f.screens.iter().any(|&s| m.parent(s) == n) {
                match v {
                    0x86 => press(Special::BrightnessUp),
                    0x87 => press(Special::BrightnessDown),
                    _ => {}
                }
            }
        }
        if buttons && acpi::power_pressed() {
            press(Special::Power);
        }
        // Nobody attends the button (still starting, a password screen, a desktop that hangs).
        if (0..KEYS.len()).any(|i| KEYS[i].load(Ordering::Relaxed) == Special::Power as u8) {
            let since = *waiting.get_or_insert(timer::uptime_ms());
            if timer::uptime_ms() > since + 4_000 {
                crate::power::shutdown();
            }
        } else {
            waiting = None;
        }
        light.follow(m);
        // Keys that nobody knows, to add them some day.
        while let Some(c) = crate::ps2::take_unknown() {
            serial_println!("[INFO] Tecla especial sin asignar: E0 {:02X}", c);
        }
        let now = timer::uptime_ms();
        if now >= next_battery && !f.batteries.is_empty() {
            next_battery = now + 15_000;
            let b = read_battery(m, f);
            *BATTERY.lock() = b;
            // For the diagnosis: when it changes, and not at every step.
            let brief = b.map(|b| (b.percent / 10, b.charging, b.plugged));
            if shown != Some(brief) {
                shown = Some(brief);
                match b {
                    Some(b) => serial_println!("[OK] Batería: {} %, cargando {}, enchufado {}, quedan {:?} min", b.percent, b.charging, b.plugged, b.minutes),
                    None => serial_println!("[INFO] Batería: sin datos ({} {})", m.last_error.unwrap_or(""), m.missing),
                }
            }
            *SUMMARY.lock() = alloc::format!(
                "batería {:?}; brillo: {}; tapa: {}; controlador: {} fallos",
                b,
                if backlight::present() { "gráfica Intel" } else if light.screen.is_some() { "firmware" } else { "solo por software" },
                if f.lid.is_some() { "sí" } else { "no" },
                m.hw.ec_failures
            );
        }
        thread::sleep_ms(if ec.is_some() { 40 } else { 100 });
    }
}

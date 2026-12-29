//! Bluetooth keyboards, mice and headphones. `stack` speaks the protocol; this runs it on a thread of its own,
//! starts the radio (Intel's need their firmware first) and hands its reports to the system.

mod crypto;
mod intel;
mod mediatek;
mod realtek;
mod sbc;
mod stack;

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::hid_keys::{KeyLayout, MediaLayout};
use crate::i2c_hid::Pointer;
use crate::memory::SpinLock;
use crate::usb::bt as radio;
use crate::usb::hid::Keys;
use crate::{serial_println, thread, timer};
use stack::{Act, Addr, Bond, Env, Kind, Out, Stack};
pub use stack::What;

enum Ask {
    Search(bool),
    Connect(Addr),
    Forget(Addr),
}

/// A device as the settings show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub addr: [u8; 6],
    pub name: String,
    pub what: What,
    pub paired: bool,
    pub connected: bool,
    pub connecting: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub present: bool,
    pub ready: bool,
    pub searching: bool,
    pub devices: Vec<Device>,
    /// Digits to type on the keyboard being paired.
    pub passkey: Option<String>,
    /// What came of the last attempt, or what is wrong with the radio.
    pub message: Option<String>,
}

struct Shared {
    asks: Vec<Ask>,
    state: State,
    bonds: Vec<Bond>,
    changed: bool,
    /// `state` as it was at generation `gen`.
    seen: State,
    gen: u32,
}

const NOTHING: State =
    State { present: false, ready: false, searching: false, devices: Vec::new(), passkey: None, message: None };

static SHARED: SpinLock<Shared> = SpinLock::new(Shared {
    asks: Vec::new(),
    state: NOTHING,
    bonds: Vec::new(),
    changed: false,
    seen: NOTHING,
    gen: 0,
});
static ENABLED: AtomicBool = AtomicBool::new(true);
static RUNNING: AtomicBool = AtomicBool::new(false);

fn aes(key: &[u8; 16], block: &mut [u8; 16]) {
    crate::net::aes_gcm::Aes::new(key).encrypt_block(block);
}

// ---- for the system ----

pub fn state() -> State {
    SHARED.lock().state.clone()
}

/// Grows whenever there is something new to show.
pub fn generation() -> u32 {
    let mut s = SHARED.lock();
    if s.state != s.seen {
        s.seen = s.state.clone();
        s.gen += 1;
    }
    s.gen
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    if on && radio::present() {
        radio_came();
    }
}

pub fn search(on: bool) {
    SHARED.lock().asks.push(Ask::Search(on));
}

pub fn connect(addr: [u8; 6]) {
    SHARED.lock().asks.push(Ask::Connect(addr));
}

pub fn forget(addr: [u8; 6]) {
    let mut s = SHARED.lock();
    s.bonds.retain(|b| b.addr != addr);
    s.changed = true;
    s.asks.push(Ask::Forget(addr));
}

pub fn summary() -> String {
    let s = SHARED.lock();
    let st = &s.state;
    if !radio::present() {
        return String::from("no hay");
    }
    let on = st.devices.iter().filter(|d| d.connected).count();
    let what = if st.ready { "listo" } else { "sin iniciar" };
    format!("{}, {} emparejados, {} conectados. {}", what, s.bonds.len(), on, st.message.as_deref().unwrap_or(""))
}

fn hex(out: &mut String, b: &[u8]) {
    for x in b {
        out.push(char::from_digit((x >> 4) as u32, 16).unwrap());
        out.push(char::from_digit((x & 15) as u32, 16).unwrap());
    }
    out.push(' ');
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let d: Option<Vec<u32>> = s.chars().map(|c| c.to_digit(16)).collect();
    let d = d.filter(|d| d.len() % 2 == 0)?;
    Some(d.chunks(2).map(|p| (p[0] << 4 | p[1]) as u8).collect())
}

/// The paired devices, one a line, when they changed; the system keeps them with its settings.
pub fn take_bonds() -> Option<String> {
    let mut s = SHARED.lock();
    if !core::mem::take(&mut s.changed) {
        return None;
    }
    let mut t = String::new();
    for b in &s.bonds {
        let kind = match b.kind {
            Kind::Classic => 0,
            Kind::Le(t) => 1 + t,
        };
        hex(&mut t, &b.addr);
        hex(&mut t, &[kind, b.keyboard as u8 | (b.audio as u8) << 1]);
        hex(&mut t, &b.key);
        hex(&mut t, &b.ediv.to_le_bytes());
        hex(&mut t, &b.rand);
        hex(&mut t, b.irk.as_ref().map_or(&[], |k| &k[..]));
        hex(&mut t, &b.desc);
        t.push_str(&b.name.replace(['\n', '\r'], " "));
        t.push('\n');
    }
    Some(t)
}

pub fn set_bonds(text: &str) {
    let one = |l: &str| -> Option<Bond> {
        let mut f = l.splitn(8, ' ');
        let mut next = || unhex(f.next()?);
        let (addr, k, key, ediv, rand, irk, desc) = (next()?, next()?, next()?, next()?, next()?, next()?, next()?);
        Some(Bond {
            addr: addr.try_into().ok()?,
            kind: match k.first()? {
                0 => Kind::Classic,
                t => Kind::Le((t - 1) & 1),
            },
            keyboard: k.get(1)? & 1 != 0,
            audio: k.get(1)? & 2 != 0,
            key: key.try_into().ok()?,
            ediv: u16::from_le_bytes(ediv.try_into().ok()?),
            rand: rand.try_into().ok()?,
            irk: irk.try_into().ok(),
            desc,
            name: String::from(f.next()?),
        })
    };
    let bonds: Vec<Bond> = text.lines().filter_map(one).collect();
    let mut s = SHARED.lock();
    if s.bonds != bonds {
        s.bonds = bonds;
        drop(s);
        // Start again with them.
        RESTART.store(true, Ordering::Release);
    }
}

static RESTART: AtomicBool = AtomicBool::new(false);

// ---- the thread ----

pub(crate) fn radio_came() {
    if !ENABLED.load(Ordering::Acquire) || RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    if thread::spawn("bluetooth", main).is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

fn main() {
    // The firmware is on the disk, and USB is still being looked at.
    while crate::boot_tasks::running(crate::boot_tasks::USB | crate::boot_tasks::NVME) || crate::persist::disk() == 0 {
        thread::sleep_ms(50);
        if timer::uptime_ms() > 30_000 {
            break;
        }
    }
    while radio::present() && ENABLED.load(Ordering::Acquire) {
        let turn = radio::turn();
        let set = |present, message: Option<&str>| {
            let state = State { present, message: message.map(String::from), ..State::default() };
            SHARED.lock().state = state;
        };
        set(true, None);
        let r = match radio::ids() {
            Some((0x8087, p)) => intel::start(p),
            Some((v, p)) if mediatek::ours(v, p) => mediatek::start(p),
            Some((_, p)) if realtek::ours() => realtek::start(p),
            _ => Ok(()),
        };
        if let Err(e) = r {
            serial_println!("[INFO] Bluetooth: {}", e);
            set(true, Some(e));
            while radio::turn() == turn && ENABLED.load(Ordering::Acquire) {
                thread::sleep_ms(500);
            }
            continue;
        }
        run(turn);
        set(radio::present(), None);
    }
    RUNNING.store(false, Ordering::Release);
}

/// What a connected device is made of.
struct Input {
    handle: u16,
    pointer: Option<Pointer>,
    layout: Option<KeyLayout>,
    media: Option<MediaLayout>,
    keys: Keys,
}

/// The headphones in use: gives them, at their pace, what programs play.
struct Player {
    sound: stack::Sound,
    coder: sbc::Encoder,
    /// Since when it counts, and the samples taken so far.
    t0: u64,
    taken: u64,
    /// Taken while the headphones wake up.
    held: VecDeque<Vec<[i16; 2]>>,
    heard: u64,
    asked: u64,
}

/// Sound sent before it is due: what a busy moment may last without being heard.
const LEAD_MS: u64 = 70;

impl Player {
    fn new(s: stack::Sound) -> Player {
        Player { sound: s, coder: sbc::Encoder::new(s.joint, s.pool), t0: timer::now_ns(), taken: 0, held: VecDeque::new(), heard: 0, asked: 0 }
    }

    fn feed(&mut self, st: &mut Stack) {
        let now = timer::uptime_ms();
        let n = self.sound.frames * sbc::SAMPLES;
        let due = (timer::now_ns() - self.t0) / 1000 * 48 / 1000 + LEAD_MS * 48;
        if due > self.taken + 48 * 400 {
            // Too late to catch up.
            self.taken = due - LEAD_MS * 48;
        }
        while self.taken + n as u64 <= due {
            let mut pcm = alloc::vec![[0i16; 2]; n];
            // The headphones keep a good while of sound themselves.
            crate::hda::pull_bt(&mut pcm, (LEAD_MS + 150) * 48);
            self.taken += n as u64;
            let loud = pcm.iter().any(|f| *f != [0; 2]);
            if loud {
                self.heard = now;
            }
            if self.sound.playing || loud || !self.held.is_empty() {
                self.held.push_back(pcm);
            }
            if self.held.len() > 10 {
                self.held.pop_front();
            }
        }
        if self.sound.playing {
            while let Some(pcm) = self.held.pop_front() {
                let mut out = Vec::with_capacity(self.sound.frames * sbc::size(self.sound.joint, self.sound.pool));
                for c in pcm.chunks_exact(sbc::SAMPLES) {
                    self.coder.frame(c.try_into().unwrap(), &mut out);
                }
                st.media(now, self.sound.frames as u8, &out);
            }
        }
        // They rest when nothing has sounded for a while.
        let want = self.heard != 0 && now < self.heard + 15_000;
        if want != self.sound.playing && now > self.asked + 700 {
            self.asked = now;
            st.play(now, want);
        }
    }
}

fn feed(st: &mut Stack, player: &mut Option<Player>) {
    let Some(s) = st.sound() else {
        if player.take().is_some() {
            crate::hda::set_bt_sink(false);
        }
        return;
    };
    let same = |p: &Player| stack::Sound { playing: s.playing, ..p.sound } == s;
    if !player.as_ref().is_some_and(same) {
        *player = Some(Player::new(s));
        crate::hda::set_bt_sink(true);
    }
    let p = player.as_mut().unwrap();
    p.sound = s;
    p.feed(st);
}

fn run(turn: u32) {
    let env = Env { crypto: crypto::Crypto { aes }, random: crate::random::fill, p256: crate::net::ecc::p256_mul };
    RESTART.store(false, Ordering::Release);
    let bonds = SHARED.lock().bonds.clone();
    let mut st = Stack::new(env, bonds);
    let mut inputs: Vec<Input> = Vec::new();
    let mut player = None;
    let mut shown = 0;
    st.start(timer::uptime_ms());
    loop {
        let stop = radio::turn() != turn || !ENABLED.load(Ordering::Acquire) || RESTART.load(Ordering::Acquire);
        if stop {
            // Nothing stays pressed.
            inputs.iter_mut().for_each(|i| i.keys.report([0; 8]));
            crate::hda::set_bt_sink(false);
            if radio::turn() == turn {
                radio::command(&[3, 0x0C, 0]);
            }
            return;
        }
        let mut idle = true;
        while let Some(p) = radio::receive() {
            idle = false;
            let now = timer::uptime_ms();
            match p {
                radio::Packet::Event(e) => st.event(now, &e),
                radio::Packet::Data(d) => st.data(now, &d),
            }
            flush(&mut st, &mut inputs);
        }
        let asks = core::mem::take(&mut SHARED.lock().asks);
        for a in asks {
            match a {
                Ask::Search(on) => {
                    if on {
                        SHARED.lock().state.message = None;
                    }
                    st.search(on);
                }
                Ask::Connect(a) => {
                    let r = st.connect(a).err().map(String::from);
                    let mut s = SHARED.lock();
                    (s.state.message, s.state.passkey) = (r, None);
                }
                Ask::Forget(a) => st.forget(a),
            }
        }
        let now = timer::uptime_ms();
        st.tick(now);
        feed(&mut st, &mut player);
        flush(&mut st, &mut inputs);
        for i in inputs.iter_mut() {
            i.keys.tick();
            if let Some(p) = i.pointer.as_mut() {
                p.tick();
            }
        }
        if option_env!("ORBYT_BT_TEST").is_some() {
            // Searches once and says how many there are, not who they are.
            static STEP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
            match STEP.load(Ordering::Relaxed) {
                0 if st.ready => {
                    STEP.store(1, Ordering::Relaxed);
                    st.search(true);
                }
                1 if !st.searching() => {
                    STEP.store(2, Ordering::Relaxed);
                    let n = |f: fn(&stack::Found) -> bool| st.found.iter().filter(|x| f(x)).count();
                    let (le, named) = (n(|f| f.kind.le()), n(|f| !f.name.is_empty()));
                    let best = st.found.iter().map(|f| f.rssi).max();
                    serial_println!("[BTTEST] {} a la vista: {} LE, {} con nombre, señal {:?}", st.found.len(), le, named, best);
                }
                _ => {}
            }
        }
        if now >= shown + 200 {
            shown = now;
            publish(&st);
        }
        if idle {
            thread::sleep_ms(if inputs.is_empty() && player.is_none() { 10 } else { 2 });
        }
    }
}

fn flush(st: &mut Stack, inputs: &mut Vec<Input>) {
    while let Some(o) = st.out.pop_front() {
        let sent = match &o {
            Out::Command(c) => radio::command(c),
            Out::Data(d) => radio::data(d),
        };
        if !sent {
            serial_println!("[BT] la radio no acepta un paquete");
        }
    }
    for a in core::mem::take(&mut st.acts) {
        match a {
            Act::Log(s) => serial_println!("[BT] {}", s),
            Act::Ready(handle, name, desc) => {
                let i = Input { handle, pointer: Pointer::new(&desc), layout: KeyLayout::new(&desc), media: MediaLayout::new(&desc), keys: Keys::default() };
                let what = match (&i.layout, &i.pointer) {
                    (Some(_), Some(_)) => "teclado y ratón",
                    (Some(_), _) => "teclado",
                    (_, Some(p)) => p.what(),
                    _ => "no se entiende lo que envía",
                };
                serial_println!("[OK] Bluetooth: {} conectado ({})", name, what);
                inputs.push(i);
            }
            Act::Sound(_, name) => serial_println!("[OK] Bluetooth: {} conectado (sonido)", name),
            Act::Button(b) => match b {
                0x41 => crate::laptop::press_usage(0xE9),
                0x42 => crate::laptop::press_usage(0xEA),
                0x43 => crate::laptop::press_usage(0xE2),
                _ => {}
            },
            Act::Report(h, r) => {
                if let Some(i) = inputs.iter_mut().find(|i| i.handle == h) {
                    if let Some(m) = i.media.as_mut() {
                        m.report(&r).into_iter().for_each(crate::laptop::press_usage);
                    }
                    match i.layout.as_mut().and_then(|l| l.report(&r)) {
                        Some(k) => i.keys.report(k),
                        None => {
                            i.pointer.as_mut().map(|p| p.report(&r));
                        }
                    }
                }
            }
            Act::Gone(h) => {
                if let Some(k) = inputs.iter().position(|i| i.handle == h) {
                    inputs.remove(k).keys.report([0; 8]);
                }
            }
            Act::Bonds => {
                let mut s = SHARED.lock();
                s.bonds = st.bonds.clone();
                s.changed = true;
            }
            Act::Passkey(n) => SHARED.lock().state.passkey = Some(n),
            Act::PairingDone(r) => {
                let mut s = SHARED.lock();
                s.state.passkey = None;
                s.state.message = Some(match r {
                    Ok(name) => format!("{name} está emparejado."),
                    Err(e) => format!("No se ha podido emparejar: {e}."),
                });
            }
        }
    }
}

fn publish(st: &Stack) {
    let connecting = st.connecting();
    let mut devices: Vec<Device> = Vec::new();
    for b in &st.bonds {
        devices.push(Device {
            addr: b.addr,
            name: b.name.clone(),
            what: if b.audio { What::Audio } else if b.keyboard { What::Keyboard } else { What::Mouse },
            paired: true,
            connected: st.connected(&b.addr),
            connecting: connecting == Some(b.addr),
        });
    }
    let mut found: Vec<_> = st.found.iter().filter(|f| !devices.iter().any(|d| d.addr == f.addr)).collect();
    // What can be used first, then the nearest.
    // Headphones also announce themselves in low energy, where they have no sound.
    let useful = |f: &stack::Found| f.hid || (f.what == What::Audio && !f.kind.le());
    let twin = |f: &stack::Found| f.kind.le() && f.what != What::Keyboard && st.found.iter().any(|g| !g.kind.le() && !f.name.is_empty() && g.name == f.name);
    found.retain(|f| !twin(f));
    found.sort_by_key(|f| (!useful(f), f.name.is_empty(), -(f.rssi as i32)));
    let found: Vec<Device> = found
        .into_iter()
        .filter(|f| useful(f) || !f.name.is_empty())
        .map(|f| Device {
            addr: f.addr,
            name: if f.name.is_empty() { stack::show(&f.addr) } else { f.name.clone() },
            what: if f.what == What::Audio && f.kind.le() { What::Other } else if f.hid && !f.what.usable() && f.what != What::Gamepad { What::Keyboard } else { f.what },
            paired: false,
            connected: false,
            connecting: connecting == Some(f.addr),
        })
        .collect();
    devices.extend(found);
    let mut s = SHARED.lock();
    s.state.present = true;
    s.state.ready = st.ready;
    s.state.searching = st.searching();
    s.state.devices = devices;
}

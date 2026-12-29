//! Wi-Fi: looks for networks, joins them and behaves as one more network card. `mlme` knows the
//! language of the networks; each kind of chip has its file: `iwl` (Intel), `rtw` (Realtek),
//! `mtk` (MediaTek).

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

mod base;
pub mod crypto;
mod iwl;
mod iwlo;
pub mod mlme;
mod mtk;
mod qca;
mod rtw;
mod rtw89;

pub(super) use base::delay_us;

use crate::memory::SpinLock;
use crate::{serial_println, thread, timer};
use mlme::{Act, Bss, Join, Key, Mac, Security};

type Done<T = ()> = Result<T, &'static str>;

/// Something the card says.
pub enum Said {
    /// `secret`: it came encrypted, and was good.
    Frame { data: Vec<u8>, channel: u8, signal: i8, clock: u32, secret: bool },
    /// 1/0F: the search is over; 3/F6: the network is not heard; FF: what was sent did not arrive.
    Note { group: u8, code: u8, data: Vec<u8> },
}

/// What a card of any maker knows how to do.
trait Card: Send {
    fn name(&self) -> &'static str;
    fn mac(&self) -> Mac;
    /// It no longer answers: it has to be started again.
    fn dead(&self) -> bool;
    /// The next of what `listen` took out.
    fn next(&mut self) -> Option<Said>;
    fn listen(&mut self) -> bool;
    fn start(&mut self) -> Done;
    fn stop(&mut self);
    fn search(&mut self, name: Option<&[u8]>, calmly: bool) -> Done;
    fn tune(&mut self, b: &Bss) -> Done;
    fn accepted(&mut self, b: &Bss, id: u16) -> Done;
    fn key(&mut self, k: &Key) -> Done;
    fn country(&mut self, code: [u8; 2], source: u8) -> Done;
    fn room(&self) -> bool;
    fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool;
}

macro_rules! cards {
    ($($file:ident)*) => {
        $(impl Card for $file::Chip {
            fn name(&self) -> &'static str { self.name }
            fn mac(&self) -> Mac { self.mac }
            fn dead(&self) -> bool { self.dead }
            fn next(&mut self) -> Option<Said> { self.inbox.pop_front() }
            fn listen(&mut self) -> bool { self.listen() }
            fn start(&mut self) -> Done { self.start() }
            fn stop(&mut self) { self.stop() }
            fn search(&mut self, name: Option<&[u8]>, calmly: bool) -> Done { self.search(name, calmly) }
            fn tune(&mut self, b: &Bss) -> Done { self.tune(b) }
            fn accepted(&mut self, b: &Bss, id: u16) -> Done { self.accepted(b, id) }
            fn key(&mut self, k: &Key) -> Done { self.key(k) }
            fn country(&mut self, code: [u8; 2], source: u8) -> Done { self.country(code, source) }
            fn room(&self) -> bool { self.room() }
            fn send(&mut self, f: &[u8], plain: bool, seal: bool) -> bool { self.send(f, plain, seal) }
        })*
        pub fn known(vendor: u16, device: u16) -> bool {
            $($file::known(vendor, device))||*
        }
        /// The first card there is, not started yet. `None` if there is none.
        fn find() -> Option<Done<Box<dyn Card>>> {
            $(if let Some(c) = $file::find() {
                return Some(c.map(|c| Box::new(c) as Box<dyn Card>));
            })*
            None
        }
    };
}
cards!(iwl iwlo rtw rtw89 mtk qca);

#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub name: String,
    /// 1 to 4.
    pub bars: u8,
    pub security: Security,
    pub saved: bool,
    pub fast: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    /// There is a card with a driver.
    pub present: bool,
    pub ready: bool,
    pub searching: bool,
    pub networks: Vec<Network>,
    pub connected: Option<String>,
    pub connecting: Option<String>,
    pub message: Option<String>,
}

const NOTHING: State = State {
    present: false,
    ready: false,
    searching: false,
    networks: Vec::new(),
    connected: None,
    connecting: None,
    message: None,
};

/// A network with its key; an open one has none.
#[derive(Clone, PartialEq)]
struct Saved {
    name: String,
    key: Option<[u8; 32]>,
}

struct Shared {
    state: State,
    seen: State,
    gen: u32,
    search: bool,
    want: Option<(String, String)>,
    leave: bool,
    saved: Vec<Saved>,
    changed: bool,
    mac: [u8; 6],
    ids: (u16, u16),
    name: &'static str,
}

static SHARED: SpinLock<Shared> = SpinLock::new(Shared {
    state: NOTHING,
    seen: NOTHING,
    gen: 0,
    search: false,
    want: None,
    leave: false,
    saved: Vec::new(),
    changed: false,
    mac: [0; 6],
    ids: (0, 0),
    name: "Wi-Fi",
});
static ENABLED: AtomicBool = AtomicBool::new(true);
static LINK: AtomicBool = AtomicBool::new(false);
static OUT: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static IN: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static SENT: AtomicU64 = AtomicU64::new(0);
static GOT: AtomicU64 = AtomicU64::new(0);

// ---- for the settings ----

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
}

pub fn search() {
    SHARED.lock().search = true;
}

/// Joins a network; without password, with the one it was joined last time.
pub fn connect(name: &str, password: &str) {
    let mut s = SHARED.lock();
    s.want = Some((String::from(name), String::from(password)));
    s.state.message = None;
}

/// Leaves the network and does not come back by itself.
pub fn forget(name: &str) {
    let mut s = SHARED.lock();
    s.saved.retain(|n| n.name != name);
    s.changed = true;
    s.leave |= s.state.connected.as_deref() == Some(name) || s.state.connecting.as_deref() == Some(name);
    s.state.networks.iter_mut().filter(|n| n.name == name).for_each(|n| n.saved = false);
}

/// There is a card with a driver.
pub fn present() -> bool {
    SHARED.lock().state.present
}
/// The network it is in.
pub fn connected() -> Option<String> {
    SHARED.lock().state.connected.clone()
}

pub fn summary() -> String {
    let s = SHARED.lock();
    if !s.state.present {
        return String::from("no hay (o sin controlador)");
    }
    let st = &s.state;
    format!(
        "{}, {}, {} redes a la vista, {}. {}",
        s.name,
        if st.ready { "listo" } else { "sin iniciar" },
        st.networks.len(),
        if st.connected.is_some() { "conectado" } else { "sin conectar" },
        st.message.as_deref().unwrap_or("")
    )
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{:02x}", x)).collect()
}
fn unhex(s: &str) -> Option<Vec<u8>> {
    let d: Vec<u32> = s.chars().map(|c| c.to_digit(16)).collect::<Option<_>>()?;
    (d.len() % 2 == 0).then(|| d.chunks(2).map(|p| (p[0] << 4 | p[1]) as u8).collect())
}

/// The known networks, one a line, when they changed. Not the passwords, but the keys made from them.
pub fn take_saved() -> Option<String> {
    let mut s = SHARED.lock();
    core::mem::take(&mut s.changed).then(|| {
        s.saved.iter().map(|n| format!("{} {}\n", hex(n.name.as_bytes()), n.key.map_or(String::from("-"), |k| hex(&k)))).collect()
    })
}

/// Names of every network known or in sight.
pub fn known_names() -> Vec<String> {
    let s = SHARED.lock();
    s.saved.iter().map(|n| n.name.clone()).collect()
}

pub fn set_saved(text: &str) {
    let one = |l: &str| {
        let (n, k) = l.split_once(' ')?;
        let key = if k == "-" { None } else { Some(unhex(k)?.try_into().ok()?) };
        Some(Saved { name: String::from_utf8(unhex(n)?).ok()?, key })
    };
    SHARED.lock().saved = text.lines().filter_map(one).collect();
}

// ---- as a network card ----

pub fn is_ready() -> bool {
    LINK.load(Ordering::Acquire)
}
pub fn link_up() -> bool {
    LINK.load(Ordering::Acquire)
}
pub fn mac_addr() -> [u8; 6] {
    SHARED.lock().mac
}
pub fn ids() -> (u16, u16) {
    SHARED.lock().ids
}
pub fn chip_name() -> &'static str {
    SHARED.lock().name
}
pub fn stats() -> (u64, u64, u16, usize) {
    (SENT.load(Ordering::Relaxed), GOT.load(Ordering::Relaxed), ids().1, 0)
}
pub fn send_frame(f: &[u8]) -> bool {
    let mut q = OUT.lock();
    let ok = link_up() && q.len() < 256;
    if ok {
        q.push_back(f.to_vec());
    }
    ok
}
pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let f = IN.lock().pop_front()?;
    let n = f.len().min(out.len());
    out[..n].copy_from_slice(&f[..n]);
    Some(n)
}

// ---- the thread ----

/// Starts the Wi-Fi, if there is a card. Called once, at boot.
pub fn init() {
    let Some(d) = crate::pci::devices().into_iter().find(|d| known(d.vendor_id, d.device_id)) else { return };
    let mut s = SHARED.lock();
    s.state.present = true;
    s.ids = (d.vendor_id, d.device_id);
    drop(s);
    let _ = thread::spawn("wifi", main);
}

/// How many things worth writing down have happened: failures and connections.
static NEWS: AtomicU64 = AtomicU64::new(0);
pub fn news() -> u64 {
    NEWS.load(Ordering::Relaxed)
}

/// Something about the network worth writing down has happened elsewhere.
pub fn tell() {
    NEWS.fetch_add(1, Ordering::Relaxed);
}

fn say(m: &str) {
    NEWS.fetch_add(1, Ordering::Relaxed);
    serial_println!("[INFO] Wi-Fi: {}", m);
    SHARED.lock().state.message = Some(String::from(m));
}

fn unlink() {
    LINK.store(false, Ordering::Release);
    OUT.lock().clear();
    IN.lock().clear();
    let mut s = SHARED.lock();
    (s.state.connected, s.state.connecting) = (None, None);
}

fn main() {
    // The firmware is on the disk.
    let t0 = timer::uptime_ms();
    while (crate::boot_tasks::running(crate::boot_tasks::USB | crate::boot_tasks::NVME) || crate::persist::disk() == 0)
        && timer::uptime_ms() < t0 + 30_000
    {
        thread::sleep_ms(50);
    }
    let mut chip = match find() {
        Some(Ok(c)) => c,
        Some(Err(e)) => return say(e),
        None => return,
    };
    SHARED.lock().name = chip.name();
    let mut mind = Mind::default();
    let mut failed = 0;
    loop {
        unlink();
        SHARED.lock().state.ready = false;
        if !ENABLED.load(Ordering::Acquire) {
            serial_println!("[WIFI] apagado desde los ajustes");
            chip.stop();
            mind = Mind::default();
            SHARED.lock().state = State { present: true, ..NOTHING };
            while !ENABLED.load(Ordering::Acquire) {
                thread::sleep_ms(200);
            }
            serial_println!("[WIFI] encendido otra vez");
        }
        match chip.start() {
            Ok(()) => {
                failed = 0;
                let mut s = SHARED.lock();
                (s.mac, s.state.ready) = (chip.mac(), true);
                drop(s);
                mind.live(&mut *chip);
            }
            Err(e) => {
                failed += 1;
                if failed == 1 || failed % 20 == 0 {
                    say(e);
                }
                // The switch may be turned on, and a lost card may come back.
                for _ in 0..if failed < 3 { 10 } else { 50 } {
                    if ENABLED.load(Ordering::Acquire) {
                        thread::sleep_ms(200);
                    }
                }
            }
        }
    }
}

struct Goal {
    net: Saved,
    /// Asked for now by the person, not remembered.
    asked: bool,
    tries: u8,
    /// It was looked for by its name: it may hide.
    called: bool,
    /// Points of that network that did not let us in: another one goes first.
    failed: Vec<Mac>,
}

/// What is being done, kept when the card starts again.
#[derive(Default)]
struct Mind {
    seen: Vec<(u64, Bss)>,
    goal: Option<Goal>,
    /// Those that did not work, and until when they are left alone (unless asked for).
    bad: Vec<(String, u64)>,
    next_look: u64,
    /// The first words to the network just chosen.
    first: Vec<Act>,
}

impl Mind {
    /// Until the card has to be started again.
    fn live(&mut self, chip: &mut dyn Card) {
        let mut join: Option<Join> = None;
        let mut looking: Option<u64> = None;
        let mut lost = 0u32;
        let mut idle = 0;
        let mut last = 0u64;
        self.next_look = 0;
        loop {
            let now = timer::uptime_ms();
            if chip.dead() {
                return say("la tarjeta se ha parado; vuelve a empezar");
            }
            if !ENABLED.load(Ordering::Acquire) {
                if let Some(j) = &join {
                    chip.send(&j.goodbye(), true, false);
                    thread::sleep_ms(20);
                }
                return;
            }
            let (search, want, leave) = {
                let mut s = SHARED.lock();
                (core::mem::take(&mut s.search), s.want.take(), core::mem::take(&mut s.leave))
            };
            if let Some((name, password)) = want {
                let old = SHARED.lock().saved.iter().find(|n| n.name == name).and_then(|n| n.key);
                let key = if password.is_empty() { old } else { Some(crypto::pmk(&password, name.as_bytes())) };
                self.bad.retain(|b| b.0 != name);
                self.goal = Some(Goal { net: Saved { name: name.clone(), key }, asked: true, tries: 0, called: false, failed: Vec::new() });
                serial_println!("[WIFI] se pide entrar en una red");
                SHARED.lock().state.connecting = Some(name);
                self.next_look = 0;
                if let Some(j) = join.take() {
                    chip.send(&j.goodbye(), true, false);
                    thread::sleep_ms(20);
                    return;
                }
            } else if leave {
                self.goal = None;
                if let Some(j) = join.take() {
                    chip.send(&j.goodbye(), true, false);
                    thread::sleep_ms(20);
                    return;
                }
            }

            // What arrives.
            let mut something = chip.listen();
            while let Some(x) = chip.next() {
                match x {
                    Said::Frame { data, channel, signal, clock, secret } => {
                        if let Some(b) = mlme::announcement(&data, channel, signal, clock) {
                            if let Some(j) = &mut join {
                                if b.bssid == j.bss.bssid && !j.up() && b.raw == j.bss.raw {
                                    // Its clock, as fresh as possible.
                                    (j.bss.tsf, j.bss.heard) = (b.tsf, b.heard);
                                    (j.bss.dtim_count, j.bss.dtim_period) = (b.dtim_count, b.dtim_period);
                                }
                            }
                            self.seen.retain(|(_, o)| o.bssid != b.bssid || (o.raw != b.raw && !o.raw.is_empty()));
                            if self.seen.len() < 200 {
                                self.seen.push((now, b));
                            }
                            continue;
                        }
                        let Some(j) = &mut join else { continue };
                        if let Some(e) = j.from_air(&data, secret) {
                            GOT.fetch_add(1, Ordering::Relaxed);
                            let mut q = IN.lock();
                            if q.len() < 1024 {
                                q.push_back(e);
                            }
                            continue;
                        }
                        let acts = j.frame(now, &data, secret);
                        if !self.act(chip, j, acts) {
                            return;
                        }
                    }
                    Said::Note { group: 1, code: 0x0F, .. } => looking = Some(0),
                    // Beacons that do not come: too far, or switched off.
                    Said::Note { group: 0 | 1, code: 0xA2, data } | Said::Note { group: 3, code: 0xF6, data } => {
                        let n = data.get(8..12).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()));
                        if n >= 40 && join.is_some() {
                            say("se ha perdido la red");
                            return;
                        }
                    }
                    Said::Note { group: 0 | 1, code: 0xC9, data } if data.len() >= 3 => {
                        // It knows now which country it is in.
                        let _ = chip.country([data[1], data[0]], data[2]);
                    }
                    Said::Note { group: 0xFF, data, .. } => {
                        lost += 1;
                        if lost <= 5 || lost % 500 == 0 {
                            serial_println!("[WIFI] {} tramas sin confirmar (estado {:02x?})", lost, data);
                        }
                    }
                    // The channel kept for us while we join: whether it was given, and its end.
                    Said::Note { group: 3, code: 0xFB, data } => {
                        serial_println!("[WIFI] reserva del canal: {:02x?}", &data[..data.len().min(16)]);
                    }
                    _ => {}
                }
            }

            if let Some(j) = &mut join {
                let acts = j.tick(now);
                if !self.act(chip, j, acts) {
                    return;
                }
                if j.up() {
                    while chip.room() {
                        let Some(f) = OUT.lock().pop_front() else { break };
                        if let Some(a) = j.to_air(&f) {
                            let seal = a[1] & 0x40 != 0;
                            SENT.fetch_add(1, Ordering::Relaxed);
                            chip.send(&a, false, seal);
                            something = true;
                        }
                    }
                }
            }

            // The end of a search (or one whose end was lost).
            if looking.is_some_and(|t| t == 0 || now > t + 20_000) {
                looking = None;
                self.seen.retain(|(t, _)| *t + 30_000 > now);
                self.show(join.as_ref());
                SHARED.lock().state.searching = false;
                self.next_look = now + if self.goal.is_some() { 3_000 } else { 20_000 };
                if join.is_none() {
                    if self.goal.is_none() {
                        self.bad.retain(|b| b.1 > now);
                        self.goal = self.remember();
                    }
                    match self.begin(chip, now) {
                        Ok(j) => join = j,
                        Err(e) => return say(e),
                    }
                    let Some(j) = &mut join else { continue };
                    let acts = core::mem::take(&mut self.first);
                    if !self.act(chip, j, acts) {
                        return;
                    }
                }
            }
            let auto = join.is_none() && now >= self.next_look && (self.goal.is_some() || !SHARED.lock().saved.is_empty());
            // Something may have been heard already on the channel it woke up on: it does not count.
            let first = self.next_look == 0;
            let calm = join.as_ref().is_some_and(|j| j.up());
            if looking.is_none() && (join.is_none() || calm) && (search || auto || first) {
                let called = self.goal.as_mut().filter(|g| g.called && join.is_none()).map(|g| g.net.name.clone());
                if let Err(e) = chip.search(called.as_deref().map(|n| n.as_bytes()), calm) {
                    return say(e);
                }
                looking = Some(now);
                self.next_look = now + 20_000;
                SHARED.lock().state.searching = true;
            }
            if something {
                idle = 0;
                last = timer::now_ns();
            } else if join.is_some() && crate::smp::cpus_online() >= 4 && timer::now_ns().wrapping_sub(last) < 3_000_000 {
                // In the middle of a conversation the next frame is about to come, and a sleep
                // lasts at least a tick (4 ms): every answer would wait that long.
                thread::yield_now();
            } else {
                idle += 1;
                thread::sleep_ms(if join.is_some() || looking.is_some() || idle < 20 { 1 } else { 20 });
            }
        }
    }

    /// The list for the settings: one of each name, the closest first.
    fn show(&self, join: Option<&Join>) {
        let mut s = SHARED.lock();
        let mut all: Vec<&Bss> = self.seen.iter().map(|(_, b)| b).filter(|b| !b.ssid.is_empty()).collect();
        all.extend(join.map(|j| &j.bss));
        all.sort_by_key(|b| -(b.signal as i32));
        let mut out: Vec<Network> = Vec::new();
        for b in all {
            if let Some(n) = out.iter_mut().find(|n| n.name == b.ssid) {
                n.fast |= b.channel > 14;
                continue;
            }
            out.push(Network {
                name: b.ssid.clone(),
                bars: match b.signal {
                    -60.. => 4,
                    -70..=-61 => 3,
                    -80..=-71 => 2,
                    _ => 1,
                },
                security: b.security,
                saved: s.saved.iter().any(|n| n.name == b.ssid),
                fast: b.channel > 14,
            });
        }
        serial_println!("[WIFI] {} redes a la vista", out.len());
        s.state.networks = out;
    }

    /// A known network that is here.
    fn remember(&self) -> Option<Goal> {
        let s = SHARED.lock();
        let here = |n: &&Saved| !self.bad.iter().any(|b| b.0 == n.name) && self.seen.iter().any(|(_, b)| b.ssid == n.name);
        let net = s.saved.iter().rev().find(here)?.clone();
        Some(Goal { net, asked: false, tries: 0, called: false, failed: Vec::new() })
    }

    /// Goes for the network wanted, if it is in sight.
    fn begin(&mut self, chip: &mut dyn Card, now: u64) -> Result<Option<Join>, &'static str> {
        let Some(g) = &mut self.goal else { return Ok(None) };
        // The best of its points; at 5 GHz they are faster, so they start with an advantage.
        let failed = g.failed.clone();
        let score = |b: &Bss| {
            b.signal as i32 + if b.channel > 14 { 12 } else { 0 } - if failed.contains(&b.bssid) { 200 } else { 0 }
        };
        let best = self.seen.iter().map(|(_, b)| b).filter(|b| b.ssid == g.net.name).max_by_key(|b| score(b)).cloned();
        let stop = |mind: &mut Self, why: &str| {
            mind.goal = None;
            SHARED.lock().state.connecting = None;
            say(why);
            Ok(None)
        };
        let Some(b) = best else {
            if !g.called {
                g.called = true;
                self.next_look = now;
                return Ok(None);
            }
            return if g.asked { stop(self, "Esa red no está a la vista") } else { self.goal = None; Ok(None) };
        };
        match b.security {
            Security::Wpa3 => return stop(self, "Esa red solo admite WPA3, que OrbytOS todavía no tiene"),
            Security::Other => return stop(self, "Esa red usa una seguridad antigua o de empresa, que OrbytOS no admite"),
            Security::Wpa2 if g.net.key.is_none() => return stop(self, "Esa red pide una contraseña"),
            _ => {}
        }
        g.tries += 1;
        SHARED.lock().state.connecting = Some(g.net.name.clone());
        serial_println!(
            "[WIFI] entrando en una red: canal {}, señal {} dBm, intento {}, {:?}, {} puntos a la vista",
            b.channel, b.signal, g.tries, b.security, self.seen.iter().filter(|(_, x)| x.ssid == b.ssid).count()
        );
        g.failed.push(b.bssid);
        chip.tune(&b)?;
        serial_println!("[WIFI] canal listo");
        let mut nonce = [0; 32];
        crate::random::fill(&mut nonce);
        let (j, acts) = Join::new(b, chip.mac(), g.net.key, nonce, now);
        self.first = acts;
        Ok(Some(j))
    }

    /// Does what the conversation asks for. False: the card has to start again.
    fn act(&mut self, chip: &mut dyn Card, j: &mut Join, acts: Vec<Act>) -> bool {
        for (what, n) in j.said.drain(..) {
            serial_println!("[WIFI] {} {:#x}", what, n);
        }
        for a in acts {
            let r = match a {
                Act::Send(f) => {
                    if !chip.send(&f, true, false) {
                        serial_println!("[WIFI] trama {:02x} no enviada", f[0]);
                    }
                    Ok(())
                }
                Act::SendSecret(mut f) => {
                    f[1] |= 0x40;
                    chip.send(&f, true, true);
                    Ok(())
                }
                Act::Accepted(id) => {
                    serial_println!("[WIFI] la red nos acepta, número {}", id);
                    chip.accepted(&j.bss, id)
                }
                Act::Key(k) => {
                    // The last message goes before the key that would encrypt it.
                    if !k.group {
                        thread::sleep_ms(5);
                    }
                    chip.key(&k)
                }
                Act::Up => {
                    let mut s = SHARED.lock();
                    (s.state.connected, s.state.connecting, s.state.message) = (Some(j.bss.ssid.clone()), None, None);
                    if let Some(g) = self.goal.take() {
                        if s.saved.last() != Some(&g.net) {
                            s.saved.retain(|n| n.name != g.net.name);
                            if s.saved.len() >= 32 {
                                s.saved.remove(0);
                            }
                            s.saved.push(g.net);
                            s.changed = true;
                        }
                    }
                    s.state.networks.iter_mut().filter(|n| n.name == j.bss.ssid).for_each(|n| n.saved = true);
                    drop(s);
                    LINK.store(true, Ordering::Release);
                    serial_println!("[OK] Wi-Fi conectado: canal {}, {} dBm", j.bss.channel, j.bss.signal);
                    NEWS.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
                Act::Failed(why) => {
                    say(why);
                    if let Some(g) = &self.goal {
                        // A known network may fail once, being far; a password that is wrong stays wrong.
                        let wrong = why == mlme::BAD_PASSWORD;
                        if g.tries >= if !wrong { 3 } else if g.asked { 1 } else { 2 } {
                            let until = if wrong { u64::MAX } else { timer::uptime_ms() + 120_000 };
                            self.bad.push((g.net.name.clone(), until));
                            self.goal = None;
                        }
                    }
                    return false;
                }
            };
            if let Err(e) = r {
                say(e);
                if let Some(g) = &self.goal {
                    if g.tries >= 3 {
                        self.bad.push((g.net.name.clone(), timer::uptime_ms() + 120_000));
                        self.goal = None;
                    }
                }
                return false;
            }
        }
        true
    }
}

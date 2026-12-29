//! Pila USB nativa de OrbytOS: controlador xHCI + clase de vídeo UVC.
//!
//! Todo funciona por sondeo desde el bucle principal (`poll`). La API pública
//! para apps está en [`camera`].

mod asix;
pub mod audio;
pub(crate) mod bt;
pub mod hid;
pub mod hub;
pub mod jpeg_fix;
pub mod msc;
pub mod net;
mod old;
pub mod uvc;
pub mod xhci;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use crate::serial_println;
use crate::timer;
use uvc::{PixFmt, Stream, UvcInfo};
use xhci::{Place, UsbDevice, Xhci};

struct Attached {
    hc: usize,
    dev: UsbDevice,
}

struct Camera {
    hc: usize,
    dev: UsbDevice,
    info: UvcInfo,
    name: String,
    stream: Option<Stream>,
    decoded_seq: u64,
    rgba: Vec<u8>,
    w: u32,
    h: u32,
    last_frame_ms: u64,
    stream_started_ms: u64,
}

struct UsbState {
    hcs: Vec<Xhci>,
    devices: Vec<Attached>,
    camera: Option<Camera>,
    hid: Vec<hid::HidDev>,
    storage: Vec<msc::Storage>,
    hubs: Vec<hub::Hub>,
    nic: Option<net::Nic>,
    bt: Option<bt::Radio>,
    speaker: Option<audio::Speaker>,
    /// Puertos cuyo dispositivo no contestó: controlador, puerto, cuándo reintentar, intentos.
    late: Vec<(usize, u8, u64, u8)>,
    last_port_scan_ms: u64,
}

impl UsbState {
    fn new(hcs: Vec<Xhci>) -> Self {
        Self {
            hcs,
            devices: Vec::new(),
            camera: None,
            hid: Vec::new(),
            storage: Vec::new(),
            hubs: Vec::new(),
            nic: None,
            bt: None,
            speaker: None,
            late: Vec::new(),
            last_port_scan_ms: 0,
        }
    }

    /// Sitio de todo lo que hay conectado, con su controlador.
    fn places(&self) -> impl Iterator<Item = (usize, Place)> + '_ {
        let hid = self.hid.iter().map(|d| (d.hc, d.dev.place));
        let disks = self.storage.iter().map(|d| (d.hc, d.dev.place));
        let hubs = self.hubs.iter().map(|d| (d.hc, d.dev.place));
        let others = self.devices.iter().map(|d| (d.hc, d.dev.place));
        let camera = self.camera.iter().map(|d| (d.hc, d.dev.place));
        let nic = self.nic.iter().map(|d| (d.hc, d.dev.place));
        let speaker = self.speaker.iter().map(|d| (d.hc, d.dev.place));
        let bt = self.bt.iter().map(|d| (d.hc, d.dev.place));
        hid.chain(disks).chain(hubs).chain(others).chain(camera).chain(nic).chain(speaker).chain(bt)
    }
}

/// Descriptores de una configuración, uno a uno (todos tienen al menos 2 bytes).
pub(crate) fn descriptors(config: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = config;
    core::iter::from_fn(move || {
        let len = *rest.first()? as usize;
        if len < 2 || len > rest.len() {
            return None;
        }
        let (d, r) = rest.split_at(len);
        rest = r;
        Some(d)
    })
}

/// Celda de un solo hilo (el bucle principal) que NO desactiva interrupciones,
/// para que los tiempos de espera basados en el PIT sigan avanzando.
struct UsbCell {
    busy: AtomicBool,
    inner: UnsafeCell<Option<UsbState>>,
}
unsafe impl Sync for UsbCell {}

static USB: UsbCell = UsbCell { busy: AtomicBool::new(false), inner: UnsafeCell::new(None) };
/// 0 = sin iniciar, 1 = sin controlador, 2 = listo.
static STATE: AtomicU8 = AtomicU8::new(0);

fn with<R>(f: impl FnOnce(&mut UsbState) -> R) -> Option<R> {
    // The clock of another core takes it for a moment: that is not being busy.
    let t0 = crate::io::rdtsc();
    while USB.busy.load(Ordering::Relaxed) && crate::io::rdtsc().wrapping_sub(t0) < 500_000 {
        core::hint::spin_loop();
    }
    with_now(f)
}

/// The same without waiting at all: for interrupts.
fn with_now<R>(f: impl FnOnce(&mut UsbState) -> R) -> Option<R> {
    if USB.busy.swap(true, Ordering::Acquire) {
        return None;
    }
    let r = unsafe { (*USB.inner.get()).as_mut().map(f) };
    USB.busy.store(false, Ordering::Release);
    r
}

/// Como `with`, pero espera su turno: para lo que no puede fallar porque otro hilo esté usando
/// el USB en ese momento (guardar en el disco, enviar por la red).
fn with_wait<R>(f: impl FnOnce(&mut UsbState) -> R) -> Option<R> {
    let t0 = timer::uptime_ms();
    while USB.busy.swap(true, Ordering::Acquire) {
        if timer::uptime_ms() > t0 + 15_000 {
            return None;
        }
        if !crate::io::interrupts_enabled() {
            core::hint::spin_loop();
        } else if crate::thread::current_id() == 0 {
            unsafe { crate::io::hlt() };
        } else {
            crate::thread::yield_now();
        }
    }
    let r = unsafe { (*USB.inner.get()).as_mut().map(f) };
    USB.busy.store(false, Ordering::Release);
    r
}

/// Reparte lo que ha llegado entre los dispositivos. Lo que nadie espera se descarta, salvo
/// el vídeo de la cámara, que lo recoge `poll`.
fn dispatch(st: &mut UsbState) {
    sort_events(st, false);
}

/// Con `urgent`, solo el sonido, los teclados y los ratones; lo demás se queda en la cola:
/// recuperar un dispositivo de un error lleva tiempo, y eso no se hace dentro del reloj.
fn sort_events(st: &mut UsbState, urgent: bool) {
    let UsbState { hcs, hid, hubs, nic, bt, speaker, camera, .. } = st;
    for (h, hc) in hcs.iter_mut().enumerate() {
        let filming = camera.as_ref().filter(|c| c.hc == h && c.stream.is_some()).map(|c| c.dev.slot);
        let mut keep = Vec::new();
        for _ in 0..1024 {
            let Some(e) = hc.next_transfer_event() else { break };
            let (slot, ep) = (e.slot(), e.ep());
            if let Some(s) = speaker.as_mut().filter(|s| s.hc == h && s.owns(slot, ep)) {
                s.on_event(&e);
            } else if let Some(d) = hid.iter_mut().find(|d| hid::quick(&e) && d.hc == h && d.owns(slot, ep)) {
                d.on_event(hc, &e);
            } else if urgent {
                keep.push(e);
            } else if let Some(n) = nic.as_mut().filter(|n| n.hc == h && n.owns(slot, ep)) {
                n.on_event(hc, &e);
            } else if let Some(r) = bt.as_mut().filter(|r| r.hc == h && r.owns(slot, ep)) {
                r.on_event(hc, &e);
            } else if let Some(d) = hid.iter_mut().find(|d| d.hc == h && d.owns(slot, ep)) {
                d.on_event(hc, &e);
            } else if let Some(d) = hubs.iter_mut().find(|d| d.hc == h && d.owns(slot, ep)) {
                d.on_event(e.code());
            } else if filming == Some(slot) {
                keep.push(e);
            }
        }
        for e in keep.into_iter().rev() {
            hc.backlog.push_front(e);
        }
    }
}

/// En cada tic del reloj (250 veces por segundo): el sonido, los teclados y los ratones no
/// pueden esperar a que el escritorio termine de dibujar.
fn urgent_tick() {
    if STATE.load(Ordering::Acquire) != 2 {
        return;
    }
    with_now(|st| {
        if st.speaker.is_some() || !st.hid.is_empty() {
            sort_events(st, true);
            if let Some(s) = st.speaker.as_mut() {
                s.feed(&mut st.hcs[s.hc]);
            }
        }
    });
}

/// Inicializa todos los controladores xHCI y enumera lo que haya conectado.
/// Debe llamarse con las interrupciones activas (los tiempos usan el PIT).
pub fn init() {
    let mut hcs = Vec::new();
    for pci in Xhci::find_all() {
        match Xhci::init(pci) {
            Ok(hc) => hcs.push(hc),
            Err(e) => serial_println!("[USB][ERR] xHCI {:02x}:{:02x}.{}: {}", pci.bus, pci.slot, pci.func, e),
        }
    }
    for pci in old::find_all() {
        match Xhci::init_old(pci) {
            Ok(hc) => hcs.push(hc),
            Err(e) => serial_println!("[USB][ERR] USB 2.0/1.1 {:02x}:{:02x}.{}: {}", pci.bus, pci.slot, pci.func, e),
        }
    }
    if hcs.is_empty() {
        serial_println!("[USB] no hay ningún controlador USB en esta máquina");
        STATE.store(1, Ordering::Release);
        unsafe { *USB.inner.get() = Some(UsbState::new(hcs)) };
        return;
    }
    let mut st = UsbState::new(hcs);
    // En un PC real los dispositivos tardan en aparecer tras el reset del controlador: espera
    // a que la lista de puertos ocupados deje de cambiar.
    let count = |st: &UsbState| -> usize { st.hcs.iter().map(|hc| (1..=hc.max_ports).filter(|&p| hc.port_connected(p)).count()).sum() };
    let t0 = timer::uptime_ms();
    let (mut seen, mut since) = (count(&st), t0);
    while timer::uptime_ms() < since + 120 && timer::uptime_ms() < t0 + 1000 {
        let n = count(&st);
        if n != seen {
            (seen, since) = (n, timer::uptime_ms());
        }
        core::hint::spin_loop();
    }
    for h in 0..st.hcs.len() {
        for p in 1..=st.hcs[h].max_ports {
            let _ = st.hcs[h].take_port_change(p);
            if st.hcs[h].port_connected(p) {
                attach_root(&mut st, h, p);
            }
        }
    }
    scan_hubs(&mut st);
    unsafe { *USB.inner.get() = Some(st) };
    STATE.store(2, Ordering::Release);
    timer::set_tick_hook(urgent_tick);
}

pub fn controller_present() -> bool {
    STATE.load(Ordering::Acquire) == 2
}

fn attach_root(st: &mut UsbState, h: usize, port: u8) {
    // Los dispositivos reales no siempre responden a la primera.
    for _ in 0..3 {
        let hc = &mut st.hcs[h];
        let r = hc.reset_port(port).and_then(|speed| hc.address_device(Place { port, speed, ..Place::default() }));
        match r {
            Ok(dev) => return attach(st, h, dev),
            Err(e) => serial_println!("[USB] puerto {}: {}", port, e),
        }
        if !st.hcs[h].port_connected(port) {
            return;
        }
    }
    // Un chip que se reinicia (los Bluetooth al recibir su firmware) puede tardar segundos.
    let n = st.late.iter().find(|l| l.0 == h && l.1 == port).map_or(0, |l| l.3);
    st.late.retain(|l| l.0 != h || l.1 != port);
    if n < 3 {
        st.late.push((h, port, timer::uptime_ms() + (3_000 << n), n + 1));
    }
}

/// Mira los puertos de los hubs que tengan novedades (también los de hubs recién llegados).
fn scan_hubs(st: &mut UsbState) {
    for _ in 0..32 {
        let Some(i) = st.hubs.iter().position(|d| d.dirty) else { return };
        let (h, slot, ports) = (st.hubs[i].hc, st.hubs[i].dev.slot, st.hubs[i].ports);
        st.hubs[i].listen(&mut st.hcs[h]);
        for p in 1..=ports {
            // La lista cambia al conectar cosas: el hub se busca cada vez.
            let find = |st: &UsbState| st.hubs.iter().position(|d| d.hc == h && d.dev.slot == slot);
            let Some(i) = find(st) else { break };
            let Some((connected, changed)) = st.hubs[i].check(&mut st.hcs[h], p) else { break };
            let place = st.hubs[i].place_of(p);
            let known = st.places().any(|(c, q)| c == h && q.under(&place));
            if known && (changed || !connected) {
                detach(st, h, place);
            }
            if !connected || (known && !changed) || place.depth > 5 {
                continue;
            }
            for _ in 0..3 {
                let Some(i) = find(st) else { break };
                let hc = &mut st.hcs[h];
                match st.hubs[i].reset(hc, p).and_then(|at| hc.address_device(at)) {
                    Ok(dev) => {
                        attach(st, h, dev);
                        break;
                    }
                    Err(e) => serial_println!("[USB] hub en el puerto {}, puerto {}: {}", place.port, p, e),
                }
            }
        }
    }
}

fn attach(st: &mut UsbState, h: usize, mut dev: UsbDevice) {
    let (port, speed) = (dev.port, dev.speed);
    let class = dev.dev_desc[4];
    serial_println!(
        "[USB] puerto {}: dispositivo {:04x}:{:04x} clase {:02x}, {} (slot {})",
        port,
        dev.vendor(),
        dev.product(),
        class,
        xhci::speed_name(speed),
        dev.slot
    );
    if class == 0x09 {
        match hub::start(&mut st.hcs[h], h, dev) {
            Ok(d) => {
                serial_println!("[USB] puerto {}: hub de {} puertos", port, d.ports);
                st.hubs.push(d);
            }
            Err((dev, e)) => {
                serial_println!("[USB] puerto {}: hub no disponible: {}", port, e);
                st.devices.push(Attached { hc: h, dev });
            }
        }
        return;
    }
    if st.camera.is_none() {
        if let Some(info) = uvc::parse(&dev.config) {
            let mut dev = dev;
            let cfg_val = dev.config.get(5).copied().unwrap_or(1);
            if let Err(e) = st.hcs[h].control_out(&mut dev, 0x00, 0x09, cfg_val as u16, 0, &[]) {
                serial_println!("[UVC] SET_CONFIGURATION falló: {}", e);
                st.hcs[h].release_device(dev);
                return;
            }
            let name = read_product_name(&mut st.hcs[h], &mut dev)
                .unwrap_or_else(|| format!("Webcam USB {:04x}:{:04x}", dev.vendor(), dev.product()));
            serial_println!("[UVC] cámara detectada: \"{}\" ({})", name, info.summary());
            for f in info.frames.iter().take(24) {
                serial_println!(
                    "[UVC]   {:?} #{}/{} {}x{} ({} fps por defecto)",
                    f.fmt,
                    f.format_index,
                    f.frame_index,
                    f.width,
                    f.height,
                    10_000_000 / f.default_interval.max(1)
                );
            }
            st.camera = Some(Camera {
                hc: h,
                dev,
                info,
                name,
                stream: None,
                decoded_seq: 0,
                rgba: Vec::new(),
                w: 0,
                h: 0,
                last_frame_ms: 0,
                stream_started_ms: 0,
            });
            return;
        }
    }
    if st.bt.is_none() {
        if let Some(b) = bt::parse(&dev) {
            match bt::start(&mut st.hcs[h], h, dev, b) {
                Ok(r) => {
                    serial_println!("[USB] puerto {}: Bluetooth", port);
                    st.bt = Some(r);
                    crate::bt::radio_came();
                }
                Err((dev, e)) => {
                    serial_println!("[USB] puerto {}: Bluetooth no disponible: {}", port, e);
                    st.devices.push(Attached { hc: h, dev });
                }
            }
            return;
        }
    }
    // Network: adapters often keep the standard protocol in a second configuration.
    if st.nic.is_none() {
        let mut found = net::parse(&dev.config);
        for i in 1..dev.dev_desc[17].min(4) {
            if found.is_none() {
                found = st.hcs[h].read_config(&mut dev, i).ok().and_then(|c| net::parse(&c));
            }
        }
        if found.is_none() && asix::chip(dev.vendor(), dev.product()).is_some() {
            found = asix::parse(&dev.config);
        }
        if let Some(n) = found {
            match net::start(&mut st.hcs[h], h, dev, n) {
                Ok(n) => st.nic = Some(n),
                Err((dev, e)) => {
                    serial_println!("[USB] puerto {}: red USB no disponible: {}", port, e);
                    st.devices.push(Attached { hc: h, dev });
                }
            }
            return;
        }
    }
    if st.speaker.is_none() {
        if let Some(a) = audio::parse(&dev.config) {
            match audio::start(&mut st.hcs[h], h, dev, a) {
                Ok(s) => {
                    st.speaker = Some(s);
                }
                Err((dev, e)) => {
                    serial_println!("[USB] puerto {}: {}", port, e);
                    st.devices.push(Attached { hc: h, dev });
                }
            }
            return;
        }
    }
    // Keyboards, mice, tablets, touch screens
    let hids = hid::parse(&dev.config);
    if !hids.is_empty() {
        match hid::start(&mut st.hcs[h], h, dev, hids) {
            Ok(d) => st.hid.push(d),
            Err((dev, e)) => {
                serial_println!("[USB] puerto {}: HID no disponible: {}", port, e);
                st.devices.push(Attached { hc: h, dev });
            }
        }
        return;
    }
    // Pen drives and other USB disks
    if let Some(b) = msc::parse(&dev.config) {
        match msc::start(&mut st.hcs[h], h, dev, b) {
            Ok(s) => storage::add(st, s),
            Err((dev, e)) => {
                serial_println!("[USB] puerto {}: almacenamiento no disponible: {}", port, e);
                st.devices.push(Attached { hc: h, dev });
            }
        }
        return;
    }
    st.devices.push(Attached { hc: h, dev });
}

fn read_product_name(hc: &mut Xhci, dev: &mut UsbDevice) -> Option<String> {
    match dev.dev_desc[15] {
        0 => None,
        idx => read_string(hc, dev, idx),
    }
}

/// Texto número `idx` del dispositivo.
fn read_string(hc: &mut Xhci, dev: &mut UsbDevice, idx: u8) -> Option<String> {
    let mut langs = [0u8; 4];
    let lang = match hc.control_in(dev, 0x80, 6, 0x0300, 0, &mut langs) {
        Ok(n) if n >= 4 => u16::from_le_bytes([langs[2], langs[3]]),
        _ => 0x0409,
    };
    let mut buf = [0u8; 255];
    let n = hc.control_in(dev, 0x80, 6, 0x0300 | idx as u16, lang, &mut buf).ok()?;
    let n = n.min(buf[0] as usize);
    let mut s = String::new();
    let mut i = 2;
    while i + 1 < n {
        let c = u16::from_le_bytes([buf[i], buf[i + 1]]);
        if let Some(ch) = char::from_u32(c as u32) {
            if !ch.is_control() {
                s.push(ch);
            }
        }
        i += 2;
    }
    let s = String::from(s.trim());
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Quita lo que hubiera en `place`; si era un hub, también todo lo que colgaba de él.
fn detach(st: &mut UsbState, h: usize, place: Place) {
    let port = place.port;
    if let Some(n) = st.nic.take_if(|n| n.hc == h && n.dev.place.under(&place)) {
        serial_println!("[USB] red USB desconectada (puerto {})", port);
        net::gone();
        st.hcs[h].release_device(n.dev);
    }
    if let Some(r) = st.bt.take_if(|r| r.hc == h && r.dev.place.under(&place)) {
        serial_println!("[USB] Bluetooth desconectado (puerto {})", port);
        bt::gone();
        st.hcs[h].release_device(r.dev);
    }
    if let Some(s) = st.speaker.take_if(|s| s.hc == h && s.dev.place.under(&place)) {
        serial_println!("[USB] audio USB desconectado (puerto {})", port);
        audio::ACTIVE.store(false, Ordering::Release);
        crate::hda::set_usb_sink(crate::ac97::is_ready());
        st.hcs[h].release_device(s.dev);
    }
    if st.camera.as_ref().map(|c| c.hc == h && c.dev.place.under(&place)).unwrap_or(false) {
        let cam = st.camera.take().unwrap();
        serial_println!("[UVC] cámara desconectada (puerto {})", port);
        let Camera { mut dev, stream, .. } = cam;
        if let Some(s) = stream {
            // El dispositivo ya no está: sólo libera el endpoint.
            let dci_drop = s;
            drop(dci_drop);
        }
        for r in dev.rings.iter_mut() {
            *r = None;
        }
        st.hcs[h].release_device(dev);
    }
    let mut i = 0;
    while i < st.hid.len() {
        if st.hid[i].hc == h && st.hid[i].dev.place.under(&place) {
            let d = st.hid.remove(i);
            serial_println!("[USB] {} USB desconectado (puerto {})", d.what(), port);
            st.hcs[h].release_device(d.dev);
        } else {
            i += 1;
        }
    }
    while let Some(i) = st.storage.iter().position(|s| s.hc == h && s.dev.place.under(&place)) {
        let s = st.storage.remove(i);
        serial_println!("[USB] almacenamiento desconectado (puerto {})", port);
        storage::removed(&s);
        st.hcs[h].release_device(s.dev);
    }
    while let Some(i) = st.hubs.iter().rposition(|d| d.hc == h && d.dev.place.under(&place)) {
        let d = st.hubs.remove(i);
        serial_println!("[USB] hub desconectado (puerto {})", port);
        st.hcs[h].release_device(d.dev);
    }
    let mut i = 0;
    while i < st.devices.len() {
        if st.devices[i].hc == h && st.devices[i].dev.place.under(&place) {
            let a = st.devices.remove(i);
            serial_println!("[USB] dispositivo desconectado (puerto {})", port);
            st.hcs[h].release_device(a.dev);
        } else {
            i += 1;
        }
    }
}

/// Atiende al controlador: conexiones/desconexiones y datos de vídeo.
/// Barato si no pasa nada; llamar desde el bucle principal.
pub fn poll() {
    if STATE.load(Ordering::Acquire) != 2 {
        return;
    }
    with(|st| {
        dispatch(st);
        for d in st.hid.iter_mut() {
            d.tick();
        }
        if let Some(n) = st.nic.as_mut() {
            n.tend(&mut st.hcs[n.hc]);
        }
        if let Some(cam) = st.camera.as_mut() {
            if let Some(s) = cam.stream.as_mut() {
                if s.pump(&mut st.hcs[cam.hc], &mut cam.dev) {
                    cam.last_frame_ms = timer::uptime_ms();
                }
            }
        }
        let now = timer::uptime_ms();
        if now.saturating_sub(st.last_port_scan_ms) >= 400 {
            st.last_port_scan_ms = now;
            scan_hubs(st);
            if let Some(&(h, p, ..)) = st.late.iter().find(|l| now >= l.2) {
                if st.hcs[h].port_connected(p) && !st.places().any(|(c, q)| c == h && q.port == p) {
                    serial_println!("[USB] puerto {}: otro intento", p);
                    attach_root(st, h, p);
                }
                // Todavía vencido: no hacía falta o ya contestó.
                st.late.retain(|l| l.0 != h || l.1 != p || now < l.2);
            }
            for h in 0..st.hcs.len() {
                for p in 1..=st.hcs[h].max_ports {
                    if st.hcs[h].take_port_change(p) {
                        let connected = st.hcs[h].port_connected(p);
                        detach(st, h, Place { port: p, ..Place::default() });
                        st.late.retain(|l| l.0 != h || l.1 != p);
                        if connected {
                            // Deja que el dispositivo se estabilice tras conectarse.
                            let t = timer::uptime_ms();
                            while timer::uptime_ms().saturating_sub(t) < 100 {
                                core::hint::spin_loop();
                            }
                            serial_println!("[USB] conexión en el puerto {}", p);
                            attach_root(st, h, p);
                        }
                    }
                }
            }
        }
    });
}

/// Lista legible de lo que hay conectado por USB.
pub fn describe_devices() -> Vec<String> {
    with(|st| {
        let mut v = Vec::new();
        for d in &st.hid {
            v.push(format!("puerto {}: {} USB ({:04x}:{:04x})", d.dev.port, d.what(), d.dev.vendor(), d.dev.product()));
        }
        for d in &st.hubs {
            v.push(format!("puerto {}: hub de {} puertos", d.dev.port, d.ports));
        }
        if let Some(n) = &st.nic {
            v.push(format!("puerto {}: {} ({:04x}:{:04x})", n.dev.port, net::kind_name(), n.dev.vendor(), n.dev.product()));
        }
        if let Some(r) = &st.bt {
            v.push(format!("puerto {}: Bluetooth ({:04x}:{:04x})", r.dev.port, r.dev.vendor(), r.dev.product()));
        }
        if let Some(s) = &st.speaker {
            v.push(format!("puerto {}: audio USB ({:04x}:{:04x})", s.dev.port, s.dev.vendor(), s.dev.product()));
        }
        for s in &st.storage {
            v.push(format!(
                "puerto {}: almacenamiento {} {} ({} MiB)",
                s.dev.port,
                s.vendor,
                s.product,
                s.blocks * s.block_size as u64 / (1024 * 1024)
            ));
        }
        if let Some(c) = &st.camera {
            v.push(format!("puerto {}: cámara {}", c.dev.port, c.name));
        }
        for d in &st.devices {
            v.push(format!("puerto {}: dispositivo {:04x}:{:04x} clase {:02x} (sin driver)", d.dev.port, d.dev.vendor(), d.dev.product(), d.dev.dev_desc[4]));
        }
        v
    })
    .unwrap_or_default()
}

/// Memorias USB y discos externos. Puede haber varios: el de OrbytOS (si arrancó de uno) lo usa
/// el almacén; los programas ven el primero de los demás.
pub mod storage {
    use super::*;
    use core::sync::atomic::AtomicU32;

    static NEXT: AtomicU32 = AtomicU32::new(1);
    /// Disco del que se ocupa `persist` (0 = ninguno).
    static SYSTEM: AtomicU32 = AtomicU32::new(0);
    /// Bloques por turno: entre uno y otro, los demás dispositivos siguen funcionando.
    const TURN: u32 = 128;

    /// Lo que distingue al disco del sistema si se desenchufa y vuelve.
    type Key = (u16, u16, u64, String);
    static LOST: crate::memory::SpinLock<Option<Key>> = crate::memory::SpinLock::new(None);

    fn key(s: &msc::Storage) -> Key {
        (s.dev.vendor(), s.dev.product(), s.blocks, s.product.clone())
    }

    pub(super) fn add(st: &mut UsbState, mut s: msc::Storage) {
        s.id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut lost = LOST.lock();
        if lost.as_ref() == Some(&key(&s)) {
            *lost = None;
            s.id = SYSTEM.load(Ordering::Relaxed);
        }
        drop(lost);
        st.storage.push(s);
        CHANGES.fetch_add(1, Ordering::AcqRel);
    }

    /// Changes whenever a disk comes or goes.
    static CHANGES: AtomicU32 = AtomicU32::new(0);
    pub(crate) fn changes() -> u32 {
        CHANGES.load(Ordering::Acquire)
    }

    pub(super) fn removed(s: &msc::Storage) {
        CHANGES.fetch_add(1, Ordering::AcqRel);
        if s.id == SYSTEM.load(Ordering::Relaxed) {
            *LOST.lock() = Some(key(s));
        }
    }

    /// (número, tamaño de bloque) de cada disco conectado.
    pub(crate) fn list() -> Vec<(u32, u32)> {
        with_wait(|st| st.storage.iter().map(|s| (s.id, s.block_size)).collect()).unwrap_or_default()
    }

    pub(crate) fn set_system(id: u32) {
        SYSTEM.store(id, Ordering::Relaxed);
    }

    /// El disco que ven los programas.
    fn user(st: &mut UsbState) -> Option<&mut msc::Storage> {
        let sys = SYSTEM.load(Ordering::Relaxed);
        let i = st.storage.iter().position(|s| s.id != sys).or(if st.storage.is_empty() { None } else { Some(0) })?;
        st.storage.get_mut(i)
    }

    /// (fabricante, modelo, bloques, tamaño de bloque) del dispositivo conectado.
    ///
    /// Never waits: the desktop asks at every turn, and while something is being written to a
    /// slow stick it would stop each time. Then the answer is the last one.
    pub fn info() -> Option<(String, String, u64, u32)> {
        type Info = Option<(String, String, u64, u32)>;
        static LAST: crate::memory::SpinLock<Info> = crate::memory::SpinLock::new(None);
        let now: Option<Info> = with(|st| user(st).map(|s| (s.vendor.clone(), s.product.clone(), s.blocks, s.block_size)));
        match now {
            Some(i) => {
                *LAST.lock() = i.clone();
                i
            }
            None => LAST.lock().clone(),
        }
    }

    /// Hace `op(disco, controlador, primer bloque, cuántos)` por turnos hasta completar `count`.
    fn turns(
        system: bool,
        count: u32,
        mut op: impl FnMut(&mut msc::Storage, &mut Xhci, u32, u32) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut done = 0;
        while done < count {
            let n = (count - done).min(TURN);
            with_wait(|st| {
                let i = if system {
                    let sys = SYSTEM.load(Ordering::Relaxed);
                    st.storage.iter().position(|s| s.id == sys)
                } else {
                    let id = user(st).map(|s| s.id);
                    st.storage.iter().position(|s| Some(s.id) == id)
                };
                let s = &mut st.storage[i.ok_or("no hay memoria USB")?];
                // The mouse goes on meanwhile.
                let h = s.hc;
                let (here, mut rest) = core::mem::take(&mut st.hid).into_iter().partition(|d| d.hc == h);
                st.hcs[h].guests = here;
                let r = op(s, &mut st.hcs[h], done, n);
                rest.append(&mut st.hcs[h].guests);
                st.hid = rest;
                r
            })
            .unwrap_or(Err("USB ocupado"))?;
            done += n;
        }
        Ok(())
    }

    fn read(system: bool, lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
        turns(system, count, |s, hc, at, n| {
            let bs = s.block_size as usize;
            let part = buf.get_mut(at as usize * bs..(at + n) as usize * bs).ok_or("lectura fuera de rango")?;
            s.read(hc, lba + at as u64, n, part)
        })
    }

    fn write(system: bool, lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
        turns(system, count, |s, hc, at, n| {
            let bs = s.block_size as usize;
            let part = data.get(at as usize * bs..(at + n) as usize * bs).ok_or("escritura fuera de rango")?;
            s.write(hc, lba + at as u64, n, part)
        })
    }

    pub fn read_sectors(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
        read(false, lba, count, buf)
    }

    pub fn write_sectors(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
        write(false, lba, count, data)
    }

    pub(crate) fn system_read(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
        read(true, lba, count, buf)
    }

    pub(crate) fn system_write(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
        write(true, lba, count, data)
    }
}

/// API de cámara para el sistema (app Cámara, CameraKit, Terminal, LookIn…).
pub mod camera {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Status {
        /// La máquina no tiene controlador USB 3 (xHCI).
        NoController,
        /// Hay controlador pero ninguna webcam UVC conectada.
        NoCamera,
        /// Webcam lista, sin emitir.
        Idle,
        /// Emitiendo, esperando el primer frame.
        Starting,
        /// Emitiendo frames.
        Live,
    }

    pub fn status() -> Status {
        match STATE.load(Ordering::Acquire) {
            2 => {}
            _ => return Status::NoController,
        }
        // While a disk is being written there is no telling: as it was.
        static LAST: crate::memory::SpinLock<Status> = crate::memory::SpinLock::new(Status::NoCamera);
        let now = with(|st| match st.camera.as_ref() {
            None => Status::NoCamera,
            Some(c) => match c.stream.as_ref() {
                None => Status::Idle,
                Some(s) if s.asm.seq == 0 => Status::Starting,
                Some(_) => Status::Live,
            },
        });
        let mut last = LAST.lock();
        if let Some(s) = now {
            *last = s;
        }
        *last
    }

    pub fn present() -> bool {
        matches!(status(), Status::Idle | Status::Starting | Status::Live)
    }

    pub fn name() -> Option<String> {
        with(|st| st.camera.as_ref().map(|c| c.name.clone())).flatten()
    }

    /// Texto de diagnóstico: formato, resolución y estadísticas del flujo.
    pub fn describe() -> String {
        with(|st| match st.camera.as_ref() {
            None => String::from("sin cámara"),
            Some(c) => match c.stream.as_ref() {
                None => format!("{} · {}", c.name, c.info.summary()),
                Some(s) => format!(
                    "{} · {} {}x{} · {} frames · {} payloads · {} errores",
                    c.name,
                    match s.frame.fmt {
                        PixFmt::Mjpeg => "MJPEG",
                        PixFmt::Yuy2 => "YUY2",
                        PixFmt::Uyvy => "UYVY",
                        PixFmt::Nv12 => "NV12",
                        PixFmt::I420 => "I420",
                    },
                    s.frame.width,
                    s.frame.height,
                    s.asm.seq,
                    s.asm.payloads,
                    s.errors
                ),
            },
        })
        .unwrap_or_default()
    }

    /// Resoluciones disponibles (sin repetir), de menor a mayor.
    pub fn resolutions() -> Vec<(u16, u16)> {
        with(|st| {
            let mut v: Vec<(u16, u16)> = Vec::new();
            if let Some(c) = st.camera.as_ref() {
                for f in &c.info.frames {
                    if !v.contains(&(f.width, f.height)) {
                        v.push((f.width, f.height));
                    }
                }
            }
            v.sort_by_key(|&(w, h)| w as u32 * h as u32);
            v
        })
        .unwrap_or_default()
    }

    /// Enciende la cámara pidiendo una resolución cercana a `w`×`h`.
    pub fn start(w: u16, h: u16) -> Result<(), String> {
        if STATE.load(Ordering::Acquire) != 2 {
            return Err(String::from("No se ha detectado ninguna cámara (no hay controlador USB 3)"));
        }
        with(|st| {
            let cam = match st.camera.as_mut() {
                Some(c) => c,
                None => return Err(String::from("No se ha detectado ninguna cámara")),
            };
            if let Some(s) = cam.stream.as_ref() {
                if s.frame.width == w && s.frame.height == h {
                    return Ok(());
                }
                if let Some(f) = cam.info.pick_frame(w, h) {
                    if f.width == s.frame.width && f.height == s.frame.height {
                        return Ok(());
                    }
                }
                let old = cam.stream.take().unwrap();
                uvc::stop(&mut st.hcs[cam.hc], &mut cam.dev, &cam.info, old);
            }
            match uvc::start(&mut st.hcs[cam.hc], &mut cam.dev, &cam.info, w, h) {
                Ok(s) => {
                    cam.stream = Some(s);
                    cam.decoded_seq = 0;
                    cam.stream_started_ms = timer::uptime_ms();
                    Ok(())
                }
                Err(e) => {
                    serial_println!("[UVC] no se pudo encender: {}", e);
                    Err(String::from(e))
                }
            }
        })
        .unwrap_or_else(|| Err(String::from("la pila USB está ocupada")))
    }

    pub fn stop() {
        with(|st| {
            if let Some(cam) = st.camera.as_mut() {
                if let Some(s) = cam.stream.take() {
                    uvc::stop(&mut st.hcs[cam.hc], &mut cam.dev, &cam.info, s);
                    serial_println!("[UVC] cámara apagada");
                }
                cam.rgba = Vec::new();
                cam.decoded_seq = 0;
            }
        });
    }

    pub fn is_streaming() -> bool {
        with(|st| st.camera.as_ref().map(|c| c.stream.is_some()).unwrap_or(false)).unwrap_or(false)
    }

    /// Número de secuencia del último frame recibido (0 = ninguno).
    pub fn frame_seq() -> u64 {
        with(|st| st.camera.as_ref().and_then(|c| c.stream.as_ref()).map(|s| s.asm.seq).unwrap_or(0)).unwrap_or(0)
    }

    /// Milisegundos desde el último frame recibido (para detectar bloqueos).
    pub fn ms_since_frame() -> u64 {
        with(|st| {
            st.camera.as_ref().map(|c| {
                let t = if c.last_frame_ms != 0 { c.last_frame_ms } else { c.stream_started_ms };
                timer::uptime_ms().saturating_sub(t)
            })
        })
        .flatten()
        .unwrap_or(0)
    }

    /// Devuelve el frame más reciente en RGBA si es más nuevo que `after_seq`.
    /// Decodifica (MJPEG→RGBA o YUY2→RGBA) sólo cuando hace falta.
    pub fn frame_after(after_seq: u64) -> Option<(u64, u32, u32, Vec<u8>)> {
        super::poll();
        with(|st| {
            let cam = st.camera.as_mut()?;
            let s = cam.stream.as_mut()?;
            if s.asm.seq == 0 || s.asm.seq <= after_seq {
                return None;
            }
            if cam.decoded_seq != s.asm.seq {
                let raw = s.asm.done.as_ref()?;
                let fmt = s.frame.fmt;
                let (fw, fh) = (s.frame.width as u32, s.frame.height as u32);
                match decode(fmt, fw, fh, raw) {
                    Some((w, h, rgba)) => {
                        cam.w = w;
                        cam.h = h;
                        cam.rgba = rgba;
                        cam.decoded_seq = s.asm.seq;
                    }
                    None => {
                        // Frame corrupto: sáltalo.
                        cam.decoded_seq = s.asm.seq;
                        return None;
                    }
                }
            }
            if cam.rgba.is_empty() {
                return None;
            }
            Some((cam.decoded_seq, cam.w, cam.h, cam.rgba.clone()))
        })
        .flatten()
    }

    /// Último frame como JPEG (sólo cámaras MJPEG), con tablas Huffman completas
    /// para que cualquier decodificador lo acepte. `None` si no es más nuevo que `after_seq`.
    pub fn jpeg_after(after_seq: u64) -> Option<(u64, Vec<u8>)> {
        super::poll();
        with(|st| {
            let s = st.camera.as_ref()?.stream.as_ref()?;
            if s.frame.fmt != PixFmt::Mjpeg || s.asm.seq == 0 || s.asm.seq <= after_seq {
                return None;
            }
            let raw = s.asm.done.as_ref()?;
            let data = super::jpeg_fix::with_default_huffman(raw).unwrap_or_else(|| raw.clone());
            Some((s.asm.seq, data))
        })
        .flatten()
    }

    /// Formato del flujo actual: `Some(true)` si es MJPEG.
    pub fn is_mjpeg() -> Option<bool> {
        with(|st| st.camera.as_ref().and_then(|c| c.stream.as_ref()).map(|s| s.frame.fmt == PixFmt::Mjpeg)).flatten()
    }

    fn decode(fmt: PixFmt, w: u32, h: u32, raw: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        match fmt {
            PixFmt::Mjpeg => {
                let fixed = super::jpeg_fix::with_default_huffman(raw);
                let data: &[u8] = fixed.as_deref().unwrap_or(raw);
                match orbyt_gfx::image::decode_jpeg(data) {
                    Ok(img) if img.width > 0 && img.height > 0 => Some((img.width, img.height, img.rgba)),
                    _ => None,
                }
            }
            _ => Some((w, h, super::jpeg_fix::yuy2_to_rgba(raw, w, h))),
        }
    }
}

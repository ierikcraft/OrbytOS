//! Pila USB nativa de OrbytOS: controlador xHCI + clase de vídeo UVC.
//!
//! Todo funciona por sondeo desde el bucle principal (`poll`). La API pública
//! para apps está en [`camera`].

pub mod hid;
pub mod jpeg_fix;
pub mod msc;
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
use xhci::{UsbDevice, Xhci};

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
    storage: Option<msc::Storage>,
    last_port_scan_ms: u64,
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
    if USB.busy.swap(true, Ordering::Acquire) {
        return None;
    }
    let r = unsafe { (*USB.inner.get()).as_mut().map(f) };
    USB.busy.store(false, Ordering::Release);
    r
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
    if hcs.is_empty() {
        serial_println!("[USB] no hay controlador USB 3 (xHCI) en esta máquina");
        STATE.store(1, Ordering::Release);
        unsafe { *USB.inner.get() = Some(UsbState { hcs, devices: Vec::new(), camera: None, hid: Vec::new(), storage: None, last_port_scan_ms: 0 }) };
        return;
    }
    let mut st = UsbState { hcs, devices: Vec::new(), camera: None, hid: Vec::new(), storage: None, last_port_scan_ms: 0 };
    for h in 0..st.hcs.len() {
        for p in 1..=st.hcs[h].max_ports {
            let _ = st.hcs[h].take_port_change(p);
            if st.hcs[h].port_connected(p) {
                attach(&mut st, h, p);
            }
        }
    }
    STATE.store(2, Ordering::Release);
    unsafe { *USB.inner.get() = Some(st) };
}

pub fn controller_present() -> bool {
    STATE.load(Ordering::Acquire) == 2
}

fn attach(st: &mut UsbState, h: usize, port: u8) {
    let hc = &mut st.hcs[h];
    let speed = match hc.reset_port(port) {
        Ok(s) => s,
        Err(e) => {
            serial_println!("[USB] puerto {}: {}", port, e);
            return;
        }
    };
    let dev = match hc.address_device(port, speed) {
        Ok(d) => d,
        Err(e) => {
            serial_println!("[USB] puerto {}: no se pudo direccionar el dispositivo: {}", port, e);
            return;
        }
    };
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
        serial_println!("[USB] puerto {}: hub USB (los dispositivos detrás de hubs aún no se enumeran)", port);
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
    // Keyboards and mice (boot protocol)
    if let Some(b) = hid::parse(&dev.config) {
        match hid::start(&mut st.hcs[h], h, dev, b) {
            Ok(d) => st.hid.push(d),
            Err((dev, e)) => {
                serial_println!("[USB] puerto {}: HID no disponible: {}", port, e);
                st.devices.push(Attached { hc: h, dev });
            }
        }
        return;
    }
    // Pen drives and other USB disks
    if st.storage.is_none() {
        if let Some(b) = msc::parse(&dev.config) {
            match msc::start(&mut st.hcs[h], h, dev, b) {
                Ok(s) => st.storage = Some(s),
                Err((dev, e)) => {
                    serial_println!("[USB] puerto {}: almacenamiento no disponible: {}", port, e);
                    st.devices.push(Attached { hc: h, dev });
                }
            }
            return;
        }
    }
    st.devices.push(Attached { hc: h, dev });
}

fn read_product_name(hc: &mut Xhci, dev: &mut UsbDevice) -> Option<String> {
    let idx = dev.dev_desc[15];
    if idx == 0 {
        return None;
    }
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

fn detach_port(st: &mut UsbState, h: usize, port: u8) {
    if st.camera.as_ref().map(|c| c.hc == h && c.dev.port == port).unwrap_or(false) {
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
        if st.hid[i].hc == h && st.hid[i].dev.port == port {
            let mut d = st.hid.remove(i);
            serial_println!("[USB] {:?} USB desconectado (puerto {})", d.kind, port);
            for r in d.dev.rings.iter_mut() {
                *r = None;
            }
            st.hcs[h].release_device(d.dev);
        } else {
            i += 1;
        }
    }
    if st.storage.as_ref().map(|s| s.hc == h && s.dev.port == port).unwrap_or(false) {
        let mut s = st.storage.take().unwrap();
        serial_println!("[USB] almacenamiento desconectado (puerto {})", port);
        for r in s.dev.rings.iter_mut() {
            *r = None;
        }
        st.hcs[h].release_device(s.dev);
    }
    let mut i = 0;
    while i < st.devices.len() {
        if st.devices[i].hc == h && st.devices[i].dev.port == port {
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
        // Keyboard/mouse reports: take their events, leave the rest for the camera.
        if !st.hid.is_empty() {
            for h in 0..st.hcs.len() {
                let mut keep = Vec::new();
                let mut budget = 256;
                while budget > 0 {
                    budget -= 1;
                    let Some(e) = st.hcs[h].next_transfer_event() else { break };
                    match st.hid.iter_mut().find(|d| d.hc == h && d.owns(e.slot(), e.ep())) {
                        Some(d) => d.on_event(&mut st.hcs[h], e.code(), e.residual()),
                        None => keep.push(e),
                    }
                }
                for e in keep {
                    st.hcs[h].backlog.push_back(e);
                }
            }
            for d in st.hid.iter_mut() {
                d.tick();
            }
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
            for h in 0..st.hcs.len() {
                for p in 1..=st.hcs[h].max_ports {
                    if st.hcs[h].take_port_change(p) {
                        let connected = st.hcs[h].port_connected(p);
                        let known = st.camera.as_ref().map(|c| c.hc == h && c.dev.port == p).unwrap_or(false)
                            || st.devices.iter().any(|d| d.hc == h && d.dev.port == p)
                            || st.hid.iter().any(|d| d.hc == h && d.dev.port == p)
                            || st.storage.as_ref().map(|s| s.hc == h && s.dev.port == p).unwrap_or(false);
                        if known {
                            detach_port(st, h, p);
                        }
                        if connected {
                            // Deja que el dispositivo se estabilice tras conectarse.
                            let t = timer::uptime_ms();
                            while timer::uptime_ms().saturating_sub(t) < 100 {
                                core::hint::spin_loop();
                            }
                            serial_println!("[USB] conexión en el puerto {}", p);
                            attach(st, h, p);
                        }
                    }
                }
            }
            if st.camera.is_none() {
                // Sin eventos de transferencia que nadie vaya a leer.
                for hc in st.hcs.iter_mut() {
                    hc.backlog.clear();
                    while hc.next_event().is_some() {}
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
            v.push(format!("puerto {}: {} USB ({:04x}:{:04x})", d.dev.port, if d.kind == hid::Kind::Keyboard { "teclado" } else { "ratón" }, d.dev.vendor(), d.dev.product()));
        }
        if let Some(s) = &st.storage {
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

/// Memorias USB y discos externos.
pub mod storage {
    use super::*;

    /// (fabricante, modelo, bloques, tamaño de bloque) del dispositivo conectado.
    pub fn info() -> Option<(String, String, u64, u32)> {
        with(|st| st.storage.as_ref().map(|s| (s.vendor.clone(), s.product.clone(), s.blocks, s.block_size))).flatten()
    }

    pub fn read_sectors(lba: u64, count: u32, buf: &mut [u8]) -> Result<(), &'static str> {
        with(|st| match st.storage.as_mut() {
            Some(s) => {
                let h = s.hc;
                s.read(&mut st.hcs[h], lba, count, buf)
            }
            None => Err("no hay memoria USB"),
        })
        .unwrap_or(Err("USB ocupado"))
    }

    pub fn write_sectors(lba: u64, count: u32, data: &[u8]) -> Result<(), &'static str> {
        with(|st| match st.storage.as_mut() {
            Some(s) => {
                let h = s.hc;
                s.write(&mut st.hcs[h], lba, count, data)
            }
            None => Err("no hay memoria USB"),
        })
        .unwrap_or(Err("USB ocupado"))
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
        with(|st| match st.camera.as_ref() {
            None => Status::NoCamera,
            Some(c) => match c.stream.as_ref() {
                None => Status::Idle,
                Some(s) if s.asm.seq == 0 => Status::Starting,
                Some(_) => Status::Live,
            },
        })
        .unwrap_or(Status::Starting)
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
            PixFmt::Yuy2 => Some((w, h, super::jpeg_fix::yuy2_to_rgba(raw, w, h))),
        }
    }
}

//! Intel's Bluetooth chips start with only a loader: they are given their firmware each time they
//! are powered. Follows what the chips of 2017 on expect (Wireless-AC 9000, AX200, AX201, AX210, AX211).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::radio::{self, Packet};
use crate::{serial_println, thread, timer};

const SEND: u16 = 0xFC09;

fn wait(ms: u64, mut f: impl FnMut(&[u8]) -> bool) -> bool {
    let t0 = timer::uptime_ms();
    let clock = || timer::now_ns() / 1000;
    let mut last = clock();
    while timer::uptime_ms() < t0 + ms {
        match radio::receive() {
            Some(Packet::Event(e)) => {
                last = clock();
                if f(&e) {
                    return true;
                }
            }
            Some(_) => {}
            // Thousands of short answers come one after another, and a sleep lasts a whole tick
            // (4 ms): only if one is late.
            None if clock() < last + 3000 => thread::yield_now(),
            None => thread::sleep_ms(1),
        }
    }
    false
}

/// A command and what it answers, from its status on.
pub(super) fn ask(code: u16, params: &[u8], ms: u64) -> Option<Vec<u8>> {
    let mut c = code.to_le_bytes().to_vec();
    c.push(params.len() as u8);
    c.extend_from_slice(params);
    let sent = if code == SEND { radio::data(&c) } else { radio::command(&c) };
    let mut out = None;
    (sent && wait(ms, |e| {
        let mine = e.len() >= 6 && e[0] == 0x0E && e[3..5] == c[..2];
        if mine {
            out = Some(e[5..].to_vec());
        }
        mine
    }))
    .then_some(())?;
    out
}

/// Firmware in the pieces the loader takes: what they are, and their bytes.
fn send(kind: u8, data: &[u8]) -> Result<(), &'static str> {
    for part in data.chunks(252) {
        let mut p = Vec::with_capacity(253);
        p.push(kind);
        p.extend_from_slice(part);
        // The disk may be on USB too: while it writes, nobody reads what the radio says. A long
        // time, then, before taking it for silent.
        match ask(SEND, &p, 15_000) {
            Some(r) if r.first() == Some(&0) => {}
            Some(r) => {
                serial_println!("[BT] Intel: parte {} rechazada: {:02x?}", kind, r);
                return Err("el chip Intel rechaza su firmware");
            }
            None => {
                serial_println!("[BT] Intel: parte {} sin respuesta", kind);
                return Err("el chip Intel deja de contestar al recibir su firmware");
            }
        }
    }
    Ok(())
}

struct Version {
    /// 0x13 = AX201, 0x17 = AX210…
    variant: u8,
    loader: bool,
    /// Name of its files.
    file: String,
    /// Signed with elliptic curves (true) or RSA.
    curves: bool,
}

fn version() -> Result<Version, &'static str> {
    let v = ask(0xFC05, &[0xFF], 2000).ok_or("el chip Intel no responde")?;
    if v.first() != Some(&0) {
        return Err("el chip Intel no dice qué es");
    }
    if v.len() == 10 && v[1] == 0x37 {
        // (status, platform, variant, revision, firmware variant, its revision…)
        let file = match v[2] {
            0x13 => String::from("ibt-19-0-4"),
            h => format!("ibt-{}-{}-{}", h, v[3], v[5]),
        };
        serial_println!("[BT] Intel {:02x} rev {}, firmware {:02x} rev {}", v[2], v[3], v[4], v[5]);
        return Ok(Version { variant: v[2], loader: v[4] == 6, file, curves: false });
    }
    // Newer ones: a list of (what, length, value).
    let (mut top, mut radio_top, mut chip, mut image, mut curves) = (0u32, 0u32, 0u32, 0u8, false);
    let mut p = &v[1..];
    while p.len() >= 2 && p.len() >= 2 + p[1] as usize {
        let b = &p[2..2 + p[1] as usize];
        let n = b.iter().take(4).rev().fold(0u32, |a, &x| a << 8 | x as u32);
        match p[0] {
            0x10 => top = n,
            0x11 => radio_top = n,
            0x12 => chip = n,
            0x1C => image = n as u8,
            0x2F => curves = n == 1,
            _ => {}
        }
        p = &p[2 + b.len()..];
    }
    let part = |v: u32| (((v & 0xFFF) << 4 | v >> 24 & 0xF) as u16).swap_bytes();
    let file = format!("ibt-{:04x}-{:04x}", part(top), part(radio_top));
    let variant = (chip >> 16 & 0x3F) as u8;
    serial_println!("[BT] Intel {:02x}, imagen {:02x}, {}", variant, image, file);
    if chip == 0 {
        return Err("chip Intel desconocido");
    }
    Ok(Version { variant, loader: image == 1, file, curves })
}

/// Gives the radio its firmware, if it does not have it. A chip left halfway takes nothing more
/// until it goes back to its loader, so each new try starts from there.
pub(super) fn start(product: u16) -> Result<(), &'static str> {
    const TRIES: u32 = 4;
    let turn = radio::turn();
    let mut r = give(product);
    for n in 2..=TRIES {
        let Err(e) = r else { break };
        // Without its file there is nothing to try again.
        if radio::turn() != turn || e.starts_with("falta") || e.starts_with("este chip") || e.starts_with("esperando") {
            break;
        }
        serial_println!("[BT] {}: intento {} de {}", e, n, TRIES);
        radio::set_loader(false);
        radio::command(&[0x01, 0xFC, 8, 1, 1, 1, 0, 0, 0, 0, 0]);
        // It usually leaves USB and returns; then it is another radio, and starts afresh.
        for _ in 0..30 {
            thread::sleep_ms(100);
            if radio::turn() != turn {
                return Err("esperando a que vuelva");
            }
        }
        r = give(product);
    }
    r
}

fn give(product: u16) -> Result<(), &'static str> {
    radio::set_loader(false);
    let v = match version() {
        Ok(v) => v,
        // It may have been left halfway: from the start.
        Err(_) => {
            let _ = ask(0x0C03, &[], 1000);
            version()?
        }
    };
    if !v.loader {
        return Ok(());
    }
    // 8260 and 8265 name theirs differently, and older ones work with what they have inside.
    if v.variant < 0x11 {
        return Err("este chip Intel necesita un firmware que no está incluido");
    }
    let t0 = timer::uptime_ms();
    let fw = crate::firmware::load(&format!("{}.sfi", v.file)).map_err(|_| "falta el firmware de este chip Intel")?;
    radio::set_loader(true);
    let r = download(&v, &fw);
    if r.is_err() {
        radio::set_loader(false);
    }
    let boot = r?;
    // Start it: no answer, but it says when it is up.
    let b = boot.to_le_bytes();
    let up = radio::command(&[0x01, 0xFC, 8, 0, 1, 0, 1, b[0], b[1], b[2], b[3]])
        && wait(15_000, |e| e.len() >= 3 && e[0] == 0xFF && e[2] == 2);
    radio::set_loader(false);
    if !up {
        return Err("el firmware de Intel no arranca");
    }
    // Settings of this model.
    if let Ok(d) = crate::firmware::load(&format!("{}.ddc", v.file)) {
        let mut d = &d[..];
        while let Some(one) = d.first().and_then(|&n| d.get(..1 + n as usize)) {
            let _ = ask(0xFC8B, one, 1000);
            d = &d[one.len()..];
        }
    }
    serial_println!("[OK] Bluetooth Intel ({:04x}) con su firmware en {} ms", product, timer::uptime_ms() - t0);
    Ok(())
}

/// Sends the firmware; returns where it starts.
fn download(v: &Version, fw: &[u8]) -> Result<u32, &'static str> {
    const SHORT: &str = "el firmware de Intel está dañado";
    let part = |from: usize, n: usize| fw.get(from..from + n).ok_or(SHORT);
    let body = if v.variant >= 0x17 { 644 + 320 } else { 644 };
    if v.curves {
        send(0, part(644, 128)?)?;
        send(3, part(644 + 128, 96)?)?;
        send(2, part(644 + 224, 96)?)?;
    } else {
        send(0, part(0, 128)?)?;
        send(3, part(128, 256)?)?;
        send(2, part(388, 256)?)?;
    }
    // Orders for the loader, sent in groups of whole words.
    let mut boot = 0;
    let (mut from, mut at) = (body, body);
    while at < fw.len() {
        let h = part(at, 3)?;
        let (code, n) = (u16::from_le_bytes([h[0], h[1]]), 3 + h[2] as usize);
        let one = part(at, n)?;
        if code == 0xFC0E && n >= 7 {
            boot = u32::from_le_bytes([one[3], one[4], one[5], one[6]]);
        }
        at += n;
        if (at - from) % 4 == 0 {
            send(1, &fw[from..at])?;
            from = at;
        }
    }
    // (6, result, order, status)
    let mut good = false;
    if !wait(15_000, |e| {
        let mine = e.len() >= 7 && e[0] == 0xFF && e[2] == 6;
        good |= mine && e[3] == 0;
        if mine && e[3] != 0 {
            serial_println!("[BT] Intel: firmware no válido: {:02x?}", &e[2..7]);
        }
        mine
    }) {
        return Err("el chip Intel no termina de cargar su firmware");
    }
    if good { Ok(boot) } else { Err("el chip Intel rechaza su firmware") }
}

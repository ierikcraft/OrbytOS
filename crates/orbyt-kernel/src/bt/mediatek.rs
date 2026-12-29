//! MediaTek's Bluetooth chips (MT7921 and MT7922, that AMD sells as RZ608 and RZ616): empty until they are
//! given their program. Orders for that go as a command of the maker, and their answers are not
//! events: they have to be asked for by the control endpoint.

use alloc::format;
use alloc::vec::Vec;

use super::radio;
use crate::{serial_println, thread, timer};

/// Those that say who they are with the number of whoever assembled them.
const OTHERS: [(u16, u16); 39] = [
    (0x043E, 0x3109),
    (0x043E, 0x310C),
    (0x0489, 0xE0C8),
    (0x0489, 0xE0CD),
    (0x0489, 0xE0D8),
    (0x0489, 0xE0D9),
    (0x0489, 0xE0E0),
    (0x0489, 0xE0E2),
    (0x0489, 0xE0E4),
    (0x0489, 0xE0F1),
    (0x0489, 0xE0F2),
    (0x0489, 0xE0F5),
    (0x0489, 0xE0F6),
    (0x0489, 0xE102),
    (0x0489, 0xE113),
    (0x0489, 0xE118),
    (0x0489, 0xE11E),
    (0x04CA, 0x3801),
    (0x04CA, 0x3802),
    (0x04CA, 0x3804),
    (0x04CA, 0x38E4),
    (0x13D3, 0x3560),
    (0x13D3, 0x3563),
    (0x13D3, 0x3564),
    (0x13D3, 0x3567),
    (0x13D3, 0x3568),
    (0x13D3, 0x3578),
    (0x13D3, 0x3583),
    (0x13D3, 0x3585),
    (0x13D3, 0x3602),
    (0x13D3, 0x3603),
    (0x13D3, 0x3604),
    (0x13D3, 0x3605),
    (0x13D3, 0x3606),
    (0x13D3, 0x3607),
    (0x13D3, 0x3608),
    (0x13D3, 0x3614),
    (0x13D3, 0x3615),
    (0x35F5, 0x7922),
];

pub(super) fn ours(vendor: u16, product: u16) -> bool {
    vendor == 0x0E8D || OTHERS.contains(&(vendor, product))
}

fn register(reg: u32) -> Option<u32> {
    let mut b = [0u8; 4];
    let n = radio::control_in(0x40, 0x63, (reg >> 16) as u16, reg as u16, &mut b)?;
    (n == 4).then(|| u32::from_le_bytes(b))
}

const DOWNLOAD: u8 = 1;
const SWITCH: u8 = 6;

/// An order; returns the flag of its answer, and the answer.
fn order(op: u8, flag: u8, data: &[u8], ms: u64) -> Option<(u8, Vec<u8>)> {
    let n = (data.len() as u16 + 1).to_le_bytes();
    let mut c = Vec::with_capacity(8 + data.len());
    c.extend_from_slice(&[0x6F, 0xFC, data.len() as u8 + 5, 1, op, n[0], n[1], flag]);
    c.extend_from_slice(data);
    if !radio::command(&c) {
        return None;
    }
    let t0 = timer::uptime_ms();
    let mut b = [0u8; 64];
    while timer::uptime_ms() < t0 + ms {
        match radio::control_in(0x40, 1, 48, 0, &mut b) {
            // (event, length, direction, order, length, flag, ...)
            Some(n) if n >= 7 && b[0] == 0xE4 => return (b[3] == op).then(|| (b[6], b[7..n].to_vec())),
            None if !radio::present() => return None,
            _ if timer::uptime_ms() < t0 + 5 => thread::yield_now(),
            _ => thread::sleep_ms(1),
        }
    }
    None
}

/// The parts of a file: how to announce each to the chip, and its bytes.
fn parts(fw: &[u8]) -> Option<Vec<(&[u8], &[u8])>> {
    let word = |o: usize| fw.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let count = word(32 + 12)?;
    if count == 0 || count > 64 {
        return None;
    }
    (0..count)
        .map(|k| {
            let at = 96 + 64 * k;
            let (from, n) = (word(at + 4)?, word(at + 16)?);
            Some((fw.get(at + 12..at + 64)?, fw.get(from..from.checked_add(n)?)?))
        })
        .collect()
}

pub(super) fn start(product: u16) -> Result<(), &'static str> {
    let mut r = give(product);
    if r == Err(FAILED) {
        thread::sleep_ms(500);
        r = give(product);
    }
    r
}

const FAILED: &str = "el chip MediaTek rechaza su firmware";

fn give(product: u16) -> Result<(), &'static str> {
    const DEAF: &str = "el chip MediaTek no responde";
    let t0 = timer::uptime_ms();
    let id = register(0x7001_0200).ok_or(DEAF)? & 0xFFFF;
    let version = register(0x8002_1004).ok_or(DEAF)? & 0xFF;
    let flavor = register(0x7001_0020).ok_or(DEAF)? >> 7 & 1;
    serial_println!("[BT] MediaTek {:04x}, version {}, variante {}", id, version, flavor);
    if !matches!(id, 0x7961 | 0x7922) || flavor != 0 {
        return Err("este chip MediaTek necesita un firmware que no está incluido");
    }
    let fw = crate::firmware::load(&format!("BT_RAM_CODE_MT{:04X}_1_{:x}_hdr.bin", id, version + 1))
        .map_err(|_| "falta el firmware de este chip MediaTek")?;
    for (head, body) in parts(&fw).ok_or("el firmware de MediaTek está dañado")? {
        if body.is_empty() {
            continue;
        }
        let mut first = Vec::with_capacity(53);
        first.push(0);
        first.extend_from_slice(head);
        let mut tries = 20;
        let have = loop {
            match order(DOWNLOAD, 0, &first, 5000).ok_or(DEAF)?.0 {
                // It has it already.
                2 => break true,
                1 if tries > 0 => {
                    tries -= 1;
                    thread::sleep_ms(100);
                }
                1 => return Err(FAILED),
                _ => break false,
            }
        };
        if have {
            continue;
        }
        let last = body.len().div_ceil(250) - 1;
        for (k, c) in body.chunks(250).enumerate() {
            let flag = if k == 0 { 1 } else if k == last { 3 } else { 2 };
            if order(DOWNLOAD, flag, c, 15_000).ok_or(DEAF)?.0 == 1 {
                serial_println!("[BT] MediaTek: se queda en la parte {} de {}", k, last);
                return Err(FAILED);
            }
        }
    }
    thread::sleep_ms(100);
    // Its data endpoints start again when the radio does.
    radio::control_out(0x5E, 2, 0x7401, 0x1890, &0x0001_0001u32.to_le_bytes());
    order(SWITCH, 0, &[1], 10_000).ok_or("el firmware de MediaTek no arranca")?;
    serial_println!("[OK] Bluetooth MediaTek ({:04x}) con su firmware en {} ms", product, timer::uptime_ms() - t0);
    Ok(())
}

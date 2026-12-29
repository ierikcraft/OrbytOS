//! Realtek's Bluetooth chips work with the program they carry inside, but badly: it has to be
//! patched each time they are powered. The file brings a patch for each cut of the chip.

use alloc::format;
use alloc::vec::Vec;

use super::intel::ask;
use super::radio;
use crate::{serial_println, thread, timer};

/// The maker's number in the answer to "read local version".
const REALTEK: u16 = 0x005D;

struct Chip {
    lmp: u16,
    rev: u16,
    file: &'static str,
    /// Project numbers its file may carry.
    projects: &'static [u8],
    config: Option<&'static str>,
}

const SMALL: Option<&str> = Some("rtl8761bu_config.bin");
const CHIPS: [Chip; 9] = [
    Chip { lmp: 0x8723, rev: 0xD, file: "rtl8723d_fw.bin", projects: &[9], config: Some("rtl8821c_config.bin") },
    Chip { lmp: 0x8821, rev: 0xC, file: "rtl8821c_fw.bin", projects: &[10], config: Some("rtl8821c_config.bin") },
    Chip { lmp: 0x8761, rev: 0xB, file: "rtl8761bu_fw.bin", projects: &[14], config: SMALL },
    Chip { lmp: 0x8822, rev: 0xB, file: "rtl8822b_fw.bin", projects: &[8], config: Some("rtl8822b_config.bin") },
    Chip { lmp: 0x8822, rev: 0xC, file: "rtl8822cu_fw.bin", projects: &[13], config: SMALL },
    Chip { lmp: 0x8852, rev: 0xA, file: "rtl8852au_fw.bin", projects: &[18], config: SMALL },
    Chip { lmp: 0x8852, rev: 0xB, file: "rtl8852bu_fw.bin", projects: &[20], config: SMALL },
    Chip { lmp: 0x8852, rev: 0xC, file: "rtl8852cu_fw.bin", projects: &[25], config: SMALL },
    // No program is brought for it: the one inside will do.
    Chip { lmp: 0x8821, rev: 0xA, file: "", projects: &[2], config: None },
];

fn le16(b: &[u8], o: usize) -> Option<usize> {
    b.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
}

fn le32(b: &[u8], o: usize) -> Option<usize> {
    b.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

/// Which chip a file is for, from the notes at its end, read backwards: (what, length, value).
fn project(fw: &[u8]) -> Option<u8> {
    let mut at = fw.len().checked_sub(4).filter(|&n| fw[n..] == [0x51, 0x04, 0xFD, 0x77])?;
    loop {
        let [data, len, op] = *fw.get(at.checked_sub(3)?..at)? else { return None };
        match (op, len) {
            (0xFF, _) | (_, 0) => return None,
            (0, 1) => return Some(data),
            _ => at = at.checked_sub(3 + len as usize)?,
        }
    }
}

/// What has to be sent to a chip of that cut, out of the whole file.
fn patch(fw: &[u8], cut: u8, key: u8) -> Option<Vec<u8>> {
    let cut = cut as usize + 1;
    if fw.starts_with(b"Realtech") {
        let n = le16(fw, 12)?;
        let k = (0..n).find(|&k| le16(fw, 14 + 2 * k) == Some(cut))?;
        let len = le16(fw, 14 + 2 * n + 2 * k)?;
        let from = le32(fw, 14 + 4 * n + 4 * k).filter(|&f| f != 0)?;
        // Its last word is the version of the file.
        let mut out = fw.get(from..from.checked_add(len.checked_sub(4)?)?)?.to_vec();
        out.extend_from_slice(fw.get(8..12)?);
        return Some(out);
    }
    if !fw.starts_with(b"RTBTCore") {
        return None;
    }
    // Newer files: sections with pieces for each cut, that go by their turn.
    let mut pieces: Vec<(u8, &[u8])> = Vec::new();
    let end = fw.len().checked_sub(7)?;
    let mut at = 20;
    for _ in 0..le32(fw, 16)? {
        let (Some(kind), Some(len)) = (le32(fw, at), le32(fw, at + 4)) else { break };
        let Some(s) = at.checked_add(8 + len).filter(|&e| e <= end).and_then(|e| fw.get(at + 8..e)) else { break };
        at += 8 + len;
        if !(matches!(kind, 1 | 2) || kind == 3 && key != 0) {
            continue;
        }
        let mut p = 4;
        for _ in 0..le16(s, 0)? {
            let (Some(head), Some(len)) = (s.get(p..p + 4), le32(s, p + 4)) else { break };
            let Some(body) = (p + 8).checked_add(len).and_then(|e| s.get(p + 8..e)) else { break };
            p += 8 + len;
            if head[0] as usize != cut || (kind == 3 && head[2] != key) {
                continue;
            }
            let turn = pieces.iter().position(|x| x.0 >= head[1]).unwrap_or(pieces.len());
            pieces.insert(turn, (head[1], body));
        }
    }
    let out = pieces.iter().flat_map(|p| p.1.iter().copied()).collect::<Vec<u8>>();
    (!out.is_empty()).then_some(out)
}

struct Local {
    rev: u16,
    maker: u16,
    lmp: u16,
}

fn local() -> Option<Local> {
    let v = ask(0x1001, &[], 2000).filter(|v| v.len() >= 9 && v[0] == 0)?;
    let w = |k: usize| u16::from_le_bytes([v[k], v[k + 1]]);
    Some(Local { rev: w(2), maker: w(5), lmp: w(7) })
}

fn register(what: [u8; 5]) -> Option<[u8; 2]> {
    ask(0xFC61, &what, 2000).filter(|v| v.len() >= 3 && v[0] == 0).map(|v| [v[1], v[2]])
}

/// Whether the radio is one of these.
pub(super) fn ours() -> bool {
    // Left halfway, it may need to be told to start over.
    let v = local().or_else(|| {
        let _ = ask(0x0C03, &[], 1000);
        local()
    });
    v.is_some_and(|v| v.maker == REALTEK)
}

pub(super) fn start(product: u16) -> Result<(), &'static str> {
    const DEAF: &str = "el chip Realtek no responde";
    let t0 = timer::uptime_ms();
    let find = |v: &Local| CHIPS.iter().find(|c| c.lmp == v.lmp && c.rev == v.rev);
    let mut v = local().ok_or(DEAF)?;
    if find(&v).is_none() {
        // Already patched, before the machine was restarted: it then calls itself by the version
        // of the patch. That is thrown away, and it says its own name again.
        radio::command(&[0x66, 0xFC, 0]);
        thread::sleep_ms(200);
        v = local().ok_or(DEAF)?;
    }
    serial_println!("[BT] Realtek {:04x} rev {:04x}", v.lmp, v.rev);
    let Some(chip) = find(&v).filter(|c| !c.file.is_empty()) else {
        // It goes on with what it has inside.
        serial_println!("[INFO] Bluetooth Realtek: sin firmware para este chip; se usa el suyo");
        return Ok(());
    };
    let cut = ask(0xFC6D, &[], 2000).filter(|v| v.len() >= 2 && v[0] == 0).ok_or(DEAF)?[1];
    let key = register([0x10, 0xA4, 0xAD, 0x00, 0xB0]).map_or(0, |k| k[0]);
    let fw = crate::firmware::load(chip.file).map_err(|_| "falta el firmware de este chip Realtek")?;
    if !project(&fw).is_some_and(|p| chip.projects.contains(&p)) {
        return Err("el firmware de Realtek no es de este chip");
    }
    let mut data = patch(&fw, cut, key).ok_or("el firmware de Realtek no trae nada para este chip")?;
    if let (0, Some(c)) = (key, chip.config) {
        data.extend(crate::firmware::load(c).unwrap_or_default());
    }
    // Pieces with a number; the last one, even empty, is marked.
    let count = data.len() / 252 + 1;
    for k in 0..count {
        let number = if k == 0 { 0 } else { ((k - 1) % 0x7F + 1) as u8 };
        let part = &data[k * 252..data.len().min(k * 252 + 252)];
        let mut p = Vec::with_capacity(253);
        p.push(if k == count - 1 { number | 0x80 } else { number });
        p.extend_from_slice(part);
        // As with Intel's: the disk may be on the same USB.
        match ask(0xFC20, &p, 15_000) {
            Some(r) if r.first() == Some(&0) => {}
            r => {
                serial_println!("[BT] Realtek: parte {} de {}: {:02x?}", k + 1, count, r);
                return Err("el chip Realtek rechaza su firmware");
            }
        }
    }
    let v = local().ok_or("el firmware de Realtek no arranca")?;
    let name = format!("{:04x}{:04x}", v.rev, v.lmp);
    serial_println!("[OK] Bluetooth Realtek ({:04x}) con su firmware {} en {} ms", product, name, timer::uptime_ms() - t0);
    Ok(())
}

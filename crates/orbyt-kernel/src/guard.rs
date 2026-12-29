//! Safe start. The loader counts in ARRANQUE.STA (boot partition) the starts that never got to a
//! working screen; once this one has, the count goes back to zero. If the last start hung, this
//! one goes without what may have hung it: first the extras, then all that is not essential.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

pub const FILE: &[u8; 11] = b"ARRANQUESTA";
const MAGIC: &[u8; 8] = b"ORBYTARR";

static LEVEL: AtomicU8 = AtomicU8::new(0);
static OPEN: AtomicBool = AtomicBool::new(false);

/// What the file says. Also for the loader.
#[derive(Clone, Copy)]
pub struct Count {
    /// Starts in a row that did not finish.
    pub starts: u8,
    /// Times that only the safe mode has worked: from the second on, it stays.
    pub rescues: u8,
}

/// `None` if it is not that file. Another system than the one that counted starts afresh.
pub fn parse(b: &[u8]) -> Option<Count> {
    if b.len() < 512 || b[..8] != *MAGIC || b[8] != !b[9] {
        return None;
    }
    let same = b[12..16] == crate::version::BUILD.to_le_bytes();
    Some(if same { Count { starts: b[8], rescues: b[10] } } else { Count { starts: 0, rescues: 0 } })
}

pub fn encode(c: Count, out: &mut [u8; 512]) {
    out.fill(0);
    out[..8].copy_from_slice(MAGIC);
    (out[8], out[9], out[10]) = (c.starts, !c.starts, c.rescues);
    out[12..16].copy_from_slice(&crate::version::BUILD.to_le_bytes());
}

fn change(f: impl Fn(Count) -> Count) -> Result<(), &'static str> {
    let (kind, lba, _) = crate::persist::boot_file(FILE)?;
    let mut b = [0u8; 512];
    crate::persist::raw_read(kind, lba, 1, &mut b)?;
    let c = parse(&b).ok_or("ARRANQUE.STA no es de OrbytOS")?;
    encode(f(c), &mut b);
    crate::persist::raw_write(kind, lba, 1, &b)
}

/// The next start tries everything again.
pub fn forget() -> Result<(), &'static str> {
    OPEN.store(false, Ordering::Release);
    change(|_| Count { starts: 0, rescues: 0 })
}

/// `starts`: how many in a row with this one have not finished yet (0: not known).
pub fn set(starts: u8) {
    let level = match option_env!("ORBYT_SAFE_LEVEL") {
        Some("1") => 1,
        Some("2") => 2,
        _ => match starts {
            0 | 1 => 0,
            2 => 1,
            _ => 2,
        },
    };
    LEVEL.store(level, Ordering::Relaxed);
    OPEN.store(starts > 0, Ordering::Release);
    if level > 0 {
        crate::serial_println!("[INICIO] El arranque anterior no terminó: modo seguro {}", level);
    }
}

/// 0: normal. 1: without Wi-Fi, Bluetooth, sound, touchpad on I2C or laptop functions. 2: also
/// with one core, without wired network and without the PC's disks if the system is on USB.
pub fn level() -> u8 {
    LEVEL.load(Ordering::Relaxed)
}

/// This start has ended in an error screen: it does not count as good, whatever comes next.
pub fn failed() {
    OPEN.store(false, Ordering::Release);
}

/// Whether it is still to be seen if this start is good.
pub fn waiting() -> bool {
    OPEN.load(Ordering::Acquire)
}

/// This start is good.
pub fn passed() {
    if !OPEN.swap(false, Ordering::AcqRel) {
        return;
    }
    let level = level();
    let r = change(|c| {
        let rescues = if level > 0 { c.rescues.saturating_add(1) } else { 0 };
        // The next one counts one more: the same mode again.
        Count { starts: if rescues >= 2 { level } else { 0 }, rescues }
    });
    match r {
        Ok(()) => crate::serial_println!("[INICIO] Arranque correcto"),
        Err(e) => crate::serial_println!("[INICIO] No se pudo anotar el arranque: {}", e),
    }
}

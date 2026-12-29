//! Firmware of Wi-Fi and Bluetooth chips: FIRMWARE.PAK, in the boot partition next to the system
//! (written by tools/make_disk_image.py from the `firmware` folder).
//!
//! "ORBYTFW1", number of files, and for each: name (40 bytes), offset, compressed size, size, and
//! the SHA-256 of its contents.

use alloc::vec;
use alloc::vec::Vec;

use crate::persist;

const ENTRY: usize = 40 + 12 + 32;

fn le32(b: &[u8], o: usize) -> usize {
    b.get(o..o + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
}

fn find(name: &str) -> Result<Vec<u8>, &'static str> {
    let (kind, lba, size) = persist::boot_file(b"FIRMWAREPAK")?;
    let part = |off: usize, n: usize| -> Result<Vec<u8>, &'static str> {
        if off.checked_add(n).is_none_or(|end| end > size) {
            return Err("FIRMWARE.PAK está dañado");
        }
        let (first, last) = (off / 512, (off + n).div_ceil(512));
        let mut b = vec![0u8; (last - first) * 512];
        for (i, c) in b.chunks_mut(256 * 512).enumerate() {
            persist::raw_read(kind, lba + (first + i * 256) as u64, (c.len() / 512) as u32, c)?;
        }
        b.drain(..off - first * 512);
        b.truncate(n);
        Ok(b)
    };
    let head = part(0, 12)?;
    let count = le32(&head, 8);
    if &head[..8] != b"ORBYTFW1" || count > 256 {
        return Err("FIRMWARE.PAK está dañado");
    }
    let index = part(12, count * ENTRY)?;
    let named = |e: &&[u8]| e[..40].iter().take_while(|&&c| c != 0).eq(name.as_bytes());
    let e = index.chunks_exact(ENTRY).find(named).ok_or("no está en FIRMWARE.PAK")?;
    let (off, packed, full) = (le32(e, 40), le32(e, 44), le32(e, 48));
    let (data, _) = orbyt_gfx::png::inflate_raw_limited(&part(off, packed)?, full)?;
    if data.len() != full || crate::random::sha256(&data) != e[52..84] {
        return Err("FIRMWARE.PAK está dañado");
    }
    Ok(data)
}

pub fn load(name: &str) -> Result<Vec<u8>, &'static str> {
    let r = find(name);
    match &r {
        Ok(d) => crate::serial_println!("[OK] Firmware {} ({} KiB)", name, d.len() / 1024),
        Err(e) => crate::serial_println!("[INFO] Firmware {}: {}", name, e),
    }
    r
}

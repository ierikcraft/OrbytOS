//! The firmware's list of systems to start (variables Boot#### and BootOrder), through UEFI's
//! runtime services. They are called with the addresses they had at start-up: the kernel keeps
//! the firmware's memory map as it was (see `paging`).

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

static SERVICES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn set_services(table: u64) {
    SERVICES.store(table, Ordering::Release);
}

/// EFI_GLOBAL_VARIABLE.
const GLOBAL: [u8; 16] = [0x61, 0xDF, 0xE4, 0x8B, 0xCA, 0x93, 0xD2, 0x11, 0xAA, 0x0D, 0x00, 0xE0, 0x98, 0x03, 0x2B, 0x8C];
/// Kept without power, and visible at start-up and later.
const ATTRIBUTES: u32 = 7;

type Get = extern "efiapi" fn(*const u16, *const [u8; 16], *mut u32, *mut usize, *mut u8) -> usize;
type Set = extern "efiapi" fn(*const u16, *const [u8; 16], u32, usize, *const u8) -> usize;

/// The function at this offset of the table.
fn service(offset: u64) -> Option<u64> {
    let t = SERVICES.load(Ordering::Acquire);
    // "RUNTSERV"
    if t == 0 || unsafe { *(t as *const u64) } != 0x5652_4553_544E_5552 {
        return None;
    }
    Some(unsafe { *((t + offset) as *const u64) }).filter(|&f| f != 0)
}

fn quiet<R>(f: impl FnOnce() -> R) -> R {
    let on = crate::io::interrupts_enabled();
    unsafe { crate::io::cli() };
    let r = f();
    if on {
        unsafe { crate::io::sti() };
    }
    r
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn get(name: &str) -> Option<Vec<u8>> {
    let f: Get = unsafe { core::mem::transmute(service(72)?) };
    let (name, mut buf, mut n) = (utf16(name), vec![0u8; 4096], 4096usize);
    let r = quiet(|| f(name.as_ptr(), &GLOBAL, core::ptr::null_mut(), &mut n, buf.as_mut_ptr()));
    buf.truncate(n);
    (r == 0).then_some(buf)
}

fn set(name: &str, data: &[u8]) -> Result<(), &'static str> {
    let f: Set = unsafe { core::mem::transmute(service(88).ok_or("sin servicios de UEFI")?) };
    let name = utf16(name);
    match quiet(|| f(name.as_ptr(), &GLOBAL, ATTRIBUTES, data.len(), data.as_ptr())) {
        0 => Ok(()),
        _ => Err("el firmware no guarda la entrada"),
    }
}

/// Puts OrbytOS, in the boot partition with this GUID, first in the list. Returns its number.
pub fn add_boot_entry(part: [u8; 16], first: u64, sectors: u64) -> Result<u16, &'static str> {
    service(88).ok_or("este PC no arrancó con UEFI de 64 bits")?;
    let title: Vec<u8> = utf16("OrbytOS").into_iter().flat_map(u16::to_le_bytes).collect();
    let file: Vec<u8> = utf16("\\EFI\\BOOT\\BOOTX64.EFI").into_iter().flat_map(u16::to_le_bytes).collect();
    let mut path = vec![4u8, 1, 42, 0, 1, 0, 0, 0];
    path.extend(first.to_le_bytes());
    path.extend(sectors.to_le_bytes());
    path.extend(part);
    path.extend([2, 2, 4, 4]);
    path.extend((file.len() as u16 + 4).to_le_bytes());
    path.extend(file);
    path.extend([0x7F, 0xFF, 4, 0]);
    let mut option = 1u32.to_le_bytes().to_vec();
    option.extend((path.len() as u16).to_le_bytes());
    option.extend(&title);
    option.extend(path);

    let order: Vec<u16> = get("BootOrder").unwrap_or_default().chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
    // The entry of an OrbytOS installed before, or a free number.
    let mut number = None;
    for n in 0..256u16 {
        match get(&alloc::format!("Boot{:04X}", n)) {
            Some(o) if o.len() > 6 + title.len() && o[6..6 + title.len()] == title[..] => {
                number = Some(n);
                break;
            }
            None if number.is_none() && !order.contains(&n) => number = Some(n),
            _ => {}
        }
    }
    let number = number.ok_or("la lista del firmware está llena")?;
    set(&alloc::format!("Boot{:04X}", number), &option)?;
    let list: Vec<u8> = [number].into_iter().chain(order.into_iter().filter(|&n| n != number)).flat_map(u16::to_le_bytes).collect();
    set("BootOrder", &list)?;
    Ok(number)
}

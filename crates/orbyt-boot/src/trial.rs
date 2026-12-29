//! Runs before anything else: if this image is an update still on trial (see
//! `orbyt_kernel::bootvol`), counts this start and, after too many starts that never reached
//! the desktop, hands over to the previous system (BOOTPREV.EFI).
//!
//! Every failure here simply lets this image keep starting.

use core::ffi::c_void;
use core::ptr;

use orbyt_kernel::bootvol::{TrialState, TrialStatus, MAX_ATTEMPTS};
use orbyt_kernel::{guard, serial_println, version};

use crate::uefi::{
    BootServices, FileProtocol, Handle, LoadedImageProtocol, SimpleFileSystemProtocol, EFI_LOADER_DATA, EFI_SUCCESS,
    FILE_MODE_READ, FILE_MODE_WRITE, LOADED_IMAGE_PROTOCOL_GUID, SIMPLE_FILE_SYSTEM_PROTOCOL_GUID,
};

/// Turns an ASCII path into a NUL-terminated UTF-16 one.
const fn utf16<const N: usize>(s: &str) -> [u16; N] {
    let b = s.as_bytes();
    let mut out = [0u16; N];
    let mut i = 0;
    while i < b.len() {
        out[i] = b[i] as u16;
        i += 1;
    }
    out
}

static STATE_PATH: [u16; 32] = utf16("\\EFI\\BOOT\\UPDATE.STA");
static STARTS_PATH: [u16; 32] = utf16("\\ARRANQUE.STA");
static PREV_PATH: [u16; 32] = utf16("\\EFI\\BOOT\\BOOTPREV.EFI");

// In .bss, never on the stack (see MEM_MAP_BUF).
static mut SECTOR: [u8; 512] = [0; 512];

unsafe fn save(file: *mut FileProtocol, st: &TrialState) -> bool {
    let buf = &mut *(&raw mut SECTOR);
    st.encode(buf);
    let mut n = 512usize;
    ((*file).set_position)(file, 0) == EFI_SUCCESS
        && ((*file).write)(file, &mut n, buf.as_ptr().cast()) == EFI_SUCCESS
        && n == 512
        && ((*file).flush)(file) == EFI_SUCCESS
}

/// Counts this start in ARRANQUE.STA (see `orbyt_kernel::guard`): how many go in a row that did
/// not finish, with this one. 0 if the disk does not have that file.
unsafe fn count_start(root: *mut FileProtocol) -> u8 {
    let mut file: *mut FileProtocol = ptr::null_mut();
    if ((*root).open)(root, &mut file, STARTS_PATH.as_ptr(), FILE_MODE_READ | FILE_MODE_WRITE, 0) != EFI_SUCCESS {
        return 0;
    }
    let buf = &mut *(&raw mut SECTOR);
    let mut n = 512usize;
    let read = ((*file).read)(file, &mut n, buf.as_mut_ptr().cast());
    let mut starts = 0;
    if let Some(before) = guard::parse(buf).filter(|_| read == EFI_SUCCESS && n == 512) {
        starts = before.starts.saturating_add(1);
        guard::encode(guard::Count { starts, ..before }, buf);
        let mut n = 512usize;
        let ok = ((*file).set_position)(file, 0) == EFI_SUCCESS
            && ((*file).write)(file, &mut n, buf.as_ptr().cast()) == EFI_SUCCESS
            && ((*file).flush)(file) == EFI_SUCCESS;
        serial_println!("[BOOT] Arranque {} sin terminar (guardado: {})", starts, ok);
        // A stick that cannot be written to would always look the same.
        if !ok {
            starts = 0;
        }
    }
    ((*file).close)(file);
    starts
}

/// Returns how many starts in a row have not finished (see `count_start`).
pub unsafe fn check(image: Handle, bs: &BootServices) -> u8 {
    let mut p: *mut c_void = ptr::null_mut();
    if (bs.handle_protocol)(image, &LOADED_IMAGE_PROTOCOL_GUID, &mut p) != EFI_SUCCESS || p.is_null() {
        return 0;
    }
    let device = (*(p as *const LoadedImageProtocol)).device_handle;
    if device.is_null() {
        return 0;
    }
    let mut p: *mut c_void = ptr::null_mut();
    if (bs.handle_protocol)(device, &SIMPLE_FILE_SYSTEM_PROTOCOL_GUID, &mut p) != EFI_SUCCESS || p.is_null() {
        return 0;
    }
    let fs = p as *mut SimpleFileSystemProtocol;
    let mut root: *mut FileProtocol = ptr::null_mut();
    if ((*fs).open_volume)(fs, &mut root) != EFI_SUCCESS || root.is_null() {
        return 0;
    }
    let on_trial = check_volume(image, bs, root);
    let starts = count_start(root);
    ((*root).close)(root);
    // An update that hangs must give way to the previous system, not get by without drivers.
    if on_trial { starts.min(1) } else { starts }
}

/// True if this system is an update on trial.
unsafe fn check_volume(image: Handle, bs: &BootServices, root: *mut FileProtocol) -> bool {
    let mut file: *mut FileProtocol = ptr::null_mut();
    if ((*root).open)(root, &mut file, STATE_PATH.as_ptr(), FILE_MODE_READ | FILE_MODE_WRITE, 0) != EFI_SUCCESS {
        return false; // never updated
    }
    let mut n = 512usize;
    let read = ((*file).read)(file, &mut n, (&raw mut SECTOR).cast());
    let state = if read == EFI_SUCCESS && n == 512 { TrialState::parse(&*(&raw const SECTOR)) } else { None };
    let (mut go_back, mut on_trial) = (false, false);
    let mut prev_size = 0u32;
    if let Some(mut st) = state {
        prev_size = st.prev_size;
        // Only the image under trial acts on it: the previous system starts normally.
        if st.build == version::BUILD {
            match st.status {
                TrialStatus::Pending if st.attempts < MAX_ATTEMPTS => {
                    st.attempts += 1;
                    on_trial = true;
                    let ok = save(file, &st);
                    serial_println!(
                        "[BOOT] Actualización a prueba: arranque {} de {} (guardado: {})",
                        st.attempts,
                        MAX_ATTEMPTS,
                        ok
                    );
                }
                TrialStatus::Pending => {
                    serial_println!("[BOOT] La actualización no llega al escritorio: vuelve el sistema anterior");
                    st.status = TrialStatus::Failed;
                    go_back = save(file, &st);
                }
                TrialStatus::Failed => go_back = true,
                TrialStatus::Confirmed => {}
            }
        }
    }
    ((*file).close)(file);
    if go_back {
        start_previous(image, bs, root, prev_size as usize);
    }
    on_trial
}

/// Loads and starts BOOTPREV.EFI. Returns only if that was not possible.
unsafe fn start_previous(image: Handle, bs: &BootServices, root: *mut FileProtocol, size: usize) {
    let mut file: *mut FileProtocol = ptr::null_mut();
    if size == 0 || ((*root).open)(root, &mut file, PREV_PATH.as_ptr(), FILE_MODE_READ, 0) != EFI_SUCCESS {
        serial_println!("[BOOT][WARN] No hay sistema anterior");
        return;
    }
    let mut buf: *mut c_void = ptr::null_mut();
    if (bs.allocate_pool)(EFI_LOADER_DATA, size, &mut buf) != EFI_SUCCESS {
        ((*file).close)(file);
        return;
    }
    let mut got = 0usize;
    while got < size {
        let mut n = size - got;
        if ((*file).read)(file, &mut n, buf.cast::<u8>().add(got).cast()) != EFI_SUCCESS || n == 0 {
            break;
        }
        got += n;
    }
    ((*file).close)(file);
    let mut child: Handle = ptr::null_mut();
    let mut status = 1;
    if got == size {
        status = (bs.load_image)(0, image, ptr::null(), buf, size, &mut child);
    }
    (bs.free_pool)(buf);
    if status == EFI_SUCCESS {
        let r = (bs.start_image)(child, ptr::null_mut(), ptr::null_mut());
        serial_println!("[BOOT][WARN] El sistema anterior ha vuelto: {:#x}", r);
    } else {
        serial_println!("[BOOT][WARN] No se pudo cargar el sistema anterior: {:#x}", status);
    }
}

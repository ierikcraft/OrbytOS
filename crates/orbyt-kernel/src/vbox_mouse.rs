//! VirtualBox VMMDev (PCI 80EE:CAFE) seamless absolute pointer driver.
//!
//! Communicates via I/O BAR0 using 32-bit identity-mapped physical pointers
//! to 16-byte-aligned VMMDev request structures allocated once at boot.

use alloc::boxed::Box;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, fence};

use crate::io::outl;
use crate::memory::SpinLock;
use crate::pci;

const VBOX_VENDOR_ID: u16 = 0x80EE;
const VBOX_VMMDEV_DEVICE_ID: u16 = 0xCAFE;

const VMMDEV_VERSION: u32 = 0x0001_0004;
const VMMDEV_REQUEST_HEADER_VERSION: u32 = 0x0001_0001;
const VMMDEV_OSTYPE_UNKNOWN: u32 = 0;

const VMMDEVREQ_GET_MOUSE_STATUS: u32 = 1;
const VMMDEVREQ_SET_MOUSE_STATUS: u32 = 2;
const VMMDEVREQ_REPORT_GUEST_INFO: u32 = 50;

/// Guest supports receiving absolute pointer coordinates (0..=65535).
const VMMDEV_MOUSE_GUEST_CAN_ABSOLUTE: u32 = 1 << 0;
/// Host is actively sending absolute pointer coordinates.
const VMMDEV_MOUSE_HOST_WANTS_ABSOLUTE: u32 = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct VmmDevReqHeader {
    size: u32,
    version: u32,
    request_type: u32,
    rc: i32,
    reserved1: u32,
    reserved2: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VmmDevReportGuestInfo {
    header: VmmDevReqHeader,
    interface_version: u32,
    os_type: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VmmDevMouseStatus {
    header: VmmDevReqHeader,
    mouse_features: u32,
    pointer_x_pos: i32,
    pointer_y_pos: i32,
}

// VirtualBox validates request sizes exactly against its C structs.
const _: () = assert!(core::mem::size_of::<VmmDevReqHeader>() == 24);
const _: () = assert!(core::mem::size_of::<VmmDevReportGuestInfo>() == 32);
const _: () = assert!(core::mem::size_of::<VmmDevMouseStatus>() == 36);

#[repr(C, align(16))]
union VmmDevPacket {
    guest_info: VmmDevReportGuestInfo,
    mouse_status: VmmDevMouseStatus,
}

struct VmmDevState {
    io_port: u16,
    pkt_ptr: *mut VmmDevPacket,
    pkt_phys: u32,
    last_raw_x: i32,
    last_raw_y: i32,
}

unsafe impl Send for VmmDevState {}

static VMMDEV: SpinLock<Option<VmmDevState>> = SpinLock::new(None);
static ABSOLUTE_ACTIVE: AtomicBool = AtomicBool::new(false);

impl VmmDevState {
    unsafe fn send_request(&self) -> i32 {
        fence(Ordering::SeqCst);
        outl(self.io_port, self.pkt_phys);
        fence(Ordering::SeqCst);
        read_volatile(&raw const (*self.pkt_ptr).mouse_status.header.rc)
    }

    unsafe fn report_guest_info(&self) -> i32 {
        let info = &raw mut (*self.pkt_ptr).guest_info;
        write_volatile(
            info,
            VmmDevReportGuestInfo {
                header: VmmDevReqHeader {
                    size: core::mem::size_of::<VmmDevReportGuestInfo>() as u32,
                    version: VMMDEV_REQUEST_HEADER_VERSION,
                    request_type: VMMDEVREQ_REPORT_GUEST_INFO,
                    rc: -1,
                    reserved1: 0,
                    reserved2: 0,
                },
                interface_version: VMMDEV_VERSION,
                os_type: VMMDEV_OSTYPE_UNKNOWN,
            },
        );
        fence(Ordering::SeqCst);
        outl(self.io_port, self.pkt_phys);
        fence(Ordering::SeqCst);
        read_volatile(&raw const (*info).header.rc)
    }

    unsafe fn set_mouse_status(&self, features: u32) -> i32 {
        let st = &raw mut (*self.pkt_ptr).mouse_status;
        write_volatile(
            st,
            VmmDevMouseStatus {
                header: VmmDevReqHeader {
                    size: core::mem::size_of::<VmmDevMouseStatus>() as u32,
                    version: VMMDEV_REQUEST_HEADER_VERSION,
                    request_type: VMMDEVREQ_SET_MOUSE_STATUS,
                    rc: -1,
                    reserved1: 0,
                    reserved2: 0,
                },
                mouse_features: features,
                pointer_x_pos: 0,
                pointer_y_pos: 0,
            },
        );
        self.send_request()
    }

    unsafe fn get_mouse_status(&self) -> Option<(u32, i32, i32)> {
        let st = &raw mut (*self.pkt_ptr).mouse_status;
        write_volatile(
            st,
            VmmDevMouseStatus {
                header: VmmDevReqHeader {
                    size: core::mem::size_of::<VmmDevMouseStatus>() as u32,
                    version: VMMDEV_REQUEST_HEADER_VERSION,
                    request_type: VMMDEVREQ_GET_MOUSE_STATUS,
                    rc: -1,
                    reserved1: 0,
                    reserved2: 0,
                },
                mouse_features: 0,
                pointer_x_pos: 0,
                pointer_y_pos: 0,
            },
        );
        if self.send_request() < 0 {
            return None;
        }
        let features = read_volatile(&raw const (*st).mouse_features);
        let rx = read_volatile(&raw const (*st).pointer_x_pos);
        let ry = read_volatile(&raw const (*st).pointer_y_pos);
        Some((features, rx, ry))
    }
}

/// Discover VirtualBox VMMDev and enable seamless absolute pointer reporting.
/// Returns the VMMDev I/O base port if absolute pointer capability was enabled.
pub fn init() -> Option<u16> {
    let devs = pci::devices();
    let Some(dev) = devs
        .into_iter()
        .find(|d| d.vendor_id == VBOX_VENDOR_ID && d.device_id == VBOX_VMMDEV_DEVICE_ID)
    else {
        crate::serial_println!("[INFO] No VirtualBox VMMDev (80ee:cafe); using PS/2 relative mouse");
        return None;
    };

    let io_port = unsafe {
        let bar0_raw = pci::read_config(dev.bus, dev.slot, dev.func, 0x10);
        if (bar0_raw & 0x1) == 0 {
            return None;
        }
        let port = (bar0_raw & 0xFFFC) as u16;
        if port == 0 {
            return None;
        }
        let cmd = pci::read_config(dev.bus, dev.slot, dev.func, 0x04);
        pci::write_config(dev.bus, dev.slot, dev.func, 0x04, cmd | 0x05);
        port
    };

    let pkt = Box::new(VmmDevPacket {
        mouse_status: VmmDevMouseStatus {
            header: VmmDevReqHeader {
                size: 0,
                version: 0,
                request_type: 0,
                rc: -1,
                reserved1: 0,
                reserved2: 0,
            },
            mouse_features: 0,
            pointer_x_pos: 0,
            pointer_y_pos: 0,
        },
    });
    let pkt_ptr = Box::into_raw(pkt);
    let pkt_addr = pkt_ptr as u64;
    if pkt_addr >= 0x1_0000_0000 {
        unsafe { drop(Box::from_raw(pkt_ptr)) };
        return None;
    }

    let mut state = VmmDevState {
        io_port,
        pkt_ptr,
        pkt_phys: pkt_addr as u32,
        last_raw_x: i32::MIN,
        last_raw_y: i32::MIN,
    };

    unsafe {
        let rc = state.report_guest_info();
        if rc < 0 {
            crate::serial_println!("[WARN] VMMDev ReportGuestInfo failed (rc={})", rc);
            drop(Box::from_raw(pkt_ptr));
            return None;
        }
        // Keep GUEST_NEEDS_HOST_CURSOR clear so OrbytOS continues drawing its own pointer.
        let rc = state.set_mouse_status(VMMDEV_MOUSE_GUEST_CAN_ABSOLUTE);
        if rc < 0 {
            crate::serial_println!("[WARN] VMMDev SetMouseStatus failed (rc={})", rc);
            drop(Box::from_raw(pkt_ptr));
            return None;
        }
        if let Some((_features, rx, ry)) = state.get_mouse_status() {
            state.last_raw_x = rx;
            state.last_raw_y = ry;
        }
    }

    ABSOLUTE_ACTIVE.store(true, Ordering::Release);
    *VMMDEV.lock() = Some(state);
    Some(io_port)
}

/// Returns true if VMMDev absolute mouse integration was initialized.
pub fn is_absolute_active() -> bool {
    ABSOLUTE_ACTIVE.load(Ordering::Relaxed)
}

/// Query VirtualBox host absolute coordinates if the pointer moved since the last poll.
pub fn poll_absolute(screen_w: i32, screen_h: i32) -> Option<(i32, i32)> {
    if !ABSOLUTE_ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let mut guard = VMMDEV.lock();
    let state = guard.as_mut()?;

    let (features, rx, ry) = unsafe { state.get_mouse_status()? };
    if (features & VMMDEV_MOUSE_HOST_WANTS_ABSOLUTE) == 0 {
        return None;
    }
    if rx < 0 || ry < 0 || rx > 0xFFFF || ry > 0xFFFF {
        return None;
    }
    if rx == state.last_raw_x && ry == state.last_raw_y {
        return None;
    }

    state.last_raw_x = rx;
    state.last_raw_y = ry;

    let max_x = (screen_w - 1).max(0) as i64;
    let max_y = (screen_h - 1).max(0) as i64;
    let sx = ((rx as i64 * max_x + 32767) / 65535) as i32;
    let sy = ((ry as i64 * max_y + 32767) / 65535) as i32;
    Some((sx.clamp(0, (max_x as i32).max(0)), sy.clamp(0, (max_y as i32).max(0))))
}

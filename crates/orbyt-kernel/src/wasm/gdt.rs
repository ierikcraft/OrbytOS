//! OrbytOS Web: there are no segments in WebAssembly. Same constants, nothing to load.
pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
pub const TSS_SEL: u16 = 0x18;
pub const USER_DS: u16 = 0x28 | 3;
pub const USER_CS: u16 = 0x30 | 3;
pub const SYSRET_BASE: u16 = 0x20;

pub unsafe fn init() {}
pub unsafe fn init_ap() {}

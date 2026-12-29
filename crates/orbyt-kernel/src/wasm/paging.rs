//! OrbytOS Web: WebAssembly memory is one flat, already protected space.
pub fn init() {}
pub fn apply_pat() -> bool { false }
pub fn set_write_combining(_base: u64, _size: u64) -> bool { false }
pub fn apply_pat_ap() {}
pub fn guard_page(_addr: u64, _label: &'static str) -> bool { false }
pub fn unguard_page(_addr: u64) {}
pub fn map_mmio(_base: u64, _len: u64) -> bool { false }
pub fn is_mapped(_addr: u64) -> bool { true }
pub fn set_executable(_addr: u64) {}
pub fn describe_fault(_cr2: u64) -> Option<&'static str> { None }
pub fn protect_kernel(_stack_bottom: u64) {}
pub fn is_ready() -> bool { false }
pub fn free_user_slot() -> Option<u64> { None }
pub fn map_user(_virt: u64, _phys: u64, _size: u64, _exec_end: u64) -> bool { false }
pub fn map_user_more(_virt: u64, _phys: u64, _size: u64) -> bool { false }
pub fn unmap_user_more(_virt: u64, _size: u64) {}
pub fn unmap_user(_virt: u64) {}
pub fn enable_smep() -> bool { false }

pub fn set_uncached(_base: u64, _len: u64) {}

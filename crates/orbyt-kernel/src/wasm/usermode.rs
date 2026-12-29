//! OrbytOS Web: there is no ring 3 (x86 user mode) inside WebAssembly, so native programs
//! cannot run. Same API; everything reports that it is unavailable.
use alloc::string::String;
use alloc::vec::Vec;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SysFrame {
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub r11: u64,
    pub rcx: u64,
}

pub type ForeignAbi = fn(u64, &mut SysFrame) -> i64;
const NA: &str = "los programas nativos x86 no funcionan en este equipo en la nube";

pub fn set_foreign_abi(_h: Option<ForeignAbi>) {}
pub fn foreign_abi_registered() -> bool { false }
pub fn map_lazy(_addr: u64, _len: u64) -> bool { false }
pub fn unmap_lazy(_addr: u64, _len: u64) {}
pub fn demand_page(_addr: u64) -> bool { false }
pub const SLOT_BYTES: u64 = 1 << 39;
pub fn map_more(_addr: u64, _len: u64) -> bool { false }
pub fn unmap_more(_addr: u64, _len: u64) {}
pub fn map_alias(_addr: u64, _kaddr: u64, _len: u64) -> bool { false }
pub fn unmap_alias(_addr: u64, _len: u64) {}
pub fn more_bytes() -> u64 { 0 }
pub const KILLED_TIMEOUT: i64 = -1000;
pub const KILLED_FAULT: i64 = -1001;
pub fn init() {}
pub fn is_ready() -> bool { false }
pub fn is_running() -> bool { false }
pub fn user_range_ok(_ptr: u64, _len: u64) -> bool { false }
pub fn user_rsp() -> u64 { 0 }
pub fn set_user_rsp(_v: u64) {}
pub fn fx_area(_frame: &mut SysFrame) -> &mut [u8; crate::io::FX_BYTES] {
    static mut FX: [u8; crate::io::FX_BYTES] = [0; crate::io::FX_BYTES];
    unsafe { &mut *core::ptr::addr_of_mut!(FX) }
}
pub fn user_region() -> (u64, u64) { (0, 0) }
pub fn push_output(_bytes: &[u8]) {}
pub fn exit_program(code: i64) -> ! { panic!("exit_program({}) sin modo usuario", code) }
pub fn kill_program(code: i64, why: String) -> ! { panic!("kill_program({}): {}", code, why) }
pub fn sleep_ms(ms: u64) { crate::timer::sleep_ms(ms) }
pub fn wait_ms(ms: u64) { crate::timer::sleep_ms(ms) }
pub fn pid() -> u32 { 0 }
pub fn stop_program() {}
pub fn on_timer(_user_mode: bool) {}
pub fn on_user_fault(vector: u64, _rip: u64, _addr: u64) -> ! { panic!("fallo de usuario {}", vector) }

pub struct Outcome {
    pub pid: u32,
    pub code: i64,
    pub output: String,
    pub fault: Option<String>,
    pub ms: u64,
}

pub struct Image {
    pub segments: Vec<(u64, Vec<u8>, u64)>,
    pub entry: u64,
    pub exec_end: u64,
}

pub const ELF_BASE: u64 = 0x80_0000_0000;

impl Image {
    pub fn flat(code: &[u8]) -> Image {
        let len = code.len() as u64;
        Image { segments: alloc::vec![(0, code.to_vec(), len)], entry: 0, exec_end: (len + 4095) & !4095 }
    }
    pub fn elf(_b: &[u8]) -> Result<Image, &'static str> { Err(NA) }
}

pub fn run(_image: &Image, _budget_ms: u64) -> Result<Outcome, &'static str> { Err(NA) }

pub fn run_prepared(
    _size: u64,
    _budget_ms: u64,
    _foreign: bool,
    _setup: &mut dyn FnMut(u64, *mut u8, u64) -> Result<(u64, u64), String>,
) -> Result<Outcome, String> {
    Err(String::from(NA))
}

pub fn set_fs_base(_v: u64) {}

pub mod demos {
    pub fn hello() -> alloc::vec::Vec<u8> { alloc::vec::Vec::new() }
    pub fn read_kernel() -> alloc::vec::Vec<u8> { alloc::vec::Vec::new() }
    pub fn privileged() -> alloc::vec::Vec<u8> { alloc::vec::Vec::new() }
    pub fn spin() -> alloc::vec::Vec<u8> { alloc::vec::Vec::new() }
}
pub fn set_user_tick(_f: fn()) {}
pub static SAMPLING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
pub fn take_samples() -> alloc::vec::Vec<u64> { alloc::vec::Vec::new() }

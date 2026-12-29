//! OrbytOS Web: no ring 3, so no private address spaces. Same API as `space.rs`.
use crate::usermode::Outcome;
use alloc::string::String;

pub const TOP: u64 = 0x7FFF_FFFF_F000;
pub const FAULT: u64 = u64::MAX - 1;
pub const TICK: u64 = 255;
pub const P: u64 = 1;
pub const W: u64 = 2;
pub const OWNED: u64 = 1 << 9;
pub const PARKED: u64 = 1 << 10;
pub const NX: u64 = 1 << 63;
pub const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

pub fn active() -> bool { false }
pub fn kptr(a: u64) -> u64 { a }
pub fn frame_alloc(_zero: bool) -> Option<u64> { None }
pub fn frame_ref(_p: u64) {}
pub fn frame_refs(_p: u64) -> u16 { 0 }
pub fn frame_unref(_p: u64) {}
pub fn frames_used() -> usize { 0 }
pub fn taken(_a: u64) -> bool { true }

pub struct Space;
impl Space {
    pub fn new() -> Option<Space> { None }
    pub fn activate(&self) {}
    pub fn get(&self, _va: u64) -> u64 { 0 }
    pub fn set(&self, _va: u64, _e: u64) -> bool { false }
    pub fn walk(&self, _from: u64, _to: u64, _f: impl FnMut(u64, &mut u64)) {}
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Extra {
    pub fs_base: u64,
    pub gs_base: u64,
    pub fs: u16,
    pub gs: u16,
    pub ds: u16,
    pub es: u16,
    pub cs: u16,
    pub ss: u16,
    pub full: bool,
    pub rcx: u64,
    pub r11: u64,
}
impl Default for Extra {
    fn default() -> Extra {
        Extra { fs_base: 0, gs_base: 0, fs: 0, gs: 0, ds: 0, es: 0, cs: 0x33, ss: 0x2b, full: false, rcx: 0, r11: 0 }
    }
}
pub fn has_fsgsbase() -> bool { false }
pub fn save_extra() -> Extra { Extra::default() }
pub fn load_extra(_x: &Extra) {}
pub fn set_bases(_fs: u64, _gs: u64) {}

#[derive(Clone, Copy, Debug)]
pub struct Fault {
    pub vector: u64,
    pub error: u64,
    pub addr: u64,
    pub rax: u64,
}
pub fn fault() -> Fault { Fault { vector: 0, error: 0, addr: 0, rax: 0 } }
pub fn set_fault(_f: &Fault) {}

/// No other cores for programs here.
pub mod crew {
    use super::{Extra, Space};
    pub const SYSCALL: u64 = 256;
    pub const STOPPED: u64 = 257;
    pub struct Work<'a> {
        pub key: (i64, i64),
        pub regs: crate::usermode::SysFrame,
        pub rax: u64,
        pub rsp: u64,
        pub x: Extra,
        pub fx: &'a [u8; crate::io::FX_BYTES],
    }
    pub struct Taken {
        pub work: Work<'static>,
        pub vector: u64,
        pub error: u64,
        pub addr: u64,
        pub ran: u64,
        pub tag: u64,
    }
    pub fn count() -> usize { 0 }
    pub fn pending() -> bool { false }
    pub fn idle() -> Option<usize> { None }
    pub fn busy_for(_i: usize) -> Option<u64> { None }
    pub fn runs(_i: usize) -> Option<(i64, i64)> { None }
    pub fn order(_i: usize, _s: &Space, _ldt: &[u64], _tls: &[u64; 3], _tag: u64, _w: &Work) -> bool { false }
    pub fn stop(_which: u32) {}
    pub fn recall_all() {}
    pub fn recall_space(_s: &Space) {}
    pub fn take(_i: usize) -> Option<Taken> { None }
}
pub fn set_ldt(_entries: &[u64]) {}
pub fn set_tls(_i: usize, _d: u64) {}
pub fn run(
    _budget_ms: u64,
    _kfault: fn(u64, bool) -> bool,
    _setup: &mut dyn FnMut() -> Result<(u64, u64), String>,
    _teardown: &mut dyn FnMut(),
) -> Result<Outcome, String> {
    Err(String::from("los programas nativos x86 no funcionan en este equipo en la nube"))
}

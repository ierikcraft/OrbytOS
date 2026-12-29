//! OrbytOS Web: one core. Jobs run right away on it.
use alloc::boxed::Box;

pub type Job = Box<dyn FnOnce() + Send>;

pub fn lapic_eoi() {}
pub fn cpu_index() -> usize { 0 }
pub fn cpus_online() -> usize { 1 }
pub fn jobs_done() -> u64 { 0 }
pub fn busy() -> usize { 0 }
pub fn init(_tramp_page: u64, _logical_cpus: u32) {}
pub fn submit(_job: Job) -> bool { false }
pub fn run_anywhere<F: FnOnce() + Send + 'static>(f: F) { f() }
pub fn parallel_for<F: Fn(usize) + Sync>(n: usize, f: F) { (0..n).for_each(f) }

//! OrbytOS Web: threads.
//!
//! Each kernel thread is its own Web Worker. Every worker runs an instance of the same
//! module on the same (shared) memory, so a thread sees exactly what it would on a PC:
//! the heap, the file system, the locks. The page creates the worker; it starts in
//! `orbyt_web_thread_main` (crate `orbyt-web`) on a stack taken from the heap, runs the
//! closure and ends. Threads run truly in parallel, like on the PC's other cores.
use alloc::alloc::{alloc, dealloc, Layout};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::memory::SpinLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ready,
    Sleeping(u64),
    Finished,
}

#[derive(Clone, Debug)]
pub struct FaultedThread {
    pub id: u32,
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub id: u32,
    pub name: String,
    pub state: State,
    pub ticks: u64,
    pub cpu: Option<u8>,
}

/// Stack of each thread. Wasm frames are bigger than x86 ones; the PC uses 512 KB.
const STACK_BYTES: usize = 1024 * 1024;

struct Entry {
    id: u32,
    name: String,
    finished: bool,
    stack: usize,
    started: u64,
}

static THREADS: SpinLock<Vec<Entry>> = SpinLock::new(Vec::new());
static FAULTED: SpinLock<Vec<FaultedThread>> = SpinLock::new(Vec::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

/// Stack bounds per thread (indexed by id % SLOTS) so `stackguard` can tell how deep a
/// thread is without taking a lock.
const SLOTS: usize = 256;
static STACK_LO: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
static STACK_HI: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

type Job = Box<dyn FnOnce() + Send + 'static>;

fn stack_layout() -> Layout {
    Layout::from_size_align(STACK_BYTES, 16).unwrap()
}

pub fn schedule(frame: u64, _tick: bool) -> u64 {
    frame
}

/// Frees the stacks of threads that ended (their workers no longer touch them).
pub fn reap_finished() {
    let mut done = Vec::new();
    {
        let mut t = THREADS.lock();
        t.retain(|e| {
            if e.finished {
                done.push(e.stack);
                false
            } else {
                true
            }
        });
    }
    for s in done {
        unsafe { dealloc(s as *mut u8, stack_layout()) };
    }
}

pub fn is_worker_thread() -> bool {
    current_id() != 0
}

pub fn kill_current_on_fault(_reason: String) -> Option<u64> {
    None
}

/// A background thread panicked: record why (the desktop tells the user) and end it.
pub fn exit_on_fault(reason: String) -> ! {
    let id = current_id();
    let name = THREADS
        .lock()
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.name.clone())
        .unwrap_or_default();
    FAULTED.lock().push(FaultedThread { id, name, reason });
    exit()
}

pub fn take_faulted() -> Vec<FaultedThread> {
    core::mem::take(&mut *FAULTED.lock())
}

pub fn spawn<F: FnOnce() + Send + 'static>(name: &str, f: F) -> Result<u32, &'static str> {
    let stack = unsafe { alloc(stack_layout()) };
    if stack.is_null() {
        return Err("no hay memoria para otro hilo");
    }
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let top = stack as usize + STACK_BYTES;
    let slot = id as usize % SLOTS;
    STACK_LO[slot].store(stack as u64, Ordering::Release);
    STACK_HI[slot].store(top as u64, Ordering::Release);
    let job: Box<Job> = Box::new(Box::new(f));
    let job = Box::into_raw(job);
    THREADS.lock().push(Entry {
        id,
        name: String::from(name),
        finished: false,
        stack: stack as usize,
        started: crate::timer::ticks(),
    });
    if !crate::web::thread_spawn(job as u32, top as u32, id) {
        THREADS.lock().retain(|e| e.id != id);
        unsafe {
            drop(Box::from_raw(job));
            dealloc(stack, stack_layout());
        }
        return Err("el navegador no pudo crear otro hilo");
    }
    Ok(id)
}

/// Body of a new thread's worker (called by `orbyt_web_thread_main`).
///
/// # Safety
/// `job` must come from [`spawn`] and be run only once.
pub unsafe fn run_job(job: u32) -> ! {
    let job = Box::from_raw(job as *mut Job);
    job();
    exit()
}

pub fn pin_current_for_user() -> usize {
    0
}

pub fn release_user_cpu() {}

pub fn user_cpu() -> Option<usize> {
    None
}

/// Waits for the next tick (the browser runs the other work meanwhile).
pub fn idle_wait() {
    unsafe { crate::io::hlt() }
}

pub fn yield_now() {
    crate::web::idle(0)
}

pub fn sleep_ms(ms: u64) {
    crate::timer::sleep_ms(ms)
}

pub fn exit() -> ! {
    let id = current_id();
    if id == 0 {
        panic!("thread::exit en el hilo principal");
    }
    if let Some(e) = THREADS.lock().iter_mut().find(|e| e.id == id) {
        e.finished = true;
    }
    crate::web::thread_exit()
}

pub fn current_id() -> u32 {
    crate::web::thread_id()
}

/// Bounds of the current thread's stack, if it is a background thread.
pub fn current_stack() -> Option<(u64, u64)> {
    let id = current_id();
    if id == 0 {
        return None;
    }
    let slot = id as usize % SLOTS;
    let lo = STACK_LO[slot].load(Ordering::Acquire);
    (lo != 0).then(|| (lo, STACK_HI[slot].load(Ordering::Acquire)))
}

pub fn is_alive(id: u32) -> bool {
    id == 0 || THREADS.lock().iter().any(|e| e.id == id && !e.finished)
}

pub fn join(id: u32) {
    while is_alive(id) {
        crate::timer::sleep_ms(5);
    }
}

pub fn list() -> Vec<ThreadInfo> {
    let now = crate::timer::ticks();
    let mut v = alloc::vec![ThreadInfo { cpu: None, id: 0, name: String::from("principal"), state: State::Ready, ticks: now }];
    for e in THREADS.lock().iter() {
        v.push(ThreadInfo { cpu: None,
            id: e.id,
            name: e.name.clone(),
            state: if e.finished { State::Finished } else { State::Ready },
            ticks: now.saturating_sub(e.started),
        });
    }
    v
}

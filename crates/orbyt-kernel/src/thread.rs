//! Kernel threads with a preemptive round-robin scheduler (on the boot CPU).
//!
//! Every thread has its own stack (with an unmapped guard page at the bottom). A switch
//! happens inside the interrupt path: the timer interrupt (or `int 48`, used to yield)
//! has already saved all registers and the FPU/SSE state on the current stack, so the
//! scheduler only has to return a different saved frame for `isr_common` to resume.
//!
//! Thread 0 is the boot thread that runs the desktop; it never sleeps through the
//! scheduler, so there is always something to run. Code holding a `SpinLock` runs with
//! interrupts off and is never preempted.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::idt::InterruptFrame;
use crate::memory::SpinLock;
use crate::{paging, timer};

const STACK_BYTES: usize = 128 * 1024;
/// Timer ticks (4 ms each at 250 Hz) a thread runs before the next one gets the CPU.
const SLICE_TICKS: u32 = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ready,
    Sleeping(u64),
    Finished,
}

struct Thread {
    id: u32,
    name: String,
    /// Saved interrupt frame (valid while the thread is not running).
    rsp: u64,
    stack: Option<(*mut u8, Layout)>,
    state: State,
    ticks: u64,
}

unsafe impl Send for Thread {}

struct Sched {
    threads: Vec<Thread>,
    current: usize,
    slice: u32,
}

static SCHED: SpinLock<Sched> = SpinLock::new(Sched { threads: Vec::new(), current: 0, slice: 0 });
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Information about a thread, for listings.
#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub id: u32,
    pub name: String,
    pub state: State,
    pub ticks: u64,
}

fn ensure_main(s: &mut Sched) {
    if s.threads.is_empty() {
        s.threads.push(Thread {
            id: 0,
            name: String::from("principal"),
            rsp: 0,
            stack: None,
            state: State::Ready,
            ticks: 0,
        });
    }
}

/// Called with the saved frame of the interrupted code; returns the frame to resume.
pub fn schedule(frame: u64, tick: bool) -> u64 {
    if !ACTIVE.load(Ordering::Relaxed) || crate::smp::cpu_index() != 0 {
        return frame;
    }
    let mut s = SCHED.lock();
    let cur = s.current;
    s.threads[cur].rsp = frame;
    if tick {
        s.threads[cur].ticks += 1;
        s.slice += 1;
        if s.slice < SLICE_TICKS && s.threads[cur].state == State::Ready {
            return frame;
        }
    }
    let now = timer::uptime_ms();
    let n = s.threads.len();
    let mut next = None;
    for k in 1..=n {
        let i = (cur + k) % n;
        match s.threads[i].state {
            State::Ready => {
                next = Some(i);
                break;
            }
            State::Sleeping(until) if until <= now => {
                s.threads[i].state = State::Ready;
                next = Some(i);
                break;
            }
            _ => {}
        }
    }
    // Nothing else can run: the main thread always can.
    let next = next.unwrap_or(0);
    s.slice = 0;
    s.current = next;

    // Free finished threads (never the one being left: its stack is still in use).
    let mut i = 0;
    while i < s.threads.len() {
        if s.threads[i].state == State::Finished && i != cur && i != s.current {
            let t = s.threads.remove(i);
            if let Some((p, layout)) = t.stack {
                paging::unguard_page(p as u64);
                unsafe { dealloc(p, layout) };
            }
            if i < s.current {
                s.current -= 1;
            }
            continue;
        }
        i += 1;
    }
    let cur_idx = s.current;
    s.threads[cur_idx].rsp
}

extern "sysv64" fn thread_start(arg: *mut Box<dyn FnOnce() + Send>) -> ! {
    unsafe {
        let f = Box::from_raw(arg);
        asm!("sti");
        (*f)();
    }
    exit()
}

/// Starts a kernel thread running `f`. Returns its id.
pub fn spawn<F: FnOnce() + Send + 'static>(name: &str, f: F) -> Result<u32, &'static str> {
    let layout = Layout::from_size_align(STACK_BYTES, 4096).map_err(|_| "pila no válida")?;
    let stack = unsafe { alloc_zeroed(layout) };
    if stack.is_null() {
        return Err("sin memoria para la pila del hilo");
    }
    paging::guard_page(stack as u64, "desbordamiento de la pila de un hilo");
    let boxed: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(f));
    let arg = Box::into_raw(boxed);

    // Initial frame: `isr_common` will pop it and `iretq` into `thread_start(arg)`.
    let top = (stack as u64 + STACK_BYTES as u64) & !0xF;
    let frame_addr = top - 256;
    let frame_size = core::mem::size_of::<InterruptFrame>() as u64;
    let frame_addr = (frame_addr - frame_size) & !0xF;
    unsafe {
        let fr = &mut *(frame_addr as *mut InterruptFrame);
        core::ptr::write_bytes(fr as *mut InterruptFrame as *mut u8, 0, frame_size as usize);
        fr.rip = thread_start as usize as u64;
        fr.cs = crate::gdt::KERNEL_CS as u64;
        fr.rflags = 0x202;
        fr.rsp = top - 8; // as if called: rsp % 16 == 8 on entry
        fr.ss = crate::gdt::KERNEL_DS as u64;
        fr.rdi = arg as u64;
        // FPU/SSE state the thread starts with (a copy of the current one).
        let fx = ((frame_addr - 512) & !0xF) as *mut u8;
        asm!("fxsave [{}]", in(reg) fx, options(nostack));
    }

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut s = SCHED.lock();
    ensure_main(&mut s);
    s.threads.push(Thread {
        id,
        name: String::from(name),
        rsp: frame_addr,
        stack: Some((stack, layout)),
        state: State::Ready,
        ticks: 0,
    });
    ACTIVE.store(true, Ordering::Release);
    Ok(id)
}

/// Gives the CPU to another thread.
pub fn yield_now() {
    if ACTIVE.load(Ordering::Relaxed) && crate::smp::cpu_index() == 0 {
        unsafe { asm!("int 48") };
    }
}

/// Sleeps the current thread. On the main thread (or without threads) it just waits.
pub fn sleep_ms(ms: u64) {
    let until = timer::uptime_ms() + ms;
    let on_thread = {
        let mut s = SCHED.lock();
        let c = s.current;
        if ACTIVE.load(Ordering::Relaxed) && c != 0 && !s.threads.is_empty() {
            s.threads[c].state = State::Sleeping(until);
            true
        } else {
            false
        }
    };
    if on_thread {
        yield_now();
    } else {
        while timer::uptime_ms() < until {
            unsafe { asm!("sti; hlt") };
        }
    }
}

/// Ends the current thread.
pub fn exit() -> ! {
    {
        let mut s = SCHED.lock();
        let c = s.current;
        if c != 0 {
            s.threads[c].state = State::Finished;
        }
    }
    loop {
        yield_now();
        unsafe { asm!("sti; hlt") };
    }
}

/// Id of the running thread (0 = main).
pub fn current_id() -> u32 {
    let s = SCHED.lock();
    s.threads.get(s.current).map(|t| t.id).unwrap_or(0)
}

/// Whether the thread with this id is still alive.
pub fn is_alive(id: u32) -> bool {
    SCHED.lock().threads.iter().any(|t| t.id == id && t.state != State::Finished)
}

/// Waits (yielding) until the thread finishes.
pub fn join(id: u32) {
    while is_alive(id) {
        if current_id() == 0 {
            unsafe { asm!("sti; hlt") };
        } else {
            yield_now();
        }
    }
}

pub fn list() -> Vec<ThreadInfo> {
    let mut s = SCHED.lock();
    ensure_main(&mut s);
    s.threads.iter().map(|t| ThreadInfo { id: t.id, name: t.name.clone(), state: t.state, ticks: t.ticks }).collect()
}

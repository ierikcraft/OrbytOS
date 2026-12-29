//! Kernel threads with a preemptive round-robin scheduler that spreads them over every
//! CPU core.
//!
//! Every thread has its own stack (with an unmapped guard page at the bottom). A switch
//! happens inside the interrupt path: the timer interrupt (or `int 48`, used to yield)
//! has already saved all registers and the FPU/SSE state on the current stack, so the
//! scheduler only has to return a different saved frame for `isr_common` to resume.
//!
//! Thread 0 is the boot thread that runs the desktop; it never sleeps through the
//! scheduler, so there is always something to run on the boot CPU. Each secondary CPU
//! has a "home" context of its own (the loop that runs `smp` jobs), its fallback when
//! no thread is ready. When there are secondary CPUs, worker and app threads run only
//! on them, so the desktop owns the boot CPU and never waits for its turn; with a single
//! core the desktop gets most of it. Code holding a `SpinLock` runs with interrupts off
//! and is never preempted.

use alloc::alloc::{alloc_zeroed, dealloc, Layout};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::idt::InterruptFrame;
use crate::memory::SpinLock;
use crate::{paging, timer};

const STACK_BYTES: usize = 512 * 1024;
/// Timer ticks (4 ms each at 250 Hz) a thread runs before the next one gets the CPU.
const SLICE_TICKS: u32 = 3;
/// On a single core a worker gives the desktop back the CPU after one tick.
const WORKER_SLICE_SOLO: u32 = 1;
const MAX_CPUS: usize = 16;
const NO_CPU: u8 = u8::MAX;
const NO_THREAD: u32 = u32::MAX;
/// Ids of the per-CPU home contexts.
const HOME_BASE: u32 = 0xFFFF_FF00;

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
    /// CPU running it (or still leaving its stack), `NO_CPU` when free to be picked.
    on_cpu: u8,
    /// Only this CPU may run it.
    pin: Option<u8>,
    /// A CPU's own fallback context (thread 0 for the boot CPU).
    home: bool,
}

unsafe impl Send for Thread {}

struct Sched {
    threads: Vec<Thread>,
    /// Thread running on each CPU.
    cur: [u32; MAX_CPUS],
    slice: [u32; MAX_CPUS],
    /// Thread this CPU switched away from: it is still returning through that thread's
    /// stack, so it is handed to other CPUs only at this CPU's next switch.
    leaving: [u32; MAX_CPUS],
    /// Round-robin position per CPU.
    rr: [usize; MAX_CPUS],
}

#[derive(Clone, Debug)]
pub struct FaultedThread {
    pub id: u32,
    pub name: String,
    pub reason: String,
}

static SCHED: SpinLock<Sched> = SpinLock::new(Sched {
    threads: Vec::new(),
    cur: [NO_THREAD; MAX_CPUS],
    slice: [0; MAX_CPUS],
    leaving: [NO_THREAD; MAX_CPUS],
    rr: [0; MAX_CPUS],
});
static FAULTED: SpinLock<Vec<FaultedThread>> = SpinLock::new(Vec::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// Worker threads ready but not running (a hint for idle CPUs).
static SWITCHES: AtomicU64 = AtomicU64::new(0);

/// Information about a thread, for listings.
#[derive(Clone, Debug)]
pub struct ThreadInfo {
    pub id: u32,
    pub name: String,
    pub state: State,
    pub ticks: u64,
    /// CPU it is running on right now, if any.
    pub cpu: Option<u8>,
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
            on_cpu: 0,
            pin: Some(0),
            home: true,
        });
        s.cur[0] = 0;
    }
}

/// Registers the context a CPU is running now as its home, the first time it schedules.
fn ensure_home(s: &mut Sched, c: usize) {
    ensure_main(s);
    if s.cur[c] == NO_THREAD {
        let id = HOME_BASE + c as u32;
        s.threads.push(Thread {
            id,
            name: alloc::format!("núcleo {}", c),
            rsp: 0,
            stack: None,
            state: State::Ready,
            ticks: 0,
            on_cpu: c as u8,
            pin: Some(c as u8),
            home: true,
        });
        s.cur[c] = id;
    }
}

#[inline]
fn idx_of(s: &Sched, id: u32) -> Option<usize> {
    s.threads.iter().position(|t| t.id == id)
}

#[inline]
fn this_cpu() -> usize {
    crate::smp::cpu_index().min(MAX_CPUS - 1)
}

/// Whether CPU `c` may run thread `t` now (`cur` is the thread it is running).
fn runnable(t: &mut Thread, c: usize, now: u64, aps: bool) -> bool {
    if t.home {
        // Homes are fallbacks, for their own CPU; a secondary CPU's home also runs the
        // queued `smp` jobs, which go first.
        return c != 0 && t.id == HOME_BASE + c as u32 && (crate::smp::in_job(c) || crate::smp::has_jobs());
    }
    if t.on_cpu != NO_CPU && t.on_cpu as usize != c {
        return false;
    }
    match t.pin {
        Some(p) if p as usize != c => return false,
        // Unpinned work leaves the desktop's CPU alone when there are others, and the
        // core of a running ring-3 program when two more are left.
        None if c == 0 && aps => return false,
        None if c == APP_CPU.load(Ordering::Relaxed) && crate::smp::cpus_online() > 3 => return false,
        None if crate::smp::timer_core() == Some(c) => return false,
        _ => {}
    }
    match t.state {
        State::Ready => true,
        State::Sleeping(until) if until <= now => {
            t.state = State::Ready;
            true
        }
        _ => false,
    }
}

/// Picks what CPU `c` runs next (the current thread is `cur_idx`) and switches to it.
fn switch_next(s: &mut Sched, c: usize, cur_idx: usize, may_stay: bool) -> u64 {
    let now = timer::uptime_ms();
    let aps = crate::smp::cpus_online() > 1;
    let n = s.threads.len();
    let home_id = if c == 0 { 0 } else { HOME_BASE + c as u32 };
    let home_idx = idx_of(s, home_id).unwrap_or(cur_idx);
    let mut next = None;
    // On the boot CPU the desktop comes back after every worker's turn; a secondary
    // CPU runs queued jobs before threads.
    if c == 0 && !s.threads[cur_idx].home && s.threads[home_idx].state == State::Ready {
        next = Some(home_idx);
    } else if c != 0 && runnable(&mut s.threads[home_idx], c, now, aps) {
        next = Some(home_idx);
    }
    if next.is_none() {
        let start = s.rr[c].min(n.saturating_sub(1));
        for k in 1..=n {
            let i = (start + k) % n;
            if i == cur_idx && !may_stay {
                continue;
            }
            if runnable(&mut s.threads[i], c, now, aps) {
                next = Some(i);
                break;
            }
        }
    }
    let next = match next {
        Some(i) => i,
        None if may_stay && s.threads[cur_idx].state == State::Ready => cur_idx,
        None => home_idx,
    };
    if next != home_idx {
        s.rr[c] = next;
    }
    // Hand the thread this CPU left last time to the others; the one leaving now waits.
    let prev_leaving = s.leaving[c];
    if prev_leaving != NO_THREAD {
        if let Some(i) = idx_of(s, prev_leaving) {
            if s.cur[c] != prev_leaving && i != next && !s.threads[i].home {
                s.threads[i].on_cpu = NO_CPU;
            }
        }
        s.leaving[c] = NO_THREAD;
    }
    if next != cur_idx {
        if !s.threads[cur_idx].home {
            s.leaving[c] = s.threads[cur_idx].id;
        }
        SWITCHES.fetch_add(1, Ordering::Relaxed);
    }
    s.threads[next].on_cpu = c as u8;
    s.slice[c] = 0;
    s.cur[c] = s.threads[next].id;
    s.threads[next].rsp
}

/// Called with the saved frame of the interrupted code; returns the frame to resume.
pub fn schedule(frame: u64, tick: bool) -> u64 {
    if !ACTIVE.load(Ordering::Relaxed) {
        return frame;
    }
    let c = this_cpu();
    let mut s = SCHED.lock();
    ensure_home(&mut s, c);
    let cur_id = s.cur[c];
    let Some(cur_idx) = idx_of(&s, cur_id) else {
        return frame;
    };
    s.threads[cur_idx].rsp = frame;
    let next = pick(&mut s, c, cur_idx, frame, tick);
    // A core with a thread needs its tick; an idle one is woken when there is work.
    if s.cur[c] < HOME_BASE {
        crate::smp::arm_tick(c);
        crate::smp::working(c);
    }
    next
}

/// The boot CPU's tick: threads whose sleep is over (or that wait for a core) get one that
/// is idle. Idle cores have no tick of their own.
pub fn wake_due() {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let n = crate::smp::cpus_online().min(MAX_CPUS);
    if n < 2 {
        return;
    }
    let mut wake = 0u32;
    {
        let mut s = SCHED.lock();
        let now = timer::uptime_ms();
        for i in 0..s.threads.len() {
            for c in 1..n {
                let idle = s.cur[c] >= HOME_BASE && !crate::smp::in_job(c) && wake & (1 << c) == 0;
                if idle && !s.threads[i].home && s.threads[i].on_cpu == NO_CPU && runnable(&mut s.threads[i], c, now, true) {
                    wake |= 1 << c;
                    break;
                }
            }
        }
    }
    for c in 1..n {
        if wake & (1 << c) != 0 {
            crate::smp::wake_cpu(c);
        }
    }
}

/// Which frame CPU `c` goes on with, now running thread `cur_idx`.
fn pick(s: &mut Sched, c: usize, cur_idx: usize, frame: u64, tick: bool) -> u64 {
    let ready = s.threads[cur_idx].state == State::Ready;
    if tick {
        s.threads[cur_idx].ticks += 1;
        s.slice[c] += 1;
        let limit = if c == 0 && !s.threads[cur_idx].home { WORKER_SLICE_SOLO } else { SLICE_TICKS };
        // A secondary CPU's home in the middle of a job keeps the CPU until it is done;
        // an idle one gives the CPU to a ready thread at once.
        if s.threads[cur_idx].home && c != 0 && crate::smp::in_job(c) {
            return frame;
        }
        let home_idle = s.threads[cur_idx].home && c != 0;
        if s.slice[c] < limit && ready && !home_idle {
            return frame;
        }
    }
    switch_next(s, c, cur_idx, ready)
}

/// Frees stacks of finished threads outside interrupt context.
pub fn reap_finished() {
    let finished_stacks: Vec<(*mut u8, Layout)> = {
        let mut s = SCHED.lock();
        let busy: Vec<u32> = s.cur.iter().chain(s.leaving.iter()).copied().filter(|&id| id != NO_THREAD).collect();
        let mut stacks = Vec::new();
        let mut i = 0;
        while i < s.threads.len() {
            let t = &s.threads[i];
            if t.state == State::Finished && !t.home && t.on_cpu == NO_CPU && !busy.contains(&t.id) {
                let t = s.threads.remove(i);
                if let Some(st) = t.stack {
                    stacks.push(st);
                }
                continue;
            }
            i += 1;
        }
        for c in 0..MAX_CPUS {
            if s.rr[c] >= s.threads.len() {
                s.rr[c] = 0;
            }
        }
        stacks
    };
    for (p, layout) in finished_stacks {
        paging::unguard_page(p as u64);
        unsafe { dealloc(p, layout) };
    }
}

/// True when this CPU is executing a spawned worker/app thread (not a home context).
pub fn is_worker_thread() -> bool {
    if !ACTIVE.load(Ordering::Relaxed) {
        return false;
    }
    let c = this_cpu();
    let s = SCHED.lock();
    let id = s.cur[c];
    id != NO_THREAD && id != 0 && id < HOME_BASE
}

/// Terminates the currently faulting worker thread, records the fault for the UI/OS,
/// and returns the next ready thread's saved frame (falling back to the CPU's home).
pub fn kill_current_on_fault(reason: String) -> Option<u64> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let c = this_cpu();
    let (id, name, next_rsp) = {
        let mut s = SCHED.lock();
        let cur_id = s.cur[c];
        let cur = idx_of(&s, cur_id)?;
        if s.threads[cur].home {
            return None;
        }
        let id = s.threads[cur].id;
        let name = s.threads[cur].name.clone();
        s.threads[cur].state = State::Finished;
        let rsp = switch_next(&mut s, c, cur, false);
        (id, name, rsp)
    };
    crate::serial_println!("[HILO] '{}' ({}) terminado por un fallo: {}", name, id, reason);
    FAULTED.lock().push(FaultedThread { id, name, reason });
    Some(next_rsp)
}

/// Marks the running thread finished (homes are never finished). True if it was a thread.
fn finish_current() -> Option<(u32, String)> {
    let c = this_cpu();
    let mut s = SCHED.lock();
    let cur = idx_of(&s, s.cur[c])?;
    if s.threads[cur].home {
        return None;
    }
    s.threads[cur].state = State::Finished;
    Some((s.threads[cur].id, s.threads[cur].name.clone()))
}

/// Terminates the currently panicking worker/app thread cleanly without crashing OrbytOS.
pub fn exit_on_fault(reason: String) -> ! {
    if let Some((id, name)) = finish_current() {
        crate::serial_println!("[HILO] '{}' ({}) terminado por un pánico: {}", name, id, reason);
        FAULTED.lock().push(FaultedThread { id, name, reason });
    }
    loop {
        yield_now();
        unsafe { asm!("sti; hlt") };
    }
}

pub fn take_faulted() -> Vec<FaultedThread> {
    let mut f = FAULTED.lock();
    core::mem::take(&mut *f)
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
    reap_finished();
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
        fr.rip = thread_start as *const () as usize as u64;
        fr.cs = crate::gdt::KERNEL_CS as u64;
        fr.rflags = 0x202;
        fr.rsp = top - 8; // as if called: rsp % 16 == 8 on entry
        fr.ss = crate::gdt::KERNEL_DS as u64;
        fr.rdi = arg as u64;
        // FPU/SSE state the thread starts with (a copy of the current one).
        crate::io::save_fx(((frame_addr - crate::io::FX_BYTES as u64) & !63) as *mut u8);
    }

    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    {
        let mut s = SCHED.lock();
        ensure_main(&mut s);
        s.threads.push(Thread {
            id,
            name: String::from(name),
            rsp: frame_addr,
            stack: Some((stack, layout)),
            state: State::Ready,
            ticks: 0,
            on_cpu: NO_CPU,
            pin: None,
            home: false,
        });
    }
    ACTIVE.store(true, Ordering::Release);
    crate::smp::wake_idle();
    Ok(id)
}

/// The core a ring-3 program has to itself (see [`pin_current_for_user`]), or `usize::MAX`.
static APP_CPU: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(usize::MAX);

/// Keeps the running thread on `cpu` from now on, moving it there first.
pub(crate) fn pin_current_to(cpu: usize) {
    let moved = {
        let c = this_cpu();
        let mut s = SCHED.lock();
        let Some(i) = idx_of(&s, s.cur[c]) else { return };
        if s.threads[i].home {
            return;
        }
        s.threads[i].pin = Some(cpu as u8);
        c != cpu
    };
    // Give this CPU up: `cpu` takes the thread at its next switch.
    if moved {
        crate::smp::wake_idle();
    }
    while moved && this_cpu() != cpu {
        yield_now();
    }
}

/// Keeps the running thread on the boot CPU from now on.
pub fn pin_current_to_boot_cpu() {
    pin_current_to(0);
}

/// Moves the running thread (about to run a ring-3 program) to a core of its own: the
/// last one, so the desktop keeps the boot CPU and the program does not share with it.
/// While it runs, other threads keep off that core when there are at least two others.
/// With a single core it stays on the boot CPU.
pub fn pin_current_for_user() -> usize {
    // The main thread always stays on CPU 0 (see user_cpu): no core is set apart then.
    if current_id() == 0 {
        return 0;
    }
    let n = crate::smp::cpus_online();
    // Not the last core when there are enough: VirtualBox delivers every timer of the machine
    // from it, and a program that keeps it busy holds them all back (by over 30 s once).
    let cpu = match n {
        0 | 1 => 0,
        2 => 1,
        3 if crate::smp::timer_core().is_none() => 2,
        _ => n - 2,
    };
    if cpu != 0 {
        APP_CPU.store(cpu, Ordering::Release);
    }
    pin_current_to(cpu);
    cpu
}

/// The core ring-3 programs run on now (`None` if none is running).
pub fn user_cpu() -> Option<usize> {
    let c = APP_CPU.load(Ordering::Relaxed);
    if c != usize::MAX {
        Some(c)
    } else if crate::usermode::is_running() {
        Some(0)
    } else {
        None
    }
}

/// The ring-3 program ended: its core is for everyone again.
pub fn release_user_cpu() {
    APP_CPU.store(usize::MAX, Ordering::Release);
}

/// Gives the CPU to another thread.
pub fn yield_now() {
    // With interrupts off the caller holds a SpinLock (or is in an interrupt): switching
    // away would leave that lock held while another thread on this CPU spins for it with
    // interrupts off, and this CPU would never switch back. Just spin instead.
    if !crate::io::interrupts_enabled() {
        core::hint::spin_loop();
        return;
    }
    if ACTIVE.load(Ordering::Relaxed) {
        unsafe { asm!("int 48") };
    }
}

/// Waits for the next interrupt. The desktop (thread 0) calls this when it has nothing
/// to do: if a thread that must run on the boot CPU (a ring-3 program) is ready, it gets
/// the CPU now instead of after the desktop's whole time slice spent halted. The desktop
/// comes back at the next tick (see `switch_next`).
pub fn idle_wait() {
    if ACTIVE.load(Ordering::Relaxed) && crate::io::interrupts_enabled() {
        let c = this_cpu();
        let other_ready = c == 0 && {
            let now = timer::uptime_ms();
            let aps = crate::smp::cpus_online() > 1;
            let mut s = SCHED.lock();
            s.cur[c] == 0 && {
                let n = s.threads.len();
                (0..n).any(|i| !s.threads[i].home && runnable(&mut s.threads[i], c, now, aps))
            }
        };
        if other_ready {
            unsafe { asm!("int 48") };
            return;
        }
    }
    unsafe { asm!("cli") };
    crate::smp::rest(this_cpu());
}

/// Sleeps the current thread. On a home context (or without threads) it just waits.
pub fn sleep_ms(ms: u64) {
    let until = timer::uptime_ms() + ms;
    if !crate::io::interrupts_enabled() {
        // Holding a SpinLock: never switch threads (see `yield_now`).
        while timer::uptime_ms() < until {
            core::hint::spin_loop();
        }
        return;
    }
    let on_thread = ACTIVE.load(Ordering::Relaxed) && {
        let c = this_cpu();
        let mut s = SCHED.lock();
        match idx_of(&s, s.cur[c]) {
            Some(i) if !s.threads[i].home => {
                s.threads[i].state = State::Sleeping(until);
                true
            }
            _ => false,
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

/// The running thread sleeps until [`unpark`], unless `ready` already.
pub(crate) fn park(ready: &dyn Fn() -> bool) {
    {
        let c = this_cpu();
        let mut s = SCHED.lock();
        if ready() {
            return;
        }
        match idx_of(&s, s.cur[c]) {
            Some(i) if !s.threads[i].home => s.threads[i].state = State::Sleeping(u64::MAX),
            _ => return,
        }
    }
    yield_now();
}

/// Ends a [`park`].
pub(crate) fn unpark(id: u32) {
    let mut s = SCHED.lock();
    if let Some(i) = idx_of(&s, id) {
        if s.threads[i].state == State::Sleeping(u64::MAX) {
            s.threads[i].state = State::Ready;
        }
    }
}

/// Ends the current thread.
pub fn exit() -> ! {
    let _ = finish_current();
    loop {
        yield_now();
        unsafe { asm!("sti; hlt") };
    }
}

/// Id of the running thread (0 = main; home contexts of other CPUs count as threads
/// that are not the main one).
pub fn current_id() -> u32 {
    if !ACTIVE.load(Ordering::Relaxed) {
        return 0;
    }
    let c = this_cpu();
    let s = SCHED.lock();
    match s.cur[c] {
        NO_THREAD => {
            if c == 0 {
                0
            } else {
                HOME_BASE + c as u32
            }
        }
        id => id,
    }
}

/// Ends another thread (force quit of an app that stopped responding). It stops at its
/// next time slice; its stack is freed once no CPU is on it.
pub fn kill(id: u32) -> bool {
    let mut s = SCHED.lock();
    match idx_of(&s, id) {
        Some(i) if !s.threads[i].home => {
            s.threads[i].state = State::Finished;
            true
        }
        _ => false,
    }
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

/// Number of context switches since boot (all CPUs).
pub fn switches() -> u64 {
    SWITCHES.load(Ordering::Relaxed)
}

pub fn list() -> Vec<ThreadInfo> {
    let mut s = SCHED.lock();
    ensure_main(&mut s);
    s.threads
        .iter()
        .filter(|t| !t.home || t.id == 0)
        .map(|t| ThreadInfo {
            id: t.id,
            name: t.name.clone(),
            state: t.state,
            ticks: t.ticks,
            cpu: if t.on_cpu == NO_CPU { None } else { Some(t.on_cpu) },
        })
        .collect()
}

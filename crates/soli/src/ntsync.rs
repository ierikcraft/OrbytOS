//! `/dev/ntsync`: the semaphores, mutexes and events of Windows, for Wine. Without it every
//! `SetEvent` or `WaitForMultipleObjects` of a program is a message to Wine's server and back;
//! with it, one system call. Same interface as Linux's device of that name.
//!
//! Who waits is in a list, first come first served: whatever changes an object hands it over
//! right there, so nobody wakes up in vain.

use super::*;

pub(crate) const DEVICE: &str = "/dev/ntsync";
/// What a thread waits for here (see [`TState::Blocked`]).
const KEY_NT: u64 = 6 << 60;
const EOWNERDEAD: i64 = 130;
const EOVERFLOW: i64 = 75;
const EPERM: i64 = 1;
const MAX_WAIT: usize = 64;

pub(crate) enum Obj {
    Sem { count: u32, max: u32 },
    Mutex { owner: u32, count: u32, dead: bool },
    Event { manual: bool, on: bool },
}

type Shared = Rc<RefCell<Obj>>;

#[derive(Clone)]
pub(crate) enum NtFd {
    Device,
    Object(Shared),
}

impl Obj {
    fn free(&self, who: u32) -> bool {
        match *self {
            Obj::Sem { count, .. } => count > 0,
            Obj::Mutex { owner, count, .. } => owner == 0 || owner == who && count < u32::MAX,
            Obj::Event { on, .. } => on,
        }
    }

    /// Takes it for `who`. True: a mutex whose owner died with it.
    fn take(&mut self, who: u32) -> bool {
        match self {
            Obj::Sem { count, .. } => *count -= 1,
            Obj::Mutex { owner, count, dead } => {
                *owner = who;
                *count += 1;
                return core::mem::take(dead);
            }
            Obj::Event { manual, on } => *on = *manual,
        }
        false
    }
}

struct Waiter {
    tid: i64,
    /// Wants all of them at once, not any.
    all: bool,
    who: u32,
    objs: Vec<Shared>,
    alert: Option<Shared>,
    /// It has what it wanted: (which one, what the call returns).
    got: Option<(u32, i64)>,
}

impl Waiter {
    fn attempt(&self) -> Option<(u32, i64)> {
        let ret = |dead: bool| if dead { -EOWNERDEAD } else { 0 };
        if self.all {
            if !self.objs.is_empty() && self.objs.iter().all(|o| o.borrow().free(self.who)) {
                let mut dead = false;
                for o in &self.objs {
                    dead |= o.borrow_mut().take(self.who);
                }
                return Some((0, ret(dead)));
            }
        } else if let Some(i) = self.objs.iter().position(|o| o.borrow().free(self.who)) {
            let dead = self.objs[i].borrow_mut().take(self.who);
            return Some((i as u32, ret(dead)));
        }
        let a = self.alert.as_ref().filter(|a| a.borrow().free(self.who))?;
        a.borrow_mut().take(self.who);
        Some((self.objs.len() as u32, 0))
    }

    fn wants(&self, o: &Shared) -> bool {
        self.objs.iter().chain(&self.alert).any(|x| Rc::ptr_eq(x, o))
    }

    fn same(&self, w: &Waiter) -> bool {
        let eq = |a: &Shared, b: &Shared| Rc::ptr_eq(a, b);
        self.all == w.all
            && self.who == w.who
            && self.objs.len() == w.objs.len()
            && self.objs.iter().zip(&w.objs).all(|(a, b)| eq(a, b))
            && match (&self.alert, &w.alert) {
                (Some(a), Some(b)) => eq(a, b),
                (None, None) => true,
                _ => false,
            }
    }
}

static mut WAITERS: Vec<Waiter> = Vec::new();

fn waiters() -> &'static mut Vec<Waiter> {
    unsafe { &mut *core::ptr::addr_of_mut!(WAITERS) }
}

/// A session begins: nobody waits.
pub(crate) fn reset() {
    *waiters() = Vec::new();
}

/// Gives `o`, which has changed, to those who wait for it.
fn changed(o: &Shared) {
    let list = waiters();
    let mut i = 0;
    while i < list.len() {
        if list[i].got.is_some() || !list[i].wants(o) {
            i += 1;
            continue;
        }
        let tid = list[i].tid;
        let Some(t) = tasks().iter_mut().flat_map(|p| p.threads.iter_mut()).find(|t| t.tid == tid) else {
            list.remove(i); // it ended
            continue;
        };
        // One that is on its way back (its time was up, or a signal came) looks by itself.
        if matches!(t.state, TState::Blocked(KEY_NT, _)) {
            if let Some(r) = list[i].attempt() {
                list[i].got = Some(r);
                t.state = ready();
            }
        }
        i += 1;
    }
}

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap())
}

fn two(a: u32, b: u32) -> [u8; 8] {
    ((b as u64) << 32 | a as u64).to_le_bytes()
}

fn object(fd: u32) -> Result<Shared, i64> {
    match &*proc().handle(fd as u64)?.borrow() {
        Handle::Nt(NtFd::Object(o)) => Ok(o.clone()),
        _ => Err(-EINVAL),
    }
}

fn wait(all: bool, arg: u64) -> i64 {
    let Some(a) = uslice(arg, 40) else { return -EFAULT };
    let timeout = u64::from_le_bytes(a[..8].try_into().unwrap());
    let list = u64::from_le_bytes(a[8..16].try_into().unwrap());
    let (count, flags, who, alert, pad) = (word(a, 4) as usize, word(a, 6), word(a, 7), word(a, 8), word(a, 9));
    if count > MAX_WAIT || flags & !1 != 0 || pad != 0 || who == 0 {
        return -EINVAL;
    }
    let mut objs = Vec::with_capacity(count);
    if count > 0 {
        let Some(fds) = uslice(list, count as u64 * 4) else { return -EFAULT };
        for i in 0..count {
            match object(word(fds, i)) {
                Ok(o) if all && objs.iter().any(|x| Rc::ptr_eq(x, &o)) => return -EINVAL,
                Ok(o) => objs.push(o),
                Err(e) => return e,
            }
        }
    }
    let alert = match alert {
        0 => None,
        fd => match object(fd) {
            Ok(o) if matches!(&*o.borrow(), Obj::Event { .. }) => Some(o.clone()),
            Ok(_) => return -EINVAL,
            Err(e) => return e,
        },
    };
    let p = proc();
    let tid = p.threads[p.cur].tid;
    let mut me = Waiter { tid, all, who, objs, alert, got: None };
    // The same call again after waiting: what it was given meanwhile, if anything.
    let mut place = None;
    if let Some(i) = waiters().iter().position(|w| w.tid == tid) {
        if waiters()[i].same(&me) {
            me.got = waiters()[i].got;
            place = Some(i);
        } else {
            waiters().remove(i);
        }
    }
    if let Some((index, ret)) = me.got.or_else(|| me.attempt()) {
        if let Some(i) = place {
            waiters().remove(i);
        }
        return if put(arg + 20, &index.to_le_bytes()) { ret } else { -EFAULT };
    }
    let mut until = None;
    if timeout != u64::MAX {
        let now = if flags & 1 != 0 { clock::real_ns() } else { clock::mono_ns() };
        if timeout <= now {
            if let Some(i) = place {
                waiters().remove(i);
            }
            return -ETIMEDOUT;
        }
        until = Some(timer::uptime_ms() + (timeout - now).div_ceil(1_000_000));
    }
    if place.is_none() {
        waiters().push(me);
    }
    would_block(KEY_NT, until)
}

fn create(o: Obj) -> i64 {
    let fd = proc().add_fd(Handle::Nt(NtFd::Object(Rc::new(RefCell::new(o)))), 0);
    with_cloexec(fd, true)
}

pub(crate) fn request(h: NtFd, req: u64, arg: u64) -> i64 {
    if req >> 8 & 0xFF != b'N' as u64 {
        return -ENOTTY;
    }
    let nr = req & 0xFF;
    let pair = || uslice(arg, 8).map(|b| (word(b, 0), word(b, 1)));
    let one = || uslice(arg, 4).map(|b| word(b, 0));
    let o = match h {
        NtFd::Device => {
            if nr == 0x82 || nr == 0x83 {
                return wait(nr == 0x83, arg);
            }
            let Some((a, b)) = pair() else { return -EFAULT };
            return match nr {
                0x80 if a <= b => create(Obj::Sem { count: a, max: b }),
                0x84 if (a == 0) == (b == 0) => create(Obj::Mutex { owner: a, count: b, dead: false }),
                0x87 => create(Obj::Event { manual: a != 0, on: b != 0 }),
                0x80 | 0x84 => -EINVAL,
                _ => -ENOTTY,
            };
        }
        NtFd::Object(o) => o,
    };
    let done = |was: &[u8]| if put(arg, was) { 0 } else { -EFAULT };
    let mut b = o.borrow_mut();
    match (nr, &mut *b) {
        (0x81, Obj::Sem { count, max }) => {
            let Some(n) = one() else { return -EFAULT };
            let was = *count;
            match was.checked_add(n) {
                Some(v) if v <= *max => *count = v,
                _ => return -EOVERFLOW,
            }
            drop(b);
            changed(&o);
            done(&was.to_le_bytes())
        }
        (0x85, Obj::Mutex { owner, count, .. }) => {
            let Some((who, _)) = pair() else { return -EFAULT };
            if who == 0 {
                return -EINVAL;
            }
            if *owner != who {
                return -EPERM;
            }
            let was = *count;
            *count -= 1;
            if *count == 0 {
                *owner = 0;
                drop(b);
                changed(&o);
            }
            done(&two(who, was))
        }
        (0x86, Obj::Mutex { owner, count, dead }) => {
            let Some(who) = one() else { return -EFAULT };
            if who == 0 {
                return -EINVAL;
            }
            if *owner != who {
                return -EPERM;
            }
            (*owner, *count, *dead) = (0, 0, true);
            drop(b);
            changed(&o);
            0
        }
        (0x88 | 0x8A, Obj::Event { on, .. }) => {
            let was = core::mem::replace(on, true);
            drop(b);
            changed(&o);
            if nr == 0x8A {
                if let Obj::Event { on, .. } = &mut *o.borrow_mut() {
                    *on = false;
                }
            }
            done(&(was as u32).to_le_bytes())
        }
        (0x89, Obj::Event { on, .. }) => {
            let was = core::mem::replace(on, false);
            done(&(was as u32).to_le_bytes())
        }
        (0x8B, Obj::Sem { count, max }) => done(&two(*count, *max)),
        (0x8C, Obj::Mutex { owner, count, dead }) => match done(&two(*owner, *count)) {
            0 if *dead => -EOWNERDEAD,
            r => r,
        },
        (0x8D, Obj::Event { manual, on }) => done(&two(*manual as u32, *on as u32)),
        _ => -ENOTTY,
    }
}

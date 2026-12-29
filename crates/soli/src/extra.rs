//! Linux calls that event loops and desktop programs rely on beyond the basics: timers
//! as descriptors (timerfd), signals as descriptors (signalfd), file watches (inotify),
//! waiting for signals, POSIX timers, vectored and batched I/O, and the calls Linux
//! answers with a refusal or a no-op in a container like this one.

use super::*;

// ───────────────────────── timerfd ─────────────────────────

/// A timer read as a descriptor: readable once it expired, reading gives how many times.
pub(crate) struct TimerFd {
    realtime: bool,
    /// Next expiry, monotonic nanoseconds; 0 = disarmed.
    next_ns: u64,
    interval_ns: u64,
    pub(crate) nonblock: bool,
}

/// The earliest moment (uptime ms) a timer seen while scanning descriptors expires: waits
/// stop then to look again.
static mut TIMER_HINT: u64 = u64::MAX;

pub(crate) fn take_timer_hint() -> u64 {
    unsafe { core::mem::replace(&mut *core::ptr::addr_of_mut!(TIMER_HINT), u64::MAX) }
}

fn hint_at_ns(due_ns: u64) {
    let now = clock::mono_ns();
    let ms = timer::uptime_ms() + due_ns.saturating_sub(now) / 1_000_000 + 1;
    unsafe {
        let h = &mut *core::ptr::addr_of_mut!(TIMER_HINT);
        *h = (*h).min(ms);
    }
}

impl TimerFd {
    /// Expirations since the last read (not consumed).
    fn pending(&self) -> u64 {
        if self.next_ns == 0 {
            return 0;
        }
        let now = clock::mono_ns();
        if now < self.next_ns {
            return 0;
        }
        if self.interval_ns == 0 {
            1
        } else {
            1 + (now - self.next_ns) / self.interval_ns
        }
    }

    fn consume(&mut self) -> u64 {
        let n = self.pending();
        if n > 0 {
            if self.interval_ns == 0 {
                self.next_ns = 0;
            } else {
                self.next_ns += n * self.interval_ns;
            }
        }
        n
    }

    pub(crate) fn ready(&self) -> u32 {
        if self.pending() > 0 {
            1
        } else {
            if self.next_ns != 0 {
                hint_at_ns(self.next_ns);
            }
            0
        }
    }
}

fn ts_ns(p: u64) -> Option<u64> {
    let s = get_u64(p)?;
    let ns = get_u64(p + 8)?;
    Some(s.saturating_mul(1_000_000_000).saturating_add(ns))
}

fn put_ts(p: u64, ns: u64) -> bool {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    b[8..].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    put(p, &b)
}

pub(crate) fn timerfd_create(clockid: u64, flags: u64) -> i64 {
    // CLOCK_REALTIME, MONOTONIC, BOOTTIME, REALTIME_ALARM, BOOTTIME_ALARM
    if !matches!(clockid, 0 | 1 | 7 | 8 | 9) {
        return -EINVAL;
    }
    let t = TimerFd { realtime: matches!(clockid, 0 | 8), next_ns: 0, interval_ns: 0, nonblock: flags & 0x800 != 0 };
    let fd = proc().add_fd(Handle::TimerFd(t), 0);
    with_cloexec(fd, flags & 0x80000 != 0)
}

fn with_timer<T>(fd: u64, f: impl FnOnce(&mut TimerFd) -> T) -> Result<T, i64> {
    let h = proc().handle(fd).map_err(|_| -EBADF)?;
    let mut hb = h.borrow_mut();
    match &mut *hb {
        Handle::TimerFd(t) => Ok(f(t)),
        _ => Err(-EINVAL),
    }
}

fn itimerspec_of(t: &TimerFd) -> [u64; 2] {
    let left = if t.next_ns == 0 { 0 } else { t.next_ns.saturating_sub(clock::mono_ns()).max(1) };
    [t.interval_ns, left]
}

pub(crate) fn timerfd_settime(fd: u64, flags: u64, new: u64, old: u64) -> i64 {
    let (Some(interval), Some(value)) = (ts_ns(new), ts_ns(new + 16)) else { return -EFAULT };
    let r = with_timer(fd, |t| {
        let prev = itimerspec_of(t);
        t.interval_ns = interval;
        t.next_ns = if value == 0 {
            0
        } else if flags & 1 != 0 {
            // TFD_TIMER_ABSTIME: in the timer's own clock.
            if t.realtime {
                let now_real = clock::real_ns();
                clock::mono_ns() + value.saturating_sub(now_real)
            } else {
                value
            }
            .max(1)
        } else {
            clock::mono_ns() + value
        };
        prev
    });
    match r {
        Ok(prev) => {
            push_wake(KEY_POLL);
            if old != 0 && !(put_ts(old, prev[0]) && put_ts(old + 16, prev[1])) {
                return -EFAULT;
            }
            0
        }
        Err(e) => e,
    }
}

pub(crate) fn timerfd_gettime(fd: u64, cur: u64) -> i64 {
    match with_timer(fd, |t| itimerspec_of(t)) {
        Ok(v) => {
            if put_ts(cur, v[0]) && put_ts(cur + 16, v[1]) {
                0
            } else {
                -EFAULT
            }
        }
        Err(e) => e,
    }
}

pub(crate) fn timerfd_read(t: &mut TimerFd, dst: &mut [u8]) -> i64 {
    if dst.len() < 8 {
        return -EINVAL;
    }
    let n = t.consume();
    if n == 0 {
        if t.nonblock {
            return -EAGAIN;
        }
        if t.next_ns == 0 {
            return would_block(KEY_POLL, None);
        }
        let ms = timer::uptime_ms() + t.next_ns.saturating_sub(clock::mono_ns()) / 1_000_000 + 1;
        return would_block(KEY_POLL, Some(ms));
    }
    dst[..8].copy_from_slice(&n.to_le_bytes());
    8
}

// ───────────────────────── inotify ─────────────────────────

/// File watches. Files here change only through the program itself (and the user's own
/// edits elsewhere are not tracked), so watches are accepted and never report events:
/// programs that watch configuration keep working, they just are not told of changes.
pub(crate) struct Inotify {
    next_wd: i32,
    pub(crate) nonblock: bool,
}

pub(crate) fn inotify_init(flags: u64) -> i64 {
    let fd = proc().add_fd(Handle::Inotify(Inotify { next_wd: 1, nonblock: flags & 0x800 != 0 }), 0);
    with_cloexec(fd, flags & 0x80000 != 0)
}

pub(crate) fn inotify_add_watch(fd: u64, path: u64, _mask: u64) -> i64 {
    let Some(_p) = ucstr(path) else { return -EFAULT };
    let Ok(h) = proc().handle(fd) else { return -EBADF };
    let mut hb = h.borrow_mut();
    match &mut *hb {
        Handle::Inotify(i) => {
            let wd = i.next_wd;
            i.next_wd += 1;
            wd as i64
        }
        _ => -EINVAL,
    }
}

pub(crate) fn inotify_read(i: &mut Inotify) -> i64 {
    if i.nonblock {
        -EAGAIN
    } else {
        would_block(KEY_POLL, None)
    }
}

// ───────────────────────── signalfd and waiting for signals ─────────────────────────

pub(crate) struct SignalFd {
    mask: u64,
    pub(crate) nonblock: bool,
}

impl SignalFd {
    pub(crate) fn ready(&self) -> u32 {
        ((proc().pending | proc().threads[proc().cur].pending) & self.mask != 0) as u32
    }
}

/// Takes the lowest pending signal in `set`, if any.
fn take_signal(set: u64) -> Option<u64> {
    let p = proc();
    let c = p.cur;
    let ready = (p.pending | p.threads[c].pending) & set;
    if ready == 0 {
        return None;
    }
    let sig = ready.trailing_zeros() as u64 + 1;
    if p.threads[c].pending & bit(sig) != 0 {
        p.threads[c].pending &= !bit(sig);
    } else {
        p.pending &= !bit(sig);
    }
    Some(sig)
}

pub(crate) fn signalfd(fd: i64, mask: u64, flags: u64) -> i64 {
    let Some(m) = get_u64(mask) else { return -EFAULT };
    let m = m & !(bit(SIGKILL) | bit(SIGSTOP));
    if fd >= 0 {
        let Ok(h) = proc().handle(fd as u64) else { return -EBADF };
        return match &mut *h.borrow_mut() {
            Handle::SignalFd(s) => {
                s.mask = m;
                fd
            }
            _ => -EINVAL,
        };
    }
    let fd = proc().add_fd(Handle::SignalFd(SignalFd { mask: m, nonblock: flags & 0x800 != 0 }), 0);
    with_cloexec(fd, flags & 0x80000 != 0)
}

pub(crate) fn signalfd_read(s: &mut SignalFd, dst: &mut [u8]) -> i64 {
    if dst.len() < 128 {
        return -EINVAL;
    }
    let mut n = 0;
    while n + 128 <= dst.len() {
        let Some(sig) = take_signal(s.mask) else { break };
        let rec = &mut dst[n..n + 128];
        rec.fill(0);
        rec[..4].copy_from_slice(&(sig as u32).to_le_bytes()); // ssi_signo
        rec[8..12].copy_from_slice(&0i32.to_le_bytes()); // ssi_code: SI_USER
        n += 128;
    }
    if n > 0 {
        return n as i64;
    }
    if s.nonblock {
        -EAGAIN
    } else {
        would_block(KEY_SIG | proc().pid as u64, None)
    }
}

/// rt_sigtimedwait: waits for a signal of `set` (blocked ones included, that is its use).
pub(crate) fn sigtimedwait(set: u64, info: u64, timeout: u64) -> i64 {
    let Some(s) = get_u64(set) else { return -EFAULT };
    if let Some(sig) = take_signal(s) {
        clear_wait();
        if info != 0 {
            let mut b = [0u8; 128];
            b[..4].copy_from_slice(&(sig as i32).to_le_bytes());
            put(info, &b);
        }
        return sig as i64;
    }
    let ms: i64 = if timeout == 0 {
        -1
    } else {
        match read_timespec_ms(timeout) {
            Some(m) => m as i64,
            None => return -EFAULT,
        }
    };
    if ms == 0 {
        return -EAGAIN;
    }
    let now = timer::uptime_ms();
    let p = proc();
    let c = p.cur;
    let dl = *p.threads[c].wait_until.get_or_insert(if ms > 0 { now + ms as u64 } else { u64::MAX });
    if now >= dl {
        p.threads[c].wait_until = None;
        return -EAGAIN;
    }
    let pid = p.pid as u64;
    would_block(KEY_SIG | pid, if dl == u64::MAX { None } else { Some(dl.min(now + 50)) })
}

// ───────────────────────── POSIX timers ─────────────────────────

struct PTimer {
    id: i32,
    pid: i64,
    clock_real: bool,
    signo: u64,
    /// uptime ms; 0 = disarmed
    next_ms: u64,
    interval_ms: u64,
    overrun: i32,
}

static mut PTIMERS: Vec<PTimer> = Vec::new();

fn ptimers() -> &'static mut Vec<PTimer> {
    unsafe { &mut *core::ptr::addr_of_mut!(PTIMERS) }
}

pub(crate) fn timer_create(clockid: u64, sevp: u64, out: u64) -> i64 {
    // sigevent: value (8), signo (4), notify (4), …
    let (signo, notify) = if sevp == 0 {
        (SIGALRM, 0)
    } else {
        match uslice(sevp + 8, 8) {
            Some(b) => (u32::from_le_bytes(b[..4].try_into().unwrap()) as u64, i32::from_le_bytes(b[4..8].try_into().unwrap())),
            None => return -EFAULT,
        }
    };
    if signo > 64 || !matches!(notify, 0 | 1 | 4) {
        return -EINVAL;
    }
    let ts = ptimers();
    let id = ts.iter().map(|t| t.id).max().unwrap_or(0) + 1;
    if !put(out, &id.to_le_bytes()) {
        return -EFAULT;
    }
    ts.push(PTimer {
        id,
        pid: proc().pid,
        clock_real: clockid == 0,
        signo: if notify == 1 { 0 } else { signo },
        next_ms: 0,
        interval_ms: 0,
        overrun: 0,
    });
    0
}

fn find_timer(id: u64) -> Option<&'static mut PTimer> {
    let pid = proc().pid;
    ptimers().iter_mut().find(|t| t.id as u64 == id && t.pid == pid)
}

pub(crate) fn timer_settime(id: u64, flags: u64, new: u64, old: u64) -> i64 {
    let (Some(interval), Some(value)) = (ts_ns(new), ts_ns(new + 16)) else { return -EFAULT };
    let Some(t) = find_timer(id) else { return -EINVAL };
    let now = timer::uptime_ms();
    let prev = [t.interval_ms * 1_000_000, if t.next_ms == 0 { 0 } else { t.next_ms.saturating_sub(now).max(1) * 1_000_000 }];
    t.interval_ms = (interval / 1_000_000).max(if interval > 0 { 1 } else { 0 });
    t.next_ms = if value == 0 {
        0
    } else if flags & 1 != 0 {
        let base = if t.clock_real { clock::real_ns() } else { clock::mono_ns() };
        now + value.saturating_sub(base) / 1_000_000
    } else {
        now + (value / 1_000_000).max(1)
    }
    .max(if value == 0 { 0 } else { 1 });
    if old != 0 && !(put_ts(old, prev[0]) && put_ts(old + 16, prev[1])) {
        return -EFAULT;
    }
    0
}

pub(crate) fn timer_gettime(id: u64, cur: u64) -> i64 {
    let Some(t) = find_timer(id) else { return -EINVAL };
    let now = timer::uptime_ms();
    let left = if t.next_ms == 0 { 0 } else { t.next_ms.saturating_sub(now).max(1) * 1_000_000 };
    if put_ts(cur, t.interval_ms * 1_000_000) && put_ts(cur + 16, left) {
        0
    } else {
        -EFAULT
    }
}

pub(crate) fn timer_getoverrun(id: u64) -> i64 {
    match find_timer(id) {
        Some(t) => core::mem::replace(&mut t.overrun, 0) as i64,
        None => -EINVAL,
    }
}

pub(crate) fn timer_delete(id: u64) -> i64 {
    let pid = proc().pid;
    let ts = ptimers();
    match ts.iter().position(|t| t.id as u64 == id && t.pid == pid) {
        Some(i) => {
            ts.remove(i);
            0
        }
        None => -EINVAL,
    }
}

/// The earliest armed POSIX timer (uptime ms).
pub(crate) fn next_timer_due() -> Option<u64> {
    ptimers().iter().filter(|t| t.next_ms != 0).map(|t| t.next_ms).min()
}

/// Sends the signals of POSIX timers that expired.
pub(crate) fn fire_timers() {
    if ptimers().is_empty() {
        return;
    }
    let now = timer::uptime_ms();
    let mut due: Vec<(i64, u64)> = Vec::new();
    ptimers().retain(|t| tasks().iter().any(|p| p.pid == t.pid));
    for t in ptimers().iter_mut() {
        if t.next_ms == 0 || t.next_ms > now {
            continue;
        }
        if t.interval_ms > 0 {
            let missed = (now - t.next_ms) / t.interval_ms;
            t.overrun = t.overrun.saturating_add(missed as i32);
            t.next_ms += (missed + 1) * t.interval_ms;
        } else {
            t.next_ms = 0;
        }
        if t.signo != 0 {
            due.push((t.pid, t.signo));
        }
    }
    for (pid, sig) in due {
        if let Some(i) = tasks().iter().position(|p| p.pid == pid) {
            signal_task(i, sig);
        }
    }
}

/// Forgets the timers of a process that ended.
pub(crate) fn forget(pid: i64) {
    ptimers().retain(|t| t.pid != pid);
}

// ───────────────────────── vectored and batched I/O ─────────────────────────

fn iovecs(iov: u64, cnt: u64) -> Option<Vec<(u64, u64)>> {
    if cnt > 1024 {
        return None;
    }
    (0..cnt).map(|i| Some((get_u64(iov + i * 16)?, get_u64(iov + i * 16 + 8)?))).collect()
}

/// preadv / pwritev (and the …2 variants; offset -1 means the file position).
pub(crate) fn rwv(f: &mut SysFrame, write: bool, fd: u64, iov: u64, cnt: u64, off: i64) -> i64 {
    let Some(v) = iovecs(iov, cnt) else { return -EINVAL };
    let mut total = 0i64;
    let mut pos = off;
    for (base, len) in v {
        if len == 0 {
            continue;
        }
        let nr = match (write, pos >= 0) {
            (false, true) => 17,
            (true, true) => 18,
            (false, false) => 0,
            (true, false) => 1,
        };
        let mut a = [fd, base, len, pos as u64, 0, 0];
        if pos < 0 {
            a[3] = 0;
        }
        let r = call(f, nr, a);
        if r < 0 {
            return if total > 0 { total } else { r };
        }
        total += r;
        if pos >= 0 {
            pos += r;
        }
        if (r as u64) < len {
            break;
        }
    }
    total
}

/// Runs another system call of this layer with the given arguments (same frame).
fn call(f: &mut SysFrame, nr: u64, a: [u64; 6]) -> i64 {
    let saved = (f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9);
    f.rdi = a[0];
    f.rsi = a[1];
    f.rdx = a[2];
    f.r10 = a[3];
    f.r8 = a[4];
    f.r9 = a[5];
    let r = syscall_inner(nr, f);
    (f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9) = saved;
    r
}

/// recvmmsg / sendmmsg: one message after another; stop at the first that would wait once
/// some went through.
pub(crate) fn mmsg(f: &mut SysFrame, send: bool, fd: u64, vec: u64, vlen: u64, flags: u64) -> i64 {
    let vlen = vlen.min(1024);
    let mut done = 0u64;
    for i in 0..vlen {
        let hdr = vec + i * 64; // mmsghdr: msghdr (56) + msg_len (4) + pad
        let fl = if done > 0 { flags | 0x40 } else { flags }; // MSG_DONTWAIT after the first
        let r = call(f, if send { 46 } else { 47 }, [fd, hdr, fl & !0x10000, 0, 0, 0]);
        if r < 0 || r == WOULD_BLOCK {
            if done > 0 {
                return done as i64;
            }
            return r;
        }
        put(hdr + 56, &(r as u32).to_le_bytes());
        done += 1;
    }
    done as i64
}

/// copy_file_range: through a buffer.
pub(crate) fn copy_file_range(f: &mut SysFrame, fd_in: u64, off_in: u64, fd_out: u64, off_out: u64, len: u64) -> i64 {
    let len = len.min(1 << 20);
    let in_off = if off_in != 0 { get_u64(off_in).map(|v| v as i64) } else { None };
    let out_off = if off_out != 0 { get_u64(off_out).map(|v| v as i64) } else { None };
    // Through a temporary mapping in the program's memory, with the layer's own read/write.
    let scratch = call(f, 9, [0, len.max(1), 3, 0x22, u64::MAX, 0]);
    if scratch < 0 {
        return scratch;
    }
    let s = scratch as u64;
    let r = match in_off {
        Some(o) => call(f, 17, [fd_in, s, len, o as u64, 0, 0]),
        None => call(f, 0, [fd_in, s, len, 0, 0, 0]),
    };
    let w = if r > 0 {
        match out_off {
            Some(o) => call(f, 18, [fd_out, s, r as u64, o as u64, 0, 0]),
            None => call(f, 1, [fd_out, s, r as u64, 0, 0, 0]),
        }
    } else {
        r
    };
    call(f, 11, [s, len.max(1), 0, 0, 0, 0]);
    if w > 0 {
        if let Some(o) = in_off {
            put(off_in, &((o + w) as u64).to_le_bytes());
        }
        if let Some(o) = out_off {
            put(off_out, &((o + w) as u64).to_le_bytes());
        }
    }
    w
}

/// getdents (the old layout: name, then type in the last byte of the record).
pub(crate) fn getdents_old(f: &mut SysFrame, fd: u64, dst: u64, cnt: u64) -> i64 {
    let tmp_len = cnt.min(1 << 16);
    let scratch = call(f, 9, [0, tmp_len.max(1), 3, 0x22, u64::MAX, 0]);
    if scratch < 0 {
        return scratch;
    }
    let s = scratch as u64;
    // Ask for less than fits: old records are at most 2 bytes longer than new ones.
    let r = call(f, 217, [fd, s, tmp_len * 3 / 4, 0, 0, 0]);
    let mut out: Vec<u8> = Vec::new();
    if r > 0 {
        if let Some(src) = uslice(s, r as u64) {
            let mut i = 0usize;
            while i + 19 <= src.len() {
                let ino = &src[i..i + 8];
                let off = &src[i + 8..i + 16];
                let reclen = u16::from_le_bytes([src[i + 16], src[i + 17]]) as usize;
                let ty = src[i + 18];
                let name_end = src[i + 19..i + reclen].iter().position(|&c| c == 0).map(|p| i + 19 + p).unwrap_or(i + reclen);
                let name = &src[i + 19..name_end];
                let len = (18 + name.len() + 2 + 7) & !7;
                let start = out.len();
                out.extend_from_slice(ino);
                out.extend_from_slice(off);
                out.extend_from_slice(&(len as u16).to_le_bytes());
                out.extend_from_slice(name);
                out.resize(start + len, 0);
                out[start + len - 1] = ty;
                i += reclen;
            }
        }
    }
    call(f, 11, [s, tmp_len.max(1), 0, 0, 0, 0]);
    if r < 0 {
        return r;
    }
    if out.len() as u64 > cnt {
        return -EINVAL;
    }
    if !put(dst, &out) {
        return -EFAULT;
    }
    out.len() as i64
}

// ───────────────────────── small ones ─────────────────────────

/// Calls with a fixed answer. `None`: not one of them.
pub(crate) fn simple(nr: u64, a: [u64; 6]) -> Option<i64> {
    Some(match nr {
        // mincore: every page is in memory.
        27 => {
            let pages = (a[1] + 4095) / 4096;
            match uslice_mut(a[2], pages) {
                Some(v) => {
                    v.fill(1);
                    0
                }
                None => -EFAULT,
            }
        }
        // System V semaphores and message queues: not here (programs fall back).
        64 | 65 | 66 | 68 | 69 | 70 | 71 | 220 => -ENOSYS,
        101 => -EPERM,  // ptrace
        103 => 0,       // syslog
        122 | 123 => 0, // setfsuid / setfsgid: answer the old id (root)
        133 | 259 => -EPERM, // mknod
        134 | 136 | 139 | 153 | 154 | 156 | 174 | 177 | 178 | 180 | 181 | 182 | 183 | 184 | 185 => -ENOSYS,
        149 | 150 | 151 | 152 | 325 => 0, // mlock family: memory is never swapped out here
        155 | 161 | 163 | 164 | 165 | 166 | 167 | 168 | 169 | 170 | 171 | 172 | 173 | 175 | 176 | 179 | 227 | 246
        | 305 | 308 | 313 | 320 | 321 | 442 => -EPERM,
        // adjtimex: clock synchronised, no adjustment.
        159 => {
            let _ = uslice_mut(a[0], 208).map(|v| v.fill(0));
            0
        }
        187 => 0, // readahead
        // Extended attributes: this filesystem has none.
        188 | 189 | 190 | 191 | 192 | 193 | 197 | 198 | 199 => -EOPNOTSUPP,
        194 | 195 | 196 => 0, // listxattr: empty list
        205 | 211 => -ENOSYS, // set/get_thread_area (32-bit)
        206 | 207 | 208 | 209 | 210 | 333 => -ENOSYS, // Linux AIO (callers use threads)
        212 | 214 | 215 | 216 | 236 => -ENOSYS,
        219 => -EINTR, // restart_syscall
        237 | 238 => 0, // mbind, set_mempolicy
        239 => {
            // get_mempolicy: MPOL_DEFAULT
            if a[0] != 0 {
                put(a[0], &0i32.to_le_bytes());
            }
            0
        }
        240 | 241 | 242 | 243 | 244 | 245 => -ENOSYS, // POSIX message queues
        248 | 249 | 250 => -ENOSYS,                   // kernel keyring
        251 => 0,                                     // ioprio_set
        252 => 0,                                     // ioprio_get: none set
        255 => 0,                                     // inotify_rm_watch
        256 | 279 | 310 | 311 | 312 => -ENOSYS,
        261 => 0, // futimesat
        272 => -EPERM, // unshare: no namespaces here
        274 => -ENOSYS, // get_robust_list
        275 | 276 | 278 => -EINVAL, // splice / tee / vmsplice: callers fall back to read/write
        277 | 306 => 0, // sync_file_range, syncfs
        298 => -ENOENT, // perf_event_open
        300 | 301 => -ENOSYS, // fanotify
        303 | 304 => -EOPNOTSUPP, // name_to_handle_at / open_by_handle_at
        314 => 0,       // sched_setattr
        315 => -ENOSYS, // sched_getattr
        317 => -EINVAL, // seccomp: no filters here
        323 => -ENOSYS, // userfaultfd
        329 | 330 | 331 => -ENOSYS, // memory protection keys
        424 | 434 | 438 => -ENOSYS, // pidfd (callers fall back to waitpid / kill)
        425 | 426 | 427 => -ENOSYS, // io_uring
        437 => -ENOSYS, // openat2: callers fall back to openat
        440 | 443 | 447 | 448 | 449 | 450 | 451 | 453 => -ENOSYS,
        444 | 445 | 446 => -ENOSYS, // landlock: not available, as on kernels without it
        _ => return None,
    })
}

// ───────────────────────── alarm / setitimer (ITIMER_REAL) ─────────────────────────

const SIGALRM: u64 = 14;

/// The process's ITIMER_REAL, kept as POSIX timer id 0.
fn real_itimer() -> &'static mut PTimer {
    let pid = proc().pid;
    let ts = ptimers();
    if let Some(i) = ts.iter().position(|t| t.id == 0 && t.pid == pid) {
        return &mut ts[i];
    }
    ts.push(PTimer { id: 0, pid, clock_real: false, signo: SIGALRM, next_ms: 0, interval_ms: 0, overrun: 0 });
    ts.last_mut().unwrap()
}

/// (left ms, interval ms) of ITIMER_REAL, then sets it.
fn set_real(value_ms: u64, interval_ms: u64) -> (u64, u64) {
    let now = timer::uptime_ms();
    let t = real_itimer();
    let old = (if t.next_ms == 0 { 0 } else { t.next_ms.saturating_sub(now).max(1) }, t.interval_ms);
    t.next_ms = if value_ms == 0 { 0 } else { now + value_ms };
    t.interval_ms = interval_ms;
    old
}

pub(crate) fn alarm(secs: u64) -> i64 {
    let (left, _) = set_real(secs.saturating_mul(1000), 0);
    ((left + 999) / 1000) as i64
}

fn timeval_ms(p: u64) -> Option<u64> {
    let s = get_u64(p)?;
    let us = get_u64(p + 8)?;
    Some(s.saturating_mul(1000).saturating_add((us + 999) / 1000))
}

fn put_timeval(p: u64, ms: u64) -> bool {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&(ms / 1000).to_le_bytes());
    b[8..].copy_from_slice(&((ms % 1000) * 1000).to_le_bytes());
    put(p, &b)
}

pub(crate) fn setitimer(which: u64, new: u64, old: u64) -> i64 {
    if which > 2 {
        return -EINVAL;
    }
    let (Some(interval), Some(value)) = (timeval_ms(new), timeval_ms(new + 16)) else { return -EFAULT };
    // ITIMER_VIRTUAL / ITIMER_PROF count CPU time: accepted, they do not fire.
    let prev = if which == 0 { set_real(value, interval) } else { (0, 0) };
    if old != 0 && !(put_timeval(old, prev.1) && put_timeval(old + 16, prev.0)) {
        return -EFAULT;
    }
    0
}

pub(crate) fn getitimer(which: u64, cur: u64) -> i64 {
    if which > 2 {
        return -EINVAL;
    }
    let (left, interval) = if which == 0 {
        let now = timer::uptime_ms();
        let t = real_itimer();
        (if t.next_ms == 0 { 0 } else { t.next_ms.saturating_sub(now).max(1) }, t.interval_ms)
    } else {
        (0, 0)
    };
    if put_timeval(cur, interval) && put_timeval(cur + 16, left) {
        0
    } else {
        -EFAULT
    }
}

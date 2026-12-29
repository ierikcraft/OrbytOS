//! # Soli — Separated Orbyt Linux Instance
//!
//! Soli runs real Linux x86-64 programs on OrbytOS. It is **not part of the OrbytOS
//! kernel**: it is a separate module that the kernel only knows as "a foreign system call
//! ABI" (`orbyt_kernel::usermode::set_foreign_abi`). Turning Soli off unregisters it and
//! the kernel is exactly as it was.
//!
//! A Linux program runs in ring 3 like any OrbytOS user program, but its system calls
//! follow the Linux ABI (number in RAX, arguments in RDI, RSI, RDX, R10, R8, R9) and are
//! translated here to OrbytOS services. Nothing runs on another machine.
//!
//! Supported:
//! - ELF x86-64 PIE executables, static or dynamic (through `PT_INTERP`, e.g. musl's
//!   `/lib/ld-musl-x86_64.so.1`, which loads shared libraries with `open` + `mmap`).
//! - `#!` scripts and `execve`.
//! - Threads (`clone` with `CLONE_THREAD`, `futex`, `set_tid_address`, thread exit): all
//!   threads of a program share its memory and run in turns on one CPU; Soli switches
//!   threads when one waits (futex, sleep, yield) and every few milliseconds at a system call.
//! - Processes: `fork`/`vfork`/`clone`, `execve` in place, `wait4`/`waitid`, pipes, process
//!   groups and signals with handlers (`rt_sigaction`, `rt_sigreturn`, `sigsuspend`, `kill`).
//!   Every process of a program lives in the same user region: the one running has its
//!   memory there, the others keep a copy of the pages they use (only non-zero pages) and
//!   are swapped in when the running one waits or ends. A child runs first after `fork`.
//! - Its own Linux file tree in `~/.soli` (so it is saved with the user's files), with
//!   symbolic links kept in `~/.soli/.soli/symlinks`. `/Users` and `/Volumes` are shared.
//! - Memory (`brk`, `mmap`, `munmap`, `mremap`), TLS (`arch_prctl`), files, terminal
//!   queries, time, randomness, `/dev` and some of `/proc`.
//!
//! - Shared memory between processes (`MAP_SHARED`, `memfd_create`, `/dev/shm`, SysV `shm*`),
//!   `epoll` and `eventfd`.
//!
//! - Sockets: AF_UNIX (stream, datagram, seqpacket, `socketpair`, descriptors passed with
//!   SCM_RIGHTS) and AF_INET TCP clients and DNS through OrbytOS's network stack.
//!
//! Not yet: processes on several CPUs at once, TCP servers, IPv6 and a graphical display server. Unknown calls answer ENOSYS and are reported.

#![no_std]

extern crate alloc;

macro_rules! g {
    ($x:ident) => {
        unsafe { &mut *core::ptr::addr_of_mut!($x) }
    };
}

pub mod apt;
pub mod curl;
pub mod wl;
pub mod kits;
mod cam;
mod dbus;
mod extra;
mod procfs;
mod netlink;
mod mm;
mod ntsync;
mod snd;

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use orbyt_kernel::usermode::SysFrame;
use orbyt_kernel::{fs, persist, timer, usermode};

/// Where Soli's Linux file tree lives in OrbytFS: `~/.soli` (saved with the user's files).
pub fn root() -> String {
    format!("{}/.soli", fs::home_dir())
}

/// Soli's own bookkeeping inside its tree (hidden from Linux programs).
pub fn state_dir() -> String {
    format!("{}/.soli", root())
}

fn symlinks_file() -> String {
    format!("{}/symlinks", state_dir())
}

// ───────────────────────── On / off ─────────────────────────

fn disabled_flag() -> String {
    format!("{}/disabled", state_dir())
}

/// Whether Soli is turned on (it is unless the user turned it off).
pub fn enabled() -> bool {
    !fs::exists(&disabled_flag())
}

fn hook(nr: u64, f: &mut SysFrame) -> i64 {
    syscall(nr, f)
}

/// WSoli is turned on: it runs on Soli's Linux ABI, which stays registered for it even with
/// Soli (Linux programs) turned off.
static COMPANION: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn set_companion(on: bool) {
    COMPANION.store(on, core::sync::atomic::Ordering::Relaxed);
    init();
}

/// Registers Soli with the kernel if it is turned on. Call once the user's files are loaded.
pub fn init() {
    if enabled() || COMPANION.load(core::sync::atomic::Ordering::Relaxed) {
        usermode::set_foreign_abi(Some(hook));
        usermode::set_user_tick(user_tick);
        if fs::is_dir(&host_path("/root")) {
            // What was downloaded before is in the user's folder from the start.
            kits::prepare();
        }
        orbyt_kernel::serial_println!("[SOLI] Separated Orbyt Linux Instance activa");
    } else {
        usermode::set_foreign_abi(None);
        orbyt_kernel::serial_println!("[SOLI] desactivada por el usuario");
    }
}

/// Turns Soli on or off (remembered across reboots). Off, the kernel has no Linux ABI at all.
pub fn set_enabled(on: bool) {
    let _ = fs::mkdir(&state_dir());
    if on {
        let _ = fs::remove(&disabled_flag());
    } else {
        let _ = fs::write_file(&disabled_flag(), b"Soli desactivada\n");
    }
    persist::mark_dirty();
    init();
}

/// Whether the kernel currently has Soli registered.
pub fn active() -> bool {
    usermode::foreign_abi_registered()
}

const PAGE: u64 = 4096;
const STACK_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_HEAP_MB: u64 = 192;
const PATH_DIRS: [&str; 6] = ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"];

// Linux error numbers (returned negated).
const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const ECHILD: i64 = 10;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const EACCES: i64 = 13;
const EIO: i64 = 5;
const EBUSY: i64 = 16;
const EFAULT: i64 = 14;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const EINVAL: i64 = 22;
const EMFILE: i64 = 24;
/// Files that a process may have open. Programs are told 1024 until they ask for more, as on
/// Linux (Wine's server and Chromium do; old ones that use `select` could not handle it).
const NOFILE_MAX: usize = 65536;
static NOFILE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1024);
const ENOTTY: i64 = 25;
const ENODEV: i64 = 19;
const EFBIG: i64 = 27;
const ESPIPE: i64 = 29;
const ERANGE: i64 = 34;
const ENOSYS: i64 = 38;
const ENOTEMPTY: i64 = 39;
const ELOOP: i64 = 40;
const EAFNOSUPPORT: i64 = 97;

const AT_FDCWD: i64 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;


/// What to run.
pub struct RunRequest {
    /// Program: a Linux path (`/usr/bin/lua5.4`) or a command name looked up in PATH.
    pub program: String,
    /// Arguments after the program name.
    pub args: Vec<String>,
    /// Extra `NAME=value` environment entries.
    pub env: Vec<String>,
    /// Bytes the program reads from its standard input.
    pub stdin: Vec<u8>,
    /// Working directory (Linux path).
    pub cwd: String,
    pub budget_ms: u64,
    /// Memory for heap and `mmap` in MiB (0 = default).
    pub heap_mb: u64,
    /// Each process gets an address space of its own (see `mm`): any address, real page
    /// permissions, cheap switches between processes. Windows programs need it.
    pub own_memory: bool,
}

/// What happened.
pub struct RunResult {
    pub pid: u32,
    pub code: i64,
    pub output: String,
    /// Why the system stopped the program, if it did.
    pub fault: Option<String>,
    pub ms: u64,
    /// Linux system calls the program used that Soli does not provide yet.
    pub missing: Vec<(u64, &'static str)>,
    /// The program that finally ran (after `#!` and `execve`).
    pub ran: String,
}

// ───────────────────────── Paths and the Linux tree ─────────────────────────

/// Joins `path` to `cwd` and removes `.`, `..` and repeated slashes.
pub fn normalize(cwd: &str, path: &str) -> String {
    let full = if path.starts_with('/') { String::from(path) } else { format!("{}/{}", cwd, path) };
    let mut parts: Vec<&str> = Vec::new();
    for seg in full.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    let mut out = String::from("/");
    out.push_str(&parts.join("/"));
    out
}

fn parent_of(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &p[..i],
    }
}

/// The OrbytFS path that holds a Linux path.
pub fn host_path(lp: &str) -> String {
    let shared = |pre: &str| lp.strip_prefix(pre).is_some_and(|r| r.is_empty() || r.starts_with('/'));
    if shared("/Users") || shared("/Volumes") {
        return String::from(lp);
    }
    if lp == "/" {
        root()
    } else {
        format!("{}{}", root(), lp)
    }
}

/// Reads the symbolic link table of the Linux tree.
pub fn load_links() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    LINKS_GEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if let Ok(txt) = fs::read_to_string(&symlinks_file()) {
        for line in txt.lines() {
            if let Some((a, b)) = line.split_once('\t') {
                m.insert(String::from(a), String::from(b));
            }
        }
    }
    m
}

/// Writes the symbolic link table.
pub fn save_links(links: &BTreeMap<String, String>) {
    let mut out = String::new();
    for (a, b) in links {
        out.push_str(a);
        out.push('\t');
        out.push_str(b);
        out.push('\n');
    }
    let _ = fs::mkdir(&state_dir());
    let _ = fs::write_file(&symlinks_file(), out.as_bytes());
    persist::mark_dirty();
}

/// Follows symbolic links in every component of an absolute, normalized Linux path.
/// With `follow_last` false the last component is not followed (lstat, readlink).
pub fn resolve(links: &BTreeMap<String, String>, path: &str, follow_last: bool) -> Result<String, i64> {
    let mut path = String::from(path);
    let mut hops = 0;
    'again: loop {
        let comps: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(String::from).collect();
        let mut cur = String::new();
        for (i, c) in comps.iter().enumerate() {
            let next = format!("{}/{}", cur, c);
            let last = i + 1 == comps.len();
            if let Some(target) = links.get(&next) {
                if !last || follow_last {
                    hops += 1;
                    if hops > 40 {
                        return Err(-ELOOP);
                    }
                    let rest: Vec<&str> = comps[i + 1..].iter().map(|s| s.as_str()).collect();
                    let base = if target.starts_with('/') {
                        target.clone()
                    } else {
                        format!("{}/{}", if cur.is_empty() { "/" } else { &cur }, target)
                    };
                    let joined = if rest.is_empty() { base } else { format!("{}/{}", base, rest.join("/")) };
                    path = normalize("/", &joined);
                    continue 'again;
                }
            }
            cur = next;
        }
        return Ok(if cur.is_empty() { String::from("/") } else { cur });
    }
}

/// Goes up when a symbolic link appears or goes away (what [`resolve`] said may no longer hold).
static LINKS_GEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// Paths asked for lately and where they lead: Wine looks at the same few thousand again and
/// again (each drive is a link, each file name goes through one).
struct Led {
    links: usize,
    gen: u64,
    follow: bool,
    from: String,
    to: String,
}
static mut LED: Vec<Option<Led>> = Vec::new();
const LED_LEN: usize = 4096;

/// [`resolve`] for an absolute path as the program wrote it, outside /proc.
fn led_to(links: &Links, path: &str, follow: bool) -> Result<String, i64> {
    let gen = LINKS_GEN.load(core::sync::atomic::Ordering::Relaxed);
    let table = Rc::as_ptr(links) as usize;
    let led = g!(LED);
    if led.is_empty() {
        led.resize_with(LED_LEN, || None);
    }
    let at = (path_hash(path) >> 7) as usize % LED_LEN ^ follow as usize;
    if let Some(l) = &led[at] {
        if l.gen == gen && l.links == table && l.follow == follow && l.from == path {
            return Ok(l.to.clone());
        }
    }
    let to = resolve(links, &normalize("/", path), follow)?;
    led[at] = Some(Led { links: table, gen, follow, from: String::from(path), to: to.clone() });
    Ok(to)
}

/// The symbolic links of a process: one table for all of them until one changes it.
type Links = Rc<BTreeMap<String, String>>;

#[derive(Clone)]
enum Kind {
    Dir,
    File(usize),
    Link(String),
    CharDev,
}

fn virtual_file(lp: &str) -> Option<Vec<u8>> {
    match lp {
        "/proc/cpuinfo" => {
            let mut s = String::new();
            for i in 0..orbyt_kernel::smp::cpus_online().max(1) {
                s.push_str(&format!(
                    "processor\t: {}\nvendor_id\t: OrbytOS\nmodel name\t: x86-64 (OrbytOS Soli)\ncpu MHz\t\t: 2000.000\nflags\t\t: fpu sse sse2 syscall nx lm\n\n",
                    i
                ));
            }
            Some(s.into_bytes())
        }
        "/proc/meminfo" => {
            let st = orbyt_kernel::memory::raw_stats();
            Some(
                format!(
                    "MemTotal:       {} kB\nMemFree:        {} kB\nMemAvailable:   {} kB\n",
                    st.heap_total_bytes / 1024,
                    st.heap_free_bytes / 1024,
                    st.heap_free_bytes / 1024
                )
                .into_bytes(),
            )
        }
        "/proc/version" => Some(b"Linux version 6.6.0-soli (Separated Orbyt Linux Instance) #1 SMP OrbytOS\n".to_vec()),
        _ if lp.starts_with("/proc/") || lp.starts_with("/sys/") => procfs::file(lp),
        "/etc/hostname" if !fs::exists(&host_path(lp)) => Some(b"orbytos\n".to_vec()),
        _ => None,
    }
}

/// What OrbytOS's files have at a resolved Linux path.
fn on_disk(lp: &str) -> Option<Kind> {
    let h = host_path(lp);
    let (dir, len) = fs::stat(&h)?;
    if dir {
        return Some(Kind::Dir);
    }
    let mut open = None;
    file_peers(&h, |o| open = Some(o.data.len()));
    Some(Kind::File(open.unwrap_or(len)))
}

impl Proc {
    /// What is at a resolved Linux path.
    fn kind(&self, lp: &str) -> Option<Kind> {
        if let Some(t) = self.links.get(lp) {
            return Some(Kind::Link(t.clone()));
        }
        if !["/dev", "/proc", "/sys", "/etc/hostname"].iter().any(|p| lp.starts_with(p)) && lp != "/" && lp != "/Users" {
            return on_disk(lp);
        }
        match lp {
            "/" | "/dev" | "/proc" | "/proc/self" | "/proc/self/fd" | "/Users" => return Some(Kind::Dir),
            _ if procfs::is_dir(lp) || snd::is_dir(lp) => return Some(Kind::Dir),
            ntsync::DEVICE if mm::on() => return Some(Kind::CharDev),
            _ if snd::is_device(lp) || cam::is_device(lp) || lp == kits::DEVICE => return Some(Kind::CharDev),
            "/dev/null" | "/dev/zero" | "/dev/urandom" | "/dev/random" | "/dev/tty" | "/dev/stdin" | "/dev/stdout"
            | "/dev/stderr" | "/dev/console" => return Some(Kind::CharDev),
            "/proc/self/exe" => return Some(Kind::Link(self.exe.clone())),
            _ => {}
        }
        if let Some(n) = lp.strip_prefix("/proc/self/fd/").and_then(|n| n.parse::<usize>().ok()) {
            return self.fds.get(n).and_then(|h| h.as_ref()).map(|h| {
                Kind::Link(match &*h.borrow() {
                    Handle::File(f) => f.lpath.clone(),
                    Handle::Dir(d) => d.lpath.clone(),
                    _ => format!("anon_inode:[{}]", n),
                })
            });
        }
        if let Some(v) = virtual_file(lp) {
            return Some(Kind::File(v.len()));
        }
        on_disk(lp)
    }

    /// Its links, to change them.
    fn links_mut(&mut self) -> &mut BTreeMap<String, String> {
        LINKS_GEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        self.links_dirty = true;
        Rc::make_mut(&mut self.links)
    }

    /// Path argument → absolute Linux path (relative to `dirfd` or the working directory).
    fn abs(&self, dirfd: i64, path: &str) -> Result<String, i64> {
        if path.starts_with('/') {
            return Ok(normalize("/", path));
        }
        if dirfd == AT_FDCWD {
            return Ok(normalize(&self.cwd, path));
        }
        let h = self.handle(dirfd as u64)?;
        let base = match &*h.borrow() {
            Handle::Dir(d) => d.lpath.clone(),
            Handle::File(f) => f.lpath.clone(),
            _ => return Err(-ENOTDIR),
        };
        Ok(normalize(&base, path))
    }

    fn lookup(&self, dirfd: i64, path: &str, follow: bool) -> Result<String, i64> {
        if path.is_empty() {
            return Err(-ENOENT);
        }
        let plain = |p: &str| p.starts_with('/') && !p.contains("/proc");
        if plain(path) {
            return led_to(&self.links, path, follow);
        }
        let mut a = self.abs(dirfd, path)?;
        if plain(&a) {
            return led_to(&self.links, &a, follow);
        }
        // /proc/<own pid>, /proc/thread-self and /proc/self/task/<tid> are /proc/self.
        for pre in [format!("/proc/{}", self.pid), String::from("/proc/thread-self")] {
            if a == pre || a.starts_with(&format!("{}/", pre)) {
                a = format!("/proc/self{}", &a[pre.len()..]);
            }
        }
        if let Some(rest) = a.strip_prefix("/proc/self/task/") {
            let (tid, tail) = rest.split_once('/').unwrap_or((rest, ""));
            // A thread that ended is no longer there (Chromium waits for it to go).
            if !self.threads.iter().any(|t| t.state != TState::Dead && tid.parse() == Ok(t.tid)) {
                return Err(-ENOENT);
            }
            a = normalize("/proc/self", tail);
        }
        // /proc/self/exe is a link to the running program (Chromium starts its helpers through it).
        if follow && a == "/proc/self/exe" {
            a = self.exe.clone();
        }
        resolve(&self.links, &a, follow)
    }

    fn handle(&self, fd: u64) -> Result<Rc<RefCell<Handle>>, i64> {
        self.fds.get(fd as usize).and_then(|h| h.clone()).ok_or(-EBADF)
    }

    fn add_fd(&mut self, h: Handle, min: usize) -> i64 {
        let h = Rc::new(RefCell::new(h));
        index_file(&h);
        self.put_fd(h, min)
    }

    fn put_fd(&mut self, h: Rc<RefCell<Handle>>, min: usize) -> i64 {
        for i in min..NOFILE_MAX {
            if i >= self.fds.len() {
                self.fds.resize(i + 1, None);
            }
            if self.fds[i].is_none() {
                self.fds[i] = Some(h);
                return i as i64;
            }
        }
        -EMFILE
    }

    /// Entries of a directory (OrbytFS files plus symbolic links that live in it).
    fn list(&self, lp: &str) -> Vec<(String, u8)> {
        let mut out: Vec<(String, u8)> = vec![(String::from("."), 4), (String::from(".."), 4)];
        let h = host_path(lp);
        if let Ok(entries) = fs::list_dir(&h) {
            for e in entries {
                if lp == "/" && e.name == ".soli" {
                    continue;
                }
                out.push((e.name, if e.is_dir { 4 } else { 8 }));
            }
        }
        let prefix = if lp == "/" { String::from("/") } else { format!("{}/", lp) };
        for (l, _) in self.links.range(prefix.clone()..) {
            if !l.starts_with(&prefix) {
                break;
            }
            let rest = &l[prefix.len()..];
            if !rest.is_empty() && !rest.contains('/') && !out.iter().any(|(n, _)| n == rest) {
                out.push((String::from(rest), 10));
            }
        }
        match lp {
            "/" => {
                for n in ["dev", "proc", "Users"] {
                    if !out.iter().any(|(x, _)| x == n) {
                        out.push((String::from(n), 4));
                    }
                }
            }
            "/dev" => {
                for n in ["null", "zero", "urandom", "random", "tty"] {
                    out.push((String::from(n), 2));
                }
                out.push((String::from("orbyt"), 2));
                if cam::is_device(cam::DEVICE) {
                    out.push((String::from("video0"), 2));
                }
                if snd::is_dir("/dev/snd") {
                    out.push((String::from("snd"), 4));
                }
            }
            _ if snd::is_dir(lp) => {
                for n in ["controlC0", "pcmC0D0p", "pcmC0D0c"] {
                    if snd::is_device(&format!("/dev/snd/{}", n)) {
                        out.push((String::from(n), 2));
                    }
                }
            }
            "/proc/self/fd" => {
                for (i, h) in self.fds.iter().enumerate() {
                    if h.is_some() {
                        out.push((format!("{}", i), 10));
                    }
                }
            }
            "/proc" => {
                out.push((String::from("self"), 4));
                for n in ["cpuinfo", "meminfo", "version"] {
                    out.push((String::from(n), 8));
                }
                for (n, t) in procfs::list(lp) {
                    out.push((n, t));
                }
            }
            _ => {
                for (n, t) in procfs::list(lp) {
                    if !out.iter().any(|(x, _)| *x == n) {
                        out.push((n, t));
                    }
                }
            }
        }
        out
    }
}

// ───────────────────────── Process state ─────────────────────────

/// A file's bytes: shared with OrbytOS's files and with the other opens of it, and copied
/// by itself the first time that this one changes them (programs of hundreds of MB open at
/// once, and take memory once).
#[derive(Clone, Default)]
struct Bytes(alloc::sync::Arc<Vec<u8>>);

impl core::ops::Deref for Bytes {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl core::ops::DerefMut for Bytes {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        alloc::sync::Arc::make_mut(&mut self.0)
    }
}

impl From<Vec<u8>> for Bytes {
    fn from(v: Vec<u8>) -> Self {
        Bytes(alloc::sync::Arc::new(v))
    }
}

impl Bytes {
    /// Leaves them as the content of host file `hpath`.
    fn save(&mut self, hpath: &str) -> bool {
        // What growing left over would be lost for good.
        let spare = self.capacity() - self.len();
        if spare > 1 << 20 && spare > self.len() / 8 && self.len() < orbyt_kernel::memory::free_bytes() / 2 {
            if let Some(v) = alloc::sync::Arc::get_mut(&mut self.0) {
                v.shrink_to_fit();
            }
        }
        fs::write_file_shared(hpath, self.0.clone()).is_ok()
    }
}

/// The most that one call reads or writes, as on Linux.
const IO_MAX: u64 = 0x7FFF_F000;

struct OpenFile {
    lpath: String,
    hpath: String,
    data: Bytes,
    pos: usize,
    write: bool,
    append: bool,
    dirty: bool,
    /// O_NONBLOCK as set by open() or F_SETFL (files never block, but F_GETFL reports it).
    nonblock: bool,
    /// Which file this is: opens of one file share it; a file made after the old one with
    /// that name was deleted gets a new one (Chromium reuses /dev/shm names).
    ino: u64,
}

/// The identity for a new open of host file `hpath`: the one its other opens have, or new.
fn file_ino(hpath: &str) -> u64 {
    let mut r = 0;
    file_peers(hpath, |o| r = o.ino);
    if r == 0 {
        r = new_id() as u64;
    }
    r
}

/// Open files by their number and by their path's hash: every `stat` looks for them, and there
/// are thousands of descriptors.
type Opens = BTreeMap<u64, Vec<alloc::rc::Weak<RefCell<Handle>>>>;
static mut BY_INO: Opens = BTreeMap::new();
static mut BY_PATH: Opens = BTreeMap::new();

/// Takes note of a file just opened.
fn index_file(h: &Rc<RefCell<Handle>>) {
    let (ino, path) = match &*h.borrow() {
        Handle::File(f) => (f.ino, if f.hpath.is_empty() { 0 } else { path_hash(&f.hpath) }),
        _ => return,
    };
    static mut SINCE: usize = 0;
    let since = g!(SINCE);
    *since += 1;
    if *since > 4096 {
        *since = 0;
        for m in [g!(BY_INO), g!(BY_PATH)] {
            m.retain(|_, v| {
                v.retain(|w| w.strong_count() > 0);
                !v.is_empty()
            });
        }
    }
    if ino != 0 {
        g!(BY_INO).entry(ino).or_default().push(Rc::downgrade(h));
    }
    if path != 0 {
        g!(BY_PATH).entry(path).or_default().push(Rc::downgrade(h));
    }
}

/// Runs `f` on the open files noted under `key` that `is` picks, but for one that the caller
/// has borrowed.
fn noted(by: &mut Opens, key: u64, is: impl Fn(&OpenFile) -> bool, mut f: impl FnMut(&mut OpenFile)) {
    let Some(v) = by.get_mut(&key) else { return };
    v.retain(|w| w.strong_count() > 0);
    let all: Vec<_> = if v.len() == 1 { Vec::new() } else { v.iter().skip(1).filter_map(|w| w.upgrade()).collect() };
    let Some(first) = v.first().and_then(|w| w.upgrade()) else {
        by.remove(&key);
        return;
    };
    for h in core::iter::once(&first).chain(all.iter()) {
        if let Ok(mut h) = h.try_borrow_mut() {
            if let Handle::File(o) = &mut *h {
                if is(o) {
                    f(o);
                }
            }
        }
    }
}

/// Runs `f` on every other open description of host file `hpath` (another open() of it, in
/// any process). The one being changed is borrowed by the caller, so it is skipped.
fn file_peers(hpath: &str, f: impl FnMut(&mut OpenFile)) {
    if !hpath.is_empty() {
        noted(g!(BY_PATH), path_hash(hpath), |o| o.hpath == hpath, f);
    }
}

/// Makes a file at least `end` bytes long. False when that does not fit: a file's bytes are
/// in memory, and some programs ask for "sparse" files of terabytes (.NET, for its code).
fn grow(data: &mut Bytes, end: usize) -> bool {
    // The first change of shared bytes copies them.
    if data.len() > 1 << 20 && alloc::sync::Arc::get_mut(&mut data.0).is_none() && data.len() > orbyt_kernel::memory::free_bytes() / 2 {
        return false;
    }
    if data.len() > 1 << 20 && alloc::sync::Arc::get_mut(&mut data.0).is_none() {
        // The copy, made here: if there is no block that big, the write fails and nothing else.
        let mut own = Vec::new();
        if own.try_reserve_exact(end.max(data.len())).is_err() {
            return false;
        }
        own.extend_from_slice(data);
        *data = Bytes::from(own);
    }
    let more = end.saturating_sub(data.len());
    if more == 0 {
        return true;
    }
    if more > 1 << 20 && more as u64 > orbyt_kernel::memory::free_bytes() as u64 / 2 {
        return false;
    }
    if data.capacity() < end {
        // A big file grows by an eighth, not to double: that much memory at once may not be there.
        let len = data.len();
        let ample = if len > 64 << 20 { (len / 8).max(more) } else { len.max(more) };
        if data.try_reserve_exact(ample).is_err() && data.try_reserve_exact(more).is_err() {
            return false;
        }
    }
    data.resize(end, 0);
    true
}

/// Every open of a file shows the same bytes: after `f` changed `off..end` (or its length),
/// the other opens of the file get the change too (SQLite opens one database several times).
/// Also once it was deleted: Chromium opens its shared memory twice, to write and to read, and
/// deletes the name at once.
fn spread(f: &OpenFile, off: usize, end: usize) {
    let len = f.data.len();
    let e = end.min(len);
    noted(g!(BY_INO), f.ino, |o| o.ino == f.ino, |o| {
        if o.data.len() != len {
            o.data.resize(len, 0);
        }
        if off < e {
            o.data[off..e].copy_from_slice(&f.data[off..e]);
        }
        o.dirty = !o.hpath.is_empty();
    });
}

/// The newest bytes of a file that is open, if it is.
fn open_data(hpath: &str) -> Option<Bytes> {
    let mut r = None;
    file_peers(hpath, |o| {
        if r.is_none() {
            r = Some(o.data.clone());
        }
    });
    r
}

/// fsync / fdatasync: the file's bytes go to the disk now.
fn sys_fsync(fd: u64) -> i64 {
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    if let Handle::File(f) = &mut *h {
        if f.dirty && !f.hpath.is_empty() {
            if !f.data.save(&f.hpath) {
                return -EIO;
            }
            persist::mark_dirty();
            f.dirty = false;
        }
    }
    0
}

impl Drop for OpenFile {
    fn drop(&mut self) {
        if self.dirty && !self.hpath.is_empty() {
            let _ = self.data.save(&self.hpath);
            persist::mark_dirty();
        }
    }
}

struct OpenDir {
    lpath: String,
    /// Its names, once somebody reads them (most folders are only opened to go through them).
    entries: Option<Rc<Names>>,
    pos: usize,
}

/// The names of a folder, as `getdents64` gives them.
struct Names {
    recs: Vec<u8>,
    /// Where each one starts, and the end.
    at: Vec<u32>,
}

impl Names {
    fn new() -> Self {
        Names { recs: Vec::new(), at: vec![0] }
    }

    fn push(&mut self, dir: u64, name: &str, ty: u8) {
        let from = self.recs.len();
        let reclen = (19 + name.len() + 1 + 7) & !7;
        let next = self.at.len() as i64;
        self.recs.resize(from + reclen, 0);
        let rec = &mut self.recs[from..];
        rec[0..8].copy_from_slice(&(hash_on(dir, name) | 1).to_le_bytes());
        rec[8..16].copy_from_slice(&next.to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = ty;
        rec[19..19 + name.len()].copy_from_slice(name.as_bytes());
        self.at.push(self.recs.len() as u32);
    }
}

/// Folders read before: path, state of the disk and of the links, names. Wine goes through
/// a whole folder for every name that is not written exactly like that, and for every new file.
static mut LISTED: Vec<(String, (u64, u64), u64, Rc<Names>)> = Vec::new();

/// The names inside folder `lp` now.
fn names_in(lp: &str) -> Rc<Names> {
    let dir = hash_on(hash_on(HASH0, lp), "/");
    let mut n = Names::new();
    if lp == "/" || ["/dev", "/proc", "/sys"].iter().any(|d| lp.starts_with(d)) || fs::sandboxed() {
        for (name, ty) in proc().list(lp) {
            n.push(dir, &name, ty);
        }
        return Rc::new(n);
    }
    let h = host_path(lp);
    let (disk, links) = (fs::names_stamp(&h), LINKS_GEN.load(core::sync::atomic::Ordering::Relaxed));
    let known = g!(LISTED);
    let old = known.iter().position(|k| k.0 == lp);
    if let Some(i) = old {
        if known[i].1 == disk && known[i].2 == links {
            return known[i].3.clone();
        }
        known.swap_remove(i);
    }
    n.push(dir, ".", 4);
    n.push(dir, "..", 4);
    fs::for_names(&h, |name, folder| n.push(dir, name, if folder { 4 } else { 8 }));
    let prefix = format!("{}/", lp);
    for (l, _) in proc().links.range(prefix.clone()..) {
        let Some(rest) = l.strip_prefix(&prefix) else { break };
        if !rest.is_empty() && !rest.contains('/') && fs::stat(&format!("{}/{}", h, rest)).is_none() {
            n.push(dir, rest, 10);
        }
    }
    let n = Rc::new(n);
    if known.len() >= 96 {
        known.remove(0);
    }
    known.push((String::from(lp), disk, links, n.clone()));
    n
}

enum Handle {
    /// 0 = standard input, 1 = output, 2 = error output, 3 = /dev/tty.
    Tty(u8),
    Null,
    Zero,
    Random,
    File(OpenFile),
    Dir(OpenDir),
    Pipe(PipeEnd),
    Epoll(EpollSet),
    EventFd(EventFd),
    Unix(UnixSock),
    Inet(InetSock),
    TimerFd(extra::TimerFd),
    Netlink(netlink::NlSock),
    SignalFd(extra::SignalFd),
    Inotify(extra::Inotify),
    SndCtl,
    Pcm(snd::PcmFd),
    Cam(cam::CamFd),
    Kit(kits::KitFd),
    Nt(ntsync::NtFd),
}

/// Descriptors watched by an epoll instance: fd → (events, user data).
#[derive(Default)]
struct EpollSet {
    items: BTreeMap<i32, Watched>,
    quick: RefCell<Quick>,
}

/// A descriptor of an epoll set: its events, what the program wants back with them, and the
/// open file itself (closing it takes it out, even if the number is used again).
struct Watched {
    ev: u32,
    data: u64,
    h: alloc::rc::Weak<RefCell<Handle>>,
}

/// What a set knows not to be ready. Wine's server watches some hundred pipes, and one of
/// them has something: only those that changed since the last look are looked at.
#[derive(Default)]
struct Quick {
    /// [`PIPES_CHANGED`] at the last look.
    seen: u64,
    /// The reading ends of pipes, by pipe.
    pipes: BTreeMap<u64, Vec<i32>>,
    /// To be looked at now: ready the last time, or new.
    hot: Vec<i32>,
    /// To be looked at always.
    others: Vec<i32>,
}

impl Quick {
    fn add(&mut self, fd: i32, h: &Rc<RefCell<Handle>>) {
        self.remove(fd);
        let pipe = match h.try_borrow().as_deref() {
            Ok(Handle::Pipe(e)) => Some(e.pipe.borrow().id),
            _ => None,
        };
        match pipe {
            Some(id) => {
                self.pipes.entry(id).or_default().push(fd);
                self.hot.push(fd);
            }
            None => self.others.push(fd),
        }
    }

    fn remove(&mut self, fd: i32) {
        self.others.retain(|x| *x != fd);
        self.hot.retain(|x| *x != fd);
        self.pipes.retain(|_, v| {
            v.retain(|x| *x != fd);
            !v.is_empty()
        });
    }
}

/// How many times a pipe changed, and which ones the last times.
static mut PIPES_CHANGED: u64 = 0;
static mut LAST_PIPES: [u64; 256] = [0; 256];

struct EventFd {
    count: u64,
    semaphore: bool,
    nonblock: bool,
}

/// A pipe: bytes written to one end are read from the other.
struct Pipe {
    id: u64,
    buf: alloc::collections::VecDeque<u8>,
    readers: usize,
    writers: usize,
}

/// One end of a pipe (an open file description; shared by `dup` and `fork`).
struct PipeEnd {
    pipe: Rc<RefCell<Pipe>>,
    write: bool,
    nonblock: bool,
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        let id = {
            let mut p = self.pipe.borrow_mut();
            if self.write {
                p.writers -= 1;
            } else {
                p.readers -= 1;
            }
            p.id
        };
        push_wake(KEY_PIPE | id);
        push_wake(KEY_POLL);
    }
}

struct Proc {
    pid: i64,
    /// Parent process (0: none, it was orphaned).
    ppid: i64,
    pgid: i64,
    exe: String,
    cwd: String,
    fds: Vec<Option<Rc<RefCell<Handle>>>>,
    /// Descriptors closed by `execve` (O_CLOEXEC / FD_CLOEXEC).
    cloexec: alloc::collections::BTreeSet<usize>,
    links: Links,
    links_dirty: bool,
    base: u64,
    brk_start: u64,
    brk_cur: u64,
    /// Lowest address handed out by `mmap` (grows down from the stack).
    mmap_low: u64,
    /// Freed `mmap` ranges, reused first.
    free: Vec<(u64, u64)>,
    /// Threads of the program; `threads[cur]` is the one running (its registers live in the
    /// system call frame, the others' in their `Thread`).
    threads: Vec<Thread>,
    cur: usize,
    slice_start: u64,
    env: Vec<String>,
    /// The program's arguments (for /proc/<pid>/cmdline).
    argv: Vec<String>,
    /// Signal actions (index = signal number) and signals waiting to be delivered.
    sigact: [SigAct; 65],
    pending: u64,
    /// The process's memory while another process runs.
    mem: Option<Snapshot>,
    /// Its shared mappings.
    maps: Vec<Map>,
    /// Ranges without write access (see [`ro_set`]).
    ro: Vec<(u64, u64)>,
    /// Address of the process's vDSO (see [`vdso`]), 0 if none, and the clock anchor its
    /// data was last filled with.
    vdso: u64,
    vdso_gen: u64,
    /// Its own memory and local descriptor table (programs with `own_memory`).
    mm: Option<mm::Mm>,
    ldt: Vec<u64>,
}

impl Proc {
    fn new(pid: i64, ppid: i64, cwd: String, links: Links) -> Proc {
        Proc {
            pid,
            ppid,
            pgid: pid,
            exe: String::new(),
            cwd,
            fds: Vec::new(),
            cloexec: alloc::collections::BTreeSet::new(),
            links,
            links_dirty: false,
            base: 0,
            brk_start: 0,
            brk_cur: 0,
            mmap_low: 0,
            free: Vec::new(),
            threads: vec![Thread::new(pid)],
            cur: 0,
            slice_start: timer::uptime_ms(),
            env: Vec::new(),
            argv: Vec::new(),
            sigact: [SigAct::default(); 65],
            pending: 0,
            mem: None,
            maps: Vec::new(),
            ro: Vec::new(),
            vdso: 0,
            vdso_gen: u64::MAX,
            mm: None,
            ldt: Vec::new(),
        }
    }
}


/// Processes of the running program; `TASKS[CUR]` owns the user region now.
static mut TASKS: Vec<Proc> = Vec::new();
static mut CUR: usize = 0;
const NONE: usize = usize::MAX;

/// Ended processes not yet collected by their parent.
struct Zombie {
    pid: i64,
    ppid: i64,
    pgid: i64,
    /// Linux wait status: `code << 8`, or the signal that ended it.
    status: i32,
}
static mut ZOMBIES: Vec<Zombie> = Vec::new();
/// Wake keys raised since the scheduler last looked.
static mut WAKES: Vec<u64> = Vec::new();
static mut STDIN: Vec<u8> = Vec::new();
static mut STDIN_POS: usize = 0;
static mut MISSING: Vec<u64> = Vec::new();
/// Process, thread and pipe ids.
static mut NEXT_ID: i64 = 300;
static mut ROOT_PID: i64 = 0;
/// With `own_memory`: exit code of the first process and when it ended (0: it runs).
static mut ROOT_CODE: i64 = 0;
static mut ROOT_END: u64 = 0;
static mut BLOCK_KEY: (u64, Option<u64>) = (0, None);
static mut WL_LAST: u64 = 0;
/// The last system calls of the running program, shown when it crashes.
static mut SYSLOG: Vec<(i64, u64, [u64; 4], i64, Option<String>)> = Vec::new();
static mut SYSLOG_AT: usize = 0;
const SYSLOG_LEN: usize = 64;

fn syslog_push(nr: u64, f: &SysFrame, r: i64) {
    let a = [f.rdi, f.rsi, f.rdx, f.r10];
    let path = match nr {
        2 | 4 | 6 | 21 | 89 | 59 => ucstr(a[0]),
        257 | 262 | 269 | 439 | 267 => ucstr(a[1]),
        _ => None,
    };
    let pid = if unsafe { CUR } != NONE { proc().pid } else { 0 };
    // Test builds: report failing calls on the browser profile (to find what it lacks).
    if option_env!("ORBYT_TK_GUI_WATCH").is_some() && r < 0 && unsafe { CUR } != NONE {
        let fdpath = proc().handle(a[0]).ok().and_then(|h| match &*h.borrow() {
            Handle::File(f) => Some(f.lpath.clone()),
            _ => None,
        });
        let p = path.clone().or(fdpath).unwrap_or_default();
        static mut SEEN: Vec<(u64, i64, String)> = Vec::new();
        let seen = g!(SEEN);
        // Every kind of failure once (by call and error), and file paths that matter.
        let interesting = p.contains(".config/chromium")
            || ["vulkan", "swiftshader", "icd", "libGL", "libEGL", "/dev/", "/proc/", "/sys/"].iter().any(|k| p.contains(k));
        let key = if interesting { p.clone() } else { String::new() };
        let worth = (interesting || r != -2) && r != -11 && r != -110;
        if worth && seen.len() < 300 && !seen.iter().any(|(n, rr, pp)| *n == nr && *rr == r && *pp == key) {
            seen.push((nr, r, key));
            seen.push((nr, r, p.clone()));
            orbyt_kernel::serial_println!("[SOLI] falla #{} {}({:#x}, {:#x}, {:#x}, {:#x}) = {} \"{}\"", nr, sys_name(nr), a[0], a[1], a[2], a[3], r, p);
        }
    }
    let e = (pid, nr, a, r, path);
    let v = g!(SYSLOG);
    let at = g!(SYSLOG_AT);
    if v.len() < SYSLOG_LEN {
        v.push(e);
    } else {
        v[*at % SYSLOG_LEN] = e;
    }
    *at += 1;
}

/// The recorded calls, oldest first.
fn syslog_take() -> Vec<String> {
    let mut v = core::mem::take(g!(SYSLOG));
    let at = core::mem::replace(g!(SYSLOG_AT), 0);
    if v.len() == SYSLOG_LEN {
        v.rotate_left(at % SYSLOG_LEN);
    }
    v.into_iter()
        .map(|(pid, nr, a, r, path)| {
            let mut l = format!("{} #{} {}({:#x}, {:#x}, {:#x}, {:#x}) = {}", pid, nr, sys_name(nr), a[0], a[1], a[2], a[3], r);
            if let Some(p) = path {
                l.push_str(&format!("  \"{}\"", p.chars().take(80).collect::<String>()));
            }
            l
        })
        .collect()
}
/// A Linux session is running (only one at a time: they share Soli's state).
static BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn tasks() -> &'static mut Vec<Proc> {
    g!(TASKS)
}

fn proc() -> &'static mut Proc {
    let c = unsafe { CUR };
    tasks().get_mut(c).expect("Soli: sin proceso")
}

fn new_id() -> i64 {
    let n = g!(NEXT_ID);
    *n += 1;
    *n
}

fn push_wake(key: u64) {
    if key >> 60 == KEY_PIPE >> 60 {
        unsafe {
            LAST_PIPES[(PIPES_CHANGED % 256) as usize] = key & !KEY_PIPE;
            PIPES_CHANGED += 1;
        }
    }
    let w = g!(WAKES);
    if !w.contains(&key) {
        w.push(key);
    }
}

// ───────────────────────── Threads, processes and signals ─────────────────────────

const ETIMEDOUT: i64 = 110;
const ESRCH: i64 = 3;
const EINTR: i64 = 4;
const ENOEXEC: i64 = 8;
const EPIPE: i64 = 32;
/// A thread that ran this long gives way at its next system call (milliseconds).
const SLICE_MS: u64 = 10;
const MAX_THREADS: usize = 256;
const MAX_PROCS: usize = 64;
/// Bytes a pipe holds before its writer waits.
const PIPE_CAP: usize = 1 << 20;
/// Writes up to this size are never split.
const PIPE_PIECE: usize = 4096;

const SIGKILL: u64 = 9;
const SIGSEGV: u64 = 11;
const SIGPIPE: u64 = 13;
const SIGCHLD: u64 = 17;
const SIGSTOP: u64 = 19;
const SIG_IGN: u64 = 1;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

/// A system call returns this when it has to wait: the thread sleeps until something it
/// waits for happens (a wake key) and then runs the same call again.
const WOULD_BLOCK: i64 = -0x7000_0000;

/// A thread became able to run, or processes and threads are not where they were (see
/// [`mm::ready_list`]), since the last look; and since they were last shared out.
static mut FRESH: bool = true;
static mut UNSHARED: bool = true;

fn moved() {
    unsafe { (FRESH, UNSHARED) = (true, true) };
}

/// The state of a thread that can run from now on.
fn ready() -> TState {
    moved();
    TState::Runnable
}

/// Wake keys: a child of process N changed (`KEY_WAIT | N`), a signal for process N
/// (`KEY_SIG | N`), pipe N changed (`KEY_PIPE | N`), any pipe changed (`KEY_POLL`).
const KEY_WAIT: u64 = 1 << 60;
const KEY_SIG: u64 = 2 << 60;
const KEY_PIPE: u64 = 3 << 60;
const KEY_POLL: u64 = 4 << 60;
const KEY_LOCK: u64 = 5 << 60;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TState {
    Running,
    Runnable,
    /// Waiting in `futex` on an address, until a wake (or the deadline, in uptime ms).
    Futex(u64, Option<u64>),
    /// Sleeping until a moment (uptime ms).
    Sleep(u64),
    /// Waiting for a wake key (optionally until a deadline); its system call runs again.
    Blocked(u64, Option<u64>),
    Dead,
}

/// What a signal handler interrupted, restored by `rt_sigreturn`.
struct SigCtx {
    regs: SysFrame,
    rsp: u64,
    ret: i64,
    fx: alloc::boxed::Box<[u8; orbyt_kernel::io::FX_BYTES]>,
    mask: u64,
}

struct Thread {
    tid: i64,
    state: TState,
    regs: SysFrame,
    rsp: u64,
    /// What its pending system call returns when it runs again.
    ret: i64,
    fx: alloc::boxed::Box<[u8; orbyt_kernel::io::FX_BYTES]>,
    fs: u64,
    clear_tid: u64,
    /// Blocked signals.
    mask: u64,
    /// Mask to restore after the handler that `sigsuspend` lets run.
    restore_mask: Option<u64>,
    sigstack: Vec<SigCtx>,
    /// Its blocked call timed out: skip running it again (it returns `ret`).
    fix_rcx: bool,
    /// When a `poll`/`epoll_wait` that is waiting gives up (uptime ms).
    wait_until: Option<u64>,
    /// Where `nanosleep` leaves the time left when a signal interrupts it.
    sleep_rem: u64,
    /// With `own_memory`: segments and other registers, thread-local segments, the signal
    /// stack and signals sent to this thread only.
    x: orbyt_kernel::space::Extra,
    tls: [u64; 3],
    altstack: (u64, u64),
    pending: u64,
    cr: mm::Crew,
}

impl Thread {
    fn new(tid: i64) -> Thread {
        Thread {
            tid,
            state: TState::Running,
            regs: SysFrame::default(),
            rsp: 0,
            ret: 0,
            fx: alloc::boxed::Box::new([0; orbyt_kernel::io::FX_BYTES]),
            fs: 0,
            clear_tid: 0,
            mask: 0,
            restore_mask: None,
            sigstack: Vec::new(),
            fix_rcx: false,
            wait_until: None,
            sleep_rem: 0,
            x: Default::default(),
            tls: [0; 3],
            altstack: (0, 0),
            pending: 0,
            cr: Default::default(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SigAct {
    handler: u64,
    flags: u64,
    restorer: u64,
    mask: u64,
}

fn bit(sig: u64) -> u64 {
    1u64 << (sig - 1)
}

/// Signals whose default action is to do nothing.
fn default_ignored(sig: u64) -> bool {
    matches!(sig, 17 | 18 | 19 | 20 | 21 | 22 | 23 | 28)
}

fn sig_label(sig: u64) -> &'static str {
    match sig {
        2 => "SIGINT",
        6 => "SIGABRT (el programa abortó)",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        13 => "SIGPIPE",
        15 => "SIGTERM",
        _ => "señal",
    }
}

impl Proc {
    fn tid_of(&self, i: usize) -> i64 {
        self.threads[i].tid
    }

    fn alive(&self) -> usize {
        self.threads.iter().filter(|t| t.state != TState::Dead).count()
    }

    /// Wakes up to `n` threads waiting on `addr`. Returns how many.
    fn wake(&mut self, addr: u64, n: u64) -> i64 {
        let mut woken = 0;
        for t in self.threads.iter_mut() {
            if woken as u64 >= n {
                break;
            }
            if let TState::Futex(a, _) = t.state {
                if a == addr {
                    t.state = ready();
                    t.ret = 0;
                    woken += 1;
                }
            }
        }
        woken
    }

    /// Whether delivering `sig` would do something (run a handler or end the process).
    fn actionable(&self, sig: u64) -> bool {
        match self.sigact[sig as usize].handler {
            SIG_IGN => false,
            0 => !default_ignored(sig),
            _ => true,
        }
    }
}

// ── Memory of processes that are not running ──

/// Pages a process uses that are not zero (the rest of its ranges is zero). Pieces equal
/// to another process's (a fork and its parent share most of their memory) are shared.
struct Snapshot {
    ranges: Vec<(u64, u64)>,
    chunks: Vec<(u64, Rc<Vec<u8>>)>,
}

/// Longest piece of a snapshot: a page that changes costs at most this much again.
const SNAP_PIECE: u64 = 1 << 20;

/// The pieces of the snapshots processes keep now, by address, to share equal ones.
fn snap_pool(ts: &[Proc]) -> BTreeMap<u64, Vec<Rc<Vec<u8>>>> {
    let mut pool: BTreeMap<u64, Vec<Rc<Vec<u8>>>> = BTreeMap::new();
    for t in ts {
        if let Some(m) = &t.mem {
            for (a, d) in &m.chunks {
                pool.entry(*a).or_default().push(d.clone());
            }
        }
    }
    pool
}

fn used_ranges(p: &Proc) -> Vec<(u64, u64)> {
    let (base, size) = usermode::user_region();
    let top = base + size;
    let brk = ((p.brk_cur + PAGE - 1) & !(PAGE - 1)).clamp(base, (top).max(base));
    let low = p.mmap_low.clamp(brk, (top).max(brk));
    vec![(base, brk - base), (low, top - low)]
}

fn take_snapshot(p: &Proc, pool: &BTreeMap<u64, Vec<Rc<Vec<u8>>>>) -> Snapshot {
    let ranges = used_ranges(p);
    let mut chunks = Vec::new();
    let copy = |a: u64, n: u64| {
        let now = unsafe { core::slice::from_raw_parts(a as *const u8, n as usize) };
        if let Some(same) = pool.get(&a).and_then(|v| v.iter().find(|d| d.as_slice() == now)) {
            return same.clone();
        }
        Rc::new(now.to_vec())
    };
    for &(a, l) in &ranges {
        let mut run: Option<u64> = None;
        let mut off = 0;
        while off < l {
            let pg = a + off;
            let words = unsafe { core::slice::from_raw_parts(pg as *const u64, (PAGE / 8) as usize) };
            let nz = words.iter().any(|&w| w != 0);
            if let Some(st) = run {
                if nz && pg - st >= SNAP_PIECE {
                    chunks.push((st, copy(st, pg - st)));
                    run = None;
                }
            }
            match (nz, run) {
                (true, None) => run = Some(pg),
                (false, Some(st)) => {
                    chunks.push((st, copy(st, pg - st)));
                    run = None;
                }
                _ => {}
            }
            off += PAGE;
        }
        if let Some(st) = run {
            chunks.push((st, copy(st, a + l - st)));
        }
    }
    Snapshot { ranges, chunks }
}

/// Ranges the process that last left the region was using (see [`restore_snapshot`]).
static mut LEFT: Vec<(u64, u64)> = Vec::new();

fn restore_snapshot(s: &Snapshot) {
    // What the previous process used beyond this one's ranges is cleared too: outside its
    // ranges a process must find zeros (new memory, or the next program it executes).
    if let [(lo, ll), (hi, _)] = s.ranges[..] {
        for (a, l) in core::mem::take(g!(LEFT)) {
            let (from, to) = (a.max(lo + ll), (a + l).min(hi));
            if from < to {
                unsafe { core::ptr::write_bytes(from as *mut u8, 0, (to - from) as usize) };
            }
        }
    }
    for &(a, l) in &s.ranges {
        unsafe { core::ptr::write_bytes(a as *mut u8, 0, l as usize) };
    }
    for (a, d) in &s.chunks {
        unsafe { core::ptr::copy_nonoverlapping(d.as_ptr(), *a as *mut u8, d.len()) };
    }
}

// ── Scheduling ──

fn save_ctx(t: &mut Thread, f: &mut SysFrame) {
    t.regs = *f;
    t.rsp = usermode::user_rsp();
    t.fx.copy_from_slice(usermode::fx_area(f));
    if mm::on() {
        t.x = orbyt_kernel::space::save_extra();
    }
}

fn load_ctx(t: &mut Thread, f: &mut SysFrame) {
    *f = t.regs;
    if t.fix_rcx {
        t.fix_rcx = false;
        f.rcx += 2;
    }
    usermode::set_user_rsp(t.rsp);
    usermode::fx_area(f).copy_from_slice(&*t.fx);
    if mm::on() {
        mm::load_thread(t);
    } else {
        usermode::set_fs_base(t.fs);
    }
}

fn apply_wakes() {
    let w = core::mem::take(g!(WAKES));
    if w.is_empty() {
        return;
    }
    let poll = w.contains(&KEY_POLL);
    let ts = tasks();
    for i in 0..ts.len() {
        for j in 0..ts[i].threads.len() {
            let t = &ts[i].threads[j];
            let TState::Blocked(k, _) = t.state else { continue };
            if !w.contains(&k) || (k == KEY_POLL && poll && still_waits(i, t.ret as u64, t.regs.rdi)) {
                continue;
            }
            ts[i].threads[j].state = ready();
        }
    }
}

/// Whether a thread of process `i`, blocked in call `nr` on descriptor `fd`, would only block
/// again. Every descriptor event wakes KEY_POLL; running each waiter just to find nothing
/// is costly, above all in another process (its whole memory is swapped in). Only calls
/// that wait to *receive* on one descriptor are judged; when in doubt, it runs.
fn still_waits(i: usize, nr: u64, fd: u64) -> bool {
    // read, readv, accept, recvfrom, recvmsg, accept4; epoll_wait, epoll_pwait(2).
    if !matches!(nr, 0 | 19 | 43 | 45 | 47 | 288 | 232 | 281 | 441) {
        return false;
    }
    let p = &tasks()[i];
    // A signal to handle interrupts the wait.
    if p.pending != 0 {
        return false;
    }
    let Ok(h) = p.handle(fd) else { return false };
    let Ok(mut hb) = h.try_borrow_mut() else { return false };
    // Epoll sets hold descriptor numbers: look them up in their own process.
    let cur = unsafe { CUR };
    unsafe { CUR = i };
    let bits = ready_bits(&mut hb);
    unsafe { CUR = cur };
    bits & !4 == 0
}

/// Puts the running thread in `state` (with `ret` as its result when it resumes) and runs
/// the next thread that can run.
fn switch_thread(f: &mut SysFrame, state: TState, ret: i64) -> i64 {
    let p = proc();
    let c = p.cur;
    if state == TState::Runnable {
        moved();
    }
    p.threads[c].state = state;
    p.threads[c].ret = ret;
    schedule(f)
}

/// The running thread waits for `key`; then it runs system call `nr` again.
fn block(f: &mut SysFrame, nr: u64, key: u64, deadline: Option<u64>) -> i64 {
    f.rcx -= 2; // back to the `syscall` instruction
    let p = proc();
    let c = p.cur;
    p.threads[c].cr.again = true;
    // Whether it can go on is judged by its arguments, also while it is still the current one.
    p.threads[c].regs = *f;
    switch_thread(f, TState::Blocked(key, deadline), nr as i64)
}

/// A descriptor whose readiness changes with network traffic (checked by looking again).
fn is_net(h: &Handle) -> bool {
    matches!(h, Handle::Inet(s) if s.tcp.is_some() || s.connecting.is_some() || !s.dns_pending.is_empty() || s.udp.is_some() || s.outside.is_some())
}

/// The last `poll`-like call that waited had network sockets.
static NET_WAIT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// A frame came: calls that look at the network again in a few ms do it now.
static FRAME: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `poll`-like calls with nothing ready: 0 once `timeout_ms` passed (-1: never), else wait
/// (looking again every 2 ms when network sockets are involved).
fn wait_or_timeout(timeout_ms: i64, net: bool) -> i64 {
    if timeout_ms == 0 {
        return 0;
    }
    let now = timer::uptime_ms();
    let p = proc();
    let c = p.cur;
    let dl = *p.threads[c].wait_until.get_or_insert(if timeout_ms > 0 { now + timeout_ms as u64 } else { u64::MAX });
    if now >= dl {
        p.threads[c].wait_until = None;
        return 0;
    }
    let d = if net { dl.min(now + 2) } else { dl };
    NET_WAIT.store(net, core::sync::atomic::Ordering::Relaxed);
    // A timerfd among the descriptors expires sooner: look again then.
    let d = d.min(extra::take_timer_hint());
    would_block(KEY_POLL, if d == u64::MAX { None } else { Some(d) })
}

fn clear_wait() {
    let p = proc();
    let c = p.cur;
    p.threads[c].wait_until = None;
}

fn would_block(key: u64, deadline: Option<u64>) -> i64 {
    *g!(BLOCK_KEY) = (key, deadline);
    WOULD_BLOCK
}

/// Waits whose time has come end, also while other programs keep the CPU busy (`force`: look
/// even if it was done this very millisecond).
fn wake_due(force: bool) {
    static LAST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let now = timer::uptime_ms();
    if LAST.swap(now, core::sync::atomic::Ordering::Relaxed) == now && !force {
        return;
    }
    snd::tick();
    cam::tick();
    dbus::tick();
    let ts = tasks();
    let soon = now + if FRAME.swap(false, core::sync::atomic::Ordering::Relaxed) { 5 } else { 0 };
    for t in ts.iter_mut().flat_map(|p| p.threads.iter_mut()) {
        match t.state {
            TState::Futex(_, Some(d)) if d <= now => {
                t.state = ready();
                t.ret = -ETIMEDOUT;
            }
            TState::Sleep(d) if d <= now => {
                t.state = ready();
                t.ret = 0;
            }
            TState::Blocked(k, Some(d)) if d <= if k == KEY_POLL { soon } else { now } => {
                // Run the call again: it decides whether its own timeout has passed.
                t.state = ready();
            }
            _ => {}
        }
    }
}

/// Runs the next thread that can run, by rewriting the system call frame: one of the
/// current process first; else another process, swapping memory. Waits (with the timer on)
/// while every thread is waiting for a moment; ends the program if every thread waits for
/// something that can never happen. Returns the result for the thread that runs now.
fn schedule(f: &mut SysFrame) -> i64 {
    loop {
        apply_wakes();
        wake_due(false);
        if mm::on() {
            join_waiting();
            mm::call_signalled();
            mm::collect();
            if mm::spread(f) {
                continue;
            }
            if let Some((i, j)) = mm::pick() {
                return mm::switch_to(f, i, j);
            }
            check_stop();
        }
        let ts = tasks();
        let cp = unsafe { CUR };
        if cp != NONE && !mm::on() {
            let p = &mut ts[cp];
            let c = p.cur;
            let n = p.threads.len();
            if let Some(j) = (1..=n).map(|k| (c + k) % n).find(|&j| p.threads[j].state == TState::Runnable) {
                p.slice_start = timer::uptime_ms();
                if j != c {
                    if unsafe { prof::ON } {
                        unsafe { prof::TSWITCH += 1 };
                    }
                    save_ctx(&mut p.threads[c], f);
                    load_ctx(&mut p.threads[j], f);
                    p.cur = j;
                } else if p.threads[j].fix_rcx {
                    p.threads[j].fix_rcx = false;
                    f.rcx += 2;
                }
                p.threads[j].state = TState::Running;
                return p.threads[j].ret;
            }
        }
        if let Some(i) = (0..if mm::on() { 0 } else { ts.len() }).find(|&i| i != cp && ts[i].threads.iter().any(|t| t.state == TState::Runnable)) {
            let ts0 = if unsafe { prof::ON } { prof::now() } else { 0 };
            if cp != NONE {
                let pool = snap_pool(ts);
                let p = &mut ts[cp];
                let c = p.cur;
                save_ctx(&mut p.threads[c], f);
                sync_out(p);
                p.mem = Some(take_snapshot(p, &pool));
                *g!(LEFT) = used_ranges(p);
            }
            let q = &mut ts[i];
            if let Some(m) = q.mem.take() {
                restore_snapshot(&m);
            }
            sync_in(q);
            if unsafe { prof::ON } {
                unsafe {
                    prof::SNAP_NS += prof::now() - ts0;
                    prof::PSWITCH += 1;
                }
            }
            unsafe { CUR = i };
            let j = q.threads.iter().position(|t| t.state == TState::Runnable).unwrap();
            load_ctx(&mut q.threads[j], f);
            q.cur = j;
            q.slice_start = timer::uptime_ms();
            q.threads[j].state = TState::Running;
            return q.threads[j].ret;
        }
        // Nobody can run: wait for the earliest deadline.
        if unsafe { prof::ON } {
            unsafe { prof::LOOPS += 1 };
        }
        let now = timer::uptime_ms();
        let earliest = ts
            .iter()
            .flat_map(|p| p.threads.iter())
            .filter_map(|t| match t.state {
                TState::Futex(_, Some(d)) | TState::Sleep(d) | TState::Blocked(_, Some(d)) => Some(d),
                _ => None,
            })
            .min();
        let earliest = match (earliest, wl::next_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let earliest = match (earliest, extra::next_timer_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let earliest = match (earliest, cam::next_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let earliest = match (earliest, snd::next_due()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        // Threads that run on other cores may ask for something at any moment.
        let earliest = if mm::on() && mm::crew_busy() { Some(earliest.unwrap_or(u64::MAX).min(now + 20)) } else { earliest };
        let Some(d) = earliest else {
            // What this very round has woken.
            if !g!(WAKES).is_empty() {
                continue;
            }
            for p in tasks().iter() {
                for t in &p.threads {
                    let (what, on) = match t.state {
                        TState::Futex(a, _) => ("futex", a),
                        TState::Blocked(k, _) => ("llamada", k),
                        TState::Dead => continue,
                        TState::Running => ("en marcha", 0),
                        TState::Runnable => ("lista", 0),
                        TState::Sleep(_) => ("dormida", 0),
                    };
                    orbyt_kernel::serial_println!("[SOLI] bloqueo: {} hilo {} {} {:#x}, llamada {} ({:#x}, {:#x})", p.pid, t.tid, what, on, t.ret, t.regs.rdi, t.regs.rsi);
                }
            }
            usermode::kill_program(
                134,
                String::from("todos sus hilos y procesos esperan algo que nunca ocurrirá (bloqueo mutuo)"),
            );
        };
        if d > now {
            let t = if unsafe { prof::ON } { prof::now() } else { 0 };
            if d - now <= 5 && NET_WAIT.load(core::sync::atomic::Ordering::Relaxed) && orbyt_kernel::net::proto::flowing() {
                if usermode::wait_frame(d - now) {
                    FRAME.store(true, core::sync::atomic::Ordering::Relaxed);
                }
            } else {
                usermode::wait_ms(d - now);
            }
            if unsafe { prof::ON } {
                unsafe { prof::IDLE_NS += prof::now() - t };
            }
        } else if unsafe { prof::ON } {
            unsafe { prof::NOSLEEP += 1 };
        }
        wl::tick();
        extra::fire_timers();
        apply_wakes();
        wake_due(true);
    }
}

// ── Threads ──

const CLONE_VM: u64 = 0x100;
const CLONE_THREAD: u64 = 0x10000;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_CHILD_SETTID: u64 = 0x1000000;

fn sys_clone(f: &mut SysFrame, flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> i64 {
    if flags & CLONE_THREAD == 0 || flags & CLONE_VM == 0 {
        return sys_fork(f, flags, stack, ptid, ctid, tls);
    }
    let p = proc();
    if p.alive() >= MAX_THREADS {
        return -EAGAIN;
    }
    let tid = new_id();
    let mut fx = alloc::boxed::Box::new([0u8; orbyt_kernel::io::FX_BYTES]);
    fx.copy_from_slice(usermode::fx_area(f));
    let parent = &p.threads[p.cur];
    let mut x = orbyt_kernel::space::Extra::default();
    if mm::on() {
        x = orbyt_kernel::space::save_extra();
        x.full = false;
        if flags & CLONE_SETTLS != 0 {
            (x.fs, x.fs_base) = (0, tls);
        }
    }
    let child = Thread {
        sleep_rem: 0,
        x,
        tls: parent.tls,
        altstack: (0, 0),
        pending: 0,
        cr: Default::default(),
        tid,
        state: ready(),
        regs: *f,
        rsp: if stack != 0 { stack } else { usermode::user_rsp() },
        ret: 0,
        fx,
        fs: if flags & CLONE_SETTLS != 0 { tls } else { parent.fs },
        clear_tid: if flags & CLONE_CHILD_CLEARTID != 0 { ctid } else { 0 },
        mask: parent.mask,
        restore_mask: None,
        sigstack: Vec::new(),
        fix_rcx: false,
        wait_until: None,
    };
    if flags & CLONE_PARENT_SETTID != 0 {
        put(ptid, &(tid as u32).to_le_bytes());
    }
    if flags & CLONE_CHILD_SETTID != 0 {
        put(ctid, &(tid as u32).to_le_bytes());
    }
    // Reuse the slot of a finished thread.
    moved();
    match p.threads.iter().position(|t| t.state == TState::Dead) {
        Some(i) => p.threads[i] = child,
        None => p.threads.push(child),
    }
    tid
}

/// `exit` of one thread: the process goes on while another of its threads is alive.
fn sys_exit_thread(f: &mut SysFrame, code: i64) -> i64 {
    let p = proc();
    let cur = p.cur;
    let ct = p.threads[cur].clear_tid;
    if ct != 0 {
        put(ct, &0u32.to_le_bytes());
        p.wake(ct, u64::MAX);
    }
    if p.alive() <= 1 {
        return exit_process(f, ((code & 0xFF) << 8) as i32);
    }
    switch_thread(f, TState::Dead, 0)
}

fn futex_deadline(op: u64, ts: u64) -> Option<u64> {
    if ts == 0 {
        return None;
    }
    if op & 0x7F == 9 {
        // FUTEX_WAIT_BITSET: absolute time of the chosen clock
        let clk = if op & 256 != 0 { 0 } else { 1 };
        Some(timer::uptime_ms() + abs_left_ms(clk, ts)?)
    } else {
        Some(timer::uptime_ms() + read_timespec_ms(ts)?)
    }
}

fn sys_futex(f: &mut SysFrame, addr: u64, op: u64, val: u64, ts: u64, addr2: u64) -> i64 {
    let p = proc();
    match op & 0x7F {
        0 | 9 => {
            let cur = match uslice(addr, 4) {
                Some(s) => u32::from_le_bytes(s.try_into().unwrap()) as u64,
                None => return -EFAULT,
            };
            if cur != (val & 0xFFFF_FFFF) {
                return -EAGAIN;
            }
            let deadline = futex_deadline(op, ts);
            // A futex in shared memory can be woken by another process.
            if p.alive() <= 1 && !mm::on() && shared_key(p, addr).is_none() {
                // Nobody in this process could wake it: wait out the timeout, or report one.
                if let Some(d) = deadline {
                    usermode::sleep_ms(d.saturating_sub(timer::uptime_ms()));
                }
                return -ETIMEDOUT;
            }
            switch_thread(f, TState::Futex(addr, deadline), 0)
        }
        1 | 10 => match shared_key(p, addr) {
            Some(key) => wake_shared(key, val),
            None => p.wake(addr, val),
        },
        // FUTEX_REQUEUE / FUTEX_CMP_REQUEUE: wake `val`, move up to `ts` (val2) to addr2
        3 | 4 => {
            if op & 0x7F == 4 {
                // FUTEX_CMP_REQUEUE: only if *addr still equals val3 (6th argument, R9)
                match uslice(addr, 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())) {
                    Some(v) if v as u64 == (f.r9 & 0xFFFF_FFFF) => {}
                    Some(_) => return -EAGAIN,
                    None => return -EFAULT,
                }
            }
            let woken = p.wake(addr, val);
            let mut moved = 0;
            for t in p.threads.iter_mut() {
                if moved >= ts {
                    break;
                }
                if let TState::Futex(a, d) = t.state {
                    if a == addr {
                        t.state = TState::Futex(addr2, d);
                        moved += 1;
                    }
                }
            }
            woken + moved as i64
        }
        // FUTEX_WAKE_OP: wake on both addresses
        5 => p.wake(addr, val) + p.wake(addr2, ts),
        // Priority-inheritance locks. The word holds the owner's thread id, plus bit 31
        // while others wait. Unlocking hands the lock straight to the first waiter.
        6 | 8 | 13 => {
            const WAITERS: u32 = 0x8000_0000;
            const TID: u32 = 0x3FFF_FFFF;
            let me = p.tid_of(p.cur) as u32;
            let Some(word) = uslice(addr, 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())) else { return -EFAULT };
            let owner = word & TID;
            if owner == 0 {
                put(addr, &(me | (word & WAITERS)).to_le_bytes());
                return 0;
            }
            if owner == me {
                return -35; // EDEADLK
            }
            if op & 0x7F == 8 {
                return -EAGAIN; // FUTEX_TRYLOCK_PI
            }
            // The owner may have ended (robust lists are not kept): take it over.
            if !tasks().iter().any(|t| t.threads.iter().any(|th| th.tid as u32 == owner && th.state != TState::Dead)) {
                put(addr, &(me | 0x4000_0000 | (word & WAITERS)).to_le_bytes()); // FUTEX_OWNER_DIED
                return 0;
            }
            put(addr, &(word | WAITERS).to_le_bytes());
            // LOCK_PI's timeout is absolute (CLOCK_REALTIME); LOCK_PI2's monotonic.
            let deadline = if ts == 0 {
                None
            } else {
                let clk = if op & 0x7F == 6 { 0 } else { 1 };
                Some(timer::uptime_ms() + abs_left_ms(clk, ts).unwrap_or(0))
            };
            switch_thread(f, TState::Futex(addr | 1 << 63, deadline), 0)
        }
        7 => {
            // FUTEX_UNLOCK_PI
            let me = p.tid_of(p.cur) as u32;
            let Some(word) = uslice(addr, 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())) else { return -EFAULT };
            if word & 0x3FFF_FFFF != me {
                return -EPERM;
            }
            let key = addr | 1 << 63;
            let waiting: Vec<usize> = (0..p.threads.len()).filter(|&i| matches!(p.threads[i].state, TState::Futex(a, _) if a == key)).collect();
            match waiting.first() {
                Some(&i) => {
                    let next = p.threads[i].tid as u32 | if waiting.len() > 1 { 0x8000_0000 } else { 0 };
                    put(addr, &next.to_le_bytes());
                    p.threads[i].state = ready();
                    p.threads[i].ret = 0;
                }
                None => {
                    put(addr, &0u32.to_le_bytes());
                }
            }
            0
        }
        // Requeueing onto PI locks (PI condition variables): not offered.
        11 | 12 => -95,
        _ => missing(202),
    }
}

/// Where a futex address lives when it is in a shared mapping: (segment, offset).
fn shared_key(p: &Proc, addr: u64) -> Option<(u64, u64)> {
    if mm::on() {
        return mm::shared_key(p, addr);
    }
    p.maps.iter().find(|m| addr >= m.addr && addr < m.addr + m.len).map(|m| (m.seg, m.off + addr - m.addr))
}

/// Wakes up to `n` threads of any process waiting on the shared futex `key`.
fn wake_shared(key: (u64, u64), n: u64) -> i64 {
    let mut woken = 0i64;
    if mm::on() {
        for p in tasks().iter_mut() {
            for j in 0..p.threads.len() {
                if woken as u64 >= n {
                    return woken;
                }
                if let TState::Futex(a, _) = p.threads[j].state {
                    if mm::shared_key(p, a) == Some(key) {
                        p.threads[j].state = ready();
                        p.threads[j].ret = 0;
                        woken += 1;
                    }
                }
            }
        }
        return woken;
    }
    for p in tasks().iter_mut() {
        let maps = p.maps.clone();
        for t in p.threads.iter_mut() {
            if woken as u64 >= n {
                return woken;
            }
            if let TState::Futex(a, _) = t.state {
                let k = maps.iter().find(|m| a >= m.addr && a < m.addr + m.len).map(|m| (m.seg, m.off + a - m.addr));
                if k == Some(key) {
                    t.state = ready();
                    t.ret = 0;
                    woken += 1;
                }
            }
        }
    }
    woken
}

/// `rem`: where to leave the time that was left if a signal interrupts the sleep (0: none).
fn sys_sleep_ms(f: &mut SysFrame, ms: u64, rem: u64) -> i64 {
    let others = tasks().len() > 1;
    // With timers armed, the scheduler's wait sends their signals on time.
    if proc().alive() > 1 || others || mm::on() || extra::next_timer_due().is_some() {
        let p = proc();
        p.threads[p.cur].sleep_rem = rem;
        switch_thread(f, TState::Sleep(timer::uptime_ms() + ms), 0)
    } else {
        usermode::sleep_ms(ms);
        0
    }
}

// ── Processes ──

/// `fork`, `vfork` and `clone` without `CLONE_THREAD`: a new process with a copy of the
/// memory. The child runs first; the parent resumes later with the child's pid.
fn sys_fork(f: &mut SysFrame, flags: u64, stack: u64, ptid: u64, ctid: u64, tls: u64) -> i64 {
    let ts = tasks();
    if ts.len() >= MAX_PROCS {
        return -EAGAIN;
    }
    let pi = unsafe { CUR };
    let cpid = new_id();
    if flags & CLONE_PARENT_SETTID != 0 {
        put(ptid, &(cpid as u32).to_le_bytes());
    }
    let parent = &mut ts[pi];
    let c = parent.cur;
    let (fs, mask) = (parent.threads[c].fs, parent.threads[c].mask);
    save_ctx(&mut parent.threads[c], f);
    parent.threads[c].state = ready();
    parent.threads[c].ret = cpid;
    let mut child = Proc::new(cpid, parent.pid, parent.cwd.clone(), parent.links.clone());
    child.pgid = parent.pgid;
    child.exe = parent.exe.clone();
    child.env = parent.env.clone();
    child.argv = parent.argv.clone();
    child.fds = parent.fds.clone();
    child.cloexec = parent.cloexec.clone();
    child.base = parent.base;
    child.brk_start = parent.brk_start;
    child.brk_cur = parent.brk_cur;
    child.mmap_low = parent.mmap_low;
    child.free = parent.free.clone();
    child.sigact = parent.sigact;
    child.maps = parent.maps.clone();
    child.ro = parent.ro.clone();
    child.vdso = parent.vdso;
    for m in &child.maps {
        if let Some(sg) = segs().get_mut(&m.seg) {
            sg.refs += 1;
        }
    }
    {
        let t = &mut child.threads[0];
        t.fs = if flags & CLONE_SETTLS != 0 { tls } else { fs };
        t.mask = mask;
        t.clear_tid = if flags & CLONE_CHILD_CLEARTID != 0 { ctid } else { 0 };
    }
    if mm::on() {
        child.threads[0].altstack = ts[pi].threads[c].altstack;
        if !mm::fork_current(&mut child) {
            ts[pi].threads[c].state = TState::Running;
            return -ENOMEM;
        }
    } else {
        let pool = snap_pool(ts);
        let parent = &mut ts[pi];
        parent.mem = Some(take_snapshot(parent, &pool));
    }
    let parent = &ts[pi];
    if option_env!("ORBYT_TK_GUI_WATCH").is_some() {
        orbyt_kernel::serial_println!("[SOLI] fork {} -> {}: libres {} MiB", parent.pid, cpid, orbyt_kernel::memory::free_bytes() >> 20);
    }
    if let Some(m) = &child.mm {
        m.activate();
    }
    ts.push(child);
    moved();
    unsafe { CUR = ts.len() - 1 };
    if stack != 0 {
        usermode::set_user_rsp(stack);
    }
    if flags & CLONE_SETTLS != 0 {
        usermode::set_fs_base(tls);
    }
    if flags & CLONE_CHILD_SETTID != 0 {
        put(ctid, &(cpid as u32).to_le_bytes());
    }
    0
}

/// Removes process `idx`: its parent can collect `status` with `wait4`.
fn reap_task(idx: usize, status: i32) {
    let ts = tasks();
    let mut p = ts.remove(idx);
    moved();
    let running = unsafe { CUR } == idx;
    drop_maps(&mut p, running);
    if running && !mm::on() {
        *g!(LEFT) = used_ranges(&p);
    }
    let cur = g!(CUR);
    if *cur == idx {
        *cur = NONE;
    } else if *cur != NONE && *cur > idx {
        *cur -= 1;
    }
    for t in ts.iter_mut() {
        if t.ppid == p.pid {
            t.ppid = 0;
        }
    }
    g!(ZOMBIES).retain(|z| z.ppid != p.pid);
    if let Some(parent) = ts.iter_mut().find(|t| t.pid == p.ppid) {
        g!(ZOMBIES).push(Zombie { pid: p.pid, ppid: p.ppid, pgid: p.pgid, status });
        if parent.actionable(SIGCHLD) {
            parent.pending |= bit(SIGCHLD);
            moved();
            if mm::on() {
                let act = parent.sigact[SIGCHLD as usize];
                if act.handler > SIG_IGN && !parent.threads.iter().any(|t| t.state == TState::Runnable) {
                    if let Some(t) = parent.threads.iter_mut().find(|t| t.mask & bit(SIGCHLD) == 0 && matches!(t.state, TState::Blocked(..) | TState::Futex(..) | TState::Sleep(_))) {
                        mm::interrupt(t, &act);
                    }
                }
            }
        }
        push_wake(KEY_WAIT | p.ppid as u64);
        push_wake(KEY_SIG | p.ppid as u64);
    }
    if p.links_dirty {
        save_links(&p.links);
        for t in ts.iter_mut() {
            t.links = p.links.clone();
        }
    }
    g!(LOCKS).retain(|l| l.1 != p.pid);
    push_wake(KEY_LOCK);
    drop(p); // closes its descriptors
}

/// The running process ends with wait status `status` (`code << 8` or a signal number).
fn exit_process(f: &mut SysFrame, status: i32) -> i64 {
    let p = proc();
    if mm::on() {
        // The program goes on until its last process ends (Wine's server saves the registry
        // after the program it served is gone).
        let last = {
            let mut r = ROOTS.lock();
            if let Some(me) = r.iter().find(|r| r.0 == p.pid) {
                look_at_end(&me.1, me.2, status);
            }
            let n = r.len();
            r.retain(|r| r.0 != p.pid);
            r.len() != n && r.is_empty()
        };
        if last {
            let sig = (status & 0x7F) as i64;
            *g!(ROOT_CODE) = if sig != 0 { 128 + sig } else { ((status >> 8) & 0xFF) as i64 };
            *g!(ROOT_END) = timer::uptime_ms();
        }
        reap_task(unsafe { CUR }, status);
        if tasks().is_empty() {
            usermode::exit_program(*g!(ROOT_CODE));
        }
        return schedule(f);
    }
    if p.pid == *g!(ROOT_PID) {
        drop_maps(p, true);
        let sig = (status & 0x7F) as u64;
        if sig != 0 {
            usermode::kill_program(128 + sig as i64, format!("terminado por {} ({})", sig_label(sig), sig));
        }
        usermode::exit_program(((status >> 8) & 0xFF) as i64)
    }
    let idx = unsafe { CUR };
    reap_task(idx, status);
    schedule(f)
}

fn sys_wait4(pid: i64, status: u64, options: u64, rusage: u64) -> i64 {
    let (me, pg) = (proc().pid, proc().pgid);
    let matches = |cpid: i64, cpgid: i64| pid == -1 || pid == cpid || (pid == 0 && cpgid == pg) || (pid < -1 && cpgid == -pid);
    let zs = g!(ZOMBIES);
    if let Some(i) = zs.iter().position(|z| z.ppid == me && matches(z.pid, z.pgid)) {
        if status != 0 && !put(status, &zs[i].status.to_le_bytes()) {
            return -EFAULT;
        }
        if rusage != 0 {
            zero(rusage, 144);
        }
        return zs.remove(i).pid;
    }
    if !tasks().iter().any(|t| t.ppid == me && matches(t.pid, t.pgid)) {
        return -ECHILD;
    }
    if options & 1 != 0 {
        return 0; // WNOHANG
    }
    would_block(KEY_WAIT | me as u64, None)
}

fn sys_waitid(idtype: u64, id: u64, info: u64, options: u64) -> i64 {
    let pid = match idtype {
        0 => -1,
        1 => id as i64,
        2 => {
            if id == 0 {
                0
            } else {
                -(id as i64)
            }
        }
        _ => return -EINVAL,
    };
    let (me, pg) = (proc().pid, proc().pgid);
    let matches = |cpid: i64, cpgid: i64| pid == -1 || pid == cpid || (pid == 0 && cpgid == pg) || (pid < -1 && cpgid == -pid);
    let zs = g!(ZOMBIES);
    if let Some(i) = zs.iter().position(|z| z.ppid == me && matches(z.pid, z.pgid)) {
        let z = &zs[i];
        let mut b = [0u8; 128];
        b[0..4].copy_from_slice(&(SIGCHLD as i32).to_le_bytes());
        let (code, st) = if z.status & 0x7F == 0 { (1i32, (z.status >> 8) & 0xFF) } else { (2, z.status & 0x7F) };
        b[8..12].copy_from_slice(&code.to_le_bytes());
        b[16..20].copy_from_slice(&(z.pid as i32).to_le_bytes());
        b[24..28].copy_from_slice(&st.to_le_bytes());
        if info != 0 && !put(info, &b) {
            return -EFAULT;
        }
        if options & 0x0100_0000 == 0 {
            zs.remove(i); // not WNOWAIT
        }
        return 0;
    }
    if !tasks().iter().any(|t| t.ppid == me && matches(t.pid, t.pgid)) {
        return -ECHILD;
    }
    if options & 1 != 0 {
        if info != 0 {
            zero(info, 128);
        }
        return 0;
    }
    would_block(KEY_WAIT | me as u64, None)
}

fn sys_setpgid(pid: i64, pgid: i64) -> i64 {
    let me = proc().pid;
    let target = if pid == 0 { me } else { pid };
    let Some(t) = tasks().iter_mut().find(|t| t.pid == target) else { return -ESRCH };
    t.pgid = if pgid == 0 { target } else { pgid };
    0
}

/// Sends `sig` to process `idx`.
fn signal_task(idx: usize, sig: u64) {
    let ts = tasks();
    let t = &mut ts[idx];
    if sig == 0 || !t.actionable(sig) {
        return;
    }
    let handled = t.sigact[sig as usize].handler > SIG_IGN && sig != SIGKILL && sig != SIGSTOP;
    // Blocked by every thread (waited for with sigwait / signalfd): it stays pending.
    let blocked = sig != SIGKILL && !t.threads.is_empty() && t.threads.iter().all(|th| th.mask & bit(sig) != 0);
    if idx == unsafe { CUR } || handled || blocked {
        // Delivered when it next returns from a system call.
        t.pending |= bit(sig);
        moved();
        push_wake(KEY_SIG | t.pid as u64);
        if mm::on() {
            push_wake(KEY_POLL); // a signalfd may be watched
            if handled {
                let act = t.sigact[sig as usize];
                let free = |th: &Thread| th.mask & bit(sig) == 0;
                if !t.threads.iter().any(|th| free(th) && matches!(th.state, TState::Running | TState::Runnable)) {
                    if let Some(th) = t.threads.iter_mut().find(|th| free(th) && th.state != TState::Dead) {
                        mm::interrupt(th, &act);
                    }
                }
            }
            return;
        }
        // A handler interrupts a sleep (EINTR).
        if handled {
            if let Some(th) = t.threads.iter_mut().find(|th| matches!(th.state, TState::Sleep(_)) && th.mask & bit(sig) == 0) {
                let TState::Sleep(until) = th.state else { unreachable!() };
                let left = until.saturating_sub(timer::uptime_ms());
                th.state = ready();
                th.ret = -EINTR;
                if th.sleep_rem != 0 && idx == unsafe { CUR } {
                    let mut b = [0u8; 16];
                    b[..8].copy_from_slice(&(left / 1000).to_le_bytes());
                    b[8..].copy_from_slice(&(left % 1000 * 1_000_000).to_le_bytes());
                    put(th.sleep_rem, &b);
                }
            }
        }
    } else if t.pid == *g!(ROOT_PID) && !mm::on() {
        usermode::kill_program(128 + sig as i64, format!("terminado por {} ({})", sig_label(sig), sig));
    } else {
        reap_task(idx, sig as i32);
    }
}

fn sys_kill(pid: i64, sig: u64) -> i64 {
    if sig > 64 {
        return -EINVAL;
    }
    let (me, pg) = (proc().pid, proc().pgid);
    let targets: Vec<i64> = tasks()
        .iter()
        .filter(|t| match pid {
            0 => t.pgid == pg,
            -1 => t.pid != *g!(ROOT_PID) && t.pid != me,
            p if p < -1 => t.pgid == -p,
            p => t.pid == p,
        })
        .map(|t| t.pid)
        .collect();
    if targets.is_empty() {
        return -ESRCH;
    }
    // Others first: the caller may be ended by its own signal.
    for &t in targets.iter().filter(|&&t| t != me) {
        if let Some(i) = tasks().iter().position(|x| x.pid == t) {
            signal_task(i, sig);
        }
    }
    if targets.contains(&me) {
        let i = unsafe { CUR };
        signal_task(i, sig);
    }
    0
}

fn sys_tkill(tid: u64, sig: u64) -> i64 {
    let Some(i) = tasks().iter().position(|p| p.threads.iter().any(|t| t.tid as u64 == tid && t.state != TState::Dead)) else {
        return -ESRCH;
    };
    if sig > 64 {
        return -EINVAL;
    }
    if mm::on() && sig != 0 {
        let j = tasks()[i].threads.iter().position(|t| t.tid as u64 == tid && t.state != TState::Dead).unwrap_or(0);
        if mm::thread_signal(i, j, sig) {
            return 0;
        }
    }
    signal_task(i, sig);
    0
}

// ── Signals ──

fn sys_sigaction(sig: u64, act: u64, old: u64) -> i64 {
    if sig == 0 || sig > 64 {
        return -EINVAL;
    }
    let p = proc();
    if old != 0 {
        let a = p.sigact[sig as usize];
        let mut b = [0u8; 32];
        b[0..8].copy_from_slice(&a.handler.to_le_bytes());
        b[8..16].copy_from_slice(&a.flags.to_le_bytes());
        b[16..24].copy_from_slice(&a.restorer.to_le_bytes());
        b[24..32].copy_from_slice(&a.mask.to_le_bytes());
        if !put(old, &b) {
            return -EFAULT;
        }
    }
    if act != 0 {
        if sig == SIGKILL || sig == SIGSTOP {
            return -EINVAL;
        }
        let (Some(h), Some(fl), Some(r), Some(m)) = (get_u64(act), get_u64(act + 8), get_u64(act + 16), get_u64(act + 24)) else {
            return -EFAULT;
        };
        p.sigact[sig as usize] = SigAct { handler: h, flags: fl, restorer: r, mask: m };
        if !p.actionable(sig) {
            p.pending &= !bit(sig);
        }
    }
    0
}

fn sys_sigprocmask(how: u64, set: u64, old: u64) -> i64 {
    let p = proc();
    let c = p.cur;
    let t = &mut p.threads[c];
    if old != 0 && !put(old, &t.mask.to_le_bytes()) {
        return -EFAULT;
    }
    if set != 0 {
        let Some(m) = get_u64(set) else { return -EFAULT };
        t.mask = match how {
            0 => t.mask | m,
            1 => t.mask & !m,
            2 => m,
            _ => return -EINVAL,
        } & !(bit(SIGKILL) | bit(SIGSTOP));
    }
    0
}

fn sys_sigsuspend(mask: u64) -> i64 {
    let Some(m) = get_u64(mask) else { return -EFAULT };
    let p = proc();
    if (p.pending | p.threads[p.cur].pending) & !m != 0 {
        let c = p.cur;
        let t = &mut p.threads[c];
        t.restore_mask = Some(t.mask);
        t.mask = m;
        return -EINTR; // the handler runs on the way back
    }
    would_block(KEY_SIG | p.pid as u64, None)
}

fn sys_sigreturn(f: &mut SysFrame) -> i64 {
    if mm::on() {
        return mm::sigreturn(f);
    }
    let p = proc();
    let c = p.cur;
    let t = &mut p.threads[c];
    match t.sigstack.pop() {
        Some(ctx) => {
            *f = ctx.regs;
            usermode::set_user_rsp(ctx.rsp);
            usermode::fx_area(f).copy_from_slice(&*ctx.fx);
            t.mask = ctx.mask;
            ctx.ret
        }
        None => exit_process(f, SIGSEGV as i32),
    }
}

/// On the way back to the program: runs the handler of a pending signal (or its default
/// action). Returns the value for RAX.
fn deliver_signals(f: &mut SysFrame, r: i64) -> i64 {
    loop {
        if unsafe { CUR } == NONE {
            return r;
        }
        let p = proc();
        let c = p.cur;
        let ready = (p.pending | p.threads[c].pending) & !(p.threads[c].mask & !(bit(SIGKILL) | bit(SIGSTOP)));
        if ready == 0 {
            if let Some(m) = p.threads[c].restore_mask.take() {
                p.threads[c].mask = m;
            }
            return r;
        }
        let sig = ready.trailing_zeros() as u64 + 1;
        let direct = p.threads[c].pending & bit(sig) != 0;
        if direct {
            p.threads[c].pending &= !bit(sig);
        } else {
            p.pending &= !bit(sig);
        }
        let act = p.sigact[sig as usize];
        if act.handler == SIG_IGN || (act.handler == 0 && default_ignored(sig)) {
            continue;
        }
        if act.handler == 0 || sig == SIGKILL {
            return exit_process(f, sig as i32);
        }
        if mm::on() {
            let mut si = [0u8; 128];
            si[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
            si[8..12].copy_from_slice(&(if direct { -6i32 } else { 0 }).to_le_bytes());
            si[16..20].copy_from_slice(&(p.pid as i32).to_le_bytes());
            return mm::deliver(f, sig, &si, r, [0; 3]);
        }
        let t = &mut p.threads[c];
        if t.sigstack.len() >= 32 {
            return exit_process(f, SIGSEGV as i32);
        }
        let old = t.restore_mask.take().unwrap_or(t.mask);
        let mut fx = alloc::boxed::Box::new([0u8; orbyt_kernel::io::FX_BYTES]);
        fx.copy_from_slice(usermode::fx_area(f));
        let rsp = usermode::user_rsp();
        t.sigstack.push(SigCtx { regs: *f, rsp, ret: r, fx, mask: old });
        t.mask |= act.mask;
        if act.flags & SA_NODEFER == 0 {
            t.mask |= bit(sig);
        }
        t.mask &= !(bit(SIGKILL) | bit(SIGSTOP));
        if act.flags & SA_RESETHAND != 0 {
            p.sigact[sig as usize] = SigAct::default();
        }
        // Frame on the user stack: siginfo, a zeroed ucontext and the return address.
        let uc = (rsp - 128 - 1024) & !15;
        let info = uc - 128;
        let sp = (info & !15) - 8;
        let mut si = [0u8; 128];
        si[0..4].copy_from_slice(&(sig as i32).to_le_bytes());
        if !(put(uc, &[0u8; 1024]) && put(info, &si) && put(sp, &act.restorer.to_le_bytes())) {
            return exit_process(f, SIGSEGV as i32);
        }
        usermode::set_user_rsp(sp);
        f.rcx = act.handler;
        f.rdi = sig;
        f.rsi = info;
        f.rdx = uc;
        f.r11 &= !0x400; // DF clear
        return 0;
    }
}

// ── Pipes ──

fn sys_pipe2(fds: u64, flags: u64) -> i64 {
    // O_NONBLOCK, O_CLOEXEC, O_DIRECT and O_NOTIFICATION_PIPE.
    if flags as u32 & !(0x800 | 0x80000 | 0x4000 | 0x80) != 0 {
        return -EINVAL;
    }
    let pipe = Rc::new(RefCell::new(Pipe { id: new_id() as u64, buf: alloc::collections::VecDeque::new(), readers: 1, writers: 1 }));
    let nb = flags & 0x800 != 0;
    let p = proc();
    let r = p.add_fd(Handle::Pipe(PipeEnd { pipe: pipe.clone(), write: false, nonblock: nb }), 0);
    if r < 0 {
        return r;
    }
    let w = p.add_fd(Handle::Pipe(PipeEnd { pipe, write: true, nonblock: nb }), 0);
    if w < 0 {
        sys_close(r as u64);
        return w;
    }
    if flags & 0x80000 != 0 {
        p.cloexec.insert(r as usize);
        p.cloexec.insert(w as usize);
    }
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&(r as i32).to_le_bytes());
    b[4..].copy_from_slice(&(w as i32).to_le_bytes());
    if !put(fds, &b) {
        sys_close(r as u64);
        sys_close(w as u64);
        return -EFAULT;
    }
    0
}

fn pipe_read(e: &PipeEnd, dst: &mut [u8]) -> i64 {
    if e.write {
        return -EBADF;
    }
    let mut p = e.pipe.borrow_mut();
    if p.buf.is_empty() {
        if p.writers == 0 || dst.is_empty() {
            return 0;
        }
        if e.nonblock {
            return -EAGAIN;
        }
        return would_block(KEY_PIPE | p.id, None);
    }
    let n = p.buf.len().min(dst.len());
    let (a, b) = p.buf.as_slices();
    let k = n.min(a.len());
    dst[..k].copy_from_slice(&a[..k]);
    dst[k..n].copy_from_slice(&b[..n - k]);
    p.buf.drain(..n);
    push_wake(KEY_PIPE | p.id);
    push_wake(KEY_POLL);
    n as i64
}

fn pipe_write(e: &PipeEnd, src: &[u8]) -> i64 {
    if !e.write {
        return -EBADF;
    }
    let mut p = e.pipe.borrow_mut();
    if p.readers == 0 {
        let me = proc();
        if me.actionable(SIGPIPE) {
            me.pending |= bit(SIGPIPE);
            moved();
        }
        return -EPIPE;
    }
    let room = PIPE_CAP.saturating_sub(p.buf.len());
    // As on Linux: who waits gets everything written, and who does not, small pieces whole.
    let whole = if e.nonblock { PIPE_PIECE } else { PIPE_CAP / 2 };
    if room == 0 || room < src.len() && src.len() <= whole {
        if e.nonblock {
            return -EAGAIN;
        }
        return would_block(KEY_PIPE | p.id, None);
    }
    let n = room.min(src.len());
    p.buf.extend(&src[..n]);
    push_wake(KEY_PIPE | p.id);
    push_wake(KEY_POLL);
    n as i64
}

/// Marks a new descriptor close-on-exec when asked.
fn with_cloexec(fd: i64, on: bool) -> i64 {
    if fd >= 0 && on {
        proc().cloexec.insert(fd as usize);
    }
    fd
}

fn sys_close_range(first: u64, last: u64, flags: u64) -> i64 {
    let p = proc();
    let end = last.min(p.fds.len() as u64);
    for fd in first..=end {
        let fd = fd as usize;
        if fd >= p.fds.len() || p.fds[fd].is_none() {
            continue;
        }
        if flags & 4 != 0 {
            p.cloexec.insert(fd); // CLOSE_RANGE_CLOEXEC
        } else {
            p.fds[fd] = None;
            p.cloexec.remove(&fd);
        }
    }
    0
}

// ───────────────────────── Shared memory ─────────────────────────
//
// A shared mapping (MAP_SHARED, memfd, /dev/shm, SysV shm) is a segment. Processes swap
// their memory in and out of the one user region, so a segment's bytes live in the segment
// while its process is not running: `sync_out` copies them from the region before the
// process is swapped out (or unmaps), and `sync_in` puts them back when it is swapped in.

enum Backing {
    Anon(Vec<u8>),
    /// A file's open description: its data is the file's contents.
    File(Rc<RefCell<Handle>>),
}

struct Seg {
    backing: Backing,
    /// Mappings of it in every process.
    refs: usize,
    /// SysV segment: (key, removed with IPC_RMID).
    sysv: Option<(i32, bool)>,
    /// Memory shown at every `alias` mapping of it (kernel address, length; 0 = none).
    block: u64,
    blen: u64,
    /// The file's identity (files only, 0 otherwise), to find the block without borrowing
    /// its descriptor.
    ino: u64,
}

impl Drop for Seg {
    fn drop(&mut self) {
        if self.block != 0 {
            unsafe { alloc::alloc::dealloc(self.block as *mut u8, alloc::alloc::Layout::from_size_align_unchecked(self.blen as usize, 4096)) };
        }
    }
}

/// A shared mapping in one process.
#[derive(Clone, Copy)]
struct Map {
    addr: u64,
    len: u64,
    seg: u64,
    off: u64,
    /// Shows the segment's memory block itself (see [`mmap_shared_alias`]), not a copy.
    alias: bool,
}

static mut SEGS: BTreeMap<u64, Seg> = BTreeMap::new();

fn segs() -> &'static mut BTreeMap<u64, Seg> {
    g!(SEGS)
}

fn seg_copy(m: &Map, to_seg: bool) {
    let Some(s) = segs().get_mut(&m.seg) else { return };
    if m.alias {
        // The memory is the segment's own; only a file behind it needs the bytes back.
        if to_seg && s.block != 0 {
            if let Backing::File(h) = &s.backing {
                if let Handle::File(f) = &mut *h.borrow_mut() {
                    let off = m.off as usize;
                    let n = f.data.len().saturating_sub(off).min(m.len as usize);
                    if n > 0 {
                        let src = unsafe { core::slice::from_raw_parts((s.block + m.off) as *const u8, n) };
                        f.data[off..off + n].copy_from_slice(src);
                        f.dirty = !f.hpath.is_empty();
                        spread(f, off, off + n);
                    }
                }
            }
        }
        return;
    }
    let region = unsafe { core::slice::from_raw_parts_mut(m.addr as *mut u8, m.len as usize) };
    let off = m.off as usize;
    let mut with = |data: &mut Vec<u8>, grow: bool| {
        if grow && data.len() < off + region.len() {
            data.resize(off + region.len(), 0);
        }
        let avail = data.len().saturating_sub(off).min(region.len());
        if to_seg {
            data[off..off + avail].copy_from_slice(&region[..avail]);
        } else {
            region[..avail].copy_from_slice(&data[off..off + avail]);
            region[avail..].fill(0);
        }
        avail
    };
    match &mut s.backing {
        Backing::Anon(d) => {
            with(d, true);
        }
        Backing::File(h) => {
            if let Handle::File(f) = &mut *h.borrow_mut() {
                // Bytes past the end of the file are not part of it.
                if to_seg {
                    if with(&mut f.data, false) > 0 {
                        f.dirty = !f.hpath.is_empty();
                    }
                } else {
                    let d = f.data.get(off..).unwrap_or(&[]);
                    let n = d.len().min(region.len());
                    region[..n].copy_from_slice(&d[..n]);
                    region[n..].fill(0);
                }
            }
        }
    }
}

fn sync_out(p: &Proc) {
    for m in &p.maps {
        seg_copy(m, true);
    }
}

fn sync_in(p: &Proc) {
    for m in &p.maps {
        seg_copy(m, false);
    }
}

fn seg_release(id: u64) {
    let ss = segs();
    if let Some(s) = ss.get_mut(&id) {
        s.refs = s.refs.saturating_sub(1);
        if s.refs == 0 && s.sysv.map(|(_, removed)| removed).unwrap_or(true) {
            ss.remove(&id);
        }
    }
}

/// Maps segment `seg` (from byte `off`) at `at` in the current process.
fn map_seg(at: u64, len: u64, seg: u64, off: u64) {
    let m = Map { addr: at, len, seg, off, alias: false };
    if let Some(s) = segs().get_mut(&seg) {
        s.refs += 1;
    }
    seg_copy(&m, false);
    proc().maps.push(m);
}

/// Ends the shared mappings of the current process inside [addr, addr+len).
fn unmap_shared(addr: u64, len: u64) {
    let p = proc();
    let end = addr + len;
    let mut keep = Vec::new();
    for m in core::mem::take(&mut p.maps) {
        let mend = m.addr + m.len;
        if mend <= addr || m.addr >= end {
            keep.push(m);
            continue;
        }
        seg_copy(&m, true);
        if m.alias {
            let me = proc().pid;
            if !tasks().iter().any(|q| q.pid != me && q.maps.iter().any(|x| x.alias && x.addr == m.addr && x.seg == m.seg)) {
                let s = m.addr.max(addr);
                usermode::unmap_alias(s, mend.min(end) - s);
            }
        }
        let mut pieces = 0;
        if m.addr < addr {
            keep.push(Map { len: addr - m.addr, ..m });
            pieces += 1;
        }
        if mend > end {
            keep.push(Map { addr: end, len: mend - end, off: m.off + (end - m.addr), ..m });
            pieces += 1;
        }
        if pieces == 0 {
            seg_release(m.seg);
        } else if pieces == 2 {
            if let Some(s) = segs().get_mut(&m.seg) {
                s.refs += 1;
            }
        }
    }
    p.maps = keep;
}

/// Ends every shared mapping of `p` (exec, exit); `running` if its memory is in the region.
fn drop_maps(p: &mut Proc, running: bool) {
    for m in core::mem::take(&mut p.maps) {
        if running || m.alias {
            seg_copy(&m, true);
        }
        // Processes share the address space: a fork child that execs or exits must not take
        // away the mapping its parent still uses.
        if m.alias && !tasks().iter().any(|q| q.pid != p.pid && q.maps.iter().any(|x| x.alias && x.addr == m.addr && x.seg == m.seg)) {
            usermode::unmap_alias(m.addr, m.len);
        }
        seg_release(m.seg);
    }
}

/// Shared mapping outside the region: every mapping of a segment shows the same memory
/// block, so writes through one are seen through the others at once (Chromium draws into
/// shared memory that another part of it reads). Files are matched by path, so two opens
/// of the same /dev/shm file share it too.
fn mmap_shared_alias(at: u64, len: u64, anon: bool, fd: i64, off: u64) -> i64 {
    if off & (PAGE - 1) != 0 {
        return -EINVAL;
    }
    let id = if anon {
        let id = new_id() as u64;
        segs().insert(id, Seg { backing: Backing::Anon(Vec::new()), refs: 0, sysv: None, block: 0, blen: 0, ino: 0 });
        id
    } else {
        let h = match proc().handle(fd as u64) {
            Ok(h) => h,
            Err(e) => return e,
        };
        let ino = match &*h.borrow() {
            Handle::File(f) => f.ino,
            _ => return -EACCES,
        };
        let existing = segs()
            .iter()
            .find(|(_, s)| match &s.backing {
                Backing::File(x) => Rc::ptr_eq(x, &h) || (ino != 0 && s.ino == ino),
                _ => false,
            })
            .map(|(&k, _)| k);
        match existing {
            Some(k) => k,
            None => {
                let id = new_id() as u64;
                segs().insert(id, Seg { backing: Backing::File(h), refs: 0, sysv: None, block: 0, blen: 0, ino });
                id
            }
        }
    };
    if !seg_block(id, off + len) {
        if segs().get(&id).map(|s| s.refs == 0).unwrap_or(false) {
            segs().remove(&id);
        }
        return -ENOMEM;
    }
    let block = segs().get(&id).map(|s| s.block).unwrap_or(0);
    if !usermode::map_alias(at, block + off, len) {
        return -ENOMEM;
    }
    if let Some(s) = segs().get_mut(&id) {
        s.refs += 1;
    }
    proc().maps.push(Map { addr: at, len, seg: id, off, alias: true });
    at as i64
}

/// Makes segment `id`'s memory block at least `need` bytes (filled from its file the first
/// time); a block that grows moves, and its mappings follow it.
fn seg_block(id: u64, need: u64) -> bool {
    let Some(s) = segs().get_mut(&id) else { return false };
    let flen = match &s.backing {
        Backing::File(h) => match h.try_borrow().as_deref() {
            Ok(Handle::File(f)) => f.data.len() as u64,
            _ => 0,
        },
        _ => 0,
    };
    let want = (need.max(flen) + PAGE - 1) & !(PAGE - 1);
    if s.block != 0 && s.blen >= want {
        return true;
    }
    // What is left free goes with what is asked: a page still fits when little is left.
    if (orbyt_kernel::memory::free_bytes() as u64) < want + (want * 4).clamp(48 << 20, 384 << 20) {
        return false;
    }
    let Ok(layout) = alloc::alloc::Layout::from_size_align(want as usize, 4096) else { return false };
    let nb = unsafe { alloc::alloc::alloc_zeroed(layout) } as u64;
    if nb == 0 {
        return false;
    }
    if s.block != 0 {
        if mm::on() {
            orbyt_kernel::space::crew::recall_all(); // nobody writes to it while it moves
        }
        unsafe { core::ptr::copy_nonoverlapping(s.block as *const u8, nb as *mut u8, s.blen as usize) };
    } else if let Backing::File(h) = &s.backing {
        if let Ok(Handle::File(f)) = h.try_borrow().as_deref() {
            unsafe { core::ptr::copy_nonoverlapping(f.data.as_ptr(), nb as *mut u8, f.data.len()) };
        }
    }
    let (old, olen) = (s.block, s.blen);
    s.block = nb;
    s.blen = want;
    if old != 0 && mm::on() {
        mm::segment_moved(id);
    }
    if old != 0 {
        for p in tasks().iter() {
            for m in p.maps.iter().filter(|m| m.alias && m.seg == id) {
                usermode::unmap_alias(m.addr, m.len);
                usermode::map_alias(m.addr, nb + m.off, m.len);
            }
        }
        unsafe { alloc::alloc::dealloc(old as *mut u8, alloc::alloc::Layout::from_size_align_unchecked(olen as usize, 4096)) };
    }
    true
}

/// The memory block of the segment behind an open file, if it is mapped shared.
pub(crate) fn shared_block(h: &Rc<RefCell<Handle>>) -> Option<&'static [u8]> {
    let ino = match &*h.borrow() {
        Handle::File(f) => f.ino,
        _ => return None,
    };
    segs().values().find_map(|s| match &s.backing {
        Backing::File(x) if s.block != 0 && (Rc::ptr_eq(x, h) || (ino != 0 && s.ino == ino)) => {
            Some(unsafe { core::slice::from_raw_parts(s.block as *const u8, s.blen as usize) })
        }
        _ => None,
    })
}

fn mmap_shared(at: u64, len: u64, anon: bool, fd: i64, off: u64) -> i64 {
    let backing = if anon {
        Backing::Anon(vec![0; len as usize])
    } else {
        let h = match proc().handle(fd as u64) {
            Ok(h) => h,
            Err(e) => return e,
        };
        let h = match cam::mapped(&h).map(Ok).unwrap_or_else(|| snd::mapped(&h, off)) {
            Ok(h) => h,
            Err(e) => return e,
        };
        if !matches!(&*h.borrow(), Handle::File(_)) {
            return -EACCES;
        }
        // One segment per open file description.
        let existing = segs().iter().find(|(_, s)| matches!(&s.backing, Backing::File(x) if Rc::ptr_eq(x, &h))).map(|(&k, _)| k);
        if let Some(k) = existing {
            map_seg(at, len, k, off);
            return at as i64;
        }
        Backing::File(h)
    };
    let id = new_id() as u64;
    segs().insert(id, Seg { backing, refs: 0, sysv: None, block: 0, blen: 0, ino: 0 });
    map_seg(at, len, id, if anon { 0 } else { off });
    at as i64
}

fn sys_msync(addr: u64, len: u64) -> i64 {
    if mm::on() {
        return mm::msync(addr, len);
    }
    let end = addr + len;
    for m in proc().maps.clone() {
        if m.addr < end && m.addr + m.len > addr {
            seg_copy(&m, true);
        }
    }
    0
}

fn sys_memfd_create(name: u64, flags: u64) -> i64 {
    // Unknown flags must fail, as on Linux: programs ask with wrong ones to find out what the
    // system supports. A page size (the top bits) only goes with MFD_HUGETLB.
    if flags as u32 & !(0x1F | if flags & 4 != 0 { 0x3F << 26 } else { 0 }) != 0 || flags & 0x18 == 0x18 {
        return -EINVAL;
    }
    let name = ucstr(name).unwrap_or_default();
    let fd = proc().add_fd(unnamed_file(&format!("/memfd:{}", name), Vec::new()), 0);
    with_cloexec(fd, flags & 1 != 0)
}

/// A file that exists only while it is open or mapped.
fn unnamed_file(lpath: &str, data: Vec<u8>) -> Handle {
    Handle::File(OpenFile {
        lpath: String::from(lpath),
        hpath: String::new(),
        data: data.into(),
        pos: 0,
        write: true,
        append: false,
        dirty: false,
        nonblock: false,
        ino: new_id() as u64,
    })
}

// ── SysV shared memory ──

fn sys_shmget(key: i32, size: u64, flags: u64) -> i64 {
    if key != 0 {
        if let Some((&id, _)) = segs().iter().find(|(_, s)| matches!(s.sysv, Some((k, false)) if k == key)) {
            if flags & 0x600 == 0x600 {
                return -EEXIST; // IPC_CREAT | IPC_EXCL
            }
            return id as i64;
        }
        if flags & 0x200 == 0 {
            return -ENOENT;
        }
    }
    if size == 0 || size > 256 << 20 {
        return -EINVAL;
    }
    let len = (size + PAGE - 1) & !(PAGE - 1);
    let id = new_id() as u64;
    segs().insert(id, Seg { backing: Backing::Anon(vec![0; len as usize]), refs: 0, sysv: Some((key, false)), block: 0, blen: 0, ino: 0 });
    id as i64
}

fn sys_shmat(id: u64, addr: u64, flags: u64) -> i64 {
    let len = match segs().get(&id) {
        Some(Seg { backing: Backing::Anon(d), sysv: Some(_), .. }) => d.len() as u64,
        _ => return -EINVAL,
    };
    let at = if addr != 0 {
        let a = if flags & 0x2000 != 0 { addr & !(PAGE - 1) } else { addr }; // SHM_RND
        if a & (PAGE - 1) != 0 || !region_ok(a, len) {
            return -EINVAL;
        }
        unmap_shared(a, len);
        a
    } else {
        match alloc_range(len) {
            Some(a) => a,
            None => return -ENOMEM,
        }
    };
    map_seg(at, len, id, 0);
    at as i64
}

fn sys_shmdt(addr: u64) -> i64 {
    let Some(m) = proc().maps.iter().find(|m| m.addr == addr && segs().get(&m.seg).map(|s| s.sysv.is_some()).unwrap_or(false)).copied() else {
        return -EINVAL;
    };
    unmap_shared(m.addr, m.len);
    0
}

fn sys_shmctl(id: u64, cmd: u64, buf: u64) -> i64 {
    let ss = segs();
    let Some(s) = ss.get_mut(&id) else { return -EINVAL };
    match cmd & 0xFF {
        0 => {
            // IPC_RMID: gone once nobody has it attached
            if let Some((k, _)) = s.sysv {
                s.sysv = Some((k, true));
            }
            if s.refs == 0 {
                ss.remove(&id);
            }
            0
        }
        1 => 0, // IPC_SET
        2 => {
            // IPC_STAT
            let size = match &s.backing {
                Backing::Anon(d) => d.len() as u64,
                Backing::File(_) => 0,
            };
            let mut b = [0u8; 112];
            b[0..4].copy_from_slice(&s.sysv.map(|x| x.0).unwrap_or(0).to_le_bytes());
            b[32..34].copy_from_slice(&0o600u16.to_le_bytes());
            b[48..56].copy_from_slice(&size.to_le_bytes());
            b[88..96].copy_from_slice(&(s.refs as u64).to_le_bytes());
            if put(buf, &b) {
                0
            } else {
                -EFAULT
            }
        }
        _ => -EINVAL,
    }
}

// ───────────────────────── epoll and eventfd ─────────────────────────

const EPOLLONESHOT: u32 = 1 << 30;

/// Readiness of a descriptor, as poll bits: IN 1, OUT 4, ERR 8, HUP 0x10.
fn ready_bits(h: &mut Handle) -> u32 {
    match h {
        Handle::Unix(s) => match &s.state {
            UState::Listening(l) => !l.borrow().backlog.is_empty() as u32,
            UState::Connected(e) => {
                let (rx, tx) = (e.rx.borrow(), e.tx.borrow());
                let mut r = 0;
                if !rx.q.is_empty() || rx.writer_closed {
                    r |= 1;
                }
                if rx.writer_closed {
                    r |= 0x10;
                }
                if tx.reader_closed {
                    r |= 8;
                } else if tx.bytes < UNIX_CAP {
                    r |= 4;
                }
                r
            }
            UState::Dgram(c) => (!c.borrow().q.is_empty() as u32) | 4,
            UState::Fresh => 4,
        },
        Handle::Inet(s) => {
            if s.local.is_some() {
                server_poll(s);
            }
            if let Some(l) = s.local.as_deref_mut() {
                ready_bits(l)
            } else if s.stype == 1 && connect_poll(s) {
                0
            } else if s.stype == 1 && s.tcp.is_none() && s.so_error != 0 {
                0x8 | 0x10 | 4
            } else if s.stype == 2 {
                dns_poll(s);
                (!s.dns.is_empty() as u32) | 4
            } else if s.tcp.is_some() {
                if s.rx.is_empty() {
                    tcp_pump(s);
                }
                let writable = s.tcp.as_ref().map(|t| t.can_send()).unwrap_or(false);
                (if !s.rx.is_empty() || s.eof { 1 } else { 0 }) | if s.eof { 0x10 } else if writable { 4 } else { 0 }
            } else {
                0
            }
        }
        Handle::Pipe(e) => {
            let pp = e.pipe.borrow();
            if e.write {
                if pp.readers == 0 {
                    0x8
                } else if pp.buf.len() + PIPE_PIECE <= PIPE_CAP {
                    4
                } else {
                    0
                }
            } else {
                let mut r = 0;
                if !pp.buf.is_empty() {
                    r |= 1;
                }
                if pp.writers == 0 {
                    r |= 0x10;
                }
                r
            }
        }
        Handle::EventFd(ev) => (if ev.count > 0 { 1 } else { 0 }) | if ev.count < u64::MAX - 1 { 4 } else { 0 },
        Handle::TimerFd(t) => t.ready(),
        Handle::SignalFd(s) => s.ready(),
        Handle::Inotify(_) | Handle::SndCtl => 0,
        Handle::Pcm(p) => p.0.borrow_mut().ready(),
        Handle::Cam(c) => c.ready(),
        Handle::Netlink(s) => netlink::ready(s),
        Handle::Epoll(set) => {
            if epoll_scan(set, 1, &mut false).is_empty() {
                0
            } else {
                1
            }
        }
        _ => 1 | 4,
    }
}

/// Ready entries of an epoll set: (events, data, descriptor).
fn epoll_scan(set: &EpollSet, max: usize, net: &mut bool) -> Vec<(u32, u64, i32)> {
    let mut out = Vec::new();
    let mut q = set.quick.borrow_mut();
    let now = unsafe { PIPES_CHANGED };
    let mut look = core::mem::take(&mut q.hot);
    if now - q.seen > 256 {
        look = set.items.keys().copied().collect();
    } else {
        for k in q.seen..now {
            if let Some(v) = q.pipes.get(&unsafe { LAST_PIPES[(k % 256) as usize] }) {
                look.extend_from_slice(v);
            }
        }
        look.extend_from_slice(&q.others);
        look.sort_unstable();
        look.dedup();
    }
    q.seen = now;
    for (n, &fd) in look.iter().enumerate() {
        if out.len() >= max {
            q.hot.extend_from_slice(&look[n..]);
            break;
        }
        let Some(w) = set.items.get(&fd) else { continue };
        if w.ev & 0x201F == 0 {
            continue; // disarmed (one-shot)
        }
        let Some(h) = w.h.upgrade() else { continue };
        let Ok(mut hb) = h.try_borrow_mut() else {
            q.hot.push(fd); // the set itself, or in use right now
            continue;
        };
        *net |= is_net(&hb);
        let bits = ready_bits(&mut hb) & ((w.ev & 0x201F) | 0x18);
        if bits != 0 {
            out.push((bits, w.data, fd));
            q.hot.push(fd);
        }
    }
    out
}

fn sys_epoll_create(flags: u64) -> i64 {
    if flags as u32 & !0x80000 != 0 {
        return -EINVAL;
    }
    let fd = proc().add_fd(Handle::Epoll(EpollSet::default()), 0);
    with_cloexec(fd, flags & 0x80000 != 0)
}

fn sys_epoll_ctl(epfd: u64, op: u64, fd: u64, event: u64) -> i64 {
    let p = proc();
    let eh = match p.handle(epfd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    if epfd == fd {
        return -EINVAL;
    }
    let h = match p.handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let (ev, data) = if op == 2 {
        (0, 0)
    } else {
        let Some(b) = uslice(event, 12) else { return -EFAULT };
        (u32::from_le_bytes(b[0..4].try_into().unwrap()), u64::from_le_bytes(b[4..12].try_into().unwrap()))
    };
    let mut eb = eh.borrow_mut();
    let Handle::Epoll(set) = &mut *eb else { return -EINVAL };
    let fd = fd as i32;
    match op {
        1 => {
            if set.items.get(&fd).is_some_and(|w| core::ptr::eq(w.h.as_ptr(), Rc::as_ptr(&h))) {
                return -EEXIST;
            }
            set.items.insert(fd, Watched { ev, data, h: Rc::downgrade(&h) });
            set.quick.get_mut().add(fd, &h);
        }
        2 => {
            if set.items.remove(&fd).is_none() {
                return -ENOENT;
            }
            set.quick.get_mut().remove(fd);
        }
        3 => match set.items.get_mut(&fd) {
            Some(x) => {
                (x.ev, x.data) = (ev, data);
                set.quick.get_mut().hot.push(fd);
            }
            None => return -ENOENT,
        },
        _ => return -EINVAL,
    }
    0
}

fn sys_epoll_wait(epfd: u64, events: u64, max: u64, timeout_ms: i64) -> i64 {
    if max == 0 || max > 4096 {
        return -EINVAL;
    }
    let eh = match proc().handle(epfd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut net = false;
    let ready = {
        let eb = eh.borrow();
        let Handle::Epoll(set) = &*eb else { return -EINVAL };
        epoll_scan(set, max as usize, &mut net)
    };
    if ready.is_empty() {
        return wait_or_timeout(timeout_ms, net);
    }
    clear_wait();
    let mut buf = Vec::with_capacity(ready.len() * 12);
    for (bits, data, _) in &ready {
        buf.extend_from_slice(&bits.to_le_bytes());
        buf.extend_from_slice(&data.to_le_bytes());
    }
    if !put(events, &buf) {
        return -EFAULT;
    }
    // One-shot entries stay registered but disarmed until EPOLL_CTL_MOD.
    if let Handle::Epoll(set) = &mut *eh.borrow_mut() {
        for (_, _, fd) in &ready {
            if let Some(x) = set.items.get_mut(fd) {
                if x.ev & EPOLLONESHOT != 0 {
                    x.ev &= !0x201F;
                }
            }
        }
    }
    ready.len() as i64
}

fn sys_eventfd(init: u64, flags: u64) -> i64 {
    if flags as u32 & !(1 | 0x800 | 0x80000) != 0 {
        return -EINVAL;
    }
    let fd = proc().add_fd(Handle::EventFd(EventFd { count: init, semaphore: flags & 1 != 0, nonblock: flags & 0x800 != 0 }), 0);
    with_cloexec(fd, flags & 0x80000 != 0)
}

fn eventfd_read(ev: &mut EventFd, dst: &mut [u8]) -> i64 {
    if dst.len() < 8 {
        return -EINVAL;
    }
    if ev.count == 0 {
        if ev.nonblock {
            return -EAGAIN;
        }
        return would_block(KEY_POLL, None);
    }
    let v = if ev.semaphore { 1 } else { ev.count };
    ev.count -= v;
    dst[..8].copy_from_slice(&v.to_le_bytes());
    push_wake(KEY_POLL);
    8
}

fn eventfd_write(ev: &mut EventFd, src: &[u8]) -> i64 {
    if src.len() < 8 {
        return -EINVAL;
    }
    let v = u64::from_le_bytes(src[..8].try_into().unwrap());
    if v == u64::MAX {
        return -EINVAL;
    }
    if ev.count.checked_add(v).map(|c| c >= u64::MAX - 1).unwrap_or(true) {
        if ev.nonblock {
            return -EAGAIN;
        }
        return would_block(KEY_POLL, None);
    }
    ev.count += v;
    push_wake(KEY_POLL);
    8
}

// ───────────────────────── Sockets ─────────────────────────
//
// AF_UNIX (stream, datagram, seqpacket): connections, listening sockets, `socketpair`,
// and descriptors passed with SCM_RIGHTS. AF_INET: TCP client connections through
// OrbytOS's own TCP stack, and DNS over UDP answered here with OrbytOS's resolver.

const ENOTSOCK: i64 = 88;
const EDESTADDRREQ: i64 = 89;
const EOPNOTSUPP: i64 = 95;
const EADDRINUSE: i64 = 98;
const ENETUNREACH: i64 = 101;
const ECONNRESET: i64 = 104;
const EISCONN: i64 = 106;
const ENOTCONN: i64 = 107;
const ECONNREFUSED: i64 = 111;
const EINPROGRESS: i64 = 115;
const EALREADY: i64 = 114;
const ESOCKTNOSUPPORT: i64 = 94;
const MSG_PEEK: u64 = 0x2;
const MSG_TRUNC: u64 = 0x20;
const MSG_CTRUNC: u64 = 0x8;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_NOSIGNAL: u64 = 0x4000;
const MSG_CMSG_CLOEXEC: u64 = 0x4000_0000;
/// Bytes a Unix connection holds before its writer waits.
const UNIX_CAP: usize = 4 << 20;

struct Msg {
    data: Vec<u8>,
    fds: Vec<Rc<RefCell<Handle>>>,
    from: Option<String>,
    /// Process that sent it (SCM_CREDENTIALS).
    pid: i32,
}

/// One direction of a Unix connection.
#[derive(Default)]
struct Chan {
    q: alloc::collections::VecDeque<Msg>,
    bytes: usize,
    writer_closed: bool,
    reader_closed: bool,
    /// Read by Soli's display server, which serves it as soon as data arrives.
    server: bool,
}

/// A connected Unix endpoint.
struct UnixEnd {
    rx: Rc<RefCell<Chan>>,
    tx: Rc<RefCell<Chan>>,
}

impl Drop for UnixEnd {
    fn drop(&mut self) {
        self.rx.borrow_mut().reader_closed = true;
        self.tx.borrow_mut().writer_closed = true;
        push_wake(KEY_POLL);
    }
}

struct Listener {
    backlog: alloc::collections::VecDeque<Rc<RefCell<Handle>>>,
}

enum UState {
    Fresh,
    Listening(Rc<RefCell<Listener>>),
    Connected(UnixEnd),
    /// A datagram socket that can receive (bound, or unconnected).
    Dgram(Rc<RefCell<Chan>>),
}

struct UnixSock {
    stype: u32,
    nonblock: bool,
    path: Option<String>,
    peer: Option<String>,
    state: UState,
    /// SO_PASSCRED: receives carry the sender's credentials.
    passcred: bool,
    /// SO_PEERCRED: the process that created the other end.
    peer_pid: i32,
}

impl Drop for UnixSock {
    fn drop(&mut self) {
        if let Some(p) = &self.path {
            match &self.state {
                UState::Listening(l) => {
                    let names = g!(UNIX_NAMES);
                    if names.get(p).map(|x| Rc::ptr_eq(x, l)).unwrap_or(false) {
                        names.remove(p);
                    }
                }
                UState::Dgram(c) => {
                    let names = g!(UNIX_DGRAM);
                    if names.get(p).map(|x| Rc::ptr_eq(x, c)).unwrap_or(false) {
                        names.remove(p);
                    }
                }
                _ => {}
            }
        }
    }
}

static mut UNIX_NAMES: BTreeMap<String, Rc<RefCell<Listener>>> = BTreeMap::new();
static mut UNIX_DGRAM: BTreeMap<String, Rc<RefCell<Chan>>> = BTreeMap::new();

struct InetSock {
    stype: u32,
    nonblock: bool,
    tcp: Option<alloc::boxed::Box<orbyt_kernel::net::tcp::TcpStream>>,
    rx: Vec<u8>,
    eof: bool,
    peer: Option<([u8; 4], u16)>,
    /// Address given to bind (zeros: any).
    local_ip: [u8; 4],
    local_port: u16,
    /// Made as AF_INET6: its addresses are written so. There is no IPv6 outside this machine.
    v6: bool,
    /// IPV6_V6ONLY: leaves the port's IPv4 side free for another socket.
    v6only: bool,
    /// SO_REUSEADDR or SO_REUSEPORT.
    reuse: bool,
    /// TCP inside this machine (127.0.0.1): the Unix socket that does the work, listening or
    /// connected.
    local: Option<alloc::boxed::Box<Handle>>,
    /// The same server for other computers, if the user lets them in (see [`open_door`]).
    outside: Option<orbyt_kernel::net::tcp::TcpListener>,
    /// UDP: what arrives from the network, and from programs of this machine.
    udp: Option<orbyt_kernel::net::proto::UdpPort>,
    near: Option<Near>,
    /// UDP: whom it wrote to. Only they can answer while the door is closed.
    met: Vec<[u8; 4]>,
    /// Datagrams waiting to be read (also DNS answers): (data, who sent it).
    dns: alloc::collections::VecDeque<(Vec<u8>, ([u8; 4], u16))>,
    /// A non-blocking connect under way on a kernel thread (see [`sys_connect`]).
    connecting: Option<ConnectSlot>,
    /// SO_ERROR: how the last non-blocking connect failed (a negative errno), 0 if not.
    so_error: i64,
    /// DNS questions being answered on a kernel thread: (reply slot, server).
    dns_pending: Vec<(DnsSlot, ([u8; 4], u16))>,
}

impl InetSock {
    fn new(stype: u32, nonblock: bool) -> InetSock {
        InetSock {
            stype,
            nonblock,
            tcp: None,
            rx: Vec::new(),
            eof: false,
            peer: None,
            local_ip: [0; 4],
            local_port: 0,
            v6: false,
            v6only: false,
            reuse: false,
            local: None,
            outside: None,
            udp: None,
            near: None,
            met: Vec::new(),
            dns: alloc::collections::VecDeque::new(),
            connecting: None,
            so_error: 0,
            dns_pending: Vec::new(),
        }
    }

    /// Gives the socket a free port if it has none.
    fn pick_port(&mut self) {
        while self.local_port == 0 {
            let p = 49152 + (new_id() as u16 & 0x3FFF);
            let taken = if self.stype == 2 { near_port(p).is_some() } else { g!(UNIX_NAMES).contains_key(&tcp_name(p)) };
            if !taken {
                self.local_port = p;
            }
        }
    }

    /// Name of its TCP server.
    fn name(&self) -> String {
        if self.v6only {
            format!("tcp6:{}", self.local_port)
        } else {
            tcp_name(self.local_port)
        }
    }

    fn addr(&self, ip: [u8; 4], port: u16) -> Vec<u8> {
        if self.v6 {
            sin6_bytes(ip, port)
        } else {
            sin_bytes(ip, port)
        }
    }

    /// UDP: takes its port, for this machine's programs and for the network.
    fn open_udp(&mut self) {
        self.pick_port();
        if self.near.is_none() {
            let q = Rc::new(RefCell::new(alloc::collections::VecDeque::new()));
            let all = g!(UDP_NEAR);
            all.retain(|_, w| w.strong_count() > 0);
            all.insert(self.local_port, Rc::downgrade(&q));
            self.near = Some(q);
        }
        if self.udp.is_none() && self.local_ip[0] != 127 && !orbyt_kernel::net::proto::udp_port_open(self.local_port) {
            self.udp = Some(orbyt_kernel::net::proto::UdpPort::open(self.local_port));
        }
    }
}

/// Datagrams on their way between programs of this machine: (data, who sent it).
type Near = Rc<RefCell<alloc::collections::VecDeque<(Vec<u8>, ([u8; 4], u16))>>>;
static mut UDP_NEAR: BTreeMap<u16, alloc::rc::Weak<RefCell<alloc::collections::VecDeque<(Vec<u8>, ([u8; 4], u16))>>>> = BTreeMap::new();
/// Datagrams a socket keeps unread; the rest are lost, as on any network.
const UDP_QUEUE: usize = 1024;

/// The UDP socket of this machine at `port`.
fn near_port(port: u16) -> Option<Near> {
    g!(UDP_NEAR).get(&port).and_then(|w| w.upgrade())
}

/// Whether other computers of the network can connect to the servers of Linux and Windows
/// programs (NetKit).
fn open_door() -> bool {
    kits::allowed(kits::Kit::Net)
}

/// A TCP server: brings in who has connected from other computers, if they may.
fn server_poll(s: &mut InetSock) {
    let Some(Handle::Unix(u)) = s.local.as_deref() else { return };
    let UState::Listening(l) = &u.state else { return };
    if !open_door() || s.local_ip[0] == 127 {
        s.outside = None;
        return;
    }
    if s.outside.is_none() {
        s.outside = orbyt_kernel::net::tcp::TcpListener::open(s.local_port);
    }
    let Some(o) = &mut s.outside else { return };
    for t in with_irqs(|| o.poll()) {
        let mut c = InetSock::new(1, false);
        c.v6 = s.v6;
        c.local_ip = orbyt_kernel::net::proto::guest_ip();
        c.local_port = s.local_port;
        c.peer = Some(t.peer());
        c.tcp = Some(alloc::boxed::Box::new(t));
        l.borrow_mut().backlog.push_back(Rc::new(RefCell::new(Handle::Inet(c))));
    }
}

/// Name of a TCP server among the Unix ones (theirs start with `/` or `@`).
fn tcp_name(port: u16) -> String {
    format!("tcp:{}", port)
}

/// Is this address the machine itself?
fn is_here(ip: [u8; 4]) -> bool {
    ip[0] == 127 || ip == [0; 4] || ip == orbyt_kernel::net::proto::guest_ip()
}

/// Two connected ends of a stream.
fn unix_ends() -> (UnixEnd, UnixEnd) {
    let (a, b) = (Rc::new(RefCell::new(Chan::default())), Rc::new(RefCell::new(Chan::default())));
    (UnixEnd { rx: a.clone(), tx: b.clone() }, UnixEnd { rx: b, tx: a })
}

type DnsSlot = alloc::sync::Arc<orbyt_kernel::memory::SpinLock<Option<Vec<u8>>>>;

impl Drop for InetSock {
    /// A connection closed with data still queued: a kernel thread sends the rest and
    /// closes it (the program does not wait, as on Linux).
    fn drop(&mut self) {
        if let Some(t) = self.tcp.take() {
            if t.send_pending() > 0 {
                let _ = orbyt_kernel::thread::spawn("soli-cerrar", move || {
                    let mut t = t;
                    t.flush(10_000);
                    t.close();
                });
            }
        }
    }
}

/// Moves DNS replies that are ready into the socket's queue.
fn dns_poll(s: &mut InetSock) {
    let from_peer = |peer: Option<([u8; 4], u16)>, from| peer.is_none_or(|p| p == from);
    if let Some(q) = &s.near {
        while let Some((d, from)) = q.borrow_mut().pop_front() {
            if from_peer(s.peer, from) {
                s.dns.push_back((d, from));
            }
        }
    }
    if let Some(u) = &s.udp {
        let mut b = [0u8; 2048];
        for _ in 0..64 {
            let Some((ip, proto, ihl, len)) = with_irqs(|| u.poll(&mut b)) else { break };
            let o = 14 + ihl;
            if proto != 17 || len < ihl + 8 || u16::from_be_bytes([b[o + 2], b[o + 3]]) != s.local_port {
                continue;
            }
            let from = (ip, u16::from_be_bytes([b[o], b[o + 1]]));
            let known = s.met.iter().any(|m| *m == ip || m[3] == 255);
            if from_peer(s.peer, from) && (known || open_door()) && s.dns.len() < UDP_QUEUE {
                s.dns.push_back((b[o + 8..14 + len].to_vec(), from));
            }
        }
    }
    let mut i = 0;
    while i < s.dns_pending.len() {
        let done = s.dns_pending[i].0.lock().take();
        match done {
            Some(r) => {
                let (_, from) = s.dns_pending.remove(i);
                s.dns.push_back((r, from));
            }
            None => i += 1,
        }
    }
}

/// Where a connect running on another thread leaves its outcome.
type ConnectSlot = alloc::sync::Arc<orbyt_kernel::memory::SpinLock<Option<Result<orbyt_kernel::net::tcp::TcpStream, &'static str>>>>;

/// Takes the outcome of a non-blocking connect if it is there. True while it still runs.
fn connect_poll(s: &mut InetSock) -> bool {
    let Some(slot) = &s.connecting else { return false };
    let done = slot.lock().take();
    match done {
        None => true,
        Some(Ok(t)) => {
            s.tcp = Some(alloc::boxed::Box::new(t));
            s.connecting = None;
            false
        }
        Some(Err(e)) => {
            if let Some((ip, port)) = s.peer {
                orbyt_kernel::serial_println!("[SOLI] connect {}:{}: {}", orbyt_kernel::net::proto::format_ip(ip), port, e);
            }
            s.so_error = dns_err(e);
            s.connecting = None;
            false
        }
    }
}

/// Runs network code with the timer running (inside a system call interrupts are off).
fn with_irqs<T>(f: impl FnOnce() -> T) -> T {
    unsafe { orbyt_kernel::io::sti() };
    let r = f();
    unsafe { orbyt_kernel::io::cli() };
    r
}

fn new_unix(stype: u32, nonblock: bool) -> UnixSock {
    UnixSock {
        stype,
        nonblock,
        path: None,
        peer: None,
        state: UState::Fresh,
        passcred: false,
        peer_pid: proc().pid as i32,
    }
}

fn sys_socket(domain: u64, ty: u64, proto: u64) -> i64 {
    let stype = (ty & 0xF) as u32;
    let nonblock = ty & 0x800 != 0;
    let h = match domain {
        1 => {
            if !matches!(stype, 1 | 2 | 5) {
                return -ESOCKTNOSUPPORT;
            }
            let mut s = new_unix(stype, nonblock);
            if stype == 2 {
                s.state = UState::Dgram(Rc::new(RefCell::new(Chan::default())));
            }
            Handle::Unix(s)
        }
        2 => {
            if !matches!(stype, 1 | 2) {
                return -ESOCKTNOSUPPORT;
            }
            Handle::Inet(InetSock::new(stype, nonblock))
        }
        // AF_INET6: this machine's own addresses, and IPv4's written the long way.
        10 => {
            if !matches!(stype, 1 | 2) {
                return -ESOCKTNOSUPPORT;
            }
            let mut s = InetSock::new(stype, nonblock);
            s.v6 = true;
            Handle::Inet(s)
        }
        // AF_NETLINK, NETLINK_ROUTE: interfaces and addresses (see [`netlink`]).
        16 if proto == 0 => Handle::Netlink(netlink::new(nonblock)),
        16 => return -93, // EPROTONOSUPPORT: other netlink families (uevents, audit…)
        _ => return -EAFNOSUPPORT,
    };
    let fd = proc().add_fd(h, 0);
    with_cloexec(fd, ty & 0x80000 != 0)
}

fn sys_socketpair(domain: u64, ty: u64, _proto: u64, sv: u64) -> i64 {
    if domain != 1 {
        return -EOPNOTSUPP;
    }
    let stype = (ty & 0xF) as u32;
    if !matches!(stype, 1 | 2 | 5) {
        return -ESOCKTNOSUPPORT;
    }
    let nb = ty & 0x800 != 0;
    let (a, b) = (Rc::new(RefCell::new(Chan::default())), Rc::new(RefCell::new(Chan::default())));
    let mut s1 = new_unix(stype, nb);
    s1.state = UState::Connected(UnixEnd { rx: a.clone(), tx: b.clone() });
    let mut s2 = new_unix(stype, nb);
    s2.state = UState::Connected(UnixEnd { rx: b, tx: a });
    let p = proc();
    let f1 = p.add_fd(Handle::Unix(s1), 0);
    if f1 < 0 {
        return f1;
    }
    let f2 = p.add_fd(Handle::Unix(s2), 0);
    if f2 < 0 {
        sys_close(f1 as u64);
        return f2;
    }
    with_cloexec(f1, ty & 0x80000 != 0);
    with_cloexec(f2, ty & 0x80000 != 0);
    let mut b = [0u8; 8];
    b[..4].copy_from_slice(&(f1 as i32).to_le_bytes());
    b[4..].copy_from_slice(&(f2 as i32).to_le_bytes());
    if put(sv, &b) {
        0
    } else {
        -EFAULT
    }
}

fn sock(fd: u64) -> Result<Rc<RefCell<Handle>>, i64> {
    let h = proc().handle(fd)?;
    let is = matches!(&*h.borrow(), Handle::Unix(_) | Handle::Inet(_) | Handle::Netlink(_));
    if is {
        Ok(h)
    } else {
        Err(-ENOTSOCK)
    }
}

/// A Unix socket address → its key ("@name" for the abstract namespace).
fn read_sun(addr: u64, len: u64) -> Result<String, i64> {
    if len < 3 || len > 110 {
        return Err(-EINVAL);
    }
    let Some(b) = uslice(addr, len) else { return Err(-EFAULT) };
    if u16::from_le_bytes([b[0], b[1]]) != 1 {
        return Err(-EAFNOSUPPORT);
    }
    let path = &b[2..];
    if path[0] == 0 {
        return Ok(format!("@{}", String::from_utf8_lossy(&path[1..])));
    }
    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    let s = String::from_utf8_lossy(&path[..end]).to_string();
    Ok(normalize(&proc().cwd, &s))
}

fn sun_bytes(path: Option<&str>) -> Vec<u8> {
    let mut b = vec![1u8, 0];
    match path {
        Some(p) if p.starts_with('@') => {
            b.push(0);
            b.extend_from_slice(&p.as_bytes()[1..]);
        }
        Some(p) => {
            b.extend_from_slice(p.as_bytes());
            b.push(0);
        }
        None => {}
    }
    b
}

fn read_sin(addr: u64, len: u64) -> Result<([u8; 4], u16), i64> {
    if len < 8 {
        return Err(-EINVAL);
    }
    let Some(b) = uslice(addr, 8) else { return Err(-EFAULT) };
    match u16::from_le_bytes([b[0], b[1]]) {
        2 => Ok(([b[4], b[5], b[6], b[7]], u16::from_be_bytes([b[2], b[3]]))),
        10 => {
            let Some(b) = uslice(addr, 24.min(len)) else { return Err(-EFAULT) };
            if b.len() < 24 {
                return Err(-EINVAL);
            }
            let port = u16::from_be_bytes([b[2], b[3]]);
            let a = &b[8..24];
            if a[..10] == [0; 10] && a[10..12] == [0xFF, 0xFF] {
                Ok(([a[12], a[13], a[14], a[15]], port))
            } else if a[..15] == [0; 15] && a[15] < 2 {
                Ok((if a[15] == 1 { [127, 0, 0, 1] } else { [0; 4] }, port))
            } else {
                Err(-ENETUNREACH)
            }
        }
        _ => Err(-EAFNOSUPPORT),
    }
}

/// An IPv4 address as an AF_INET6 socket sees it.
fn sin6_bytes(ip: [u8; 4], port: u16) -> Vec<u8> {
    let mut b = vec![0u8; 28];
    b[0] = 10;
    b[2..4].copy_from_slice(&port.to_be_bytes());
    if ip == [127, 0, 0, 1] {
        b[23] = 1;
    } else if ip != [0; 4] {
        b[18..20].copy_from_slice(&[0xFF; 2]);
        b[20..24].copy_from_slice(&ip);
    }
    b
}

fn sin_bytes(ip: [u8; 4], port: u16) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[0] = 2;
    b[2..4].copy_from_slice(&port.to_be_bytes());
    b[4..8].copy_from_slice(&ip);
    b
}

/// Writes a socket address to (addr, *lenp) as Linux does (truncating).
fn put_addr(addr: u64, lenp: u64, bytes: &[u8]) -> bool {
    if addr == 0 || lenp == 0 {
        return true;
    }
    let Some(cap) = uslice(lenp, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize) else { return false };
    let n = cap.min(bytes.len());
    put(addr, &bytes[..n]) && put(lenp, &(bytes.len() as u32).to_le_bytes())
}

/// What a bound socket's file holds: `stat` tells it is a socket by it.
const SOCKET_FILE: &[u8] = b"\x7fSOLI-SOCKET\n";

fn sys_bind(fd: u64, addr: u64, len: u64) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut hb = h.borrow_mut();
    match &mut *hb {
        Handle::Unix(s) => {
            if s.path.is_some() {
                return -EINVAL;
            }
            let key = match read_sun(addr, len) {
                Ok(k) => k,
                Err(e) => return e,
            };
            if g!(UNIX_NAMES).contains_key(&key) || g!(UNIX_DGRAM).contains_key(&key) {
                return -EADDRINUSE;
            }
            if !key.starts_with('@') {
                let p = proc();
                if p.kind(&key).is_some() {
                    return -EADDRINUSE;
                }
                if fs::write_file(&host_path(&key), SOCKET_FILE).is_err() {
                    return -EACCES;
                }
            }
            if let UState::Dgram(c) = &s.state {
                g!(UNIX_DGRAM).insert(key.clone(), c.clone());
            }
            s.path = Some(key);
            0
        }
        Handle::Inet(s) => {
            let (ip, port) = match read_sin(addr, len) {
                Ok(v) => v,
                Err(e) => return e,
            };
            if s.stype == 1 {
                if !is_here(ip) {
                    return -99; // EADDRNOTAVAIL
                }
                s.local_port = port;
                if port != 0 && g!(UNIX_NAMES).contains_key(&s.name()) {
                    s.local_port = 0;
                    return -EADDRINUSE;
                }
            } else if port != 0 && !s.reuse && near_port(port).is_some() {
                return -EADDRINUSE;
            }
            s.local_ip = ip;
            s.local_port = port;
            s.pick_port();
            if s.stype == 2 {
                s.open_udp();
            }
            0
        }
        Handle::Netlink(_) => 0,
        _ => -ENOTSOCK,
    }
}

fn sys_listen(fd: u64) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut hb = h.borrow_mut();
    if let Handle::Inet(s) = &mut *hb {
        if s.stype != 1 {
            return -EOPNOTSUPP;
        }
        if s.tcp.is_some() || s.connecting.is_some() {
            return -EINVAL;
        }
        if s.local.is_some() {
            return 0; // a new backlog length
        }
        s.pick_port();
        let key = s.name();
        if g!(UNIX_NAMES).contains_key(&key) {
            return -EADDRINUSE;
        }
        let l = Rc::new(RefCell::new(Listener { backlog: alloc::collections::VecDeque::new() }));
        g!(UNIX_NAMES).insert(key.clone(), l.clone());
        let mut u = new_unix(1, false);
        u.path = Some(key);
        u.state = UState::Listening(l);
        s.local = Some(alloc::boxed::Box::new(Handle::Unix(u)));
        return 0;
    }
    let Handle::Unix(s) = &mut *hb else { return -EOPNOTSUPP };
    if s.stype == 2 {
        return -EOPNOTSUPP;
    }
    if let UState::Listening(_) = s.state {
        return 0;
    }
    if !matches!(s.state, UState::Fresh) {
        return -EINVAL;
    }
    let key = match &s.path {
        Some(k) => k.clone(),
        None => {
            let k = format!("@soli-{:05}", new_id());
            s.path = Some(k.clone());
            k
        }
    };
    let l = Rc::new(RefCell::new(Listener { backlog: alloc::collections::VecDeque::new() }));
    g!(UNIX_NAMES).insert(key, l.clone());
    s.state = UState::Listening(l);
    0
}

fn sys_accept(fd: u64, addr: u64, lenp: u64, flags: u64) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut net = false;
    if let Handle::Inet(s) = &mut *h.borrow_mut() {
        server_poll(s);
        net = s.outside.is_some();
    }
    let (conn, nonblock) = {
        let hb = h.borrow();
        let (state, nonblock) = match &*hb {
            Handle::Unix(s) => (&s.state, s.nonblock),
            Handle::Inet(s) => match s.local.as_deref() {
                Some(Handle::Unix(u)) => (&u.state, s.nonblock),
                _ => return -EINVAL,
            },
            _ => return -EOPNOTSUPP,
        };
        let UState::Listening(l) = state else { return -EINVAL };
        let c = l.borrow_mut().backlog.pop_front();
        (c, nonblock)
    };
    let Some(conn) = conn else {
        if nonblock {
            return -EAGAIN;
        }
        return would_block(KEY_POLL, net.then(|| timer::uptime_ms() + 5));
    };
    let from = match &mut *conn.borrow_mut() {
        Handle::Unix(s) => {
            s.nonblock = flags & 0x800 != 0;
            sun_bytes(s.peer.as_deref())
        }
        Handle::Inet(s) => {
            s.nonblock = flags & 0x800 != 0;
            s.peer.map(|(ip, port)| s.addr(ip, port)).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    if !put_addr(addr, lenp, &from) {
        return -EFAULT;
    }
    let p = proc();
    let nfd = p.put_fd(conn, 0);
    with_cloexec(nfd, flags & 0x80000 != 0)
}

fn dns_err(e: &str) -> i64 {
    if e.contains("RST") || e.contains("rechaz") {
        -ECONNREFUSED
    } else if e.contains("tiempo") {
        -ETIMEDOUT
    } else {
        -ENETUNREACH
    }
}

fn sys_connect(fd: u64, addr: u64, len: u64) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut hb = h.borrow_mut();
    match &mut *hb {
        Handle::Unix(s) => {
            let key = match read_sun(addr, len) {
                Ok(k) => k,
                Err(e) => return e,
            };
            if s.stype == 2 {
                s.peer = Some(key);
                return 0;
            }
            if matches!(s.state, UState::Connected(_)) {
                return -EISCONN;
            }
            if key == wl::SOCKET && s.stype == 1 {
                return wl::connect(s);
            }
            if key == dbus::SOCKET && s.stype == 1 {
                return dbus::connect(s);
            }
            if !key.starts_with('@') && proc().kind(&key).is_none() {
                return -ENOENT;
            }
            let Some(l) = g!(UNIX_NAMES).get(&key).cloned() else { return -ECONNREFUSED };
            let (mine, theirs) = unix_ends();
            let mut server = new_unix(s.stype, false);
            server.path = Some(key.clone());
            server.peer = s.path.clone();
            server.state = UState::Connected(theirs);
            l.borrow_mut().backlog.push_back(Rc::new(RefCell::new(Handle::Unix(server))));
            s.state = UState::Connected(mine);
            s.peer = Some(key);
            push_wake(KEY_POLL);
            0
        }
        Handle::Inet(s) => {
            let (ip, port) = match read_sin(addr, len) {
                Ok(v) => v,
                Err(e) => return e,
            };
            if s.tcp.is_some() || s.local.is_some() {
                return -EISCONN;
            }
            if s.stype == 2 {
                s.peer = (port != 0).then_some((ip, port)); // AF_UNSPEC or port 0: any again
                s.pick_port();
                return 0;
            }
            s.peer = Some((ip, port));
            if s.connecting.is_some() {
                if connect_poll(s) {
                    return -EALREADY;
                }
                if s.tcp.is_some() {
                    return -EISCONN;
                }
                return core::mem::replace(&mut s.so_error, 0);
            }
            if is_here(ip) {
                // A server of this machine, or none.
                let v6 = s.v6 && g!(UNIX_NAMES).contains_key(&format!("tcp6:{}", port));
                let name = if v6 { format!("tcp6:{}", port) } else { tcp_name(port) };
                let Some(l) = g!(UNIX_NAMES).get(&name).cloned() else { return -ECONNREFUSED };
                let ip = if ip == [0; 4] { [127, 0, 0, 1] } else { ip };
                s.pick_port();
                s.local_ip = ip;
                s.peer = Some((ip, port));
                let (mine, theirs) = unix_ends();
                let end = |e: UnixEnd| {
                    let mut u = new_unix(1, false);
                    u.state = UState::Connected(e);
                    Some(alloc::boxed::Box::new(Handle::Unix(u)))
                };
                let mut server = InetSock::new(1, false);
                server.v6 = s.v6;
                server.local_ip = ip;
                server.local_port = port;
                server.peer = Some((ip, s.local_port));
                server.local = end(theirs);
                s.local = end(mine);
                l.borrow_mut().backlog.push_back(Rc::new(RefCell::new(Handle::Inet(server))));
                push_wake(KEY_POLL);
                return 0;
            }
            if s.nonblock {
                // Like Linux: the handshake goes on in the background (a kernel thread
                // here), and the program is told when the socket turns writable. Waiting
                // for it would stop every thread of the program for a round trip.
                let slot: ConnectSlot = alloc::sync::Arc::new(orbyt_kernel::memory::SpinLock::new(None));
                let out = slot.clone();
                let spawned = orbyt_kernel::thread::spawn("soli-conectar", move || {
                    let r = orbyt_kernel::net::tcp::TcpStream::connect(ip, port, 15_000);
                    *out.lock() = Some(r);
                });
                if spawned.is_ok() {
                    s.connecting = Some(slot);
                    s.so_error = 0;
                    return -EINPROGRESS;
                }
            }
            match with_irqs(|| orbyt_kernel::net::tcp::TcpStream::connect(ip, port, 15_000)) {
                Ok(t) => {
                    s.tcp = Some(alloc::boxed::Box::new(t));
                    0
                }
                Err(e) => {
                    orbyt_kernel::serial_println!("[SOLI] connect {}:{}: {}", orbyt_kernel::net::proto::format_ip(ip), port, e);
                    dns_err(e)
                }
            }
        }
        Handle::Netlink(_) => 0, // connect to the kernel (port 0)
        _ => -ENOTSOCK,
    }
}

/// An answer to a DNS query, from OrbytOS's resolver (A records; other types get none).
/// A DNS question: (name, type, end of the question section).
fn dns_parse(q: &[u8]) -> Option<(String, u16, usize)> {
    if q.len() < 17 {
        return None;
    }
    let mut i = 12;
    let mut name = String::new();
    while i < q.len() && q[i] != 0 {
        let l = q[i] as usize;
        if l & 0xC0 != 0 || i + 1 + l > q.len() {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(&q[i + 1..i + 1 + l]));
        i += 1 + l;
    }
    if i + 5 > q.len() {
        return None;
    }
    Some((name, u16::from_be_bytes([q[i + 1], q[i + 2]]), i + 5))
}

/// The reply to question `q`: the address, or "no such name" (rcode 3).
fn dns_build(q: &[u8], qend: usize, rcode: u8, ip: Option<[u8; 4]>) -> Vec<u8> {
    let mut r = Vec::new();
    r.extend_from_slice(&q[0..2]);
    r.extend_from_slice(&[0x81 | (q[2] & 1), 0x80 | rcode]);
    r.extend_from_slice(&[0, 1, 0, ip.is_some() as u8, 0, 0, 0, 0]);
    r.extend_from_slice(&q[12..qend]);
    if let Some(ip) = ip {
        r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        r.extend_from_slice(&ip);
    }
    r
}

/// Answers a DNS question without stopping the program: A questions are resolved on a
/// kernel thread (a lookup can take seconds), the rest answered at once with no records.
fn dns_ask(s: &mut InetSock, q: &[u8], to: ([u8; 4], u16)) {
    let Some((name, qtype, qend)) = dns_parse(q) else { return };
    // This computer's own name: no server knows it, and waiting for them took Wine 4.5 s
    // each time it began.
    let low = name.to_ascii_lowercase();
    let own = low == "localhost" || low.split('.').next() == Some("orbytos");
    let lan = orbyt_kernel::net::proto::guest_ip();
    let me = if low == "localhost" || lan == [0; 4] { [127, 0, 0, 1] } else { lan };
    if qtype != 1 || own {
        s.dns.push_back((dns_build(q, qend, 0, (own && qtype == 1).then_some(me)), to));
        push_wake(KEY_POLL);
        return;
    }
    let slot: DnsSlot = alloc::sync::Arc::new(orbyt_kernel::memory::SpinLock::new(None));
    let out = slot.clone();
    let q2 = q.to_vec();
    let spawned = orbyt_kernel::thread::spawn("soli-dns", move || {
        let (rcode, ip) = match orbyt_kernel::net::proto::dns_resolve(&name) {
            Ok(ip) => (0u8, Some(ip)),
            Err(_) => (3, None),
        };
        *out.lock() = Some(dns_build(&q2, qend, rcode, ip));
    });
    if spawned.is_ok() {
        s.dns_pending.push((slot, to));
    } else if let Some(r) = dns_answer(q) {
        s.dns.push_back((r, to));
        push_wake(KEY_POLL);
    }
}

fn dns_answer(q: &[u8]) -> Option<Vec<u8>> {
    if q.len() < 17 {
        return None;
    }
    let mut i = 12;
    let mut name = String::new();
    while i < q.len() && q[i] != 0 {
        let l = q[i] as usize;
        if l & 0xC0 != 0 || i + 1 + l > q.len() {
            return None;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(&q[i + 1..i + 1 + l]));
        i += 1 + l;
    }
    let qend = i + 5;
    if qend > q.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([q[i + 1], q[i + 2]]);
    let (rcode, ip) = if qtype == 1 {
        match with_irqs(|| orbyt_kernel::net::proto::dns_resolve(&name)) {
            Ok(ip) => (0u8, Some(ip)),
            Err(_) => (3, None),
        }
    } else {
        (0, None)
    };
    let mut r = Vec::new();
    r.extend_from_slice(&q[0..2]);
    r.extend_from_slice(&[0x81 | (q[2] & 1), 0x80 | rcode]);
    r.extend_from_slice(&[0, 1, 0, ip.is_some() as u8, 0, 0, 0, 0]);
    r.extend_from_slice(&q[12..qend]);
    if let Some(ip) = ip {
        r.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
        r.extend_from_slice(&ip);
    }
    Some(r)
}

/// Sends on a socket. `dest` is the address given to sendto/sendmsg, if any.
fn sock_send(h: &mut Handle, data: &[u8], fds: Vec<Rc<RefCell<Handle>>>, dest: Option<(u64, u64)>, flags: u64) -> i64 {
    match h {
        Handle::Unix(s) => {
            let nonblock = s.nonblock || flags & MSG_DONTWAIT != 0;
            let chan = match (&s.state, dest, &s.peer) {
                (UState::Connected(e), _, _) => e.tx.clone(),
                (_, Some((a, l)), _) if s.stype == 2 => {
                    let key = match read_sun(a, l) {
                        Ok(k) => k,
                        Err(e) => return e,
                    };
                    match g!(UNIX_DGRAM).get(&key) {
                        Some(c) => c.clone(),
                        None => return -ECONNREFUSED,
                    }
                }
                (_, None, Some(peer)) if s.stype == 2 => match g!(UNIX_DGRAM).get(peer) {
                    Some(c) => c.clone(),
                    None => return -ECONNREFUSED,
                },
                _ => return if s.stype == 2 { -EDESTADDRREQ } else { -ENOTCONN },
            };
            let mut cb = chan.borrow_mut();
            let c = &mut *cb;
            if c.reader_closed {
                if flags & MSG_NOSIGNAL == 0 {
                    let me = proc();
                    if me.actionable(SIGPIPE) {
                        me.pending |= bit(SIGPIPE);
                        moved();
                    }
                }
                return -EPIPE;
            }
            if c.bytes > 0 && c.bytes + data.len() > UNIX_CAP {
                if nonblock {
                    return -EAGAIN;
                }
                return would_block(KEY_POLL, None);
            }
            c.bytes += data.len();
            c.q.push_back(Msg { data: data.to_vec(), fds, from: s.path.clone(), pid: proc().pid as i32 });
            let to_display = c.server;
            drop(cb);
            if to_display {
                wl::dispatch();
                dbus::tick();
            }
            push_wake(KEY_POLL);
            data.len() as i64
        }
        Handle::Inet(s) => {
            if let Some(l) = s.local.as_deref_mut() {
                return sock_send(l, data, Vec::new(), None, flags | if s.nonblock { MSG_DONTWAIT } else { 0 });
            }
            if s.stype == 2 {
                let to = match dest {
                    Some((a, l)) => match read_sin(a, l) {
                        Ok(v) => v,
                        Err(e) => return e,
                    },
                    None => match s.peer {
                        Some(v) => v,
                        None => return -EDESTADDRREQ,
                    },
                };
                let here = is_here(to.0);
                let near = if here { near_port(to.1) } else { None };
                if to.1 == 53 && near.is_none() {
                    dns_ask(s, data, to);
                    return data.len() as i64;
                }
                s.open_udp();
                let port = s.local_port;
                if here {
                    if let Some(q) = near {
                        let mut q = q.borrow_mut();
                        if q.len() < UDP_QUEUE {
                            q.push_back((data.to_vec(), (if to.0 == [0; 4] { [127, 0, 0, 1] } else { to.0 }, port)));
                        }
                        push_wake(KEY_POLL);
                    }
                    return data.len() as i64;
                }
                if data.len() > 1472 {
                    return -90; // EMSGSIZE: no pieces
                }
                if !s.met.contains(&to.0) {
                    if s.met.len() >= 256 {
                        s.met.remove(0);
                    }
                    s.met.push(to.0);
                }
                let ok = with_irqs(|| orbyt_kernel::net::proto::send_udp(to.0, port, to.1, data));
                return if ok { data.len() as i64 } else { -ENETUNREACH };
            }
            if connect_poll(s) {
                return -EAGAIN;
            }
            let Some(t) = s.tcp.as_mut() else { return -ENOTCONN };
            if s.eof && t.is_closed() {
                return -EPIPE;
            }
            // Queued: the kernel sends it with a window, as acknowledgements come back.
            // Waiting for each one here stopped every thread of the program for a round trip.
            let nonblock = s.nonblock || flags & MSG_DONTWAIT != 0;
            match with_irqs(|| t.send_queued(data)) {
                Ok(0) if nonblock => -EAGAIN,
                Ok(0) => would_block(KEY_POLL, Some(timer::uptime_ms() + 5)),
                Ok(n) => n as i64,
                Err(e) => {
                    orbyt_kernel::serial_println!("[SOLI] send: {}", e);
                    -ECONNRESET
                }
            }
        }
        Handle::Netlink(s) => netlink::send(s, data),
        _ => -ENOTSOCK,
    }
}

/// What a receive got.
struct Got {
    data: Vec<u8>,
    fds: Vec<Rc<RefCell<Handle>>>,
    from: Vec<u8>,
    truncated: bool,
    /// The sender's pid, when the socket asked for credentials.
    cred: Option<i32>,
}

/// Fetches whatever TCP data arrived, without waiting.
fn tcp_pump(s: &mut InetSock) {
    if let Some(t) = s.tcp.as_mut() {
        if !s.eof && s.rx.len() < 1 << 20 {
            // Only what already arrived: waiting here (even 2 ms) made every poll/epoll
            // over network sockets slow, and the whole program waits with it.
            let rx = &mut s.rx;
            let _ = with_irqs(|| t.recv_available(rx, 4 << 20));
            if t.is_closed() {
                s.eof = true;
            }
        }
    }
}

fn sock_recv(h: &mut Handle, max: usize, flags: u64) -> Result<Got, i64> {
    let peek = flags & MSG_PEEK != 0;
    match h {
        Handle::Unix(s) => {
            let nonblock = s.nonblock || flags & MSG_DONTWAIT != 0;
            let chan = match &s.state {
                UState::Connected(e) => e.rx.clone(),
                UState::Dgram(c) => c.clone(),
                UState::Listening(_) | UState::Fresh => return Err(-ENOTCONN),
            };
            let mut cb = chan.borrow_mut();
            let c = &mut *cb;
            if c.q.is_empty() {
                if c.writer_closed {
                    return Ok(Got { data: Vec::new(), fds: Vec::new(), from: Vec::new(), truncated: false, cred: None });
                }
                if nonblock {
                    return Err(-EAGAIN);
                }
                return Err(would_block(KEY_POLL, None));
            }
            // An unnamed sender has no address at all (msg_namelen 0), as on Linux.
            let from = match &c.q[0].from {
                Some(p) => sun_bytes(Some(p)),
                None => Vec::new(),
            };
            let cred = s.passcred.then_some(c.q[0].pid);
            if s.stype != 1 {
                // One message per receive.
                let m = if peek {
                    Msg { data: c.q[0].data.clone(), fds: Vec::new(), from: None, pid: c.q[0].pid }
                } else {
                    let m = c.q.pop_front().unwrap();
                    c.bytes -= m.data.len();
                    m
                };
                let truncated = m.data.len() > max;
                let mut data = m.data;
                data.truncate(max);
                push_wake(KEY_POLL);
                return Ok(Got { data, fds: m.fds, from, truncated, cred: s.passcred.then_some(m.pid) });
            }
            // Stream: bytes of several messages; descriptors stop at their message.
            let mut data = Vec::new();
            let mut fds = Vec::new();
            let mut idx = 0;
            while data.len() < max && idx < c.q.len() {
                if !c.q[idx].fds.is_empty() && !data.is_empty() {
                    break;
                }
                let want = max - data.len();
                if peek {
                    let m = &c.q[idx];
                    data.extend_from_slice(&m.data[..want.min(m.data.len())]);
                    idx += 1;
                    continue;
                }
                let m = &mut c.q[0];
                fds.append(&mut m.fds);
                if m.data.len() <= want {
                    let m = c.q.pop_front().unwrap();
                    c.bytes -= m.data.len();
                    data.extend_from_slice(&m.data);
                } else {
                    data.extend_from_slice(&m.data[..want]);
                    m.data.drain(..want);
                    c.bytes -= want;
                }
                if !fds.is_empty() {
                    break;
                }
            }
            push_wake(KEY_POLL);
            Ok(Got { data, fds, from, truncated: false, cred })
        }
        Handle::Inet(s) => {
            let nonblock = s.nonblock || flags & MSG_DONTWAIT != 0;
            if let Some(l) = s.local.as_deref_mut() {
                let mut got = sock_recv(l, max, flags | if nonblock { MSG_DONTWAIT } else { 0 })?;
                got.from = s.peer.map(|(ip, port)| s.addr(ip, port)).unwrap_or_default();
                return Ok(got);
            }
            if s.stype == 2 {
                dns_poll(s);
                let Some((r, from)) = (if peek { s.dns.front().cloned() } else { s.dns.pop_front() }) else {
                    if nonblock {
                        return Err(-EAGAIN);
                    }
                    return Err(would_block(KEY_POLL, Some(timer::uptime_ms() + 10)));
                };
                let truncated = r.len() > max;
                let mut data = r;
                data.truncate(max);
                return Ok(Got { data, fds: Vec::new(), from: s.addr(from.0, from.1), truncated, cred: None });
            }
            if connect_poll(s) {
                return Err(-EAGAIN);
            }
            if s.tcp.is_none() {
                return Err(-ENOTCONN);
            }
            if s.rx.is_empty() {
                tcp_pump(s);
            }
            let from = s.peer.map(|(ip, port)| s.addr(ip, port)).unwrap_or_default();
            if s.rx.is_empty() {
                if s.eof {
                    return Ok(Got { data: Vec::new(), fds: Vec::new(), from, truncated: false, cred: None });
                }
                if nonblock {
                    return Err(-EAGAIN);
                }
                // Data arrives from the network: look again shortly.
                return Err(would_block(KEY_POLL, Some(timer::uptime_ms() + 10)));
            }
            let n = s.rx.len().min(max);
            let data = if peek { s.rx[..n].to_vec() } else { s.rx.drain(..n).collect() };
            Ok(Got { data, fds: Vec::new(), from, truncated: false, cred: None })
        }
        Handle::Netlink(s) => {
            let (data, truncated) = netlink::recv(s, max, peek, flags & MSG_DONTWAIT != 0)?;
            Ok(Got { data, fds: Vec::new(), from: netlink::addr(s, true), truncated, cred: None })
        }
        _ => Err(-ENOTSOCK),
    }
}

/// Puts received descriptors in the current process. Returns their numbers.
fn install_fds(fds: Vec<Rc<RefCell<Handle>>>, cloexec: bool) -> Vec<i32> {
    let p = proc();
    let mut out = Vec::new();
    for h in fds {
        let fd = p.put_fd(h, 0);
        if fd >= 0 {
            with_cloexec(fd, cloexec);
            out.push(fd as i32);
        }
    }
    out
}

fn sys_sendto(fd: u64, buf: u64, len: u64, flags: u64, addr: u64, alen: u64) -> i64 {
    let Some(data) = uslice(buf, len.min(16 << 20)) else { return -EFAULT };
    let data = data.to_vec();
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let dest = if addr != 0 { Some((addr, alen)) } else { None };
    let r = sock_send(&mut h.borrow_mut(), &data, Vec::new(), dest, flags);
    r
}

fn sys_recvfrom(fd: u64, buf: u64, len: u64, flags: u64, addr: u64, alen: u64) -> i64 {
    let len = clamp_len(buf, len.min(16 << 20));
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let got = match sock_recv(&mut h.borrow_mut(), len as usize, flags) {
        Ok(g) => g,
        Err(e) => return e,
    };
    if !put(buf, &got.data) || !put_addr(addr, alen, &got.from) {
        return -EFAULT;
    }
    if flags & MSG_TRUNC != 0 && got.truncated {
        return len as i64 + 1;
    }
    got.data.len() as i64
}

/// msghdr: (name, namelen, iovecs, control, controllen).
fn read_msghdr(m: u64) -> Option<(u64, u64, Vec<(u64, u64)>, u64, u64)> {
    let name = get_u64(m)?;
    let namelen = get_u64(m + 8)? & 0xFFFF_FFFF;
    let iov = get_u64(m + 16)?;
    let iovlen = get_u64(m + 24)?;
    let control = get_u64(m + 32)?;
    let controllen = get_u64(m + 40)?;
    Some((name, namelen, iovecs(iov, iovlen)?, control, controllen))
}

fn sys_sendmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    let Some((name, namelen, iov, control, clen)) = read_msghdr(msg) else { return -EFAULT };
    let mut data = Vec::new();
    for (b, l) in iov {
        match uslice(b, l) {
            Some(s) => data.extend_from_slice(s),
            None => return -EFAULT,
        }
    }
    // SCM_RIGHTS descriptors in the control messages.
    let mut fds = Vec::new();
    if control != 0 && clen >= 16 {
        let Some(c) = uslice(control, clen.min(4096)) else { return -EFAULT };
        let mut off = 0usize;
        while off + 16 <= c.len() {
            let l = u64::from_le_bytes(c[off..off + 8].try_into().unwrap()) as usize;
            if l < 16 || off + l > c.len() {
                break;
            }
            let level = i32::from_le_bytes(c[off + 8..off + 12].try_into().unwrap());
            let ty = i32::from_le_bytes(c[off + 12..off + 16].try_into().unwrap());
            if level == 1 && ty == 1 {
                for k in (off + 16..off + l).step_by(4) {
                    if k + 4 > off + l {
                        break;
                    }
                    let n = i32::from_le_bytes(c[k..k + 4].try_into().unwrap());
                    match proc().handle(n as u64) {
                        Ok(h) => fds.push(h),
                        Err(e) => return e,
                    }
                }
            }
            off += (l + 7) & !7;
        }
    }
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let dest = if name != 0 { Some((name, namelen)) } else { None };
    let r = sock_send(&mut h.borrow_mut(), &data, fds, dest, flags);
    r
}

fn sys_recvmsg(fd: u64, msg: u64, flags: u64) -> i64 {
    let Some((name, namelen, iov, control, clen)) = read_msghdr(msg) else { return -EFAULT };
    let total: u64 = iov.iter().map(|&(_, l)| l).sum();
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let got = match sock_recv(&mut h.borrow_mut(), total.min(16 << 20) as usize, flags) {
        Ok(g) => g,
        Err(e) => return e,
    };
    let mut off = 0usize;
    for (b, l) in iov {
        if off >= got.data.len() {
            break;
        }
        let n = (l as usize).min(got.data.len() - off);
        if !put(b, &got.data[off..off + n]) {
            return -EFAULT;
        }
        off += n;
    }
    let mut mflags = if got.truncated { MSG_TRUNC } else { 0 };
    if name != 0 {
        let n = (namelen as usize).min(got.from.len());
        if !put(name, &got.from[..n]) {
            return -EFAULT;
        }
    }
    put(msg + 8, &(got.from.len() as u32).to_le_bytes());
    // Control messages: the sender's credentials (SCM_CREDENTIALS), then the descriptors
    // (SCM_RIGHTS).
    let mut c: Vec<u8> = Vec::new();
    if let Some(pid) = got.cred {
        if control != 0 && clen >= 28 {
            c.extend_from_slice(&28u64.to_le_bytes());
            c.extend_from_slice(&1i32.to_le_bytes());
            c.extend_from_slice(&2i32.to_le_bytes());
            c.extend_from_slice(&pid.to_le_bytes());
            c.extend_from_slice(&[0; 8]); // uid, gid: root
            if clen >= 32 {
                c.extend_from_slice(&[0; 4]);
            }
        } else {
            mflags |= MSG_CTRUNC;
        }
    }
    if !got.fds.is_empty() {
        let need = c.len() + 16 + got.fds.len() * 4;
        if control != 0 && clen as usize >= need {
            let nums = install_fds(got.fds, flags & MSG_CMSG_CLOEXEC != 0);
            c.extend_from_slice(&((16 + nums.len() * 4) as u64).to_le_bytes());
            c.extend_from_slice(&1i32.to_le_bytes());
            c.extend_from_slice(&1i32.to_le_bytes());
            for n in nums {
                c.extend_from_slice(&n.to_le_bytes());
            }
            while c.len() % 8 != 0 && (c.len() as u64) < clen {
                c.push(0);
            }
        } else {
            mflags |= MSG_CTRUNC; // the descriptors are dropped (closed)
        }
    }
    if !c.is_empty() && !put(control, &c) {
        return -EFAULT;
    }
    let used = c.len() as u64;
    put(msg + 40, &used.to_le_bytes());
    put(msg + 48, &(mflags as i32).to_le_bytes());
    got.data.len() as i64
}

fn sys_shutdown(fd: u64, how: u64) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut hb = h.borrow_mut();
    let mut to = &mut *hb;
    if matches!(to, Handle::Inet(s) if s.local.is_some()) {
        let Handle::Inet(s) = to else { return -ENOTSOCK };
        to = s.local.as_deref_mut().unwrap();
    }
    match to {
        Handle::Unix(s) => {
            if let UState::Connected(e) = &s.state {
                if how != 1 {
                    e.rx.borrow_mut().reader_closed = true;
                }
                if how != 0 {
                    e.tx.borrow_mut().writer_closed = true;
                }
                push_wake(KEY_POLL);
                0
            } else {
                -ENOTCONN
            }
        }
        Handle::Inet(s) => {
            if how != 0 {
                if let Some(t) = s.tcp.as_mut() {
                    with_irqs(|| t.close());
                }
            }
            0
        }
        Handle::Netlink(_) => 0,
        _ => -ENOTSOCK,
    }
}

fn sys_sockname(fd: u64, addr: u64, lenp: u64, peer: bool) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let bytes = match &*h.borrow() {
        Handle::Unix(s) => {
            if peer {
                if !matches!(s.state, UState::Connected(_)) && s.peer.is_none() {
                    return -ENOTCONN;
                }
                sun_bytes(s.peer.as_deref())
            } else {
                sun_bytes(s.path.as_deref())
            }
        }
        Handle::Inet(s) => {
            if peer {
                match s.peer {
                    Some((ip, port)) if s.tcp.is_some() || s.local.is_some() || s.stype == 2 => s.addr(ip, port),
                    _ => return -ENOTCONN,
                }
            } else {
                let any = s.local_ip == [0; 4] && s.local.is_none();
                s.addr(if any { orbyt_kernel::net::proto::guest_ip() } else { s.local_ip }, s.local_port)
            }
        }
        Handle::Netlink(s) => netlink::addr(s, peer),
        _ => return -ENOTSOCK,
    };
    if put_addr(addr, lenp, &bytes) {
        0
    } else {
        -EFAULT
    }
}

fn sys_getsockopt(fd: u64, level: u64, opt: u64, val: u64, lenp: u64) -> i64 {
    let h = match sock(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let stype = match &*h.borrow() {
        Handle::Unix(s) => s.stype,
        Handle::Inet(s) => s.stype,
        Handle::Netlink(_) => 3,
        _ => 0,
    };
    let bytes: Vec<u8> = match (level, opt) {
        (1, 3) => (stype as i32).to_le_bytes().to_vec(), // SO_TYPE
        (1, 17) => {
            // SO_PEERCRED: pid, uid, gid
            let pid = match &*h.borrow() {
                Handle::Unix(s) => s.peer_pid,
                _ => proc().pid as i32,
            };
            let mut b = pid.to_le_bytes().to_vec();
            b.extend_from_slice(&[0; 8]);
            b
        }
        (1, 16) => (matches!(&*h.borrow(), Handle::Unix(s) if s.passcred) as i32).to_le_bytes().to_vec(), // SO_PASSCRED
        (1, 7) | (1, 8) => ((UNIX_CAP as i32).to_le_bytes()).to_vec(), // SO_SNDBUF / SO_RCVBUF
        (1, 39) => (match &*h.borrow() {
            Handle::Unix(_) => 1i32,
            Handle::Netlink(_) => 16,
            Handle::Inet(s) if s.v6 => 10,
            _ => 2,
        })
        .to_le_bytes()
        .to_vec(), // SO_DOMAIN
        (41, 26) => (matches!(&*h.borrow(), Handle::Inet(s) if s.v6only) as i32).to_le_bytes().to_vec(),
        (1, 4) => {
            // SO_ERROR: the outcome of a non-blocking connect (read once).
            let e = match &mut *h.borrow_mut() {
                Handle::Inet(s) => {
                    connect_poll(s);
                    core::mem::replace(&mut s.so_error, 0)
                }
                _ => 0,
            };
            (-e as i32).to_le_bytes().to_vec()
        }
        _ => 0i32.to_le_bytes().to_vec(), // the rest: 0
    };
    if put_addr(val, lenp, &bytes) {
        0
    } else {
        -EFAULT
    }
}

// ───────────────────────── User memory access ─────────────────────────

fn uslice<'a>(p: u64, len: u64) -> Option<&'a [u8]> {
    if len == 0 {
        return Some(&[]);
    }
    if mm::on() {
        return mm::range_ok(p, len, false).then(|| unsafe { core::slice::from_raw_parts(orbyt_kernel::space::kptr(p) as *const u8, len as usize) });
    }
    usermode::user_range_ok(p, len).then(|| unsafe { core::slice::from_raw_parts(p as *const u8, len as usize) })
}

fn uslice_mut<'a>(p: u64, len: u64) -> Option<&'a mut [u8]> {
    if len == 0 {
        return Some(&mut []);
    }
    if mm::on() {
        return mm::range_ok(p, len, true).then(|| unsafe { core::slice::from_raw_parts_mut(orbyt_kernel::space::kptr(p) as *mut u8, len as usize) });
    }
    if ro_hit(p, len) {
        return None; // EFAULT, as Linux does for memory without write access
    }
    usermode::user_range_ok(p, len).then(|| unsafe { core::slice::from_raw_parts_mut(p as *mut u8, len as usize) })
}

// Ranges a process made non-writable with `mprotect`/`mmap` (`Proc::ro`). Every page stays
// writable for the CPU, but system calls refuse to write there (EFAULT), as on Linux:
// Chromium checks its protected memory that way.
fn ro_hit(p: u64, len: u64) -> bool {
    if unsafe { CUR } == NONE {
        return false;
    }
    let e = p.saturating_add(len);
    proc().ro.iter().any(|&(a, b)| p < b && e > a)
}

/// Records the write permission of `addr..addr + len` (`prot` as in mprotect).
fn ro_set(addr: u64, len: u64, prot: u64) {
    let a = addr & !(PAGE - 1);
    let e = (addr.saturating_add(len) + PAGE - 1) & !(PAGE - 1);
    if unsafe { CUR } == NONE {
        return;
    }
    let v = &mut proc().ro;
    if v.is_empty() && prot & 2 != 0 {
        return;
    }
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(v.len() + 2);
    for &(x, y) in v.iter() {
        if y <= a || x >= e {
            out.push((x, y));
        } else {
            if x < a {
                out.push((x, a));
            }
            if y > e {
                out.push((e, y));
            }
        }
    }
    if prot & 2 == 0 {
        out.push((a, e));
    }
    *v = out;
}

/// Limits a length so `p..p + len` stays inside the program's memory (Linux programs often
/// pass a count larger than what they will actually use).
fn clamp_len(p: u64, len: u64) -> u64 {
    if mm::on() {
        return mm::clamp(p, len);
    }
    let (base, size) = usermode::user_region();
    if p < base || p >= base + size {
        return len;
    }
    len.min(base + size - p)
}

fn ucstr(p: u64) -> Option<String> {
    // Page by page: the string may be in memory added past the region (reservations).
    let mut out: Vec<u8> = Vec::new();
    let mut at = p;
    while out.len() < 4096 {
        let n = (PAGE - at % PAGE).min(4096 - out.len() as u64);
        let s = uslice(at, n)?;
        if let Some(z) = s.iter().position(|&b| b == 0) {
            out.extend_from_slice(&s[..z]);
            return Some(String::from_utf8_lossy(&out).into_owned());
        }
        out.extend_from_slice(s);
        at += n;
    }
    None
}

fn put(p: u64, bytes: &[u8]) -> bool {
    match uslice_mut(p, bytes.len() as u64) {
        Some(d) => {
            d.copy_from_slice(bytes);
            true
        }
        None => false,
    }
}

fn get_u64(p: u64) -> Option<u64> {
    uslice(p, 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// Reads a NULL-terminated array of string pointers (argv, envp).
fn ustr_array(p: u64) -> Option<Vec<String>> {
    let mut out = Vec::new();
    if p == 0 {
        return Some(out);
    }
    for i in 0..4096 {
        let ptr = get_u64(p + i * 8)?;
        if ptr == 0 {
            return Some(out);
        }
        out.push(ucstr(ptr)?);
    }
    None
}

// ───────────────────────── ELF loading ─────────────────────────

struct Elf {
    etype: u16,
    entry: u64,
    phoff: u64,
    phentsize: u64,
    phnum: u64,
    /// (file offset, vaddr, file size, memory size)
    loads: Vec<(u64, u64, u64, u64)>,
    interp: Option<String>,
    phdr: Option<u64>,
    lo: u64,
    hi: u64,
}

fn parse_elf(b: &[u8]) -> Result<Elf, String> {
    let u16_at = |o: usize| b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]));
    let u32_at = |o: usize| b.get(o..o + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    let u64_at = |o: usize| b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
    let bad = || String::from("ELF truncado");
    if b.len() < 64 || &b[..4] != b"\x7fELF" {
        return Err(String::from("no es un ejecutable ELF"));
    }
    if b[4] != 2 || b[5] != 1 || u16_at(18) != Some(0x3E) {
        return Err(String::from("no es un ELF de Linux x86-64 (64 bits)"));
    }
    let etype = u16_at(16).ok_or_else(bad)?;
    let entry = u64_at(24).ok_or_else(bad)?;
    let phoff = u64_at(32).ok_or_else(bad)?;
    let phentsize = u16_at(54).ok_or_else(bad)? as u64;
    let phnum = u16_at(56).ok_or_else(bad)? as u64;
    let mut loads = Vec::new();
    let mut interp = None;
    let mut phdr = None;
    let (mut lo, mut hi) = (u64::MAX, 0u64);
    for i in 0..phnum {
        let o = (phoff + i * phentsize) as usize;
        let t = u32_at(o).ok_or_else(bad)?;
        let off = u64_at(o + 8).ok_or_else(bad)?;
        let vaddr = u64_at(o + 16).ok_or_else(bad)?;
        let filesz = u64_at(o + 32).ok_or_else(bad)?;
        let memsz = u64_at(o + 40).ok_or_else(bad)?;
        match t {
            1 => {
                if memsz < filesz || off.checked_add(filesz).map_or(true, |e| e > b.len() as u64) {
                    return Err(String::from("segmento ELF no válido"));
                }
                lo = lo.min(vaddr & !(PAGE - 1));
                hi = hi.max(vaddr + memsz);
                loads.push((off, vaddr, filesz, memsz));
            }
            3 => {
                let s = b.get(off as usize..(off + filesz) as usize).ok_or_else(bad)?;
                let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                interp = Some(String::from_utf8_lossy(&s[..n]).into_owned());
            }
            6 => phdr = Some(vaddr),
            _ => {}
        }
    }
    if loads.is_empty() {
        return Err(String::from("el ELF no tiene segmentos cargables"));
    }
    if phdr.is_none() {
        phdr = loads.iter().find(|l| phoff >= l.0 && phoff < l.0 + l.2).map(|l| l.1 + (phoff - l.0));
    }
    Ok(Elf { etype, entry, phoff, phentsize, phnum, loads, interp, phdr, lo, hi })
}

impl Elf {
    fn span(&self) -> u64 {
        (self.hi - self.lo + PAGE - 1) & !(PAGE - 1)
    }
}

/// Copies the segments into the region at `at` (offset in the region); returns the load bias
/// (what to add to the ELF's addresses to get user addresses).
fn load_segments(hpath: &str, b: &Bytes, e: &Elf, mem: *mut u8, base: u64, at: u64) -> u64 {
    let mut mapped = 0; // where the last mapped segment ends
    for &(off, vaddr, filesz, memsz) in &e.loads {
        // Map whole pages, as mmap would: the bytes before vaddr in its first page too.
        let skew = (vaddr & (PAGE - 1)).min(off & (PAGE - 1));
        let src = (off - skew) as usize;
        let dst = at.wrapping_add(vaddr - skew - e.lo); // below the region if the addresses are fixed
        let len = (filesz + skew) as usize;
        if mm::on() && base.wrapping_add(dst) >= mapped && mm::map_program(hpath, b, base.wrapping_add(dst), src as u64, len as u64, memsz > filesz) {
            mapped = (base.wrapping_add(dst) + len as u64).next_multiple_of(PAGE);
            continue;
        }
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr().add(src), mem.wrapping_add(dst as usize), len) };
    }
    base.wrapping_add(at).wrapping_sub(e.lo)
}

fn read_linux_file(links: &BTreeMap<String, String>, lp: &str) -> Result<(String, Bytes), String> {
    let real = resolve(links, lp, true).map_err(|_| format!("{}: demasiados enlaces simbólicos", lp))?;
    let h = host_path(&real);
    if fs::is_dir(&h) {
        return Err(format!("{}: es un directorio", lp));
    }
    let data = fs::read_shared(&h).map_err(|_| format!("{}: no existe en el sistema Linux de Soli", lp))?;
    Ok((real, Bytes(data)))
}

/// Finds a command in PATH (or takes a path as is).
pub fn which(links: &BTreeMap<String, String>, cwd: &str, prog: &str) -> Option<String> {
    if prog.contains('/') {
        let p = normalize(cwd, prog);
        let r = resolve(links, &p, true).ok()?;
        return (fs::exists(&host_path(&r)) && !fs::is_dir(&host_path(&r))).then_some(p);
    }
    for d in PATH_DIRS {
        let p = format!("{}/{}", d, prog);
        if let Ok(r) = resolve(links, &p, true) {
            let h = host_path(&r);
            if fs::exists(&h) && !fs::is_dir(&h) {
                return Some(p);
            }
        }
    }
    None
}

// ───────────────────────── Running ─────────────────────────

/// A program ready to be loaded: `#!` scripts resolved, ELF parsed, layout chosen.
struct Image {
    /// Path of the file that is loaded (the interpreter of a script).
    path: String,
    real: String,
    argv: Vec<String>,
    bytes: Bytes,
    elf: Elf,
    /// Its loader: host path, bytes, ELF.
    interp: Option<(String, Bytes, Elf)>,
    main_at: u64,
    interp_at: u64,
    brk_off: u64,
}

fn prepare_image(links: &BTreeMap<String, String>, cwd: &str, path: &str, argv: Vec<String>, own_memory: bool) -> Result<Image, String> {
    let mut path = path.to_string();
    let mut argv = argv;
    let (mut real, mut bytes) = read_linux_file(links, &path)?;
    let mut shebangs = 0;
    while bytes.starts_with(b"#!") && shebangs < 4 {
        shebangs += 1;
        let line_end = bytes.iter().position(|&c| c == b'\n').unwrap_or(bytes.len()).min(256);
        let line = String::from_utf8_lossy(&bytes[2..line_end]).trim().to_string();
        let mut it = line.splitn(2, |c: char| c == ' ' || c == '\t');
        let interp = it.next().unwrap_or("").to_string();
        let arg = it.next().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let mut nargv = vec![interp.clone()];
        if let Some(a) = arg {
            nargv.push(a);
        }
        nargv.push(path.clone());
        nargv.extend(argv.iter().skip(1).cloned());
        argv = nargv;
        path = normalize(cwd, &interp);
        let r = read_linux_file(links, &path)?;
        real = r.0;
        bytes = r.1;
    }
    let elf = parse_elf(&bytes).map_err(|e| format!("{}: {}", path, e))?;
    // A program with fixed addresses goes where it says: only with a memory of its own.
    let fixed = elf.etype == 2;
    if fixed && (!own_memory || elf.lo < mm::LOWEST || elf.hi > mm::IMAGE_BASE) || !matches!(elf.etype, 2 | 3) {
        return Err(format!("{}: ejecutable no reubicable (ET_EXEC) que necesita direcciones que no están libres", path));
    }
    let interp = match &elf.interp {
        Some(ip) => {
            let (ireal, ibytes) = read_linux_file(links, ip)?;
            let ielf = parse_elf(&ibytes).map_err(|e| format!("{}: {}", ip, e))?;
            Some((host_path(&ireal), ibytes, ielf))
        }
        None => None,
    };
    let main_at = if fixed { elf.lo.wrapping_sub(mm::IMAGE_BASE) } else { 0x1_0000u64 };
    let main_end = if fixed { 0x1_0000 } else { main_at + elf.span() };
    let interp_at = (main_end + 0x20_0000 + 0x1F_FFFF) & !0x1F_FFFF;
    let images_end = match &interp {
        Some((_, _, ie)) => interp_at + ie.span(),
        None => main_end,
    };
    let brk_off = (images_end + 0x10_0000 + PAGE - 1) & !(PAGE - 1);
    Ok(Image { path, real, argv, bytes, elf, interp, main_at, interp_at, brk_off })
}

/// Loads `img` into the (zeroed) user region of the current process and lays out its
/// stack. Returns the entry point and the initial stack pointer.
fn install_image(img: &Image, mem: *mut u8, base: u64, size: u64, env: &[String]) -> (u64, u64) {
    let elf = &img.elf;
    if elf.etype == 2 {
        mm::room(elf.lo, elf.hi);
    }
    let bias = load_segments(&host_path(&img.real), &img.bytes, elf, mem, base, img.main_at);
    let mut entry = bias.wrapping_add(elf.entry);
    let mut at_base = 0;
    if let Some((ip, ib, ie)) = &img.interp {
        let ibias = load_segments(ip, ib, ie, mem, base, img.interp_at);
        at_base = ibias + ie.lo;
        entry = ibias + ie.entry;
    }
    let p = proc();
    p.base = base;
    p.brk_start = base + img.brk_off;
    p.brk_cur = base + img.brk_off;
    // The vDSO takes the page under the stack; mmap hands out memory below it.
    let vdso_at = base + size - STACK_BYTES - PAGE;
    vdso::install(unsafe { mem.add((vdso_at - base) as usize) }, vdso_at);
    p.vdso = vdso_at;
    p.vdso_gen = u64::MAX;
    p.mmap_low = vdso_at;
    p.free.clear();
    p.ro.clear();
    p.exe = img.real.clone();
    p.env = env.to_vec();
    p.argv = img.argv.clone();
    let auxv = [
        (3u64, bias + elf.phdr.unwrap_or(elf.lo + elf.phoff)), // AT_PHDR
        (4, elf.phentsize),                                  // AT_PHENT
        (5, elf.phnum),                                      // AT_PHNUM
        (6, PAGE),                                           // AT_PAGESZ
        (7, at_base),                                        // AT_BASE
        (8, 0),                                              // AT_FLAGS
        (9, bias + elf.entry),                               // AT_ENTRY
        (11, 0),                                             // AT_UID
        (12, 0),                                             // AT_EUID
        (13, 0),                                             // AT_GID
        (14, 0),                                             // AT_EGID
        (16, 0x0789_FBFF),                                   // AT_HWCAP
        (17, 100),                                           // AT_CLKTCK
        (23, 0),                                             // AT_SECURE
        (26, if mm::on() && orbyt_kernel::space::has_fsgsbase() { 2 } else { 0 }), // AT_HWCAP2: FSGSBASE
        (33, vdso_at),                                       // AT_SYSINFO_EHDR
    ];
    let rsp = build_stack(mem, base, size, &img.argv, env, &img.path, &auxv);
    (entry, rsp)
}

/// Runs a Linux program, with every process it starts, to completion (or until its time
/// budget runs out).
pub fn run(req: &RunRequest) -> Result<RunResult, String> {
    use core::sync::atomic::Ordering;
    if BUSY.swap(true, Ordering::AcqRel) {
        return Err(String::from("Soli ya está ejecutando otro programa de Linux; ciérralo primero."));
    }
    let r = run_session(req);
    BUSY.store(false, Ordering::Release);
    r
}

/// Language and time zone of OrbytOS, for programs: (`LANG`, `TZ`).
static LOCALE: orbyt_kernel::memory::SpinLock<Option<(String, String)>> = orbyt_kernel::memory::SpinLock::new(None);

/// Sets the language (`es_ES.UTF-8`) and the time zone (its name and its POSIX rule) that
/// programs find.
pub fn set_locale(lang: &str, zone: &str, rule: &str) {
    if LOCALE.lock().as_ref().is_some_and(|(l, z)| l == lang && z == zone) || !fs::exists(&host_path("/usr/bin")) {
        return;
    }
    // Alpine only has the zones with `tzdata`: a file with just the rule is enough for the C
    // library, and says the same.
    let mut file = Vec::new();
    for version in 0..2 {
        file.extend_from_slice(b"TZif2");
        file.extend_from_slice(&[0; 15]);
        // No leap seconds and no changes; one kind of time, "UTC".
        for n in [0u32, 0, 0, 0, 1, 4] {
            file.extend_from_slice(&n.to_be_bytes());
        }
        file.extend_from_slice(&[0; 6]);
        file.extend_from_slice(b"UTC\0");
        if version == 1 {
            file.extend_from_slice(format!("\n{}\n", rule).as_bytes());
        }
    }
    let mut dir = String::from("/usr/share/zoneinfo");
    let parts: Vec<&str> = zone.split('/').collect();
    let _ = fs::mkdir(&host_path("/usr/share"));
    let _ = fs::mkdir(&host_path(&dir));
    for p in &parts[..parts.len() - 1] {
        dir = format!("{}/{}", dir, p);
        let _ = fs::mkdir(&host_path(&dir));
    }
    let path = host_path(&format!("/usr/share/zoneinfo/{}", zone));
    if !fs::exists(&path) {
        let _ = fs::write_file(&path, &file);
    }
    orbyt_kernel::serial_println!("[SOLI] idioma {} y zona {}", lang, zone);
    *LOCALE.lock() = Some((String::from(lang), String::from(zone)));
}

/// What a program finds in its environment.
fn environment(req: &RunRequest, cwd: &str) -> Vec<String> {
    let mut env: Vec<String> = vec![
        String::from("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"),
        String::from("HOME=/root"),
        String::from("USER=root"),
        String::from("LOGNAME=root"),
        String::from("SHELL=/bin/sh"),
        String::from("TERM=dumb"),
        String::from("LANG=C.UTF-8"),
        String::from("COLUMNS=80"),
        String::from("LINES=24"),
        String::from("XDG_RUNTIME_DIR=/run/soli"),
        String::from("WAYLAND_DISPLAY=wayland-0"),
        String::from("XDG_SESSION_TYPE=wayland"),
        String::from("GDK_BACKEND=wayland"),
        String::from("QT_QPA_PLATFORM=wayland"),
        String::from("SDL_VIDEODRIVER=wayland"),
        String::from("MOZ_ENABLE_WAYLAND=1"),
        String::from("NO_AT_BRIDGE=1"),
        format!("DBUS_SESSION_BUS_ADDRESS=unix:path={}", dbus::SOCKET),
        format!("PWD={}", cwd),
    ];
    if let Some((lang, zone)) = &*LOCALE.lock() {
        env.retain(|x| !x.starts_with("LANG="));
        env.push(format!("LANG={}", lang));
        env.push(format!("TZ={}", zone));
    }
    for e in &req.env {
        if let Some((k, _)) = e.split_once('=') {
            env.retain(|x| !x.starts_with(&format!("{}=", k)));
            env.push(e.clone());
        }
    }
    env
}

fn run_session(req: &RunRequest) -> Result<RunResult, String> {
    kits::prepare();
    let links = Rc::new(load_links());
    let cwd = normalize("/", if req.cwd.is_empty() { "/" } else { &req.cwd });
    let path = which(&links, &cwd, &req.program).ok_or_else(|| format!("{}: orden no encontrada en el sistema Linux", req.program))?;
    let mut argv = vec![if req.program.contains('/') { path.clone() } else { req.program.clone() }];
    argv.extend(req.args.iter().cloned());
    let env = environment(req, &cwd);
    let img = prepare_image(&links, &cwd, &path, argv, req.own_memory)?;
    let heap = if req.heap_mb == 0 { DEFAULT_HEAP_MB } else { req.heap_mb.clamp(16, 3072) } << 20;
    let size = img.brk_off + heap + STACK_BYTES;

    tasks().clear();
    segs().clear();
    g!(UNIX_NAMES).clear();
    g!(UNIX_DGRAM).clear();
    g!(UDP_NEAR).clear();
    ntsync::reset();
    wl::reset();
    wl::prepare();
    dbus::reset();
    snd::reset();
    cam::reset();
    snd::configure();
    // Directories every Linux home and system has (programs save settings there).
    for d in ["/root", "/root/.config", "/root/.cache", "/root/.local", "/root/.local/share", "/tmp", "/var", "/var/tmp"] {
        let _ = fs::mkdir(&host_path(d));
    }
    let _ = fs::mkdir(&host_path("/dev"));
    let _ = fs::mkdir(&host_path("/dev/shm"));
    g!(ZOMBIES).clear();
    g!(WAKES).clear();
    g!(MISSING).clear();
    resv_reset();
    let _ = syslog_take();
    *g!(STDIN) = req.stdin.clone();
    *g!(STDIN_POS) = 0;
    let root_pid = new_id();
    *g!(ROOT_PID) = root_pid;
    ROOTS.lock().push((root_pid, req.program.clone(), timer::uptime_ms()));
    let mut root = Proc::new(root_pid, 0, cwd, links);
    root.fds = vec![
        Some(Rc::new(RefCell::new(Handle::Tty(0)))),
        Some(Rc::new(RefCell::new(Handle::Tty(1)))),
        Some(Rc::new(RefCell::new(Handle::Tty(2)))),
    ];
    tasks().push(root);
    moved();
    unsafe { CUR = 0 };

    let start = timer::uptime_ms();
    let mut setup = |base: u64, mem: *mut u8, size: u64| -> Result<(u64, u64), String> { Ok(install_image(&img, mem, base, size, &env)) };
    STOPPING.store(0, core::sync::atomic::Ordering::Relaxed);
    mm::reset_current();
    (*g!(ROOT_CODE), *g!(ROOT_END)) = (0, 0);
    g!(LOCKS).clear();
    let outcome = if req.own_memory {
        orbyt_kernel::space::run(
            req.budget_ms.max(100),
            mm::kernel_fault,
            &mut || {
                let (base, size) = mm::fresh(img.brk_off).ok_or("no hay memoria para el programa")?;
                orbyt_kernel::space::load_extra(&Default::default());
                Ok(install_image(&img, base as *mut u8, base, size, &env))
            },
            &mut || {
                // Files first (they are written back), then each process's memory.
                for p in tasks().iter_mut() {
                    p.fds.clear();
                }
                for p in tasks().iter_mut() {
                    p.mm = None;
                }
                mm::end();
            },
        )
    } else {
        usermode::run_prepared(size, req.budget_ms.max(100), true, &mut setup)
    };

    // Close every file of every process (writes back what changed) and keep new links.
    let mut all = core::mem::take(tasks());
    moved();
    unsafe { CUR = NONE };
    if let Some(p) = all.iter().find(|p| p.links_dirty) {
        save_links(&p.links);
    }
    for p in all.iter_mut() {
        p.fds.clear();
    }
    drop(all);
    wl::reset();
    dbus::reset();
    cam::reset();
    segs().clear();
    g!(UNIX_NAMES).clear();
    g!(UNIX_DGRAM).clear();
    g!(ZOMBIES).clear();
    g!(WAKES).clear();
    let missing: Vec<(u64, &'static str)> = core::mem::take(g!(MISSING)).into_iter().map(|n| (n, sys_name(n))).collect();
    let calls = syslog_take();
    let o = outcome?;
    if o.fault.is_some() {
        orbyt_kernel::serial_println!("[SOLI] últimas llamadas antes del fallo:");
        for c in &calls {
            orbyt_kernel::serial_println!("[SOLI]   {}", c);
        }
    }
    Ok(RunResult {
        pid: o.pid,
        code: o.code,
        output: o.output,
        fault: o.fault,
        ms: timer::uptime_ms() - start,
        missing,
        ran: img.path.clone(),
    })
}

/// A program started with [`launch`]: it runs on its own kernel thread, next to the desktop.
/// More can join it later (see [`launch`]).
pub struct Session {
    pub program: String,
    pub running: bool,
    /// How it ended, once it did.
    pub result: Option<String>,
}

static SESSION: orbyt_kernel::memory::SpinLock<Option<Session>> = orbyt_kernel::memory::SpinLock::new(None);

/// Programs to start inside the running session, and the ones the user started that run:
/// (process, name). Linux and Windows programs live together this way.
static JOIN: orbyt_kernel::memory::SpinLock<Vec<RunRequest>> = orbyt_kernel::memory::SpinLock::new(Vec::new());
static JOINING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static ROOTS: orbyt_kernel::memory::SpinLock<Vec<(i64, String, u64)>> = orbyt_kernel::memory::SpinLock::new(Vec::new());

/// Programs that ended badly, for the desktop to tell the person: (name, reason, had opened).
static FAILED: orbyt_kernel::memory::SpinLock<Vec<(String, String, bool)>> = orbyt_kernel::memory::SpinLock::new(Vec::new());

pub fn take_failed() -> Vec<(String, String, bool)> {
    core::mem::take(&mut *FAILED.lock())
}

fn failed(program: &str, why: &str, opened: bool) {
    let name = program.rsplit('/').next().unwrap_or(program);
    let mut f = FAILED.lock();
    if f.len() < 16 {
        f.push((String::from(name), String::from(why), opened));
    }
}

/// A program the user started has ended with wait status `status`: was it a failure? Not if it
/// was asked to end, nor if it only returns a number after a while (many do when closed).
fn look_at_end(program: &str, since: u64, status: i32) {
    if STOPPING.load(core::sync::atomic::Ordering::Relaxed) != 0 || program.ends_with("wsoli/iniciar") {
        return;
    }
    let ms = timer::uptime_ms().saturating_sub(since);
    let (sig, code) = (status & 0x7F, (status >> 8) & 0xFF);
    match sig {
        4 | 5 | 6 | 7 | 8 | 11 | 31 => {
            let what = match sig {
                6 => "se detuvo al encontrar un error interno",
                8 => "hizo una división no válida",
                4 => "usó una instrucción que este procesador no tiene",
                _ => "usó memoria que no era suya",
            };
            failed(program, &format!("{} (señal {}, tras {} s)", what, sig, ms / 1000), ms > 8000);
        }
        0 if code != 0 && ms < 8000 => failed(program, &format!("terminó nada más empezar, con el código {}", code), false),
        _ => {}
    }
}

/// Whether a program started with [`launch`] is running or about to (`name`: part of its path).
pub fn is_running(name: &str) -> bool {
    let waits = JOIN.lock().iter().any(|r| r.program.contains(name));
    let (runs, none) = {
        let r = ROOTS.lock();
        (r.iter().any(|r| r.1.contains(name)), r.is_empty())
    };
    // Or started, and its first process is not there yet.
    waits || runs || (none && SESSION.lock().as_ref().is_some_and(|s| s.running && s.program.contains(name)))
}

/// Starts the programs that joined the session, each as a first process of its own.
fn join_waiting() {
    use core::sync::atomic::Ordering::Relaxed;
    if !JOINING.swap(false, Relaxed) || STOPPING.load(Relaxed) != 0 {
        return;
    }
    let list = core::mem::take(&mut *JOIN.lock());
    for r in list {
        let name = r.program.clone();
        match mm::join(&r) {
            Ok(pid) => {
                orbyt_kernel::serial_println!("[SOLI] {} se une a la sesión (pid {})", name, pid);
                ROOTS.lock().push((pid, name, timer::uptime_ms()));
                *g!(ROOT_PID) = pid;
                *g!(ROOT_END) = 0;
            }
            Err(e) => {
                orbyt_kernel::serial_println!("[SOLI] {} no se une: {}", name, e);
                failed(&name, &e, false);
            }
        }
    }
}

/// Starts a Linux program in the background (programs with windows show them through
/// [`wl`]). It runs until it exits or [`stop`] is called.
/// Options some programs need under Soli. Chromium: one process (Soli shares one address
/// space between processes), no sandbox (no namespaces) and no GPU (software compositing).
fn program_defaults(mut req: RunRequest) -> RunRequest {
    let base = req.program.rsplit('/').next().unwrap_or("").to_string();
    if matches!(base.as_str(), "chromium" | "chromium-browser") {
        req.program = String::from("/usr/lib/chromium/chromium");
        req.heap_mb = req.heap_mb.max(768);
        let gl = if fs::exists(&host_path("/usr/lib/chromium/vk_swiftshader_icd.json")) {
            ["--enable-unsafe-swiftshader", "--use-gl=angle", "--use-angle=swiftshader"]
        } else {
            ["--disable-software-rasterizer", "--use-gl=disabled", "--disable-gpu"]
        };
        let mut args: Vec<String> = [
            "--no-sandbox",
            // Several processes, as everywhere: each page has its own. (No zygote: it is a
            // helper that forks ready-made ones, and here starting them is as cheap.)
            "--no-zygote",
            "--disable-gpu",
            // Windows are composed without GL, but video makes the GPU thread start it, and
            // Chromium stops if no driver answers: SwiftShader, its software one (see gl).
            "--disable-gpu-compositing",
            gl[0],
            gl[1],
            gl[2],
            "--ozone-platform=wayland",
            "--no-first-run",
            "--no-default-browser-check",
            // What it downloads and asks for on its own (parts of itself, lists, telemetry) takes
            // processor and network from the page; apt updates it whole.
            "--disable-component-update",
            "--disable-background-networking",
            "--disable-domain-reliability",
            // Its cache lives in memory here: 100 MB instead of what it takes from a big disk.
            "--disk-cache-size=104857600",
            // Video is decoded and drawn in software: no GPU buffers for frames (the GPU
            // thread stops Chromium when asked to make them without a GPU).
            "--disable-accelerated-video-decode",
            "--disable-accelerated-video-encode",
            "--disable-gpu-memory-buffer-video-frames",
            // WebGL works, drawn by the processor.
            // Test builds: open this page at start.
            option_env!("ORBYT_TK_URL").unwrap_or("--no-default-browser-check"),
            // Chromium's own builds switch on experiments being tried out that browsers people use
            // do not have.
            "--disable-field-trial-config",
            // No crash-report helper: starting it copies Chromium's memory twice (fork + exec).
            "--disable-crash-reporter",
            "--disable-breakpad",
        ]
        .iter()
        .copied()
        // Test builds: ORBYT_TK_CHROME_DROP takes flags out, ORBYT_TK_CHROME_ADD adds some.
        .filter(|f| !option_env!("ORBYT_TK_CHROME_DROP").unwrap_or("").split(',').any(|d| !d.is_empty() && d == *f))
        .chain(option_env!("ORBYT_TK_CHROME_ADD").unwrap_or("").split(',').filter(|a| !a.is_empty()))
        .filter(|f| !req.args.iter().any(|a| a == f))
        .map(String::from)
        .collect();
        if let Some((lang, _)) = &*LOCALE.lock() {
            args.push(format!("--lang={}", &lang[..2])); // its own texts
            let (region, name) = (lang[..5].replace('_', "-"), &lang[..2]);
            args.push(format!("--accept-lang={},{}", region, name)); // what pages are asked in
        }
        args.extend(core::mem::take(&mut req.args));
        req.args = args;
    }
    req
}

/// Starts a program with windows in the background. If others are open it joins them, whether
/// they are Linux or Windows programs: each has memory of its own.
pub fn launch(req: RunRequest) -> Result<(), String> {
    use core::sync::atomic::Ordering;
    let mut req = program_defaults(req);
    // Test builds can compare with the shared region of before.
    req.own_memory = option_env!("ORBYT_TK_ONEMEM").is_none();
    {
        let s = SESSION.lock();
        if s.as_ref().is_some_and(|s| s.running) {
            if ROOTS.lock().len() >= 24 {
                return Err(String::from("Hay demasiados programas abiertos; cierra alguno."));
            }
            JOIN.lock().push(req);
            JOINING.store(true, Ordering::Release);
            return Ok(());
        }
    }
    if BUSY.load(Ordering::Acquire) {
        return Err(String::from("Soli está ocupada (instalando o con una orden de la consola). Prueba en un momento."));
    }
    let name = req.program.clone();
    ROOTS.lock().clear();
    *SESSION.lock() = Some(Session { program: name.clone(), running: true, result: None });
    orbyt_kernel::thread::spawn("soli-app", move || {
        // Install steps an interrupted installation left undone (caches, MIME database…).
        for n in apt::finish_pending() {
            orbyt_kernel::serial_println!("[SOLI] {}", n);
        }
        // A save in progress holds the whole state in memory (after installing a browser,
        // hundreds of MiB): let it finish, or a big program starts without room.
        let t0 = timer::uptime_ms();
        while orbyt_kernel::persist::is_saving() && orbyt_kernel::memory::free_bytes() < 1536 << 20 && timer::uptime_ms() - t0 < 30_000 {
            orbyt_kernel::thread::sleep_ms(20);
        }
        let mut req = req;
        loop {
        let name = req.program.clone();
        let text = match run(&req) {
            Ok(r) => {
                let mut t = format!("{} terminó con código {} tras {} s", name, r.code, r.ms / 1000);
                if let Some(f) = &r.fault {
                    t.push_str(&format!(" ({})", f));
                }
                if !r.missing.is_empty() {
                    let names: Vec<String> = r.missing.iter().map(|(n, s)| format!("{} ({})", s, n)).collect();
                    t.push_str(&format!(". Llamadas que Soli aún no tiene: {}", names.join(", ")));
                }
                orbyt_kernel::serial_println!("[SOLI] {}", t);
                // Each distinct message once (Chromium repeats some many times), at most 80.
                let mut seen: Vec<&str> = Vec::new();
                for l in r.output.lines() {
                    let key = l.find("] ").map(|i| &l[i..]).unwrap_or(l);
                    if !seen.contains(&key) && seen.len() < 80 {
                        seen.push(key);
                        orbyt_kernel::serial_println!("[SOLI]   {}", l);
                    }
                }
                t
            }
            Err(e) => {
                failed(&name, &e, false);
                e
            }
        };
            // One that asked to join while the session was ending gets a new one.
            let mut s = SESSION.lock();
            let mut waiting = JOIN.lock();
            ROOTS.lock().clear();
            if waiting.is_empty() {
                if let Some(s) = s.as_mut() {
                    s.running = false;
                    s.result = Some(text);
                }
                break;
            }
            req = waiting.remove(0);
            JOINING.store(!waiting.is_empty(), Ordering::Release);
            if let Some(s) = s.as_mut() {
                s.program = req.program.clone();
            }
        }
    })
    .map_err(|e| {
        *SESSION.lock() = None;
        String::from(e)
    })?;
    Ok(())
}

/// The program started with [`launch`], if any: (name, running, how it ended).
pub fn session() -> Option<(String, bool, Option<String>)> {
    SESSION.lock().as_ref().map(|s| (s.program.clone(), s.running, s.result.clone()))
}

/// Stops the program started with [`launch`].
pub fn stop() {
    if SESSION.lock().as_ref().map(|s| s.running).unwrap_or(false) {
        if mm::on() {
            // It is asked to end first (see check_stop); again, and it is stopped at once.
            use core::sync::atomic::Ordering::Relaxed;
            if STOPPING.compare_exchange(0, 1, Relaxed, Relaxed).is_ok() {
                return;
            }
        }
        usermode::stop_program();
    }
}

/// Lays out argc, argv, envp and the auxiliary vector at the top of the stack (System V ABI).
fn build_stack(mem: *mut u8, base: u64, size: u64, argv: &[String], env: &[String], exe: &str, aux: &[(u64, u64)]) -> u64 {
    let mut top = size;
    let mut push_bytes = |b: &[u8]| -> u64 {
        top -= b.len() as u64;
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), mem.add(top as usize), b.len()) };
        base + top
    };
    let cstr = |s: &str, push: &mut dyn FnMut(&[u8]) -> u64| -> u64 {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        push(&v)
    };
    let exe_p = cstr(exe, &mut push_bytes);
    let plat_p = cstr("x86_64", &mut push_bytes);
    let mut rnd = [0u8; 16];
    orbyt_kernel::random::fill(&mut rnd);
    let rnd_p = push_bytes(&rnd);
    // As Linux does: arguments, then the environment, one after another going up (programs
    // that rename themselves, and Wine's loader, count on it).
    let mut env_p: Vec<u64> = env.iter().rev().map(|s| cstr(s, &mut push_bytes)).collect();
    let mut argv_p: Vec<u64> = argv.iter().rev().map(|s| cstr(s, &mut push_bytes)).collect();
    env_p.reverse();
    argv_p.reverse();

    let mut words: Vec<u64> = Vec::new();
    words.push(argv.len() as u64);
    words.extend(&argv_p);
    words.push(0);
    words.extend(&env_p);
    words.push(0);
    for &(k, v) in aux {
        words.push(k);
        words.push(v);
    }
    words.extend([25, rnd_p, 31, exe_p, 15, plat_p, 0, 0]); // AT_RANDOM, AT_EXECFN, AT_PLATFORM, AT_NULL
    let mut sp = (top - words.len() as u64 * 8) & !15;
    let rsp = sp;
    for w in words {
        unsafe { core::ptr::write_unaligned(mem.add(sp as usize) as *mut u64, w) };
        sp += 8;
    }
    base + rsp
}

// ───────────────────────── System calls ─────────────────────────

fn missing(nr: u64) -> i64 {
    let m = g!(MISSING);
    if !m.contains(&nr) && m.len() < 64 {
        m.push(nr);
        orbyt_kernel::serial_println!("[SOLI] llamada no soportada: {} ({})", sys_name(nr), nr);
    }
    -ENOSYS
}

/// Test builds log some calls one by one; the serial port is slow (a line costs
/// milliseconds), so only the first ones, or timings get distorted.
fn watch_log_budget() -> bool {
    static mut N: u32 = 0;
    unsafe {
        N += 1;
        N <= 60
    }
}

/// The web build runs no Linux programs.
#[cfg(target_arch = "wasm32")]
mod vdso {
    pub fn install(_dst: *mut u8, _at: u64) {}
    pub fn sync() {}
}

/// The vDSO: a tiny shared library Linux maps into every program so it can read the
/// clock without a system call (musl looks up `__vdso_clock_gettime` through
/// AT_SYSINFO_EHDR). Its code reads the TSC and a data block Soli keeps up to date at
/// every system call; clocks it does not handle fall back to the real system call.
#[cfg(not(target_arch = "wasm32"))]
mod vdso {
    use super::{clock, proc};

    core::arch::global_asm!(
        r#"
.pushsection .text.soli_vdso,"ax"
.global soli_vdso_start
soli_vdso_start:
    cmp edi, 7
    ja .Lsoli_vdso_sys
    mov eax, 0xF3
    bt eax, edi
    jnc .Lsoli_vdso_sys
    lea r8, [rip + soli_vdso_data]
.Lsoli_vdso_again:
    mov r10, [r8 + 40]
    mov r9, [r8 + 16]
    test r9, r9
    jz .Lsoli_vdso_sys
    rdtsc
    shl rdx, 32
    or rax, rdx
    sub rax, [r8]
    jb .Lsoli_vdso_sys
    mul r9
    shrd rax, rdx, 32
    add rax, [r8 + 8]
    cmp rax, [r8 + 32]
    cmova rax, [r8 + 32]
    cmp r10, [r8 + 40]
    jne .Lsoli_vdso_again
    test edi, edi
    je .Lsoli_vdso_real
    cmp edi, 5
    jne .Lsoli_vdso_split
.Lsoli_vdso_real:
    add rax, [r8 + 24]
.Lsoli_vdso_split:
    xor edx, edx
    mov ecx, 1000000000
    div rcx
    mov [rsi], rax
    mov [rsi + 8], rdx
    xor eax, eax
    ret
.Lsoli_vdso_sys:
    mov eax, 228
    syscall
    ret
    .balign 8
.global soli_vdso_data
soli_vdso_data:
    .quad 0, 0, 0, 0, 0, 0
.global soli_vdso_end
soli_vdso_end:
.popsection
"#
    );

    extern "C" {
        static soli_vdso_start: u8;
        static soli_vdso_data: u8;
        static soli_vdso_end: u8;
    }

    /// Where the code goes in the page, and the code's bytes.
    const CODE_AT: usize = 384;

    fn code() -> (&'static [u8], usize) {
        unsafe {
            let s = core::ptr::addr_of!(soli_vdso_start) as usize;
            let d = core::ptr::addr_of!(soli_vdso_data) as usize;
            let e = core::ptr::addr_of!(soli_vdso_end) as usize;
            (core::slice::from_raw_parts(s as *const u8, e - s), d - s)
        }
    }

    /// Writes the vDSO (an ELF shared object with one symbol) at `dst`, the host view of
    /// user address `at` (one page).
    pub fn install(dst: *mut u8, _at: u64) {
        let (code, _) = code();
        let mut b = alloc::vec![0u8; super::PAGE as usize];
        let w16 = |b: &mut [u8], o: usize, v: u16| b[o..o + 2].copy_from_slice(&v.to_le_bytes());
        let w32 = |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let w64 = |b: &mut [u8], o: usize, v: u64| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        // ELF header.
        b[..16].copy_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        w16(&mut b, 16, 3); // ET_DYN
        w16(&mut b, 18, 62); // x86-64
        w32(&mut b, 20, 1);
        w64(&mut b, 32, 64); // e_phoff
        w16(&mut b, 52, 64); // e_ehsize
        w16(&mut b, 54, 56); // e_phentsize
        w16(&mut b, 56, 2); // e_phnum
        w16(&mut b, 58, 64); // e_shentsize
        let page = super::PAGE;
        // PT_LOAD: the whole page; PT_DYNAMIC.
        let ph = |b: &mut [u8], o: usize, ty: u32, flags: u32, off: u64, size: u64| {
            w32(b, o, ty);
            w32(b, o + 4, flags);
            w64(b, o + 8, off);
            w64(b, o + 16, off);
            w64(b, o + 24, off);
            w64(b, o + 32, size);
            w64(b, o + 40, size);
            w64(b, o + 48, if ty == 1 { page } else { 8 });
        };
        ph(&mut b, 64, 1, 5, 0, page);
        ph(&mut b, 120, 2, 4, 176, 64);
        // Dynamic section: hash, strings, symbols.
        let (hash, sym, str_) = (240u64, 264u64, 312u64);
        for (i, (tag, val)) in [(4u64, hash), (5, str_), (6, sym), (0, 0)].iter().enumerate() {
            w64(&mut b, 176 + i * 16, *tag);
            w64(&mut b, 184 + i * 16, *val);
        }
        // SysV hash: one bucket, two symbols (the null one and ours).
        w32(&mut b, 240, 1);
        w32(&mut b, 244, 2);
        w32(&mut b, 248, 1);
        // Symbol 1: __vdso_clock_gettime, global function.
        w32(&mut b, 264 + 24, 1);
        b[264 + 24 + 4] = 0x12;
        w16(&mut b, 264 + 24 + 6, 1);
        w64(&mut b, 264 + 24 + 8, CODE_AT as u64);
        w64(&mut b, 264 + 24 + 16, code.len() as u64);
        let name = b"\0__vdso_clock_gettime\0";
        b[312..312 + name.len()].copy_from_slice(name);
        b[CODE_AT..CODE_AT + code.len()].copy_from_slice(code);
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), dst, b.len()) };
    }

    /// Refreshes the running process's vDSO data when the clock's anchor moved.
    /// Also called from the timer interrupt, when it finds the program running its own code.
    pub fn sync() {
        let _ = clock::mono_ns();
        let p = proc();
        if p.vdso == 0 || p.vdso_gen == clock::gen() {
            return;
        }
        let Some(v) = clock::vdso_params() else { return };
        let (_, data) = code();
        let at = p.vdso + (CODE_AT + data) as u64;
        let mut bytes = [0u8; 48];
        for (i, x) in v.iter().enumerate() {
            bytes[i * 8..i * 8 + 8].copy_from_slice(&x.to_le_bytes());
        }
        if super::put(at, &bytes) {
            p.vdso_gen = clock::gen();
        }
    }
}

/// Where a program's time goes (test builds with ORBYT_TK_GUI_WATCH): printed every 3 s.
mod prof {
    pub static mut ON: bool = option_env!("ORBYT_TK_GUI_WATCH").is_some();
    pub static mut T0: u64 = 0;
    pub static mut NSYS: u64 = 0;
    pub static mut COUNT: [u32; 512] = [0; 512];
    pub static mut SYS_NS: [u64; 512] = [0; 512];
    pub static mut WL_NS: u64 = 0;
    pub static mut IDLE_NS: u64 = 0;
    pub static mut SNAP_NS: u64 = 0;
    pub static mut PSWITCH: u64 = 0;
    /// Soli's own time around the calls: before, after, choosing a thread, signals; and how
    /// often the scheduler found nobody to run / did not need to sleep.
    pub static mut PRE_NS: u64 = 0;
    pub static mut POST_NS: u64 = 0;
    pub static mut SCHED_NS: u64 = 0;
    pub static mut SIG_NS: u64 = 0;
    pub static mut LOOPS: u64 = 0;
    pub static mut NOSLEEP: u64 = 0;
    pub static mut TSWITCH: u64 = 0;
    /// Executable file mappings: address, length, file offset, path.
    pub static mut CODE: alloc::vec::Vec<(u64, u64, u64, alloc::string::String)> = alloc::vec::Vec::new();

    /// Where the timer ticks found each CPU: Linux code by library, kernel code by address.
    fn samples() -> alloc::string::String {
        use alloc::collections::BTreeMap;
        let v = orbyt_kernel::usermode::take_samples();
        let mut per: BTreeMap<(u8, alloc::string::String), u32> = BTreeMap::new();
        let mut kern: BTreeMap<u64, u32> = BTreeMap::new();
        let mut hot: BTreeMap<u64, u32> = BTreeMap::new();
        for x in &v {
            let cpu = (x >> 63) as u8;
            let user = x >> 62 & 1 != 0;
            let rip = x & ((1 << 62) - 1);
            let name = if user {
                *hot.entry(rip).or_default() += 1;
                let code = unsafe { &*core::ptr::addr_of!(CODE) };
                match code.iter().rev().find(|c| rip >= c.0 && rip < c.0 + c.1) {
                    Some(c) => {
                        let n = c.3.rsplit('/').next().unwrap_or("");
                        alloc::format!("{}+{:#x}", n, (rip - c.0 + c.2) & !0xFFFF)
                    }
                    None => alloc::format!("anon {:#x}", rip & !0xFFFFF),
                }
            } else {
                *kern.entry(rip & !0x3F).or_default() += 1;
                alloc::string::String::from("kernel")
            };
            *per.entry((cpu, name)).or_default() += 1;
        }
        let mut top: alloc::vec::Vec<_> = per.into_iter().collect();
        top.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        let mut t = alloc::format!(" | muestras {}:", v.len());
        for ((cpu, n), c) in top.iter().take(10) {
            t.push_str(&alloc::format!(" c{} {}={}", cpu, n, c));
        }
        let mut k: alloc::vec::Vec<_> = kern.into_iter().collect();
        k.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        t.push_str(" | kernel:");
        for (rip, c) in k.iter().take(8) {
            t.push_str(&alloc::format!(" {:#x}={}", rip, c));
        }
        // The hottest program addresses, with the code there.
        let mut h: alloc::vec::Vec<_> = hot.into_iter().collect();
        h.sort_unstable_by(|a, b| b.1.cmp(&a.1));
        t.push_str(" | programa:");
        for (rip, c) in h.iter().take(8) {
            t.push_str(&alloc::format!(" {:#x}={}", rip, c));
            if let Some(b) = super::uslice(rip.saturating_sub(4), 12) {
                t.push('[');
                for x in b {
                    t.push_str(&alloc::format!("{:02x}", x));
                }
                t.push(']');
            }
        }
        t
    }

    /// What instructions that may leave the virtual machine cost here, in TSC cycles.
    fn costs() {
        let time = |f: &dyn Fn()| {
            let t = orbyt_kernel::io::rdtsc();
            for _ in 0..64 {
                f();
            }
            (orbyt_kernel::io::rdtsc() - t) / 64
        };
        let fs = super::proc().threads[super::proc().cur].fs;
        orbyt_kernel::serial_println!(
            "[PROF] ciclos: rdtsc {} cpuid {} cpu_index {} fs_base {} mono_ns {} uptime {}",
            time(&|| { orbyt_kernel::io::rdtsc(); }),
            time(&|| { orbyt_kernel::io::cpuid(1, 0); }),
            time(&|| { core::hint::black_box(orbyt_kernel::smp::cpu_index()); }),
            time(&|| if !super::mm::on() { super::usermode::set_fs_base(fs) }),
            time(&|| { super::clock::mono_ns(); }),
            time(&|| { core::hint::black_box(super::timer::uptime_ms()); }),
        );
    }

    /// Not the HPET: in VirtualBox one read takes about 0.15 ms, and several per call slowed
    /// programs down more than anything measured here.
    pub fn now() -> u64 {
        super::clock::mono_ns()
    }
    pub fn report() {
        unsafe {
            if !ON {
                return;
            }
            let n = now();
            if T0 == 0 {
                T0 = n;
                costs();
                orbyt_kernel::usermode::SAMPLING.store(true, core::sync::atomic::Ordering::Relaxed);
                return;
            }
            let wall = n - T0;
            if wall < 3_000_000_000 {
                return;
            }
            let sys: u64 = SYS_NS.iter().sum();
            let mut top: alloc::vec::Vec<(u64, usize)> = (0..512).map(|i| (SYS_NS[i], i)).filter(|x| x.0 > 0).collect();
            top.sort_unstable_by(|a, b| b.0.cmp(&a.0));
            let mut t = alloc::string::String::new();
            for (ns, i) in top.iter().take(8) {
                t.push_str(&alloc::format!(" #{}x{}={}ms", i, COUNT[*i], ns / 1_000_000));
            }
            let ms = |v: u64| v / 1_000_000;
            orbyt_kernel::serial_println!(
                "[PROF] {} ms: usuario {} ms, llamadas {} ({} ms), wayland {} ms, espera {} ms, copias {} ms, cambios proc {} hilo {} |{}",
                ms(wall),
                ms(wall.saturating_sub(sys + WL_NS + PRE_NS + POST_NS + SCHED_NS + SIG_NS)),
                NSYS,
                ms(sys),
                ms(WL_NS),
                ms(IDLE_NS),
                ms(SNAP_NS),
                PSWITCH,
                TSWITCH,
                t
            );
            orbyt_kernel::serial_println!(
                "[PROF] soli: antes {} ms, después {} ms, planificar {} ms (incluye espera y copias), señales {} ms, vueltas {} sin dormir {}, ticks atrasados {} us, ventanas: {} parciales {} enteras, en pantalla {} sueltas {} completas",
                ms(PRE_NS), ms(POST_NS), ms(SCHED_NS), ms(SIG_NS), LOOPS, NOSLEEP, super::clock::late_us(),
                super::wl::PARTIAL.swap(0, core::sync::atomic::Ordering::Relaxed), super::wl::WHOLE.swap(0, core::sync::atomic::Ordering::Relaxed),
                super::wl::SHOWN.swap(0, core::sync::atomic::Ordering::Relaxed), super::wl::COMPOSED.swap(0, core::sync::atomic::Ordering::Relaxed)
            );
            {
                static mut NET: (u64, u64) = (0, 0);
                let (tx, rx, _, _) = orbyt_kernel::net::e1000::stats();
                orbyt_kernel::serial_println!("[PROF] red: {} recibidos, {} enviados, {} perdidos", rx - NET.1, tx - NET.0, orbyt_kernel::net::e1000::missed());
                NET = (tx, rx);
            }
            PRE_NS = 0;
            POST_NS = 0;
            SCHED_NS = 0;
            SIG_NS = 0;
            LOOPS = 0;
            NOSLEEP = 0;
            orbyt_kernel::serial_println!("[PROF]{} | libres {} MiB", samples(), orbyt_kernel::memory::free_bytes() >> 20);
            T0 = n;
            NSYS = 0;
            COUNT = [0; 512];
            SYS_NS = [0; 512];
            WL_NS = 0;
            IDLE_NS = 0;
            SNAP_NS = 0;
            PSWITCH = 0;
            TSWITCH = 0;
        }
    }
}

/// The timer interrupted the program's own code: its clock data is brought up to date (a
/// long stretch without system calls would stop its clock at the anchor's limit).
fn user_tick() {
    if unsafe { CUR } != NONE {
        vdso::sync();
    }
}

/// The windows' server gets its turn every few milliseconds.
fn service_windows() {
    if wl::active() {
        let now = timer::uptime_ms();
        let last = g!(WL_LAST);
        if now >= *last + 4 {
            *last = now;
            wl::tick();
        }
    }
}

/// With `own_memory`: ends what is left once the user stopped the program or its first
/// process ended. First kindly (SIGTERM lets Wine's server save the registry), then not.
fn check_stop() {
    let now = timer::uptime_ms();
    if END_WINDOWS.swap(false, core::sync::atomic::Ordering::Relaxed) {
        end_tasks(|p| p.exe.ends_with("wineserver"));
    }
    let stop = STOPPING.load(core::sync::atomic::Ordering::Relaxed);
    let end = *g!(ROOT_END);
    if stop == 0 && end == 0 {
        return;
    }
    if stop == 1 {
        STOPPING.store(now.max(2), core::sync::atomic::Ordering::Relaxed);
        let roots: Vec<i64> = ROOTS.lock().iter().filter(|r| !r.1.ends_with("wsoli/iniciar")).map(|r| r.0).collect();
        end_tasks(|p| p.exe.ends_with("wineserver") || roots.contains(&p.pid));
        return;
    }
    if (stop > 1 && now > stop + 6000) || (stop == 0 && end != 0 && now > end + 15_000 && !wl::active()) {
        usermode::exit_program(*g!(ROOT_CODE));
    }
}

/// Asks the processes `which` picks to end.
fn end_tasks(which: impl Fn(&Proc) -> bool) {
    for i in (0..tasks().len()).rev() {
        if i < tasks().len() && which(&tasks()[i]) {
            signal_task(i, 15);
        }
    }
}

static END_WINDOWS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Ends the Windows programs; Linux ones go on.
pub fn end_windows() {
    END_WINDOWS.store(true, core::sync::atomic::Ordering::Relaxed);
}

static STOPPING: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub(crate) fn syscall(nr: u64, f: &mut SysFrame) -> i64 {
    if mm::on() {
        mm::entered(nr);
        let r = if nr == orbyt_kernel::space::FAULT { mm::on_fault(f) } else { one_syscall(nr, f) };
        return mm::settle(f, r);
    }
    one_syscall(nr, f)
}

/// One system call of the running thread. Returns the result for the thread that runs then.
fn one_syscall(nr: u64, f: &mut SysFrame) -> i64 {
    if mm::on() {
        check_stop();
        join_waiting();
    }
    let pon = unsafe { prof::ON };
    let tp = if pon { prof::now() } else { 0 };
    vdso::sync();
    extra::fire_timers();
    wake_due(false);
    if pon {
        unsafe { prof::PRE_NS += prof::now() - tp };
    }
    if wl::active() {
        let now = timer::uptime_ms();
        let last = g!(WL_LAST);
        if now >= *last + 4 {
            *last = now;
            let t = if pon { prof::now() } else { 0 };
            wl::tick();
            if pon {
                unsafe { prof::WL_NS += prof::now() - t };
            }
        }
    }
    let t0 = if pon { prof::now() } else { 0 };
    let mut r = syscall_inner(nr, f);
    // The call may have slept (the TSC can stand still meanwhile): fresh clock data.
    vdso::sync();
    if pon {
        unsafe {
            let i = (nr as usize).min(511);
            prof::NSYS += 1;
            prof::COUNT[i] += 1;
            prof::SYS_NS[i] += prof::now() - t0;
        }
        prof::report();
    }
    let tp = if pon { prof::now() } else { 0 };
    syslog_push(nr, f, r);
    let ts = if pon { prof::now() } else { 0 };
    if pon {
        unsafe { prof::POST_NS += ts - tp };
    }
    if r == WOULD_BLOCK {
        let (key, deadline) = *g!(BLOCK_KEY);
        r = block(f, nr, key, deadline);
    } else if unsafe { CUR } != NONE {
        // Time slice: a thread that ran long enough lets the others of its process run.
        let p = proc();
        if mm::on() {
            if timer::uptime_ms().saturating_sub(p.slice_start) >= SLICE_MS && mm::others_runnable() {
                r = switch_thread(f, TState::Runnable, r);
            }
        } else if p.threads.len() > 1
            && timer::uptime_ms().saturating_sub(p.slice_start) >= SLICE_MS
            && p.threads.iter().any(|t| t.state == TState::Runnable)
        {
            r = switch_thread(f, TState::Runnable, r);
        }
    }
    if !pon {
        return deliver_signals(f, r);
    }
    let td = prof::now();
    unsafe { prof::SCHED_NS += td - ts };
    let r = deliver_signals(f, r);
    unsafe { prof::SIG_NS += prof::now() - td };
    r
}

fn syscall_inner(nr: u64, f: &mut SysFrame) -> i64 {
    let a = [f.rdi, f.rsi, f.rdx, f.r10, f.r8, f.r9];
    let r = match nr {
        0 => sys_read(a[0], a[1], a[2]),
        1 => sys_write(a[0], a[1], a[2]),
        2 => with_cloexec(sys_openat(AT_FDCWD as u64, a[0], a[1], a[2]), a[1] & 0x80000 != 0),
        3 => sys_close(a[0]),
        4 => sys_stat(AT_FDCWD, a[0], a[1], 0),
        5 => sys_fstat(a[0], a[1]),
        6 => sys_stat(AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW),
        7 => sys_poll(a[0], a[1], a[2] as i32 as i64),
        8 => sys_lseek(a[0], a[1] as i64, a[2]),
        9 => sys_mmap(a[0], a[1], a[2], a[3], a[4] as i64, a[5]),
        10 => sys_mprotect(a[0], a[1], a[2]),
        11 => sys_munmap(a[0], a[1]),
        12 => sys_brk(a[0]),
        13 => sys_sigaction(a[0], a[1], a[2]),
        14 => sys_sigprocmask(a[0], a[1], a[2]),
        15 => return sys_sigreturn(f),
        127 => {
            let p = proc();
            if put(a[0], &(p.pending | p.threads[p.cur].pending).to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        130 => sys_sigsuspend(a[0]),
        22 => sys_pipe2(a[0], 0),
        293 => sys_pipe2(a[0], a[1]),
        57 | 58 => return sys_fork(f, 0, 0, 0, 0, 0),
        247 => sys_waitid(a[0], a[1], a[2], a[3]),
        436 => sys_close_range(a[0], a[1], a[2]),
        16 => sys_ioctl(a[0], a[1], a[2]),
        17 => sys_pread(a[0], a[1], a[2], a[3]),
        18 => sys_pwrite(a[0], a[1], a[2], a[3]),
        19 => sys_readv(a[0], a[1], a[2]),
        20 => sys_writev(a[0], a[1], a[2]),
        21 => sys_access(AT_FDCWD, a[0]),
        23 | 270 => {
            // select / pselect6
            let ms = match (a[4], nr) {
                (0, _) => None,
                (t, 23) => get_u64(t).zip(get_u64(t + 8)).map(|(s, us)| s.saturating_mul(1000).saturating_add(us.div_ceil(1000))),
                (t, _) => read_timespec_ms(t),
            };
            match ms {
                None if a[4] != 0 => -EFAULT,
                // Only to sleep: Windows programs' Sleep() is this.
                Some(ms) if ms > 0 && (a[0] == 0 || a[1] | a[2] | a[3] == 0) => return sys_sleep_ms(f, ms, 0),
                _ => sys_select(a[0], [a[1], a[2], a[3]], ms.map_or(-1, |m| m.min(i64::MAX as u64) as i64)),
            }
        }
        24 => {
            if proc().alive() > 1 || mm::on() {
                return switch_thread(f, TState::Runnable, 0);
            }
            0
        }
        25 if mm::on() => mm::mremap(a[0], a[1], a[2], a[3], a[4]),
        25 => sys_mremap(a[0], a[1], a[2], a[3]),
        27 if mm::on() => mm::mincore(a[0], a[1], a[2]),
        131 if mm::on() => mm::sigaltstack(a[0], a[1]),
        154 if mm::on() => mm::modify_ldt(a[0], a[1], a[2]),
        205 if mm::on() => mm::set_thread_area(a[0]),
        310 if mm::on() => mm::vm_rw(a, false),
        311 if mm::on() => mm::vm_rw(a, true),
        158 if mm::on() => mm::arch_prctl(a[0], a[1]),
        26 => sys_msync(a[0], a[1]),
        28 => sys_madvise(a[0], a[1], a[2]),
        29 => sys_shmget(a[0] as i32, a[1], a[2]),
        30 => sys_shmat(a[0], a[1], a[2]),
        31 => sys_shmctl(a[0], a[1], a[2]),
        67 => sys_shmdt(a[0]),
        213 => sys_epoll_create(0),
        291 => sys_epoll_create(a[0]),
        233 => sys_epoll_ctl(a[0], a[1], a[2], a[3]),
        232 | 281 => sys_epoll_wait(a[0], a[1], a[2], a[3] as i32 as i64),
        441 => {
            let t = if a[3] == 0 { -1 } else { read_timespec_ms(a[3]).map(|m| m as i64).unwrap_or(0) };
            sys_epoll_wait(a[0], a[1], a[2], t)
        }
        284 => sys_eventfd(a[0], 0),
        290 => sys_eventfd(a[0], a[1]),
        319 => sys_memfd_create(a[0], a[1]),
        32 => sys_dup(a[0], 0),
        33 => sys_dup2(a[0], a[1]),
        34 => {
            let p = proc();
            if (p.pending | p.threads[p.cur].pending) & !p.threads[p.cur].mask != 0 {
                -EINTR
            } else {
                would_block(KEY_SIG | p.pid as u64, None)
            }
        }
        35 => match read_timespec_ms(a[0]) {
            Some(ms) => return sys_sleep_ms(f, ms, a[1]),
            None => -EFAULT,
        },
        37 => extra::alarm(a[0]),
        36 => extra::getitimer(a[0], a[1]),
        38 => extra::setitimer(a[0], a[1], a[2]),
        // Timers, signals and watches as descriptors; waiting for signals; POSIX timers.
        283 => extra::timerfd_create(a[0], a[1]),
        286 => extra::timerfd_settime(a[0], a[1], a[2], a[3]),
        287 => extra::timerfd_gettime(a[0], a[1]),
        282 => extra::signalfd(a[0] as i64, a[1], 0),
        289 => extra::signalfd(a[0] as i64, a[1], a[3]),
        253 => extra::inotify_init(0),
        294 => extra::inotify_init(a[0]),
        254 => extra::inotify_add_watch(a[0], a[1], a[2]),
        128 => extra::sigtimedwait(a[0], a[1], a[2]),
        129 => sys_kill(a[0] as i64, a[1]),
        297 => sys_tkill(a[1], a[2]),
        222 => extra::timer_create(a[0], a[1], a[2]),
        223 => extra::timer_settime(a[0], a[1], a[2], a[3]),
        224 => extra::timer_gettime(a[0], a[1]),
        225 => extra::timer_getoverrun(a[0]),
        226 => extra::timer_delete(a[0]),
        // Vectored, batched and copying I/O.
        295 => extra::rwv(f, false, a[0], a[1], a[2], a[3] as i64),
        296 => extra::rwv(f, true, a[0], a[1], a[2], a[3] as i64),
        327 => extra::rwv(f, false, a[0], a[1], a[2], a[3] as i64),
        328 => extra::rwv(f, true, a[0], a[1], a[2], a[3] as i64),
        299 => extra::mmsg(f, false, a[0], a[1], a[2], a[3]),
        307 => extra::mmsg(f, true, a[0], a[1], a[2], a[3]),
        326 => extra::copy_file_range(f, a[0], a[1], a[2], a[3], a[4]),
        78 => extra::getdents_old(f, a[0], a[1], a[2]),
        40 => sys_sendfile(a[0], a[1], a[2], a[3]),
        39 => proc().pid,
        186 => {
            let p = proc();
            p.tid_of(p.cur)
        }
        56 => return sys_clone(f, a[0], a[1], a[2], a[3], a[4]),
        435 => -ENOSYS, // clone3: callers fall back to clone
        41 => sys_socket(a[0], a[1], a[2]),
        42 => sys_connect(a[0], a[1], a[2]),
        43 => sys_accept(a[0], a[1], a[2], 0),
        288 => sys_accept(a[0], a[1], a[2], a[3]),
        44 => sys_sendto(a[0], a[1], a[2], a[3], a[4], a[5]),
        45 => sys_recvfrom(a[0], a[1], a[2], a[3], a[4], a[5]),
        46 => sys_sendmsg(a[0], a[1], a[2]),
        47 => sys_recvmsg(a[0], a[1], a[2]),
        48 => sys_shutdown(a[0], a[1]),
        49 => sys_bind(a[0], a[1], a[2]),
        50 => sys_listen(a[0]),
        51 => sys_sockname(a[0], a[1], a[2], false),
        52 => sys_sockname(a[0], a[1], a[2], true),
        53 => sys_socketpair(a[0], a[1], a[2], a[3]),
        54 => match sock(a[0]) {
            Ok(h) => {
                if (a[1], a[2]) == (1, 16) {
                    // SO_PASSCRED
                    let Some(v) = uslice(a[3], 4) else { return -EFAULT };
                    if let Handle::Unix(s) = &mut *h.borrow_mut() {
                        s.passcred = v.iter().any(|&b| b != 0);
                    }
                }
                if let Handle::Inet(s) = &mut *h.borrow_mut() {
                    let on = uslice(a[3], 4).is_some_and(|v| v.iter().any(|&b| b != 0));
                    match (a[1], a[2]) {
                        (1, 2 | 15) => s.reuse = on, // SO_REUSEADDR, SO_REUSEPORT
                        (41, 26) => s.v6only = on && s.v6,
                        _ => {}
                    }
                }
                0 // the rest: accepted
            }
            Err(e) => e,
        },
        55 => sys_getsockopt(a[0], a[1], a[2], a[3], a[4]),
        59 => sys_execve(f, AT_FDCWD, a[0], a[1], a[2]),
        60 => return sys_exit_thread(f, (a[0] & 0xFF) as i64),
        231 => return exit_process(f, ((a[0] & 0xFF) << 8) as i32),
        61 => sys_wait4(a[0] as i32 as i64, a[1], a[2], a[3]),
        62 => sys_kill(a[0] as i32 as i64, a[1]),
        200 => sys_tkill(a[0], a[1]),
        234 => sys_tkill(a[1], a[2]),
        63 => sys_uname(a[0]),
        72 => match sys_fcntl(a[0], a[1], a[2]) {
            r if r == -EAGAIN && a[1] == 7 => block(f, nr, KEY_LOCK, None),
            r => r,
        },
        74 | 75 => sys_fsync(a[0]),
        73 | 162 => 0, // flock, sync
        76 => sys_truncate(a[0], a[1]),
        77 => sys_ftruncate(a[0], a[1]),
        221 => 0, // fadvise64: only a hint
        285 => {
            // fallocate: the file grows to cover the range
            let h = match proc().handle(a[0]) {
                Ok(h) => h,
                Err(e) => return e,
            };
            let end = a[2].saturating_add(a[3]) as usize;
            let mut hb = h.borrow_mut();
            match &mut *hb {
                Handle::File(f) if f.write => {
                    if f.data.len() < end && a[1] & 0x1 == 0 {
                        if !grow(&mut f.data, end) {
                            return -EFBIG;
                        }
                        f.dirty = !f.hpath.is_empty();
                    }
                    0
                }
                Handle::File(_) => -EBADF,
                _ => -ENODEV,
            }
        }
        79 => sys_getcwd(a[0], a[1]),
        80 => sys_chdir(a[0]),
        81 => sys_fchdir(a[0]),
        82 => sys_renameat(AT_FDCWD, a[0], AT_FDCWD, a[1]),
        83 => sys_mkdirat(AT_FDCWD, a[0], a[1]),
        84 => sys_unlinkat(AT_FDCWD, a[0], AT_REMOVEDIR),
        85 => sys_openat(AT_FDCWD as u64, a[0], 0x241, a[1]), // creat
        86 => sys_linkat(AT_FDCWD, a[0], AT_FDCWD, a[1], 0),
        87 => sys_unlinkat(AT_FDCWD, a[0], 0),
        88 => sys_symlinkat(a[0], AT_FDCWD, a[1]),
        89 => sys_readlinkat(AT_FDCWD, a[0], a[1], a[2]),
        90 => sys_chmodat(AT_FDCWD, a[0], a[1]),
        91 => sys_fchmod(a[0], a[1]),
        268 | 452 => sys_chmodat(a[0] as i64, a[1], a[2]),
        // chown and utime: nothing to keep, but the file must be there (`touch` makes it if not).
        93 => 0,
        92 | 132 | 235 => is_there(AT_FDCWD, a[0], true),
        94 => is_there(AT_FDCWD, a[0], false),
        260 => is_there(a[0] as i32 as i64, a[1], a[4] & 0x100 == 0),
        280 | 261 if a[1] == 0 => 0,
        280 => is_there(a[0] as i32 as i64, a[1], a[3] & 0x100 == 0),
        261 => is_there(a[0] as i32 as i64, a[1], true),
        95 => 0o022,                                             // umask
        96 => sys_gettimeofday(a[0]),
        97 => sys_prlimit(a[0], 0, a[1]),
        98 => {
            if let Some(d) = uslice_mut(a[1], 144) {
                d.fill(0);
            }
            0
        }
        99 => sys_sysinfo(a[0]),
        100 => {
            let t = (timer::uptime_ms() / 10) as i64;
            if a[0] != 0 {
                if let Some(d) = uslice_mut(a[0], 32) {
                    d.fill(0);
                }
            }
            t
        }
        102 | 104 | 107 | 108 => 0, // getuid, getgid, geteuid, getegid: root
        105 | 106 | 113 | 114 | 116 | 117 | 119 => 0,
        109 => sys_setpgid(a[0] as i64, a[1] as i64),
        110 => match proc().ppid {
            0 => 1,
            pp => pp,
        },
        111 => proc().pgid,
        112 => {
            let p = proc();
            p.pgid = p.pid;
            p.pid
        }
        121 => {
            if a[0] == 0 {
                proc().pgid
            } else {
                tasks().iter().find(|t| t.pid == a[0] as i64).map(|t| t.pgid).unwrap_or(-ESRCH)
            }
        }
        124 => *g!(ROOT_PID),
        115 => 0,
        118 | 120 => {
            for p in [a[0], a[1], a[2]] {
                if p != 0 {
                    put(p, &0u32.to_le_bytes());
                }
            }
            0
        }
        125 | 126 => 0, // capget/capset
        131 => {
            if a[1] != 0 {
                if let Some(d) = uslice_mut(a[1], 24) {
                    d.fill(0);
                    d[8..12].copy_from_slice(&2u32.to_le_bytes()); // SS_DISABLE
                }
            }
            0
        }
        135 => 0, // personality
        137 | 138 => sys_statfs(a[1]),
        157 => {
            // prctl: PR_SET_NAME is noted in test builds (crash reports name the thread).
            if a[0] == 15 && option_env!("ORBYT_TK_GUI_WATCH").is_some() {
                if let Some(b) = uslice(a[1], 16) {
                    let n = b.iter().position(|&c| c == 0).unwrap_or(16);
                    let p = proc();
                    orbyt_kernel::serial_println!("[SOLI] hilo {} se llama {}", p.threads[p.cur].tid, String::from_utf8_lossy(&b[..n]));
                }
            }
            0
        }
        158 => sys_arch_prctl(a[0], a[1]),
        160 => sys_prlimit(a[0], a[1], 0),
        201 => {
            let t = (clock::real_ns() / 1_000_000_000) as i64;
            if a[0] != 0 {
                put(a[0], &t.to_le_bytes());
            }
            t
        }
        202 => return sys_futex(f, a[0], a[1], a[2], a[3], a[4]),
        203 => 0,
        // Priorities and scheduling policy: one policy (SCHED_OTHER, nice 0) for everyone;
        // asking to change it is accepted (it changes nothing), asking about it says so.
        140 => 20,     // getpriority: 20 - nice
        141 | 142 => 0, // setpriority, sched_setparam
        143 => {
            // sched_getparam: priority 0
            if a[1] != 0 {
                put(a[1], &0i32.to_le_bytes());
            }
            0
        }
        144 => 0,        // sched_setscheduler
        145 => 0,        // sched_getscheduler: SCHED_OTHER
        146 | 147 => 0,  // sched_get_priority_max / _min (SCHED_OTHER: 0)
        148 => {
            // sched_rr_get_interval: 100 ms
            if a[1] != 0 {
                put(a[1], &[0u64.to_le_bytes(), 100_000_000u64.to_le_bytes()].concat());
            }
            0
        }
        204 => {
            let n = a[1].min(8);
            if let Some(d) = uslice_mut(a[2], n) {
                d.fill(0);
                if n > 0 {
                    // With own memory, its threads may run on several cores.
                    d[0] = if mm::on() { ((1u32 << (1 + orbyt_kernel::space::crew::count())) - 1) as u8 } else { 1 };
                }
            }
            8
        }
        217 => sys_getdents64(a[0], a[1], a[2]),
        218 => {
            let p = proc();
            let c = p.cur;
            p.threads[c].clear_tid = a[0];
            p.tid_of(c)
        }
        228 => sys_clock_gettime(a[0], a[1]),
        229 => {
            if a[1] != 0 {
                let mut b = [0u8; 16];
                b[8..].copy_from_slice(&1_000_000i64.to_le_bytes());
                put(a[1], &b);
            }
            0
        }
        230 => {
            if a[1] & 1 != 0 {
                // TIMER_ABSTIME: sleep until a moment of the same clock
                let Some(ms) = abs_left_ms(a[0], a[2]) else { return -EFAULT };
                return sys_sleep_ms(f, ms, 0);
            } else {
                match read_timespec_ms(a[2]) {
                    Some(ms) => return sys_sleep_ms(f, ms, a[3]),
                    None => -EFAULT,
                }
            }
        }
        257 => with_cloexec(sys_openat(a[0], a[1], a[2], a[3]), a[2] & 0x80000 != 0),
        258 => sys_mkdirat(a[0] as i64, a[1], a[2]),
        262 => sys_stat(a[0] as i64, a[1], a[2], a[3]),
        263 => sys_unlinkat(a[0] as i64, a[1], a[2]),
        264 | 316 => sys_renameat(a[0] as i64, a[1], a[2] as i64, a[3]),
        265 => sys_linkat(a[0] as i64, a[1], a[2] as i64, a[3], a[4]),
        266 => sys_symlinkat(a[0], a[1] as i64, a[2]),
        267 => sys_readlinkat(a[0] as i64, a[1], a[2], a[3]),
        269 | 439 => sys_access(a[0] as i64, a[1]),
        271 => {
            let t = if a[2] == 0 { -1 } else { read_timespec_ms(a[2]).map(|m| m as i64).unwrap_or(0) };
            sys_poll(a[0], a[1], t)
        }
        273 => 0, // set_robust_list
        292 => {
            let r = sys_dup3(a[0], a[1]);
            with_cloexec(r, a[2] & 0x80000 != 0)
        }
        302 => sys_prlimit(a[1], a[2], a[3]),
        309 => {
            if a[0] != 0 {
                put(a[0], &0u32.to_le_bytes());
            }
            if a[1] != 0 {
                put(a[1], &0u32.to_le_bytes());
            }
            0
        }
        318 => {
            let n = a[1].min(1 << 20);
            match uslice_mut(a[0], n) {
                Some(d) => {
                    orbyt_kernel::random::fill(d);
                    n as i64
                }
                None => -EFAULT,
            }
        }
        322 => sys_execve(f, a[0] as i64, a[1], a[2], a[3]),
        324 if mm::on() => mm::membarrier(a[0]),
        332 | 334 | 324 => -ENOSYS, // statx, rseq, membarrier: callers fall back quietly
        _ => extra::simple(nr, a).unwrap_or_else(|| missing(nr)),
    };
    r
}

/// A file mapped shared keeps its newest bytes in the segment's memory block: read() and
/// pread() see them too.
fn block_of(ino: u64) -> Option<u64> {
    if ino == 0 {
        return None;
    }
    segs().iter().find(|(_, s)| s.block != 0 && s.ino == ino).map(|(&k, _)| k)
}

/// Bytes `off..end` of `f` as its shared mapping has them (stores through the mapping).
fn block_read(f: &mut OpenFile, off: usize, end: usize) {
    let Some(id) = block_of(f.ino) else { return };
    let s = &segs()[&id];
    let e = end.min(f.data.len()).min(s.blen as usize);
    if off < e {
        let mem = unsafe { core::slice::from_raw_parts(s.block as *const u8, s.blen as usize) };
        f.data[off..e].copy_from_slice(&mem[off..e]);
    }
}

/// write()/pwrite() of `off..end` reach the file's shared mapping (SQLite reads its
/// database through mmap and writes it with pwrite).
fn block_write(f: &OpenFile, off: usize, end: usize) {
    let Some(id) = block_of(f.ino) else { return };
    seg_block(id, f.data.len() as u64);
    let s = &segs()[&id];
    let e = end.min(f.data.len()).min(s.blen as usize);
    if off < e {
        let mem = unsafe { core::slice::from_raw_parts_mut(s.block as *mut u8, s.blen as usize) };
        mem[off..e].copy_from_slice(&f.data[off..e]);
    }
}

fn sys_read(fd: u64, buf: u64, len: u64) -> i64 {
    let len = clamp_len(buf, len.min(IO_MAX));
    let Some(dst) = uslice_mut(buf, len) else { return -EFAULT };
    let p = proc();
    let h = match p.handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    match &mut *h {
        Handle::Tty(_) => {
            let (input, pos) = (g!(STDIN), g!(STDIN_POS));
            let rest = &input[(*pos).min(input.len())..];
            let n = rest.len().min(dst.len());
            dst[..n].copy_from_slice(&rest[..n]);
            *pos += n;
            let _ = &p;
            n as i64
        }
        Handle::Pipe(e) => pipe_read(e, dst),
        Handle::EventFd(ev) => eventfd_read(ev, dst),
        Handle::Nt(_) => -EINVAL,
        Handle::TimerFd(t) => extra::timerfd_read(t, dst),
        Handle::SignalFd(sf) => extra::signalfd_read(sf, dst),
        Handle::Inotify(i) => extra::inotify_read(i),
        Handle::SndCtl | Handle::Pcm(_) => -EINVAL,
        Handle::Cam(c) => c.read(dst),
        Handle::Kit(k) => k.read(dst),
        Handle::Epoll(_) => -EINVAL,
        sk @ (Handle::Unix(_) | Handle::Inet(_) | Handle::Netlink(_)) => match sock_recv(sk, dst.len(), 0) {
            Ok(g) => {
                dst[..g.data.len()].copy_from_slice(&g.data);
                g.data.len() as i64
            }
            Err(e) => e,
        },
        Handle::Null => 0,
        Handle::Zero => {
            dst.fill(0);
            len as i64
        }
        Handle::Random => {
            orbyt_kernel::random::fill(dst);
            len as i64
        }
        Handle::File(f) => {
            let (o, e) = (f.pos.min(f.data.len()), f.pos.saturating_add(dst.len()));
            block_read(f, o, e);
            let rest = &f.data[f.pos.min(f.data.len())..];
            let n = rest.len().min(dst.len());
            dst[..n].copy_from_slice(&rest[..n]);
            f.pos += n;
            n as i64
        }
        Handle::Dir(_) => -EISDIR,
    }
}

fn sys_pread(fd: u64, buf: u64, len: u64, off: u64) -> i64 {
    let Some(dst) = uslice_mut(buf, clamp_len(buf, len.min(IO_MAX))) else { return -EFAULT };
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    match &mut *h {
        Handle::File(f) => {
            let off = (off as usize).min(f.data.len());
            block_read(f, off, off.saturating_add(dst.len()));
            let rest = &f.data[off..];
            let n = rest.len().min(dst.len());
            let done = if mm::on() { mm::place(f, buf, n as u64, off as u64) as usize } else { 0 };
            dst[done..n].copy_from_slice(&rest[done..n]);
            n as i64
        }
        Handle::Dir(_) => -EISDIR,
        _ => -ESPIPE,
    }
}

fn write_to(h: &mut Handle, src: &[u8]) -> i64 {
    match h {
        Handle::Tty(_) => {
            usermode::push_output(src);
            src.len() as i64
        }
        Handle::Null | Handle::Zero | Handle::Random => src.len() as i64,
        Handle::File(f) => {
            if !f.write {
                return -EBADF;
            }
            if f.append {
                f.pos = f.data.len();
            }
            let end = f.pos.saturating_add(src.len());
            if !grow(&mut f.data, end) {
                return -EFBIG;
            }
            let start = f.pos;
            f.data[f.pos..end].copy_from_slice(src);
            f.pos = end;
            f.dirty = true;
            spread(f, start, end);
            block_write(f, start, end);
            src.len() as i64
        }
        Handle::Dir(_) => -EISDIR,
        Handle::Pipe(e) => pipe_write(e, src),
        Handle::EventFd(ev) => eventfd_write(ev, src),
        Handle::TimerFd(_) | Handle::SignalFd(_) | Handle::Inotify(_) | Handle::Nt(_) => -EINVAL,
        Handle::Epoll(_) | Handle::SndCtl | Handle::Pcm(_) | Handle::Cam(_) => -EINVAL,
        Handle::Kit(k) => k.write(src),
        sk @ (Handle::Unix(_) | Handle::Inet(_) | Handle::Netlink(_)) => sock_send(sk, src, Vec::new(), None, 0),
    }
}

fn sys_write(fd: u64, buf: u64, len: u64) -> i64 {
    let Some(src) = uslice(buf, len.min(IO_MAX)) else { return -EFAULT };
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let r = write_to(&mut h.borrow_mut(), src);
    r
}

fn sys_pwrite(fd: u64, buf: u64, len: u64, off: u64) -> i64 {
    let Some(src) = uslice(buf, len.min(IO_MAX)) else { return -EFAULT };
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    match &mut *h {
        Handle::File(f) if f.write => {
            let off = off as usize;
            let end = off.saturating_add(src.len());
            if !grow(&mut f.data, end) {
                return -EFBIG;
            }
            f.data[off..end].copy_from_slice(src);
            f.dirty = true;
            spread(f, off, end);
            block_write(f, off, end);
            src.len() as i64
        }
        Handle::File(_) => -EBADF,
        _ => -ESPIPE,
    }
}

/// sendfile: copies from a file to another descriptor inside the kernel.
fn sys_sendfile(out_fd: u64, in_fd: u64, offp: u64, count: u64) -> i64 {
    let p = proc();
    let (src, dst) = match (p.handle(in_fd), p.handle(out_fd)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    if Rc::ptr_eq(&src, &dst) {
        return -EINVAL;
    }
    let (chunk, start): (Vec<u8>, usize) = {
        let s = src.borrow();
        let Handle::File(f) = &*s else { return -EINVAL };
        let start = if offp != 0 {
            match get_u64(offp) {
                Some(o) => o as usize,
                None => return -EFAULT,
            }
        } else {
            f.pos
        };
        let start = start.min(f.data.len());
        let n = (f.data.len() - start).min(count.min(16 << 20) as usize);
        (f.data[start..start + n].to_vec(), start)
    };
    let r = write_to(&mut dst.borrow_mut(), &chunk);
    // Only what the other side took counts: a full pipe or socket takes less, or nothing yet.
    if r > 0 {
        let end = start + r as usize;
        if offp != 0 {
            put(offp, &(end as u64).to_le_bytes());
        } else if let Handle::File(f) = &mut *src.borrow_mut() {
            f.pos = end;
        }
    }
    r
}

fn iovecs(iov: u64, cnt: u64) -> Option<Vec<(u64, u64)>> {
    let mut v = Vec::new();
    for i in 0..cnt.min(1024) {
        v.push((get_u64(iov + i * 16)?, get_u64(iov + i * 16 + 8)?));
    }
    Some(v)
}

fn sys_readv(fd: u64, iov: u64, cnt: u64) -> i64 {
    let Some(v) = iovecs(iov, cnt) else { return -EFAULT };
    let mut total = 0i64;
    for (b, l) in v {
        if l == 0 {
            continue;
        }
        let n = sys_read(fd, b, l);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total += n;
        if (n as u64) < l {
            break;
        }
    }
    total
}

fn sys_writev(fd: u64, iov: u64, cnt: u64) -> i64 {
    let Some(v) = iovecs(iov, cnt) else { return -EFAULT };
    let mut total = 0i64;
    for (b, l) in v {
        if l == 0 {
            continue;
        }
        let n = sys_write(fd, b, l);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total += n;
        if (n as u64) < l {
            break; // what follows would go in the place of what is missing
        }
    }
    total
}

fn sys_openat(dirfd: u64, path: u64, flags: u64, _mode: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let follow = flags & 0x20000 == 0; // O_NOFOLLOW
    let lp = match p.lookup(dirfd as i64, &path, follow) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let acc = flags & 3;
    let (creat, excl, trunc, append, directory) =
        (flags & 0x40 != 0, flags & 0x80 != 0, flags & 0x200 != 0, flags & 0x400 != 0, flags & 0x10000 != 0);
    let handle = match lp.as_str() {
        "/dev/null" => Some(Handle::Null),
        ntsync::DEVICE if mm::on() => Some(Handle::Nt(ntsync::NtFd::Device)),
        "/dev/zero" => Some(Handle::Zero),
        "/dev/urandom" | "/dev/random" => Some(Handle::Random),
        "/dev/tty" | "/dev/console" => Some(Handle::Tty(3)),
        "/dev/stdin" => Some(Handle::Tty(0)),
        "/dev/stdout" => Some(Handle::Tty(1)),
        "/dev/stderr" => Some(Handle::Tty(2)),
        kits::DEVICE => Some(Handle::Kit(kits::KitFd::default())),
        cam::DEVICE if cam::is_device(&lp) => match cam::open(flags & 0x800 != 0) {
            Some(h) => Some(h),
            None => return -EBUSY,
        },
        _ => snd::open(&lp, flags & 0x800 != 0),
    };
    if let Some(h) = handle {
        return p.add_fd(h, 0);
    }
    if let Some(data) = virtual_file(&lp) {
        if acc != 0 {
            return -EACCES;
        }
        return p.add_fd(
            Handle::File(OpenFile { lpath: lp, hpath: String::new(), data: data.into(), pos: 0, write: false, append: false, dirty: false, nonblock: flags & 0x800 != 0, ino: new_id() as u64 }),
            0,
        );
    }
    match p.kind(&lp) {
        Some(Kind::Dir) => {
            if acc != 0 {
                return -EISDIR;
            }
            p.add_fd(Handle::Dir(OpenDir { lpath: lp, entries: None, pos: 0 }), 0)
        }
        Some(Kind::Link(_)) => -ELOOP,
        Some(Kind::CharDev) => p.add_fd(Handle::Null, 0),
        Some(Kind::File(_)) => {
            if directory {
                return -ENOTDIR;
            }
            if creat && excl {
                return -EEXIST;
            }
            let h = host_path(&lp);
            let mut data = match open_data(&h).map(Ok).unwrap_or_else(|| fs::read_shared(&h).map(Bytes)) {
                Ok(d) => d,
                Err(_) => return -EACCES,
            };
            let write = acc != 0;
            if write && fs::is_system_path(&h) {
                return -EACCES;
            }
            let mut dirty = false;
            if trunc && write {
                data = Bytes::default();
                dirty = true;
                file_peers(&h, |o| {
                    o.data = Bytes::default();
                    o.dirty = true;
                });
            }
            let ino = file_ino(&h);
            p.add_fd(Handle::File(OpenFile { lpath: lp, hpath: h, data, pos: 0, write, append, dirty, nonblock: flags & 0x800 != 0, ino }), 0)
        }
        None => {
            if !creat {
                return -ENOENT;
            }
            match p.kind(parent_of(&lp)) {
                Some(Kind::Dir) => {}
                Some(_) => return -ENOTDIR,
                None => return -ENOENT,
            }
            let h = host_path(&lp);
            if fs::write_file(&h, &[]).is_err() {
                return -EACCES;
            }
            persist::mark_dirty();
            p.add_fd(
                Handle::File(OpenFile { lpath: lp, hpath: h, data: Bytes::default(), pos: 0, write: acc != 0, append, dirty: false, nonblock: flags & 0x800 != 0, ino: new_id() as u64 }),
                0,
            )
        }
    }
}

/// 0 if there is something at `path`.
fn is_there(dir: i64, path: u64, follow: bool) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    if path.is_empty() {
        return 0; // AT_EMPTY_PATH: the descriptor itself
    }
    let p = proc();
    match p.lookup(dir, &path, follow) {
        Ok(l) if p.kind(&l).is_some() || virtual_file(&l).is_some() => 0,
        Ok(_) => -ENOENT,
        Err(e) => e,
    }
}

fn sys_close(fd: u64) -> i64 {
    let p = proc();
    match p.fds.get_mut(fd as usize) {
        Some(slot @ Some(_)) => {
            *slot = None;
            p.cloexec.remove(&(fd as usize));
            0
        }
        _ => -EBADF,
    }
}

fn sys_dup(fd: u64, min: usize) -> i64 {
    let p = proc();
    match p.handle(fd) {
        Ok(h) => p.put_fd(h, min),
        Err(e) => e,
    }
}

fn sys_dup2(old: u64, new: u64) -> i64 {
    let p = proc();
    let h = match p.handle(old) {
        Ok(h) => h,
        Err(e) => return e,
    };
    if old == new {
        return new as i64;
    }
    if new >= NOFILE_MAX as u64 {
        return -EBADF;
    }
    if p.fds.len() <= new as usize {
        p.fds.resize(new as usize + 1, None);
    }
    p.fds[new as usize] = Some(h);
    p.cloexec.remove(&(new as usize));
    new as i64
}

fn sys_dup3(old: u64, new: u64) -> i64 {
    if old == new {
        return -EINVAL;
    }
    sys_dup2(old, new)
}

/// Whole-file record locks held: (file, process, exclusive).
static mut LOCKS: Vec<(u64, i64, bool)> = Vec::new();

/// F_GETLK, F_SETLK and F_SETLKW on a whole file, between processes (Wine's server makes
/// sure only one of it runs with one). Locks on parts of a file always succeed.
fn whole_file_lock(h: &Rc<RefCell<Handle>>, cmd: u64, arg: u64) -> i64 {
    let Some(b) = uslice(arg, 32) else { return -EFAULT };
    let ty = i16::from_le_bytes([b[0], b[1]]);
    let part = b[8..16].iter().any(|&x| x != 0) || !matches!(u64::from_le_bytes(b[16..24].try_into().unwrap()), 0 | 1);
    let ino = match &*h.borrow() {
        Handle::File(f) => f.ino,
        _ => 0,
    };
    if part || ino == 0 {
        return if cmd == 5 && !put(arg, &2i16.to_le_bytes()) { -EFAULT } else { 0 };
    }
    let me = proc().pid;
    let locks = g!(LOCKS);
    let other = locks.iter().find(|l| l.0 == ino && l.1 != me && (l.2 || ty == 1)).copied();
    match (cmd, ty, other) {
        (5, _, None) => {
            put(arg, &2i16.to_le_bytes());
            0
        }
        (5, _, Some(o)) => {
            put(arg, &(o.2 as i16).to_le_bytes());
            put(arg + 24, &(o.1 as i32).to_le_bytes());
            0
        }
        (_, 2, _) => {
            locks.retain(|l| (l.0, l.1) != (ino, me));
            push_wake(KEY_LOCK);
            0
        }
        (_, _, Some(_)) => -EAGAIN,
        _ => {
            locks.retain(|l| (l.0, l.1) != (ino, me));
            locks.push((ino, me, ty == 1));
            0
        }
    }
}

fn sys_fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    let p = proc();
    let h = match p.handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    match cmd {
        0 => p.put_fd(h, arg as usize),
        1030 => {
            let r = p.put_fd(h, arg as usize);
            with_cloexec(r, true)
        }
        // Seals on memfd files (F_ADD_SEALS / F_GET_SEALS): accepted; nothing here changes
        // a sealed file behind the program's back.
        1033 => 0,
        1034 => 0,
        // Pipe size (F_SETPIPE_SZ / F_GETPIPE_SZ), leases, directory notifications.
        1031 => arg.max(4096) as i64,
        1032 => PIPE_CAP as i64,
        1024 | 1026 => 0,
        1025 => 2, // F_GETLEASE: F_UNLCK
        1 => p.cloexec.contains(&(fd as usize)) as i64,
        2 => {
            if arg & 1 != 0 {
                p.cloexec.insert(fd as usize);
            } else {
                p.cloexec.remove(&(fd as usize));
            }
            0
        }
        4 => {
            let nb = arg & 0x800 != 0;
            match &mut *h.borrow_mut() {
                Handle::Pipe(e) => e.nonblock = nb,
                Handle::Unix(s) => s.nonblock = nb,
                Handle::Inet(s) => s.nonblock = nb,
                Handle::EventFd(e) => e.nonblock = nb,
                Handle::TimerFd(t) => t.nonblock = nb,
                Handle::SignalFd(t) => t.nonblock = nb,
                Handle::Inotify(t) => t.nonblock = nb,
                Handle::Netlink(t) => t.nonblock = nb,
                Handle::Pcm(t) => t.0.borrow_mut().nonblock = nb,
                Handle::Cam(t) => t.nonblock = nb,
                Handle::File(f) => {
                    f.nonblock = nb;
                    f.append = arg & 0x400 != 0;
                }
                _ => {}
            }
            0
        }
        // Record locks. Soli's processes share one machine, so nobody else holds one:
        // F_GETLK / F_OFD_GETLK answer "unlocked" (l_type = F_UNLCK); setting always works.
        5..=7 if mm::on() => whole_file_lock(&h, cmd, arg),
        5 | 36 => {
            if put(arg, &2i16.to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        6 | 7 | 37 | 38 => 0,
        3 if option_env!("ORBYT_TK_GUI_WATCH").is_some() && watch_log_budget() && {
            let k = match &*h.borrow() {
                Handle::File(f) => format!("archivo {}", f.lpath),
                Handle::Pipe(_) => String::from("tubería"),
                Handle::Unix(_) => String::from("socket unix"),
                Handle::Inet(_) => String::from("socket inet"),
                Handle::EventFd(_) => String::from("eventfd"),
                Handle::Epoll(_) => String::from("epoll"),
                _ => String::from("otro"),
            };
            orbyt_kernel::serial_println!("[SOLI] F_GETFL fd {} es {}", fd, k);
            false
        } => 0,
        3 => match &*h.borrow() {
            Handle::File(f) => (if f.write { 2 } else { 0 }) | if f.append { 0x400 } else { 0 } | if f.nonblock { 0x800 } else { 0 },
            Handle::EventFd(e) => 2 | if e.nonblock { 0x800 } else { 0 },
            Handle::TimerFd(t) => if t.nonblock { 0x800 } else { 0 },
            Handle::SignalFd(t) => if t.nonblock { 0x800 } else { 0 },
            Handle::Inotify(t) => if t.nonblock { 0x800 } else { 0 },
            Handle::Netlink(t) => 2 | if t.nonblock { 0x800 } else { 0 },
            Handle::Pcm(t) => 2 | if t.0.borrow().nonblock { 0x800 } else { 0 },
            Handle::Cam(t) => 2 | if t.nonblock { 0x800 } else { 0 },
            Handle::Pipe(e) => (e.write as i64) | if e.nonblock { 0x800 } else { 0 },
            Handle::Unix(s) => 2 | if s.nonblock { 0x800 } else { 0 },
            Handle::Inet(s) => 2 | if s.nonblock { 0x800 } else { 0 },
            Handle::Tty(0) => 0,
            Handle::Tty(_) => 1,
            _ => 2,
        },
        _ => -EINVAL,
    }
}

fn sys_lseek(fd: u64, off: i64, whence: u64) -> i64 {
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    match &mut *h {
        Handle::File(f) => {
            let base = match whence {
                0 => 0,
                1 => f.pos as i64,
                2 => f.data.len() as i64,
                _ => return -EINVAL,
            };
            let np = base + off;
            if np < 0 {
                return -EINVAL;
            }
            f.pos = np as usize;
            np
        }
        Handle::Dir(d) => {
            if whence == 0 && off == 0 {
                d.pos = 0;
                0
            } else {
                -EINVAL
            }
        }
        Handle::Null | Handle::Zero | Handle::Random => 0,
        Handle::Tty(_) | Handle::Pipe(_) | Handle::EventFd(_) | Handle::Epoll(_) | Handle::Unix(_) | Handle::Inet(_) => -ESPIPE,
        Handle::TimerFd(_) | Handle::SignalFd(_) | Handle::Inotify(_) | Handle::Netlink(_) | Handle::SndCtl | Handle::Pcm(_) | Handle::Cam(_) | Handle::Kit(_) | Handle::Nt(_) => -ESPIPE,
    }
}

fn path_hash(s: &str) -> u64 {
    hash_on(HASH0, s) | 1
}

const HASH0: u64 = 0xcbf2_9ce4_8422_2325;

/// Goes on with hash `h` over `s`.
fn hash_on(h: u64, s: &str) -> u64 {
    s.bytes().fold(h, |h, b| (h ^ b as u64).wrapping_mul(0x100_0000_01b3))
}

// Permission bits programs set (mkdir, chmod). OrbytFS keeps none, so Soli remembers them
// while OrbytOS runs; other files report 0755. Chromium checks its private directories are 0700.
static mut MODES: BTreeMap<String, u32> = BTreeMap::new();

fn set_mode(lp: &str, mode: u64) {
    g!(MODES).insert(lp.to_string(), (mode & 0o7777) as u32);
}

/// Fills a Linux `struct stat` (x86-64 layout, 144 bytes).
/// When a file's size was first seen as it is, by path (see [`file_time`]).
static mut TIMES: BTreeMap<String, (u64, u64)> = BTreeMap::new();

/// Modification time of a file. OrbytOS keeps none: programs with `own_memory` get one that
/// stays while the file does (Wine sets itself up again if its files seem newer).
fn file_time(lp: &str, size: u64) -> u64 {
    let now = clock::real_ns() / 1_000_000_000;
    if !mm::on() {
        return now;
    }
    if lp.starts_with("/usr/") {
        return 1_735_689_600;
    }
    let times = g!(TIMES);
    match times.get_mut(lp) {
        Some(t) => {
            if t.0 != size {
                *t = (size, now);
            }
            t.1
        }
        None => {
            times.insert(lp.to_string(), (size, now));
            now
        }
    }
}

fn write_stat(buf: u64, lp: &str, kind: &Kind) -> i64 {
    let (mut mode, size, rdev): (u32, u64, u64) = match kind {
        Kind::Dir => (0o040755, 4096, 0),
        Kind::File(n) => (0o100755, *n as u64, 0),
        Kind::Link(t) => (0o120777, t.len() as u64, 0),
        Kind::CharDev => (0o020666, 0, match lp {
            cam::DEVICE => 81 << 8,
            "/dev/snd/controlC0" => 116 << 8,
            "/dev/snd/pcmC0D0p" => 116 << 8 | 16,
            "/dev/snd/pcmC0D0c" => 116 << 8 | 24,
            _ => 0x0103,
        }),
    };
    if !matches!(kind, Kind::Link(_) | Kind::CharDev) {
        if let Some(&m) = g!(MODES).get(lp) {
            mode = (mode & !0o7777) | m;
        } else if lp.starts_with("/tmp/.wine-") {
            mode &= !0o077; // made private in an earlier session
        }
    }
    let now = file_time(lp, size);
    let mut b = [0u8; 144];
    b[0..8].copy_from_slice(&0x0803u64.to_le_bytes()); // st_dev
    b[8..16].copy_from_slice(&path_hash(lp).to_le_bytes()); // st_ino
    // st_nlink. That of /proc/<pid>/task counts its threads: programs find out how many run.
    let links = if lp.starts_with("/proc/") && lp.ends_with("/task") { 2 + procfs::list(lp).len() as u64 } else { 1 };
    b[16..24].copy_from_slice(&links.to_le_bytes());
    b[24..28].copy_from_slice(&mode.to_le_bytes());
    // st_uid, st_gid = 0
    b[40..48].copy_from_slice(&rdev.to_le_bytes());
    b[48..56].copy_from_slice(&size.to_le_bytes());
    b[56..64].copy_from_slice(&4096u64.to_le_bytes()); // st_blksize
    b[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes()); // st_blocks
    for t in [72usize, 88, 104] {
        b[t..t + 8].copy_from_slice(&now.to_le_bytes());
    }
    if put(buf, &b) {
        0
    } else {
        -EFAULT
    }
}

fn sys_stat(dirfd: i64, path: u64, buf: u64, flags: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
        return sys_fstat(dirfd as u64, buf);
    }
    let p = proc();
    let lp = match p.lookup(dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match p.kind(&lp) {
        Some(k) => {
            let r = write_stat(buf, &lp, &k);
            if r == 0 && matches!(k, Kind::File(n) if n == SOCKET_FILE.len()) && fs::read_file(&host_path(&lp)).map_or(false, |b| b == SOCKET_FILE) {
                put(buf + 24, &0o140777u32.to_le_bytes()); // S_IFSOCK
                put(buf + 48, &0u64.to_le_bytes());
            }
            r
        }
        None => -ENOENT,
    }
}

fn sys_fstat(fd: u64, buf: u64) -> i64 {
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let h = h.borrow();
    match &*h {
        Handle::Tty(_) => write_stat(buf, "/dev/tty", &Kind::CharDev),
        Handle::Null | Handle::Zero | Handle::Random | Handle::Kit(_) => write_stat(buf, "/dev/null", &Kind::CharDev),
        Handle::Cam(_) => write_stat(buf, cam::DEVICE, &Kind::CharDev),
        Handle::SndCtl => write_stat(buf, "/dev/snd/controlC0", &Kind::CharDev),
        Handle::Pcm(p) => write_stat(buf, if p.0.borrow().is_mic() { "/dev/snd/pcmC0D0c" } else { "/dev/snd/pcmC0D0p" }, &Kind::CharDev),
        Handle::File(f) => write_stat(buf, &f.lpath, &Kind::File(f.data.len())),
        Handle::Dir(d) => write_stat(buf, &d.lpath, &Kind::Dir),
        Handle::Pipe(e) => {
            let id = e.pipe.borrow().id;
            let r = write_stat(buf, &format!("pipe:[{}]", id), &Kind::CharDev);
            if r == 0 {
                put(buf + 24, &0o010600u32.to_le_bytes()); // S_IFIFO
                put(buf + 40, &0u64.to_le_bytes());
            }
            r
        }
        Handle::EventFd(_) | Handle::Epoll(_) => write_stat(buf, "anon_inode", &Kind::CharDev),
        Handle::TimerFd(_) | Handle::SignalFd(_) | Handle::Inotify(_) | Handle::Nt(_) => write_stat(buf, "anon_inode", &Kind::CharDev),
        Handle::Unix(_) | Handle::Inet(_) | Handle::Netlink(_) => {
            let r = write_stat(buf, "socket", &Kind::CharDev);
            if r == 0 {
                put(buf + 24, &0o140777u32.to_le_bytes()); // S_IFSOCK
                put(buf + 40, &0u64.to_le_bytes());
            }
            r
        }
    }
}

fn sys_access(dirfd: i64, path: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    match p.lookup(dirfd, &path, true) {
        Ok(lp) => {
            if p.kind(&lp).is_some() {
                0
            } else {
                -ENOENT
            }
        }
        Err(e) => e,
    }
}

fn sys_getdents64(fd: u64, buf: u64, len: u64) -> i64 {
    let len = clamp_len(buf, len);
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    let Handle::Dir(d) = &mut *h else { return -ENOTDIR };
    let Some(out) = uslice_mut(buf, len) else { return -EFAULT };
    // Read again from the start: as it is now.
    if d.pos == 0 || d.entries.is_none() {
        d.entries = Some(names_in(&d.lpath));
    }
    let Some(n) = d.entries.as_ref() else { return 0 };
    let last = n.at.len() - 1;
    if d.pos >= last {
        return 0;
    }
    let from = n.at[d.pos] as usize;
    let to = d.pos + n.at[d.pos + 1..].partition_point(|&e| e as usize - from <= out.len());
    if to == d.pos {
        return -EINVAL;
    }
    let used = n.at[to] as usize - from;
    out[..used].copy_from_slice(&n.recs[from..from + used]);
    d.pos = to;
    used as i64
}

/// Bytes a read would find now; for datagrams, the length of the next one.
fn waiting_bytes(h: &mut Handle) -> Option<usize> {
    ready_bits(h); // takes in what the network has
    Some(match h {
        Handle::Unix(s) => match &s.state {
            UState::Connected(e) if s.stype == 1 => e.rx.borrow().q.iter().map(|m| m.data.len()).sum(),
            UState::Connected(e) => e.rx.borrow().q.front().map_or(0, |m| m.data.len()),
            UState::Dgram(c) => c.borrow().q.front().map_or(0, |m| m.data.len()),
            _ => return None,
        },
        Handle::Inet(InetSock { local: Some(l), .. }) => return waiting_bytes(l),
        Handle::Inet(s) if s.stype == 2 => s.dns.front().map_or(0, |(d, _)| d.len()),
        Handle::Inet(s) => s.rx.len(),
        Handle::Pipe(e) => e.pipe.borrow().buf.len(),
        Handle::File(f) => f.data.len().saturating_sub(f.pos),
        Handle::Tty(_) => g!(STDIN).len().saturating_sub(*g!(STDIN_POS)),
        _ => return None,
    })
}

fn sys_ioctl(fd: u64, req: u64, arg: u64) -> i64 {
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let nt = match &*h.borrow() {
        Handle::Nt(n) => Some(n.clone()),
        _ => None,
    };
    if let Some(n) = nt {
        return ntsync::request(n, req, arg);
    }
    let is_tty = matches!(&*h.borrow(), Handle::Tty(_));
    match req {
        0x5401 if is_tty => {
            // TCGETS: a plain terminal (ICANON | ECHO)
            let mut t = [0u8; 60];
            t[0..4].copy_from_slice(&0x0500u32.to_le_bytes());
            t[4..8].copy_from_slice(&0x0005u32.to_le_bytes());
            t[8..12].copy_from_slice(&0x00BFu32.to_le_bytes());
            t[12..16].copy_from_slice(&0x8A3Bu32.to_le_bytes());
            if put(arg, &t) {
                0
            } else {
                -EFAULT
            }
        }
        0x5402..=0x5404 if is_tty => 0, // TCSETS*
        0x5413 if is_tty => {
            // TIOCGWINSZ: 24 rows, 80 columns
            let mut w = [0u8; 8];
            w[0..2].copy_from_slice(&24u16.to_le_bytes());
            w[2..4].copy_from_slice(&80u16.to_le_bytes());
            if put(arg, &w) {
                0
            } else {
                -EFAULT
            }
        }
        0x540F if is_tty => {
            put(arg, &(proc().pgid as u32).to_le_bytes());
            0
        }
        0x5410 | 0x5414 if is_tty => 0,
        0x5421 => {
            // FIONBIO: O_NONBLOCK by another door (Python and Node use this one).
            let Some(on) = uslice(arg, 4).map(|b| b != [0; 4]) else { return -EFAULT };
            let fl = sys_fcntl(fd, 3, 0);
            if fl < 0 {
                return fl;
            }
            sys_fcntl(fd, 4, fl as u64 & !0x800 | if on { 0x800 } else { 0 })
        }
        0x5451 | 0x5450 => sys_fcntl(fd, 2, (req == 0x5451) as u64), // FIOCLEX, FIONCLEX
        0x541B => {
            // FIONREAD (Chromium asks before reading every block of sound from its pages).
            let r = match waiting_bytes(&mut h.borrow_mut()) {
                Some(n) => n,
                None => return -ENOTTY,
            };
            if put(arg, &(r.min(i32::MAX as usize) as i32).to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        _ => match &mut *h.borrow_mut() {
            Handle::Cam(c) => cam::request(c, req, arg),
            Handle::SndCtl => snd::control(req, arg),
            Handle::Pcm(p) => snd::request(p, req, arg),
            Handle::Inet(_) | Handle::Unix(_) | Handle::Netlink(_) if req >> 8 == 0x89 => netlink::ioctl(req, arg),
            _ => -ENOTTY,
        },
    }
}

/// `select`: like `poll`, with a bit per descriptor in up to three sets (to read, to write,
/// exceptions) that come back with only the ready ones.
fn sys_select(n: u64, sets: [u64; 3], timeout_ms: i64) -> i64 {
    let n = n.min(1024) as usize;
    let bytes = n.div_ceil(64) * 8;
    let mut want = [[0u8; 128]; 3];
    for (w, &s) in want.iter_mut().zip(&sets) {
        if s != 0 && n > 0 {
            let Some(b) = uslice(s, bytes as u64) else { return -EFAULT };
            w[..bytes].copy_from_slice(b);
        }
    }
    let p = proc();
    let (mut out, mut ready, mut net) = ([[0u8; 128]; 3], 0, false);
    for fd in 0..n {
        let (i, bit) = (fd / 8, 1u8 << (fd % 8));
        if want.iter().all(|w| w[i] & bit == 0) {
            continue;
        }
        let Ok(h) = p.handle(fd as u64) else { return -EBADF };
        let mut hb = h.borrow_mut();
        net |= is_net(&hb);
        let b = ready_bits(&mut hb);
        for (k, mask) in [0x19, 0xC, 2].into_iter().enumerate() {
            if want[k][i] & bit != 0 && b & mask != 0 {
                out[k][i] |= bit;
                ready += 1;
            }
        }
    }
    if ready == 0 {
        let r = wait_or_timeout(timeout_ms, net);
        if r != 0 {
            return r;
        }
    }
    clear_wait();
    for (o, &s) in out.iter().zip(&sets) {
        if s != 0 && n > 0 && !put(s, &o[..bytes]) {
            return -EFAULT;
        }
    }
    ready
}

fn sys_poll(fds: u64, n: u64, timeout_ms: i64) -> i64 {
    let n = n.min(1024);
    let Some(buf) = uslice_mut(fds, n * 8) else { return -EFAULT };
    let p = proc();
    let mut ready = 0;
    let mut net = false;
    for i in 0..n as usize {
        let fd = i32::from_le_bytes(buf[i * 8..i * 8 + 4].try_into().unwrap());
        let ev = i16::from_le_bytes([buf[i * 8 + 4], buf[i * 8 + 5]]);
        let rev: i16 = if fd < 0 {
            0
        } else {
            match p.handle(fd as u64) {
                Err(_) => 0x20, // POLLNVAL
                Ok(h) => {
                    let mut hb = h.borrow_mut();
                    net |= is_net(&hb);
                    let b = ready_bits(&mut hb) as i16;
                    b & (ev | 0x18)
                }
            }
        };
        buf[i * 8 + 6..i * 8 + 8].copy_from_slice(&rev.to_le_bytes());
        if rev != 0 {
            ready += 1;
        }
    }
    if ready == 0 {
        return wait_or_timeout(timeout_ms, net);
    }
    clear_wait();
    ready
}

// ── Memory ──

// Address-space reservations. A large mapping with no access (PROT_NONE) takes addresses
// past the program's region, inside its 512 GiB slot, with no memory behind them; pages get
// memory when the program grants access (`mprotect`, or `mmap` with MAP_FIXED), as on Linux.
// Chromium (PartitionAlloc, V8) reserves tens of GiB this way.
static mut RESV: Vec<(u64, u64)> = Vec::new();
static mut RESV_NEXT: u64 = 0;
/// Smallest no-access mapping that becomes a reservation (smaller ones stay in the region).
const RESV_MIN: u64 = 32 << 20;

fn resv_reset() {
    g!(RESV).clear();
    *g!(RESV_NEXT) = 0;
}

fn in_resv(addr: u64, len: u64) -> bool {
    let end = addr.saturating_add(len);
    g!(RESV).iter().any(|&(a, l)| addr < a + l && end > a)
}

fn resv_alloc(len: u64) -> Option<u64> {
    let (base, size) = usermode::user_region();
    let next = g!(RESV_NEXT);
    if *next == 0 {
        *next = (base + size + (1 << 30) - 1) & !((1 << 30) - 1);
    }
    // Large reservations are aligned to their size (allocators place pools that way).
    let align = if len >= 1 << 30 { len.next_power_of_two().min(1 << 36) } else { 2 << 20 };
    let at = (*next + align - 1) & !(align - 1);
    let end = at.checked_add(len)?;
    if end > base + usermode::SLOT_BYTES {
        return None;
    }
    *next = end;
    g!(RESV).push((at, len));
    Some(at)
}

/// Makes the reserved pages of `addr..addr + len` usable: demand-zero memory, which gets
/// RAM page by page when touched (V8 opens 512 MiB of code space at once).
fn resv_commit(addr: u64, len: u64) -> bool {
    let a = addr & !(PAGE - 1);
    let e = (addr + len + PAGE - 1) & !(PAGE - 1);
    usermode::map_lazy(a, e - a)
}

fn sys_mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    if mm::on() {
        return mm::mprotect(addr, len, prot);
    }
    if len == 0 {
        return 0;
    }
    ro_set(addr, len, prot);
    if !in_resv(addr, len) {
        return 0; // pages in the region stay readable and executable for the CPU
    }
    if prot & 7 != 0 && !resv_commit(addr, len) {
        return -ENOMEM;
    }
    0
}

fn sys_madvise(addr: u64, len: u64, advice: u64) -> i64 {
    if mm::on() {
        return mm::madvise(addr, len, advice);
    }
    // MADV_DONTNEED / MADV_FREE / MADV_REMOVE: the pages read as zero afterwards.
    if matches!(advice, 4 | 8 | 9) && in_resv(addr, len) {
        // Their memory goes back; they stay demand-zero, so they read as zero.
        let a = addr & !(PAGE - 1);
        let e = (addr.saturating_add(len) + PAGE - 1) & !(PAGE - 1);
        usermode::unmap_more(a, e - a);
    } else if matches!(advice, 4 | 9) && {
        let (base, size) = usermode::user_region();
        addr >= base && addr.saturating_add(len) <= base + size
    } {
        // In the program's own region (no demand paging): clear them by hand. Allocators
        // (PartitionAlloc, V8) rely on it and stop the program when the bytes are not zero.
        let a = addr & !(PAGE - 1);
        let e = (addr.saturating_add(len) + PAGE - 1) & !(PAGE - 1);
        zero(a, e - a);
    }
    0
}

fn region_ok(addr: u64, len: u64) -> bool {
    usermode::user_range_ok(addr, len)
}

fn zero(addr: u64, len: u64) {
    if let Some(d) = uslice_mut(addr, len) {
        d.fill(0);
    }
}

fn alloc_range(len: u64) -> Option<u64> {
    let p = proc();
    if let Some(i) = p.free.iter().position(|&(_, l)| l >= len) {
        let (a, l) = p.free[i];
        if l == len {
            p.free.remove(i);
        } else {
            p.free[i] = (a + len, l - len);
        }
        zero(a, len);
        return Some(a);
    }
    let na = p.mmap_low.checked_sub(len)?;
    if na < p.brk_cur + 0x10_0000 {
        return None;
    }
    p.mmap_low = na;
    zero(na, len);
    Some(na)
}

fn free_range(addr: u64, len: u64) {
    let p = proc();
    if addr == p.mmap_low {
        p.mmap_low += len;
        // Give back freed ranges that now touch the bottom.
        loop {
            let low = p.mmap_low;
            match p.free.iter().position(|&(a, _)| a == low) {
                Some(i) => {
                    p.mmap_low += p.free[i].1;
                    p.free.remove(i);
                }
                None => break,
            }
        }
    } else if addr > p.mmap_low {
        p.free.push((addr, len));
    }
}

fn fill_from_fd(addr: u64, len: u64, fd: i64, off: u64) -> i64 {
    let h = match proc().handle(fd as u64) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let h = h.borrow();
    let Handle::File(f) = &*h else { return -EACCES };
    let Some(dst) = uslice_mut(addr, len) else { return -ENOMEM };
    let off = (off as usize).min(f.data.len());
    let n = (f.data.len() - off).min(len as usize);
    dst[..n].copy_from_slice(&f.data[off..off + n]);
    dst[n..].fill(0);
    0
}

fn sys_mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: i64, off: u64) -> i64 {
    let r = if mm::on() { mm::mmap(addr, len, prot, flags, fd, off) } else { sys_mmap_inner(addr, len, prot, flags, fd, off) };
    if r >= 0 && prot & 4 != 0 && fd >= 0 && unsafe { prof::ON } {
        if let Ok(h) = proc().handle(fd as u64) {
            if let Handle::File(f) = &*h.borrow() {
                unsafe { (*core::ptr::addr_of_mut!(prof::CODE)).push((r as u64, len, off, f.lpath.clone())) };
            }
        }
    }
    if r >= 0 && !mm::on() {
        // Writable while Soli fills it, then as asked.
        ro_set(r as u64, len, prot);
    }
    r
}

fn sys_mmap_inner(addr: u64, len: u64, _prot: u64, flags: u64, fd: i64, off: u64) -> i64 {
    if len == 0 {
        return -EINVAL;
    }
    if flags & 0x10 != 0 || flags & 0x10_0000 != 0 {
        ro_set(addr, len, 2);
    }
    // A shared, writable mapping needs a file opened for writing (Chromium checks this).
    if flags & 0x3 != 0x2 && flags & 0x20 == 0 && _prot & 2 != 0 {
        if let Ok(h) = proc().handle(fd as u64) {
            if let Handle::File(f) = &*h.borrow() {
                if !f.write {
                    return -EACCES;
                }
            }
        }
    }
    let len = (len + PAGE - 1) & !(PAGE - 1);
    let anon = flags & 0x20 != 0;
    let fixed = flags & 0x10 != 0 || flags & 0x10_0000 != 0;
    let shared = flags & 0x3 != 0x2 && flags & 0x1 != 0;
    if fixed && !shared && in_resv(addr, len) {
        if addr & (PAGE - 1) != 0 {
            return -EINVAL;
        }
        // A new mapping replaces what was there: fresh zero pages.
        unmap_shared(addr, len);
        usermode::unmap_lazy(addr, len);
        if _prot & 7 == 0 {
            return addr as i64;
        }
        if !resv_commit(addr, len) {
            return -ENOMEM;
        }
        if !anon {
            let r = fill_from_fd(addr, len, fd, off);
            if r < 0 {
                return r;
            }
        }
        return addr as i64;
    }
    if !fixed && anon && flags & 0x3 == 0x2 && (_prot & 7 == 0 && len >= RESV_MIN) {
        if len >= 1 << 30 && option_env!("ORBYT_TK_GUI_WATCH").is_some() {
            orbyt_kernel::serial_println!("[SOLI] reserva {} MiB flags={:#x}", len >> 20, flags);
        }
        return match resv_alloc(len) {
            Some(a) => a as i64,
            None => -ENOMEM,
        };
    }
    // Shared mappings outside the region show one memory block (see mmap_shared_alias).
    if flags & 0x3 != 0x2 && flags & 0x1 != 0 && (!fixed || in_resv(addr, len)) {
        let at = if fixed {
            if addr & (PAGE - 1) != 0 {
                return -EINVAL;
            }
            unmap_shared(addr, len);
            usermode::unmap_lazy(addr, len);
            addr
        } else {
            match resv_alloc(len) {
                Some(a) => a,
                None => return -ENOMEM,
            }
        };
        let r = mmap_shared_alias(at, len, anon, fd, off);
        if option_env!("ORBYT_TK_GUI_WATCH").is_some() && watch_log_budget() {
            let path = if anon { String::from("anónima") } else { proc().handle(fd as u64).ok().map(|h| match &*h.borrow() { Handle::File(f) => f.lpath.clone(), _ => String::from("?") }).unwrap_or_default() };
            orbyt_kernel::serial_println!("[SOLI] mmap compartido {:#x} bytes fd {} off {:#x} fijo={} prot={} -> {:#x} {}", len, fd, off, fixed, _prot, r, path);
        }
        return r;
    }
    let at = if fixed {
        if addr & (PAGE - 1) != 0 || !region_ok(addr, len) {
            return -ENOMEM;
        }
        unmap_shared(addr, len);
        zero(addr, len);
        addr
    } else {
        match alloc_range(len) {
            Some(a) => a,
            // No room left in the region: private memory can also live past it.
            None if flags & 0x3 == 0x2 => {
                let Some(a) = resv_alloc(len) else { return -ENOMEM };
                if !resv_commit(a, len) {
                    return -ENOMEM;
                }
                if !anon {
                    let r = fill_from_fd(a, len, fd, off);
                    if r < 0 {
                        usermode::unmap_lazy(a, (len + PAGE - 1) & !(PAGE - 1));
                        return r;
                    }
                }
                return a as i64;
            }
            None => return -ENOMEM,
        }
    };
    if flags & 0x3 != 0x2 && flags & 0x1 != 0 {
        // MAP_SHARED / MAP_SHARED_VALIDATE
        let r = mmap_shared(at, len, anon, fd, off);
        if r < 0 && !fixed {
            free_range(at, len);
        }
        return r;
    }
    if !anon {
        let r = fill_from_fd(at, len, fd, off);
        if r < 0 {
            if !fixed {
                free_range(at, len);
            }
            return r;
        }
    }
    at as i64
}

fn sys_munmap(addr: u64, len: u64) -> i64 {
    if mm::on() {
        return mm::munmap(addr, len);
    }
    let len = (len + PAGE - 1) & !(PAGE - 1);
    ro_set(addr, len, 2);
    if in_resv(addr, len) {
        unmap_shared(addr, len);
        usermode::unmap_lazy(addr, len);
        return 0;
    }
    if addr & (PAGE - 1) != 0 || !region_ok(addr, len) {
        return -EINVAL;
    }
    unmap_shared(addr, len);
    let p = proc();
    if addr >= p.mmap_low && addr < p.base + usermode::user_region().1 - STACK_BYTES {
        free_range(addr, len);
    }
    0
}

fn sys_mremap(old: u64, old_len: u64, new_len: u64, flags: u64) -> i64 {
    let r = sys_mremap_inner(old, old_len, new_len, flags);
    if option_env!("ORBYT_TK_GUI_WATCH").is_some() {
        static mut N: u32 = 0;
        unsafe {
            N += 1;
            if N <= 40 || N % 5000 == 0 {
                orbyt_kernel::serial_println!("[SOLI] mremap #{} {:#x} {:#x} -> {:#x} flags {} = {:#x}", N, old, old_len, new_len, flags, r);
            }
        }
    }
    r
}

fn sys_mremap_inner(old: u64, old_len: u64, new_len: u64, flags: u64) -> i64 {
    let old_len = (old_len + PAGE - 1) & !(PAGE - 1);
    let new_len = (new_len + PAGE - 1) & !(PAGE - 1);
    // Growing in place without moving: musl's pthread_getattr_np walks down from the top
    // of the main stack this way, page by page, until the answer is not ENOMEM (on Linux:
    // the unmapped page under the stack). Soli's region is mapped all the way down, so
    // answer like Linux at the stack's edge: ENOMEM inside it, EFAULT under it. Without
    // this the walk crossed the whole region (hundreds of thousands of calls).
    if flags & 1 == 0 && new_len > old_len {
        let (base, size) = usermode::user_region();
        let top = base + size;
        let stack_bottom = top - STACK_BYTES;
        if old >= base && old < top {
            return if old >= stack_bottom { -ENOMEM } else { -EFAULT };
        }
    }
    if !region_ok(old, old_len) || new_len == 0 {
        return -EINVAL;
    }
    if proc().maps.iter().any(|m| m.addr < old + old_len && m.addr + m.len > old) {
        return -EINVAL; // shared mappings do not move
    }
    if new_len <= old_len {
        if new_len < old_len {
            sys_munmap(old + new_len, old_len - new_len);
        }
        return old as i64;
    }
    if flags & 1 == 0 {
        return -ENOMEM;
    }
    let Some(na) = alloc_range(new_len) else { return -ENOMEM };
    unsafe { core::ptr::copy_nonoverlapping(old as *const u8, na as *mut u8, old_len as usize) };
    sys_munmap(old, old_len);
    na as i64
}

fn sys_brk(addr: u64) -> i64 {
    if mm::on() {
        return mm::brk(addr);
    }
    let p = proc();
    if addr == 0 || addr < p.brk_start {
        return p.brk_cur as i64;
    }
    if addr + 0x10_0000 > p.mmap_low {
        return p.brk_cur as i64;
    }
    if addr > p.brk_cur {
        zero(p.brk_cur, addr - p.brk_cur);
    }
    p.brk_cur = addr;
    addr as i64
}

// ── Files and directories ──

fn sys_getcwd(buf: u64, size: u64) -> i64 {
    let cwd = proc().cwd.clone();
    let mut v = cwd.into_bytes();
    v.push(0);
    if (v.len() as u64) > size {
        return -ERANGE;
    }
    if put(buf, &v) {
        v.len() as i64
    } else {
        -EFAULT
    }
}

fn sys_chdir(path: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(AT_FDCWD, &path, true) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match p.kind(&lp) {
        Some(Kind::Dir) => {
            p.cwd = lp;
            0
        }
        Some(_) => -ENOTDIR,
        None => -ENOENT,
    }
}

fn sys_fchdir(fd: u64) -> i64 {
    let p = proc();
    let h = match p.handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let lp = match &*h.borrow() {
        Handle::Dir(d) => d.lpath.clone(),
        _ => return -ENOTDIR,
    };
    p.cwd = lp;
    0
}

fn sys_mkdirat(dirfd: i64, path: u64, mode: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(dirfd, &path, false) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if p.kind(&lp).is_some() {
        return -EEXIST;
    }
    if !matches!(p.kind(parent_of(&lp)), Some(Kind::Dir)) {
        return -ENOENT;
    }
    match fs::mkdir(&host_path(&lp)) {
        Ok(()) => {
            persist::mark_dirty();
            set_mode(&lp, mode & !0o022); // umask 022
            0
        }
        Err(_) => -EACCES,
    }
}

/// chmod / fchmodat: remembered for `stat` (see [`MODES`]).
fn sys_chmodat(dirfd: i64, path: u64, mode: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(dirfd, &path, true) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if p.kind(&lp).is_none() {
        return -ENOENT;
    }
    set_mode(&lp, mode);
    0
}

fn sys_fchmod(fd: u64, mode: u64) -> i64 {
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let lp = match &*h.borrow() {
        Handle::File(f) => f.lpath.clone(),
        Handle::Dir(d) => d.lpath.clone(),
        _ => return 0,
    };
    set_mode(&lp, mode);
    0
}

fn sys_unlinkat(dirfd: i64, path: u64, flags: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(dirfd, &path, false) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match p.kind(&lp) {
        None => -ENOENT,
        Some(Kind::Link(_)) => {
            p.links_mut().remove(&lp);
            0
        }
        Some(Kind::Dir) => {
            if flags & AT_REMOVEDIR == 0 {
                return -EISDIR;
            }
            if p.list(&lp).len() > 2 {
                return -ENOTEMPTY;
            }
            if fs::remove(&host_path(&lp)).is_err() {
                return -EACCES;
            }
            persist::mark_dirty();
            0
        }
        Some(_) => {
            if flags & AT_REMOVEDIR != 0 {
                return -ENOTDIR;
            }
            // Opens of it keep their bytes but no longer have a name: closing them must not
            // bring the file back.
            file_peers(&host_path(&lp), |o| {
                o.hpath.clear();
                o.dirty = false;
            });
            if fs::remove(&host_path(&lp)).is_err() {
                return -EACCES;
            }
            persist::mark_dirty();
            0
        }
    }
}

fn sys_renameat(odir: i64, old: u64, ndir: i64, new: u64) -> i64 {
    let (Some(old), Some(new)) = (ucstr(old), ucstr(new)) else { return -EFAULT };
    let p = proc();
    let (o, n) = match (p.lookup(odir, &old, false), p.lookup(ndir, &new, false)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    if let Some(t) = p.links.get(&o).cloned() {
        let l = p.links_mut();
        l.remove(&o);
        l.insert(n, t);
        return 0;
    }
    if p.kind(&o).is_none() {
        return -ENOENT;
    }
    if o == n {
        return 0;
    }
    let (ho, hn) = (host_path(&o), host_path(&n));
    if fs::exists(&hn) && !fs::is_dir(&hn) {
        file_peers(&hn, |f| {
            f.hpath.clear();
            f.dirty = false;
        });
        let _ = fs::remove(&hn);
    }
    // Opens of the file follow it to its new name.
    file_peers(&ho, |f| {
        f.hpath = hn.clone();
        f.lpath = n.clone();
    });
    let by = g!(BY_PATH);
    by.remove(&path_hash(&hn));
    if let Some(v) = by.remove(&path_hash(&ho)) {
        by.insert(path_hash(&hn), v);
    }
    match fs::rename(&ho, &hn) {
        Ok(()) => {
            persist::mark_dirty();
            0
        }
        Err(_) => -EACCES,
    }
}

/// `link`: OrbytFS has no hard links, so the new name gets a copy of the file.
fn sys_linkat(odir: i64, old: u64, ndir: i64, new: u64, flags: u64) -> i64 {
    let (Some(old), Some(new)) = (ucstr(old), ucstr(new)) else { return -EFAULT };
    let p = proc();
    let olp = match p.lookup(odir, &old, flags & 0x400 != 0) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let nlp = match p.lookup(ndir, &new, false) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match p.kind(&olp) {
        Some(Kind::File(_)) => {}
        Some(Kind::Dir) => return -EPERM,
        Some(_) => return -EPERM,
        None => return -ENOENT,
    }
    if p.kind(&nlp).is_some() {
        return -EEXIST;
    }
    match p.kind(parent_of(&nlp)) {
        Some(Kind::Dir) => {}
        Some(_) => return -ENOTDIR,
        None => return -ENOENT,
    }
    let (oh, nh) = (host_path(&olp), host_path(&nlp));
    // What was written through open descriptors counts too.
    let mut data = None;
    for fd in p.fds.iter().flatten() {
        if let Ok(h) = fd.try_borrow() {
            if let Handle::File(f) = &*h {
                if f.hpath == oh && f.dirty {
                    data = Some(f.data.clone());
                }
            }
        }
    }
    let mut data = match data {
        Some(d) => d,
        None => match fs::read_shared(&oh) {
            Ok(d) => Bytes(d),
            Err(_) => return -EACCES,
        },
    };
    if !data.save(&nh) {
        return -EACCES;
    }
    persist::mark_dirty();
    0
}

fn sys_symlinkat(target: u64, dirfd: i64, link: u64) -> i64 {
    let (Some(target), Some(link)) = (ucstr(target), ucstr(link)) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(dirfd, &link, false) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if p.kind(&lp).is_some() {
        return -EEXIST;
    }
    p.links_mut().insert(lp, target);
    0
}

fn sys_readlinkat(dirfd: i64, path: u64, buf: u64, size: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(dirfd, &path, false) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match p.kind(&lp) {
        Some(Kind::Link(t)) => {
            let n = t.len().min(size as usize);
            if put(buf, &t.as_bytes()[..n]) {
                n as i64
            } else {
                -EFAULT
            }
        }
        Some(_) => -EINVAL,
        None => -ENOENT,
    }
}

fn sys_truncate(path: u64, len: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let p = proc();
    let lp = match p.lookup(AT_FDCWD, &path, true) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let h = host_path(&lp);
    let Ok(mut d) = fs::read_shared(&h).map(Bytes) else { return -ENOENT };
    if !grow(&mut d, len as usize) {
        return -EFBIG;
    }
    d.truncate(len as usize);
    if !d.save(&h) {
        return -EACCES;
    }
    persist::mark_dirty();
    0
}

fn sys_ftruncate(fd: u64, len: u64) -> i64 {
    let h = match proc().handle(fd) {
        Ok(h) => h,
        Err(e) => return e,
    };
    let mut h = h.borrow_mut();
    match &mut *h {
        Handle::File(f) if f.write => {
            if !grow(&mut f.data, len as usize) {
                return -EFBIG;
            }
            if f.data.len() != len as usize {
                f.data.truncate(len as usize);
            }
            f.dirty = true;
            spread(f, 0, 0);
            0
        }
        _ => -EINVAL,
    }
}

fn sys_statfs(buf: u64) -> i64 {
    let st = orbyt_kernel::memory::raw_stats();
    let mut b = [0u8; 120];
    b[0..8].copy_from_slice(&0xEF53u64.to_le_bytes());
    b[8..16].copy_from_slice(&4096u64.to_le_bytes());
    let blocks = (st.heap_total_bytes / 4096) as u64;
    let free = (st.heap_free_bytes / 4096) as u64;
    b[16..24].copy_from_slice(&blocks.to_le_bytes());
    b[24..32].copy_from_slice(&free.to_le_bytes());
    b[32..40].copy_from_slice(&free.to_le_bytes());
    b[40..48].copy_from_slice(&1_000_000u64.to_le_bytes());
    b[48..56].copy_from_slice(&500_000u64.to_le_bytes());
    b[64..72].copy_from_slice(&255u64.to_le_bytes());
    b[72..80].copy_from_slice(&4096u64.to_le_bytes());
    if put(buf, &b) {
        0
    } else {
        -EFAULT
    }
}

// ── Processes ──

/// `execve`: replaces the program of the current process in place (same pid, same
/// descriptors except close-on-exec ones).
fn sys_execve(f: &mut SysFrame, dirfd: i64, path: u64, argv: u64, envp: u64) -> i64 {
    let Some(path) = ucstr(path) else { return -EFAULT };
    let (Some(argv), Some(env)) = (ustr_array(argv), ustr_array(envp)) else { return -EFAULT };
    let p = proc();
    let mut lp = match p.abs(dirfd, &path) {
        Ok(v) => v,
        Err(e) => return e,
    };
    if lp == "/proc/self/exe" {
        lp = p.exe.clone();
    }
    let Ok(real) = resolve(&p.links, &lp, true) else { return -ELOOP };
    let h = host_path(&real);
    if !fs::exists(&h) || fs::is_dir(&h) {
        return -ENOENT;
    }
    let argv = if argv.is_empty() { vec![lp.clone()] } else { argv };
    let cwd = p.cwd.clone();
    let img = match prepare_image(&p.links, &cwd, &lp, argv, mm::on()) {
        Ok(i) => i,
        Err(e) => {
            orbyt_kernel::serial_println!("[SOLI] execve {}: {}", lp, e);
            return -ENOEXEC;
        }
    };
    let (mut base, mut size) = usermode::user_region();
    if !mm::on() && img.brk_off + (16 << 20) + STACK_BYTES > size {
        return -ENOMEM;
    }
    // Flush written files so the new program sees them.
    for fd in p.fds.iter().flatten() {
        if let Handle::File(f) = &mut *fd.borrow_mut() {
            if f.dirty {
                let _ = f.data.save(&f.hpath);
                f.dirty = false;
            }
        }
    }
    // No way back from here.
    let close: Vec<usize> = p.cloexec.iter().copied().collect();
    for fd in close {
        if fd < p.fds.len() {
            p.fds[fd] = None;
        }
    }
    p.cloexec.clear();
    drop_maps(p, true);
    if mm::on() {
        p.mm = None;
        match mm::fresh(img.brk_off) {
            Some(r) => (base, size) = r,
            None => return exit_process(f, SIGKILL as i32),
        }
        orbyt_kernel::space::load_extra(&Default::default());
    } else {
        for (a, l) in used_ranges(p) {
            unsafe { core::ptr::write_bytes(a as *mut u8, 0, l as usize) };
        }
    }
    let mask = p.threads[p.cur].mask;
    let mut t = Thread::new(p.pid);
    t.mask = mask;
    p.threads = vec![t];
    moved();
    p.cur = 0;
    for a in p.sigact.iter_mut() {
        if a.handler > SIG_IGN {
            *a = SigAct::default();
        }
    }
    let (entry, rsp) = install_image(&img, base as *mut u8, base, size, &env);
    *f = SysFrame::default();
    f.rcx = entry;
    f.r11 = 0x202;
    usermode::set_user_rsp(rsp);
    let fx = usermode::fx_area(f);
    fx.fill(0);
    fx[0..2].copy_from_slice(&0x037Fu16.to_le_bytes()); // FCW
    fx[24..28].copy_from_slice(&0x1F80u32.to_le_bytes()); // MXCSR
    usermode::set_fs_base(0);
    0
}

fn sys_uname(buf: u64) -> i64 {
    let mut b = [0u8; 390];
    for (i, s) in ["Linux", "orbytos", "6.6.0-soli", "#1 SMP OrbytOS Soli", "x86_64", "(none)"]
        .iter()
        .enumerate()
    {
        b[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
    }
    if put(buf, &b) {
        0
    } else {
        -EFAULT
    }
}

fn sys_prlimit(res: u64, new: u64, old: u64) -> i64 {
    if old != 0 {
        let (cur, max) = match res {
            3 => (STACK_BYTES, u64::MAX),
            7 => (NOFILE.load(core::sync::atomic::Ordering::Relaxed), NOFILE_MAX as u64),
            _ => (u64::MAX, u64::MAX),
        };
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&cur.to_le_bytes());
        b[8..].copy_from_slice(&max.to_le_bytes());
        if !put(old, &b) {
            return -EFAULT;
        }
    }
    if new != 0 && res == 7 {
        let Some(n) = get_u64(new) else { return -EFAULT };
        NOFILE.fetch_max(n.min(NOFILE_MAX as u64), core::sync::atomic::Ordering::Relaxed);
    }
    0
}

fn sys_sysinfo(buf: u64) -> i64 {
    let st = orbyt_kernel::memory::raw_stats();
    let mut b = [0u8; 112];
    b[0..8].copy_from_slice(&((timer::uptime_ms() / 1000) as i64).to_le_bytes());
    b[32..40].copy_from_slice(&(st.heap_total_bytes as u64).to_le_bytes());
    b[40..48].copy_from_slice(&(st.heap_free_bytes as u64).to_le_bytes());
    b[80..82].copy_from_slice(&1u16.to_le_bytes());
    b[104..108].copy_from_slice(&1u32.to_le_bytes());
    if put(buf, &b) {
        0
    } else {
        -EFAULT
    }
}

fn sys_arch_prctl(code: u64, addr: u64) -> i64 {
    match code {
        0x1002 => {
            usermode::set_fs_base(addr);
            let p = proc();
            let c = p.cur;
            p.threads[c].fs = addr;
            0
        }
        0x1001 => 0,
        0x1003 | 0x1004 => {
            let p = proc();
            let v = if code == 0x1003 { p.threads[p.cur].fs } else { 0 };
            if put(addr, &v.to_le_bytes()) {
                0
            } else {
                -EFAULT
            }
        }
        0x3001 | 0x3002 => -EINVAL, // CET
        _ => -EINVAL,
    }
}

// ── Time ──

/// Clocks for programs. Linux reads them in user space (vDSO) in nanoseconds; Chromium
/// asks hundreds of times a second. The CPU's time-stamp counter, measured against the
/// HPET once, gives nanoseconds for the cost of one instruction (the HPET and the CMOS
/// clock are slow to read in a virtual machine, and the timer only counts milliseconds).
mod clock {
    use orbyt_kernel::{hpet, io, timer};
    use alloc::vec::Vec;
    static mut NS0: u64 = 0;
    /// TSC ticks per nanosecond, 32.32 fixed point (0 = not measured yet).
    static mut RATE: u64 = 0;
    /// Wall clock (ns since 1970) at `NS0`.
    static mut REAL0: u64 = 0;

    /// The TSC's rate as measured by [`calibrate`]; RATE is adjusted around it.
    static mut RATE_CAL: u64 = 0;
    /// The core whose TSC the anchor is.
    static mut ANCHOR_CPU: usize = usize::MAX;
    static mut CAL_TRIES: u32 = 0;
    /// The kernel's nanoseconds per TSC tick (32.32) when it keeps time with it.
    static mut TSC_MULT: u64 = 0;

    /// Measures the TSC's rate against the system tick (which CPU 0 keeps), spinning: no
    /// halts, which stop the TSC. Not against the HPET: VirtualBox holds it back while a
    /// timer is pending, and short spans came out two or three times too fast. 48 ms, once.
    fn calibrate() {
        if !hpet::present() {
            return;
        }
        // On the CPU that counts the tick, with interrupts off, it would never advance
        // (system calls that sleep turn them on the same way).
        let on = orbyt_kernel::smp::cpu_index() == 0 && !io::interrupts_enabled();
        if on {
            #[cfg(not(target_arch = "wasm32"))]
            unsafe { core::arch::asm!("sti") };
        }
        measure();
        if on {
            #[cfg(not(target_arch = "wasm32"))]
            unsafe { core::arch::asm!("cli") };
        }
    }

    fn measure() {
        // The next change of the tick, by the TSC (None: it does not come).
        let edge = |from: u64| -> Option<(u64, u64)> {
            let t0 = io::rdtsc();
            loop {
                let (u, t) = (timer::uptime_ms(), io::rdtsc());
                if u > from {
                    return Some((u, t));
                }
                if t.wrapping_sub(t0) > 2_000_000_000 {
                    return None;
                }
                core::hint::spin_loop();
            }
        };
        let mut seen: Vec<u64> = Vec::new();
        for _ in 0..3 {
            let Some((u0, t0)) = edge(timer::uptime_ms()) else { break };
            let Some((u1, t1)) = edge(u0 + 15) else { break };
            if t1 > t0 {
                seen.push((((t1 - t0) as u128) << 32).wrapping_div((u1 - u0) as u128 * 1_000_000) as u64);
            }
        }
        seen.sort_unstable();
        if let Some(&mid) = seen.get(seen.len() / 2) {
            unsafe {
                RATE = mid;
                RATE_CAL = mid;
            }
            if option_env!("ORBYT_TK_GUI_WATCH").is_some() {
                let mhz: Vec<u64> = seen.iter().map(|r| (*r as u128 * 1000 >> 32) as u64).collect();
                orbyt_kernel::serial_println!("[SOLI] reloj: TSC a {:?} MHz", mhz);
            }
        }
    }

    /// Last anchor: TSC and clock at the same moment, and the system tick then.
    static mut TSC_A: u64 = 0;
    static mut NS_A: u64 = 0;
    static mut UP_A: u64 = 0;
    /// The clock never passes this before the next anchor.
    static mut CAP: u64 = 0;
    /// How far the clock may run ahead of the last tick (ticks are 4 ms apart, and one may
    /// come late while its core is busy).
    const LEAD: u64 = 12_000_000;

    fn tick_ns() -> u64 {
        timer::now_ns()
    }

    /// Nanoseconds since start. Where the kernel keeps time with the TSC, that. Otherwise the
    /// system tick says the time and the TSC only fills in
    /// between ticks: a virtual machine's TSC is not trustworthy (it stops while its core
    /// halts and then jumps, by whole seconds at times, and its rate varies), so it can
    /// move the clock a few milliseconds from the tick at most. It never goes back.
    pub fn mono_ns() -> u64 {
        unsafe {
            if NS0 == 0 {
                NS0 = tick_ns().max(1);
                NS_A = NS0;
                REAL0 = orbyt_kernel::net::cookies::now() as u64 * 1_000_000_000 + (timer::uptime_ms() % 1000) * 1_000_000;
            }
            // Each core's TSC counts on its own: only the core Linux programs run on, the
            // one the vDSO reads it on, keeps the anchor.
            let cpu = orbyt_kernel::smp::cpu_index();
            if orbyt_kernel::thread::user_cpu() != Some(cpu) {
                return tick_ns().max(NS_A);
            }
            if RATE_CAL == 0 && CAL_TRIES < 3 && !timer::tsc::on() {
                CAL_TRIES += 1;
                calibrate();
            }
            if timer::tsc::on() {
                // The kernel's clock is the TSC itself: one anchor is good for ever.
                if cpu != ANCHOR_CPU {
                    let (t, ns, mult) = timer::tsc::sample();
                    ANCHOR_CPU = cpu;
                    (TSC_A, NS_A, CAP) = (t, ns.max(NS_A), u64::MAX);
                    TSC_MULT = mult;
                    GEN += 1;
                }
                return NS_A + ((io::rdtsc().saturating_sub(TSC_A) as u128 * TSC_MULT as u128) >> 32) as u64;
            }
            let (t, up) = (io::rdtsc(), timer::uptime_ms());
            let est = if cpu == ANCHOR_CPU && RATE != 0 && t > TSC_A {
                (NS_A + ((((t - TSC_A) as u128) << 32) / RATE as u128) as u64).min(CAP)
            } else {
                NS_A
            };
            if up == UP_A && cpu == ANCHOR_CPU && t >= TSC_A {
                return est;
            }
            let lo = up * 1_000_000;
            if RATE != 0 && cpu == ANCHOR_CPU {
                if est > lo + 5_000_000 {
                    RATE = (RATE + RATE / 64).min(RATE_CAL * 2);
                } else if est < lo {
                    RATE = (RATE - RATE / 512).max(RATE_CAL / 2);
                }
            }
            ANCHOR_CPU = cpu;
            TSC_A = t;
            UP_A = up;
            NS_A = est.max(lo);
            CAP = NS_A.max(lo + LEAD);
            GEN += 1;
            NS_A
        }
    }

    /// How late the timer interrupts are, in microseconds (profiling).
    pub fn late_us() -> i64 {
        (timer::uptime_ms() as i64 - timer::interrupts() as i64 * 4) * 1000
    }

    /// Changes every time the anchor moves (see [`vdso_params`]).
    static mut GEN: u64 = 0;

    pub fn gen() -> u64 {
        unsafe { GEN }
    }

    /// What the vDSO needs to tell the time by itself: TSC at the anchor, nanoseconds at
    /// the anchor, nanoseconds per TSC tick (32.32 fixed point) and wall clock minus
    /// monotonic clock. None until the TSC rate is known.
    pub fn vdso_params() -> Option<[u64; 6]> {
        unsafe {
            if TSC_MULT != 0 {
                return Some([TSC_A, NS_A, TSC_MULT, REAL0.wrapping_sub(NS0), CAP, GEN]);
            }
            if RATE == 0 {
                return None;
            }
            Some([TSC_A, NS_A, ((1u128 << 64) / RATE as u128) as u64, REAL0.wrapping_sub(NS0), CAP, GEN])
        }
    }

    /// Wall-clock nanoseconds since 1970.
    pub fn real_ns() -> u64 {
        let m = mono_ns();
        unsafe { REAL0 + (m - NS0) }
    }
}

/// Milliseconds (rounded up) until the absolute time at `p` of clock `clk`: measured on the
/// clock programs read, which does not start with the tick counter.
fn abs_left_ms(clk: u64, p: u64) -> Option<u64> {
    let target = get_u64(p)?.saturating_mul(1_000_000_000).saturating_add(get_u64(p + 8)?);
    let now = match clk {
        0 | 5 | 8 | 11 => clock::real_ns(),
        _ => clock::mono_ns(),
    };
    Some(target.saturating_sub(now).div_ceil(1_000_000))
}

fn read_timespec_ms(p: u64) -> Option<u64> {
    let s = get_u64(p)?;
    let ns = get_u64(p + 8)?;
    Some(s.saturating_mul(1000).saturating_add(ns.div_ceil(1_000_000)))
}

/// Nanoseconds that never repeat: the clock counts milliseconds, so calls within one get
/// the next nanosecond (programs build unique names and ordering from the time).
fn fine_ns(ns: u64, which: usize) -> u64 {
    static mut LAST: [u64; 2] = [0; 2];
    let last = unsafe { &mut (*core::ptr::addr_of_mut!(LAST))[which] };
    let v = if ns > *last { ns } else { *last + 1 };
    *last = v;
    v
}

fn sys_clock_gettime(clk: u64, ts: u64) -> i64 {
    let (sec, nsec) = match clk {
        0 | 5 | 8 | 11 => {
            let ns = fine_ns(clock::real_ns(), 0);
            (ns / 1_000_000_000, ns % 1_000_000_000)
        }
        _ => {
            let ns = fine_ns(clock::mono_ns(), 1);
            (ns / 1_000_000_000, ns % 1_000_000_000)
        }
    };
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&sec.to_le_bytes());
    b[8..].copy_from_slice(&nsec.to_le_bytes());
    if put(ts, &b) {
        0
    } else {
        -EFAULT
    }
}

fn sys_gettimeofday(tv: u64) -> i64 {
    if tv == 0 {
        return 0;
    }
    let mut b = [0u8; 16];
    let ns = clock::real_ns();
    b[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    b[8..].copy_from_slice(&((ns % 1_000_000_000) / 1000).to_le_bytes());
    if put(tv, &b) {
        0
    } else {
        -EFAULT
    }
}

/// Name of a Linux x86-64 system call, for reports.
pub fn sys_name(nr: u64) -> &'static str {
    match nr {
        22 => "pipe",
        29 => "shmget",
        30 => "shmat",
        38 => "setitimer",
        40 => "sendfile",
        41 => "socket",
        42 => "connect",
        43 => "accept",
        44 => "sendto",
        45 => "recvfrom",
        46 => "sendmsg",
        47 => "recvmsg",
        48 => "shutdown",
        49 => "bind",
        50 => "listen",
        51 => "getsockname",
        52 => "getpeername",
        53 => "socketpair",
        54 => "setsockopt",
        55 => "getsockopt",
        56 => "clone",
        57 => "fork (procesos nuevos)",
        58 => "vfork",
        64 => "semget",
        78 => "getdents",
        101 => "ptrace",
        127 => "rt_sigpending",
        128 => "rt_sigtimedwait",
        130 => "rt_sigsuspend",
        141 => "setpriority",
        142 => "sched_setparam",
        161 => "chroot",
        165 => "mount",
        213 => "epoll_create",
        232 => "epoll_wait",
        233 => "epoll_ctl",
        253 => "inotify_init",
        254 => "inotify_add_watch",
        281 => "epoll_pwait",
        282 => "signalfd",
        283 => "timerfd_create",
        284 => "eventfd",
        286 => "timerfd_settime",
        288 => "accept4",
        290 => "eventfd2",
        291 => "epoll_create1",
        293 => "pipe2",
        294 => "inotify_init1",
        299 => "recvmmsg",
        307 => "sendmmsg",
        319 => "memfd_create",
        425 => "io_uring_setup",
        _ => "desconocida",
    }
}

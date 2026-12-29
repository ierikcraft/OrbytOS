//! The parts of /proc and /sys that programs read to learn about themselves and the
//! machine: process status, memory map, command line, limits, CPU count, uptime.

use super::*;

fn cpus() -> usize {
    orbyt_kernel::smp::cpus_online().max(1)
}

/// The process a /proc path speaks of, and the rest of the path. `/proc/self` and
/// `/proc/thread-self` are the running one; `/proc/<pid>` any live one.
fn split(lp: &str) -> Option<(usize, &str)> {
    let rest = lp.strip_prefix("/proc/")?;
    let (head, tail) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let idx = if head == "self" || head == "thread-self" {
        unsafe { CUR }
    } else {
        let pid: i64 = head.parse().ok()?;
        tasks().iter().position(|t| t.pid == pid && t.threads.iter().any(|th| th.state != TState::Dead))?
    };
    if idx == NONE {
        return None;
    }
    // /proc/<pid>/task/<tid>/… reads as the process.
    let tail = match tail.strip_prefix("task/") {
        Some(t) => t.find('/').map(|i| &t[i + 1..]).unwrap_or(""),
        None => tail,
    };
    Some((idx, tail))
}

fn name_of(p: &Proc) -> String {
    let n = p.exe.rsplit('/').next().unwrap_or("prog");
    n.chars().take(15).collect()
}

fn kib(bytes: u64) -> u64 {
    bytes / 1024
}

fn status(p: &Proc) -> String {
    let threads = p.alive().max(1);
    let size = kib(p.mmap_low.saturating_sub(p.base) / 2 + 64 * 1024 * 1024);
    let mask = p.threads.get(p.cur).map(|t| t.mask).unwrap_or(0);
    let mut ign = 0u64;
    let mut cgt = 0u64;
    for sig in 1..=64u64 {
        match p.sigact[sig as usize].handler {
            SIG_IGN => ign |= bit(sig),
            0 => {}
            _ => cgt |= bit(sig),
        }
    }
    format!(
        "Name:\t{name}\nUmask:\t0022\nState:\tR (running)\nTgid:\t{pid}\nNgid:\t0\nPid:\t{pid}\nPPid:\t{ppid}\nTracerPid:\t0\n\
Uid:\t0\t0\t0\t0\nGid:\t0\t0\t0\t0\nFDSize:\t{fds}\nGroups:\t0\nNStgid:\t{pid}\nNSpid:\t{pid}\nNSpgid:\t{pgid}\nNSsid:\t{pgid}\n\
VmPeak:\t{size} kB\nVmSize:\t{size} kB\nVmLck:\t0 kB\nVmPin:\t0 kB\nVmHWM:\t{rss} kB\nVmRSS:\t{rss} kB\nRssAnon:\t{rss} kB\nRssFile:\t0 kB\nRssShmem:\t0 kB\n\
VmData:\t{size} kB\nVmStk:\t8192 kB\nVmExe:\t0 kB\nVmLib:\t0 kB\nVmPTE:\t0 kB\nVmSwap:\t0 kB\nHugetlbPages:\t0 kB\nCoreDumping:\t0\nTHP_enabled:\t0\n\
Threads:\t{threads}\nSigQ:\t0/63431\nSigPnd:\t0000000000000000\nShdPnd:\t{pnd:016x}\nSigBlk:\t{blk:016x}\nSigIgn:\t{ign:016x}\nSigCgt:\t{cgt:016x}\n\
CapInh:\t0000000000000000\nCapPrm:\t000001ffffffffff\nCapEff:\t000001ffffffffff\nCapBnd:\t000001ffffffffff\nCapAmb:\t0000000000000000\n\
NoNewPrivs:\t0\nSeccomp:\t0\nSeccomp_filters:\t0\nSpeculation_Store_Bypass:\tnot vulnerable\n\
Cpus_allowed:\t{cpumask:x}\nCpus_allowed_list:\t0-{lastcpu}\nMems_allowed:\t1\nMems_allowed_list:\t0\n\
voluntary_ctxt_switches:\t0\nnonvoluntary_ctxt_switches:\t0\n",
        name = name_of(p),
        pid = p.pid,
        ppid = p.ppid,
        pgid = p.pgid,
        fds = p.fds.len().max(64),
        size = size,
        rss = size / 2,
        threads = threads,
        pnd = p.pending,
        blk = mask,
        ign = ign,
        cgt = cgt,
        cpumask = (1u64 << cpus().min(63)) - 1,
        lastcpu = cpus() - 1,
    )
}

fn stat(p: &Proc) -> String {
    let ticks = timer::uptime_ms() / 10;
    let vsize = p.mmap_low.saturating_sub(p.base) / 2 + 64 * 1024 * 1024;
    // pid (comm) state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt
    // utime stime cutime cstime priority nice num_threads itrealvalue starttime vsize rss
    // rsslim startcode endcode startstack kstkesp kstkeip signal blocked sigignore
    // sigcatch wchan nswap cnswap exit_signal processor rt_priority policy
    // delayacct_blkio_ticks guest_time cguest_time start_data end_data start_brk arg_start
    // arg_end env_start env_end exit_code
    format!(
        "{} ({}) R {} {} {} 0 -1 4194560 0 0 0 0 {} 0 0 0 20 0 {} 0 0 {} {} 18446744073709551615 {} {} {} 0 0 0 0 0 0 0 0 0 17 0 0 0 0 0 0 {} {} {} 0 0 0 0 0\n",
        p.pid,
        name_of(p),
        p.ppid,
        p.pgid,
        p.pgid,
        ticks,
        p.alive().max(1),
        vsize,
        vsize / 4096 / 2,
        p.base,
        p.base + 0x100_0000,
        p.base + p_size(p) - 0x1000,
        p.brk_start,
        p.brk_start,
        p.brk_cur,
    )
}

fn p_size(p: &Proc) -> u64 {
    let (base, size) = usermode::user_region();
    if base == p.base {
        size
    } else {
        p.mmap_low.saturating_sub(p.base) + STACK_BYTES + 0x10_0000
    }
}

fn maps(p: &Proc) -> String {
    if mm::on() {
        return mm::maps(p);
    }
    let size = p_size(p);
    let top = p.base + size;
    let stack_lo = top - STACK_BYTES;
    let mut s = String::new();
    // Program and heap, the mmap area, the vDSO and the stack.
    s.push_str(&format!("{:x}-{:x} r-xp 00000000 00:00 0 {}\n", p.base, p.brk_start.max(p.base + 0x1000), p.exe));
    if p.brk_cur > p.brk_start {
        s.push_str(&format!("{:x}-{:x} rw-p 00000000 00:00 0 [heap]\n", p.brk_start, p.brk_cur));
    }
    let lo = p.mmap_low.max(p.brk_cur);
    let hi = if p.vdso != 0 { p.vdso } else { stack_lo };
    if hi > lo {
        s.push_str(&format!("{:x}-{:x} rw-p 00000000 00:00 0 \n", lo, hi));
    }
    if p.vdso != 0 {
        s.push_str(&format!("{:x}-{:x} r-xp 00000000 00:00 0 [vdso]\n", p.vdso, p.vdso + 0x1000));
    }
    s.push_str(&format!("{:x}-{:x} rw-p 00000000 00:00 0 [stack]\n", stack_lo, top));
    s
}

fn cmdline(p: &Proc) -> Vec<u8> {
    let mut v = Vec::new();
    let args = if p.argv.is_empty() { vec![p.exe.clone()] } else { p.argv.clone() };
    for a in args {
        v.extend_from_slice(a.as_bytes());
        v.push(0);
    }
    v
}

fn environ(p: &Proc) -> Vec<u8> {
    let mut v = Vec::new();
    for e in &p.env {
        v.extend_from_slice(e.as_bytes());
        v.push(0);
    }
    v
}

const LIMITS: &str = "Limit                     Soft Limit           Hard Limit           Units     \n\
Max cpu time              unlimited            unlimited            seconds   \n\
Max file size             unlimited            unlimited            bytes     \n\
Max data size             unlimited            unlimited            bytes     \n\
Max stack size            8388608              unlimited            bytes     \n\
Max core file size        0                    unlimited            bytes     \n\
Max resident set          unlimited            unlimited            bytes     \n\
Max processes             63431                63431                processes \n\
Max open files            1024                 1024                 files     \n\
Max locked memory         8388608              8388608              bytes     \n\
Max address space         unlimited            unlimited            bytes     \n\
Max file locks            unlimited            unlimited            locks     \n\
Max pending signals       63431                63431                signals   \n\
Max msgqueue size         819200               819200               bytes     \n\
Max nice priority         0                    0                    \n\
Max realtime priority     0                    0                    \n\
Max realtime timeout      unlimited            unlimited            us        \n";

const MOUNTS: &str = "orbytfs / orbytfs rw,relatime 0 0\nproc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\n\
sysfs /sys sysfs ro,nosuid,nodev,noexec,relatime 0 0\ndevtmpfs /dev devtmpfs rw,nosuid 0 0\ntmpfs /dev/shm tmpfs rw,nosuid,nodev 0 0\n\
tmpfs /tmp tmpfs rw,nosuid,nodev 0 0\n";

const MOUNTINFO: &str = "1 0 0:1 / / rw,relatime shared:1 - orbytfs orbytfs rw\n2 1 0:2 / /proc rw,nosuid,nodev,noexec,relatime shared:2 - proc proc rw\n\
3 1 0:3 / /sys ro,nosuid,nodev,noexec,relatime shared:3 - sysfs sysfs ro\n4 1 0:4 / /dev rw,nosuid shared:4 - devtmpfs devtmpfs rw\n\
5 4 0:5 / /dev/shm rw,nosuid,nodev shared:5 - tmpfs tmpfs rw\n6 1 0:6 / /tmp rw,nosuid,nodev shared:6 - tmpfs tmpfs rw\n";

fn uuid() -> String {
    let mut b = [0u8; 16];
    orbyt_kernel::random::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{:02x}", x)).collect();
    format!("{}-{}-{}-{}-{}\n", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn boot_id() -> String {
    static mut ID: Option<String> = None;
    unsafe { (*core::ptr::addr_of_mut!(ID)).get_or_insert_with(uuid).clone() }
}

fn cpu_range() -> String {
    if cpus() == 1 {
        String::from("0\n")
    } else {
        format!("0-{}\n", cpus() - 1)
    }
}

/// Contents of a virtual file under /proc or /sys, if it is one.
pub(crate) fn file(lp: &str) -> Option<Vec<u8>> {
    if let Some(t) = netlink::file(lp) {
        return Some(t.into_bytes());
    }
    let up_ms = timer::uptime_ms();
    let text: String = match lp {
        "/proc/uptime" => format!("{}.{:02} {}.{:02}\n", up_ms / 1000, (up_ms % 1000) / 10, up_ms / 1000 * cpus() as u64 / 2, 0),
        "/proc/loadavg" => format!("0.50 0.40 0.30 1/{} {}\n", tasks().len().max(1), tasks().iter().map(|t| t.pid).max().unwrap_or(1)),
        "/proc/stat" => {
            let t = up_ms / 10;
            let mut s = format!("cpu  {} 0 {} {} 0 0 0 0 0 0\n", t / 4, t / 8, t * cpus() as u64);
            for i in 0..cpus() {
                s.push_str(&format!("cpu{} {} 0 {} {} 0 0 0 0 0 0\n", i, t / 4, t / 8, t));
            }
            let btime = (clock::real_ns() / 1_000_000_000).saturating_sub(up_ms / 1000);
            s.push_str(&format!("intr 0\nctxt 0\nbtime {}\nprocesses {}\nprocs_running 1\nprocs_blocked 0\nsoftirq 0\n", btime, tasks().len()));
            s
        }
        "/proc/mounts" => String::from(MOUNTS),
        "/proc/filesystems" => String::from("nodev\tproc\nnodev\tsysfs\nnodev\ttmpfs\nnodev\tdevtmpfs\n\torbytfs\n"),
        "/proc/swaps" => String::from("Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n"),
        "/proc/sys/kernel/osrelease" => String::from("6.6.0-soli\n"),
        "/proc/sys/kernel/ostype" => String::from("Linux\n"),
        "/proc/sys/kernel/hostname" => String::from("orbytos\n"),
        "/proc/sys/kernel/pid_max" => String::from("4194304\n"),
        "/proc/sys/kernel/threads-max" => String::from("63431\n"),
        "/proc/sys/kernel/random/uuid" => uuid(),
        "/proc/sys/kernel/random/boot_id" => boot_id(),
        "/proc/sys/kernel/random/entropy_avail" => String::from("256\n"),
        "/proc/sys/kernel/random/poolsize" => String::from("256\n"),
        "/proc/sys/kernel/yama/ptrace_scope" => String::from("1\n"),
        "/proc/sys/kernel/perf_event_paranoid" => String::from("4\n"),
        "/proc/sys/kernel/shmmax" => String::from("18446744073692774399\n"),
        "/proc/sys/kernel/unprivileged_userns_clone" => String::from("0\n"),
        "/proc/sys/user/max_user_namespaces" => String::from("0\n"),
        "/proc/sys/vm/overcommit_memory" => String::from("0\n"),
        "/proc/sys/vm/max_map_count" => String::from("65530\n"),
        "/proc/sys/fs/file-max" => String::from("9223372036854775807\n"),
        "/proc/sys/fs/nr_open" => String::from("1048576\n"),
        "/proc/sys/fs/inotify/max_user_watches" => String::from("65536\n"),
        "/proc/sys/fs/inotify/max_user_instances" => String::from("128\n"),
        "/proc/sys/net/core/somaxconn" => String::from("4096\n"),
        "/proc/sys/net/ipv4/ip_local_port_range" => String::from("32768\t60999\n"),
        "/sys/devices/system/cpu/online" | "/sys/devices/system/cpu/possible" | "/sys/devices/system/cpu/present" => cpu_range(),
        "/sys/devices/system/node/online" | "/sys/devices/system/node/possible" => String::from("0\n"),
        "/sys/kernel/mm/transparent_hugepage/enabled" => String::from("always madvise [never]\n"),
        "/sys/dev/char/81:0/uevent" | "/sys/class/video4linux/video0/uevent" if cam::is_device(cam::DEVICE) => String::from("MAJOR=81\nMINOR=0\nDEVNAME=video0\n"),
        "/sys/class/video4linux/video0/dev" if cam::is_device(cam::DEVICE) => String::from("81:0\n"),
        "/sys/class/video4linux/video0/index" if cam::is_device(cam::DEVICE) => String::from("0\n"),
        "/sys/class/video4linux/video0/name" if cam::is_device(cam::DEVICE) => format!("{}\n", cam::name_shown()),
        "/sys/fs/cgroup/cpu.max" => String::from("max 100000\n"),
        "/sys/fs/cgroup/memory.max" => String::from("max\n"),
        _ => {
            if let Some(rest) = lp.strip_prefix("/sys/devices/system/cpu/cpu") {
                let (n, tail) = rest.split_once('/')?;
                let n: usize = n.parse().ok()?;
                if n >= cpus() {
                    return None;
                }
                return Some(match tail {
                    "online" => String::from("1\n"),
                    "cpufreq/cpuinfo_max_freq" | "cpufreq/scaling_max_freq" | "cpufreq/scaling_cur_freq" | "cpufreq/cpuinfo_min_freq" => {
                        String::from("2000000\n")
                    }
                    "topology/core_id" | "topology/physical_package_id" | "topology/die_id" => format!("{}\n", if tail.ends_with("core_id") { n } else { 0 }),
                    "topology/thread_siblings_list" | "topology/core_cpus_list" => format!("{}\n", n),
                    "topology/core_siblings_list" | "topology/package_cpus_list" => cpu_range(),
                    _ => return None,
                }
                .into_bytes());
            }
            let (idx, tail) = split(lp)?;
            let p = &tasks()[idx];
            return Some(match tail {
                "status" => status(p).into_bytes(),
                "stat" => stat(p).into_bytes(),
                "statm" => {
                    let pages = p_size(p) / 4096 / 2;
                    format!("{} {} 0 0 0 {} 0\n", pages, pages / 2, pages).into_bytes()
                }
                "cmdline" => cmdline(p),
                "environ" => environ(p),
                "comm" => format!("{}\n", name_of(p)).into_bytes(),
                "maps" => maps(p).into_bytes(),
                "smaps" | "smaps_rollup" => maps(p).into_bytes(),
                "limits" => String::from(LIMITS).into_bytes(),
                "mounts" => String::from(MOUNTS).into_bytes(),
                "mountinfo" => String::from(MOUNTINFO).into_bytes(),
                "cgroup" => String::from("0::/\n").into_bytes(),
                "oom_score_adj" | "oom_adj" | "oom_score" => String::from("0\n").into_bytes(),
                "loginuid" => String::from("4294967295\n").into_bytes(),
                "sessionid" => String::from("4294967295\n").into_bytes(),
                "wchan" => String::from("0").into_bytes(),
                "personality" => String::from("00000000\n").into_bytes(),
                "timerslack_ns" => String::from("50000\n").into_bytes(),
                "io" => String::from("rchar: 0\nwchar: 0\nsyscr: 0\nsyscw: 0\nread_bytes: 0\nwrite_bytes: 0\ncancelled_write_bytes: 0\n").into_bytes(),
                "auxv" => alloc::vec![0u8; 16],
                "uid_map" | "gid_map" => String::from("         0          0 4294967295\n").into_bytes(),
                "setgroups" => String::from("allow\n").into_bytes(),
                _ => return None,
            });
        }
    };
    Some(text.into_bytes())
}

/// Directories of the virtual /proc and /sys.
pub(crate) fn is_dir(lp: &str) -> bool {
    if matches!(
        lp,
        "/sys" | "/sys/devices" | "/sys/devices/system" | "/sys/devices/system/cpu" | "/sys/devices/system/node" | "/sys/fs" | "/sys/fs/cgroup"
            | "/sys/kernel" | "/sys/kernel/mm" | "/sys/kernel/mm/transparent_hugepage" | "/proc/sys" | "/proc/sys/kernel"
            | "/proc/sys/kernel/random" | "/proc/sys/kernel/yama" | "/proc/sys/vm" | "/proc/sys/fs" | "/proc/sys/fs/inotify"
            | "/proc/sys/net" | "/proc/sys/net/core" | "/proc/sys/net/ipv4" | "/proc/sys/user" | "/proc/thread-self"
    ) {
        return true;
    }
    if netlink::dir(lp).is_some() {
        return true;
    }
    if matches!(lp, "/sys/class/video4linux" | "/sys/class/video4linux/video0" | "/sys/dev" | "/sys/dev/char" | "/sys/dev/char/81:0") {
        return cam::is_device(cam::DEVICE);
    }
    if let Some(rest) = lp.strip_prefix("/sys/devices/system/cpu/cpu") {
        let (n, tail) = rest.split_once('/').unwrap_or((rest, ""));
        return n.parse::<usize>().map(|n| n < cpus()).unwrap_or(false) && matches!(tail, "" | "cpufreq" | "topology");
    }
    match split(lp) {
        Some((_, tail)) => tail.is_empty() || tail == "task" || tail == "fd" || tail == "fdinfo" || tail == "ns",
        None => false,
    }
}

/// Entries of a virtual directory (type 4 = directory, 8 = file).
pub(crate) fn list(lp: &str) -> Vec<(String, u8)> {
    let files = |v: &[&str]| v.iter().map(|n| (String::from(*n), 8u8)).collect::<Vec<_>>();
    if let Some(names) = netlink::dir(lp) {
        return names.iter().map(|n| (String::from(*n), if is_dir(&format!("{}/{}", lp, n)) { 4 } else { 8 })).collect();
    }
    match lp {
        "/sys/class/video4linux" => vec![(String::from("video0"), 4)],
        "/sys/class/video4linux/video0" => files(&["dev", "index", "name", "uevent"]),
        "/proc" => {
            let mut v: Vec<(String, u8)> = tasks()
                .iter()
                .filter(|t| t.threads.iter().any(|th| th.state != TState::Dead))
                .map(|t| (format!("{}", t.pid), 4))
                .collect();
            v.push((String::from("thread-self"), 4));
            v.push((String::from("sys"), 4));
            v.push((String::from("net"), 4));
            v.extend(files(&["uptime", "loadavg", "stat", "mounts", "filesystems", "swaps"]));
            v
        }
        "/sys/devices/system/cpu" => {
            let mut v: Vec<(String, u8)> = (0..cpus()).map(|i| (format!("cpu{}", i), 4)).collect();
            v.extend(files(&["online", "possible", "present"]));
            v
        }
        _ => match split(lp) {
            Some((idx, "")) => {
                let mut v = files(&[
                    "status", "stat", "statm", "cmdline", "environ", "comm", "maps", "smaps", "limits", "mounts", "mountinfo", "cgroup",
                    "oom_score_adj", "oom_score", "io", "auxv",
                ]);
                v.push((String::from("exe"), 10));
                v.push((String::from("fd"), 4));
                v.push((String::from("task"), 4));
                let _ = idx;
                v
            }
            Some((idx, "task")) => tasks()[idx].threads.iter().filter(|t| t.state != TState::Dead).map(|t| (format!("{}", t.tid), 4)).collect(),
            _ => Vec::new(),
        },
    }
}

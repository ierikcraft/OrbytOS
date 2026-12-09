use alloc::string::String;
use alloc::vec::Vec;

use crate::memory::SpinLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessKind {
    Kernel,
    App,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Sleeping,
}

impl ProcessState {
    pub fn as_str(self) -> &'static str {
        match self {
            ProcessState::Running => "Activo",
            ProcessState::Sleeping => "Reposo",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
    pub kind: ProcessKind,
    pub state: ProcessState,
    pub cpu_ticks: u64,
    pub mem_kb: u32,
}

struct TaskTable {
    next_pid: u32,
    procs: Vec<ProcessInfo>,
}

static TASKS: SpinLock<TaskTable> = SpinLock::new(TaskTable {
    next_pid: 100,
    procs: Vec::new(),
});

pub fn init() {
    let mut t = TASKS.lock();
    t.procs.clear();
    let daemons = [
        (0, "kernel_idle", ProcessState::Sleeping, 128),
        (1, "orbyt_compositor", ProcessState::Running, 4096),
        (2, "ps2_inputd", ProcessState::Running, 256),
        (3, "rtc_clockd", ProcessState::Sleeping, 128),
        (4, "orbytfs_vfsd", ProcessState::Running, 512),
    ];
    for &(pid, name, state, mem_kb) in &daemons {
        t.procs.push(ProcessInfo {
            pid,
            name: String::from(name),
            kind: ProcessKind::Kernel,
            state,
            cpu_ticks: 0,
            mem_kb,
        });
    }
}

pub fn spawn_process(name: &str, mem_kb: u32) -> u32 {
    let mut t = TASKS.lock();
    let pid = t.next_pid;
    t.next_pid += 1;
    t.procs.push(ProcessInfo {
        pid,
        name: String::from(name),
        kind: ProcessKind::App,
        state: ProcessState::Running,
        cpu_ticks: 1,
        mem_kb,
    });
    pid
}

pub fn kill_process(pid: u32) -> Result<(), &'static str> {
    let mut t = TASKS.lock();
    let Some(idx) = t.procs.iter().position(|p| p.pid == pid) else {
        return Err("PID no encontrado");
    };
    if t.procs[idx].kind == ProcessKind::Kernel {
        return Err("No se puede finalizar un proceso del kernel");
    }
    t.procs.remove(idx);
    Ok(())
}

pub fn heartbeat(active_pid: Option<u32>) {
    let mut t = TASKS.lock();
    for p in t.procs.iter_mut() {
        if p.pid == 1 || Some(p.pid) == active_pid {
            p.cpu_ticks += 1;
            p.state = ProcessState::Running;
        } else if p.kind == ProcessKind::App {
            p.state = ProcessState::Sleeping;
        }
    }
}

pub fn list_processes() -> Vec<ProcessInfo> {
    TASKS.lock().procs.clone()
}

//! Soli's display server: a Wayland compositor, so Linux programs with windows (GTK, Qt,
//! SDL, Chromium's Ozone/Wayland…) draw into OrbytOS windows.
//!
//! Programs connect to `$XDG_RUNTIME_DIR/wayland-0` like on any Linux desktop. The server
//! side lives here, inside Soli: it reads requests as soon as a program sends them, copies
//! the pixels of `wl_shm` buffers on commit, and composes each toplevel (its surface,
//! subsurfaces and popups) into one image that the desktop shows in a normal window.
//! The desktop hands back mouse, keyboard, resize and close events through [`send`].
//!
//! Supported: wl_compositor 4, wl_subcompositor, wl_shm (ARGB/XRGB8888), xdg_wm_base 2
//! (toplevels and popups), wl_seat 5 (pointer, keyboard with an xkb keymap), wl_output 3
//! and a stub wl_data_device_manager. Not yet: GPU buffers (linux-dmabuf/EGL), the
//! clipboard, drag and drop and per-window cursors.

use super::*;
use alloc::collections::VecDeque;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};

/// Where programs find the display (with `XDG_RUNTIME_DIR=/run/soli`, `WAYLAND_DISPLAY=wayland-0`).
pub const SOCKET: &str = "/run/soli/wayland-0";

// ───────────── Shared with the desktop (another kernel thread) ─────────────

/// A toplevel window as the desktop sees it.
pub struct Window {
    pub id: u32,
    pub title: String,
    pub app_id: String,
    pub w: u32,
    pub h: u32,
    /// 0x??RRGGBB, `w * h` (the top byte means nothing).
    pub pixels: Vec<u32>,
    /// Bumped on every new image.
    pub serial: u64,
    /// It draws all of itself, without a title bar (some Windows programs): the desktop adds none.
    pub own_frame: bool,
    /// It has a size of its own that the user cannot change.
    pub fixed: bool,
    /// Of a Windows program.
    pub windows: bool,
    /// What changed since the desktop last asked (see [`take_damage`]).
    damage: Option<Area>,
}

/// What a program asks of the desktop for one of its windows (from its own title bar).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Ask {
    /// The user is dragging it by its title bar.
    Move,
    Maximize(bool),
    Minimize,
}

/// What the desktop tells the compositor. Coordinates are relative to the window's image.
pub enum Input {
    Motion { win: u32, x: i32, y: i32 },
    Button { win: u32, button: u32, pressed: bool },
    Scroll { win: u32, dy: i32 },
    Key { win: u32, key: KeyEvent },
    Focus { win: u32 },
    Leave { win: u32 },
    Resize { win: u32, w: u32, h: u32, max: bool },
    Close { win: u32 },
}

pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;

struct Shared {
    wins: Vec<Window>,
    input: VecDeque<Input>,
    asks: VecDeque<(u32, Ask)>,
    screen: (u32, u32),
}

static SHARED: SpinLock<Shared> = SpinLock::new(Shared { wins: Vec::new(), input: VecDeque::new(), asks: VecDeque::new(), screen: (1280, 800) });

/// Windows made since the start.
pub static MADE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Windows open now: (id, title, width, height, serial).
pub fn windows() -> Vec<(u32, String, u32, u32, u64)> {
    SHARED.lock().wins.iter().filter(|w| w.serial > 0).map(|w| (w.id, w.title.clone(), w.w, w.h, w.serial)).collect()
}

/// What programs asked for since last time: (window, request).
pub fn take_asks() -> Vec<(u32, Ask)> {
    SHARED.lock().asks.drain(..).collect()
}

/// Runs `f` on a window's current image.
pub fn with_window<R>(id: u32, f: impl FnOnce(&Window) -> R) -> Option<R> {
    let s = SHARED.lock();
    s.wins.iter().find(|w| w.id == id).map(f)
}

/// Passes a desktop event to the Linux program that owns the window.
pub fn send(ev: Input) {
    let mut s = SHARED.lock();
    if s.input.len() < 4096 {
        s.input.push_back(ev);
    }
}

/// Size of the screen, reported to programs as their output.
pub fn set_screen(w: u32, h: u32) {
    SHARED.lock().screen = (w, h);
}

// ───────────── Wire format ─────────────

struct Ev {
    b: Vec<u8>,
    fds: Vec<Rc<RefCell<Handle>>>,
}

impl Ev {
    fn new(obj: u32, op: u16) -> Ev {
        let mut b = Vec::with_capacity(32);
        b.extend_from_slice(&obj.to_le_bytes());
        b.extend_from_slice(&(op as u32).to_le_bytes());
        Ev { b, fds: Vec::new() }
    }
    fn u(mut self, v: u32) -> Ev {
        self.b.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn i(self, v: i32) -> Ev {
        self.u(v as u32)
    }
    /// wl_fixed (24.8) from whole units.
    fn fx(self, v: i32) -> Ev {
        self.i(v.saturating_mul(256))
    }
    fn s(mut self, v: &str) -> Ev {
        let n = v.len() + 1;
        self.b.extend_from_slice(&(n as u32).to_le_bytes());
        self.b.extend_from_slice(v.as_bytes());
        self.b.push(0);
        while self.b.len() % 4 != 0 {
            self.b.push(0);
        }
        self
    }
    fn a(mut self, v: &[u8]) -> Ev {
        self.b.extend_from_slice(&(v.len() as u32).to_le_bytes());
        self.b.extend_from_slice(v);
        while self.b.len() % 4 != 0 {
            self.b.push(0);
        }
        self
    }
    fn fd(mut self, h: Rc<RefCell<Handle>>) -> Ev {
        self.fds.push(h);
        self
    }
}

struct Args<'a> {
    b: &'a [u8],
    i: usize,
}

impl Args<'_> {
    fn u(&mut self) -> u32 {
        let v = self.b.get(self.i..self.i + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).unwrap_or(0);
        self.i += 4;
        v
    }
    fn i(&mut self) -> i32 {
        self.u() as i32
    }
    fn s(&mut self) -> String {
        let n = self.u() as usize;
        let s = self.b.get(self.i..self.i + n.saturating_sub(1)).map(|x| String::from_utf8_lossy(x).to_string()).unwrap_or_default();
        self.i += (n + 3) & !3;
        s
    }
}

// ───────────── Objects ─────────────

#[derive(Default)]
struct Surf {
    pending: Option<u32>,
    /// Size on the screen.
    w: i32,
    h: i32,
    /// The program's image, `bw * bh`.
    img: Vec<u32>,
    bw: i32,
    bh: i32,
    /// wp_viewport: the part of the image to show (x, y, w, h) and the size to show it at.
    crop: Option<(i32, i32, i32, i32)>,
    size: Option<(i32, i32)>,
    view_changed: bool,
    frames: Vec<u32>,
    /// xdg_surface or parent surface (subsurface) using it, 0 = none.
    xdg: u32,
    parent: u32,
    children: Vec<u32>,
    pos: (i32, i32),
    /// The image has no transparency (an XRGB buffer): rows can be copied as they are.
    opaque: bool,
    /// What the program says changed since its last commit (x0, y0, x1, y1).
    damage: Option<Area>,
    /// Where it takes the pointer (None: everywhere). Outside, what is below gets it.
    input: Option<Reg>,
}

/// A wl_region: rectangles added (true) or taken away, in order.
type Reg = Vec<(bool, Area)>;

impl Surf {
    /// The pointer at this point of the surface is for it.
    fn takes(&self, x: i32, y: i32) -> bool {
        let Some(reg) = &self.input else { return true };
        reg.iter().rev().find(|(_, a)| x >= a.0 && y >= a.1 && x < a.2 && y < a.3).is_some_and(|r| r.0)
    }

    /// The part of the image that is shown.
    fn shown(&self) -> (i32, i32, i32, i32) {
        match self.crop {
            Some((x, y, w, h)) if x >= 0 && y >= 0 && x < self.bw && y < self.bh => (x, y, w.clamp(1, self.bw - x), h.clamp(1, self.bh - y)),
            _ => (0, 0, self.bw, self.bh),
        }
    }

    /// Works out the size on the screen from the image and its viewport.
    fn fit(&mut self) {
        let v = self.shown();
        (self.w, self.h) = if self.bw == 0 || self.bh == 0 { (0, 0) } else { self.size.unwrap_or((v.2, v.3)) };
    }
}

/// Left, top, right, bottom.
pub type Area = (i32, i32, i32, i32);

fn union(a: Option<Area>, b: Area) -> Area {
    match a {
        Some(a) => (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)),
        None => b,
    }
}

/// Commits where only the changed part was composed / everything was (profiling).
pub(crate) static PARTIAL: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub(crate) static WHOLE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Parts of windows the desktop put on the screen by themselves / whole desktops composed.
pub static SHOWN: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub static COMPOSED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Moves on whenever a window changes in any way: the desktop looks no further otherwise.
static CHANGES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn changes() -> u64 {
    CHANGES.load(core::sync::atomic::Ordering::Acquire)
}

fn changed() {
    CHANGES.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
}

/// The part of a window's image that changed since the last call.
pub fn take_damage(id: u32) -> Option<Area> {
    let mut s = SHARED.lock();
    // Being drawn on right now: ask again in a moment.
    s.wins.iter_mut().find(|w| w.id == id && !w.pixels.is_empty()).and_then(|w| w.damage.take())
}

enum XRole {
    None,
    Top { win: u32, obj: u32 },
    Popup { obj: u32, parent: u32, x: i32, y: i32, w: i32, h: i32 },
}

/// Colors WSoli gives the title bars of Windows, active and not: that is how a bar drawn by
/// Wine is told from the rest of the image. The desktop's own bar takes its place.
pub const BAR: [u32; 2] = [0x292B35, 0x31333D];

/// Title bar and borders a Windows program drew around its window.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Frame {
    side: i32,
    top: i32,
}

struct Xdg {
    surface: u32,
    /// What is shown of the surface.
    geom: Option<(i32, i32, i32, i32)>,
    /// What the program asked to show, `frame` included.
    asked: Option<(i32, i32, i32, i32)>,
    frame: Option<Frame>,
    /// A window of a Windows program.
    windows: bool,
    /// It fills the screen, without a frame.
    full: bool,
    /// When a resize was last sent: the program is told when it is over.
    resized: Option<u64>,
    role: XRole,
    configured: bool,
}

#[derive(Default, Clone, Copy)]
struct Pos {
    size: (i32, i32),
    rect: (i32, i32, i32, i32),
    anchor: u32,
    gravity: u32,
    offset: (i32, i32),
}

struct Buf {
    fd: Rc<RefCell<Handle>>,
    off: i32,
    w: i32,
    h: i32,
    stride: i32,
    fmt: u32,
}

enum Kind {
    Display,
    Registry,
    Callback,
    Compositor,
    Region(Reg),
    Surface(Surf),
    Shm,
    Pool(Rc<RefCell<Handle>>),
    Buffer(Buf),
    WmBase,
    Positioner(Pos),
    XdgSurface(Xdg),
    Toplevel(u32),
    Popup(u32),
    Subcompositor,
    Subsurface(u32),
    Seat,
    Pointer,
    Keyboard,
    Touch,
    Output,
    DataManager,
    /// `true` here and below: of the clipboard-only protocol (wlr data control), which Wine
    /// uses; it hears of the clipboard with or without the keyboard.
    DataDevice(bool),
    /// Kinds of data its program offers.
    DataSource(Vec<String>, bool),
    /// The clipboard as another program sees it (see `Clip::turn`).
    DataOffer(u64),
    ControlManager,
    Viewporter,
    /// Of this surface.
    Viewport(u32),
    Constraints,
    Constraint,
    RelManager,
    RelPointer,
}

fn kind_name(k: &Kind) -> &'static str {
    match k {
        Kind::Display => "wl_display",
        Kind::Registry => "wl_registry",
        Kind::Compositor => "wl_compositor",
        Kind::Region(_) => "wl_region",
        Kind::Surface(_) => "wl_surface",
        Kind::Shm => "wl_shm",
        Kind::Pool(_) => "wl_shm_pool",
        Kind::Buffer(_) => "wl_buffer",
        Kind::WmBase => "xdg_wm_base",
        Kind::XdgSurface(_) => "xdg_surface",
        Kind::Toplevel(_) => "xdg_toplevel",
        Kind::Popup(_) => "xdg_popup",
        Kind::Subcompositor => "wl_subcompositor",
        Kind::Subsurface(_) => "wl_subsurface",
        Kind::Seat => "wl_seat",
        Kind::Pointer => "wl_pointer",
        Kind::Keyboard => "wl_keyboard",
        Kind::Viewporter | Kind::Viewport(_) => "wp_viewport",
        _ => "otro",
    }
}

struct Obj {
    kind: Kind,
    ver: u32,
}

struct Client {
    pid: i64,
    rx: Rc<RefCell<Chan>>,
    tx: Rc<RefCell<Chan>>,
    buf: Vec<u8>,
    fds: VecDeque<Rc<RefCell<Handle>>>,
    objs: BTreeMap<u32, Obj>,
    /// A Windows program (Wine).
    windows: bool,
    /// Next object made here for it (they count from 0xFF000000).
    made: u32,
    /// The clipboard it was told of.
    clip: u64,
}

impl Client {
    fn send(&self, e: Ev) {
        let mut b = e.b;
        let size = b.len() as u32;
        let w = u32::from_le_bytes(b[4..8].try_into().unwrap()) | (size << 16);
        b[4..8].copy_from_slice(&w.to_le_bytes());
        let mut t = self.tx.borrow_mut();
        if t.reader_closed {
            return;
        }
        t.bytes += b.len();
        t.q.push_back(Msg { data: b, fds: e.fds, from: None, pid: 1 });
        push_wake(KEY_POLL);
    }
    fn delete_id(&self, id: u32) {
        self.send(Ev::new(1, 1).u(id));
    }
    fn surf(&mut self, id: u32) -> Option<&mut Surf> {
        match self.objs.get_mut(&id) {
            Some(Obj { kind: Kind::Surface(s), .. }) => Some(s),
            _ => None,
        }
    }
    fn xdg(&mut self, id: u32) -> Option<&mut Xdg> {
        match self.objs.get_mut(&id) {
            Some(Obj { kind: Kind::XdgSurface(s), .. }) => Some(s),
            _ => None,
        }
    }
    fn ver_of(&self, pred: impl Fn(&Kind) -> bool) -> Vec<(u32, u32)> {
        self.objs.iter().filter(|(_, o)| pred(&o.kind)).map(|(&id, o)| (id, o.ver)).collect()
    }
}

struct State {
    clients: Vec<Option<Client>>,
    next_win: u32,
    serial: u32,
    frames: Vec<(usize, u32)>,
    last_frame: u64,
    /// Pointer focus: (client, surface).
    ptr: Option<(usize, u32)>,
    /// Keyboard focus: (client, surface).
    kbd: Option<(usize, u32)>,
    mods: u32,
    /// Desktop window id → (client, xdg_surface).
    wins: BTreeMap<u32, (usize, u32)>,
    keymap: Option<Rc<RefCell<Handle>>>,
    /// Surfaces moved, came or went: windows are composed whole at the next commit.
    relayout: bool,
}

static mut ST: State = State {
    clients: Vec::new(),
    next_win: 1,
    serial: 1,
    frames: Vec::new(),
    last_frame: 0,
    ptr: None,
    kbd: None,
    mods: 0,
    wins: BTreeMap::new(),
    keymap: None,
    relayout: true,
};

fn st() -> &'static mut State {
    unsafe { &mut *core::ptr::addr_of_mut!(ST) }
}

fn next_serial() -> u32 {
    let s = st();
    s.serial = s.serial.wrapping_add(1);
    s.serial
}

fn now32() -> u32 {
    timer::uptime_ms() as u32
}

/// Whether any program is connected (the scheduler then keeps checking for input).
pub(crate) fn active() -> bool {
    st().clients.iter().any(|c| c.is_some())
}

/// Forgets every client (the Linux session ended).
pub(crate) fn reset() {
    drag_reset();
    let s = st();
    s.clients.clear();
    s.frames.clear();
    s.wins.clear();
    s.ptr = None;
    s.kbd = None;
    s.mods = 0;
    s.keymap = None;
    *clip() = Clip { owner: None, turn: 1, seen: 0, pull: None };
    let mut sh = SHARED.lock();
    sh.wins.clear();
    sh.input.clear();
}

/// The display socket's file, so programs that look for it find it.
pub(crate) fn prepare() {
    let _ = fs::mkdir(&host_path("/run"));
    let _ = fs::mkdir(&host_path("/run/soli"));
    let _ = fs::write_file(&host_path(SOCKET), &[]);
}

/// A program connects to the display: `s` becomes its end of the connection.
pub(crate) fn connect(s: &mut UnixSock) -> i64 {
    let to_srv = Rc::new(RefCell::new(Chan::default()));
    to_srv.borrow_mut().server = true;
    let to_cli = Rc::new(RefCell::new(Chan::default()));
    s.state = UState::Connected(UnixEnd { rx: to_cli.clone(), tx: to_srv.clone() });
    s.peer = Some(String::from(SOCKET));
    let mut objs = BTreeMap::new();
    objs.insert(1, Obj { kind: Kind::Display, ver: 1 });
    let c = Client { pid: proc().pid, rx: to_srv, tx: to_cli, buf: Vec::new(), fds: VecDeque::new(), objs, windows: proc().exe.contains("/wine"), made: 0xFF00_0000, clip: 0 };
    let cl = &mut st().clients;
    match cl.iter().position(|c| c.is_none()) {
        Some(i) => cl[i] = Some(c),
        None => cl.push(Some(c)),
    }
    orbyt_kernel::serial_println!("[SOLI] Wayland: programa conectado (pid {})", proc().pid);
    0
}

// ───────────── Requests ─────────────

const GLOBALS: [(u32, &str, u32); 11] = [
    (1, "wl_compositor", 4),
    (2, "wl_shm", 1),
    (3, "xdg_wm_base", 2),
    (4, "wl_seat", 5),
    (5, "wl_output", 3),
    (6, "wl_subcompositor", 1),
    (7, "wl_data_device_manager", 3),
    // From here on, only for programs with `own_memory` (Wine asks for them).
    (8, "wp_viewporter", 1),
    (9, "zwp_pointer_constraints_v1", 1),
    (10, "zwp_relative_pointer_manager_v1", 1),
    (11, "zwlr_data_control_manager_v1", 1),
];

/// Reads and serves what every program sent.
pub(crate) fn dispatch() {
    let n = st().clients.len();
    for ci in 0..n {
        let Some(c) = st().clients[ci].as_mut() else { continue };
        let closed = {
            let mut rx = c.rx.borrow_mut();
            while let Some(m) = rx.q.pop_front() {
                rx.bytes -= m.data.len();
                c.buf.extend_from_slice(&m.data);
                c.fds.extend(m.fds);
            }
            rx.writer_closed
        };
        loop {
            let Some(c) = st().clients[ci].as_mut() else { break };
            if c.buf.len() < 8 {
                break;
            }
            let id = u32::from_le_bytes(c.buf[0..4].try_into().unwrap());
            let w = u32::from_le_bytes(c.buf[4..8].try_into().unwrap());
            let size = (w >> 16) as usize;
            if size < 8 {
                drop_client(ci);
                break;
            }
            if c.buf.len() < size {
                break;
            }
            let body: Vec<u8> = c.buf[8..size].to_vec();
            c.buf.drain(..size);
            request(ci, id, (w & 0xFFFF) as u16, &mut Args { b: &body, i: 0 });
        }
        if closed {
            drop_client(ci);
        }
    }
}

fn drop_client(ci: usize) {
    let s = st();
    if s.clients.get(ci).map(|c| c.is_none()).unwrap_or(true) {
        return;
    }
    s.clients[ci] = None;
    if let Some(d) = drag() {
        if d.from == ci {
            drag_leave();
            drag_end();
        } else if d.over.as_ref().is_some_and(|o| o.0 == ci) {
            d.over = None;
            if d.dropped {
                drag_end();
            }
        }
    }
    if clip().owner.is_some_and(|o| o.0 == ci) {
        // Its text stays; what only it had is gone.
        clip().owner = None;
        clip().turn += 1;
    }
    s.frames.retain(|&(c, _)| c != ci);
    let gone: Vec<u32> = s.wins.iter().filter(|(_, &(c, _))| c == ci).map(|(&w, _)| w).collect();
    for w in gone {
        s.wins.remove(&w);
        SHARED.lock().wins.retain(|x| x.id != w);
        changed();
    }
    if s.ptr.map(|p| p.0) == Some(ci) {
        s.ptr = None;
    }
    if s.kbd.map(|p| p.0) == Some(ci) {
        s.kbd = None;
    }
    orbyt_kernel::serial_println!("[SOLI] Wayland: programa desconectado");
}

fn new_obj(ci: usize, id: u32, kind: Kind, ver: u32) {
    if let Some(c) = st().clients[ci].as_mut() {
        c.objs.insert(id, Obj { kind, ver });
    }
}

fn destroy(ci: usize, id: u32) {
    if let Some(c) = st().clients[ci].as_mut() {
        c.objs.remove(&id);
        c.delete_id(id);
    }
}

fn request(ci: usize, id: u32, op: u16, a: &mut Args) {
    let Some(c) = st().clients[ci].as_mut() else { return };
    let Some(o) = c.objs.get(&id) else { return };
    let ver = o.ver;
    if option_env!("ORBYT_TK_GUI_WATCH").is_some() {
        static mut SEEN: u32 = 0;
        let seen = unsafe { &mut *core::ptr::addr_of_mut!(SEEN) };
        *seen += 1;
        if *seen < 120 {
            orbyt_kernel::serial_println!("[SOLI] Wayland: petición {} de {} (objeto {})", op, kind_name(&o.kind), id);
        }
    }
    match (&o.kind, op) {
        (Kind::Display, 0) => {
            let cb = a.u();
            c.send(Ev::new(cb, 0).u(next_serial()));
            c.delete_id(cb);
        }
        (Kind::Display, 1) => {
            let reg = a.u();
            new_obj(ci, reg, Kind::Registry, 1);
            let c = st().clients[ci].as_mut().unwrap();
            for (name, iface, v) in GLOBALS.into_iter().filter(|g| g.0 < 8 || c.windows) {
                c.send(Ev::new(reg, 0).u(name).s(iface).u(v));
            }
        }
        (Kind::Registry, 0) => {
            let name = a.u();
            let _iface = a.s();
            let v = a.u();
            let nid = a.u();
            bind(ci, name, v, nid);
        }
        (Kind::Compositor, 0) => new_obj(ci, a.u(), Kind::Surface(Surf::default()), ver),
        (Kind::Compositor, 1) => new_obj(ci, a.u(), Kind::Region(Vec::new()), ver),
        (Kind::Region(_), 0) => destroy(ci, id),
        (Kind::Region(_), 1 | 2) => {
            let (x, y, w, h) = (a.i(), a.i(), a.i(), a.i());
            if let Some(Obj { kind: Kind::Region(r), .. }) = c.objs.get_mut(&id) {
                r.push((op == 1, (x, y, x.saturating_add(w), y.saturating_add(h))));
            }
        }
        (Kind::Surface(_), _) => surface_req(ci, id, op, a),
        (Kind::Shm, 0) => {
            let nid = a.u();
            if let Some(fd) = c.fds.pop_front() {
                new_obj(ci, nid, Kind::Pool(fd), ver);
            }
        }
        (Kind::Pool(fd), 0) => {
            let fd = fd.clone();
            let nid = a.u();
            let (off, w, h, stride, mut fmt) = (a.i(), a.i(), a.i(), a.i(), a.u());
            // OpenGL in a Windows window: whatever its alpha says, Windows shows it opaque
            // (Blender leaves zeros there), and Mesa's software drawing passes that on.
            if fmt == 0 && c.windows && matches!(&*fd.borrow(), Handle::File(f) if f.lpath == "/memfd:mesa-shared") {
                fmt = 1;
            }
            new_obj(ci, nid, Kind::Buffer(Buf { fd, off, w, h, stride, fmt }), 1);
        }
        (Kind::Pool(_), 1) | (Kind::Buffer(_), 0) => destroy(ci, id),
        (Kind::WmBase, 0) | (Kind::Positioner(_), 0) => destroy(ci, id),
        (Kind::WmBase, 1) => new_obj(ci, a.u(), Kind::Positioner(Pos::default()), ver),
        (Kind::WmBase, 2) => {
            let nid = a.u();
            let surface = a.u();
            if let Some(s) = c.surf(surface) {
                s.xdg = nid;
            }
            new_obj(ci, nid, Kind::XdgSurface(Xdg { surface, geom: None, asked: None, frame: None, windows: false, full: false, resized: None, role: XRole::None, configured: false }), ver);
        }
        (Kind::Positioner(_), _) => {
            if let Some(Obj { kind: Kind::Positioner(p), .. }) = c.objs.get_mut(&id) {
                match op {
                    1 => p.size = (a.i(), a.i()),
                    2 => p.rect = (a.i(), a.i(), a.i(), a.i()),
                    3 => p.anchor = a.u(),
                    4 => p.gravity = a.u(),
                    6 => p.offset = (a.i(), a.i()),
                    _ => {}
                }
            }
        }
        (Kind::XdgSurface(_), _) => xdg_req(ci, id, op, a, ver),
        (Kind::Toplevel(x), _) => {
            let x = *x;
            match op {
                0 => {
                    if let Some(XRole::Top { win, .. }) = c.xdg(x).map(|x| core::mem::replace(&mut x.role, XRole::None)) {
                        st().wins.remove(&win);
                        SHARED.lock().wins.retain(|w| w.id != win);
                        changed();
                    }
                    destroy(ci, id);
                }
                2 | 3 => {
                    let t = a.s();
                    if let Some(XRole::Top { win, .. }) = c.xdg(x).map(|x| &x.role) {
                        let win = *win;
                        if let Some(w) = SHARED.lock().wins.iter_mut().find(|w| w.id == win) {
                            if op == 2 {
                                w.title = t;
                                changed();
                            } else {
                                w.app_id = t;
                            }
                        }
                    }
                }
                5 | 9..=13 => {
                    let ask = match op {
                        5 => Ask::Move,
                        9 | 11 => Ask::Maximize(true),
                        10 | 12 => Ask::Maximize(false),
                        _ => Ask::Minimize,
                    };
                    if let Some(xd) = c.xdg(x) {
                        if let 11 | 12 = op {
                            xd.full = op == 11;
                        }
                        if let XRole::Top { win, .. } = xd.role {
                            SHARED.lock().asks.push_back((win, ask));
                            changed();
                        }
                    }
                    if let 11 | 12 = op {
                        reframe(ci, x);
                    }
                }
                _ => {}
            }
        }
        (Kind::Popup(x), 0) => {
            let x = *x;
            if let Some(xd) = c.xdg(x) {
                xd.role = XRole::None;
            }
            destroy(ci, id);
            recompose_all(ci, None);
        }
        (Kind::Subcompositor, 0) => destroy(ci, id),
        (Kind::Subcompositor, 1) => {
            let nid = a.u();
            let (surface, parent) = (a.u(), a.u());
            if let Some(s) = c.surf(surface) {
                s.parent = parent;
            }
            if let Some(p) = c.surf(parent) {
                p.children.push(surface);
            }
            st().relayout = true;
            new_obj(ci, nid, Kind::Subsurface(surface), 1);
        }
        (Kind::Subsurface(sid), 0) => {
            let sid = *sid;
            st().relayout = true;
            let parent = c.surf(sid).map(|s| core::mem::take(&mut s.parent)).unwrap_or(0);
            if let Some(p) = c.surf(parent) {
                p.children.retain(|&x| x != sid);
            }
            destroy(ci, id);
        }
        (Kind::Subsurface(sid), 1) => {
            let sid = *sid;
            let pos = (a.i(), a.i());
            if let Some(s) = c.surf(sid) {
                if s.pos != pos {
                    s.pos = pos;
                    st().relayout = true;
                }
            }
        }
        (Kind::Seat, 0) => new_obj(ci, a.u(), Kind::Pointer, ver),
        (Kind::Seat, 1) => {
            let kid = a.u();
            new_obj(ci, kid, Kind::Keyboard, ver);
            let km = keymap();
            let len = match &*km.borrow() {
                Handle::File(f) => f.data.len() as u32,
                _ => 0,
            };
            let c = st().clients[ci].as_mut().unwrap();
            c.send(Ev::new(kid, 0).u(1).fd(km).u(len));
            if ver >= 4 {
                c.send(Ev::new(kid, 5).i(0).i(600)); // the desktop repeats keys itself
            }
        }
        (Kind::Seat, 2) => new_obj(ci, a.u(), Kind::Touch, ver),
        (Kind::Seat, 3) | (Kind::Pointer, 1) | (Kind::Keyboard, 0) | (Kind::Touch, 0) | (Kind::Output, 0) => destroy(ci, id),
        (Kind::Viewporter, 1) => {
            let nid = a.u();
            new_obj(ci, nid, Kind::Viewport(a.u()), 1);
        }
        (&Kind::Viewport(sid), 0..=2) => {
            let v = [a.i(), a.i(), a.i(), a.i()];
            if let Some(s) = st().clients[ci].as_mut().and_then(|c| c.surf(sid)) {
                match op {
                    // Fixed point, 8 bits; -1: all of it.
                    1 => s.crop = (v[2] > 0 && v[3] > 0).then_some((v[0] >> 8, v[1] >> 8, v[2] >> 8, v[3] >> 8)),
                    2 => s.size = (v[0] > 0 && v[1] > 0 && v[0] <= 8192 && v[1] <= 8192).then_some((v[0], v[1])),
                    _ => (s.crop, s.size) = (None, None),
                }
                s.view_changed = true;
            }
            if op == 0 {
                destroy(ci, id);
            }
        }
        // The pointer stays free to leave the window; games read its movement, which is sent
        // whole (see `motion`).
        (Kind::Constraints, 1 | 2) => {
            let nid = a.u();
            new_obj(ci, nid, Kind::Constraint, 1);
            send_to(ci, Ev::new(nid, 0)); // locked / confined
        }
        (Kind::RelManager, 1) => new_obj(ci, a.u(), Kind::RelPointer, 1),
        (Kind::Constraints | Kind::Constraint | Kind::RelManager | Kind::RelPointer, 0) => destroy(ci, id),
        (Kind::Viewporter, 0) => destroy(ci, id),
        (Kind::DataManager, 0) => new_obj(ci, a.u(), Kind::DataSource(Vec::new(), false), ver),
        (Kind::ControlManager, 0) => new_obj(ci, a.u(), Kind::DataSource(Vec::new(), true), ver),
        (Kind::ControlManager, 2) => destroy(ci, id),
        (Kind::DataManager | Kind::ControlManager, 1) => {
            let control = matches!(o.kind, Kind::ControlManager);
            new_obj(ci, a.u(), Kind::DataDevice(control), ver);
            if let Some(c) = st().clients[ci].as_mut() {
                c.clip = 0;
            }
            offer_clip();
        }
        (Kind::DataSource(..), 0) => {
            let kind = a.s();
            if let Some(Obj { kind: Kind::DataSource(l, _), .. }) = c.objs.get_mut(&id) {
                if l.len() < 64 {
                    l.push(kind);
                }
            }
        }
        (Kind::DataSource(..), 1) => {
            if clip().owner == Some((ci, id)) {
                clip().owner = None; // its text stays
            }
            unsafe { &mut *core::ptr::addr_of_mut!(DRAG_ACTIONS) }.remove(&(ci, id));
            if drag().as_ref().is_some_and(|d| d.src == Some((ci, id))) {
                drag_leave();
                drag_end();
            }
            destroy(ci, id);
        }
        (Kind::DataSource(_, false), 2) => {
            let actions = a.u();
            unsafe { &mut *core::ptr::addr_of_mut!(DRAG_ACTIONS) }.insert((ci, id), actions);
        }
        (Kind::DataDevice(false), 0) => {
            let (source, origin) = (a.u(), a.u());
            drag_start(ci, source, origin);
        }
        (Kind::DataOffer(turn), n) if *turn >= DRAG_TURN => {
            let turn = *turn;
            match n {
                0 => {
                    let _serial = a.u();
                    let kind = a.s();
                    drag_accept(turn, kind);
                }
                1 => {
                    let kind = a.s();
                    let fd = c.fds.pop_front();
                    if let (Some(fd), Some(src)) = (fd, drag_source(turn)) {
                        send_to(src.0, Ev::new(src.1, 1).s(&kind).fd(fd));
                    }
                }
                2 => {
                    destroy(ci, id);
                    drag_done(turn, false);
                }
                3 => drag_done(turn, true),
                4 => {
                    let (all, best) = (a.u(), a.u());
                    drag_choose(turn, all, best);
                }
                _ => {}
            }
        }
        (Kind::DataDevice(false), 1) | (Kind::DataDevice(true), 0) => select_clip(ci, a.u()),
        (Kind::DataDevice(true), 1) | (Kind::DataDevice(false), 2) => destroy(ci, id),
        (Kind::DataOffer(turn), n) if n == 1 - controls(ci) as u16 => {
            let turn = *turn;
            let kind = a.s();
            if let Some(fd) = c.fds.pop_front() {
                paste_clip(turn, kind, fd);
            }
        }
        (Kind::DataOffer(_), n) if n == 2 - controls(ci) as u16 => destroy(ci, id),
        _ => {} // requests with no effect here (cursor, opaque region, damage…)
    }
}

fn bind(ci: usize, name: u32, v: u32, nid: u32) {
    let Some(&(_, _, max)) = GLOBALS.iter().find(|g| g.0 == name) else { return };
    let v = v.min(max).max(1);
    let kind = match name {
        1 => Kind::Compositor,
        2 => Kind::Shm,
        3 => Kind::WmBase,
        4 => Kind::Seat,
        5 => Kind::Output,
        6 => Kind::Subcompositor,
        8 => Kind::Viewporter,
        9 => Kind::Constraints,
        10 => Kind::RelManager,
        11 => Kind::ControlManager,
        _ => Kind::DataManager,
    };
    new_obj(ci, nid, kind, v);
    let c = st().clients[ci].as_mut().unwrap();
    match name {
        2 => {
            c.send(Ev::new(nid, 0).u(0));
            c.send(Ev::new(nid, 0).u(1));
        }
        4 => {
            c.send(Ev::new(nid, 0).u(3)); // pointer | keyboard
            if v >= 2 {
                c.send(Ev::new(nid, 1).s("seat0"));
            }
        }
        5 => {
            let (w, h) = SHARED.lock().screen;
            c.send(Ev::new(nid, 0).i(0).i(0).i((w / 4) as i32).i((h / 4) as i32).i(0).s("OrbytOS").s("Soli").i(0));
            c.send(Ev::new(nid, 1).u(3).i(w as i32).i(h as i32).i(60000));
            if v >= 2 {
                c.send(Ev::new(nid, 3).i(1));
                c.send(Ev::new(nid, 2));
            }
        }
        _ => {}
    }
}

fn surface_req(ci: usize, id: u32, op: u16, a: &mut Args) {
    let c = st().clients[ci].as_mut().unwrap();
    match op {
        0 => {
            st().relayout = true;
            if let Some(s) = c.surf(id) {
                let parent = s.parent;
                if let Some(p) = c.surf(parent) {
                    p.children.retain(|&x| x != id);
                }
            }
            let s = st();
            if s.ptr == Some((ci, id)) {
                s.ptr = None;
            }
            if s.kbd == Some((ci, id)) {
                s.kbd = None;
            }
            destroy(ci, id);
        }
        1 => {
            let b = a.u();
            if let Some(s) = c.surf(id) {
                s.pending = Some(b);
            }
        }
        2 | 9 => {
            // damage (surface coordinates; the scale is always 1) and damage_buffer
            let (x, y, w, h) = (a.i(), a.i(), a.i(), a.i());
            if let Some(s) = c.surf(id) {
                s.damage = Some(union(s.damage, (x, y, x.saturating_add(w), y.saturating_add(h))));
            }
        }
        3 => {
            let cb = a.u();
            new_obj(ci, cb, Kind::Callback, 1);
            if let Some(s) = st().clients[ci].as_mut().unwrap().surf(id) {
                s.frames.push(cb);
            }
        }
        5 => {
            // set_input_region (0: everywhere)
            let reg = match c.objs.get(&a.u()) {
                Some(Obj { kind: Kind::Region(r), .. }) => Some(r.clone()),
                _ => None,
            };
            if let Some(s) = c.surf(id) {
                s.input = reg;
            }
        }
        6 => commit(ci, id),
        _ => {}
    }
}

/// Copies the `part` of a `wl_shm` buffer that changed into `out`, the image (`b.w` × `b.h`
/// pixels, 0xAARRGGBB, premultiplied) it held before.
fn read_buffer(pid: i64, b: &Buf, part: Area, out: &mut [u32]) -> Option<()> {
    if b.w <= 0 || b.h <= 0 || b.stride < b.w * 4 || b.w > 8192 || b.h > 8192 {
        return None;
    }
    let len = (b.stride * (b.h - 1) + b.w * 4) as usize;
    let off = b.off.max(0) as usize;
    let (x0, x1) = (part.0.clamp(0, b.w) as usize, part.2.clamp(0, b.w) as usize);
    let (y0, y1) = (part.1.clamp(0, b.h) as usize, part.3.clamp(0, b.h) as usize);
    let mut conv = |src: &[u8]| {
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            let at = y * b.stride as usize;
            let row = &src[at + x0 * 4..at + x1 * 4];
            let to = &mut out[y * b.w as usize + x0..y * b.w as usize + x1];
            // The kernel is built without SSE: one long copy is several times faster than
            // going pixel by pixel. (An opaque buffer's top byte is never looked at.)
            unsafe { core::ptr::copy_nonoverlapping(row.as_ptr(), to.as_mut_ptr() as *mut u8, row.len()) };
        }
    };
    // The program's own mapping holds the newest pixels when it is the one running.
    // Shared memory mapped through a memory block: the pixels are right there.
    if let Some(mem) = crate::shared_block(&b.fd) {
        if off + len <= mem.len() {
            conv(&mem[off..off + len]);
            return Some(());
        }
    }
    // The same file may be open more than once (Chromium maps a /dev/shm file through one
    // descriptor and hands another to the compositor): match by file identity too.
    let ino = match &*b.fd.borrow() {
        Handle::File(f) => f.ino,
        _ => 0,
    };
    let p = proc();
    if p.pid == pid {
        for m in &p.maps {
            let Some(seg) = segs().get(&m.seg) else { continue };
            let Backing::File(h) = &seg.backing else { continue };
            let same = Rc::ptr_eq(h, &b.fd)
                || (ino != 0 && matches!(&*h.borrow(), Handle::File(f) if f.ino == ino));
            if same && off >= m.off as usize && off + len <= (m.off + m.len) as usize {
                return uslice(m.addr + (off - m.off as usize) as u64, len as u64).map(|s| conv(s));
            }
        }
    }
    match &*b.fd.borrow() {
        Handle::File(f) if off + len <= f.data.len() => {
            conv(&f.data[off..off + len]);
            Some(())
        }
        _ => None,
    }
}

fn commit(ci: usize, id: u32) {
    let c = st().clients[ci].as_mut().unwrap();
    let pid = c.pid;
    let Some(s) = c.surf(id) else { return };
    let frames = core::mem::take(&mut s.frames);
    let pending = s.pending.take();
    let damage = s.damage.take();
    let xdg = s.xdg;
    // The part of the surface to compose again.
    let mut part = None;
    if let Some(b) = pending {
        let mut old = core::mem::take(&mut s.img);
        let was = (s.bw, s.bh, s.opaque);
        let img = if b == 0 {
            None
        } else {
            match c.objs.get(&b) {
                Some(Obj { kind: Kind::Buffer(buf), .. }) if buf.w > 0 && buf.h > 0 && buf.w <= 8192 && buf.h <= 8192 => {
                    let n = (buf.w * buf.h) as usize;
                    let same = was == (buf.w, buf.h, buf.fmt == 1) && old.len() == n;
                    if !same {
                        old.clear();
                        old.resize(n, 0);
                    }
                    let area = match damage {
                        Some(d) if same => (d.0.max(0), d.1.max(0), d.2.min(buf.w), d.3.min(buf.h)),
                        _ => (0, 0, buf.w, buf.h),
                    };
                    if same {
                        part = Some(area);
                    } else {
                        st().relayout = true;
                    }
                    read_buffer(pid, buf, area, &mut old).map(|_| (old, buf.w, buf.h, buf.fmt == 1))
                }
                _ => None,
            }
        };
        if img.is_none() {
            st().relayout = true;
        }
        let s = c.surf(id).unwrap();
        match img {
            Some((v, w, h, opaque)) => {
                static mut SHOWN: u32 = 0;
                let shown = unsafe { &mut *core::ptr::addr_of_mut!(SHOWN) };
                if *shown < 40 && option_env!("ORBYT_TK_GUI_WATCH").is_some() {
                    *shown += 1;
                    let full = v.iter().filter(|&&p| p >> 24 != 0).count();
                    let white = v.iter().filter(|&&p| p & 0xFFFFFF == 0xFFFFFF).count();
                    orbyt_kernel::serial_println!(
                        "[SOLI] Wayland: superficie {} {}x{} padre {} xdg {} visibles {} blancos {} hijos {:?}",
                        id, w, h, s.parent, xdg, full, white, s.children
                    );
                }
                s.img = v;
                s.bw = w;
                s.bh = h;
                s.opaque = opaque;
            }
            None => {
                s.img.clear();
                s.bw = 0;
                s.bh = 0;
                static mut WARNED: u32 = 0;
                let warned = unsafe { &mut *core::ptr::addr_of_mut!(WARNED) };
                if b != 0 && *warned < 5 {
                    *warned += 1;
                    let what = match c.objs.get(&b) {
                        Some(Obj { kind: Kind::Buffer(buf), .. }) => {
                            let (path, size) = match &*buf.fd.borrow() {
                                Handle::File(f) => (f.lpath.clone(), f.data.len()),
                                _ => (String::from("?"), 0),
                            };
                            alloc::format!("{}x{} stride {} offset {} en {} ({} bytes)", buf.w, buf.h, buf.stride, buf.off, path, size)
                        }
                        _ => String::from("no es un wl_buffer de wl_shm"),
                    };
                    orbyt_kernel::serial_println!("[SOLI] Wayland: no se pudo leer una imagen: {}", what);
                }
            }
        }
        if b != 0 {
            c.send(Ev::new(b, 0)); // wl_buffer.release: the pixels were copied
        }
    }
    let s = c.surf(id).unwrap();
    if core::mem::take(&mut s.view_changed) {
        st().relayout = true;
    }
    s.fit();
    if let Some(p) = part.as_mut() {
        // From the image to the surface.
        let v = s.shown();
        *p = if (s.w, s.h) == (v.2, v.3) {
            ((p.0 - v.0).max(0), (p.1 - v.1).max(0), (p.2 - v.0).min(s.w), (p.3 - v.1).min(s.h))
        } else {
            (0, 0, s.w, s.h)
        };
    }
    if xdg != 0 && part.is_none_or(|p| p.1 < 8) {
        reframe(ci, xdg);
    }
    let stf = st();
    for cb in frames {
        stf.frames.push((ci, cb));
    }
    // The first commit of a shell surface asks for its first configure.
    if xdg != 0 {
        let c = stf.clients[ci].as_mut().unwrap();
        if let Some(x) = c.xdg(xdg) {
            if !x.configured {
                x.configured = true;
                configure(ci, xdg, 0, 0, false);
            }
        }
    }
    if core::mem::take(&mut stf.relayout) {
        recompose_all(ci, None);
    } else if let Some(p) = part {
        recompose_all(ci, Some((id, p)));
    }
}

/// The title bar and borders at the edge of `s`, if it has them. `None`: not drawn yet.
fn find_frame(s: &Surf) -> Option<Option<Frame>> {
    // Wine's image is larger than the window: a viewport says which part counts.
    let (cx, cy, cw, ch) = s.shown();
    if (cw, ch) != (s.w, s.h) || s.w < 24 || s.h < 16 || s.img.len() < (s.bw * s.bh) as usize {
        return Some(None);
    }
    let px = |x: i32, y: i32| s.img[((cy + y) * s.bw + cx + x) as usize] & 0xFF_FFFF;
    let bar = |x: i32, y: i32| BAR.contains(&px(x, y));
    for d in 1..=6 {
        if !bar(d, d) || !(d..s.w - d).all(|x| bar(x, d)) {
            continue;
        }
        let end = (d..s.h.min(d + 80)).find(|&y| !bar(d, y)).unwrap_or(d);
        // Below the bar goes one more line, the color of the window.
        if end - d >= 8 && end + 1 + d < s.h {
            return Some(Some(Frame { side: d, top: end + 1 }));
        }
    }
    if px(4, 4) == 0 && px(s.w / 2, 4) == 0 {
        return None;
    }
    Some(None)
}

/// Looks for the frame of a Windows program's window and leaves it out of what is shown.
fn reframe(ci: usize, xdg: u32) {
    let Some(c) = st().clients[ci].as_mut() else { return };
    let Some(x) = c.xdg(xdg) else { return };
    if !x.windows {
        return;
    }
    let (sid, full, was, asked, shown) = (x.surface, x.full, x.frame, x.asked, x.geom);
    let XRole::Top { win, .. } = x.role else { return };
    let Some(s) = c.surf(sid) else { return };
    if s.w == 0 || s.h == 0 {
        return;
    }
    let frame = if full { None } else { find_frame(s).unwrap_or(was) };
    let (gx, gy, gw, gh) = asked.filter(|g| g.2 > 0 && g.3 > 0).unwrap_or((0, 0, s.w, s.h));
    let geom = match frame {
        Some(f) if gw > f.side * 2 && gh > f.top + f.side => Some((gx + f.side, gy + f.top, gw - f.side * 2, gh - f.top - f.side)),
        _ => asked,
    };
    if frame == was && geom == shown {
        return;
    }
    if let Some(x) = c.xdg(xdg) {
        x.frame = frame;
        x.geom = geom;
    }
    if let Some(w) = SHARED.lock().wins.iter_mut().find(|w| w.id == win) {
        w.own_frame = frame.is_none();
        // Borders to resize it by are one pixel wider than the others.
        w.fixed = frame.is_some_and(|f| f.side < 4);
    }
    st().relayout = true;
    changed();
}

fn configure(ci: usize, xdg: u32, w: i32, h: i32, max: bool) {
    let c = st().clients[ci].as_mut().unwrap();
    let Some(x) = c.xdg(xdg) else { return };
    let (mut w, mut h) = (w, h);
    if let (Some(f), true) = (x.frame, w > 0 && h > 0) {
        w += f.side * 2;
        h += f.top + f.side;
    }
    // Wine only takes a size while it is being changed.
    let sizing = x.windows && !max && w > 0;
    x.resized = sizing.then(timer::uptime_ms);
    match x.role {
        XRole::Top { obj, .. } => {
            // activated, and maximized or resizing
            let states: &[u8] = if max {
                &[4, 0, 0, 0, 1, 0, 0, 0]
            } else if sizing {
                &[4, 0, 0, 0, 3, 0, 0, 0]
            } else {
                &[4, 0, 0, 0]
            };
            c.send(Ev::new(obj, 0).i(w).i(h).a(states));
        }
        XRole::Popup { obj, x, y, w, h, .. } => {
            c.send(Ev::new(obj, 0).i(x).i(y).i(w).i(h));
        }
        XRole::None => return,
    }
    c.send(Ev::new(xdg, 0).u(next_serial()));
}

fn xdg_req(ci: usize, id: u32, op: u16, a: &mut Args, ver: u32) {
    let c = st().clients[ci].as_mut().unwrap();
    match op {
        0 => {
            let sid = c.xdg(id).map(|x| x.surface).unwrap_or(0);
            if let Some(s) = c.surf(sid) {
                s.xdg = 0;
            }
            destroy(ci, id);
        }
        1 => {
            let nid = a.u();
            let windows = c.windows;
            let s = st();
            let win = s.next_win;
            s.next_win += 1;
            s.wins.insert(win, (ci, id));
            MADE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            SHARED.lock().wins.push(Window { id: win, title: String::new(), app_id: String::new(), w: 0, h: 0, pixels: Vec::new(), serial: 0, own_frame: windows, fixed: false, windows, damage: None });
            let c = s.clients[ci].as_mut().unwrap();
            if let Some(x) = c.xdg(id) {
                x.role = XRole::Top { win, obj: nid };
                x.windows = windows;
            }
            new_obj(ci, nid, Kind::Toplevel(id), ver);
        }
        2 => {
            let nid = a.u();
            let parent = a.u();
            let posid = a.u();
            let pos = match c.objs.get(&posid) {
                Some(Obj { kind: Kind::Positioner(p), .. }) => *p,
                _ => Pos::default(),
            };
            let (w, h) = pos.size;
            let (rx, ry, rw, rh) = pos.rect;
            let ax = match pos.anchor {
                3 | 5 | 6 => rx,
                4 | 7 | 8 => rx + rw,
                _ => rx + rw / 2,
            };
            let ay = match pos.anchor {
                1 | 5 | 7 => ry,
                2 | 6 | 8 => ry + rh,
                _ => ry + rh / 2,
            };
            let mut x = match pos.gravity {
                3 | 5 | 6 => ax - w,
                4 | 7 | 8 => ax,
                _ => ax - w / 2,
            } + pos.offset.0;
            let mut y = match pos.gravity {
                1 | 5 | 7 => ay - h,
                2 | 6 | 8 => ay,
                _ => ay - h / 2,
            } + pos.offset.1;
            // Keep it inside the window it belongs to.
            if let Some((ox, oy, ww, wh)) = popup_bounds(ci, parent) {
                x = x.min(ww - w - ox).max(-ox);
                y = y.min(wh - h - oy).max(-oy);
            }
            if let Some(xd) = c.xdg(id) {
                xd.role = XRole::Popup { obj: nid, parent, x, y, w, h };
            }
            st().relayout = true;
            new_obj(ci, nid, Kind::Popup(id), ver);
        }
        3 => {
            let g = (a.i(), a.i(), a.i(), a.i());
            if let Some(x) = c.xdg(id) {
                if x.windows {
                    x.asked = Some(g);
                } else if x.geom != Some(g) {
                    x.geom = Some(g);
                    st().relayout = true;
                }
            }
            reframe(ci, id);
        }
        _ => {}
    }
}

/// Origin of an xdg surface's geometry inside its window, and the window's size.
fn popup_bounds(ci: usize, xdg: u32) -> Option<(i32, i32, i32, i32)> {
    let (ox, oy, top) = origin(ci, xdg)?;
    let c = st().clients[ci].as_mut()?;
    let x = c.xdg(top)?;
    let (gw, gh) = match x.geom {
        Some((_, _, w, h)) => (w, h),
        None => {
            let sid = x.surface;
            let s = c.surf(sid)?;
            (s.w, s.h)
        }
    };
    Some((ox, oy, gw, gh))
}

/// Where an xdg surface's geometry starts in its window, and the toplevel's xdg surface.
fn origin(ci: usize, mut xdg: u32) -> Option<(i32, i32, u32)> {
    let c = st().clients[ci].as_mut()?;
    let (mut x, mut y) = (0, 0);
    for _ in 0..16 {
        let xd = c.xdg(xdg)?;
        match xd.role {
            XRole::Top { .. } => return Some((x, y, xdg)),
            XRole::Popup { parent, x: px, y: py, .. } => {
                x += px;
                y += py;
                xdg = parent;
            }
            XRole::None => return None,
        }
    }
    None
}

/// Composes every window of a client again.
/// `only`: just this part of this surface changed (`None`: anything may have).
fn recompose_all(ci: usize, only: Option<(u32, Area)>) {
    let wins: Vec<(u32, u32)> = st().wins.iter().filter(|(_, &(c, _))| c == ci).map(|(&w, &(_, x))| (w, x)).collect();
    for (win, xdg) in wins {
        recompose(ci, win, xdg, only);
    }
}

/// Where a surface is inside window `xdg` (its own surface or one placed in it; not menus).
fn place(c: &mut Client, xdg: u32, mut sid: u32) -> Option<(i32, i32)> {
    let top = c.xdg(xdg)?.surface;
    let (mut x, mut y) = (0, 0);
    for _ in 0..8 {
        if sid == top {
            return Some((x, y));
        }
        let s = c.surf(sid)?;
        x += s.pos.0;
        y += s.pos.1;
        sid = s.parent;
    }
    None
}

/// Draws the part of surface `s`, placed at (`x`, `y`), that falls inside `clip`.
fn blit(out: &mut [u32], ow: i32, clip: Area, s: &Surf, x: i32, y: i32) {
    let (x0, x1) = (x.max(clip.0), (x + s.w).min(clip.2));
    let (y0, y1) = ((clip.1 - y).max(0), (clip.3 - y).min(s.h));
    if x0 >= x1 || s.img.len() < (s.bw * s.bh) as usize {
        return;
    }
    let (cx, cy, cw, ch) = s.shown();
    if (cw, ch) != (s.w, s.h) {
        // Shown at another size (a game that draws small and fills the window).
        for sy in y0..y1 {
            let row = (cy + (sy as i64 * ch as i64 / s.h as i64) as i32) * s.bw + cx;
            for dx in x0..x1 {
                let p = s.img[(row + ((dx - x) as i64 * cw as i64 / s.w as i64) as i32) as usize];
                if s.opaque || p >> 24 != 0 {
                    out[((y + sy) * ow + dx) as usize] = p;
                }
            }
        }
        return;
    }
    if s.opaque {
        // Whole rows at once.
        for sy in y0..y1 {
            let dy = y + sy;
            let src = ((sy + cy) * s.bw + cx + (x0 - x)) as usize;
            let dst = (dy * ow + x0) as usize;
            let n = (x1 - x0) as usize;
            out[dst..dst + n].copy_from_slice(&s.img[src..src + n]);
        }
        return;
    }
    for sy in y0..y1 {
        let dy = y + sy;
        // Most rows have no transparency even when the buffer allows it.
        let at = (sy + cy) * s.bw + cx - x;
        let row = &s.img[(at + x0) as usize..(at + x1) as usize];
        if row.iter().fold(u32::MAX, |a, p| a & p) >> 24 == 255 {
            let to = (dy * ow) as usize;
            out[to + x0 as usize..to + x1 as usize].copy_from_slice(row);
            continue;
        }
        for sx in x0 - x..x1 - x {
            let dx = x + sx;
            let p = s.img[(at + x + sx) as usize];
            let a = p >> 24;
            let d = &mut out[(dy * ow + dx) as usize];
            if a == 255 {
                *d = p;
            } else if a != 0 {
                // Premultiplied alpha: src + dst * (1 - a)
                let inv = 255 - a;
                let ch = |sh: u32| (((p >> sh) & 0xFF) + (((*d >> sh) & 0xFF) * inv) / 255).min(255) << sh;
                *d = 0xFF00_0000 | ch(16) | ch(8) | ch(0);
            }
        }
    }
}

fn draw_tree(c: &mut Client, out: &mut [u32], ow: i32, clip: Area, sid: u32, x: i32, y: i32, depth: u32) {
    if depth > 8 {
        return;
    }
    let Some(s) = c.surf(sid) else { return };
    blit(out, ow, clip, s, x, y);
    let kids: Vec<(u32, (i32, i32))> = s.children.clone().into_iter().map(|k| (k, (0, 0))).collect();
    for (k, _) in kids {
        let pos = c.surf(k).map(|s| s.pos).unwrap_or((0, 0));
        draw_tree(c, out, ow, clip, k, x + pos.0, y + pos.1, depth + 1);
    }
}

fn popups_of(c: &Client, top: u32, ci: usize) -> Vec<u32> {
    let _ = c;
    let ids: Vec<u32> = st().clients[ci]
        .as_ref()
        .map(|c| c.objs.iter().filter(|(_, o)| matches!(&o.kind, Kind::XdgSurface(x) if matches!(x.role, XRole::Popup { .. }))).map(|(&id, _)| id).collect())
        .unwrap_or_default();
    ids.into_iter().filter(|&p| origin(ci, p).map(|o| o.2) == Some(top)).collect()
}

fn recompose(ci: usize, win: u32, xdg: u32, only: Option<(u32, Area)>) {
    let Some(c) = st().clients[ci].as_mut() else { return };
    let Some(x) = c.xdg(xdg) else { return };
    let sid = x.surface;
    let geom = x.geom;
    let Some(s) = c.surf(sid) else { return };
    if s.w == 0 || s.h == 0 {
        return;
    }
    let (gx, gy, gw, gh) = match geom {
        Some((gx, gy, gw, gh)) if gw > 0 && gh > 0 => (gx, gy, gw.min(s.w - gx.max(0)).max(1), gh.min(s.h - gy.max(0)).max(1)),
        _ => (0, 0, s.w, s.h),
    };
    let whole = (0, 0, gw, gh);
    let clip = only.and_then(|(id, p)| {
        let (x, y) = place(c, xdg, id)?;
        Some(((p.0 + x - gx).max(0), (p.1 + y - gy).max(0), (p.2 + x - gx).min(gw), (p.3 + y - gy).min(gh)))
    });
    if let Some(k) = clip {
        if k.0 >= k.2 || k.1 >= k.3 {
            return;
        }
    }
    let pops = popups_of(c, xdg, ci);
    // The image is taken out while it is drawn on, so the desktop never waits: meanwhile it
    // keeps what it has on the screen.
    let (mut out, clip) = {
        let mut sh = SHARED.lock();
        let Some(w) = sh.wins.iter_mut().find(|w| w.id == win) else { return };
        let same = (w.w, w.h) == (gw as u32, gh as u32) && w.pixels.len() == (gw * gh) as usize;
        let old = core::mem::take(&mut w.pixels);
        match clip {
            Some(k) if same => (old, k),
            _ if same => (old, whole),
            _ => (vec![0u32; (gw * gh) as usize], whole),
        }
    };
    let n = if clip == whole { &WHOLE } else { &PARTIAL };
    n.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let rows = |out: &mut [u32], f: &mut dyn FnMut(&mut [u32])| {
        for y in clip.1..clip.3 {
            f(&mut out[(y * gw + clip.0) as usize..(y * gw + clip.2) as usize]);
        }
    };
    let c = st().clients[ci].as_mut().unwrap();
    // White below, unless the window's own surface covers it all.
    let covers = c.surf(sid).is_some_and(|s| s.opaque && s.w >= gx + gw && s.h >= gy + gh && gx >= 0 && gy >= 0);
    if !covers {
        rows(&mut out, &mut |r| r.fill(0xFFFF_FFFF));
    }
    draw_tree(c, &mut out, gw, clip, sid, -gx, -gy, 0);
    for p in pops {
        let Some((ox, oy, _)) = origin(ci, p) else { continue };
        let c = st().clients[ci].as_mut().unwrap();
        let Some(px) = c.xdg(p) else { continue };
        let (psid, (pgx, pgy)) = (px.surface, px.geom.map(|g| (g.0, g.1)).unwrap_or((0, 0)));
        draw_tree(c, &mut out, gw, clip, psid, ox - pgx, oy - pgy, 0);
    }
    let mut sh = SHARED.lock();
    if let Some(w) = sh.wins.iter_mut().find(|w| w.id == win) {
        w.w = gw as u32;
        w.h = gh as u32;
        w.pixels = out;
        w.serial += 1;
        w.damage = Some(union(w.damage, clip));
    }
    drop(sh);
    changed();
}

// ───────────── Input and frame timing ─────────────

/// The surface under a point of a window, with the point in its coordinates.
fn hit(ci: usize, top: u32, x: i32, y: i32) -> Option<(u32, i32, i32)> {
    fn tree(c: &mut Client, sid: u32, x: i32, y: i32, depth: u32) -> Option<(u32, i32, i32)> {
        if depth > 8 {
            return None;
        }
        let s = c.surf(sid)?;
        let kids = s.children.clone();
        let inside = x >= 0 && y >= 0 && x < s.w && y < s.h && s.takes(x, y);
        for k in kids.into_iter().rev() {
            let pos = c.surf(k).map(|s| s.pos).unwrap_or((0, 0));
            if let Some(r) = tree(c, k, x - pos.0, y - pos.1, depth + 1) {
                return Some(r);
            }
        }
        if inside {
            Some((sid, x, y))
        } else {
            None
        }
    }
    let pops = {
        let c = st().clients[ci].as_ref()?;
        popups_of(c, top, ci)
    };
    for p in pops.into_iter().rev() {
        let (ox, oy, _) = origin(ci, p)?;
        let c = st().clients[ci].as_mut()?;
        let px = c.xdg(p)?;
        let (psid, (pgx, pgy)) = (px.surface, px.geom.map(|g| (g.0, g.1)).unwrap_or((0, 0)));
        if let Some(r) = tree(c, psid, x - ox + pgx, y - oy + pgy, 0) {
            return Some(r);
        }
    }
    let c = st().clients[ci].as_mut()?;
    let xd = c.xdg(top)?;
    let (sid, (gx, gy)) = (xd.surface, xd.geom.map(|g| (g.0, g.1)).unwrap_or((0, 0)));
    tree(c, sid, x + gx, y + gy, 0)
}

fn pointers(ci: usize) -> Vec<(u32, u32)> {
    st().clients[ci].as_ref().map(|c| c.ver_of(|k| matches!(k, Kind::Pointer))).unwrap_or_default()
}

fn keyboards(ci: usize) -> Vec<(u32, u32)> {
    st().clients[ci].as_ref().map(|c| c.ver_of(|k| matches!(k, Kind::Keyboard))).unwrap_or_default()
}

fn send_to(ci: usize, e: Ev) {
    if let Some(c) = st().clients[ci].as_ref() {
        c.send(e);
    }
}

/// Movement since the last position in window `win`, for programs that ask for it.
fn relative_motion(ci: usize, win: u32, x: i32, y: i32) {
    static mut LAST: (u32, i32, i32) = (0, 0, 0);
    let last = unsafe { &mut *core::ptr::addr_of_mut!(LAST) };
    let (w, lx, ly) = core::mem::replace(last, (win, x, y));
    if w != win || (x, y) == (lx, ly) {
        return;
    }
    let ids = st().clients[ci].as_ref().map(|c| c.ver_of(|k| matches!(k, Kind::RelPointer))).unwrap_or_default();
    let us = timer::uptime_ms() * 1000;
    let (dx, dy) = (x - lx, y - ly);
    for (id, _) in ids {
        send_to(ci, Ev::new(id, 0).u((us >> 32) as u32).u(us as u32).fx(dx).fx(dy).fx(dx).fx(dy));
    }
}

fn pointer_frame(ci: usize) {
    for (p, v) in pointers(ci) {
        if v >= 5 {
            send_to(ci, Ev::new(p, 5));
        }
    }
}

fn pointer_leave(ci: usize, sid: u32) {
    let ser = next_serial();
    for (p, _) in pointers(ci) {
        send_to(ci, Ev::new(p, 1).u(ser).u(sid));
    }
    pointer_frame(ci);
}

fn motion(win: u32, x: i32, y: i32) {
    let Some(&(ci, top)) = st().wins.get(&win) else { return };
    let target = hit(ci, top, x, y);
    if dragging() {
        return drag_motion(ci, target);
    }
    relative_motion(ci, win, x, y);
    let s = st();
    match (s.ptr, target) {
        (Some((pc, ps)), Some((ts, sx, sy))) if pc == ci && ps == ts => {
            for (p, _) in pointers(ci) {
                send_to(ci, Ev::new(p, 2).u(now32()).fx(sx).fx(sy));
            }
            pointer_frame(ci);
        }
        (old, Some((ts, sx, sy))) => {
            if let Some((pc, ps)) = old {
                pointer_leave(pc, ps);
            }
            let ser = next_serial();
            for (p, _) in pointers(ci) {
                send_to(ci, Ev::new(p, 0).u(ser).u(ts).fx(sx).fx(sy));
            }
            pointer_frame(ci);
            st().ptr = Some((ci, ts));
        }
        (Some((pc, ps)), None) => {
            pointer_leave(pc, ps);
            st().ptr = None;
        }
        (None, None) => {}
    }
}

fn focus(win: u32) {
    let Some(&(ci, top)) = st().wins.get(&win) else { return };
    let Some(sid) = st().clients[ci].as_mut().and_then(|c| c.xdg(top)).map(|x| x.surface) else { return };
    let s = st();
    if s.kbd == Some((ci, sid)) {
        return;
    }
    if let Some((oc, os)) = s.kbd {
        let ser = next_serial();
        for (k, _) in keyboards(oc) {
            send_to(oc, Ev::new(k, 2).u(ser).u(os));
        }
    }
    let ser = next_serial();
    for (k, _) in keyboards(ci) {
        send_to(ci, Ev::new(k, 1).u(ser).u(sid).a(&[]));
        send_to(ci, Ev::new(k, 4).u(ser).u(0).u(0).u(0).u(0));
    }
    st().kbd = Some((ci, sid));
    st().mods = 0;
    offer_clip();
}

// ───────────── Dragging between windows ─────────────
//
// A program starts a drag while the button is down. From then on the pointer is the drag's:
// the window below hears of it instead, says what it takes, and gets it when the button goes up.

struct Drag {
    /// Program and wl_data_source; none: something its own program knows about.
    src: Option<(usize, u32)>,
    from: usize,
    turn: u64,
    /// Program and surface under the pointer, and the devices told, with the offer each got.
    over: Option<(usize, u32, Vec<(u32, u32)>)>,
    /// The kind of data it takes, if any.
    kind: String,
    /// What it does with it: 1 copy, 2 move, 4 ask.
    action: u32,
    /// The button went up over something that takes it: the data is being handed over.
    dropped: bool,
}

/// Offers of a drag have turns from here on (see [`Kind::DataOffer`]).
const DRAG_TURN: u64 = 1 << 63;
static mut DRAG: Option<Drag> = None;
static mut DRAG_ACTIONS: BTreeMap<(usize, u32), u32> = BTreeMap::new();
static DRAGGING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

fn drag() -> &'static mut Option<Drag> {
    unsafe { &mut *core::ptr::addr_of_mut!(DRAG) }
}

/// Something is being dragged: the pointer belongs to the window below it, not to the one
/// where the button went down.
pub fn dragging() -> bool {
    DRAGGING.load(core::sync::atomic::Ordering::Relaxed)
}

fn drag_end() {
    *drag() = None;
    DRAGGING.store(false, core::sync::atomic::Ordering::Relaxed);
}

fn source_ver((ci, id): (usize, u32)) -> u32 {
    st().clients.get(ci).and_then(|c| c.as_ref()).and_then(|c| c.objs.get(&id)).map_or(0, |o| o.ver)
}

fn drag_source(turn: u64) -> Option<(usize, u32)> {
    drag().as_ref().filter(|d| d.turn == turn).and_then(|d| d.src)
}

fn drag_start(ci: usize, source: u32, origin: u32) {
    let ours = st().ptr.is_some_and(|p| p.0 == ci) && st().clients[ci].as_mut().is_some_and(|c| c.surf(origin).is_some());
    if !ours || dragging() {
        if source != 0 {
            send_to(ci, Ev::new(source, 2));
        }
        return;
    }
    if let Some((pc, ps)) = st().ptr.take() {
        pointer_leave(pc, ps);
    }
    *drag() = Some(Drag {
        src: (source != 0).then_some((ci, source)),
        from: ci,
        turn: DRAG_TURN + new_id() as u64,
        over: None,
        kind: String::new(),
        action: 0,
        dropped: false,
    });
    DRAGGING.store(true, core::sync::atomic::Ordering::Relaxed);
}

fn drag_leave() {
    let Some(d) = drag() else { return };
    if let Some((ci, _, devs)) = d.over.take() {
        for (dev, _) in devs {
            send_to(ci, Ev::new(dev, 2));
        }
    }
    d.kind.clear();
    d.action = 0;
}

fn drag_motion(ci: usize, target: Option<(u32, i32, i32)>) {
    let Some(d) = drag() else { return };
    // Without a source it is only for the program that drags.
    let target = target.filter(|_| d.src.is_some() || d.from == ci);
    let Some((sid, x, y)) = target else { return drag_leave() };
    if let Some((_, _, devs)) = d.over.as_ref().filter(|o| (o.0, o.1) == (ci, sid)) {
        for (dev, _) in devs {
            send_to(ci, Ev::new(*dev, 3).u(now32()).fx(x).fx(y));
        }
        return;
    }
    drag_leave();
    let Some(d) = drag() else { return };
    let kinds = d.src.map(source_kinds).unwrap_or_default();
    let actions = d.src.map_or(0, |s| drag_can(s));
    let ser = next_serial();
    let Some(c) = st().clients[ci].as_mut() else { return };
    let mut devs = Vec::new();
    for (dev, ver) in c.ver_of(|k| matches!(k, Kind::DataDevice(false))) {
        let mut offer = 0;
        if d.src.is_some() {
            offer = c.made;
            c.made += 1;
            c.objs.insert(offer, Obj { kind: Kind::DataOffer(d.turn), ver });
            c.send(Ev::new(dev, 0).u(offer));
            for t in &kinds {
                c.send(Ev::new(offer, 0).s(t));
            }
            if ver >= 3 {
                c.send(Ev::new(offer, 1).u(actions));
            }
        }
        c.send(Ev::new(dev, 1).u(ser).u(sid).fx(x).fx(y).u(offer));
        devs.push((dev, offer));
    }
    d.over = Some((ci, sid, devs));
}

/// What the program that drags allows; before version 3 of the protocol, a copy.
fn drag_can(src: (usize, u32)) -> u32 {
    unsafe { &*core::ptr::addr_of!(DRAG_ACTIONS) }.get(&src).copied().unwrap_or(1)
}

fn drag_accept(turn: u64, kind: String) {
    let Some(d) = drag().as_mut().filter(|d| d.turn == turn && !d.dropped) else { return };
    if d.kind == kind {
        return;
    }
    if let Some((ci, id)) = d.src {
        send_to(ci, if kind.is_empty() { Ev::new(id, 0).u(0) } else { Ev::new(id, 0).s(&kind) });
    }
    d.kind = kind;
}

fn drag_choose(turn: u64, all: u32, best: u32) {
    let Some(d) = drag().as_mut().filter(|d| d.turn == turn) else { return };
    let Some(src) = d.src else { return };
    let both = drag_can(src) & all;
    let action = if both & best != 0 { best } else { both & both.wrapping_neg() };
    if action == d.action {
        return;
    }
    d.action = action;
    if let Some((ci, _, devs)) = &d.over {
        for (_, offer) in devs.iter().filter(|o| o.1 != 0) {
            send_to(*ci, Ev::new(*offer, 2).u(action));
        }
    }
    if source_ver(src) >= 3 {
        send_to(src.0, Ev::new(src.1, 5).u(action));
    }
}

/// The button went up.
fn drag_drop() {
    let Some(d) = drag() else { return };
    DRAGGING.store(false, core::sync::atomic::Ordering::Relaxed);
    let old = d.over.as_ref().is_some_and(|o| o.2.iter().any(|x| source_ver((o.0, x.0)) < 3));
    let taken = d.src.is_none() || !d.kind.is_empty() && (d.action != 0 || old);
    match (&d.over, taken) {
        (Some((ci, _, devs)), true) => {
            for (dev, _) in devs {
                send_to(*ci, Ev::new(*dev, 4));
            }
            match d.src {
                Some(src) => {
                    d.dropped = true;
                    if source_ver(src) >= 3 {
                        send_to(src.0, Ev::new(src.1, 3));
                    }
                }
                None => drag_end(),
            }
        }
        _ => {
            let src = d.src;
            drag_leave();
            drag_end();
            if let Some((ci, id)) = src {
                send_to(ci, Ev::new(id, 2));
            }
        }
    }
}

/// The program that got it has finished with it, or does not want it.
fn drag_done(turn: u64, well: bool) {
    let Some(d) = drag().as_ref().filter(|d| d.turn == turn && d.dropped) else { return };
    if let Some(src) = d.src.filter(|s| source_ver(*s) >= 3) {
        send_to(src.0, Ev::new(src.1, if well { 4 } else { 2 }));
    }
    drag_end();
}

// ───────────── Clipboard (ClipboardKit) ─────────────
//
// One clipboard for OrbytOS, Linux and Windows programs. Text a program copies is read at
// once, so it outlives the program; other kinds (images…) stay with it and go from one
// program to another directly.

struct Clip {
    /// Program and wl_data_source that have it; none: it is OrbytOS's text.
    owner: Option<(usize, u32)>,
    /// Counts every change.
    turn: u64,
    /// OrbytOS's clipboard as last seen (`kits::clipboard_gen`).
    seen: u64,
    /// The text of a program, on its way.
    pull: Option<(PipeEnd, Vec<u8>)>,
}

static mut CLIP: Clip = Clip { owner: None, turn: 1, seen: 0, pull: None };

fn clip() -> &'static mut Clip {
    unsafe { &mut *core::ptr::addr_of_mut!(CLIP) }
}

const TEXTS: [&str; 5] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain", "TEXT", "STRING"];

fn source_kinds(owner: (usize, u32)) -> Vec<String> {
    match st().clients.get(owner.0).and_then(|c| c.as_ref()).and_then(|c| c.objs.get(&owner.1)) {
        Some(Obj { kind: Kind::DataSource(l, _), .. }) => l.clone(),
        _ => Vec::new(),
    }
}

/// The program uses the clipboard-only protocol.
fn controls(ci: usize) -> bool {
    st().clients[ci].as_ref().is_some_and(|c| c.objs.values().any(|o| matches!(o.kind, Kind::DataDevice(true))))
}

/// Tells a source that it no longer has the clipboard.
/// Forgets a drag of the session before.
fn drag_reset() {
    drag_end();
    unsafe { &mut *core::ptr::addr_of_mut!(DRAG_ACTIONS) }.clear();
}

fn cancel_source((ci, id): (usize, u32)) {
    send_to(ci, Ev::new(id, 2 - controls(ci) as u16));
}

/// Asks a source to write what it has into `fd`.
fn ask_source((ci, id): (usize, u32), kind: &str, fd: Rc<RefCell<Handle>>) {
    send_to(ci, Ev::new(id, 1 - controls(ci) as u16).s(kind).fd(fd));
}

/// A program copied something (`source` 0: it takes it back).
fn select_clip(ci: usize, source: u32) {
    if !crate::kits::allowed(crate::kits::Kit::Clipboard) {
        return;
    }
    let k = clip();
    if source == 0 {
        if k.owner.is_some_and(|o| o.0 == ci) {
            k.owner = None;
            k.turn += 1;
        }
        return;
    }
    let old = k.owner.replace((ci, source));
    if let Some(o) = old.filter(|o| *o != (ci, source)) {
        cancel_source(o);
    }
    k.turn += 1;
    k.pull = None;
    let kinds = source_kinds((ci, source));
    if let Some(t) = TEXTS.iter().find(|t| kinds.iter().any(|k| k == *t)) {
        let pipe = Rc::new(RefCell::new(Pipe { id: new_id() as u64, buf: VecDeque::new(), readers: 1, writers: 1 }));
        k.pull = Some((PipeEnd { pipe: pipe.clone(), write: false, nonblock: true }, Vec::new()));
        let end = Rc::new(RefCell::new(Handle::Pipe(PipeEnd { pipe, write: true, nonblock: false })));
        ask_source((ci, source), t, end);
    }
    offer_clip();
}

/// Tells what the clipboard has to the program with the keyboard, and to those that always
/// want to know, if they do not know.
fn offer_clip() {
    let front = st().kbd.map(|k| k.0);
    for ci in 0..st().clients.len() {
        if front == Some(ci) || controls(ci) {
            offer_to(ci);
        }
    }
}

fn offer_to(ci: usize) {
    let k = clip();
    if k.owner.is_some_and(|o| o.0 == ci) {
        return;
    }
    let kinds = match k.owner {
        Some(o) => source_kinds(o),
        None if crate::kits::clipboard().is_empty() => Vec::new(),
        None => TEXTS.iter().map(|t| String::from(*t)).collect(),
    };
    let Some(c) = st().clients[ci].as_mut() else { return };
    if c.clip == k.turn {
        return;
    }
    c.clip = k.turn;
    let control = c.objs.values().any(|o| matches!(o.kind, Kind::DataDevice(true)));
    let selection = if control { 1 } else { 5 };
    for (dev, ver) in c.ver_of(|k| matches!(k, Kind::DataDevice(x) if *x == control)) {
        if kinds.is_empty() {
            c.send(Ev::new(dev, selection).u(0));
            continue;
        }
        let id = c.made; // one after another, or the program refuses them
        c.made += 1;
        c.objs.insert(id, Obj { kind: Kind::DataOffer(k.turn), ver });
        c.send(Ev::new(dev, 0).u(id));
        for t in &kinds {
            c.send(Ev::new(id, 0).s(t));
        }
        c.send(Ev::new(dev, selection).u(id));
    }
}

/// A program pastes: `fd` gets the clipboard as `kind`.
fn paste_clip(turn: u64, kind: String, fd: Rc<RefCell<Handle>>) {
    let k = clip();
    if turn != k.turn {
        return; // an old offer: it reads nothing
    }
    if let Some(o) = k.owner {
        ask_source(o, &kind, fd);
        return;
    }
    if let Handle::Pipe(e) = &*fd.borrow() {
        let mut p = e.pipe.borrow_mut();
        // All of it at once: nothing here waits for the reader.
        p.buf.extend(crate::kits::clipboard().as_bytes());
        push_wake(KEY_PIPE | p.id);
        push_wake(KEY_POLL);
    }
}

fn tick_clip() {
    let k = clip();
    if let Some((e, got)) = &mut k.pull {
        let over = {
            let mut p = e.pipe.borrow_mut();
            if !p.buf.is_empty() {
                got.extend(p.buf.drain(..));
                push_wake(KEY_PIPE | p.id);
                push_wake(KEY_POLL);
            }
            p.writers == 0 || got.len() > 16 << 20
        };
        if over {
            let t = String::from_utf8_lossy(got).trim_end_matches('\0').to_string();
            k.pull = None;
            crate::kits::copied(t);
        }
    }
    let now = crate::kits::clipboard_gen();
    if now != k.seen {
        k.seen = now;
        k.turn += 1;
        k.pull = None;
        if let Some(o) = k.owner.take() {
            cancel_source(o);
        }
        offer_clip();
    }
}

/// Linux key code (evdev) and whether Shift is part of it, for a desktop key.
fn evdev(code: KeyCode) -> Option<(u32, bool)> {
    Some(match code {
        KeyCode::Enter => (28, false),
        KeyCode::Backspace => (14, false),
        KeyCode::Tab => (15, false),
        KeyCode::Escape => (1, false),
        KeyCode::Delete => (111, false),
        KeyCode::Up => (103, false),
        KeyCode::Down => (108, false),
        KeyCode::Left => (105, false),
        KeyCode::Right => (106, false),
        KeyCode::Home => (102, false),
        KeyCode::End => (107, false),
        KeyCode::PageUp => (104, false),
        KeyCode::PageDown => (109, false),
        KeyCode::F1 => (59, false),
        KeyCode::F2 => (60, false),
        KeyCode::F3 => (61, false),
        KeyCode::F4 => (62, false),
        KeyCode::F5 => (63, false),
        KeyCode::F6 => (64, false),
        KeyCode::F7 => (65, false),
        KeyCode::F8 => (66, false),
        KeyCode::F9 => (67, false),
        KeyCode::F10 => (68, false),
        KeyCode::F11 => (87, false),
        KeyCode::F12 => (88, false),
        KeyCode::Char(ch) => return char_key(ch),
    })
}

/// Characters past US ASCII, on the keys F13–F24 of the keymap below (lower, upper).
const EXTRA: [(char, char); 12] = [
    ('ñ', 'Ñ'),
    ('ç', 'Ç'),
    ('á', 'Á'),
    ('é', 'É'),
    ('í', 'Í'),
    ('ó', 'Ó'),
    ('ú', 'Ú'),
    ('ü', 'Ü'),
    ('¿', '¡'),
    ('º', 'ª'),
    ('€', '·'),
    ('à', 'è'),
];

fn char_key(ch: char) -> Option<(u32, bool)> {
    const ROWS: [(&str, &str, u32); 4] = [
        ("1234567890-=", "!@#$%^&*()_+", 2),
        ("qwertyuiop[]", "QWERTYUIOP{}", 16),
        ("asdfghjkl;'", "ASDFGHJKL:\"", 30),
        ("zxcvbnm,./", "ZXCVBNM<>?", 44),
    ];
    match ch {
        ' ' => return Some((57, false)),
        '`' => return Some((41, false)),
        '~' => return Some((41, true)),
        '\\' => return Some((43, false)),
        '|' => return Some((43, true)),
        '\n' | '\r' => return Some((28, false)),
        '\t' => return Some((15, false)),
        _ => {}
    }
    for (lo, hi, base) in ROWS {
        if let Some(i) = lo.chars().position(|c| c == ch) {
            return Some((base + i as u32, false));
        }
        if let Some(i) = hi.chars().position(|c| c == ch) {
            return Some((base + i as u32, true));
        }
    }
    for (i, (lo, hi)) in EXTRA.iter().enumerate() {
        if *lo == ch {
            return Some((183 + i as u32, false));
        }
        if *hi == ch {
            return Some((183 + i as u32, true));
        }
    }
    None
}

fn keymap() -> Rc<RefCell<Handle>> {
    if let Some(k) = &st().keymap {
        return k.clone();
    }
    const SYMS: [(&str, &str); 12] = [
        ("ntilde", "Ntilde"),
        ("ccedilla", "Ccedilla"),
        ("aacute", "Aacute"),
        ("eacute", "Eacute"),
        ("iacute", "Iacute"),
        ("oacute", "Oacute"),
        ("uacute", "Uacute"),
        ("udiaeresis", "Udiaeresis"),
        ("questiondown", "exclamdown"),
        ("masculine", "ordfeminine"),
        ("EuroSign", "periodcentered"),
        ("agrave", "egrave"),
    ];
    let mut extra = String::new();
    for (i, (lo, hi)) in SYMS.iter().enumerate() {
        extra.push_str(&format!("    key <FK{}> {{ [ {}, {} ] }};\n", 13 + i, lo, hi));
    }
    let text = format!(
        "xkb_keymap {{\n  xkb_keycodes {{ include \"evdev+aliases(qwerty)\" }};\n  xkb_types {{ include \"complete\" }};\n  xkb_compat {{ include \"complete\" }};\n  xkb_symbols {{\n    include \"pc+us+inet(evdev)\"\n{}  }};\n}};\n",
        extra
    );
    let mut data = text.into_bytes();
    data.push(0);
    let h = Rc::new(RefCell::new(Handle::File(OpenFile {
        lpath: String::from("/memfd:soli-keymap"),
        hpath: String::new(),
        data: data.into(),
        pos: 0,
        write: false,
        append: false,
        dirty: false,
        nonblock: false,
        ino: 0,
    })));
    st().keymap = Some(h.clone());
    h
}

fn key(win: u32, k: KeyEvent) {
    if !k.pressed {
        return; // each press is sent as press + release
    }
    focus(win);
    let Some((ci, _)) = st().kbd else { return };
    let Some((code, shift)) = evdev(k.code) else { return };
    let mods = if shift || (k.shift && !matches!(k.code, KeyCode::Char(_))) { 1 } else { 0 } | if k.ctrl { 4 } else { 0 } | if k.alt { 8 } else { 0 };
    let kbds = keyboards(ci);
    let set_mods = |m: u32| {
        let ser = next_serial();
        for &(kb, _) in &kbds {
            send_to(ci, Ev::new(kb, 4).u(ser).u(m).u(0).u(0).u(0));
        }
        st().mods = m;
    };
    if st().mods != mods {
        set_mods(mods);
    }
    let t = now32();
    for state in [1u32, 0] {
        let ser = next_serial();
        for &(kb, _) in &kbds {
            send_to(ci, Ev::new(kb, 3).u(ser).u(t).u(code).u(state));
        }
    }
    if mods != 0 {
        set_mods(0);
    }
}

fn button(win: u32, b: u32, pressed: bool) {
    if dragging() {
        if b == BTN_LEFT && !pressed {
            drag_drop();
        }
        return;
    }
    let Some(&(ci, top)) = st().wins.get(&win) else { return };
    if pressed {
        focus(win);
        // A click outside the open popups closes them (they all grab the pointer).
        let on_popup = st().ptr.map(|(_, s)| {
            let c = st().clients[ci].as_mut();
            c.and_then(|c| c.surf(s).map(|x| x.xdg)).map(|x| x != top && x != 0).unwrap_or(false)
        });
        if on_popup == Some(false) {
            let pops = st().clients[ci].as_ref().map(|c| popups_of(c, top, ci)).unwrap_or_default();
            for p in pops {
                if let Some(XRole::Popup { obj, .. }) = st().clients[ci].as_mut().and_then(|c| c.xdg(p)).map(|x| &x.role) {
                    send_to(ci, Ev::new(*obj, 1));
                }
            }
        }
    }
    let ser = next_serial();
    for (p, _) in pointers(ci) {
        send_to(ci, Ev::new(p, 3).u(ser).u(now32()).u(b).u(pressed as u32));
    }
    pointer_frame(ci);
}

fn scroll(win: u32, dy: i32) {
    let Some(&(ci, _)) = st().wins.get(&win) else { return };
    for (p, v) in pointers(ci) {
        if v >= 5 {
            send_to(ci, Ev::new(p, 6).u(0)); // wheel
            send_to(ci, Ev::new(p, 8).u(0).i(dy));
        }
        send_to(ci, Ev::new(p, 4).u(now32()).u(0).fx(dy * 10));
    }
    pointer_frame(ci);
}

/// Delivers desktop input and frame callbacks. Called often by the scheduler.
pub(crate) fn tick() {
    if !active() {
        return;
    }
    dispatch();
    tick_clip();
    loop {
        let ev = SHARED.lock().input.pop_front();
        let Some(ev) = ev else { break };
        match ev {
            Input::Motion { win, x, y } => motion(win, x, y),
            Input::Button { win, button: b, pressed } => button(win, b, pressed),
            Input::Scroll { win, dy } => scroll(win, dy),
            Input::Key { win, key: k } => key(win, k),
            Input::Focus { win } => focus(win),
            Input::Leave { win } => {
                if let (Some((pc, ps)), Some(&(ci, _))) = (st().ptr, st().wins.get(&win)) {
                    if pc == ci {
                        pointer_leave(pc, ps);
                        st().ptr = None;
                    }
                }
            }
            Input::Resize { win, w, h, max } => {
                if let Some(&(ci, xdg)) = st().wins.get(&win) {
                    configure(ci, xdg, w as i32, h as i32, max);
                }
            }
            Input::Close { win } => {
                if let Some(&(ci, xdg)) = st().wins.get(&win) {
                    if let Some(XRole::Top { obj, .. }) = st().clients[ci].as_mut().and_then(|c| c.xdg(xdg)).map(|x| &x.role) {
                        send_to(ci, Ev::new(*obj, 1));
                    }
                }
            }
        }
    }
    let s = st();
    let now = timer::uptime_ms();
    // Resizes that are over.
    for (ci, xdg) in s.wins.values().copied().collect::<Vec<_>>() {
        let Some(x) = st().clients[ci].as_mut().and_then(|c| c.xdg(xdg)) else { continue };
        if x.resized.is_some_and(|t| now > t + 250) {
            configure(ci, xdg, 0, 0, false);
            changed();
        }
    }
    // Frame callbacks: about 60 times a second.
    if !s.frames.is_empty() && now >= s.last_frame + 16 {
        // An even beat: a late check does not push the next frames back.
        s.last_frame = if now < s.last_frame + 32 { s.last_frame + 16 } else { now };
        for (ci, cb) in core::mem::take(&mut s.frames) {
            if let Some(c) = st().clients[ci].as_mut() {
                c.objs.remove(&cb);
                c.send(Ev::new(cb, 0).u(now as u32));
                c.delete_id(cb);
            }
        }
    }
}

/// Milliseconds until the compositor needs to run again (it has frames or input waiting).
pub(crate) fn next_due() -> Option<u64> {
    if !active() {
        return None;
    }
    let s = st();
    let now = timer::uptime_ms();
    if !SHARED.lock().input.is_empty() {
        return Some(now);
    }
    if !s.frames.is_empty() {
        return Some((s.last_frame + 16).max(now));
    }
    Some(now + 10)
}

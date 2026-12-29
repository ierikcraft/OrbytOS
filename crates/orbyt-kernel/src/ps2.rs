use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

/// Diagnostics: bytes from the PS/2 mouse port, and moves injected by USB/I2C mice.
static AUX_BYTES: AtomicU64 = AtomicU64::new(0);
static INJECTED: AtomicU64 = AtomicU64::new(0);

/// (PS/2 mouse bytes, USB/I2C mouse reports) since boot.
pub fn mouse_stats() -> (u64, u64) {
    (AUX_BYTES.load(Ordering::Relaxed), INJECTED.load(Ordering::Relaxed))
}

use crate::io::{inb, outb};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KeyboardLayout {
    Es = 0,
    Us = 1,
    Ca = 2,
    Latam = 3,
    Fr = 4,
    De = 5,
}

impl KeyboardLayout {
    pub const ALL: [KeyboardLayout; 6] = [
        KeyboardLayout::Es,
        KeyboardLayout::Us,
        KeyboardLayout::Ca,
        KeyboardLayout::Latam,
        KeyboardLayout::Fr,
        KeyboardLayout::De,
    ];

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => KeyboardLayout::Es,
            1 => KeyboardLayout::Us,
            2 => KeyboardLayout::Ca,
            3 => KeyboardLayout::Latam,
            4 => KeyboardLayout::Fr,
            5 => KeyboardLayout::De,
            _ => KeyboardLayout::Es,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            KeyboardLayout::Es => "ES",
            KeyboardLayout::Us => "US",
            KeyboardLayout::Ca => "CA",
            KeyboardLayout::Latam => "LATAM",
            KeyboardLayout::Fr => "FR",
            KeyboardLayout::De => "DE",
        }
    }

    pub fn full_name(self) -> &'static str {
        match self {
            KeyboardLayout::Es => "Español (ISO)",
            KeyboardLayout::Us => "English (US ANSI)",
            KeyboardLayout::Ca => "Català (ISO)",
            KeyboardLayout::Latam => "Latinoamérica",
            KeyboardLayout::Fr => "Français (AZERTY)",
            KeyboardLayout::De => "Deutsch (QWERTZ)",
        }
    }
}

static ACTIVE_LAYOUT: AtomicU8 = AtomicU8::new(KeyboardLayout::Es as u8);

pub fn set_layout(layout: KeyboardLayout) {
    ACTIVE_LAYOUT.store(layout as u8, Ordering::Relaxed);
}

pub fn layout() -> KeyboardLayout {
    KeyboardLayout::from_u8(ACTIVE_LAYOUT.load(Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

#[derive(Clone, Copy, Debug)]
pub struct KeyEvent {
    pub code: KeyCode,
    pub pressed: bool,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct MouseEvent {
    pub x: i32,
    pub y: i32,
    pub left: bool,
    pub right: bool,
    pub middle: bool,
    pub scroll: i32,
    /// Horizontal wheel / trackpad swipe (positive = right).
    pub scroll_x: i32,
}

const KEY_CAP: usize = 256;
const MOUSE_CAP: usize = 256;

static mut KEY_RING: [KeyEvent; KEY_CAP] = [KeyEvent {
    code: KeyCode::Escape,
    pressed: false,
    shift: false,
    ctrl: false,
    alt: false,
}; KEY_CAP];
static KEY_HEAD: AtomicUsize = AtomicUsize::new(0);
static KEY_TAIL: AtomicUsize = AtomicUsize::new(0);

static mut MOUSE_RING: [MouseEvent; MOUSE_CAP] = [MouseEvent {
    x: 0,
    y: 0,
    left: false,
    right: false,
    middle: false,
    scroll: 0,
    scroll_x: 0,
}; MOUSE_CAP];
static MOUSE_HEAD: AtomicUsize = AtomicUsize::new(0);
static MOUSE_TAIL: AtomicUsize = AtomicUsize::new(0);

static SCREEN_W: AtomicI32 = AtomicI32::new(1280);
static SCREEN_H: AtomicI32 = AtomicI32::new(800);

static mut L_SHIFT: bool = false;
static mut R_SHIFT: bool = false;
static mut CTRL_DOWN: bool = false;
static mut ALT_DOWN: bool = false;
static mut ALTGR_DOWN: bool = false;
static mut CAPS_LOCK: bool = false;
static mut EXTENDED_E0: bool = false;

static mut MOUSE_PKT: [u8; 4] = [0; 4];
static mut MOUSE_PKT_LEN: usize = 3;
static mut MOUSE_IDX: usize = 0;
static mut MOUSE_EXPLORER: bool = false;
static mut LAST_MOUSE_TICK: u64 = 0;
static mut LAST_BUTTONS: u8 = 0;
static mut CUR_MOUSE_X: i32 = 640;
static mut CUR_MOUSE_Y: i32 = 400;
static PS2_LOCK: crate::memory::SpinLock<()> = crate::memory::SpinLock::new(());

unsafe fn wait_input_clear() -> bool {
    for _ in 0..100_000 {
        if (inb(0x64) & 0x02) == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn wait_output_ready() -> bool {
    for _ in 0..100_000 {
        if (inb(0x64) & 0x01) != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

unsafe fn flush_output() {
    for _ in 0..64 {
        if (inb(0x64) & 0x01) == 0 {
            break;
        }
        let _ = inb(0x60);
    }
}

unsafe fn send_cmd(cmd: u8) {
    let _ = wait_input_clear();
    outb(0x64, cmd);
}

unsafe fn send_data(data: u8) {
    let _ = wait_input_clear();
    outb(0x60, data);
}

unsafe fn read_data_timeout() -> Option<u8> {
    if wait_output_ready() {
        Some(inb(0x60))
    } else {
        None
    }
}

unsafe fn send_mouse_cmd(cmd: u8) -> Option<u8> {
    send_cmd(0xD4);
    send_data(cmd);
    read_data_timeout()
}

/// OrbytOS Web: no 8042 controller; only the screen size for the pointer.
pub fn init_virtual(screen_w: usize, screen_h: usize) {
    let w = (screen_w as i32).max(1);
    let h = (screen_h as i32).max(1);
    SCREEN_W.store(w, Ordering::Relaxed);
    SCREEN_H.store(h, Ordering::Relaxed);
    unsafe {
        CUR_MOUSE_X = w / 2;
        CUR_MOUSE_Y = h / 2;
    }
}

pub unsafe fn init(screen_w: usize, screen_h: usize) {
    let w = (screen_w as i32).max(1);
    let h = (screen_h as i32).max(1);
    SCREEN_W.store(w, Ordering::Relaxed);
    SCREEN_H.store(h, Ordering::Relaxed);
    CUR_MOUSE_X = w / 2;
    CUR_MOUSE_Y = h / 2;
    MOUSE_PKT = [0; 4];
    MOUSE_PKT_LEN = 3;
    MOUSE_IDX = 0;
    MOUSE_EXPLORER = false;
    LAST_MOUSE_TICK = 0;
    LAST_BUTTONS = 0;

    // 1. Disable keyboard and mouse ports during configuration
    send_cmd(0xAD);
    send_cmd(0xA7);
    flush_output();

    // 2. Read & update 8042 controller configuration byte
    send_cmd(0x20);
    let mut cfg = read_data_timeout().unwrap_or(0x47);
    cfg |= 0x01 | 0x02 | 0x40; // Enable IRQ1, IRQ12, and Set-1 scancode translation
    cfg &= !(0x10 | 0x20); // Enable port 1 and port 2 clocks
    send_cmd(0x60);
    send_data(cfg);

    // 3. Re-enable both ports
    send_cmd(0xAE);
    send_cmd(0xA8);
    flush_output();

    // 4. Enable keyboard scanning
    send_data(0xF4);
    let _ = read_data_timeout();

    // 5. Reset PS/2 mouse (0xFF), set defaults (0xF6), negotiate IntelliMouse wheel, enable (0xF4)
    // A touchpad may need most of a second for its own check before it says AA 00; nobody
    // there says nothing, or FE.
    if send_mouse_cmd(0xFF) == Some(0xFA) {
        for _ in 0..12 {
            if read_data_timeout() == Some(0xAA) {
                let _ = read_data_timeout();
                break;
            }
        }
        flush_output();
        start_pointer();
    } else {
        flush_output();
        start_mouse();
    }
}

/// The line to a touchpad, for `ps2pad`.
struct Aux;

impl crate::ps2pad::Port for Aux {
    fn write(&mut self, b: u8) -> bool {
        // FE: say it again.
        (0..3).any(|_| unsafe { send_mouse_cmd(b) } == Some(0xFA))
    }

    fn read(&mut self) -> Option<u8> {
        unsafe { read_data_timeout() }
    }
}

/// The touchpad, if it is one of those that tell where the fingers are.
#[cfg(not(target_arch = "wasm32"))]
static PAD: crate::memory::SpinLock<Option<crate::ps2pad::Device>> = crate::memory::SpinLock::new(None);
static HAS_PAD: AtomicBool = AtomicBool::new(false);
/// The same pad also talks over I2C, and does so better.
static REPLACED: AtomicBool = AtomicBool::new(false);

/// A touchpad of this laptop works over I2C: what it says here too would count twice.
pub fn pad_replaced() {
    REPLACED.store(true, Ordering::Relaxed);
}

/// The pointer that has just been reset: as a touchpad if it is one, or else as a mouse.
unsafe fn start_pointer() {
    #[cfg(not(target_arch = "wasm32"))]
    if crate::guard::level() == 0 {
        let d = crate::ps2pad::Device::find(&mut Aux);
        flush_output();
        HAS_PAD.store(d.is_some(), Ordering::Relaxed);
        if let Some(d) = &d {
            crate::serial_println!("[OK] Touchpad PS/2 {} ({:06x})", d.name, d.version);
        }
        let found = d.is_some();
        *PAD.lock() = d;
        if found {
            crate::timer::set_tick_hook(tick_pad);
            return;
        }
    }
    start_mouse();
}

#[cfg(not(target_arch = "wasm32"))]
fn tick_pad() {
    with_pad(|d, out| d.tick(crate::timer::uptime_ms(), out));
}

/// Runs something on the pad, and moves the pointer after letting go of it: whoever moves the
/// pointer takes another lock, in which the pad may be being set up.
#[cfg(not(target_arch = "wasm32"))]
fn with_pad(f: impl FnOnce(&mut crate::ps2pad::Device, &mut dyn FnMut(crate::touchpad::Out))) {
    let mut outs = [crate::touchpad::Out::default(); 4];
    let mut n = 0;
    if let Some(d) = PAD.lock().as_mut() {
        f(d, &mut |o| {
            if let Some(at) = outs.get_mut(n) {
                *at = o;
                n += 1;
            }
        });
    }
    outs[..n].iter().copied().for_each(from_pad);
}

#[cfg(not(target_arch = "wasm32"))]
fn from_pad(o: crate::touchpad::Out) {
    if !REPLACED.load(Ordering::Relaxed) {
        inject_pointer(o.dx, o.dy, o.buttons, o.scroll, o.scroll_x);
    }
}

/// A byte of the touchpad.
#[cfg(not(target_arch = "wasm32"))]
fn handle_pad_byte(b: u8) {
    static LAST: AtomicU64 = AtomicU64::new(0);
    /// It restarted by itself: AA 00.
    static AA: AtomicBool = AtomicBool::new(false);
    let now = crate::timer::uptime_ms();
    let quiet = now.saturating_sub(LAST.swap(now, Ordering::Relaxed)) > 100;
    with_pad(|d, out| {
        if quiet {
            d.restart();
        }
        // Checking itself takes it longer than that.
        let first = quiet && d.at_start();
        let aa = AA.swap(b == 0xAA && first, Ordering::Relaxed);
        d.byte(now, b, out);
        // The AA was no start of a packet: it has been thrown away.
        if aa && b == 0 {
            MOUSE_CAME.store(true, Ordering::Relaxed);
        }
    });
}

/// Sets up a PS/2 mouse that has just been reset: wheel, and start sending.
unsafe fn start_mouse() {
    // Nobody there. One plugged in later says AA 00.
    if send_mouse_cmd(0xF6).is_none() && send_mouse_cmd(0xF6).is_none() {
        crate::serial_println!("[INFO] Sin raton PS/2");
        return;
    }

    for &rate in &[200u8, 100, 80] {
        let _ = send_mouse_cmd(0xF3);
        let _ = send_mouse_cmd(rate);
    }
    let _ = send_mouse_cmd(0xF2);
    let mut dev_id = read_data_timeout().unwrap_or(0);
    if dev_id == 0xFA {
        dev_id = read_data_timeout().unwrap_or(0);
    }
    if dev_id == 3 {
        // IntelliMouse Explorer (5 buttons, ID 4), then the horizontal-wheel variant
        // (200, 80, 40) that VirtualBox and many trackpad drivers report as 0x40-tagged bytes.
        for &rate in &[200u8, 200, 80, 200, 80, 40] {
            let _ = send_mouse_cmd(0xF3);
            let _ = send_mouse_cmd(rate);
        }
        let _ = send_mouse_cmd(0xF2);
        let mut id2 = read_data_timeout().unwrap_or(0);
        if id2 == 0xFA {
            id2 = read_data_timeout().unwrap_or(0);
        }
        if id2 == 4 {
            dev_id = 4;
        }
        // restore a sane sample rate
        let _ = send_mouse_cmd(0xF3);
        let _ = send_mouse_cmd(100);
    }
    MOUSE_EXPLORER = dev_id == 4;
    let pkt_len = if dev_id == 3 || dev_id == 4 { 4 } else { 3 };
    MOUSE_PKT_LEN = pkt_len;
    crate::serial_println!(
        "[OK] PS/2 mouse ID={} ({}-byte packets{})",
        dev_id,
        pkt_len,
        if pkt_len == 4 { " + wheel" } else { "" }
    );

    let _ = send_mouse_cmd(0xF4);

    flush_output();
}

fn push_key(ev: KeyEvent) {
    let head = KEY_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % KEY_CAP;
    if next != KEY_TAIL.load(Ordering::Acquire) {
        unsafe { KEY_RING[head] = ev };
        KEY_HEAD.store(next, Ordering::Release);
    }
}

pub fn pop_key() -> Option<KeyEvent> {
    let tail = KEY_TAIL.load(Ordering::Relaxed);
    if tail == KEY_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let ev = unsafe { KEY_RING[tail] };
    KEY_TAIL.store((tail + 1) % KEY_CAP, Ordering::Release);
    Some(ev)
}

// ── Pointer options (Ajustes → Ratón y Teclado / Accesibilidad) ──
static MOUSE_SPEED_PCT: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(100);
static MOUSE_SWAP_BUTTONS: AtomicBool = AtomicBool::new(false);
static MOUSE_NATURAL_SCROLL: AtomicBool = AtomicBool::new(false);
static MOUSE_REM_X: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
static MOUSE_REM_Y: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

/// Pointer speed (percent of the raw relative motion, 25–300), left/right button swap and
/// natural (inverted) wheel scrolling. Absolute pointers (VirtualBox integration) keep their
/// position; only relative mice are scaled.
pub fn set_mouse_options(speed_pct: i32, swap_buttons: bool, natural_scroll: bool) {
    MOUSE_SPEED_PCT.store(speed_pct.clamp(25, 300), Ordering::Relaxed);
    MOUSE_SWAP_BUTTONS.store(swap_buttons, Ordering::Relaxed);
    MOUSE_NATURAL_SCROLL.store(natural_scroll, Ordering::Relaxed);
}

/// Scales a relative motion by the pointer speed, keeping the sub-pixel remainder.
fn scale_motion(d: i32, rem: &core::sync::atomic::AtomicI32) -> i32 {
    let pct = MOUSE_SPEED_PCT.load(Ordering::Relaxed);
    if pct == 100 || d == 0 {
        return d;
    }
    let total = d * pct + rem.load(Ordering::Relaxed);
    let out = total / 100;
    rem.store(total - out * 100, Ordering::Relaxed);
    out
}

fn push_mouse_locked(mut ev: MouseEvent) {
    if MOUSE_SWAP_BUTTONS.load(Ordering::Relaxed) {
        core::mem::swap(&mut ev.left, &mut ev.right);
    }
    if MOUSE_NATURAL_SCROLL.load(Ordering::Relaxed) {
        ev.scroll = -ev.scroll;
        ev.scroll_x = -ev.scroll_x;
    }
    let head = MOUSE_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % MOUSE_CAP;
    if next == MOUSE_TAIL.load(Ordering::Acquire) {
        MOUSE_TAIL.store((next + 1) % MOUSE_CAP, Ordering::Release);
    }
    unsafe { MOUSE_RING[head] = ev };
    MOUSE_HEAD.store(next, Ordering::Release);
}

/// A PS/2 mouse said AA 00: it has just been plugged in, or it restarted by itself.
static MOUSE_CAME: AtomicBool = AtomicBool::new(false);

pub fn pop_mouse() -> Option<MouseEvent> {
    {
        let _guard = PS2_LOCK.lock();
        if MOUSE_CAME.swap(false, Ordering::Relaxed) {
            unsafe {
                flush_output();
                start_pointer();
                MOUSE_IDX = 0;
            }
        }
        let tail = MOUSE_TAIL.load(Ordering::Relaxed);
        if tail != MOUSE_HEAD.load(Ordering::Acquire) {
            let ev = unsafe { MOUSE_RING[tail] };
            MOUSE_TAIL.store((tail + 1) % MOUSE_CAP, Ordering::Release);
            return Some(ev);
        }
    }

    let w = SCREEN_W.load(Ordering::Relaxed).max(1);
    let h = SCREEN_H.load(Ordering::Relaxed).max(1);
    if let Some((ax, ay)) = crate::vbox_mouse::poll_absolute(w, h) {
        let _guard = PS2_LOCK.lock();
        unsafe {
            CUR_MOUSE_X = ax.clamp(0, (w - 1).max(0));
            CUR_MOUSE_Y = ay.clamp(0, (h - 1).max(0));
            let buttons = LAST_BUTTONS;
            return Some(MouseEvent {
                x: CUR_MOUSE_X,
                y: CUR_MOUSE_Y,
                left: (buttons & 0x01) != 0,
                right: (buttons & 0x02) != 0,
                middle: (buttons & 0x04) != 0,
                scroll: 0,
                scroll_x: 0,
            });
        }
    }
    None
}

/// Called from the PIT IRQ: picks up VirtualBox absolute pointer moves immediately (instead of
/// waiting for the main loop), updates the cursor position and queues the move event.
pub fn tick_poll_absolute() {
    let w = SCREEN_W.load(Ordering::Relaxed).max(1);
    let h = SCREEN_H.load(Ordering::Relaxed).max(1);
    if let Some((ax, ay)) = crate::vbox_mouse::poll_absolute(w, h) {
        let _guard = PS2_LOCK.lock();
        unsafe {
            CUR_MOUSE_X = ax.clamp(0, (w - 1).max(0));
            CUR_MOUSE_Y = ay.clamp(0, (h - 1).max(0));
            let buttons = LAST_BUTTONS;
            push_mouse_locked(MouseEvent {
                x: CUR_MOUSE_X,
                y: CUR_MOUSE_Y,
                left: (buttons & 0x01) != 0,
                right: (buttons & 0x02) != 0,
                middle: (buttons & 0x04) != 0,
                scroll: 0,
                scroll_x: 0,
            });
        }
    }
}

pub fn current_mouse_pos() -> (i32, i32) {
    unsafe { (CUR_MOUSE_X, CUR_MOUSE_Y) }
}

/// Whether the left mouse button is currently held.
pub fn mouse_left_down() -> bool {
    unsafe { LAST_BUTTONS & 0x01 != 0 }
}

fn map_alpha_qwerty(code: u8) -> Option<(char, char)> {
    match code {
        0x10 => Some(('q', 'Q')),
        0x11 => Some(('w', 'W')),
        0x12 => Some(('e', 'E')),
        0x13 => Some(('r', 'R')),
        0x14 => Some(('t', 'T')),
        0x15 => Some(('y', 'Y')),
        0x16 => Some(('u', 'U')),
        0x17 => Some(('i', 'I')),
        0x18 => Some(('o', 'O')),
        0x19 => Some(('p', 'P')),
        0x1E => Some(('a', 'A')),
        0x1F => Some(('s', 'S')),
        0x20 => Some(('d', 'D')),
        0x21 => Some(('f', 'F')),
        0x22 => Some(('g', 'G')),
        0x23 => Some(('h', 'H')),
        0x24 => Some(('j', 'J')),
        0x25 => Some(('k', 'K')),
        0x26 => Some(('l', 'L')),
        0x2C => Some(('z', 'Z')),
        0x2D => Some(('x', 'X')),
        0x2E => Some(('c', 'C')),
        0x2F => Some(('v', 'V')),
        0x30 => Some(('b', 'B')),
        0x31 => Some(('n', 'N')),
        0x32 => Some(('m', 'M')),
        _ => None,
    }
}

fn map_set1_char(code: u8, shift: bool, caps: bool, altgr: bool) -> Option<char> {
    if code == 0x39 {
        return Some(' ');
    }
    if code == 0x37 {
        return Some('*');
    }
    let lay = layout();

    if altgr {
        let ag = match lay {
            KeyboardLayout::Us => None,
            KeyboardLayout::Es | KeyboardLayout::Ca => match code {
                0x02 => Some('|'),
                0x03 => Some('@'),
                0x04 => Some('#'),
                0x05 => Some('~'),
                0x06 => Some('€'),
                0x07 => Some('¬'),
                0x12 => Some('€'),
                0x1A => Some('['),
                0x1B => Some(']'),
                0x28 => Some('{'),
                0x2B => Some('}'),
                0x29 => Some('\\'),
                _ => None,
            },
            KeyboardLayout::Latam => match code {
                0x03 => Some('@'),
                0x04 => Some('#'),
                0x0C => Some('\\'),
                0x10 => Some('@'),
                0x12 => Some('€'),
                0x1A => Some('~'),
                0x1B => Some('~'),
                0x28 => Some('^'),
                0x2B => Some('`'),
                0x29 => Some('|'),
                _ => None,
            },
            KeyboardLayout::Fr => match code {
                0x03 => Some('~'),
                0x04 => Some('#'),
                0x05 => Some('{'),
                0x06 => Some('['),
                0x07 => Some('|'),
                0x08 => Some('`'),
                0x09 => Some('\\'),
                0x0A => Some('^'),
                0x0B => Some('@'),
                0x0C => Some(']'),
                0x0D => Some('}'),
                0x12 => Some('€'),
                _ => None,
            },
            KeyboardLayout::De => match code {
                0x08 => Some('{'),
                0x09 => Some('['),
                0x0A => Some(']'),
                0x0B => Some('}'),
                0x0C => Some('\\'),
                0x10 => Some('@'),
                0x12 => Some('€'),
                0x1B => Some('~'),
                0x56 => Some('|'),
                _ => None,
            },
        };
        if ag.is_some() {
            return ag;
        }
    }

    // Letters (handle AZERTY and QWERTZ overrides cleanly)
    let alpha = match lay {
        KeyboardLayout::Fr => match code {
            0x10 => Some(('a', 'A')),
            0x11 => Some(('z', 'Z')),
            0x1E => Some(('q', 'Q')),
            0x27 => Some(('m', 'M')),
            0x2C => Some(('w', 'W')),
            _ => map_alpha_qwerty(code),
        },
        KeyboardLayout::De => match code {
            0x15 => Some(('z', 'Z')),
            0x2C => Some(('y', 'Y')),
            0x1A => Some(('ü', 'Ü')),
            0x27 => Some(('ö', 'Ö')),
            0x28 => Some(('ä', 'Ä')),
            _ => map_alpha_qwerty(code),
        },
        KeyboardLayout::Es | KeyboardLayout::Ca | KeyboardLayout::Latam => match code {
            0x27 => Some(('ñ', 'Ñ')),
            0x2B if matches!(lay, KeyboardLayout::Es | KeyboardLayout::Ca) => Some(('ç', 'Ç')),
            _ => map_alpha_qwerty(code),
        },
        KeyboardLayout::Us => map_alpha_qwerty(code),
    };
    if let Some((lo, hi)) = alpha {
        return Some(if shift ^ caps { hi } else { lo });
    }

    let sym = match lay {
        KeyboardLayout::Us => match code {
            0x02 => ('1', '!'),
            0x03 => ('2', '@'),
            0x04 => ('3', '#'),
            0x05 => ('4', '$'),
            0x06 => ('5', '%'),
            0x07 => ('6', '^'),
            0x08 => ('7', '&'),
            0x09 => ('8', '*'),
            0x0A => ('9', '('),
            0x0B => ('0', ')'),
            0x0C => ('-', '_'),
            0x0D => ('=', '+'),
            0x1A => ('[', '{'),
            0x1B => (']', '}'),
            0x27 => (';', ':'),
            0x28 => ('\'', '"'),
            0x29 => ('`', '~'),
            0x2B => ('\\', '|'),
            0x33 => (',', '<'),
            0x34 => ('.', '>'),
            0x35 => ('/', '?'),
            0x56 => ('\\', '|'),
            _ => return None,
        },
        KeyboardLayout::Es | KeyboardLayout::Ca => match code {
            0x02 => ('1', '!'),
            0x03 => ('2', '"'),
            0x04 => ('3', '·'),
            0x05 => ('4', '$'),
            0x06 => ('5', '%'),
            0x07 => ('6', '&'),
            0x08 => ('7', '/'),
            0x09 => ('8', '('),
            0x0A => ('9', ')'),
            0x0B => ('0', '='),
            0x0C => ('\'', '?'),
            0x0D => ('¡', '¿'),
            0x1A => ('`', '^'),
            0x1B => ('+', '*'),
            0x28 => ('´', '¨'),
            0x29 => ('º', 'ª'),
            0x33 => (',', ';'),
            0x34 => ('.', ':'),
            0x35 => ('-', '_'),
            0x56 => ('<', '>'),
            _ => return None,
        },
        KeyboardLayout::Latam => match code {
            0x02 => ('1', '!'),
            0x03 => ('2', '"'),
            0x04 => ('3', '#'),
            0x05 => ('4', '$'),
            0x06 => ('5', '%'),
            0x07 => ('6', '&'),
            0x08 => ('7', '/'),
            0x09 => ('8', '('),
            0x0A => ('9', ')'),
            0x0B => ('0', '='),
            0x0C => ('\'', '?'),
            0x0D => ('¿', '¡'),
            0x1A => ('´', '¨'),
            0x1B => ('+', '*'),
            0x28 => ('{', '['),
            0x2B => ('}', ']'),
            0x29 => ('|', '°'),
            0x33 => (',', ';'),
            0x34 => ('.', ':'),
            0x35 => ('-', '_'),
            0x56 => ('<', '>'),
            _ => return None,
        },
        KeyboardLayout::Fr => match code {
            0x02 => ('&', '1'),
            0x03 => ('é', '2'),
            0x04 => ('"', '3'),
            0x05 => ('\'', '4'),
            0x06 => ('(', '5'),
            0x07 => ('-', '6'),
            0x08 => ('è', '7'),
            0x09 => ('_', '8'),
            0x0A => ('ç', '9'),
            0x0B => ('à', '0'),
            0x0C => (')', '°'),
            0x0D => ('=', '+'),
            0x1A => ('^', '¨'),
            0x1B => ('$', '£'),
            0x28 => ('ù', '%'),
            0x2B => ('*', 'µ'),
            0x29 => ('²', '²'),
            0x32 => (',', '?'),
            0x33 => (';', '.'),
            0x34 => (':', '/'),
            0x35 => ('!', '§'),
            0x56 => ('<', '>'),
            _ => return None,
        },
        KeyboardLayout::De => match code {
            0x02 => ('1', '!'),
            0x03 => ('2', '"'),
            0x04 => ('3', '§'),
            0x05 => ('4', '$'),
            0x06 => ('5', '%'),
            0x07 => ('6', '&'),
            0x08 => ('7', '/'),
            0x09 => ('8', '('),
            0x0A => ('9', ')'),
            0x0B => ('0', '='),
            0x0C => ('ß', '?'),
            0x0D => ('´', '`'),
            0x1B => ('+', '*'),
            0x2B => ('#', '\''),
            0x29 => ('^', '°'),
            0x33 => (',', ';'),
            0x34 => ('.', ':'),
            0x35 => ('-', '_'),
            0x56 => ('<', '>'),
            _ => return None,
        },
    };
    Some(if shift { sym.1 } else { sym.0 })
}

unsafe fn drain_8042() {
    for _ in 0..64 {
        let status = inb(0x64);
        if (status & 0x01) == 0 {
            break;
        }
        let data = inb(0x60);
        if (status & 0x20) != 0 {
            AUX_BYTES.fetch_add(1, Ordering::Relaxed);
            handle_mouse_byte(data);
        } else {
            handle_keyboard_byte(data);
        }
    }
}

/// Feeds PS/2 set-1 scancodes from another keyboard (USB), so it shares the layout,
/// Shift/Caps/AltGr handling and the event queue with the built-in keyboard.
pub fn inject_set1(bytes: &[u8]) {
    static INJECT: crate::memory::SpinLock<()> = crate::memory::SpinLock::new(());
    let _g = INJECT.lock(); // interrupts off: no interleaving with IRQ 1
    for &b in bytes {
        handle_keyboard_byte(b);
    }
}

/// Relative pointer motion from another mouse (USB). `dy` grows downwards; `wheel` is
/// positive when scrolling up (USB HID convention).
pub fn inject_mouse(dx: i32, dy: i32, buttons: u8, wheel: i32) {
    let (dx, dy) = faster(dx, dy);
    inject_pointer(dx, dy, buttons, -wheel, 0);
}

/// Slow motion of a mouse is taken as it is; fast motion goes further, up to twice as far, as
/// in the other systems. The speed is measured over 8 ms, whatever the rate of the mouse.
pub fn faster(dx: i32, dy: i32) -> (i32, i32) {
    static STATE: crate::memory::SpinLock<Speed> = crate::memory::SpinLock::new(Speed { since: 0, far: 0, gain: 256, rest: (0, 0) });
    STATE.lock().apply(crate::timer::uptime_ms(), dx, dy)
}

struct Speed {
    since: u64,
    far: i32,
    /// In 1/256.
    gain: i32,
    rest: (i32, i32),
}

impl Speed {
    fn apply(&mut self, now: u64, dx: i32, dy: i32) -> (i32, i32) {
        let t = now.saturating_sub(self.since);
        if t > 60 {
            (self.since, self.far, self.gain, self.rest) = (now, 0, 256, (0, 0));
        } else if t >= 8 {
            // From 1 step per ms up to 5.
            let v = self.far.saturating_mul(256) / t as i32;
            self.gain = 256 + ((v - 256) / 4).clamp(0, 256);
            (self.since, self.far) = (now, 0);
        }
        self.far = self.far.saturating_add(dx.abs().max(dy.abs()));
        let (x, y) = (dx * self.gain + self.rest.0, dy * self.gain + self.rest.1);
        let out = (x / 256, y / 256);
        self.rest = (x - out.0 * 256, y - out.1 * 256);
        out
    }
}

/// The same with both scrolling directions: positive is down, and to the right.
pub fn inject_pointer(dx: i32, dy: i32, buttons: u8, scroll: i32, scroll_x: i32) {
    INJECTED.fetch_add(1, Ordering::Relaxed);
    let w = SCREEN_W.load(Ordering::Relaxed).max(1);
    let h = SCREEN_H.load(Ordering::Relaxed).max(1);
    let _guard = PS2_LOCK.lock();
    unsafe {
        CUR_MOUSE_X = (CUR_MOUSE_X + scale_motion(dx, &MOUSE_REM_X)).clamp(0, (w - 1).max(0));
        CUR_MOUSE_Y = (CUR_MOUSE_Y + scale_motion(dy, &MOUSE_REM_Y)).clamp(0, (h - 1).max(0));
        LAST_BUTTONS = buttons & 0x07;
        push_mouse_locked(MouseEvent {
            x: CUR_MOUSE_X,
            y: CUR_MOUSE_Y,
            left: buttons & 1 != 0,
            right: buttons & 2 != 0,
            middle: buttons & 4 != 0,
            scroll,
            scroll_x,
        });
    }
}

pub fn screen_size() -> (i32, i32) {
    (SCREEN_W.load(Ordering::Relaxed).max(1), SCREEN_H.load(Ordering::Relaxed).max(1))
}

/// Absolute pointer position from a tablet-like source (OrbytOS Web: the browser's mouse).
/// `scroll` is positive when scrolling down, `scroll_x` positive to the right.
pub fn inject_mouse_abs(x: i32, y: i32, buttons: u8, scroll: i32, scroll_x: i32) {
    INJECTED.fetch_add(1, Ordering::Relaxed);
    let w = SCREEN_W.load(Ordering::Relaxed).max(1);
    let h = SCREEN_H.load(Ordering::Relaxed).max(1);
    let _guard = PS2_LOCK.lock();
    unsafe {
        CUR_MOUSE_X = x.clamp(0, (w - 1).max(0));
        CUR_MOUSE_Y = y.clamp(0, (h - 1).max(0));
        LAST_BUTTONS = buttons & 0x07;
        push_mouse_locked(MouseEvent {
            x: CUR_MOUSE_X,
            y: CUR_MOUSE_Y,
            left: buttons & 1 != 0,
            right: buttons & 2 != 0,
            middle: buttons & 4 != 0,
            scroll,
            scroll_x,
        });
    }
}

/// Buttons currently held (bit 0 left, 1 right, 2 middle).
pub fn mouse_buttons() -> u8 {
    unsafe { LAST_BUTTONS & 0x07 }
}

/// Last special key without a use.
static UNKNOWN: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);

pub fn take_unknown() -> Option<u8> {
    Some(UNKNOWN.swap(0, Ordering::Relaxed)).filter(|&c| c != 0)
}

/// Takes what the keyboard and the touchpad have left, on machines whose interrupts do not come.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll() {
    static HAS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
    match HAS.load(Ordering::Relaxed) {
        0 => HAS.store(if unsafe { inb(0x64) } == 0xFF { 2 } else { 1 }, Ordering::Relaxed),
        1 => unsafe { drain_8042() },
        _ => {}
    }
}

pub fn on_irq1_keyboard() {
    unsafe { drain_8042() };
}

fn handle_keyboard_byte(sc: u8) {
    if sc == 0xE0 {
        unsafe { EXTENDED_E0 = true };
        return;
    }
    if sc == 0xFA || sc == 0xFE || sc == 0xEE {
        return;
    }

    let ext = unsafe {
        let e = EXTENDED_E0;
        EXTENDED_E0 = false;
        e
    };

    let pressed = (sc & 0x80) == 0;
    let code = sc & 0x7F;

    unsafe {
        if !ext {
            match code {
                0x2A => {
                    L_SHIFT = pressed;
                    return;
                }
                0x36 => {
                    R_SHIFT = pressed;
                    return;
                }
                0x1D => {
                    CTRL_DOWN = pressed;
                    return;
                }
                0x38 => {
                    ALT_DOWN = pressed;
                    return;
                }
                0x3A => {
                    if pressed {
                        CAPS_LOCK = !CAPS_LOCK;
                    }
                    return;
                }
                _ => {}
            }
        } else {
            match code {
                0x1D => {
                    CTRL_DOWN = pressed;
                    return;
                }
                0x38 => {
                    ALTGR_DOWN = pressed;
                    return;
                }
                _ => {}
            }
        }

        let shift = L_SHIFT || R_SHIFT;
        let ctrl = CTRL_DOWN;
        let alt = ALT_DOWN;
        let altgr = ALTGR_DOWN || (ctrl && alt);

        if ext {
            use crate::laptop::Special;
            let acer = matches!(code, 0x4E | 0x6F) && crate::acpi::info().oem.starts_with(b"ACR");
            let special = match code {
                0x20 => Some(Special::Mute),
                0x2E => Some(Special::VolumeDown),
                0x30 => Some(Special::VolumeUp),
                0x5E => Some(Special::Power),
                0x4E if acer => Some(Special::BrightnessUp),
                0x6F if acer => Some(Special::BrightnessDown),
                _ => None,
            };
            if let Some(s) = special {
                if pressed {
                    crate::laptop::press(s);
                }
                return;
            }
            let known = [0x48, 0x50, 0x4B, 0x4D, 0x47, 0x4F, 0x49, 0x51, 0x52, 0x53, 0x1C, 0x35, 0x37, 0x46, 0x5B, 0x5C, 0x5D, 0x2A, 0x36];
            if pressed && !known.contains(&code) {
                UNKNOWN.store(code, Ordering::Relaxed);
            }
        }

        let key = if ext {
            match code {
                0x48 => Some(KeyCode::Up),
                0x50 => Some(KeyCode::Down),
                0x4B => Some(KeyCode::Left),
                0x4D => Some(KeyCode::Right),
                0x47 => Some(KeyCode::Home),
                0x4F => Some(KeyCode::End),
                0x49 => Some(KeyCode::PageUp),
                0x51 => Some(KeyCode::PageDown),
                0x53 => Some(KeyCode::Delete),
                0x1C => Some(KeyCode::Enter),
                0x35 => Some(KeyCode::Char('/')),
                _ => None,
            }
        } else {
            match code {
                0x01 => Some(KeyCode::Escape),
                0x0E => Some(KeyCode::Backspace),
                0x0F => Some(KeyCode::Tab),
                0x1C => Some(KeyCode::Enter),
                0x3B => Some(KeyCode::F1),
                0x3C => Some(KeyCode::F2),
                0x3D => Some(KeyCode::F3),
                0x3E => Some(KeyCode::F4),
                0x3F => Some(KeyCode::F5),
                0x40 => Some(KeyCode::F6),
                0x41 => Some(KeyCode::F7),
                0x42 => Some(KeyCode::F8),
                0x43 => Some(KeyCode::F9),
                0x44 => Some(KeyCode::F10),
                0x57 => Some(KeyCode::F11),
                0x58 => Some(KeyCode::F12),
                0x48 => Some(KeyCode::Up),
                0x50 => Some(KeyCode::Down),
                0x4B => Some(KeyCode::Left),
                0x4D => Some(KeyCode::Right),
                0x53 => Some(KeyCode::Delete),
                _ => map_set1_char(code, shift, CAPS_LOCK, altgr).map(KeyCode::Char),
            }
        };

        // AltGr arrives as Ctrl+Alt on many keyboards (and from Windows hosts). When it
        // produced a character of its own (@, #, €, …), that is typed text, not a shortcut:
        // report it without Ctrl/Alt so text fields (passwords!) do not drop it.
        let (ctrl, alt) = match key {
            Some(KeyCode::Char(c))
                if !ext && altgr && map_set1_char(code, shift, CAPS_LOCK, false) != Some(c) =>
            {
                (false, false)
            }
            _ => (ctrl, alt),
        };

        if let Some(k) = key {
            push_key(KeyEvent {
                code: k,
                pressed,
                shift,
                ctrl,
                alt,
            });
        }
    }
}

pub fn on_irq12_mouse() {
    unsafe { drain_8042() };
}

fn handle_mouse_byte(b: u8) {
    #[cfg(not(target_arch = "wasm32"))]
    if HAS_PAD.load(Ordering::Relaxed) {
        return handle_pad_byte(b);
    }
    unsafe {
        let now = crate::timer::ticks();
        if MOUSE_IDX != 0 && now.saturating_sub(LAST_MOUSE_TICK) > 25 {
            MOUSE_IDX = 0;
        }
        LAST_MOUSE_TICK = now;
        if MOUSE_IDX == 0 && (b & 0x08) == 0 {
            return;
        }
    }
    unsafe {
        if MOUSE_IDX == 0 && (b & 0x08) == 0 {
            return; // Out-of-sync packet byte; drop until bit 3 is 1
        }
        MOUSE_PKT[MOUSE_IDX] = b;
        MOUSE_IDX += 1;
        if MOUSE_IDX == 2 && MOUSE_PKT[0] == 0xAA && b == 0 {
            MOUSE_CAME.store(true, Ordering::Relaxed);
        }
        if MOUSE_IDX < MOUSE_PKT_LEN {
            return;
        }
        MOUSE_IDX = 0;

        let b0 = MOUSE_PKT[0];
        let b1 = MOUSE_PKT[1];
        let b2 = MOUSE_PKT[2];
        let (scroll, scroll_x) = if MOUSE_PKT_LEN == 4 {
            let z = MOUSE_PKT[3];
            if z == 0 {
                (0, 0)
            } else if MOUSE_EXPLORER {
                // 6-bit signed deltas: 0x80 = vertical, 0x40 = horizontal; otherwise 4-bit Z
                // where +-1 is vertical and +-2 horizontal (classic Explorer encoding).
                let six = ((z & 0x1F) as i32) - ((z & 0x20) as i32);
                match z & 0xC0 {
                    0x80 => (six, 0),
                    0x40 => (0, six),
                    _ => {
                        let s4 = (((z << 4) as i8) >> 4) as i32;
                        if s4 == 2 || s4 == -2 {
                            (0, s4 / 2)
                        } else {
                            (s4, 0)
                        }
                    }
                }
            } else {
                // IntelliMouse ID=3 uses an 8-bit signed delta.
                let signed4 = ((z << 4) as i8) >> 4;
                if signed4 != 0 && (z & 0xF0 == 0 || z & 0xF0 == 0xF0) {
                    (signed4 as i32, 0)
                } else {
                    ((z as i8) as i32, 0)
                }
            }
        } else {
            (0, 0)
        };

        let mut dx = if (b0 & 0x10) != 0 {
            (b1 as i32) - 256
        } else {
            b1 as i32
        };
        let mut dy = if (b0 & 0x20) != 0 {
            (b2 as i32) - 256
        } else {
            b2 as i32
        };
        if (b0 & 0x40) != 0 {
            dx = if (b0 & 0x10) != 0 { -255 } else { 255 };
        }
        if (b0 & 0x80) != 0 {
            dy = if (b0 & 0x20) != 0 { -255 } else { 255 };
        }

        let w = SCREEN_W.load(Ordering::Relaxed).max(1);
        let h = SCREEN_H.load(Ordering::Relaxed).max(1);
        let max_x = w - 1;
        let max_y = h - 1;

        let abs_pos = crate::vbox_mouse::poll_absolute(w, h);
        (dx, dy) = faster(dx, dy);
        let _guard = PS2_LOCK.lock();
        if let Some((ax, ay)) = abs_pos {
            CUR_MOUSE_X = ax.clamp(0, (max_x).max(0));
            CUR_MOUSE_Y = ay.clamp(0, (max_y).max(0));
        } else {
            CUR_MOUSE_X = (CUR_MOUSE_X + scale_motion(dx, &MOUSE_REM_X)).clamp(0, (max_x).max(0));
            CUR_MOUSE_Y = (CUR_MOUSE_Y - scale_motion(dy, &MOUSE_REM_Y)).clamp(0, (max_y).max(0));
        }
        LAST_BUTTONS = b0 & 0x07;

        push_mouse_locked(MouseEvent {
            x: CUR_MOUSE_X,
            y: CUR_MOUSE_Y,
            left: (b0 & 0x01) != 0,
            right: (b0 & 0x02) != 0,
            middle: (b0 & 0x04) != 0,
            scroll,
            scroll_x,
        });
    }
}

//! OrbytOS's Kits for Linux and Windows programs, in the words those programs already speak:
//!
//! | Kit               | What programs see                                                   |
//! |-------------------|---------------------------------------------------------------------|
//! | MicroKit          | an ALSA recording device (`/dev/snd/pcmC0D0c`, see `snd`)           |
//! | CameraKit         | a V4L2 camera (`/dev/video0`, see `cam`)                            |
//! | ClipboardKit      | the Wayland clipboard (see `wl`)                                    |
//! | NotificationKit   | `org.freedesktop.Notifications` on D-Bus (see `dbus`), `notify-send` |
//! | FileKit           | the user's own folders in the home folder, `xdg-open`               |
//!
//! Scripts can use them too: `/dev/orbyt` takes one order (`open`, `notify`, `copy`) and
//! reads as the clipboard, and the `orbyt` command wraps it.
//!
//! The desktop collects what programs ask for with [`take`]. The user can turn each Kit off.

use super::*;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use orbyt_kernel::memory::SpinLock;

/// What a program asks of the desktop.
pub enum Ask {
    /// Open a file or folder (OrbytFS path) or an address with the app for it.
    Open(String),
    Notify { app: String, title: String, body: String },
    /// A program copied this text.
    Copied(String),
}

static ASKS: SpinLock<Vec<Ask>> = SpinLock::new(Vec::new());

fn ask(a: Ask) {
    let mut v = ASKS.lock();
    if v.len() < 64 {
        v.push(a);
    }
}

pub fn take() -> Vec<Ask> {
    core::mem::take(&mut *ASKS.lock())
}

/// Shows a notification of Soli's own.
pub(crate) fn tell(app: &str, title: &str, body: &str) {
    ask(Ask::Notify { app: String::from(app), title: String::from(title), body: String::from(body) });
}

// ───────────── What the user allows ─────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kit {
    Camera = 0,
    Mic = 1,
    Clipboard = 2,
    Notify = 3,
    Open = 4,
    /// Other computers connect to a program's server. The only one off until the user says so.
    Net = 5,
}

/// Every Kit programs can use: (kit, name kept in the settings file).
pub const ALL: [(Kit, &str); 6] =
    [(Kit::Camera, "camara"), (Kit::Mic, "microfono"), (Kit::Clipboard, "portapapeles"), (Kit::Notify, "avisos"), (Kit::Open, "abrir"), (Kit::Net, "red")];
/// In the settings file: Kit::Net is on.
const NET_ON: &str = "red-si";

static DENIED: AtomicU32 = AtomicU32::new(0);
static LOADED: AtomicBool = AtomicBool::new(false);

fn file() -> String {
    format!("{}/kits-no", state_dir())
}

fn denied() -> u32 {
    if !LOADED.swap(true, Ordering::AcqRel) {
        let t = fs::read_to_string(&file()).unwrap_or_default();
        let m = ALL.iter().filter(|k| t.lines().any(|l| l == k.1)).fold(0, |m, k| m | 1 << k.0 as u32);
        let m = if t.lines().any(|l| l == NET_ON) { m } else { m | 1 << Kit::Net as u32 };
        DENIED.store(m, Ordering::Release);
    }
    DENIED.load(Ordering::Acquire)
}

pub fn allowed(k: Kit) -> bool {
    denied() >> k as u32 & 1 == 0
}

/// Remembered across restarts. Programs that are using it lose it at once.
pub fn allow(k: Kit, on: bool) {
    let bit = 1 << k as u32;
    let m = if on { denied() & !bit } else { denied() | bit };
    DENIED.store(m, Ordering::Release);
    let _ = fs::mkdir(&state_dir());
    let mut t: String = ALL.iter().filter(|k| m >> k.0 as u32 & 1 != 0).map(|k| format!("{}\n", k.1)).collect();
    if m >> Kit::Net as u32 & 1 == 0 {
        t.push_str(NET_ON);
        t.push('\n');
    }
    let _ = fs::write_file(&file(), t.as_bytes());
    persist::mark_dirty();
}

/// A program is using the camera: the desktop has to have it on.
pub fn camera_wanted() -> bool {
    cam::wanted()
}

/// The name of the running program, for what the user reads.
pub(crate) fn who() -> String {
    if unsafe { CUR } == NONE {
        return String::from("Un programa");
    }
    let p = proc();
    // Windows programs: the first argument that names an .exe.
    let exe = p.argv.iter().map(|a| a.rsplit(['/', '\\']).next().unwrap_or("")).find(|a| a.to_ascii_lowercase().ends_with(".exe"));
    let n = exe.unwrap_or(p.exe.rsplit('/').next().unwrap_or(""));
    if n == "chromium" {
        return String::from("Chromium");
    }
    if n.is_empty() { String::from("Un programa") } else { String::from(n) }
}

// ───────────── Clipboard ─────────────

static CLIP: SpinLock<String> = SpinLock::new(String::new());
static CLIP_GEN: AtomicU64 = AtomicU64::new(0);

/// OrbytOS's clipboard has this text now.
pub fn set_clipboard(text: &str) {
    let mut c = CLIP.lock();
    if *c != text {
        c.clear();
        c.push_str(text);
        CLIP_GEN.fetch_add(1, Ordering::AcqRel);
    }
}

pub(crate) fn clipboard() -> String {
    if allowed(Kit::Clipboard) { CLIP.lock().clone() } else { String::new() }
}

pub(crate) fn clipboard_gen() -> u64 {
    CLIP_GEN.load(Ordering::Acquire)
}

/// A program copied this.
pub(crate) fn copied(text: String) {
    if text.is_empty() || !allowed(Kit::Clipboard) {
        return;
    }
    // It is the program that has it: nobody is told that OrbytOS's changed.
    *CLIP.lock() = text.clone();
    ask(Ask::Copied(text));
}

pub(crate) fn notify(app: &str, title: &str, body: &str) {
    if allowed(Kit::Notify) {
        // One line each: that is what a banner shows.
        let cut = |s: &str, n: usize| s.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" · ").chars().take(n).collect::<String>();
        ask(Ask::Notify { app: cut(app, 40), title: cut(title, 120), body: cut(body, 400) });
    }
}

/// Opens a Linux path, a `file://` address or a web address on the desktop.
pub(crate) fn open(what: &str) -> i64 {
    if !allowed(Kit::Open) {
        return -EACCES;
    }
    let path = match what.strip_prefix("file://") {
        Some(p) => unescape(p.find('/').map(|i| &p[i..]).unwrap_or(p)),
        None if what.starts_with('/') => String::from(what),
        None => {
            if what.starts_with("https://") || what.starts_with("http://") {
                ask(Ask::Open(String::from(what)));
                return 0;
            }
            return -EINVAL;
        }
    };
    let Ok(real) = resolve(&proc().links, &normalize("/", &path), true) else { return -ELOOP };
    let h = host_path(&real);
    if !fs::exists(&h) {
        return -ENOENT;
    }
    // What an open file still holds must be there for whoever opens it.
    for fd in proc().fds.iter().flatten() {
        if let Ok(mut b) = fd.try_borrow_mut() {
            if let Handle::File(f) = &mut *b {
                if f.dirty && f.hpath == h {
                    let _ = f.data.save(&f.hpath);
                    f.dirty = false;
                }
            }
        }
    }
    orbyt_kernel::serial_println!("[SOLI] {} abre {}", who(), h);
    ask(Ask::Open(h));
    0
}

/// `%20` and the like.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| core::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

// ───────────── /dev/orbyt ─────────────

pub(crate) const DEVICE: &str = "/dev/orbyt";

/// An open `/dev/orbyt`. An order is one line; after `copy` everything until it is closed.
#[derive(Default)]
pub(crate) struct KitFd {
    line: Vec<u8>,
    copy: Option<Vec<u8>>,
    read: Option<(Vec<u8>, usize)>,
}

impl KitFd {
    pub(crate) fn write(&mut self, b: &[u8]) -> i64 {
        for &c in b {
            if let Some(t) = &mut self.copy {
                if t.len() < 4 << 20 {
                    t.push(c);
                }
            } else if c != b'\n' {
                if self.line.len() < 16384 {
                    self.line.push(c);
                }
            } else {
                let l = String::from_utf8_lossy(&core::mem::take(&mut self.line)).to_string();
                let mut w = l.split('\t');
                let (order, a, b, app) = (w.next().unwrap_or(""), w.next(), w.next(), w.next().filter(|a| !a.is_empty()));
                let r = match (order, a, b) {
                    ("open", Some(p), _) => open(p),
                    ("notify", Some(t), b) => {
                        notify(app.unwrap_or("Linux"), t, b.unwrap_or(""));
                        0
                    }
                    ("copy", ..) => {
                        self.copy = Some(Vec::new());
                        0
                    }
                    _ => -EINVAL,
                };
                if r < 0 {
                    return r;
                }
            }
        }
        b.len() as i64
    }

    pub(crate) fn read(&mut self, out: &mut [u8]) -> i64 {
        let (t, at) = self.read.get_or_insert_with(|| (clipboard().into_bytes(), 0));
        let n = (t.len() - *at).min(out.len());
        out[..n].copy_from_slice(&t[*at..*at + n]);
        *at += n;
        n as i64
    }
}

impl Drop for KitFd {
    fn drop(&mut self) {
        if let Some(t) = self.copy.take() {
            let t = String::from_utf8_lossy(&t).to_string();
            // Everybody else has to hear of it: no program owns it.
            CLIP_GEN.fetch_add(1, Ordering::AcqRel);
            copied(t);
        }
    }
}

// ───────────── Before a session ─────────────

const XDG_OPEN: &str = "#!/bin/sh
# OrbytOS (Soli): opens a file, folder or address with its OrbytOS app.
[ -n \"$1\" ] || { echo 'uso: xdg-open archivo|direccion' >&2; exit 1; }
case \"$1\" in
  *://*|/*) t=$1 ;;
  *) t=$PWD/$1 ;;
esac
printf 'open\\t%s\\n' \"$t\" > /dev/orbyt
";

const NOTIFY_SEND: &str = "#!/bin/sh
# OrbytOS (Soli): a notification in OrbytOS's Notification Center.
while :; do
  case \"$1\" in
    -a) app=$2; shift 2 ;;
    -u|-t|-i|-c|-h|-n|-r) shift 2 ;;
    -*) shift ;;
    *) break ;;
  esac
done
printf 'notify\\t%s\\t%s\\t%s\\n' \"$1\" \"$2\" \"$app\" > /dev/orbyt
";

const ORBYT: &str = "#!/bin/sh
# OrbytOS's Kits for scripts (Soli).
case \"$1\" in
  open) exec /usr/local/bin/xdg-open \"$2\" ;;
  notify) printf 'notify\\t%s\\t%s\\n' \"$2\" \"$3\" > /dev/orbyt ;;
  copy) shift; { echo copy; if [ $# -gt 0 ]; then printf %s \"$*\"; else cat; fi; } > /dev/orbyt ;;
  paste) cat /dev/orbyt ;;
  *) echo 'uso: orbyt open ARCHIVO | notify TITULO [TEXTO] | copy [TEXTO] | paste' >&2; exit 1 ;;
esac
";

/// Folders every home has: here they are the user's.
const FOLDERS: [(&str, &str); 6] =
    [("Desktop", "DESKTOP"), ("Documents", "DOCUMENTS"), ("Downloads", "DOWNLOAD"), ("Music", "MUSIC"), ("Pictures", "PICTURES"), ("Videos", "VIDEOS")];

/// Before a session: the commands above, and the user's folders in the programs' home.
pub(crate) fn prepare() {
    for d in ["/usr", "/usr/local", "/usr/local/bin", "/root", "/root/.config"] {
        let _ = fs::mkdir(&host_path(d));
    }
    let keep = |lp: &str, text: &str| {
        let h = host_path(lp);
        if fs::read_shared(&h).map_or(true, |b| b.as_slice() != text.as_bytes()) {
            let _ = fs::write_file(&h, text.as_bytes());
        }
    };
    keep("/usr/local/bin/xdg-open", XDG_OPEN);
    keep("/usr/local/bin/notify-send", NOTIFY_SEND);
    keep("/usr/local/bin/orbyt", ORBYT);
    let home = fs::home_dir();
    let _ = fs::mkdir(&format!("{}/Downloads", home));
    let mut links = load_links();
    let (mut dirs, mut changed) = (String::new(), false);
    for (name, key) in FOLDERS {
        let real = format!("{}/{}", home, name);
        if !fs::is_dir(&real) {
            continue;
        }
        dirs.push_str(&format!("XDG_{}_DIR=\"{}\"\n", key, real));
        let lp = format!("/root/{}", name);
        if links.get(&lp) == Some(&real) {
            continue;
        }
        // Chromium kept downloads here before: they go to the user's folder.
        let old = host_path(&lp);
        if fs::is_dir(&old) {
            if !move_all(&old, &real) {
                continue; // nothing is lost: the folder stays as it was
            }
            let _ = fs::remove(&old);
        }
        links.insert(lp, real);
        changed = true;
    }
    keep("/root/.config/user-dirs.dirs", &dirs);
    if changed {
        save_links(&links);
    }
}

/// Moves what is in `from` to `to`, with another name where one is taken. False: something stayed.
fn move_all(from: &str, to: &str) -> bool {
    let mut all = true;
    for e in fs::list_dir(from).unwrap_or_default() {
        let mut dst = format!("{}/{}", to, e.name);
        let mut n = 2;
        while fs::exists(&dst) {
            dst = match e.name.rfind('.').filter(|&i| i > 0) {
                Some(i) => format!("{}/{} ({}){}", to, &e.name[..i], n, &e.name[i..]),
                None => format!("{}/{} ({})", to, e.name, n),
            };
            n += 1;
        }
        let ok = fs::rename(&format!("{}/{}", from, e.name), &dst).is_ok();
        orbyt_kernel::serial_println!("[SOLI] descarga recuperada: {} {}", dst, if ok { "" } else { "(no se pudo mover)" });
        all &= ok;
    }
    persist::mark_dirty();
    all
}

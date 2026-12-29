//! Windows programs installed with WSoli: the shortcuts their installers leave in the Start menu
//! and on the desktop, with their own icons, for the Launchpad and Spotlight.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_gfx::icons::{draw_app_icon_24, draw_app_icon_64, AppIconKind};
use orbyt_gfx::image::DecodedImage;
use orbyt_gfx::Canvas;
use orbyt_kernel::fs;
use orbyt_kernel::memory::SpinLock;
use wsoli::{find_file, le16, le32, read_shortcut, Shortcut, DRIVE};

pub struct WinApp {
    pub name: String,
    /// Its shortcut, in OrbytOS's files.
    pub path: String,
    icon: Option<DecodedImage>,
}

static LIST: SpinLock<Option<Arc<Vec<WinApp>>>> = SpinLock::new(None);

const PLACES: [&str; 4] = [
    "/ProgramData/Microsoft/Windows/Start Menu",
    "/users/root/AppData/Roaming/Microsoft/Windows/Start Menu",
    "/users/Public/Desktop",
    "/users/root/Desktop",
];
/// What installers add besides the program.
const EXTRAS: [&str; 17] = [
    "uninstall", "desinstal", "website", "web site", "sitio web", "readme", "read me", "release notes", "documentation", "manual", "user guide", "getting started", "- reset ",
    "license", "licencia", "changelog", "what's new",
];

/// The programs there were the last time that [`tick`] looked.
pub fn list() -> Arc<Vec<WinApp>> {
    LIST.lock().clone().unwrap_or_default()
}

/// Called all the time by the desktop: keeps the list up to date while something of Windows runs.
pub fn tick(now: u64) {
    static LOOK: AtomicU64 = AtomicU64::new(9_000);
    static BUSY: AtomicBool = AtomicBool::new(false);
    static ONCE: AtomicBool = AtomicBool::new(false);
    if now < LOOK.load(Ordering::Relaxed) {
        return;
    }
    LOOK.store(now + 3_000, Ordering::Relaxed);
    if (ONCE.load(Ordering::Relaxed) && !wsoli::running()) || BUSY.swap(true, Ordering::Relaxed) {
        return;
    }
    // It reads the programs' files, which may be large.
    let started = orbyt_kernel::thread::spawn("sys:programas", || {
        refresh();
        ONCE.store(true, Ordering::Relaxed);
        BUSY.store(false, Ordering::Relaxed);
    });
    if started.is_err() {
        BUSY.store(false, Ordering::Relaxed);
    }
}

/// Looks for programs installed or removed since the last time.
fn refresh() {
    let mut paths: Vec<(String, String)> = Vec::new();
    if wsoli::enabled() && wsoli::prepared() {
        for p in PLACES {
            shortcuts(&soli::host_path(&format!("{}{}", DRIVE, p)), 0, &mut paths);
        }
    }
    paths.sort_by_key(|p| p.0.to_lowercase());
    paths.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
    let old = list();
    if old.len() == paths.len() && old.iter().zip(&paths).all(|(o, p)| o.path == p.1) {
        return;
    }
    let new = paths.into_iter().map(|(name, path)| WinApp { icon: icon_of(&path), name, path }).collect();
    *LIST.lock() = Some(Arc::new(new));
}

fn shortcuts(dir: &str, depth: u32, out: &mut Vec<(String, String)>) {
    for e in fs::list_dir(dir).unwrap_or_default() {
        let path = format!("{}/{}", dir, e.name);
        if e.is_dir {
            if depth < 4 {
                shortcuts(&path, depth + 1, out);
            }
        } else if let Some(name) = strip_end(&e.name, ".lnk") {
            let l = name.to_lowercase();
            if !EXTRAS.iter().any(|x| l.contains(x)) && out.len() < 200 {
                out.push((name.to_string(), path));
            }
        }
    }
}

fn strip_end<'a>(s: &'a str, end: &str) -> Option<&'a str> {
    let at = s.len().checked_sub(end.len())?;
    (s.is_char_boundary(at) && s[at..].eq_ignore_ascii_case(end)).then(|| &s[..at])
}

fn icon_of(shortcut: &str) -> Option<DecodedImage> {
    let Shortcut { target, icon, .. } = read_shortcut(&fs::read_file(shortcut).ok()?)?;
    [icon, target].iter().filter_map(|w| find_file(w)).find_map(|f| icon_in_file(&fs::read_file(&f).ok()?))
}

/// The icon inside a program or an `.ico` file.
pub fn icon_in_file(d: &[u8]) -> Option<DecodedImage> {
    if d.starts_with(&[0, 0, 1, 0]) {
        let best = best_icon(d, 16)?;
        let (size, at) = (le32(d, best + 8)?, le32(d, best + 12)?);
        return picture(d.get(at..at + size)?);
    }
    let pe = Resources::new(d)?;
    let group = pe.find(14, None)?;
    let best = best_icon(group, 14)?;
    picture(pe.find(3, Some(le16(group, best + 12)?))?)
}

/// Where the best picture of an icon is described: the smallest of those with 64 points or
/// more, else the largest; with the most colours.
fn best_icon(d: &[u8], step: usize) -> Option<usize> {
    let of = |i: usize| -> Option<(usize, i32)> {
        let at = 6 + i * step;
        let w = match *d.get(at)? {
            0 => 256,
            w => w as i32,
        };
        let size = if w >= 64 { 1000 - w } else { w };
        Some((at, size * 64 + le16(d, at + 6)?.min(32) as i32))
    };
    (0..le16(d, 4)?.min(64)).filter_map(of).max_by_key(|x| x.1).map(|x| x.0)
}

/// The pictures inside a program.
struct Resources<'a> {
    d: &'a [u8],
    /// Where they start, and what turns their addresses into places of the file.
    root: usize,
    shift: i64,
}

impl<'a> Resources<'a> {
    fn new(d: &'a [u8]) -> Option<Resources<'a>> {
        if !d.starts_with(b"MZ") {
            return None;
        }
        let pe = le32(d, 0x3C)?;
        if d.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let opt = pe + 24;
        let dirs = opt + if le16(d, opt)? == 0x20B { 112 } else { 96 };
        let rva = le32(d, dirs + 16)?;
        let first = opt + le16(d, pe + 20)?;
        let s = (0..le16(d, pe + 6)?).map(|i| first + i * 40).find(|&s| {
            let size = le32(d, s + 8).unwrap_or(0).max(le32(d, s + 16).unwrap_or(0));
            le32(d, s + 12).is_some_and(|at| rva >= at && rva - at < size)
        })?;
        let shift = le32(d, s + 20)? as i64 - le32(d, s + 12)? as i64;
        Some(Resources { d, root: usize::try_from(rva as i64 + shift).ok()?, shift })
    }

    /// An entry of one of its lists: the one with this number, or the first.
    fn entry(&self, list: usize, id: Option<usize>) -> Option<usize> {
        let n = le16(self.d, list + 12)? + le16(self.d, list + 14)?;
        let at = (0..n.min(4096)).map(|i| list + 16 + i * 8).find(|&e| id.is_none() || le32(self.d, e) == id)?;
        le32(self.d, at + 4)
    }

    fn find(&self, kind: usize, id: Option<usize>) -> Option<&'a [u8]> {
        let inside = |v: usize| (v >> 31 == 1).then_some(self.root + (v & 0x7FFF_FFFF));
        let names = inside(self.entry(self.root, Some(kind))?)?;
        let langs = inside(self.entry(names, id)?)?;
        let leaf = self.root + self.entry(langs, None)?;
        let at = usize::try_from(le32(self.d, leaf)? as i64 + self.shift).ok()?;
        self.d.get(at..at + le32(self.d, leaf + 4)?)
    }
}

/// A picture of an icon: a PNG, or a Windows bitmap with its mask below.
fn picture(d: &[u8]) -> Option<DecodedImage> {
    if d.starts_with(&[0x89, b'P', b'N', b'G']) {
        return orbyt_gfx::image::decode_image(d).ok();
    }
    let (head, w, h, bits) = (le32(d, 0)?, le32(d, 4)?, le32(d, 8)? / 2, le16(d, 14)?);
    if !(1..=256).contains(&w) || !(1..=256).contains(&h) || !matches!(bits, 1 | 4 | 8 | 24 | 32) || le32(d, 16)? != 0 {
        return None;
    }
    let colours = match le32(d, 32)? {
        _ if bits > 8 => 0,
        0 => 1 << bits,
        n => n.min(256),
    };
    let table = d.get(head..)?;
    let row = (w * bits).div_ceil(32) * 4;
    let pixels = table.get(colours * 4..)?;
    let mask = pixels.get(row * h..)?;
    let mask_row = w.div_ceil(32) * 4;
    let hidden = |x: usize, y: usize| mask.get(y * mask_row + x / 8).is_some_and(|b| b >> (7 - x % 8) & 1 == 1);
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in (0..h).rev() {
        let line = pixels.get(y * row..(y + 1) * row)?;
        for x in 0..w {
            let c = match bits {
                24 | 32 => line.get(x * bits / 8..)?,
                _ => {
                    let i = (line[x * bits / 8] as usize >> (8 - bits - x * bits % 8)) & ((1 << bits) - 1);
                    table.get(i * 4..i * 4 + 4)?
                }
            };
            let a = if bits == 32 {
                c[3]
            } else if hidden(x, y) {
                0
            } else {
                255
            };
            rgba.extend_from_slice(&[c[2], c[1], c[0], a]);
        }
    }
    // Old ones have 32 bits and leave the transparency to the mask.
    if rgba.chunks_exact(4).all(|p| p[3] == 0) {
        for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
            p[3] = if hidden(i % w, h - 1 - i / w) { 0 } else { 255 };
        }
    }
    Some(DecodedImage { width: w as u32, height: h as u32, rgba })
}

/// The icon of a program in a square of `size` points; without one, WSoli's.
pub fn draw_icon(canvas: &mut Canvas, app: &WinApp, x: i32, y: i32, size: i32) {
    match &app.icon {
        Some(i) => canvas.blit_rgba_smooth(x, y, size, size, i.width as i32, i.height as i32, &i.rgba, 255),
        None if size >= 64 => draw_app_icon_64(canvas, x, y, AppIconKind::TranslateKit),
        None => draw_app_icon_24(canvas, x, y, AppIconKind::TranslateKit),
    }
}

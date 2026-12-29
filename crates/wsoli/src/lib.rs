//! WSoli — Soli for Windows. Runs Windows programs (`.exe`, `.msi`, `.bat`) on OrbytOS.
//!
//! It is a module of its own, like Soli: the kernel knows nothing about it. Windows'
//! functions come from Wine (installed with apt from Alpine Linux), which runs natively on
//! Soli; every Windows process gets an address space of its own (`RunRequest::own_memory`)
//! and its windows are windows of the desktop. It is turned on and off apart from Soli.

#![no_std]

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use orbyt_kernel::{fs, persist};
use soli::apt::{Extra, ExtraFile};

/// What apt installs: Wine, a shell for the starter, fonts Windows programs expect, and what
/// Wine makes Windows' secure connections (HTTPS) with. The rest is for 3D: Mesa draws OpenGL
/// and Vulkan with the processor, and Wine turns Direct3D 1 to 12 into them.
pub const PACKAGES: [&str; 11] = [
    "busybox",
    "font-liberation",
    "wine",
    "gnutls",
    "ca-certificates-bundle",
    GRAPHICS,
    "mesa-egl",
    "mesa-gl",
    "mesa-gles",
    "vulkan-loader",
    "mesa-vulkan-swrast",
];
/// The first of them, without which nothing opens.
const NEEDED: usize = 3;
/// What .NET programs need. The old .NET Framework (1 to 4.8) is played by Wine Mono, the
/// very version this Wine looks for; .NET 5 and later is Microsoft's own runtime, whose
/// newest version also runs programs made for the ones before it (DOTNET_ROLL_FORWARD).
pub const MONO: &str = "wine-mono";
/// The package that tells whether there is 3D (all of it: [`parts`]).
pub const GRAPHICS: &str = "mesa-dri-gallium";
/// Web pages inside programs (Windows' MSHTML): Wine's edition of Firefox's engine, the very
/// version this Wine looks for.
pub const WEB: &str = "wine-gecko";
pub const NET64: &str = "windows-dotnet";
pub const NET32: &str = "windows-dotnet-x86";
const NET_DIR: &str = "/usr/share/wine/dotnet";
const MS: &str = "microsoft.com";
static EXTRAS: [Extra; 4] = [
    Extra {
        name: MONO,
        version: "10.4.1",
        desc: ".NET Framework para programas de Windows (Wine Mono)",
        source: "winehq.org",
        deps: &["busybox", "wine", "gnutls", "ca-certificates-bundle"],
        files: &[ExtraFile {
            // Its TLS and ours do not understand each other; the hash below vouches for the file.
            url: "http://dl.winehq.org/wine/wine-mono/10.4.1/wine-mono-10.4.1-x86.tar.xz",
            size: 39_590_692,
            sha512: "9274a1f167e76535c521ba47335fd596ba6413d4e8e9301502eea4f2646f077e172efb326278147700ebcb2d0d351a568ab142221793821ee3174bcb68e77099",
        }],
        isize: 227 << 20,
        dir: "/usr/share/wine/mono",
        unpack: "busybox tar xJf \"$1\"",
    },
    Extra {
        name: WEB,
        version: "2.47.4",
        desc: "Páginas web dentro de programas de Windows (Wine Gecko)",
        source: "winehq.org",
        deps: &["busybox", "wine", "gnutls", "ca-certificates-bundle"],
        files: &[
            ExtraFile {
                url: "http://dl.winehq.org/wine/wine-gecko/2.47.4/wine-gecko-2.47.4-x86_64.tar.xz",
                size: 41_935_496,
                sha512: "1defbbc1fb5029bf43872a4e1c49995b61e0f106b1fcc4c99159bf4788226981b9ba8a25a2296d3a9312dbfa7e27b469ca27c0867afb218990d45f68705dbfbe",
            },
            ExtraFile {
                url: "http://dl.winehq.org/wine/wine-gecko/2.47.4/wine-gecko-2.47.4-x86.tar.xz",
                size: 43_025_064,
                sha512: "1279456eca4439e9adc3c97678fabeca42cc89f683246805ca14f85fc104bf4ba970fb6490f4ebd0938fc8e0a0ca372b000fdd5165f900070eeee30a1aeec117",
            },
        ],
        isize: 208 << 20,
        dir: "/usr/share/wine/gecko",
        unpack: "busybox tar xJf \"$1\" && busybox tar xJf \"$2\"",
    },
    Extra {
        name: NET64,
        version: "10.0.16",
        desc: ".NET 10 de Microsoft para programas de Windows de 64 bits",
        source: MS,
        deps: &["busybox", "wine", "gnutls", "ca-certificates-bundle"],
        files: &[
            ExtraFile {
                url: "https://builds.dotnet.microsoft.com/dotnet/Runtime/10.0.16/dotnet-runtime-10.0.16-win-x64.zip",
                size: 36_983_775,
                sha512: "49d59abed15d08c1369a9b8b4441dc472ef95a915d38c0c1090d0b2d6b5fa9e430cf4e6a410629afeab54dac4b3b0d102ebcdc07ae3930f5954dcf8fe0c30858",
            },
            ExtraFile {
                url: "https://builds.dotnet.microsoft.com/dotnet/WindowsDesktop/10.0.16/windowsdesktop-runtime-10.0.16-win-x64.zip",
                size: 39_173_088,
                sha512: "081637c3a6da892d79d44b7590bbfb5d773788999b91b56dc3a944bc292f5c52a158861b3d71f685037702604aec89e48b2d938407d44b582eb80513de361a76",
            },
        ],
        isize: 175 << 20,
        dir: "/usr/share/wine/dotnet/x64",
        unpack: "busybox unzip -oq \"$1\" && busybox unzip -oq \"$2\"",
    },
    Extra {
        name: NET32,
        version: "10.0.16",
        desc: ".NET 10 de Microsoft para programas de Windows de 32 bits",
        source: MS,
        deps: &["busybox", "wine", "gnutls", "ca-certificates-bundle"],
        files: &[
            ExtraFile {
                url: "https://builds.dotnet.microsoft.com/dotnet/Runtime/10.0.16/dotnet-runtime-10.0.16-win-x86.zip",
                size: 33_980_506,
                sha512: "6d3b64c0d059c54f6515fe70fed11c2304f7e2c2492e81d5f9120b1352db27c18bf9eb5512f2cf8ea190258285f7d5bf80de27db80a87f27b58c6d9125e3594a",
            },
            ExtraFile {
                url: "https://builds.dotnet.microsoft.com/dotnet/WindowsDesktop/10.0.16/windowsdesktop-runtime-10.0.16-win-x86.zip",
                size: 36_709_144,
                sha512: "5078e7aa24c99e8d4f22e7ffc0c5d17aa161d2412b2e0fb50ce0154389898a211d05d977561dc851ca3d74abe2a711022aad154a4779b79ee3a53f3cac4cff59",
            },
        ],
        isize: 165 << 20,
        dir: "/usr/share/wine/dotnet/x86",
        unpack: "busybox unzip -oq \"$1\" && busybox unzip -oq \"$2\"",
    },
];

/// The program Soli's session shows while Windows programs run.
const STARTER: &str = "/usr/lib/wsoli/iniciar";
/// Where programs to open are left for the starter.
const JOBS: &str = "/run/wsoli";
/// Windows' `C:`, for Linux programs.
pub const DRIVE: &str = "/root/.wine/drive_c";
/// Exists once Windows' folders and registry were made.
const READY: &str = "/root/.wine/.wsoli";
/// Windows' registry on disk. Wine writes it a while after a change: only what is here
/// survives turning the computer off.
const REGISTRY: &str = "/root/.wine/system.reg /root/.wine/user.reg";

// ───────────────────────── On / off ─────────────────────────

fn flag() -> String {
    format!("{}/wsoli", soli::state_dir())
}

/// Whether the user turned WSoli on.
pub fn enabled() -> bool {
    fs::exists(&flag())
}

/// Registers WSoli's state. Call once the user's files are loaded, before or after Soli's.
pub fn init() {
    soli::apt::set_extras(&EXTRAS);
    soli::set_companion(enabled());
    if enabled() {
        orbyt_kernel::serial_println!("[WSOLI] Soli for Windows activa");
    }
}

/// Turns WSoli on or off (remembered across reboots). Off, no Windows program opens; Soli
/// stays as it is.
pub fn set_enabled(on: bool) {
    let _ = fs::mkdir(&soli::root());
    let _ = fs::mkdir(&soli::state_dir());
    if on {
        let _ = fs::write_file(&flag(), b"WSoli activada\n");
    } else {
        if running() {
            soli::end_windows();
        }
        let _ = fs::remove(&flag());
    }
    persist::mark_dirty();
    init();
}

/// Wine is installed.
pub fn installed() -> bool {
    let i = soli::apt::installed();
    PACKAGES[..NEEDED].iter().all(|p| i.contains_key(*p))
}

/// Windows' folders and registry are ready, and made by the Wine there is now. (Wine would see
/// by itself that it is newer from the dates of its files, which Soli does not keep; with parts
/// of two versions, 32-bit programs do not even open.)
pub fn prepared() -> bool {
    fs::read_to_string(&soli::host_path(READY)).is_ok_and(|v| v.trim() == wine_version())
}

fn wine_version() -> String {
    soli::apt::installed().get("wine").cloned().unwrap_or_default()
}

/// Windows programs (or their preparation) are running now.
pub fn running() -> bool {
    soli::is_running(STARTER)
}

// ───────────────────────── Programs ─────────────────────────

pub fn is_windows_filename(name: &str) -> bool {
    let n = name.trim().to_ascii_lowercase();
    [".exe", ".msi", ".bat", ".cmd", ".lnk"].iter().any(|e| n.ends_with(e))
}

/// What a program is, from its headers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Program {
    pub bits: u8,
    /// It has windows (else it writes in a console).
    pub windows: bool,
    /// Made with the .NET Framework: Wine Mono runs it.
    pub dotnet: bool,
}

/// Reads an `.exe`'s headers. The error says why it can't run here.
pub fn inspect(b: &[u8]) -> Result<Program, String> {
    let r16 = |o: usize| b.get(o..o + 2).map(|v| u16::from_le_bytes([v[0], v[1]]));
    let r32 = |o: usize| b.get(o..o + 4).map(|v| u32::from_le_bytes([v[0], v[1], v[2], v[3]]));
    let bad = || String::from("El archivo está dañado o no es un programa de Windows.");
    if b.get(..2) != Some(b"MZ") {
        return Err(bad());
    }
    let pe = r32(0x3C).ok_or_else(bad)? as usize;
    if b.get(pe..pe + 4) != Some(b"PE\0\0") {
        return Err(String::from("Es un programa de MS-DOS o de Windows de 16 bits: WSoli abre los de 32 y 64 bits."));
    }
    let bits = match r16(pe + 4).ok_or_else(bad)? {
        0x8664 => 64,
        0x014C => 32,
        0xAA64 | 0x01C4 => return Err(String::from("Es un programa para procesadores ARM y este PC es x86-64.")),
        _ => return Err(String::from("Es un programa para otro tipo de procesador.")),
    };
    if r16(pe + 22).ok_or_else(bad)? & 0x2000 != 0 {
        return Err(String::from("Es una biblioteca (DLL), no un programa que se pueda abrir."));
    }
    let opt = pe + 24;
    let plus = r16(opt).ok_or_else(bad)? == 0x20B;
    let windows = match r16(opt + 68).ok_or_else(bad)? {
        1 => return Err(String::from("Es un controlador del núcleo de Windows: no puede funcionar fuera de Windows.")),
        3 => false,
        10..=13 => return Err(String::from("Es un programa de arranque (EFI), no una aplicación de Windows.")),
        _ => true,
    };
    let dirs = opt + if plus { 112 } else { 96 };
    let dotnet = r32(dirs - 4).unwrap_or(0) > 14 && r32(dirs + 14 * 8).unwrap_or(0) != 0;
    Ok(Program { bits, windows, dotnet })
}

/// The .NET package an `.exe` needs, if any. `path` is the program's, `b` its content.
pub fn dotnet_package(path: &str, b: &[u8], p: &Program) -> Option<&'static str> {
    if p.dotnet {
        return Some(MONO);
    }
    // .NET 5 and later: a small native starter whose settings are next to it, or inside it
    // when everything was joined in one file. "includedFrameworks" = it brings its own .NET.
    let beside = path.get(..path.len().saturating_sub(4)).map(|s| format!("{}.runtimeconfig.json", s));
    let config = match beside.and_then(|c| fs::read_file(&c).ok()) {
        Some(c) => c,
        None => bundled_config(b)?.to_vec(),
    };
    let text = String::from_utf8_lossy(&config);
    if text.contains("\"includedFrameworks\"") || !text.contains("\"framework") {
        return None;
    }
    Some(if p.bits == 64 { NET64 } else { NET32 })
}

/// The `runtimeconfig.json` inside a one-file .NET program.
fn bundled_config(b: &[u8]) -> Option<&[u8]> {
    // SHA-256 of ".net core bundle"; the 8 bytes before it say where the bundle's header is.
    const MARK: [u8; 32] = [
        0x8b, 0x12, 0x02, 0xb9, 0x6a, 0x61, 0x20, 0x38, 0x72, 0x7b, 0x93, 0x02, 0x14, 0xd7, 0xa0, 0x32, 0x13, 0xf5, 0xb9, 0xe6, 0xef,
        0xae, 0x33, 0x18, 0xee, 0x3b, 0x2d, 0xce, 0x24, 0xb3, 0x6a, 0xae,
    ];
    let num = |o: usize| b.get(o..o.checked_add(8)?).map(|v| u64::from_le_bytes(v.try_into().unwrap()) as usize);
    let at = b.windows(32).position(|w| w[0] == MARK[0] && w == MARK)?;
    let h = num(at.checked_sub(8)?).filter(|&h| h != 0)?;
    // Major and minor version, number of files, identifier (its length first), then where
    // deps.json and runtimeconfig.json are: offset and size of each.
    let id = *b.get(h.checked_add(12)?)? as usize;
    let t = h + 13 + id;
    let (off, len) = (num(t + 16)?, num(t + 24)?);
    b.get(off..off.checked_add(len)?)
}

/// A name for people of what `package` is.
pub fn net_label(package: &str) -> &'static str {
    match package {
        MONO => ".NET Framework",
        NET32 => ".NET 5 a 10 (32 bits)",
        GRAPHICS => "Gráficos 3D",
        WEB => "Páginas web",
        _ => ".NET 5 a 10",
    }
}

/// What to install for `package`, one of those [`net_label`] names.
pub fn parts(package: &str) -> Vec<String> {
    match package {
        GRAPHICS => PACKAGES[NEEDED + 2..].iter().map(|p| p.to_string()).collect(),
        _ => Vec::from([package.to_string()]),
    }
}

/// `package` (one of those [`net_label`] names) is installed.
pub fn net_installed(package: &str) -> bool {
    soli::apt::installed().contains_key(package)
}

/// Why a program was not opened.
pub enum Refused {
    /// WSoli is off.
    Off,
    /// Wine is not installed yet.
    NotInstalled,
    /// It is made with .NET and this package is missing.
    NeedsNet(&'static str),
    Other(String),
}

static NEXT: AtomicU32 = AtomicU32::new(1);
/// A preparation was started in this session of OrbytOS (it is not repeated by itself).
static PREPARING: AtomicBool = AtomicBool::new(false);

/// `'…'` for the shell.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

pub fn le16(b: &[u8], o: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(o..o.checked_add(2)?)?.try_into().ok()?) as usize)
}

pub fn le32(b: &[u8], o: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?) as usize)
}

pub fn utf16(b: &[u8]) -> String {
    let w: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    String::from_utf16_lossy(&w)
}

/// What a shortcut opens, with which arguments, and where its icon is, as Windows names them.
pub struct Shortcut {
    pub target: String,
    pub args: String,
    /// The folder it starts in; empty, the program's.
    pub folder: String,
    pub icon: String,
    /// Installed by Windows Installer, which must be asked where the program is.
    pub advertised: bool,
}

/// Reads a `.lnk`.
pub fn read_shortcut(d: &[u8]) -> Option<Shortcut> {
    if le32(d, 0)? != 0x4C {
        return None;
    }
    let flags = le32(d, 0x14)?;
    let mut at = 0x4C;
    if flags & 1 != 0 {
        at += 2 + le16(d, at)?;
    }
    let mut target = String::new();
    if flags & 2 != 0 {
        let info = d.get(at..at + le32(d, at)?)?;
        if le32(info, 8)? & 1 != 0 {
            // One letter, one byte, as in western Windows.
            target = info.get(le32(info, 16)?..)?.iter().take_while(|&&c| c != 0).map(|&c| c as char).collect();
            if le32(info, 4)? >= 0x24 {
                target = utf16(info.get(le32(info, 28)?..)?);
            }
        }
        at += info.len();
    }
    // Description, relative path, folder, arguments and icon.
    let (mut args, mut folder, mut icon) = (String::new(), String::new(), String::new());
    for bit in 2..7 {
        if flags & 1 << bit == 0 {
            continue;
        }
        let size = if flags & 0x80 != 0 { 2 } else { 1 };
        let n = le16(d, at)? * size;
        let s = d.get(at + 2..at + 2 + n)?;
        let s = if size == 2 { utf16(s) } else { s.iter().map(|&c| c as char).collect() };
        match bit {
            4 => folder = s,
            5 => args = s,
            6 => icon = s,
            _ => {}
        }
        at += 2 + n;
    }
    Some(Shortcut { target, args, folder, icon, advertised: flags & 0x1000 != 0 })
}

/// `C:\Program Files\x.exe` in OrbytOS's files, whatever its capitals.
pub fn find_file(windows: &str) -> Option<String> {
    let rest = windows.trim_matches('"').strip_prefix(['C', 'c'])?.strip_prefix(':')?;
    let mut path = soli::host_path(DRIVE);
    for part in rest.split(['\\', '/']).filter(|p| !p.is_empty()) {
        let e = fs::list_dir(&path).ok()?.into_iter().find(|e| e.name.eq_ignore_ascii_case(part))?;
        path = format!("{}/{}", path, e.name);
    }
    Some(path)
}

/// Programs made with Chromium (Electron: VS Code, Discord, Slack, Teams…; CEF: launchers and
/// stores) draw their window from another process, and Wine shows nothing of what one process
/// draws in the window of another: it stays white. This makes them draw from the window's own.
const ONE_DRAWER: &str = "--in-process-gpu";

/// OBS starts with Direct3D 11 asking for things that Wine has not, and falls. It has another
/// engine, OpenGL, that works: chooses it in its settings (version 31 moved them to `user.ini`).
fn prepare_obs() {
    let dir = soli::host_path(&format!("{}/users/root/AppData/Roaming/obs-studio", DRIVE));
    for name in ["global.ini", "user.ini"] {
        let path = format!("{}/{}", dir, name);
        let old = fs::read_to_string(&path).unwrap_or_default();
        if old.lines().any(|l| l.trim_end() == "Renderer=OpenGL") {
            continue;
        }
        let mut new = String::new();
        let mut put = false;
        for l in old.lines().filter(|l| !l.starts_with("Renderer=")) {
            new.push_str(l.trim_end());
            new.push_str("\r\n");
            if l.trim_end() == "[Video]" {
                new.push_str("Renderer=OpenGL\r\n");
                put = true;
            }
        }
        if !put {
            new.push_str("[Video]\r\nRenderer=OpenGL\r\n");
        }
        let _ = fs::mkdir(&dir);
        let _ = fs::write_file(&path, new.as_bytes());
    }
}

/// Whether the program in this folder is one of those. Some keep Chromium's files in a folder
/// with the version's name (`app-1.0.9`, `f220831ea2`).
fn draws_apart(dir: &str) -> bool {
    let has = |d: &str| {
        let l = fs::list_dir(d).unwrap_or_default();
        let is = |n: &str| l.iter().any(|e| !e.is_dir && e.name.eq_ignore_ascii_case(n));
        is("libcef.dll") || is("icudtl.dat") && (is("resources.pak") || is("chrome_100_percent.pak"))
    };
    let version = |n: &str| {
        let n = n.strip_prefix("app-").unwrap_or(n);
        n.len() >= 5 && n.bytes().any(|c| c.is_ascii_digit()) && n.bytes().all(|c| c.is_ascii_hexdigit() || c == b'.')
    };
    has(dir) || fs::list_dir(dir).unwrap_or_default().iter().any(|e| e.is_dir && version(&e.name) && has(&format!("{}/{}", dir, e.name)))
}

/// How to open the program of a shortcut. None: Windows has to open it.
fn from_shortcut(path: &str) -> Option<String> {
    let s = read_shortcut(&fs::read_file(path).ok()?)?;
    let exe = find_file(&s.target)?;
    let dir = &exe[..exe.rfind('/')?];
    if s.advertised || s.args.contains('%') || !exe.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    if exe.to_ascii_lowercase().ends_with("/obs64.exe") {
        prepare_obs();
    }
    // Discord, Slack… go through their updater, which has its own way to pass it on.
    let extra = if !draws_apart(dir) {
        String::new()
    } else if s.args.to_ascii_lowercase().contains("--processstart") { format!("--process-start-args {}", ONE_DRAWER) } else { String::from(ONE_DRAWER) };
    let args: String = split_args(&s.args).iter().map(|a| format!("{} ", quote(a))).collect();
    let start = if s.folder.is_empty() { None } else { find_file(&s.folder) };
    Some(format!("cd {}\nwine {} {}{}", quote(start.as_deref().unwrap_or(dir)), quote(s.target.trim_matches('"')), args, extra))
}

/// A Windows command line in pieces: spaces separate, but for what goes between quotes.
fn split_args(s: &str) -> Vec<String> {
    let (mut out, mut now, mut inside, mut any) = (Vec::new(), String::new(), false, false);
    for c in s.chars() {
        match c {
            '"' => (inside, any) = (!inside, true),
            ' ' | '\t' if !inside => {
                if any || !now.is_empty() {
                    out.push(core::mem::take(&mut now));
                }
                any = false;
            }
            c => now.push(c),
        }
    }
    if any || !now.is_empty() {
        out.push(now);
    }
    out
}

/// Opens a Windows program, installer or batch file of OrbytOS's files (`/Users/…`).
/// Returns a sentence to show.
pub fn open(path: &str) -> Result<String, Refused> {
    if !enabled() {
        return Err(Refused::Off);
    }
    if !installed() {
        return Err(Refused::NotInstalled);
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let dir = path.strip_suffix(name).unwrap_or("/");
    let lower = name.to_ascii_lowercase();
    let mut watch = true;
    let what = if lower.ends_with(".msi") {
        format!("wine msiexec /i {}", quote(&windows_path(path)))
    } else if lower.ends_with(".lnk") {
        // A shortcut, as the ones that installers leave.
        from_shortcut(path).unwrap_or_else(|| {
            watch = false; // `start` does not tell how the program ends
            format!("wine start /wait /unix {}", quote(path))
        })
    } else if lower.ends_with(".exe") {
        let data = fs::read_shared(path).map_err(|e| Refused::Other(e.to_string()))?;
        let p = inspect(&data).map_err(Refused::Other)?;
        if let Some(n) = dotnet_package(path, &data, &p).filter(|n| !net_installed(n)) {
            return Err(Refused::NeedsNet(n));
        }
        if lower.ends_with("obs64.exe") {
            prepare_obs();
        }
        if p.windows {
            format!("wine {}{}", quote(path), if draws_apart(dir.trim_end_matches('/')) { format!(" {}", ONE_DRAWER) } else { String::new() })
        } else {
            // A console of its own that stays to be read.
            watch = false;
            format!("wine wineconsole cmd /k {}", quote(name))
        }
    } else {
        watch = false;
        format!("wine wineconsole cmd /k {}", quote(name))
    };
    let job = format!("cd {} || exit 1\n{}\n", quote(dir), what);
    start_watched(&job, watch.then_some(name)).map_err(Refused::Other)?;
    let first = if prepared() { "" } else { " Es la primera vez: Windows se prepara antes y tarda un poco más." };
    Ok(format!("{} se está abriendo con WSoli.{}", name, first))
}

/// Runs one of Wine's own programs (`notepad`, `winecfg`, `explorer`…).
pub fn open_builtin(name: &str) -> Result<String, Refused> {
    if !enabled() {
        return Err(Refused::Off);
    }
    if !installed() {
        return Err(Refused::NotInstalled);
    }
    start(&format!("cd /root\nwine {}\n", name)).map_err(Refused::Other)?;
    Ok(format!("{} se está abriendo con WSoli.", name))
}

/// Makes Windows' folders and registry, so the first program opens at once.
pub fn prepare() -> Result<(), String> {
    if prepared() || running() || PREPARING.swap(true, Ordering::Relaxed) {
        return Ok(());
    }
    start("")
}

/// Registers in Windows the .NET just installed, so the first program that uses it does not
/// wait. (Every program checks it anyway: see [`net_setup`].)
pub fn prepare_net() -> Result<(), String> {
    if !installed() || running() {
        return Ok(());
    }
    start("")
}

/// `/Users/a/b.msi` as Windows sees it (`Z:` is OrbytOS's tree).
fn windows_path(p: &str) -> String {
    format!("Z:{}", p.replace('/', "\\"))
}

/// What `wine` ran for each job: (number, name, windows made before).
static WATCHED: orbyt_kernel::memory::SpinLock<Vec<(u32, String, u32)>> = orbyt_kernel::memory::SpinLock::new(Vec::new());

/// Windows programs that did not open or closed by themselves since last time:
/// (name, reason, had opened, what Wine said).
pub fn take_failed() -> Vec<(String, String, bool, String)> {
    let mut out = Vec::new();
    WATCHED.lock().retain(|(n, name, before)| {
        let at = |ext: &str| soli::host_path(&format!("{}/{}.{}", JOBS, n, ext));
        let Ok(code) = fs::read_to_string(&at("cod")) else { return true };
        let said = fs::read_to_string(&at("dice")).unwrap_or_default();
        let _ = fs::remove(&at("cod"));
        let _ = fs::remove(&at("dice"));
        let code: u32 = code.trim().parse().unwrap_or(0);
        let opened = soli::wl::MADE.load(Ordering::Relaxed) > *before;
        if let Some(why) = why_failed(code, opened, &said) {
            out.push((name.clone(), why, opened, said.chars().take(4000).collect()));
        }
        false
    });
    out
}

/// Why a program that ended with `code` failed, if it did. Of Windows' own codes only the last
/// byte gets here. With a window shown, only a crash counts: many programs end with a number of
/// their own (an installer that was cancelled).
fn why_failed(code: u32, opened: bool, said: &str) -> Option<String> {
    // "Library X.dll (which is needed by L"C:\\…") not found"
    let missing: Vec<&str> = said
        .lines()
        .filter(|l| l.contains("import_dll") && l.contains("not found"))
        .filter_map(|l| l.split("Library ").nth(1)?.split(' ').next())
        .collect();
    let crash = code == 5 || said.contains("Unhandled exception");
    if crash {
        return Some(String::from("usó memoria que no era suya o algo que WSoli aún no tiene"));
    }
    if opened || code == 0 {
        return None;
    }
    Some(match missing.first() {
        Some(d) => format!("le falta {}", d),
        None if code == 53 => String::from("le falta un archivo .dll"),
        None if code == 123 => String::from("uno de sus archivos .dll es de otro tipo de Windows (32 o 64 bits)"),
        None => format!("terminó sin mostrar ninguna ventana, con el código {}", code),
    })
}

/// Leaves a job for the starter, and starts it if it is not running.
fn start(job: &str) -> Result<(), String> {
    start_watched(job, None)
}

/// `name`: the program, if how it ends is to be known (see [`take_failed`]).
fn start_watched(job: &str, name: Option<&str>) -> Result<(), String> {
    let alive = running();
    if !alive {
        for e in fs::list_dir(&soli::host_path(JOBS)).unwrap_or_default() {
            let _ = fs::remove(&format!("{}/{}", soli::host_path(JOBS), e.name));
        }
    }
    for d in ["/run", JOBS, "/usr", "/usr/lib", "/usr/lib/wsoli"] {
        let _ = fs::mkdir(&soli::host_path(d));
    }
    fs::write_file(&soli::host_path(STARTER), starter().as_bytes()).map_err(|e| e.to_string())?;
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let _ = fs::write_file(&soli::host_path(FONTS_REG), fonts_reg().as_bytes());
    let _ = fs::write_file(&soli::host_path(BAR_REG), bar_reg().as_bytes());
    let _ = fs::write_file(&soli::host_path(NET_SETUP), net_setup().as_bytes());
    if !alive {
        fs::write_file(&soli::host_path(RESOLVER), include_bytes!("../res/libwsoli-res.so")).map_err(|e| e.to_string())?;
    }
    let file = soli::host_path(&format!("{}/{}.job", JOBS, n));
    let text = match name {
        Some(name) => {
            let mut w = WATCHED.lock();
            if w.len() > 40 {
                w.remove(0);
            }
            w.push((n as u32, String::from(name), soli::wl::MADE.load(Ordering::Relaxed)));
            // Wine tells which library a program misses; the starter keeps the file short.
            format!(
                ". {0}\nexport WINEDEBUG=-all,err+module\nexec 2>>{1}/{2}.dice\n{3}c=$?\n[ $c = 0 ] && rm -f {1}/{2}.dice\necho $c > {1}/{2}.cod\n",
                NET_SETUP, JOBS, n, job
            )
        }
        None => format!(". {}\n{}", NET_SETUP, job),
    };
    fs::write_file(&file, text.as_bytes()).map_err(|e| e.to_string())?;
    if alive {
        return Ok(()); // the starter sees it within half a second
    }
    soli::launch(soli::RunRequest {
        program: String::from(STARTER),
        args: Vec::new(),
        env: [
            "WINEPREFIX=/root/.wine",
            "WINEDEBUG=-all",
            // No menus on a Linux desktop, no Bluetooth, no dialogs offering to download .NET and HTML engines.
            "WINEDLLOVERRIDES=winemenubuilder.exe,winebth.sys=d;mscoree,mshtml=",
            "LANG=es_ES.UTF-8",
            // Programs made for .NET 5 to 9 run on the one installed.
            "DOTNET_ROLL_FORWARD=Major",
            "DOTNET_CLI_TELEMETRY_OPTOUT=1",
            // Its code needs no second, writable view of 2 TB (Soli keeps files in memory).
            "DOTNET_EnableWriteXorExecute=0",
            concat!("LD_PRELOAD=", resolver!()),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
        stdin: Vec::new(),
        cwd: String::from("/root"),
        budget_ms: 1 << 40,
        heap_mb: 0,
        own_memory: true,
    })
}

/// Every job begins with this: it tells Windows which fonts and which .NET there are, when
/// it does not know yet.
const NET_SETUP: &str = "/usr/lib/wsoli/net";

/// The name servers, for Wine: Alpine's C library leaves its `res_init()` empty, and without
/// them Wine tells programs that there is no network card (.NET Framework then has no Internet).
/// Source and how to build it: res/res.rs.
macro_rules! resolver {
    () => {
        "/usr/lib/wsoli/libwsoli-res.so"
    };
}
use resolver;
const RESOLVER: &str = resolver!();
/// Fonts nearly every Windows program counts on (WPF does not even start without Arial), and
/// the free ones with the same letter widths, or the closest, that stand in for them.
const FONTS: [(&str, &str); 9] = [
    ("Arial", "Liberation Sans"),
    ("Helvetica", "Liberation Sans"),
    ("Segoe UI", "Liberation Sans"),
    ("Verdana", "Liberation Sans"),
    ("Calibri", "Liberation Sans"),
    ("Times New Roman", "Liberation Serif"),
    ("Cambria", "Liberation Serif"),
    ("Courier New", "Liberation Mono"),
    ("Consolas", "Liberation Mono"),
];
const FONTS_REG: &str = "/usr/lib/wsoli/fuentes.reg";

fn fonts_reg() -> String {
    let mut s = String::from("REGEDIT4\n\n[HKEY_CURRENT_USER\\Software\\Wine\\Fonts\\Replacements]\n");
    for (name, font) in FONTS {
        s.push_str(&format!("\"{}\"=\"{}\"\n", name, font));
    }
    s
}

/// Colors of the title bars: the desktop knows them by these and puts its own bar there.
const BAR_REG: &str = "/usr/lib/wsoli/barra.reg";

fn rgb(c: u32) -> String {
    format!("{} {} {}", c >> 16, c >> 8 & 0xFF, c & 0xFF)
}

fn bar_reg() -> String {
    let [on, off] = soli::wl::BAR.map(rgb);
    let mut s = String::from("REGEDIT4\n\n[HKEY_CURRENT_USER\\Control Panel\\Colors]\n");
    for (name, c) in [
        ("ActiveTitle", &*on),
        ("GradientActiveTitle", &*on),
        ("InactiveTitle", &*off),
        ("GradientInactiveTitle", &*off),
        ("TitleText", "240 240 245"),
        ("InactiveTitleText", "160 160 170"),
    ] {
        s.push_str(&format!("\"{}\"=\"{}\"\n", name, c));
    }
    s
}

fn net_setup() -> String {
    let mut s = String::from("# WSoli: fuentes y .NET\n");
    let inst = soli::apt::installed();
    let mut todo = String::new();
    // Registered already: seen in the registry's file, or done since the starter began.
    let mut step = |name: &str, seen: &str, cmd: String| {
        todo.push_str(&format!(
            "[ -e {0}/net.{1} ] || {{ [ ! -e {0}/nuevo ] && grep -qsF '{2}' {3}; }} || {4}\n: > {0}/net.{1}\n",
            JOBS, name, seen, REGISTRY, cmd
        ));
    };
    step("letras", "\"Consolas\"=\"Liberation Mono\"", format!("wine regedit /S '{}'", windows_path(FONTS_REG)));
    step("barra", &format!("\"ActiveTitle\"=\"{}\"", rgb(soli::wl::BAR[0])), format!("wine regedit /S '{}'", windows_path(BAR_REG)));
    // OrbytOS tells that a program failed; Wine's own window about it would be a second one.
    step("fallos", "\"ShowCrashDialog\"=dword:00000000", String::from("wine reg add 'HKCU\\Software\\Wine\\WineDbg' /v ShowCrashDialog /t REG_DWORD /d 0 /f >/dev/null"));
    let off = match (inst.contains_key(MONO), inst.contains_key(WEB)) {
        (false, false) => ";mscoree,mshtml=",
        (true, false) => ";mshtml=",
        (false, true) => ";mscoree=",
        _ => "",
    };
    s.push_str(&format!("export WINEDLLOVERRIDES='winemenubuilder.exe,winebth.sys=d{}'\n", off));
    if inst.contains_key(WEB) {
        step("web", "Content Type\\\\text/html]", String::from("wine regsvr32 /s mshtml.dll"));
    }
    if inst.contains_key(MONO) {
        step("mono", "Wine Mono Windows Support", String::from("wine regsvr32 /s mscoree.dll"));
    }
    for (n, arch) in [(NET64, "x64"), (NET32, "x86")] {
        if inst.contains_key(n) {
            let cmd = format!(
                "wine reg add 'HKLM\\SOFTWARE\\dotnet\\Setup\\InstalledVersions\\{0}' /v InstallLocation /d '{1}\\' /f /reg:32 >/dev/null",
                arch,
                windows_path(&format!("{}/{}", NET_DIR, arch))
            );
            step(arch, &format!("InstalledVersions\\\\{}]", arch), cmd);
        }
    }
    if [MONO, NET64, NET32].iter().any(|n| inst.contains_key(*n)) {
        // Without a GPU, WPF's own drawing beats Direct3D played by the processor (and there
        // its windows stay on their first image).
        step("wpf", "Avalon.Graphics]", String::from("wine reg add 'HKCU\\Software\\Microsoft\\Avalon.Graphics' /v DisableHWAcceleration /t REG_DWORD /d 1 /f >/dev/null"));
    }
    // One job at a time; the rest wait for it.
    s.push_str(&format!("until mkdir {0}/net.lock 2>/dev/null; do sleep 0.1; done\n{1}rmdir {0}/net.lock\n", JOBS, todo));
    s
}

/// The starter: prepares Windows the first time, opens every job at once and ends when all
/// their programs did.
fn starter() -> String {
    let home = fs::home_dir();
    let mut s = String::from("#!/bin/sh\n# WSoli (Soli for Windows)\nrm -rf /tmp/.wine-*\n");
    s.push_str(&format!("if [ ! -e {} ]; then\n  rm -rf /root/.wine\n  WINEDLLOVERRIDES=\"$WINEDLLOVERRIDES;winewayland.drv=\" wine wineboot -i\n", READY));
    s.push_str("  wine reg add 'HKCU\\Software\\Wine\\Drivers' /v Graphics /d wayland /f\n");
    // That Windows has no screen: the programs start one that does.
    s.push_str("  wineserver -k\n  wineserver -w\n");
    // The user's own folders inside Windows.
    s.push_str("  cd /root/.wine/drive_c/users/root && for d in Desktop Documents Downloads Music Pictures Videos; do\n");
    s.push_str(&format!("    [ -d {0}/$d ] && rm -rf $d && ln -s {0}/$d $d\n  done\n", home));
    s.push_str(&format!("  echo '{}' > {}\nfi\n", wine_version(), READY));
    // Made by another Wine: its own parts are renewed; programs and settings stay.
    s.push_str(&format!(
        "if [ \"$(cat {0})\" != '{1}' ]; then\n  rm -f /root/.wine/.update-timestamp\n  WINEDLLOVERRIDES=\"$WINEDLLOVERRIDES;winewayland.drv=\" wine wineboot -u && echo '{1}' > {0}\n  : > {2}/nuevo\n  wineserver -k\n  wineserver -w\nfi\n",
        READY, wine_version(), JOBS
    ));
    s.push_str(&format!("cd {} || exit 1\n", JOBS));
    s.push_str(
        "sh -c 'echo $$; exec sleep 9999999' | {\nread p\nt=0\nwhile :; do\n  busy=\n  t=$((t+1))\n  [ $((t%60)) = 0 ] && find . -name '*.dice' -size +400 -exec truncate -s 0 {} \\;\n  for f in *.job; do\n    [ -e \"$f\" ] || continue\n    busy=1\n    mv \"$f\" \"$f.run\"\n    ( sh \"$PWD/$f.run\"; rm -f \"/run/wsoli/$f.run\" ) </dev/null &\n  done\n  for f in *.run; do [ -e \"$f\" ] && busy=1; done\n  [ -n \"$busy\" ] || pidof wineserver >/dev/null || break\n  read -t 0.12 x\ndone\nkill $p\n}\n",
    );
    s
}

/// Test builds: ORBYT_TK_SCRIPT acts like a user, one step after another (`;` between):
/// `wait ms`, `click x y`, `dbl x y`, `drag x y x2 y2`, `keys 1E 9E`, `text abc`, `open path`,
/// `on`, `shot n`. Ends with "[TKTEST] fin". An address instead brings the steps from there, one
/// a line.
pub fn selftest() {
    let Some(script) = option_env!("ORBYT_TK_SCRIPT") else { return };
    let _ = orbyt_kernel::thread::spawn("wsoli-prueba", move || {
        use orbyt_kernel::ps2::{inject_mouse, inject_set1};
        use orbyt_kernel::serial_println;
        use orbyt_kernel::thread::sleep_ms;
        let goto = |x: i32, y: i32| {
            inject_mouse(-10000, -10000, 0, 0);
            inject_mouse(x, y, 0, 0);
            sleep_ms(30);
        };
        let click = || {
            inject_mouse(0, 0, 1, 0);
            sleep_ms(30);
            inject_mouse(0, 0, 0, 0);
            sleep_ms(30);
        };
        let t0 = orbyt_kernel::timer::uptime_ms();
        let script = if script.starts_with("http") {
            let r = orbyt_kernel::net::http_get(script, 10_000, 65_536);
            r.map(|r| String::from_utf8_lossy(&r.body).into_owned()).unwrap_or_default()
        } else {
            String::from(script)
        };
        for step in script.split([';', '\n']) {
            let w: Vec<&str> = step.split_whitespace().collect();
            let n: Vec<i32> = w.iter().skip(1).filter_map(|v| v.parse().ok()).collect();
            match (w.first().copied().unwrap_or(""), n.as_slice()) {
                ("wait", [ms]) => sleep_ms(*ms as u64),
                ("click", [x, y]) => {
                    goto(*x, *y);
                    click();
                }
                ("dbl", [x, y]) => {
                    goto(*x, *y);
                    click();
                    click();
                }
                ("drag", [x, y, a, b]) => {
                    goto(*x, *y);
                    inject_mouse(0, 0, 1, 0);
                    for _ in 0..10 {
                        sleep_ms(20);
                        inject_mouse((a - x) / 10, (b - y) / 10, 1, 0);
                    }
                    sleep_ms(30);
                    inject_mouse(0, 0, 0, 0);
                }
                ("keys", _) => {
                    let k: Vec<u8> = w[1..].iter().filter_map(|v| u8::from_str_radix(v, 16).ok()).collect();
                    inject_set1(&k);
                }
                ("text", _) => {
                    const ROWS: [(&str, u8); 3] = [("qwertyuiop", 0x10), ("asdfghjkl", 0x1E), ("zxcvbnm", 0x2C)];
                    for c in w[1].chars() {
                        let code = if c == '_' {
                            Some(0x39)
                        } else {
                            ROWS.iter().find_map(|(r, b)| r.find(c).map(|i| b + i as u8))
                        };
                        if let Some(k) = code {
                            inject_set1(&[k, k | 0x80]);
                            sleep_ms(25);
                        }
                    }
                }
                ("on", _) => set_enabled(true),
                ("red", _) => soli::kits::allow(soli::kits::Kit::Net, true),
                ("ready", _) => {
                    while !installed() || soli::session().is_some() {
                        sleep_ms(500);
                    }
                    sleep_ms(2000);
                }
                ("until", _) => {
                    let t = orbyt_kernel::timer::uptime_ms();
                    let there = || soli::wl::windows().iter().any(|v| v.1.contains(w[1]));
                    while !there() && orbyt_kernel::timer::uptime_ms() - t < 60_000 && soli::session().is_some_and(|v| v.1) {
                        sleep_ms(20);
                    }
                    serial_println!("[TKTEST] '{}' {} tras {} ms", w[1], there(), orbyt_kernel::timer::uptime_ms() - t);
                    sleep_ms(1500);
                }
                ("stop", _) => {
                    soli::stop();
                    while soli::session().is_some_and(|v| v.1) {
                        sleep_ms(200);
                    }
                }
                // What was opened last ends by itself.
                ("end", _) => {
                    sleep_ms(500);
                    while soli::session().is_some_and(|v| v.1) {
                        sleep_ms(200);
                    }
                }
                ("ready3", _) => {
                    let t = orbyt_kernel::timer::uptime_ms();
                    while !net_installed(NET32) && orbyt_kernel::timer::uptime_ms() - t < 60_000 {
                        sleep_ms(300);
                    }
                }
                ("ready2", _) => {
                    while !soli::apt::installed().contains_key("curl") || soli::session().is_some_and(|v| v.1) {
                        sleep_ms(300);
                    }
                    sleep_ms(3000);
                    while soli::session().is_some_and(|v| v.1) {
                        sleep_ms(300);
                    }
                }
                ("save", _) => {
                    orbyt_kernel::persist::mark_dirty();
                    orbyt_kernel::persist::request_save_now();
                    sleep_ms(1500);
                    while orbyt_kernel::persist::is_saving() {
                        sleep_ms(50);
                    }
                }
                ("run", _) => {
                    let _ = open_builtin(w[1]);
                }
                // A Linux program.
                ("lin", _) => {
                    let r = soli::launch(soli::RunRequest {
                        program: w[1].to_string(),
                        args: w[2..].iter().map(|s| s.to_string()).collect(),
                        env: Vec::new(),
                        stdin: Vec::new(),
                        cwd: String::from("/root"),
                        budget_ms: 1 << 40,
                        heap_mb: 768,
                        own_memory: true,
                    });
                    serial_println!("[TKTEST] {} {:?}", w[1], r);
                }
                ("ls", _) => {
                    let l = fs::list_dir(w[1]).unwrap_or_default();
                    serial_println!("[TKTEST] {}: {:?}", w[1], l.iter().map(|e| e.name.as_str()).collect::<Vec<_>>());
                }
                // A script of the test's own inside the session, and a file of its results.
                ("sh", _) => {
                    let _ = start(&format!("sh {}\n", w[1]));
                }
                ("cat", _) => {
                    let b = fs::read_file(w[1]).unwrap_or_default();
                    for l in String::from_utf8_lossy(&b).lines() {
                        serial_println!("[TKTEST] | {}", l);
                    }
                }
                ("open", _) => match open(step.trim()[5..].trim()) {
                    Ok(t) => serial_println!("[TKTEST] {}", t),
                    Err(Refused::Other(e)) => serial_println!("[TKTEST] no se abre: {}", e),
                    Err(Refused::Off) => serial_println!("[TKTEST] WSoli desactivada"),
                    Err(Refused::NeedsNet(n)) => serial_println!("[TKTEST] necesita {}", n),
                    Err(Refused::NotInstalled) => serial_println!("[TKTEST] sin instalar"),
                },
                ("shot", [n]) => {
                    serial_println!("[TKTEST] captura {}", n);
                    for (id, title, ww, h, serial) in soli::wl::windows() {
                        serial_println!("[TKTEST] ventana {} '{}' {}x{} imagenes={}", id, title, ww, h, serial);
                    }
                    sleep_ms(2500);
                }
                _ => {}
            }
        }
        serial_println!("[TKTEST] sesion {:?} tras {} ms", soli::session(), orbyt_kernel::timer::uptime_ms() - t0);
        serial_println!("[TKTEST] fin");
    });
}

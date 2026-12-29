//! `apt` for Soli: installs real Linux packages (Alpine Linux, x86-64, musl) into Soli's
//! Linux tree (`~/.soli`). The package index and the `.apk` files are downloaded with
//! OrbytOS's own HTTP client, decompressed (gzip) and unpacked (tar) here, on OrbytOS.
//! The command is called `apt` for familiarity; the packages come from Alpine's `apk` repositories.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use crate::{self as linux, host_path, RunRequest, RunResult};
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::{fs, net, persist, thread};

pub const MIRROR: &str = match option_env!("ORBYT_TK_MIRROR") {
    Some(m) => m,
    None => "http://dl-cdn.alpinelinux.org/alpine/v3.25",
};
pub const REPOS: [&str; 2] = ["main", "community"];
/// Wine alone comes from an older release: WSoli is made for (and tested with) Wine 11, the stable one. Every
/// library it needs is in the new one too.
const WINE_BASE: &str = "http://dl-cdn.alpinelinux.org/alpine/v3.24/community";
const WINE_REPO: u8 = 2;

/// Packages that are not Alpine's (see [`Extra`]).
const EXTRA_REPO: u8 = 3;

/// A file of an [`Extra`].
pub struct ExtraFile {
    pub url: &'static str,
    pub size: u64,
    pub sha512: &'static str,
}

/// A package that comes from its own maker instead of Alpine: archives of a fixed version,
/// checked against a known hash and unpacked by busybox in a folder of their own.
pub struct Extra {
    pub name: &'static str,
    pub version: &'static str,
    pub desc: &'static str,
    /// Who it is downloaded from.
    pub source: &'static str,
    pub deps: &'static [&'static str],
    pub files: &'static [ExtraFile],
    /// Installed size.
    pub isize: u64,
    pub dir: &'static str,
    /// Shell command run inside `dir`; `$1`, `$2`… are the files. Its commands are called
    /// through `busybox`: just installed, their links may not exist yet.
    pub unpack: &'static str,
}

static EXTRAS: SpinLock<&'static [Extra]> = SpinLock::new(&[]);

/// Offers these packages in apt too. Call before the index is loaded.
pub fn set_extras(x: &'static [Extra]) {
    *EXTRAS.lock() = x;
}

fn extras() -> &'static [Extra] {
    *EXTRAS.lock()
}

fn repo_url(repo: u8) -> String {
    match REPOS.get(repo as usize) {
        Some(r) => format!("{}/{}", MIRROR, r),
        None => String::from(WINE_BASE),
    }
}
fn installed_file() -> String {
    format!("{}/installed", linux::state_dir())
}

#[derive(Clone)]
pub struct Pkg {
    pub name: String,
    pub version: String,
    pub desc: String,
    pub size: u64,
    pub isize: u64,
    pub deps: Vec<String>,
    pub provides: Vec<String>,
    pub repo: u8,
}

impl Pkg {
    /// The package draws windows (X11/Wayland/GTK/Qt): needs a display server.
    pub fn is_graphical(&self) -> bool {
        self.deps.iter().any(|d| {
            d.contains("libX11") || d.contains("libwayland") || d.contains("gtk") || d.contains("Qt") || d.contains("libxcb")
        })
    }
}

/// Chromium's software OpenGL (SwiftShader).
const CHROMIUM_GL: &str = "chromium-swiftshader";

/// Whether `name` is installed with everything it needs here (see [`Index::plan`]). A
/// Chromium installed before its OpenGL came along answers no: `apt install` adds it.
pub fn complete(name: &str) -> bool {
    let inst = installed();
    inst.contains_key(name) && (name != "chromium" || inst.contains_key(CHROMIUM_GL))
}

pub struct Index {
    pub pkgs: Vec<Pkg>,
    by_name: BTreeMap<String, usize>,
    by_provide: BTreeMap<String, usize>,
}

impl Index {
    pub fn get(&self, name: &str) -> Option<&Pkg> {
        self.by_name.get(name).map(|&i| &self.pkgs[i])
    }

    fn provider(&self, dep: &str) -> Option<usize> {
        let name = strip_constraint(dep);
        self.by_name.get(name).or_else(|| self.by_provide.get(name)).copied()
    }

    /// Packages to install for `name`, dependencies first, skipping installed ones.
    pub fn plan(&self, name: &str, installed: &BTreeMap<String, String>) -> Result<Vec<usize>, String> {
        let root = self.provider(name).ok_or_else(|| format!("No existe el paquete «{}» en Alpine Linux", name))?;
        let mut order = Vec::new();
        let mut seen = BTreeSet::new();
        // Iterative depth-first post-order.
        let mut stack: Vec<(usize, bool)> = Vec::from([(root, false)]);
        while let Some((i, done)) = stack.pop() {
            if done {
                order.push(i);
                continue;
            }
            if !seen.insert(i) {
                continue;
            }
            stack.push((i, true));
            for d in &self.pkgs[i].deps {
                if d.starts_with('!') {
                    continue;
                }
                if let Some(j) = self.provider(d) {
                    if !seen.contains(&j) {
                        stack.push((j, false));
                    }
                }
            }
        }
        order.retain(|&i| !installed.contains_key(&self.pkgs[i].name));
        // Alpine's GTK and Qt need some font but depend on none: with fontconfig and no font,
        // text has no metrics and windows come out tens of thousands of pixels tall. Like the
        // "recommends" of other distributions, a basic font comes along.
        let is_font = |n: &str| n.starts_with("font-") || n.starts_with("ttf-");
        let needs_font = (installed.contains_key("fontconfig") || order.iter().any(|&i| self.pkgs[i].name == "fontconfig"))
            && !installed.keys().any(|n| is_font(n))
            && !order.iter().any(|&i| is_font(&self.pkgs[i].name));
        if needs_font && name != "font-dejavu" {
            if let Ok(extra) = self.plan("font-dejavu", installed) {
                for i in extra {
                    if !order.contains(&i) {
                        order.push(i);
                    }
                }
            }
        }
        // Chromium needs its software OpenGL, a package of its own in Alpine: without it any
        // page with video stops the browser.
        let chromium = name == "chromium" || order.iter().any(|&i| self.pkgs[i].name == "chromium");
        if chromium && name != CHROMIUM_GL {
            if let Ok(extra) = self.plan(CHROMIUM_GL, installed) {
                for i in extra {
                    if !order.contains(&i) {
                        order.push(i);
                    }
                }
            }
        }
        Ok(order)
    }

    /// Search by name and description (name matches first).
    pub fn search(&self, q: &str, max: usize) -> Vec<usize> {
        let q = q.trim().to_ascii_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let mut exact = Vec::new();
        let mut name_hits = Vec::new();
        let mut desc_hits = Vec::new();
        for (i, p) in self.pkgs.iter().enumerate() {
            if p.name.ends_with("-doc") || p.name.ends_with("-dev") || p.name.ends_with("-dbg") {
                continue;
            }
            if p.name == q {
                exact.push(i);
            } else if p.name.contains(&q) {
                name_hits.push(i);
            } else if p.desc.to_ascii_lowercase().contains(&q) {
                desc_hits.push(i);
            }
        }
        name_hits.sort_by_key(|&i| self.pkgs[i].name.len());
        exact.extend(name_hits);
        exact.extend(desc_hits);
        exact.truncate(max);
        exact
    }
}

fn strip_constraint(d: &str) -> &str {
    let end = d.find(['<', '>', '=', '~']).unwrap_or(d.len());
    &d[..end]
}

/// Parses an `APKINDEX` text.
fn parse_index(txt: &str, repo: u8, out: &mut Vec<Pkg>) {
    let mut cur: Option<Pkg> = None;
    let new = || Pkg {
        name: String::new(),
        version: String::new(),
        desc: String::new(),
        size: 0,
        isize: 0,
        deps: Vec::new(),
        provides: Vec::new(),
        repo,
    };
    for line in txt.lines() {
        if line.is_empty() {
            if let Some(p) = cur.take() {
                if !p.name.is_empty() {
                    out.push(p);
                }
            }
            continue;
        }
        let Some((k, v)) = line.split_once(':') else { continue };
        let p = cur.get_or_insert_with(new);
        match k {
            "P" => p.name = v.to_string(),
            "V" => p.version = v.to_string(),
            "T" => p.desc = v.to_string(),
            "S" => p.size = v.parse().unwrap_or(0),
            "I" => p.isize = v.parse().unwrap_or(0),
            "D" => p.deps = v.split_whitespace().map(String::from).collect(),
            "p" => p.provides = v.split_whitespace().map(|s| strip_constraint(s).to_string()).collect(),
            _ => {}
        }
    }
    if let Some(p) = cur {
        if !p.name.is_empty() {
            out.push(p);
        }
    }
}

static INDEX: SpinLock<Option<Arc<Index>>> = SpinLock::new(None);

pub fn index() -> Option<Arc<Index>> {
    INDEX.lock().clone()
}

/// Downloads and parses the package index of every repository.
pub fn refresh_index(progress: &dyn Fn(&str)) -> Result<Arc<Index>, String> {
    if !net::is_ready() {
        return Err(String::from("Sin conexión de red: conecta OrbytOS a Internet para descargar paquetes"));
    }
    let mut pkgs = Vec::new();
    for (ri, repo) in REPOS.iter().copied().chain(["wine"]).enumerate() {
        progress(&format!("Descargando índice de paquetes «{}»…", repo));
        let url = format!("{}/x86_64/APKINDEX.tar.gz", repo_url(ri as u8));
        let extra = ri as u8 == WINE_REPO;
        let resp = match net::http_get(&url, 60_000, 16 * 1024 * 1024) {
            // Without it there is still the other Wine.
            Err(_) if extra => continue,
            r => r?,
        };
        if resp.status_code != 200 {
            if extra {
                continue;
            }
            return Err(format!("HTTP {} al descargar {}", resp.status_code, url));
        }
        progress(&format!("Descomprimiendo índice «{}»…", repo));
        let members = orbyt_gfx::png::gunzip_members(&resp.body).map_err(String::from)?;
        for m in &members {
            for e in tar_entries(m) {
                if e.path == "APKINDEX" && extra {
                    let mut more = Vec::new();
                    parse_index(&String::from_utf8_lossy(e.data), WINE_REPO, &mut more);
                    if let Some(w) = more.into_iter().find(|p| p.name == "wine") {
                        pkgs.retain(|p: &Pkg| p.name != "wine");
                        pkgs.push(w);
                    }
                } else if e.path == "APKINDEX" {
                    parse_index(&String::from_utf8_lossy(e.data), ri as u8, &mut pkgs);
                }
            }
        }
    }
    if pkgs.is_empty() {
        return Err(String::from("El índice de paquetes llegó vacío"));
    }
    for x in extras() {
        pkgs.push(Pkg {
            name: x.name.to_string(),
            version: x.version.to_string(),
            desc: x.desc.to_string(),
            size: x.files.iter().map(|f| f.size).sum(),
            isize: x.isize,
            deps: x.deps.iter().map(|d| d.to_string()).collect(),
            provides: Vec::new(),
            repo: EXTRA_REPO,
        });
    }
    let mut by_name = BTreeMap::new();
    let mut by_provide = BTreeMap::new();
    for (i, p) in pkgs.iter().enumerate() {
        by_name.entry(p.name.clone()).or_insert(i);
        for pr in &p.provides {
            by_provide.entry(pr.clone()).or_insert(i);
        }
    }
    let idx = Arc::new(Index { pkgs, by_name, by_provide });
    *INDEX.lock() = Some(idx.clone());
    Ok(idx)
}

// ───────────────────────── tar ─────────────────────────

pub struct TarEntry<'a> {
    pub path: String,
    /// b'0' file, b'5' directory, b'2' symbolic link, b'1' hard link.
    pub kind: u8,
    pub link: String,
    pub data: &'a [u8],
}

fn cfield(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

fn octal(b: &[u8]) -> usize {
    let mut v = 0usize;
    for &c in b {
        if (b'0'..=b'7').contains(&c) {
            v = v * 8 + (c - b'0') as usize;
        } else if c != b' ' && c != 0 {
            break;
        }
    }
    v
}

pub fn tar_entries(t: &[u8]) -> Vec<TarEntry<'_>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut long_name: Option<String> = None;
    let mut long_link: Option<String> = None;
    while pos + 512 <= t.len() {
        let h = &t[pos..pos + 512];
        if h.iter().all(|&c| c == 0) {
            pos += 512;
            continue;
        }
        let size = octal(&h[124..136]);
        let kind = h[156];
        let start = pos + 512;
        let end = (start + size).min(t.len());
        let data = &t[start..end];
        pos = start + size.div_ceil(512) * 512;
        match kind {
            b'x' => {
                // PAX extended header: "len key=value\n" records
                let txt = String::from_utf8_lossy(data);
                for rec in txt.split('\n') {
                    if let Some((_, kv)) = rec.split_once(' ') {
                        if let Some(v) = kv.strip_prefix("path=") {
                            long_name = Some(v.to_string());
                        } else if let Some(v) = kv.strip_prefix("linkpath=") {
                            long_link = Some(v.to_string());
                        }
                    }
                }
                continue;
            }
            b'g' => continue,
            b'L' => {
                long_name = Some(cfield(data));
                continue;
            }
            b'K' => {
                long_link = Some(cfield(data));
                continue;
            }
            _ => {}
        }
        let mut name = cfield(&h[0..100]);
        if &h[257..262] == b"ustar" {
            let prefix = cfield(&h[345..500]);
            if !prefix.is_empty() {
                name = format!("{}/{}", prefix, name);
            }
        }
        let path = long_name.take().unwrap_or(name);
        let link = long_link.take().unwrap_or_else(|| cfield(&h[157..257]));
        let kind = if kind == 0 { b'0' } else { kind };
        out.push(TarEntry { path, kind, link, data });
    }
    out
}

// ───────────────────────── Installed packages ─────────────────────────

/// Installed packages: name → version.
pub fn installed() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    if let Ok(t) = fs::read_to_string(&installed_file()) {
        for l in t.lines() {
            if let Some((n, v)) = l.split_once('\t') {
                m.insert(n.to_string(), v.to_string());
            }
        }
    }
    m
}

fn save_installed(m: &BTreeMap<String, String>) {
    let mut s = String::new();
    for (n, v) in m {
        s.push_str(n);
        s.push('\t');
        s.push_str(v);
        s.push('\n');
    }
    let _ = fs::write_file(&installed_file(), s.as_bytes());
}

/// The Alpine release that the installed packages come from.
fn release() -> &'static str {
    MIRROR.rsplit('/').next().unwrap_or(MIRROR)
}

fn release_file() -> String {
    format!("{}/release", linux::state_dir())
}

/// The installed packages are of another Alpine release than those on offer. Their libraries do
/// not mix: everything is upgraded before anything new comes in (see [`upgrade`]).
pub fn outdated() -> bool {
    !installed().is_empty() && fs::read_to_string(&release_file()).map_or(true, |r| r.trim() != release())
}

fn files_list_path(name: &str) -> String {
    format!("{}/files/{}", linux::state_dir(), name)
}

/// Creates the basic Linux directory layout.
pub fn bootstrap() {
    let root = linux::root();
    for d in ["", "/bin", "/sbin", "/lib", "/usr", "/usr/bin", "/usr/sbin", "/usr/lib", "/usr/share", "/etc", "/tmp", "/root", "/var", "/var/tmp", "/home", "/.soli", "/.soli/files"] {
        let _ = fs::mkdir(&format!("{}{}", root, d));
    }
    let etc = |n: &str, c: &str| {
        let p = format!("{}/etc/{}", root, n);
        if !fs::exists(&p) {
            let _ = fs::write_file(&p, c.as_bytes());
        }
    };
    etc("passwd", "root:x:0:0:root:/root:/bin/sh\nnobody:x:65534:65534:nobody:/:/sbin/nologin\n");
    etc("group", "root:x:0:root\nnobody:x:65534:\n");
    etc("hostname", "orbytos\n");
    etc("os-release", "NAME=\"Soli\"\nID=alpine\nPRETTY_NAME=\"Soli (Separated Orbyt Linux Instance) - Alpine Linux userland on OrbytOS\"\n");
    etc("resolv.conf", "nameserver 1.1.1.1\n");
    etc("hosts", "127.0.0.1\tlocalhost\n::1\tlocalhost\n");
    etc("services", "http\t80/tcp\nhttps\t443/tcp\ndomain\t53/udp\n");
}

/// Shared progress of a background installation.
#[derive(Clone, Default)]
pub struct Progress {
    pub busy: bool,
    pub step: String,
    pub done: usize,
    pub total: usize,
    pub error: Option<String>,
    pub finished: Option<String>,
}

pub type ProgressCell = Arc<SpinLock<Progress>>;

fn set_step(p: &ProgressCell, s: &str) {
    p.lock().step = s.to_string();
}

/// Starts installing packages (and their dependencies) in a background thread.
pub fn install_async(names: Vec<String>, p: ProgressCell) -> Result<(), String> {
    {
        let mut g = p.lock();
        if g.busy {
            return Err(String::from("Ya hay una operación de apt en curso"));
        }
        *g = Progress { busy: true, step: format!("Preparando {}…", names.join(" ")), ..Progress::default() };
    }
    let worker = p.clone();
    thread::spawn("soli-apt-install", move || {
        let mut msgs = Vec::new();
        let mut r = Ok(String::new());
        for name in &names {
            match if name.is_empty() { upgrade(&worker) } else { install(name, &worker) } {
                Ok(m) => msgs.push(m),
                Err(e) => {
                    r = Err(e);
                    break;
                }
            }
        }
        let r = r.map(|_| msgs.join("\n"));
        let mut g = worker.lock();
        g.busy = false;
        match r {
            Ok(msg) => g.finished = Some(msg),
            Err(e) => g.error = Some(e),
        }
    })
    .map(|_| ())
    .map_err(|e| {
        p.lock().busy = false;
        String::from(e)
    })
}

/// Starts `apt update` (downloading the package index) in a background thread.
pub fn update_async(p: ProgressCell) -> Result<(), String> {
    {
        let mut g = p.lock();
        if g.busy {
            return Err(String::from("Ya hay una operación de apt en curso"));
        }
        *g = Progress { busy: true, step: String::from("Descargando el índice de paquetes…"), ..Progress::default() };
    }
    let worker = p.clone();
    thread::spawn("soli-apt-update", move || {
        let r = refresh_index(&|s| set_step(&worker, s));
        let mut g = worker.lock();
        g.busy = false;
        match r {
            Ok(i) => g.finished = Some(format!("Índice actualizado: {} paquetes disponibles", i.pkgs.len())),
            Err(e) => g.error = Some(e),
        }
    })
    .map(|_| ())
    .map_err(|e| {
        p.lock().busy = false;
        String::from(e)
    })
}

/// What an `apt` command line produced.
pub enum AptOutcome {
    /// Done; text to show.
    Text(String),
    /// Running in the background (follow `ProgressCell`).
    Started(String),
}

const APT_HELP: &str = "apt de Soli (paquetes de Alpine Linux)
  apt update                 descarga el índice de paquetes
  apt install <paquete…>     instala paquetes con sus dependencias
  apt remove <paquete…>      desinstala paquetes
  apt upgrade                actualiza todo lo instalado
  apt search <texto>         busca paquetes
  apt show <paquete>         información de un paquete
  apt list [--installed]     paquetes instalados
curl <url>                   descarga una dirección (curl -o archivo, -I, -X, -d, -H)";

/// Runs an `apt …` command line (the words after `apt`).
pub fn apt(args: &[String], p: &ProgressCell) -> Result<AptOutcome, String> {
    let words: Vec<&str> = args.iter().map(|s| s.as_str()).filter(|w| *w != "-y" && *w != "--yes").collect();
    let sub = words.first().copied().unwrap_or("help");
    let rest = &words[words.len().min(1)..];
    match sub {
        "help" | "-h" | "--help" => Ok(AptOutcome::Text(String::from(APT_HELP))),
        "update" => update_async(p.clone()).map(|_| AptOutcome::Started(String::from("apt update"))),
        "install" | "add" => {
            if rest.is_empty() {
                return Err(String::from("Uso: apt install <paquete…>"));
            }
            install_async(rest.iter().map(|s| s.to_string()).collect(), p.clone())
                .map(|_| AptOutcome::Started(format!("apt install {}", rest.join(" "))))
        }
        "remove" | "purge" | "del" => {
            if rest.is_empty() {
                return Err(String::from("Uso: apt remove <paquete…>"));
            }
            let mut out = Vec::new();
            for n in rest {
                match uninstall(n) {
                    Ok(()) => out.push(format!("{} desinstalado", n)),
                    Err(e) => out.push(e),
                }
            }
            Ok(AptOutcome::Text(out.join("\n")))
        }
        "list" => {
            let inst = installed();
            if inst.is_empty() {
                return Ok(AptOutcome::Text(String::from("No hay paquetes instalados.")));
            }
            Ok(AptOutcome::Text(inst.iter().map(|(n, v)| format!("{}/{} [instalado]", n, v)).collect::<Vec<_>>().join("\n")))
        }
        "search" => {
            let q = rest.join(" ");
            let Some(idx) = index() else {
                return Err(String::from("Primero ejecuta: apt update"));
            };
            let hits = idx.search(&q, 25);
            if hits.is_empty() {
                return Ok(AptOutcome::Text(format!("Sin resultados para «{}»", q)));
            }
            Ok(AptOutcome::Text(
                hits.iter().map(|&i| format!("{}/{} - {}", idx.pkgs[i].name, idx.pkgs[i].version, idx.pkgs[i].desc)).collect::<Vec<_>>().join("\n"),
            ))
        }
        "show" => {
            let Some(n) = rest.first() else { return Err(String::from("Uso: apt show <paquete>")) };
            let Some(idx) = index() else {
                return Err(String::from("Primero ejecuta: apt update"));
            };
            let Some(pk) = idx.get(n) else { return Err(format!("No existe el paquete «{}»", n)) };
            Ok(AptOutcome::Text(format!(
                "Package: {}\nVersion: {}\nDescription: {}\nDownload-Size: {} KB\nInstalled-Size: {} KB\nDepends: {}\nRepository: {}",
                pk.name,
                pk.version,
                pk.desc,
                pk.size / 1024,
                pk.isize / 1024,
                pk.deps.join(", "),
                match extras().iter().find(|x| x.name == pk.name) {
                    Some(x) => x.source,
                    None => REPOS.get(pk.repo as usize).copied().unwrap_or("community"),
                }
            )))
        }
        "upgrade" | "full-upgrade" => {
            // An empty name stands for everything.
            install_async(vec![String::new()], p.clone()).map(|_| AptOutcome::Started(String::from("apt upgrade")))
        }
        other => Err(format!("apt: orden desconocida «{}». Escribe apt help", other)),
    }
}

/// Downloads a file of a known size, trying again when the network fails.
fn download(url: &str, name: &str, size: u64, p: &ProgressCell, place: &str) -> Result<Vec<u8>, String> {
    // No fixed cap: room for the package's own size, and time for at least 256 KB/s.
    let max = (size as usize).saturating_add(4 << 20).max(16 << 20);
    let t0 = orbyt_kernel::timer::uptime_ms();
    // Network hiccups (timeouts, cut or empty transfers: on some real networks a reply
    // comes back empty now and then) get up to six tries, waiting longer each time.
    let mut tries = 0;
    let body = loop {
        tries += 1;
        let r = net::http_get(url, 120_000 + size / 256, max).and_then(|resp| {
            if resp.status_code != 200 {
                Err(format!("HTTP {} al descargar {}", resp.status_code, url))
            } else if size > 0 && (resp.body.len() as u64) < size {
                Err(format!("la descarga de {} se cortó ({} de {} KB)", name, resp.body.len() >> 10, (size + 1023) >> 10))
            } else {
                Ok(resp.body)
            }
        });
        match r {
            Ok(body) => break body,
            Err(e) if tries < 6 && !e.starts_with("HTTP 404") => {
                orbyt_kernel::serial_println!("[SOLI] {}: {}; reintento {}", name, e, tries);
                set_step(p, &format!("Reintentando {} {}", name, place));
                orbyt_kernel::thread::sleep_ms(500 * tries as u64);
            }
            Err(e) => return Err(e),
        }
    };
    if size >= 8 << 20 {
        let ms = (orbyt_kernel::timer::uptime_ms() - t0).max(1);
        orbyt_kernel::serial_println!("[SOLI] {} descargado: {} MB en {} s ({} KB/s)", name, size >> 20, ms / 1000, size / ms);
    }
    Ok(body)
}

/// Downloads an [`Extra`]'s files, checks them and unpacks them in a folder of their own.
fn install_extra(name: &str, p: &ProgressCell, place: &str) -> Result<(), String> {
    let x = extras().iter().find(|x| x.name == name).ok_or_else(|| format!("No existe el paquete «{}»", name))?;
    if linux::session().is_some_and(|s| s.1) {
        return Err(format!("Cierra los programas de Linux y de Windows abiertos para instalar {}", x.desc));
    }
    let mut temps = Vec::new();
    let mut r = Ok(());
    for (n, f) in x.files.iter().enumerate() {
        set_step(p, &format!("Descargando {} {} {}", x.name, x.version, place));
        r = download(f.url, x.name, f.size, p, place).and_then(|body| {
            let hex: String = net::sha512::sha512(&body).iter().map(|b| format!("{:02x}", b)).collect();
            if hex != f.sha512 {
                return Err(format!("El archivo descargado de {} no es el esperado: no se instala", x.name));
            }
            let lp = format!("/var/tmp/{}-{}", x.name, n);
            temps.push(lp.clone());
            fs::write_file_shared(&host_path(&lp), Arc::new(body)).map_err(String::from)
        });
        if r.is_err() {
            break;
        }
    }
    if r.is_ok() {
        set_step(p, &format!("Instalando {} {}", x.name, place));
        let _ = fs::remove(&host_path(x.dir));
        let mut args = vec![String::from("-c"), format!("busybox mkdir -p {0} && cd {0} && {1}", x.dir, x.unpack), String::from("sh")];
        args.extend(temps.iter().cloned());
        r = match linux::run(&RunRequest {
            program: String::from("/bin/sh"),
            args,
            env: Vec::new(),
            stdin: Vec::new(),
            cwd: String::from("/"),
            budget_ms: 300_000,
            heap_mb: 0,
            own_memory: false,
        }) {
            Ok(o) if o.code == 0 => Ok(()),
            Ok(o) => Err(format!("No se pudo descomprimir {}: {}", x.name, o.output.lines().last().unwrap_or(""))),
            Err(e) => Err(e),
        };
    }
    for t in &temps {
        let _ = fs::remove(&host_path(t));
    }
    if r.is_err() {
        let _ = fs::remove(&host_path(x.dir));
        return r;
    }
    // Its folder is its own: removing the package removes it whole.
    let _ = fs::write_file(&files_list_path(x.name), x.dir.as_bytes());
    Ok(())
}

/// Installs a package with its dependencies.
pub fn install(name: &str, p: &ProgressCell) -> Result<String, String> {
    bootstrap();
    let idx = match index() {
        Some(i) => i,
        None => refresh_index(&|s| set_step(p, s))?,
    };
    if outdated() {
        upgrade(p)?;
        p.lock().done = 0;
    }
    let mut inst = installed();
    if inst.is_empty() {
        let _ = fs::write_file(&release_file(), release().as_bytes());
    }
    let plan = idx.plan(name, &inst)?;
    if plan.is_empty() {
        return Ok(format!("{} ya está instalado", name));
    }
    let _ = finish_pending();
    let notes = put_all(&idx, &plan, &mut inst, p)?;
    let mut msg = format!("{} instalado ({} paquetes)", name, plan.len());
    if !notes.is_empty() {
        msg.push_str(&format!("; {}", notes.join("; ")));
    }
    Ok(msg)
}

/// Files that packages had before an upgrade and may no longer have (see [`upgrade`]).
fn old_files_path() -> String {
    format!("{}/old-files", linux::state_dir())
}

/// Brings every installed package to the version on offer, of the same Alpine release or of a
/// newer one, then takes away the files and packages that no longer exist. If it is cut, the
/// next one goes on from there.
pub fn upgrade(p: &ProgressCell) -> Result<String, String> {
    if linux::session().is_some_and(|s| s.1) {
        return Err(String::from("Cierra antes los programas de Linux y de Windows: se van a actualizar sus archivos"));
    }
    bootstrap();
    let mut inst = installed();
    if inst.is_empty() {
        return Ok(String::from("No hay paquetes instalados"));
    }
    let idx = refresh_index(&|s| set_step(p, s))?;
    let _ = finish_pending();
    // What is installed and what its new version needs, dependencies first.
    let mut done: BTreeMap<String, String> = BTreeMap::new();
    let mut order = Vec::new();
    for name in inst.keys().filter(|n| idx.get(n).is_some()) {
        for i in idx.plan(name, &done)? {
            done.insert(idx.pkgs[i].name.clone(), String::new());
            order.push(i);
        }
    }
    let gone: Vec<String> = inst.keys().filter(|n| !done.contains_key(*n)).cloned().collect();
    order.retain(|&i| inst.get(&idx.pkgs[i].name) != Some(&idx.pkgs[i].version));
    if order.is_empty() && gone.is_empty() && !fs::exists(&old_files_path()) {
        let _ = fs::write_file(&release_file(), release().as_bytes());
        return Ok(String::from("Todo está actualizado"));
    }
    // Their files, noted before the lists change.
    let mut old: BTreeSet<String> = fs::read_to_string(&old_files_path()).unwrap_or_default().lines().map(String::from).collect();
    for n in order.iter().map(|&i| &idx.pkgs[i].name).chain(&gone) {
        old.extend(fs::read_to_string(&files_list_path(n)).unwrap_or_default().lines().map(String::from));
    }
    fs::write_file(&old_files_path(), old.iter().cloned().collect::<Vec<_>>().join("\n").as_bytes()).map_err(String::from)?;
    let notes = put_all(&idx, &order, &mut inst, p)?;
    set_step(p, "Quitando lo que ya no se usa");
    for n in &gone {
        inst.remove(n);
        let _ = fs::remove(&files_list_path(n));
        for k in ["trigger", "triggers", "post-install"] {
            let _ = fs::remove(&format!("{}/{}.{}", scripts_dir(), n, k));
        }
    }
    for n in inst.keys() {
        for l in fs::read_to_string(&files_list_path(n)).unwrap_or_default().lines() {
            old.remove(l);
        }
    }
    let mut links = linux::load_links();
    for lp in old.iter().filter(|l| !l.is_empty()) {
        // Settings stay, as Alpine does.
        if !lp.starts_with("/etc/") && links.remove(lp).is_none() {
            let _ = fs::remove(&host_path(lp));
        }
    }
    linux::save_links(&links);
    save_installed(&inst);
    let _ = fs::write_file(&release_file(), release().as_bytes());
    let _ = fs::remove(&old_files_path());
    persist::mark_dirty();
    let mut msg = format!("{} paquetes actualizados, {} retirados", order.len(), gone.len());
    if !notes.is_empty() {
        msg.push_str(&format!("; {}", notes.join("; ")));
    }
    Ok(msg)
}

/// Downloads and unpacks the packages of `plan`, in order, then runs their scripts. Returns
/// notes about scripts that failed.
fn put_all(idx: &Index, plan: &[usize], inst: &mut BTreeMap<String, String>, p: &ProgressCell) -> Result<Vec<String>, String> {
    p.lock().total = plan.len();
    // Until its scripts have run, the installation is pending: if it is cut (the system
    // goes off before saving them), the next run finishes it (see finish_pending).
    let _ = fs::mkdir(&host_path("/lib/apk"));
    let _ = fs::mkdir(&scripts_dir());
    let _ = fs::remove(&scripts_ok_path());
    let names: Vec<&str> = plan.iter().map(|&i| idx.pkgs[i].name.as_str()).collect();
    let _ = fs::write_file(&pending_path(), names.join("\n").as_bytes());
    let mut links = linux::load_links();
    let mut posts: Vec<(String, Vec<u8>)> = Vec::new();
    let mut written_all: Vec<String> = Vec::new();
    for (n, &i) in plan.iter().enumerate() {
        let pkg = &idx.pkgs[i];
        if pkg.repo == EXTRA_REPO {
            // Its links and those of the packages before it are saved already.
            install_extra(&pkg.name, p, &format!("({}/{})", n + 1, plan.len()))?;
            inst.insert(pkg.name.clone(), pkg.version.clone());
            save_installed(inst);
            p.lock().done = n + 1;
            continue;
        }
        set_step(p, &format!("Descargando {} {} ({}/{})", pkg.name, pkg.version, n + 1, plan.len()));
        let url = format!("{}/x86_64/{}-{}.apk", repo_url(pkg.repo), pkg.name, pkg.version);
        let body = download(&url, &pkg.name, pkg.size, p, &format!("({}/{})", n + 1, plan.len()))?;
        set_step(p, &format!("Instalando {} ({}/{})", pkg.name, n + 1, plan.len()));
        let (files, ctl) = unpack_apk(body, &mut links).map_err(|e| format!("{}: {}", pkg.name, e))?;
        let _ = fs::write_file(&files_list_path(&pkg.name), files.join("\n").as_bytes());
        save_control(&pkg.name, &ctl);
        if let Some(sc) = ctl.post_install {
            let _ = fs::write_file(&format!("{}/{}.post-install", scripts_dir(), pkg.name), &sc);
            posts.push((pkg.name.clone(), sc));
        }
        written_all.extend(files);
        inst.insert(pkg.name.clone(), pkg.version.clone());
        save_installed(inst);
        linux::save_links(&links);
        p.lock().done = n + 1;
    }
    linux::save_links(&links);
    set_step(p, "Ejecutando los scripts de los paquetes");
    let notes = run_scripts(&posts, &written_all, inst);
    let _ = fs::remove(&pending_path());
    let _ = fs::write_file(&scripts_ok_path(), b"1");
    persist::mark_dirty();
    Ok(notes)
}

/// Install scripts and triggers of a package (from its control archive).
#[derive(Default)]
struct Control {
    post_install: Option<Vec<u8>>,
    trigger: Option<Vec<u8>>,
    /// Directory patterns that fire the trigger (`/usr/share/fonts/*`…).
    triggers: Vec<String>,
}

fn scripts_dir() -> String {
    host_path("/lib/apk/soli")
}

fn pending_path() -> String {
    format!("{}/pendiente", scripts_dir())
}

fn scripts_ok_path() -> String {
    format!("{}/scripts-ok", scripts_dir())
}

/// Directories that exist and match a trigger pattern (`*` within one segment).
fn trigger_dirs(pat: &str) -> Vec<String> {
    if !pat.starts_with('/') {
        return Vec::new();
    }
    let mut out = vec![String::from("/")];
    for seg in pat.split('/').filter(|s| !s.is_empty()) {
        let mut next = Vec::new();
        for d in &out {
            let base = if d == "/" { String::new() } else { d.clone() };
            if seg.contains('*') {
                if let Ok(es) = fs::list_dir(&host_path(d)) {
                    for e in es {
                        if e.is_dir && glob_match(seg, &e.name) {
                            next.push(format!("{}/{}", base, e.name));
                        }
                    }
                }
            } else {
                let c = format!("{}/{}", base, seg);
                if fs::is_dir(&host_path(&c)) {
                    next.push(c);
                }
            }
        }
        out = next;
    }
    out
}

/// Finishes an installation that was cut before its scripts ran: the post-install scripts
/// of its packages, then every trigger (font and icon caches, gdk-pixbuf loaders, the MIME
/// database…). Also runs the triggers once on systems installed before this was tracked.
/// Returns notes about scripts that failed.
pub fn finish_pending() -> Vec<String> {
    let pending = fs::read_to_string(&pending_path()).ok();
    if pending.is_none() && fs::exists(&scripts_ok_path()) {
        return Vec::new();
    }
    let inst = installed();
    if inst.is_empty() {
        return Vec::new();
    }
    if !fs::exists(&host_path("/bin/sh")) && !linux::load_links().contains_key("/bin/sh") {
        return Vec::new();
    }
    orbyt_kernel::serial_println!("[SOLI] terminando una instalación pendiente");
    let mut notes = Vec::new();
    for name in pending.as_deref().unwrap_or("").lines().map(str::trim).filter(|n| !n.is_empty() && *n != "busybox") {
        if !inst.contains_key(name) {
            continue;
        }
        if let Ok(sc) = fs::read_file(&format!("{}/{}.post-install", scripts_dir(), name)) {
            notes.extend(run_script(name, "post-install", &sc, &[]));
        }
    }
    for name in inst.keys() {
        let Ok(pats) = fs::read_to_string(&format!("{}/{}.triggers", scripts_dir(), name)) else { continue };
        let dirs: Vec<String> = pats.lines().flat_map(|p| trigger_dirs(p.trim())).collect();
        if !dirs.is_empty() {
            notes.extend(run_script(name, "trigger", &[], &dirs));
        }
    }
    let _ = fs::remove(&pending_path());
    let _ = fs::write_file(&scripts_ok_path(), b"1");
    persist::mark_dirty();
    notes
}

fn save_control(name: &str, c: &Control) {
    if let Some(t) = &c.trigger {
        let _ = fs::mkdir(&host_path("/lib/apk"));
        let _ = fs::mkdir(&scripts_dir());
        let _ = fs::write_file(&format!("{}/{}.trigger", scripts_dir(), name), t);
        let _ = fs::write_file(&format!("{}/{}.triggers", scripts_dir(), name), c.triggers.join("\n").as_bytes());
    }
}

/// `*` matches within one path segment.
fn glob_match(pat: &str, s: &str) -> bool {
    let (p, t) = (pat.as_bytes(), s.as_bytes());
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == t[ti] || p[pi] == b'?') {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star {
            if t[mark] == b'/' {
                return false;
            }
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

fn run_script(name: &str, kind: &str, script: &[u8], args: &[String]) -> Option<String> {
    let lp = format!("/lib/apk/soli/{}.{}", name, kind);
    let _ = fs::mkdir(&host_path("/lib/apk"));
    let _ = fs::mkdir(&scripts_dir());
    if kind != "trigger" {
        let _ = fs::write_file(&host_path(&lp), script);
    }
    let mut a = vec![lp];
    a.extend(args.iter().cloned());
    match linux::run(&RunRequest {
        program: String::from("/bin/sh"),
        args: a,
        env: Vec::new(),
        stdin: Vec::new(),
        cwd: String::from("/"),
        budget_ms: 180_000,
        heap_mb: 0,
        own_memory: false,
    }) {
        Ok(r) if r.code == 0 => None,
        Ok(r) => Some(format!("el script {} de {} terminó con código {}", kind, name, r.code)),
        Err(e) => Some(format!("no se pudo ejecutar el script {} de {}: {}", kind, name, e)),
    }
}

/// Runs the new packages' post-install scripts, then the triggers whose directories
/// received files (font caches, gdk-pixbuf loaders, MIME and icon databases…), natively.
fn run_scripts(posts: &[(String, Vec<u8>)], written: &[String], inst: &BTreeMap<String, String>) -> Vec<String> {
    let mut notes = Vec::new();
    if !fs::exists(&host_path("/bin/sh")) && !linux::load_links().contains_key("/bin/sh") {
        if posts.iter().any(|(n, _)| n != "busybox") {
            notes.push(String::from("sin /bin/sh, los scripts de instalación no se ejecutaron (instala busybox)"));
        }
        return notes;
    }
    for (name, sc) in posts {
        if name == "busybox" {
            continue; // its links come from ensure_busybox_links
        }
        notes.extend(run_script(name, "post-install", sc, &[]));
    }
    // Every directory that received files, and the directories above it.
    let mut dirs: BTreeSet<&str> = BTreeSet::new();
    for f in written {
        let mut d = parent(f);
        while d != "/" && dirs.insert(d) {
            d = parent(d);
        }
    }
    for name in inst.keys() {
        let Ok(pats) = fs::read_to_string(&format!("{}/{}.triggers", scripts_dir(), name)) else { continue };
        let hits: Vec<String> = dirs.iter().filter(|d| pats.lines().any(|p| glob_match(p.trim(), d))).map(|d| d.to_string()).collect();
        if !hits.is_empty() {
            notes.extend(run_script(name, "trigger", &[], &hits));
        }
    }
    notes
}

/// Unpacks an Alpine `.apk` (gzip members holding tar archives). Returns the paths written.
fn unpack_apk(apk: Vec<u8>, links: &mut BTreeMap<String, String>) -> Result<(Vec<String>, Control), String> {
    let members = orbyt_gfx::png::gunzip_members(&apk).map_err(String::from)?;
    drop(apk);
    let mut written = Vec::new();
    let mut ctl = Control::default();
    let mut by_path: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for m in &members {
        for e in tar_entries(m) {
            let rel = e.path.trim_start_matches("./").trim_end_matches('/');
            match rel {
                ".post-install" => ctl.post_install = Some(e.data.to_vec()),
                ".trigger" => ctl.trigger = Some(e.data.to_vec()),
                ".PKGINFO" => {
                    for l in String::from_utf8_lossy(e.data).lines() {
                        if let Some(v) = l.strip_prefix("triggers = ") {
                            ctl.triggers.extend(v.split_whitespace().map(String::from));
                        }
                    }
                }
                _ => {}
            }
            if rel.is_empty() || rel.starts_with('.') {
                continue; // .PKGINFO, .SIGN.*, install scripts
            }
            let lp = format!("/{}", rel);
            let hp = host_path(&lp);
            match e.kind {
                b'5' => {
                    let _ = fs::mkdir(&hp);
                }
                b'2' => {
                    let _ = fs::mkdir(&host_path(parent(&lp)));
                    links.insert(lp.clone(), e.link.clone());
                    written.push(lp);
                }
                b'1' => {
                    let target = format!("/{}", e.link.trim_start_matches("./"));
                    if let Some(d) = by_path.get(&target) {
                        let d = d.clone();
                        fs::write_file(&hp, &d).map_err(String::from)?;
                        written.push(lp);
                    }
                }
                b'0' | b'7' => {
                    links.remove(&lp);
                    fs::write_file(&hp, e.data).map_err(|err| format!("{}: {}", lp, err))?;
                    if e.data.len() < 4 * 1024 * 1024 {
                        by_path.insert(lp.clone(), e.data.to_vec());
                    }
                    written.push(lp);
                }
                _ => {}
            }
        }
    }
    Ok((written, ctl))
}

fn parent(p: &str) -> &str {
    match p.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &p[..i],
    }
}

/// Alpine creates busybox's commands (`/bin/ls` → busybox …) in an install script: ask the
/// installed busybox itself for its list, running it natively.
/// Must run on the desktop thread (user programs run there). Returns true if it added links.
pub fn ensure_busybox_links() -> bool {
    if !installed().contains_key("busybox") {
        return false;
    }
    let mut links = linux::load_links();
    if links.contains_key("/bin/ls") {
        return false;
    }
    busybox_links(&mut links);
    linux::save_links(&links);
    true
}

fn busybox_links(links: &mut BTreeMap<String, String>) {
    let req = RunRequest {
        program: String::from("/bin/busybox"),
        args: Vec::from([String::from("--list-full")]),
        env: Vec::new(),
        stdin: Vec::new(),
        cwd: String::from("/"),
        budget_ms: 10_000,
        heap_mb: 64,
        own_memory: false,
    };
    let list = match linux::run(&req) {
        Ok(r) if r.code == 0 && !r.output.is_empty() => r.output,
        _ => String::from(
            "bin/sh\nbin/ls\nbin/cat\nbin/echo\nbin/mkdir\nbin/rm\nbin/cp\nbin/mv\nbin/pwd\nbin/uname\nbin/date\nbin/grep\nbin/sed\nusr/bin/wc\nusr/bin/head\nusr/bin/tail\nusr/bin/env\nusr/bin/whoami\nusr/bin/seq\nusr/bin/sort\nusr/bin/uniq\nusr/bin/tr\nusr/bin/cut\nusr/bin/basename\nusr/bin/dirname\nusr/bin/yes\nusr/bin/expr\nusr/bin/md5sum\nusr/bin/sha256sum\nusr/bin/awk\nbin/sleep\nbin/touch\nbin/true\nbin/false\nusr/bin/find\nusr/bin/xargs\nusr/bin/hexdump\nbin/ln\nbin/df\nusr/bin/free\nusr/bin/du\nbin/hostname\nusr/bin/printf\nusr/bin/test\nusr/bin/[\nusr/bin/factor\nusr/bin/cal\nusr/bin/vi\nbin/ash\n",
        ),
    };
    for l in list.lines() {
        let l = l.trim().trim_start_matches('/');
        if l.is_empty() || l == "bin/busybox" {
            continue;
        }
        let lp = format!("/{}", l);
        if !fs::exists(&host_path(&lp)) && !links.contains_key(&lp) {
            links.insert(lp, String::from("/bin/busybox"));
        }
    }
}

/// Removes an installed package's files.
pub fn uninstall(name: &str) -> Result<(), String> {
    let mut inst = installed();
    if inst.remove(name).is_none() {
        return Err(format!("{} no está instalado", name));
    }
    let mut links = linux::load_links();
    if let Ok(list) = fs::read_to_string(&files_list_path(name)) {
        for lp in list.lines() {
            if links.remove(lp).is_none() {
                let _ = fs::remove(&host_path(lp));
            }
        }
    }
    if name == "busybox" {
        links.retain(|_, t| t != "/bin/busybox");
    }
    let _ = fs::remove(&files_list_path(name));
    linux::save_links(&links);
    save_installed(&inst);
    persist::mark_dirty();
    Ok(())
}

/// Commands a package installed (files and links under bin directories).
pub fn commands_of(name: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(list) = fs::read_to_string(&files_list_path(name)) {
        for lp in list.lines() {
            if lp.starts_with("/bin/") || lp.starts_with("/usr/bin/") || lp.starts_with("/sbin/") || lp.starts_with("/usr/sbin/") {
                if let Some(n) = lp.rsplit('/').next() {
                    out.push(n.to_string());
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

// ───────────────────────── Running ─────────────────────────

/// Splits a command line into words (quotes '…' and "…", backslash escapes).
pub fn split_command(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut q: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (q, c) {
            (Some(qc), c) if c == qc => q = None,
            (Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                q = Some(c);
                has = true;
            }
            (None, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    has = true;
                }
            }
            (None, c) if c.is_whitespace() => {
                if has || !cur.is_empty() {
                    out.push(core::mem::take(&mut cur));
                    has = false;
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if has || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Runs a command line natively. `stdin` is what the program reads.
pub fn run_line(line: &str, stdin: &str, cwd: &str) -> Result<RunResult, String> {
    let mut words = split_command(line);
    if words.is_empty() {
        return Err(String::from("Escribe una orden de Linux, por ejemplo: busybox uname -a"));
    }
    let mut env = Vec::new();
    while words.len() > 1 && words[0].contains('=') && !words[0].starts_with('=') && !words[0].contains('/') {
        env.push(words.remove(0));
    }
    let program = words.remove(0);
    linux::run(&RunRequest {
        program,
        args: words,
        env,
        stdin: stdin.as_bytes().to_vec(),
        cwd: String::from(cwd),
        budget_ms: if line.contains("wine") { option_env!("ORBYT_TK_BUDGET").and_then(|v| v.parse().ok()).unwrap_or(300_000) } else { 20_000 },
        heap_mb: 0,
        own_memory: option_env!("ORBYT_TK_OWN").is_some() || line.contains("wine"),
    })
}

/// Removes terminal escape sequences (colors, cursor moves) from program output.
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '\u{1b}' {
            if it.peek() == Some(&'[') {
                it.next();
                while let Some(&n) = it.peek() {
                    it.next();
                    if ('@'..='~').contains(&n) {
                        break;
                    }
                }
            } else {
                it.next();
            }
            continue;
        }
        if c == '\r' {
            continue;
        }
        out.push(c);
    }
    out
}

/// Featured packages shown before searching: (name, why).
pub const FEATURED: [(&str, &str); 10] = [
    ("chromium", "Navegador Chromium (gráfico: ver Soli)"),
    ("python3", "Python 3, con hilos"),
    ("busybox", "Más de 300 utilidades UNIX en un binario"),
    ("lua5.4", "Lenguaje Lua 5.4"),
    ("bash", "La shell GNU Bash"),
    ("jq", "Procesador de JSON"),
    ("figlet", "Rótulos con letras ASCII grandes"),
    ("sqlite", "Base de datos SQLite 3"),
    ("bc", "Calculadora de precisión arbitraria"),
    ("tree", "Muestra directorios en árbol"),
];

/// Boot-time self test, compiled in only with `ORBYT_TK_SELFTEST=1` set at build time:
/// installs real Alpine packages and runs them natively, logging to the serial port.
pub fn selftest() {
    use orbyt_kernel::serial_println;
    crate::init();
    serial_println!("[TKTEST] inicio");
    if !net::dhcp_acquired() {
        match net::dhcp_acquire(5000) {
            Some(cfg) => serial_println!("[TKTEST] DHCP {}", net::format_ip(cfg.ip)),
            None => serial_println!("[TKTEST] DHCP falló"),
        }
    }
    let progress: ProgressCell = Arc::new(SpinLock::new(Progress::default()));
    let pkgs = option_env!("ORBYT_TK_PKGS").unwrap_or("busybox lua5.4");
    for name in pkgs.split_whitespace() {
        let t0 = orbyt_kernel::timer::uptime_ms();
        match if name == "upgrade" { upgrade(&progress) } else { install(name, &progress) } {
            Ok(m) => serial_println!("[TKTEST] instalar {}: OK {} ({} ms)", name, m, orbyt_kernel::timer::uptime_ms() - t0),
            Err(e) => serial_println!("[TKTEST] instalar {}: ERROR {}", name, e),
        }
    }
    serial_println!("[TKTEST] busybox links: {}", ensure_busybox_links());
    let cmds = option_env!("ORBYT_TK_CMDS").unwrap_or(
        "busybox echo hola desde linux@@uname -a@@ls -la /bin@@cat /etc/os-release@@sh -c 'echo $((6*7)); pwd'@@lua5.4 -e 'print(\"Lua \" .. _VERSION .. \" en OrbytOS\", 2^10)'@@wc -l /proc/cpuinfo@@date",
    );
    for c in cmds.split("@@") {
        serial_println!("[TKTEST] $ {}", c);
        match run_line(c, "", "/root") {
            Ok(r) => {
                for l in strip_ansi(&r.output).lines().take(40) {
                    serial_println!("[TKTEST]   {}", l);
                }
                serial_println!("[TKTEST]   -> codigo {} {} ms fallo={:?} faltan={:?}", r.code, r.ms, r.fault, r.missing);
            }
            Err(e) => serial_println!("[TKTEST]   -> ERROR {}", e),
        }
    }
    if option_env!("ORBYT_TK_SCRIPT").is_some() {
        // The script ends the test (see wsoli::selftest).
    } else if option_env!("ORBYT_TK_KEEP").is_some() {
        // Keep what was installed on the test disk: end once the desktop has saved it.
        orbyt_kernel::persist::mark_dirty();
        orbyt_kernel::persist::request_save_now();
        let _ = thread::spawn("tktest-guardar", || {
            let t0 = orbyt_kernel::timer::uptime_ms();
            let past = |ms: u64| orbyt_kernel::timer::uptime_ms() - t0 > ms;
            while !orbyt_kernel::persist::is_saving() && !past(20_000) {
                thread::sleep_ms(5);
            }
            while orbyt_kernel::persist::is_saving() && !past(90_000) {
                thread::sleep_ms(50);
            }
            serial_println!("[TKTEST] guardado en {} ms", orbyt_kernel::timer::uptime_ms() - t0);
            serial_println!("[TKTEST] fin");
        });
    } else if option_env!("ORBYT_TK_GUI").is_none() {
        serial_println!("[TKTEST] fin");
    }
}

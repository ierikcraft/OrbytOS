//! A session bus (D-Bus) inside Soli: just the desktop services programs look for, answered
//! by OrbytOS. `org.freedesktop.Notifications` shows notifications in Notification Center and
//! `org.freedesktop.FileManager1` shows files in the Explorer. Programs cannot reach each
//! other through it.

use super::*;
use kits::Kit;

pub(crate) const SOCKET: &str = "/run/soli/bus";

struct Client {
    rx: Rc<RefCell<Chan>>,
    tx: Rc<RefCell<Chan>>,
    buf: Vec<u8>,
    /// Past the text part of the protocol.
    ready: bool,
    id: u32,
    who: String,
}

static mut CLIENTS: Vec<Client> = Vec::new();
static mut NEXT: u32 = 1;
static mut SERIAL: u32 = 1;

const NAMES: [&str; 3] = ["org.freedesktop.DBus", "org.freedesktop.Notifications", "org.freedesktop.FileManager1"];

pub(crate) fn reset() {
    g!(CLIENTS).clear();
    let _ = fs::write_file(&host_path(SOCKET), &[]);
}

pub(crate) fn connect(s: &mut UnixSock) -> i64 {
    let (mine, theirs) = (Rc::new(RefCell::new(Chan::default())), Rc::new(RefCell::new(Chan::default())));
    mine.borrow_mut().server = true;
    s.state = UState::Connected(UnixEnd { rx: theirs.clone(), tx: mine.clone() });
    s.peer = Some(String::from(SOCKET));
    let id = g!(NEXT);
    *id += 1;
    g!(CLIENTS).push(Client { rx: mine, tx: theirs, buf: Vec::new(), ready: false, id: *id, who: kits::who() });
    0
}

/// Serves what arrived. Called often by the scheduler.
pub(crate) fn tick() {
    let cs = g!(CLIENTS);
    cs.retain_mut(|c| {
        let closed = {
            let mut rx = c.rx.borrow_mut();
            while let Some(m) = rx.q.pop_front() {
                rx.bytes -= m.data.len();
                c.buf.extend_from_slice(&m.data);
            }
            rx.writer_closed
        };
        let ok = c.serve();
        if closed || !ok {
            c.tx.borrow_mut().writer_closed = true;
            c.rx.borrow_mut().reader_closed = true;
            push_wake(KEY_POLL);
            return false;
        }
        true
    });
}

/// Body or header being written.
#[derive(Default)]
struct W(Vec<u8>);

impl W {
    fn pad(&mut self, n: usize) {
        while self.0.len() % n != 0 {
            self.0.push(0);
        }
    }
    fn u(&mut self, v: u32) {
        self.pad(4);
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn s(&mut self, v: &str) {
        self.u(v.len() as u32);
        self.0.extend_from_slice(v.as_bytes());
        self.0.push(0);
    }
    fn g(&mut self, v: &str) {
        self.0.push(v.len() as u8);
        self.0.extend_from_slice(v.as_bytes());
        self.0.push(0);
    }
    fn list(&mut self, v: &[&str]) {
        self.u(0);
        let at = self.0.len();
        for s in v {
            self.s(s);
        }
        let n = (self.0.len() - at) as u32;
        self.0[at - 4..at].copy_from_slice(&n.to_le_bytes());
    }
}

struct R<'a>(&'a [u8], usize);

impl R<'_> {
    fn pad(&mut self, n: usize) {
        self.1 = self.1.div_ceil(n) * n;
    }
    fn b(&mut self) -> Option<u8> {
        self.1 += 1;
        self.0.get(self.1 - 1).copied()
    }
    fn u(&mut self) -> Option<u32> {
        self.pad(4);
        self.1 += 4;
        Some(u32::from_le_bytes(self.0.get(self.1 - 4..self.1)?.try_into().ok()?))
    }
    fn text(&mut self, n: usize) -> Option<String> {
        let v = self.0.get(self.1..self.1.checked_add(n)?)?;
        self.1 += n + 1;
        Some(String::from_utf8_lossy(v).to_string())
    }
    fn s(&mut self) -> Option<String> {
        let n = self.u()? as usize;
        self.text(n)
    }
    fn list(&mut self) -> Option<Vec<String>> {
        let end = self.u()? as usize + self.1;
        let mut v = Vec::new();
        while self.1 < end && v.len() < 256 {
            v.push(self.s()?);
        }
        Some(v)
    }
}

/// The parts of a message's header that matter here.
#[derive(Default)]
struct Head {
    serial: u32,
    iface: String,
    member: String,
    dest: String,
}

fn head(m: &[u8]) -> Option<Head> {
    let mut h = Head { serial: u32::from_le_bytes(m[8..12].try_into().ok()?), ..Default::default() };
    let mut r = R(m, 12);
    let end = r.u()? as usize + 16;
    while r.1 < end {
        r.pad(8);
        let code = r.b()?;
        let n = r.b()? as usize;
        let sig = r.text(n)?;
        match sig.as_str() {
            "s" | "o" => {
                let v = r.s()?;
                match code {
                    2 => h.iface = v,
                    3 => h.member = v,
                    6 => h.dest = v,
                    _ => {}
                }
            }
            "g" => {
                let n = r.b()? as usize;
                r.text(n)?;
            }
            "u" => {
                r.u()?;
            }
            _ => return None,
        }
    }
    Some(h)
}

impl Client {
    fn raw(&self, data: Vec<u8>) {
        let mut t = self.tx.borrow_mut();
        t.bytes += data.len();
        t.q.push_back(Msg { data, fds: Vec::new(), from: None, pid: 1 });
        push_wake(KEY_POLL);
    }

    fn name(&self) -> String {
        format!(":1.{}", self.id)
    }

    /// `kind`: 2 an answer, 3 an error (`name`), 4 a signal (`name`: its interface; `member`).
    fn send(&self, kind: u8, to: u32, name: &str, member: &str, from: &str, sig: &str, body: W) {
        let n = g!(SERIAL);
        *n += 1;
        let mut w = W(vec![b'l', kind, 1, 1]);
        w.u(body.0.len() as u32);
        w.u(*n);
        w.u(0);
        let text = |w: &mut W, code: u8, t: &str, v: &str| {
            if !v.is_empty() {
                w.pad(8);
                w.0.push(code);
                w.g(t);
                if t == "g" { w.g(v) } else { w.s(v) }
            }
        };
        if kind == 4 {
            text(&mut w, 1, "o", "/org/freedesktop/DBus");
            text(&mut w, 2, "s", name);
            text(&mut w, 3, "s", member);
        } else {
            w.pad(8);
            w.0.push(5);
            w.g("u");
            w.u(to);
            if kind == 3 {
                text(&mut w, 4, "s", name);
            }
        }
        text(&mut w, 6, "s", &self.name());
        text(&mut w, 7, "s", from);
        text(&mut w, 8, "g", sig);
        let len = (w.0.len() - 16) as u32;
        w.0[12..16].copy_from_slice(&len.to_le_bytes());
        w.pad(8);
        w.0.extend_from_slice(&body.0);
        self.raw(w.0);
    }

    /// Handles everything complete in `buf`. False: it does not speak D-Bus.
    fn serve(&mut self) -> bool {
        while !self.ready {
            if self.buf.first() == Some(&0) {
                self.buf.remove(0);
            }
            let Some(i) = self.buf.iter().position(|&b| b == b'\n') else { return self.buf.len() < 4096 };
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            let line = String::from_utf8_lossy(&line).trim().to_string();
            const OK: &str = "OK 6f726279746f73736f6c696275733031\r\n";
            let words: Vec<&str> = line.split(' ').collect();
            if option_env!("ORBYT_TK_SELFTEST").is_some() {
                orbyt_kernel::serial_println!("[TKTEST] D-Bus {} {}: {}", self.id, self.who, line);
            }
            let say = match (words[0], words.len()) {
                ("BEGIN", _) => {
                    self.ready = true;
                    continue;
                }
                ("AUTH", 3) if words[1] == "EXTERNAL" => OK,
                ("AUTH", 2) if words[1] == "EXTERNAL" => "DATA\r\n",
                ("DATA", _) => OK,
                ("AUTH", _) => "REJECTED EXTERNAL\r\n",
                _ => "ERROR\r\n",
            };
            self.raw(say.as_bytes().to_vec());
        }
        while self.buf.len() >= 16 {
            if self.buf[0] != b'l' {
                return false;
            }
            let at = |o: usize| u32::from_le_bytes(self.buf[o..o + 4].try_into().unwrap()) as usize;
            let body = (16usize.saturating_add(at(12))).div_ceil(8) * 8;
            let Some(all) = body.checked_add(at(4)).filter(|&n| n <= 8 << 20) else { return false };
            if self.buf.len() < all {
                break;
            }
            let m: Vec<u8> = self.buf.drain(..all).collect();
            let Some(h) = head(&m) else { return false };
            if m[1] == 1 {
                self.call(&h, &m[body..], m[2] & 1 == 0);
            }
        }
        true
    }

    fn call(&mut self, h: &Head, body: &[u8], wants: bool) {
        if option_env!("ORBYT_TK_SELFTEST").is_some() {
            orbyt_kernel::serial_println!("[TKTEST] D-Bus {} {}: {} {}.{}", self.id, self.who, h.dest, h.iface, h.member);
        }
        let mut r = R(body, 0);
        let mut w = W::default();
        let mut sig = "";
        let from = h.dest.clone();
        match (h.dest.as_str(), h.member.as_str()) {
            (_, "Ping") => {}
            ("org.freedesktop.DBus", "Hello") => {
                w.s(&self.name());
                sig = "s";
            }
            ("org.freedesktop.DBus", "RequestName" | "ReleaseName") => {
                w.u(1);
                sig = "u";
            }
            ("org.freedesktop.DBus", "AddMatch" | "RemoveMatch") => {}
            ("org.freedesktop.DBus", "NameHasOwner") => {
                w.u(r.s().is_some_and(|n| NAMES.contains(&n.as_str()) || n == self.name()) as u32);
                sig = "b";
            }
            ("org.freedesktop.DBus", "GetNameOwner") => match r.s() {
                Some(n) if NAMES.contains(&n.as_str()) || n == self.name() => {
                    w.s(&n);
                    sig = "s";
                }
                _ => return self.refuse(h, wants, "org.freedesktop.DBus.Error.NameHasNoOwner"),
            },
            ("org.freedesktop.DBus", "StartServiceByName") => match r.s() {
                Some(n) if NAMES.contains(&n.as_str()) => {
                    w.u(2); // it runs already
                    sig = "u";
                }
                _ => return self.refuse(h, wants, "org.freedesktop.DBus.Error.ServiceUnknown"),
            },
            ("org.freedesktop.DBus", "ListNames" | "ListActivatableNames") => {
                w.list(&NAMES);
                sig = "as";
            }
            ("org.freedesktop.DBus", "GetId") => {
                w.s("6f726279746f73736f6c696275733031");
                sig = "s";
            }
            ("org.freedesktop.Notifications", "GetCapabilities") => {
                // Chromium only sends its notifications here if both are there.
                w.list(&["body", "actions"]);
                sig = "as";
            }
            ("org.freedesktop.Notifications", "GetServerInformation") => {
                for t in ["NotificationKit", "OrbytOS", "1.0", "1.2"] {
                    w.s(t);
                }
                sig = "ssss";
            }
            ("org.freedesktop.Notifications", "Notify") => {
                let (app, old, _icon, title, text) = (r.s(), r.u(), r.s(), r.s(), r.s());
                let app = app.filter(|a| !a.is_empty()).unwrap_or_else(|| self.who.clone());
                kits::notify(&app, &title.unwrap_or_default(), &text.unwrap_or_default());
                w.u(match old {
                    Some(n) if n != 0 => n,
                    _ => new_id() as u32,
                });
                sig = "u";
            }
            ("org.freedesktop.Notifications", "CloseNotification") => {}
            ("org.freedesktop.FileManager1", "ShowItems" | "ShowFolders" | "ShowItemProperties") => {
                for u in r.list().unwrap_or_default().iter().take(1) {
                    // The folder a file is in.
                    let folder = if h.member == "ShowFolders" { u.as_str() } else { u.rfind('/').map(|i| &u[..i]).unwrap_or(u) };
                    kits::open(folder);
                }
            }
            _ => return self.refuse(h, wants, "org.freedesktop.DBus.Error.ServiceUnknown"),
        }
        if wants {
            self.send(2, h.serial, "", "", &from, sig, w);
        }
        if h.member == "Hello" {
            let mut w = W::default();
            w.s(&self.name());
            self.send(4, 0, "org.freedesktop.DBus", "NameAcquired", "org.freedesktop.DBus", "s", w);
        }
        let _ = (Kit::Notify, &h.iface);
    }

    fn refuse(&self, h: &Head, wants: bool, name: &str) {
        if wants {
            let mut w = W::default();
            w.s("OrbytOS no tiene ese servicio");
            self.send(3, h.serial, name, "", "org.freedesktop.DBus", "s", w);
        }
    }
}

//! The desktop's side of the Kits that Linux and Windows programs use (`soli::kits`):
//! opens what they ask for, shows their notifications, shares the clipboard and has the
//! camera on while one of them looks through it.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use orbyt_kernel::timer;
use soli::kits::{self, Ask};

use crate::apps::{explorer, AppAction};
use crate::notifications::{self, NotifKind};

static CAMERA_ON: AtomicBool = AtomicBool::new(false);
static CAMERA_TRY: AtomicU64 = AtomicU64::new(0);
static CLIP_SEEN: AtomicU64 = AtomicU64::new(0);

/// Called by the desktop's loop. Returns what has to be opened.
pub fn tick() -> Vec<AppAction> {
    let mut out = Vec::new();
    for a in kits::take() {
        match a {
            Ask::Open(what) if what.starts_with("http") => out.push(AppAction::OpenUrl(what)),
            Ask::Open(path) if orbyt_kernel::fs::is_dir(&path) => out.push(AppAction::OpenExplorerDir(path)),
            Ask::Open(path) => out.push(explorer::action_for_file(path)),
            Ask::Notify { app, title, body } => {
                // Clicking one of the browser's brings its window.
                let open = (app == "Chromium").then_some(crate::apps::AppId::Chromium);
                notifications::push_with_action("soli", &app, &title, &body, NotifKind::Info, open, None);
            }
            Ask::Copied(text) => crate::clipboard::set_text(&text),
        }
    }
    camera();
    let now = timer::uptime_ms();
    if now >= CLIP_SEEN.load(Ordering::Relaxed) + 100 {
        CLIP_SEEN.store(now, Ordering::Relaxed);
        let t: String = crate::clipboard::get_text();
        if !t.is_empty() {
            kits::set_clipboard(&t);
        }
    }
    out
}

/// Shares the webcam with OrbytOS's own apps: the last one to leave turns it off.
fn camera() {
    let (want, on) = (kits::camera_wanted(), CAMERA_ON.load(Ordering::Relaxed));
    let now = timer::uptime_ms();
    if want && (!on || !orbyt_kernel::usb::camera::is_streaming()) {
        if now < CAMERA_TRY.load(Ordering::Relaxed) {
            return;
        }
        CAMERA_TRY.store(now + 1500, Ordering::Relaxed);
        if on {
            crate::orbytscript::camera_release();
        }
        CAMERA_ON.store(crate::orbytscript::camera_acquire().is_ok(), Ordering::Relaxed);
    } else if !want && on {
        CAMERA_ON.store(false, Ordering::Relaxed);
        crate::orbytscript::camera_release();
    }
}

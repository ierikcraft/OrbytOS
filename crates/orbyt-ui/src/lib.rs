#![no_std]

extern crate alloc;

pub mod a11y_fx;
pub mod account;
pub mod aero;
pub mod app_host;
pub mod appcheck;
pub mod appcheck_model;
pub mod apps;
pub mod appvault;
pub mod clipboard;
pub mod clipboard_ui;
pub mod cursor_overlay;
pub mod context_menu;
pub mod corevault_ui;
pub mod desktop_icons;
pub mod emojikit;
pub mod glassui;
pub mod liquidkit;
pub mod dock;
pub mod file_picker;
pub mod i18n;
pub mod javakit;
pub mod ai;
pub mod installer;
pub mod json;
pub mod javakit_rt;
pub mod keysafe;
pub mod keysign;
pub mod kitbridge;
pub mod launchpad;
pub mod media_c;
pub mod menubar;
pub mod nethw;
pub mod notifications;
pub mod orbit_engines;
pub mod orbytscript;
pub mod orbytstyle;
pub mod orp;
pub mod osd;
pub mod pdf;
pub mod pocketbase;
pub mod prefs;
pub mod qjs;
pub mod qr;
pub mod rion;
pub mod rion_actions;
pub mod script_engine;
pub mod setup;
pub mod screens;
pub mod spotlight;
pub mod switcher;
pub mod theme;
pub mod reports;
pub mod uninstall;
pub mod updater;
pub mod web;
pub mod widgets;
pub mod hora;
pub mod winapps;
pub mod wm;
pub mod zip;
pub mod zipkit;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use orbyt_gfx::font::{draw_text, measure_text, FontStyle};
use orbyt_gfx::icons::{draw_cursor, draw_orbyt_logo};
use orbyt_gfx::shapes::{fill_rounded_rect, stroke_rounded_rect};
use orbyt_gfx::wallpaper::{render_wallpaper, WallpaperKind};
use orbyt_gfx::{Canvas, Color};
use orbyt_kernel::boot_info::BootInfo;
use orbyt_kernel::ps2::{self, KeyCode, KeyEvent};
use orbyt_kernel::{boot_tasks, fs, persist, splash, power, rtc, serial_println, task, timer};

use crate::apps::{AppAction, AppContext, AppId};
use crate::desktop_icons::DesktopIcons;
use crate::dock::{Dock, DockItem};
use crate::launchpad::Launchpad;
use crate::menubar::{MenuAction, MenuBar};
use crate::rion::RionChat;
use crate::spotlight::Spotlight;
use crate::theme::{AccentColor, Theme, ThemeMode};
use crate::wm::WindowManager;

pub fn run(boot_info: &'static BootInfo) -> ! {
    let w = boot_info.framebuffer.width;
    let h = boot_info.framebuffer.height;
    let stride = boot_info.framebuffer.stride;
    let fmt = boot_info.framebuffer.pixel_format;
    let fb_ptr = boot_info.framebuffer.base as *mut u32;

    // On a PC the kernel has it on screen since the first moment.
    #[cfg(target_arch = "wasm32")]
    splash::start(&boot_info.framebuffer);

    screens::init(boot_info);

    // Self-test builds use the network right away.
    if option_env!("ORBYT_UPDATE_SELFTEST").is_some()
        || option_env!("ORBYT_TK_SELFTEST").is_some()
        || option_env!("ORBYT_AI_SELFTEST").is_some()
    {
        boot_tasks::wait(boot_tasks::NETWORK);
    }

    // The stick that installs OrbytOS on a PC does only that.
    if orbyt_kernel::install::requested() {
        installer::run(boot_info);
    }

    media_c::init();
    updater::on_boot();
    if option_env!("ORBYT_UPDATE_SELFTEST").is_some() {
        updater::selftest();
    }
    if option_env!("ORBYT_AI_SELFTEST").is_some() {
        ai::selftest();
    }
    if option_env!("ORBYT_AERO_SELFTEST").is_some() {
        aero::selftest();
    }
    if option_env!("ORBYT_KS_SELFTEST").is_some() {
        keysign::selftest();
    }
    if option_env!("ORBYT_WEB_BENCH").is_some() {
        let _ = orbyt_kernel::thread::spawn("web-bench", crate::apps::browser_engine::web_bench);
    }
    let mut canvas = Canvas::new(w, h, fmt);
    canvas.clear(Color::BLACK);

    let mut theme_mode = ThemeMode::Dark;
    let mut accent = AccentColor::Blue;
    let mut wallpaper_kind = WallpaperKind::TideNight;
    // Drawn once it is known which one it is.
    let mut wallpaper_buf: Vec<u32> = Vec::new();

    let mut restored_from_disk = false;
    let saved_opt = match persist::probe_state() {
        persist::LoadOutcome::Plaintext(saved) => Some(saved),
        persist::LoadOutcome::Locked(vault) if option_env!("ORBYT_SAVE_TEST").is_some() => vault.unlock_with_password("prueba"),
        persist::LoadOutcome::Locked(vault) => {
            splash::finish();
            let (unlocked, _via_recovery) =
                corevault_ui::run_unlock_screen(&mut canvas, fb_ptr, stride, fmt, &vault);
            cursor_overlay::suspend();
            Some(unlocked)
        }
        persist::LoadOutcome::None => None,
    };
    splash::stage(splash::Stage::Desktop);
    let mut wallpaper_ready = false;
    if option_env!("ORBYT_SAVE_TEST").is_some() {
        if let Some(s) = &saved_opt {
            fs::restore_user_tree(&s.entries, &s.trash_origins);
        }
        persist::selftest(saved_opt.as_ref());
    }
    if let Some(saved) = saved_opt {
        if saved.setup_done {
            if let Some((tm, ac, wp)) = prefs::deserialize(&saved.prefs_blob) {
                orbyt_kernel::bt::set_bonds(&prefs::snapshot().bt_bonds);
                orbyt_kernel::net::wifi::set_saved(&prefs::snapshot().wifi_nets);
                theme_mode = tm;
                accent = ac;
                wallpaper_kind = wp;
            }
            // Preferences select the account's /Users/<name> path before restoring its files.
            fs::restore_user_tree(&saved.entries, &saved.trash_origins);
            splash::progress(1, 4);
            // Both states live in the restored user tree. Read them only after it is mounted,
            // otherwise the UI caches the defaults and ignores the saved Dock arrangement.
            uninstall::reload();
            aero::reload();
            dock::reload_pins();
            // New look (Liquid Glass): move people on the old default wallpapers to Marea once.
            const LOOK_MARK: &str = "/Users/orbyt/.look_liquid_glass";
            if !fs::exists(LOOK_MARK) {
                if matches!(wallpaper_kind, WallpaperKind::ObsidianOrbit | WallpaperKind::SilverMist) {
                    wallpaper_kind = if theme_mode == ThemeMode::Dark { WallpaperKind::TideNight } else { WallpaperKind::Tide };
                }
                let _ = fs::mkdir("/Users/orbyt");
                let _ = fs::write_file(LOOK_MARK, b"1");
                persist::mark_dirty();
            }
            if let Some(buf) = load_custom_wallpaper(w, h, fmt) {
                wallpaper_buf = buf;
                wallpaper_ready = true;
            }
            splash::progress(2, 4);
            if orbyt_kernel::corevault::is_enabled() {
                let p_snap = prefs::snapshot();
                orbyt_kernel::corevault::set_hints(&p_snap.user_name, &p_snap.computer_name);
                orbyt_kernel::corevault::set_recovery_key_cached(&p_snap.corevault_recovery_key);
                orbyt_kernel::corevault::set_account_backup(p_snap.corevault_backed_up);
            }
            orp::ensure_preinstalled_apps();
            orp::rescan_applications();
            orp::upgrade_official_apps();
            prefs::sync_system_files();
            restored_from_disk = true;
            serial_println!("[PERSIST] Restored saved state -> skipping Setup Assistant");
            splash::progress(3, 4);
        }
    }
    if !wallpaper_ready {
        wallpaper_buf = render_wallpaper(w, h, wallpaper_kind, fmt);
    }

    // Soli (Separated Orbyt Linux Instance) is a separate module, not part of the kernel:
    // it registers its Linux ABI with the kernel here unless the user turned it off.
    soli::init();
    wsoli::init(); // Soli for Windows: Windows programs, turned on and off apart
    // After the saved files: what an earlier test installed is there.
    if option_env!("ORBYT_TK_SELFTEST").is_some() {
        soli::apt::selftest();
        wsoli::selftest();
    }

    // The TranslateKit self-test build (ORBYT_TK_SELFTEST) skips the Setup Assistant.
    if !restored_from_disk && option_env!("ORBYT_ZIP_SELFTEST").is_none() && option_env!("ORBYT_TK_SELFTEST").is_none() && option_env!("ORBYT_AI_SELFTEST").is_none() && option_env!("ORBYT_AERO_SELFTEST").is_none() && option_env!("ORBYT_UI_DEMO").is_none() && option_env!("ORBYT_UPDATE_SELFTEST").is_none() {
        // The IRQ cursor overlay also drives the Setup's pointer, so it keeps moving while
        // a blocking network request (OrbytAccount, RionAI) is running.
        splash::finish();
        cursor_overlay::init(fb_ptr, stride, w, h, fmt);
        setup::run_setup_assistant(
            &mut canvas,
            fb_ptr,
            stride,
            fmt,
            &mut theme_mode,
            &mut accent,
            &mut wallpaper_kind,
            &mut wallpaper_buf,
        );
        orp::ensure_preinstalled_apps();
        orp::rescan_applications();
        orp::upgrade_official_apps();
        prefs::sync_system_files();
        let blob = prefs::serialize(theme_mode, accent, wallpaper_kind);
        if persist::save_state(true, &blob).is_ok() {
            serial_println!("[PERSIST] Saved initial setup to disk");
        }
    }

    let mut menubar = MenuBar::new();
    let mut spotlight = Spotlight::new();
    let mut rion = RionChat::new();
    let mut context_menu = crate::context_menu::ContextMenu::new();
    let mut launchpad = Launchpad::new();
    let mut app_switcher = switcher::AppSwitcher::new();
    let mut mission_control = switcher::MissionControl::new();
    let mut clipboard_popup = clipboard_ui::ClipboardPopup::new();
    let mut desktop_icons = DesktopIcons::new(w);
    if apps::dolphin::is_installed() {
        desktop_icons.add_app_shortcut(w, h, "Dolphin", AppId::Dolphin);
    }
    let mut wm = WindowManager::new();
    let mut locked = false;
    let mut lock_input = String::new();
    let mut lock_err = false;
    // Icono de app arrastrado desde el Dock o el Launchpad (soltarlo en la Papelera lo desinstala).
    let mut app_drag: Option<AppDrag> = None;
    let mut uninstall_prompt: Option<uninstall::UninstallPrompt> = None;
    let mut appcheck_prompt: Option<appcheck::AppCheckModal> = None;
    let mut keysign_prompt: Option<keysign::KeySignWarningModal> = None;
    let mut report: Option<reports::Dialog> = None;

    let mut last_prefs_gen = prefs::generation();
    let mut last_fs_gen = fs::generation();
    let mut last_trash_full = dock::trash_full();
    let mut last_visual_sig = (theme_mode, accent, wallpaper_kind);
    let mut pending_save_at: Option<u64> = None;

    let mut ctx = AppContext {
        theme_mode,
        accent,
        wallpaper: wallpaper_kind,
        lang: prefs::language(),
        fb_width: w,
        fb_height: h,
        cursor_blink_on: true,
    };

    // Clean empty desktop on boot (zero apps opened automatically)
    let _ = &ctx;
    if option_env!("ORBYT_TK_SELFTEST").is_some() {
        wm.focus_or_open(AppId::TranslateKit, &ctx);
    }
    if option_env!("ORBYT_AI_SELFTEST").is_some() {
        wm.focus_or_open(AppId::Craft, &ctx);
    }
    if option_env!("ORBYT_UPDATE_SELFTEST").is_some() {
        wm.open_settings_tab(apps::settings::SettingsTab::Update, &ctx);
    }
    if option_env!("ORBYT_ZIP_SELFTEST").is_some() {
        zipkit::selftest();
        wm.open_explorer_dir("/Users/orbyt/Documents", &ctx);
        wm.open_zip_file("/Users/orbyt/Documents/zipdemo.zip", &ctx);
    }
    // Look test build: skip Setup, pick the theme from ORBYT_UI_DEMO ("light"/"dark") and
    // open a couple of windows so the glass has something to sit on.
    if let Some(mode) = option_env!("ORBYT_UI_DEMO") {
        let light = mode.starts_with("light");
        theme_mode = if light { ThemeMode::Light } else { ThemeMode::Dark };
        ctx.theme_mode = theme_mode;
        wallpaper_kind = if light { WallpaperKind::Tide } else { WallpaperKind::TideNight };
        if mode.ends_with("-dock") {
            // Park the pointer over the Dock to see the magnification.
            ps2::inject_mouse_abs(w as i32 / 2 + 40, h as i32 - 40, 0, 0, 0);
        }
        wallpaper_buf = render_wallpaper(w, h, wallpaper_kind, fmt);
        wm.focus_or_open(AppId::Notes, &ctx);
        wm.focus_or_open(AppId::Settings, &ctx);
        if mode.ends_with("-ai") {
            wm.open_settings_tab(apps::settings::SettingsTab::Ai, &ctx);
        }
        if mode.contains("-copias") {
            wm.open_settings_tab(apps::settings::SettingsTab::Storage, &ctx);
        }
        if mode.contains("-orbit") {
            wm.focus_or_open(AppId::Browser, &ctx);
        }
        if mode.contains("-informe") {
            reports::add(reports::Kind::Crash, "Prueba", "Panic (prueba.rs:1:1): en 192.168.1.20 de alguien@correo.es https://a.es/x?clave=1");
        }
        if mode.ends_with("-rion") {
            wm.focus_or_open(AppId::RionAi, &ctx);
        }
        if mode.ends_with("-seg") {
            wm.focus_or_open(AppId::Converter, &ctx);
        }
        if mode.ends_with("-vault") {
            // CoreVault speed test: what an unlock does (key derivation + 256 MiB through
            // AES-GCM on a thread of its own), timed, while the desktop keeps drawing.
            let _ = orbyt_kernel::thread::spawn("demo:corevault", || {
                use orbyt_kernel::net::aes_gcm::AesGcm;
                let t0 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let k = orbyt_kernel::corevault::pbkdf2_hmac_sha256(b"demo-pass", b"demo-salt-16byte", 60_000);
                let t1 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let tick_ms = timer::uptime_ms();
                serial_println!("[VAULTTEST] PBKDF2 60000 iteraciones: {} ms", t1 - t0);
                let n = 256usize << 20;
                let mut data = alloc::vec![0u8; n];
                for (i, b) in data.iter_mut().enumerate() {
                    *b = (i * 31 + (i >> 9)) as u8;
                }
                let g = AesGcm::new(&k);
                let nonce = [7u8; 12];
                let t2 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let ct = g.seal(&nonce, b"hdr", &data);
                let t3 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let pt = g.open(&nonce, b"hdr", &ct);
                let t4 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let ok = pt.as_deref() == Some(&data[..]);
                serial_println!(
                    "[VAULTTEST] hw={} 256 MiB: cifrar {} ms, descifrar {} ms, correcto={}",
                    AesGcm::hardware(),
                    t3 - t2,
                    t4 - t3,
                    ok
                );
                drop(pt);
                drop(ct);
                // Software path on 8 MiB, and both must agree.
                let small = &data[..8 << 20];
                let t5 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let a = AesGcm::new_software(&k).seal(&nonce, b"hdr", small);
                let t6 = (orbyt_kernel::hpet::now_ns() / 1_000_000);
                let b = g.seal(&nonce, b"hdr", small);
                serial_println!("[VAULTTEST] software 8 MiB: {} ms, igual que hw={}", t6 - t5, a == b);
                serial_println!(
                    "[VAULTTEST] reloj: HPET {} ms vs ticks {} ms en la prueba",
                    (orbyt_kernel::hpet::now_ns() / 1_000_000) - t1,
                    timer::uptime_ms() - tick_ms
                );
            });
        }
    }
    // Look test of the sliding segmented control: clicks "Peso", then "Prog".
    let mut demo_clicks: alloc::vec::Vec<(u64, usize)> = if option_env!("ORBYT_UI_DEMO").map_or(false, |m| m.ends_with("-seg")) {
        alloc::vec![(timer::uptime_ms() + 30_000, 1), (timer::uptime_ms() + 38_000, 4)]
    } else {
        alloc::vec::Vec::new()
    };
    // Sidebar test: absolute clicks on Settings' rows (Bluetooth, then Pantalla).
    let mut demo_abs: alloc::vec::Vec<(u64, i32, i32)> = if option_env!("ORBYT_UI_DEMO").map_or(false, |m| m.ends_with("-nav")) {
        alloc::vec![(timer::uptime_ms() + 40_000, 300, 276), (timer::uptime_ms() + 48_000, 296, 398)]
    } else {
        alloc::vec::Vec::new()
    };

    // Wheel test over Settings: (when, x, y, notches down).
    let mut demo_wheel: alloc::vec::Vec<(u64, i32, i32, i32)> = if option_env!("ORBYT_UI_DEMO").map_or(false, |m| m.ends_with("-wheel")) {
        let t = timer::uptime_ms();
        alloc::vec![(t + 30_000, 300, 400, 4), (t + 40_000, 300, 400, 20), (t + 50_000, 700, 400, 3), (t + 60_000, 300, 400, -30)]
    } else {
        alloc::vec::Vec::new()
    };

    let (mut mx, mut my) = ps2::current_mouse_pos();
    let mut prev_left = false;
    let mut prev_right = false;
    let mut last_clock_min = rtc::read_datetime().minute;
    i18n::update_calendar_icon(ctx.lang, prefs::snapshot().tz_offset_hours);
    let mut last_clock_sec = rtc::read_datetime().second;
    let mut save_error_shown: Option<u64> = None;
    let mut last_blink_state = true;
    let mut last_heartbeat_tick = timer::ticks();
    let mut last_activity_ms = timer::uptime_ms();

    // Render initial desktop frame and smoothly fade in from Setup transition
    {
        let theme = Theme::from_settings(theme_mode, accent);
        canvas.blit_full(&wallpaper_buf);
        desktop_icons.render(&mut canvas, &theme);
        wm.render(&mut canvas, &theme, &ctx, mx, my);
        let running = wm.running_apps();
        Dock::render(&mut canvas, &theme, mx, my, &running);
        menubar.render(&mut canvas, &theme, &wm.focused_app_title(), mx, my);
        rion.render_button(&mut canvas, &theme, mx, my);
        draw_cursor(&mut canvas, mx, my);

        let disp = prefs::snapshot();
        if disp.night_shift {
            canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(255, 138, 28, 34));
        }
        if prefs::dimmed(&disp) {
            let dark_a = (((100 - disp.brightness) as u16 * 190) / 70).min(200) as u8;
            if dark_a > 0 {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, dark_a));
            }
        }

        let snap = canvas.pixels.clone();
        // USB keyboards, mice and disks are looked at from here on.
        boot_tasks::wait(boot_tasks::USB | boot_tasks::NVME);
        // Everything is there: the bar fills up and the desktop comes right after it.
        splash::finish();
        // The fade writes the framebuffer directly: keep the overlay cursor out of the way.
        cursor_overlay::suspend();
        for &black_alpha in &[210u8, 160, 110, 65, 25, 0] {
            canvas.blit_full(&snap);
            if black_alpha > 0 {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, black_alpha));
            }
            unsafe { canvas.present_to_framebuffer(fb_ptr, stride) };
            screens::show(&canvas, 0, h, false);
            timer::sleep_ms(22);
        }
    }
    cursor_overlay::init(fb_ptr, stride, w, h, fmt);
    // Accessibility / mouse options that live in the kernel and the cursor overlay.
    prefs::apply_a11y_side_effects();
    // Present once more so the overlay cursor replaces the one baked into the fade-in frame.
    let mut dirty = true;

    serial_println!("[OK] OrbytOS Desktop ready ({}x{}) en {} ms", w, h, boot_tasks::elapsed_ms());
    orbyt_kernel::refresh_boot_log();

    let mut last_pm_tick_ms: u64 = 0;
    let mut phone_fast_rect: Option<orbyt_gfx::Rect> = None;
    // Linux windows changed under the Dock since the last whole composition.
    let mut linux_later = false;
    let mut last_compose_ms: u64 = 0;
    let mut last_disc_account: Option<u64> = account::continuity_account_tag();
    orbyt_kernel::net::phone_udp::set_discovery_account(last_disc_account);
    let mut prev_usb_storage = orbyt_kernel::usb::storage::info().is_some();
    let mut prev_usb_cam = orbyt_kernel::usb::camera::present();

    let mut last_loop_ms = timer::uptime_ms();
    // Since when, and the longest part of this turn.
    let mut lap: (u64, &'static str, u64) = (last_loop_ms, "", 0);
    let step = |lap: &mut (u64, &'static str, u64), what: &'static str| {
        let now = timer::uptime_ms();
        if now - lap.0 > lap.2 {
            (lap.1, lap.2) = (what, now - lap.0);
        }
        lap.0 = now;
    };
    loop {
        let mut had_input = false;
        if let Some(&(at, cx, cy)) = demo_abs.first() {
            if timer::uptime_ms() >= at {
                demo_abs.remove(0);
                serial_println!("[DEMO] clic en ({}, {})", cx, cy);
                ps2::inject_mouse_abs(cx, cy, 0, 0, 0);
                ps2::inject_mouse_abs(cx, cy, 1, 0, 0);
                ps2::inject_mouse_abs(cx, cy, 0, 0, 0);
            }
        }
        if let Some(&(at, wx, wy, n)) = demo_wheel.first() {
            if timer::uptime_ms() >= at {
                demo_wheel.remove(0);
                serial_println!("[DEMO] rueda {} en ({}, {})", n, wx, wy);
                ps2::inject_mouse_abs(wx, wy, 0, n, 0);
            }
        }
        if let Some(&(at, seg)) = demo_clicks.first() {
            if timer::uptime_ms() >= at {
                demo_clicks.remove(0);
                if let Some(win) = wm.focused_window() {
                    let c = win.content_rect();
                    let bar_w = 88 * 5 + 8 * 4;
                    let x0 = c.x + (c.w - bar_w) / 2;
                    let sw = (bar_w - 4) / 5;
                    let (cx, cy) = (x0 + 2 + sw * seg as i32 + sw / 2, c.y + 12 + 14);
                    serial_println!("[DEMO] clic en segmento {} ({}, {})", seg, cx, cy);
                    ps2::inject_mouse_abs(cx, cy, 1, 0, 0);
                    ps2::inject_mouse_abs(cx, cy, 0, 0, 0);
                }
            }
        }
        // Hang watchdog: a turn of the desktop loop that took long is logged (with what
        // the threads were doing), to find what froze it.
        {
            let now = timer::uptime_ms();
            let gap = now.saturating_sub(last_loop_ms);
            last_loop_ms = now;
            step(&mut lap, "espera");
            if gap >= 60 {
                let busy: Vec<String> = orbyt_kernel::thread::list()
                    .into_iter()
                    .filter(|t| t.cpu.is_some() && t.id != 0)
                    .map(|t| t.name)
                    .collect();
                orbyt_kernel::slow(format_args!("el escritorio estuvo parado {} ms, lo más largo «{}» {} ms (hilos en marcha: {:?})", gap, lap.1, lap.2, busy));
            }
        }

        lap = (timer::uptime_ms(), "", 0);
        let asking = keep_online();
        if prefs::is_network_allowed() && orbyt_kernel::net::is_ready() {
            let now_ms = timer::uptime_ms();
            // While the DHCP thread waits for the router's answer, the desktop leaves the
            // network card alone so it does not take (and drop) that answer.
            if !asking {
                orbyt_kernel::net::poll_background();
            }
            if orbyt_kernel::net::http_server::has_pending_requests()
                || orbyt_kernel::net::phone_udp::has_pending_work()
                || orbyt_kernel::net::phone_udp::discovery_has_update()
                || (wm.has_phone_mirror_open() && now_ms.saturating_sub(last_pm_tick_ms) >= 35)
            {
                last_pm_tick_ms = now_ms;
                match wm.tick_phone_mirror_fast() {
                    crate::apps::phone_mirror::MirrorTickResult::None => {}
                    crate::apps::phone_mirror::MirrorTickResult::FrameOnly(sr) => {
                        phone_fast_rect = Some(sr);
                    }
                    crate::apps::phone_mirror::MirrorTickResult::Full => {
                        dirty = true;
                    }
                }
            }
        }

        step(&mut lap, "red");
        // 1. Drain PS/2 Mouse events
        while let Some(me) = ps2::pop_mouse() {
            had_input = true;
            mx = me.x;
            my = me.y;
            dirty = true;
            last_activity_ms = timer::uptime_ms();

            if locked {
                if me.left && !prev_left && !prefs::has_password() {
                    locked = false;
                    lock_input.clear();
                    lock_err = false;
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if let Some(d) = report.as_mut() {
                if me.scroll != 0 {
                    d.on_scroll(me.scroll);
                }
                if me.left && !prev_left && matches!(d.on_mouse_down(w, h, mx, my), reports::After::Close) {
                    report = None;
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if let Some(prompt) = keysign_prompt.take() {
                if me.left && !prev_left {
                    match prompt.on_mouse_down(w, h, mx, my) {
                        keysign::WarningResult::Open => {
                            keysign_prompt = Some(prompt);
                        }
                        keysign::WarningResult::Cancel => {}
                        keysign::WarningResult::Allow => {
                            if !prompt.status.is_blocked() {
                                if matches!(prompt.status, keysign::VerifyStatus::IndependentDeveloper { .. }) {
                                    let _ = keysign::accept_independent_app(
                                        &prompt.app_id,
                                        &prompt.cert_id,
                                        &prompt.full_hash,
                                    );
                                }
                                match prompt.pending {
                                    keysign::PendingLaunch::InstalledSlot(slot) => {
                                        wm.focus_or_open(AppId::Orp(slot), &ctx);
                                    }
                                    keysign::PendingLaunch::OrpId(id) => {
                                        wm.open_orp_id(&id, &ctx);
                                    }
                                    keysign::PendingLaunch::OrpFile(path) => {
                                        wm.open_orp_file(&path, &ctx);
                                        if apps::dolphin::is_installed() {
                                            desktop_icons.add_app_shortcut(
                                                ctx.fb_width,
                                                ctx.fb_height,
                                                "Dolphin",
                                                AppId::Dolphin,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    keysign_prompt = Some(prompt);
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if let Some(prompt) = appcheck_prompt.take() {
                if me.left && !prev_left {
                    match prompt.on_mouse_down(w, h, mx, my) {
                        appcheck::AppCheckModalResult::Open => {
                            appcheck_prompt = Some(prompt);
                        }
                        appcheck::AppCheckModalResult::Cancel => {}
                        appcheck::AppCheckModalResult::Quarantine => {
                            if let Some(ref sp) = prompt.source_path {
                                match appcheck::quarantine_orp_file(sp) {
                                    Ok(qp) => {
                                        let msg = format!("'{}' movido a cuarentena ({})", prompt.report.app_name, qp);
                                        notifications::push_with_action(
                                            "appcheck_q",
                                            "AppCheck",
                                            "Amenaza en cuarentena",
                                            &msg,
                                            notifications::NotifKind::Success,
                                            Some(AppId::Settings),
                                            None,
                                        );
                                    }
                                    Err(e) => {
                                        notifications::push_with_action(
                                            "appcheck_err",
                                            "AppCheck",
                                            "Error al poner en cuarentena",
                                            &e,
                                            notifications::NotifKind::Error,
                                            None,
                                            None,
                                        );
                                    }
                                }
                            }
                        }
                        appcheck::AppCheckModalResult::Allow => {
                            if let keysign::VerifyStatus::IndependentDeveloper { ref cert_id, .. } =
                                prompt.report.signature
                            {
                                let _ = keysign::accept_independent_app(
                                    &prompt.report.app_id,
                                    cert_id,
                                    &prompt.report.sha256,
                                );
                            }
                            match prompt.pending {
                            keysign::PendingLaunch::InstalledSlot(slot) => {
                                wm.focus_or_open(AppId::Orp(slot), &ctx);
                            }
                            keysign::PendingLaunch::OrpId(id) => {
                                wm.open_orp_id(&id, &ctx);
                            }
                            keysign::PendingLaunch::OrpFile(path) => {
                                wm.open_orp_file(&path, &ctx);
                                if apps::dolphin::is_installed() {
                                    desktop_icons.add_app_shortcut(
                                        ctx.fb_width,
                                        ctx.fb_height,
                                        "Dolphin",
                                        AppId::Dolphin,
                                    );
                                }
                            }
                            }
                        }
                    }
                } else {
                    appcheck_prompt = Some(prompt);
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if let Some(prompt) = uninstall_prompt.as_ref() {
                if me.left && !prev_left {
                    match prompt.on_mouse_down(w, h, mx, my) {
                        uninstall::PromptResult::None => {}
                        uninstall::PromptResult::Close => uninstall_prompt = None,
                        uninstall::PromptResult::Confirm => {
                            let app = prompt.app;
                            uninstall_prompt = Some(run_uninstall(app, &mut wm, &mut desktop_icons));
                        }
                    }
                }
                prev_left = me.left;
                prev_right = me.right;
                continue;
            }

            if me.scroll_x != 0 && !locked && !spotlight.open && launchpad.open {
                context_menu.close();
                launchpad.on_scroll_x(me.scroll_x);
            }
            if me.scroll != 0 && !locked && !spotlight.open {
                context_menu.close();
                if emojikit::on_scroll(w as i32, h as i32, mx, my, me.scroll) {
                    // consumed by the EmojiKit picker
                } else if !launchpad.open && notifications::on_scroll(w as i32, h as i32, mx, my, me.scroll) {
                    // consumed by Notification Center
                } else if !launchpad.open && rion.on_scroll(w as i32, mx, my, me.scroll) {
                    // consumed by the RionAI panel
                } else if launchpad.open {
                    launchpad.on_scroll(me.scroll);
                } else {
                    wm.on_scroll(mx, my, me.scroll, &ctx);
                }
            }

            if me.right && !prev_right && !launchpad.open {
                menubar.close();
                spotlight.close();
                rion.close();
                let lang = ctx.lang;
                let items = {
                    let running = wm.running_apps();
                    if let Some(dock_item) = Dock::on_mouse_down(w, h, mx, my, &running) {
                        use crate::context_menu::{ContextAction, ContextItem};
                        use crate::i18n::tr;
                        match dock_item {
                            DockItem::App(id) => {
                                let mut v = alloc::vec![
                                    ContextItem::new(tr(lang, "Abrir", "Open", "Obre"), ContextAction::DockOpen(id)),
                                ];
                                if dock::is_pinned(id) {
                                    v.push(ContextItem::new(tr(lang, "Quitar del Dock", "Remove from Dock", "Treu del Dock"), ContextAction::DockUnpin(id)));
                                } else {
                                    v.push(ContextItem::new(tr(lang, "Mantener en el Dock", "Keep in Dock", "Mantén al Dock"), ContextAction::DockPin(id)));
                                }
                                if wm.window_is_open(id) {
                                    v.push(
                                        ContextItem::new(tr(lang, "Cerrar", "Quit", "Tanca"), ContextAction::DockClose(id))
                                            .danger(),
                                    );
                                }
                                Some(v)
                            }
                            DockItem::Trash => Some(alloc::vec![
                                ContextItem::new(tr(lang, "Abrir Papelera", "Open Trash", "Obre Paperera"), ContextAction::RevealDesktopItem(usize::MAX)),
                            ]),
                            DockItem::Launchpad => Some(alloc::vec![
                                ContextItem::new(tr(lang, "Abrir Launchpad", "Open Launchpad", "Obre Launchpad"), ContextAction::OpenDesktopItem(usize::MAX)),
                            ]),
                        }
                    } else if let Some(win_items) = wm.build_context_menu(mx, my, lang) {
                        desktop_icons.clear_selection();
                        Some(win_items)
                    } else if let Some(idx) = desktop_icons.item_at(mx, my) {
                        use crate::context_menu::{ContextAction, ContextItem};
                        use crate::i18n::tr;
                        desktop_icons.select(Some(idx));
                        let mut v = alloc::vec![
                            ContextItem::new(tr(lang, "Abrir", "Open", "Obre"), ContextAction::OpenDesktopItem(idx)),
                            ContextItem::new(tr(lang, "Copiar", "Copy", "Copia"), ContextAction::CopyDesktopItem(idx)).shortcut("Ctrl+C"),
                            ContextItem::new(tr(lang, "Mostrar en Explorer", "Reveal in Explorer", "Mostra a Explorer"), ContextAction::RevealDesktopItem(idx)),
                        ];
                        if desktop_icons.image_path(idx).is_some() {
                            v.push(ContextItem::new(tr(lang, "Usar como fondo de pantalla", "Set as Wallpaper", "Fes-la servir de fons"), ContextAction::WallpaperDesktopItem(idx)));
                        }
                        if let Some(p) = desktop_icons.item_path(idx) {
                            v.push(if zipkit::is_zip_filename(&p) {
                                ContextItem::new(tr(lang, "Extraer aquí", "Extract Here", "Extreu aquí"), ContextAction::ExtractDesktopItem(idx))
                            } else {
                                ContextItem::new(tr(lang, "Comprimir", "Compress", "Comprimeix"), ContextAction::CompressDesktopItem(idx))
                            });
                        }
                        if desktop_icons.is_trashable(idx) {
                            v.push(
                                ContextItem::new(tr(lang, "Mover a Papelera", "Move to Trash", "Envia a la Paperera"), ContextAction::TrashDesktopItem(idx))
                                    .danger(),
                            );
                        }
                        Some(v)
                    } else {
                        use crate::context_menu::{ContextAction, ContextItem};
                        use crate::i18n::tr;
                        desktop_icons.clear_selection();
                        Some(alloc::vec![
                            ContextItem::new(tr(lang, "Nueva carpeta", "New Folder", "Nova carpeta"), ContextAction::NewDesktopFolder),
                            ContextItem::new(tr(lang, "Nuevo Post-it", "New Post-it", "Nou Post-it"), ContextAction::NewPostIt),
                            ContextItem::new(tr(lang, "Pegar", "Paste", "Enganxa"), ContextAction::DesktopPaste)
                                .shortcut("Ctrl+V")
                                .enabled(crate::clipboard::has_file())
                                .sep(),
                            ContextItem::new(tr(lang, "Ordenar iconos", "Clean Up Icons", "Ordena icones"), ContextAction::OrganizeDesktop),
                            ContextItem::new(tr(lang, "Cambiar fondo...", "Change Wallpaper...", "Canvia el fons..."), ContextAction::OpenWallpaperSettings).sep(),
                            ContextItem::new(tr(lang, "Abrir Terminal", "Open Terminal", "Obre Terminal"), ContextAction::OpenTerminal),
                            ContextItem::new(tr(lang, "Ajustes del Sistema", "System Settings", "Configuració del Sistema"), ContextAction::OpenSettings),
                        ])
                    }
                };
                if let Some(items) = items {
                    context_menu.open_at(w as i32, h as i32, mx, my, items);
                }
            }

            if me.left && !prev_left {
                let mut action = AppAction::None;
                let mut cm_consumed = false;
                if context_menu.open {
                    let (hit, cm_act) = context_menu.on_mouse_down(mx, my);
                    if hit {
                        cm_consumed = true;
                        action = dispatch_context_menu(
                            cm_act,
                            w,
                            h,
                            &mut wm,
                            &mut desktop_icons,
                            &ctx,
                        );
                    }
                }

                if !cm_consumed {
                    if emojikit::on_mouse_down(w as i32, h as i32, mx, my) {
                        // handled by the EmojiKit picker
                    } else if app_switcher.on_mouse_down(w, h, mx, my, &mut wm) {
                        // handled by Alt+Tab switcher
                    } else if mission_control.on_mouse_down(w, h, mx, my, &mut wm) {
                        // handled by Mission Control
                    } else if clipboard_popup.on_mouse_down(w, h, mx, my) {
                        // handled by Clipboard History popup
                    } else {
                    // Priority: Notifications -> RionAI -> Spotlight -> Launchpad -> MenuBar -> Dock -> WindowManager -> DesktopIcons
                    let (notif_handled, notif_act) = if !launchpad.open {
                        notifications::on_mouse_down(w as i32, h as i32, mx, my)
                    } else {
                        (false, AppAction::None)
                    };
                    if notif_handled {
                        action = notif_act;
                    } else {
                    let rion_handled = !launchpad.open && rion.on_mouse_down(w as i32, mx, my);
                    if rion_handled && rion.open {
                        menubar.close();
                        spotlight.close();
                        notifications::close_panel();
                    }
                    let (sp_handled, sp_act) = if rion_handled {
                        (true, AppAction::None)
                    } else {
                        spotlight.on_mouse_down(w, h, mx, my, theme_mode)
                    };
                    if sp_handled {
                        notifications::close_panel();
                        action = sp_act;
                    } else {
                        let (lp_handled, lp_act) = if let Some(app) = launchpad.app_at(w, mx, my) {
                            // Se abre al soltar sin moverse; si se arrastra, puede ir a la Papelera.
                            app_drag = Some(AppDrag { app, sx: mx, sy: my, active: false, from_launchpad: true });
                            (true, AppAction::None)
                        } else {
                            launchpad.on_mouse_down(w, mx, my)
                        };
                        if lp_handled {
                            notifications::close_panel();
                            action = lp_act;
                        } else {
                            let (mb_handled, mb_act) =
                                menubar.on_mouse_down(w as i32, &wm.focused_app_title(), mx, my);
                            if mb_handled {
                                if !matches!(mb_act, MenuAction::ToggleNotifications) {
                                    notifications::close_panel();
                                }
                                action = match mb_act {
                                    MenuAction::None => AppAction::None,
                                    MenuAction::AboutOrbytOS => {
                                        wm.open_about(&ctx);
                                        AppAction::None
                                    }
                                    MenuAction::OpenLaunchpad => AppAction::ToggleLaunchpad,
                                    MenuAction::OpenSettings => AppAction::OpenApp(AppId::Settings),
                                    MenuAction::LockScreen => AppAction::LockScreen,
                                    MenuAction::Reboot => AppAction::Reboot,
                                    MenuAction::Shutdown => AppAction::Shutdown,
                                    MenuAction::NewExplorer => AppAction::OpenApp(AppId::Explorer),
                                    MenuAction::NewBrowser => AppAction::OpenApp(AppId::Browser),
                                    MenuAction::NewTerminal => AppAction::OpenApp(AppId::Terminal),
                                    MenuAction::NewNote => AppAction::OpenApp(AppId::Notes),
                                    MenuAction::CloseWindow => {
                                        wm.close_focused();
                                        AppAction::None
                                    }
                                    MenuAction::ReportProblem => {
                                        report = Some(reports::Dialog::person(&wm.focused_app_title()));
                                        AppAction::None
                                    }
                                    MenuAction::MinimizeWindow => {
                                        wm.minimize_focused();
                                        AppAction::None
                                    }
                                    MenuAction::MaximizeWindow => {
                                        wm.toggle_maximize_focused(w, h);
                                        AppAction::None
                                    }
                                    MenuAction::ToggleMissionControl => AppAction::ToggleMissionControl,
                                    MenuAction::ToggleClipboardHistory => AppAction::ToggleClipboardHistory,
                                    MenuAction::EmojiPicker => {
                                        emojikit::toggle("system");
                                        AppAction::None
                                    }
                                    MenuAction::TakeScreenshot => AppAction::TakeScreenshot,
                                    MenuAction::ToggleTheme => AppAction::SetTheme(if theme_mode == ThemeMode::Dark {
                                        ThemeMode::Light
                                    } else {
                                        ThemeMode::Dark
                                    }),
                                    MenuAction::OpenSpotlight => {
                                        spotlight.toggle();
                                        AppAction::None
                                    }
                                    MenuAction::ToggleNotifications => {
                                        spotlight.close();
                                        rion.close();
                                        notifications::toggle_panel();
                                        AppAction::None
                                    }
                                    MenuAction::SetLanguage(lang) => AppAction::SetLanguage(lang),
                                };
                            } else {
                                if my < menubar::MENUBAR_H {
                                    notifications::close_panel();
                                }
                                let running = wm.running_apps();
                                if let Some(dock_item) = Dock::on_mouse_down(w, h, mx, my, &running) {
                                    action = match dock_item {
                                        DockItem::Launchpad => AppAction::ToggleLaunchpad,
                                        DockItem::App(app) => {
                                            // Se abre al soltar sin moverse; si se arrastra, puede ir a la Papelera.
                                            app_drag = Some(AppDrag { app, sx: mx, sy: my, active: false, from_launchpad: false });
                                            AppAction::None
                                        }
                                        DockItem::Trash => AppAction::OpenExplorerDir(
                                            String::from(orbyt_kernel::fs::TRASH_DIR),
                                        ),
                                    };
                                } else {
                                    let (wm_handled, wm_act) = wm.on_mouse_down(mx, my, &ctx);
                                    if wm_handled {
                                        desktop_icons.clear_selection();
                                        action = wm_act;
                                    } else {
                                        let (_, di_act) = desktop_icons.on_mouse_down(mx, my);
                                        action = di_act;
                                    }
                                }
                            }
                        }
                    }
                    }
                    }
                }

                match action {
                    AppAction::ToggleLaunchpad => {
                        menubar.close();
                        spotlight.close();
                        mission_control.close();
                        clipboard_popup.close();
                        if launchpad.open {
                            launchpad.close();
                        } else {
                            let base_theme = Theme::from_settings(theme_mode, accent);
                            canvas.blit_full(&wallpaper_buf);
                            desktop_icons.render(&mut canvas, &base_theme);
                            wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                            let running = wm.running_apps();
                            Dock::render(&mut canvas, &base_theme, mx, my, &running);
                            menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                            launchpad.open_from_canvas(&canvas);
                        }
                    }
                    AppAction::ToggleMissionControl => {
                        menubar.close();
                        spotlight.close();
                        launchpad.close();
                        clipboard_popup.close();
                        notifications::close_panel();
                        mission_control.toggle(&wm);
                    }
                    AppAction::ToggleClipboardHistory => {
                        menubar.close();
                        spotlight.close();
                        launchpad.close();
                        mission_control.close();
                        notifications::close_panel();
                        clipboard_popup.toggle();
                    }
                    AppAction::TakeScreenshot => {
                        take_screenshot(&canvas, fmt);
                    }
                    other => {
                        apply_action(
                            other,
                            &mut theme_mode,
                            &mut accent,
                            &mut wallpaper_kind,
                            &mut wallpaper_buf,
                            &mut wm,
                            &mut desktop_icons,
                            &mut locked,
                            &mut appcheck_prompt,
                            &mut keysign_prompt,
                            &mut ctx,
                            fmt,
                        );
                    }
                }
            } else if !me.left && prev_left {
                if let Some(drag) = app_drag.take() {
                    if drag.active {
                        let running = wm.running_apps();
                        if Dock::is_over_trash(w, h, mx, my, &running) {
                            uninstall_prompt = Some(match uninstall::precheck(drag.app) {
                                Some(p) => p,
                                None => run_uninstall(drag.app, &mut wm, &mut desktop_icons),
                            });
                        } else if Dock::contains(w, h, mx, my, &running) {
                            // Soltar en el Dock: fijar la app ahí (o moverla si ya estaba).
                            let idx = Dock::insert_index(w, h, mx, &running);
                            dock::pin_at(drag.app, idx);
                        } else if !drag.from_launchpad {
                            // Sacar un icono del Dock lo quita del Dock; la app sigue en el Launchpad.
                            dock::unpin(drag.app);
                        }
                    } else {
                        if drag.from_launchpad {
                            launchpad.close();
                        } else if !wm.window_is_open(drag.app) {
                            dock::bounce(drag.app);
                        }
                        apply_action(
                            AppAction::OpenApp(drag.app),
                            &mut theme_mode,
                            &mut accent,
                            &mut wallpaper_kind,
                            &mut wallpaper_buf,
                            &mut wm,
                            &mut desktop_icons,
                            &mut locked,
                            &mut appcheck_prompt,
                            &mut keysign_prompt,
                            &mut ctx,
                            fmt,
                        );
                    }
                }
                wm.on_mouse_up_at(mx, my);
                let desktop_drag = desktop_icons.on_mouse_up();
                if let Some(idx) = desktop_drag {
                    let running = wm.running_apps();
                    if Dock::is_over_trash(w, h, mx, my, &running) {
                        desktop_icons.trash_item(idx);
                    }
                }
            } else if me.left {
                if let Some(drag) = app_drag.as_mut() {
                    let (dx, dy) = (mx - drag.sx, my - drag.sy);
                    if !drag.active && dx * dx + dy * dy > 64 {
                        drag.active = true;
                        if drag.from_launchpad {
                            // Muestra el escritorio y el Dock para poder soltar en la Papelera.
                            launchpad.close_immediate();
                        }
                    }
                } else if !launchpad.open && !wm.on_mouse_move(mx, my, w, h) {
                    let _ = desktop_icons.on_mouse_move(mx, my, w, h);
                }
            } else {
                wm.on_hover(mx, my, locked || launchpad.open || rion.open);
            }

            prev_left = me.left;
            prev_right = me.right;
            // Resize arrows when hovering/dragging a window edge.
            cursor_overlay::set_kind(if launchpad.open || locked { 0 } else { wm.cursor_kind(mx, my) });
        }

        // 2. Drain PS/2 Keyboard events
        while let Some(ke) = ps2::pop_key() {
            had_input = true;
            dirty = true;
            last_activity_ms = timer::uptime_ms();

            if locked {
                if ke.pressed {
                    if !prefs::has_password() {
                        if matches!(ke.code, KeyCode::Enter | KeyCode::Escape | KeyCode::Char(' ')) {
                            locked = false;
                            lock_input.clear();
                            lock_err = false;
                        }
                    } else {
                        match ke.code {
                            KeyCode::Enter => {
                                if prefs::verify_password(&lock_input) {
                                    locked = false;
                                    lock_input.clear();
                                    lock_err = false;
                                } else {
                                    lock_input.clear();
                                    lock_err = true;
                                    prefs::play_alert_sound(prefs::AlertTone::Error);
                                }
                            }
                            KeyCode::Backspace => {
                                lock_input.pop();
                                lock_err = false;
                            }
                            KeyCode::Char(c) if !ke.ctrl && !ke.alt && !c.is_control() && lock_input.len() < 40 => {
                                lock_input.push(c);
                                lock_err = false;
                            }
                            _ => {}
                        }
                    }
                }
                continue;
            }

            // EmojiKit: global picker (Ctrl+Alt+Espacio or Alt+.). While open it takes the keyboard.
            if ke.pressed
                && ((ke.ctrl && ke.alt && ke.code == KeyCode::Char(' '))
                    || (ke.alt && !ke.ctrl && matches!(ke.code, KeyCode::Char('.') | KeyCode::Char(':'))))
            {
                context_menu.close();
                spotlight.close();
                launchpad.close();
                emojikit::toggle("system");
                continue;
            }
            if emojikit::on_key(ke) {
                continue;
            }
            // Accessibility shortcuts: Ctrl+Alt+Z magnifier, Ctrl+Alt+8 invert colours,
            // Ctrl+Alt+(+/-) magnifier zoom.
            if ke.pressed && ke.ctrl && ke.alt && !locked {
                match ke.code {
                    KeyCode::Char('z') | KeyCode::Char('Z') => {
                        prefs::update_a11y(|a| a.zoom_on = !a.zoom_on);
                        continue;
                    }
                    KeyCode::Char('8') => {
                        prefs::update_a11y(|a| {
                            a.color_filter = if a.color_filter == prefs::ColorFilter::Invert {
                                prefs::ColorFilter::None
                            } else {
                                prefs::ColorFilter::Invert
                            }
                        });
                        continue;
                    }
                    KeyCode::Char('+') | KeyCode::Char('=') if prefs::a11y().zoom_on => {
                        prefs::update_a11y(|a| a.zoom_level = (a.zoom_level + 1).min(4));
                        continue;
                    }
                    KeyCode::Char('-') if prefs::a11y().zoom_on => {
                        prefs::update_a11y(|a| a.zoom_level = a.zoom_level.saturating_sub(1).max(2));
                        continue;
                    }
                    _ => {}
                }
            }

            if ke.pressed {
                context_menu.close();
                if ke.code == KeyCode::Escape && notifications::is_panel_open() {
                    notifications::close_panel();
                    continue;
                }
                // Global Screenshot shortcut: F12 or Ctrl+Shift+3
                if ke.code == KeyCode::F12
                    || (ke.ctrl && ke.shift && matches!(ke.code, KeyCode::Char('3') | KeyCode::Char('#')))
                {
                    take_screenshot(&canvas, fmt);
                    continue;
                }
                // Global Mission Control shortcut: F9 or Ctrl+Alt+Down
                if ke.code == KeyCode::F9 || (ke.ctrl && ke.alt && ke.code == KeyCode::Down) {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    clipboard_popup.close();
                    notifications::close_panel();
                    mission_control.toggle(&wm);
                    continue;
                }
                // Global Clipboard History shortcut: Ctrl+Shift+V
                if ke.ctrl && ke.shift && matches!(ke.code, KeyCode::Char('v') | KeyCode::Char('V')) {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    mission_control.close();
                    notifications::close_panel();
                    clipboard_popup.toggle();
                    continue;
                }
                // Visual App Switcher: Alt+Tab
                if ke.alt && ke.code == KeyCode::Tab {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    mission_control.close();
                    clipboard_popup.close();
                    app_switcher.open_or_next(&wm);
                    continue;
                }
                // Global Spotlight shortcut: Ctrl+Space or Alt+Space
                if (ke.ctrl || ke.alt) && ke.code == KeyCode::Char(' ') {
                    menubar.close();
                    launchpad.close();
                    notifications::close_panel();
                    spotlight.toggle();
                    continue;
                }
                // Global RionAI shortcut: F3 or Alt+R (without Ctrl)
                if ke.code == KeyCode::F3
                    || (ke.alt && !ke.ctrl && matches!(ke.code, KeyCode::Char('r') | KeyCode::Char('R')))
                {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    notifications::close_panel();
                    rion.toggle();
                    continue;
                }
                // Global Launchpad shortcut: F4 or Alt+L (without Ctrl).
                // With a running Oreo VM focused, the shortcut belongs to the VM's own Launchpad.
                let oreo_vm_focused = wm
                    .focused_window()
                    .map(|win| win.host.snapshot().oreo_running)
                    .unwrap_or(false);
                let is_launchpad_key = ke.code == KeyCode::F4
                    || (ke.alt && !ke.ctrl && matches!(ke.code, KeyCode::Char('l') | KeyCode::Char('L')));
                if is_launchpad_key && (!oreo_vm_focused || launchpad.open) {
                    menubar.close();
                    spotlight.close();
                    notifications::close_panel();
                    if launchpad.open {
                        launchpad.close();
                    } else {
                        let base_theme = Theme::from_settings(theme_mode, accent);
                        canvas.blit_full(&wallpaper_buf);
                        desktop_icons.render(&mut canvas, &base_theme);
                        wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                        let running = wm.running_apps();
                        Dock::render(&mut canvas, &base_theme, mx, my, &running);
                        menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                        launchpad.open_from_canvas(&canvas);
                    }
                    continue;
                }
                // Global Lock shortcut: Ctrl+Alt+L anywhere, or Ctrl+L outside Terminal/Orbit
                let focused_uses_ctrl_l = wm
                    .focused_window()
                    // Linux programs (Chromium's address bar) use Ctrl+L as well.
                    .map(|win| matches!(win.app_id, AppId::Terminal | AppId::Browser) || win.linux_meta.is_some())
                    .unwrap_or(false);
                if ke.ctrl
                    && matches!(ke.code, KeyCode::Char('l') | KeyCode::Char('L'))
                    && (ke.alt || !focused_uses_ctrl_l)
                {
                    launchpad.close();
                    notifications::close_panel();
                    locked = true;
                    keysafe::lock();
                    lock_input.clear();
                    lock_err = false;
                    continue;
                }
            }

            if let Some(d) = report.as_mut() {
                if matches!(d.on_key(ke), reports::After::Close) {
                    report = None;
                }
                continue;
            }

            if let Some(prompt) = keysign_prompt.take() {
                match prompt.on_key(ke) {
                    keysign::WarningResult::Open => {
                        keysign_prompt = Some(prompt);
                    }
                    keysign::WarningResult::Cancel => {}
                    keysign::WarningResult::Allow => {
                        if !prompt.status.is_blocked() {
                            if matches!(prompt.status, keysign::VerifyStatus::IndependentDeveloper { .. }) {
                                let _ = keysign::accept_independent_app(
                                    &prompt.app_id,
                                    &prompt.cert_id,
                                    &prompt.full_hash,
                                );
                            }
                            match prompt.pending {
                                keysign::PendingLaunch::InstalledSlot(slot) => {
                                    wm.focus_or_open(AppId::Orp(slot), &ctx);
                                }
                                keysign::PendingLaunch::OrpId(id) => {
                                    wm.open_orp_id(&id, &ctx);
                                }
                                keysign::PendingLaunch::OrpFile(path) => {
                                    wm.open_orp_file(&path, &ctx);
                                    if apps::dolphin::is_installed() {
                                        desktop_icons.add_app_shortcut(
                                            ctx.fb_width,
                                            ctx.fb_height,
                                            "Dolphin",
                                            AppId::Dolphin,
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                continue;
            }

            if let Some(prompt) = appcheck_prompt.take() {
                match prompt.on_key(ke) {
                    appcheck::AppCheckModalResult::Open => {
                        appcheck_prompt = Some(prompt);
                    }
                    appcheck::AppCheckModalResult::Cancel => {}
                    appcheck::AppCheckModalResult::Quarantine => {
                        if let Some(ref sp) = prompt.source_path {
                            let _ = appcheck::quarantine_orp_file(sp);
                        }
                    }
                    appcheck::AppCheckModalResult::Allow => {
                        if let keysign::VerifyStatus::IndependentDeveloper { ref cert_id, .. } =
                            prompt.report.signature
                        {
                            let _ = keysign::accept_independent_app(
                                &prompt.report.app_id,
                                cert_id,
                                &prompt.report.sha256,
                            );
                        }
                        match prompt.pending {
                        keysign::PendingLaunch::InstalledSlot(slot) => {
                            wm.focus_or_open(AppId::Orp(slot), &ctx);
                        }
                        keysign::PendingLaunch::OrpId(id) => {
                            wm.open_orp_id(&id, &ctx);
                        }
                        keysign::PendingLaunch::OrpFile(path) => {
                            wm.open_orp_file(&path, &ctx);
                            if apps::dolphin::is_installed() {
                                desktop_icons.add_app_shortcut(
                                    ctx.fb_width,
                                    ctx.fb_height,
                                    "Dolphin",
                                    AppId::Dolphin,
                                );
                            }
                        }
                        }
                    }
                }
                continue;
            }

            if let Some(prompt) = uninstall_prompt.as_ref() {
                match prompt.on_key(ke) {
                    uninstall::PromptResult::None => {}
                    uninstall::PromptResult::Close => uninstall_prompt = None,
                    uninstall::PromptResult::Confirm => {
                        let app = prompt.app;
                        uninstall_prompt = Some(run_uninstall(app, &mut wm, &mut desktop_icons));
                    }
                }
                continue;
            }

            let action = if app_switcher.on_key(ke, &mut wm) {
                AppAction::None
            } else if mission_control.on_key(ke, &mut wm) {
                AppAction::None
            } else if clipboard_popup.on_key(ke) {
                AppAction::None
            } else if rion.open && !launchpad.open && !spotlight.open {
                rion.on_key(ke);
                AppAction::None
            } else if spotlight.open {
                spotlight.on_key(ke, theme_mode)
            } else if launchpad.open {
                launchpad.on_key(ke)
            } else {
                wm.on_key(ke, &ctx)
            };

            match action {
                AppAction::ToggleLaunchpad => {
                    menubar.close();
                    spotlight.close();
                    mission_control.close();
                    clipboard_popup.close();
                    if launchpad.open {
                        launchpad.close();
                    } else {
                        let base_theme = Theme::from_settings(theme_mode, accent);
                        canvas.blit_full(&wallpaper_buf);
                        desktop_icons.render(&mut canvas, &base_theme);
                        wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                        let running = wm.running_apps();
                        Dock::render(&mut canvas, &base_theme, mx, my, &running);
                        menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                        launchpad.open_from_canvas(&canvas);
                    }
                }
                AppAction::ToggleMissionControl => {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    clipboard_popup.close();
                    mission_control.toggle(&wm);
                }
                AppAction::ToggleClipboardHistory => {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    mission_control.close();
                    clipboard_popup.toggle();
                }
                AppAction::TakeScreenshot => {
                    take_screenshot(&canvas, fmt);
                }
                other => {
                    let was_locked = locked;
                    apply_action(
                        other,
                        &mut theme_mode,
                        &mut accent,
                        &mut wallpaper_kind,
                        &mut wallpaper_buf,
                        &mut wm,
                        &mut desktop_icons,
                        &mut locked,
                        &mut appcheck_prompt,
                        &mut keysign_prompt,
                        &mut ctx,
                        fmt,
                    );
                    if !was_locked && locked {
                        lock_input.clear();
                        lock_err = false;
                    }
                }
            }
        }

        if a11y_fx::wants_frame() {
            dirty = true;
        }

        // EmojiKit: type the emoji the user picked into the focused window, like a key press.
        for ch in emojikit::take_insertions() {
            if !locked {
                let _ = wm.on_key(
                    KeyEvent { code: KeyCode::Char(ch), pressed: true, shift: false, ctrl: false, alt: false },
                    &ctx,
                );
                let _ = wm.on_key(
                    KeyEvent { code: KeyCode::Char(ch), pressed: false, shift: false, ctrl: false, alt: false },
                    &ctx,
                );
                dirty = true;
            }
        }

        // 3. Periodic UI timers (clock minute/second rollover, cursor blink, process & clock heartbeat)
        let now_ticks = timer::ticks();
        let blink_now = (now_ticks / 125) % 2 == 0; // 500ms blink @ 250 Hz
        if blink_now != last_blink_state {
            last_blink_state = blink_now;
            dirty = true;
        }

        let dt_now = rtc::read_datetime();
        if dt_now.minute != last_clock_min {
            last_clock_min = dt_now.minute;
            i18n::update_calendar_icon(ctx.lang, prefs::snapshot().tz_offset_hours);
            if !locked {
                apps::clock::tick_alarms_global();
            }
            dirty = true;
        }

        step(&mut lap, "ratón y teclado");
        let (clock_open, fast_clock) = wm.has_running_clock();
        if (clock_open || prefs::a11y().show_seconds) && dt_now.second != last_clock_sec {
            last_clock_sec = dt_now.second;
            dirty = true;
        }

        let live_kit = orbytscript::camera_active() || orbytscript::mic_active();
        let idle_hb = match prefs::power_mode() {
            prefs::PowerMode::PowerSaver => 250,
            prefs::PowerMode::Balanced => 125,
            prefs::PowerMode::Performance => 60,
        };
        let hb_interval = if fast_clock || live_kit || wm.browser_loading() { 25 } else { idle_hb };
        if now_ticks.saturating_sub(last_heartbeat_tick) >= hb_interval {
            last_heartbeat_tick = now_ticks;
            let cur_acc = account::continuity_account_tag();
            if cur_acc != last_disc_account {
                last_disc_account = cur_acc;
                orbyt_kernel::net::phone_udp::set_discovery_account(cur_acc);
            }
            let active_pid = wm.focused_window().map(|win| win.pid);
            task::heartbeat(active_pid);
            let _ = wm.tick_apps();

            // OrbytAccount: refresh profile + photo in background thread while online and idle.
            spawn_account_bg_tick(timer::uptime_ms().saturating_sub(last_activity_ms));
            apps::messages::background_poll();
            apps::orbytdrop::background_poll();
            apps::backup::background_tick();
            apps::dolphin_store::background_auto_update_tick();
            updater::background_tick();
            aero::tick();

            let p_lock = prefs::snapshot();
            if !locked && p_lock.auto_lock_mins > 0 {
                let idle_ms = timer::uptime_ms().saturating_sub(last_activity_ms);
                if idle_ms >= (p_lock.auto_lock_mins as u64) * 60_000 {
                    locked = true;
                    keysafe::lock();
                    lock_input.clear();
                    lock_err = false;
                    launchpad.close_immediate();
                    menubar.close();
                    spotlight.close();
                }
            }
            dirty = true;
        }

        step(&mut lap, "latido");
        // Pila USB nativa (ratón/teclado USB, webcam UVC, conexiones en caliente), touchpad
        // I2C y registro de diagnóstico.
        poll_input_devices();
        while let Some(k) = orbyt_kernel::laptop::take_key() {
            if special_key(k) {
                let blob = prefs::serialize(theme_mode, accent, wallpaper_kind);
                let _ = persist::save_state(true, &blob);
                orbyt_kernel::bootvol::confirm();
                power::shutdown();
            }
            dirty = true;
        }
        {
            let usb_st = orbyt_kernel::usb::storage::info().is_some();
            if usb_st && !prev_usb_storage {
                notifications::push_with_action(
                    "system_usb",
                    "USB",
                    "Memoria USB conectada",
                    "Disponible para leer en /Volumes/USB desde Explorer",
                    notifications::NotifKind::Info,
                    Some(AppId::Explorer),
                    Some(String::from("/Volumes/USB")),
                );
            }
            prev_usb_storage = usb_st;
            let usb_cam = orbyt_kernel::usb::camera::present();
            if usb_cam && !prev_usb_cam {
                notifications::push(
                    "system_usb",
                    "USB",
                    "Cámara USB conectada",
                    "Webcam UVC lista para Cámara y CameraKit",
                    notifications::NotifKind::Info,
                );
            }
            prev_usb_cam = usb_cam;
        }
        step(&mut lap, "aparatos");
        if wm.tick_camera_apps() {
            dirty = true;
        }
        // What Linux and Windows programs ask of OrbytOS's Kits.
        for a in kitbridge::tick() {
            dirty = true;
            apply_action(
                a,
                &mut theme_mode,
                &mut accent,
                &mut wallpaper_kind,
                &mut wallpaper_buf,
                &mut wm,
                &mut desktop_icons,
                &mut locked,
                &mut appcheck_prompt,
                &mut keysign_prompt,
                &mut ctx,
                fmt,
            );
        }

        if launchpad.tick() {
            dirty = true;
        }
        if notifications::tick() {
            dirty = true;
        }
        if osd::tick() {
            dirty = true;
        }

        step(&mut lap, "kits");
        // Periodic / debounced AHCI/NVMe persistence check
        let cur_prefs_gen = prefs::generation();
        let cur_fs_gen = fs::generation();
        let cur_visual_sig = (theme_mode, accent, wallpaper_kind);
        if cur_fs_gen != last_fs_gen {
            // Keep open file listings and the desktop folder in sync with all
            // filesystem writers, including Explorer, Terminal and downloads.
            // Open windows repaint themselves (sync_surfaces): only the desktop
            // icons and the Dock's Trash need a full recomposite here, so a busy
            // writer (downloads, apt, autosave) no longer redraws the whole screen.
            wm.refresh_explorers();
            if desktop_icons.refresh_desktop(w, h) {
                dirty = true;
            }
            let trash_now = dock::trash_full();
            if trash_now != last_trash_full {
                last_trash_full = trash_now;
                dirty = true;
            }
        }
        if cur_prefs_gen != last_prefs_gen
            || cur_fs_gen != last_fs_gen
            || cur_visual_sig != last_visual_sig
            || persist::take_dirty()
        {
            last_prefs_gen = cur_prefs_gen;
            last_fs_gen = cur_fs_gen;
            last_visual_sig = cur_visual_sig;
            pending_save_at = Some(timer::uptime_ms());
        }
        if prefs::take_security_changed() || persist::take_save_now() {
            pending_save_at = None;
            let blob = prefs::serialize(theme_mode, accent, wallpaper_kind);
            if persist::save_state(true, &blob).is_ok() {
                serial_println!("[PERSIST] Security preferences saved immediately");
            } else {
                serial_println!("[PERSIST] WARNING: immediate security save failed");
            }
        }
        // Files that could not be saved are lost at power off: say so, at most every 5 minutes.
        if let Some(why) = persist::take_save_error() {
            if save_error_shown.map_or(true, |t| timer::uptime_ms().saturating_sub(t) > 300_000) {
                save_error_shown = Some(timer::uptime_ms());
                let body = format!("{}. OrbytOS lo vuelve a intentar cada 30 segundos.", why);
                notifications::push("system", "OrbytOS", "Tus cambios no se han guardado", &body, notifications::NotifKind::Warning);
                dirty = true;
            }
        }
        if let Some(t0) = pending_save_at {
            let save_delay = if prefs::power_mode() == prefs::PowerMode::PowerSaver { 2000 } else { 800 };
            if timer::uptime_ms().saturating_sub(t0) >= save_delay {
                // Encrypting and writing happen on a thread of their own: the desktop
                // keeps running. If a save is still going, try again a bit later.
                let blob = prefs::serialize(theme_mode, accent, wallpaper_kind);
                if persist::save_state_background(true, blob) {
                    pending_save_at = None;
                }
            }
        }

        step(&mut lap, "guardar");
        ctx.theme_mode = theme_mode;
        ctx.accent = accent;
        ctx.wallpaper = wallpaper_kind;
        ctx.lang = prefs::language();
        ctx.cursor_blink_on = last_blink_state;

        if wm.sync_surfaces(&ctx) {
            dirty = true;
        }
        if option_env!("ORBYT_UI_DEMO").is_some_and(|m| m.contains("-panico"))
            && timer::uptime_ms() > 45_000
            && !persist::previous_log().is_some_and(|l| l.contains("[KERNEL PANIC]"))
        {
            panic!("fallo de prueba del sistema");
        }
        if !locked && reports::tick(&mut report) {
            dirty = true;
        }
        for action in wm.drain_host_actions() {
            dirty = true;
            match action {
                AppAction::ToggleLaunchpad => {
                    menubar.close();
                    spotlight.close();
                    mission_control.close();
                    clipboard_popup.close();
                    if launchpad.open {
                        launchpad.close();
                    } else {
                        let base_theme = Theme::from_settings(theme_mode, accent);
                        canvas.blit_full(&wallpaper_buf);
                        desktop_icons.render(&mut canvas, &base_theme);
                        wm.render(&mut canvas, &base_theme, &ctx, mx, my);
                        let running = wm.running_apps();
                        Dock::render(&mut canvas, &base_theme, mx, my, &running);
                        menubar.render(&mut canvas, &base_theme, &wm.focused_app_title(), mx, my);
                        launchpad.open_from_canvas(&canvas);
                    }
                }
                AppAction::ToggleMissionControl => {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    clipboard_popup.close();
                    mission_control.toggle(&wm);
                }
                AppAction::ToggleClipboardHistory => {
                    menubar.close();
                    spotlight.close();
                    launchpad.close();
                    mission_control.close();
                    clipboard_popup.toggle();
                }
                AppAction::TakeScreenshot => {
                    take_screenshot(&canvas, fmt);
                }
                other => {
                    let was_locked = locked;
                    apply_action(
                        other,
                        &mut theme_mode,
                        &mut accent,
                        &mut wallpaper_kind,
                        &mut wallpaper_buf,
                        &mut wm,
                        &mut desktop_icons,
                        &mut locked,
                        &mut appcheck_prompt,
                        &mut keysign_prompt,
                        &mut ctx,
                        fmt,
                    );
                    if !was_locked && locked {
                        lock_input.clear();
                        lock_err = false;
                    }
                }
            }
        }

        if rion::take_open_soon() {
            rion.show();
            dirty = true;
        }
        if rion.poll() {
            dirty = true;
        }

        let disp = prefs::snapshot();
        if !dirty {
            let free = !locked
                && !launchpad.is_visible()
                && !spotlight.open
                && !rion.open
                && !context_menu.open
                && !mission_control.open
                && !clipboard_popup.open
                && !app_switcher.open
                && !emojikit::is_open()
                && !osd::is_active()
                && !notifications::is_panel_open()
                && !notifications::has_active_banners()
                && menubar.open_menu == menubar::OpenMenu::None
                && app_drag.is_none()
                && uninstall_prompt.is_none()
                && appcheck_prompt.is_none()
                && keysign_prompt.is_none()
                && report.is_none()
                && !disp.night_shift
                && !prefs::dimmed(&disp)
                && !a11y_fx::active()
                && prefs::a11y().sleep_display_mins == 0;
            let b = Dock::bounds(w, h, &wm.running_apps());
            // With room for enlarged icons and their labels.
            let dock = orbyt_gfx::Rect::new(b.x - 24, b.y - 60, b.w + 48, b.h + 70);
            let left = wm.present_linux(&mut canvas, free, dock, &mut |c, r| {
                cursor_overlay::present_rect(c, fb_ptr, stride, r, true);
                soli::wl::SHOWN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            });
            match left {
                wm::LinuxFrame::Done => {}
                wm::LinuxFrame::Compose => dirty = true,
                wm::LinuxFrame::Later => linux_later = true,
            }
            if linux_later && timer::uptime_ms().saturating_sub(last_compose_ms) >= 100 {
                dirty = true;
            }
        }
        if !dirty {
            if let Some(sr) = phone_fast_rect.take() {
                let unobstructed = !locked
                    && !launchpad.is_visible()
                    && !spotlight.open
                    && !rion.open
                    && !context_menu.open
                    && !notifications::is_panel_open()
                    && !notifications::has_active_banners()
                    && menubar.open_menu == menubar::OpenMenu::None
                    && !wm.is_animating()
                    && !disp.night_shift
                    && !prefs::dimmed(&disp)
                    && !a11y_fx::active()
                    && sr.x >= 0
                    && sr.y >= menubar::MENUBAR_H
                    && sr.right() <= w as i32
                    && sr.bottom() <= (h as i32) - (dock::DOCK_H + 14);
                if unobstructed && wm.render_topmost_phone_screen(&mut canvas, sr) {
                    cursor_overlay::present_rect(&canvas, fb_ptr, stride, sr, true);
                } else {
                    dirty = true;
                }
            }
        } else {
            phone_fast_rect = None;
        }

        step(&mut lap, "ventanas");
        // 4. Composite & present frame if dirty
        if dirty {
            dirty = false;
            linux_later = false;
            last_compose_ms = timer::uptime_ms();
            let compose_from = timer::now_ns();
            soli::wl::COMPOSED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            let theme = Theme::from_settings(theme_mode, accent);
            canvas.blit_full(&wallpaper_buf);

            if locked {
                render_lock_screen(&mut canvas, &lock_input, lock_err);
            } else if launchpad.is_visible() && !launchpad.is_animating() {
                launchpad.render(&mut canvas, mx, my, ctx.cursor_blink_on);
            } else {
                desktop_icons.render(&mut canvas, &theme);
                wm.render(&mut canvas, &theme, &ctx, mx, my);
                let running = wm.running_apps();
                Dock::render(&mut canvas, &theme, mx, my, &running);
                wm.render_overlay_anims(&mut canvas);
                menubar.render(&mut canvas, &theme, &wm.focused_app_title(), mx, my);
                rion.render_button(&mut canvas, &theme, mx, my);
                rion.render(&mut canvas, &theme, ctx.cursor_blink_on);
                spotlight.render(&mut canvas, &theme, ctx.cursor_blink_on);
                context_menu.render(&mut canvas, &theme, mx, my);
                notifications::render(&mut canvas, &theme, mx, my);
                clipboard_popup.render(&mut canvas, &theme, mx, my);
                mission_control.render(&mut canvas, &theme, mx, my);
                app_switcher.render(&mut canvas, &theme, mx, my);
                emojikit::render(&mut canvas, &theme, mx, my);
                osd::render(&mut canvas, &theme);
                if launchpad.is_visible() {
                    launchpad.render(&mut canvas, mx, my, ctx.cursor_blink_on);
                }
                if let Some(drag) = app_drag.as_ref().filter(|d| d.active) {
                    let hint = if Dock::is_over_trash(w, h, mx, my, &running) {
                        uninstall::DragHint::Trash
                    } else if Dock::contains(w, h, mx, my, &running) {
                        uninstall::DragHint::AddToDock
                    } else if !drag.from_launchpad && dock::is_pinned(drag.app) {
                        uninstall::DragHint::RemoveFromDock
                    } else {
                        uninstall::DragHint::None
                    };
                    uninstall::render_drag_ghost(&mut canvas, &theme, drag.app, mx, my, hint);
                }
                if let Some(prompt) = uninstall_prompt.as_ref() {
                    prompt.render(&mut canvas, &theme);
                }
                if let Some(prompt) = appcheck_prompt.as_ref() {
                    prompt.render(&mut canvas, &theme);
                }
                if let Some(prompt) = keysign_prompt.as_ref() {
                    prompt.render(&mut canvas, &theme);
                }
                if let Some(d) = report.as_ref() {
                    d.render(&mut canvas, &theme, mx, my, last_blink_state);
                }
            }

            if disp.night_shift {
                canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(255, 138, 28, 34));
            }
            if prefs::dimmed(&disp) {
                let dark_a = (((100 - disp.brightness) as u16 * 190) / 70).min(200) as u8;
                if dark_a > 0 {
                    canvas.fill_rect_alpha(0, 0, w as i32, h as i32, Color::rgba(0, 0, 0, dark_a));
                }
            }
            // Accessibility: magnifier, colour filters and alert flash.
            a11y_fx::apply(&mut canvas, mx, my);
            // Energía → "Apagar la pantalla tras": black screen until the next input.
            let sleep_mins = prefs::a11y().sleep_display_mins as u64;
            if sleep_mins > 0 && timer::uptime_ms().saturating_sub(last_activity_ms) >= sleep_mins * 60_000 {
                canvas.clear(Color::BLACK);
            }

            // The cursor is drawn by the 250 Hz overlay, not into the frame: it stays fluid
            // even when a frame takes long to build (e.g. live webcam).
            cursor_overlay::composed(timer::now_ns().saturating_sub(compose_from) / 1000);
            cursor_overlay::present(&canvas, fb_ptr, stride, true);

            step(&mut lap, "dibujar");
            // The "thinking" frame is on screen now: run the (blocking) RionAI request.
            // (The local AI's answers come from a thread instead: here they are only collected.)
            let answered_apart = rion.local_running();
            if rion.run_pending() {
                dirty = true;
                // Drop input that piled up while waiting so stray keys don't leak elsewhere.
                if !answered_apart {
                    while ps2::pop_key().is_some() {}
                }
                for act in rion.take_actions() {
                    if let Some(action) = run_rion_action(act, &mut wm, &ctx) {
                        apply_action(
                            action,
                            &mut theme_mode,
                            &mut accent,
                            &mut wallpaper_kind,
                            &mut wallpaper_buf,
                            &mut wm,
                            &mut desktop_icons,
                            &mut locked,
                            &mut appcheck_prompt,
                            &mut keysign_prompt,
                            &mut ctx,
                            fmt,
                        );
                    }
                }
            }
            if let Some(q) = wm.take_rion_request() {
                rion.ask_now(&q);
                dirty = true;
            }
        }

        step(&mut lap, "rion");
        if rion.open && !rion::toolbar_enabled() {
            rion.close();
            dirty = true;
        }
        let animating = wm.is_animating()
            || launchpad.is_animating()
            || context_menu.is_animating()
            || notifications::is_animating()
            || osd::is_active()
            || Dock::is_animating();
        if animating {
            dirty = true;
            timer::sleep_ms(16);
        }

        if !had_input && !animating {
            // Nothing to do until the next interrupt: a Linux program waiting for the
            // CPU gets it meanwhile.
            orbyt_kernel::thread::idle_wait();
        }
    }
}

/// Icono de app que se está arrastrando desde el Dock o el Launchpad.
struct AppDrag {
    app: AppId,
    sx: i32,
    sy: i32,
    /// Pasa a true al moverse unos píxeles; si no, al soltar se abre la app.
    active: bool,
    from_launchpad: bool,
}

/// Desinstala la app, cierra sus ventanas y accesos directos, y devuelve el diálogo con el resultado.
fn run_uninstall(app: AppId, wm: &mut WindowManager, desktop_icons: &mut DesktopIcons) -> uninstall::UninstallPrompt {
    if uninstall::is_mandatory(app) {
        return uninstall::UninstallPrompt::mandatory(app);
    }
    // Cerrar antes de borrar: con el paquete ya borrado, `Orp(slot)` deja de resolverse.
    wm.close_all_of(app);
    let res = uninstall::uninstall(app);
    if res.is_ok() {
        desktop_icons.remove_app_shortcut(app);
        serial_println!("[UNINSTALL] {:?} desinstalada", app);
    }
    uninstall::result_prompt(app, res)
}

fn dispatch_context_menu(
    act: crate::context_menu::ContextAction,
    w: usize,
    h: usize,
    wm: &mut WindowManager,
    desktop_icons: &mut DesktopIcons,
    ctx: &AppContext,
) -> AppAction {
    use crate::context_menu::ContextAction;
    match act {
        ContextAction::None => AppAction::None,
        ContextAction::NewDesktopFolder => {
            desktop_icons.new_folder(w, h);
            AppAction::None
        }
        ContextAction::NewPostIt => AppAction::OpenApp(AppId::PostIts),
        ContextAction::DesktopPaste => {
            desktop_icons.paste_file(w, h);
            AppAction::None
        }
        ContextAction::OrganizeDesktop => {
            desktop_icons.organize(w, h);
            AppAction::None
        }
        ContextAction::OpenWallpaperSettings => {
            wm.open_settings_tab(crate::apps::settings::SettingsTab::Wallpaper, ctx);
            AppAction::None
        }
        ContextAction::OpenSettings => AppAction::OpenApp(AppId::Settings),
        ContextAction::OpenTerminal => AppAction::OpenApp(AppId::Terminal),
        ContextAction::OpenDesktopItem(i) => {
            if i == usize::MAX {
                AppAction::ToggleLaunchpad
            } else {
                desktop_icons.open_item(i)
            }
        }
        ContextAction::WallpaperDesktopItem(i) => match desktop_icons.image_path(i) {
            Some(p) => AppAction::SetWallpaperImage(p),
            None => AppAction::None,
        },
        ContextAction::CompressDesktopItem(i) => {
            if let Some(p) = desktop_icons.item_path(i) {
                zipkit::start_compress(alloc::vec![p]);
            }
            AppAction::None
        }
        ContextAction::ExtractDesktopItem(i) => {
            if let Some(p) = desktop_icons.item_path(i) {
                zipkit::start_extract(p, String::new(), Vec::new());
            }
            AppAction::None
        }
        ContextAction::CopyDesktopItem(i) => {
            desktop_icons.copy_item(i);
            AppAction::None
        }
        ContextAction::RevealDesktopItem(i) => {
            if i == usize::MAX {
                AppAction::OpenExplorerDir(String::from(orbyt_kernel::fs::TRASH_DIR))
            } else {
                desktop_icons.reveal_item_action(i)
            }
        }
        ContextAction::TrashDesktopItem(i) => {
            desktop_icons.trash_item(i);
            AppAction::None
        }
        ContextAction::DockOpen(id) => AppAction::OpenApp(id),
        ContextAction::DockPin(id) => {
            dock::pin_at(id, usize::MAX);
            AppAction::None
        }
        ContextAction::DockUnpin(id) => {
            dock::unpin(id);
            AppAction::None
        }
        ContextAction::DockClose(id) => {
            wm.close_all_of(id);
            AppAction::None
        }
        other => wm.dispatch_context_action(other, ctx),
    }
}

/// Runs one RionAI action on the desktop. Simple ones become an `AppAction`.
fn run_rion_action(act: crate::rion_actions::RionAction, wm: &mut WindowManager, ctx: &AppContext) -> Option<AppAction> {
    use crate::rion_actions::{app_by_name, RionAction};
    match act {
        RionAction::OpenApp(name) => {
            if let Some(id) = app_by_name(&name) {
                if id == AppId::Craft && !apps::craft::is_installed() {
                    return None;
                }
                if id == AppId::Dolphin && !apps::dolphin::is_installed() {
                    return None;
                }
                if id == AppId::Oreo && !apps::oreo::is_installed() {
                    return None;
                }
                return Some(AppAction::OpenApp(id));
            }
            // An installed .orp app?
            let lname = name.to_lowercase();
            crate::orp::installed_apps()
                .into_iter()
                .find(|a| a.name.to_lowercase() == lname || a.id.to_lowercase() == lname)
                .map(|a| AppAction::OpenOrpId(a.id))
        }
        RionAction::WriteNote { title, text } => {
            let _ = fs::mkdir("/Users/orbyt/Notes");
            let mut safe: String = title.chars().filter(|c| !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')).collect();
            if safe.trim().is_empty() {
                safe = String::from("Nota de RionAI");
            }
            let mut path = format!("/Users/orbyt/Notes/{}.txt", safe.trim());
            let mut n = 2;
            while fs::exists(&path) {
                path = format!("/Users/orbyt/Notes/{} {}.txt", safe.trim(), n);
                n += 1;
            }
            let _ = fs::write_file(&path, text.as_bytes());
            persist::mark_dirty();
            Some(AppAction::OpenNoteFile(path))
        }
        RionAction::OpenUrl(u) => Some(AppAction::OpenUrl(u)),
        RionAction::Search(q) => Some(AppAction::OpenUrl(format!("https://www.google.com/search?q={}", orbyt_kernel::net::url_encode(&q)))),
        RionAction::Download(u) => {
            wm.dolphin_download(&u, ctx);
            None
        }
        RionAction::CreateApp { name, desc, code } => {
            wm.craft_create_project(&name, &desc, code.as_deref(), ctx);
            None
        }
        RionAction::Wallpaper(p) => Some(AppAction::SetWallpaperImage(p)),
    }
}

fn spawn_account_bg_tick(idle_ms: u64) {
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    static RUNNING: AtomicBool = AtomicBool::new(false);
    static LAST_SPAWN_MS: AtomicU64 = AtomicU64::new(0);
    if !prefs::is_network_allowed() || !orbyt_kernel::net::is_ready() {
        return;
    }
    let now = timer::uptime_ms();
    let last = LAST_SPAWN_MS.load(Ordering::Acquire);
    if last != 0 && now.saturating_sub(last) < 15_000 {
        return;
    }
    if RUNNING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    LAST_SPAWN_MS.store(now.max(1), Ordering::Release);
    if orbyt_kernel::thread::spawn("sys:account", move || {
        let _ = account::background_tick(idle_ms);
        LAST_SPAWN_MS.store(timer::uptime_ms().max(1), Ordering::Release);
        RUNNING.store(false, Ordering::Release);
    })
    .is_err()
    {
        RUNNING.store(false, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_action(
    action: AppAction,
    theme_mode: &mut ThemeMode,
    accent: &mut AccentColor,
    wallpaper_kind: &mut WallpaperKind,
    wallpaper_buf: &mut Vec<u32>,
    wm: &mut WindowManager,
    desktop_icons: &mut DesktopIcons,
    locked: &mut bool,
    appcheck_prompt: &mut Option<appcheck::AppCheckModal>,
    keysign_prompt: &mut Option<keysign::KeySignWarningModal>,
    ctx: &mut AppContext,
    fmt: orbyt_gfx::PixelFormat,
) {
    match action {
        AppAction::None
        | AppAction::ToggleLaunchpad
        | AppAction::ToggleMissionControl
        | AppAction::ToggleClipboardHistory
        | AppAction::TakeScreenshot => {}
        AppAction::InstallDolphin => {
            let _ = apps::dolphin::install_desktop_app();
            desktop_icons.add_app_shortcut(ctx.fb_width, ctx.fb_height, "Dolphin", AppId::Dolphin);
            let blob = prefs::serialize(*theme_mode, *accent, *wallpaper_kind);
            let _ = persist::save_state(true, &blob);
        }
        AppAction::SetLanguage(lang) => {
            prefs::set_language(lang);
            ctx.lang = lang;
            i18n::update_calendar_icon(lang, prefs::snapshot().tz_offset_hours);
            wm.refresh_titles(lang);
        }
        AppAction::OpenApp(id) => {
            // Las apps desinstaladas no se pueden abrir (Spotlight, RionAI, Terminal…).
            if id.is_available() {
                if let AppId::Orp(slot) = id {
                    if wm.running_apps().contains(&AppId::Orp(slot)) {
                        wm.focus_or_open(id, ctx);
                    } else if let Some((pkg, pkg_path, ks_status)) = keysign::verify_installed_slot_online(slot) {
                        let report = appcheck::inspect_package(&pkg);
                        if ks_status.is_blocked() {
                            let msg = format!("'{}' bloqueado: {}", pkg.name, ks_status.detail_line());
                            notifications::push_with_action(
                                "keysign_blk",
                                "KeySign",
                                "Certificado bloqueado",
                                &msg,
                                notifications::NotifKind::Error,
                                Some(AppId::Settings),
                                None,
                            );
                            *keysign_prompt = Some(keysign::KeySignWarningModal::new(
                                &pkg,
                                ks_status,
                                keysign::PendingLaunch::InstalledSlot(slot),
                            ));
                        } else if report.verdict == appcheck::Verdict::Trusted {
                            wm.focus_or_open(id, ctx);
                        } else if matches!(ks_status, keysign::VerifyStatus::IndependentDeveloper { .. })
                            && report.verdict == appcheck::Verdict::UnverifiedClean
                        {
                            *keysign_prompt = Some(keysign::KeySignWarningModal::new(
                                &pkg,
                                ks_status,
                                keysign::PendingLaunch::InstalledSlot(slot),
                            ));
                        } else {
                            if report.verdict == appcheck::Verdict::Malware {
                                let msg = format!(
                                    "'{}' bloqueado: {} (riesgo {}/100)",
                                    report.app_name,
                                    report.threat_family.label(),
                                    report.malware_score
                                );
                                notifications::push_with_action(
                                    "appcheck_mal",
                                    "AppCheck",
                                    "Malware bloqueado",
                                    &msg,
                                    notifications::NotifKind::Error,
                                    Some(AppId::Settings),
                                    None,
                                );
                            }
                            *appcheck_prompt = Some(appcheck::AppCheckModal::new(
                                report,
                                keysign::PendingLaunch::InstalledSlot(slot),
                                Some(pkg_path),
                            ));
                        }
                    } else {
                        wm.focus_or_open(id, ctx);
                    }
                } else if id != AppId::TranslateKit || !wm.restore_program() {
                    wm.focus_or_open(id, ctx);
                }
            }
        }
        AppAction::OpenSettingsTab(tab) => {
            wm.open_settings_tab(tab, ctx);
        }
        AppAction::OpenExplorerDir(path) => {
            wm.open_explorer_dir(&path, ctx);
        }
        AppAction::OpenUrl(url) => {
            wm.open_browser_url(&url, ctx);
        }
        AppAction::OpenNoteFile(path) => {
            wm.open_note_file(&path, ctx);
        }
        AppAction::OpenImageFile(path) => {
            wm.open_photo_file(&path, ctx);
        }
        AppAction::OpenAudioFile(path) => {
            wm.open_audio_file(&path, ctx);
        }
        AppAction::OpenPdfFile(path) => {
            wm.open_pdf_file(&path, ctx);
        }
        AppAction::OpenZipFile(path) => {
            wm.open_zip_file(&path, ctx);
        }
        AppAction::OpenExeFile(path) => match wsoli::open(&path) {
            Ok(text) => {
                notifications::push("wsoli", "WSoli", "Abriendo", &text, notifications::NotifKind::Info);
            }
            Err(wsoli::Refused::Other(e)) => {
                notifications::push("wsoli", "WSoli", "No se puede abrir", &e, notifications::NotifKind::Error);
            }
            // Turned off or not installed yet: TranslateKit explains it and opens it after.
            Err(_) => {
                wm.focus_or_open(AppId::TranslateKit, ctx);
                apps::translatekit::request_windows(&path);
            }
        },
        AppAction::OpenOrpFile(path) => {
            match keysign::verify_orp_file_online(&path) {
                Ok((pkg, ks_status)) => {
                    let report = appcheck::inspect_package(&pkg);
                    if ks_status.is_blocked() {
                        let msg = format!("'{}' bloqueado: {}", pkg.name, ks_status.detail_line());
                        notifications::push_with_action(
                            "keysign_blk",
                            "KeySign",
                            "Certificado bloqueado",
                            &msg,
                            notifications::NotifKind::Error,
                            Some(AppId::Settings),
                            None,
                        );
                        *keysign_prompt = Some(keysign::KeySignWarningModal::new(
                            &pkg,
                            ks_status,
                            keysign::PendingLaunch::OrpFile(path),
                        ));
                    } else if report.verdict == appcheck::Verdict::Trusted {
                        wm.open_orp_file(&path, ctx);
                        if apps::dolphin::is_installed() {
                            desktop_icons.add_app_shortcut(
                                ctx.fb_width,
                                ctx.fb_height,
                                "Dolphin",
                                AppId::Dolphin,
                            );
                        }
                    } else if matches!(ks_status, keysign::VerifyStatus::IndependentDeveloper { .. })
                        && report.verdict == appcheck::Verdict::UnverifiedClean
                    {
                        *keysign_prompt = Some(keysign::KeySignWarningModal::new(
                            &pkg,
                            ks_status,
                            keysign::PendingLaunch::OrpFile(path),
                        ));
                    } else {
                        if report.verdict == appcheck::Verdict::Malware {
                            let msg = format!(
                                "'{}' bloqueado: {} (riesgo {}/100)",
                                report.app_name,
                                report.threat_family.label(),
                                report.malware_score
                            );
                            notifications::push_with_action(
                                "appcheck_mal",
                                "AppCheck",
                                "Malware bloqueado",
                                &msg,
                                notifications::NotifKind::Error,
                                Some(AppId::Settings),
                                None,
                            );
                        }
                        *appcheck_prompt = Some(appcheck::AppCheckModal::new(
                            report,
                            keysign::PendingLaunch::OrpFile(path.clone()),
                            Some(path),
                        ));
                    }
                }
                Err(e) => {
                    notifications::push_with_action(
                        "appcheck_err",
                        "AppCheck",
                        "Paquete .orp inválido",
                        e,
                        notifications::NotifKind::Error,
                        None,
                        None,
                    );
                }
            }
        }
        AppAction::OpenOrpId(id) => {
            if let Some(info) = orp::find_by_id(&id) {
                if wm.running_apps().contains(&AppId::Orp(info.slot)) {
                    wm.open_orp_id(&id, ctx);
                } else if let Some((pkg, pkg_path, ks_status)) = keysign::verify_installed_slot_online(info.slot) {
                    let report = appcheck::inspect_package(&pkg);
                    if ks_status.is_blocked() {
                        let msg = format!("'{}' bloqueado: {}", pkg.name, ks_status.detail_line());
                        notifications::push_with_action(
                            "keysign_blk",
                            "KeySign",
                            "Certificado bloqueado",
                            &msg,
                            notifications::NotifKind::Error,
                            Some(AppId::Settings),
                            None,
                        );
                        *keysign_prompt = Some(keysign::KeySignWarningModal::new(
                            &pkg,
                            ks_status,
                            keysign::PendingLaunch::OrpId(id),
                        ));
                    } else if report.verdict == appcheck::Verdict::Trusted {
                        wm.open_orp_id(&id, ctx);
                    } else if matches!(ks_status, keysign::VerifyStatus::IndependentDeveloper { .. })
                        && report.verdict == appcheck::Verdict::UnverifiedClean
                    {
                        *keysign_prompt = Some(keysign::KeySignWarningModal::new(
                            &pkg,
                            ks_status,
                            keysign::PendingLaunch::OrpId(id),
                        ));
                    } else {
                        if report.verdict == appcheck::Verdict::Malware {
                            let msg = format!(
                                "'{}' bloqueado: {} (riesgo {}/100)",
                                report.app_name,
                                report.threat_family.label(),
                                report.malware_score
                            );
                            notifications::push_with_action(
                                "appcheck_mal",
                                "AppCheck",
                                "Malware bloqueado",
                                &msg,
                                notifications::NotifKind::Error,
                                Some(AppId::Settings),
                                None,
                            );
                        }
                        *appcheck_prompt = Some(appcheck::AppCheckModal::new(
                            report,
                            keysign::PendingLaunch::OrpId(id),
                            Some(pkg_path),
                        ));
                    }
                } else {
                    wm.open_orp_id(&id, ctx);
                }
            }
        }
        AppAction::OpenKsFile(path) => {
            match keysign::install_ks_source(&path, None) {
                Ok(res) => {
                    let verb = if res.updated { "actualizada" } else { "instalada" };
                    let msg = format!(
                        "Lista KeySign '{}' {} ({} cert, {} programas firmados)",
                        res.list.name,
                        verb,
                        res.list.certs.len(),
                        res.list.programs.len()
                    );
                    notifications::push_with_action(
                        "keysign_ks",
                        "KeySign",
                        "Certificados .ks instalados",
                        &msg,
                        notifications::NotifKind::Success,
                        Some(AppId::Settings),
                        None,
                    );
                }
                Err(e) => {
                    notifications::push_with_action(
                        "keysign_err",
                        "KeySign",
                        "Error al instalar lista .ks",
                        &e,
                        notifications::NotifKind::Error,
                        None,
                        None,
                    );
                }
            }
        }
        AppAction::PreviewOrpFile(path) => {
            wm.preview_orp_file(&path, ctx);
        }
        AppAction::SetTheme(mode) => {
            *theme_mode = mode;
            osd::show_toggle(
                if mode == ThemeMode::Dark { "Modo oscuro" } else { "Modo claro" },
                true,
            );
            if fs::exists(CUSTOM_WALLPAPER_FILE) {
                return;
            }
            // Smart default wallpaper swap only if user hasn't picked a custom wallpaper
            if mode == ThemeMode::Light && *wallpaper_kind == WallpaperKind::TideNight {
                *wallpaper_kind = WallpaperKind::Tide;
                *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, *wallpaper_kind, fmt);
            } else if mode == ThemeMode::Dark && *wallpaper_kind == WallpaperKind::Tide {
                *wallpaper_kind = WallpaperKind::TideNight;
                *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, *wallpaper_kind, fmt);
            } else if mode == ThemeMode::Light && *wallpaper_kind == WallpaperKind::ObsidianOrbit {
                *wallpaper_kind = WallpaperKind::SilverMist;
                *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, *wallpaper_kind, fmt);
            } else if mode == ThemeMode::Dark && *wallpaper_kind == WallpaperKind::SilverMist {
                *wallpaper_kind = WallpaperKind::ObsidianOrbit;
                *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, *wallpaper_kind, fmt);
            }
        }
        AppAction::SetAccent(acc) => {
            *accent = acc;
        }
        AppAction::SetWallpaper(wk) => {
            *wallpaper_kind = wk;
            *wallpaper_buf = render_wallpaper(ctx.fb_width, ctx.fb_height, wk, fmt);
            if fs::exists(CUSTOM_WALLPAPER_FILE) {
                let _ = fs::remove(CUSTOM_WALLPAPER_FILE);
                persist::mark_dirty();
            }
        }
        AppAction::SetWallpaperImage(path) => {
            let norm = fs::normalize_path("/Users/orbyt", &path);
            if let Ok(bytes) = fs::read_file(&norm) {
                match orbyt_gfx::image::decode_image(&bytes) {
                    Ok(img) => {
                        *wallpaper_buf = orbyt_gfx::wallpaper::render_image_wallpaper(ctx.fb_width, ctx.fb_height, &img.rgba, img.width, img.height, fmt);
                        // Copia propia: el fondo sigue aunque se borre o mueva la foto original.
                        let _ = fs::write_file(CUSTOM_WALLPAPER_FILE, &bytes);
                        persist::mark_dirty();
                        serial_println!("[WALLPAPER] {} ({}x{})", norm, img.width, img.height);
                    }
                    Err(e) => serial_println!("[WALLPAPER] {}: {}", norm, e),
                }
            }
        }
        AppAction::KillProcess(pid) => {
            wm.kill_by_pid(pid);
        }
        AppAction::LockScreen => {
            *locked = true;
            keysafe::lock();
        }
        AppAction::Reboot => {
            let blob = prefs::serialize(*theme_mode, *accent, *wallpaper_kind);
            let _ = persist::save_state(true, &blob);
            // Reaching the menu means a new system works, even before its trial time.
            orbyt_kernel::bootvol::confirm();
            power::reboot();
        }
        AppAction::Shutdown => {
            let blob = prefs::serialize(*theme_mode, *accent, *wallpaper_kind);
            let _ = persist::save_state(true, &blob);
            orbyt_kernel::bootvol::confirm();
            power::shutdown();
        }
        AppAction::FactoryReset => {
            let _ = persist::wipe_state();
            power::reboot();
        }
    }
}

/// Captures the current screen canvas as a PNG inside `/Users/orbyt/Pictures` and sends a notification.
fn take_screenshot(canvas: &Canvas, fmt: orbyt_gfx::PixelFormat) {
    let w = canvas.width;
    let h = canvas.height;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for &px in &canvas.pixels {
        let (r, g, b) = Color::from_pixel(px, fmt);
        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(255);
    }
    let png = orbyt_gfx::png::encode_png_rgba(w as u32, h as u32, &rgba);
    let _ = fs::mkdir("/Users/orbyt/Pictures");
    let p = prefs::snapshot();
    let dt = i18n::adjust_datetime(rtc::read_datetime(), p.tz_offset_hours);
    let base = format!(
        "/Users/orbyt/Pictures/Captura_{:04}{:02}{:02}_{:02}{:02}{:02}",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    );
    let mut path = format!("{}.png", base);
    let mut n = 2u32;
    while fs::exists(&path) {
        path = format!("{}_{}.png", base, n);
        n += 1;
    }
    if fs::write_file(&path, &png).is_ok() {
        persist::mark_dirty();
        prefs::play_alert_sound(prefs::AlertTone::Shutter);
        osd::show_screenshot("Captura guardada");
        notifications::push_with_action(
            "system_screenshot",
            "Captura de pantalla",
            "Captura guardada",
            &format!("{} ({} KB)", path, png.len() / 1024),
            notifications::NotifKind::Success,
            Some(AppId::Photos),
            Some(path),
        );
    }
}

/// The user's photo wallpaper (a private copy, saved with the rest of their files).
pub const CUSTOM_WALLPAPER_FILE: &str = "/Users/orbyt/.wallpaper_image";

fn load_custom_wallpaper(w: usize, h: usize, fmt: orbyt_gfx::PixelFormat) -> Option<Vec<u32>> {
    let bytes = fs::read_file(CUSTOM_WALLPAPER_FILE).ok()?;
    let img = orbyt_gfx::image::decode_image(&bytes).ok()?;
    Some(orbyt_gfx::wallpaper::render_image_wallpaper(w, h, &img.rgba, img.width, img.height, fmt))
}

fn render_lock_screen(canvas: &mut Canvas, lock_input: &str, lock_err: bool) {
    use orbyt_gfx::webfont;
    let w = canvas.width as i32;
    let h = canvas.height as i32;
    // Tahoe-style lock screen: the wallpaper stays sharp; a soft shade at the top and the
    // bottom keeps the clock and the field legible.
    canvas.fill_rect_vgradient(0, 0, w, h / 2, Color::rgba(0, 0, 0, 70), Color::rgba(0, 0, 0, 0));
    canvas.fill_rect_vgradient(0, h - h / 3, w, h / 3, Color::rgba(0, 0, 0, 0), Color::rgba(0, 0, 0, 90));

    let p = prefs::snapshot();
    let dt = rtc::read_datetime();
    let (time_s, date_s) = i18n::format_lock_date(dt, p.lang, p.clock_24h, p.tz_offset_hours);
    let glass_theme = Theme::from_settings(ThemeMode::Dark, AccentColor::Blue);

    // Date above, huge clock below it.
    let date_sel = webfont::select(webfont::FAMILY_SANS, 22.0, 600, false);
    let dw = date_sel.measure(&date_s);
    webfont::draw(canvas, (w as f32 - dw) / 2.0, h / 8 + 20, &date_s, date_sel, Color::rgba(255, 255, 255, 235), 0.0);
    let (tw, _) = measure_text(&time_s, FontStyle::Clock120);
    draw_text(canvas, (w - tw) / 2, h / 8 + 28, &time_s, FontStyle::Clock120, Color::rgba(255, 255, 255, 238));

    let pill_y = h - 110;

    // OrbytAccount photo (local copy, works offline).
    if account::has_photo() {
        orbyt_gfx::shapes::fill_circle_aa(canvas, w / 2, pill_y - 82, 38, Color::rgba(255, 255, 255, 70));
        account::draw_photo(canvas, w / 2, pill_y - 82, 36);
    } else {
        orbyt_gfx::shapes::fill_circle_aa(canvas, w / 2, pill_y - 82, 36, Color::rgba(255, 255, 255, 46));
        draw_orbyt_logo(canvas, w / 2, pill_y - 82, 40, Color::WHITE);
    }

    let clean_user = p.user_name.trim();
    if !clean_user.is_empty() {
        let (hw, _) = measure_text(clean_user, FontStyle::Ui14Bold);
        draw_text(canvas, (w - hw) / 2, pill_y - 34, clean_user, FontStyle::Ui14Bold, Color::WHITE);
    }

    if prefs::has_password() {
        let pill_w = 260;
        let pill_x = (w - pill_w) / 2;
        let pr = orbyt_gfx::Rect::new(pill_x, pill_y, pill_w, 36);
        crate::glassui::pill(canvas, pr, 18, &glass_theme);
        if lock_err {
            stroke_rounded_rect(canvas, pr.x, pr.y, pr.w, pr.h, 18, Color::rgba(255, 120, 120, 200));
        }
        if lock_input.is_empty() {
            let ph = i18n::tr(p.lang, "Introduce la contraseña", "Enter Password", "Introdueix la contrasenya");
            let pw = measure_text(ph, FontStyle::Ui12).0;
            draw_text(canvas, pr.x + (pill_w - pw) / 2, pr.y + 11, ph, FontStyle::Ui12, Color::rgba(255, 255, 255, 200));
        } else {
            let dots = "•".repeat(lock_input.chars().count());
            let dw_s = measure_text(&dots, FontStyle::Ui14).0;
            draw_text(canvas, pr.x + (pill_w - dw_s) / 2, pr.y + 9, &dots, FontStyle::Ui14, Color::WHITE);
        }
        if lock_err {
            let err_s = i18n::tr(p.lang, "Contraseña incorrecta", "Incorrect password", "Contrasenya incorrecta");
            let ew = measure_text(err_s, FontStyle::Ui12).0;
            draw_text(canvas, (w - ew) / 2, pill_y + 46, err_s, FontStyle::Ui12, Color::rgb(255, 170, 170));
        }
    } else {
        let prompt = i18n::tr(
            p.lang,
            "Pulsa Enter o haz clic para desbloquear",
            "Press Enter or click to unlock",
            "Prem Enter o fes clic per desbloquejar",
        );
        let (pw, _) = measure_text(prompt, FontStyle::Ui14);
        let pill_w = pw + 40;
        let pr = orbyt_gfx::Rect::new((w - pill_w) / 2, pill_y, pill_w, 36);
        crate::glassui::pill(canvas, pr, 18, &glass_theme);
        draw_text(canvas, pr.x + 20, pr.y + 9, prompt, FontStyle::Ui14, Color::WHITE);
    }
}

/// Polls the input hardware that has no interrupt path of its own (xHCI: USB mouse and
/// keyboard, hot-plug, webcam; I2C-HID touchpads) and saves BOOTLOG.TXT at 30 s and 2 min
/// of uptime, and later if there is news of the Wi-Fi. Every UI loop (setup assistant included) must call this, or USB mice and
/// laptop touchpads do not move on real PCs.
/// Asks for an address when a card, a cable or a Wi-Fi network appears. Called from the loops of
/// the desktop and the setup assistant. True while an answer is awaited.
pub fn keep_online() -> bool {
    use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::{Acquire, Relaxed, Release}};
    static BUSY: AtomicBool = AtomicBool::new(false);
    static TRIES: AtomicU8 = AtomicU8::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    static LOOKED: AtomicU64 = AtomicU64::new(0);
    // The kernel is still asking for the first address (see boot_tasks).
    if boot_tasks::running(boot_tasks::NETWORK) || BUSY.load(Acquire) {
        return true;
    }
    let now = timer::uptime_ms();
    if now >= LOOKED.load(Relaxed) + 500 {
        LOOKED.store(now, Relaxed);
        if orbyt_kernel::net::e1000::plugged() {
            orbyt_kernel::net::forget_dhcp();
            TRIES.store(0, Relaxed);
        }
    }
    let tries = TRIES.load(Relaxed);
    if tries >= 3
        || !prefs::is_network_allowed()
        || !orbyt_kernel::net::is_ready()
        || orbyt_kernel::net::dhcp_acquired()
        || !orbyt_kernel::net::e1000::link_up()
        || (tries > 0 && now < ASKED.load(Relaxed) + 4000)
    {
        return false;
    }
    TRIES.store(tries + 1, Relaxed);
    ASKED.store(now, Relaxed);
    BUSY.store(true, Release);
    // Asking the router for an address takes up to 2.5 s: on a thread.
    let started = orbyt_kernel::thread::spawn("sys:dhcp", || {
        let got = orbyt_kernel::net::dhcp_acquire(2500);
        orbyt_kernel::net::wifi::tell();
        if got.is_none() {
            serial_println!("[WARN] DHCP (auto): el router no contesta");
        }
        if let Some(cfg) = got {
            serial_println!(
                "[OK] DHCP (auto): IP {} / {} gw {} dns {}",
                orbyt_kernel::net::format_ip(cfg.ip),
                orbyt_kernel::net::format_ip(cfg.mask),
                orbyt_kernel::net::format_ip(cfg.gateway),
                orbyt_kernel::net::format_ip(cfg.dns),
            );
            orbyt_kernel::refresh_boot_log();
        }
        BUSY.store(false, Release);
    });
    if started.is_err() {
        BUSY.store(false, Release);
    }
    true
}

/// Volume, brightness and wireless keys, and the power button. True: switch off.
fn special_key(k: orbyt_kernel::laptop::Special) -> bool {
    use orbyt_kernel::laptop::Special::*;
    let p = prefs::snapshot();
    match k {
        VolumeUp | VolumeDown => {
            prefs::set_volume(if k == VolumeUp { p.volume.saturating_add(5) } else { p.volume.saturating_sub(5) });
            osd::show_volume(prefs::snapshot().volume, false);
        }
        Mute => {
            prefs::toggle_mute();
            osd::show_volume(p.volume, !p.muted);
        }
        BrightnessUp | BrightnessDown => {
            prefs::set_brightness(if k == BrightnessUp { p.brightness.saturating_add(7) } else { p.brightness.saturating_sub(7) });
            osd::show_brightness(prefs::snapshot().brightness);
        }
        Wireless => prefs::toggle_airplane(),
        Power => return true,
    }
    false
}

pub fn poll_input_devices() {
    orbyt_kernel::usb::poll();
    orbyt_kernel::i2c_hid::poll();
    prefs::sync_radios();
    orbyt_kernel::hda::poll_jacks();
    use core::sync::atomic::{AtomicU8, Ordering};
    static DIAG_STAGE: AtomicU8 = AtomicU8::new(0);
    let up = timer::uptime_ms();
    let stage = DIAG_STAGE.load(Ordering::Relaxed);
    // Later, every ten seconds at most and only if the Wi-Fi has something new to tell.
    static TOLD: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let news = orbyt_kernel::net::wifi::news();
    static LAST: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
    let since = up.saturating_sub(LAST.load(Ordering::Relaxed));
    // And once a minute for the first quarter of an hour, whatever happens.
    let more = (1..90).contains(&stage) && up > 30_000 && ((since > 10_000 && news != TOLD.load(Ordering::Relaxed)) || (since > 60_000 && up < 900_000));
    if up > 20_000 {
        // It writes on the disk: once, and not here.
        static PASSED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !PASSED.swap(true, Ordering::Relaxed) && orbyt_kernel::thread::spawn("sys:arranque", orbyt_kernel::guard::passed).is_err() {
            orbyt_kernel::guard::passed();
        }
        static SAID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if orbyt_kernel::guard::level() > 0 && !SAID.swap(true, Ordering::Relaxed) {
            let lang = prefs::language();
            notifications::push(
                "settings",
                i18n::tr(lang, "Ajustes del Sistema", "System Settings", "Configuració del Sistema"),
                i18n::tr(lang, "Modo seguro", "Safe mode", "Mode segur"),
                i18n::tr(
                    lang,
                    "OrbytOS no terminó de arrancar la última vez. Ahora va sin Wi-Fi, Bluetooth ni sonido. Para probar otra vez con todo, escribe «arranque normal» en Terminal y reinicia.",
                    "OrbytOS did not finish starting last time. It now runs without Wi-Fi, Bluetooth or sound. To try again with everything, type \"arranque normal\" in Terminal and restart.",
                    "OrbytOS no va acabar d'arrencar l'última vegada. Ara va sense Wi-Fi, Bluetooth ni so. Per tornar-ho a provar amb tot, escriu «arranque normal» al Terminal i reinicia.",
                ),
                notifications::NotifKind::Warning,
            );
        }
    }
    // Early too: if a driver hangs the PC, this is all that will be known of it.
    static EARLY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    if up > 7_000 && !EARLY.swap(true, Ordering::Relaxed) {
        orbyt_kernel::save_diagnostics_apart();
    }
    if (stage == 0 && up > 30_000) || (stage == 1 && up > 120_000) || more {
        TOLD.store(news, Ordering::Relaxed);
        LAST.store(up, Ordering::Relaxed);
        DIAG_STAGE.store(stage + 1, Ordering::Relaxed);
        let (old, new) = ps2::mouse_stats();
        serial_println!("[PANTALLA] {}; ratón: {} bytes PS/2, {} informes USB/I2C", cursor_overlay::timings(), old, new);
        orbyt_kernel::save_diagnostics_apart();
    }
}

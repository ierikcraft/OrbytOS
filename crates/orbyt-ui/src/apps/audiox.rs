//! `Audiox`: Reproductor nativo de `.mp3` y `.wav` para OrbytOS + motor global para `AudioxKit`.
//! Decodifica dentro del sistema (minimp3 / WAV) y suena por el driver HDA del kernel.

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::Cell;
use orbyt_gfx::font::{draw_text, draw_text_clipped, measure_text, FontStyle};
use orbyt_gfx::icons::draw_audiox_icon;
use orbyt_gfx::shapes::{fill_circle_aa, fill_rounded_rect, fill_rounded_rect_vgradient, stroke_rounded_rect};
use orbyt_gfx::glyphs;
use orbyt_gfx::{Canvas, Color, Rect};
use orbyt_kernel::fs;
use orbyt_kernel::io;
use orbyt_kernel::memory::SpinLock;
use orbyt_kernel::net;
use orbyt_kernel::persist;
use orbyt_kernel::ps2::{KeyCode, KeyEvent};
use orbyt_kernel::timer;

use crate::apps::AppAction;
use crate::file_picker::{FilePickerModal, PickerResult};
use crate::prefs;
use crate::theme::{Theme, ThemeMode};

const MUSIC_DIR: &str = "/Users/orbyt/Music";
const FAVS_PATH: &str = "/Users/orbyt/.audiox_favs.txt";
const SIDEBAR_W: i32 = 172;
const SCAN_DIRS: [&str; 4] = [
    "/Users/orbyt/Music",
    "/Users/orbyt/Downloads",
    "/Users/orbyt/Desktop",
    "/Users/orbyt/Documents",
];

pub fn is_audio_filename(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    low.ends_with(".mp3") || low.ends_with(".wav")
}

// ───────────────────────────── Metadata Parsing ─────────────────────────────

#[derive(Clone)]
pub struct AudioMeta {
    pub title: String,
    pub artist: String,
    pub dur_ms: u64,
    pub format: &'static str,
}

fn read_id3v2_text(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let enc = bytes[0];
    let payload = &bytes[1..];
    let s = match enc {
        0 => payload
            .iter()
            .take_while(|&&b| b != 0)
            .map(|&b| b as char)
            .collect::<String>(),
        3 => {
            let cut = payload.iter().position(|&b| b == 0).unwrap_or(payload.len());
            String::from_utf8_lossy(&payload[..cut]).into_owned()
        }
        1 | 2 => {
            let body = if enc == 1 && payload.len() >= 2 && (payload[0] == 0xFF || payload[0] == 0xFE) {
                &payload[2..]
            } else {
                payload
            };
            let le = enc == 1 && payload.starts_with(&[0xFF, 0xFE]);
            let mut out = String::new();
            for pair in body.chunks_exact(2) {
                let u = if le {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                };
                if u == 0 {
                    break;
                }
                if let Some(ch) = char::from_u32(u as u32) {
                    out.push(ch);
                }
            }
            out
        }
        _ => String::new(),
    };
    let tr = s.trim();
    if tr.is_empty() { None } else { Some(String::from(tr)) }
}

fn parse_mp3_meta(name: &str, bytes: &[u8]) -> AudioMeta {
    let fallback_title = name
        .rsplit_once('.')
        .map(|(stem, _)| String::from(stem))
        .unwrap_or_else(|| String::from(name));
    let mut title = String::new();
    let mut artist = String::new();
    let mut audio_start = 0usize;

    if bytes.len() >= 10 && &bytes[0..3] == b"ID3" {
        let tag_sz = (((bytes[6] & 0x7F) as usize) << 21)
            | (((bytes[7] & 0x7F) as usize) << 14)
            | (((bytes[8] & 0x7F) as usize) << 7)
            | ((bytes[9] & 0x7F) as usize);
        let tag_end = (10 + tag_sz).min(bytes.len());
        audio_start = tag_end;
        let mut pos = 10usize;
        while pos + 10 <= tag_end {
            let fid = &bytes[pos..pos + 4];
            if fid[0] == 0 {
                break;
            }
            let fsz = u32::from_be_bytes([bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]]) as usize;
            pos += 10;
            if fsz == 0 || pos + fsz > tag_end {
                break;
            }
            let body = &bytes[pos..pos + fsz];
            if fid == b"TIT2" && title.is_empty() {
                if let Some(t) = read_id3v2_text(body) {
                    title = t;
                }
            } else if fid == b"TPE1" && artist.is_empty() {
                if let Some(a) = read_id3v2_text(body) {
                    artist = a;
                }
            }
            pos += fsz;
        }
    }

    if (title.is_empty() || artist.is_empty()) && bytes.len() >= 128 {
        let tail = &bytes[bytes.len() - 128..];
        if &tail[0..3] == b"TAG" {
            if title.is_empty() {
                let s = String::from_utf8_lossy(&tail[3..33]);
                let t = s.trim_end_matches('\0').trim();
                if !t.is_empty() {
                    title = String::from(t);
                }
            }
            if artist.is_empty() {
                let s = String::from_utf8_lossy(&tail[33..63]);
                let a = s.trim_end_matches('\0').trim();
                if !a.is_empty() {
                    artist = String::from(a);
                }
            }
        }
    }

    const MPEG1_L3_KBPS: [u64; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    let mut kbps = 128u64;
    let search_end = (audio_start + 4096).min(bytes.len());
    for i in audio_start..search_end.saturating_sub(3) {
        if bytes[i] == 0xFF && (bytes[i + 1] & 0xE6) == 0xE2 {
            let br_idx = ((bytes[i + 2] >> 4) & 0x0F) as usize;
            let k = MPEG1_L3_KBPS[br_idx];
            if k > 0 {
                kbps = k;
                break;
            }
        }
    }

    let payload_len = bytes.len().saturating_sub(audio_start) as u64;
    let dur_ms = ((payload_len * 8) / kbps.max(16)).max(1500);
    AudioMeta {
        title: if title.is_empty() { fallback_title } else { title },
        artist: if artist.is_empty() { String::from("Audio MP3") } else { artist },
        dur_ms,
        format: "MP3",
    }
}

fn parse_wav_meta(name: &str, bytes: &[u8]) -> AudioMeta {
    let title = name
        .rsplit_once('.')
        .map(|(stem, _)| String::from(stem))
        .unwrap_or_else(|| String::from(name));
    let mut byte_rate = 44100u64 * 2;
    let mut data_sz = bytes.len().saturating_sub(44) as u64;
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        let mut p = 12usize;
        while p + 8 <= bytes.len() {
            let cid = &bytes[p..p + 4];
            let csz = u32::from_le_bytes([bytes[p + 4], bytes[p + 5], bytes[p + 6], bytes[p + 7]]) as usize;
            p += 8;
            if cid == b"fmt " && csz >= 16 && p + csz <= bytes.len() {
                let br = u32::from_le_bytes([bytes[p + 8], bytes[p + 9], bytes[p + 10], bytes[p + 11]]) as u64;
                if br > 0 {
                    byte_rate = br;
                }
            } else if cid == b"data" {
                data_sz = (csz as u64).min(bytes.len().saturating_sub(p) as u64);
                break;
            }
            p = p.saturating_add(csz + (csz & 1));
        }
    }
    let dur_ms = ((data_sz * 1000) / byte_rate.max(1)).max(500);
    AudioMeta {
        title,
        artist: String::from("Audio PCM WAV"),
        dur_ms,
        format: "WAV",
    }
}

pub fn parse_audio_meta(name: &str, bytes: &[u8]) -> AudioMeta {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        parse_wav_meta(name, bytes)
    } else if name.to_ascii_lowercase().ends_with(".wav") {
        parse_wav_meta(name, bytes)
    } else {
        parse_mp3_meta(name, bytes)
    }
}

// ───────────────────────────── Global Audio Engine ─────────────────────────────

#[derive(Clone)]
pub struct AudioSnapshot {
    pub path: String,
    pub title: String,
    pub artist: String,
    pub format: &'static str,
    pub playing: bool,
    pub paused: bool,
    pub looping: bool,
    pub pos_ms: u64,
    pub dur_ms: u64,
    pub volume: u8,
    pub bars: [i32; 24],
    pub bridge_live: bool,
    pub last_error: String,
}

struct AudioEngineState {
    path: String,
    title: String,
    artist: String,
    format: &'static str,
    playing: bool,
    paused: bool,
    looping: bool,
    pos_ms: u64,
    dur_ms: u64,
    volume: u8,
    bars: [i32; 24],
    bridge_live: bool,
    last_tick_ms: u64,
    last_poll_ms: u64,
    last_error: String,
}

impl AudioEngineState {
    const fn new() -> Self {
        Self {
            path: String::new(),
            title: String::new(),
            artist: String::new(),
            format: "MP3",
            playing: false,
            paused: false,
            looping: false,
            pos_ms: 0,
            dur_ms: 0,
            volume: 80,
            bars: [6; 24],
            bridge_live: false,
            last_tick_ms: 0,
            last_poll_ms: 0,
            last_error: String::new(),
        }
    }
}

static AUDIO_ENGINE: SpinLock<AudioEngineState> = SpinLock::new(AudioEngineState::new());

/// The decoded track: PCM at its own rate and channel count, fed to the HDA driver a
/// little at a time (`FEED_AHEAD_MS` ahead) so pause/seek/volume act at once.
struct Track {
    samples: Vec<i16>,
    rate: u32,
    channels: u16,
    /// Next frame to hand to the driver.
    feed: usize,
}

static TRACK: SpinLock<Option<Track>> = SpinLock::new(None);
const FEED_AHEAD_MS: u64 = 1500;
const FEED_CHUNK_MS: u64 = 500;
/// Longest stretch of a file that is decoded (memory: ~10 min of stereo 48 kHz ≈ 110 MB).
const MAX_SECONDS: u32 = 600;

/// Decodes WAV (PCM 8/16/24/32-bit, float 32) to interleaved i16.
fn decode_wav(bytes: &[u8]) -> Option<(Vec<i16>, u32, u16)> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let (mut fmt_tag, mut ch, mut rate, mut bits) = (0u16, 0u16, 0u32, 0u16);
    let mut p = 12usize;
    while p + 8 <= bytes.len() {
        let id = &bytes[p..p + 4];
        let sz = u32::from_le_bytes([bytes[p + 4], bytes[p + 5], bytes[p + 6], bytes[p + 7]]) as usize;
        p += 8;
        if id == b"fmt " && sz >= 16 && p + 16 <= bytes.len() {
            fmt_tag = u16::from_le_bytes([bytes[p], bytes[p + 1]]);
            ch = u16::from_le_bytes([bytes[p + 2], bytes[p + 3]]);
            rate = u32::from_le_bytes([bytes[p + 4], bytes[p + 5], bytes[p + 6], bytes[p + 7]]);
            bits = u16::from_le_bytes([bytes[p + 14], bytes[p + 15]]);
            if fmt_tag == 0xFFFE && sz >= 26 && p + 26 <= bytes.len() {
                fmt_tag = u16::from_le_bytes([bytes[p + 24], bytes[p + 25]]); // extensible: sub-format
            }
        } else if id == b"data" {
            if ch == 0 || rate == 0 {
                return None;
            }
            let data = &bytes[p..(p + sz).min(bytes.len())];
            let max = MAX_SECONDS as usize * rate as usize * ch as usize;
            let out: Vec<i16> = match (fmt_tag, bits) {
                (1, 8) => data.iter().take(max).map(|&b| ((b as i16) - 128) << 8).collect(),
                (1, 16) => data.chunks_exact(2).take(max).map(|c| i16::from_le_bytes([c[0], c[1]])).collect(),
                (1, 24) => data.chunks_exact(3).take(max).map(|c| i16::from_le_bytes([c[1], c[2]])).collect(),
                (1, 32) => data.chunks_exact(4).take(max).map(|c| i16::from_le_bytes([c[2], c[3]])).collect(),
                (3, 32) => data
                    .chunks_exact(4)
                    .take(max)
                    .map(|c| {
                        let f = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                        (f.clamp(-1.0, 1.0) * 32767.0) as i16
                    })
                    .collect(),
                _ => return None,
            };
            return Some((out, rate, ch));
        }
        p = p.saturating_add(sz + (sz & 1));
    }
    None
}

fn decode_audio(name: &str, bytes: &[u8]) -> Result<(Vec<i16>, u32, u16), String> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return decode_wav(bytes).ok_or_else(|| String::from("WAV con un formato no soportado"));
    }
    match crate::media_c::decode_mp3(bytes, MAX_SECONDS) {
        Some(p) => Ok((p.samples, p.rate, p.channels)),
        None => Err(format!("No se pudo decodificar '{}' (MP3 o WAV)", name)),
    }
}

/// Starts the decoded track at `pos_ms`.
fn start_track(pos_ms: u64) {
    orbyt_kernel::hda::stop();
    if let Some(t) = TRACK.lock().as_mut() {
        let frames = t.samples.len() / t.channels.max(1) as usize;
        t.feed = ((pos_ms * t.rate as u64 / 1000) as usize).min(frames);
    }
    feed_track();
}

/// Keeps `FEED_AHEAD_MS` of the track queued in the driver. Returns false at the end.
fn feed_track() -> bool {
    if !orbyt_kernel::hda::present() {
        return true;
    }
    while orbyt_kernel::hda::queued_ms() < FEED_AHEAD_MS {
        let mut g = TRACK.lock();
        let Some(t) = g.as_mut() else { return false };
        let ch = t.channels.max(1) as usize;
        let frames = t.samples.len() / ch;
        if t.feed >= frames {
            return false;
        }
        let n = ((t.rate as u64 * FEED_CHUNK_MS / 1000) as usize).min(frames - t.feed);
        let (a, b) = (t.feed * ch, (t.feed + n) * ch);
        let chunk: Vec<i16> = t.samples[a..b].to_vec();
        let (rate, chn) = (t.rate, t.channels);
        t.feed += n;
        drop(g);
        orbyt_kernel::hda::play(&chunk, rate, chn);
    }
    true
}

/// Playback position: what was fed minus what is still queued.
fn track_pos_ms() -> Option<u64> {
    let g = TRACK.lock();
    let t = g.as_ref()?;
    let fed_ms = t.feed as u64 * 1000 / t.rate.max(1) as u64;
    Some(fed_ms.saturating_sub(orbyt_kernel::hda::queued_ms()))
}

/// Spectrum-like bars from the real amplitude around the play position.
fn track_bars(pos_ms: u64, vol: u8) -> [i32; 24] {
    let mut bars = [6i32; 24];
    let g = TRACK.lock();
    let Some(t) = g.as_ref() else { return bars };
    let ch = t.channels.max(1) as usize;
    let frames = t.samples.len() / ch;
    let start = (pos_ms * t.rate as u64 / 1000) as usize;
    let win = (t.rate as usize / 20).max(24); // 50 ms
    let per = win / 24;
    for (i, bar) in bars.iter_mut().enumerate() {
        let mut peak = 0i32;
        for k in 0..per {
            let f = start + i * per + k;
            if f >= frames {
                break;
            }
            peak = peak.max((t.samples[f * ch] as i32).abs());
        }
        *bar = (6 + peak * 88 / 32768 * (vol as i32).max(20) / 100).clamp(6, 94);
    }
    bars
}

pub fn play_bytes(name: &str, path_label: &str, bytes: &[u8]) -> Result<String, String> {
    if bytes.is_empty() {
        let mut g = AUDIO_ENGINE.lock();
        g.last_error = String::from("Archivo de audio vacío");
        return Err(g.last_error.clone());
    }
    let meta = parse_audio_meta(name, bytes);
    let decoded = decode_audio(name, bytes);
    let now = timer::uptime_ms();
    let hd = orbyt_kernel::hda::present();
    let (dur_ms, err) = match decoded {
        Ok((samples, rate, ch)) => {
            let frames = samples.len() / ch.max(1) as usize;
            let dur = frames as u64 * 1000 / rate.max(1) as u64;
            *TRACK.lock() = Some(Track { samples, rate, channels: ch, feed: 0 });
            (dur.max(1), if hd { String::new() } else { String::from("No hay tarjeta de sonido (HDA)") })
        }
        Err(e) => {
            *TRACK.lock() = None;
            (meta.dur_ms, e)
        }
    };
    orbyt_kernel::hda::set_volume(AUDIO_ENGINE.lock().volume as u32);
    let mut g = AUDIO_ENGINE.lock();
    g.path = String::from(path_label);
    g.title = meta.title.clone();
    g.artist = meta.artist;
    g.format = meta.format;
    g.dur_ms = dur_ms;
    g.pos_ms = 0;
    g.playing = true;
    g.paused = false;
    g.last_tick_ms = now;
    g.last_poll_ms = now;
    g.bridge_live = hd && err.is_empty();
    g.last_error = err;
    drop(g);
    start_track(0);
    Ok(meta.title)
}

pub fn play_file(path: &str) -> Result<String, String> {
    let norm = fs::normalize_path("/Users/orbyt", path);
    let bytes = match fs::read_file(&norm) {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("No se pudo leer '{}': {}", norm, e);
            AUDIO_ENGINE.lock().last_error = msg.clone();
            return Err(msg);
        }
    };
    let name = norm.rsplit('/').next().unwrap_or("track.mp3");
    play_bytes(name, &norm, &bytes)
}

/// Downloads an MP3/WAV over HTTP(S) and plays it.
pub fn play_url(url: &str) -> Result<String, String> {
    if !prefs::is_network_allowed() || !net::is_ready() {
        let msg = String::from("Sin conexión a Internet");
        AUDIO_ENGINE.lock().last_error = msg.clone();
        return Err(msg);
    }
    let resp = net::http_get(url, 30_000, 64_000_000).map_err(|e| {
        AUDIO_ENGINE.lock().last_error = e.clone();
        e
    })?;
    if resp.status_code >= 400 {
        let msg = format!("Audio URL HTTP {}", resp.status_code);
        AUDIO_ENGINE.lock().last_error = msg.clone();
        return Err(msg);
    }
    let leaf = url.rsplit('/').next().unwrap_or("stream.mp3");
    let leaf = leaf.split(['?', '#']).next().unwrap_or(leaf);
    let r = play_bytes(leaf, url, &resp.body);
    if r.is_ok() {
        AUDIO_ENGINE.lock().artist = String::from("Stream");
    }
    r
}

pub fn pause() {
    let pos = track_pos_ms();
    orbyt_kernel::hda::stop();
    let mut g = AUDIO_ENGINE.lock();
    if g.playing {
        g.playing = false;
        g.paused = true;
    }
    if let Some(p) = pos {
        g.pos_ms = p;
    }
    g.bars = [6; 24];
}

pub fn resume() {
    let (has_track, pos) = {
        let g = AUDIO_ENGINE.lock();
        (!g.path.is_empty(), g.pos_ms)
    };
    if !has_track {
        return;
    }
    {
        let mut g = AUDIO_ENGINE.lock();
        g.playing = true;
        g.paused = false;
        g.last_tick_ms = timer::uptime_ms();
    }
    start_track(pos);
}

pub fn toggle_play() {
    let (playing, path) = {
        let g = AUDIO_ENGINE.lock();
        (g.playing, g.path.clone())
    };
    if playing {
        pause();
    } else if !path.is_empty() {
        let paused = AUDIO_ENGINE.lock().paused;
        if paused {
            resume();
        } else if path.starts_with("http://") || path.starts_with("https://") {
            let _ = play_url(&path);
        } else {
            let _ = play_file(&path);
        }
    }
}

pub fn stop() {
    orbyt_kernel::hda::stop();
    let mut g = AUDIO_ENGINE.lock();
    g.playing = false;
    g.paused = false;
    g.pos_ms = 0;
    g.bars = [6; 24];
}

pub fn seek_ms(ms: u64) {
    let (target, playing) = {
        let mut g = AUDIO_ENGINE.lock();
        let t = ms.min(g.dur_ms);
        g.pos_ms = t;
        g.last_tick_ms = timer::uptime_ms();
        (t, g.playing)
    };
    if playing {
        start_track(target);
    } else if let Some(t) = TRACK.lock().as_mut() {
        t.feed = (target * t.rate as u64 / 1000) as usize;
    }
}

pub fn set_volume(vol: u8) {
    let cl = vol.clamp(0, 100);
    orbyt_kernel::hda::set_volume(cl as u32);
    AUDIO_ENGINE.lock().volume = cl;
}

pub fn set_loop(on: bool) {
    AUDIO_ENGINE.lock().looping = on;
}

/// Plays a tone through the sound card (PC speaker if there is none).
pub fn play_tone(freq_hz: u32, duration_ms: u64) -> bool {
    let freq = freq_hz.clamp(120, 4000);
    let dur = duration_ms.clamp(40, 1800);
    if orbyt_kernel::hda::present() {
        orbyt_kernel::hda::set_volume(AUDIO_ENGINE.lock().volume as u32);
        orbyt_kernel::hda::tone(freq, dur as u32);
        return true;
    }
    io::pc_speaker_beep(freq, dur.min(350));
    true
}

pub fn is_playing() -> bool {
    AUDIO_ENGINE.lock().playing
}

pub fn snapshot() -> AudioSnapshot {
    let g = AUDIO_ENGINE.lock();
    AudioSnapshot {
        path: g.path.clone(),
        title: g.title.clone(),
        artist: g.artist.clone(),
        format: g.format,
        playing: g.playing,
        paused: g.paused,
        looping: g.looping,
        pos_ms: g.pos_ms,
        dur_ms: g.dur_ms,
        volume: g.volume,
        bars: g.bars,
        bridge_live: g.bridge_live,
        last_error: g.last_error.clone(),
    }
}

/// Called from the window manager loop: keeps the driver fed and the UI state current.
pub fn tick_global() -> bool {
    let now = timer::uptime_ms();
    let (playing, last_tick, looping, path, vol) = {
        let g = AUDIO_ENGINE.lock();
        (g.playing, g.last_tick_ms, g.looping, g.path.clone(), g.volume)
    };
    if !playing {
        return false;
    }
    let more = feed_track();
    let real = orbyt_kernel::hda::present() && TRACK.lock().is_some();
    if real && !more && orbyt_kernel::hda::queued_ms() == 0 {
        // Finished.
        if looping && !path.is_empty() {
            start_track(0);
        } else {
            let mut g = AUDIO_ENGINE.lock();
            g.playing = false;
            g.paused = false;
            g.pos_ms = 0;
            g.bars = [6; 24];
            g.last_tick_ms = now;
        }
        return true;
    }
    if now.saturating_sub(last_tick) < 80 {
        return false;
    }
    let mut g = AUDIO_ENGINE.lock();
    if real {
        drop(g);
        let pos = track_pos_ms().unwrap_or(0);
        let bars = track_bars(pos, vol);
        g = AUDIO_ENGINE.lock();
        g.pos_ms = pos.min(g.dur_ms);
        g.bars = bars;
    } else {
        // No sound card: the clock still runs so the player behaves.
        let next = g.pos_ms.saturating_add(now.saturating_sub(last_tick));
        if g.dur_ms > 0 && next >= g.dur_ms {
            g.playing = false;
            g.pos_ms = 0;
            g.bars = [6; 24];
        } else {
            g.pos_ms = next;
        }
    }
    g.last_tick_ms = now;
    true
}

// ───────────────────────────── Seeded Default Tracks ─────────────────────────────

const SIN32: [i16; 32] = [
    0, 382, 749, 1087, 1383, 1626, 1806, 1916, 1953, 1916, 1806, 1626, 1383, 1087, 749, 382,
    0, -382, -749, -1087, -1383, -1626, -1806, -1916, -1953, -1916, -1806, -1626, -1383, -1087, -749, -382,
];

fn build_arpeggio_wav(freqs: &[u32], note_ms: u32) -> Vec<u8> {
    let sr = 22050u32;
    let per_note = (sr * note_ms) / 1000;
    let total_samples = per_note * freqs.len() as u32;
    let data_sz = total_samples * 2;
    let mut out = Vec::with_capacity(44 + data_sz as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_sz).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&(sr * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_sz.to_le_bytes());

    for &freq in freqs {
        let mut phase = 0u32;
        let step = ((freq as u64 * (32u64 << 16)) / sr as u64) as u32;
        for i in 0..per_note {
            let idx = ((phase >> 16) & 31) as usize;
            let env = if i < 400 {
                i as i32 * 8 / 400
            } else if i + 1200 > per_note {
                ((per_note - i) as i32 * 8 / 1200).max(0)
            } else {
                8
            };
            let s = ((SIN32[idx] as i32 * env) / 2).clamp(-32000, 32000) as i16;
            out.extend_from_slice(&s.to_le_bytes());
            phase = phase.wrapping_add(step);
        }
    }
    out
}

// ───────────────────────────── Audiox Player App ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum FolderFilter {
    All,
    Downloads,
    Music,
    Favorites,
}

#[derive(Clone)]
struct AudioTrack {
    path: String,
    name: String,
    title: String,
    artist: String,
    format: &'static str,
    size_bytes: usize,
    dur_ms: u64,
    /// `fs::file_stamp` when the metadata was read.
    stamp: Option<u64>,
}

pub struct AudioxApp {
    folder: FolderFilter,
    tracks: Vec<AudioTrack>,
    favs: BTreeSet<String>,
    selected: Option<usize>,
    scroll_y: i32,
    picker: Option<FilePickerModal>,
    last_rect: Cell<Rect>,
    last_fs_gen: u64,
}

impl AudioxApp {
    pub fn new() -> Self {
        let mut app = Self {
            folder: FolderFilter::All,
            tracks: Vec::new(),
            favs: Self::load_favs(),
            selected: None,
            scroll_y: 0,
            picker: None,
            last_rect: Cell::new(Rect::new(0, 0, 740, 480)),
            last_fs_gen: 0,
        };
        app.seed_samples_if_empty();
        app.refresh();
        app
    }

    fn load_favs() -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        if let Ok(raw) = fs::read_to_string(FAVS_PATH) {
            for line in raw.lines() {
                let t = line.trim();
                if !t.is_empty() {
                    set.insert(String::from(t));
                }
            }
        }
        set
    }

    fn save_favs(&self) {
        let mut s = String::new();
        for f in &self.favs {
            s.push_str(f);
            s.push('\n');
        }
        let _ = fs::write_file(FAVS_PATH, s.as_bytes());
        persist::mark_dirty();
    }

    fn has_any_audio() -> bool {
        for dir in &SCAN_DIRS {
            if let Ok(list) = fs::list_dir(dir) {
                for ent in list {
                    if !ent.is_dir && is_audio_filename(&ent.name) {
                        return true;
                    }
                }
            }
        }
        false
    }

    fn seed_samples_if_empty(&self) {
        if !fs::is_dir(MUSIC_DIR) {
            let _ = fs::mkdir(MUSIC_DIR);
        }
        // Audiox ya no trae audios de ejemplo: borra los que generaban versiones antiguas.
        let mut removed = false;
        for name in ["Orbyt_Chime.wav", "Aether_Pulse.wav"] {
            let p = format!("{}/{}", MUSIC_DIR, name);
            if fs::exists(&p) && fs::remove(&p).is_ok() {
                removed = true;
            }
        }
        if removed {
            persist::mark_dirty();
        }
    }

    pub fn refresh(&mut self) {
        let prev_sel = self.selected.and_then(|i| self.tracks.get(i).map(|t| t.path.clone()));
        // Unchanged files keep their parsed metadata: refresh runs on every
        // filesystem write, and re-reading every song each time made the whole
        // desktop stutter.
        let mut old: alloc::collections::BTreeMap<String, AudioTrack> =
            self.tracks.drain(..).map(|t| (t.path.clone(), t)).collect();
        let mut seen = BTreeSet::new();
        for dir in &SCAN_DIRS {
            let dir = fs::normalize_path("/", dir);
            let Ok(list) = fs::list_dir(&dir) else { continue };
            for ent in list {
                if ent.is_dir || !is_audio_filename(&ent.name) {
                    continue;
                }
                let full = format!("{}/{}", dir, ent.name);
                if !seen.insert(full.clone()) {
                    continue;
                }
                let stamp = fs::file_stamp(&full);
                if let Some(t) = old.remove(&full) {
                    if stamp.is_some() && t.stamp == stamp {
                        self.tracks.push(t);
                        continue;
                    }
                }
                if let Ok(bytes) = fs::read_file(&full) {
                    let meta = parse_audio_meta(&ent.name, &bytes);
                    self.tracks.push(AudioTrack {
                        path: full,
                        name: ent.name,
                        title: meta.title,
                        artist: meta.artist,
                        format: meta.format,
                        size_bytes: bytes.len(),
                        dur_ms: meta.dur_ms,
                        stamp,
                    });
                }
            }
        }
        // Files opened from elsewhere stay in the list while they exist.
        for (path, t) in old {
            if !seen.contains(&path) && t.stamp.is_some() && fs::file_stamp(&path) == t.stamp {
                self.tracks.push(t);
            }
        }
        self.tracks.sort_by(|a, b| a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()));
        self.selected = prev_sel
            .and_then(|p| self.tracks.iter().position(|t| t.path == p))
            .or_else(|| if self.tracks.is_empty() { None } else { Some(0) });
        self.last_fs_gen = fs::generation();
    }

    pub fn open_file(&mut self, path: &str) {
        self.refresh();
        let norm = fs::normalize_path("/Users/orbyt", path);
        if let Some(idx) = self.tracks.iter().position(|t| t.path == norm) {
            self.selected = Some(idx);
        } else if let Ok(bytes) = fs::read_file(&norm) {
            let name = String::from(norm.rsplit('/').next().unwrap_or("pista.mp3"));
            let meta = parse_audio_meta(&name, &bytes);
            self.tracks.insert(
                0,
                AudioTrack {
                    path: norm.clone(),
                    name,
                    title: meta.title,
                    artist: meta.artist,
                    format: meta.format,
                    size_bytes: bytes.len(),
                    dur_ms: meta.dur_ms,
                    stamp: fs::file_stamp(&norm),
                },
            );
            self.selected = Some(0);
        }
        let _ = play_file(&norm);
    }

    pub fn refresh_if_needed(&mut self) -> bool {
        let g = fs::generation();
        if g != self.last_fs_gen {
            self.refresh();
            return true;
        }
        false
    }

    pub fn tick(&mut self) -> bool {
        let mut changed = tick_global();
        if self.refresh_if_needed() {
            changed = true;
        }
        changed
    }

    fn visible_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for (i, t) in self.tracks.iter().enumerate() {
            let keep = match self.folder {
                FolderFilter::All => true,
                FolderFilter::Downloads => t.path.starts_with("/Users/orbyt/Downloads"),
                FolderFilter::Music => t.path.starts_with(MUSIC_DIR),
                FolderFilter::Favorites => self.favs.contains(&t.path),
            };
            if keep {
                out.push(i);
            }
        }
        out
    }

    fn fmt_time(ms: u64) -> String {
        let s = ms / 1000;
        format!("{:02}:{:02}", s / 60, s % 60)
    }

    fn fav_count(&self) -> usize {
        self.tracks.iter().filter(|t| self.favs.contains(&t.path)).count()
    }

    fn main_rects(rect: Rect) -> (Rect, Rect, Rect, [Rect; 5], Rect, Rect) {
        let mx = rect.x + SIDEBAR_W + 1;
        let mw = (rect.w - SIDEBAR_W - 1).max(240);
        let hero = Rect::new(mx + 14, rect.y + 12, mw - 28, 126);
        let fav_btn = Rect::new(hero.right() - 36, hero.y + 12, 26, 26);

        let prog = Rect::new(mx + 14, hero.bottom() + 12, mw - 28, 14);
        let ctrl_y = prog.bottom() + 18;
        let cx = mx + mw / 2;
        let play_btn = Rect::new(cx - 18, ctrl_y - 2, 36, 36);
        let prev_btn = Rect::new(play_btn.x - 44, ctrl_y + 2, 34, 28);
        let next_btn = Rect::new(play_btn.right() + 10, ctrl_y + 2, 34, 28);
        let stop_btn = Rect::new(prev_btn.x - 42, ctrl_y + 2, 32, 28);
        let loop_btn = Rect::new(next_btn.right() + 10, ctrl_y + 2, 62, 28);

        let vol_r = Rect::new(mx + mw - 122, ctrl_y + 10, 102, 12);
        let list_y = ctrl_y + 42;
        let list_r = Rect::new(mx + 14, list_y, mw - 28, (rect.bottom() - list_y - 10).max(40));
        (hero, fav_btn, prog, [prev_btn, play_btn, next_btn, stop_btn, loop_btn], vol_r, list_r)
    }

    fn play_track_idx(&mut self, idx: usize) {
        if let Some(t) = self.tracks.get(idx) {
            self.selected = Some(idx);
            let p = t.path.clone();
            let _ = play_file(&p);
        }
    }

    fn step_track(&mut self, dir: i32) {
        let vis = self.visible_indices();
        if vis.is_empty() {
            return;
        }
        let cur_vis = self
            .selected
            .and_then(|s| vis.iter().position(|&idx| idx == s))
            .unwrap_or(0);
        let n = vis.len() as i32;
        let next_vis = ((cur_vis as i32 + dir).rem_euclid(n)) as usize;
        self.play_track_idx(vis[next_vis]);
    }

    pub fn render(&self, canvas: &mut Canvas, rect: Rect, theme: &Theme) {
        self.last_rect.set(rect);
        let snap = snapshot();

        // Sidebar
        canvas.fill_rect(rect.x, rect.y, SIDEBAR_W, rect.h, theme.sidebar_bg);
        canvas.fill_rect(rect.x + SIDEBAR_W, rect.y, 1, rect.h, theme.divider);
        draw_text(canvas, rect.x + 14, rect.y + 14, "Audiox", FontStyle::Ui14Bold, theme.text_primary);

        let dl_cnt = self.tracks.iter().filter(|t| t.path.starts_with("/Users/orbyt/Downloads")).count();
        let mu_cnt = self.tracks.iter().filter(|t| t.path.starts_with(MUSIC_DIR)).count();
        let tabs = [
            (FolderFilter::All, "Todas", self.tracks.len()),
            (FolderFilter::Downloads, "Descargas", dl_cnt),
            (FolderFilter::Music, "Música", mu_cnt),
            (FolderFilter::Favorites, "Favoritos", self.fav_count()),
        ];
        for (i, (f, label, cnt)) in tabs.iter().enumerate() {
            let ry = rect.y + 44 + i as i32 * 32;
            let active = self.folder == *f;
            if active {
                crate::liquidkit::select(canvas, "audiox.sidebar", i as u64, orbyt_gfx::Rect::new(rect.x + 8, ry, SIDEBAR_W - 16, 28), 7, theme.accent);
            }
            let fg = if active { Color::WHITE } else { theme.text_primary };
            draw_text(canvas, rect.x + 18, ry + 6, label, FontStyle::Ui12, fg);
            let cs = format!("{}", cnt);
            let cw = measure_text(&cs, FontStyle::Ui12).0;
            draw_text(
                canvas,
                rect.x + SIDEBAR_W - 18 - cw,
                ry + 6,
                &cs,
                FontStyle::Ui12,
                if active { Color::rgba(255, 255, 255, 220) } else { theme.text_muted },
            );
        }

        let open_btn = Rect::new(rect.x + 12, rect.bottom() - 78, SIDEBAR_W - 24, 28);
        let ref_btn = Rect::new(rect.x + 12, rect.bottom() - 42, SIDEBAR_W - 24, 28);
        fill_rounded_rect(canvas, open_btn.x, open_btn.y, open_btn.w, open_btn.h, 7, theme.accent);
        let ow = measure_text("Abrir .mp3 / .wav", FontStyle::Ui12).0;
        draw_text(canvas, open_btn.x + ((open_btn.w - ow) / 2).max(4), open_btn.y + 7, "Abrir .mp3 / .wav", FontStyle::Ui12, Color::WHITE);

        fill_rounded_rect(canvas, ref_btn.x, ref_btn.y, ref_btn.w, ref_btn.h, 7, theme.surface_elevated);
        stroke_rounded_rect(canvas, ref_btn.x, ref_btn.y, ref_btn.w, ref_btn.h, 7, theme.divider);
        let rw = measure_text("Actualizar", FontStyle::Ui12).0;
        draw_text(canvas, ref_btn.x + (ref_btn.w - rw) / 2, ref_btn.y + 7, "Actualizar", FontStyle::Ui12, theme.text_primary);

        // Main pane
        let mx = rect.x + SIDEBAR_W + 1;
        let mw = (rect.w - SIDEBAR_W - 1).max(240);
        canvas.fill_rect(mx, rect.y, mw, rect.h, theme.window_bg);

        let (hero, fav_btn, prog, ctrls, vol_r, list_r) = Self::main_rects(rect);
        let [prev_btn, play_btn, next_btn, stop_btn, loop_btn] = ctrls;

        // Now playing card
        fill_rounded_rect(canvas, hero.x, hero.y, hero.w, hero.h, 12, theme.surface_elevated);
        stroke_rounded_rect(canvas, hero.x, hero.y, hero.w, hero.h, 12, theme.divider);

        let art_x = hero.x + 16;
        let art_y = hero.y + 18;
        draw_audiox_icon(canvas, art_x, art_y, 88);

        let cur_track = self.selected.and_then(|i| self.tracks.get(i));
        let active_title = if !snap.title.is_empty() {
            snap.title.clone()
        } else if let Some(t) = cur_track {
            t.title.clone()
        } else {
            String::from("Sin pista seleccionada")
        };
        let active_sub = if !snap.last_error.is_empty() {
            snap.last_error.clone()
        } else if !snap.artist.is_empty() {
            format!("{} • {}", snap.artist, if snap.playing { "Reproduciendo" } else if snap.paused { "En pausa" } else { "Listo" })
        } else if let Some(t) = cur_track {
            format!("{} • {}", t.artist, t.path)
        } else {
            String::from("Descarga un .mp3 en Dolphin o abre un archivo")
        };
        let active_fmt = if !snap.path.is_empty() {
            snap.format
        } else {
            cur_track.map(|t| t.format).unwrap_or("MP3")
        };

        let tx = art_x + 104;
        let tw = (fav_btn.x - tx - 8).max(80);
        let pill_col = if active_fmt == "MP3" { Color::rgb(236, 72, 153) } else { Color::rgb(14, 165, 233) };
        fill_rounded_rect(canvas, tx, hero.y + 14, 42, 18, 5, pill_col.with_alpha(48));
        draw_text(canvas, tx + 9, hero.y + 16, active_fmt, FontStyle::Ui12, pill_col);
        if snap.playing {
            let src_txt = if snap.bridge_live { "Audio HD" } else { "Local" };
            draw_text(canvas, tx + 50, hero.y + 16, src_txt, FontStyle::Ui12, Color::rgb(52, 211, 153));
        }

        draw_text_clipped(canvas, tx, hero.y + 38, tw, &active_title, FontStyle::Ui14Bold, theme.text_primary);
        draw_text_clipped(canvas, tx, hero.y + 58, tw, &active_sub, FontStyle::Ui12, theme.text_secondary);

        // Favorite star/heart
        let active_path = if !snap.path.is_empty() {
            Some(snap.path.as_str())
        } else {
            cur_track.map(|t| t.path.as_str())
        };
        let is_fav = active_path.is_some_and(|p| self.favs.contains(p));
        fill_rounded_rect(canvas, fav_btn.x, fav_btn.y, fav_btn.w, fav_btn.h, 6, theme.window_bg);
        glyphs::draw_heart(
            canvas,
            fav_btn.x + fav_btn.w / 2,
            fav_btn.y + fav_btn.h / 2,
            16,
            is_fav,
            if is_fav { Color::rgb(250, 45, 85) } else { theme.text_muted },
        );

        // 24-bar Equalizer inside hero bottom-right
        let eq_x = tx;
        let eq_w = (hero.right() - eq_x - 16).max(80);
        let eq_y = hero.bottom() - 36;
        let bw = ((eq_w - 23 * 3) / 24).max(3);
        for i in 0..24 {
            let bx = eq_x + i as i32 * (bw + 3);
            let pct = if snap.playing { snap.bars[i] } else { 6 };
            let bh = (pct * 26 / 100).max(3);
            let col = if !snap.playing {
                theme.divider
            } else if i < 12 {
                Color::rgb(244, 63, 94)
            } else {
                Color::rgb(139, 92, 246)
            };
            fill_rounded_rect(canvas, bx, eq_y + 26 - bh, bw, bh, 2, col);
        }

        // Progress scrubber + timestamps
        let cur_dur = if snap.dur_ms > 0 {
            snap.dur_ms
        } else {
            cur_track.map(|t| t.dur_ms).unwrap_or(0)
        };
        let cur_pos = snap.pos_ms.min(cur_dur);
        let track_r = Rect::new(prog.x, prog.y + 4, prog.w, 6);
        fill_rounded_rect(canvas, track_r.x, track_r.y, track_r.w, track_r.h, 3, theme.surface_elevated);
        if cur_dur > 0 {
            let filled = ((cur_pos * track_r.w as u64) / cur_dur) as i32;
            if filled > 0 {
                fill_rounded_rect_vgradient(
                    canvas,
                    track_r.x,
                    track_r.y,
                    filled.min(track_r.w),
                    track_r.h,
                    3,
                    Color::rgb(255, 55, 95),
                    Color::rgb(139, 92, 246),
                );
            }
            let kx = (track_r.x + filled).clamp(track_r.x + 4, (track_r.right() - 4).max(track_r.x + 4));
            fill_circle_aa(canvas, kx, track_r.y + 3, 5, Color::WHITE);
        }
        draw_text(canvas, prog.x, prog.bottom() + 2, &Self::fmt_time(cur_pos), FontStyle::Ui12, theme.text_muted);
        let ds = Self::fmt_time(cur_dur);
        let dw = measure_text(&ds, FontStyle::Ui12).0;
        draw_text(canvas, prog.right() - dw, prog.bottom() + 2, &ds, FontStyle::Ui12, theme.text_muted);

        // Transport controls
        // Transport: real vector symbols, flat like Apple Music (no boxes around them).
        let hover_bg = theme.text_primary.with_alpha(14);
        for (i, r) in [stop_btn, prev_btn, next_btn].into_iter().enumerate() {
            let (gx, gy) = (r.x + r.w / 2, r.y + r.h / 2);
            fill_rounded_rect(canvas, r.x, r.y, r.w, r.h, r.h / 2, hover_bg);
            match i {
                0 => glyphs::draw_stop(canvas, gx, gy, 13, theme.text_primary),
                1 => glyphs::draw_skip(canvas, gx, gy, 18, false, theme.text_primary),
                _ => glyphs::draw_skip(canvas, gx, gy, 18, true, theme.text_primary),
            }
        }

        let (pcx, pcy) = (play_btn.x + play_btn.w / 2, play_btn.y + play_btn.h / 2);
        fill_circle_aa(canvas, pcx, pcy + 1, 19, Color::rgba(0, 0, 0, 40));
        fill_circle_aa(canvas, pcx, pcy, 18, Color::rgb(250, 45, 85));
        if snap.playing {
            glyphs::draw_pause(canvas, pcx, pcy, 17, Color::WHITE);
        } else {
            glyphs::draw_play(canvas, pcx + 1, pcy, 17, Color::WHITE);
        }

        fill_rounded_rect(
            canvas,
            loop_btn.x,
            loop_btn.y,
            loop_btn.w,
            loop_btn.h,
            7,
            if snap.looping { theme.accent } else { theme.surface_elevated },
        );
        if !snap.looping {
            stroke_rounded_rect(canvas, loop_btn.x, loop_btn.y, loop_btn.w, loop_btn.h, 7, theme.divider);
        }
        let rep_col = if snap.looping { Color::WHITE } else { theme.text_primary };
        glyphs::draw_repeat(canvas, loop_btn.x + 17, loop_btn.y + loop_btn.h / 2, 16, rep_col);
        draw_text(canvas, loop_btn.x + 29, loop_btn.y + 7, if snap.looping { "On" } else { "Off" }, FontStyle::Ui12, rep_col);

        // Volume slider (right side of controls)
        let waves = if snap.volume == 0 { 0 } else if snap.volume < 50 { 1 } else { 2 };
        glyphs::draw_speaker(canvas, vol_r.x - 14, vol_r.y + 6, 18, waves, theme.text_secondary);
        fill_rounded_rect(canvas, vol_r.x, vol_r.y + 3, vol_r.w, 6, 3, theme.surface_elevated);
        let vf = (snap.volume as i32 * vol_r.w) / 100;
        if vf > 0 {
            fill_rounded_rect(canvas, vol_r.x, vol_r.y + 3, vf, 6, 3, theme.accent);
        }
        fill_circle_aa(canvas, (vol_r.x + vf).clamp(vol_r.x + 4, (vol_r.right() - 4).max(vol_r.x + 4)), vol_r.y + 6, 5, Color::WHITE);

        // Library track list
        fill_rounded_rect(canvas, list_r.x, list_r.y, list_r.w, list_r.h, 10, theme.surface_elevated.with_alpha(120));
        stroke_rounded_rect(canvas, list_r.x, list_r.y, list_r.w, list_r.h, 10, theme.divider);
        let vis = self.visible_indices();
        canvas.push_clip(list_r);
        if vis.is_empty() {
            draw_text_clipped(
                canvas,
                list_r.x + 16,
                list_r.y + 18,
                list_r.w - 32,
                "No hay pistas .mp3 o .wav en esta vista",
                FontStyle::Ui12,
                theme.text_muted,
            );
        } else {
            let row_h = 44;
            for (row_i, &idx) in vis.iter().enumerate() {
                let ry = list_r.y + 6 + row_i as i32 * row_h - self.scroll_y;
                if ry + row_h < list_r.y || ry > list_r.bottom() {
                    continue;
                }
                let t = &self.tracks[idx];
                let is_sel = self.selected == Some(idx);
                let is_now = !snap.path.is_empty() && snap.path == t.path;
                let row_r = Rect::new(list_r.x + 6, ry, list_r.w - 12, row_h - 4);
                if is_now {
                    fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, Color::rgba(244, 63, 94, 42));
                    stroke_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, Color::rgba(244, 63, 94, 150));
                } else if is_sel {
                    fill_rounded_rect(canvas, row_r.x, row_r.y, row_r.w, row_r.h, 7, theme.accent.with_alpha(38));
                }

                let bcol = if t.format == "MP3" { Color::rgb(236, 72, 153) } else { Color::rgb(14, 165, 233) };
                fill_rounded_rect(canvas, row_r.x + 8, row_r.y + 10, 36, 18, 4, bcol.with_alpha(45));
                draw_text(canvas, row_r.x + 14, row_r.y + 12, t.format, FontStyle::Ui12, bcol);

                let dur_s = Self::fmt_time(t.dur_ms);
                let dur_w = measure_text(&dur_s, FontStyle::Ui12).0;
                draw_text(canvas, row_r.right() - dur_w - 10, row_r.y + 13, &dur_s, FontStyle::Ui12, theme.text_muted);

                let text_w = (row_r.w - 56 - dur_w - 18).max(40);
                let t_col = if is_now { Color::rgb(255, 110, 145) } else { theme.text_primary };
                draw_text_clipped(canvas, row_r.x + 52, row_r.y + 5, text_w, &t.title, FontStyle::Ui14, t_col);
                draw_text_clipped(canvas, row_r.x + 52, row_r.y + 22, text_w, &t.path, FontStyle::Ui12, theme.text_muted);
            }
        }
        canvas.pop_clip();

        if let Some(ref fp) = self.picker {
            fp.render(canvas, rect, theme);
        }
    }

    pub fn on_mouse_down(&mut self, rect: Rect, mx: i32, my: i32) -> AppAction {
        if let Some(mut fp) = self.picker.take() {
            match fp.on_mouse_down(rect, mx, my) {
                PickerResult::Open => {
                    self.picker = Some(fp);
                }
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => {
                    self.open_file(&path);
                }
            }
            return AppAction::None;
        }

        if mx >= rect.x && mx < rect.x + SIDEBAR_W {
            let filters = [
                FolderFilter::All,
                FolderFilter::Downloads,
                FolderFilter::Music,
                FolderFilter::Favorites,
            ];
            for (i, &f) in filters.iter().enumerate() {
                if Rect::new(rect.x + 8, rect.y + 44 + i as i32 * 32, SIDEBAR_W - 16, 28).contains(mx, my) {
                    self.folder = f;
                    self.scroll_y = 0;
                    return AppAction::None;
                }
            }
            if Rect::new(rect.x + 12, rect.bottom() - 78, SIDEBAR_W - 24, 28).contains(mx, my) {
                self.picker = Some(FilePickerModal::new(
                    "Audiox — Abrir .mp3 / .wav",
                    "/Users/orbyt/Downloads",
                    ".mp3,.wav",
                ));
                return AppAction::None;
            }
            if Rect::new(rect.x + 12, rect.bottom() - 42, SIDEBAR_W - 24, 28).contains(mx, my) {
                self.refresh();
                return AppAction::None;
            }
            return AppAction::None;
        }

        let (_, fav_btn, prog, ctrls, vol_r, list_r) = Self::main_rects(rect);
        let [prev_btn, play_btn, next_btn, stop_btn, loop_btn] = ctrls;

        if fav_btn.contains(mx, my) {
            let p_opt = {
                let s = snapshot();
                if !s.path.is_empty() {
                    Some(s.path)
                } else {
                    self.selected.and_then(|i| self.tracks.get(i).map(|t| t.path.clone()))
                }
            };
            if let Some(p) = p_opt {
                if !self.favs.remove(&p) {
                    self.favs.insert(p);
                }
                self.save_favs();
            }
            return AppAction::None;
        }

        let prog_hit = Rect::new(prog.x, prog.y - 4, prog.w, 22);
        if prog_hit.contains(mx, my) {
            let s = snapshot();
            let dur = if s.dur_ms > 0 {
                s.dur_ms
            } else {
                self.selected.and_then(|i| self.tracks.get(i).map(|t| t.dur_ms)).unwrap_or(0)
            };
            if dur > 0 {
                let rel = (mx - prog.x).clamp(0, (prog.w).max(0)) as u64;
                seek_ms((rel * dur) / prog.w.max(1) as u64);
            }
            return AppAction::None;
        }

        let vol_hit = Rect::new(vol_r.x - 4, vol_r.y - 6, vol_r.w + 8, 24);
        if vol_hit.contains(mx, my) {
            let v = (((mx - vol_r.x).clamp(0, (vol_r.w).max(0)) * 100) / vol_r.w.max(1)) as u8;
            set_volume(v);
            return AppAction::None;
        }

        if play_btn.contains(mx, my) {
            let s = snapshot();
            if s.playing || !s.path.is_empty() {
                toggle_play();
            } else if let Some(idx) = self.selected {
                self.play_track_idx(idx);
            }
            return AppAction::None;
        }
        if stop_btn.contains(mx, my) {
            stop();
            return AppAction::None;
        }
        if prev_btn.contains(mx, my) {
            self.step_track(-1);
            return AppAction::None;
        }
        if next_btn.contains(mx, my) {
            self.step_track(1);
            return AppAction::None;
        }
        if loop_btn.contains(mx, my) {
            let cur = snapshot().looping;
            set_loop(!cur);
            return AppAction::None;
        }

        if list_r.contains(mx, my) {
            let vis = self.visible_indices();
            let row_h = 44;
            let rel_y = my - (list_r.y + 6) + self.scroll_y;
            if rel_y >= 0 {
                let r_idx = (rel_y / row_h) as usize;
                if let Some(&track_idx) = vis.get(r_idx) {
                    self.play_track_idx(track_idx);
                }
            }
        }
        AppAction::None
    }

    pub fn on_key(&mut self, key: KeyEvent) -> AppAction {
        if !key.pressed {
            return AppAction::None;
        }
        if let Some(mut fp) = self.picker.take() {
            match fp.on_key(self.last_rect.get(), key) {
                PickerResult::Open => self.picker = Some(fp),
                PickerResult::Cancelled => {}
                PickerResult::Selected(path) => self.open_file(&path),
            }
            return AppAction::None;
        }
        match key.code {
            KeyCode::Char(' ') => {
                let s = snapshot();
                if s.playing || !s.path.is_empty() {
                    toggle_play();
                } else if let Some(idx) = self.selected {
                    self.play_track_idx(idx);
                }
            }
            KeyCode::Char('s') | KeyCode::Char('S') => stop(),
            KeyCode::Left => {
                let s = snapshot();
                seek_ms(s.pos_ms.saturating_sub(5000));
            }
            KeyCode::Right => {
                let s = snapshot();
                seek_ms(s.pos_ms.saturating_add(5000));
            }
            KeyCode::Up => {
                let vis = self.visible_indices();
                if !vis.is_empty() {
                    let cur = self.selected.and_then(|s| vis.iter().position(|&v| v == s)).unwrap_or(0);
                    self.selected = Some(vis[cur.saturating_sub(1)]);
                }
            }
            KeyCode::Down => {
                let vis = self.visible_indices();
                if !vis.is_empty() {
                    let cur = self.selected.and_then(|s| vis.iter().position(|&v| v == s)).unwrap_or(0);
                    let nxt = (cur + 1).min(vis.len() - 1);
                    self.selected = Some(vis[nxt]);
                }
            }
            KeyCode::Enter => {
                if let Some(idx) = self.selected {
                    self.play_track_idx(idx);
                }
            }
            _ => {}
        }
        AppAction::None
    }

    pub fn on_scroll(&mut self, delta: i32) {
        if let Some(ref mut fp) = self.picker {
            fp.on_scroll(delta);
            return;
        }
        let max_s = (self.visible_indices().len() as i32 * 44 - 160).max(0);
        self.scroll_y = (self.scroll_y + delta * 36).clamp(0, (max_s).max(0));
    }
}

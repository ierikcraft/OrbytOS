//! Media codecs compiled from C into `qjs.lib` by `build.rs`: libwebp's decoder (WebP
//! images) and minimp3 (MP3 audio). Everything decodes inside OrbytOS.

use alloc::vec::Vec;

use orbyt_gfx::png::DecodedPng;

extern "C" {
    fn owebp_decode(data: *const u8, len: usize, w: *mut i32, h: *mut i32) -> *mut u8;
    fn owebp_free(p: *mut u8);
    fn omp3_decode(buf: *const u8, len: usize, max_values: usize, count: *mut usize, hz: *mut i32, channels: *mut i32) -> *mut i16;
    fn free(p: *mut u8);
}

/// Registers libwebp as the full WebP decoder of `orbyt_gfx::image::decode_image`, and
/// checks both codecs once on tiny built-in files (result in the serial log).
pub fn init() {
    orbyt_gfx::webp::set_full_decoder(decode_webp);
    match orbyt_gfx::image::decode_image(include_bytes!("selftest/selftest.webp")) {
        Ok(i) => {
            let a = i.rgba.get(15 * 4 + 3).copied().unwrap_or(0);
            orbyt_kernel::serial_println!("[OK] WebP (libwebp): {}x{}, alfa {}", i.width, i.height, a);
        }
        Err(e) => orbyt_kernel::serial_println!("[WARN] WebP (libwebp): {}", e),
    }
    match decode_mp3(include_bytes!("selftest/selftest.mp3"), 5) {
        Some(p) => orbyt_kernel::serial_println!(
            "[OK] MP3 (minimp3): {} muestras, {} Hz, {} canal(es)",
            p.samples.len(),
            p.rate,
            p.channels
        ),
        None => orbyt_kernel::serial_println!("[WARN] MP3 (minimp3): no decodifica"),
    }
}

fn decode_webp(d: &[u8]) -> Option<DecodedPng> {
    let (mut w, mut h) = (0i32, 0i32);
    // SAFETY: libwebp reads `d` only; the result is a malloc'd w*h*4 buffer or NULL.
    let p = unsafe { owebp_decode(d.as_ptr(), d.len(), &mut w, &mut h) };
    if p.is_null() || w <= 0 || h <= 0 {
        return None;
    }
    let n = w as usize * h as usize * 4;
    let rgba = unsafe { core::slice::from_raw_parts(p, n) }.to_vec();
    unsafe { owebp_free(p) };
    Some(DecodedPng { width: w as u32, height: h as u32, rgba })
}

/// Decoded PCM: interleaved 16-bit samples.
pub struct Pcm {
    pub samples: Vec<i16>,
    pub rate: u32,
    pub channels: u16,
}

/// Decodes an MP3 file (at most `max_seconds` of it) to PCM.
pub fn decode_mp3(data: &[u8], max_seconds: u32) -> Option<Pcm> {
    let (mut count, mut hz, mut ch) = (0usize, 0i32, 0i32);
    let max_values = max_seconds as usize * 48_000 * 2;
    // SAFETY: minimp3 reads `data` only; the result is a malloc'd buffer of `count` i16.
    let p = unsafe { omp3_decode(data.as_ptr(), data.len(), max_values, &mut count, &mut hz, &mut ch) };
    if p.is_null() {
        return None;
    }
    let samples = unsafe { core::slice::from_raw_parts(p, count) }.to_vec();
    unsafe { free(p as *mut u8) };
    if count == 0 || hz <= 0 || ch <= 0 {
        return None;
    }
    Some(Pcm { samples, rate: hz as u32, channels: ch as u16 })
}

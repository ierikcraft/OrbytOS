//! Builds the vendored C libraries for the kernel with the bundled Zig toolchain
//! (`tools/zig`, i.e. clang) as one freestanding Win64 COFF library:
//! - QuickJS (`quickjs/`), the JavaScript engine;
//! - libwebp's decoder (`webp/`), for WebP images;
//! - minimp3 (`mp3/`), for MP3 audio;
//! - the local AI engine (`aero/`), OrbytOS's own, for processors with AVX2.
//!
//! The C code gets no system headers: `quickjs/include` is OrbytOS's minimal libc,
//! implemented in `quickjs/orbyt_libc.c` and `src/qjs/libc.rs`.

use std::env;
use std::path::PathBuf;
use std::process::Command;

const QJS_DIR: &str = "quickjs-2026-06-04";
const WEBP_DIR: &str = "libwebp-1.5.0";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=quickjs");
    println!("cargo:rerun-if-changed=webp/orbyt_webp.c");
    println!("cargo:rerun-if-changed=mp3");
    println!("cargo:rerun-if-changed=aero");
    println!("cargo:rerun-if-env-changed=ORBYT_ZIG");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("uefi") {
        return;
    }
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let qdir = manifest.join("quickjs");
    let zig = env::var("ORBYT_ZIG").map(PathBuf::from).unwrap_or_else(|_| manifest.join("../../tools/zig/zig.exe"));
    if !zig.exists() {
        panic!("No se encuentra el compilador Zig en {} (define ORBYT_ZIG)", zig.display());
    }
    let src = qdir.join(QJS_DIR);
    let mut files: Vec<PathBuf> = ["cutils", "libregexp", "libunicode", "dtoa", "quickjs"].iter().map(|f| src.join(format!("{f}.c"))).collect();
    files.push(qdir.join("orbyt_glue.c"));
    files.push(qdir.join("orbyt_libc.c"));
    // libwebp: the decoder only (dec + the dsp/utils it uses), no encoder, no threads.
    let wroot = manifest.join("webp").join(WEBP_DIR);
    for sub in ["dec", "dsp", "utils"] {
        let dir = wroot.join("src").join(sub);
        let mut names: Vec<PathBuf> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.path()).collect();
        names.sort();
        for f in names {
            let n = f.file_name().unwrap().to_string_lossy().to_string();
            let skip = ["enc", "cost", "ssim", "_mips", "_msa", "_neon", "bit_writer", "huffman_encode", "quant_levels_utils"];
            if n.ends_with(".c") && !skip.iter().any(|k| n.contains(k)) {
                files.push(f);
            }
        }
    }
    files.push(manifest.join("webp").join("orbyt_webp.c"));
    files.push(manifest.join("mp3").join("orbyt_mp3.c"));
    files.push(manifest.join("aero").join("aero.c"));

    let common: Vec<String> = [
        "-target",
        "x86_64-windows-gnu",
        "-mcpu=baseline",
        "-ffreestanding",
        "-nostdlibinc",
        "-U_WIN32",
        "-U_WIN64",
        "-UWIN32",
        "-UWIN64",
        "-U__MINGW32__",
        "-U__MINGW64__",
        // 32-bit BigInt limbs: avoids __int128 helpers whose ABI differs from compiler_builtins'.
        "-U__SIZEOF_INT128__",
        "-D__ORBYT__",
        "-DNDEBUG",
        "-DCONFIG_VERSION=\"2026-06-04\"",
        "-mno-stack-arg-probe",
        "-fno-stack-protector",
        "-fno-sanitize=all",
        "-fno-math-errno",
        "-ffunction-sections",
        "-fdata-sections",
        "-O2",
        "-w",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([
        format!("-I{}", qdir.join("include").display()),
        format!("-I{}", src.display()),
        format!("-I{}", wroot.display()),
        format!("-I{}", manifest.join("mp3").display()),
    ])
    .collect();

    // Compile in parallel (quickjs.c alone takes a while).
    let cache = out.join("zig-cache");
    let mut jobs = Vec::new();
    let mut objs = Vec::new();
    for f in &files {
        let parent = f.parent().and_then(|p| p.file_name()).map(|p| p.to_string_lossy().to_string()).unwrap_or_default();
        let obj = out.join(format!("{}_{}.o", parent, f.file_stem().unwrap().to_string_lossy()));
        let mut cmd = Command::new(&zig);
        cmd.arg("cc").args(&common);
        if f.ends_with("orbyt_libc.c") {
            // keep clang from turning floor()/trunc()… back into calls to themselves
            cmd.arg("-fno-builtin");
        }
        if f.ends_with("aero.c") {
            // Only this file: it is never called without checking the processor first.
            cmd.args(["-mcpu=x86_64_v3", "-O3"]);
        }
        cmd.arg("-c").arg(f).arg("-o").arg(&obj);
        cmd.env("ZIG_LOCAL_CACHE_DIR", &cache).env("ZIG_GLOBAL_CACHE_DIR", &cache);
        jobs.push((f.clone(), cmd.spawn().unwrap_or_else(|e| panic!("no se pudo ejecutar zig: {e}"))));
        objs.push(obj);
    }
    for (f, mut child) in jobs {
        let st = child.wait().unwrap();
        if !st.success() {
            panic!("falló la compilación de {}", f.display());
        }
    }
    let lib = out.join("qjs.lib");
    let _ = std::fs::remove_file(&lib);
    run(Command::new(&zig).arg("ar").arg("rcs").arg(&lib).args(&objs).env("ZIG_LOCAL_CACHE_DIR", &cache).env("ZIG_GLOBAL_CACHE_DIR", &cache), "zig ar");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static:+verbatim=qjs.lib");
}

fn run(cmd: &mut Command, what: &str) {
    let st = cmd.status().unwrap_or_else(|e| panic!("no se pudo ejecutar {what}: {e}"));
    if !st.success() {
        panic!("{what} falló");
    }
}

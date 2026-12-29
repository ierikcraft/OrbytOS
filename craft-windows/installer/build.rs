// El instalador lleva dentro CraftOrbytOS.exe y WebView2Loader.dll (de la compilación de Craft, en la misma
// carpeta target) y su propio icono, versión y manifiesto. Compílalo con ../build.ps1, que compila Craft antes.

include!("../res.rs");

use std::path::PathBuf;

fn main() {
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    // OUT_DIR = <target>/<triple>/release/build/craft-setup-xxxx/out → <target>/<triple>/release
    let release = out.ancestors().nth(3).unwrap().to_path_buf();
    let exe = release.join("CraftOrbytOS.exe");
    println!("cargo:rerun-if-changed={}", exe.display());
    println!("cargo:rerun-if-changed=../assets/craft.ico");
    println!("cargo:rerun-if-changed=../res.rs");
    assert!(exe.exists(), "falta {}: compila Craft primero (../build.ps1)", exe.display());
    std::fs::copy(&exe, out.join("CraftOrbytOS.exe")).unwrap();

    let mut dll = None;
    for e in std::fs::read_dir(release.join("build")).unwrap().flatten() {
        let p = e.path().join("out").join("x64").join("WebView2Loader.dll");
        if e.file_name().to_string_lossy().starts_with("webview2-com-sys-") && p.exists() {
            dll = Some(p);
        }
    }
    let dll = dll.expect("no encuentro WebView2Loader.dll en la compilación de Craft");
    std::fs::copy(&dll, out.join("WebView2Loader.dll")).unwrap();

    let ico = std::fs::read("../assets/craft.ico").unwrap();
    let v: Vec<u16> = env!("CARGO_PKG_VERSION").split('.').map(|n| n.parse().unwrap_or(0)).collect();
    let ver_s = format!("{}.{}.{}.0", v[0], v[1], v[2]);
    let mut res = winres::icon(&ico);
    res.push(winres::version(
        [v[0], v[1], v[2], 0],
        &[
            ("CompanyName", "OrbytOS"),
            ("FileDescription", "Instalador de Craft para OrbytOS"),
            ("FileVersion", &ver_s),
            ("InternalName", "CraftSetup"),
            ("LegalCopyright", "OrbytOS"),
            ("OriginalFilename", "CraftSetup.exe"),
            ("ProductName", "Craft para OrbytOS"),
            ("ProductVersion", &ver_s),
        ],
    ));
    res.push(winres::manifest("OrbytOS.Craft.Setup"));
    let obj = out.join("setup_res.o");
    winres::write_object(&obj, res);
    println!("cargo:rustc-link-arg-bins={}", obj.display());
}

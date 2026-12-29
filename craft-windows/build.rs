// Mete en CraftOrbytOS.exe el icono (assets/craft.ico), la información de versión y el manifiesto, para que
// Windows lo trate como una app: icono en la barra de tareas, en el menú Inicio y en el Explorador, y el nombre
// «Craft para OrbytOS» al anclarlo. Ver res.rs.

include!("res.rs");

fn main() {
    println!("cargo:rerun-if-changed=assets/craft.ico");
    println!("cargo:rerun-if-changed=res.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = std::fs::read("assets/craft.ico").expect("falta assets/craft.ico (python tools/make_icon.py)");
    let v: Vec<u16> = env!("CARGO_PKG_VERSION").split('.').map(|n| n.parse().unwrap_or(0)).collect();
    let ver = [v[0], v[1], v[2], 0];
    let ver_s = format!("{}.{}.{}.0", v[0], v[1], v[2]);
    let mut res = winres::icon(&ico);
    res.push(winres::version(
        ver,
        &[
            ("CompanyName", "OrbytOS"),
            ("FileDescription", "Craft para OrbytOS"),
            ("FileVersion", &ver_s),
            ("InternalName", "CraftOrbytOS"),
            ("LegalCopyright", "OrbytOS"),
            ("OriginalFilename", "CraftOrbytOS.exe"),
            ("ProductName", "Craft para OrbytOS"),
            ("ProductVersion", &ver_s),
        ],
    ));
    res.push(winres::manifest("OrbytOS.Craft"));
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("craft_res.o");
    winres::write_object(&out, res);
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

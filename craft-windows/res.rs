// res.rs — recursos de Windows (icono, versión y manifiesto) sin windres ni rc.exe.
//
// La toolchain GNU de Rust no trae `windres`, así que build.rs escribe aquí mismo el objeto COFF con la sección
// `.rsrc` (igual que haría windres) y lo pasa al enlazador. Lo incluyen con `include!` el build.rs de Craft y el
// del instalador. Formato: PE/COFF, "Resource Directory Table" y VS_VERSIONINFO.

#[allow(dead_code)]
mod winres {
    use std::path::Path;

    pub const RT_ICON: u32 = 3;
    pub const RT_GROUP_ICON: u32 = 14;
    pub const RT_VERSION: u32 = 16;
    pub const RT_MANIFEST: u32 = 24;
    const LANG: u32 = 0x0409;

    pub struct Res {
        pub ty: u32,
        pub id: u32,
        pub data: Vec<u8>,
    }

    /// RT_ICON entries (ids 1..) and an RT_GROUP_ICON (id 1) from the bytes of an .ico file.
    pub fn icon(ico: &[u8]) -> Vec<Res> {
        let rd16 = |o: usize| u16::from_le_bytes([ico[o], ico[o + 1]]);
        let rd32 = |o: usize| u32::from_le_bytes([ico[o], ico[o + 1], ico[o + 2], ico[o + 3]]);
        assert!(ico.len() > 6 && rd16(0) == 0 && rd16(2) == 1, "assets/craft.ico no es un .ico válido");
        let n = rd16(4) as usize;
        let mut out = Vec::new();
        let mut group = Vec::new();
        group.extend_from_slice(&0u16.to_le_bytes());
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&(n as u16).to_le_bytes());
        for i in 0..n {
            let e = 6 + i * 16;
            let size = rd32(e + 8) as usize;
            let off = rd32(e + 12) as usize;
            out.push(Res { ty: RT_ICON, id: i as u32 + 1, data: ico[off..off + size].to_vec() });
            group.extend_from_slice(&ico[e..e + 12]); // width, height, colours, reserved, planes, bpp, bytes
            group.extend_from_slice(&(i as u16 + 1).to_le_bytes());
        }
        out.push(Res { ty: RT_GROUP_ICON, id: 1, data: group });
        out
    }

    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect()
    }

    fn pad4(v: &mut Vec<u8>) {
        while v.len() % 4 != 0 {
            v.push(0);
        }
    }

    /// One VS_VERSIONINFO node: wLength, wValueLength, wType, szKey, padding, value, children.
    fn node(key: &str, value: &[u8], value_len: u16, text: bool, children: &[Vec<u8>]) -> Vec<u8> {
        let mut v = vec![0u8; 6];
        v[2..4].copy_from_slice(&value_len.to_le_bytes());
        v[4..6].copy_from_slice(&(text as u16).to_le_bytes());
        v.extend_from_slice(&utf16z(key));
        pad4(&mut v);
        v.extend_from_slice(value);
        for c in children {
            pad4(&mut v);
            v.extend_from_slice(c);
        }
        let len = v.len() as u16;
        v[0..2].copy_from_slice(&len.to_le_bytes());
        v
    }

    /// RT_VERSION: what Explorer, Task Manager and "Aplicaciones instaladas" show for the .exe.
    pub fn version(ver: [u16; 4], strings: &[(&str, &str)]) -> Res {
        let ms = ((ver[0] as u32) << 16) | ver[1] as u32;
        let ls = ((ver[2] as u32) << 16) | ver[3] as u32;
        let mut fixed = Vec::new();
        for d in [0xFEEF04BDu32, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0] {
            fixed.extend_from_slice(&d.to_le_bytes());
        }
        let strs: Vec<Vec<u8>> = strings
            .iter()
            .map(|(k, val)| {
                let data = utf16z(val);
                node(k, &data, (data.len() / 2) as u16, true, &[])
            })
            .collect();
        let table = node("040904B0", &[], 0, true, &strs);
        let sfi = node("StringFileInfo", &[], 0, true, &[table]);
        let var = node("Translation", &0x04B0_0409u32.to_le_bytes(), 4, false, &[]);
        let vfi = node("VarFileInfo", &[], 0, true, &[var]);
        Res { ty: RT_VERSION, id: 1, data: node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, &[sfi, vfi]) }
    }

    /// RT_MANIFEST: modern controls (Common Controls 6), per-monitor DPI and Windows 10/11.
    pub fn manifest(name: &str) -> Res {
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <assemblyIdentity type="win32" name="{}" version="1.0.0.0" processorArchitecture="amd64"/>
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application><supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/></application></compatibility>
  <asmv3:application><asmv3:windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
    <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
  </asmv3:windowsSettings></asmv3:application>
</assembly>
"#,
            name
        );
        Res { ty: RT_MANIFEST, id: 1, data: xml.into_bytes() }
    }

    /// Writes a COFF object (x86-64) whose `.rsrc` section holds the resources, like windres does.
    pub fn write_object(path: &Path, mut res: Vec<Res>) {
        res.sort_by_key(|r| (r.ty, r.id));
        let mut types: Vec<u32> = res.iter().map(|r| r.ty).collect();
        types.dedup();
        // Layout: root dir, one dir per type, one language dir per resource, data entries, then data.
        let dir_size = |n: usize| 16 + 8 * n;
        let mut off = dir_size(types.len());
        let mut type_off = Vec::new();
        for t in &types {
            type_off.push(off);
            off += dir_size(res.iter().filter(|r| r.ty == *t).count());
        }
        let mut lang_off = Vec::new();
        for _ in &res {
            lang_off.push(off);
            off += dir_size(1);
        }
        let mut entry_off = Vec::new();
        for _ in &res {
            entry_off.push(off);
            off += 16;
        }
        let mut data_off = Vec::new();
        for r in &res {
            off = (off + 7) & !7;
            data_off.push(off);
            off += r.data.len();
        }
        let mut sec = vec![0u8; (off + 7) & !7];
        let put32 = |sec: &mut Vec<u8>, at: usize, v: u32| sec[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let dir = |sec: &mut Vec<u8>, at: usize, n: usize| sec[at + 14..at + 16].copy_from_slice(&(n as u16).to_le_bytes());
        dir(&mut sec, 0, types.len());
        for (ti, t) in types.iter().enumerate() {
            put32(&mut sec, 16 + ti * 8, *t);
            put32(&mut sec, 16 + ti * 8 + 4, 0x8000_0000 | type_off[ti] as u32);
            let items: Vec<usize> = (0..res.len()).filter(|&i| res[i].ty == *t).collect();
            dir(&mut sec, type_off[ti], items.len());
            for (k, &i) in items.iter().enumerate() {
                let e = type_off[ti] + 16 + k * 8;
                put32(&mut sec, e, res[i].id);
                put32(&mut sec, e + 4, 0x8000_0000 | lang_off[i] as u32);
                dir(&mut sec, lang_off[i], 1);
                put32(&mut sec, lang_off[i] + 16, LANG);
                put32(&mut sec, lang_off[i] + 20, entry_off[i] as u32);
                put32(&mut sec, entry_off[i], data_off[i] as u32); // relocated to an RVA by the linker
                put32(&mut sec, entry_off[i] + 4, res[i].data.len() as u32);
                sec[data_off[i]..data_off[i] + res[i].data.len()].copy_from_slice(&res[i].data);
            }
        }
        // COFF: header (20) + section header (40) + raw data + relocations (10 each) + 1 symbol + string table.
        let raw_ptr = 60u32;
        let reloc_ptr = raw_ptr + sec.len() as u32;
        let sym_ptr = reloc_ptr + 10 * res.len() as u32;
        let mut o = Vec::new();
        o.extend_from_slice(&0x8664u16.to_le_bytes());
        o.extend_from_slice(&1u16.to_le_bytes());
        o.extend_from_slice(&0u32.to_le_bytes());
        o.extend_from_slice(&sym_ptr.to_le_bytes());
        o.extend_from_slice(&1u32.to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        o.extend_from_slice(b".rsrc\0\0\0");
        o.extend_from_slice(&0u32.to_le_bytes());
        o.extend_from_slice(&0u32.to_le_bytes());
        o.extend_from_slice(&(sec.len() as u32).to_le_bytes());
        o.extend_from_slice(&raw_ptr.to_le_bytes());
        o.extend_from_slice(&reloc_ptr.to_le_bytes());
        o.extend_from_slice(&0u32.to_le_bytes());
        o.extend_from_slice(&(res.len() as u16).to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        o.extend_from_slice(&0x4000_0040u32.to_le_bytes()); // initialized data, readable
        o.extend_from_slice(&sec);
        for e in &entry_off {
            o.extend_from_slice(&(*e as u32).to_le_bytes());
            o.extend_from_slice(&0u32.to_le_bytes());
            o.extend_from_slice(&3u16.to_le_bytes()); // IMAGE_REL_AMD64_ADDR32NB
        }
        o.extend_from_slice(b".rsrc\0\0\0");
        o.extend_from_slice(&0u32.to_le_bytes());
        o.extend_from_slice(&1i16.to_le_bytes());
        o.extend_from_slice(&0u16.to_le_bytes());
        o.push(3); // IMAGE_SYM_CLASS_STATIC
        o.push(0);
        o.extend_from_slice(&4u32.to_le_bytes());
        std::fs::write(path, o).expect("no se pudo escribir el objeto de recursos");
    }
}

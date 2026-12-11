//! Embeds the app icon in youtube-rs.exe (shown by Explorer, the taskbar and shortcuts) and
//! its version info (the name Task Manager shows: "youtube-rs").
//! The icon is drawn by `src/icon.rs`, packed into a Windows `.res` file here and passed to the
//! linker, so no image files, `rc.exe` or extra crates are needed.

#[allow(dead_code)]
#[path = "src/icon.rs"]
mod icon;

fn entry(out: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
    let w32 = |o: &mut Vec<u8>, v: u32| o.extend_from_slice(&v.to_le_bytes());
    let w16 = |o: &mut Vec<u8>, v: u16| o.extend_from_slice(&v.to_le_bytes());
    w32(out, data.len() as u32); // DataSize
    w32(out, 32); // HeaderSize
    w16(out, 0xffff);
    w16(out, kind); // TYPE
    w16(out, 0xffff);
    w16(out, id); // NAME
    w32(out, 0); // DataVersion
    w16(out, flags); // MemoryFlags
    w16(out, 0x0409); // LanguageId
    w32(out, 0); // Version
    w32(out, 0); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// One block of a VS_VERSIONINFO tree: header, key, value, children (each 4-byte aligned).
fn ver_block(key: &str, value: &[u8], value_len: u16, text: bool, children: &[u8]) -> Vec<u8> {
    let pad = |b: &mut Vec<u8>| {
        while b.len() % 4 != 0 {
            b.push(0);
        }
    };
    let mut b = vec![0, 0];
    b.extend_from_slice(&value_len.to_le_bytes());
    b.extend_from_slice(&(text as u16).to_le_bytes());
    for c in key.encode_utf16().chain(Some(0)) {
        b.extend_from_slice(&c.to_le_bytes());
    }
    pad(&mut b);
    b.extend_from_slice(value);
    if !children.is_empty() {
        pad(&mut b);
        b.extend_from_slice(children);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    pad(&mut b);
    b
}

fn version_info() -> Vec<u8> {
    let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into());
    let n: Vec<u32> = ver.split('.').map(|p| p.parse().unwrap_or(0)).chain([0, 0, 0]).take(4).collect();
    let (ms, ls) = ((n[0] << 16) | n[1], (n[2] << 16) | n[3]);
    let mut fixed = vec![];
    for d in [0xFEEF04BDu32, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0] {
        fixed.extend_from_slice(&d.to_le_bytes());
    }
    let mut strings = vec![];
    let exe = "youtube-rs.exe";
    for (k, v) in [("FileDescription", "youtube-rs"), ("ProductName", "youtube-rs"), ("InternalName", "youtube-rs"), ("OriginalFilename", exe), ("FileVersion", ver.as_str()), ("ProductVersion", ver.as_str())] {
        let val: Vec<u8> = v.encode_utf16().chain(Some(0)).flat_map(|c| c.to_le_bytes()).collect();
        strings.extend(ver_block(k, &val, (v.encode_utf16().count() + 1) as u16, true, &[]));
    }
    let table = ver_block("040904B0", &[], 0, true, &strings);
    let sfi = ver_block("StringFileInfo", &[], 0, true, &table);
    let var = ver_block("Translation", &0x04B0_0409u32.to_le_bytes(), 4, false, &[]);
    let vfi = ver_block("VarFileInfo", &[], 0, true, &var);
    let mut kids = sfi;
    kids.extend(vfi);
    ver_block("VS_VERSION_INFO", &fixed, 52, false, &kids)
}

fn main() {
    println!("cargo:rerun-if-changed=src/icon.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    let mut res = vec![];
    entry(&mut res, 0, 0, 0, &[]); // the empty first entry every .res file starts with
    let mut group = vec![0u8, 0, 1, 0];
    let sizes = [16usize, 20, 24, 32, 40, 48, 64, 128, 256];
    group.extend_from_slice(&(sizes.len() as u16).to_le_bytes());
    for (i, &size) in sizes.iter().enumerate() {
        let png = icon::png(&icon::smooth(size), size as u32, size as u32);
        let id = i as u16 + 1;
        entry(&mut res, RT_ICON, id, 0x1010, &png);
        let dim = if size >= 256 { 0 } else { size as u8 };
        group.extend_from_slice(&[dim, dim, 0, 0]);
        group.extend_from_slice(&1u16.to_le_bytes()); // planes
        group.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        group.extend_from_slice(&(png.len() as u32).to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);
    const RT_VERSION: u16 = 16;
    entry(&mut res, RT_VERSION, 1, 0x0030, &version_info());
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("icon.res");
    std::fs::write(&path, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}

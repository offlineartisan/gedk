#![allow(clippy::disallowed_methods, reason = "build scripts are exempt")]

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo::rustc-check-cfg=cfg(gles)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if target_os == "windows" {
        #[cfg(feature = "windows-manifest")]
        embed_manifest();
    }
}

#[cfg(feature = "windows-manifest")]
fn embed_manifest() {
    // Write a COFF resource object and archive directly. No rc.exe, windres, C compiler,
    // or host-specific resource tooling is needed when cross-compiling.
    let manifest = std::path::Path::new("resources/windows/gedk.manifest.xml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let data = std::fs::read(manifest).expect("read Windows manifest");
    let machine = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => (0x8664u16, 3u16),
        Ok("aarch64") => (0xaa64, 2),
        Ok("x86") => (0x14c, 7),
        arch => panic!("unsupported Windows manifest architecture: {arch:?}"),
    };
    let object = manifest_coff(&data, machine);
    let mut archive = b"!<arch>\n".to_vec();
    let header = format!(
        "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
        "manifest.obj/",
        "0",
        "0",
        "0",
        "644",
        object.len()
    );
    archive.extend_from_slice(header.as_bytes());
    archive.extend_from_slice(&object);
    if !archive.len().is_multiple_of(2) {
        archive.push(b'\n');
    }
    let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(output.join("gedk_manifest.lib"), archive)
        .expect("write manifest archive");
    println!("cargo:rustc-link-search=native={}", output.display());
    // Propagate resources through the rlib into final consumer executables.
    println!("cargo:rustc-link-lib=static:+whole-archive=gedk_manifest");
}

#[cfg(feature = "windows-manifest")]
fn manifest_coff(data: &[u8], (machine, relocation): (u16, u16)) -> Vec<u8> {
    fn u16_at(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn u32_at(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    let mut directory = vec![0u8; 88];
    for (offset, id, child) in [(0, 24, 0x80000018), (24, 1, 0x80000030), (48, 0x409, 72)] {
        u16_at(&mut directory, offset + 14, 1);
        u32_at(&mut directory, offset + 16, id);
        u32_at(&mut directory, offset + 20, child);
    }
    u32_at(
        &mut directory,
        76,
        data.len().try_into().expect("manifest size"),
    );
    let directory_offset = 100usize;
    let relocation_offset = directory_offset + directory.len();
    let data_offset = relocation_offset + 10;
    let symbols_offset = data_offset + data.len();
    let mut object = vec![0u8; symbols_offset + 18 + 4];
    u16_at(&mut object, 0, machine);
    u16_at(&mut object, 2, 2);
    u32_at(&mut object, 8, symbols_offset as u32);
    u32_at(&mut object, 12, 1);
    for (offset, name, size, pointer, reloc_ptr, reloc_count) in [
        (
            20,
            b".rsrc$01",
            directory.len(),
            directory_offset,
            relocation_offset,
            1,
        ),
        (60, b".rsrc$02", data.len(), data_offset, 0, 0),
    ] {
        object[offset..offset + 8].copy_from_slice(name);
        u32_at(&mut object, offset + 16, size as u32);
        u32_at(&mut object, offset + 20, pointer as u32);
        u32_at(&mut object, offset + 24, reloc_ptr as u32);
        u16_at(&mut object, offset + 32, reloc_count);
        u32_at(&mut object, offset + 36, 0x40300040);
    }
    object[directory_offset..relocation_offset].copy_from_slice(&directory);
    u32_at(&mut object, relocation_offset, 72);
    u16_at(&mut object, relocation_offset + 8, relocation);
    object[data_offset..symbols_offset].copy_from_slice(data);
    object[symbols_offset..symbols_offset + 8].copy_from_slice(b".rsrc$02");
    u16_at(&mut object, symbols_offset + 12, 2);
    object[symbols_offset + 16] = 3; // IMAGE_SYM_CLASS_STATIC
    u32_at(&mut object, symbols_offset + 18, 4); // empty COFF string table
    object
}

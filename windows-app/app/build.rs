//! Grava ícone, manifesto, versão e autoria no executável e prepara as licenças embutidas.

use std::{env, fs, io::Write, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/keep.ico");
    println!("cargo:rerun-if-changed=keep.manifest");
    println!("cargo:rerun-if-changed=assets/THIRD-PARTY-LICENSES.txt");

    // Comprimidas, as licenças somam poucas dezenas de KB no executável.
    let licenses = fs::read("assets/THIRD-PARTY-LICENSES.txt").expect("faltam as licenças");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&licenses).expect("falha ao comprimir as licenças");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("licenses.txt.gz"), encoder.finish().expect("licenças")).expect("OUT_DIR");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("assets/keep.ico")
        .set("ProductName", "Keep")
        .set("FileDescription", "Keep")
        .set("OriginalFilename", "keep-portable.exe")
        .set("CompanyName", "lendasumida")
        .set("LegalCopyright", "Copyright (c) 2026 lendasumida")
        .set_manifest(include_str!("keep.manifest"));
    resource.compile().expect("não foi possível gravar as informações do executável");
}

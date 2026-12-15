use std::{env, fs, path::PathBuf};

fn main() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("build")
        .join(env::var("TARGET").unwrap());
    println!("cargo:rerun-if-changed=native");
    for name in [
        "dependencies.toml",
        "CMakeLists.txt",
        "build.py",
        "aom.cmake",
        "encode.c",
    ] {
        let saved = dir.join("recipe").join(name);
        println!("cargo:rerun-if-changed={}", saved.display());
        let current = fs::read(PathBuf::from("native").join(name)).unwrap();
        assert!(
            fs::read(saved).is_ok_and(|built| built == current),
            "Run python native/build.py for this target first ({name} changed or missing)"
        );
    }
    let lib = dir.join("lib");
    println!("cargo:rerun-if-changed={}", lib.display());
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!(
        "cargo:rustc-link-search=native={}",
        dir.join("dav1d/lib").display()
    );
    for name in [
        "encode",
        "opusfile",
        "opusenc",
        "vorbis",
        "FLAC",
        "opus",
        "ogg",
        "avif_internal",
        "dav1d",
        "aom",
    ] {
        println!("cargo:rustc-link-lib=static={name}");
    }
}

use std::path::{Path, PathBuf};

/// J6a: `RDI_INSTALLER_PACKAGE` names another package to embed (the Slint launcher's
/// `client.tar.zst` from `client/slint-proto/tools/release-pack.ps1`), so building that installer
/// leaves the Compose package in `assets/` alone. Unset, `app.rc` is compiled as it is.
const PACKAGE_ENV: &str = "RDI_INSTALLER_PACKAGE";

fn main() {
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=assets/client.tar.zst");
    println!("cargo:rerun-if-changed=../ui/assets/src/main/resources/icon.ico");
    println!("cargo:rerun-if-env-changed={PACKAGE_ENV}");
    let package = std::env::var_os(PACKAGE_ENV).map(PathBuf::from);
    if let Some(package) = &package {
        println!("cargo:rerun-if-changed={}", package.display());
    }

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let rc = match package {
            None => PathBuf::from("app.rc"),
            Some(package) => rc_with_package(&package),
        };
        embed_resource::compile(&rc, embed_resource::NONE)
            .manifest_required()
            .expect("编译Windows资源失败");
    }
}

/// `app.rc` with absolute paths, written to OUT_DIR, embedding `package` instead of
/// `assets\client.tar.zst`.
fn rc_with_package(package: &Path) -> PathBuf {
    let mut rc = std::fs::read_to_string("app.rc").expect("读取app.rc失败");
    for (relative, path) in [
        ("\"app.manifest\"", Path::new("app.manifest")),
        (
            "\"../ui/assets/src/main/resources/icon.ico\"",
            Path::new("../ui/assets/src/main/resources/icon.ico"),
        ),
        ("\"assets\\\\client.tar.zst\"", package),
    ] {
        assert!(rc.contains(relative), "app.rc不再包含{relative}，请同步修改build.rs");
        rc = rc.replace(relative, &format!("\"{}\"", rc_path(path)));
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR")).join("app.rc");
    std::fs::write(&out, rc).expect("写入app.rc失败");
    out
}

/// An absolute path as an rc string: no `\\?\` prefix, backslashes doubled.
fn rc_path(path: &Path) -> String {
    let path = std::fs::canonicalize(path)
        .unwrap_or_else(|error| panic!("找不到{}: {error}", path.display()));
    let path = path.to_string_lossy();
    path.strip_prefix(r"\\?\")
        .unwrap_or(&path)
        .replace('\\', "\\\\")
}

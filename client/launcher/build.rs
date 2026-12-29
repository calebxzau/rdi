use std::{
    env, fs,
    path::{Path, PathBuf},
};

const DXC_DLL: &str = "third_party/dxc/x64/dxcompiler.dll";
/// The full Symbols Nerd Font; `ui/app.slint` imports the copy in OUT_DIR by the name below.
const ICON_FONT: &str = "assets/fonts/symbolsnerdfont.ttf";
const ICON_FONT_IMPORT: &str = "symbols-icons.ttf";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let version = env::var("CARGO_PKG_VERSION")?;
    println!("cargo:rustc-env=RDI_APP_VERSION={version}");
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    write_icon_font(&out_dir)?;
    slint_build::compile_with_config(
        "ui/app.slint",
        // Standard widgets share the launcher's light surfaces, even on a dark desktop.
        slint_build::CompilerConfiguration::new()
            .with_style("fluent-light".into())
            .with_include_paths(vec![out_dir]),
    )?;
    if env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        embed_windows_resources(&version)?;
    }
    if env::var("CARGO_CFG_TARGET_OS")? == "windows"
        && env::var("CARGO_CFG_TARGET_ARCH")? == "x86_64"
    {
        println!("cargo:rerun-if-changed={DXC_DLL}");
        // Cargo can put intermediates in a separate build directory. Use the
        // profile containing build/ in either Cargo layout for local runs.
        let out_dir = PathBuf::from(env::var("OUT_DIR")?);
        let profile_dir = out_dir
            .ancestors()
            .find(|path| path.file_name().is_some_and(|name| name == "build"))
            .and_then(Path::parent)
            .ok_or("OUT_DIR has no build directory")?;
        fs::copy(DXC_DLL, profile_dir.join("dxcompiler.dll"))?;
    }
    Ok(())
}

/// ICON-FONT-PLAN.md: the release layout ships only the icons that `ui` and `src` use (86 of
/// 10410 glyphs on 2026-11-25), so the exe does not carry the whole 2.4MB font. Other builds (dev,
/// `cargo preview-run`, tests) copy the whole font, so a Rust edit does not rerun this script and
/// the Slint compile. The Slint include path finds either file.
fn write_icon_font(out_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed={ICON_FONT}");
    let target = out_dir.join(ICON_FONT_IMPORT);
    let source = fs::read(ICON_FONT)?;
    let font = if env::var_os("CARGO_FEATURE_RELEASE_LAYOUT").is_some() {
        // Cargo watches every file under a directory given here.
        for dir in ["ui", "src"] {
            println!("cargo:rerun-if-changed={dir}");
        }
        let uses = rdi_icon_font::collect(&[Path::new("ui"), Path::new("src")])?;
        rdi_icon_font::subset(&source, &uses)?
    } else {
        source
    };
    // Slint watches the generated font. Rewriting identical bytes makes the
    // input newer than Cargo's build-script timestamp on every invocation.
    match fs::read(&target) {
        Ok(existing) if existing == font => return Ok(()),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    fs::write(target, font)?;
    Ok(())
}

/// J6a: the exe icon, which the installer's shortcuts show, and the version shown in Explorer.
fn embed_windows_resources(version: &str) -> Result<(), Box<dyn std::error::Error>> {
    const ICON: &str = "assets/icon.ico";
    println!("cargo:rerun-if-changed={ICON}");
    let icon = fs::canonicalize(ICON)?;
    // Windows paths from canonicalize carry a `\\?\` prefix, which rc.exe does not read.
    let icon = icon.to_string_lossy();
    let icon = icon.strip_prefix(r"\\?\").unwrap_or(&icon).replace('\\', "\\\\");
    let numbers = version_numbers(version);
    let rc = format!(
        r#"1 ICON "{icon}"

1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "calebxzau\0"
            VALUE "FileDescription", "RDI Launcher\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "rdi-launcher\0"
            VALUE "OriginalFilename", "start.exe\0"
            VALUE "ProductName", "rdi\0"
            VALUE "ProductVersion", "{version}\0"
            VALUE "LegalCopyright", "calebxzau, GPLv3\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
    );
    let path = PathBuf::from(env::var("OUT_DIR")?).join("launcher.rc");
    fs::write(&path, rc)?;
    embed_resource::compile(&path, embed_resource::NONE)
        .manifest_optional()
        .map_err(|result| format!("编译Windows资源失败: {result}"))?;
    Ok(())
}

/// `6.7.15` → `6,7,15,0`; parts that are not numbers count as 0.
fn version_numbers(version: &str) -> String {
    let mut parts: Vec<u16> = version
        .split(['.', '-'])
        .take(4)
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    parts.resize(4, 0);
    parts.iter().map(u16::to_string).collect::<Vec<_>>().join(",")
}

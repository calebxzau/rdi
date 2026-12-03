//! Where the launcher keeps its data and its own files.
//!
//! J6a: with the `release-layout` feature the install folder (the exe's folder) is the data folder,
//! as with Compose, and the launcher's own files sit in `<install>/runtime`. Dev builds keep the
//! development paths. `RDI_DATA_DIR` overrides the data folder in both.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static INSTALL_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Resolves the install folder once at startup. Does nothing without `release-layout`.
pub fn init() -> Result<()> {
    if cfg!(feature = "release-layout") && INSTALL_DIR.get().is_none() {
        let exe = std::env::current_exe().context("无法确定启动器所在目录")?;
        let dir = exe.parent().context("无法确定启动器所在目录")?.to_path_buf();
        let _ = INSTALL_DIR.set(dir);
    }
    Ok(())
}

/// The install folder in the release layout, after [`init`].
pub fn install_dir() -> Option<&'static Path> {
    INSTALL_DIR.get().map(PathBuf::as_path)
}

pub fn data_dir() -> PathBuf {
    choose(
        // `/` in the variable becomes the separator of the system, as these paths are shown.
        std::env::var_os("RDI_DATA_DIR").map(|dir| Path::new(&dir).components().collect()),
        install_dir().map(Path::to_path_buf),
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ui/run"),
    )
}

/// `<install>/runtime` in the release layout: game runtime jars, `mod_catalog.db`, update state.
pub fn runtime_dir() -> Option<PathBuf> {
    install_dir().map(|dir| dir.join(RUNTIME_DIR))
}

pub const RUNTIME_DIR: &str = "runtime";

/// The override first, then the release location, then the development path.
pub fn choose(overridden: Option<PathBuf>, release: Option<PathBuf>, dev: impl FnOnce() -> PathBuf) -> PathBuf {
    overridden.or(release).unwrap_or_else(dev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_wins_then_release_then_dev() {
        let dev = || PathBuf::from("dev");
        assert_eq!(choose(Some("env".into()), Some("release".into()), dev), PathBuf::from("env"));
        assert_eq!(choose(None, Some("release".into()), dev), PathBuf::from("release"));
        assert_eq!(choose(None, None, dev), PathBuf::from("dev"));
    }

    /// Dev and test builds never resolve an install folder, so they keep the development paths.
    #[test]
    #[cfg(not(feature = "release-layout"))]
    fn dev_build_has_no_install_dir() {
        init().unwrap();
        assert!(install_dir().is_none());
        assert!(runtime_dir().is_none());
    }
}

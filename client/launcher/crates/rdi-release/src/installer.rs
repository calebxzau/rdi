//! Read the same RCDATA resource as client/installer/src/archive.rs without running the installer.
use anyhow::{Result, bail};
use std::path::Path;

#[cfg(not(windows))]
pub fn verify(_: &Path, _: &Path) -> Result<()> {
    bail!("Windows安装器需要使用Windows原生rdi-release校验")
}

#[cfg(windows)]
pub fn verify(installer: &Path, package: &Path) -> Result<()> {
    use anyhow::{Context, ensure};
    use std::io::Read;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{FreeLibrary, HMODULE};
    use windows_sys::Win32::System::LibraryLoader::*;

    struct ResourceModule(HMODULE);
    impl Drop for ResourceModule {
        fn drop(&mut self) {
            // SAFETY: this owns the successful LoadLibraryExW reference.
            unsafe { FreeLibrary(self.0) };
        }
    }

    let path: Vec<u16> = installer.canonicalize()?.as_os_str().encode_wide().chain([0]).collect();
    let mut file = std::fs::File::open(package)?;
    // SAFETY: a terminated absolute filename, mapped as data only. The module stays
    // alive until after the last resource byte has been compared.
    let module = ResourceModule(unsafe {
        LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE | LOAD_LIBRARY_AS_IMAGE_RESOURCE)
    });
    if module.0.is_null() {
        return Err(std::io::Error::last_os_error()).context("无法读取Windows安装器");
    }
    let bytes = unsafe {
        let resource = FindResourceW(module.0, 101 as *const u16, 10 as *const u16);
        ensure!(!resource.is_null(), "安装器缺少内置标准包");
        let size = SizeofResource(module.0, resource) as usize;
        ensure!(size > 0 && size as u64 == file.metadata()?.len(), "安装器内置包与标准包大小不一致");
        let loaded = LoadResource(module.0, resource);
        ensure!(!loaded.is_null(), "无法加载安装器内置包");
        let data = LockResource(loaded);
        ensure!(!data.is_null(), "无法读取安装器内置包");
        std::slice::from_raw_parts(data.cast::<u8>(), size)
    };
    let mut buffer = [0; 65536];
    for chunk in bytes.chunks(buffer.len()) {
        file.read_exact(&mut buffer[..chunk.len()])?;
        if chunk != &buffer[..chunk.len()] {
            bail!("安装器内置包与标准包内容不同");
        }
    }
    Ok(())
}

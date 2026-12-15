use std::path::PathBuf;

pub fn library_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let name = libloading::library_filename("rdi_media");
    let sibling = exe.with_file_name(&name);
    if sibling.is_file() {
        return sibling;
    }
    // Cargo may put the test under build/<crate>/<hash>/out instead of deps.
    // Load the cdylib from the same profile produced by cargo build.
    exe.ancestors()
        .find(|dir| dir.ends_with("build") || dir.ends_with("deps"))
        .and_then(|dir| dir.parent())
        .expect("Cargo profile directory")
        .join(name)
}

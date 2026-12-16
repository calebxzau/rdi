//! N4f-3: switch existing Unix entry points once, including locally edited copies.
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const SCRIPTS: [(&str, &[u8]); 2] = [
    ("rdi.sh", include_bytes!("../../nix/rdi.sh")),
    ("RDI.command", include_bytes!("../../nix/RDI.command")),
];

pub(super) fn replace_once(root: &Path) -> io::Result<()> {
    let marker = root.join("runtime/.n4f3-scripts");
    if marker.try_exists()? {
        return Ok(());
    }
    for (name, bytes) in SCRIPTS {
        let path = root.join(name);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        // Rename over the entry itself. The running shell keeps its original file open.
        let temp = root.join(format!(".{name}.{}.tmp", std::process::id()));
        let mut file = fs::File::create_new(&temp)?;
        let result = (|| {
            file.write_all(bytes)?;
            file.set_permissions(fs::Permissions::from_mode(0o755))?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result?;
    }
    fs::File::create_new(marker)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_existing_scripts_once() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("rdi-n4f3-{}", std::process::id()));
        fs::create_dir(&root)?;
        fs::create_dir(root.join("runtime"))?;
        let script = root.join("rdi.sh");
        let command = root.join("RDI.command");
        fs::write(&script, b"custom")?;
        fs::create_dir(&command)?;
        assert!(replace_once(&root).is_err());
        fs::remove_dir(&command)?;
        fs::write(&command, b"custom wrapper")?;
        replace_once(&root)?;
        for (name, bytes) in SCRIPTS {
            let path = root.join(name);
            assert_eq!(fs::read(&path)?, bytes);
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o755);
        }
        fs::write(&script, b"edited later")?;
        replace_once(&root)?;
        assert_eq!(fs::read(&script)?, b"edited later");
        fs::remove_dir_all(root)
    }
}

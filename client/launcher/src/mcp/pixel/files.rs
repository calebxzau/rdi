//! Paths are relative to one project, the shared reference library or installed packs.
//! Project saves are the only operation allowed to replace a file.
use super::*;
use crate::content_store::no_symlink_under;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

#[derive(Clone)]
pub(super) struct Binding {
    pub name: String,
    digest: [u8; 32],
}

pub(super) use pixel::relative_name as relative;

fn read_limited(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("Open {}", path.display()))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= limit as u64,
        "Not a regular file or exceeds {limit} bytes"
    );
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "File exceeds {limit} bytes");
    Ok(bytes)
}

impl Workspace<'_> {
    fn project_root(&self) -> PathBuf {
        match &self.scope {
            Some((uid, project)) => self
                .root
                .join("projects/modpacks")
                .join(uid)
                .join(project.to_string())
                .join("sources/pixelart"),
            None => self.root.join("projects/pixelart"),
        }
    }

    fn project_path(&self, name: &str) -> Result<PathBuf> {
        ensure!(
            name.ends_with(".rdipx"),
            "Expected a relative .rdipx project name"
        );
        let path = self.project_root().join(relative(name)?);
        no_symlink_under(self.root, &path)?;
        Ok(path)
    }

    pub(super) fn saved(&self) -> Result<Vec<String>> {
        let dir = self.project_root();
        no_symlink_under(self.root, &dir)?;
        let mut files = Vec::new();
        if dir.try_exists()? {
            let mut queue = vec![dir.clone()];
            let mut inspected = 0;
            while let Some(folder) = queue.pop() {
                for entry in fs::read_dir(folder)? {
                    inspected += 1;
                    ensure!(inspected <= 4096, "Too many project entries");
                    let path = entry?.path();
                    no_symlink_under(self.root, &path)?;
                    if path.is_dir() {
                        queue.push(path);
                    } else if path.extension().is_some_and(|e| e == "rdipx") {
                        files.push(
                            path.strip_prefix(&dir)?
                                .to_string_lossy()
                                .replace('\\', "/"),
                        );
                    }
                }
            }
        }
        files.sort();
        Ok(files)
    }

    pub(super) fn load(&self, name: &str) -> Result<(Uuid, Document, Binding)> {
        let bytes = read_limited(&self.project_path(name)?, 64 << 20)?;
        let (id, doc) = pixel::decode_project(std::io::Cursor::new(&bytes))?;
        Ok((
            id,
            doc,
            Binding {
                name: name.to_owned(),
                digest: Sha256::digest(&bytes).into(),
            },
        ))
    }

    pub(super) fn save(&mut self, id: Uuid, revision: u64, path: Option<String>) -> Result<Value> {
        let project = self.at(id, revision)?;
        let old = project.binding.as_ref();
        let name = path
            .or_else(|| old.map(|b| b.name.clone()))
            .context("First save requires path ending in .rdipx")?;
        let target = self.project_path(&name)?;
        let bound = old.filter(|b| b.name == name);
        let project_id = if bound.is_none() && old.is_some() {
            Uuid::now_v7()
        } else {
            project.project_id
        };
        let bytes = pixel::encode_project(&project.doc, project_id)?;
        if let Some(binding) = bound {
            let digest: [u8; 32] = Sha256::digest(read_limited(&target, 64 << 20)?).into();
            ensure!(
                digest == binding.digest,
                "Project changed on disk. Reopen or save to a new name"
            );
        }
        write_atomic(self.root, &target, &bytes, bound.is_some())?;
        let project = self.get_mut(id)?;
        project.project_id = project_id;
        project.binding = Some(Binding {
            name: name.clone(),
            digest: Sha256::digest(&bytes).into(),
        });
        Ok(text(format!(
            "{} saved={name} project_id={project_id}",
            identity(id, &project.doc)
        )))
    }

    /// Keep loose assets in library/; never route an arbitrary path into projects/.
    pub(super) fn reference(&self, source: &str) -> Result<Canvas> {
        if let Some(name) = source.strip_prefix("file:") {
            let name = name.strip_prefix("library/").unwrap_or(name);
            let path = self.root.join("library").join(relative(name)?);
            no_symlink_under(self.root, &path)?;
            let bytes = read_limited(&path, pixel::MAX_REFERENCE_BYTES)?;
            return pixel::decode_reference(&bytes);
        }
        let (name, entry) = source
            .strip_prefix("archive:")
            .and_then(|s| s.split_once('!'))
            .context("Expected canvas:<id>, file:<name> or archive:<jar>!<entry>")?;
        let (root, path) = if let Some(part) = name
            .strip_prefix("versions/")
            .or_else(|| name.strip_prefix("mc/versions/"))
        {
            (self.versions, self.versions.join(relative(part)?))
        } else {
            (
                self.root,
                self.root
                    .join("library")
                    .join(relative(name.strip_prefix("library/").unwrap_or(name))?),
            )
        };
        ensure!(
            path.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("jar") || e.eq_ignore_ascii_case("zip")),
            "Expected .jar or .zip"
        );
        no_symlink_under(root, &path)?;
        let file = File::open(path)?;
        ensure!(file.metadata()?.is_file(), "Expected a regular archive");
        pixel::archive_image(file, entry)
    }
}

pub(super) fn write_atomic(root: &Path, path: &Path, data: &[u8], replace: bool) -> Result<()> {
    no_symlink_under(root, path)?;
    let dir = path.parent().context("Missing destination directory")?;
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!(".{}.tmp", Uuid::now_v7()));
    let mut file = File::create_new(&temp)?;
    let result = (|| -> Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        no_symlink_under(root, path)?;
        if replace {
            fs::rename(&temp, path)?;
        } else {
            // Publish a complete file without replacing another session's save.
            fs::hard_link(&temp, path)
                .with_context(|| format!("Create {} without overwriting", path.display()))?;
        }
        Ok(())
    })();
    if (!replace || result.is_err())
        && let Err(error) = fs::remove_file(&temp)
    {
        tracing::warn!(%error, "Cannot remove pixel art temporary file");
    }
    result
}

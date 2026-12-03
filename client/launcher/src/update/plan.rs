//! What an update has to fetch. The local sha1 is the truth; `installed.json` only says which
//! file held which slot, so a patch base can be found after a path changed (a jar's sha1 folder).
use super::local::{Hashes, Install};
use anyhow::Result;
use rdi_update_format::{Manifest, ManifestFile};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The file is already in place.
    Keep,
    /// A previous run left the finished file in the staging folder.
    Staged,
    /// The same content is already on disk under another path (a jar whose sha1 folder is new,
    /// or a file `installed.json` placed elsewhere): copied, nothing to download.
    Local { path: PathBuf },
    Patch { base: PathBuf, from: String, size: u64 },
    Blob { size: u64 },
}

#[derive(Clone, Debug)]
pub struct Step {
    pub file: ManifestFile,
    pub source: Source,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub manifest: Manifest,
    pub steps: Vec<Step>,
}

impl Plan {
    /// Nothing to download and nothing to move.
    pub fn up_to_date(&self) -> bool {
        self.steps.iter().all(|s| s.source == Source::Keep)
    }

    pub fn download_bytes(&self) -> u64 {
        self.steps
            .iter()
            .map(|s| match s.source {
                Source::Patch { size, .. } | Source::Blob { size } => size,
                Source::Keep | Source::Staged | Source::Local { .. } => 0,
            })
            .sum()
    }

    pub fn whole_bytes(&self) -> u64 {
        self.steps.iter().filter(|s| s.source != Source::Keep).map(|s| s.file.zst_size).sum()
    }

    /// Files to fetch or move, for the log.
    pub fn changed_files(&self) -> usize {
        self.steps.iter().filter(|s| s.source != Source::Keep).count()
    }
}

/// `runtime/.staging/<sha1>-<file name>`: the finished file, waiting to be moved into place. The
/// file name keeps `.exe`, so the staged launcher can run its self-check.
pub fn staged_path(install: &Install, file: &ManifestFile) -> PathBuf {
    let name = file.path.rsplit('/').next().unwrap_or(&file.path);
    install.staging().join(format!("{}-{name}", file.sha1))
}

pub fn plan(install: &Install, manifest: Manifest, hashes: &mut Hashes) -> Result<Plan> {
    let installed = install.read_installed();
    let mut steps = Vec::with_capacity(manifest.files.len());
    for file in &manifest.files {
        let target = install.path(&file.path)?;
        let current = hashes.get(&target)?;
        let source = if current.as_deref() == Some(file.sha1.as_str()) {
            Source::Keep
        } else if hashes.get(&staged_path(install, file))?.as_deref() == Some(file.sha1.as_str()) {
            Source::Staged
        } else {
            // The file at the target path, then the one installed.json names for the slot.
            let mut candidates = vec![target];
            if let Some(old) = installed.as_ref().and_then(|i| i.files.iter().find(|f| f.slot == file.slot))
                && let Ok(path) = install.path(&old.path)
            {
                candidates.push(path);
            }
            let mut source = None;
            for candidate in &candidates[1..] {
                if hashes.get(candidate)?.as_deref() == Some(file.sha1.as_str()) {
                    source = Some(Source::Local { path: candidate.clone() });
                    break;
                }
            }
            if source.is_none() {
                'patches: for patch in &file.patches {
                    for candidate in &candidates {
                        if hashes.get(candidate)?.as_deref() == Some(patch.from.as_str()) {
                            source = Some(Source::Patch { base: candidate.clone(), from: patch.from.clone(), size: patch.size });
                            break 'patches;
                        }
                    }
                }
            }
            source.unwrap_or(Source::Blob { size: file.zst_size })
        };
        steps.push(Step { file: file.clone(), source });
    }
    Ok(Plan { manifest, steps })
}

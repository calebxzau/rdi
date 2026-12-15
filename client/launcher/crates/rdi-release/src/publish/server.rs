//! Single-platform switches on the master's shared filesystem. All writers and
//! cleanup share one OS lock because blobs and patches are shared across platforms.
use super::*;
use candidate::{baseline, latest, read_candidate, verify_files};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;

mod cleanup;
pub use cleanup::cleanup;

pub struct Request {
    pub server: PathBuf,
    pub mirror: PathBuf,
    pub installed: Option<Installed>,
    pub prepared: Option<PathBuf>,
    pub updater: Option<PathBuf>,
    pub platform: Platform,
    pub version: String,
}

const STATE: &str = ".rdi-release.json";

#[derive(Default, Debug, Serialize, Deserialize, PartialEq)]
struct State {
    platforms: BTreeMap<String, Track>,
    unused_since: BTreeMap<String, u64>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Clone)]
struct Track {
    current: String,
    previous: Option<String>,
    highest: String,
    // Keep exclusions while withdrawn manifests remain eligible for a grace period.
    #[serde(default)]
    withdrawn: Vec<String>,
    // Persisted before latest.txt. A retry can resume on either side of the rename.
    pending_from: Option<String>,
    rollback: bool,
    manifest_sha1: String,
}

impl State {
    fn read(root: &Path) -> Result<Self> {
        match fs::read(root.join(STATE)) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).context("服务器发布记录无效")?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, root: &Path) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        write_atomic(&root.join(STATE), |w| w.write_all(&bytes))
    }
}

fn lock(root: &Path) -> Result<File> {
    let f = File::options().read(true).write(true).create(true).truncate(false).open(root.join(".rdi-release.lock"))?;
    f.try_lock().context("服务器正在发布或清理，或文件系统不支持独占锁")?;
    Ok(f)
}

fn check_path(path: &Path, dir: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(meta.file_attributes() & 0x400 == 0, "拒绝重解析点{}", path.display());
            }
            ensure!(if dir { meta.is_dir() } else { meta.is_file() }, "路径类型异常或是链接{}", path.display());
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn check_root(root: &Path) -> Result<()> {
    ensure!(root.is_dir(), "请指定已有目录{}", root.display());
    for name in [BLOBS_DIR, PATCHES_DIR] {
        check_path(&root.join(name), true)?;
    }
    for name in [STATE, ".rdi-release.lock"] {
        check_path(&root.join(name), false)?;
    }
    for p in Platform::ALL {
        let dir = root.join(p.id());
        check_path(&dir, true)?;
        check_path(&dir.join(LATEST_FILE), false)?;
    }
    Ok(())
}

fn sha(path: &Path) -> Result<String> {
    let mut check = HashingWriter::new(std::io::sink());
    std::io::copy(&mut File::open(path)?, &mut check)?;
    Ok(check.finish().1)
}

fn pointer(root: &Path, platform: &str, version: &str) -> Result<()> {
    write_atomic(&root.join(platform).join(LATEST_FILE), |w| writeln!(w, "{version}"))?;
    ensure!(latest(root, platform)?.as_deref() == Some(version), "{platform}指针回读失败");
    Ok(())
}

fn other_pointers(root: &Path, selected: Platform) -> Result<Vec<Option<String>>> {
    Platform::ALL
        .into_iter()
        .filter(|p| *p != selected)
        .map(|p| {
            let path = root.join(p.id()).join(LATEST_FILE);
            if path.try_exists()? { Ok(Some(sha(&path)?)) } else { Ok(None) }
        })
        .collect()
}

fn payloads(m: &Manifest) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for file in &m.files {
        paths.push(PathBuf::from(BLOBS_DIR).join(format!("{}.zst", file.sha1)));
        for patch in &file.patches {
            paths.push(PathBuf::from(PATCHES_DIR).join(format!("{}-{}.zst", patch.from, file.sha1)));
        }
    }
    paths
}

fn verify_blob(path: &Path, file: &ManifestFile) -> Result<()> {
    let mut check = HashingWriter::new(std::io::sink());
    let blob = File::open(path).with_context(|| format!("缺少{}", path.display()))?;
    ensure!(blob.metadata()?.len() == file.zst_size, "{}大小错误", path.display());
    decode_blob(blob, &mut check)?;
    let (_, hash, size) = check.finish();
    ensure!(hash == file.sha1 && size == file.size, "{}内容错误", path.display());
    Ok(())
}

fn verify_release(root: &Path, m: &Manifest) -> Result<()> {
    for f in &m.files {
        let path = root.join(BLOBS_DIR).join(format!("{}.zst", f.sha1));
        check_path(&path, false)?;
        verify_blob(&path, f)?;
    }
    Ok(())
}

fn manifest_at(root: &Path, platform: &str, version: &str) -> Result<Manifest> {
    compare_versions(version, version)?;
    let path = root.join(platform).join(format!("{version}.json"));
    check_path(&path, false)?;
    let m: Manifest = serde_json::from_slice(&fs::read(&path).with_context(|| format!("读取{}失败", path.display()))?)?;
    m.validate(platform)?;
    ensure!(m.version == version, "清单版本不符");
    Ok(m)
}

fn put(src: &Path, dst: &Path, expected: &str) -> Result<()> {
    write_atomic(dst, |w| std::io::copy(&mut File::open(src)?, w).map(drop))?;
    ensure!(sha(dst)? == expected, "{}回读校验失败", dst.display());
    Ok(())
}

fn sync_updater(server: &Path, m: &Manifest, dir: &Path) -> Result<()> {
    let entry = m.files.iter().find(|f| f.slot == "launcher").context("缺少启动器")?;
    let src = server.join(BLOBS_DIR).join(format!("{}.zst", entry.sha1));
    let zst = dir.join(UPDATER_ZST);
    let hash = dir.join(UPDATER_SHA1);
    let expected = sha(&src)?;
    if !zst.try_exists()? || sha(&zst)? != expected {
        put(&src, &zst, &expected)?;
    }
    verify_blob(&zst, entry)?;
    if !hash.try_exists()? || fs::read(&hash)? != entry.sha1.as_bytes() {
        write_atomic(&hash, |w| w.write_all(entry.sha1.as_bytes()))?;
    }
    ensure!(fs::read_to_string(hash)?.trim() == entry.sha1, "迁移文件哈希回读失败");
    Ok(())
}

struct Upload {
    src: PathBuf,
    dest: PathBuf,
    hash: String,
}

impl Request {
    fn validate_paths(&self) -> Result<()> {
        compare_versions(&self.version, &self.version)?;
        check_root(&self.server)?;
        check_root(&self.mirror)?;
        ensure!(self.platform.is_windows() == self.updater.is_some(), "Windows操作必须指定--updater，其余平台不能指定");
        let mut roots = vec![&self.server, &self.mirror];
        if let Some(dir) = &self.updater {
            ensure!(dir.is_dir(), "迁移目录不存在");
            check_path(&dir.join(UPDATER_ZST), false)?;
            check_path(&dir.join(UPDATER_SHA1), false)?;
            roots.push(dir);
        }
        if let Some(out) = &self.prepared {
            roots.push(out);
        }
        for (i, path) in roots.iter().enumerate() {
            let path = path.canonicalize()?;
            for other in &roots[..i] {
                let other = other.canonicalize()?;
                ensure!(!path.starts_with(&other) && !other.starts_with(&path), "服务器、镜像、候选和迁移目录必须相互独立");
            }
        }
        Ok(())
    }

    fn run_inner(&self, dry: bool, after_pointer: impl FnOnce() -> Result<()>) -> Result<()> {
        self.validate_paths()?;
        let root = &self.server;
        let id = self.platform.id();
        let version = &self.version;
        let rollback = self.prepared.is_none();
        let mut state = State::read(root)?;
        let old = state.platforms.get(id);
        let before = baseline(root, id)?;
        let local = baseline(&self.mirror, id)?;
        let current = latest(root, id)?;
        let same = current.as_ref() == Some(version);
        let unselected = other_pointers(root, self.platform)?;
        let history = read_manifests(&root.join(id), id)?;
        let path = root.join(id).join(format!("{version}.json"));
        check_path(&path, false)?;
        let mut additions = Vec::new();
        let (m, base) = if let Some(out) = &self.prepared {
            let (m, base) = read_candidate(out, self.platform, version)?;
            candidate::check_package(&m, self.installed.as_ref().context("缺少已验证标准包")?)?;
            ensure!(same || before == base, "服务器与准备时的基准不一致，已停止发布");
            ensure!(local == base || (same && local == before), "本地镜像基准已变化");
            if let Some(prev) = read_manifests(&self.mirror.join(id), id)?.first() {
                ensure!(compare_versions(version, &prev.version)?.is_gt() || prev == &m, "本地已有更高版本或同版本不同内容");
            }
            verify_files(&m, &self.mirror, out)?;
            for rel in payloads(&m) {
                let mut src = self.mirror.join(&rel);
                if !src.try_exists()? {
                    src = out.join(&rel);
                }
                let dest = root.join(rel);
                check_path(&dest, false)?;
                let hash = sha(&src)?;
                if dest.try_exists()? {
                    ensure!(sha(&dest)? == hash, "服务器已有同名不同内容的文件{}", dest.display());
                } else {
                    additions.push(Upload { src, dest, hash });
                }
            }
            (m, base)
        } else {
            let m = manifest_at(root, id, version)?;
            ensure!(m == manifest_at(&self.mirror, id, version)?, "本地与服务器回滚清单不一致");
            verify_release(root, &m)?;
            verify_release(&self.mirror, &m)?;
            for file in &m.files {
                for patch in &file.patches {
                    let rel = PathBuf::from(PATCHES_DIR).join(format!("{}-{}.zst", patch.from, file.sha1));
                    let remote = root.join(&rel);
                    check_path(&remote, false)?;
                    // Missing patches are optional on the master. An existing one must be trustworthy.
                    if remote.try_exists()? {
                        ensure!(
                            fs::metadata(&remote)?.len() == patch.size && sha(&remote)? == sha(&self.mirror.join(rel))?,
                            "回滚补丁校验失败"
                        );
                    }
                }
            }
            let base = old.and_then(|t| t.pending_from.as_ref()).unwrap_or(&before).clone();
            ensure!(local == base || (same && local == before), "本地镜像和服务器当前版本不一致");
            (m, base)
        };
        let json = serde_json::to_vec_pretty(&m)?;
        if path.try_exists()? {
            ensure!(fs::read(&path)? == json, "服务器已有同版本不同内容的清单");
        }
        let hash = sha1_hex(&json);
        let mut track = if let Some(t) = old.filter(|t| t.pending_from.is_some()) {
            ensure!(
                t.current == *version
                    && t.rollback == rollback
                    && t.manifest_sha1 == hash
                    && t.pending_from.as_ref() == Some(&base)
                    && (same || before == base),
                "{id}上次切换尚未完成，请先重试原命令"
            );
            t.clone()
        } else if same {
            let t = old.context("无法确认同版本的发布记录")?;
            ensure!(t.current == *version && t.manifest_sha1 == hash && t.rollback == rollback, "发布记录不匹配");
            t.clone()
        } else {
            if let Some(t) = old {
                ensure!(
                    Some(&t.current) == current.as_ref() && before == format!("{} {}", t.current, t.manifest_sha1),
                    "服务器当前版本与发布记录不一致"
                );
            }
            let mut withdrawn = old.map(|t| t.withdrawn.clone()).unwrap_or_default();
            withdrawn.retain(|v| history.iter().any(|m| m.version == *v));
            let mut previous_stable = current.clone();
            if rollback {
                let from = current.as_deref().context("首次发布无法回滚")?;
                let previous = match old {
                    Some(t) => t.previous.as_deref(),
                    None => history
                        .iter()
                        .find(|m| compare_versions(&m.version, from).is_ok_and(|v| v.is_lt()))
                        .map(|m| m.version.as_str()),
                };
                ensure!(previous == Some(version) && compare_versions(version, from)?.is_lt(), "只能回滚到上一稳定版");
                withdrawn.push(from.to_owned());
                previous_stable = history
                    .iter()
                    .find(|m| {
                        compare_versions(&m.version, version).is_ok_and(|v| v.is_lt()) && !withdrawn.contains(&m.version)
                    })
                    .map(|m| m.version.clone());
            } else {
                if let Some(t) = old {
                    ensure!(compare_versions(version, &t.highest)?.is_gt(), "禁止重复发布或降级到已撤回版本");
                }
                if let Some(newest) = history.first() {
                    ensure!(
                        newest == &m || compare_versions(version, &newest.version)?.is_gt(),
                        "版本未超过服务器历史最高版"
                    );
                }
            }
            Track {
                current: version.clone(),
                previous: previous_stable,
                withdrawn,
                highest: if rollback {
                    old.map(|t| t.highest.clone()).unwrap_or_else(|| history[0].version.clone())
                } else {
                    version.clone()
                },
                pending_from: Some(base.clone()),
                rollback,
                manifest_sha1: hash,
            }
        };
        let action = if rollback { "回滚" } else { "发布" };
        println!("{id}准备{action}到{version}，需要上传{}个内容文件，目标{}。", additions.len(), root.display());
        if dry {
            println!("预演完成，未写入文件。");
            return Ok(());
        }

        let _lock = lock(root)?;
        ensure!(
            state == State::read(root)? && before == baseline(root, id)? && local == baseline(&self.mirror, id)?,
            "预检后版本已变化"
        );
        for upload in additions {
            put(&upload.src, &upload.dest, &upload.hash)?;
        }
        if !path.try_exists()? {
            write_atomic(&path, |w| w.write_all(&json))?;
        }
        ensure!(fs::read(&path)? == json, "服务器清单回读不一致");
        if !same {
            ensure!(baseline(root, id)? == before, "切换前服务器指针发生变化");
            // Clear previous grace observations before switching, including in
            // the crash window between the pointer change and the final scan.
            for rel in payloads(&m) {
                state.unused_since.remove(&rel.to_string_lossy().replace('\\', "/"));
            }
            state.unused_since.remove(&format!("{id}/{version}.json"));
            state.platforms.insert(id.to_owned(), track.clone());
            state.save(root)?;
            ensure!(baseline(root, id)? == before, "切换前服务器指针发生变化");
            pointer(root, id, version)?;
        }
        let finish = || -> Result<()> {
            after_pointer()?;
            ensure!(baseline(root, id)? == format!("{version} {}", track.manifest_sha1), "服务器指针或清单回读失败");
            if let Some(dir) = &self.updater {
                sync_updater(root, &m, dir).context("Windows迁移文件同步失败")?;
            }
            if let Some(out) = &self.prepared {
                candidate::publish_prepared(out, &self.mirror, self.platform, version).context("本地镜像更新失败")?;
            } else if !same || local != before {
                pointer(&self.mirror, id, version)?;
            }
            ensure!(baseline(&self.mirror, id)? == baseline(root, id)?, "本地镜像未与服务器对齐");
            ensure!(unselected == other_pointers(root, self.platform)?, "其他平台指针发生变化");
            track.pending_from = None;
            state.platforms.insert(id.to_owned(), track);
            cleanup::mark(root, &mut state)?;
            Ok(())
        };
        finish().with_context(|| format!("{id}服务器已切换到{version}，后续步骤未完成，请重试原命令"))?;
        println!("{id} {version}{action}完成，已回读校验。");
        Ok(())
    }

    pub fn run(&self, dry: bool) -> Result<()> {
        self.run_inner(dry, || Ok(()))
    }
}

#[cfg(test)]
mod tests;

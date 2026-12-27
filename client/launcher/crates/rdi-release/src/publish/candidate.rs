//! A candidate overlays a read-only mirror. Only the files named by its verified
//! manifest can be promoted. The baseline binds it to the release seen at preparation.
use super::*;
use std::fs;

pub(super) fn check_package(m: &Manifest, installed: &Installed) -> Result<()> {
    ensure!(m.version == installed.version && m.platform == installed.platform,
        "标准包{} {}与候选{} {}不匹配", installed.platform, installed.version, m.platform, m.version);
    ensure!(
        m.files.len() == installed.files.len()
            && installed.files.iter().all(|i| m.files.iter().any(|f|
                f.path == i.path && f.slot == i.slot && f.sha1 == i.sha1 && f.size == i.size)),
        "同版本候选与安装包内容不同，请检查版本"
    );
    Ok(())
}

const MANIFEST: &str = "manifest.json";
const BASELINE: &str = "baseline.txt";

pub(super) fn latest(mirror: &Path, platform: &str) -> Result<Option<String>> {
    let path = mirror.join(platform).join(LATEST_FILE);
    match fs::read_to_string(&path) {
        Ok(s) => {
            let version = s.trim();
            compare_versions(version, version)?;
            Ok(Some(version.to_owned()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("读取{}失败", path.display())),
    }
}

fn history(mirror: &Path, platform: &str, version: &str, retry: Option<&Manifest>) -> Result<Vec<Manifest>> {
    let previous = read_manifests(&mirror.join(platform), platform)?;
    if let Some(newest) = previous.first() {
        ensure!(
            compare_versions(version, &newest.version)? == Ordering::Greater || retry == Some(newest),
            "版本{version}不高于已发布的{}，请先修改启动器版本",
            newest.version
        );
    }
    Ok(previous)
}

pub(super) fn baseline(mirror: &Path, platform: &str) -> Result<String> {
    let base = match latest(mirror, platform)? {
        Some(version) => {
            let bytes = fs::read(mirror.join(platform).join(format!("{version}.json")))
                .with_context(|| format!("缺少当前版本{version}的清单"))?;
            format!("{version} {}", sha1_hex(&bytes))
        }
        None => "-".to_owned(),
    };
    Ok(base)
}

fn validate_identity(platform: Platform, version: &str, actual_platform: &str, actual_version: &str) -> Result<()> {
    ensure!(platform.id() == actual_platform, "平台为{actual_platform}，预期为{platform}");
    ensure!(version == actual_version, "版本为{actual_version}，预期为{version}");
    Ok(())
}

pub(super) fn read_candidate(out: &Path, platform: Platform, version: &str) -> Result<(Manifest, String)> {
    let bytes = fs::read(out.join(MANIFEST)).context("无法读取候选清单，请检查候选目录")?;
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    manifest.validate(platform.id())?;
    validate_identity(platform, version, &manifest.platform, &manifest.version)?;
    let stamp = fs::read_to_string(out.join(BASELINE))?;
    let (base, hash) = stamp.trim_end().split_once('\n').context("候选基准无效")?;
    ensure!(hash == sha1_hex(&bytes), "候选清单已变化，请重新准备");
    Ok((manifest, base.to_owned()))
}

/// Verify the merged view before writing anything to the mirror. Decode reused
/// content too, so a truncated cache cannot silently become part of a release.
pub(super) fn verify_files(manifest: &Manifest, mirror: &Path, out: &Path) -> Result<Vec<PathBuf>> {
    let open = |rel: PathBuf, size: u64| -> Result<(File, Option<PathBuf>)> {
        let mut path = mirror.join(&rel);
        let missing = !path.try_exists()?;
        if missing {
            path = out.join(&rel);
        }
        let f = File::open(&path).with_context(|| format!("无法读取{}", path.display()))?;
        ensure!(f.metadata()?.len() == size, "{}的长度不符", path.display());
        Ok((f, missing.then_some(rel)))
    };
    let files = manifest
        .files
        .par_iter()
        .map(|file| {
            let (blob, addition) = open(PathBuf::from(BLOBS_DIR).join(format!("{}.zst", file.sha1)), file.zst_size)?;
            let mut check = HashingWriter::new(std::io::sink());
            decode_blob(blob, &mut check)?;
            let (_, sha, size) = check.finish();
            ensure!(sha == file.sha1 && size == file.size, "{}的完整文件校验失败", file.path);
            let patches = file
                .patches
                .par_iter()
                .map(|patch| {
                    let mut base = Vec::new();
                    let base_name = format!("{}.zst", patch.from);
                    let mut from = mirror.join(BLOBS_DIR).join(&base_name);
                    if !from.try_exists()? {
                        // A retry after retention can still check the oldest direct patch.
                        from = mirror
                            .parent()
                            .context("镜像目录缺少父目录")?
                            .join(ARCHIVE_DIR)
                            .join(&manifest.version)
                            .join(BLOBS_DIR)
                            .join(base_name);
                    }
                    decode_blob(
                        File::open(&from).with_context(|| format!("缺少补丁基准{}", from.display()))?,
                        &mut base,
                    )?;
                    ensure!(sha1_hex(&base) == patch.from, "{}的补丁基准损坏", file.path);
                    let rel = PathBuf::from(PATCHES_DIR).join(format!("{}-{}.zst", patch.from, file.sha1));
                    let mut check = HashingWriter::new(std::io::sink());
                    let (encoded, addition) = open(rel, patch.size)?;
                    decode_patch(&base, encoded, &mut check)?;
                    ensure!(check.finish().1 == file.sha1, "{}的补丁还原校验失败", file.path);
                    Ok(addition)
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((addition, patches))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut seen = HashSet::new();
    Ok(files
        .into_iter()
        .flat_map(|(blob, patches)| blob.into_iter().chain(patches.into_iter().flatten()))
        .filter(|rel| seen.insert(rel.clone()))
        .collect())
}

pub fn prepare_batch(mirror: &Path, version: &str, root: &Path, platforms: &[Platform]) -> Result<()> {
    ensure!(!platforms.is_empty(), "请指定至少一个平台");
    let mut dirs = HashSet::new();
    let mut seen = HashSet::new();
    for &platform in platforms {
        ensure!(seen.insert(platform), "重复的平台: {platform}");
        let dir = root.join(platform.id());
        if dir.try_exists()? {
            ensure!(dirs.insert(dir.canonicalize()?), "重复的候选目录: {}", dir.display());
        }
    }

    let workers = std::thread::available_parallelism()?.get();
    let pool = rayon::ThreadPoolBuilder::new().num_threads(workers).build()?;
    println!("准备{}个平台的更新包，使用{workers}个工作线程。", platforms.len());
    // Keep each platform's result even when a sibling fails. The installer is checked on Windows.
    let results = pool.install(|| {
        platforms
            .par_iter()
            .map(|&platform| {
                let dir = root.join(platform.id());
                let package = dir.join("client.tar.zst");
                let installed = crate::pack::verify_complete(&package)
                    .with_context(|| format!("安装包校验失败: {}", package.display()))?;
                prepare_candidate(&package, &installed, mirror, &dir.join("prepared"), platform, version)
            })
            .collect::<Vec<_>>()
    });
    let mut errors = Vec::new();
    for (platform, result) in platforms.iter().zip(results) {
        match result {
            Ok((_, summary)) => println!("{summary}"),
            Err(error) => errors.push(format!("{platform}更新包准备失败: {error:#}")),
        }
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

pub fn prepare(
    package: &Path,
    installed: &Installed,
    mirror: &Path,
    out: &Path,
    platform: Platform,
    version: &str,
) -> Result<Manifest> {
    let (manifest, summary) = prepare_candidate(package, installed, mirror, out, platform, version)?;
    println!("{summary}");
    Ok(manifest)
}

fn prepare_candidate(
    package: &Path,
    installed: &Installed,
    mirror: &Path,
    out: &Path,
    platform: Platform,
    version: &str,
) -> Result<(Manifest, String)> {
    validate_identity(platform, version, &installed.platform, &installed.version)?;
    let mirror = mirror.canonicalize().context("请指定已有本地镜像目录，首次发布可使用空目录")?;
    ensure!(mirror.is_dir(), "镜像路径必须是目录");
    let base = baseline(&mirror, platform.id())?;
    let previous = history(&mirror, platform.id(), version, None)?;
    let current = latest(&mirror, platform.id())?;
    let old = current.as_ref().and_then(|v| previous.iter().find(|m| &m.version == v));
    ensure!(old.is_some() || previous.is_empty() && current.is_none(), "本地镜像的当前版本与历史清单不一致");
    let out = std::path::absolute(out)?;
    let parent = out.parent().context("候选目录缺少父目录")?;
    let ancestor = parent.ancestors().find(|p| p.exists()).context("候选目录路径无效")?;
    ensure!(
        parent.strip_prefix(ancestor)?.components().all(|c| matches!(c, std::path::Component::Normal(_))),
        "候选目录无法解析"
    );
    ensure!(!ancestor.canonicalize()?.starts_with(&mirror), "候选目录不能位于镜像内");
    let manifest = if out.try_exists()? {
        let (m, recorded) = read_candidate(&out, platform, version)?;
        ensure!(base == recorded, "本地镜像基准已变化，请重新准备");
        check_package(&m, installed)?;
        verify_files(&m, &mirror, &out)?;
        m
    } else {
        fs::create_dir_all(parent)?;
        let temp = tempfile::tempdir_in(parent)?;
        let m = build(package, installed, &mirror, temp.path(), &previous)?.manifest;
        verify_files(&m, &mirror, temp.path())?;
        let bytes = serde_json::to_vec_pretty(&m)?;
        ensure!(baseline(&mirror, platform.id())? == base, "准备期间本地版本发生变化");
        fs::write(temp.path().join(BASELINE), format!("{base}\n{}\n", sha1_hex(&bytes)))?;
        fs::write(temp.path().join(MANIFEST), bytes)?;
        fs::rename(temp.path(), &out)?;
        m
    };
    let summary = summary(&manifest, old, (previous.len() + 1).saturating_sub(KEEP_VERSIONS), &out);
    Ok((manifest, summary))
}

fn summary(manifest: &Manifest, old: Option<&Manifest>, archive_count: usize, out: &Path) -> String {
    let platform = &manifest.platform;
    let version = &manifest.version;
    let full: u64 = manifest.files.iter().map(|f| f.zst_size).sum();
    let delta: u64 = manifest
        .files
        .iter()
        .map(|f| {
            let Some(base) = old.and_then(|m| m.files.iter().find(|b| b.slot == f.slot)) else { return f.zst_size };
            if base.sha1 == f.sha1 {
                return 0;
            }
            f.patches.iter().find(|p| p.from == base.sha1).map_or(f.zst_size, |p| p.size)
        })
        .sum();
    let bases = manifest.files.iter().find(|f| f.slot == "launcher").map_or(0, |f| f.patches.len());
    format!(
        "{platform}发布准备完成，{} → {version}。\n\
         完整下载{:.2}MB，从当前版本更新预计下载{:.2}MB，启动器有{bases}个补丁基准。\n\
         预计归档本平台{archive_count}个旧版本。候选文件位于{}，本地镜像未修改。",
        old.map_or("首次发布", |m| m.version.as_str()),
        full as f64 / 1e6,
        delta as f64 / 1e6,
        out.display()
    )
}

pub fn publish_prepared(out: &Path, mirror: &Path, platform: Platform, version: &str) -> Result<Report> {
    let (manifest, base) = read_candidate(out, platform, version)?;
    let mut report = Report { manifest, new_blobs: vec![], patches: vec![], archived: vec![] };
    if latest(mirror, platform.id())?.as_deref() == Some(version) {
        // Retry after switching latest.txt, including an interrupted archive. Some patch
        // bases may already be archived, so do not regenerate patches or switch again.
        let path = mirror.join(platform.id()).join(format!("{version}.json"));
        ensure!(fs::read(path)? == serde_json::to_vec_pretty(&report.manifest)?, "同版本清单内容不同");
        let root = std::path::absolute(mirror)?;
        verify_files(&report.manifest, &root, &root).context("已发布的本地文件不完整或校验失败")?;
        report.archived = retain(&root, version, KEEP_VERSIONS)?;
        println!("{platform} {version}已发布，清单一致，已复查本地归档。");
        return Ok(report);
    }
    ensure!(baseline(mirror, platform.id())? == base, "本地镜像基准已变化，请重新准备");
    history(mirror, platform.id(), version, Some(&report.manifest))?;
    promote(&mut report, mirror, out, KEEP_VERSIONS, &base)?;
    Ok(report)
}

// Compatibility path for the existing pack scripts and the A → B CI harness.
pub fn publish_package(package: &Path, installed: &Installed, mirror: &Path, keep: usize) -> Result<Report> {
    let base = baseline(mirror, &installed.platform)?;
    let previous = history(mirror, &installed.platform, &installed.version, None)?;
    let temp = tempfile::tempdir()?;
    let mut report = build(package, installed, mirror, temp.path(), &previous)?;
    promote(&mut report, mirror, temp.path(), keep, &base)?;
    Ok(report)
}

fn promote(report: &mut Report, mirror: &Path, out: &Path, keep: usize, base: &str) -> Result<()> {
    let mirror = std::path::absolute(mirror)?;
    let m = &report.manifest;
    let additions = verify_files(m, &mirror, out)?;
    ensure!(baseline(&mirror, &m.platform)? == base, "校验期间本地镜像基准已变化");
    for rel in additions {
        write_atomic(&mirror.join(&rel), |dest| std::io::copy(&mut File::open(out.join(&rel))?, dest).map(drop))?;
    }
    ensure!(baseline(&mirror, &m.platform)? == base, "复制期间本地镜像基准已变化，未切换当前版本");
    let dir = mirror.join(&m.platform);
    let json = serde_json::to_vec_pretty(m)?;
    write_atomic(&dir.join(format!("{}.json", m.version)), |dest| dest.write_all(&json))?;
    write_atomic(&dir.join(LATEST_FILE), |dest| writeln!(dest, "{}", m.version))?;
    report.archived = retain(&mirror, &m.version, keep).context("本地版本已发布，但归档失败")?;
    Ok(())
}

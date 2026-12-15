//! Repair instances touched by the old Kotlin stripper. Never infer ownership from a name alone.
use super::mods_sync::EXTRA_MOD_PREFIX;
use crate::mc_install::sha1_file;
use crate::pack_install::mods::{Mod, Side};
use anyhow::{Context, Result, ensure};
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub fn supported(mc: &str, loader: &str) -> bool {
    matches!(
        (mc, loader),
        ("1.20.1", "forge" | "Fabric") | ("1.21.1", "neoforge")
    )
}

pub fn target(mods: &[Mod], fabric: bool) -> Result<&Mod> {
    let (project, slug) = if fabric {
        ("Ha28R6CL", "fabric-language-kotlin")
    } else {
        ("ordsPcFz", "kotlin-for-forge")
    };
    let mut found = mods
        .iter()
        .filter(|m| m.project_id == project && m.platform == "mr");
    let m = found
        .next()
        .context("整合包缺少Kotlin运行库，请联系管理员更新整合包")?;
    ensure!(
        found.next().is_none() && m.side == Side::Both && m.slug == slug && valid_sha(&m.hash),
        "整合包的Kotlin运行库信息无效"
    );
    Ok(m)
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_kotlin_provider(path: &Path) -> Result<bool> {
    let Ok(mut zip) = zip::ZipArchive::new(fs::File::open(path)?) else {
        return Ok(false);
    };
    if let Ok(entry) = zip.by_name("fabric.mod.json") {
        let mut bytes = Vec::new();
        entry.take(1024 * 1024).read_to_end(&mut bytes)?;
        if let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && meta["id"] == "fabric-language-kotlin"
        {
            return Ok(true);
        }
    }
    let Ok(entry) = zip.by_name("META-INF/jarjar/metadata.json") else {
        return Ok(false);
    };
    let mut bytes = Vec::new();
    entry.take(1024 * 1024).read_to_end(&mut bytes)?;
    let Ok(meta) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(false);
    };
    let Some(jars) = meta["jars"].as_array() else {
        return Ok(false);
    };
    Ok(["kfflang", "kfflib", "kffmod"].iter().all(|id| {
        jars.iter().any(|jar| {
            jar["identifier"]["group"] == "thedarkcolour" && jar["identifier"]["artifact"] == *id
        })
    }))
}

// Both launchers used the original SHA-1 in v3 cache names. Compare actual bytes before restoring.
fn legacy_by_size(cache: &Path) -> Result<HashMap<u64, Vec<(PathBuf, String)>>> {
    let dir = cache.join("thin-kotlin-mod");
    let mut by_size = HashMap::new();
    if dir.try_exists()? {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(sha) = name
                .to_str()
                .and_then(|n| n.strip_prefix("v3-")?.strip_suffix(".jar"))
                && valid_sha(sha)
                && entry.file_type()?.is_file()
            {
                by_size
                    .entry(entry.metadata()?.len())
                    .or_insert_with(Vec::new)
                    .push((entry.path(), sha.to_owned()));
            }
        }
    }
    Ok(by_size)
}

pub struct Repair {
    pub base: Vec<Mod>,
    pub extra: Vec<Mod>,
}

fn archive(path: &Path) -> Result<()> {
    let dest = path.with_extension(format!("jar.{}.disabled", uuid::Uuid::now_v7()));
    fs::rename(path, dest).with_context(|| format!("无法停用旧文件 {}", path.display()))
}

pub fn repair(
    dir: &Path,
    cache: &Path,
    base: &[Mod],
    extra: &[Mod],
    fabric: bool,
) -> Result<Repair> {
    ensure!(fs::symlink_metadata(dir)?.is_dir(), "Mod目录无效");
    let provider = target(base, fabric)?;
    let expected = dir.join(provider.file_name());
    ensure!(
        sha1_file(&expected)? == provider.hash,
        "Kotlin运行库文件校验失败"
    );
    let legacy = if fabric {
        HashMap::new()
    } else {
        legacy_by_size(cache)?
    };
    // Index unchanged non-provider jars to avoid opening every archive at subsequent starts.
    let index_path = dir.join(".rdi-kotlin-checked.json");
    let previous: HashMap<String, (u64, std::time::SystemTime)> = match fs::read(&index_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
        Err(e) => return Err(e.into()),
    };
    let mut checked = HashMap::new();
    let mut plan = Repair {
        base: vec![],
        extra: vec![],
    };
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path == expected
            || !entry.file_type()?.is_file()
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let metadata = entry.metadata()?;
        let stamp = (metadata.len(), metadata.modified()?);
        if previous.get(name.as_ref()) == Some(&stamp) {
            checked.insert(name.into_owned(), stamp);
            continue;
        }
        let old = legacy.get(&metadata.len());
        if is_kotlin_provider(&path)? {
            archive(&path)?;
            continue;
        }
        checked.insert(name.to_string(), stamp);
        let Some(old) = old else { continue };
        let current = sha1_file(&path)?;
        let mut matches = Vec::new();
        for (thin, sha) in old {
            if sha1_file(thin)? == current {
                matches.push(sha);
            }
        }
        if matches.is_empty() {
            continue;
        }
        let (mods, pending, file) = match name.strip_prefix(EXTRA_MOD_PREFIX) {
            Some(file) => (extra, &mut plan.extra, file),
            None => (base, &mut plan.base, name.as_ref()),
        };
        let source = mods
            .iter()
            .find(|m| m.file_names().iter().any(|n| n == file));
        let sha = if matches.len() == 1 {
            Some(matches[0])
        } else {
            matches
                .into_iter()
                .find(|sha| source.is_some_and(|m| m.hash == **sha))
        };
        if let Some(sha) = sha {
            let original = cache.join("original-kotlin-mod").join(format!("{sha}.jar"));
            if original.is_file() && sha1_file(&original)? == *sha {
                let tmp = dir.join(format!("{}.tmp", uuid::Uuid::now_v7()));
                fs::copy(&original, &tmp)?;
                ensure!(
                    sha1_file(&tmp)? == *sha && sha1_file(&path)? == current,
                    "恢复Mod时文件发生变化"
                );
                fs::rename(tmp, path)?;
                continue;
            }
        }
        let m = source.with_context(|| format!("找不到{name}的原始文件，请修复整合包"))?;
        checked.remove(name.as_ref());
        pending.push(m.clone());
    }
    if previous != checked {
        let tmp = dir.join(format!("{}.tmp", uuid::Uuid::now_v7()));
        fs::write(&tmp, serde_json::to_vec(&checked)?)?;
        fs::rename(tmp, index_path)?;
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fabric_uses_flk_and_archives_renamed_duplicates() {
        use std::io::Write;
        let root = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
        let mods = root.join("mods");
        fs::create_dir_all(&mods).unwrap();
        let old = mods.join("renamed.jar");
        let mut zip = zip::ZipWriter::new(fs::File::create(&old).unwrap());
        zip.start_file("fabric.mod.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(br#"{"id":"fabric-language-kotlin"}"#)
            .unwrap();
        zip.finish().unwrap();
        let flk = Mod {
            platform: "mr".into(),
            project_id: "Ha28R6CL".into(),
            file_id: "test".into(),
            slug: "fabric-language-kotlin".into(),
            hash: sha1_file(&old).unwrap(),
            side: Side::Both,
            download_urls: vec![],
            client_only_override: false,
            client_override_replaced: false,
        };
        let base = std::slice::from_ref(&flk);
        assert!(target(base, false).is_err());
        assert_eq!(target(base, true).unwrap(), &flk);
        fs::copy(&old, mods.join(flk.file_name())).unwrap();
        repair(&mods, &root, base, &[], true).unwrap();
        assert!(!old.exists());
        assert!(mods.join(flk.file_name()).is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restores_only_confirmed_thin_files() {
        let root = std::env::temp_dir().join(uuid::Uuid::now_v7().to_string());
        let mods = root.join("mods");
        let originals = root.join("original-kotlin-mod");
        let thin = root.join("thin-kotlin-mod");
        for d in [&mods, &originals, &thin] {
            fs::create_dir_all(d).unwrap();
        }
        let file = mods.join("test.jar");
        fs::write(&file, b"original").unwrap();
        let sha = sha1_file(&file).unwrap();
        fs::copy(&file, originals.join(format!("{sha}.jar"))).unwrap();
        fs::write(thin.join(format!("v3-{sha}.jar")), b"thin").unwrap();
        fs::write(&file, b"thin").unwrap();
        fs::write(mods.join("user.jar"), b"user").unwrap();
        let provider = Mod {
            platform: "mr".into(),
            project_id: "ordsPcFz".into(),
            file_id: "test".into(),
            slug: "kotlin-for-forge".into(),
            hash: sha,
            side: Side::Both,
            download_urls: vec![],
            client_only_override: false,
            client_override_replaced: false,
        };
        fs::write(mods.join(provider.file_name()), b"original").unwrap();
        for _ in 0..2 {
            let plan = repair(&mods, &root, std::slice::from_ref(&provider), &[], false).unwrap();
            assert!(plan.base.is_empty() && plan.extra.is_empty());
            assert_eq!(fs::read(&file).unwrap(), b"original");
            assert_eq!(fs::read(mods.join("user.jar")).unwrap(), b"user");
        }
        fs::remove_dir_all(root).unwrap();
    }
}

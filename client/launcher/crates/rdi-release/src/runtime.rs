//! Assemble the two game libraries for development and release packaging.
use anyhow::{Context, Result, ensure};
use rdi_update_format::Platform;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Write};
use std::path::Path;
use std::process::Command;

const ZSTD_VERSION: &str = "1.5.7-23";

fn zstd_sha256(platform: Platform) -> &'static str {
    match platform {
        Platform::WindowsX64 => "2f4eb45a001266597262e99b8137387648a3b45be5d30cd4ce941d8747f3a373",
        Platform::LinuxX64 => "ec711136967ebce03ab817e4039ca8b553cfd8c9b16166705a09fae8185ddf72",
        Platform::MacosArm64 => "a1514a3c327391960bb8a6a01de0cde87e24f2aa8cc01db039e8d26fb547b113",
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("缺少输出目录")?)?;
    tmp.write_all(bytes)?;
    tmp.persist(path)?;
    Ok(())
}

fn cached_jar(
    path: &Path,
    expected: &str,
    fetch: impl FnOnce() -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    let matches = |data: &[u8]| format!("{:x}", Sha256::digest(data)) == expected;
    if path.try_exists()? {
        let data = fs::read(path)?;
        if matches(&data) {
            return Ok(data);
        }
        eprintln!("{}缓存校验失败，重新下载", path.display());
    }
    let data = fetch()?;
    ensure!(matches(&data), "{}的SHA-256校验失败", path.display());
    write_atomic(path, &data)?;
    Ok(data)
}

fn check_media(platform: Platform, data: &[u8]) -> Result<()> {
    let mut jar = zip::ZipArchive::new(Cursor::new(data))?;
    let expected = format!("media/{platform}/{}", platform.media_library());
    let mut found = false;
    for i in 0..jar.len() {
        let mut entry = jar.by_index(i)?;
        if [".dll", ".so", ".dylib"]
            .iter()
            .any(|suffix| entry.name().ends_with(suffix))
        {
            ensure!(
                !found
                    && entry.name() == expected
                    && (1..=64 * 1024 * 1024).contains(&entry.size()),
                "媒体包应只包含一个有效的{expected}"
            );
            // Read to EOF to validate the ZIP checksum before publishing.
            std::io::copy(&mut entry, &mut std::io::sink())?;
            found = true;
        }
    }
    ensure!(found, "媒体包缺少{expected}");
    Ok(())
}

pub fn export(platform: Platform, media_dir: &Path, cache: &Path, out: &Path) -> Result<()> {
    let media = format!("rdi-media-{platform}.jar");
    let source = media_dir.join(&media);
    let native = fs::read(&source).with_context(|| format!("请先构建{}", source.display()))?;
    check_media(platform, &native).with_context(|| format!("媒体包无效: {}", source.display()))?;

    let zstd = format!("zstd-jni-{ZSTD_VERSION}-{}.jar", platform.zstd_classifier());
    fs::create_dir_all(cache)?;
    let data = cached_jar(&cache.join(&zstd), zstd_sha256(platform), || {
        let url = format!(
            "https://repo.maven.apache.org/maven2/com/github/luben/zstd-jni/{ZSTD_VERSION}/{zstd}"
        );
        let result = Command::new("curl")
            .args(["-q", "-fsS", "--retry", "3", "--max-time", "90", &url])
            .output()
            .context("无法运行curl下载Zstd")?;
        ensure!(
            result.status.success(),
            "下载{url}失败: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(result.stdout)
    })?;

    fs::create_dir_all(out)?;
    write_atomic(&out.join(&zstd), &data)?;
    write_atomic(&out.join(&media), &native)?;
    let manifest = serde_json::json!({
        "schema": crate::pack::RUNTIME_SCHEMA, "zstd": [zstd], "media": [media],
        "mediaNative": media, "mediaPlatform": platform.id(), "mediaAbi": 2,
    });
    write_atomic(&out.join("manifest.json"), &serde_json::to_vec(&manifest)?)?;
    println!("{platform}: {zstd}, {media} -> {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_bad_downloads_and_repairs_corrupt_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let jar = tmp.path().join("test.jar");
        let hash = format!("{:x}", Sha256::digest(b"valid"));
        assert!(cached_jar(&jar, &hash, || Ok(vec![])).is_err());
        assert!(!jar.exists());
        fs::write(&jar, "corrupt").unwrap();
        cached_jar(&jar, &hash, || Ok(b"valid".to_vec())).unwrap();
        assert_eq!(
            cached_jar(&jar, &hash, || panic!("cache miss")).unwrap(),
            b"valid"
        );
    }

    #[test]
    fn media_must_have_one_nonempty_library_for_the_selected_platform() {
        for platform in Platform::ALL {
            let name = format!("media/{platform}/{}", platform.media_library());
            let archive = |entries: &[(&str, &[u8])]| {
                let mut jar = zip::ZipWriter::new(Cursor::new(Vec::new()));
                for (path, data) in entries {
                    jar.start_file(*path, zip::write::SimpleFileOptions::default())
                        .unwrap();
                    jar.write_all(data).unwrap();
                }
                jar.finish().unwrap().into_inner()
            };
            check_media(platform, &archive(&[(&name, b"lib")])).unwrap();
            assert!(check_media(platform, &archive(&[(&name, b"")])).is_err());
            assert!(check_media(platform, &archive(&[("wrong.dll", b"x")])).is_err());
            assert!(check_media(platform, &archive(&[(&name, b"x"), ("extra.so", b"x")])).is_err());
        }
    }
}

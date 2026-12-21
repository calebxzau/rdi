//! Core distribution. Only the small active manifest changes during a release.
use anyhow::{Result, bail, ensure};
use rdi_update_format::{core::*, sha1_hex};
use std::{
    fs,
    io::{self, Cursor, Read, Write},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn stored(input: &[u8], depth: u8) -> Result<Vec<u8>> {
    let mut zip = ZipArchive::new(Cursor::new(input))?;
    if zip.file_names().any(|name| {
        let n = name.to_ascii_uppercase();
        n.starts_with("META-INF/")
            && ([".SF", ".RSA", ".DSA", ".EC"]
                .iter()
                .any(|suffix| n.ends_with(suffix))
                || n.starts_with("META-INF/SIG-"))
    }) {
        ensure!(depth > 0, "不能重写已签名的Core");
        return Ok(input.to_vec());
    }
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name().to_owned();
        if entry.is_dir() {
            out.add_directory(name, options)?;
            continue;
        }
        out.start_file(&name, options)?;
        if depth < 2
            && name.ends_with(".jar")
            && (name.starts_with("META-INF/jars/") || name.starts_with("META-INF/jarjar/"))
        {
            let mut data = Vec::new();
            entry.read_to_end(&mut data)?;
            out.write_all(&stored(&data, depth + 1)?)?;
        } else {
            io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(out.finish()?.into_inner())
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

fn manifest(slug: &str, hash: &str, size: u64, blob: &[u8]) -> Manifest {
    Manifest {
        schema: 1,
        slug: slug.into(),
        file: FILE.into(),
        encoding: "zstd".into(),
        sha1: hash.into(),
        size,
        compressed_sha1: sha1_hex(blob),
        compressed_size: blob.len() as u64,
    }
}

fn verify(m: &Manifest, blob: &[u8]) -> Result<()> {
    ensure!(
        m.compressed_size == blob.len() as u64 && m.compressed_sha1 == sha1_hex(blob),
        "压缩包校验失败"
    );
    let mut raw = Vec::new();
    m.decode(blob, &mut raw, || Ok(()))?;
    let mut zip = ZipArchive::new(Cursor::new(raw))?;
    let metadata = match m.slug.as_str() {
        "1.21.1-neoforge" => "META-INF/neoforge.mods.toml",
        "1.20.1-forge" => "META-INF/mods.toml",
        "1.20.1-fabric" => "fabric.mod.json",
        "1.7.10-forge" => "mcmod.info",
        _ => bail!("未知版本"),
    };
    for i in 0..zip.len() {
        ensure!(
            zip.by_index_raw(i)?.compression() == CompressionMethod::Stored,
            "Core包含非Stored条目"
        );
    }
    let mut text = String::new();
    zip.by_name(metadata)?
        .take(1024 * 1024)
        .read_to_string(&mut text)?;
    let matches = match metadata {
        "fabric.mod.json" => serde_json::from_str::<serde_json::Value>(&text)?["id"] == "rdi",
        "mcmod.info" => {
            serde_json::from_str::<serde_json::Value>(&text)?["modList"][0]["modid"] == "rdi"
        }
        _ => {
            text.parse::<toml::Table>()?
                .get("mods")
                .and_then(|v| v.get(0))
                .and_then(|v| v.get("modId"))
                .and_then(|v| v.as_str())
                == Some("rdi")
        }
    };
    ensure!(matches, "Core版本或Mod ID不符");
    Ok(())
}

pub fn run(cmd: &str, args: Vec<String>) -> Result<()> {
    let [dir, slug, rest @ ..] = args.as_slice() else {
        bail!("需要目录和版本")
    };
    ensure!(SLUGS.contains(&slug.as_str()), "未知版本");
    let root = Path::new(dir);
    let active = root.join(format!("{slug}.json"));
    let history = root.join("history").join(slug);
    let object = |id: &str| root.join("blobs").join(format!("{id}.jar.zst"));
    let m = match (cmd, rest) {
        ("core-pack", [source]) => {
            let raw = stored(&fs::read(source)?, 0)?;
            let blob = zstd::encode_all(raw.as_slice(), 22)?;
            let m = manifest(slug, &sha1_hex(&raw), raw.len() as u64, &blob);
            verify(&m, &blob)?;
            write(&root.join(format!("rdi-core-{slug}.jar")), &raw)?;
            write(&root.join(format!("rdi-core-{slug}.jar.zst")), &blob)?;
            write(&active, &serde_json::to_vec(&m)?)?;
            println!("{}", serde_json::to_string(&m)?);
            return Ok(());
        }
        ("core-status", []) => {
            if active.exists() {
                println!("{}", fs::read_to_string(active)?);
            }
            if history.exists() {
                for file in fs::read_dir(history)? {
                    println!("{}", file?.file_name().to_string_lossy());
                }
            }
            return Ok(());
        }
        ("core-zst", [id, hash, size]) => {
            let mut blob = Vec::new();
            io::stdin()
                .take(MAX_COMPRESSED + 1)
                .read_to_end(&mut blob)?;
            let m = manifest(slug, hash, size.parse()?, &blob);
            ensure!(*id == m.compressed_sha1, "上传摘要不符");
            verify(&m, &blob)?;
            write(&object(id), &blob)?;
            write(
                &history.join(format!("{id}.json")),
                &serde_json::to_vec(&m)?,
            )?;
            m
        }
        ("core-rollback", [id]) if valid_hash(id) => {
            let m: Manifest =
                serde_json::from_slice(&fs::read(history.join(format!("{id}.json")))?)?;
            m.validate(slug)?;
            ensure!(*id == m.compressed_sha1, "历史版本摘要不符");
            verify(&m, &fs::read(object(id))?)?;
            m
        }
        _ => bail!("Core参数错误"),
    };
    write(&active, &serde_json::to_vec(&m)?)?;
    println!("OK {slug} {}", m.compressed_sha1);
    Ok(())
}

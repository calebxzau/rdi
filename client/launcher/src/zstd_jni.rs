//! Forge and NeoForge discover JarJar libraries in mods/. RDI already supplies
//! zstd-jni on the game classpath. Never write through a link to a cached original.
mod session;
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
pub(crate) use session::{Run, pending, recover};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, Cursor, Read, Seek, Write};
use std::path::Path;
use zip::{ZipArchive, ZipWriter};

const METADATA: &str = "META-INF/jarjar/metadata.json";
const MAX_METADATA: u64 = 1024 * 1024;
const MAX_NESTED: u64 = 128 * 1024 * 1024;
const MAX_DEPTH: usize = 4;

#[cfg(test)]
pub(crate) fn test_jar() -> Result<Vec<u8>> {
    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    out.start_file(METADATA, zip::write::SimpleFileOptions::default())?;
    out.write_all(br#"{"jars":[{"identifier":{"group":"com.github.luben","artifact":"zstd-jni"},"path":"META-INF/jarjar/z.jar"}]}"#)?;
    out.start_file(
        "META-INF/jarjar/z.jar",
        zip::write::SimpleFileOptions::default(),
    )?;
    out.write_all(b"duplicate")?;
    Ok(out.finish()?.into_inner())
}

// Missing keys are copied verbatim, None removes an entry, Some replaces it.
type Changes = BTreeMap<String, Option<Vec<u8>>>;

fn provided(jar: &Value) -> bool {
    let id = &jar["identifier"];
    id["group"] == "com.github.luben" && id["artifact"] == "zstd-jni"
}

fn read_entry(entry: zip::read::ZipFile<'_>, limit: u64) -> Result<Vec<u8>> {
    ensure!(entry.size() <= limit, "内置依赖过大 {}", entry.name());
    let mut bytes = Vec::new();
    entry.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "内置依赖超出读取上限");
    Ok(bytes)
}

fn changes<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    depth: usize,
    remaining: &mut u64,
    cancel: &Cancellation,
) -> Result<Changes> {
    let mut edits = Changes::new();
    if zip.index_for_name(METADATA).is_none() {
        return Ok(edits);
    }
    let mut metadata: Value =
        serde_json::from_slice(&read_entry(zip.by_name(METADATA)?, MAX_METADATA)?)?;
    let jars = metadata
        .get_mut("jars")
        .and_then(Value::as_array_mut)
        .context("JarJar依赖列表无效")?;
    let original_len = jars.len();
    for jar in jars.iter() {
        cancel.check()?;
        let path = jar["path"].as_str().context("JarJar依赖路径无效")?;
        if provided(jar) {
            ensure!(path.ends_with(".jar"), "zstd-jni依赖路径无效 {path}");
            edits.insert(path.to_owned(), None);
        } else if depth < MAX_DEPTH && path.ends_with(".jar") && zip.index_for_name(path).is_some()
        {
            let bytes = read_entry(zip.by_name(path)?, *remaining)?;
            *remaining -= bytes.len() as u64;
            let mut inner = ZipArchive::new(Cursor::new(bytes))
                .with_context(|| format!("无法读取内置依赖 {path}"))?;
            let nested = changes(&mut inner, depth + 1, remaining, cancel)?;
            if !nested.is_empty() {
                let output = rewrite(inner, nested, Cursor::new(Vec::new()), cancel)?;
                edits.insert(path.to_owned(), Some(output.into_inner()));
            }
        }
    }
    jars.retain(|jar| !provided(jar));
    if jars.len() != original_len {
        edits.insert(METADATA.into(), Some(serde_json::to_vec(&metadata)?));
    }
    Ok(edits)
}

fn rewrite<R: Read + Seek, W: Write + Seek>(
    mut zip: ZipArchive<R>,
    mut edits: Changes,
    out: W,
    cancel: &Cancellation,
) -> Result<W> {
    let mut writer = ZipWriter::new(out);
    for i in 0..zip.len() {
        cancel.check()?;
        let file = zip.by_index_raw(i)?;
        match edits.remove(file.name()) {
            None => writer.raw_copy_file(file)?,
            Some(None) => {}
            Some(Some(bytes)) => {
                writer.start_file(file.name(), file.options())?;
                writer.write_all(&bytes)?;
            }
        }
    }
    Ok(writer.finish()?)
}

fn strip(
    path: &Path,
    cancel: &Cancellation,
    save: &mut impl FnMut(&Path, &Path) -> Result<()>,
) -> Result<bool> {
    let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
    let mut remaining = MAX_NESTED;
    let edits = changes(&mut zip, 0, &mut remaining, cancel)?;
    if edits.is_empty() {
        return Ok(false);
    }
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
    let out = File::create_new(&temp)?;
    let result = (|| -> Result<()> {
        rewrite(zip, edits, out, cancel)?.sync_all()?;
        cancel.check()?;
        save(path, &temp)?;
        cancel.check()?;
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err()
        && let Err(error) = fs::remove_file(&temp)
    {
        tracing::warn!(%error, path = %temp.display(), "清理临时Mod失败");
    }
    result?;
    Ok(true)
}

pub(crate) fn prepare_test(
    game: &Path,
    cancel: &Cancellation,
    report: &dyn Fn(String),
) -> Result<usize> {
    prepare(game, cancel, report, |_, _| Ok(()))
}

fn prepare(
    game: &Path,
    cancel: &Cancellation,
    report: &dyn Fn(String),
    mut save: impl FnMut(&Path, &Path) -> Result<()>,
) -> Result<usize> {
    let mods = game.join("mods");
    crate::content_store::no_symlink_under(game, &mods)?;
    if !mods.try_exists()? {
        return Ok(0);
    }
    let mut count = 0;
    let mut last = std::time::Instant::now();
    report("检查Mod内置的zstd-jni".into());
    for entry in fs::read_dir(mods)? {
        cancel.check()?;
        let path = entry?.path();
        if path
            .file_name()
            .is_some_and(|name| rdi_update_format::core::managed(&name.to_string_lossy()))
            || !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("jar"))
        {
            continue;
        }
        crate::content_store::no_symlink_under(game, &path)?;
        if !path.metadata()?.is_file() {
            continue;
        }
        if strip(&path, cancel, &mut save)
            .with_context(|| format!("检查Mod内置运行库失败 {}", path.display()))?
        {
            count += 1;
            tracing::info!(path = %path.display(), "已移除运行副本内置的zstd-jni");
        }
        if last.elapsed().as_secs() >= 1 {
            report(format!("检查Mod内置的zstd-jni，已处理{count}个冲突"));
            last = std::time::Instant::now();
        }
    }
    Ok(count)
}

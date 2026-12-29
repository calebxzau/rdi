//! Recover Mod originals left by launchers that stripped embedded zstd-jni.
mod session;
pub(crate) use session::{pending, recover};

#[cfg(test)]
pub(crate) fn test_jar() -> anyhow::Result<Vec<u8>> {
    use std::io::{Cursor, Write};
    use zip::ZipWriter;

    let mut out = ZipWriter::new(Cursor::new(Vec::new()));
    out.start_file(
        "META-INF/jarjar/metadata.json",
        zip::write::SimpleFileOptions::default(),
    )?;
    out.write_all(br#"{"jars":[{"identifier":{"group":"com.github.luben","artifact":"zstd-jni"},"path":"META-INF/jarjar/z.jar"}]}"#)?;
    out.start_file(
        "META-INF/jarjar/z.jar",
        zip::write::SimpleFileOptions::default(),
    )?;
    out.write_all(b"duplicate")?;
    Ok(out.finish()?.into_inner())
}

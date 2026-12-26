use super::{Blob, BlobStore, DELTA, Digest, FileSpec, RAW, ZSTD};
use anyhow::{Context, Result, ensure};
use rdi_modpack_archive::zip_profile;
use sha1::{Digest as _, Sha1};
use std::{
    fs::File,
    io::{self, Read, Seek, Write},
    path::Path,
};
use tempfile::NamedTempFile;

// A block and its dictionary must both fit the Zstd match window at level 3.
const BLOCK: usize = 512 * 1024;
const MIN_DELTA_BYTES: u64 = 8 * 1024 * 1024;
const WINDOW_LOG: u32 = 25;
const DELTA_MAGIC: &[u8] = b"RDI-D1";

pub(super) struct Encoded {
    pub codec: i16,
    pub base: Option<Digest>,
    pub content_size: u64,
    pub file: Option<NamedTempFile>,
}

fn read_zstd(file: File) -> Result<impl Read> {
    let mut decoder = zstd::stream::read::Decoder::new(file)?;
    decoder.window_log_max(WINDOW_LOG)?;
    Ok(decoder)
}

fn independent(blob: &Blob, path: &Path) -> Result<Box<dyn Read>> {
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == blob.stored_size as u64,
        "stored size mismatch"
    );
    match blob.codec {
        RAW => Ok(Box::new(file)),
        ZSTD => Ok(Box::new(read_zstd(file)?)),
        _ => anyhow::bail!("invalid delta base"),
    }
}

fn verify(spec: FileSpec, mut content: File) -> Result<()> {
    let mut hash = Sha1::new();
    let size = if spec.zip_profile.is_some() {
        content.rewind()?;
        zip_profile::install(content, &mut hash, spec.raw_size)?
    } else {
        io::copy(&mut content, &mut hash)?
    };
    ensure!(
        size == spec.raw_size && hash.finalize().as_slice() == spec.sha1,
        "modpack installation hash or size mismatch"
    );
    Ok(())
}

fn write_delta(mut source: File, mut base: impl Read, mut out: impl Write) -> Result<()> {
    out.write_all(DELTA_MAGIC)?;
    let mut data = vec![0; BLOCK];
    let mut dictionary = vec![0; BLOCK];
    loop {
        let n = io::copy(
            &mut Read::by_ref(&mut source).take(BLOCK as u64),
            &mut &mut data[..],
        )? as usize;
        if n == 0 {
            return Ok(());
        }
        let m = io::copy(
            &mut base.by_ref().take(BLOCK as u64),
            &mut &mut dictionary[..],
        )? as usize;
        let mut compressor = zstd::bulk::Compressor::with_dictionary(3, &dictionary[..m])?;
        let packed = compressor.compress(&data[..n])?;
        out.write_all(&(packed.len() as u32).to_le_bytes())?;
        out.write_all(&packed)?;
    }
}

fn read_delta(mut source: File, mut base: impl Read, size: u64, mut out: impl Write) -> Result<()> {
    let mut magic = [0; DELTA_MAGIC.len()];
    source.read_exact(&mut magic)?;
    ensure!(magic == DELTA_MAGIC, "invalid delta format");
    let mut dictionary = vec![0; BLOCK];
    let mut packed = Vec::new();
    let mut remaining = size;
    while remaining > 0 {
        let mut length = [0; 4];
        source.read_exact(&mut length)?;
        let len = u32::from_le_bytes(length) as usize;
        ensure!(
            len <= zstd::zstd_safe::compress_bound(BLOCK),
            "invalid delta block size"
        );
        packed.resize(len, 0);
        source.read_exact(&mut packed)?;
        let m = io::copy(
            &mut base.by_ref().take(BLOCK as u64),
            &mut &mut dictionary[..],
        )? as usize;
        let mut decoder = zstd::bulk::Decompressor::with_dictionary(&dictionary[..m])?;
        decoder.window_log_max(WINDOW_LOG)?;
        let expected = remaining.min(BLOCK as u64) as usize;
        let data = decoder.decompress(&packed, expected)?;
        ensure!(data.len() == expected, "delta output size mismatch");
        out.write_all(&data)?;
        remaining -= expected as u64;
    }
    ensure!(source.read(&mut [0])? == 0, "trailing delta data");
    Ok(())
}

impl BlobStore {
    pub(super) fn encode(
        &self,
        spec: FileSpec,
        wire: &Path,
        base: Option<&Blob>,
    ) -> Result<Encoded> {
        let mut content = File::open(wire)?;
        let directory = wire.parent().context("missing staging directory")?;
        let mut codec = RAW;
        let mut candidate = None;
        let wire_size = content.metadata()?.len();
        if spec.zip_profile.is_some() {
            codec = ZSTD;
            let mut store = tempfile::tempfile_in(directory)?;
            let mut writer = self
                .space
                .reserve(0)?
                .writer(&mut store, zip_profile::MAX_STORE_BYTES);
            zip_profile::decompress(content, &mut writer, zip_profile::MAX_STORE_BYTES)?;
            drop(writer);
            store.rewind()?;
            content = store;
        }
        let size = content.metadata()?.len();
        verify(spec, content.try_clone()?)?;
        content.rewind()?;
        let mut independent_size = wire_size;
        if spec.compress && codec == RAW && size > 0 {
            let limit = ((size as u128 * 95 - 1) / 100) as u64;
            let mut file = NamedTempFile::new_in(directory)?;
            let result = (|| -> io::Result<()> {
                let output = self.space.reserve(limit)?.writer(&mut file, limit);
                let mut encoder = zstd::stream::write::Encoder::new(output, 3)?;
                io::copy(&mut content, &mut encoder)?;
                encoder.finish()?;
                Ok(())
            })();
            match result {
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::StorageFull | io::ErrorKind::InvalidData
                    ) => {}
                Err(error) => return Err(error.into()),
                Ok(()) => {
                    codec = ZSTD;
                    independent_size = file.as_file().metadata()?.len();
                    candidate = Some(file);
                }
            }
            content.rewind()?;
        }
        let mut base_sha1 = None;
        if let Some(base) =
            base.filter(|b| size > MIN_DELTA_BYTES && b.zip_profile == spec.zip_profile)
        {
            let limit = ((independent_size as u128 * 70 - 1) / 100) as u64;
            let mut file = NamedTempFile::new_in(directory)?;
            let path = self.path(base.digest()?, false);
            let result = (|| -> Result<()> {
                let output = self.space.reserve(limit)?.writer(&mut file, limit);
                write_delta(content, independent(base, &path)?, output)?;
                let mut reconstructed = tempfile::tempfile_in(directory)?;
                let output = self.space.reserve(size)?.writer(&mut reconstructed, size);
                let mut source = file.reopen()?;
                source.rewind()?;
                read_delta(source, independent(base, &path)?, size, output)?;
                reconstructed.rewind()?;
                verify(spec, reconstructed)
            })();
            if let Err(error) = result {
                tracing::debug!(%error, "using independent modpack blob");
            } else {
                codec = DELTA;
                base_sha1 = Some(base.digest()?);
                candidate = Some(file);
            }
        }
        Ok(Encoded {
            codec,
            base: base_sha1,
            content_size: size,
            file: candidate,
        })
    }

    pub(super) fn decode(
        &self,
        blob: &Blob,
        base: Option<&Blob>,
        path: &Path,
        mut output: impl Write,
    ) -> Result<()> {
        let size = u64::try_from(blob.content_size)?;
        if blob.codec == DELTA {
            let base = base.context("missing delta base")?;
            ensure!(
                blob.base_sha1.as_ref() == Some(&base.sha1)
                    && base.zip_profile == blob.zip_profile
                    && base.trashed_at.is_none()
                    && base.codec != DELTA,
                "invalid delta base"
            );
            let file = File::open(path)?;
            ensure!(
                file.metadata()?.len() == blob.stored_size as u64,
                "stored size mismatch"
            );
            read_delta(
                file,
                independent(base, &self.path(base.digest()?, false))?,
                size,
                output,
            )?;
        } else {
            let mut input = independent(blob, path)?;
            let n = io::copy(&mut input.by_ref().take(size), &mut output)?;
            ensure!(
                n == size && input.read(&mut [0])? == 0,
                "decoded size mismatch"
            );
        }
        Ok(())
    }

    pub(super) fn verify_blob(&self, blob: &Blob, base: Option<&Blob>, path: &Path) -> Result<()> {
        let spec = blob.spec()?;
        if blob.zip_profile.is_some() {
            let size = u64::try_from(blob.content_size)?;
            ensure!(size <= zip_profile::MAX_STORE_BYTES, "invalid STORE size");
            let mut store = tempfile::tempfile_in(self.root.join("staging"))?;
            let output = self.space.reserve(size)?.writer(&mut store, size);
            self.decode(blob, base, path, output)?;
            verify(spec, store)
        } else {
            let mut hash = Sha1::new();
            self.decode(blob, base, path, &mut hash)?;
            ensure!(
                blob.content_size == blob.raw_size && hash.finalize().as_slice() == spec.sha1,
                "modpack installation hash or size mismatch"
            );
            Ok(())
        }
    }
}

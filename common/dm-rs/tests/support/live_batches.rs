use std::{
    fs,
    io::{BufReader, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use rdi_dm::{
    client::{
        builder::{Input, Sealed},
        staging::Capture,
    },
    wire::{Envelope, Manifest, StreamType},
};
use sha1::{Digest, Sha1};
use uuid::Uuid;

pub(crate) struct Operation {
    pub(crate) path: PathBuf,
    pub(crate) id: Uuid,
    pub(crate) sequence: u32,
    pub(crate) kind: StreamType,
    pub(crate) host: Uuid,
}

pub(crate) fn header(op: &Operation) -> Result<Envelope> {
    let mut archive = BufReader::new(fs::File::open(op.path.join("archive.bin"))?);
    Envelope::read_header(&mut archive, op.kind)
}

pub(crate) fn operations(root: &Path) -> Result<Vec<Operation>> {
    let mut result = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        ensure!(
            entry.file_type()?.is_dir(),
            "unexpected capture entry: {:?}",
            entry.path()
        );
        let id = Uuid::parse_str(
            entry
                .file_name()
                .to_str()
                .context("invalid operation name")?,
        )?;
        let path = entry.path();
        let mut archive = BufReader::new(fs::File::open(path.join("archive.bin"))?);
        let mut magic = [0; 5];
        archive.read_exact(&mut magic)?;
        let kind = match &magic {
            b"DMIN\x01" => StreamType::Initial,
            // The archive stores the upload body, without its HTTP SHA-1 header.
            b"DMUP\x01" => {
                let mut hash = Sha1::new();
                hash.update(magic);
                std::io::copy(&mut archive, &mut hash)?;
                StreamType::Upload(hash.finalize().into())
            }
            _ => bail!("unknown capture archive for {id}"),
        };
        let mut op = Operation {
            path,
            id,
            sequence: 0,
            kind,
            host: Uuid::nil(),
        };
        (op.sequence, op.host) = match header(&op)? {
            Envelope::Initial { manifest, .. } => (manifest.sequence, manifest.host),
            Envelope::Upload(_, delta) => (delta.target.sequence, delta.host),
            Envelope::Patch(_) => bail!("unexpected patch for {id}"),
        };
        result.push(op);
    }
    result.sort_by_key(|op| op.sequence);
    ensure!(
        result.len() >= 3,
        "need an initial capture and at least two checkpoints"
    );
    let host = result[1].host;
    ensure!(!host.is_nil(), "missing host ID on first upload");
    for (index, op) in result.iter().enumerate() {
        ensure!(
            op.sequence as usize == index + 1,
            "missing or duplicate sequence at operation {}",
            op.id
        );
        if index == 0 {
            ensure!(
                op.kind == StreamType::Initial && op.host.is_nil(),
                "expected initial DMIN with placeholder host"
            );
        } else {
            ensure!(
                matches!(op.kind, StreamType::Upload(_)) && op.host == host,
                "unexpected upload identity for {}",
                op.id
            );
        }
    }
    Ok(result)
}

pub(crate) fn replay_batches(
    op: &Operation,
    scratch: &Path,
    base: Option<&Manifest>,
    input: Input<'_>,
    seal: &[u8],
) -> Result<Sealed> {
    let mut capture = Capture::new(scratch, op.id, base)?;
    let batches = op.path.join("batches");
    let count = fs::read_dir(&batches)?
        .collect::<std::io::Result<Vec<_>>>()?
        .len();
    for sequence in 0..count {
        let directory = batches.join(sequence.to_string());
        let marker = format!("{sequence}.ready");
        let descriptor = fs::read(directory.join(&marker))?;
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            ensure!(
                entry.file_type()?.is_file(),
                "invalid batch entry: {:?}",
                entry.path()
            );
            if entry.file_name() == marker.as_str() {
                continue;
            }
            ensure!(
                entry.path().extension().is_some_and(|ext| ext == "bin"),
                "unexpected batch entry: {:?}",
                entry.path()
            );
            fs::copy(entry.path(), capture.incoming().join(entry.file_name()))?;
        }
        fs::write(capture.incoming().join(&marker), &descriptor)?;
        let confirmed = capture
            .accept(&descriptor, || Ok(()))
            .with_context(|| format!("batch {sequence}"))?;
        ensure!(
            confirmed as usize == sequence,
            "wrong batch acknowledgement"
        );
        for entry in fs::read_dir(capture.incoming())? {
            fs::remove_file(entry?.path())?;
        }
    }
    capture.seal(seal, input, || Ok(()))
}

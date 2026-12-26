use super::*;
use crate::{
    client::cache::CachePaths,
    wire::{Delta, File, Kind, Object, ReadWire, Records, WriteWire, pack_manifest, write_world},
};
use std::{
    collections::VecDeque,
    io::Cursor,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tempfile::TempDir;

struct Script {
    host: Uuid,
    candidate: Uuid,
    mode: Mode,
    pending: VecDeque<(Endpoint, Vec<u8>, Result<Vec<u8>>)>,
}
impl Script {
    fn new(host: Uuid, mode: Mode) -> Self {
        Self {
            host,
            mode,
            candidate: Uuid::now_v7(),
            pending: VecDeque::new(),
        }
    }

    fn expect(&mut self, cache: Cache, response: Result<Vec<u8>>) -> Result<()> {
        let request = SyncRequest {
            candidate: self.candidate,
            mode: self.mode,
            cache,
        };
        self.pending
            .push_back((Endpoint::Sync, request.encode()?, response));
        Ok(())
    }

    fn entries(
        &mut self,
        target: &Manifest,
        indices: Vec<u32>,
        response: Result<Vec<u8>>,
    ) -> Result<()> {
        let request = Entries {
            target: target.version()?,
            indices,
        };
        self.pending
            .push_back((Endpoint::Entries, request.encode()?, response));
        Ok(())
    }

    fn run(&mut self, pool: &WorldPool) -> Result<Sample> {
        let result = sync(pool, self, self.candidate, self.mode);
        assert!(
            self.pending.is_empty(),
            "expected more requests: {:?}",
            self.pending
        );
        result
    }
}

struct ShortRead(Cursor<Vec<u8>>);
impl Read for ShortRead {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let limit = buffer.len().min(17);
        self.0.read(&mut buffer[..limit])
    }
}
impl Transport for Script {
    type Body = ShortRead;
    fn post(
        &mut self,
        host: Uuid,
        endpoint: Endpoint,
        data: &[u8],
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Self::Body> {
        check()?;
        assert_eq!(host, self.host);
        let (expected, request, response) = self.pending.pop_front().expect("unexpected request");
        assert_eq!(endpoint, expected);
        assert_eq!(data, request);
        Ok(ShortRead(Cursor::new(response?)))
    }
}

fn open(dir: &TempDir, host: Uuid) -> Result<WorldPool> {
    let paths = CachePaths::new(dir.path(), "http://127.0.0.1:15566/", Uuid::now_v7(), host)?;
    WorldPool::open(paths, || false)
}

fn manifest(host: Uuid, sequence: u32, values: &[&[u8]]) -> Result<Manifest> {
    let mut records = Records::default();
    for (index, bytes) in values.iter().enumerate() {
        records
            .files
            .insert(format!("file{index:04}"), File::Nbt(Object::of(bytes)?));
    }
    Ok(Manifest {
        host,
        sequence,
        cycle: Uuid::now_v7(),
        records,
    })
}

fn reply(header: Reply, poll: u16) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    header.write(&mut result, poll)?;
    Ok(result)
}

fn manifest_reply(target: &Manifest) -> Result<Vec<u8>> {
    let mut result = reply(Reply::Manifest(target.version()?), 180)?;
    result.blob(&pack_manifest(target)?, crate::wire::MAX_PACKED)?;
    Ok(result)
}

fn entries(target: &Manifest, indices: Vec<u32>, values: &[&[u8]]) -> Result<Vec<u8>> {
    let request = Entries {
        target: target.version()?,
        indices,
    };
    let mut result = Vec::new();
    request.respond(&mut result, target, |key| {
        let value = values
            .iter()
            .find(|raw| Object::of(raw).is_ok_and(|object| object == key.1))
            .context("missing sample")?;
        Ok(value.to_vec())
    })?;
    Ok(result)
}

fn rejected(status: u16, reason: &str) -> anyhow::Error {
    Failure::Rejected {
        status,
        reason: Some(reason.into()),
        retry_after: None,
    }
    .into()
}

#[test]
fn short_reads_and_interrupted_entries_resume_only_missing_unique_objects() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let pool = open(&dir, host)?;
    let target = manifest(host, 1, &[b"first", b"first", b"second", b"third"])?;
    let mut script = Script::new(host, Mode::Prefetch);
    script.expect(Cache::Empty, manifest_reply(&target))?;
    let mut interrupted = entries(&target, vec![0, 2, 3], &[b"first", b"second", b"third"])?;
    interrupted.pop();
    script.entries(&target, vec![0, 2, 3], Ok(interrupted))?;
    let error = script.run(&pool).unwrap_err();
    assert!(matches!(
        error.downcast_ref::<Failure>(),
        Some(Failure::Interrupted)
    ));
    assert!(pool.current(true)?.is_none());
    assert_eq!(pool.missing(&target)?, vec![3]);
    script.entries(&target, vec![3], entries(&target, vec![3], &[b"third"]))?;
    script.expect(Cache::Ready(target.version()?), reply(Reply::Current, 0))?;
    let result = script.run(&pool)?;
    assert_eq!(result.manifest, target);
    assert_eq!(result.poll, Duration::from_secs(30));
    assert!(result.download_bps.is_none());
    assert!(pool.resume()?.is_none());
    Ok(())
}

#[test]
fn expired_target_renegotiates_and_revoked_membership_discards_staging() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let pool = open(&dir, host)?;
    let old = manifest(host, 1, &[b"one", b"two"])?;
    let next = manifest(host, 2, &[b"one", b"three"])?;
    pool.stage(&old)?;
    pool.put(Key(Kind::Nbt, Object::of(b"one")?), b"one", None)?;
    let mut script = Script::new(host, Mode::Prefetch);
    script.entries(&old, vec![1], Err(rejected(410, "TargetExpired")))?;
    script.expect(Cache::Repair, manifest_reply(&next))?;
    script.entries(&next, vec![1], entries(&next, vec![1], &[b"three"]))?;
    assert_eq!(script.run(&pool)?.manifest, next);

    let newer = manifest(host, 3, &[b"one", b"four"])?;
    script.expect(Cache::Ready(next.version()?), manifest_reply(&newer))?;
    script.entries(&newer, vec![1], Err(rejected(403, "NotMember")))?;
    assert!(script.run(&pool).unwrap_err().is::<Failure>());
    assert!(pool.resume()?.is_none());
    assert_eq!(pool.current(true)?, Some(next));
    Ok(())
}

#[test]
fn takeover_rechecks_after_transfer_and_retries_only_temporary_failures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let pool = open(&dir, host)?;
    let target = manifest(host, 1, &[b"one"])?;
    let mut script = Script::new(host, Mode::Takeover);
    script.expect(
        Cache::Empty,
        Err(Failure::Rejected {
            status: 503,
            reason: None,
            retry_after: Some(Duration::ZERO),
        }
        .into()),
    )?;
    script.expect(Cache::Empty, manifest_reply(&target))?;
    script.entries(&target, vec![0], entries(&target, vec![0], &[b"one"]))?;
    script.expect(
        Cache::Ready(target.version()?),
        Err(rejected(409, "ClaimRequired")),
    )?;
    assert!(script.run(&pool).unwrap_err().is::<Failure>());
    assert_eq!(pool.current(true)?, Some(target));
    Ok(())
}

#[test]
fn cancellation_during_stream_does_not_publish_or_retry() -> Result<()> {
    struct CancelOnRead(Arc<AtomicBool>);
    impl Read for CancelOnRead {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0.store(true, Ordering::SeqCst);
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "cancelled"))
        }
    }
    impl Transport for CancelOnRead {
        type Body = Self;
        fn post(
            &mut self,
            _: Uuid,
            _: Endpoint,
            _: &[u8],
            _: &dyn Fn() -> Result<()>,
        ) -> Result<Self::Body> {
            Ok(Self(self.0.clone()))
        }
    }
    let dir = tempfile::tempdir()?;
    let paths = CachePaths::new(
        dir.path(),
        "http://127.0.0.1:15566/",
        Uuid::now_v7(),
        Uuid::now_v7(),
    )?;
    let stopped = Arc::new(AtomicBool::new(false));
    let cancelled = stopped.clone();
    let pool = WorldPool::open(paths, move || cancelled.load(Ordering::SeqCst))?;
    let error = sync(
        &pool,
        &mut CancelOnRead(stopped),
        Uuid::now_v7(),
        Mode::Takeover,
    )
    .unwrap_err();
    assert!(error.is::<Cancelled>());
    assert!(!pool.paths().root().join("current.bin").exists());
    Ok(())
}

#[test]
fn corrupt_world_trailer_cannot_publish_even_when_all_objects_arrived() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let pool = open(&dir, host)?;
    let target = manifest(host, 1, &[b"one"])?;
    let mut bytes = reply(Reply::World(target.version()?), 180)?;
    write_world(&mut bytes, &target, |_| Ok(b"one".to_vec()))?;
    *bytes.last_mut().unwrap() ^= 1;
    let mut script = Script::new(host, Mode::Prefetch);
    script.expect(Cache::Empty, Ok(bytes))?;
    assert!(script.run(&pool).is_err());
    assert!(pool.current(true)?.is_none());
    assert!(pool.missing(&target)?.is_empty());
    script.expect(Cache::Repair, manifest_reply(&target))?;
    assert_eq!(script.run(&pool)?.manifest, target);
    Ok(())
}

#[test]
fn damaged_dictionary_replaces_only_the_invalid_object() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let host = Uuid::now_v7();
    let pool = open(&dir, host)?;
    let original: Vec<u8> = (0..4096u32)
        .map(|i| (i.wrapping_mul(123_456_789).rotate_right(i % 31)) as u8)
        .collect();
    let mut updated = original.clone();
    updated[100] ^= 1;
    let base = manifest(host, 1, &[&original, b"unchanged"])?;
    let target = manifest(host, 2, &[&updated, b"unchanged"])?;
    let key = Key(Kind::Nbt, Object::of(&original)?);
    pool.put(key, &original, None)?;
    pool.put(
        Key(Kind::Nbt, Object::of(b"unchanged")?),
        b"unchanged",
        None,
    )?;
    pool.publish(&base)?;
    let mut delta = Delta {
        host,
        base: base.version()?,
        target: target.version()?,
        records: target.records.clone(),
    };
    delta.records.files.remove("file0001");
    let mut patch = Vec::new();
    Envelope::Patch(delta).encode(&mut patch, Some(&base), |k| {
        Ok(if k == key {
            original.clone()
        } else {
            updated.clone()
        })
    })?;
    let mut body = &patch[5..];
    body.blob(crate::wire::MAX_PACKED)?;
    body.fixed::<20>()?;
    assert_eq!((body.var()?, body.byte()?), (0, 3));
    let mut response = reply(Reply::Patch(target.version()?, 1), 180)?;
    response.blob(&patch, crate::wire::MAX_HISTORY)?;
    let payload = pool.payload(key)?;
    let object = pool.paths().root().join("objects").join(format!(
        "{:x}/{}_{:016x}_{}.obj",
        key.1.hash >> 60,
        key.0 as u8,
        key.1.hash,
        key.1.size
    ));
    std::fs::write(&object, vec![0; payload.len()])?;
    let mut script = Script::new(host, Mode::Prefetch);
    script.expect(Cache::Ready(base.version()?), Ok(response))?;
    script.expect(Cache::Repair, manifest_reply(&target))?;
    script.entries(&target, vec![0], entries(&target, vec![0], &[&updated]))?;
    assert_eq!(script.run(&pool)?.manifest, target);
    assert!(!object.exists());
    Ok(())
}

#[test]
fn replay_p0_when_a_sample_directory_is_supplied() -> Result<()> {
    let Some(directory) = std::env::var_os("RDI_DM_REPLAY_DIR") else {
        return Ok(());
    };
    let read =
        |name: &str| Ok::<_, anyhow::Error>(std::fs::read(Path::new(&directory).join(name))?);
    let first = Manifest::decode(&read("v1.manifest")?)?;
    let third = Manifest::decode(&read("v3.manifest")?)?;
    let mut script = Script::new(first.host, Mode::Prefetch);
    script.candidate = SyncRequest::decode(&read("cold.sync-request")?)?.candidate;
    let expect = |script: &mut Script, name: &str| -> Result<()> {
        script.pending.push_back((
            Endpoint::Sync,
            read(&format!("{name}.sync-request"))?,
            Ok(read(&format!("{name}.sync-response"))?),
        ));
        Ok(())
    };
    let dir = tempfile::tempdir()?;
    let pool = open(&dir, first.host)?;
    expect(&mut script, "cold")?;
    let sample = script.run(&pool)?;
    assert_eq!(sample.manifest, third);
    assert_eq!(sample.received_bytes, 8437);
    expect(&mut script, "warm")?;
    assert_eq!(script.run(&pool)?.received_bytes, 4);

    let patch_dir = tempfile::tempdir()?;
    let patched = open(&patch_dir, first.host)?;
    let initial = read("create.dmin")?;
    Envelope::decode(
        initial.as_slice(),
        StreamType::Initial,
        None,
        |_| unreachable!(),
        |k, raw| patched.put(k, raw, None),
    )?;
    patched.publish(&first)?;
    expect(&mut script, "patch")?;
    let sample = script.run(&patched)?;
    assert_eq!(sample.received_bytes, 449);
    assert_eq!(sample.manifest, third);
    for (key, _) in third.records.entries(None) {
        assert_eq!(patched.get(key)?, pool.get(key)?);
    }

    let partial_dir = tempfile::tempdir()?;
    let partial = open(&partial_dir, first.host)?;
    script.pending.push_back((
        Endpoint::Sync,
        read("cold.sync-request")?,
        Ok(read("interrupted.sync-response")?),
    ));
    assert!(script.run(&partial).is_err());
    assert!(partial.current(true)?.is_none());
    script.pending.push_back((
        Endpoint::Entries,
        read("resume.entries-request")?,
        Ok(read("resume.entries-response")?),
    ));
    expect(&mut script, "warm")?;
    let sample = script.run(&partial)?;
    assert_eq!(sample.received_bytes, 4156 + 4);
    assert_eq!(sample.manifest, third);
    let repair_dir = tempfile::tempdir()?;
    let repair = open(&repair_dir, first.host)?;
    repair.invalidate()?;
    for (key, _) in third.records.entries(None) {
        if key.0 != Kind::Nbt {
            repair.put(key, &pool.get(key)?, None)?;
        }
    }
    expect(&mut script, "repair")?;
    script.pending.push_back((
        Endpoint::Entries,
        read("repair.entries-request")?,
        Ok(read("repair.entries-response")?),
    ));
    let sample = script.run(&repair)?;
    assert_eq!(sample.received_bytes, 197 + 43);
    assert_eq!(sample.manifest, third);
    Ok(())
}

//! Readers and builders hold Arc<Revision> without holding the registry mutex.
//! Retired revisions remain reachable by GC through Weak until their last reader exits.
use super::{binary::*, storage::*, *};
use crate::snapshot_io::{atomic_write, cleanup_staging};
use anyhow::{Context, Result, ensure};
use sha1::{Digest, Sha1};
use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use uuid::Uuid;

pub fn between(old: &Revision, new: &Revision) -> Delta {
    let mut records = Records::default();
    let a = &old.manifest.records;
    let b = &new.manifest.records;
    for (g, map) in &b.groups {
        for (slot, c) in map {
            let before = a.groups.get(g).and_then(|m| m.get(slot));
            if before == Some(c) {
                continue;
            }
            let op = match (before, c) {
                (Some(Chunk::Put(o, _)), Chunk::Put(n, t)) if o == n => Chunk::Meta(*t),
                _ => *c,
            };
            records
                .groups
                .entry(g.clone())
                .or_default()
                .insert(*slot, op);
        }
    }
    for (g, map) in &a.groups {
        for s in map.keys() {
            if !b.groups.get(g).is_some_and(|m| m.contains_key(s)) {
                records
                    .groups
                    .entry(g.clone())
                    .or_default()
                    .insert(*s, Chunk::Delete);
            }
        }
    }
    for (p, v) in &b.files {
        if a.files.get(p) != Some(v) {
            records.files.insert(p.clone(), *v);
        }
    }
    for p in a.files.keys() {
        if !b.files.contains_key(p) {
            records.files.insert(p.clone(), File::Delete);
        }
    }
    Delta {
        host: new.manifest.host,
        base: old.id,
        target: new.id,
        records,
    }
}

pub struct Patch {
    from: Version,
    to: Version,
    len: usize,
    digest: Digest20,
    path: PathBuf,
    retired: AtomicBool,
}

impl Drop for Patch {
    fn drop(&mut self) {
        if self.retired.load(Ordering::Relaxed) {
            let path = std::mem::take(&mut self.path);
            cleanup_staging(move || fs::remove_file(path));
        }
    }
}

impl Patch {
    fn build(root: &Path, a: &Revision, b: &Revision) -> Result<Self> {
        let store = ObjectStore::open(root)?;
        let mut bytes = Vec::new();
        Envelope::Patch(between(a, b)).encode_with_frames(
            &mut bytes,
            Some(&a.manifest),
            |k| store.get(k),
            |k| {
                if k.0 == Kind::Raw {
                    Ok(None)
                } else {
                    Ok(Some(store.payload(k)?.1))
                }
            },
        )?;
        let digest: Digest20 = Sha1::digest(&bytes).into();
        let path = root.join("history").join(format!(
            "{}_{}_{}_{}.patch",
            a.id.sequence,
            b.id.sequence,
            b.id.cycle,
            hex::encode(digest)
        ));
        fs::create_dir_all(path.parent().unwrap())?;
        atomic_write(&path, &bytes)?;
        Ok(Self {
            from: a.id,
            to: b.id,
            len: bytes.len(),
            digest,
            path,
            retired: AtomicBool::new(false),
        })
    }
    fn build_for_anchor(
        root: &Path,
        a: &Revision,
        b: &Revision,
        retry_delay: impl FnOnce(),
    ) -> Result<Option<Self>> {
        let store = ObjectStore::open(root)?;
        // Revisions reference immutable objects verified at publication. Recheck shared
        // lengths without inflating the entire world; verify every newly introduced key.
        for (&key, &len) in &b.sizes {
            ensure!(
                fs::metadata(store.0.join(name(key)))?.len() == len,
                "object length changed"
            );
            if let Some(&known) = a.sizes.get(&key) {
                ensure!(known == len, "inconsistent object length");
            } else {
                store.get(key)?;
            }
        }
        let mut delay = Some(retry_delay);
        loop {
            match Self::build(root, a, b) {
                Ok(patch) => return Ok(Some(patch)),
                Err(err)
                    if err
                        .downcast_ref::<std::io::Error>()
                        .and_then(|e| e.get_ref())
                        .is_some_and(|e| e.is::<PatchTooLarge>()) =>
                {
                    tracing::info!(host = %b.manifest.host, "encoded patch exceeds history limit, using manifest");
                    store.verify(&b.manifest)?;
                    return Ok(None);
                }
                Err(err) => {
                    if let Some(wait) = delay.take() {
                        tracing::warn!(host = %b.manifest.host, %err, "patch build failed, retrying");
                        wait();
                        continue;
                    }
                    tracing::warn!(host = %b.manifest.host, %err, "falling back to manifest");
                    store.verify(&b.manifest)?;
                    return Ok(None);
                }
            }
        }
    }

    fn checked_file(path: &Path) -> Result<(fs::File, usize, Digest20)> {
        let mut file = fs::File::open(path)?;
        let len = file.metadata()?.len();
        ensure!(len <= MAX_HISTORY as u64, "patch size");
        let mut digest = Sha1::new();
        let actual = io::copy(&mut (&mut file).take(len + 1), &mut digest)?;
        ensure!(actual == len, "patch size changed");
        file.rewind()?;
        Ok((file, len as usize, digest.finalize().into()))
    }

    fn read(path: &Path, host: Uuid) -> Result<Self> {
        let (mut file, len, digest) = Self::checked_file(path)?;
        ensure!(
            path.file_stem()
                .unwrap()
                .to_string_lossy()
                .ends_with(&hex::encode(digest)),
            "patch checksum"
        );
        let Envelope::Patch(d) = Envelope::read_header(&mut file, StreamType::Patch)? else {
            anyhow::bail!("patch header")
        };
        ensure!(d.host == host, "patch host");
        Ok(Self {
            from: d.base,
            to: d.target,
            len,
            digest,
            path: path.into(),
            retired: AtomicBool::new(false),
        })
    }

    fn open(&self) -> Result<fs::File> {
        let (file, len, digest) = Self::checked_file(&self.path)?;
        ensure!(len == self.len && digest == self.digest, "patch changed");
        Ok(file)
    }
}

pub struct View {
    pub latest: Arc<Revision>,
    anchor: Arc<Revision>,
    building: Option<Arc<Revision>>,
    retired: Vec<Weak<Revision>>,
    history: VecDeque<Arc<Patch>>,
    // For each known intermediate version, accumulate all newly introduced bytes after it.
    heads: Vec<(Version, u64)>,
    gap: u64,
    since: std::time::Instant,
}
#[derive(Clone, Default)]
pub struct Registry(Arc<Mutex<HashMap<Uuid, View>>>);
impl Registry {
    pub fn with<T>(&self, id: Uuid, f: impl FnOnce(&View) -> T) -> Option<T> {
        self.0.lock().unwrap().get(&id).map(f)
    }
    pub fn latest(&self, id: Uuid) -> Option<Arc<Revision>> {
        self.with(id, |v| v.latest.clone())
    }
    pub fn forget(&self, id: Uuid) {
        self.0.lock().unwrap().remove(&id);
    }
    pub fn publish(&self, id: Uuid, root: &Path, r: Arc<Revision>) -> Result<()> {
        if let Some(view) = self.0.lock().unwrap().get_mut(&id) {
            return view.publish(r);
        }
        let restored = View::restore(root, r)?;
        let mut map = self.0.lock().unwrap();
        if let Some(view) = map.get_mut(&id) {
            return view.publish(restored.latest);
        }
        map.insert(id, restored);
        Ok(())
    }
    pub fn gc(&self, host: Uuid, root: &Path) -> Result<()> {
        let roots = {
            let mut map = self.0.lock().unwrap();
            let view = map.get_mut(&host).context("missing view")?;
            view.retired.retain(|w| w.strong_count() > 0);
            let mut roots = vec![view.latest.clone(), view.anchor.clone()];
            roots.extend(view.building.iter().cloned());
            roots.extend(view.retired.iter().filter_map(Weak::upgrade));
            roots
        };
        ObjectStore::open(root)?.gc(&roots)
    }
    pub fn schedule(&self, host: Uuid, root: PathBuf) {
        let (a, b) = {
            let mut map = self.0.lock().unwrap();
            let Some(v) = map.get_mut(&host) else { return };
            if v.since.elapsed() < Duration::from_secs(180)
                || v.building.is_some()
                || v.latest.id == v.anchor.id
            {
                return;
            }
            v.building = Some(v.latest.clone());
            (v.anchor.clone(), v.latest.clone())
        };
        let registry = self.clone();
        tokio::task::spawn_blocking(move || {
            let outcome = (|| -> Result<_> {
                let patch = Patch::build_for_anchor(&root, &a, &b, || {
                    std::thread::sleep(Duration::from_secs(15));
                })?;
                write_anchor(&root, b.id)?;
                Ok(patch)
            })();
            let obsolete = {
                let mut map = registry.0.lock().unwrap();
                let Some(v) = map.get_mut(&host) else { return };
                v.building = None;
                match outcome {
                    Ok(patch) => v.promote(b, patch),
                    Err(err) => {
                        tracing::error!(%host,%err,"anchor publication failed");
                        return;
                    }
                }
            };
            // Drop outside the registry mutex. Plans keep their files alive until the last reader exits.
            drop(obsolete);
        });
    }
}
pub enum Plan {
    Current,
    Manifest(Arc<Revision>),
    World(Arc<Revision>),
    Patch(Version, Vec<Arc<Patch>>, Arc<Revision>),
    Ahead(u32),
}
impl Plan {
    pub fn send(self, store: &ObjectStore, mut out: impl Write) -> Result<()> {
        let poll = 180;
        match self {
            Self::Current => Reply::Current.write(&mut out, poll)?,
            Self::Manifest(r) => {
                Reply::Manifest(r.id).write(&mut out, poll)?;
                out.blob(&r.packed, MAX_PACKED)?;
            }
            Self::World(r) => {
                Reply::World(r.id).write(&mut out, poll)?;
                write_world(out, &r.manifest, |k| store.get(k))?;
            }
            Self::Patch(target, chain, fallback) => {
                // Verify the whole chain before committing a reply. Keep the same open files
                // for the transfer, even if a concurrent promotion retires the index.
                let files = match chain.iter().map(|p| p.open()).collect::<Result<Vec<_>>>() {
                    Ok(files) => files,
                    Err(err) => {
                        tracing::warn!(%err, "history unavailable, sending manifest");
                        return Self::Manifest(fallback).send(store, out);
                    }
                };
                Reply::Patch(target, chain.len() as u8).write(&mut out, poll)?;
                for (patch, file) in chain.iter().zip(files) {
                    out.var(patch.len as u32)?;
                    let copied = io::copy(&mut file.take(patch.len as u64), &mut out)?;
                    ensure!(copied == patch.len as u64, "truncated patch");
                }
            }
            Self::Ahead(_) => anyhow::bail!("client ahead"),
        }
        Ok(())
    }
}
impl View {
    fn restore(root: &Path, latest: Arc<Revision>) -> Result<Self> {
        let anchor = match read_anchor(root).and_then(|v| {
            ensure!(
                v.sequence < latest.id.sequence || v == latest.id,
                "anchor ahead"
            );
            if v == latest.id {
                Ok(latest.clone())
            } else {
                Revision::load(root, latest.manifest.host, v)
            }
        }) {
            Ok(a) => a,
            Err(e) => {
                tracing::info!(%e,"initializing distribution anchor");
                write_anchor(root, latest.id)?;
                latest.clone()
            }
        };
        let mut history = VecDeque::new();
        let dir = root.join("history");
        fs::create_dir_all(&dir)?;
        let mut files = fs::read_dir(&dir)?
            .map(|e| e.map(|e| e.path()))
            .collect::<std::io::Result<Vec<_>>>()?;
        files.retain(|p| p.extension().is_some_and(|e| e == "patch"));
        files.sort_by_cached_key(|p| {
            std::cmp::Reverse(
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .split('_')
                    .nth(1)
                    .and_then(|n| n.parse::<u32>().ok())
                    .unwrap_or_default(),
            )
        });
        let mut target = anchor.id;
        let mut bytes = 0;
        for path in files {
            if let Ok(p) = Patch::read(&path, latest.manifest.host)
                && p.to == target
                && bytes + p.len <= MAX_HISTORY
                && history.len() < 64
            {
                bytes += p.len;
                target = p.from;
                history.push_front(Arc::new(p));
            } else {
                fs::remove_file(path)?;
            }
        }
        let age = root
            .join("anchor.bin")
            .metadata()?
            .modified()?
            .elapsed()
            .unwrap_or_default()
            .min(Duration::from_secs(180));
        let gap = latest.added(&anchor);
        Ok(Self {
            latest,
            anchor,
            gap,
            history,
            building: None,
            retired: vec![],
            heads: vec![],
            since: std::time::Instant::now() - age,
        })
    }
    pub fn busy(&self) -> bool {
        self.building.is_some()
            || self.retired.iter().any(|w| w.strong_count() > 0)
            || Arc::strong_count(&self.latest)
                > if Arc::ptr_eq(&self.latest, &self.anchor) {
                    2
                } else {
                    1
                }
            || (!Arc::ptr_eq(&self.latest, &self.anchor) && Arc::strong_count(&self.anchor) > 1)
    }
    fn publish(&mut self, revision: Arc<Revision>) -> Result<()> {
        if revision.id == self.latest.id {
            return Ok(());
        }
        ensure!(
            revision.id.sequence > self.latest.id.sequence,
            "stale or conflicting world revision"
        );
        self.advance(revision);
        Ok(())
    }

    fn advance(&mut self, new: Arc<Revision>) {
        let added = new.added(&self.latest);
        for (_, n) in &mut self.heads {
            *n = n.saturating_add(added)
        }
        if self.latest.id != self.anchor.id {
            self.heads.push((self.latest.id, added));
            self.retired.push(Arc::downgrade(&self.latest));
        }
        self.gap = new.added(&self.anchor);
        self.latest = new;
    }
    fn promote(&mut self, b: Arc<Revision>, patch: Option<Patch>) -> Vec<Arc<Patch>> {
        self.retired.push(Arc::downgrade(&self.anchor));
        self.anchor = b;
        self.gap = self.latest.added(&self.anchor);
        self.heads
            .retain(|(id, _)| id.sequence > self.anchor.id.sequence);
        self.since = std::time::Instant::now();
        let mut obsolete = vec![];
        if let Some(p) = patch {
            self.history.push_back(Arc::new(p))
        } else {
            obsolete.extend(self.history.drain(..))
        }
        while self.history.len() > 64
            || self.history.iter().map(|p| p.len).sum::<usize>() > MAX_HISTORY
        {
            obsolete.push(self.history.pop_front().unwrap());
        }
        for patch in &obsolete {
            patch.retired.store(true, Ordering::Relaxed);
        }
        obsolete
    }
    fn chain(&self, base: Version) -> Option<(u64, Vec<Arc<Patch>>)> {
        let i = self.history.iter().position(|p| p.from == base)?;
        let parts: Vec<_> = self.history.iter().skip(i).cloned().collect();
        Some((parts.iter().map(|b| b.len as u64).sum(), parts))
    }
    pub fn remaining(&self, base: Option<Version>, staged: Option<(Version, u64)>) -> u64 {
        let world = self.latest.bytes();
        if base == Some(self.latest.id) {
            return 0;
        }
        if let Some((id, n)) = staged
            && id == self.latest.id
            && n <= world
        {
            return n;
        }
        let Some(v) = base else { return world };
        if v == self.anchor.id {
            return self.gap.min(world);
        }
        if let Some((_, n)) = self.heads.iter().find(|(id, _)| *id == v) {
            return (*n).min(world);
        }
        self.chain(v)
            .map_or(world, |(n, _)| (n + self.gap).min(world))
    }
    pub fn target(&self, id: Version) -> Option<Arc<Revision>> {
        [&self.latest, &self.anchor]
            .into_iter()
            .find(|r| r.id == id)
            .cloned()
    }
    pub fn plan(&self, req: &SyncRequest) -> Plan {
        let a = &self.anchor;
        let l = &self.latest;
        let takeover = req.mode == Mode::Takeover;
        let target = if takeover { l } else { a };
        let base = match req.cache {
            Cache::Empty => return Plan::World(target.clone()),
            Cache::Repair => return Plan::Manifest(target.clone()),
            Cache::Ready(v) => v,
        };
        if base.sequence > l.id.sequence {
            return Plan::Ahead(l.id.sequence);
        }
        if base == l.id
            || (!takeover && (base == a.id || self.heads.iter().any(|(id, _)| *id == base)))
        {
            return Plan::Current;
        }
        if base.sequence > a.id.sequence {
            return Plan::Manifest(l.clone());
        }
        if base.sequence < a.id.sequence
            && let Some((n, chain)) = self.chain(base)
            && n + if takeover { self.gap } else { 0 } < target.bytes()
        {
            return Plan::Patch(a.id, chain, target.clone());
        }
        Plan::Manifest(target.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn revision(path: &Path, id: Uuid, seq: u32, raw: &[u8]) -> Result<Arc<Revision>> {
        let mut records = Records::default();
        let key = Key(Kind::Nbt, Object::of(raw)?);
        records.files.insert("level.dat".into(), File::Nbt(key.1));
        records
            .files
            .insert("empty".into(), File::Raw(Object::of(b"")?));
        let m = Manifest {
            host: id,
            sequence: seq,
            cycle: Uuid::now_v7(),
            records,
        };
        let version = m.version()?;
        let pool = ObjectStore::open(path)?;
        pool.put(key, raw, None)?;
        fs::create_dir_all(path.join("manifests"))?;
        atomic_write(
            &path
                .join("manifests")
                .join(format!("{}_{}.bin", seq, m.cycle)),
            &pack_manifest(&m)?,
        )?;
        Revision::load(path, id, version)
    }
    fn req(base: Version, mode: Mode) -> SyncRequest {
        SyncRequest {
            mode,
            cache: Cache::Ready(base),
            candidate: Uuid::now_v7(),
        }
    }
    #[test]
    fn registry_rejects_delayed_and_conflicting_revisions() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let host = Uuid::now_v7();
        let old = revision(root, host, 1, b"old")?;
        let new = revision(root, host, 2, b"new")?;
        let conflict = revision(root, host, 2, b"conflict")?;
        let registry = Registry::default();
        registry.publish(host, root, old.clone())?;
        registry.publish(host, root, new.clone())?;
        registry.publish(host, root, new.clone())?;
        assert!(registry.publish(host, root, old).is_err());
        assert!(registry.publish(host, root, conflict).is_err());
        assert_eq!(registry.latest(host).unwrap().id, new.id);
        registry.gc(host, root)?;
        assert_eq!(Revision::load(root, host, new.id)?.id, new.id);
        Ok(())
    }

    #[test]
    fn intermediate_heads_no_downgrade_and_recovery() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let host = Uuid::now_v7();
        let a = revision(dir, host, 110, b"anchor")?;
        let b = revision(dir, host, 115, b"other")?;
        let l = revision(dir, host, 117, b"anchor")?;
        let mut view = View::restore(dir, a.clone())?;
        view.advance(b.clone());
        view.advance(l.clone());
        assert_eq!(view.remaining(Some(l.id), None), 0);
        assert_eq!(view.remaining(None, Some((l.id, 1))), 1);
        assert_eq!(view.remaining(Some(a.id), None), 0);
        assert_eq!(view.remaining(Some(b.id), None), l.bytes());
        assert_eq!(view.remaining(None, None), l.bytes());
        assert!(matches!(
            view.plan(&req(b.id, Mode::Prefetch)),
            Plan::Current
        ));
        for v in [b.id, l.id] {
            let bad = Version {
                cycle: Uuid::now_v7(),
                ..v
            };
            assert!(matches!(view.plan(&req(bad,Mode::Prefetch)),Plan::Manifest(x) if x.id==l.id));
        }
        let restored = View::restore(dir, l.clone())?;
        assert_eq!(restored.anchor.id, a.id);
        assert!(matches!(restored.plan(&req(b.id,Mode::Prefetch)),Plan::Manifest(x) if x.id==l.id));
        assert!(matches!(
            restored.plan(&req(
                Version {
                    sequence: 118,
                    ..l.id
                },
                Mode::Takeover
            )),
            Plan::Ahead(117)
        ));
        atomic_write(&dir.join("anchor.bin"), b"torn")?;
        assert_eq!(View::restore(dir, l.clone())?.anchor.id, l.id);
        Ok(())
    }

    #[test]
    fn patch_then_latest_with_readers_during_gc() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let host = Uuid::now_v7();
        let mut raw: Vec<_> = (0..2000)
            .flat_map(|i| Sha1::digest(i32::to_le_bytes(i)))
            .collect();
        let old = revision(dir, host, 105, &raw)?;
        raw[0] ^= 1;
        let anchor = revision(dir, host, 110, &raw)?;
        let mut view = View::restore(dir, old.clone())?;
        view.advance(anchor.clone());
        let patch = Patch::build(dir, &old, &anchor)?;
        let size = patch.len as u64;
        view.promote(anchor.clone(), Some(patch));
        write_anchor(dir, anchor.id)?;
        let mut view = View::restore(dir, anchor.clone())?;
        let mut next = anchor.manifest.clone();
        next.sequence += 1;
        next.cycle = Uuid::now_v7();
        next.records.files.remove("empty");
        let latest = Arc::new(Revision {
            id: next.version()?,
            sizes: anchor.sizes.clone(),
            packed: pack_manifest(&next)?,
            manifest: next,
        });
        view.advance(latest.clone());
        assert_eq!(view.remaining(Some(old.id), None), size);
        let plan = view.plan(&req(old.id, Mode::Takeover));
        let Plan::Patch(target, _, _) = &plan else {
            panic!("missing patch")
        };
        assert_eq!(*target, anchor.id);
        let pool = ObjectStore::open(dir)?;
        let mut wire = Vec::new();
        plan.send(&pool, &mut wire)?;
        let mut wire = wire.as_slice();
        assert!(matches!(Reply::read(&mut wire)?, (Reply::Patch(id, 1), 180) if id == anchor.id));
        let patch = wire.blob(MAX_HISTORY)?;
        wire.end()?;
        let decoded = Envelope::decode(
            patch.as_slice(),
            StreamType::Patch,
            Some(&old.manifest),
            |k| pool.get(k),
            |_, b| {
                assert_eq!(b, raw);
                Ok(())
            },
        )?;
        let Envelope::Patch(delta) = decoded else {
            panic!()
        };
        assert_eq!(delta.apply(&old.manifest)?, anchor.manifest);
        assert!(
            matches!(view.plan(&req(anchor.id,Mode::Takeover)),Plan::Manifest(m) if m.id==latest.id)
        );
        let registry = Registry::default();
        view.retired.push(Arc::downgrade(&old));
        let key = *old.sizes.keys().next().unwrap();
        registry.0.lock().unwrap().insert(host, view);
        registry.gc(host, dir)?;
        assert!(pool.exists(key)?);
        drop(old);
        registry.gc(host, dir)?;
        assert!(!pool.exists(key)?);
        assert!(pool.verify(&anchor.manifest).is_ok());
        Ok(())
    }

    #[test]
    fn readers_keep_retired_files_until_the_last_plan_finishes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let host = Uuid::now_v7();
        let mut raw: Vec<_> = (0..1000)
            .flat_map(|i| Sha1::digest(i32::to_le_bytes(i)))
            .collect();
        let a = revision(dir, host, 1, &raw)?;
        raw[0] ^= 1;
        let b = revision(dir, host, 2, &raw)?;
        let c = revision(dir, host, 3, &raw)?;
        let mut view = View::restore(dir, a.clone())?;
        view.advance(b.clone());
        let patch = Patch::build(dir, &a, &b)?;
        let path = patch.path.clone();
        view.promote(b, Some(patch));
        let first = view.plan(&req(a.id, Mode::Prefetch));
        let last = view.plan(&req(a.id, Mode::Prefetch));
        view.advance(c.clone());
        drop(view.promote(c, None));
        assert!(path.exists());
        let mut wire = Vec::new();
        first.send(&ObjectStore::open(dir)?, &mut wire)?;
        assert!(matches!(
            Reply::read(&mut wire.as_slice())?,
            (Reply::Patch(_, 1), 180)
        ));
        assert!(path.exists());
        drop(last);
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn incomplete_or_corrupt_chain_falls_back_before_writing_a_reply() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let host = Uuid::now_v7();
        let mut raw: Vec<_> = (0..1000)
            .flat_map(|i| Sha1::digest(i32::to_le_bytes(i)))
            .collect();
        let a = revision(dir, host, 1, &raw)?;
        raw[0] ^= 1;
        let b = revision(dir, host, 2, &raw)?;
        let c = revision(dir, host, 3, &raw)?;
        let mut view = View::restore(dir, a.clone())?;
        view.advance(b.clone());
        view.promote(b.clone(), Some(Patch::build(dir, &a, &b)?));
        view.advance(c.clone());
        let patch = Patch::build(dir, &b, &c)?;
        let path = patch.path.clone();
        let len = patch.len;
        view.promote(c.clone(), Some(patch));
        let store = ObjectStore::open(dir)?;
        for damaged in [true, false] {
            let plan = view.plan(&req(a.id, Mode::Takeover));
            assert!(matches!(&plan, Plan::Patch(_, chain, _) if chain.len() == 2));
            if damaged {
                fs::write(&path, vec![0; len])?;
            } else {
                fs::remove_file(&path)?;
            }
            let mut wire = Vec::new();
            plan.send(&store, &mut wire)?;
            let mut wire = wire.as_slice();
            assert!(matches!(Reply::read(&mut wire)?, (Reply::Manifest(id), 180) if id == c.id));
            assert_eq!(read_manifest_body(&mut wire, c.id)?, c.manifest);
        }
        Ok(())
    }

    #[test]
    fn anchor_promotes_after_head_advances_and_a_failed_patch_breaks_the_chain() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let host = Uuid::now_v7();
        let a = revision(root, host, 1, b"old")?;
        let b = revision(root, host, 2, b"new")?;
        let c = revision(root, host, 3, b"old")?;
        let mut view = View::restore(root, a.clone())?;
        view.advance(b.clone());
        let patch = Patch::build(root, &a, &b)?;
        view.advance(c.clone());
        assert_eq!(view.remaining(Some(a.id), None), 0);
        view.promote(b.clone(), Some(patch));
        assert_eq!(view.remaining(Some(b.id), None), c.bytes());
        let retired = view.promote(c.clone(), None);
        assert_eq!(retired.len(), 1);
        assert!(view.history.is_empty());
        assert!(matches!(view.plan(&req(a.id,Mode::Prefetch)),Plan::Manifest(m) if m.id==c.id));
        Ok(())
    }

    #[test]
    fn history_evicts_oldest_before_exceeding_limit() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let host = Uuid::now_v7();
        let a = revision(tmp.path(), host, 1, b"old")?;
        let b = revision(tmp.path(), host, 2, b"new")?;
        let c = revision(tmp.path(), host, 3, b"last")?;
        let mut view = View::restore(tmp.path(), a.clone())?;
        let len = MAX_HISTORY / 2 + 1;
        view.advance(b.clone());
        view.promote(
            b.clone(),
            Some(Patch {
                from: a.id,
                to: b.id,
                len,
                digest: [0; 20],
                retired: AtomicBool::new(false),
                path: tmp.path().join("old"),
            }),
        );
        view.advance(c.clone());
        let removed = view.promote(
            c.clone(),
            Some(Patch {
                from: b.id,
                to: c.id,
                len,
                digest: [0; 20],
                retired: AtomicBool::new(false),
                path: tmp.path().join("new"),
            }),
        );
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].path, tmp.path().join("old"));
        assert!(view.chain(a.id).is_none());
        assert_eq!(view.chain(b.id).unwrap().1.len(), 1);
        Ok(())
    }
    #[test]
    fn temporary_history_io_failure_retries_patch() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let host = Uuid::now_v7();
        let a = revision(root, host, 1, b"old")?;
        let b = revision(root, host, 2, b"new")?;
        let history = root.join("history");
        fs::write(&history, b"blocks directory creation")?;
        let patch = Patch::build_for_anchor(root, &a, &b, || {
            fs::remove_file(&history).unwrap();
        })?
        .context("temporary I/O should produce a patch on retry")?;
        assert_eq!(patch.to, b.id);
        assert!(patch.path.is_file());
        Ok(())
    }

    #[tokio::test]
    async fn corrupt_object_does_not_advance_the_anchor() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let host = Uuid::now_v7();
        let a = revision(root, host, 1, b"old")?;
        let b = revision(root, host, 2, b"new")?;
        let registry = Registry::default();
        registry.publish(host, root, a.clone())?;
        registry.publish(host, root, b.clone())?;
        let key = Key(Kind::Nbt, Object::of(b"new")?);
        fs::write(root.join("objects").join(name(key)), b"damaged")?;
        registry.0.lock().unwrap().get_mut(&host).unwrap().since -= Duration::from_secs(200);
        registry.schedule(host, root.into());
        tokio::time::timeout(Duration::from_secs(3), async {
            while registry.with(host, |v| v.building.is_some()).unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        assert_eq!(read_anchor(root)?, a.id);
        assert_eq!(registry.with(host, |v| v.anchor.id), Some(a.id));
        Ok(())
    }

    #[tokio::test]
    async fn encoded_patch_limit_falls_back_without_retrying() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let host = Uuid::now_v7();
        let a = revision(root, host, 1, b"old")?;
        let compressed = revision(root, host, 2, &vec![12; 33 << 20])?;
        let small = Patch::build_for_anchor(root, &a, &compressed, || panic!("unexpected retry"))?
            .context("compressible patch should fit history")?;
        assert!(small.len < MAX_HISTORY);
        fs::remove_file(&small.path)?;
        let mut data = vec![0u8; 33 << 20];
        let mut n = 7919u64;
        for chunk in data.chunks_exact_mut(8) {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            chunk.copy_from_slice(&n.to_le_bytes());
        }
        let b = revision(root, host, 3, &data)?;
        let reg = Registry::default();
        reg.publish(host, root, a.clone())?;
        reg.publish(host, root, b.clone())?;
        reg.0.lock().unwrap().get_mut(&host).unwrap().since -= Duration::from_secs(200);
        reg.schedule(host, root.into());
        tokio::time::timeout(Duration::from_secs(12), async {
            while reg.with(host, |v| v.building.is_some()).unwrap() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        reg.with(host, |v| {
            assert_eq!(v.anchor.id, b.id);
            assert!(v.history.is_empty());
            assert!(
                matches!(v.plan(&req(a.id, Mode::Prefetch)), Plan::Manifest(m) if m.id == b.id)
            );
        })
        .unwrap();
        assert_eq!(read_anchor(root)?, b.id);
        Ok(())
    }
}

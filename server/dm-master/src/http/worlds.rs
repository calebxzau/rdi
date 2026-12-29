//! World transfers. Only publication is serialized per host. A disconnected
//! HTTP caller cannot drop a writer's permit halfway through a durable commit.
use super::*;
use crate::{
    model::{HostRecord, PresenceState, VersionData},
    mods::ModFingerprint,
    snapshot_io::{self, TempFile},
    store::validate_name,
    v3::{self, Envelope, StreamType, Version, distribution::Plan, storage::*},
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use sha1::{Digest, Sha1};
use std::{fs, io::BufReader, path::PathBuf};
use tokio::io::AsyncWriteExt;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::io::InspectReader;
use tokio_util::io::ReaderStream;

fn fail(code: StatusCode, reason: &str) -> HttpResponse {
    let mut res = (code, Json(json!({"code":-1,"msg":reason,"reason":reason}))).into_response();
    if code == StatusCode::SERVICE_UNAVAILABLE {
        res.headers_mut()
            .insert(header::RETRY_AFTER, "3".parse().unwrap());
    }
    res
}
fn busy() -> HttpResponse {
    fail(StatusCode::SERVICE_UNAVAILABLE, "Busy")
}
fn recovering(err: impl std::fmt::Display) -> HttpResponse {
    tracing::error!(%err,"DM publication interrupted");
    fail(StatusCode::SERVICE_UNAVAILABLE, "Recovering")
}
fn invalid(err: impl std::fmt::Display) -> HttpResponse {
    tracing::warn!(%err,"invalid DM upload");
    fail(StatusCode::BAD_REQUEST, "InvalidWorld")
}
#[derive(Clone, Copy, PartialEq)]
pub(super) enum UploadKind {
    Create,
    Checkpoint,
}

pub(super) struct Processing {
    _create: Option<OwnedSemaphorePermit>,
    _global: OwnedSemaphorePermit,
}

pub(super) async fn receive_upload(
    state: &AppState,
    request: Request,
    kind: UploadKind,
) -> Result<(TempFile, [u8; 20], Processing), HttpResponse> {
    let creating = kind == UploadKind::Create;
    let _creation = creating
        .then(|| state.create_receive_slots.try_acquire())
        .transpose()
        .map_err(|_| busy())?;
    let _receiving = state
        .upload_receive_slots
        .try_acquire()
        .map_err(|_| busy())?;
    let (file, digest) = tokio::time::timeout(
        Duration::from_secs(600),
        receive_body(state, request, Duration::from_secs(30)),
    )
    .await
    .map_err(|_| upload_timeout())??;
    // Keep both receive slots until handoff. Never hold a global processor while
    // waiting for the smaller creation pool.
    let processing = tokio::time::timeout(Duration::from_secs(15), async {
        let create = if creating {
            Some(
                state
                    .create_processing_slots
                    .clone()
                    .acquire_owned()
                    .await?,
            )
        } else {
            None
        };
        let global = state
            .upload_processing_slots
            .clone()
            .acquire_owned()
            .await?;
        Ok::<_, tokio::sync::AcquireError>(Processing {
            _create: create,
            _global: global,
        })
    })
    .await
    .map_err(|_| busy())?
    .map_err(|_| busy())?;
    Ok((file, digest, processing))
}

fn upload_timeout() -> HttpResponse {
    fail(StatusCode::REQUEST_TIMEOUT, "UploadTimeout")
}

#[cfg(test)]
#[tokio::test]
async fn idle_upload_removes_staged_file() {
    let dir = tempfile::tempdir().unwrap();
    let state = super::tests::unit_state(super::tests::test_config(dir.path()));
    let (_client, server) = tokio::io::duplex(1);
    let req = Request::new(Body::from_stream(ReaderStream::new(server)));
    let result = receive_body(&state, req, Duration::from_millis(100)).await;
    assert!(matches!(result, Err(response) if response.status()==408));
    super::tests::assert_staging_empty(&state).await;
}

async fn receive_body(
    state: &AppState,
    mut request: Request,
    idle: Duration,
) -> Result<(TempFile, [u8; 20]), HttpResponse> {
    let limit = state.config.max_upload_bytes.min(512 << 20);
    let oversized = || fail(StatusCode::PAYLOAD_TOO_LARGE, "UploadTooLarge");
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|n| n > limit)
    {
        return Err(oversized());
    }
    let mut budget = 0u64;
    let temp = TempFile::new(
        state
            .store
            .staging_path()
            .join(format!("{}.upload", Uuid::now_v7())),
    );
    let mut file = tokio::fs::File::create_new(temp.path())
        .await
        .map_err(recovering)?;
    let mut hash = Sha1::new();
    let mut total = 0u64;
    let mut deadline = tokio::time::Instant::now() + idle;
    while let Some(frame) = tokio::time::timeout_at(deadline, request.body_mut().frame())
        .await
        .map_err(|_| upload_timeout())?
    {
        if let Ok(bytes) = frame.map_err(invalid)?.into_data() {
            if bytes.is_empty() {
                continue;
            }
            total += bytes.len() as u64;
            if total > limit {
                return Err(oversized());
            }
            if total > budget {
                let root = state.store.staging_path().to_owned();
                let remaining = request
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                    .unwrap_or(total)
                    .saturating_sub(total)
                    .max(8 << 20);
                let bytes_len = bytes.len() as u64;
                let free = tokio::task::spawn_blocking(move || {
                    snapshot_io::check_space(&root, remaining + bytes_len)
                })
                .await
                .map_err(recovering)?;
                match free {
                    Ok(()) => budget = total + (8 << 20),
                    Err(e) if e.kind() == std::io::ErrorKind::StorageFull => {
                        return Err(fail(StatusCode::INSUFFICIENT_STORAGE, "StorageFull"));
                    }
                    Err(e) => return Err(recovering(e)),
                }
            }
            hash.update(&bytes);
            file.write_all(&bytes).await.map_err(recovering)?;
            deadline = tokio::time::Instant::now() + idle;
        }
    }
    file.flush().await.map_err(recovering)?;
    Ok((temp, hash.finalize().into()))
}
fn validate_size(prepared: &Prepared, limit: u64) -> Result<()> {
    ensure!(
        prepared
            .manifest
            .records
            .entries(None)
            .map(|(k, _)| u64::from(k.1.size))
            .sum::<u64>()
            <= limit,
        "world too large"
    );
    Ok(())
}
pub(super) async fn create_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    request: Request,
) -> HttpResponse {
    let (temp, _, permit) = match receive_upload(&state, request, UploadKind::Create).await {
        Ok(v) => v,
        Err(response) => return response,
    };
    tokio::spawn(create_received(state, player, temp, permit))
        .await
        .unwrap_or_else(recovering)
}

async fn create_received(
    state: AppState,
    player: TicketPlayer,
    temp: TempFile,
    _permit: Processing,
) -> HttpResponse {
    let host = Uuid::now_v7();
    let root = state.store.host_root(host);
    let stage = state.store.staging_path().to_owned();
    let limit = state.config.world_checkpoint.max_world_bytes;
    let task = tokio::task::spawn_blocking(move || -> Result<_> {
        let prepared = Prepared::decode(&stage, host, temp.path(), StreamType::Initial, None)?;
        validate_size(&prepared, limit)?;
        let Envelope::Initial { meta, .. } = &prepared.envelope else {
            unreachable!()
        };
        let meta: v3::Creation = serde_json::from_slice(meta)?;
        ensure!(meta.host_player_id == player.id, "creation identity");
        validate_name(meta.name.trim())?;
        ensure!(
            !meta.pack_ver.trim().is_empty() && meta.pack_ver.len() <= 256,
            "pack version"
        );
        rdi_modpack::Revision::from_host(
            meta.modpack_source,
            meta.modpack_id,
            meta.modpack_version_id,
            meta.modpack_rev_id,
        )?;
        meta.mod_fingerprint.validate()?;
        // The decoder has verified the DMIN trailer, which hashes the body excluding itself.
        use std::io::{Read, Seek, SeekFrom};
        let mut input = fs::File::open(temp.path())?;
        input.seek(SeekFrom::End(-20))?;
        let mut sha = [0u8; 20];
        input.read_exact(&mut sha)?;
        Ok((meta, prepared, sha))
    })
    .await;
    let (meta, prepared, sha) = match task {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return invalid(e),
        Err(e) => return recovering(e),
    };
    let response = |id: Uuid, v: Version| {
        json(Response::ok(json!({
            "id": id, "name": meta.name.trim(), "modpackId": meta.modpack_id,
            "packVer": meta.pack_ver, "version": VersionData::from(v),
            "modpackSource": meta.modpack_source, "modpackVersionId":meta.modpack_version_id,
            "modpackRevId":meta.modpack_rev_id
        })))
    };
    let sha = hex::encode(sha);
    let _gate = state.creation_gate.lock().await;
    match state
        .repo
        .created(player.id, meta.create_request_id, &sha)
        .await
    {
        Ok(Some((id, v))) => return response(id, v),
        Ok(None) => {}
        Err(e) if e.downcast_ref::<sqlx::Error>().is_some() => return recovering(e),
        Err(_) => return fail(StatusCode::CONFLICT, "CreationConflict"),
    }
    let limit = state.config.max_hosts_per_player;
    if let Err(e) = state
        .repo
        .check_create(player.id, meta.modpack_id, limit)
        .await
    {
        return business_error(e);
    }
    let store = state.store.clone();
    let dest = root.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        store.begin_creation(host, player.id)?;
        let rev = prepared.install(&dest, None)?;
        write_anchor(&dest, rev.id)?;
        Ok(rev)
    })
    .await;
    let r = match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return recovering(e),
        Err(e) => return recovering(e),
    };
    if let Err(e) = state.repo.create_world(&meta, &r, &sha, limit).await
        && !matches!(state.resolve_creation(host, player.id).await, Ok(true))
    {
        return business_error(e);
    }
    let id = r.id;
    let result = tokio::task::spawn_blocking(move || -> Result<()> {
        state.worlds.publish(host, &root, r)?;
        if let Err(e) = state.store.finish_creation(host, true) {
            tracing::warn!(%e,"creation cleanup")
        }
        Ok(())
    })
    .await;
    match result {
        Ok(Ok(())) => response(host, id),
        Ok(Err(e)) => recovering(e),
        Err(e) => recovering(e),
    }
}

fn upload_meta(p: &Prepared) -> Result<(v3::Upload, Option<ModFingerprint>)> {
    let Envelope::Upload(info, _) = &p.envelope else {
        anyhow::bail!("missing upload header")
    };
    let mods = if info.mods.is_empty() {
        None
    } else {
        let fp: ModFingerprint = serde_json::from_slice(&info.mods)?;
        fp.validate()?;
        Some(fp)
    };
    Ok((info.clone(), mods))
}
pub(super) fn has_pending_journal(root: &std::path::Path) -> Result<bool> {
    let dir = root.join("journal");
    if !dir.try_exists()? {
        return Ok(false);
    }
    for entry in fs::read_dir(dir)? {
        if entry?.path().extension().is_some_and(|s| s == "bin") {
            return Ok(true);
        }
    }
    Ok(false)
}

fn journal_dir(root: &std::path::Path) -> Result<PathBuf> {
    let dir = root.join("journal");
    if !dir.try_exists()? {
        fs::create_dir_all(&dir)?;
        snapshot_io::sync_parent(root)?;
    }
    Ok(dir)
}
fn clear_journal(p: &std::path::Path) -> Result<()> {
    fs::remove_file(p)?;
    snapshot_io::sync_parent(p.parent().unwrap())?;
    fs::remove_file(p.with_extension("sha1"))?;
    Ok(())
}
fn journal_files(root: &std::path::Path) -> Result<Vec<PathBuf>> {
    let mut files = fs::read_dir(journal_dir(root)?)?
        .map(|e| e.map(|e| e.path()))
        .collect::<std::io::Result<Vec<_>>>()?;
    files.retain(|p| p.extension().is_some_and(|s| s == "bin"));
    files.sort_by_key(|p| {
        p.file_stem()
            .unwrap()
            .to_string_lossy()
            .parse::<u32>()
            .unwrap_or_default()
    });
    Ok(files)
}

impl AppState {
    // Never queue a cold read behind disk I/O while holding the global gateway
    // barrier. The writer permit serializes recovery and protects GC/deletion.
    // Recheck identity after waiting, and again in the caller before serving.
    pub(super) async fn prepare_read(
        &self,
        host: Uuid,
        player: Uuid,
        reconcile: bool,
    ) -> Result<(), HttpResponse> {
        if !reconcile && self.worlds.latest(host).is_some() {
            return Ok(());
        }
        // Queue readers and claims together. A real upload still returns Busy immediately.
        let recovery = Self::lock_host(&self.recovery_gates, host).await;
        let slots = self.host_upload_slot(host);
        let slot = slots.clone().try_acquire_owned().map_err(|_| busy())?;
        {
            let _gate = self.host_gate(host).await;
            accessible_host(self, host, player).await?;
            if !Arc::ptr_eq(&slots, &self.host_upload_slot(host)) {
                return Err(busy());
            }
        }
        let cold = self.worlds.latest(host).is_none();
        if !cold {
            if !reconcile {
                return Ok(());
            }
            let root = self.store.host_root(host);
            if !tokio::task::spawn_blocking(move || has_pending_journal(&root))
                .await
                .map_err(recovering)?
                .map_err(recovering)?
            {
                return Ok(());
            }
        }
        let capacity = self
            .limits
            .cold
            .clone()
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let state = self.clone();
        tokio::spawn(async move {
            let _capacity = capacity;
            let _recovery = recovery;
            let _slot = slot;
            state.flush_checkpoint(host).await
        })
        .await
        .map_err(recovering)?
        .map_err(recovering)
    }

    // Keep the host exclusive even when the caller disconnects during disk I/O.
    pub(super) async fn reconcile_checkpoint(
        &self,
        host: Uuid,
        slot: OwnedSemaphorePermit,
    ) -> Result<()> {
        let state = self.clone();
        tokio::spawn(async move {
            let _slot = slot;
            state.flush_checkpoint(host).await
        })
        .await?
    }

    // Requires host_upload_slot (or exclusive startup). An unpublished revision
    // remains protected by the same permit as GC until the database commits.
    pub(super) async fn flush_checkpoint(&self, host: Uuid) -> Result<()> {
        let root = self.store.host_root(host);
        let receipt = self.repo.receipt(host).await?;
        let id = receipt.version()?;
        let starting = self.worlds.latest(host).is_none();
        if self.worlds.latest(host).is_none_or(|v| v.id != id) {
            let path = root.clone();
            let worlds = self.worlds.clone();
            tokio::task::spawn_blocking(move || {
                let rev = Revision::load(&path, host, id)?;
                worlds.publish(host, &path, rev)
            })
            .await??;
        }
        let dir = root.clone();
        let files = tokio::task::spawn_blocking(move || journal_files(&dir)).await??;
        for path in files {
            let seq = path.file_stem().unwrap().to_string_lossy().parse::<u32>()?;
            let sha = tokio::fs::read_to_string(path.with_extension("sha1")).await?;
            if seq == id.sequence && receipt.upload_sha1.as_deref() == Some(&sha) {
                tokio::task::spawn_blocking(move || clear_journal(&path)).await??;
                continue;
            }
            let base = self.worlds.latest(host).context("missing base")?;
            ensure!(
                base.id.sequence.checked_add(1) == Some(seq),
                "journal sequence"
            );
            let mut digest = [0; 20];
            hex::decode_to_slice(&sha, &mut digest)?;
            let dir = root.clone();
            let source = path.clone();
            let prior = base.clone();
            let p = tokio::task::spawn_blocking(move || {
                Prepared::decode(
                    &dir,
                    host,
                    &source,
                    StreamType::Upload(digest),
                    Some(&prior),
                )
            })
            .await??;
            self.apply_journal(host, base, p, path, &sha).await?;
        }
        if starting {
            self.sweep(host).await;
        }
        Ok(())
    }
    async fn sweep(&self, host: Uuid) {
        let root = self.store.host_root(host);
        let worlds = self.worlds.clone();
        if let Err(e) = tokio::task::spawn_blocking(move || worlds.gc(host, &root))
            .await
            .unwrap_or_else(|e| Err(e.into()))
        {
            tracing::warn!(%host,%e,"world GC failed");
        }
    }
    async fn apply_journal(
        &self,
        host: Uuid,
        base: Arc<Revision>,
        p: Prepared,
        path: PathBuf,
        sha: &str,
    ) -> Result<Version> {
        let root = self.store.host_root(host);
        let (info, mods) = upload_meta(&p)?;
        let prior = base.id;
        let dir = root.clone();
        let r = tokio::task::spawn_blocking(move || p.install(&dir, Some(&base))).await??;
        self.repo
            .commit_world(prior, &r, &info, sha, mods.as_ref())
            .await?;
        let id = r.id;
        let worlds = self.worlds.clone();
        let dir = root.clone();
        tokio::task::spawn_blocking(move || worlds.publish(host, &dir, r)).await??;
        self.worlds.schedule(host, root);
        if let Err(e) = tokio::task::spawn_blocking(move || clear_journal(&path)).await? {
            tracing::warn!(%e,"journal cleanup pending")
        } else {
            self.sweep(host).await;
        }
        Ok(id)
    }
}
pub(super) async fn checkpoint_session(
    state: &AppState,
    id: Uuid,
    headers: &HeaderMap,
) -> Result<Uuid, HttpResponse> {
    let session = header_session(headers)?;
    if !state.presence.has_active_session(id, session).await {
        return Err(fail(StatusCode::CONFLICT, "SessionUnavailable"));
    }
    state.limits.check(limits::Key::Session(session))?;
    Ok(session)
}
pub(super) async fn world_checkpoint_status(
    State(state): State<AppState>,
    SafePath(id): SafePath<Uuid>,
    headers: HeaderMap,
) -> HttpResponse {
    let session = match checkpoint_session(&state, id, &headers).await {
        Ok(session) => session,
        Err(e) => return e,
    };
    let Ok(slot) = state.host_upload_slot(id).try_acquire_owned() else {
        return busy();
    };
    if let Err(e) = state.reconcile_checkpoint(id, slot).await {
        return recovering(e);
    }
    let receipt = match state.repo.receipt(id).await {
        Ok(receipt) => receipt,
        Err(e) => return recovering(e),
    };
    // A replacement session may have committed while this read was waiting.
    if !state.presence.has_active_session(id, session).await {
        return fail(StatusCode::CONFLICT, "SessionUnavailable");
    }
    match receipt.version() {
        Ok(version) => json(Response::ok(json!({
            "version": VersionData::from(version),
            "uploadSha1": receipt.upload_sha1,
            "uploadDictionary": true,
        }))),
        Err(e) => recovering(e),
    }
}
pub(super) async fn upload_world_checkpoint(
    State(state): State<AppState>,
    SafePath(host): SafePath<Uuid>,
    request: Request,
) -> HttpResponse {
    let session = match checkpoint_session(&state, host, request.headers()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let Some(sha) = request
        .headers()
        .get("x-dm-upload-sha1")
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned)
    else {
        return invalid("sha1 required");
    };
    let (file, digest, permit) = match receive_upload(&state, request, UploadKind::Checkpoint).await
    {
        Ok(v) => v,
        Err(response) => return response,
    };
    if !matches!(tokio::fs::metadata(file.path()).await,Ok(m) if m.len()<=state.config.world_checkpoint.max_journal_bytes)
    {
        return invalid("journal size limit");
    }
    if sha != hex::encode(digest) {
        return invalid("upload checksum");
    }
    tokio::spawn(async move {
        let _permit = permit;
        let Ok(_slot) = state.host_upload_slot(host).try_acquire_owned() else {
            return busy();
        };
        if let Err(e) = state.flush_checkpoint(host).await {
            return recovering(e);
        }
        let prior = match state.repo.receipt(host).await {
            Ok(v) => v,
            Err(e) => return recovering(e),
        };
        let base = state.worlds.latest(host).unwrap();
        let ack = |id| json(Response::ok(VersionData::from(id)));
        let unavailable = || fail(StatusCode::CONFLICT, "SessionUnavailable");
        if !state.presence.has_active_session(host, session).await {
            return unavailable();
        }
        if prior.upload_session_id == Some(session) && prior.upload_sha1.as_ref() == Some(&sha) {
            return ack(base.id);
        }
        let root = state.store.host_root(host);
        let dir = root.clone();
        let old = base.clone();
        let limit = state.config.world_checkpoint.max_world_bytes;
        let task = tokio::task::spawn_blocking(move || -> Result<_> {
            let ty = StreamType::Upload(digest);
            let Envelope::Upload(info, delta) =
                Envelope::read_header(&mut BufReader::new(fs::File::open(file.path())?), ty)?
            else {
                unreachable!()
            };
            ensure!(
                info.session == session && delta.host == host,
                "wrong session or host"
            );
            if delta.base != old.id {
                return Ok(None);
            }
            let p = Prepared::decode(&dir, host, file.path(), ty, Some(&old))?;
            validate_size(&p, limit)?;
            let (_, mods) = upload_meta(&p)?;
            Ok(Some((file, p, info.player, mods)))
        })
        .await;
        let (file, p, player, mods) = match task {
            Ok(Ok(Some(v))) => v,
            Ok(Ok(None)) => return fail(StatusCode::CONFLICT, "VersionOutdated"),
            Ok(Err(e)) => return invalid(e),
            Err(e) => return recovering(e),
        };
        let path = root.join("journal").join(format!("{}.bin", p.id.sequence));
        {
            let _gate = state.host_gate(host).await;
            if !state.presence.has_active_session(host, session).await {
                return unavailable();
            }
            let record = match state.repo.get(host).await {
                Ok(Some(r)) if r.last_host_id == player => r,
                Ok(_) => return unavailable(),
                Err(e) => return recovering(e),
            };
            // Reject before publishing a journal that recovery could never commit.
            if record.modpack_rev_id.is_some()
                && let Some(fp) = mods
            {
                match state.repo.mods(host).await {
                    Ok(Some(stored)) if stored.fingerprint.same_contents(&fp) => {}
                    Ok(_) => return fail(StatusCode::CONFLICT, "ModpackRevisionLocked"),
                    Err(e) => return recovering(e),
                }
            }
            let dest = path.clone();
            let checksum = sha.clone();
            let result = tokio::task::spawn_blocking(move || -> Result<()> {
                snapshot_io::atomic_write(&dest.with_extension("sha1"), checksum.as_bytes())?;
                snapshot_io::publish_file(file.path(), &dest)
            })
            .await;
            match result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return recovering(e),
                Err(e) => return recovering(e),
            }
        }
        match state.apply_journal(host, base, p, path, &sha).await {
            Ok(id) => ack(id),
            Err(e) => recovering(e),
        }
    })
    .await
    .unwrap_or_else(recovering)
}

async fn accessible_host(
    state: &AppState,
    id: Uuid,
    player: Uuid,
) -> Result<HostRecord, HttpResponse> {
    let record = match state.repo.get(id).await {
        Ok(Some(r)) => r,
        Ok(None) => return Err(fail(StatusCode::NOT_FOUND, "HostNotFound")),
        Err(e) => return Err(recovering(e)),
    };
    match state.repo.access_role(id, player).await {
        Ok(Some(_)) => Ok(record),
        Ok(None) => Err(fail(StatusCode::FORBIDDEN, "NotMember")),
        Err(e) => Err(recovering(e)),
    }
}
// The bounded bridge applies backpressure to the blocking codec without
// retaining a registry lock or buffering an entire DMWD in memory.
struct DownloadWriter(tokio::io::DuplexStream, Duration, tokio::time::Instant);

impl std::io::Write for DownloadWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        tokio::runtime::Handle::current().block_on(async {
            if tokio::time::Instant::now() >= self.2 {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            tokio::time::timeout_at(
                self.2.min(tokio::time::Instant::now() + self.1),
                self.0.write(data),
            )
            .await
            .map_err(|_| std::io::ErrorKind::TimedOut)?
        })
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn stream(
    permit: limits::Download,
    idle: Duration,
    root: PathBuf,
    send: impl FnOnce(&ObjectStore, &mut dyn std::io::Write) -> Result<()> + Send + 'static,
) -> HttpResponse {
    let (reader, writer) = tokio::io::duplex(128 << 10);
    // Hold capacity until both encoding and response consumption finish. The writer
    // has its own stall timeout because Hyper may stop polling a slow response.
    let permit = Arc::new(permit);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
    let encoding = permit.clone();
    let (progress, mut observed) = tokio::sync::watch::channel(());
    let reader = InspectReader::new(reader, move |_| {
        progress.send_replace(());
    });
    tokio::spawn(async move {
        let _permit = permit;
        while matches!(
            tokio::time::timeout_at(
                deadline.min(tokio::time::Instant::now() + idle),
                observed.changed()
            )
            .await,
            Ok(Ok(()))
        ) {}
    });
    tokio::task::spawn_blocking(move || {
        let _permit = encoding;
        let mut writer =
            std::io::BufWriter::with_capacity(64 << 10, DownloadWriter(writer, idle, deadline));
        if let Err(e) = send(&ObjectStore::reader(&root), &mut writer)
            .and_then(|_| Ok(std::io::Write::flush(&mut writer)?))
        {
            tracing::warn!(%e,"world transfer interrupted");
        }
    });
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(ReaderStream::new(reader)),
    )
        .into_response()
}
#[cfg(test)]
#[tokio::test]
async fn stalled_response_releases_all_capacity_even_without_polling() {
    let limits = limits::Limits::default();
    let id = Uuid::now_v7();
    let mut streams = Vec::new();
    for _ in 0..4 {
        streams.push(stream(
            limits.download(id).unwrap(),
            Duration::from_millis(100),
            PathBuf::new(),
            |_, w| Ok(w.write_all(&vec![0; 512 << 10])?),
        ));
    }
    assert!(limits.download(id).is_none());
    tokio::time::timeout(Duration::from_secs(3), async {
        while limits.download(id).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(streams);
}

pub(super) async fn sync_world(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
    request: Request,
) -> HttpResponse {
    let bytes = match limits::body(request, 60).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let req = match v3::SyncRequest::decode(&bytes).ok() {
        Some(r) => r,
        None => return invalid("sync"),
    };
    let mut loaded = false;
    let plan = loop {
        let _gate = state.host_gate(id).await;
        let record = match accessible_host(&state, id, player.id).await {
            Ok(r) => r,
            Err(e) => return e,
        };
        if req.mode == v3::Mode::Takeover {
            if !matches!(state.presence.state_for(id).await.0, PresenceState::Offline)
                || state.registration_pending(id)
            {
                return fail(StatusCode::CONFLICT, "HostOnline");
            }
            if !state.takeovers.can_download_latest(
                id,
                req.candidate,
                player.id,
                record.last_host_id,
            ) {
                return fail(StatusCode::CONFLICT, "ClaimRequired");
            }
        }
        if !loaded {
            loaded = true;
            drop(_gate);
            if let Err(e) = state
                .prepare_read(id, player.id, req.mode == v3::Mode::Takeover)
                .await
            {
                return e;
            }
            continue;
        }
        break state.worlds.with(id, |v| v.plan(&req));
    };
    let Some(plan) = plan else {
        return busy();
    };
    if let Plan::Ahead(seq) = plan {
        return (
            StatusCode::CONFLICT,
            Json(json!({"reason":"ClientAhead","sequence":seq})),
        )
            .into_response();
    }
    let Some(permit) = state.limits.download(player.id) else {
        return busy();
    };
    stream(
        permit,
        Duration::from_secs(30),
        state.store.host_root(id),
        move |store, out| plan.send(store, out),
    )
}
pub(super) async fn entries(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
    request: Request,
) -> HttpResponse {
    let bytes = match limits::body(request, 2048).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    let req = match v3::Entries::decode(&bytes).ok() {
        Some(r) => r,
        None => return invalid("entries"),
    };
    let _gate = state.host_gate(id).await;
    if let Err(e) = accessible_host(&state, id, player.id).await {
        return e;
    }
    drop(_gate);
    if let Err(e) = state.prepare_read(id, player.id, false).await {
        return e;
    }
    let _gate = state.host_gate(id).await;
    if let Err(e) = accessible_host(&state, id, player.id).await {
        return e;
    }
    let Some(r) = state.worlds.with(id, |v| v.target(req.target)).flatten() else {
        return fail(StatusCode::GONE, "TargetExpired");
    };
    drop(_gate);
    let Some(permit) = state.limits.download(player.id) else {
        return busy();
    };
    let (permit, req, r, keys) = match tokio::task::spawn_blocking(move || {
        let keys = req.keys(&r.manifest)?;
        Ok::<_, anyhow::Error>((permit, req, r, keys))
    })
    .await
    {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => return invalid(e),
        Err(e) => return recovering(e),
    };
    stream(
        permit,
        Duration::from_secs(30),
        state.store.host_root(id),
        move |store, mut out| {
            let _reader = r;
            store.respond(&req, keys, &mut out)
        },
    )
}

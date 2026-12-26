use super::*;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

fn upload(publication_id: Uuid, player: &TicketPlayer) -> Upload {
    Upload {
        publication_id,
        uploader_id: player.id,
    }
}

pub(super) async fn progress(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((id, h)): SafePath<(Uuid, String)>,
) -> ApiResult {
    ok(s.store
        .progress(upload(id, &player), sha1(&h)?)
        .await
        .map_err(storage_error)?)
}
pub(super) async fn reset(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((id, h)): SafePath<(Uuid, String)>,
) -> ApiResult {
    s.store
        .reset(upload(id, &player), sha1(&h)?)
        .await
        .map_err(storage_error)?;
    ok(true)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Part {
    offset: u64,
    wire_size: u64,
    zip_profile: Option<i16>,
}

pub(super) async fn append(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((id, h)): SafePath<(Uuid, String)>,
    Query(part): Query<Part>,
    request: Request,
) -> ApiResult {
    let _slot = s
        .transfers
        .try_acquire()
        .map_err(|_| invalid("上传繁忙，请重试"))?;
    let hash = sha1(&h)?;
    let bytes = tokio::time::timeout(
        Duration::from_secs(120),
        to_bytes(request.into_body(), 4 << 20),
    )
    .await
    .map_err(|_| invalid("上传超时"))?
    .map_err(|_| invalid("上传分片无效或过大"))?;
    let next = s
        .store
        .append(
            upload(id, &player),
            hash,
            part.offset,
            part.wire_size,
            part.zip_profile,
            bytes.to_vec(),
        )
        .await
        .map_err(storage_error)?;
    ok(next)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Finish {
    path: String,
    #[serde(default)]
    baseline: Option<wire::Revision>,
    #[serde(default)]
    preflight: Option<wire::Preflight>,
}

pub(super) async fn finish(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((id, h)): SafePath<(Uuid, String)>,
    SafeJson(f): SafeJson<Finish>,
) -> ApiResult {
    let _slot = s
        .transfers
        .try_acquire()
        .map_err(|_| invalid("上传繁忙，请重试"))?;
    let hash = sha1(&h)?;
    wire::validate_path(&f.path).map_err(invalid)?;
    let compress = !matches!(
        f.path
            .rsplit('.')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "png" | "jpg" | "jpeg" | "avif" | "mp3" | "ogg" | "mp4" | "webp"
    );
    let baseline = if let Some(r) = f.baseline {
        r.validate().map_err(invalid)?;
        let p = f.preflight.ok_or_else(|| invalid("缺少基线授权"))?;
        if p.publication_id != id
            || !matches!(p.target,wire::Target::Revision{modpack_id,version_id,base_rev:Some(rev),..}
            if modpack_id==r.modpack_id && version_id==r.version_id && rev==r.rev_id)
        {
            return Err(invalid("基线不属于此次发布"));
        }
        let files = p
            .files
            .iter()
            .map(|(h, n)| Ok((sha1(h)?, i64::try_from(*n).map_err(invalid)?)))
            .collect::<Result<Vec<_>, ApiError>>()?;
        let verified = s
            .repo
            .preflight_digest(
                player.id,
                id,
                &target(p.target),
                &p.version_name,
                &sha1(&p.fingerprint)?,
                &files,
            )
            .await?;
        if !matches!(verified, db::Preflight::Upload) {
            return Err(invalid("此次发布已经提交"));
        }
        s.repo
            .resolve(r.modpack_id, Some(r.version_id), Some(r.rev_id))
            .await?;
        Some(crate::modpack::storage::Baseline {
            modpack_id: r.modpack_id,
            version_id: r.version_id,
            rev_id: r.rev_id,
            path: f.path,
        })
    } else {
        None
    };
    s.store
        .finish(upload(id, &player), hash, compress, baseline)
        .await
        .map_err(storage_error)?;
    ok(true)
}

struct Writer(tokio::io::DuplexStream);
impl std::io::Write for Writer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        tokio::runtime::Handle::current().block_on(async {
            tokio::time::timeout(Duration::from_secs(60), self.0.write(data))
                .await
                .map_err(|_| std::io::ErrorKind::TimedOut)?
        })
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) async fn download(
    Extension(s): Extension<Arc<Service>>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((pack, h)): SafePath<(Uuid, String)>,
    Query(q): Query<catalog::Selection>,
) -> ApiResult {
    let hash = sha1(&h)?;
    if q.version_id.is_none() || q.rev_id.is_none() {
        return Err(invalid("下载必须指定目标修订"));
    }
    let selected = q.resolve(&s, player.id, pack).await?;
    let row: Option<(Option<i16>,)> = sqlx::query_as(
        "SELECT b.zip_profile FROM modpack_file_entry e JOIN modpack_blob b ON b.sha1=e.blob_sha1
         WHERE e.manifest_id=$1 AND e.blob_sha1=$2 AND b.trashed_at IS NULL LIMIT 1",
    )
    .bind(selected.file_manifest_id)
    .bind(hash.as_slice())
    .fetch_optional(&s.pool)
    .await?;
    let (profile,) = row.ok_or(db::Error::NotFound)?;
    let slot = s
        .transfers
        .clone()
        .try_acquire_owned()
        .map_err(|_| invalid("下载繁忙，请重试"))?;
    let (reader, writer) = tokio::io::duplex(128 << 10);
    tokio::spawn(async move {
        let _slot = slot;
        if let Err(e) = s.store.read(hash, Writer(writer)).await {
            tracing::error!(?e,%h,"modpack download interrupted");
        }
    });
    let mut res = (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        Body::from_stream(ReaderStream::new(reader)),
    )
        .into_response();
    if profile == Some(1) {
        res.headers_mut()
            .insert("x-rdi-zip-profile", header::HeaderValue::from_static("1"));
    }
    Ok(res)
}

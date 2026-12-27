use super::*;
use crate::store::validate_name;
use crate::{
    config::MAX_MEMBERS_PER_HOST,
    model::{
        AddMemberRequest, HostBriefData, HostData, HostListItem, HostPage, HostPageQuery,
        PresenceState, UpdateHostRequest,
    },
};
use axum::extract::Query;

pub(super) async fn list_my_hosts(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
) -> HttpResponse {
    let records = match state.repo.list(player.id).await {
        Ok(records) => records,
        Err(err) => return database_error(err),
    };
    json(Response::ok(brief_hosts(&state, records).await))
}

pub(super) async fn list_public_hosts(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    query: Result<Query<HostPageQuery>, axum::extract::rejection::QueryRejection>,
) -> HttpResponse {
    host_page(&state, player.id, query, true).await
}

pub(super) async fn list_directory(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    query: Result<Query<HostPageQuery>, axum::extract::rejection::QueryRejection>,
) -> HttpResponse {
    host_page(&state, player.id, query, false).await
}

async fn host_page(
    state: &AppState,
    player: Uuid,
    query: Result<Query<HostPageQuery>, axum::extract::rejection::QueryRejection>,
    public_only: bool,
) -> HttpResponse {
    let Ok(Query(query)) = query else {
        return error("房间分页参数无效");
    };
    let limit = query.limit.unwrap_or(20);
    if !(1..=50).contains(&limit) {
        return error("每页房间数量需为1到50");
    }
    let mut records = match state
        .repo
        .list_directory(player, query.before, limit + 1, public_only)
        .await
    {
        Ok(records) => records,
        Err(err) => return database_error(err),
    };
    let next_before = if records.len() > limit as usize {
        records.pop();
        records.last().map(|(record, _, _)| record.id)
    } else {
        None
    };
    json(Response::ok(HostPage {
        items: brief_hosts(state, records).await,
        next_before,
    }))
}

async fn brief_hosts(state: &AppState, records: Vec<crate::db::HostListRow>) -> Vec<HostListItem> {
    let mut hosts = Vec::with_capacity(records.len());
    for (record, role, member_count) in records {
        let Some(role) = role else {
            hosts.push(HostListItem::Locked {
                id: record.id,
                name: record.name,
                is_public: false,
                role: "LOCKED",
            });
            continue;
        };
        let (presence, _) = state.presence.state_for(record.id).await;
        hosts.push(HostListItem::Accessible(HostBriefData {
            id: record.id,
            name: record.name,
            is_public: record.is_public,
            state: presence,
            creator_id: record.creator_id,
            role,
            modpack_id: record.modpack_id,
            pack_ver: record.pack_ver,
            modpack_source: if record.modpack_version_id.is_some() {
                rdi_modpack::Source::V2
            } else {
                rdi_modpack::Source::V1
            },
            modpack_version_id: record.modpack_version_id,
            modpack_rev_id: record.modpack_rev_id,
            member_count,
        }));
    }
    hosts
}

pub(super) async fn delete_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    let _gate = state.host_gate(id).await;
    match require_role(&state, id, player.id).await {
        Ok(HostRole::Owner) => {}
        Ok(_) => return error("只有房主或系统管理员才能删除房间"),
        Err(response) => return response,
    }
    let _upload = match idle_host(&state, id, "删除").await {
        Ok(upload) => upload,
        Err(response) => return response,
    };
    match state.repo.delete(id).await {
        Ok(true) => {}
        Ok(false) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    }
    state.worlds.forget(id);
    state.takeovers.forget(id);
    state
        .host_upload_slots
        .lock()
        .expect("host upload slot registry poisoned")
        .remove(&id);
    json(Response::<()>::empty())
}

/// Hold the upload permit through the change, while the caller holds host_gate.
async fn idle_host(
    state: &AppState,
    id: Uuid,
    action: &str,
) -> Result<tokio::sync::OwnedSemaphorePermit, HttpResponse> {
    const BUSY: &str = "房间正忙，请稍后再试";
    match state.presence.state_for(id).await.0 {
        PresenceState::Offline => {}
        PresenceState::Online | PresenceState::Leaving => {
            return Err(error(format!("房间还在运行，房主退出后才能{action}")));
        }
        PresenceState::Unavailable => return Err(error("暂时无法确认房间状态，请稍后再试")),
    }
    if state.registration_pending(id) || state.takeovers.state(id, Instant::now()).is_some() {
        return Err(error("房间正在被接管，请稍后再试"));
    }
    let upload = state
        .host_upload_slot(id)
        .try_acquire_owned()
        .map_err(|_| error(BUSY))?;
    if state.worlds.with(id, |v| v.busy()).unwrap_or_default() {
        return Err(error(BUSY));
    }
    Ok(upload)
}

pub(super) async fn get_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    // Serialize the presence snapshot and offline recovery with takeover and registration.
    let _gate = state.host_gate(id).await;
    let role = match require_access(&state, id, player.id).await {
        Ok(role) => role,
        Err(response) => return response,
    };
    let (mut presence, game_port) = state.presence.state_for(id).await;
    if matches!(presence, crate::model::PresenceState::Offline) && state.registration_pending(id) {
        presence = crate::model::PresenceState::Leaving;
    }
    if matches!(presence, crate::model::PresenceState::Offline)
        || (matches!(presence, crate::model::PresenceState::Online)
            && state.worlds.latest(id).is_none())
    {
        let slot = state.host_upload_slot(id);
        if let Ok(upload) = slot.try_acquire_owned() {
            if let Err(err) = state.reconcile_checkpoint(id, upload).await {
                tracing::warn!(host = %id, %err, "cannot reconcile world checkpoint");
                presence = crate::model::PresenceState::Unavailable;
            }
        } else {
            presence = crate::model::PresenceState::Unavailable;
        }
    }
    let (host, fingerprint) = match state.repo.get(id).await {
        Ok(Some(host)) => match state.repo.mods(id).await {
            Ok(mods) => (host, mods.map(|value| value.fingerprint.registries.overall)),
            Err(err) => return database_error(err),
        },
        Ok(None) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    };
    json(Response::ok(HostData {
        id: host.id,
        name: host.name,
        is_public: host.is_public,
        state: presence,
        game_port,
        creator_id: host.creator_id,
        last_host_id: host.last_host_id,
        role,
        modpack_id: host.modpack_id,
        pack_ver: host.pack_ver,
        modpack_source: if host.modpack_version_id.is_some() {
            rdi_modpack::Source::V2
        } else {
            rdi_modpack::Source::V1
        },
        modpack_version_id: host.modpack_version_id,
        modpack_rev_id: host.modpack_rev_id,
        checkpoint_sequence: host.checkpoint_sequence,
        checkpoint_cycle_id: host.checkpoint_cycle_id,
        checkpoint_manifest_sha1: host.manifest_sha1,
        mod_fingerprint: fingerprint,
        takeover: state.takeovers.state(id, Instant::now()),
    }))
}

pub(super) async fn get_host_mods(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    let _gate = state.host_gate(id).await;
    if let Err(response) = require_access(&state, id, player.id).await {
        return response;
    }
    match state.repo.mods(id).await {
        Ok(Some(mods)) => json(Response::ok(mods)),
        Ok(None) => json(Response::<()>::empty()),
        Err(err) => database_error(err),
    }
}

pub(super) async fn update_host(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
    SafeJson(request): SafeJson<UpdateHostRequest>,
) -> HttpResponse {
    let _gate = state.host_gate(id).await;
    match require_role(&state, id, player.id).await {
        Ok(HostRole::Owner) => {}
        Ok(_) => return error("只有房主或系统管理员才能修改房间设置"),
        Err(response) => return response,
    }
    let name = request.name.as_deref().map(str::trim);
    if name.is_none() && request.is_public.is_none() {
        return error("请指定房间名称或公开状态");
    }
    if let Some(name) = name
        && let Err(err) = validate_name(name)
    {
        return error(err.to_string());
    }
    let _upload = if request.is_public.is_some() {
        match idle_host(&state, id, "修改公开状态").await {
            Ok(upload) => Some(upload),
            Err(response) => return response,
        }
    } else {
        None
    };
    match state.repo.update_host(id, name, request.is_public).await {
        Ok((name, is_public)) => {
            if request.is_public.is_some() {
                state.takeovers.forget(id);
            }
            json(Response::ok(
                serde_json::json!({"id": id, "name": name, "isPublic": is_public}),
            ))
        }
        Err(err) => database_error(err),
    }
}

pub(super) async fn list_members(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
) -> HttpResponse {
    if let Err(response) = require_role(&state, id, player.id).await {
        return response;
    }
    match state.repo.members(id).await {
        Ok(members) => json(Response::ok(members)),
        Err(err) => database_error(err),
    }
}

pub(super) async fn add_member(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath(id): SafePath<Uuid>,
    SafeJson(request): SafeJson<AddMemberRequest>,
) -> HttpResponse {
    let _gate = state.host_gate(id).await;
    match require_role(&state, id, player.id).await {
        Ok(HostRole::Owner) => {}
        Ok(_) => return error("只有房主或系统管理员才能邀请好友"),
        Err(response) => return response,
    }
    match state
        .repo
        .add_member(id, request.qq.trim(), MAX_MEMBERS_PER_HOST)
        .await
    {
        Ok(member) => json(Response::ok(member)),
        Err(err) => business_error(err),
    }
}

pub(super) async fn remove_member(
    State(state): State<AppState>,
    Extension(player): Extension<TicketPlayer>,
    SafePath((host, account)): SafePath<(Uuid, Uuid)>,
) -> HttpResponse {
    let _gate = state.host_gate(host).await;
    match require_role(&state, host, player.id).await {
        Ok(HostRole::Owner) if player.id != account => {}
        Ok(HostRole::Member) if player.id == account => {}
        Ok(_) => return error("无法移除该成员"),
        Err(response) => return response,
    }
    let record = match state.repo.get(host).await {
        Ok(Some(record)) => record,
        Ok(None) => return error(NO_HOST_ACCESS),
        Err(err) => return database_error(err),
    };
    let (presence, _) = state.presence.state_for(host).await;
    if matches!(presence, PresenceState::Unavailable) {
        return error("暂时无法确认房间状态，请稍后再试");
    }
    if record.last_host_id == account
        && (!matches!(presence, PresenceState::Offline) || state.registration_pending(host))
    {
        return error("该玩家正在托管房间，请等对方保存退出后再移除");
    }
    match state.repo.remove_member(host, account).await {
        Ok(true) => json(Response::<()>::empty()),
        Ok(false) => error("无法移除该成员"),
        Err(err) => database_error(err),
    }
}

pub(super) async fn session_member(
    State(state): State<AppState>,
    SafePath((host, account)): SafePath<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> HttpResponse {
    let _gate = state.host_gate(host).await;
    if let Err(response) = checkpoint_session(&state, host, &headers).await {
        return response;
    }
    match state.repo.access_role(host, account).await {
        Ok(role) => json(Response::ok(role.is_some())),
        Err(err) => database_error(err),
    }
}

/// The host announces a graceful shutdown before its final checkpoint, so guests it is about to
/// disconnect keep waiting instead of seeing the room online and giving up on taking it over.
pub(super) async fn announce_leaving(
    State(state): State<AppState>,
    Path(host_id): Path<String>,
    headers: HeaderMap,
) -> HttpResponse {
    let id = match Uuid::parse_str(&host_id) {
        Ok(id) => id,
        Err(_) => return error("invalid host id"),
    };
    let session = match header_session(&headers) {
        Ok(session) => session,
        Err(response) => return response,
    };
    if state.presence.leaving(id, session).await {
        if let Err(r) = state.limits.check(limits::Key::Control(session)) {
            return r;
        }
        json(Response::<()>::empty())
    } else {
        error("host session is unavailable")
    }
}

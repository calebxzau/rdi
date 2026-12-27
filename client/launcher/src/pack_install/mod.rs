//! J4c: install a room modpack from the RDI server, as Kotlin `ModpackService.startInstallTask2`
//! does, minus the node refresh (D6). The public surface has no UI types, so a launcher MCP tool
//! can call `start` and `state` the same way the Slint screens do.
pub mod archive;
mod delta;
mod diff;
pub(crate) mod dm_cache;
pub mod extras;
pub mod manifest;
pub mod mods;
pub mod policy;
pub(crate) mod preview;
mod repair;
mod sources;
pub(crate) use sources::linked;

pub(crate) const REPLACEMENT_ENABLED: bool = cfg!(test);
// Controls new same-version repairs. Existing repair transactions can always resume.
pub(crate) const REPAIR_ENABLED: bool = true;
pub(crate) const AUTO_ENTER_ENABLED: bool = false;

impl Update {
    pub(crate) fn check_release(&self) -> Result<()> {
        ensure!(!self.remove_old_version || REPLACEMENT_ENABLED, "暂不支持回收旧版，请保留旧版");
        ensure!(!self.repair || REPAIR_ENABLED, "整合包修复暂未开放，现有文件已保留");
        Ok(())
    }
}
pub(crate) mod tx;
use manifest::{FileEntry, InstallSnapshot, InstalledManifest, PlatformFile};

use crate::{
    api::server::ServerApi,
    catalog::{Catalog, FileRef, Platform},
    content_store::{self, Request},
    digests::Algorithm,
    download::{Progress, cancellable},
    packs::human_file_size,
    tasks::{self, Context},
};
use anyhow::{Context as _, Result, ensure};
use reqwest::header::HeaderMap;
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// Remote installs may reuse archives, blobs or verified sibling files.
pub const STEPS: [&str; 7] = [
    "检查整合包文件",
    "准备安装目录",
    "安装客户端文件",
    "写入菜单",
    "补充模组",
    "补充资源包和光影包",
    "补充配置",
];
const FANCYMENU_OPTIONS: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/overrides/fancymenu-options.txt"));
static COMMIT: Mutex<()> = Mutex::new(());

#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub from_version: Option<String>,
    pub migrate_user_data: bool,
    pub copy_saves: bool,
    pub remove_old_version: bool,
    pub repair: bool,
}

pub struct InstallRequest {
    pub update: Update,
    pub modpack_id: String,
    pub version: String,
    pub include_extras: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Missing,
    /// The run id of the install task.
    Installing(String),
    Installed,
}

#[derive(Clone)]
pub struct Deps {
    pub server: ServerApi,
    pub tasks: tasks::Manager,
    pub store: content_store::Store,
    pub catalog: Arc<Catalog>,
    pub runtime: tokio::runtime::Handle,
    pub versions: PathBuf,
    pub prefer_mirror: bool,
    pub sessions: crate::play::Sessions,
}

/// `ModpackService.modpackInstallTaskKey`.
pub fn task_key(modpack_id: &str, version: &str) -> String {
    format!("modpack-install:{}:{version}", modpack_id.to_ascii_lowercase())
}
/// `ModpackService.getVersionDir` name.
pub fn version_id(modpack_id: &str, version: &str) -> String {
    format!("{}_{version}", modpack_id.to_ascii_lowercase())
}
pub(crate) fn check_ids(modpack_id: &str, version: &str) -> Result<()> {
    ensure!(
        modpack_id.len() == 24 && modpack_id.bytes().all(|b| b.is_ascii_hexdigit()),
        "整合包编号无效"
    );
    ensure!(
        !version.trim().is_empty() && version != "." && version != ".." && !version.contains(['/', '\\', ':', '\0']),
        "整合包版本名称无效"
    );
    manifest::check_paths(std::iter::once(version))?;
    Ok(())
}

// The planned launcher MCP tool calls this; the screens use `state_in` without full deps.
#[allow(dead_code)]
pub fn state(deps: &Deps, modpack_id: &str, version: &str) -> State {
    state_in(&deps.tasks, &deps.versions, modpack_id, version)
}
/// `state` from only the task list and the versions folder, for screens without full deps.
pub fn state_in(tasks: &tasks::Manager, versions: &Path, modpack_id: &str, version: &str) -> State {
    if let Some(id) = tasks.active(&task_key(modpack_id, version)) {
        return State::Installing(id);
    }
    // Kotlin treats a version as installed when `<version dir>/mods` is a directory.
    let path = versions.join(version_id(modpack_id, version));
    if crate::local_packs::installed_version(&path) {
        State::Installed
    } else {
        State::Missing
    }
}

pub fn trash_installed(tasks: &tasks::Manager, sessions: &crate::play::Sessions, directory: &Path, version_id: &str) -> Result<()> {
    let _removal = sessions.reserve_pack_removal(version_id)?;
    let _commit = COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((pack, version)) = crate::local_packs::remote_name(version_id) {
        ensure!(
            tasks.active(&task_key(&pack, &version)).is_none(),
            "整合包正在安装，安装结束后才能删除"
        );
    }
    crate::local_packs::trash_pack(directory, version_id)
}

#[derive(Deserialize)]
struct Brief {
    id: String,
    #[serde(default)]
    name: String,
}

struct Plan {
    update: Update,
    snapshot: Option<InstallSnapshot>,
    include_extras: bool,
    modpack_id: String,
    version: String,
    mc_version: String,
    mods: Vec<mods::Mod>,
    extras: Vec<extras::Content>,
    /// The upload archive on this computer instead of the client pack of master.
    local: Option<LocalSource>,
    /// Whether the task shows `STEPS` as rows; the upload runs the install inside its own step.
    rows: bool,
}

struct LocalSource {
    archive: PathBuf,
    /// `Mod.fileName` to the jar's name in the pack (`embeddedModOriginalFileNames`).
    embedded_names: BTreeMap<String, String>,
}

/// Reproduce legacy unregistered installations for migration tests.
#[cfg(test)]
pub struct LocalInstall {
    pub modpack_id: String,
    pub version: String,
    /// `McVersion` name, `V201` or `V211`.
    pub mc_version: String,
    pub fabric: bool,
    /// The upload's processed mods; the client-installable ones are installed.
    pub mods: Vec<mods::Mod>,
    pub extras: Vec<extras::Content>,
    pub archive: PathBuf,
    pub embedded_names: BTreeMap<String, String>,
}

/// `installBuiltClientZipTask2` inside a running task: the steps after the download, with the
/// archive extracted in layers and embedded mods under their names in the pack.
#[cfg(test)]
pub fn install_local(deps: &Deps, ctx: &Context, request: LocalInstall) -> Result<()> {
    let modpack_id = request.modpack_id.to_ascii_lowercase();
    check_ids(&modpack_id, &request.version)?;
    let plan = Plan {
        update: Update::default(),
        snapshot: None,
        include_extras: true,
        modpack_id,
        version: request.version,
        mc_version: request.mc_version,
        mods: mods::client_installable(&request.mods, request.fabric),
        extras: request.extras,
        local: Some(LocalSource {
            archive: request.archive,
            embedded_names: request.embedded_names,
        }),
        rows: false,
    };
    install(deps, &plan, ctx)
}

/// `targetRelativePath` of the local install: a mod whose file name has no slug alias keeps the
/// name it had in the pack.
fn local_mod_name(m: &mods::Mod, embedded: &BTreeMap<String, String>) -> String {
    let name = m.file_name();
    if name != m.legacy_file_name() {
        return name;
    }
    embedded
        .get(&name)
        .map(|original| {
            original
                .rsplit('/')
                .next()
                .unwrap_or(original)
                .rsplit('\\')
                .next()
                .unwrap_or(original)
                .to_owned()
        })
        .filter(|original| !original.trim().is_empty())
        .unwrap_or(name)
}

pub(crate) fn snapshot(deps: &Deps, id: &str, version: &str) -> Result<InstallSnapshot> {
    let snap: InstallSnapshot = deps.runtime.block_on(
        deps.server
            .get(&format!("/modpack/{id}/version/{}/install-snapshot", encode_segment(version))),
    )?;
    ensure!(snap.status == "OK", "该版本尚未构建完成，暂不能安装");
    snap.validate(id, version)?;
    Ok(snap)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetiredVersion {
    modpack_id: String,
    version: String,
    snapshot: Option<InstallSnapshot>,
    #[serde(default)]
    fallback_mods: Vec<mods::Mod>,
}

async fn retired(deps: &Deps, id: &str, version: &str) -> Result<RetiredVersion> {
    let path = format!("/modpack/{id}/version/{}/retired", encode_segment(version));
    let record: RetiredVersion = deps.server.get(&path).await?;
    ensure!(record.modpack_id == id && record.version == version, "历史版本信息不匹配");
    Ok(record)
}

pub(crate) async fn retired_solo_mods(deps: &Deps, id: &str, version: &str) -> Result<Vec<mods::Mod>> {
    let record = retired(deps, id, version).await?;
    let root = deps.versions.join(version_id(id, version));
    let (pack, name) = (id.to_owned(), version.to_owned());
    let local = tokio::task::spawn_blocking(move || diff::exact(&root, &pack, &name)).await??;
    if let Some(base) = local.filter(|b| !b.launch_mods.is_empty()) {
        return Ok(base.launch_mods);
    }
    if let Some(snap) = record.snapshot {
        snap.validate(id, version)?;
        return Ok(snap.mods);
    }
    ensure!(!record.fallback_mods.is_empty(), "旧版启动记录缺失，请安装新版");
    Ok(record.fallback_mods)
}

fn migration_snapshot(deps: &Deps, id: &str, version: &str) -> Result<InstallSnapshot> {
    snapshot(deps, id, version).or_else(|_| {
        let snap = deps.runtime.block_on(retired(deps, id, version))?.snapshot.context("缺少旧版文件清单")?;
        ensure!(snap.status == "OK", "历史版本未构建完成");
        snap.validate(id, version)?;
        Ok(snap)
    })
}

fn remote_plan(snap: InstallSnapshot, include_extras: bool) -> Result<Plan> {
    let mut mods = mods::client_installable(&snap.mods, snap.modloader.eq_ignore_ascii_case("fabric"));
    let mut seen = BTreeMap::new();
    let archived: BTreeMap<_, _> = snap.manifest.files.iter().map(|f| (f.path.as_str(), &f.sha1)).collect();
    for m in &mods {
        let name = m.file_name();
        ensure!(!name.contains(['/', '\\']), "Mod文件名无效");
        let digest = m.digest()?;
        if let Some(hash) = archived.get(format!("mods/{name}").as_str()) {
            ensure!(
                digest.algorithm != Algorithm::Sha1 || &digest.value == *hash,
                "官方Mod与包内文件冲突"
            );
            continue;
        }
        if let Some(old) = seen.insert(name, digest.clone()) {
            ensure!(old == digest, "官方Mod文件冲突");
        }
    }
    mods.retain(|m| seen.remove(&m.file_name()).is_some());
    let extras = if include_extras {
        extras::merge(&snap.client_extras)?
    } else {
        vec![]
    };
    let archive: HashSet<_> = snap.manifest.files.iter().map(|f| f.path.as_str()).collect();
    let mut paths: Vec<_> = archive.iter().map(|s| s.to_string()).collect();
    for path in ["options.txt", "config/fancymenu/options.txt"] {
        if !archive.contains(path) {
            paths.push(path.to_owned());
        }
    }
    for m in &mods {
        paths.push(format!("mods/{}", m.file_name()));
    }
    for extra in &extras {
        let path = extra.target()?;
        if !archive.contains(path.as_str()) {
            paths.push(path);
        }
    }
    manifest::check_paths(paths.iter().map(String::as_str))?;
    Ok(Plan {
        update: Update::default(),
        modpack_id: snap.modpack_id.clone(),
        version: snap.version.clone(),
        mc_version: snap.mc_ver.clone(),
        mods,
        extras,
        local: None,
        rows: true,
        snapshot: Some(snap),
        include_extras,
    })
}

/// Starts the install, or returns the id of the one already running. Blocks on two server
/// requests, so call it off the UI thread.
pub fn start(deps: &Deps, request: InstallRequest) -> Result<String> {
    let modpack_id = request.modpack_id.to_ascii_lowercase();
    check_ids(&modpack_id, &request.version)?;
    request.update.check_release()?;
    request.update.validate(&modpack_id, &request.version)?;
    let key = task_key(&modpack_id, &request.version);
    let intent = (request.update.clone(), request.include_extras);
    if let Some(id) = deps.tasks.active_install(&key, &intent)? {
        return Ok(id);
    }
    let briefs: Vec<Brief> = deps.runtime.block_on(deps.server.post("/modpack/infos", &json!([modpack_id])))?;
    let brief = briefs
        .into_iter()
        .find(|b| b.id.eq_ignore_ascii_case(&modpack_id))
        .context("这个整合包在服务器不存在")?;
    let snap = snapshot(deps, &modpack_id, &request.version)?;
    let mut plan = remote_plan(snap, request.include_extras)?;
    plan.update = request.update;

    let worker = deps.clone();
    deps.tasks.submit_checked(
        &deps.runtime,
        format!(
            "{}整合包 {}",
            if plan.update.repair {
                "修复"
            } else if plan.update.migrate_user_data {
                "更新"
            } else {
                "安装"
            },
            brief.name
        ),
        key,
        &STEPS,
        Some(intent),
        move |context| install(&worker, &plan, &context),
    )
}

struct Headers<'a>(&'a Deps);
impl mods::SourceHeaders for Headers<'_> {
    fn rdi_mod_url(&self, file_name: &str) -> String {
        self.0.server.file_url(&format!("/mod/download/{}", encode_segment(file_name)))
    }
    fn server(&self) -> Option<crate::api::server::ServerApi> {
        Some(self.0.server.clone())
    }
    fn rdi_headers(&self, _: &str) -> Result<HeaderMap> {
        Ok(Default::default())
    }
    fn curse_forge_headers(&self, url: &str) -> Result<HeaderMap> {
        self.0.catalog.download_headers_for(url)
    }
}

/// Percent-encodes one URL path segment, as Ktor `encodeURLPathPart` does for file names.
pub(crate) fn encode_segment(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Removes a tree without following symbolic links or junctions.
fn remove_tree(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(m) if sources::linked(&m) => {
            // A directory link on Windows needs remove_dir; neither call touches the referent.
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))?;
            Ok(())
        }
        Ok(m) if m.is_dir() => {
            for entry in std::fs::read_dir(path)? {
                remove_tree(&entry?.path())?;
            }
            std::fs::remove_dir(path)?;
            Ok(())
        }
        Ok(_) => Ok(std::fs::remove_file(path)?),
    }
}

/// Only discard stale staging. A .replaced folder may be the only copy of a player’s saves.
fn remove_leftovers(versions: &Path, version_id: &str, run: &str) {
    // A pending transaction can still own an older staging directory.
    let Ok(logs) = diff::safe(versions, tx::LOGS) else { return };
    match std::fs::read_dir(logs) {
        Ok(mut entries) => {
            if entries.any(|e| !e.is_ok_and(|e| e.file_name() == "resolved")) {
                return;
            }
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return,
        _ => (),
    }
    let Ok(entries) = std::fs::read_dir(versions) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(rest) = name.strip_prefix(&format!(".installing-{version_id}-"))
            && uuid::Uuid::parse_str(rest).is_ok()
            && rest < run
            && let Err(error) = remove_tree(&entry.path())
        {
            tracing::error!(error=%format!("{error:#}"),dir=%name,"清理旧安装临时目录失败");
        }
    }
}

pub(crate) fn bytes_message(p: &Progress) -> (String, Option<f32>) {
    let mut message = format!("下载中 {}", human_file_size(p.bytes));
    if let Some(total) = p.total.filter(|t| *t > 0) {
        message.push_str(&format!("/{}", human_file_size(total)));
    }
    if p.speed > 0. {
        message.push_str(&format!(" · {}/s", human_file_size(p.speed as u64)));
    }
    (
        message,
        p.total.filter(|t| *t > 0).map(|t| (p.bytes as f32 / t as f32).clamp(0., 1.)),
    )
}

/// Kotlin `mergeMinecraftOptions`.
pub fn merge_options(original: &str, overrides: &[(&str, &str)]) -> String {
    if original.trim().is_empty() {
        return overrides.iter().map(|(k, v)| format!("{k}:{v}")).collect::<Vec<_>>().join("\n");
    }
    let separator = if original.contains("\r\n") { "\r\n" } else { "\n" };
    let mut updated = HashSet::new();
    let normalized = original.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<String> = normalized
        .split('\n')
        .map(|line| match line.find(':') {
            Some(i) if i > 0 => match overrides.iter().find(|(k, _)| *k == &line[..i]) {
                Some((k, v)) => {
                    updated.insert(*k);
                    format!("{k}:{v}")
                }
                None => line.to_owned(),
            },
            _ => line.to_owned(),
        })
        .collect();
    for (k, v) in overrides {
        if !updated.contains(k) {
            lines.push(format!("{k}:{v}"));
        }
    }
    lines.join(separator)
}
/// `writeMinecraftOptions` overrides by Minecraft version.
pub fn option_overrides(mc_version: &str) -> Vec<(&'static str, &'static str)> {
    let mut out = if mc_version == "V071" {
        vec![("lang", "zh_CN")]
    } else {
        vec![("darkMojangStudiosBackground", "true"), ("lang", "zh_cn")]
    };
    out.push(("forceUnicodeFont", "true"));
    out
}

pub(crate) fn has_baseline(deps: &Deps, id: &str, version: &str) -> Result<bool> {
    check_ids(id, version)?;
    let root = diff::safe(&deps.versions, &version_id(id, version))?;
    Ok(crate::local_packs::installed_version(&root) && diff::exact(&root, id, version)?.is_some())
}

/// Upload and plaza installs share the installer, but only a plaza install may follow a newer snapshot.
pub(crate) fn install_published(deps: &Deps, ctx: &Context, snap: InstallSnapshot) -> Result<bool> {
    let (id, version) = (&snap.modpack_id, &snap.version);
    check_ids(id, version)?;
    let target = version_id(id, version);
    let _lease = deps.sessions.reserve_pack_mutation(&[&target], crate::play::MutationKind::Install)?;
    let root = diff::safe(&deps.versions, &target)?;
    let repair = root.try_exists()?;
    let update = Update { repair, ..Default::default() };
    update.check_release()?;
    let include_extras = if repair {
        ensure!(crate::local_packs::installed_version(&root), "本地版本不完整或已停用，请备份并移走目录后重新安装");
        diff::exact(&root, id, version)?.context("缺少可信的安装记录，已保留原目录，请备份并移走后重新安装")?.include_extras
    } else {
        true
    };
    let mut plan = remote_plan(snap, include_extras)?;
    plan.rows = false;
    plan.update = update;
    install_locked(deps, &plan, ctx, &target, true)?;
    Ok(repair)
}

fn install(deps: &Deps, plan: &Plan, ctx: &Context) -> Result<()> {
    let version_id = version_id(&plan.modpack_id, &plan.version);
    use crate::play::MutationKind;
    plan.update.check_release()?;
    let old_id = plan.update.from_version.as_ref().map(|v| self::version_id(&plan.modpack_id, v));
    let mut ids = vec![version_id.as_str()];
    if let Some(old) = &old_id {
        ids.push(old);
    }
    let kind = if plan.update.repair {
        MutationKind::Repair
    } else if old_id.is_some() {
        MutationKind::Upgrade
    } else {
        MutationKind::Install
    };
    let _lease = deps.sessions.reserve_pack_mutation(&ids, kind)?;
    install_locked(deps, plan, ctx, &version_id, false)
}

fn install_locked(deps: &Deps, plan: &Plan, ctx: &Context, version_id: &str, pinned: bool) -> Result<()> {
    std::fs::create_dir_all(&deps.versions)?;
    diff::safe(&deps.versions, "")?;
    if !plan.update.repair {
        require_absent(&deps.versions.join(&version_id))?;
    }

    let mut revised = None;
    for attempt in 0..2 {
        let plan = revised.as_ref().unwrap_or(plan);
        let run = uuid::Uuid::now_v7().to_string();
        remove_leftovers(&deps.versions, &version_id, &run);
        let (staging, prefix) = if plan.update.repair {
            let stage = repair::stage(&deps.versions, &version_id, &run)?;
            ensure!(deps.versions.join(&version_id).join("mods").is_dir(), "请先安装整合包");
            std::fs::create_dir_all(stage.parent().unwrap())?;
            (stage, "repair")
        } else {
            (deps.versions.join(format!(".installing-{version_id}-{run}")), "tx")
        };
        let result = install_into(deps, plan, ctx, &version_id, &staging, &run);
        // A durable journal takes ownership of all remaining files, even on failure.
        let log = deps.versions.join(format!(".rdi-tx/{prefix}-{run}.json"));
        let unowned = matches!(std::fs::symlink_metadata(log),Err(e) if e.kind()==std::io::ErrorKind::NotFound);
        if unowned && plan.update.repair {
            let copy = diff::safe(&deps.versions, &format!("{version_id}/.rdi/repair-copy-{run}"))?;
            remove_tree(&copy)?;
        }
        if unowned && let Err(error) = remove_tree(&staging) {
            tracing::error!(error=%format!("{error:#}"),"清理安装临时目录失败");
            if result.is_ok() {
                return Err(error);
            }
        }
        match result? {
            None => return Ok(()),
            Some(_) if pinned => anyhow::bail!("广场版本已变化，已停止自动同步。请从广场确认修复到当前版本"),
            Some(latest) if attempt == 0 => {
                ctx.progress("版本内容已变化，正在重新准备", None);
                let mut next = remote_plan(latest, plan.include_extras)?;
                next.update = plan.update.clone();
                revised = Some(next);
            }
            _ => anyhow::bail!("版本内容再次变化，请重新安装"),
        }
    }
    unreachable!()
}

/// Starts a visible step; cancellation is checked at every step boundary.
fn begin(ctx: &Context, plan: &Plan, version_id: &str, index: usize) -> Result<()> {
    if plan.rows {
        ctx.step(index);
    }
    #[cfg(test)]
    if tests::cancel_at(version_id) == Some(index) {
        ctx.cancel.cancel();
    }
    #[cfg(not(test))]
    let _ = version_id;
    ctx.cancel.check()
}

fn install_into(deps: &Deps, plan: &Plan, ctx: &Context, version_id: &str, staging: &Path, run: &str) -> Result<Option<InstallSnapshot>> {
    let cancel = &ctx.cancel;
    let headers = Headers(deps);

    begin(ctx, plan, version_id, 0)?;
    ctx.progress("正在检查整合包文件", None);
    let mut decisions = diff::decide_content(deps, plan, cancel)?;
    begin(ctx, plan, version_id, 1)?;
    ctx.progress("创建安装目录", None);
    std::fs::create_dir(staging)?;
    ctx.progress("目录已就绪", Some(1.));

    begin(ctx, plan, version_id, 2)?;
    ctx.progress("正在准备客户端文件", Some(0.));
    let extracting = |done: usize, total: usize, current: &str| {
        let name = current.rsplit('/').next().unwrap_or(current);
        ctx.progress(format!("解压中 {name}({done}/{total})"), Some(done as f32 / total as f32));
    };
    if let Some(local) = &plan.local {
        archive::extract_layered(&local.archive, staging, cancel, &extracting)?;
    } else {
        sources::materialize(
            deps,
            ctx,
            &plan.snapshot.as_ref().context("缺少安装快照")?.manifest,
            staging,
            &decisions,
        )?;
    }
    if let Some(snapshot) = &plan.snapshot {
        for entry in mods::client_installable(&snapshot.mods, snapshot.modloader.eq_ignore_ascii_case("fabric")) {
            let path = format!("mods/{}", entry.file_name());
            if snapshot.manifest.files.iter().any(|f| f.path == path) {
                let staged = diff::safe(staging, &path)?;
                let file = if staged.is_file() {
                    staged
                } else {
                    diff::safe(decisions.old.as_ref().context("缺少官方Mod")?, &path)?
                };
                ensure!(diff::matches(&file, &entry.digest()?, cancel)?, "官方Mod与包内文件冲突 {path}");
            }
        }
    }
    ctx.progress("客户端文件已就绪", Some(1.));

    begin(ctx, plan, version_id, 3)?;
    let menu = crate::import::installer::checked_target(staging, Path::new("config/fancymenu/options.txt"))?;
    std::fs::create_dir_all(menu.parent().unwrap())?;
    std::fs::write(&menu, FANCYMENU_OPTIONS)?;
    ctx.progress("写入完成", Some(1.));

    begin(ctx, plan, version_id, 4)?;
    let mods_dir = crate::import::installer::checked_target(staging, Path::new("mods"))?;
    std::fs::create_dir_all(&mods_dir)?;
    let mut checked_mods = Vec::new();
    let mut requests = if plan.local.is_some() {
        mod_requests(deps, plan, &headers)?
    } else {
        let mut missing = Vec::new();
        for m in &plan.mods {
            let path = format!("mods/{}", m.file_name());
            if decisions.unchanged.contains(&path) || reuse_platform(&decisions, &path, &m.digest()?, staging, cancel)? {
                checked_mods.push(mods::request(m, vec![])?);
            } else {
                missing.push(m.clone());
            }
        }
        requests_for(deps, &missing, &headers)?
    };
    if !requests.is_empty() {
        let batch = tasks::mods::Batch::new(requests.len());
        let work = deps.store.materialize_batch(&requests, &mods_dir, cancel, content_store::Reporter::Batch(&batch));
        deps.runtime.block_on(cancellable(cancel, batch.watch(ctx, work)))?;
    }
    ctx.progress("完成", Some(1.));

    begin(ctx, plan, version_id, 5)?;
    let extras = extras::merge(&plan.extras)?;
    let mut missing = vec![];
    let mut skipped = vec![];
    let mut checked_extras = vec![];
    requests.extend(checked_mods);
    for extra in &extras {
        let relative = extras::normalize_path(&extra.path.clone().unwrap_or_default())?;
        if decisions.preserved.contains(&relative) {
            if plan
                .snapshot
                .as_ref()
                .is_some_and(|s| s.manifest.files.iter().any(|f| f.path == relative))
            {
                skipped.push(relative);
            }
            continue;
        }
        if decisions.unchanged.contains(&relative) {
            if plan
                .snapshot
                .as_ref()
                .is_some_and(|s| s.manifest.files.iter().any(|f| f.path == relative))
            {
                skipped.push(relative);
            } else {
                checked_extras.push(extras::request(extra, deps.prefer_mirror, &headers, None)?);
            }
            continue;
        }
        let target = crate::import::installer::checked_target(staging, Path::new(&relative))?;
        match std::fs::symlink_metadata(&target) {
            Ok(m) => {
                ensure!(
                    m.is_file() && !m.file_type().is_symlink(),
                    "客户端额外内容目标不是安全的普通文件: {relative}"
                );
                skipped.push(relative);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if reuse_platform(&decisions, &relative, &extras::fallback_mod(extra).digest()?, staging, cancel)? {
                    checked_extras.push(extras::request(extra, deps.prefer_mirror, &headers, None)?);
                } else {
                    missing.push(extra.clone());
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let mut extra_requests = extra_requests(deps, &missing, &headers)?;
    if !extra_requests.is_empty() {
        deps.runtime.block_on(cancellable(
            cancel,
            deps.store.materialize(&extra_requests, staging, cancel, &|p| {
                let (message, fraction) = bytes_message(&p);
                ctx.progress(message, fraction);
            }),
        ))?;
    }
    ctx.progress("完成", Some(1.));

    begin(ctx, plan, version_id, 6)?;
    extra_requests.extend(checked_extras);
    decisions.copy(staging, cancel)?;
    let options = crate::import::installer::checked_target(staging, Path::new("options.txt"))?;
    let original = match std::fs::read_to_string(&options) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    std::fs::write(&options, merge_options(&original, &option_overrides(&plan.mc_version)))?;
    cancel.check()?;
    ctx.progress("正在保存", None);
    if let Some(snap) = &plan.snapshot {
        let baseline = write_baseline(plan, snap, staging, &requests, &extra_requests, skipped, cancel)?;
        let latest = snapshot(deps, &plan.modpack_id, &plan.version)?;
        if latest.install_revision != snap.install_revision || latest.mc_ver != snap.mc_ver || latest.modloader != snap.modloader
            || latest.publication_id != snap.publication_id {
            return Ok(Some(latest));
        }
        if plan.update.repair {
            repair::commit(deps, plan, &decisions, run, ctx, baseline)?;
            ctx.progress("写入完成", Some(1.));
            return Ok(None);
        }
        diff::register(&deps.versions, &baseline)?;
    }
    if plan.update.migrate_user_data {
        tx::commit(deps, plan, &decisions, run, cancel)?;
    } else {
        commit(deps, version_id, staging, cancel)?;
    }
    ctx.progress("写入完成", Some(1.));
    Ok(None)
}

fn reuse_platform(
    d: &diff::Decisions,
    p: &str,
    digest: &crate::digests::Digest,
    staging: &Path,
    cancel: &tasks::Cancellation,
) -> Result<bool> {
    let Some(old) = &d.old else { return Ok(false) };
    let src = diff::safe(old, p)?;
    if !diff::matches(&src, digest, cancel)? {
        return Ok(false);
    }
    let dest = diff::safe(staging, p)?;
    require_absent(&dest)?;
    std::fs::create_dir_all(dest.parent().unwrap())?;
    std::fs::copy(src, &dest)?;
    ensure!(diff::matches(&dest, digest, cancel)?, "复用文件校验失败 {p}");
    Ok(true)
}

fn write_baseline(
    plan: &Plan,
    snap: &InstallSnapshot,
    root: &Path,
    mods: &[Request],
    extras: &[Request],
    skipped: Vec<String>,
    cancel: &tasks::Cancellation,
) -> Result<InstalledManifest> {
    let mut generated = vec![];
    for path in ["options.txt", "config/fancymenu/options.txt"] {
        let file = root.join(path);
        let bytes = std::fs::read(&file)?;
        ensure!(
            policy::verify_generated(path, &bytes, &plan.mc_version) == Some(true),
            "启动器配置无效"
        );
        generated.push(FileEntry {
            path: path.into(),
            size: bytes.len() as u64,
            sha1: crate::digests::hash(&file, Algorithm::Sha1, cancel)?,
            side: None,
        });
    }
    let platform = |requests: &[Request], prefix: &str| -> Result<Vec<PlatformFile>> {
        requests
            .iter()
            .map(|r| {
                let d = r.digests.first().context("缺少平台内容摘要")?;
                Ok(PlatformFile {
                    relative_path: format!("{prefix}{}", r.relative_path),
                    algorithm: d.algorithm,
                    digest: d.value.clone(),
                })
            })
            .collect()
    };
    let baseline = InstalledManifest {
        schema_version: 1,
        modpack_id: plan.modpack_id.clone(),
        version: plan.version.clone(),
        manifest_revision: snap.manifest.revision.clone(),
        install_revision: snap.install_revision.clone(),
        include_extras: plan.include_extras,
        empty_client_pack: snap.manifest.empty_client_pack,
        official_client_files: snap.manifest.files.clone(),
        launcher_generated_files: generated,
        launch_mods: snap.mods.clone(),
        official_mods: platform(mods, "mods/")?,
        official_extras: platform(extras, "")?,
        skipped_extra_paths: skipped,
    };
    baseline.validate(&plan.modpack_id, &plan.version)?;
    let dir = root.join(".rdi");
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::File::create_new(dir.join("installed-manifest.json"))?;
    serde_json::to_writer(&file, &baseline)?;
    file.sync_all()?;
    Ok(baseline)
}

fn mod_requests(deps: &Deps, plan: &Plan, headers: &Headers) -> Result<Vec<Request>> {
    let mut requests = requests_for(deps, &plan.mods, headers)?;
    if let Some(local) = &plan.local {
        for (request, m) in requests.iter_mut().zip(&plan.mods) {
            request.relative_path = local_mod_name(m, &local.embedded_names);
        }
    }
    Ok(requests)
}

/// Download requests for mods outside a pack install (J5b room base and extra mods), each at
/// `mods/<fileName>`; the caller may change `relative_path`. Blocks on CurseForge lookups, so
/// async callers run it on a blocking thread.
pub fn mod_download_requests(deps: &Deps, mods: &[mods::Mod]) -> Result<Vec<Request>> {
    requests_for(deps, mods, &Headers(deps))
}

/// Download requests for a pack's client extras outside a pack install (the upload's client
/// test), each at its target path. Blocks on CurseForge lookups like `mod_download_requests`.
pub fn extra_download_requests(deps: &Deps, extras: &[extras::Content]) -> Result<Vec<Request>> {
    extra_requests(deps, extras, &Headers(deps))
}

fn requests_for(deps: &Deps, list: &[mods::Mod], headers: &Headers) -> Result<Vec<Request>> {
    // Look up real CurseForge URLs once, only for mods the cache does not already hold.
    let mut lookups = vec![];
    for m in list {
        if m.platform.eq_ignore_ascii_case("cf") && !m.trusted_curse_forge() {
            let probe = mods::request(m, vec![])?;
            if !deps.store.has_cached(&probe) {
                lookups.push(FileRef {
                    platform: Platform::CurseForge,
                    id: m.file_id.trim().to_owned(),
                });
            }
        }
    }
    let found: BTreeMap<FileRef, crate::catalog::File> = if lookups.is_empty() {
        BTreeMap::new()
    } else {
        deps.runtime.block_on(deps.catalog.get_files(&lookups))?.value
    };
    list.iter()
        .map(|m| {
            let mut size = None;
            let real = if m.trusted_curse_forge() {
                m.download_urls.iter().find(|u| !u.trim().is_empty()).cloned()
            } else if m.platform.eq_ignore_ascii_case("cf") {
                let key = FileRef {
                    platform: Platform::CurseForge,
                    id: m.file_id.trim().to_owned(),
                };
                match found.get(&key) {
                    Some(file) => {
                        size = (file.size > 0).then_some(file.size);
                        file.url.clone()
                    }
                    None if lookups.contains(&key) => {
                        anyhow::bail!("未找到文件信息: {}", m.slug)
                    }
                    None => None,
                }
            } else {
                None
            };
            let mut request = mods::request(m, mods::sources(m, real.as_deref(), deps.prefer_mirror, headers)?)?;
            request.size = size;
            Ok(request)
        })
        .collect()
}

fn extra_requests(deps: &Deps, extras: &[extras::Content], headers: &Headers) -> Result<Vec<Request>> {
    extras
        .iter()
        .map(|c| {
            let fallback = if c.download_urls.is_empty() {
                let m = extras::fallback_mod(c);
                let real = if m.platform == "cf" {
                    let key = FileRef {
                        platform: Platform::CurseForge,
                        id: m.file_id.trim().to_owned(),
                    };
                    let files = deps.runtime.block_on(deps.catalog.get_files(std::slice::from_ref(&key)))?;
                    Some(
                        files
                            .value
                            .get(&key)
                            .and_then(|f| f.url.clone())
                            .with_context(|| format!("未找到文件信息: {}", m.slug))?,
                    )
                } else {
                    None
                };
                Some(mods::sources(&m, real.as_deref(), deps.prefer_mirror, headers)?)
            } else {
                None
            };
            extras::request(c, deps.prefer_mirror, headers, fallback)
        })
        .collect()
}

fn require_absent(target: &Path) -> Result<()> {
    match std::fs::symlink_metadata(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => anyhow::bail!("目标整合包目录已存在，请检查已有文件或修复该版本"),
    }
}

fn commit(deps: &Deps, version_id: &str, staging: &Path, cancel: &tasks::Cancellation) -> Result<()> {
    let _lock = COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cancel.check()?;
    let target = deps.versions.join(version_id);
    require_absent(&target)?;
    std::fs::rename(staging, &target).context("无法完成安装")
}

#[cfg(test)]
mod tests;

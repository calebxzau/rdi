//! Independent upload drafts. Each has a private working directory, preflight
//! report and test session. Only ready drafts are checkpointed. Game tests are
//! serialized, while separate packs can download and analyze concurrently.
use super::reader::{self, Loaded};
use super::server_pack::LoadedServer;
use super::source::Summary;
use super::tester::{self, Tests};
use super::testrun::Target;
use super::{FormChange, FormState, TargetChange, api, draft, jar_meta, platform, prepare, sides};
use crate::pack_install::Deps;
use crate::pack_install::mods::{Mod, Side};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const IDLE: Duration = Duration::from_secs(24 * 60 * 60);
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const DIR_PREFIX: &str = "upload-draft-";
pub const GONE: &str = "上传草稿不存在或已过期，请重新调用modpack_upload_draft_manage action=create";
/// `MODPACK_UPLOAD_MCA_WARNING`.
pub const MCA_WARNING: &str = "可能含有内置地图，请创建地图模板，详见说明书。";
const READING: &str = "整合包正在读取中，请等读取任务完成后再试";
/// How long a closed draft waits for its test processes before its folder is removed anyway
/// (it is kept when they do not exit, as Kotlin `close` keeps the test folder).
const TEST_EXIT_WAIT: Duration = Duration::from_secs(60);

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub enum Phase {
    /// A launcher task reads the client pack, or the server pack when `server`.
    Reading { task: String, server: bool },
    Ready,
    /// Reading the client pack failed; only a new check helps.
    Failed(String),
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub struct ServerPack {
    /// Its extra files go into the archive under `server/`.
    pub loaded: LoadedServer,
}

#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub struct Pack {
    pub loaded: Loaded,
    /// Shared editable records. Only V1 assigns sides and merges a separate server pack.
    pub mods: Vec<Mod>,
    pub fabric: bool,
    pub server: Option<ServerPack>,
    pub warnings: Vec<String>,
    /// `fabricEnvironmentSide`: Fabric mods whose jar declares its side; theirs stays.
    pub locked: BTreeSet<String>,
    pub(super) evidence: BTreeMap<String, sides::Evidence>,
    /// Jar facts by `stable_key`, read once the jar is in the content store.
    #[serde(skip)]
    meta: BTreeMap<String, jar_meta::JarMeta>,
    /// `jar_meta::has_content` by `stable_key`, read for client mods only.
    #[serde(skip)]
    content: BTreeMap<String, bool>,
}

/// Fabric mods whose cached jar declares `client` or `server` (`availableFabricSides`).
fn declared_sides(cache: &Path, mods: &[Mod], fabric: bool) -> BTreeSet<String> {
    if !fabric {
        return BTreeSet::new();
    }
    mods.iter()
        .filter(|m| prepare::cached(cache, m).and_then(|file| jar_meta::read(&file)).and_then(|meta| meta.side).is_some())
        .map(prepare::stable_key)
        .collect()
}

impl ServerPack {
    fn name(&self) -> String {
        let mut name = format!("已选择服务端({}个mod", self.loaded.mods.len());
        if !self.loaded.extras.is_empty() {
            name.push_str(&format!("+{}个额外文件", self.loaded.extras.len()));
        }
        name.push(')');
        name
    }
}

impl Pack {
    fn new(loaded: Loaded, cache: &Path, warnings: Vec<String>) -> Self {
        let fabric = loaded.summary.loader == "Fabric";
        let mut all = warnings;
        if loaded.contains_mca {
            all.insert(0, MCA_WARNING.to_owned());
        }
        let locked = declared_sides(cache, &loaded.mods, fabric);
        Self { mods: loaded.mods.clone(), loaded, fabric, server: None, warnings: all, locked, evidence: BTreeMap::new(), meta: BTreeMap::new(), content: BTreeMap::new() }
    }

    /// `applyServerPack`.
    fn apply_server(&mut self, cache: &Path, loaded: LoadedServer, merged: Vec<Mod>) {
        if loaded.contains_mca && !self.warnings.iter().any(|w| w == MCA_WARNING) {
            self.warnings.insert(0, MCA_WARNING.to_owned());
        }
        self.locked = declared_sides(cache, &merged, self.fabric);
        self.evidence.clear();
        self.mods = merged;
        self.server = Some(ServerPack { loaded });
    }
}

struct Undo {
    mods: Vec<Mod>,
    evidence: BTreeMap<String, sides::Evidence>,
    embedded: Option<(PathBuf, String)>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Publication {
    pub publication_id: String,
    pub version: String,
    pub modpack_id: Option<String>,
    pub install_revision: Option<String>,
}

impl Publication {
    pub fn status(&self, local: &str, next: &str) -> Value {
        json!({"status": if self.modpack_id.is_some() {"published"} else {"pending"},
            "local_status":local,"next":next,"modpack_id":self.modpack_id,"version":self.version,
            "publication_id":self.publication_id,"install_revision":self.install_revision})
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Draft {
    pub id: String,
    pub path: PathBuf,
    pub summary: Summary,
    pub form: draft::Draft,
    pub update: Option<api::Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    new_form: Option<draft::Draft>,
    #[serde(skip)]
    form_revision: u64,
    pub problems: Vec<String>,
    pub preflight: Option<Result<(), String>>,
    pub work_dir: PathBuf,
    pub phase: Phase,
    pub pack: Option<Pack>,
    /// Why the last server pack read failed.
    pub notice: Option<String>,
    /// The content store's folder, where the jars are.
    pub cache: PathBuf,
    /// The client and server test runs (stage A6).
    #[serde(skip)]
    pub tests: Tests,
    /// Older checkpoints use the modification time of draft.json.
    #[serde(default)]
    last_activity_ms: u64,
    #[serde(skip)]
    pub analysis: Option<Value>,
    #[serde(skip)]
    history: Vec<Undo>,
    #[serde(skip)]
    pub revision: u64,
    #[serde(skip)]
    pub dirty: bool,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub(super) publication: Option<Publication>,
    #[serde(default)]
    pub attempted_join: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v2: Option<super::v2::State>,
}

fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

/// Side names of the tools.
pub fn side_name(side: Side) -> &'static str {
    match side {
        Side::Client => "client",
        Side::Server => "server",
        Side::Both => "both",
        Side::Unknown => "unknown",
    }
}

pub fn parse_side(text: &str) -> Result<Side> {
    Ok(match text.trim().to_ascii_lowercase().as_str() {
        "client" => Side::Client,
        "server" => Side::Server,
        "both" => Side::Both,
        other => bail!("运行端必须是client、server或both：{other}"),
    })
}

impl Draft {
    fn touch(&mut self) {
        self.last_activity_ms = unix_ms(SystemTime::now());
        self.dirty = true;
    }

    fn source(&self) -> rdi_modpack::Source {
        if self.v2.is_some() { rdi_modpack::Source::V2 } else { rdi_modpack::Source::V1 }
    }

    pub(super) fn form_state(&self) -> FormState {
        FormState { source: self.source(), form: self.form.clone(), update: self.update.clone(), new_form: self.new_form.clone() }
    }

    fn check_form_edit(&self) -> Result<()> {
        match self.published.as_deref() {
            Some("pending") => bail!("发布结果待确认，请重试提交以核实发布结果"),
            Some(_) => bail!("整合包已发布，仅可重试安装"),
            None => {}
        }
        self.check_read_failure()
    }

    pub(crate) fn check_read_failure(&self) -> Result<()> {
        if let Phase::Failed(reason) = &self.phase {
            bail!("读取整合包失败：{reason}，请重新调用modpack_upload_draft_manage action=create");
        }
        Ok(())
    }

    pub(super) fn pack_mut(&mut self) -> Result<&mut Pack> {
        ensure!(self.published.is_none(), "整合包已发布，仅可重试安装");
        ensure!(self.v2.as_ref().is_none_or(|s| s.publication.is_none()), "V2发布已提交，请先核实回执");
        self.check_read_failure()?;
        ensure!(!matches!(self.phase, Phase::Reading { .. }), READING);
        self.pack.as_mut().ok_or_else(|| anyhow::anyhow!(READING))
    }

    pub(crate) fn mods_for_edit(&mut self) -> Result<Vec<Mod>> {
        ensure!(!self.tests.busy(), "请等整合包测试结束后再修改Mod");
        let v2 = self.v2.is_some();
        let mods = &self.pack_mut()?.mods;
        Ok(if v2 { crate::pack_install::mods::v2_mods(mods).cloned().collect() } else { mods.clone() })
    }

    /// Catalog matching runs outside the lock. Commit only against the original list.
    pub(crate) fn replace_mods(&mut self, before: &[Mod], next: Vec<Mod>) -> Result<bool> {
        ensure!(!self.tests.busy(), "请等整合包测试结束后再修改Mod");
        let v2 = self.v2.is_some();
        let cache = self.cache.clone();
        let pack = self.pack_mut()?;
        let unchanged = if v2 { crate::pack_install::mods::v2_mods(&pack.mods).eq(before) } else { pack.mods == before };
        ensure!(unchanged, "草稿Mod列表已改变，请重新读取后再试");
        if next == before {
            return Ok(false);
        }
        let mut files = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for m in &next {
            ensure!(files.insert(m.file_name().to_lowercase()) && ids.insert((&m.platform, &m.project_id, &m.file_id)), "Mod文件重复：{}", m.slug);
            if v2 {
                ensure!(before.contains(m) || !crate::pack_install::mods::excluded(&m.normalized_slug(), pack.fabric), "{}与启动器的Mod过滤规则冲突", m.slug);
            } else if pack.fabric && let Some(side) = prepare::cached(&cache, m).and_then(|path| jar_meta::read(&path)).and_then(|meta| meta.side) {
                ensure!(m.side == side, "{}的运行端由Mod文件(fabric.mod.json)声明为{}", m.slug, side_name(side));
            }
        }
        if v2 {
            // Removing or embedding an override must not bring the shadowed file back.
            let previous = std::mem::replace(&mut pack.mods, next);
            let evidence = pack.evidence.clone();
            self.remember(previous, evidence);
            self.invalidate();
            return Ok(true);
        }
        let processed = crate::pack_install::mods::process_mods(&next, pack.fabric);
        for m in &next {
            ensure!(before.contains(m) || processed.contains(m), "{}与启动器的Mod过滤或分端规则冲突", m.slug);
        }
        let evidence = pack.evidence.clone();
        pack.locked = declared_sides(&cache, &next, pack.fabric);
        let previous: BTreeMap<_, _> = before.iter().map(|m| (prepare::stable_key(m), m.side)).collect();
        for m in &next {
            let key = prepare::stable_key(m);
            if previous.get(&key) != Some(&m.side) {
                pack.evidence.entry(key).or_default().edited = true;
            }
        }
        pack.mods = next;
        self.remember(before.to_vec(), evidence);
        self.invalidate();
        Ok(true)
    }

    /// `updateModSide` for each change; all of them are checked before any is applied. A mod is
    /// named by its `id` from the draft, or by its slug when no other mod has it.
    pub fn set_sides(&mut self, changes: &[(String, Side)]) -> Result<usize> {
        ensure!(self.v2.is_none(), "V2不区分Mod运行端，单人世界和DM共用同一份Mod清单");
        ensure!(!self.tests.busy(), "测试中不可修改运行端");
        let pack = self.pack_mut()?;
        let old_mods = pack.mods.clone();
        let evidence = pack.evidence.clone();
        let mut found: Vec<(usize, Side)> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        for (name, side) in changes {
            let by_id: Vec<usize> = (0..pack.mods.len()).filter(|i| prepare::stable_key(&pack.mods[*i]) == *name).collect();
            let candidates = if by_id.is_empty() {
                (0..pack.mods.len()).filter(|i| pack.mods[*i].slug.eq_ignore_ascii_case(name.trim())).collect()
            } else {
                by_id
            };
            match candidates.as_slice() {
                [] => problems.push(format!("找不到Mod：{name}")),
                [index] if pack.locked.contains(&prepare::stable_key(&pack.mods[*index])) => {
                    problems.push(format!("{}的运行端由Mod文件(fabric.mod.json)声明，不能修改", pack.mods[*index].slug))
                }
                [index] => found.push((*index, *side)),
                _ => problems.push(format!("有多个Mod叫{name}，请用id指定")),
            }
        }
        if !problems.is_empty() {
            bail!(problems.join("；"));
        }
        let before: Vec<Side> = pack.mods.iter().map(|m| m.side).collect();
        for (index, side) in &found {
            pack.mods[*index].side = *side;
            pack.evidence.entry(prepare::stable_key(&pack.mods[*index])).or_default().edited = true;
        }
        let touched: BTreeSet<usize> = found.iter().map(|(index, _)| *index).collect();
        let changed = touched.into_iter().filter(|index| pack.mods[*index].side != before[*index]).count();
        if changed > 0 {
            self.remember(old_mods, evidence);
            self.invalidate();
        }
        Ok(changed)
    }

    fn remember(&mut self, before: Vec<Mod>, evidence: BTreeMap<String, sides::Evidence>) {
        if self.history.len() >= 10 {
            self.history.remove(0);
        }
        self.history.push(Undo { mods: before, evidence, embedded: None });
    }

    /// Fabric declarations may only become available after an automatic download.
    pub(super) fn reconcile_fabric(&mut self) -> bool {
        let Some(p) = &mut self.pack else { return false };
        if !p.fabric {
            return false;
        }
        let previous = p.mods.clone();
        prepare::apply_fabric_sides(&self.cache, &mut p.mods, true);
        p.locked = declared_sides(&self.cache, &p.mods, true);
        if p.mods == previous {
            return false;
        }
        self.invalidate();
        true
    }

    pub fn invalidate(&mut self) {
        self.tests.mods_changed();
        if let Some(state) = &mut self.v2 {
            state.test = None;
        }
        self.analysis = None;
        self.revision += 1;
        self.dirty = true;
    }

    /// Keep a private physical copy. No hard links back to the shared store.
    pub(crate) fn embed(&mut self, before: &[Mod], index: usize) -> Result<bool> {
        let mut next = before.to_vec();
        let m = next.remove(index);
        let v2 = self.v2.is_some();
        if !v2 {
            ensure!(matches!(m.side, Side::Client | Side::Both) && !m.client_override_replaced && !m.client_only_override, "仅支持普通客户端或双端Mod");
        }
        let source = prepare::cached(&self.cache, &m).context("请先完成预检下载")?;
        let base = self.pack_mut()?.loaded.source_dir.clone();
        ensure!(base.parent() == Some(&self.work_dir), "草稿目录无效");
        let client_override = if v2 { m.client_only_override } else { m.side == Side::Client };
        let dir = base.join(if client_override { "client-overrides" } else { "overrides" }).join("mods");
        let name = m.file_name();
        ensure!(!name.contains(['/', '\\', ':']), "无效的Mod文件名");
        let file = dir.join(name);
        crate::content_store::no_symlink_under(&self.work_dir, &file)?;
        std::fs::create_dir_all(dir)?;
        let mut original = std::fs::File::open(source)?;
        let mut output = std::fs::File::create_new(&file)?;
        let result = (|| -> Result<()> {
            std::io::copy(&mut original, &mut output)?;
            drop(output);
            let sha = crate::digests::hash(&file, crate::digests::Algorithm::Sha1, &Default::default())?;
            self.replace_mods(before, next)?;
            self.tests.clear_warm();
            self.history.last_mut().unwrap().embedded = Some((file.clone(), sha));
            Ok(())
        })();
        if let Err(e) = result {
            std::fs::remove_file(file)?;
            return Err(e);
        }
        Ok(true)
    }

    pub fn undo(&mut self) -> Result<()> {
        ensure!(!self.tests.busy(), "测试中不可修改Mod");
        self.pack_mut()?;
        let previous = self.history.last().context("没有可撤销的Mod修改")?;
        if let Some((file, sha)) = &previous.embedded {
            crate::content_store::no_symlink_under(&self.work_dir, file)?;
            ensure!(crate::digests::hash(file, crate::digests::Algorithm::Sha1, &Default::default())? == *sha, "内置副本已更改，无法自动撤销");
            std::fs::remove_file(file)?;
            self.tests.clear_warm();
        }
        let previous = self.history.pop().unwrap();
        let cache = self.cache.clone();
        let pack = self.pack_mut()?;
        pack.mods = previous.mods;
        prepare::apply_fabric_sides(&cache, &mut pack.mods, pack.fabric);
        pack.locked = declared_sides(&cache, &pack.mods, pack.fabric);
        pack.evidence = previous.evidence;
        self.invalidate();
        Ok(())
    }

    /// The draft for the agent. Jar facts are read here once per jar that is local.
    pub fn view(&mut self) -> Value {
        let cache = self.cache.clone();
        let cache = cache.as_path();
        let status = match &self.phase {
            Phase::Reading { task, server } => json!({"reading": {"task_id": task, "what": if *server { "server_pack" } else { "modpack" }}}),
            Phase::Ready => json!("ready"),
            Phase::Failed(reason) => json!({"failed": reason}),
        };
        let preflight = match &self.preflight {
            None => json!("not_run"),
            Some(Ok(())) => json!("passed"),
            Some(Err(message)) => json!({"failed": message}),
        };
        let s = &self.summary;
        let mut value = json!({
            "draft_id": self.id,
            "source": self.source(),
            "risks": self.analysis.as_ref().and_then(|a|a["issues"].as_array()).map(|issues|issues.iter().filter(|i|i["severity"]!="info").take(8).collect::<Vec<_>>()),
            "undo_available": self.history.len(),
            "published": self.published,
            "publication": self.publication.as_ref().map(|p| p.status("pending",
                if p.modpack_id.is_some() {"retry_local"} else {"verify_publication"})),
            "analysis": self.analysis.as_ref().map(|a| &a["summary"]),
            "status": status,
            "pack": {"format": s.kind.name(), "name": s.name, "version": s.version,
                "minecraft": crate::import::scanner::version_label(&s.mc_version), "loader": s.loader, "path": self.path.display().to_string()},
            "upload_as": match &self.update {
                Some(target) => json!({"new_version_of": {"id": target.id, "name": target.name}}),
                None => json!("new_modpack"),
            },
            "form": {"name": self.form.name, "version": self.form.version, "categories": self.form.categories,
                "info": self.form.info, "icon_url": self.form.icon_url, "source_url": self.form.source_url},
            "problems": self.problems,
            "preflight": preflight,
            "notice": self.notice,
            "tests": self.tests.view(&self.id),
        });
        if let Some(state) = &self.v2 {
            value["v2"] = state.view();
            value["tests"] = json!({"singleplayer":self.tests.singleplayer_view()});
        }
        if let Some(pack) = &mut self.pack {
            let v2 = self.v2.is_some();
            let mut missing = 0;
            let visible: Vec<_> = if v2 {
                crate::pack_install::mods::v2_mods(&pack.mods).collect()
            } else {
                pack.mods.iter().collect()
            };
            let mods: Vec<Value> = visible.into_iter()
                .map(|m| {
                    let key = prepare::stable_key(m);
                    let jar = prepare::cached(cache, m);
                    if jar.is_none() {
                        missing += 1;
                    }
                    if let Some(file) = &jar
                        && !pack.meta.contains_key(&key)
                        && let Some(meta) = jar_meta::read(file)
                    {
                        pack.meta.insert(key.clone(), meta);
                    }
                    let meta = pack.meta.get(&key);
                    let mut row = json!({
                        "id": key,
                        "slug": m.slug,
                        "platform": m.platform,
                        "mod_id": meta.and_then(|meta| meta.mod_id.clone()),
                        "mod_version": meta.and_then(|meta| meta.version.clone()),
                        "jar": jar.as_ref().map(|file| file.display().to_string()),
                        "file_in_pack": pack.loaded.embedded_names.get(&m.file_name()),
                    });
                    if v2 {
                        return row;
                    }
                    // Such a mod joins without an error, but its content is missing on the server.
                    let mut suspicious = false;
                    if m.side == Side::Client
                        && !m.client_only_override
                        && !pack.locked.contains(&key)
                        && let Some(file) = &jar
                    {
                        suspicious = *pack.content.entry(key.clone()).or_insert_with(|| jar_meta::has_content(file));
                    }
                    let fixed = sides::fixed(m, pack.locked.contains(&key), pack.server.is_some(), pack.fabric);
                    let evidence = pack.evidence.get(&key).unwrap_or(&sides::Evidence::default()).view(fixed);
                    row["side"] = json!(side_name(m.side));
                    row["side_evidence"] = json!(evidence);
                    row["side_locked"] = json!(pack.locked.contains(&key));
                    row["client_only_override"] = json!(m.client_only_override);
                    row["client_with_content"] = json!(suspicious);
                    row
                })
                .collect();
            value["mods"] = json!(mods);
            value["jars_missing"] = json!(missing);
            value["warnings"] = if self.v2.is_some() {
                json!(pack.warnings.iter().filter(|w| w.as_str() != MCA_WARNING).collect::<Vec<_>>())
            } else { json!(pack.warnings) };
            value["extras"] = json!(pack.loaded.extras.len());
            value["server_pack"] = json!(pack.server.as_ref().map(ServerPack::name));
        }
        value
    }
}

#[derive(Clone)]
pub struct Drafts {
    slot: Arc<Mutex<BTreeMap<String, Draft>>>,
    /// Work folders are `upload-draft-<id>` here.
    root: PathBuf,
}

/// What the caller must do after a draft went away: cancel its running read, whose task then
/// removes the work folder.
#[must_use]
pub struct Dropped(pub Option<String>);

fn remove_dir(path: &Path) {
    reader::remove_tree(path);
}

/// The draft's work folder goes. Running tests are stopped first, and the folder is removed only
/// once their processes have exited (`ModpackTestSession.close`).
fn retire(work_dir: PathBuf, tests: Tests) {
    if !tests.busy() {
        tests.close(Duration::ZERO);
        remove_dir(&work_dir);
        return;
    }
    let cleanup = std::thread::Builder::new().name("modpack-test-cleanup".into()).spawn(move || {
        if tests.close(TEST_EXIT_WAIT) {
            remove_dir(&work_dir);
        } else {
            tracing::warn!(path = %work_dir.display(), "测试进程未确认退出，保留测试目录以避免影响世界保存");
        }
    });
    if let Err(error) = cleanup {
        tracing::warn!(%error, "清理整合包测试失败");
    }
}

impl Drafts {
    pub fn new(root: PathBuf) -> Self {
        Self { slot: Arc::new(Mutex::new(BTreeMap::new())), root }
    }

    pub fn launcher(runtime: &tokio::runtime::Handle) -> Self {
        let drafts = Self::new(crate::paths::data_dir().join("pack-proc"));
        drafts.restore(&crate::paths::data_dir().join("dlc"));
        drafts.start_cleanup(runtime, CLEANUP_INTERVAL);
        drafts
    }

    pub(super) fn start_cleanup(&self, runtime: &tokio::runtime::Handle, period: Duration) {
        let drafts = Arc::downgrade(&self.slot);
        runtime.spawn(async move {
            // The first tick runs immediately after restore. Never scan disk for
            // missing IDs here: a submission owns its folder outside the map.
            let mut timer = tokio::time::interval(period);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                timer.tick().await;
                let Some(slot) = drafts.upgrade() else { break };
                let result = tokio::task::spawn_blocking(move || {
                    let expired = Self::take_expired(&mut slot.lock().unwrap_or_else(PoisonError::into_inner));
                    for draft in expired {
                        retire(draft.work_dir, draft.tests);
                    }
                }).await;
                if let Err(error) = result {
                    tracing::warn!(%error, "清理过期上传草稿失败");
                }
            }
        });
    }

    pub(super) fn restore(&self, cache: &Path) {
        let Ok(entries) = std::fs::read_dir(&self.root) else { return };
        for entry in entries.flatten() {
            let folder = entry.path();
            let Some(id) = folder.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(DIR_PREFIX)) else { continue };
            let file = folder.join("draft.json");
            if !file.is_file() {
                continue;
            }
            let read = || -> Result<Draft> {
                crate::content_store::no_symlink_under(&self.root, &file)?;
                let meta = file.metadata()?;
                ensure!(meta.len() < 16 << 20, "草稿文件过大");
                let mut d: Draft = serde_json::from_slice(&std::fs::read(&file)?)?;
                if d.last_activity_ms == 0 {
                    d.last_activity_ms = unix_ms(meta.modified()?);
                }
                ensure!(d.id == id && d.work_dir == folder && d.cache == cache && d.phase == Phase::Ready, "草稿路径不符");
                let p = d.pack.as_ref().context("缺少整合包")?;
                let check = |path: &Path| -> Result<()> {
                    ensure!(path != folder && path.is_dir(), "草稿目录无效");
                    crate::content_store::no_symlink_under(&folder, path)
                };
                check(&p.loaded.source_dir)?;
                ensure!(
                    p.loaded.source_dir.parent() == Some(folder.as_path())
                        && p.loaded.source_dir.file_name().unwrap_or_default().to_string_lossy().starts_with("pack-"),
                    "草稿源目录无效"
                );
                for e in &p.loaded.embedded_extras {
                    crate::pack_install::archive::normalize_safe_path(&e.source_relative)?;
                }
                for name in p.loaded.embedded_names.values() {
                    crate::pack_install::archive::normalize_safe_path(name)?;
                }
                let marker = folder.join("publication.json");
                if marker.try_exists()? {
                    crate::content_store::no_symlink_under(&folder, &marker)?;
                    ensure!(marker.metadata()?.len() < 4096, "发布记录异常");
                    let value: Value = serde_json::from_slice(&std::fs::read(marker)?)?;
                    if let Some(legacy) = value.as_str() {
                        d.published.get_or_insert_with(|| legacy.into());
                    } else {
                        let record: Publication = serde_json::from_value(value)?;
                        ensure!(record.version == d.form.version && !record.publication_id.is_empty(), "发布记录与草稿不一致");
                        d.published = Some(record.modpack_id.clone().unwrap_or_else(|| "pending".into()));
                        d.publication = Some(record);
                    }
                }
                if let Some(server) = &p.server {
                    check(&server.loaded.files_root)?;
                    ensure!(
                        server.loaded.files_root.parent() == Some(folder.as_path())
                            && server.loaded.files_root.file_name().unwrap_or_default().to_string_lossy().starts_with("server-files-"),
                        "服务端目录无效"
                    );
                    for e in &server.loaded.extras {
                        crate::content_store::no_symlink_under(&server.loaded.files_root, &e.source)?;
                        crate::pack_install::archive::normalize_safe_path(&e.relative)?;
                    }
                }
                for m in &p.mods {
                    m.digest()?;
                    for n in m.file_names() {
                        ensure!(!n.contains(['/', '\\', ':']), "无效的Mod文件名");
                    }
                }
                d.notice = Some(
                    if d.v2.is_some() {
                        "已恢复V2草稿，提交前将重新核对清单和单人测试记录"
                    } else if d.published.is_some() {
                        "已恢复提交记录，重试将核实发布结果并继续安装"
                    } else {
                        "已恢复草稿，需重新预检和进服测试"
                    }
                    .into(),
                );
                d.attempted_join = true;
                Ok(d)
            };
            match read() {
                Ok(d) => {
                    self.slot.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_owned(), d);
                }
                Err(e) => tracing::warn!(%id,%e,"无法恢复上传草稿，保留目录"),
            }
        }
    }

    pub(super) fn save(d: &mut Draft) -> Result<()> {
        if !d.dirty || d.pack.is_none() || d.phase != Phase::Ready {
            return Ok(());
        }
        let bytes = serde_json::to_vec(d)?;
        let path = d.work_dir.join("draft.json");
        let tmp = d.work_dir.join(format!("{}.tmp", uuid::Uuid::now_v7()));
        if let Err(error) = std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(error.into());
        }
        d.dirty = false;
        Ok(())
    }

    pub(super) fn checkpoint(d: &mut Draft) {
        if let Err(e) = Self::save(d) {
            tracing::warn!(%e,"无法保存上传草稿");
        }
    }

    fn expired(d: &Draft) -> bool {
        unix_ms(SystemTime::now()).saturating_sub(d.last_activity_ms) > IDLE.as_millis() as u64
            && !matches!(d.phase, Phase::Reading { .. }) && !d.tests.busy()
    }

    /// A search must not renew, checkpoint or retire any draft.
    pub(crate) fn search_target(&self, id: &str) -> Option<(String, String)> {
        let slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let d = slot.get(id).filter(|d| d.id == id && !Self::expired(d))?;
        Some((d.summary.mc_version.clone(), d.summary.loader.clone()))
    }

    fn take_expired(slot: &mut BTreeMap<String, Draft>) -> Vec<Draft> {
        slot.extract_if(.., |_, d| Self::expired(d)).map(|(_, d)| d).collect()
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Draft>> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = Self::take_expired(&mut slot);
        if expired.is_empty() {
            return slot;
        }
        drop(slot);
        for draft in expired {
            retire(draft.work_dir, draft.tests);
        }
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn list(&self) -> Value {
        let rows=self.slot.lock().unwrap_or_else(PoisonError::into_inner).values().filter(|d| !Self::expired(d)).map(|d|json!({"draft_id":d.id,"name":d.form.name,"version":d.form.version,
            "status":match d.phase {Phase::Reading{..}=>"reading",Phase::Failed(_)=>"failed",Phase::Ready if d.tests.busy()=>"testing",Phase::Ready=>"ready"},
            "source":d.source(),
            "published":d.published,"test":d.tests.view(&d.id)["join"]["status"],"analysis":d.analysis.as_ref().map(|a|&a["summary"])})).collect::<Vec<_>>();
        json!({"drafts":rows})
    }

    pub(super) fn return_draft(&self, mut draft: Draft) {
        draft.tests.reopen();
        draft.touch();
        Self::checkpoint(&mut draft);
        self.lock().insert(draft.id.clone(), draft);
    }

    fn release(draft: Draft) -> Dropped {
        match draft.phase {
            Phase::Reading { task, .. } => Dropped(Some(task)),
            _ => {
                retire(draft.work_dir, draft.tests);
                Dropped(None)
            }
        }
    }

    /// Create an independent draft.
    pub fn create(&self, check: super::Check, path: PathBuf, cache: PathBuf) -> (String, Dropped) {
        let id = uuid::Uuid::now_v7().simple().to_string();
        let draft = Draft {
            v2: check.v2_target.map(super::v2::State::new),
            work_dir: self.root.join(format!("{DIR_PREFIX}{id}")),
            id: id.clone(),
            path,
            summary: check.summary,
            form: check.draft,
            update: check.update,
            new_form: None,
            form_revision: 0,
            problems: check.problems,
            preflight: check.preflight,
            phase: Phase::Ready,
            pack: None,
            notice: None,
            cache,
            tests: Tests::default(),
            analysis: None,
            history: Vec::new(),
            revision: 0,
            dirty: false,
            published: None,
            publication: None,
            attempted_join: false,
            last_activity_ms: unix_ms(SystemTime::now()),
        };
        self.lock().insert(id.clone(), draft);
        (id, Dropped(None))
    }

    /// Runs `f` on the draft `id`.
    /// Queries may fill in-memory caches, but never retire, checkpoint or extend drafts.
    pub(crate) fn peek<T>(&self, id: &str, f: impl FnOnce(&mut Draft) -> Result<T>) -> Result<T> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let draft = slot.get_mut(id).filter(|d| !Self::expired(d)).context(GONE)?;
        f(draft)
    }

    pub fn with<T>(&self, id: &str, f: impl FnOnce(&mut Draft) -> Result<T>) -> Result<T> {
        let mut slot = self.lock();
        match slot.get_mut(id) {
            Some(draft) if draft.id == id => {
                draft.touch();
                let result = f(draft);
                Self::checkpoint(draft);
                result
            }
            _ => bail!(GONE),
        }
    }

    pub async fn edit_form(&self, id: &str, api: &crate::api::Client, change: FormChange, target: TargetChange) -> Result<()> {
        let switching = !matches!(target, TargetChange::Keep);
        let (summary, current, revision, path) = self.with(id, |draft| {
            draft.check_form_edit()?;
            ensure!(draft.v2.is_none() || !draft.tests.busy(), "请等待测试完成");
            Ok((draft.summary.clone(), draft.form_state(), draft.form_revision, draft.path.clone()))
        })?;
        let prepared = super::prepare_form(api, &summary, &current, &change, target).await?;
        let route = prepared.v2_target;
        let original = if current.source == rdi_modpack::Source::V1 && route.is_some() {
            Some(tokio::task::spawn_blocking(move || super::v2::maps::source_hash(&path, &crate::tasks::Cancellation::default())).await??)
        } else {
            None
        };
        self.with(id, |draft| {
            draft.check_form_edit()?;
            ensure!(draft.form_revision == revision, "上传信息已更改，请重新编辑");
            ensure!(draft.source() == prepared.state.source || matches!(draft.phase, Phase::Ready), "请等待读取完成后再切换上传系统");
            ensure!((draft.v2.is_none() && route.is_none()) || !draft.tests.busy(), "请等待测试完成");
            if let Some(state) = &draft.v2 {
                ensure!(state.publication.is_none(), "发布结果待确认，请重试提交");
            }
            if (switching && route.is_some()) || draft.v2.is_some() != route.is_some() {
                ensure!(route.is_none() || draft.pack.as_ref().is_none_or(|p| p.server.is_none()), "请使用原始客户端包重新建立V2草稿");
                if route.is_none() && let Some(pack) = &mut draft.pack {
                    // This NeoForge draft was read without V1 preparation. V1 excludes
                    // unknown mods from both installations, including after an undo.
                    let restore = |mods: &mut Vec<Mod>| {
                        super::mods::post_process_sides(mods);
                        prepare::default_unknown_cf(mods);
                        *mods = crate::pack_install::mods::process_mods(mods, false);
                    };
                    restore(&mut pack.mods);
                    for undo in &mut draft.history {
                        restore(&mut undo.mods);
                    }
                }
                let source_hash = draft.v2.as_ref().and_then(|state| state.source_hash.clone()).or(original);
                draft.v2 = route.map(super::v2::State::new);
                if let Some(state) = &mut draft.v2 {
                    state.source_hash = source_hash;
                }
                draft.invalidate();
            } else if let Some(state) = &mut draft.v2 {
                if let rdi_modpack::Target::NewPack { name, .. } = &mut state.target {
                    *name = prepared.state.form.name.clone();
                }
                if draft.form.version != prepared.state.form.version || draft.form.name != prepared.state.form.name {
                    draft.invalidate();
                }
            }
            draft.form = prepared.state.form;
            draft.update = prepared.state.update;
            draft.new_form = prepared.state.new_form;
            draft.problems = prepared.problems;
            draft.preflight = prepared.preflight;
            draft.form_revision += 1;
            draft.dirty = true;
            Ok(())
        })
    }

    /// Hands the checked draft to the upload task, which owns its work folder from then on.
    pub fn take(&self, id: &str, form: &FormState, published: Option<&str>, waived: bool) -> Result<Draft> {
        let mut slot = self.lock();
        match slot.get_mut(id) {
            Some(draft) if draft.id == id => {
                ensure!(draft.form_state() == *form && draft.published.as_deref() == published, "上传信息已更改，请重新提交");
                if published.is_some() {
                    return Ok(slot.remove(id).expect("checked above"));
                }
                if let Some(state) = &draft.v2 {
                    ensure!(draft.phase == Phase::Ready, "请先完成草稿读取");
                    ensure!(!draft.tests.busy(), "单人世界测试进行中");
                    let published = state.receipt.as_ref().is_some_and(|r| r.status == rdi_modpack::Status::Ready);
                    ensure!(published || waived || state.test.is_some(), "请先完成当前草稿的单人世界测试");
                    Self::save(draft)?;
                    return Ok(slot.remove(id).expect("checked above"));
                }
                // A restart must recover the same upload target if publication is pending.
                Self::save(draft).context("无法保存上传草稿，请重试提交")?;
                let tests = draft.tests.clone();
                let attempted_join = draft.attempted_join;
                let pack = draft.pack_mut()?;
                tests.check_upload(pack.server.is_some() && !attempted_join, &pack.mods, pack.fabric, waived, true)?;
                Ok(slot.remove(id).expect("checked above"))
            }
            _ => bail!(GONE),
        }
    }

    pub fn discard(&self, id: &str) -> Result<Dropped> {
        let mut slot = self.lock();
        match slot.get(id) {
            Some(draft) if draft.id == id => Ok(Self::release(slot.remove(id).expect("checked above"))),
            _ => bail!(GONE),
        }
    }

    /// A read task ended. When its draft is gone, so is the work folder.
    fn finish(&self, id: &str, server: bool, apply: impl FnOnce(&mut Draft)) {
        let mut slot = self.lock();
        match slot.get_mut(id) {
            Some(draft) if draft.id == id && matches!(&draft.phase, Phase::Reading { server: s, .. } if *s == server) => {
                apply(draft);
                draft.touch();
                Self::checkpoint(draft);
            }
            Some(draft) if draft.id == id => {}
            _ => remove_dir(&self.root.join(format!("{DIR_PREFIX}{id}"))),
        }
    }

    /// Starts the task that reads the client pack of a new draft.
    pub fn start_read(&self, deps: Deps, id: &str) -> Result<String> {
        let mut slot = self.lock();
        let draft = match slot.get_mut(id) {
            Some(draft) if draft.id == id => draft,
            _ => bail!(GONE),
        };
        if let Phase::Failed(error) = &draft.phase {
            bail!("{error}");
        }
        if draft.pack.is_some() || matches!(draft.phase, Phase::Reading { .. }) {
            bail!("这个草稿已经读取过整合包");
        }
        let (path, work_dir, this, draft_id) = (draft.path.clone(), draft.work_dir.clone(), self.clone(), draft.id.clone());
        let v2 = draft.v2.clone();
        let title = format!("读取整合包 {}", draft.summary.name);
        // The lock is held across the submit, so the task cannot finish before the phase says
        // that it runs.
        let runtime = deps.runtime.clone();
        let tasks = deps.tasks.clone();
        let task = tasks.submit(&runtime, title, format!("modpack-upload-read:{draft_id}"), move |ctx| {
            let cache = deps.store.root.clone();
            let mut source_hash = None;
            let (result, warnings) = read(&deps, &ctx, &work_dir, |rctx| {
                if v2.is_some() {
                    source_hash = Some(super::v2::maps::source_hash(&path, &ctx.cancel)?);
                }
                let loaded = prepare::client_for(rctx, &cache, &path, v2.is_some())?;
                if let Some(hash) = &source_hash {
                    ensure!(hash == &super::v2::maps::source_hash(&path, &ctx.cancel)?, "读取期间源包已变化");
                }
                Ok(loaded)
            });
            let result = result.and_then(|loaded| {
                ctx.cancel.check()?;
                let mut pack = Pack::new(loaded, &cache, warnings);
                if let Some(state) = &v2 {
                    let analysis = super::v2::analyze(&draft_id, &pack.loaded.source_dir, state, &ctx.cancel);
                    return Ok((pack, analysis));
                }
                deps.runtime.block_on(sides::apply(&mut pack, &crate::data_db::current_path(), &deps.server));
                ctx.cancel.check()?;
                let summary = &pack.loaded.summary;
                let input = super::analyze::Input {
                    source: pack.loaded.source_dir.clone(),
                    cache: cache.clone(),
                    mods: super::testrun::run_mods(&pack.mods, pack.fabric),
                    server: vec![],
                    mc: crate::import::scanner::version_label(&summary.mc_version).to_owned(),
                    loader: summary.loader.clone(),
                };
                let analysis = super::analyze::prepare(&input, &deps, &ctx, &crate::data_db::current_path());
                ctx.cancel.check()?;
                prepare::apply_fabric_sides(&cache, &mut pack.mods, pack.fabric);
                pack.locked = declared_sides(&cache, &pack.mods, pack.fabric);
                Ok((pack, analysis))
            });
            let failed = result.as_ref().err().map(|error| format!("{error:#}"));
            this.finish(&draft_id, false, |draft| match result {
                Ok((pack, analysis)) => {
                    if let Some(state) = &mut draft.v2 {
                        state.source_hash = source_hash;
                    }
                    match analysis {
                        Ok(v) => draft.analysis = Some(v),
                        Err(e) => draft.notice = Some(format!("预检未完成，草稿已保留：{e:#}")),
                    }
                    draft.pack = Some(pack);
                    draft.phase = Phase::Ready;
                }
                Err(_) => draft.phase = Phase::Failed(failed.clone().unwrap_or_default()),
            });
            match failed {
                Some(message) => bail!(message),
                None => {
                    ctx.finish("整合包读取完成");
                    Ok(())
                }
            }
        });
        draft.phase = Phase::Reading { task: task.clone(), server: false };
        Ok(task)
    }

    /// Starts the task that reads a server pack into a ready draft (`loadServerPack`).
    pub fn start_server_read(&self, deps: Deps, id: &str, file: PathBuf) -> Result<String> {
        let mut slot = self.lock();
        let draft = match slot.get_mut(id) {
            Some(draft) if draft.id == id => draft,
            _ => bail!(GONE),
        };
        ensure!(draft.v2.is_none(), "V2只需要单人世界测试");
        // `canSelectServerPack`: not while a test runs.
        ensure!(!draft.tests.busy(), "整合包测试进行中，请等测试结束后再选择服务端整合包");
        let pack = draft.pack_mut()?;
        let (client_mods, fabric) = (pack.mods.clone(), pack.fabric);
        let (work_dir, this, draft_id) = (draft.work_dir.clone(), self.clone(), draft.id.clone());
        let title = format!("读取服务端整合包 {}", file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        let runtime = deps.runtime.clone();
        let tasks = deps.tasks.clone();
        let task = tasks.submit(&runtime, title, format!("modpack-upload-server:{draft_id}"), move |ctx| {
            let cache = deps.store.root.clone();
            let (result, _) = read(&deps, &ctx, &work_dir, |rctx| prepare::server(rctx, &cache, &file, &client_mods, fabric));
            let failed = result.as_ref().err().map(|error| format!("读取服务端ZIP失败：{error:#}"));
            this.finish(&draft_id, true, |draft| {
                draft.phase = Phase::Ready;
                match result {
                    Ok((loaded, merged)) => {
                        draft.notice = None;
                        draft.analysis = None;
                        draft.revision += 1;
                        draft.history.clear();
                        if let Some(pack) = &mut draft.pack {
                            pack.apply_server(&cache, loaded, merged);
                        }
                        // `replaceTesters`: both tests start over with the merged mods.
                        draft.tests.clear_warm();
                        draft.tests.reset();
                    }
                    Err(_) => draft.notice = failed.clone(),
                }
            });
            match failed {
                Some(message) => bail!(message),
                None => {
                    ctx.finish("服务端整合包读取完成");
                    Ok(())
                }
            }
        });
        draft.touch();
        Self::checkpoint(draft);
        draft.phase = Phase::Reading { task: task.clone(), server: true };
        Ok(task)
    }

    pub fn start_analysis(&self, deps: Deps, id: &str) -> Result<String> {
        self.with(id, |draft| {
            ensure!(!draft.tests.busy(), "测试进行中，请等待测试结束");
            let v2 = if let Some(state) = draft.v2.clone() {
                Some((state, draft.pack_mut()?.loaded.source_dir.clone()))
            } else {
                None
            };
            let input = if v2.is_none() { Some(super::analyze::Input::from_draft(draft)?) } else { None };
            let this = self.clone();
            let id = id.to_owned();
            let runtime = deps.runtime.clone();
            let tasks = deps.tasks.clone();
            let task = tasks.submit(&runtime, format!("预检整合包 {}", draft.form.name), format!("modpack-analyze:{id}"), move |ctx| {
                let result = match v2 {
                    Some((state, root)) => super::v2::analyze(&id, &root, &state, &ctx.cancel),
                    None => super::analyze::prepare(&input.unwrap(), &deps, &ctx, &crate::data_db::current_path()),
                };
                let failed = result.as_ref().err().map(|e| format!("{e:#}"));
                this.finish(&id, false, |d| {
                    d.phase = Phase::Ready;
                    d.reconcile_fabric();
                    d.analysis = result.ok();
                    d.notice = failed.clone();
                });
                if let Some(e) = failed {
                    bail!(e);
                }
                ctx.finish("预检完成");
                Ok(())
            });
            Self::checkpoint(draft);
            draft.analysis = None;
            draft.phase = Phase::Reading { task: task.clone(), server: false };
            Ok(task)
        })
    }

    pub fn start_singleplayer(&self, id: &str, needs: tester::Needs, api: crate::api::Client) -> Result<String> {
        let mut slot = self.lock();
        ensure!(!slot.values().any(|d| d.tests.busy()), "另一个整合包正在测试");
        let draft = slot.get_mut(id).context(GONE)?;
        ensure!(draft.phase == Phase::Ready && draft.analysis.is_some(), "请先完成预检");
        let state = draft.v2.as_mut().context("仅V2草稿支持单人测试")?;
        ensure!(state.publication.is_none(), "发布结果待确认");
        state.test = None;
        draft.touch();
        Self::checkpoint(draft);
        let input = super::v2::stage::Input::from_draft(draft)?;
        super::v2::singleplayer::start(self.clone(), input, needs, draft.tests.clone(), api)
    }

    /// Starts the join or server test of a read draft as a launcher task. Preparation fetches missing files before starting Java.
    pub fn start_test(&self, id: &str, target: Target, needs: tester::Needs) -> Result<String> {
        // Reserve the test under the same draft lock used by file edits.
        let mut slot = self.lock();
        ensure!(!slot.values().any(|d| d.tests.busy()), "另一个整合包正在测试，请等待任务完成");
        for (key, d) in slot.iter() {
            if key != id || target != Target::Join || !needs.reuse_server {
                d.tests.clear_warm();
            }
        }
        let draft = slot.get_mut(id).context(GONE)?;
        if let Some(expected) = needs.reviewed_revision {
            ensure!(draft.revision == expected && draft.analysis.is_some(), "预检后草稿已更改，请重新核对风险");
        }
        ensure!(draft.v2.is_none(), "V2草稿须运行单人世界测试");
        let (input, tests) = Self::input(draft, target)?;
        let task = tester::start(&tests, input, needs, self.clone())?;
        draft.attempted_join |= target == Target::Join;
        draft.touch();
        Self::checkpoint(draft);
        Ok(task)
    }

    #[cfg(test)]
    pub(super) fn test_input(&self, id: &str, target: Target) -> Result<(tester::Input, Tests)> {
        self.with(id, |draft| Self::input(draft, target))
    }

    fn input(draft: &mut Draft, target: Target) -> Result<(tester::Input, Tests)> {
        let (summary, work, tests, draft_id) = (draft.summary.clone(), draft.work_dir.join("tests"), draft.tests.clone(), draft.id.clone());
        let name = draft.form.name.clone();
        let version = draft.form.version.clone();
        let revision = draft.revision;
        let modpack_id = draft.update.as_ref().map(|t| t.id.clone());
        let pack = draft.pack_mut()?;
        let mc_version = crate::import::scanner::version_label(&summary.mc_version).to_owned();
        if crate::mc_install::server::ServerRuntime::resolve(&mc_version, &summary.loader).is_none() {
            bail!("不支持{mc_version} {}测试服务端", summary.loader);
        }
        let input = tester::Input {
            target,
            draft_id,
            revision,
            history: super::history::Snapshot::new(pack, name, version, modpack_id),
            name: summary.name.clone(),
            source: pack.loaded.source_dir.clone(),
            server_files: pack.server.as_ref().map(|s| s.loaded.extras.clone()).unwrap_or_default(),
            work,
            mods: pack.mods.clone(),
            fabric: pack.fabric,
            extras: pack.loaded.extras.clone(),
            mc_label: summary.mc_version.clone(),
            mc_version,
            loader: summary.loader.clone(),
        };
        Ok((input, tests))
    }

    /// The standalone download is used only by the live upload test. The launcher
    /// downloads missing jars as part of preflight and test preparation.
    #[cfg(test)]
    pub fn start_download(&self, deps: Deps, id: &str) -> Result<Option<(String, usize)>> {
        let missing = self.with(id, |draft| Ok(prepare::missing_mods(&deps.store.root, &draft.pack_mut()?.mods)))?;
        if missing.is_empty() {
            return Ok(None);
        }
        let count = missing.len();
        let runtime = deps.runtime.clone();
        let tasks = deps.tasks.clone();
        let task = tasks.submit(&runtime, format!("下载{count}个Mod"), format!("modpack-upload-mods:{id}"), move |ctx| download(&deps, &ctx, missing));
        Ok(Some((task, count)))
    }
}

/// Runs a pack reader with the launcher's platform transport and returns its warnings.
pub(super) fn read<T>(deps: &Deps, ctx: &crate::tasks::Context, work_dir: &Path, run: impl FnOnce(&reader::Context) -> Result<T>) -> (Result<T>, Vec<String>) {
    let warnings = Mutex::new(Vec::new());
    let progress = |p: reader::Progress| match p {
        reader::Progress::Phase(text) => ctx.progress(text, None),
        reader::Progress::Percent(text, fraction) => ctx.progress(text, Some(fraction)),
        reader::Progress::Warn(text) => {
            tracing::warn!(warning = %text, "读取整合包警告");
            warnings.lock().unwrap_or_else(PoisonError::into_inner).push(text);
        }
    };
    let rctx = reader::Context {
        runtime: deps.runtime.clone(),
        platforms: platform::Platforms::new(deps.catalog.transport()),
        work_dir: work_dir.to_path_buf(),
        cancel: ctx.cancel.clone(),
        progress: &progress,
    };
    let result = run(&rctx);
    (result, warnings.into_inner().unwrap_or_else(PoisonError::into_inner))
}

/// `createUploadClientModDownloadTask2`: the jars into the content store, eight at a time.
pub(super) fn download(deps: &Deps, ctx: &crate::tasks::Context, mods: Vec<Mod>) -> Result<()> {
    ctx.progress(format!("正在获取{}个Mod的下载地址", mods.len()), Some(0.));
    let requests = crate::pack_install::mod_download_requests(deps, &mods)?;
    let batch = crate::tasks::mods::Batch::new(requests.len());
    deps.runtime.block_on(batch.watch(ctx, async {
        let gate = Arc::new(tokio::sync::Semaphore::new(8));
        let mut set = tokio::task::JoinSet::new();
        for (index, request) in requests.into_iter().enumerate() {
            let (store, cancel, gate, batch) = (deps.store.clone(), ctx.cancel.clone(), gate.clone(), batch.clone());
            set.spawn(async move {
                let _permit = gate.acquire_owned().await?;
                batch.track(index, &request, store.fetch(&request, &cancel, &|_| {})).await
                    .map(drop).map_err(|error| error.context(format!("下载{}失败", request.relative_path)))
            });
        }
        while let Some(joined) = set.join_next().await {
            joined.map_err(|error| anyhow::anyhow!("下载任务意外中断: {error}"))??;
        }
        Ok(())
    }))
}

#[cfg(test)]
impl Drafts {
    pub(super) fn inspect<T>(&self, id: &str, f: impl FnOnce(&mut Draft) -> T) -> T {
        f(self.slot.lock().unwrap().get_mut(id).unwrap())
    }

    pub(super) fn touched(&self, id: &str) -> u64 {
        self.inspect(id, |d| d.last_activity_ms)
    }

    /// A draft whose client pack is read, as the read task leaves it.
    pub(crate) fn insert_read(&self, loaded: Loaded, cache: &Path) -> String {
        let summary = loaded.summary.clone();
        let check = super::Check { summary, v2_target: None, draft: draft::Draft::default(), update: None, problems: vec![], preflight: None };
        let (id, _) = self.create(check, PathBuf::from("pack.zip"), cache.to_path_buf());
        self.with(&id, |draft| {
            std::fs::create_dir_all(&draft.work_dir)?;
            draft.pack = Some(Pack::new(loaded, cache, vec![]));
            Ok(())
        })
        .unwrap();
        id
    }

    pub(super) fn age(&self, by: Duration) {
        if let Some(draft) = self.slot.lock().unwrap().values_mut().next_back() {
            draft.last_activity_ms -= by.as_millis() as u64;
        }
    }

    pub(super) fn set_phase(&self, phase: Phase) {
        if let Some(draft) = self.slot.lock().unwrap().values_mut().next_back() {
            draft.phase = phase;
        }
    }

    pub(super) fn finish_for_test(&self, id: &str, server: bool) {
        self.finish(id, server, |draft| draft.phase = Phase::Ready);
    }

    pub(super) fn work_dir_of(&self, id: &str) -> PathBuf {
        self.root.join(format!("{DIR_PREFIX}{id}"))
    }
}

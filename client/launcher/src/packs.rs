//! Rust pack/import/task UI adapters, game play and the console (all in Rust since J5c).
use crate::{
    AppWindow, CandidateRow, ContentRow, LogRow, OptionDraft, TaskItem, TaskRow,
    api::Client,
    images,
    local_packs::{self, PackList},
    pack_options::{self, Draft},
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
};

/// Same units and rounding as Kotlin `Long.humanFileSize`, which the Compose screen shows.
/// `ModpackDownloadMethodDialog`'s `packTitle`: the non-blank of name and version.
fn prompt_title(name: &str, version: &str) -> String {
    [name.trim(), version.trim()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")
}

pub(crate) fn human_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut value = bytes as f64 / 1024.;
    for unit in ["KB", "MB"] {
        if value < 1024. {
            return format!("{value:.1}{unit}");
        }
        value /= 1024.;
    }
    format!("{value:.1}GB")
}
/// Compose joins the non-blank pack and version names, falling back to the version id.
fn options_title(id: &str, name: &str, version: &str) -> String {
    let title = [name, version]
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() {
        id.to_string()
    } else {
        title
    }
}
pub use crate::local_packs::InstalledPack;
#[path = "play_ui.rs"]
mod play_ui;
enum Reply {
    Scan(u64, Vec<crate::import::scanner::Candidate>),
    ArchiveProgress(u64, String, Option<f32>),
    Archive(u64, Result<crate::import::archive::Preview>),
    Resolved(u64, Result<std::collections::BTreeMap<String, Value>>),
    Directory(u64, PathBuf, Result<Vec<crate::import::scanner::Candidate>>),
    Packs(u64, PackList),
    PackDeleted(u64, Result<()>),
    OptionsLoaded(u64, Result<pack_options::Loaded>),
    OptionsSaved(u64, Draft, bool, Result<()>),
    Pick(u64, String, Result<Option<String>>),
    Image(u64, String, Result<image::RgbaImage>),
    InstallStarted(u64, u64, Result<String>),
    Estimate(u64, crate::tasks::Cancellation, Result<crate::pack_install::preview::Estimate>),
    Recovery(crate::pack_install::tx::Report),
    /// J5c: an installed RDI pack played alone.
    SoloStarted(u64, String, Result<crate::play::Admitted>),
    /// J5c online play: the Microsoft sign-in link, then the resolved identity.
    PlayLink(u64, String),
    OnlineAccount(u64, String, bool, Result<crate::mc_launch::Account>),
}
type ArchiveCache = std::sync::Arc<
    std::sync::Mutex<
        HashMap<
            String,
            (
                crate::import::archive::Preview,
                std::collections::BTreeMap<String, Value>,
            ),
        >,
    >,
>;
pub struct PackUi {
    ui: slint::Weak<AppWindow>,
    runtime: tokio::runtime::Handle,
    api: Option<Client>,
    tx: mpsc::Sender<Reply>,
    rx: mpsc::Receiver<Reply>,
    generation: u64,
    installer: Value,
    native: crate::import::state::State,
    archive_cache: ArchiveCache,
    import_generation: u64,
    archive_cancel: crate::tasks::Cancellation,
    native_tasks: crate::tasks::Manager,
    watched: String,
    task_sample: std::time::Instant,
    refreshed_tasks: HashSet<String>,
    contents: Vec<Value>,
    visible_keys: Vec<String>,
    filter: (String, i32, bool),
    images: std::collections::HashMap<String, slint::Image>,
    pending_images: HashSet<String>,
    failed_images: HashSet<String>,
    packs_generation: u64,
    loaded_packs: Option<Vec<InstalledPack>>,
    pack_dirs: HashMap<String, PathBuf>,
    /// U4e1: the installed packs by version id, for the 模组/材质/光影 pages.
    installed: HashMap<String, InstalledPack>,
    delete_target: Option<InstalledPack>,
    options: OptionsState,
    java_was_enabled: bool,
    candidates: Rc<VecModel<CandidateRow>>,
    picked: Rc<VecModel<CandidateRow>>,
    runtimes: Rc<VecModel<slint::SharedString>>,
    content_rows: Rc<VecModel<ContentRow>>,
    logs: Rc<VecModel<LogRow>>,
    tasks: Rc<VecModel<TaskRow>>,
    task_list: Rc<VecModel<TaskItem>>,
    task: Value,
    cleared_tasks: HashSet<String>,
    collapsed_candidates: HashSet<String>,
    session_id: String,
    install_prompt: Option<(String, String)>,
    /// Changes only with the signed-in session, so a started install survives other resets.
    install_generation: u64,
    pub(crate) prompt_id: u64,
    pub(crate) submitted: Option<(u64, String)>,
    estimating: crate::tasks::Cancellation,
    unlock: Option<String>,
    refetch: Option<String>,
    refetch_run: Option<String>,
    recovering: bool,
    /// J5a: games started by Rust.
    pub play: crate::play::Sessions,
    native_play: Option<play_ui::NativePlay>,
    /// J5c: the Microsoft sign-in of the open play dialog.
    online_login: Option<tokio::task::JoinHandle<()>>,
    play_revision: u64,
}
impl PackUi {
    pub fn wire(ui: &AppWindow, runtime: tokio::runtime::Handle) -> Rc<RefCell<Self>> {
        let (tx, rx) = mpsc::channel();
        let candidates = Rc::new(VecModel::default());
        let picked = Rc::new(VecModel::default());
        let runtimes = Rc::new(VecModel::default());
        let content_rows = Rc::new(VecModel::default());
        let logs = Rc::new(VecModel::default());
        let tasks = Rc::new(VecModel::default());
        let task_list = Rc::new(VecModel::default());
        ui.set_install_candidates(candidates.clone().into());
        ui.set_picked_candidates(picked.clone().into());
        ui.set_install_runtimes(runtimes.clone().into());
        ui.set_install_contents(content_rows.clone().into());
        ui.set_activity_logs(logs.clone().into());
        ui.set_activity_tasks(tasks.clone().into());
        ui.set_activity_task_list(task_list.clone().into());
        let state = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            runtime,
            api: None,
            tx,
            rx,
            generation: 0,
            installer: Value::Null,
            native: Default::default(),
            archive_cache: Default::default(),
            import_generation: 0,
            archive_cancel: Default::default(),
            native_tasks: Default::default(),
            watched: String::new(),
            task_sample: std::time::Instant::now(),
            refreshed_tasks: Default::default(),
            contents: vec![],
            visible_keys: vec![],
            filter: (String::new(), 0, false),
            images: Default::default(),
            pending_images: Default::default(),
            failed_images: Default::default(),
            packs_generation: 0,
            loaded_packs: None,
            pack_dirs: Default::default(),
            installed: Default::default(),
            delete_target: None,
            options: OptionsState::default(),
            java_was_enabled: false,
            candidates,
            picked,
            runtimes,
            content_rows,
            logs,
            tasks,
            task_list,
            task: Value::Null,
            cleared_tasks: Default::default(),
            collapsed_candidates: Default::default(),
            session_id: String::new(),
            install_prompt: None,
            install_generation: 0,
            prompt_id: 0,
            submitted: None,
            estimating: Default::default(),
            unlock: None,
            refetch: None,
            refetch_run: None,
            recovering: false,
            play: Default::default(),
            native_play: None,
            online_login: None,
            play_revision: 0,
        }));
        let weak = Rc::downgrade(&state);
        ui.on_pack_action(move |action, value| {
            if let Some(state) = weak.upgrade() {
                state.borrow_mut().action(action.as_str(), value.as_str());
            }
        });
        let weak = Rc::downgrade(&state);
        ui.on_pack_filter(move |q, k, d| {
            if let Some(state) = weak.upgrade() {
                let mut state = state.borrow_mut();
                state.filter = (q.to_string(), k, d);
                state.render_contents();
            }
        });
        let weak = Rc::downgrade(&state);
        ui.on_pack_proof(move |topic, value| {
            if let Some(state) = weak.upgrade() {
                if let Some(ui) = state.borrow().ui.upgrade() {
                    ui.set_pack_name("测试整合包".into());
                    ui.set_options_title(options_title("", "测试整合包", "1.21.1").into());
                }
                match serde_json::from_str::<Value>(value.as_str()) {
                    Ok(value) if topic == "packOptions.state" => {
                        state.borrow_mut().options_proof(&value)
                    }
                    // Play and console states came from the service, which is gone since J5c.
                    Ok(_) => tracing::warn!(topic = %topic, "不支持的截图样例主题"),
                    Err(error) => tracing::error!(%error,"截图样例数据无效"),
                }
            }
        });
        state
    }
    pub fn connect(&mut self, api: Option<Client>) {
        self.generation += 1;
        // A Microsoft sign-in for the previous RDI account must not finish into the next one.
        if let Some(job) = self.online_login.take() {
            job.abort();
        }
        self.native_play = None;
        self.install_generation += 1;
        self.cancel_prompt();
        self.install_prompt = None;
        self.api = api;
        self.archive_cache.lock().unwrap().clear();
        // A list still loading for the previous session must not reach the next one.
        self.packs_generation += 1;
        self.loaded_packs = None;
        self.pack_dirs.clear();
        self.installed.clear();
        self.delete_target = None;
        self.installer = Value::Null;
        self.archive_cancel.cancel();
        self.import_generation += 1;
        self.native = Default::default();
        self.watched.clear();
        self.task = Value::Null;
        self.pending_images.clear();
        self.failed_images.clear();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_local_play(false);
            ui.set_pack_menu(false);
            ui.set_pack_delete(false);
            ui.set_install_editor(false);
            ui.set_install_missing(false);
            ui.set_install_prompt(false);
            ui.set_discard_options(false);
            ui.set_tasks_running(false);
            self.picked.clear();
            if self.api.is_some() {
                self.refresh_packs();
                if ui.get_pack_screen() == 1 {
                    self.open_native();
                }
            }
        }
    }
    pub fn tasks(&self) -> crate::tasks::Manager {
        self.native_tasks.clone()
    }
    /// Deps for `pack_install`. The catalog opens its identity database, so build it off the UI thread.
    pub(crate) fn install_deps(&self) -> Option<impl FnOnce() -> crate::pack_install::Deps + Send + 'static> {
        let api = self.api.as_ref()?;
        let (server, http) = (api.server().clone(), api.http.clone());
        let (tasks, runtime, sessions) = (self.native_tasks.clone(), self.runtime.clone(), self.play.clone());
        Some(move || {
            let data = crate::paths::data_dir();
            crate::pack_install::Deps {
                server,
                tasks,
                store: crate::content_store::Store {
                    root: data.join("dlc"),
                    downloader: crate::download::Downloader { http: http.clone() },
                },
                catalog: std::sync::Arc::new(crate::catalog::Catalog::new(http, &data)),
                runtime,
                versions: local_packs::versions_dir(),
                prefer_mirror: crate::catalog::transport::prefer_mirror(&data.join("config.toml")),
                sessions,
            }
        })
    }
    /// Shows one task in the task panel.
    pub fn open_task(&mut self, run: &str) {
        self.cleared_tasks.remove(run);
        self.watched = run.into();
        if let Some(task) = self.native_tasks.snapshot(run) {
            self.task = task;
        }
        self.merge_tasks();
        self.render_task();
        self.navigate("tasks");
    }
    /// The download method dialog; `value` is `{modpackId, version, name, size, reinstall}` from
    /// the plaza or a room. `reinstall` (an installed version) asks 「确认重新下载」 first.
    fn cancel_prompt(&mut self) {
        self.estimating.cancel();
        self.prompt_id += 1;
        self.submitted = None;
        self.install_prompt = None;
    }
    pub(crate) fn report(&mut self, ui: &AppWindow, report: crate::pack_install::tx::Report) {
        ui.set_recovery_message(report.message.into());
        ui.set_recovery_unlockable(report.unlock.is_some());
        ui.set_recovery_refetchable(report.refetch.is_some());
        self.refetch = report.refetch;
        ui.set_confirm_unlock(false);
        self.unlock = report.unlock;
    }
    fn recovery(&mut self, manual: bool) {
        if self.recovering || self.refetch_run.is_some() {
            return;
        }
        let unlock = if manual {
            let Some(id) = self.unlock.take() else { return };
            Some(id)
        } else {
            None
        };
        let sessions = self.play.clone();
        let tx = self.tx.clone();
        self.recovering = true;
        self.runtime.spawn_blocking(move || {
            let report = crate::pack_install::tx::recover(&local_packs::versions_dir(), &sessions, unlock.as_deref());
            let _ = tx.send(Reply::Recovery(report));
        });
    }
    fn prompt_install(&mut self, ui: &AppWindow, value: &str) {
        let Ok(v) = serde_json::from_str::<Value>(value) else {
            tracing::error!("安装整合包参数无效");
            return;
        };
        let (id, version) = (text(&v, "modpackId").to_owned(), text(&v, "version").to_owned());
        self.cancel_prompt();
        if let Some(run) = self.native_tasks.active(&crate::pack_install::task_key(&id, &version)) {
            self.open_task(&run);
            return;
        }
        let mut detail = format!("版本{version}");
        if let Some(size) = v["size"].as_u64().filter(|n| *n > 0) {
            detail.push_str(&format!(" · {}", human_file_size(size)));
        }
        ui.set_install_prompt_name(text(&v, "name").into());
        ui.set_install_prompt_title(prompt_title(text(&v, "name"), &version).into());
        ui.set_install_prompt_detail(detail.into());
        if let Err(error) = crate::pack_install::check_ids(&id, &version) {
            ui.set_action_error(error.to_string().into());
            return;
        }
        let target = local_packs::versions_dir().join(crate::pack_install::version_id(&id, &version));
        if target.exists() && !local_packs::installed_version(&target) {
            ui.set_action_error(format!("版本{version}的目录不完整或已停用。请先检查并备份存档，再移走该目录后重试。\n{}", target.display()).into());
            return;
        }
        let repair = v["reinstall"] == true || local_packs::installed_version(&target);
        if repair && !crate::pack_install::REPAIR_ENABLED {
            ui.set_action_error("整合包修复暂未开放，现有文件已保留".into());
            return;
        }
        let source = if repair {
            None
        } else {
            v["fromVersion"].as_str().map(str::to_owned).or_else(|| {
                self.installed
                    .values()
                    .filter(|p| {
                        local_packs::remote_name(&p.id).is_some_and(|(pid, _)| pid.eq_ignore_ascii_case(&id))
                            && p.version != version
                            && p.directory.join("mods").is_dir()
                    })
                    .max_by_key(|p| p.install_time())
                    .map(|p| p.version.clone())
            })
        };
        if source.is_some() || repair {
            ui.set_install_prompt_detail("".into());
        }
        ui.set_install_prompt_step(1);
        ui.set_upgrade_source(source.clone().unwrap_or_default().into());
        ui.set_install_repair(repair);
        ui.set_migrate_data(source.is_some());
        ui.set_recycle_old(false);
        ui.set_copy_worlds(false);
        ui.set_recycle_reason("正在检查旧版本".into());
        ui.set_install_saves("".into());
        ui.set_install_prompt_extras(
            repair
                && crate::pack_install::preview::installed_extras(
                    &local_packs::versions_dir().join(crate::pack_install::version_id(&id, &version)),
                    &id,
                    &version,
                ),
        );
        ui.set_install_prompt(true);
        self.install_prompt = Some((id, version));
        self.estimate_install(ui);
    }
    fn install_update(ui: &AppWindow) -> crate::pack_install::Update {
        let migrate = ui.get_migrate_data() && !ui.get_upgrade_source().is_empty();
        crate::pack_install::Update {
            from_version: migrate.then(|| ui.get_upgrade_source().to_string()),
            migrate_user_data: migrate,
            copy_saves: migrate && ui.get_copy_worlds(),
            remove_old_version: migrate && ui.get_recycle_old() && ui.get_recycle_reason().is_empty(),
            repair: ui.get_install_repair(),
        }
    }
    fn estimate_install(&mut self, ui: &AppWindow) {
        let Some((id, version)) = self.install_prompt.clone() else { return };
        self.estimating.cancel();
        self.estimating = Default::default();
        let cancel = self.estimating.clone();
        let update = Self::install_update(ui);
        let Some(deps) = self.install_deps() else {
            ui.set_estimating(false);
            return;
        };
        let (seq, tx) = (self.prompt_id, self.tx.clone());
        ui.set_install_estimate("正在估算下载量…".into());
        ui.set_estimating(true);
        self.runtime.spawn_blocking(move || {
            let result = crate::pack_install::preview::estimate_update(&deps(), &id, &version, update, &cancel);
            let _ = tx.send(Reply::Estimate(seq, cancel, result));
        });
    }
    fn confirm_install(&mut self, ui: &AppWindow) {
        ui.set_install_prompt(false);
        let Some((modpack_id, version)) = self.install_prompt.take() else {
            return;
        };
        let Some(deps) = self.install_deps() else {
            ui.set_action_error("请先登录".into());
            return;
        };
        let include_extras = ui.get_install_prompt_extras();
        let (tx, generation, seq) = (self.tx.clone(), self.install_generation, self.prompt_id);
        let update = Self::install_update(ui);
        self.estimating.cancel();
        self.runtime.spawn_blocking(move || {
            let deps = deps();
            let result = crate::pack_install::start(
                &deps,
                crate::pack_install::InstallRequest {
                    update,
                    modpack_id,
                    version,
                    include_extras,
                },
            );
            if let Err(error) = &result {
                tracing::error!(error=%format!("{error:#}"),"开始安装整合包失败");
            }
            let _ = tx.send(Reply::InstallStarted(generation, seq, result));
        });
    }
    pub fn has_running_tasks(&self) -> bool {
        self.native_tasks.running()
    }
    pub fn shutdown_tasks(&self) {
        self.native_tasks
            .shutdown(std::time::Duration::from_secs(3));
    }
    fn native_render(&mut self) {
        self.installer(&self.native.value.clone());
    }
    fn open_native(&mut self) {
        self.import_generation += 1;
        self.native = crate::import::state::State::open();
        self.archive_cancel.cancel();
        self.native_render();
        self.scan_native();
    }
    fn scan_native(&mut self) {
        self.native.value["scanning"] = json!(true);
        self.native_render();
        let tx = self.tx.clone();
        let generation = self.import_generation;
        self.runtime.spawn_blocking(move || {
            let data = crate::paths::data_dir();
            let list = crate::import::scanner::scan(&crate::data_db::path(&data), &data.join("mc"));
            let _ = tx.send(Reply::Scan(generation, list));
        });
    }
    fn close_native(&mut self) {
        self.archive_cancel.cancel();
        self.import_generation += 1;
    }
    /// Every import source is owned by Rust. Screen generations discard late results.
    fn import_command(&mut self, action: &str, params: Value) {
        if action == "archive" {
            self.archive_cancel.cancel();
            self.archive_cancel = Default::default();
            self.import_generation += 1;
            self.native.value["archiveLoading"] = json!(true);
            self.native.archive = None;
            self.native.value["editor"] = json!({"source":"reading","archivePath":text(&params,"path"),"canSubmit":false,"previewLoading":true,"progress":"扫描压缩包条目","progressFraction":-1});
            self.native.value["error"] = json!("");
            self.native_render();
            let path = PathBuf::from(text(&params, "path"));
            let Some(api) = &self.api else {
                return;
            };
            let http = api.http.clone();
            let generation = self.import_generation;
            let cancel = self.archive_cancel.clone();
            let tx = self.tx.clone();
            let runtime = self.runtime.clone();
            let cache = self.archive_cache.clone();
            self.runtime.spawn_blocking(move || {
                let key = std::fs::metadata(&path).and_then(|m| {
                    Ok(format!(
                        "{}|{}|{:?}",
                        path.display(),
                        m.len(),
                        m.modified()?
                    ))
                });
                if let Ok(key) = &key {
                    let cached = cache.lock().unwrap().get(key).cloned();
                    if let Some((preview, resolved)) = cached {
                        let _ = tx.send(Reply::Archive(generation, Ok(preview)));
                        let _ = tx.send(Reply::Resolved(generation, Ok(resolved)));
                        return;
                    }
                }
                let catalog = crate::catalog::Catalog::new(http, &crate::paths::data_dir());
                let result = runtime.block_on(crate::download::cancellable(
                    &cancel,
                    crate::import::archive::inspect(
                        &path,
                        &catalog,
                        &cancel,
                        &|stage, fraction| {
                            let _ =
                                tx.send(Reply::ArchiveProgress(generation, stage.into(), fraction));
                        },
                    ),
                ));
                if let Ok(preview) = &result {
                    let copy = preview.clone();
                    let _ = tx.send(Reply::Archive(generation, result));
                    let resolved = runtime.block_on(crate::download::cancellable(
                        &cancel,
                        crate::import::resolver::resolve(&copy, &catalog, &cancel),
                    ));
                    if let (Ok(key), Ok(items)) = (key, &resolved) {
                        let mut cache = cache.lock().unwrap();
                        if cache.len() >= 8 {
                            cache.clear();
                        }
                        cache.insert(key, (copy, items.clone()));
                    }
                    let _ = tx.send(Reply::Resolved(generation, resolved));
                } else {
                    let _ = tx.send(Reply::Archive(generation, result));
                }
            });
            return;
        }
        if matches!(action, "create" | "candidate" | "pickedCandidate" | "back") {
            self.archive_cancel.cancel();
            self.import_generation += 1;
            self.native.value["scanning"] = json!(false);
            self.native.value["directoryLoading"] = json!(false);
        }
        if action == "scan" {
            self.scan_native();
            return;
        }
        if action == "directory" {
            self.archive_cancel.cancel();
            self.import_generation += 1;
            self.native.value["directoryLoading"] = json!(true);
            self.native_render();
            let path = PathBuf::from(text(&params, "path"));
            let tx = self.tx.clone();
            let generation = self.import_generation;
            self.runtime.spawn_blocking(move || {
                let result = crate::import::scanner::directory(&path);
                let _ = tx.send(Reply::Directory(generation, path, result));
            });
            return;
        }
        let index = params["index"].as_u64().unwrap_or(0) as usize;
        if let Err(error) = self.native.action(
            action,
            if action == "optional" {
                text(&params, "key")
            } else {
                text(&params, "value")
            },
            index,
        ) {
            self.native.error(error);
        }
        self.native_render();
    }
    fn merge_tasks(&mut self) {
        let mut all = self.native_tasks.list();
        // Keep newest first within each section. Clearing only affects the player's list.
        all.retain(|t| !self.cleared_tasks.contains(text(t, "runId")));
        all.sort_by_key(task_priority);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_tasks_running(all.iter().any(|t| t["terminal"] == false));
            ui.set_activity_clearable(all.iter().any(|t| t["status"] == 2));
        }
        let rows = all.iter().map(|t| TaskItem {
            title: text(t, "title").into(),
            run: text(t, "runId").into(),
            status: t["status"].as_i64().unwrap_or(0) as i32,
            age: crate::human_time::relative_now(t["createdAt"].as_i64().unwrap_or_default()).into(),
            step: task_step(t).into(),
        }).collect();
        sync(&self.task_list, rows);
        let mut refresh = false;
        for task in &all {
            if task["terminal"] == true && self.refreshed_tasks.insert(text(task, "runId").into()) {
                refresh = true;
                if self.refetch_run.as_deref() == Some(text(task, "runId")) {
                    self.refetch_run = None;
                    if task["status"] == 2 {
                        self.recovery(false);
                    } else if let Some(ui) = self.ui.upgrade() {
                        ui.set_recovery_message(format!("恢复未完成，{}", text(task, "error")).into());
                        ui.set_recovery_refetchable(true);
                    }
                }
            }
        }
        if refresh {
            if let Some(reason) = self.play.blocked_reason()
                && let Some(ui) = self.ui.upgrade()
            {
                if self.unlock.is_none() && self.refetch.is_none() {
                    ui.set_recovery_unlockable(false);
                    ui.set_confirm_unlock(false);
                    ui.set_recovery_message(format!("整合包更新未完成，{reason}").into());
                }
            }
            tracing::info!("Rust任务结束，刷新整合包列表");
            self.refresh_packs();
        }
        let selected = all.iter().find(|t| text(t, "runId") == self.watched).or_else(|| all.first());
        if let Some(task) = selected {
            if task != &self.task {
                self.watched = text(task, "runId").into();
                self.task = task.clone();
                self.render_task();
            }
        } else if !self.task.is_null() || !self.watched.is_empty() {
            self.watched.clear();
            self.task = Value::Null;
            self.render_task();
        }
    }
    fn navigate(&self, target: &str) {
        let weak = self.ui.clone();
        let target = slint::SharedString::from(target);
        let _ = weak.upgrade_in_event_loop(move |ui| ui.invoke_navigate(target));
    }
    pub fn open_pack(&mut self, id: &str, name: &str, version: &str, right: bool) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        ui.set_pack_selected_id(id.into());
        ui.set_pack_has_detail(local_packs::remote_name(id).is_some() || local_packs::v2_main(id));
        ui.set_pack_name(name.into());
        ui.set_options_title(options_title(id, name, version).into());
        if right {
            ui.set_pack_menu(true);
        } else {
            self.begin_play();
        }
    }
    fn begin_play(&mut self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_pack_menu(false);
            ui.set_play_error("".into());
            ui.set_play_device_uri("".into());
            self.native_play = None;
            self.open_native_play(&ui, ui.get_pack_selected_id().as_str());
        }
    }
    /// U4e1: an installed pack from the last list.
    pub fn installed(&self, version_id: &str) -> Option<InstalledPack> {
        self.installed.get(version_id).cloned()
    }
    /// The app takes each finished list; `None` until the next refresh completes.
    pub fn take_packs(&mut self) -> Option<Vec<InstalledPack>> {
        self.loaded_packs.take()
    }
    fn refresh_packs(&mut self) {
        let Some(api) = self.api.clone() else {
            return;
        };
        self.packs_generation += 1;
        tracing::info!(generation = self.packs_generation, "整合包列表刷新");
        if let Some(ui) = self.ui.upgrade() {
            ui.set_packs_loading(true);
            ui.set_packs_error("".into());
        }
        let tx = self.tx.clone();
        let generation = self.packs_generation;
        self.runtime.spawn(async move {
            tracing::info!(generation, "开始读取本地整合包");
            let list = local_packs::load(&api).await;
            let _ = tx.send(Reply::Packs(generation, list));
        });
    }

    fn confirm_delete(&mut self, ui: &AppWindow) {
        let Some(pack) = self.delete_target.take() else {
            return;
        };
        ui.set_pack_delete_busy(true);
        let (tasks, play) = (self.native_tasks.clone(), self.play.clone());
        let (tx, generation) = (self.tx.clone(), self.generation);
        self.runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                crate::pack_install::trash_installed(&tasks, &play, &pack.directory, &pack.id)
            })
            .await
            .context("删除整合包的任务失败")
            .and_then(|result| result);
            let _ = tx.send(Reply::PackDeleted(generation, result));
        });
    }

    fn open_options(&mut self, ui: &AppWindow) {
        let version_id = ui.get_pack_selected_id().to_string();
        self.options = OptionsState {
            generation: self.options.generation + 1,
            ..Default::default()
        };
        // Like Kotlin's loading snapshot: defaults, not the previous pack's values.
        ui.set_options_draft(to_ui(&Draft::default()));
        self.render_options(ui);
        ui.set_options_error("".into());
        let tx = self.tx.clone();
        let generation = self.options.generation;
        self.runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                pack_options::load(&crate::data_db::current_path(), &version_id)
            })
            .await
            .context("读取整合包设置失败")
            .and_then(|r| r);
            let _ = tx.send(Reply::OptionsLoaded(generation, result));
        });
    }
    fn render_options(&self, ui: &AppWindow) {
        let o = &self.options;
        ui.set_options_loading(o.saved.is_none() && !o.failed);
        ui.set_options_enabled(o.saved.is_some() && !o.failed && !o.saving);
        ui.set_options_total_memory(o.total_memory_mb);
        ui.set_options_dirty(
            o.saved
                .as_ref()
                .is_some_and(|saved| *saved != from_ui(&ui.get_options_draft())),
        );
    }
    /// Kotlin `updateDraft`: a new draft clears the error and recomputes dirty.
    fn options_update(&mut self, ui: &AppWindow) {
        let mut d = ui.get_options_draft();
        if d.java_custom_enabled && !self.java_was_enabled && d.java_path.is_empty() {
            // Kotlin offered `globalJavaPath`, the Java the launcher found at startup.
            if let crate::java_runtime::State::Found(jdk) = crate::java_runtime::state() {
                d.java_path = jdk.java().display().to_string().into();
            }
            ui.set_options_draft(d.clone());
        }
        self.java_was_enabled = d.java_custom_enabled;
        ui.set_options_error("".into());
        self.render_options(ui);
    }
    fn save_options(&mut self, ui: &AppWindow, back: bool) {
        let o = &self.options;
        if o.saved.is_none() || o.failed || o.saving {
            return;
        }
        let sessions = self.play.clone();
        self.options.saving = true;
        self.render_options(ui);
        let draft = from_ui(&ui.get_options_draft());
        let version_id = ui.get_pack_selected_id().to_string();
        let total = self.options.total_memory_mb;
        let tx = self.tx.clone();
        let generation = self.options.generation;
        self.runtime.spawn(async move {
            let saved = draft.clone();
            let result = tokio::task::spawn_blocking(move || {
                pack_options::save(&sessions, &crate::data_db::current_path(), &version_id, &draft, total)
            })
            .await
            .context("保存整合包设置失败")
            .and_then(|r| r);
            let _ = tx.send(Reply::OptionsSaved(generation, saved, back, result));
        });
    }
    pub fn action(&mut self, action: &str, value: &str) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        match action {
            "installer.open" => {
                self.open_native();
            }
            "installer.close" if self.installer.is_null() => {}
            "installer.close" => {
                self.close_native();
                self.installer = Value::Null;
            }
            "installer.dismissError" if self.installer.is_null() => {}
            "installer.pickArchive" | "installer.pickDirectory" | "options.pickJdk" => {
                self.pick(action)
            }
            "installer.install" | "installer.confirmMissing" => {
                ui.set_install_can_submit(false);
                if self
                    .native
                    .archive
                    .as_ref()
                    .is_some_and(|p| !p.unavailable.is_empty())
                    && !action.ends_with("confirmMissing")
                {
                    self.native.value["editor"]["confirmMissingFiles"] = json!(true);
                    self.native_render();
                    return;
                }
                {
                    match self.native.request() {
                        Ok(mut request) => {
                            if let Some(preview) = &self.native.archive {
                                let Some(api) = &self.api else {
                                    return;
                                };
                                request.archive = Some(crate::import::archive::Selection {
                                    preview: preview.clone(),
                                    optional: self.native.optional.clone(),
                                    store: crate::content_store::Store {
                                        root: crate::paths::data_dir().join("dlc"),
                                        downloader: crate::download::Downloader {
                                            http: api.http.clone(),
                                        },
                                    },
                                    runtime: self.runtime.clone(),
                                });
                            }
                            let id = uuid::Uuid::now_v7().to_string();
                            let versions = local_packs::versions_dir();
                            let verb = if request.source.is_some() || request.archive.is_some() {
                                "导入"
                            } else {
                                "创建"
                            };
                            let title = format!("{verb}整合包{}", request.name.trim());
                            let dedupe = format!("local-modpack-install:{id}");
                            let run = self.native_tasks.submit(
                                &self.runtime,
                                title,
                                dedupe,
                                move |context| {
                                    crate::import::installer::install(
                                        &versions, &id, &request, &context,
                                    )
                                },
                            );
                            self.watched = run;
                            self.import_generation += 1;
                            self.native.value = Value::Null;
                            self.installer = Value::Null;
                            self.merge_tasks();
                            self.navigate("packs");
                            self.navigate("tasks");
                        }
                        Err(error) => {
                            self.native.error(error);
                            self.native_render();
                        }
                    }
                }
            }
            "installer.group" => {
                if !self.collapsed_candidates.remove(value) {
                    self.collapsed_candidates.insert(value.into());
                }
                self.installer(&self.installer.clone());
            }
            "installer.optionalIndex" => {
                if let Some(key) = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| self.visible_keys.get(i))
                    .cloned()
                    && self
                        .contents
                        .iter()
                        .any(|v| text(v, "key") == key && v["optional"] == true)
                {
                    self.import_command("optional", json!({"action":"optional","key":key}));
                }
            }
            "installer.retryArchive" => {
                self.import_command("archive",json!({"action":"archive","path":text(&self.installer["editor"],"archivePath")}));
            }
            a if a.starts_with("installer.") => {
                let command = a.trim_start_matches("installer.");
                self.import_command(command,json!({"action":command,"value":value,"index":value.parse::<usize>().unwrap_or(0)}));
            }
            "packs.refresh" => self.refresh_packs(),
            "delete.ask" if !ui.get_pack_delete_busy() => {
                ui.set_pack_menu(false);
                let Some(pack) = self.installed.get(value).cloned() else {
                    ui.set_action_error("找不到这个整合包，请刷新列表".into());
                    return;
                };
                ui.set_pack_delete_name(options_title(&pack.id, &pack.name, &pack.version).into());
                self.delete_target = Some(pack);
                ui.set_pack_delete(true);
            }
            "delete.cancel" if !ui.get_pack_delete_busy() => {
                self.delete_target = None;
                ui.set_pack_delete(false);
            }
            "delete.confirm" => self.confirm_delete(&ui),
            "menu" => {
                ui.set_pack_menu(false);
                match value {
                    "0" => self.begin_play(),
                    "1" => {
                        self.open_options(&ui);
                        self.navigate("options");
                    }
                    "2" => match self.pack_dirs.get(ui.get_pack_selected_id().as_str()) {
                        Some(path) => self.open_directory(&path.to_string_lossy()),
                        None => ui.set_action_error("找不到这个整合包，请刷新列表".into()),
                    },
                    "3" => ui.invoke_plaza_action("installed".into(), ui.get_pack_selected_id()),
                    // 创建多人房间 uses the exact installed version.
                    "4" => {
                        let id = ui.get_pack_selected_id();
                        if local_packs::v2_main(&id) {
                            ui.invoke_notify("请打开单人存档或创建新世界，再从游戏内的DM菜单创建房间".into());
                            return;
                        }
                        let Some((pack_id, version)) = local_packs::remote_name(&id) else {
                            return;
                        };
                        if !self.installed.contains_key(id.as_str()) {
                            ui.set_action_error("找不到这个整合包，请刷新列表".into());
                            return;
                        }
                        crate::mcp_ui::request_host(&ui, &pack_id, &version);
                    }
                    _ => {}
                }
            }
            "options.update" => self.options_update(&ui),
            "options.reset" => {
                ui.set_options_draft(to_ui(&Draft::default()));
                self.options_update(&ui);
            }
            "options.save" | "options.saveBack" => {
                self.options_update(&ui);
                self.save_options(&ui, action.ends_with("saveBack"));
            }
            "options.discard" => {
                ui.set_options_dirty(false);
                self.navigate("back");
            }
            "options.close" => {
                self.options = OptionsState {
                    generation: self.options.generation + 1,
                    ..Default::default()
                };
            }
            "play.nickname" => {
                ui.set_play_nonstandard_name(!standard_name(value));
            }
            "play.browser" => self.open_url(value),
            "play.cancel" => {
                ui.set_local_play(false);
                ui.set_play_busy(false);
                self.cancel_native_play();
            }
            "java.install" => self.install_java(),
            "play.start" | "play.duplicate" => self.start_native_play(&ui, action == "play.duplicate"),
            "tasks.subscribe" => {
                self.merge_tasks();
            }
            "install.update" => {
                if let Some(p) = self.installed.get(value)
                    && let Some(latest) = &p.latest
                    && let Some((id, old)) = local_packs::remote_name(value)
                {
                    let prompt = json!({"name":p.name,"modpackId":id,"version":latest,"fromVersion":old});
                    self.prompt_install(&ui, &prompt.to_string());
                }
            }
            "recovery.retry" => self.recovery(false),
            "recovery.refetch" if !self.recovering && self.refetch_run.is_none() => {
                let Some(id) = self.refetch.clone() else { return };
                let Some(deps) = self.install_deps() else {
                    ui.set_action_error("请先登录".into());
                    return;
                };
                let run = self.native_tasks.submit(&self.runtime, "重新获取官方文件并修复".into(),
                    format!("repair-recovery:{id}"), move |ctx| crate::pack_install::tx::refetch(&deps(), &ctx, &id));
                self.refetch_run = Some(run.clone());
                ui.set_recovery_refetchable(false);
                ui.set_recovery_message("正在重新获取官方文件，请在任务中心查看进度".into());
                self.open_task(&run);
            }
            "recovery.unlock" if ui.get_confirm_unlock() => self.recovery(true),
            "install.prompt" => self.prompt_install(&ui, value),
            "install.cancel" => {
                ui.set_install_prompt(false);
                self.cancel_prompt();
            }
            "install.estimate" => self.estimate_install(&ui),
            "install.confirm" => self.confirm_install(&ui),
            "install.open" => self.open_task(value),
            "tasks.cancel" => {
                let run = if value.is_empty() {
                    self.watched.clone()
                } else {
                    value.to_owned()
                };
                self.native_tasks.cancel(&run);
            }
            "tasks.watch" => {
                self.cleared_tasks.remove(value);
                self.watched = value.into();
                self.merge_tasks();
            }
            "tasks.clear" => {
                for task in self.native_tasks.list() {
                    if task["status"] == 2 && self.refreshed_tasks.contains(text(&task, "runId")) {
                        self.cleared_tasks.insert(text(&task, "runId").to_owned());
                    }
                }
                self.merge_tasks();
            }
            "console.subscribe" | "console.select" | "console.clear" => self.console_action(action, value),
            "console.export" => self.export(ui.get_activity_log_text().to_string()),
            _ => {}
        }
    }
    fn open_url(&self, url: &str) {
        let url = url.to_owned();
        let tx = self.tx.clone();
        let generation = self.generation;
        self.runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || webbrowser::open(&url).map(|_| None))
                .await
                .context("打开页面失败")
                .and_then(|v| v.map_err(Into::into));
            let _ = tx.send(Reply::Pick(generation, "browser".into(), result));
        });
    }
    fn pick(&self, kind: &str) {
        let kind = kind.to_owned();
        let tx = self.tx.clone();
        let generation = self.generation;
        self.runtime.spawn(async move {
            let dialog = rfd::AsyncFileDialog::new();
            let file = if kind == "installer.pickArchive" {
                let dialog = dialog
                    .set_title("选择客户端安装包")
                    .add_filter("整合包安装包", &["zip", "mrpack"]);
                let dialog = if let Some(home) =
                    std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
                {
                    dialog.set_directory(std::path::PathBuf::from(home).join("Downloads"))
                } else {
                    dialog
                };
                dialog.pick_file().await
            } else {
                dialog
                    .set_title(if kind == "options.pickJdk" {
                        "选择JDK目录"
                    } else {
                        "选择整合包所在的文件夹"
                    })
                    .pick_folder()
                    .await
            };
            let _ = tx.send(Reply::Pick(
                generation,
                kind,
                Ok(file.map(|f| f.path().to_string_lossy().into_owned())),
            ));
        });
    }
    fn export(&self, text: String) {
        let tx = self.tx.clone();
        let generation = self.generation;
        self.runtime.spawn(async move {
            let result = async {
                let Some(file) = rfd::AsyncFileDialog::new()
                    .set_title("导出日志")
                    .set_file_name("minecraft-console.log")
                    .save_file()
                    .await
                else {
                    return Ok(None);
                };
                file.write(text.as_bytes()).await?;
                Ok(Some("日志已导出".into()))
            }
            .await;
            let _ = tx.send(Reply::Pick(generation, "export".into(), result));
        });
    }
    pub fn tick(&mut self) {
        self.tick_play();
        // Rust tasks publish freely; the UI samples them like Kotlin's sample(34).
        if self.task_sample.elapsed() >= std::time::Duration::from_millis(34) {
            self.task_sample = std::time::Instant::now();
            self.merge_tasks();
        }
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::SoloStarted(g, version_id, result) if g == self.generation => self.solo_started(&version_id, result),
                Reply::PlayLink(g, uri) if g == self.generation => self.play_link(&uri),
                Reply::OnlineAccount(g, version_id, allow_duplicate, result) if g == self.generation => {
                    self.online_resolved(&version_id, allow_duplicate, result)
                }
                Reply::Estimate(seq, cancel, result) if !cancel.cancelled() && seq == self.prompt_id && self.install_prompt.is_some() => {
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_estimating(false);
                        match result {
                            Ok(e) => {
                                ui.set_install_estimate(e.description.into());
                                ui.set_recycle_reason(if crate::pack_install::REPLACEMENT_ENABLED {
                                    e.disabled_reason.into()
                                } else {
                                    "暂不支持回收旧版".into()
                                });
                                ui.set_install_saves(e.saves.into());
                            }
                            Err(error) => {
                                tracing::warn!(%error,"估算整合包下载量失败");
                                ui.set_install_estimate("暂时无法估算下载量".into());
                                ui.set_recycle_reason("无法确认旧版状态，请保留旧版".into());
                                ui.set_install_saves("同时复制单人存档（跳过导入标记副本）".into());
                            }
                        }
                    }
                }
                Reply::Recovery(report) => {
                    self.recovering = false;
                    if let Some(ui) = self.ui.upgrade() {
                        self.report(&ui, report);
                    }
                    self.refresh_packs();
                }
                Reply::InstallStarted(g, seq, result) if g == self.install_generation => match result {
                    Ok(run) => {
                        if seq == self.prompt_id {
                            self.submitted = Some((seq, run.clone()));
                        }
                        self.open_task(&run)
                    }
                    Err(error) => {
                        if seq == self.prompt_id {
                            self.cancel_prompt();
                        }
                        if let Some(ui) = self.ui.upgrade() {
                            ui.set_action_error(format!("{error}").into());
                        }
                    }
                },
                Reply::ArchiveProgress(g, stage, fraction) if g == self.import_generation => {
                    self.native.value["editor"]["progress"] = json!(stage);
                    self.native.value["editor"]["progressFraction"] =
                        json!(fraction.unwrap_or(-1.));
                    self.native_render();
                }
                Reply::Archive(g, result) if g == self.import_generation => {
                    match result {
                        Ok(preview) => self.native.preview(preview),
                        Err(error) => {
                            self.native.value["archiveLoading"] = json!(false);
                            self.native.error(error);
                        }
                    }
                    self.native_render();
                }
                Reply::Resolved(g, result) if g == self.import_generation => {
                    match result {
                        Ok(items) => {
                            if let Some(contents) =
                                self.native.value["editor"]["contents"].as_array_mut()
                            {
                                for row in contents {
                                    if let Some(item) = items.get(text(row, "key")) {
                                        for key in ["name", "detail", "icon"] {
                                            row[key] = item[key].clone();
                                        }
                                    }
                                }
                            }
                        }
                        Err(error) => tracing::warn!(%error, "归档内容识别失败"),
                    }
                    self.native_render();
                }
                Reply::Scan(g, list) if g == self.import_generation => {
                    self.native.candidates(list);
                    self.native_render();
                }
                Reply::Directory(g, path, result) if g == self.import_generation => {
                    self.native.directory(path, result);
                    self.native_render();
                }
                Reply::Packs(g, list) if g == self.packs_generation => {
                    tracing::info!(generation = g, count = list.packs.len(), "整合包列表已读取");
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_packs_loading(false);
                        ui.set_packs_error(list.error.as_str().into());
                    }
                    self.pack_dirs = list
                        .packs
                        .iter()
                        .map(|p| (p.id.clone(), p.directory.clone()))
                        .collect();
                    self.installed = list.packs.iter().map(|p| (p.id.clone(), p.clone())).collect();
                    self.loaded_packs = Some(list.packs);
                }
                Reply::PackDeleted(generation, result) => {
                    if let Some(ui) = self.ui.upgrade() {
                        ui.set_pack_delete_busy(false);
                        ui.set_pack_delete(false);
                        match result {
                            Ok(()) if generation == self.generation => ui.invoke_notify("已将整合包移入回收站".into()),
                            Ok(()) => {}
                            Err(error) => {
                                tracing::warn!(error = %format!("{error:#}"), "删除本地整合包失败");
                                if generation == self.generation {
                                    ui.set_action_error(format!("{error:#}").into());
                                }
                            }
                        }
                    }
                    self.refresh_packs();
                }
                Reply::OptionsLoaded(g, result) if g == self.options.generation => {
                    let Some(ui) = self.ui.upgrade() else {
                        continue;
                    };
                    match result {
                        Ok(loaded) => {
                            self.java_was_enabled = loaded.draft.java_custom_enabled;
                            self.options.total_memory_mb = loaded.total_memory_mb;
                            ui.set_options_draft(to_ui(&loaded.draft));
                            self.options.saved = Some(loaded.draft);
                        }
                        Err(error) => {
                            tracing::warn!(error = %format!("{error:#}"), "读取整合包设置失败");
                            self.options.failed = true;
                            ui.set_options_error(
                                format!("读取整合包设置失败：{}", root_message(&error)).into(),
                            );
                        }
                    }
                    self.render_options(&ui);
                }
                Reply::OptionsSaved(g, draft, back, result) if g == self.options.generation => {
                    let Some(ui) = self.ui.upgrade() else {
                        continue;
                    };
                    self.options.saving = false;
                    match result {
                        Ok(()) => {
                            self.options.saved = Some(draft);
                            self.render_options(&ui);
                            if back {
                                ui.set_options_dirty(false);
                                self.navigate("back");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(error = %format!("{error:#}"), "保存整合包设置失败");
                            ui.set_options_error(
                                format!("保存整合包设置失败：{}", root_message(&error)).into(),
                            );
                            self.render_options(&ui);
                        }
                    }
                }
                Reply::Pick(g, kind, result) if g == self.generation => match result {
                    Ok(Some(path)) => match kind.as_str() {
                        "installer.pickArchive" | "installer.pickDirectory" => {
                            let action = if kind.ends_with("Archive") {
                                "archive"
                            } else {
                                "directory"
                            };
                            self.import_command(action, json!({"action":action,"path":path}));
                        }
                        "options.pickJdk" => {
                            if let Some(ui) = self.ui.upgrade() {
                                let mut d = ui.get_options_draft();
                                d.java_path = path.into();
                                ui.set_options_draft(d);
                                self.options_update(&ui);
                            }
                        }
                        "export" => {
                            if let Some(ui) = self.ui.upgrade() {
                                ui.invoke_notify(path.into());
                            }
                        }
                        _ => {}
                    },
                    Ok(None) => {}
                    Err(e) => {
                        if let Some(ui) = self.ui.upgrade() {
                            ui.set_action_error(format!("{e:#}").into());
                        }
                    }
                },
                Reply::Image(g, key, result) if g == self.generation => {
                    self.pending_images.remove(&key);
                    match result {
                        Ok(image) => {
                            self.images.insert(key, images::to_slint(&image));
                        }
                        Err(error) => {
                            tracing::warn!(%error,"整合包内容图标加载失败");
                            self.failed_images.insert(key);
                        }
                    }
                    self.render_contents();
                }
                _ => {}
            }
        }
    }
    fn open_directory(&self, path: &str) {
        let path = path.to_owned();
        let tx = self.tx.clone();
        let generation = self.generation;
        self.runtime.spawn(async move {
            let result = tokio::task::spawn_blocking(move || {
                #[cfg(windows)]
                let output = std::process::Command::new("explorer.exe")
                    .arg(&path)
                    .spawn();
                #[cfg(target_os = "macos")]
                let output = std::process::Command::new("open").arg(&path).spawn();
                #[cfg(all(not(windows), not(target_os = "macos")))]
                let output = std::process::Command::new("xdg-open").arg(&path).spawn();
                output.map(|_| None).map_err(anyhow::Error::from)
            })
            .await
            .context("打开目录失败")
            .and_then(|v| v);
            let _ = tx.send(Reply::Pick(generation, "directory".into(), result));
        });
    }
    fn installer(&mut self, v: &Value) {
        self.installer = v.clone();
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let e = &v["editor"];
        ui.set_install_editor(e.is_object());
        ui.set_install_scanning(v["scanning"] == true);
        ui.set_install_loading(
            v["archiveLoading"] == true
                || v["directoryLoading"] == true
                || e["previewLoading"] == true,
        );
        ui.set_install_can_submit(e["canSubmit"] == true);
        ui.set_install_version_selectable(e["versionSelectable"] == true);
        ui.set_install_include_saves(e["includeSaves"] == true);
        ui.set_install_source(text(e, "source").into());
        ui.set_install_source_directory(text(e, "sourceDirectory").into());
        ui.set_install_error(text(v, "error").into());
        ui.set_install_progress(text(e, "progress").into());
        ui.set_install_progress_fraction(e["progressFraction"].as_f64().unwrap_or(-1.) as f32);
        ui.set_install_name(text(e, "name").into());
        ui.set_install_comment(text(e, "comment").into());
        ui.set_install_icon(text(e, "iconUrl").into());
        ui.set_install_missing(e["confirmMissingFiles"] == true);
        let missing: Vec<_> = array(e, "missingFiles")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        ui.set_install_missing_count(missing.len() as i32);
        ui.set_install_missing_text(format!("这些文件的作者不允许第三方下载，或者在CurseForge上找不到。继续导入将不包含它们，你可以之后自己放进整合包文件夹。\n{}",missing.iter().map(|name| format!("· {name}")).collect::<Vec<_>>().join("\n")).into());
        let candidates = |key| {
            let mut seen = HashSet::new();
            array(v, key)
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let group = text(c, "directory").to_string();
                    CandidateRow {
                        name: text(c, "name").into(),
                        detail: format!("{} / {}", text(c, "mcVersion"), text(c, "modLoader"))
                            .into(),
                        index: i as i32,
                        header: seen.insert(group.clone()),
                        collapsed: self.collapsed_candidates.contains(&group),
                        group: group.into(),
                    }
                })
                .collect()
        };
        sync(&self.candidates, candidates("candidates"));
        sync(&self.picked, candidates("pickedCandidates"));
        let runtimes = array(v, "runtimes");
        sync(
            &self.runtimes,
            runtimes.iter().map(|r| text(r, "label").into()).collect(),
        );
        ui.set_install_runtime_index(
            runtimes
                .iter()
                .position(|r| r["mcVersion"] == e["mcVersion"] && r["modLoader"] == e["modLoader"])
                .unwrap_or(0) as i32,
        );
        self.contents = array(e, "contents").to_vec();
        let size: u64 = self
            .contents
            .iter()
            .filter(|f| f["selected"] == true)
            .filter_map(|f| f["size"].as_u64())
            .sum();
        ui.set_install_size(human_file_size(size).into());
        self.render_contents();
    }
    fn render_contents(&mut self) {
        let (query, kind, descending) = &self.filter;
        let query = query.to_lowercase();
        let mut files: Vec<_> = self
            .contents
            .iter()
            .filter(|f| {
                let name = text(f, "name");
                let k = text(f, "kind");
                (query.is_empty() || name.to_lowercase().contains(&query))
                    && (*kind == 0
                        || ["", "Mod", "资源包", "光影"]
                            .get(*kind as usize)
                            .is_some_and(|wanted| k == *wanted))
            })
            .collect();
        files.sort_by_key(|a| text(a, "name").to_lowercase());
        if *descending {
            files.reverse();
        }
        self.visible_keys = files.iter().map(|f| text(f, "key").into()).collect();
        let mut requested = vec![];
        let rows = files
            .iter()
            .map(|f| {
                let key = text(f, "icon");
                let image = self.images.get(key).cloned();
                if !key.is_empty()
                    && image.is_none()
                    && !self.pending_images.contains(key)
                    && !self.failed_images.contains(key)
                {
                    requested.push(key.to_string());
                }
                ContentRow {
                    name: text(f, "name").into(),
                    detail: text(f, "detail").into(),
                    selection: match (f["optional"] == true, f["selected"] == true) {
                        (true, true) => 1,
                        (true, false) => 2,
                        (false, _) => 3,
                    },
                    kind: text(f, "kind").into(),
                    icon: image.unwrap_or_default(),
                    image_state: if key.is_empty() {
                        2
                    } else if self.images.contains_key(key) {
                        1
                    } else if self.failed_images.contains(key) {
                        3
                    } else {
                        0
                    },
                    ..Default::default()
                }
            })
            .collect();
        sync(&self.content_rows, rows);
        if let Some(api) = &self.api {
            for key in requested
                .into_iter()
                .take(5_usize.saturating_sub(self.pending_images.len()))
            {
                self.pending_images.insert(key.clone());
                let http = api.http.clone();
                let tx = self.tx.clone();
                let generation = self.generation;
                self.runtime.spawn(async move {
                    let image = images::icon(&http, &key, 80).await;
                    let _ = tx.send(Reply::Image(generation, key, image));
                });
            }
        }
    }
    /// Screenshot fixtures only (the `pack-fixture` probe command); real options come from `pack_options`.
    fn options_proof(&mut self, v: &Value) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let d = &v["draft"];
        self.java_was_enabled = d["javaCustomEnabled"] == true;
        ui.set_options_loading(v["loading"] == true);
        ui.set_options_enabled(
            v["loading"] != true && v["loadFailed"] != true && v["saving"] != true,
        );
        ui.set_options_dirty(v["dirty"] == true);
        ui.set_options_error(text(v, "error").into());
        ui.set_options_total_memory(v["totalMemoryMb"].as_i64().unwrap_or(0) as i32);
        ui.set_options_draft(OptionDraft {
            java_custom_enabled: d["javaCustomEnabled"] == true,
            java_path: text(d, "javaPath").into(),
            memory_custom_enabled: d["memoryCustomEnabled"] == true,
            max_memory_text: text(d, "maxMemoryText").into(),
            jdwp_enabled: d["jdwpEnabled"] == true,
            jdwp_param: text(d, "jdwpParam").into(),
            custom_jvm_params: text(d, "customJvmParams").into(),
            forgeguard_disabled: d["forgeguardDisabled"] == true,
        });
        if v["navigateBack"] == true {
            ui.set_options_dirty(false);
            self.navigate("back");
        }
    }
    fn render_task(&mut self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_activity_run(self.watched.clone().into());
            ui.set_activity_status(self.task["status"].as_i64().unwrap_or_default() as i32);
            ui.set_activity_step(task_step(&self.task).into());
            ui.set_activity_retryable(self.native_tasks.failed_test(&self.watched).is_some());
            ui.set_activity_can_cancel(self.task["canCancel"] == true);
            ui.set_activity_title(text(&self.task, "title").into());
            ui.set_activity_message(text(&self.task, "message").into());
            ui.set_activity_error(text(&self.task, "error").into());
            ui.set_activity_fraction(self.task["fraction"].as_f64().unwrap_or(-1.) as f32);
        }
        sync(
            &self.tasks,
            array(&self.task, "rows")
                .iter()
                .filter(|r| r["group"] != true)
                .map(|r| TaskRow {
                    title: text(r, "title").into(),
                    detail: text(r, "detail").into(),
                    depth: r["depth"].as_i64().unwrap_or(0) as i32,
                    group: r["group"] == true,
                    expanded: true,
                    status: r["status"].as_i64().unwrap_or(0) as i32,
                    progress: r["fraction"].as_f64().unwrap_or(-1.) as f32,
                })
                .collect(),
        );
    }
}
#[derive(Default)]
struct OptionsState {
    /// Bumped on open and close, so a late reply for another pack is dropped.
    generation: u64,
    /// The last loaded or saved draft; `None` while loading.
    saved: Option<Draft>,
    failed: bool,
    saving: bool,
    total_memory_mb: i32,
}
fn to_ui(d: &Draft) -> OptionDraft {
    OptionDraft {
        java_custom_enabled: d.java_custom_enabled,
        java_path: d.java_path.as_str().into(),
        memory_custom_enabled: d.memory_custom_enabled,
        max_memory_text: d.max_memory_text.as_str().into(),
        jdwp_enabled: d.jdwp_enabled,
        jdwp_param: d.jdwp_param.as_str().into(),
        custom_jvm_params: d.custom_jvm_params.as_str().into(),
        forgeguard_disabled: d.forgeguard_disabled,
    }
}
fn from_ui(d: &OptionDraft) -> Draft {
    Draft {
        java_custom_enabled: d.java_custom_enabled,
        java_path: d.java_path.to_string(),
        memory_custom_enabled: d.memory_custom_enabled,
        max_memory_text: d.max_memory_text.to_string(),
        jdwp_enabled: d.jdwp_enabled,
        jdwp_param: d.jdwp_param.to_string(),
        custom_jvm_params: d.custom_jvm_params.to_string(),
        forgeguard_disabled: d.forgeguard_disabled,
    }
}
/// Kotlin showed `cause.message`: the innermost reason, without the context chain.
fn root_message(error: &anyhow::Error) -> String {
    error.root_cause().to_string()
}
fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
fn array<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn sync<T: Clone + PartialEq + 'static>(model: &Rc<VecModel<T>>, rows: Vec<T>) {
    while model.row_count() > rows.len() {
        model.remove(model.row_count() - 1);
    }
    for (i, row) in rows.into_iter().enumerate() {
        if i >= model.row_count() {
            model.push(row);
        } else if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
}
fn task_priority(task: &Value) -> u8 {
    match task["status"].as_u64() {
        Some(0 | 1) => 0,
        Some(3) => 1,
        _ => 2,
    }
}

fn task_step(task: &Value) -> String {
    let rows = array(task, "rows");
    if rows.first().is_none_or(|row| row["group"] != true) || rows.len() < 2 {
        return String::new();
    }
    let count = rows.len() - 1;
    let step = rows[1..].iter().take_while(|r| r["status"] == 2).count() + 1;
    format!("第{}/{count}步", step.min(count))
}

fn standard_name(name: &str) -> bool {
    let n = name.trim();
    (3..=16).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_title_joins_non_blank_name_and_version() {
        assert_eq!(prompt_title("测试包", "1.0"), "测试包 1.0");
        assert_eq!(prompt_title(" 测试包 ", ""), "测试包");
        assert_eq!(prompt_title("", ""), "");
    }

    #[test]
    fn file_size_matches_kotlin_units() {
        assert_eq!(human_file_size(0), "0B");
        assert_eq!(human_file_size(1023), "1023B");
        assert_eq!(human_file_size(1024), "1.0KB");
        assert_eq!(human_file_size(1536), "1.5KB");
        assert_eq!(human_file_size(5 * 1024 * 1024), "5.0MB");
        assert_eq!(human_file_size(3 * 1024 * 1024 * 1024), "3.0GB");
    }

    #[test]
    fn options_title_joins_names_like_compose() {
        assert_eq!(
            options_title("v1", "测试整合包", "1.21.1"),
            "测试整合包 1.21.1"
        );
        assert_eq!(options_title("v1", "测试整合包", " "), "测试整合包");
        assert_eq!(options_title("v1", "", ""), "v1");
    }
}

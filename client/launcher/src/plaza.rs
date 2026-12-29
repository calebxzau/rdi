//! Authenticated browse flow for the RDI modpack plaza.
use crate::{
    AppWindow, ModEditRow, ModTile, PlazaCard, PlazaEdit, PlazaFilters, PlazaPack, PlazaVersion,
    api::Client,
    app::name_placeholder,
    images, local_packs,
    mod_cards::{self, ModCards, initial},
    pack_install::mods::Mod,
    packs::human_file_size,
    rooms::mods,
};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
};

pub(crate) mod author;
mod author_ui;
pub(crate) mod edit;
pub(crate) mod model;
pub(crate) mod v2;
mod upload_guide;

use model::{BaseWorld, Detail, PAGE_SIZE, Page, Version, can_manage, next_offset, pack_id, visible, visible_versions};

const SORTS: [(&str, &str); 3] = [
    ("最近更新", "UPDATED"),
    ("最多游玩", "POPULAR"),
    ("相关", "RELEVANCE"),
];
const CATEGORIES: [(&str, &str); 20] = [
    ("大型", "LARGE"),
    ("中型", "MEDIUM"),
    ("小型", "SMALL"),
    ("魔法", "MAGIC"),
    ("硬核", "HARDCORE"),
    ("空岛", "SKYBLOCK"),
    ("纯净", "VANILLA"),
    ("科技", "TECH"),
    ("剧情", "STORY"),
    ("探险", "ADVENTURE"),
    ("休闲", "CASUAL"),
    ("经营", "MANAGE"),
    ("末日", "APOCALYPSE"),
    ("战争", "WAR"),
    ("魔改", "HEAVY_MOD"),
    ("RPG", "RPG"),
    ("战斗", "COMBAT"),
    ("轻量", "LIGHT_MOD"),
    ("优化", "OPTIMIZE"),
    ("其他", "OTHER"),
];

fn query(keyword: &str, filters: &PlazaFilters, offset: usize) -> Vec<(&'static str, String)> {
    let mut query = vec![
        ("offset", offset.to_string()),
        ("limit", PAGE_SIZE.to_string()),
    ];
    if !keyword.is_empty() {
        query.push(("q", keyword.into()));
    }
    if filters.mine {
        query.push(("mine", "true".into()));
    }
    let sort = SORTS.get(filters.sort as usize).unwrap_or(&SORTS[0]).1;
    if sort != "RELEVANCE" {
        query.push(("sort", sort.into()));
    }
    query
}

/// The version page's base world line: the manager row of `ModpackVersionInfoScreen`, or what a
/// player sees.
fn base_world_text(binding: Option<&BaseWorld>, manager: bool) -> &'static str {
    match (binding, manager) {
        (Some(world), true) if world.required => "初始地图模板：已设置（必须使用）",
        (Some(_), true) => "初始地图模板：已设置",
        (None, true) => "初始地图模板 可设置",
        (Some(world), false) if world.required => "必须使用预设世界",
        (Some(_), false) => "可使用预设世界",
        (None, false) => "",
    }
}


/// The Chinese names of the known categories, in the pack's order.
fn category_labels(entries: &[String]) -> Vec<&'static str> {
    entries
        .iter()
        .filter_map(|entry| CATEGORIES.iter().find(|(_, key)| key == entry).map(|(label, _)| *label))
        .collect()
}

fn categories(entries: &[String]) -> String {
    category_labels(entries).join(" · ")
}

/// Relative time such as 4天前; "" when out of range.
fn ago(millis: u64) -> String {
    i64::try_from(millis).map(crate::human_time::relative_now).unwrap_or_default()
}

/// `Modpack.Status` as 0 可用, 1 构建中, 2 构建失败, 3 等待构建 or unknown; the page picks the
/// icon and colour of `ModpackVersionCard` from it.
fn status_state(status: &str) -> i32 {
    match status {
        "OK" => 0,
        "BUILDING" => 1,
        "FAIL" => 2,
        _ => 3,
    }
}

fn status_text(status: &str) -> &str {
    match status {
        "OK" => "可用",
        "BUILDING" => "构建中",
        "FAIL" => "构建失败",
        "WAIT" => "等待构建",
        _ => "未知状态",
    }
}

impl Version {
    fn summary(&self) -> PlazaVersion {
        let mut metadata = vec![format!("{}个Mod", self.mods.len()), ago(self.time)];
        if let Some(size) = self.total_size.filter(|size| *size > 0) {
            metadata.push(human_file_size(size));
        }
        metadata.retain(|part| !part.is_empty());
        PlazaVersion {
            name: self.name.as_str().into(),
            status: status_text(&self.status).into(),
            state: status_state(&self.status),
            available: self.status == "OK",
            metadata: metadata.join(" · ").into(),
        }
    }

    /// 「time上传 · size」 before the uploader on the version page.
    /// An unknown time or size is left out.
    fn uploaded(&self) -> String {
        let time = ago(self.time);
        let parts = [
            (!time.is_empty()).then(|| format!("{time}上传")),
            self.total_size.filter(|size| *size > 0).map(human_file_size),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// The client extras by kind, e.g. 「资源包：a、b · 光影：c」; empty without any.
    fn extras(&self) -> String {
        let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
        for entry in &self.client_extras {
            let kind = match entry.kind.as_str() {
                "ResPack" => "资源包",
                "ShaderPack" => "光影",
                _ => "附加内容",
            };
            match groups.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, names)) => names.push(entry.slug.as_str()),
                None => groups.push((kind, vec![entry.slug.as_str()])),
            }
        }
        groups.iter().map(|(kind, names)| format!("{kind}：{}", names.join("、"))).collect::<Vec<_>>().join(" · ")
    }
}

/// A short tag for the Minecraft version and loader, for players who need not know either:
/// `mc` + the minor version + the loader's letter, such as `mc21n` for 1.21.1 NeoForge.
fn short_code(minecraft: &str, loader: &str) -> String {
    let minor = minecraft.split('.').nth(1).filter(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()));
    let Some(minor) = minor else { return String::new() };
    let loader = match loader.to_ascii_lowercase().as_str() {
        "neoforge" => "n",
        "forge" => "f",
        "fabric" => "a",
        other => &other[..other.len().min(1)],
    }
    .to_owned();
    format!("mc{minor}{loader}")
}

fn source_url(source: Option<&str>) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(source?.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host()).then_some(url)
}

enum Reply {
    Page(u64, usize, Result<Page>),
    V2Page(u64, Result<crate::modpack_v2::catalog::Page>),
    V2Detail(u64, Result<(String, Vec<crate::modpack_v2::catalog::Version>)>),
    V2Revision(u64, Result<rdi_modpack::InstallManifest>),
    Detail(u64, Result<Detail>),
    Icon(u64, usize, image::RgbaImage),
    Cards(u64, HashMap<String, mod_cards::Card>),
    ModIcon(String, Option<image::RgbaImage>),
    Uploader(String, Result<(String, image::RgbaImage)>),
    /// The pack again after a change, or while a rebuild is watched; tagged with `detail_epoch`.
    Refreshed(u64, Result<Detail>),
    Monitor(u64, Result<Detail>),
    MatchProgress(u64, String),
    /// `None` when the player picked no jar.
    Matched(u64, Option<Result<(Vec<Mod>, Vec<String>)>>),
    Mutated(u64, Mutation, Result<()>),
    /// 修改信息, 删除整合包 and 版本上传权限 (src/plaza/author_ui.rs).
    Author(u64, author_ui::Reply),
}

/// A change to the shown version; the counts go into the done message.
#[derive(Clone, Copy, Debug)]
enum Mutation {
    Add(usize),
    Edit(usize),
    DeleteMods(usize),
    DeleteVersion,
    Rebuild,
}

/// What the open confirmation does.
enum Confirm {
    DeleteMods(Vec<edit::ModRef>),
    DeleteVersion,
    Rebuild,
    /// The pack page's 删除整合包.
    DeletePack,
}

/// `startRebuildMonitor`: polls the pack until the rebuild is seen through.
#[derive(Default)]
struct Monitor {
    active: bool,
    in_flight: bool,
    polls: u32,
    failures: u32,
    next: Option<Instant>,
}

/// The version page's manager state (`plaza::edit` has the rules).
#[derive(Default)]
struct Manage {
    manager: bool,
    /// The shown version's server status: OK, FAIL, WAIT or BUILDING.
    status: String,
    selected: HashSet<String>,
    rebuild: edit::Rebuild,
    monitor: Monitor,
    /// A batch or version request is in flight.
    mutating: bool,
    candidates: Vec<Mod>,
    picked: HashSet<String>,
    edits: Vec<edit::EditState>,
    confirm: Option<Confirm>,
}
impl Manage {
    fn can_mutate(&self) -> bool {
        self.manager && self.status == "OK" && !self.rebuild.pending() && !self.mutating
    }
}

pub struct Plaza {
    ui: slint::Weak<AppWindow>,
    runtime: Handle,
    api: Option<Client>,
    tx: mpsc::Sender<Reply>,
    rx: mpsc::Receiver<Reply>,
    cards: Rc<VecModel<PlazaCard>>,
    ids: HashSet<String>,
    keyword: String,
    filters: PlazaFilters,
    next: Option<usize>,
    opened: bool,
    search_epoch: u64,
    detail_epoch: u64,
    search_job: Option<JoinHandle<()>>,
    detail_job: Option<JoinHandle<()>>,
    icon_jobs: Vec<JoinHandle<()>>,
    icon_slots: Arc<Semaphore>,
    detail_id: String,
    detail: Option<Detail>,
    tasks: crate::tasks::Manager,
    pack_ui: std::rc::Weak<RefCell<crate::packs::PackUi>>,
    v2: v2::Browser,
    /// The version page's (name, built) for the install button.
    shown_version: Option<(String, bool)>,
    install_checked: std::time::Instant,
    /// The version page's mods, their catalog cards and when the rows were last rebuilt.
    version_mods: Vec<Mod>,
    version_epoch: u64,
    mod_cards: ModCards,
    mods_dirty: bool,
    mods_rendered: Option<Instant>,
    /// Uploader id -> name and head; 「未知玩家」 and Steve after a failed request.
    players: HashMap<String, (String, slint::Image)>,
    uploader: String,
    /// The pack author's id, whose head stands for the name on the pack page.
    author: String,
    manage: Manage,
    /// 添加Mod: picking and matching jars.
    add_job: Option<JoinHandle<()>>,
    /// The pack author's tools (src/plaza/author_ui.rs).
    tools: author_ui::Tools,
}

impl Plaza {
    pub fn wire(ui: &AppWindow, runtime: Handle, pack_ui: &Rc<RefCell<crate::packs::PackUi>>) -> Rc<RefCell<Self>> {
        let tasks = pack_ui.borrow().tasks();
        let (tx, rx) = mpsc::channel();
        let cards = Rc::new(VecModel::default());
        ui.set_plaza_cards(cards.clone().into());
        ui.set_plaza_sorts(VecModel::from_slice(
            &SORTS.map(|(label, _)| SharedString::from(label)),
        ));
        let plaza = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            runtime,
            api: None,
            tx,
            rx,
            cards,
            ids: HashSet::new(),
            keyword: String::new(),
            filters: PlazaFilters::default(),
            next: None,
            opened: false,
            search_epoch: 0,
            detail_epoch: 0,
            search_job: None,
            detail_job: None,
            icon_jobs: Vec::new(),
            icon_slots: Arc::new(Semaphore::new(6)),
            detail_id: String::new(),
            detail: None,
            tasks,
            pack_ui: Rc::downgrade(pack_ui),
            v2: Default::default(),
            shown_version: None,
            install_checked: std::time::Instant::now(),
            version_mods: Vec::new(),
            version_epoch: 0,
            mod_cards: ModCards::default(),
            mods_dirty: false,
            mods_rendered: None,
            players: HashMap::new(),
            uploader: String::new(),
            author: String::new(),
            manage: Manage::default(),
            add_job: None,
            tools: author_ui::Tools::default(),
        }));
        let weak = Rc::downgrade(&plaza);
        ui.on_plaza_action(move |action, value| {
            if let Some(plaza) = weak.upgrade() {
                plaza.borrow_mut().action(action.as_str(), value.as_str());
            }
        });
        let weak = Rc::downgrade(&plaza);
        ui.global::<PlazaEdit>().on_action(move |action, value| {
            if let Some(plaza) = weak.upgrade() {
                plaza.borrow_mut().edit_action(action.as_str(), value.as_str());
            }
        });
        let weak = Rc::downgrade(&plaza);
        ui.global::<PlazaEdit>().on_edit_field(move |index, field, value| {
            if let Some(plaza) = weak.upgrade() {
                plaza.borrow_mut().edit_field(index, field.as_str(), value.as_str());
            }
        });
        plaza
    }

    /// U4e2: a player's head changed; the next card asks the server again.
    pub fn forget_player(&mut self, uid: &str) {
        self.players.remove(uid);
    }
    pub fn connect(&mut self, api: Option<Client>) {
        self.cancel_search();
        self.detail_epoch += 1;
        abort(&mut self.detail_job);
        self.detail = None;
        self.detail_id.clear();
        self.v2 = Default::default();
        self.shown_version = None;
        self.version_epoch += 1;
        self.version_mods.clear();
        self.uploader.clear();
        self.author.clear();
        self.players.clear();
        self.manage = Manage::default();
        abort(&mut self.add_job);
        self.keyword.clear();
        self.filters = PlazaFilters::default();
        self.next = None;
        self.opened = false;
        self.api = api;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_plaza_query("".into());
            ui.set_plaza_filters(self.filters.clone());
            ui.set_plaza_loading(false);
            ui.set_plaza_more(false);
            ui.set_plaza_error("".into());
            ui.set_plaza_detail_loading(false);
            ui.set_plaza_detail_error("".into());
            ui.set_plaza_pack(PlazaPack::default());
            ui.set_plaza_versions(Default::default());
            ui.set_plaza_version(PlazaVersion::default());
            ui.set_plaza_mods(Default::default());
            ui.set_plaza_mod_query("".into());
            ui.set_plaza_extras("".into());
            ui.set_plaza_base_world("".into());
            let g = ui.global::<PlazaEdit>();
            g.set_dialog(0);
            g.set_matching("".into());
            g.set_error("".into());
            self.update_manage(&ui);
            self.reset_tools(&ui);
            ui.set_plaza_base_world_manage(false);
            ui.set_plaza_base_worlds(self.api.as_ref().is_some_and(|a| a.has_msid()));
        }
    }

    fn cancel_search(&mut self) {
        self.search_epoch += 1;
        abort(&mut self.search_job);
        for job in self.icon_jobs.drain(..) {
            job.abort();
        }
        self.cards.clear();
        self.ids.clear();
        self.v2.cards.clear();
        self.v2.next = None;
    }

    fn restart_search(&mut self, ui: &AppWindow) {
        self.cancel_search();
        self.opened = true;
        self.next = Some(0);
        ui.set_plaza_scroll(0.);
        ui.set_plaza_more(false);
        self.request_page(ui);
    }

    fn request_page(&mut self, ui: &AppWindow) {
        let Some(offset) = self.next.filter(|_| self.search_job.is_none()) else {
            return;
        };
        let Some(api) = self.api.clone() else {
            ui.set_plaza_error("请先登录".into());
            return;
        };
        ui.set_plaza_loading(true);
        ui.set_plaza_error("".into());
        if self.filters.v2 {
            let epoch = self.search_epoch;
            let tx = self.tx.clone();
            let keyword = self.keyword.clone();
            let scope = if self.filters.mine { "mine" } else { "listed" };
            let before = self.v2.next;
            self.search_job = Some(self.runtime.spawn(async move {
                let result = crate::modpack_v2::catalog::list(&api, scope, &keyword, before, PAGE_SIZE as u32).await;
                let _ = tx.send(Reply::V2Page(epoch, result));
            }));
            return;
        }
        let query = query(&self.keyword, &self.filters, offset);
        let epoch = self.search_epoch;
        let tx = self.tx.clone();
        self.search_job = Some(self.runtime.spawn(async move {
            let result = api.get_query("/modpack/search", &query).await;
            let _ = tx.send(Reply::Page(epoch, offset, result));
        }));
    }

    fn open_upload_guide(&self, ui: &AppWindow, target: upload_guide::Target) {
        ui.set_upload_guide_title(upload_guide::title(&target).into());
        ui.set_upload_guide_request(upload_guide::request(&target).into());
        ui.set_upload_guide_allowed(upload_guide::allowed(self.api.as_ref().is_some_and(|a| a.has_msid())));
        ui.set_upload_guide(true);
    }

    fn show_detail(&mut self, ui: &AppWindow, id: String) {
        self.detail_id = id;
        self.request_detail(ui);
        ui.invoke_navigate("plaza-detail".into());
    }

    fn request_detail(&mut self, ui: &AppWindow) {
        if self.detail_id.is_empty() {
            return;
        }
        self.detail_epoch += 1;
        abort(&mut self.detail_job);
        self.detail = None;
        self.v2.versions.clear();
        self.v2.selected = None;
        self.shown_version = None;
        self.version_epoch += 1;
        self.show_tools(ui, false);
        ui.set_plaza_pack(PlazaPack::default());
        ui.set_plaza_versions(Default::default());
        ui.set_plaza_detail_error("".into());
        let Some(api) = self.api.clone() else {
            ui.set_plaza_detail_loading(false);
            ui.set_plaza_detail_error("请先登录".into());
            return;
        };
        ui.set_plaza_detail_loading(true);
        if let Some(id) = v2::pack_id(&self.detail_id) {
            let epoch = self.detail_epoch;
            let tx = self.tx.clone();
            self.detail_job = Some(self.runtime.spawn(async move {
                let result = v2::detail(&api, id).await;
                let _ = tx.send(Reply::V2Detail(epoch, result));
            }));
            return;
        }
        let path = format!("/modpack/{}/detail", self.detail_id);
        let epoch = self.detail_epoch;
        let tx = self.tx.clone();
        self.detail_job = Some(self.runtime.spawn(async move {
            let result = api.get(&path).await;
            let _ = tx.send(Reply::Detail(epoch, result));
        }));
    }

    fn action(&mut self, action: &str, value: &str) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        match action {
            "open" if !self.opened => self.restart_search(&ui),
            "search" | "filter" | "clear" if ui.get_pack_screen() == 3 => {
                if action == "clear" {
                    ui.set_plaza_query("".into());
                    ui.set_plaza_filters(PlazaFilters { v2: self.filters.v2, ..Default::default() });
                }
                if action != "filter" {
                    self.keyword = ui.get_plaza_query().trim().to_owned();
                }
                self.filters = ui.get_plaza_filters();
                self.restart_search(&ui);
            }
            "more" if ui.get_pack_screen() == 3 => self.request_page(&ui),
            "detail" if ui.get_pack_screen() == 3 && self.ids.contains(value) => {
                self.show_detail(&ui, value.to_owned());
            }
            "installed" if ui.get_pack_screen() == 0 => {
                if let Some((id, _)) = local_packs::remote_name(value) {
                    self.show_detail(&ui, id);
                } else if local_packs::v2_main(value) {
                    let dir = local_packs::versions_dir().join(value);
                    match crate::modpack_v2::install::installed(&dir) {
                        Ok(Some(m)) => self.show_detail(&ui, m.revision.modpack_id.to_string()),
                        Ok(None) => ui.set_action_error("整合包未安装".into()),
                        Err(e) => ui.set_action_error(e.to_string().into()),
                    }
                }
            }
            // U4c1: the pack card on a room's details page.
            "pack" if pack_id(value) || v2::pack_id(value).is_some() => self.show_detail(&ui, value.to_owned()),
            // Pass the selected release to the AI assistant unchanged.
            "create-room" if ui.get_pack_screen() == 5 => {
                if let Some(manifest) = self.v2.selected.as_ref() {
                    let revision = manifest.revision;
                    let target = format!(
                        "整合包ID：{}，版本：{}，修订号：{}。",
                        revision.modpack_id, manifest.version_name, revision.rev_id,
                    );
                    ui.invoke_request_host(target.into(), true);
                } else if let Some((name, true)) = self.shown_version.as_ref() {
                    crate::mcp_ui::request_host(&ui, &self.detail_id, name);
                }
            }
            "retry-detail" if ui.get_pack_screen() == 4 => self.request_detail(&ui),
            "retry-detail" if ui.get_pack_screen() == 5 && v2::pack_id(&self.detail_id).is_some() => {
                let name = ui.get_plaza_version().name;
                self.request_v2_revision(&ui, &name);
            }
            // The author's tools on the pack page (`ModpackInfoScreen`).
            "info-edit" if ui.get_pack_screen() == 4 && self.tools.author => self.open_info(&ui),
            "pack-delete" if ui.get_pack_screen() == 4 && self.tools.author => self.ask(&ui, Confirm::DeletePack),
            "uploaders" if ui.get_pack_screen() == 4 && self.tools.author => self.open_uploaders(&ui),
            "uploader-mode" | "uploader-add" | "uploader-remove" | "uploaders-save" | "uploaders-retry"
                if ui.get_pack_screen() == 6 =>
            {
                self.uploaders_action(&ui, action, value)
            }
            "upload" if ui.get_pack_screen() == 3 => self.open_upload_guide(&ui, upload_guide::Target::NewPack),
            "upload-version" if ui.get_pack_screen() == 4 => {
                let Some(detail) = self.detail.as_ref().filter(|d| d.can_upload_version) else { return };
                let name = detail.name.clone();
                let id = self.detail_id.clone();
                self.open_upload_guide(&ui, upload_guide::Target::Version { id: &id, name: &name });
            }
            // U4e3: 地图模板 from the plaza title bar.
            "base-worlds" if ui.get_pack_screen() == 3 => {
                ui.global::<crate::Worlds>().invoke_action("open-list".into(), "".into());
            }
            // U4e3: 配置初始地图 on the version page.
            "base-world-manage" if ui.get_pack_screen() == 5 => {
                let Some(((name, _), detail)) = self.shown_version.clone().zip(self.detail.as_ref()) else { return };
                let binding = detail.versions.iter().find(|v| v.name == name).and_then(|v| v.base_world.clone());
                let value = serde_json::json!({"modpackId": self.detail_id, "version": name, "binding": binding});
                ui.global::<crate::Worlds>().invoke_action("open-binding".into(), value.to_string().into());
            }
            // The binding was saved: keep the version page in step without reloading it.
            "base-world-saved" => {
                let Ok(json) = serde_json::from_str::<serde_json::Value>(value) else { return };
                let Some(name) = json["version"].as_str() else { return };
                let binding = serde_json::from_value::<Option<BaseWorld>>(json["binding"].clone()).ok().flatten();
                let Some(version) = self.detail.as_mut().and_then(|d| d.versions.iter_mut().find(|v| v.name == name)) else { return };
                version.base_world = binding;
                if self.shown_version.as_ref().is_some_and(|(shown, _)| shown == name) {
                    ui.set_plaza_base_world(base_world_text(version.base_world.as_ref(), ui.get_plaza_base_world_manage()).into());
                }
            }
            "version" if ui.get_pack_screen() == 4 && v2::pack_id(&self.detail_id).is_some() => self.request_v2_revision(&ui, value),
            "version" if ui.get_pack_screen() == 4 => self.show_version(&ui, value, true),
            // The managers' tools on the version page.
            "mod-click" if ui.get_pack_screen() == 5 && self.manage.manager => {
                if !self.manage.selected.remove(value) {
                    self.manage.selected.insert(value.to_owned());
                }
                self.render_mods(&ui);
                self.update_manage(&ui);
            }
            "mods-reload" if ui.get_pack_screen() == 5 && self.manage.manager => {
                ui.global::<PlazaEdit>().set_error("".into());
                self.refresh();
            }
            "mods-add" if ui.get_pack_screen() == 5 && self.manage.can_mutate() => self.pick_mods(&ui),
            "mods-edit" if ui.get_pack_screen() == 5 && self.manage.can_mutate() => self.open_edit(&ui),
            "mods-delete" if ui.get_pack_screen() == 5 && self.manage.can_mutate() => {
                let refs: Vec<edit::ModRef> = self.selected_mods().into_iter().map(edit::ModRef::of).collect();
                if !refs.is_empty() {
                    self.ask(&ui, Confirm::DeleteMods(refs));
                }
            }
            "version-delete" if ui.get_pack_screen() == 5 && self.manage.manager => self.ask(&ui, Confirm::DeleteVersion),
            "version-rebuild" if ui.get_pack_screen() == 5 && self.manage.manager => self.ask(&ui, Confirm::Rebuild),
            "mods-search" if ui.get_pack_screen() == 5 => self.render_mods(&ui),
            "copied" if ui.get_pack_screen() == 4 => ui.invoke_notify(format!("已复制{value}").into()),
            "install" if ui.get_pack_screen() == 5 && self.v2.selected.is_some() => {
                if let Err(error) = self.install_v2(&ui) {
                    ui.set_action_error(error.to_string().into());
                }
            }
            "install" if ui.get_pack_screen() == 5 => {
                let Some(((name, true), detail)) = self.shown_version.clone().zip(self.detail.as_ref())
                else {
                    return;
                };
                match self.install_state(&name) {
                    crate::pack_install::State::Installing(run) => {
                        ui.invoke_pack_action("install.open".into(), run.into())
                    }
                    state => {
                        let size = detail
                            .versions
                            .iter()
                            .find(|v| v.name == name)
                            .and_then(|v| v.total_size);
                        let reinstall = state == crate::pack_install::State::Installed;
                        let value = serde_json::json!({"modpackId":self.detail_id,"version":name,
                            "name":detail.name,"size":size,"reinstall":reinstall});
                        ui.invoke_pack_action("install.prompt".into(), value.to_string().into());
                    }
                }
            }
            "source" if ui.get_pack_screen() == 4 => {
                let Some(url) = self
                    .detail
                    .as_ref()
                    .and_then(|d| source_url(d.source_url.as_deref()))
                else {
                    return;
                };
                let weak = self.ui.clone();
                self.runtime.spawn_blocking(move || {
                    if let Err(error) = webbrowser::open(url.as_str()) {
                        tracing::warn!(kind = ?error.kind(), "打开整合包原帖失败");
                        let _ = weak
                            .upgrade_in_event_loop(|ui| ui.invoke_notify("无法打开原帖".into()));
                    }
                });
            }
            _ => {}
        }
    }

    /// The version page (`ModpackVersionInfoScreen`). `open` comes from the pack page; without it
    /// the shown page is refreshed in place and keeps its search and selection.
    fn show_version(&mut self, ui: &AppWindow, name: &str, open: bool) {
        let Some((detail, api)) = self.detail.as_ref().zip(self.api.clone()) else {
            return;
        };
        let Ok(uid) = api.uid() else { return };
        let Some(version) = detail
            .versions
            .iter()
            .find(|version| version.name == name && visible(version, &uid, api.is_dav() || detail.author_id == uid))
        else {
            return;
        };
        let manager = can_manage(version, &uid, api.is_dav(), &detail.author_id);
        if open {
            self.manage = Manage::default();
            let g = ui.global::<PlazaEdit>();
            g.set_error("".into());
            g.set_dialog(0);
        }
        self.manage.manager = manager;
        self.manage.status = version.status.clone();
        let keys: HashSet<String> = version.mods.iter().map(mods::key).collect();
        self.manage.selected.retain(|key| keys.contains(key));
        let mut summary = version.summary();
        if manager {
            summary.status = edit::manager_status(&version.status, self.manage.rebuild.pending()).into();
        }
        ui.set_plaza_version(summary);
        ui.set_plaza_base_world_manage(manager);
        ui.set_plaza_base_world(base_world_text(version.base_world.as_ref(), manager).into());
        ui.set_plaza_uploaded(version.uploaded().into());
        ui.set_plaza_extras(version.extras().into());
        if open {
            ui.set_plaza_mod_query("".into());
        }
        self.uploader = version.uploader_id.clone().filter(|id| !id.trim().is_empty()).unwrap_or_else(|| detail.author_id.clone());
        self.version_epoch += 1;
        self.version_mods = version.mods.clone();
        self.shown_version = Some((version.name.clone(), version.status == "OK"));
        let lookup = self.mod_cards.lookup(&api, &self.version_mods);
        ui.set_plaza_mods_hydrating(lookup.is_some());
        if let Some(lookup) = lookup {
            let (epoch, tx) = (self.version_epoch, self.tx.clone());
            self.runtime.spawn(async move {
                let _ = tx.send(Reply::Cards(epoch, lookup.await));
            });
        }
        self.show_uploader(ui, &api);
        self.render_mods(ui);
        self.update_install(ui);
        self.update_manage(ui);
        if open {
            ui.invoke_navigate("plaza-version".into());
        }
    }

    /// The author's head on the pack page; the name shows on hover.
    fn show_author(&mut self, ui: &AppWindow, api: Client) {
        if let Some((_, head)) = self.players.get(&self.author) {
            ui.set_plaza_author_head(head.clone());
            return;
        }
        ui.set_plaza_author_head(steve());
        if self.author.trim().is_empty() {
            return;
        }
        let (uid, tx) = (self.author.clone(), self.tx.clone());
        self.runtime.spawn(async move {
            let result = crate::rooms_ui::player(&api, &uid).await;
            let _ = tx.send(Reply::Uploader(uid, result));
        });
    }

    /// 「by」 the uploader's head and name (`HeadButton(uploaderId, showName = true)`).
    fn show_uploader(&mut self, ui: &AppWindow, api: &Client) {
        if let Some((name, head)) = self.players.get(&self.uploader) {
            ui.set_plaza_uploader_name(name.as_str().into());
            ui.set_plaza_uploader_head(head.clone());
            return;
        }
        ui.set_plaza_uploader_name("…".into());
        ui.set_plaza_uploader_head(steve());
        let (api, uid, tx) = (api.clone(), self.uploader.clone(), self.tx.clone());
        self.runtime.spawn(async move {
            let result = crate::rooms_ui::player(&api, &uid).await;
            let _ = tx.send(Reply::Uploader(uid, result));
        });
    }

    /// The version's mods as cards, filtered by 「搜索Mod」.
    fn render_mods(&mut self, ui: &AppWindow) {
        self.mods_dirty = false;
        self.mods_rendered = Some(Instant::now());
        let query = ui.get_plaza_mod_query().trim().to_lowercase();
        let rows: Vec<ModTile> = self
            .version_mods
            .iter()
            .filter(|m| self.mod_cards.matches(m, &query))
            .map(|m| {
                let key = mods::key(m);
                let selected = self.manage.manager && self.manage.selected.contains(&key);
                self.tile(m, key, selected, "")
            })
            .collect();
        ui.set_plaza_mod_count(self.version_mods.len() as i32);
        ui.set_plaza_mods(VecModel::from_slice(&rows));
        if ui.global::<PlazaEdit>().get_dialog() == 1 {
            self.render_candidates(ui);
        }
    }

    /// A mod as a card, with its catalog name, intro and icon when known.
    fn tile(&self, m: &Mod, key: String, selected: bool, side: &str) -> ModTile {
        let name = self.mod_cards.name(m);
        let icon = self.mod_cards.icon(m);
        ModTile {
            key: key.into(),
            initial: initial(&name).into(),
            detail: self.mod_cards.intro(m).into(),
            name: name.into(),
            has_icon: icon.is_some(),
            icon: icon.unwrap_or_default(),
            selected,
            side: side.into(),
        }
    }

    fn show_page(&mut self, ui: &AppWindow, offset: usize, page: Page) {
        self.next = next_offset(offset, &page);
        ui.set_plaza_more(self.next.is_some());
        let mut icons = Vec::new();
        for card in page.items {
            if !pack_id(&card.id) || !self.ids.insert(card.id.clone()) {
                continue;
            }
            if let Some(url) = card.icon.filter(|url| !url.trim().is_empty()) {
                icons.push((self.cards.row_count(), url));
            }
            let timestamp = if card.last_updated_time > 0 {
                card.last_updated_time
            } else {
                u64::from_str_radix(&card.id[..8], 16).unwrap_or_default() * 1000
            };
            // At most three tags, so the clock and the play count still fit on a narrow card.
            let tags: Vec<SharedString> = category_labels(&card.categories).into_iter().take(3).map(Into::into).collect();
            self.cards.push(PlazaCard {
                id: card.id.into(),
                initial: name_placeholder(&card.name),
                name: card.name.into(),
                intro: card.info.unwrap_or_default().into(),
                play_count: format!("{}次", card.play_count).into(),
                tags: ModelRc::from(tags.as_slice()),
                updated: ago(timestamp).into(),
                ..Default::default()
            });
        }
        self.load_icons(icons);
    }

    fn load_icons(&mut self, icons: Vec<(usize, String)>) {
        let Some(http) = self
            .api
            .as_ref()
            .map(|api| api.public_http())
            .filter(|_| !icons.is_empty())
        else {
            return;
        };
        let epoch = self.search_epoch;
        let slots = self.icon_slots.clone();
        let tx = self.tx.clone();
        self.icon_jobs.retain(|job| !job.is_finished());
        self.icon_jobs.push(self.runtime.spawn(async move {
            let mut jobs = JoinSet::new();
            for (index, url) in icons {
                let http = http.clone();
                let slots = slots.clone();
                jobs.spawn(async move {
                    let _slot = slots.acquire_owned().await?;
                    Ok::<_, anyhow::Error>((index, images::icon(&http, url.trim(), 144).await?))
                });
            }
            while let Some(result) = jobs.join_next().await {
                match result {
                    Ok(Ok((index, icon))) => {
                        let _ = tx.send(Reply::Icon(epoch, index, icon));
                    }
                    Ok(Err(error)) => tracing::warn!(%error, "整合广场图标加载失败"),
                    Err(error) => tracing::warn!(%error, "整合广场图标任务失败"),
                }
            }
        }));
    }

    fn show_pack(&mut self, ui: &AppWindow, detail: Detail) -> Result<()> {
        let api = self.api.clone().context("请先登录")?;
        let uid = api.uid()?;
        let is_author = author::is_author(&detail, &uid, api.is_dav());
        self.show_tools(ui, is_author);
        let versions: Vec<_> = visible_versions(&detail, &uid, is_author).into_iter().map(Version::summary).collect();
        let minecraft = local_packs::mc_version_name(&detail.mc_ver).unwrap_or(&detail.mc_ver);
        self.author = detail.author_id.clone();
        self.show_author(ui, api.clone());
        ui.set_plaza_pack(PlazaPack {
            id: self.detail_id.as_str().into(),
            minecraft: minecraft.into(),
            name: detail.name.as_str().into(),
            author: detail.author_name.as_str().into(),
            intro: detail.info.as_deref().unwrap_or_default().trim().into(),
            code: short_code(minecraft, &detail.modloader).into(),
            categories: categories(&detail.categories).into(),
            has_source: source_url(detail.source_url.as_deref()).is_some(),
            can_upload: detail.can_upload_version,
            modern: false,
        });
        ui.set_plaza_versions(VecModel::from_slice(&versions));
        self.detail = Some(detail);
        Ok(())
    }

    fn install_state(&self, version: &str) -> crate::pack_install::State {
        crate::pack_install::state_in(
            &self.tasks,
            &local_packs::versions_dir(),
            &self.detail_id,
            version,
        )
    }
    /// Only offer a repair when starting new repairs is enabled.
    fn update_install(&mut self, ui: &AppWindow) {
        self.install_checked = std::time::Instant::now();
        if let Some(manifest) = self.v2.selected.as_ref() {
            let value = self.v2_install_state(manifest);
            if value != ui.get_plaza_install() {
                ui.set_plaza_install(value);
            }
            return;
        }
        let value = match &self.shown_version {
            Some((name, true)) => match self.install_state(name) {
                crate::pack_install::State::Missing => 1,
                crate::pack_install::State::Installing(_) => 2,
                crate::pack_install::State::Installed if crate::pack_install::REPAIR_ENABLED => 3,
                crate::pack_install::State::Installed => 0,
            },
            _ => 0,
        };
        if ui.get_plaza_install() != value {
            ui.set_plaza_install(value);
        }
    }

    /// The managers' buttons and lock line follow the version's status and pending work.
    fn update_manage(&self, ui: &AppWindow) {
        let (m, g) = (&self.manage, ui.global::<PlazaEdit>());
        let pending = m.rebuild.pending();
        let building = m.status == "WAIT" || m.status == "BUILDING";
        g.set_manage(m.manager);
        g.set_can_mutate(m.can_mutate());
        g.set_version_actions(m.manager && !pending && !building && !m.mutating);
        g.set_lock_note(if m.manager { edit::lock_note(&m.status, pending) } else { "" }.into());
        g.set_selected(m.selected.len() as i32);
    }

    /// The selected mods in the version's order.
    fn selected_mods(&self) -> Vec<&Mod> {
        self.version_mods.iter().filter(|m| self.manage.selected.contains(&mods::key(m))).collect()
    }

    fn render_candidates(&self, ui: &AppWindow) {
        let rows: Vec<ModTile> = self
            .manage
            .candidates
            .iter()
            .map(|m| {
                let key = mods::key(m);
                let picked = self.manage.picked.contains(&key);
                self.tile(m, key, picked, mods::side_text(m.side))
            })
            .collect();
        let g = ui.global::<PlazaEdit>();
        g.set_candidates(VecModel::from_slice(&rows));
        g.set_candidates_selected(rows.iter().filter(|r| r.selected).count() as i32);
    }

    /// Loads the pack again after a change, without leaving the version page (`reload`).
    fn refresh(&mut self) {
        let Some(api) = self.api.clone() else { return };
        let (path, epoch, tx) = (format!("/modpack/{}/detail", self.detail_id), self.detail_epoch, self.tx.clone());
        self.runtime.spawn(async move {
            let _ = tx.send(Reply::Refreshed(epoch, api.get(&path).await));
        });
    }

    /// Shows a reloaded pack; a version that is gone (deleted elsewhere) closes its page.
    fn apply_detail(&mut self, ui: &AppWindow, detail: Detail) {
        if let Err(error) = self.show_pack(ui, detail) {
            tracing::warn!(error = %format!("{error:#}"), "刷新整合包详情失败");
            return;
        }
        let Some((name, _)) = self.shown_version.clone() else { return };
        if ui.get_pack_screen() != 5 {
            return;
        }
        if self.detail.as_ref().is_some_and(|d| d.versions.iter().any(|v| v.name == name)) {
            self.show_version(ui, &name, false);
        } else {
            ui.invoke_navigate("back".into());
        }
    }

    /// 添加Mod: the player picks jars, which are checked and matched off the UI thread.
    fn pick_mods(&mut self, ui: &AppWindow) {
        if self.add_job.is_some() {
            return;
        }
        let (Some(api), Some(detail)) = (self.api.clone(), self.detail.as_ref()) else { return };
        let minecraft = local_packs::mc_version_name(&detail.mc_ver).unwrap_or(&detail.mc_ver).to_owned();
        let catalog = self.mod_cards.catalog(&api);
        let (epoch, tx, runtime) = (self.detail_epoch, self.tx.clone(), self.runtime.clone());
        ui.global::<PlazaEdit>().set_error("".into());
        self.add_job = Some(self.runtime.spawn(async move {
            let picked = rfd::AsyncFileDialog::new().set_title("选择额外Mod JAR").add_filter("Mod", &["jar"]).pick_files().await;
            let mut paths: Vec<PathBuf> = Vec::new();
            for file in picked.unwrap_or_default() {
                let path = file.path().to_path_buf();
                if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("jar")) && !paths.contains(&path) {
                    paths.push(path);
                }
            }
            if paths.is_empty() {
                let _ = tx.send(Reply::Matched(epoch, None));
                return;
            }
            let _ = tx.send(Reply::MatchProgress(epoch, "先检查Mod支持的MC版本".into()));
            let progress = tx.clone();
            let result = async {
                let catalog = catalog.await?;
                tokio::task::spawn_blocking(move || {
                    let phase = |text: String| {
                        let _ = progress.send(Reply::MatchProgress(epoch, text));
                    };
                    edit::match_jars(&runtime, &catalog, &paths, &minecraft, &phase)
                })
                .await?
            }
            .await;
            let _ = tx.send(Reply::Matched(epoch, Some(result)));
        }));
    }

    /// 添加版本Mod with the matched mods the version does not have yet, all picked.
    fn offer_candidates(&mut self, ui: &AppWindow, found: Vec<Mod>, mut rejected: Vec<String>) {
        let filtered = edit::filter_for_adding(found, &self.version_mods);
        for reason in filtered.rejected {
            if !rejected.contains(&reason) {
                rejected.push(reason);
            }
        }
        let g = ui.global::<PlazaEdit>();
        if filtered.accepted.is_empty() && rejected.is_empty() {
            g.set_error("没有在网上搜索到这些Mod的信息".into());
            return;
        }
        self.manage.picked = filtered.accepted.iter().map(mods::key).collect();
        self.manage.candidates = filtered.accepted;
        g.set_rejected(if rejected.is_empty() { String::new() } else { format!("以下文件不能添加：\n{}", rejected.join("\n")) }.into());
        g.set_dialog_error("".into());
        g.set_busy(false);
        g.set_dialog(1);
        if let Some(lookup) = self.api.as_ref().and_then(|api| self.mod_cards.lookup(api, &self.manage.candidates)) {
            let (epoch, tx) = (self.version_epoch, self.tx.clone());
            self.runtime.spawn(async move {
                let _ = tx.send(Reply::Cards(epoch, lookup.await));
            });
        }
        self.render_candidates(ui);
    }

    /// 批量编辑 with the raw fields of the selected mods.
    fn open_edit(&mut self, ui: &AppWindow) {
        let edits: Vec<edit::EditState> = self.selected_mods().into_iter().map(|m| edit::EditState::new(m, self.mod_cards.name(m))).collect();
        if edits.is_empty() {
            return;
        }
        let rows: Vec<ModEditRow> = edits.iter().map(edit_row).collect();
        self.manage.edits = edits;
        let g = ui.global::<PlazaEdit>();
        g.set_edits(VecModel::from_slice(&rows));
        g.set_dialog_error("".into());
        g.set_busy(false);
        g.set_dialog(2);
    }

    /// The confirmations of `ModpackVersionInfoScreen`.
    fn ask(&mut self, ui: &AppWindow, confirm: Confirm) {
        let version = self.shown_version.as_ref().map(|(name, _)| name.clone()).unwrap_or_default();
        let (title, message, label, danger) = match &confirm {
            Confirm::DeleteMods(refs) if refs.len() == 1 => {
                let name = self.selected_mods().first().map(|m| self.mod_cards.name(m)).unwrap_or_default();
                ("删除版本Mod", format!("确定删除《{name}》吗？删除后会发布更新后的Mod列表。"), "删除", true)
            }
            Confirm::DeleteMods(refs) => ("删除版本Mod", format!("确定删除选中的{}个Mod吗？删除后会发布更新后的Mod列表。", refs.len()), "删除", true),
            Confirm::DeleteVersion => ("确认删除版本", format!("确定要永久删除版本 V{version} 吗？无法恢复！"), "删除", true),
            Confirm::Rebuild => ("确认重构版本", "整合包出现mod不完整等问题，可重构以解决。确定吗？".to_owned(), "重构", false),
            Confirm::DeletePack => {
                let name = self.detail.as_ref().map(|d| d.name.clone()).unwrap_or_default();
                ("确认删除", format!("确定要永久删除整合包{name}吗？无法恢复！"), "删除", true)
            }
        };
        let g = ui.global::<PlazaEdit>();
        g.set_confirm_title(title.into());
        g.set_confirm_message(message.into());
        g.set_confirm_label(label.into());
        g.set_confirm_danger(danger);
        g.set_dialog(3);
        self.manage.confirm = Some(confirm);
    }

    fn close_dialog(&mut self, ui: &AppWindow) {
        let g = ui.global::<PlazaEdit>();
        g.set_dialog(0);
        g.set_busy(false);
        g.set_dialog_error("".into());
        g.set_candidates(Default::default());
        g.set_edits(Default::default());
        self.manage.candidates.clear();
        self.manage.picked.clear();
        self.manage.edits.clear();
        self.manage.confirm = None;
    }

    /// The dialogs' buttons and cards (`PlazaEdit.action`).
    fn edit_action(&mut self, action: &str, value: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let g = ui.global::<PlazaEdit>();
        match action {
            "dismiss" if !g.get_busy() => self.close_dialog(&ui),
            "candidate-click" if !g.get_busy() => {
                if !self.manage.picked.remove(value) {
                    self.manage.picked.insert(value.to_owned());
                }
                self.render_candidates(&ui);
            }
            "candidate-side" if !g.get_busy() => {
                if let Some(m) = self.manage.candidates.iter_mut().find(|m| mods::key(m) == value) {
                    m.side = edit::next_side(m.side);
                }
                self.render_candidates(&ui);
            }
            "add-submit" if !g.get_busy() && self.manage.can_mutate() => {
                let chosen: Vec<&Mod> = self.manage.candidates.iter().filter(|m| self.manage.picked.contains(&mods::key(m))).collect();
                if chosen.is_empty() {
                    return;
                }
                let body = json!(chosen);
                g.set_busy(true);
                g.set_dialog_error("".into());
                self.mutate(&ui, Mutation::Add(chosen.len()), body.into());
            }
            "edit-submit" if !g.get_busy() && self.manage.can_mutate() => {
                match self.manage.edits.iter().map(edit::EditState::replace_item).collect::<Result<Vec<_>>>() {
                    Ok(items) => {
                        g.set_busy(true);
                        g.set_dialog_error("".into());
                        self.mutate(&ui, Mutation::Edit(items.len()), json!(items).into());
                    }
                    Err(error) => g.set_dialog_error(error.to_string().into()),
                }
            }
            "info-category" if !g.get_busy() => self.toggle_category(&ui, value),
            "info-submit" if !g.get_busy() && self.tools.author => self.save_info(&ui),
            "uploader-submit" if !g.get_busy() => self.resolve_uploader(&ui),
            "confirm" => {
                let Some(confirm) = self.manage.confirm.take() else { return };
                self.close_dialog(&ui);
                match confirm {
                    Confirm::DeleteMods(refs) if self.manage.can_mutate() => self.mutate(&ui, Mutation::DeleteMods(refs.len()), json!(refs).into()),
                    Confirm::DeleteVersion if self.manage.manager => self.mutate(&ui, Mutation::DeleteVersion, None),
                    Confirm::Rebuild if self.manage.manager => self.mutate(&ui, Mutation::Rebuild, None),
                    Confirm::DeletePack if self.tools.author => self.delete_pack(),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A typed field of 批量编辑; only a side change is echoed back, so typing keeps its cursor.
    fn edit_field(&mut self, index: i32, field: &str, value: &str) {
        let Some(state) = usize::try_from(index).ok().and_then(|i| self.manage.edits.get_mut(i)) else { return };
        state.set(field, value);
        if field == "side"
            && let Some(ui) = self.ui.upgrade()
        {
            ui.global::<PlazaEdit>().get_edits().set_row_data(index as usize, edit_row(state));
        }
    }

    /// Sends one change of the shown version (`rdiRequestU` and `mutateVersion`).
    fn mutate(&mut self, ui: &AppWindow, kind: Mutation, body: Option<Value>) {
        let (Some(api), Some((version, _))) = (self.api.clone(), self.shown_version.clone()) else { return };
        let batch = edit::batch_path(&self.detail_id, &version);
        let path = match kind {
            Mutation::DeleteVersion => edit::version_path(&self.detail_id, &version),
            Mutation::Rebuild => format!("{}/rebuild", edit::version_path(&self.detail_id, &version)),
            _ => batch,
        };
        self.manage.mutating = true;
        self.update_manage(ui);
        let (epoch, tx) = (self.detail_epoch, self.tx.clone());
        self.runtime.spawn(async move {
            let server = api.server();
            let result = match kind {
                Mutation::Add(_) => server.post::<Value>(&path, &body.unwrap_or_default()).await,
                Mutation::Edit(_) => server.put::<Value>(&path, body.as_ref()).await,
                Mutation::DeleteMods(_) => server.delete::<Value>(&path, body.as_ref()).await,
                Mutation::DeleteVersion => server.delete::<Value>(&path, None).await,
                Mutation::Rebuild => server.post_empty::<Value>(&path).await,
            };
            let _ = tx.send(Reply::Mutated(epoch, kind, result.map(|_| ())));
        });
    }

    /// The end of a change: the done message and a reload, or why it failed.
    fn mutated(&mut self, ui: &AppWindow, kind: Mutation, result: Result<()>) {
        self.manage.mutating = false;
        let g = ui.global::<PlazaEdit>();
        if let Err(error) = &result {
            tracing::warn!(?kind, error = %format!("{error:#}"), "整合包版本操作失败");
        }
        match (kind, result) {
            (Mutation::Add(n), Ok(())) => {
                ui.invoke_notify(format!("已添加{n}个Mod").into());
                self.close_dialog(ui);
                self.refresh();
            }
            (Mutation::Edit(n), Ok(())) => {
                ui.invoke_notify(format!("已批量更新{n}个Mod").into());
                self.close_dialog(ui);
                self.manage.selected.clear();
                self.refresh();
            }
            (Mutation::DeleteMods(n), Ok(())) => {
                ui.invoke_notify(format!("已删除{n}个Mod").into());
                self.manage.selected.clear();
                self.refresh();
            }
            (Mutation::DeleteVersion, Ok(())) => {
                ui.invoke_notify("已删除版本".into());
                if ui.get_pack_screen() == 5 {
                    ui.invoke_navigate("back".into());
                }
                self.request_detail(ui);
            }
            (Mutation::Rebuild, Ok(())) => {
                ui.invoke_notify("提交请求了 完事了发信箱告诉你".into());
                self.manage.rebuild = edit::Rebuild::AwaitingBusy;
                self.manage.monitor = Monitor { active: true, next: Some(Instant::now() + edit::MONITOR_INTERVAL), ..Default::default() };
                if let Some((name, _)) = self.shown_version.clone() {
                    self.show_version(ui, &name, false);
                }
                self.refresh();
            }
            (Mutation::Add(_), Err(error)) => {
                g.set_busy(false);
                g.set_dialog_error(format!("添加Mod失败：{error}").into());
            }
            (Mutation::Edit(_), Err(error)) => {
                g.set_busy(false);
                g.set_dialog_error(format!("更新Mod失败：{error}").into());
            }
            (Mutation::DeleteMods(_), Err(error)) => g.set_error(format!("删除Mod失败：{error}").into()),
            (Mutation::DeleteVersion, Err(error)) => g.set_error(format!("删除失败: {error}").into()),
            (Mutation::Rebuild, Err(error)) => g.set_error(format!("重构失败: {error}").into()),
        }
        self.render_mods(ui);
        self.update_manage(ui);
    }

    /// One check of a pending rebuild; locked until the server has built the version.
    fn monitored(&mut self, ui: &AppWindow, result: Result<Detail>) {
        self.manage.monitor.in_flight = false;
        self.manage.monitor.polls += 1;
        self.manage.monitor.next = Some(Instant::now() + edit::MONITOR_INTERVAL);
        let name = self.shown_version.as_ref().map(|(name, _)| name.clone()).unwrap_or_default();
        match result {
            Ok(detail) => {
                self.manage.monitor.failures = 0;
                match detail.versions.iter().find(|v| v.name == name).map(|v| v.status.clone()) {
                    Some(status) => {
                        self.manage.rebuild = self.manage.rebuild.next(&status);
                        self.apply_detail(ui, detail);
                    }
                    None => ui.global::<PlazaEdit>().set_error(format!("未找到版本 V{name}").into()),
                }
            }
            Err(error) => {
                tracing::warn!(error = %format!("{error:#}"), "检查版本重构状态失败");
                self.manage.monitor.failures += 1;
                if self.manage.monitor.failures >= edit::MONITOR_FAILURES {
                    ui.invoke_notify("暂时无法确认重构状态，将继续锁定操作".into());
                    self.manage.monitor.active = false;
                }
            }
        }
        if !self.manage.rebuild.pending() {
            self.manage.monitor.active = false;
        } else if self.manage.monitor.active && self.manage.monitor.polls >= edit::MONITOR_POLLS {
            ui.invoke_notify("重构状态暂未确认，操作仍保持锁定".into());
            self.manage.monitor.active = false;
        }
        if let Some((name, _)) = self.shown_version.clone()
            && ui.get_pack_screen() == 5
        {
            self.show_version(ui, &name, false);
        }
        self.update_manage(ui);
    }

    pub fn tick(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_pack_screen() == 5
            && self.install_checked.elapsed() >= std::time::Duration::from_millis(300)
        {
            self.update_install(&ui);
        }
        let monitor = &self.manage.monitor;
        if monitor.active && !monitor.in_flight && self.manage.rebuild.pending() && monitor.next.is_some_and(|t| Instant::now() >= t)
            && let Some(api) = self.api.clone()
        {
            self.manage.monitor.in_flight = true;
            let (path, epoch, tx) = (format!("/modpack/{}/detail", self.detail_id), self.detail_epoch, self.tx.clone());
            self.runtime.spawn(async move {
                let _ = tx.send(Reply::Monitor(epoch, api.get(&path).await));
            });
        }
        // Icons arrive one by one; the rows are rebuilt at most every 150ms.
        if self.mods_dirty && self.mods_rendered.is_none_or(|t| t.elapsed() >= Duration::from_millis(150)) {
            self.render_mods(&ui);
        }
        while let Ok(reply) = self.rx.try_recv() {
            match reply {
                Reply::V2Page(epoch, result) if epoch == self.search_epoch => {
                    self.search_job = None;
                    ui.set_plaza_loading(false);
                    match result {
                        Ok(page) => self.show_v2_page(&ui, page),
                        Err(error) => ui.set_plaza_error(format!("加载整合包失败：{error}").into()),
                    }
                }
                Reply::V2Detail(epoch, result) if epoch == self.detail_epoch => {
                    self.detail_job = None;
                    ui.set_plaza_detail_loading(false);
                    match result {
                        Ok((name, versions)) => self.show_v2_detail(&ui, name, versions),
                        Err(error) => ui.set_plaza_detail_error(format!("加载整合包详情失败：{error}").into()),
                    }
                }
                Reply::V2Revision(epoch, result) if epoch == self.version_epoch => {
                    self.detail_job = None;
                    ui.set_plaza_detail_loading(false);
                    if let Err(error) = result.and_then(|m| self.show_v2_revision(&ui, m)) {
                        ui.set_plaza_detail_error(format!("加载修订失败：{error}").into());
                    }
                }
                Reply::Page(epoch, offset, result) if epoch == self.search_epoch => {
                    self.search_job = None;
                    ui.set_plaza_loading(false);
                    match result {
                        Ok(page) => self.show_page(&ui, offset, page),
                        Err(error) => ui.set_plaza_error(format!("加载整合包失败：{error}").into()),
                    }
                }
                Reply::Detail(epoch, result) if epoch == self.detail_epoch => {
                    self.detail_job = None;
                    ui.set_plaza_detail_loading(false);
                    if let Err(error) = result.and_then(|detail| self.show_pack(&ui, detail)) {
                        ui.set_plaza_detail_error(format!("加载整合包详情失败：{error}").into());
                    }
                }
                Reply::Cards(epoch, cards) if epoch == self.version_epoch => {
                    ui.set_plaza_mods_hydrating(false);
                    let Some(api) = self.api.clone() else { continue };
                    let size = (40.0 * ui.window().scale_factor()).ceil().max(1.0) as u32;
                    for job in self.mod_cards.add_cards(&api, size, cards) {
                        let tx = self.tx.clone();
                        self.runtime.spawn(async move {
                            let (url, icon) = job.await;
                            let _ = tx.send(Reply::ModIcon(url, icon));
                        });
                    }
                    self.mods_dirty = true;
                }
                Reply::ModIcon(url, icon) => self.mods_dirty |= self.mod_cards.add_icon(url, icon),
                Reply::Uploader(uid, result) => {
                    let (name, head) = match result {
                        Ok((name, head)) => (name, images::to_slint(&head)),
                        Err(error) => {
                            tracing::warn!(error = %format!("{error:#}"), "加载上传者信息失败");
                            ("未知玩家".to_owned(), steve())
                        }
                    };
                    self.players.insert(uid.clone(), (name.clone(), head.clone()));
                    if uid == self.author {
                        ui.set_plaza_author_head(head.clone());
                    }
                    if uid == self.uploader {
                        ui.set_plaza_uploader_name(name.into());
                        ui.set_plaza_uploader_head(head);
                    }
                    if ui.get_pack_screen() == 6 {
                        self.render_uploaders(&ui);
                    }
                }
                Reply::Refreshed(epoch, result) if epoch == self.detail_epoch => match result {
                    Ok(detail) => self.apply_detail(&ui, detail),
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "刷新整合包详情失败");
                        ui.global::<PlazaEdit>().set_error(format!("刷新失败：{error}").into());
                    }
                },
                Reply::Monitor(epoch, result) if epoch == self.detail_epoch => self.monitored(&ui, result),
                Reply::MatchProgress(epoch, text) if epoch == self.detail_epoch && self.add_job.is_some() => {
                    ui.global::<PlazaEdit>().set_matching(text.into());
                }
                Reply::Matched(epoch, result) if epoch == self.detail_epoch => {
                    self.add_job = None;
                    ui.global::<PlazaEdit>().set_matching("".into());
                    match result {
                        None => {}
                        Some(Ok((found, rejected))) => self.offer_candidates(&ui, found, rejected),
                        Some(Err(error)) => {
                            tracing::warn!(error = %format!("{error:#}"), "匹配Mod失败");
                            ui.global::<PlazaEdit>().set_error(format!("匹配Mod失败：{error}").into());
                        }
                    }
                }
                Reply::Mutated(epoch, kind, result) if epoch == self.detail_epoch => self.mutated(&ui, kind, result),
                Reply::Author(epoch, reply) => self.author_reply(&ui, epoch == self.detail_epoch, reply),
                Reply::Icon(epoch, index, image) if epoch == self.search_epoch => {
                    if let Some(mut card) = self.cards.row_data(index) {
                        card.icon = images::to_slint(&image);
                        card.has_icon = true;
                        self.cards.set_row_data(index, card);
                    }
                }
                _ => {}
            }
        }
    }
}

/// A 批量编辑 row as the dialog shows it.
fn edit_row(state: &edit::EditState) -> ModEditRow {
    ModEditRow {
        name: state.name.as_str().into(),
        platform: state.platform.as_str().into(),
        project_id: state.project_id.as_str().into(),
        slug: state.slug.as_str().into(),
        file_id: state.file_id.as_str().into(),
        hash: state.hash.as_str().into(),
        urls: state.urls.as_str().into(),
        side: edit::side_key(state.side).into(),
    }
}

impl Drop for Plaza {
    fn drop(&mut self) {
        self.cancel_search();
        abort(&mut self.detail_job);
        abort(&mut self.add_job);
    }
}

/// The default head while the uploader loads or when it cannot be loaded.
fn steve() -> slint::Image {
    images::steve().map(|head| images::to_slint(&head)).unwrap_or_default()
}

fn abort(job: &mut Option<JoinHandle<()>>) {
    if let Some(job) = job.take() {
        job.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_codes_name_the_major_version_and_loader_letter() {
        assert_eq!(short_code("1.21.1", "neoforge"), "mc21n");
        assert_eq!(short_code("1.20.1", "forge"), "mc20f");
        assert_eq!(short_code("1.7.10", "forge"), "mc7f");
        assert_eq!(short_code("1.21.1", "Fabric"), "mc21a");
        assert_eq!(short_code("unknown", "forge"), "");
    }
    use serde_json::json;

    #[test]
    fn query_uses_kotlin_wire_values_and_server_page_limit() {
        let actual = query(
            "魔法&空岛",
            &PlazaFilters {
                sort: 2,
                mine: true,
                v2: false,
            },
            60,
        );
        assert_eq!(
            actual,
            [
                ("offset", "60".into()),
                ("limit", "60".into()),
                ("q", "魔法&空岛".into()),
                ("mine", "true".into()),
            ]
        );
        assert_eq!(
            query("", &PlazaFilters::default(), 0)[2],
            ("sort", "UPDATED".into())
        );
    }

    #[test]
    fn paging_advances_by_server_rows_even_with_duplicate_ids() {
        let page: Page = serde_json::from_value(json!({
            "items": [
                {"id":"661000000000000000000001","name":"包"},
                {"id":"661000000000000000000001","name":"包"}
            ],
            "hasMore": true
        }))
        .unwrap();
        assert_eq!(next_offset(60, &page), Some(62));
        assert_eq!(
            next_offset(
                62,
                &Page {
                    has_more: true,
                    ..Page::default()
                }
            ),
            None
        );
    }

    #[test]
    fn visible_versions_are_newest_first() {
        let detail: Detail = serde_json::from_value(json!({
            "name":"包", "authorId":"author", "modloader":"Fabric", "mcVer":"V201",
            "versions":[
                {"name":"1.0","status":"OK","time":1},
                {"name":"2.0","status":"BUILDING","time":2,"uploaderId":"mine"},
                {"name":"3.0","status":"FAIL","time":3},
            ]
        }))
        .unwrap();
        let names = |uid, author| {
            visible_versions(&detail, uid, author)
                .into_iter()
                .map(|v| v.name.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("mine", false), ["2.0", "1.0"]);
        assert_eq!(names("other", false), ["1.0"]);
        assert_eq!(names("author", true), ["3.0", "2.0", "1.0"]);
    }

    #[test]
    fn version_page_texts_follow_compose() {
        let version: Version = serde_json::from_value(json!({
            "name":"1.0", "status":"OK", "time":1577880000000u64, "totalSize":1536,
            "mods":[{"platform":"cf","projectId":"238222","slug":"jei","fileId":"1","hash":"h"}],
            "clientExtras":[
                {"slug":"faithful","type":"ResPack"},
                {"slug":"bsl","type":"ShaderPack"},
                {"slug":"stay-true","type":"ResPack"}
            ]
        }))
        .unwrap();
        assert_eq!(version.mods.len(), 1);
        // 2020-01-01 12:00 UTC is the same day in every time zone the test runs in.
        assert_eq!(version.uploaded(), "2020年1月1日上传 · 1.5KB");
        let unknown: Version = serde_json::from_value(json!({"name":"1.0", "status":"OK", "time":0})).unwrap();
        assert_eq!(unknown.uploaded(), "");
        assert_eq!(version.extras(), "资源包：faithful、stay-true · 光影：bsl");
        assert_eq!(version.summary().state, 0);
        assert_eq!(
            ["BUILDING", "FAIL", "WAIT", "?"].map(status_state),
            [1, 2, 3, 3]
        );
        assert_eq!(ago(u64::MAX), "");
    }
}

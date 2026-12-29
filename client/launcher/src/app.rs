use crate::{
    AppWindow, GameRow, HostListRow, NameInitial, TileData,
    anim::Spring,
    api::{Client, dm, model::*},
    config::Config,
    hosts::{self, Hosts},
    images::{self, HeadCache},
};
use anyhow::Result;
use rdi_launcher::scene::player::{Appearance, Skin};
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    num::NonZeroUsize,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;

const ONLINE_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// How often the 游戏 menu's 5分钟前启动 is brought up to date while no game changes.
const GAME_TIMES_REFRESH: Duration = Duration::from_secs(30);

type DmHost = (dm::Host, Option<crate::play::room::Brief>);
type DmHosts = Vec<DmHost>;

enum DirectoryItem {
    Accessible(DmHost),
    Locked(String),
}

type DirectoryRows = BTreeMap<uuid::Uuid, DirectoryItem>;

#[derive(Default)]
struct Directory {
    rows: DirectoryRows,
    before: Option<uuid::Uuid>,
    ended: bool,
}

impl Directory {
    fn page(&mut self, rows: DirectoryRows, next_before: Option<uuid::Uuid>) {
        self.before = next_before;
        self.ended = next_before.is_none();
        self.rows.extend(rows);
    }

    fn locked(&self, id: uuid::Uuid) -> bool {
        matches!(self.rows.get(&id), Some(DirectoryItem::Locked(_)))
    }

    fn discovered<'a>(&'a self, mine: &[DmHost]) -> impl Iterator<Item = &'a DirectoryItem> {
        let ids: HashSet<_> = mine.iter().map(|(host, _)| host.id).collect();
        self.rows.iter().rev().filter_map(move |(id, item)| (!ids.contains(id)).then_some(item))
    }
}

async fn fetch_dm_hosts(api: &Client) -> Result<DmHosts> {
    if !api.server().dm_list_enabled() {
        return Ok(Vec::new());
    }
    dm_briefs(api, api.dm_hosts().await?).await
}

fn missing_directory(error: &anyhow::Error) -> bool {
    // Older DM masters interpret an unknown /hosts/* route as a host UUID.
    error.to_string() == "房间或玩家ID格式无效"
        || error.downcast_ref::<reqwest::Error>().is_some_and(|e| e.status() == Some(reqwest::StatusCode::NOT_FOUND))
}

async fn fetch_directory_page(api: &Client, before: Option<uuid::Uuid>) -> Result<(DirectoryRows, Option<uuid::Uuid>)> {
    let page = match api.dm_directory(before, 20).await {
        Ok(page) => page,
        Err(error) if missing_directory(&error) => {
            let page = api.dm_public_hosts(before, 20).await?;
            anyhow::ensure!(page.items.iter().all(|host| host.is_public), "公共房间列表包含私人房间");
            anyhow::ensure!(page.next_before.is_none_or(|next| before.is_none_or(|old| next < old)), "公共房间分页游标无效");
            page.into()
        }
        Err(error) => return Err(error),
    };
    let mut rows = DirectoryRows::new();
    let mut hosts = Vec::new();
    for entry in page.items {
        match entry {
            dm::DirectoryEntry::Locked { id, name } => { rows.insert(id, DirectoryItem::Locked(name)); }
            dm::DirectoryEntry::Accessible(host) => hosts.push(host),
        }
    }
    for row in dm_briefs(api, hosts).await? {
        rows.insert(row.0.id, DirectoryItem::Accessible(row));
    }
    Ok((rows, page.next_before))
}

async fn dm_briefs(api: &Client, hosts: Vec<dm::Host>) -> Result<DmHosts> {
    if hosts.is_empty() {
        return Ok(Vec::new());
    }
    let ids: HashSet<_> = hosts.iter().filter_map(|host| match host.revision() {
        Ok(None) => crate::rooms_ui::uuid_object_id(&host.modpack_id.to_string()),
        _ => None,
    }).collect();
    let mut cached = HashMap::new();
    let packs: Vec<crate::play::room::Brief> = if ids.is_empty() {
        Vec::new()
    } else {
        match api.post("/modpack/infos", &serde_json::json!(ids)).await {
            Ok(packs) => packs,
            Err(error) if crate::pack_install::dm_cache::unavailable(&error) => {
                // A V1 publisher outage must not skip the V2 manifest lookup below.
                let source = crate::pack_install::dm_cache::source(api.server())?;
                let legacy: Vec<_> = hosts.iter().filter_map(|host| {
                    if !matches!(host.revision(), Ok(None)) { return None; }
                    Some((host.id, crate::play::room::dm_pack_id(host).ok()?, host.pack_ver.clone()))
                }).collect();
                cached = tokio::task::spawn_blocking(move || {
                    let versions = crate::local_packs::versions_dir();
                    legacy.into_iter().filter_map(|(host, id, version)| {
                        crate::pack_install::dm_cache::lookup(&versions, &source, &id, &version)
                            .map(|(pack, _)| (host, pack))
                            .map_err(|error| tracing::warn!(%error, "本机缺少已核验的DM启动记录")).ok()
                    }).collect()
                }).await?;
                Vec::new()
            }
            Err(error) => {
                tracing::warn!(%error, "DM房间整合包信息加载失败");
                Vec::new()
            }
        }
    };
    let packs: HashMap<_, _> = packs.into_iter().map(|pack| (pack.id.to_ascii_lowercase(), pack)).collect();
    let mut result = Vec::with_capacity(hosts.len());
    for host in hosts {
        let pack = match host.revision() {
            Ok(Some(revision)) => crate::rooms_ui::v2_room_pack(api, &host, revision).await
                .map_err(|error| tracing::warn!(%error, "DM房间整合包信息加载失败")).ok(),
            Ok(None) => cached.remove(&host.id).or_else(|| {
                crate::rooms_ui::uuid_object_id(&host.modpack_id.to_string()).and_then(|id| packs.get(&id).cloned())
            }),
            Err(error) => {
                tracing::warn!(%error, "DM房间修订信息无效");
                None
            }
        };
        result.push((host, pack));
    }
    Ok(result)
}

struct Art {
    owner: Option<image::RgbaImage>,
    heads: Vec<image::RgbaImage>,
}
/// A tile's owner head and online player heads. Pack icons are cached apart from them, so a
/// player joining a room does not reload its icon.
#[derive(Clone)]
struct People {
    owner: slint::Image,
    heads: ModelRc<slint::Image>,
}
/// Pack icon by `icon_key`; `None` is an icon that failed, shown as the name letter.
type IconCache = lru::LruCache<String, Option<slint::Image>>;
type PeopleCache = lru::LruCache<String, People>;
/// Never fewer entries than this; `grow` raises it to twice what one screen needs, so loading an
/// icon can never push out another one still on screen (that made icons flash).
const ART_CACHE_MIN: usize = 60;
const ART_JOBS: usize = 8;
enum ArtJob {
    Icon(String),
    People(ArtSource),
}
enum Event {
    TabSelected,
    DmPlayers(u64, u64, Result<HashMap<uuid::Uuid, String>>),
    DmHosts(u64, u64, Result<DmHosts>),
    Started(Result<serde_json::Value>),
    /// J4c: a room's pack is not ready; `Ok(run)` is a running install, `Err(prompt)` the dialog data.
    NeedPack(u64, u64, String, bool, Result<String, serde_json::Value>),
    Appearance(u64, Result<Appearance>),
    CrowdSkin(u64, String, Option<Skin>),
    OnlineSkinsFinished(u64),
    Page(u64, u64, Result<Vec<HostBrief>>),
    DirectoryPage(u64, u64, Result<(DirectoryRows, Option<uuid::Uuid>)>),
    Online(u64, Result<Vec<String>>),
    Art(u64, String, Art),
    Icon(u64, String, Option<image::RgbaImage>),
    /// Only the reply to the latest /host/my request is used.
    Mine {
        epoch: u64,
        seq: u64,
        result: Result<Vec<HostBrief>>,
    },
    /// U4e2: the account's new skin and cape after 确认使用 or 导入正版皮肤.
    Clothes(u64, Result<Appearance>),
    /// A restart from the 游戏 menu ended: the new game's id, or why it did not start.
    Restarted(Result<String>),
    /// A restarted 正版 pack opened the Microsoft sign-in page.
    SignInPage,
}
/// A tile grid's press: which tile is held and the spring that shrinks it.
#[derive(Default)]
struct Interaction {
    pressed: i32,
    press_spring: Spring,
}
impl Interaction {
    fn new() -> Self {
        Self {
            pressed: -1,
            ..Default::default()
        }
    }
}
struct Entry {
    latest: String,
    visibility: &'static str,
    name: String,
    detail: String,
    version: String,
    playable: bool,
    initial: NameInitial,
    art: ArtSource,
    status: i32,
}
enum ListEntry {
    Accessible(Entry),
    Locked(String),
}
#[derive(Clone)]
struct ArtSource {
    id: String,
    url: Option<String>,
    owner: Option<String>,
    heads: Vec<String>,
}
#[derive(Default)]
struct OnlineCrowd {
    ids: Vec<String>,
    checked_skins: HashSet<String>,
    changed: bool,
}
impl OnlineCrowd {
    fn update(&mut self, mut ids: Vec<String>) -> bool {
        ids.sort_unstable();
        ids.dedup();
        if self.ids == ids {
            return false;
        }
        self.checked_skins.retain(|id| ids.binary_search(id).is_ok());
        self.ids = ids;
        self.changed = true;
        true
    }
    fn take_roster(&mut self) -> Option<Vec<String>> {
        std::mem::take(&mut self.changed).then(|| self.ids.clone())
    }
    fn record_skin(&mut self, id: &str) -> bool {
        self.ids
            .binary_search_by(|online| online.as_str().cmp(id))
            .is_ok()
            && self.checked_skins.insert(id.to_owned())
    }
    fn unchecked_ids(&self) -> Vec<String> {
        self.ids
            .iter()
            .filter(|id| !self.checked_skins.contains(*id))
            .cloned()
            .collect()
    }
}
impl ArtSource {
    fn icon_key(url: &str, size: u32) -> String {
        format!("i|{size}|{url}")
    }
    fn people_key(&self, size: u32) -> String {
        format!(
            "p|{}|{size}|{}|{}",
            self.id,
            self.owner.as_deref().unwrap_or(""),
            self.heads.join(",")
        )
    }
}
/// What a tile shows now. Each part is `None` while it loads; the tile then keeps what it showed
/// before (`Shown::keep`) instead of falling back to the letter.
struct ArtLookup {
    icon: Option<Option<slint::Image>>,
    people: Option<People>,
}
/// Looks up a visible tile's icon and heads, queueing jobs for what is missing.
fn lookup_art(
    icons: &mut IconCache,
    people: &mut PeopleCache,
    source: &ArtSource,
    size: u32,
    fallback: &slint::Image,
    wanted: &mut HashSet<String>,
    pending: &mut Vec<(String, ArtJob)>,
) -> ArtLookup {
    let icon = match source.url.as_deref().filter(|url| !url.is_empty()) {
        None => Some(None),
        Some(url) => {
            let key = ArtSource::icon_key(url, size);
            wanted.insert(key.clone());
            let cached = icons.get(&key).cloned();
            if cached.is_none() {
                pending.push((key, ArtJob::Icon(url.to_owned())));
            }
            cached
        }
    };
    let people = if source.owner.is_none() && source.heads.is_empty() {
        // No placeholder heads: a fresh model per refresh would make every row compare unequal.
        Some(People { owner: fallback.clone(), heads: ModelRc::default() })
    } else {
        let key = source.people_key(size);
        wanted.insert(key.clone());
        let cached = people.get(&key).cloned();
        if cached.is_none() {
            pending.push((key, ArtJob::People(source.clone())));
        }
        cached
    };
    ArtLookup { icon, people }
}
/// Raises the capacity to twice the entries one refresh wants; it never shrinks.
fn grow<V>(cache: &mut lru::LruCache<String, V>, wanted: usize) {
    let capacity = (wanted * 2).max(ART_CACHE_MIN);
    if capacity > cache.cap().get() {
        cache.resize(NonZeroUsize::new(capacity).expect("capacity is at least ART_CACHE_MIN"));
    }
}
impl Entry {
    /// The tile without its art; `refresh` fills in the icon and heads of visible tiles.
    fn tile(&self, fallback: &slint::Image) -> TileData {
        let (icon, has_icon, owner, heads) =
            (slint::Image::default(), false, fallback.clone(), ModelRc::default());
        TileData {
            latest: self.latest.clone().into(),
            id: self.art.id.clone().into(),
            name: self.name.clone().into(),
            initial: self.initial.clone(),
            detail: self.detail.clone().into(),
            version: self.version.clone().into(),
            playable: self.playable,
            icon,
            has_icon,
            owner,
            has_owner: self.art.owner.is_some(),
            heads,
            dimmed: false,
            status: self.status,
        }
    }
}

fn host_placeholder(room_name: &str, pack_name: &str) -> NameInitial {
    name_placeholder(if pack_name.trim().is_empty() {
        room_name
    } else {
        pack_name
    })
}

const INITIAL_SATURATION: f32 = 0.34;
const INITIAL_VALUE: f32 = 0.6625;

pub(crate) fn name_placeholder(name: &str) -> NameInitial {
    let initial = name
        .chars()
        .find(|character| character.is_alphanumeric())
        .map(|character| character.to_uppercase().collect::<String>().into())
        .unwrap_or_else(|| "?".into());

    // The hue follows Compose's Java String.hashCode. The colour is muted to suit the warm background
    // (owner, 2026-11-27): HSL(25% saturation, 55% lightness), which is HSV(34%, 66.25%).
    let hash = name.encode_utf16().fold(0_i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    let hue = hash.rem_euclid(360) as f32;
    NameInitial {
        text: initial,
        background: Color::from_hsva(hue, INITIAL_SATURATION, INITIAL_VALUE, 1.0),
    }
}

struct PendingRoomEnter {
    run_id: Option<String>,
    prompt_id: u64,
    account_session_epoch: u64,
    host_id: String,
    modpack_id: String,
    version: String,
    allow_duplicate: bool,
}
impl PendingRoomEnter {
    /// None waits for the exact submitted task, Some(false) discards the intent.
    fn ready(&mut self, epoch: u64, prompt: u64, submitted: Option<&(u64, String)>, tasks: &crate::tasks::Manager) -> Option<bool> {
        if self.account_session_epoch != epoch || self.prompt_id != prompt {
            return Some(false);
        }
        if self.run_id.is_none() {
            let (seq, run) = submitted?;
            if *seq != prompt {
                return Some(false);
            }
            self.run_id = Some(run.clone());
        }
        let run = self.run_id.as_deref()?;
        if tasks
            .install_identity(run)
            .is_none_or(|(id, v)| !id.eq_ignore_ascii_case(&self.modpack_id) || v != self.version)
            || tasks.cancellation(run).is_none_or(|c| c.cancelled())
        {
            return Some(false);
        }
        match tasks.snapshot(run).and_then(|v| v["status"].as_u64()) {
            Some(0 | 1) => None,
            Some(2) => Some(true),
            _ => Some(false),
        }
    }
}

pub struct App {
    enter_seq: std::cell::Cell<u64>,
    enter_cancel: RefCell<crate::tasks::Cancellation>,
    pending_enter: RefCell<Option<PendingRoomEnter>>,
    ui: slint::Weak<AppWindow>,
    runtime: tokio::runtime::Handle,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    config: Config,
    hosts: Hosts,
    dm_hosts: DmHosts,
    directory: Directory,
    host_list_open: bool,
    dm_list_failed: bool,
    dm_players: HashMap<uuid::Uuid, String>,
    packs: Vec<crate::packs::InstalledPack>,
    api: Option<Client>,
    /// The signed-in session, also while the menu is still loading and `api` is empty.
    session: Option<Client>,
    play_revision: u64,
    login_ui: Rc<RefCell<crate::login::LoginUi>>,
    pack_ui: Rc<RefCell<crate::packs::PackUi>>,
    plaza: Rc<RefCell<crate::plaza::Plaza>>,
    rooms: Rc<RefCell<crate::rooms_ui::RoomsUi>>,
    room_pages: Rc<RefCell<crate::room_pages_ui::RoomPagesUi>>,
    save_import: Rc<RefCell<crate::save_import_ui::SaveImportUi>>,
    account_ui: Rc<RefCell<crate::account_ui::AccountUi>>,
    mail_ui: Rc<RefCell<crate::mail_ui::MailUi>>,
    settings_ui: Rc<RefCell<crate::settings_ui::SettingsUi>>,
    rdipack2_ui: Rc<RefCell<crate::rdipack2_ui::Rdipack2Ui>>,
    content_ui: Rc<RefCell<crate::content_ui::ContentUi>>,
    base_world_ui: Rc<RefCell<crate::base_world_ui::BaseWorldUi>>,
    closet_ui: Rc<RefCell<crate::closet_ui::ClosetUi>>,
    mcp_ui: Rc<RefCell<crate::mcp_ui::McpUi>>,
    heads: HeadCache,
    icons: IconCache,
    people: PeopleCache,
    jobs: HashMap<String, JoinHandle<()>>,
    page_job: Option<JoinHandle<()>>,
    directory_job: Option<JoinHandle<()>>,
    page_seq: u64,
    directory_seq: u64,
    page_failed: bool,
    directory_failed: bool,
    poll_job: Option<JoinHandle<()>>,
    next_online_poll: Option<Instant>,
    mine_job: Option<JoinHandle<()>>,
    mine_seq: u64,
    mine_refresh: hosts::MineRefresh,
    appearance_job: Option<JoinHandle<()>>,
    player_appearance: Option<Appearance>,
    crowd_job: Option<JoinHandle<()>>,
    crowd_skins: Vec<(String, Skin)>,
    online_crowd: OnlineCrowd,
    epoch: u64,
    paused: Arc<AtomicBool>,
    refresh_pending: bool,
    fallback: slint::Image,
    /// Kept for the app's lifetime and updated row by row: replacing a model recreates every tile,
    /// and femtovg then uploads every icon again (in-memory images have no shared texture cache).
    tiles: [Rc<VecModel<TileData>>; 2],
    host_list_rows: Rc<VecModel<HostListRow>>,
    /// The 游戏 menu; redrawn when a game changes, and now and then for its start times.
    games: Rc<VecModel<GameRow>>,
    games_rendered: Instant,
    interactions: [Interaction; 2],
    last_scale: f32,
}
impl App {
    pub fn new(
        ui: &AppWindow,
        config: Config,
        runtime: tokio::runtime::Handle,
        paused: Arc<AtomicBool>,
    ) -> Result<Rc<RefCell<Self>>> {
        let (tx, rx) = mpsc::channel();
        let fallback = images::to_slint(&images::steve()?);
        ui.set_player_head(fallback.clone());
        let tiles = [Rc::new(VecModel::default()), Rc::new(VecModel::default())];
        ui.set_hosts(ModelRc::from(tiles[0].clone()));
        ui.set_modpacks(ModelRc::from(tiles[1].clone()));
        let host_list_rows = Rc::new(VecModel::default());
        ui.set_all_hosts(ModelRc::from(host_list_rows.clone()));
        let games = Rc::new(VecModel::default());
        ui.set_games(ModelRc::from(games.clone()));
        let pack_ui = crate::packs::PackUi::wire(ui, runtime.clone());
        {
            let play = pack_ui.borrow().play.clone();
            play.set_journal(crate::play::recovery::path());
            let idle = runtime.clone();
            play.set_rooms_idle(std::sync::Arc::new(move || {
                idle.spawn(crate::route::link::stop());
            }));
            let report = crate::pack_install::tx::recover(&crate::local_packs::versions_dir(), &play, None);
            pack_ui.borrow_mut().report(ui, report);
            play.recover();
        }
        crate::java_runtime::start(&runtime, pack_ui.borrow().tasks());
        let plaza = crate::plaza::Plaza::wire(ui, runtime.clone(), &pack_ui);
        let login_ui = crate::login::LoginUi::wire(ui, runtime.clone(), config.server.clone());
        let rooms = crate::rooms_ui::RoomsUi::wire(ui, runtime.clone(), config.renderer == "femtovg-wgpu");
        let room_pages =
            crate::room_pages_ui::RoomPagesUi::wire(ui, runtime.clone(), pack_ui.borrow().tasks(), pack_ui.borrow().play.clone());
        let save_import = crate::save_import_ui::SaveImportUi::wire(ui, runtime.clone(), pack_ui.clone(), config.server.clone());
        let account_ui = crate::account_ui::AccountUi::wire(ui, runtime.clone(), config.server.clone(), config.renderer == "femtovg-wgpu");
        let mail_ui = crate::mail_ui::MailUi::wire(ui, runtime.clone());
        let rdipack2_ui = crate::rdipack2_ui::Rdipack2Ui::wire(ui, runtime.clone(), &pack_ui);
        let content_ui = crate::content_ui::ContentUi::wire(ui, runtime.clone(), pack_ui.clone());
        let base_world_ui = crate::base_world_ui::BaseWorldUi::wire(ui, runtime.clone(), pack_ui.borrow().tasks());
        let closet_ui = crate::closet_ui::ClosetUi::wire(ui, runtime.clone(), config.renderer == "femtovg-wgpu");
        let search = crate::catalog::search::Handle::launcher();
        let settings_ui = crate::settings_ui::SettingsUi::wire(ui, runtime.clone(), pack_ui.borrow().tasks(), pack_ui.borrow().play.clone(), config.server.clone(), search.clone());
        let mcp_ui = crate::mcp_ui::McpUi::wire(ui, runtime.clone(), pack_ui.borrow().play.clone(), pack_ui.borrow().tasks(), search);
        if !config.gallery && !config.ui_proof {
            mcp_ui.borrow_mut().start_by_itself(ui);
        }
        let app = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            runtime,
            tx,
            rx,
            config,
            hosts: Hosts::default(),
            dm_hosts: Vec::new(),
            directory: Directory::default(),
            host_list_open: false,
            dm_list_failed: false,
            dm_players: HashMap::new(),
            packs: vec![],
            api: None,
            session: None,
            pack_ui,
            plaza,
            rooms,
            room_pages,
            save_import,
            account_ui,
            mail_ui,
            settings_ui,
            rdipack2_ui,
            content_ui,
            base_world_ui,
            closet_ui,
            mcp_ui,
            login_ui,
            play_revision: 0,
            heads: HeadCache::default(),
            icons: lru::LruCache::new(NonZeroUsize::new(ART_CACHE_MIN).unwrap()),
            people: lru::LruCache::new(NonZeroUsize::new(ART_CACHE_MIN).unwrap()),
            jobs: HashMap::new(),
            page_job: None,
            directory_job: None,
            page_seq: 0,
            directory_seq: 0,
            page_failed: false,
            directory_failed: false,
            poll_job: None,
            next_online_poll: None,
            mine_job: None,
            mine_seq: 0,
            mine_refresh: hosts::MineRefresh::default(),
            appearance_job: None,
            player_appearance: None,
            crowd_job: None,
            crowd_skins: Vec::new(),
            online_crowd: OnlineCrowd::default(),
            epoch: 0,
            enter_seq: Default::default(),
            enter_cancel: Default::default(),
            pending_enter: Default::default(),
            paused,
            refresh_pending: false,
            fallback,
            tiles,
            host_list_rows,
            games,
            games_rendered: Instant::now(),
            interactions: [Interaction::new(), Interaction::new()],
            last_scale: 0.0,
        }));
        Self::wire(&app, ui);
        if !app.borrow().config.ui_proof && !app.borrow().config.gallery {
            app.borrow_mut().login();
        } else {
            ui.set_loading(false);
        }
        Ok(app)
    }
    fn wire_tabs(ui: &AppWindow, tx: mpsc::Sender<Event>) {
        // Returning from a deleted pack invokes this synchronously inside App::tick.
        // Keep selection in Slint and let the tick refresh tiles once for the final tab.
        let window = ui.as_weak();
        ui.on_select_tab(move |tab| {
            if let Some(ui) = window.upgrade() {
                ui.set_selected(tab);
                let _ = tx.send(Event::TabSelected);
            }
        });
    }

    fn wire(app: &Rc<RefCell<Self>>, ui: &AppWindow) {
        Self::wire_tabs(ui, app.borrow().tx.clone());
        let weak = Rc::downgrade(app);
        ui.on_retry(move || {
            if let Some(a) = weak.upgrade() {
                a.borrow_mut().login();
            }
        });
        let weak = Rc::downgrade(app);
        ui.on_retry_page(move || {
            if let Some(a) = weak.upgrade() {
                let mut a = a.borrow_mut();
                a.page_failed = false;
                a.directory_failed = false;
                a.load_page();
            }
        });
        let weak = Rc::downgrade(app);
        ui.on_load_host_page(move || {
            if let Some(a) = weak.upgrade()
                && let Ok(mut a) = a.try_borrow_mut()
            {
                a.load_page();
            }
        });
        let weak = Rc::downgrade(app);
        ui.on_scroll_changed(move || {
            if let Some(a) = weak.upgrade()
                && let Ok(mut a) = a.try_borrow_mut()
            {
                a.refresh();
            }
        });
        let weak = Rc::downgrade(app);
        ui.on_tile_press(move |tab, index, on| {
            if let Some(a) = weak.upgrade() {
                let mut a = a.borrow_mut();
                let i = &mut a.interactions[tab as usize];
                if on {
                    i.pressed = index;
                    i.press_spring.target(1.0, 10000.0, 1.0);
                } else if i.pressed == index {
                    i.press_spring.target(0.0, 400.0, 0.55);
                }
            }
        });
        let weak = Rc::downgrade(app);
        ui.on_tile_action(move |tab, index, right| {
            if let Some(a) = weak.upgrade()
                && let Some(entry) = a.borrow().entries(tab as usize).get(index as usize)
            {
                let action = if right { "detail" } else { "play" };
                let id = &entry.art.id;
                tracing::info!(%id, action, "Room tile action");
                if tab == 1 {
                    let version = a.borrow().pack_version(id);
                    a.borrow().pack_ui.borrow_mut().open_pack(id, &entry.name, &version, right);
                } else if tab == 0 && !right {
                    a.borrow().play_host(id);
                } else if tab == 0 && let Some(ui) = a.borrow().ui.upgrade() {
                    a.borrow().enter_cancel.borrow().cancel();
                    a.borrow().pending_enter.borrow_mut().take();
                    ui.global::<crate::Rooms>().invoke_action("open".into(), id.as_str().into());
                } else if let Some(ui) = a.borrow().ui.upgrade() {
                    ui.invoke_stub(if tab == 0 { "房间详情".into() } else { "整合包详情".into() });
                }
            }
        });
        let game_app = Rc::downgrade(app);
        ui.on_game_action(move |action, id| {
            let Some(app) = game_app.upgrade() else {
                return;
            };
            let app = app.borrow();
            let Some(ui) = app.ui.upgrade() else {
                return;
            };
            let play = app.pack_ui.borrow().play.clone();
            let alive = |id: &str| play.views().iter().any(|v| v.id == id && (v.preparing || v.running));
            let result = match action.as_str() {
                "stop" if !alive(&id) => Ok(()),
                "stop" => play.stop(&id, false),
                "wait" => { play.wait_longer(&id); Ok(()) }
                "force" => {
                    let id = id.to_string();
                    app.runtime.spawn_blocking(move || play.force_stalled(&id));
                    Ok(())
                }
                "stop-all" => {
                    play.stop_all(false);
                    Ok(())
                }
                "remove" => play.remove(&id),
                "restart" => {
                    app.restart_game(&ui, &id);
                    Ok(())
                }
                _ => Ok(()),
            };
            if let Err(error) = result {
                tracing::warn!(error = %format!("{error:#}"), %action, "游戏菜单操作失败");
                ui.set_action_error(format!("{error:#}").into());
            }
        });
        let duplicate_app = Rc::downgrade(app);
        ui.on_confirm_duplicate(move || {
            if let Some(app) = duplicate_app.upgrade() {
                let app = app.borrow();
                if let (Some(api), Some(ui)) = (app.api.clone(), app.ui.upgrade()) {
                    let id = ui.get_duplicate_host().to_string();
                    ui.set_duplicate_host("".into());
                    if id.starts_with("pack:") {
                        app.pack_ui.borrow_mut().action("play.duplicate", "");
                        return;
                    }
                    let _ = api;
                    app.start_room(&ui, &id, true);
                }
            }
        });
        ui.on_stub(|name| tracing::info!(action=%name,"Prototype action"));
        let weak = Rc::downgrade(app);
        ui.on_logout(move || {
            if let Some(a) = weak.upgrade() {
                a.borrow_mut().logout();
            }
        });
    }
    fn player_enabled(&self) -> bool {
        let c = &self.config;
        !c.no_scene
            && c.renderer == "femtovg-wgpu"
            && !c.scene.p1_only
            && !c.scene.p2_only
            && !c.scene.p3_only
            && !c.scene.pipelines_only
            && !c.scene.steve_only
    }
    fn crowd_enabled(&self) -> bool {
        self.player_enabled() && !self.config.scene.no_crowd
    }
    /// Terminal scene state: cancels pending downloads and discards anything not yet uploaded.
    pub fn stop_player_appearance(&mut self) {
        for job in [&mut self.appearance_job, &mut self.crowd_job, &mut self.poll_job] {
            if let Some(job) = job.take() {
                job.abort();
            }
        }
        self.player_appearance = None;
        self.crowd_skins.clear();
        self.online_crowd.update(Vec::new());
        self.config.no_scene = true;
    }
    /// The skin preview's player, drawn by the render loop.
    pub fn avatar(&self) -> crate::closet_ui::Avatar {
        self.closet_ui.borrow().avatar()
    }
    /// The room page's members as 3D players, drawn by the render loop.
    pub fn member_figures(&self) -> crate::member_figures::Figures {
        self.rooms.borrow().figures()
    }
    /// 个人信息's own 3D player, drawn by the render loop.
    pub fn me_figure(&self) -> crate::member_figures::Figures {
        self.account_ui.borrow().figure()
    }
    /// U4e2 D3: after a change of clothes, the title bar head, the account's player in the parade
    /// and the cached player cards follow (Compose updates the session and `playerInfoCache`).
    fn clothes_changed(&mut self, clothes: crate::closet::Clothes) {
        let Some(api) = self.api.clone() else { return };
        if let Ok(uid) = api.uid() {
            self.plaza.borrow_mut().forget_player(&uid);
            self.rooms.borrow_mut().forget_player(&uid);
        }
        let (tx, epoch, http) = (self.tx.clone(), self.epoch, api.public_http());
        self.runtime.spawn(async move {
            let result = images::background_appearance(&http, Some(clothes.to_cloth())).await;
            let _ = tx.send(Event::Clothes(epoch, result));
        });
    }
    pub fn take_player_appearance(&mut self) -> Option<Appearance> {
        self.player_appearance.take()
    }
    pub fn take_crowd_skins(&mut self) -> Vec<(String, Skin)> {
        std::mem::take(&mut self.crowd_skins)
    }
    pub fn take_online_players(&mut self) -> Option<Vec<String>> {
        self.online_crowd.take_roster()
    }
    fn poll_online_players(&mut self) {
        if !self.crowd_enabled()
            || self.poll_job.is_some()
            || self.next_online_poll.is_some_and(|deadline| Instant::now() < deadline)
        {
            return;
        }
        if let Some(api) = self.api.clone() {
            let tx = self.tx.clone();
            let epoch = self.epoch;
            self.poll_job = Some(self.runtime.spawn(async move {
                let result = api.get("/host/online-player-ids").await;
                let _ = tx.send(Event::Online(epoch, result));
            }));
        }
    }
    fn refresh_online_crowd(&mut self, ids: Vec<String>) {
        if self.online_crowd.update(ids) {
            self.crowd_skins
                .retain(|(id, _)| self.online_crowd.ids.binary_search(id).is_ok());
            if let Some(ui) = self.ui.upgrade() {
                ui.window().request_redraw();
            }
        }
        if self.crowd_job.is_some() {
            return;
        }
        let ids = self.online_crowd.unchecked_ids();
        if ids.is_empty() {
            return;
        }
        if let Some(api) = self.api.clone() {
            let tx = self.tx.clone();
            let epoch = self.epoch;
            self.crowd_job = Some(self.runtime.spawn(async move {
                images::online_crowd(&api, ids, |id, skin| {
                    let _ = tx.send(Event::CrowdSkin(epoch, id, skin));
                })
                .await;
                let _ = tx.send(Event::OnlineSkinsFinished(epoch));
            }));
        }
    }
    fn login(&mut self) {
        self.api = None;
        self.session = None;
        self.pack_ui.borrow_mut().connect(None);
        self.plaza.borrow_mut().connect(None);
        self.rooms.borrow_mut().connect(None);
        self.room_pages.borrow_mut().connect(None);
        self.save_import.borrow_mut().connect(None);
        self.account_ui.borrow_mut().connect(None);
        self.mail_ui.borrow_mut().connect(None);
        self.settings_ui.borrow_mut().connect(None);
        self.rdipack2_ui.borrow_mut().connect(None);
        self.content_ui.borrow_mut().connect(None);
        self.base_world_ui.borrow_mut().connect(None);
        self.closet_ui.borrow_mut().connect(None);
        self.login_ui.borrow_mut().start();
    }
    /// Games and tasks belong to the signed-in account, so logging out waits for them.
    fn logout(&mut self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if ui.get_game_running()
            || self.pack_ui.borrow().has_running_tasks()
            || ui.get_play_busy()
            || ui.get_loading()
        {
            ui.set_action_error("游戏或任务正在运行，结束后才能退出登录".into());
            return;
        }
        let Some(session) = self.session.take() else {
            return;
        };
        self.stop_jobs();
        self.api = None;
        self.hosts = Hosts::default();
        self.dm_hosts.clear();
        self.dm_list_failed = false;
        self.dm_players.clear();
        self.heads = HeadCache::default();
        ui.set_host_notice("".into());
        self.host_list_rows.clear();
        ui.set_page_error("".into());
        ui.set_loading_more(false);
        self.packs.clear();
        self.icons.clear();
        self.people.clear();
        for model in &self.tiles {
            model.clear();
        }
        ui.set_options_dirty(false);
        ui.invoke_navigate("home".into());
        self.pack_ui.borrow_mut().connect(None);
        self.plaza.borrow_mut().connect(None);
        self.rooms.borrow_mut().connect(None);
        self.room_pages.borrow_mut().connect(None);
        self.save_import.borrow_mut().connect(None);
        self.account_ui.borrow_mut().connect(None);
        self.mail_ui.borrow_mut().connect(None);
        self.settings_ui.borrow_mut().connect(None);
        self.rdipack2_ui.borrow_mut().connect(None);
        self.content_ui.borrow_mut().connect(None);
        self.base_world_ui.borrow_mut().connect(None);
        self.closet_ui.borrow_mut().connect(None);
        ui.set_player_name("未登录".into());
        ui.set_player_head(self.fallback.clone());
        self.login_ui.borrow_mut().sign_out(session);
    }
    fn stop_jobs(&mut self) {
        self.directory = Directory::default();
        self.host_list_open = false;
        self.page_failed = false;
        self.directory_failed = false;
        self.enter_cancel.borrow().cancel();
        self.pending_enter.borrow_mut().take();
        self.epoch += 1;
        self.next_online_poll = None;
        self.mine_refresh = hosts::MineRefresh::default();
        self.online_crowd.update(Vec::new());
        self.crowd_skins.clear();
        for (_, j) in self.jobs.drain() {
            j.abort();
        }
        for job in [
            &mut self.page_job,
            &mut self.directory_job,
            &mut self.poll_job,
            &mut self.mine_job,
            &mut self.appearance_job,
            &mut self.crowd_job,
        ] {
            if let Some(j) = job.take() {
                j.abort();
            }
        }
    }
    fn load_menu(&mut self, api: Client) {
        self.stop_jobs();
        self.session = Some(api.clone());
        self.plaza.borrow_mut().connect(Some(api.clone()));
        self.rooms.borrow_mut().connect(Some(api.clone()));
        self.room_pages.borrow_mut().connect(Some(api.clone()));
        self.save_import.borrow_mut().connect(Some(api.clone()));
        self.account_ui.borrow_mut().connect(Some(api.clone()));
        self.mail_ui.borrow_mut().connect(Some(api.clone()));
        self.settings_ui.borrow_mut().connect(Some(api.clone()));
        self.rdipack2_ui.borrow_mut().connect(Some(api.clone()));
        self.content_ui.borrow_mut().connect(Some(api.clone()));
        self.base_world_ui.borrow_mut().connect(Some(api.clone()));
        self.closet_ui.borrow_mut().connect(Some(api.clone()));
        self.player_appearance = if self.player_enabled() && !self.crowd_enabled() {
            match Appearance::steve() {
                Ok(appearance) => Some(appearance),
                Err(error) => {
                    tracing::error!(error=%format!("{error:#}"),"Account player fallback decode failed");
                    None
                }
            }
        } else {
            None
        };
        self.hosts = Hosts::default();
        self.dm_hosts.clear();
        self.dm_list_failed = false;
        self.dm_players.clear();
        self.heads = HeadCache::default();
        self.packs.clear();
        self.pack_ui.borrow_mut().connect(None);
        self.api = None;
        self.icons.clear();
        self.people.clear();
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        ui.set_loading(false);
        ui.set_error("".into());
        ui.set_page_error("".into());
        ui.set_host_notice("".into());
        ui.set_loading_more(false);
        self.host_list_rows.clear();
        for model in &self.tiles {
            model.clear();
        }
        // The signed-in profile already contains everything needed to show the menu.
        ui.set_player_name(api.account_name().as_str().into());
        ui.set_player_head(self.fallback.clone());
        self.api = Some(api.clone());
        self.pack_ui.borrow_mut().connect(Some(api.clone()));
        self.fetch_mine(false);
        let (server, endpoint) = (api.server().clone(), crate::route::Endpoint::new(&self.config.server));
        self.runtime.spawn(async move {
            let _ = crate::route::refresh(&server, &endpoint).await;
        });
        let (tx, epoch) = (self.tx.clone(), self.epoch);
        self.appearance_job = Some(self.runtime.spawn(async move {
            let result = images::background_appearance(&api.public_http(), api.server().profile().cloth).await;
            let _ = tx.send(Event::Appearance(epoch, result));
        }));
        self.refresh();
        if ui.get_host_list_near_end() {
            self.load_page();
        }
    }
    fn pack_version(&self, id: &str) -> String {
        self.packs
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.version.clone())
            .unwrap_or_default()
    }
    fn dm_entry(&self, (host, pack): &DmHost) -> Entry {
        let pack_name = pack.as_ref().map_or("未知整合包", |pack| pack.name.as_str());
        Entry {
            latest: String::new(),
            visibility: if host.is_public { "公共" } else { "私人" },
            name: format!("{}.dm", host.name),
            detail: format!("{pack_name} · {}", host.state.label()),
            version: crate::rooms_ui::dm_version(host),
            playable: pack.as_ref().is_some_and(|p| crate::dm::capabilities::for_pack(p).can_play(host.state)),
            initial: host_placeholder(&host.name, pack_name),
            art: ArtSource {
                id: host.id.to_string(),
                url: pack.as_ref().and_then(|pack| pack.icon.clone()),
                owner: self.dm_players.get(&host.creator_id).cloned(),
                heads: Vec::new(),
            },
            status: host.state.indicator(),
        }
    }

    fn dm_list_entries(&self) -> impl Iterator<Item = ListEntry> + '_ {
        let mine = self.dm_hosts.iter().map(|row| ListEntry::Accessible(self.dm_entry(row)));
        let others = self.directory.discovered(&self.dm_hosts).map(|item| match item {
            DirectoryItem::Accessible(row) => ListEntry::Accessible(self.dm_entry(row)),
            DirectoryItem::Locked(name) => ListEntry::Locked(name.clone()),
        });
        mine.chain(others)
    }

    fn entries(&self, tab: usize) -> Vec<Entry> {
        if tab == 0 {
            self.dm_hosts.iter().map(|row| self.dm_entry(row))
                .chain(self.hosts.shown(false).into_iter().cloned().map(|h| Entry {
                    latest: String::new(),
                    visibility: "",
                    initial: host_placeholder(&h.name, &h.modpack_name),
                    name: h.name,
                    detail: h.modpack_name,
                    version: h.pack_ver.unwrap_or_default(),
                    playable: h.playable,
                    art: ArtSource {
                        id: h.id,
                        url: h.icon_url,
                        owner: h.owner_id,
                        heads: h.online_player_ids,
                    },
                    status: match h.status {
                        HostStatus::Playable => 1,
                        HostStatus::Started => 2,
                        _ => 0,
                    },
                })
                ).collect()
        } else {
            let query = self.ui.upgrade().map(|ui| ui.get_installed_query().trim().to_lowercase()).unwrap_or_default();
            self.packs
                .iter()
                .filter(|m| query.is_empty() || m.name.to_lowercase().contains(&query))
                .map(|m| Entry {
                    latest: m.latest.clone().unwrap_or_default(),
                    visibility: "",
                    name: m.name.clone(),
                    initial: name_placeholder(&m.name),
                    detail: match (m.local, m.install_time()) {
                        (true, Some(time)) => format!("本地导入 · {}安装", crate::human_time::relative_now(time.timestamp_millis())),
                        (false, Some(time)) => format!("{}安装", crate::human_time::relative_now(time.timestamp_millis())),
                        (true, None) => "本地导入".into(),
                        (false, None) => String::new(),
                    },
                    version: m.version.clone(),
                    playable: true,
                    art: ArtSource {
                        id: m.id.clone(),
                        url: m.icon.clone(),
                        owner: None,
                        heads: vec![],
                    },
                    status: 0,
                })
                .collect()
        }
    }
    fn play_host(&self, id: &str) {
        let (Some(api), Some(ui)) = (self.api.clone(), self.ui.upgrade()) else {
            return;
        };
        if ui.get_loading() || !(uuid::Uuid::parse_str(id).is_ok() || self.hosts.mine.get(id).is_some_and(|host| host.playable)) {
            return;
        }
        let _ = api;
        self.start_room(&ui, id, false);
    }
    /// J5b/J5c: every room starts in Rust (Forge 1.20.1, NeoForge 1.21.1, Fabric 1.20.1, GTNH).
    fn start_room(&self, ui: &crate::AppWindow, id: &str, allow_duplicate: bool) {
        self.start_checked(ui, id, allow_duplicate, None);
    }
    fn start_checked(&self, ui: &crate::AppWindow, id: &str, allow_duplicate: bool, pending: Option<PendingRoomEnter>) {
        self.enter_cancel.replace(Default::default()).cancel();
        self.pending_enter.borrow_mut().take();
        let (epoch, seq) = (self.epoch, self.enter_seq.get() + 1);
        self.enter_seq.set(seq);
        let Some(api) = self.api.clone() else {
            return;
        };
        crate::java_runtime::start(&self.runtime, self.pack_ui.borrow().tasks());
        let (builder, tasks) = {
            let packs = self.pack_ui.borrow();
            (packs.room_deps(&self.config.server), packs.tasks())
        };
        let Some(builder) = builder else {
            ui.set_action_error("请先登录".into());
            return;
        };
        ui.set_loading(true);
        ui.global::<crate::Rooms>().set_entering(true);
        let size = ui.window().size();
        let request = crate::play::room::RoomStart {
            expected: pending.map(|p| crate::play::room::ExpectedPack {
                id: p.modpack_id,
                version: p.version,
                run: p.run_id.unwrap_or_default(),
                cancel: self.enter_cancel.borrow().clone(),
            }),
            host_id: id.to_owned(),
            window: (size.width, size.height),
            allow_duplicate,
        };
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            use crate::play::room::Entered;
            let id = request.host_id.clone();
            let versions = crate::local_packs::versions_dir();
            let java = crate::java_runtime::state();
            let entered = if uuid::Uuid::parse_str(&id).is_ok() {
                crate::play::room::enter_dm(&api, &tasks, &versions, java, builder, request).await
            } else {
                crate::play::room::enter(&api, &tasks, &versions, java, builder, request).await
            };
            let event = match entered {
                Ok(Entered::Started(_)) => Event::Started(Ok(serde_json::json!({"accepted": true}))),
                Ok(Entered::Duplicate) => Event::Started(Ok(serde_json::json!({"duplicateVersion": true, "hostId": id}))),
                // J4c 4.3: the room's pack must be installed first.
                Ok(Entered::Installing(run)) => Event::NeedPack(epoch, seq, id, allow_duplicate, Ok(run)),
                Ok(Entered::NeedInstall(pack)) => Event::NeedPack(
                    epoch,
                    seq,
                    id,
                    allow_duplicate,
                    Err(serde_json::json!({"modpackId": pack.modpack_id,
                    "version": pack.version, "name": pack.name, "size": pack.size})),
                ),
                Ok(Entered::JavaMissing) => Event::Started(Err(anyhow::anyhow!(crate::java_runtime::MISSING_MESSAGE))),
                Err(error) => Event::Started(Err(error)),
            };
            let _ = tx.send(event);
        });
    }
    /// Asks `/host/my` again. `reset` starts the list over; otherwise the reply only replaces the
    /// playable rooms and keeps the pages of other rooms.
    fn fetch_mine(&mut self, reset: bool) {
        let Some(api) = self.api.clone() else {
            return;
        };
        if reset {
            self.page_seq += 1;
            if let Some(job) = self.page_job.take() {
                job.abort();
            }
            self.page_failed = false;
            self.hosts.reset_pages();
            self.reset_directory();
            self.load_page();
        }
        if let Some(job) = self.mine_job.take() {
            job.abort();
        }
        self.mine_seq += 1;
        self.mine_refresh.sent(Instant::now());
        tracing::debug!(reset, seq = self.mine_seq, "Asking /host/my again");
        let (tx, epoch, seq) = (self.tx.clone(), self.epoch, self.mine_seq);
        let sessions = self.pack_ui.borrow().play.clone();
        self.mine_job = Some(self.runtime.spawn(async move {
            tokio::join!(
                async {
                    let result = api.get("/host/my").await;
                    let _ = tx.send(Event::Mine { epoch, seq, result });
                },
                async {
                    let result = fetch_dm_hosts(&api).await;
                    if api.server().dm_list_enabled() && let Ok(rows) = &result {
                        let hosts = rows.iter().map(|(h,_)|h.clone()).collect();
                        let api = api.clone();
                        tokio::spawn(async move {
                            if let Err(error) = crate::modpack_v2::bindings::refresh(api,sessions,hosts).await {
                                tracing::warn!(%error,"暂缓清理旧DM修订");
                            }
                        });
                    }
                    let _ = tx.send(Event::DmHosts(epoch, seq, result));
                }
            );
        }));
    }
    fn reset_directory(&mut self) {
        self.directory_seq += 1;
        if let Some(job) = self.directory_job.take() {
            job.abort();
        }
        self.directory = Directory::default();
        self.directory_failed = false;
    }

    fn load_page(&mut self) {
        let Some(api) = self.api.clone() else {
            return;
        };
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        if !ui.get_host_list_visible() {
            return;
        }
        let epoch = self.epoch;
        if !self.hosts.ended && !self.page_failed && self.page_job.is_none() {
            let tx = self.tx.clone();
            let page = self.hosts.next_page;
            let seq = self.page_seq;
            let api = api.clone();
            self.page_job = Some(self.runtime.spawn(async move {
                let result = api.get(&format!("/host/list/{page}")).await;
                let _ = tx.send(Event::Page(epoch, seq, result));
            }));
        }
        if api.server().dm_list_enabled() && !self.directory.ended && !self.directory_failed && self.directory_job.is_none() {
            let tx = self.tx.clone();
            let before = self.directory.before;
            let seq = self.directory_seq;
            self.directory_job = Some(self.runtime.spawn(async move {
                let result = fetch_directory_page(&api, before).await;
                let _ = tx.send(Event::DirectoryPage(epoch, seq, result));
            }));
        }
        self.show_page_status(&ui);
    }

    fn show_page_status(&self, ui: &AppWindow) {
        let loading = self.page_job.is_some() || self.directory_job.is_some();
        ui.set_loading_more(loading);
        ui.set_page_error(if !loading && (self.page_failed || self.directory_failed) {
            "房间加载失败".into()
        } else {
            "".into()
        });
    }

    fn page_finished(&mut self, ui: &AppWindow) {
        self.refresh();
        // A directory page may consist entirely of rooms already in /hosts.
        if ui.get_host_list_near_end() {
            self.load_page();
        } else {
            self.show_page_status(ui);
        }
    }

    fn refresh(&mut self) {
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let size = (108.0 * ui.window().scale_factor()).ceil().max(1.0) as u32;
        let mut wanted = HashSet::new();
        let mut pending = vec![];
        let list_visible = ui.get_host_list_visible();
        if list_visible != self.host_list_open {
            if list_visible {
                self.fetch_mine(true);
            } else {
                // A later invitation must not be hidden by a locked row from a closed list.
                self.reset_directory();
            }
        }
        self.host_list_open = list_visible;
        if list_visible {
            let visible =
                ui.get_host_list_first_room() as usize..ui.get_host_list_end_room() as usize;
            // What each room showed, kept while its new art loads.
            let shown: HashMap<_, _> = self.host_list_rows.iter().map(|row| (row.id.clone(), row)).collect();
            let entries: Vec<_> = self
                .dm_list_entries()
                .chain(self.hosts.shown(true).into_iter().map(|host| ListEntry::Accessible(Entry {
                    latest: String::new(),
                    visibility: "",
                    name: host.name.clone(),
                    detail: host.modpack_name.clone(),
                    version: host.pack_ver.clone().unwrap_or_default(),
                    initial: host_placeholder(&host.name, &host.modpack_name),
                    playable: host.playable,
                    status: 0,
                    art: ArtSource {
                        id: host.id.clone(),
                        url: host.icon_url.clone(),
                        owner: None,
                        heads: host.online_player_ids.iter().take(5).cloned().collect(),
                    },
                })))
                .collect();
            let rows = entries
                .into_iter()
                .enumerate()
                .map(|(index, entry)| {
                    let entry = match entry {
                        ListEntry::Accessible(entry) => entry,
                        ListEntry::Locked(name) => return HostListRow {
                            name: format!("{name}.dm").into(),
                            visibility: "私人".into(),
                            locked: true,
                            ..Default::default()
                        },
                    };
                    let mut row = HostListRow {
                        id: entry.art.id.as_str().into(),
                        name: entry.name.into(),
                        visibility: entry.visibility.into(),
                        modpack: if entry.version.trim().is_empty() { entry.detail.into() } else {
                            format!("{} · {}", entry.detail, entry.version).into()
                        },
                        initial: entry.initial,
                        ..Default::default()
                    };
                    if visible.contains(&index) {
                        let source = entry.art;
                        let art = lookup_art(
                            &mut self.icons,
                            &mut self.people,
                            &source,
                            size,
                            &self.fallback,
                            &mut wanted,
                            &mut pending,
                        );
                        let before = shown.get(&row.id);
                        match art.icon {
                            Some(icon) => {
                                row.has_icon = icon.is_some();
                                row.icon = icon.unwrap_or_default();
                            }
                            None => {
                                if let Some(before) = before.filter(|b| b.has_icon) {
                                    row.icon = before.icon.clone();
                                    row.has_icon = true;
                                }
                            }
                        }
                        match art.people {
                            Some(people) => row.heads = people.heads,
                            None => {
                                if let Some(before) = before {
                                    row.heads = before.heads.clone();
                                }
                            }
                        }
                    }
                    row
                })
                .collect();
            sync_rows(&self.host_list_rows, rows);
        }
        // The viewport can fit these rows even before the new entries reach the Slint model.
        let columns = ui.get_menu_grid_columns().max(1) as usize;
        let selected = ui.get_selected() as usize;
        for tab in 0..self.tiles.len() {
            let entries = self.entries(tab);
            let (scroll, viewport_height, pitch) = if tab == 0 {
                (ui.get_host_scroll(), ui.get_menu_grid_height(), ui.get_menu_grid_row_pitch())
            } else {
                (ui.get_modpack_scroll(), ui.get_pack_grid_height(), ui.get_pack_grid_row_pitch())
            };
            let rows = hosts::visible_rows(
                scroll,
                viewport_height,
                pitch,
                entries.len().div_ceil(columns),
            );
            let shown: HashMap<_, _> = self.tiles[tab].iter().map(|tile| (tile.id.clone(), tile)).collect();
            let model: Vec<_> = entries
                .iter()
                .enumerate()
                .map(|(index, e)| {
                    let visible = rows.contains(&(index / columns))
                        && (selected == tab
                            || (ui.get_tab_position() > 0.0 && ui.get_tab_position() < 1.0));
                    let mut tile = e.tile(&self.fallback);
                    if visible {
                        let art = lookup_art(
                            &mut self.icons,
                            &mut self.people,
                            &e.art,
                            size,
                            &self.fallback,
                            &mut wanted,
                            &mut pending,
                        );
                        let before = shown.get(&tile.id);
                        match art.icon {
                            Some(icon) => {
                                tile.has_icon = icon.is_some();
                                tile.icon = icon.unwrap_or_default();
                            }
                            None => {
                                if let Some(before) = before.filter(|b| b.has_icon) {
                                    tile.icon = before.icon.clone();
                                    tile.has_icon = true;
                                }
                            }
                        }
                        match art.people {
                            Some(people) => {
                                tile.owner = people.owner;
                                tile.heads = people.heads;
                            }
                            None => {
                                if let Some(before) = before {
                                    tile.owner = before.owner.clone();
                                    tile.heads = before.heads.clone();
                                }
                            }
                        }
                    }
                    tile
                })
                .collect();
            sync_rows(&self.tiles[tab], model);
        }
        let icon_count = wanted.iter().filter(|key| key.starts_with("i|")).count();
        grow(&mut self.icons, icon_count);
        grow(&mut self.people, wanted.len() - icon_count);
        self.jobs.retain(|key, job| {
            if wanted.contains(key) {
                true
            } else {
                job.abort();
                false
            }
        });
        let Some(api) = self.api.clone() else {
            return;
        };
        for (key, job) in pending {
            if self.jobs.len() >= ART_JOBS {
                break;
            }
            if self.jobs.contains_key(&key) {
                continue;
            }
            let tx = self.tx.clone();
            let epoch = self.epoch;
            let jobkey = key.clone();
            let handle = match job {
                ArtJob::Icon(url) => {
                    let http = api.public_http();
                    self.runtime.spawn(async move {
                        let icon = match images::icon(&http, &url, size).await {
                            Ok(icon) => Some(icon),
                            Err(error) => {
                                let host = reqwest::Url::parse(&url)
                                    .ok()
                                    .and_then(|u| u.host_str().map(str::to_owned));
                                tracing::warn!(?host, error = ?error, "Icon fallback");
                                None
                            }
                        };
                        let _ = tx.send(Event::Icon(epoch, jobkey, icon));
                    })
                }
                ArtJob::People(source) => {
                    let api = api.clone();
                    let heads = self.heads.clone();
                    let fallback = images::steve();
                    self.runtime.spawn(async move {
                        let owner = if let Some(uid) = source.owner {
                            match heads.get(&api, &uid).await {
                                Ok(h) => Some(h),
                                Err(error) => {
                                    tracing::warn!(error=?error,"Owner head fallback");
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        let mut online = vec![];
                        for uid in source.heads {
                            match heads.get(&api, &uid).await {
                                Ok(h) => online.push(h),
                                Err(error) => {
                                    tracing::warn!(error=?error,"Player head fallback");
                                    if let Ok(h) = &fallback {
                                        online.push(h.clone());
                                    }
                                }
                            }
                        }
                        let _ = tx.send(Event::Art(epoch, jobkey, Art { owner, heads: online }));
                    })
                }
            };
            self.jobs.insert(key, handle);
        }
    }
    /// The task list, for work that runs outside a task (J6c launcher update).
    pub fn tasks(&self) -> crate::tasks::Manager {
        self.pack_ui.borrow().tasks()
    }
    pub fn shutdown_tasks(&self) {
        let play = self.end_games();
        // An event loop failure can bypass the closing overlay. Leave the runtime up for saves.
        while play.awaiting_games() {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.pack_ui.borrow().shutdown_tasks();
    }
    pub fn end_games(&self) -> crate::play::Sessions {
        let play = self.pack_ui.borrow().play.clone();
        play.begin_close();
        play
    }
    /// The 游戏 menu, its title bar dot, the running flag and the install guard from the Rust
    /// sessions. A game being restarted counts as alive.
    fn render_games(&mut self, ui: &AppWindow) {
        self.games_rendered = Instant::now();
        let rust = self.pack_ui.borrow().rust_sessions();
        let alive: Vec<&crate::play::SessionView> = rust.iter().filter(|s| s.preparing || s.running || s.restarting).collect();
        ui.set_game_running(!alive.is_empty());
        ui.set_games_alive(alive.len() as i32);
        ui.set_game_dot(if alive.iter().any(|s| s.running) {
            2
        } else if alive.is_empty() {
            0
        } else {
            1
        });
        sync_rows(&self.games, rust.iter().map(game_row).collect());
    }
    /// 重新启动 in the 游戏 menu; the result comes back as `Event::Restarted`.
    fn restart_game(&self, ui: &AppWindow, id: &str) {
        let builder = self.pack_ui.borrow().room_deps(&self.config.server);
        let (Some(api), Some(builder)) = (self.api.clone(), builder) else {
            ui.set_action_error("请先登录".into());
            return;
        };
        let play = self.pack_ui.borrow().play.clone();
        let (tx, link_tx, id, window) = (self.tx.clone(), self.tx.clone(), id.to_owned(), game_window(ui));
        self.runtime.spawn(async move {
            let on_link = move |link: String| {
                crate::play::restart::open_sign_in(link);
                let _ = link_tx.send(Event::SignInPage);
            };
            let result = crate::play::restart::restart(&api, builder, &play, &id, window, on_link).await;
            let _ = tx.send(Event::Restarted(result));
        });
    }
    pub fn tick(&mut self, dt: f32) {
        let authenticated = self.login_ui.borrow_mut().tick();
        if let Some(api) = authenticated {
            self.load_menu(api);
        }
        let Some(ui) = self.ui.upgrade() else {
            return;
        };
        let expired = self.session.as_ref().is_some_and(|api| api.server().reauth_required());
        if ui.get_session_expired() != expired {
            ui.set_session_expired(expired);
        }
        crate::closing::refresh_prompt(&ui, &self.pack_ui.borrow().play);
        // Served before anything that waits for focus: the agent works while the player looks away.
        let requests = self.mcp_ui.borrow().take_requests();
        for request in requests {
            self.answer_mcp(&ui, request);
        }
        self.mcp_ui.borrow_mut().tick(&ui);
        self.pack_ui.borrow_mut().tick();
        self.plaza.borrow_mut().tick();
        self.rooms.borrow_mut().tick();
        self.room_pages.borrow_mut().tick();
        self.save_import.borrow_mut().tick();
        self.account_ui.borrow_mut().tick();
        self.mail_ui.borrow_mut().tick();
        self.settings_ui.borrow_mut().tick();
        self.rdipack2_ui.borrow_mut().tick();
        self.content_ui.borrow_mut().tick();
        self.base_world_ui.borrow_mut().tick();
        self.closet_ui.borrow_mut().tick();
        let changed = self.closet_ui.borrow_mut().take_changed();
        if let Some(clothes) = changed {
            self.clothes_changed(clothes);
        }
        let play = self.rooms.borrow_mut().take_play();
        if let Some(id) = play {
            self.start_room(&ui, &id, false);
        }
        let pending = self.pending_enter.borrow_mut().take();
        if let Some(mut pending) = pending {
            let ready = {
                let packs = self.pack_ui.borrow();
                pending.ready(self.epoch, packs.prompt_id, packs.submitted.as_ref(), &packs.tasks())
            };
            match ready {
                Some(true) if self.api.is_some() => {
                    self.start_checked(&ui, &pending.host_id.clone(), pending.allow_duplicate, Some(pending))
                }
                None => *self.pending_enter.borrow_mut() = Some(pending),
                _ => (),
            }
        }
        if self.rooms.borrow_mut().take_hosts_changed() {
            self.fetch_mine(true);
        }
        // Rooms change on the server too (started, stopped, players, invites), so the tab asks
        // again while it is on screen; Compose did this only on coming back to the menu.
        let shown = self.api.is_some() && !self.paused.load(Ordering::Relaxed) && ui.get_host_tab_shown();
        if self.mine_refresh.due(shown, self.mine_job.is_some(), Instant::now()) {
            self.fetch_mine(false);
        }
        let mut dirty = false;
        if let Some(packs) = self.pack_ui.borrow_mut().take_packs() {
            self.packs = packs;
            dirty = true;
        }
        let revision = self.pack_ui.borrow().play.revision();
        if revision != self.play_revision {
            self.play_revision = revision;
            self.render_games(&ui);
        } else if self.games.row_count() > 0 && self.games_rendered.elapsed() >= GAME_TIMES_REFRESH {
            self.render_games(&ui);
        }
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::TabSelected => dirty = true,
                Event::NeedPack(epoch, seq, host_id, allow_duplicate, need) => {
                    if epoch != self.epoch || seq != self.enter_seq.get() {
                        continue;
                    }
                    ui.set_loading(false);
                    ui.global::<crate::Rooms>().set_entering(false);
                    let mut packs = self.pack_ui.borrow_mut();
                    let (run_id, modpack_id, version) = match need {
                        Ok(run) => {
                            packs.open_task(&run);
                            continue;
                        }
                        Err(prompt) => {
                            packs.action("install.prompt", &prompt.to_string());
                            let id = prompt["modpackId"].as_str().unwrap_or_default().to_owned();
                            let v = prompt["version"].as_str().unwrap_or_default().to_owned();
                            (None, id, v)
                        }
                    };
                    *self.pending_enter.borrow_mut() =
                        (crate::pack_install::AUTO_ENTER_ENABLED && uuid::Uuid::parse_str(&host_id).is_err()).then_some(PendingRoomEnter {
                            run_id,
                            prompt_id: packs.prompt_id,
                            account_session_epoch: epoch,
                            host_id,
                            modpack_id,
                            version,
                            allow_duplicate,
                        });
                }
                Event::Started(result) => {
                    ui.set_loading(false);
                    ui.global::<crate::Rooms>().set_entering(false);
                    if let Some(ui) = self.ui.upgrade() {
                        match result {
                            Ok(value) if value["duplicateVersion"] == true => {
                                ui.set_duplicate_host(
                                    value["hostId"].as_str().unwrap_or("").into(),
                                );
                            }
                            // The game started: open the MC menu so the player sees it (owner, 2026-11-27).
                            Ok(_) => ui.set_game_menu(true),
                            Err(error) => ui.set_action_error(format!("{error:#}").into()),
                        }
                    }
                }
                Event::DmPlayers(epoch, seq, result) if epoch == self.epoch && seq == self.mine_seq => {
                    match result {
                        Ok(ids) if ids != self.dm_players => {
                            self.dm_players = ids;
                            dirty = true;
                        }
                        Ok(_) => {}
                        Err(error) => tracing::warn!(%error, "DM房间创建者查询失败"),
                    }
                }
                Event::Appearance(epoch, result) if epoch == self.epoch =>
                {
                    self.appearance_job = None;
                    match result {
                        Ok(appearance) => {
                            tracing::info!(
                                slim = appearance.skin.slim,
                                cape = appearance.cape.is_some(),
                                "Account player appearance ready"
                            );
                            if let Ok(head) = images::head(&appearance.skin.pixels) {
                                ui.set_player_head(images::to_slint(&head));
                            }
                            if self.player_enabled() && !self.crowd_enabled() {
                                self.player_appearance = Some(appearance);
                            }
                            ui.window().request_redraw();
                        }
                        Err(error) => {
                            tracing::error!(error=%format!("{error:#}"),"Account player appearance failed; retaining Steve")
                        }
                    }
                }
                // The console follows the new game by itself (`Sessions::successor`).
                Event::Restarted(Ok(_)) => {}
                Event::Restarted(Err(error)) => ui.set_action_error(format!("重新启动失败：{error:#}").into()),
                Event::SignInPage => ui.invoke_notify("请在打开的网页完成正版登录".into()),
                Event::Clothes(epoch, result) if epoch == self.epoch => match result {
                    Ok(appearance) => {
                        match images::head(&appearance.skin.pixels) {
                            Ok(head) => ui.set_player_head(images::to_slint(&head)),
                            Err(error) => tracing::warn!(error = %format!("{error:#}"), "新皮肤头像生成失败"),
                        }
                        if self.crowd_enabled() {
                            if let Some(uid) = self.api.as_ref().and_then(|a| a.uid().ok()) {
                                let skin = Skin { pixels: appearance.skin.pixels.clone(), slim: appearance.skin.slim };
                                self.crowd_skins.retain(|(id, _)| id != &uid);
                                self.crowd_skins.push((uid, skin));
                            }
                        } else if self.player_enabled() {
                            self.player_appearance = Some(appearance);
                        }
                        ui.window().request_redraw();
                    }
                    Err(error) => tracing::warn!(error = %format!("{error:#}"), "新皮肤加载失败"),
                },
                Event::CrowdSkin(epoch, id, skin)
                    if epoch == self.epoch && self.crowd_enabled() =>
                {
                    if self.online_crowd.record_skin(&id) && let Some(skin) = skin
                    {
                        self.crowd_skins.push((id, skin));
                        ui.window().request_redraw();
                    }
                }
                Event::OnlineSkinsFinished(epoch) if epoch == self.epoch => self.crowd_job = None,
                Event::Page(epoch, seq, result) if epoch == self.epoch && seq == self.page_seq => {
                    self.page_job = None;
                    match result {
                        Ok(page) => {
                            self.hosts.page(page);
                            tracing::info!(
                                page = self.hosts.next_page - 1,
                                ended = self.hosts.ended,
                                "Host page merged"
                            );
                        }
                        Err(error) => {
                            tracing::error!(error=?error,"Host page failed");
                            self.page_failed = true;
                        }
                    }
                    self.page_finished(&ui);
                }
                Event::DirectoryPage(epoch, seq, result) if epoch == self.epoch && seq == self.directory_seq => {
                    self.directory_job = None;
                    match result {
                        Ok((rows, next_before)) => {
                            self.directory.page(rows, next_before);
                            self.dm_hosts.retain(|(host, _)| !self.directory.locked(host.id));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "DM房间目录加载失败");
                            self.directory_failed = true;
                        }
                    }
                    self.page_finished(&ui);
                }
                Event::Online(epoch, result)
                    if epoch == self.epoch && self.crowd_enabled() =>
                {
                    self.poll_job = None;
                    self.next_online_poll = Some(Instant::now() + ONLINE_POLL_INTERVAL);
                    match result {
                        Ok(ids) => self.refresh_online_crowd(ids),
                        Err(error) => tracing::warn!(?error, "Online player poll failed"),
                    }
                }
                Event::DmHosts(epoch, seq, result) if epoch == self.epoch && seq == self.mine_seq => {
                    let changed_availability = self.dm_list_failed != result.is_err();
                    self.dm_list_failed = result.is_err();
                    match result {
                        Ok(mut hosts) => {
                            hosts.retain(|(host, _)| !self.directory.locked(host.id));
                            if let Some(api) = self.api.clone() {
                                let creators: Vec<_> = hosts.iter().map(|(host, _)| host.creator_id).collect();
                                let tx = self.tx.clone();
                                self.runtime.spawn(async move {
                                    let result = api.player_ids(creators).await;
                                    let _ = tx.send(Event::DmPlayers(epoch, seq, result));
                                });
                            }
                            for (host, pack) in &mut hosts {
                                if pack.is_none() {
                                    *pack = self.dm_hosts.iter()
                                        .find(|(old, _)| old.modpack_id == host.modpack_id)
                                        .and_then(|(_, cached)| cached.clone());
                                }
                            }
                            if changed_availability {
                                tracing::info!("DM房间列表已恢复");
                            }
                            let changed = self.dm_hosts.iter().map(|(host, pack)| (host, pack.as_ref().map(|pack| (&pack.name, &pack.icon))))
                                .ne(hosts.iter().map(|(host, pack)| (host, pack.as_ref().map(|pack| (&pack.name, &pack.icon)))));
                            if changed {
                                self.dm_hosts = hosts;
                                dirty = true;
                            }
                        }
                        Err(error) if changed_availability => tracing::warn!(%error, "DM房间列表加载失败"),
                        Err(error) => tracing::debug!(%error, "DM房间列表仍不可用"),
                    }
                }
                Event::Mine { epoch, seq, result } if epoch == self.epoch && seq == self.mine_seq => {
                    self.mine_job = None;
                    ui.set_host_notice(if result.is_ok() { "".into() } else { "旧房间暂时不可用".into() });
                    match result {
                        Ok(mine) => {
                            if self.hosts.replace_mine(mine) {
                                tracing::info!(hosts = self.hosts.mine.len(), "My rooms changed on the server");
                                dirty = true;
                            }
                        }
                        Err(error) => tracing::warn!(error = ?error, "刷新我的房间失败"),
                    }
                }
                Event::Art(epoch, key, art)
                    if epoch == self.epoch && self.jobs.remove(&key).is_some() =>
                {
                    self.people.put(
                        key,
                        People {
                            owner: art
                                .owner
                                .as_ref()
                                .map(images::to_slint)
                                .unwrap_or_else(|| self.fallback.clone()),
                            heads: ModelRc::new(VecModel::from(
                                art.heads.iter().map(images::to_slint).collect::<Vec<_>>(),
                            )),
                        },
                    );
                    dirty = true;
                }
                Event::Icon(epoch, key, icon)
                    if epoch == self.epoch && self.jobs.remove(&key).is_some() =>
                {
                    self.icons.put(key, icon.as_ref().map(images::to_slint));
                    dirty = true;
                }
                _ => {}
            }
        }
        // A list or tile change that arrives while the window is in the background is kept
        // until it is active again, instead of being dropped.
        self.refresh_pending |= dirty;
        if self.paused.load(Ordering::Relaxed) {
            return;
        }
        // Leave due polls pending while inactive so the first focused tick can send them.
        self.poll_online_players();
        let scale = ui.window().scale_factor();
        if scale != self.last_scale {
            self.last_scale = scale;
            self.refresh_pending = true;
        }
        if std::mem::take(&mut self.refresh_pending) {
            self.refresh();
        }
        let mut animated = false;
        for (tab, i) in self.interactions.iter_mut().enumerate() {
            animated |= i.press_spring.step(dt);
            if i.press_spring.value == 0.0 && i.press_spring.target == 0.0 {
                i.pressed = -1;
            }
            let scale = 1.0 - 0.04 * i.press_spring.value;
            if tab == 0 {
                ui.set_host_pressed(i.pressed);
                ui.set_host_scale(scale);
            } else {
                ui.set_modpack_pressed(i.pressed);
                ui.set_modpack_scale(scale);
            }
        }
        if animated {
            ui.window().request_redraw();
        }
    }
    /// Answers a launcher MCP tool's request for UI-thread state.
    fn answer_mcp(&mut self, ui: &AppWindow, request: crate::mcp::bridge::Request) {
        use crate::mcp::bridge::{Account, InstallKit, Request, RoomKit};
        match request {
            Request::HostsChanged => self.fetch_mine(true),
            Request::Account(reply) => {
                let account = self.api.clone().map(|api| Account { api, name: ui.get_player_name().to_string() });
                let _ = reply.send(account);
            }
            Request::Room(reply) => {
                let kit = self.api.clone().and_then(|api| {
                    let packs = self.pack_ui.borrow();
                    let deps = packs.room_deps(&self.config.server)?;
                    Some(RoomKit { api, tasks: packs.tasks(), deps: Box::new(deps), window: game_window(ui) })
                });
                let _ = reply.send(kit);
            }
            Request::Install(reply) => {
                let kit = self.api.clone().and_then(|api| {
                    let deps = self.pack_ui.borrow().install_deps()?;
                    Some(InstallKit { api, deps: Box::new(deps) })
                });
                let _ = reply.send(kit);
            }
        }
    }
}
/// A game in the 游戏 menu.
fn game_row(s: &crate::play::SessionView) -> GameRow {
    let (state, detail) = if s.restarting {
        (3, "正在重新启动".to_owned())
    } else if s.preparing {
        (0, "启动中".to_owned())
    } else if s.running {
        (1, s.dm_detail.clone().unwrap_or_else(|| format!("运行中 · {}启动", crate::human_time::relative_now(s.started_at))))
    } else {
        (2, s.exit_message.clone().unwrap_or_else(|| "已结束".into()))
    };
    GameRow { id: s.id.as_str().into(), title: s.title.as_str().into(), state, detail: detail.into(), can_restart: s.can_restart }
}
/// The launcher window's size for a game started by the AI assistant. A minimized window reports
/// almost nothing, so the default 1280x720 window size is used then.
fn game_window(ui: &AppWindow) -> (u32, u32) {
    let size = ui.window().size();
    if size.width >= 320 && size.height >= 240 {
        return (size.width, size.height);
    }
    let scale = ui.window().scale_factor().max(1.0);
    ((1280.0 * scale) as u32, (720.0 * scale) as u32)
}
/// Updates `model` to `rows`, touching only rows that changed so unchanged tiles keep their textures.
fn sync_rows<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    let len = rows.len();
    for (i, row) in rows.into_iter().enumerate() {
        if i >= model.row_count() {
            model.push(row);
        } else if model.row_data(i).as_ref() != Some(&row) {
            model.set_row_data(i, row);
        }
    }
    while model.row_count() > len {
        model.remove(model.row_count() - 1);
    }
}
impl Drop for App {
    fn drop(&mut self) {
        for job in self.jobs.values() {
            job.abort();
        }
        for j in [
            &self.page_job,
            &self.directory_job,
            &self.poll_job,
            &self.appearance_job,
            &self.crowd_job,
        ]
        .into_iter()
        .flatten()
        {
            j.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_from_pack_detail_selects_packs_without_borrowing_app() {
        use slint::platform::{self, WindowAdapter, software_renderer::{MinimalSoftwareWindow, RepaintBufferType}};

        struct Headless;
        impl platform::Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
            }
        }
        platform::set_platform(Box::new(Headless)).unwrap();
        let ui = AppWindow::new().unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let _shell = crate::shell::Shell::new(&ui, false, runtime.handle().clone());
        let (tx, rx) = mpsc::channel();
        App::wire_tabs(&ui, tx);

        // PackDeleted navigates back while the app is still processing plaza replies.
        ui.invoke_navigate("plaza-detail".into());
        assert_eq!(ui.get_pack_screen(), 4);
        ui.invoke_navigate("back".into());
        assert_eq!(ui.get_pack_screen(), 0);
        assert_eq!(ui.get_selected(), 1);
        assert!(matches!(rx.try_recv(), Ok(Event::TabSelected)));

        // A pending refresh must not overwrite a newer selection.
        ui.invoke_navigate("packs".into());
        ui.invoke_select_tab(0);
        assert!(matches!(rx.try_recv(), Ok(Event::TabSelected)));
        assert!(matches!(rx.try_recv(), Ok(Event::TabSelected)));
        assert_eq!(ui.get_selected(), 0);
    }

    #[test]
    fn directory_pages_deduplicate_memberships_and_keep_locked_rows_separate() {
        let row = |id, role| -> DmHost {
            let host = serde_json::from_value(serde_json::json!({
                "id": uuid::Uuid::from_u128(id), "creatorId": uuid::Uuid::nil(),
                "name": "world", "state": "Offline", "role": role, "isPublic": true,
                "modpackId": uuid::Uuid::nil(), "packVer": "1"
            })).unwrap();
            (host, None)
        };
        let mut directory = Directory::default();
        let mine = vec![row(4, "OWNER"), row(3, "MEMBER")];
        let before = uuid::Uuid::from_u128(3);
        let first = mine.iter().cloned().map(|row| (row.0.id, DirectoryItem::Accessible(row))).collect();
        directory.page(first, Some(before));
        assert_eq!(directory.before, Some(before));
        assert!(!directory.ended);
        assert_eq!(directory.discovered(&mine).count(), 0);

        let locked = uuid::Uuid::from_u128(1);
        let guest = row(2, "GUEST");
        directory.page(BTreeMap::from([
            (guest.0.id, DirectoryItem::Accessible(guest)),
            (locked, DirectoryItem::Locked("私人房间".into())),
        ]), None);
        assert!(directory.ended);
        assert!(directory.locked(locked));
        let rows: Vec<_> = directory.discovered(&mine).collect();
        assert!(matches!(rows.as_slice(), [DirectoryItem::Accessible((host, _)), DirectoryItem::Locked(name)]
            if host.id.as_u128() == 2 && name == "私人房间"));
        assert_eq!(directory.discovered(&[row(2, "MEMBER")]).count(), 3);
    }

    fn room(id: &str, url: Option<&str>, heads: &[&str]) -> ArtSource {
        ArtSource {
            id: id.into(),
            url: url.map(str::to_owned),
            owner: None,
            heads: heads.iter().map(|h| (*h).to_owned()).collect(),
        }
    }

    fn lookup(
        icons: &mut IconCache,
        people: &mut PeopleCache,
        source: &ArtSource,
        wanted: &mut HashSet<String>,
    ) -> (ArtLookup, Vec<String>) {
        let mut pending = vec![];
        let art = lookup_art(icons, people, source, 216, &slint::Image::default(), wanted, &mut pending);
        (art, pending.into_iter().map(|(key, _)| key).collect())
    }

    #[test]
    fn icon_is_shared_and_survives_online_player_changes() {
        let mut icons = IconCache::new(NonZeroUsize::new(ART_CACHE_MIN).unwrap());
        let mut people = PeopleCache::new(NonZeroUsize::new(ART_CACHE_MIN).unwrap());
        let mut wanted = HashSet::new();
        let (art, pending) = lookup(&mut icons, &mut people, &room("a", Some("u"), &["p1"]), &mut wanted);
        assert!(art.icon.is_none() && art.people.is_none());
        assert_eq!(pending, ["i|216|u", "p|a|216||p1"]);
        icons.put("i|216|u".into(), Some(slint::Image::default()));
        // Another player joins: the heads reload, the icon stays.
        let (art, pending) = lookup(&mut icons, &mut people, &room("a", Some("u"), &["p1", "p2"]), &mut wanted);
        assert!(matches!(art.icon, Some(Some(_))));
        assert_eq!(pending, ["p|a|216||p1,p2"]);
        // A room without icon and players needs no job.
        let (art, pending) = lookup(&mut icons, &mut people, &room("b", None, &[]), &mut wanted);
        assert!(matches!(art.icon, Some(None)) && art.people.is_some() && pending.is_empty());
    }

    #[test]
    fn capacity_keeps_every_wanted_icon() {
        let mut icons = IconCache::new(NonZeroUsize::new(ART_CACHE_MIN).unwrap());
        let mut people = PeopleCache::new(NonZeroUsize::new(ART_CACHE_MIN).unwrap());
        let mut wanted = HashSet::new();
        let rooms: Vec<_> = (0..100).map(|i| room(&format!("r{i}"), Some(&format!("u{i}")), &[])).collect();
        for source in &rooms {
            lookup(&mut icons, &mut people, source, &mut wanted);
        }
        grow(&mut icons, wanted.len());
        assert_eq!(icons.cap().get(), 200);
        for i in 0..100 {
            icons.put(format!("i|216|u{i}"), None);
        }
        let mut wanted = HashSet::new();
        for source in &rooms {
            let (art, pending) = lookup(&mut icons, &mut people, source, &mut wanted);
            assert!(art.icon.is_some() && pending.is_empty());
        }
        grow(&mut icons, 10);
        assert_eq!(icons.cap().get(), 200, "the capacity never shrinks");
    }

    #[test]
    fn online_crowd_tracks_all_distinct_players_and_discards_offline_skins() {
        let mut crowd = OnlineCrowd::default();
        let ids: Vec<String> = (0..75).map(|id| format!("player-{id:02}")).collect();
        let reported = ids.iter().rev().cloned().chain(["player-00".into()]);
        assert!(crowd.update(reported.collect()));
        assert_eq!(crowd.take_roster(), Some(ids));
        assert_eq!(crowd.unchecked_ids().len(), 75);
        assert!(crowd.record_skin("player-00"));
        assert!(crowd.record_skin("player-01"));
        assert!(crowd.update(vec!["player-01".into(), "player-75".into()]));
        assert_eq!(crowd.take_roster(), Some(vec!["player-01".into(), "player-75".into()]));
        assert_eq!(crowd.unchecked_ids(), ["player-75"]);
        assert!(!crowd.record_skin("player-00"));
        assert!(!crowd.update(vec!["player-75".into(), "player-01".into()]));
        assert_eq!(crowd.take_roster(), None);
        assert!(crowd.update(Vec::new()));
        assert_eq!(crowd.take_roster(), Some(Vec::new()));
    }

    #[test]
    fn name_placeholder_keeps_compose_hue_and_initial() {
        // This name exercises a negative Java hash and a UTF-16 surrogate pair.
        let initial = name_placeholder("【a】冒险🐱");
        assert_eq!(initial.text, "A");
        assert_eq!(
            initial.background,
            Color::from_hsva(43.0, INITIAL_SATURATION, INITIAL_VALUE, 1.0),
        );

        assert_eq!(name_placeholder("【冒险】整合包").text, "冒");
        assert_eq!(name_placeholder("【2】").text, "2");
        assert_eq!(name_placeholder("🐱").text, "?");
    }

    #[test]
    fn host_placeholder_uses_pack_name_or_falls_back_to_room_name() {
        let room = "【周末】房间";
        let pack = "【冒险】整合包";
        assert_eq!(host_placeholder(room, pack), name_placeholder(pack));
        assert_eq!(host_placeholder(room, "  "), name_placeholder(room));
    }
}

#[cfg(test)]
#[test]
fn pending_enter_follows_only_its_install_account_and_dialog() {
    for mode in ["success", "account", "dismiss", "cancel", "other", "failure"] {
        let tasks = crate::tasks::Manager::default();
        let key = crate::pack_install::task_key("id", "v");
        let ctx = tasks.begin("install".into(), key.clone()).unwrap();
        let id = tasks.active(&key).unwrap();
        let mut pending = PendingRoomEnter {
            run_id: None,
            prompt_id: 5,
            account_session_epoch: 42,
            host_id: "h".into(),
            modpack_id: "id".into(),
            version: if mode == "other" { "other" } else { "v" }.into(),
            allow_duplicate: true,
        };
        assert_eq!(pending.ready(42, 5, None, &tasks), None);
        if mode == "cancel" {
            tasks.cancel(&id);
        }
        ctx.complete(if mode == "failure" {
            Err(anyhow::anyhow!("failed"))
        } else {
            Ok(())
        });
        assert_eq!(
            pending.ready(
                if mode == "account" { 43 } else { 42 },
                if mode == "dismiss" { 6 } else { 5 },
                Some(&(5, id)),
                &tasks
            ),
            Some(mode == "success")
        );
    }
}

//! Shared shell state and layout bridge, independent of room/login jobs in app.rs.
use crate::{
    AppWindow,
    navigation::{Navigation, Screen},
};
use slint::{ComponentHandle, Model};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};

pub struct Shell {
    ui: slint::Weak<AppWindow>,
    navigation: Navigation,
    menu_started: bool,
    toast_since: Rc<Cell<Option<Instant>>>,
    _gallery: Rc<RefCell<crate::gallery::Gallery>>,
    wardrobe: Rc<RefCell<crate::wardrobe::Wardrobe>>,
}
impl Shell {
    pub fn new(
        ui: &AppWindow,
        gallery: bool,
        runtime: tokio::runtime::Handle,
    ) -> Rc<RefCell<Self>> {
        let mut navigation = Navigation::default();
        if gallery {
            navigation.push(Screen::Gallery);
        }
        ui.set_gallery_enabled(gallery);
        let state = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            navigation,
            menu_started: !gallery,
            toast_since: Rc::new(Cell::new(None)),
            _gallery: crate::gallery::Gallery::wire(ui, runtime.clone()),
            wardrobe: crate::wardrobe::Wardrobe::wire(ui, runtime),
        }));
        state.borrow().sync(ui);
        let weak = Rc::downgrade(&state);
        ui.on_navigate(move |action| {
            if let Some(state) = weak.upgrade() {
                let mut s = state.borrow_mut();
                let Some(ui) = s.ui.upgrade() else {
                    return;
                };
                if ui.get_login_visible() {
                    let account = ui.global::<crate::Account>();
                    if action == "back" && (account.get_modal() || account.get_page() != 0) {
                        account.invoke_action(if account.get_modal() { "dismiss" } else { "back-nav" }.into(), "".into());
                    } else if action == "back" {
                        ui.set_login_register(false);
                        ui.set_login_history(false);
                        ui.set_action_error("".into());
                    }
                    return;
                }
                if ui.get_modal_open() {
                    if action == "back" {
                        if ui.get_local_play() { ui.invoke_pack_action("play.cancel".into(), "".into()); }
                        else if ui.get_install_missing() { ui.invoke_pack_action("installer.dismissMissing".into(), "".into()); }
                        else if ui.get_picked_candidates().row_count() > 0 { ui.invoke_pack_action("installer.dismissCandidates".into(), "".into()); }
                        else if !ui.get_action_error().is_empty() { ui.set_action_error("".into()); ui.invoke_pack_action("installer.dismissError".into(), "".into()); }
                        else if ui.global::<crate::Rooms>().get_modal() { ui.global::<crate::Rooms>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::RoomPages>().get_modal() { ui.global::<crate::RoomPages>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::SaveImport>().get_modal() { ui.global::<crate::SaveImport>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::Content>().get_modal() { ui.global::<crate::Content>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::PlazaEdit>().get_modal() { ui.global::<crate::PlazaEdit>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::Account>().get_modal() { ui.global::<crate::Account>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::Inbox>().get_modal() { ui.global::<crate::Inbox>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::Settings>().get_modal() { ui.global::<crate::Settings>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::Worlds>().get_modal() { ui.global::<crate::Worlds>().invoke_action("dismiss".into(), "".into()); }
                        else if ui.global::<crate::Closet>().get_modal() { ui.global::<crate::Closet>().invoke_action("dismiss".into(), "".into()); }
                        else { ui.set_pack_menu(false); ui.set_discard_options(false); ui.set_duplicate_host("".into()); ui.set_java_missing(false); ui.set_confirm_exit(false); ui.set_gallery_dialog(false); }
                    }
                    return;
                }
                match action.as_str() {
                    "install" => { s.navigation.push(Screen::LocalModpackInstall); ui.invoke_pack_action("installer.open".into(), "".into()); }
                    "options" => s.navigation.push(Screen::ModpackLocalAdvanceOption),
                    "plaza" if s.navigation.current() == Screen::Menu => {
                        s.navigation.push(Screen::ModpackPlaza);
                        ui.invoke_plaza_action("open".into(), "".into());
                    }
                    "plaza-detail" if matches!(s.navigation.current(), Screen::Menu | Screen::ModpackPlaza | Screen::RoomDetail) => s.navigation.push(Screen::ModpackDetail),
                    "room-detail" if matches!(s.navigation.current(), Screen::Menu | Screen::HostList) => s.navigation.push(Screen::RoomDetail),
                    "room-form" if matches!(s.navigation.current(), Screen::Menu | Screen::RoomDetail | Screen::ModpackVersionDetail) => s.navigation.push(Screen::RoomForm),
                    "room-backend" if s.navigation.current() == Screen::RoomDetail => s.navigation.push(Screen::RoomBackend),
                    "room-world" if s.navigation.current() == Screen::RoomDetail => s.navigation.push(Screen::RoomWorld),
                    "room-rollback" if s.navigation.current() == Screen::RoomWorld => s.navigation.push(Screen::RoomRollback),
                    "room-mods" if s.navigation.current() == Screen::RoomDetail => s.navigation.push(Screen::RoomMods),
                    "room-save-import" if s.navigation.current() == Screen::RoomWorld => s.navigation.push(Screen::RoomSaveImport),
                    "plaza-version" if s.navigation.current() == Screen::ModpackDetail => s.navigation.push(Screen::ModpackVersionDetail),
                    "plaza-uploaders" if s.navigation.current() == Screen::ModpackDetail => s.navigation.push(Screen::ModpackUploaders),
                    "content-mods" if matches!(s.navigation.current(), Screen::Menu | Screen::RoomMods) => s.navigation.push(Screen::ContentMods),
                    "content-mod" if s.navigation.current() == Screen::ContentMods => s.navigation.push(Screen::ContentModDetail),
                    "content-resources" if s.navigation.current() == Screen::Menu => s.navigation.push(Screen::ContentResources),
                    "content-resource" if s.navigation.current() == Screen::ContentResources => s.navigation.push(Screen::ContentResourceDetail),
                    "base-worlds" if s.navigation.current() == Screen::ModpackPlaza => s.navigation.push(Screen::BaseWorlds),
                    "base-world-create" if s.navigation.current() == Screen::BaseWorlds => s.navigation.push(Screen::BaseWorldCreate),
                    "version-base-world" if s.navigation.current() == Screen::ModpackVersionDetail => s.navigation.push(Screen::VersionBaseWorld),
                    "skin-preview" if s.navigation.current() == Screen::Wardrobe => s.navigation.push(Screen::SkinPreview),
                    // A dependency's details go back to the mod they were opened from.
                    "back" if s.navigation.current() == Screen::ContentModDetail && ui.global::<crate::Content>().get_detail_depth() > 1 => {
                        ui.global::<crate::Content>().invoke_action("detail-back".into(), "".into());
                        return;
                    }
                    "packs" => { s.navigation.home(); ui.invoke_select_tab(1); }
                    "back" | "home" if ui.get_pack_screen() == 2 && ui.get_options_dirty() => { ui.set_discard_options(true); return; }
                    "back" if ui.get_pack_screen() == 1 && ui.get_install_editor() => {ui.invoke_pack_action("installer.back".into(), "".into()); return;}
                    "back" if ui.get_activity_panel() != 0 => ui.set_activity_panel(0),
                    "back" if s.navigation.current() == Screen::PlayerInfo => {
                        ui.global::<crate::Account>().invoke_action("info-close".into(), "".into());
                        s.navigation.back();
                    }
                    "back" => {
                        if ui.get_pack_screen() == 1 { ui.invoke_pack_action("installer.close".into(), "".into()); }
                        if ui.get_pack_screen() == 2 { ui.invoke_pack_action("options.close".into(), "".into()); }
                        let was_pack = ui.get_pack_screen() != 0;
                        s.navigation.back();
                        if was_pack && s.navigation.current() == Screen::Menu {ui.invoke_select_tab(1);}
                    },
                    "home" => {
                        if ui.get_pack_screen() == 1 { ui.invoke_pack_action("installer.close".into(), "".into()); }
                        if ui.get_pack_screen() == 2 { ui.invoke_pack_action("options.close".into(), "".into()); }
                        s.navigation.home();
                        ui.set_activity_panel(0);
                    }
                    "host-list" if s.navigation.current() == Screen::Menu => s.navigation.push(Screen::HostList),
                    "player-info" => {
                        s.navigation.push(Screen::PlayerInfo);
                        ui.global::<crate::Account>().invoke_action("info-open".into(), "".into());
                    }
                    "mail" => {
                        s.navigation.push(Screen::Mail);
                        ui.global::<crate::Inbox>().invoke_action("open-page".into(), "".into());
                    }
                    "settings" => {
                        s.navigation.push(Screen::Settings);
                        ui.global::<crate::Settings>().invoke_action("open-page".into(), "".into());
                    }
                    "gallery" if ui.get_gallery_enabled() => s.navigation.push(Screen::Gallery),
                    "wardrobe" => {
                        s.navigation.push(Screen::Wardrobe);
                        s.wardrobe.borrow_mut().open(&ui);
                    }
                    "console" => { ui.set_activity_panel(1); ui.invoke_pack_action("console.subscribe".into(), "".into()); }
                    "tasks" => { ui.set_activity_panel(2); ui.invoke_pack_action("tasks.subscribe".into(), "".into()); }
                    _ => {
                        ui.invoke_stub(action);
                    }
                }
                s.sync(&ui);
                if s.navigation.current() == Screen::Menu && !s.menu_started {
                    s.menu_started = true;
                    ui.invoke_retry();
                }
            }
        });
        let toast_since = state.borrow().toast_since.clone();
        let weak_ui = ui.as_weak();
        ui.on_notify(move |message| {
            if let Some(ui) = weak_ui.upgrade() {
                ui.set_toast_message(message);
            }
            toast_since.set(Some(Instant::now()));
        });
        state
    }
    fn sync(&self, ui: &AppWindow) {
        ui.set_gallery(self.navigation.current() == Screen::Gallery);
        ui.set_host_list_visible(self.navigation.current() == Screen::HostList);
        ui.set_wardrobe_visible(self.navigation.current() == Screen::Wardrobe);
        ui.set_pack_screen(match self.navigation.current() {
            Screen::LocalModpackInstall => 1,
            Screen::ModpackLocalAdvanceOption => 2,
            Screen::ModpackPlaza => 3,
            Screen::ModpackDetail => 4,
            Screen::ModpackVersionDetail => 5,
            Screen::ModpackUploaders => 6,
            _ => 0,
        });
        ui.global::<crate::Rooms>().set_screen(match self.navigation.current() {
            Screen::RoomDetail => 1,
            Screen::RoomForm => 2,
            _ => 0,
        });
        ui.global::<crate::RoomPages>().set_screen(match self.navigation.current() {
            Screen::RoomBackend => 1,
            Screen::RoomWorld => 2,
            Screen::RoomRollback => 3,
            Screen::RoomMods => 4,
            Screen::RoomSaveImport => 5,
            _ => 0,
        });
        ui.global::<crate::Account>().set_screen((self.navigation.current() == Screen::PlayerInfo) as i32);
        ui.global::<crate::Inbox>().set_screen((self.navigation.current() == Screen::Mail) as i32);
        ui.global::<crate::Settings>().set_screen((self.navigation.current() == Screen::Settings) as i32);
        ui.global::<crate::Content>().set_screen(match self.navigation.current() {
            Screen::ContentMods => 1,
            Screen::ContentModDetail => 2,
            Screen::ContentResources => 3,
            Screen::ContentResourceDetail => 4,
            _ => 0,
        });
        ui.global::<crate::Worlds>().set_screen(match self.navigation.current() {
            Screen::BaseWorlds => 1,
            Screen::BaseWorldCreate => 2,
            Screen::VersionBaseWorld => 3,
            _ => 0,
        });
        ui.global::<crate::Closet>().set_screen((self.navigation.current() == Screen::SkinPreview) as i32);
        ui.set_can_back(self.navigation.can_back());
    }
    pub fn scene_frozen(&self, ui: &AppWindow) -> bool {
        ui.get_login_visible() || self.navigation.scene_frozen(ui.get_game_running()) || ui.get_activity_panel() != 0
    }
    pub fn tick(&mut self) {
        self._gallery.borrow_mut().tick();
        self.wardrobe.borrow_mut().tick();
        if self
            .toast_since
            .get()
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(5))
        {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_toast_message("".into());
            }
            self.toast_since.set(None);
        }
    }
}

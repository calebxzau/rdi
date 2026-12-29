//! The pack author's tools on screen (rules in src/plaza/author.rs): 修改信息 and 删除整合包 on the
//! pack page, and the 版本上传权限 page.
use super::{
    Plaza, steve,
    author::{self, InfoDraft, UploaderMode, Uploaders},
};
use crate::{AppWindow, PlazaChoice, PlazaEdit, PlazaUploader, upload::draft::CATEGORIES};
use anyhow::Result;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::collections::HashSet;

/// Replies to the author's requests; `super::Reply::Author` tags them with `detail_epoch`, and
/// the uploader page's own with the visit (`Tools::page`). A deletion is always answered, so its
/// lock is released even after another pack was opened.
pub(super) enum Reply {
    InfoSaved(InfoDraft, Result<()>),
    PackDeleted(String, Result<()>),
    Policy(u64, Result<author::Policy>),
    Resolved(u64, Result<author::Account>),
    PolicySaved(u64, Result<()>),
}

#[derive(Default)]
pub(super) struct Tools {
    /// The shown pack's author or davickk.
    pub(super) author: bool,
    /// 修改信息's picked categories; its text fields live in `PlazaEdit`.
    categories: Vec<String>,
    deleting: bool,
    /// 版本上传权限 while its page is open; `page` counts the visits.
    uploaders: Option<Uploaders>,
    page: u64,
    saving: bool,
    /// Uploader heads already asked for.
    heads: HashSet<String>,
}

impl Plaza {
    /// The author's buttons follow the shown pack.
    pub(super) fn show_tools(&mut self, ui: &AppWindow, author: bool) {
        self.tools.author = author;
        ui.global::<PlazaEdit>().set_author(author);
    }

    pub(super) fn reset_tools(&mut self, ui: &AppWindow) {
        self.tools = Tools { page: self.tools.page + 1, ..Default::default() };
        let g = ui.global::<PlazaEdit>();
        g.set_author(false);
        g.set_uploaders(Default::default());
    }

    /// 修改信息 with the pack as it is (`beginEdit`).
    pub(super) fn open_info(&mut self, ui: &AppWindow) {
        let Some(detail) = self.detail.as_ref() else { return };
        let draft = InfoDraft::of(detail);
        let g = ui.global::<PlazaEdit>();
        g.set_info_name(draft.name.into());
        g.set_info_icon(draft.icon_url.into());
        g.set_info_source(draft.source_url.into());
        g.set_info_intro(draft.info.into());
        self.tools.categories = draft.categories;
        self.render_categories(ui);
        g.set_dialog_error("".into());
        g.set_busy(false);
        g.set_dialog(4);
    }

    fn render_categories(&self, ui: &AppWindow) {
        let rows: Vec<PlazaChoice> = CATEGORIES
            .iter()
            .map(|(key, label)| PlazaChoice {
                key: (*key).into(),
                label: (*label).into(),
                checked: self.tools.categories.iter().any(|c| c == key),
            })
            .collect();
        let g = ui.global::<PlazaEdit>();
        let model = g.get_info_categories();
        if model.row_count() == rows.len() {
            for (index, row) in rows.into_iter().enumerate() {
                if model.row_data(index).as_ref() != Some(&row) {
                    model.set_row_data(index, row);
                }
            }
        } else {
            g.set_info_categories(VecModel::from_slice(&rows));
        }
    }

    pub(super) fn toggle_category(&mut self, ui: &AppWindow, key: &str) {
        let mut draft = InfoDraft { categories: std::mem::take(&mut self.tools.categories), ..Default::default() };
        draft.toggle(key);
        self.tools.categories = draft.categories;
        self.render_categories(ui);
    }

    /// 保存: the checks, the icon's type, then `PUT /modpack/{id}/options` (`saveEdit`).
    pub(super) fn save_info(&mut self, ui: &AppWindow) {
        let g = ui.global::<PlazaEdit>();
        let draft = InfoDraft {
            name: g.get_info_name().into(),
            icon_url: g.get_info_icon().into(),
            source_url: g.get_info_source().into(),
            info: g.get_info_intro().into(),
            categories: self.tools.categories.clone(),
        };
        if let Err(message) = draft.check() {
            g.set_dialog_error(format!("更新失败：{message}").into());
            return;
        }
        let Some(api) = self.api.clone() else { return };
        g.set_busy(true);
        g.set_dialog_error("".into());
        let path = format!("/modpack/{}/options", self.detail_id);
        let (epoch, tx) = (self.detail_epoch, self.tx.clone());
        self.runtime.spawn(async move {
            let result = async {
                crate::upload::draft::icon_is_image(&api.public_http(), &draft.icon_url).await?;
                api.server().put::<Value>(&path, Some(&draft.body())).await?;
                Ok(())
            }
            .await;
            let _ = tx.send(super::Reply::Author(epoch, Reply::InfoSaved(draft, result)));
        });
    }

    /// `DELETE /modpack/{id}` after the confirmation.
    pub(super) fn delete_pack(&mut self) {
        let Some(api) = self.api.clone().filter(|_| !self.tools.deleting) else { return };
        self.tools.deleting = true;
        let id = self.detail_id.clone();
        let (epoch, tx) = (self.detail_epoch, self.tx.clone());
        self.runtime.spawn(async move {
            let result = api.server().delete::<Value>(&format!("/modpack/{id}"), None).await.map(|_| ());
            let _ = tx.send(super::Reply::Author(epoch, Reply::PackDeleted(id, result)));
        });
    }

    /// 谁能上传版本 opens its page and loads the list.
    pub(super) fn open_uploaders(&mut self, ui: &AppWindow) {
        self.tools.page += 1;
        self.tools.uploaders = None;
        self.tools.saving = false;
        let g = ui.global::<PlazaEdit>();
        g.set_uploaders(Default::default());
        g.set_uploaders_note("".into());
        ui.invoke_navigate("plaza-uploaders".into());
        self.load_uploaders(ui);
    }

    pub(super) fn load_uploaders(&mut self, ui: &AppWindow) {
        let Some(api) = self.api.clone() else { return };
        let g = ui.global::<PlazaEdit>();
        g.set_uploaders_loading(true);
        g.set_uploaders_error("".into());
        g.set_uploaders_dirty(false);
        let path = format!("/modpack/{}/uploaders", self.detail_id);
        let (epoch, page, tx) = (self.detail_epoch, self.tools.page, self.tx.clone());
        self.runtime.spawn(async move {
            let result = api.get(&path).await;
            let _ = tx.send(super::Reply::Author(epoch, Reply::Policy(page, result)));
        });
    }

    /// The page's choice, list and save button; heads not yet known are asked for.
    pub(super) fn render_uploaders(&mut self, ui: &AppWindow) {
        let Some(list) = self.tools.uploaders.as_ref() else { return };
        let rows: Vec<PlazaUploader> = list
            .selected
            .iter()
            .map(|id| {
                let cached = self.players.get(id);
                let name = list.name(id).map(str::to_owned).or_else(|| cached.map(|(name, _)| name.clone()));
                PlazaUploader {
                    id: id.as_str().into(),
                    known: name.is_some(),
                    name: name.unwrap_or_else(|| "未知玩家".into()).into(),
                    head: cached.map(|(_, head)| head.clone()).unwrap_or_else(steve),
                }
            })
            .collect();
        let missing: Vec<String> = list
            .selected
            .iter()
            .filter(|id| !self.players.contains_key(*id) && !self.tools.heads.contains(*id))
            .cloned()
            .collect();
        let g = ui.global::<PlazaEdit>();
        g.set_uploader_mode(list.mode.index());
        g.set_uploaders(VecModel::from_slice(&rows));
        g.set_uploaders_dirty(list.dirty());
        g.set_uploaders_saving(self.tools.saving);
        let Some(api) = self.api.clone() else { return };
        for uid in missing {
            self.tools.heads.insert(uid.clone());
            let (api, tx) = (api.clone(), self.tx.clone());
            self.runtime.spawn(async move {
                let result = crate::rooms_ui::player(&api, &uid).await;
                let _ = tx.send(super::Reply::Uploader(uid, result));
            });
        }
    }

    /// The buttons of the 版本上传权限 page.
    pub(super) fn uploaders_action(&mut self, ui: &AppWindow, action: &str, value: &str) {
        let g = ui.global::<PlazaEdit>();
        match action {
            "uploaders-retry" => self.load_uploaders(ui),
            _ if self.tools.saving => {}
            "uploader-mode" => {
                let Some(list) = self.tools.uploaders.as_mut() else { return };
                let Some(mode) = value.parse().ok().and_then(UploaderMode::from_index) else { return };
                list.mode = mode;
                g.set_uploaders_note("".into());
                self.render_uploaders(ui);
            }
            "uploader-add" if self.tools.uploaders.is_some() => {
                g.set_uploader_query("".into());
                g.set_dialog_error("".into());
                g.set_busy(false);
                g.set_dialog(5);
            }
            "uploader-remove" => {
                let Some(list) = self.tools.uploaders.as_mut() else { return };
                list.remove(value);
                self.render_uploaders(ui);
            }
            "uploaders-save" => {
                let Some(list) = self.tools.uploaders.as_ref().filter(|list| list.dirty()) else { return };
                let body = match list.body() {
                    Ok(body) => body,
                    Err(message) => {
                        g.set_uploaders_note(message.into());
                        return;
                    }
                };
                let Some(api) = self.api.clone() else { return };
                self.tools.saving = true;
                g.set_uploaders_note("".into());
                self.render_uploaders(ui);
                let path = format!("/modpack/{}/uploaders", self.detail_id);
                let (epoch, page, tx) = (self.detail_epoch, self.tools.page, self.tx.clone());
                self.runtime.spawn(async move {
                    let result = api.server().put::<Value>(&path, Some(&body)).await.map(|_| ());
                    let _ = tx.send(super::Reply::Author(epoch, Reply::PolicySaved(page, result)));
                });
            }
            _ => {}
        }
    }

    /// 添加指定玩家's 添加: the server finds the player by name or QQ (`resolveAndAdd`).
    pub(super) fn resolve_uploader(&mut self, ui: &AppWindow) {
        let g = ui.global::<PlazaEdit>();
        let query = g.get_uploader_query().trim().to_owned();
        if query.is_empty() {
            g.set_dialog_error("玩家名或QQ不能为空".into());
            return;
        }
        let Some(api) = self.api.clone().filter(|_| self.tools.uploaders.is_some()) else { return };
        g.set_busy(true);
        g.set_dialog_error("".into());
        let path = format!("/modpack/{}/uploaders/resolve", self.detail_id);
        let (epoch, page, tx) = (self.detail_epoch, self.tools.page, self.tx.clone());
        self.runtime.spawn(async move {
            let result = api.server().post::<Option<author::Account>>(&path, &json!({"playerNameOrQq": query})).await;
            let result = result.and_then(|account| account.ok_or_else(|| anyhow::anyhow!("找不到该玩家")));
            let _ = tx.send(super::Reply::Author(epoch, Reply::Resolved(page, result)));
        });
    }

    /// `current`: the reply belongs to the pack still shown.
    pub(super) fn author_reply(&mut self, ui: &AppWindow, current: bool, reply: Reply) {
        let g = ui.global::<PlazaEdit>();
        match reply {
            Reply::PackDeleted(id, result) => {
                self.tools.deleting = false;
                match result {
                    Ok(()) => {
                        ui.invoke_notify("已删除整合包".into());
                        if current && self.detail_id == id && ui.get_pack_screen() == 4 {
                            ui.invoke_navigate("back".into());
                        }
                        if self.ids.contains(&id) {
                            self.restart_search(ui);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "删除整合包失败");
                        ui.invoke_notify(format!("删除失败：{error}").into());
                    }
                }
            }
            _ if !current => {}
            Reply::InfoSaved(draft, Ok(())) => {
                self.close_dialog(ui);
                ui.invoke_notify("已更新".into());
                self.update_card(&draft);
                self.refresh();
            }
            Reply::InfoSaved(_, Err(error)) => {
                tracing::warn!(error = %format!("{error:#}"), "修改整合包信息失败");
                g.set_busy(false);
                g.set_dialog_error(format!("更新失败：{error}").into());
            }
            Reply::Policy(page, _) | Reply::Resolved(page, _) | Reply::PolicySaved(page, _) if page != self.tools.page => {}
            Reply::Policy(_, result) => {
                g.set_uploaders_loading(false);
                match result {
                    Ok(policy) => {
                        self.tools.uploaders = Some(Uploaders::new(policy));
                        self.render_uploaders(ui);
                    }
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "加载版本上传权限失败");
                        g.set_uploaders_error(format!("加载版本上传权限失败：{error}").into());
                    }
                }
            }
            Reply::Resolved(_, result) => {
                g.set_busy(false);
                let Some(list) = self.tools.uploaders.as_mut() else { return };
                match result.map_err(|error| error.to_string()).and_then(|account| list.add(account)) {
                    Ok(()) => {
                        self.close_dialog(ui);
                        self.render_uploaders(ui);
                    }
                    Err(message) => g.set_dialog_error(message.into()),
                }
            }
            Reply::PolicySaved(_, result) => {
                self.tools.saving = false;
                match result {
                    Ok(()) => {
                        if let Some(list) = self.tools.uploaders.as_mut() {
                            list.saved();
                        }
                        ui.invoke_notify("已保存版本上传权限".into());
                        if ui.get_pack_screen() == 6 {
                            ui.invoke_navigate("back".into());
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %format!("{error:#}"), "保存版本上传权限失败");
                        g.set_uploaders_note(format!("保存版本上传权限失败：{error}").into());
                    }
                }
                self.render_uploaders(ui);
            }
        }
    }

    /// The plaza card of an edited pack shows its new name, intro, tags and icon.
    fn update_card(&mut self, draft: &InfoDraft) {
        let id = self.detail_id.as_str();
        let Some(index) = (0..self.cards.row_count()).find(|&i| self.cards.row_data(i).is_some_and(|c| c.id == id)) else {
            return;
        };
        let Some(mut card) = self.cards.row_data(index) else { return };
        let body = draft.body();
        let name = body["name"].as_str().unwrap_or_default();
        card.name = name.into();
        card.initial = crate::app::name_placeholder(name);
        card.intro = body["info"].as_str().unwrap_or_default().into();
        let categories = crate::upload::draft::normalize_categories(&draft.categories);
        let tags: Vec<SharedString> = super::category_labels(&categories).into_iter().take(3).map(Into::into).collect();
        card.tags = slint::ModelRc::from(tags.as_slice());
        let icon = body["iconUrl"].as_str().map(str::to_owned);
        card.has_icon = false;
        card.icon = Default::default();
        self.cards.set_row_data(index, card);
        if let Some(url) = icon {
            self.load_icons(vec![(index, url)]);
        }
    }
}

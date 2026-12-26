use super::*;
use crate::{
    modpack_v2::{self, catalog},
    pack_install::Deps,
};
use anyhow::ensure;
use rdi_modpack::{InstallManifest, Revision};
use uuid::Uuid;

pub(crate) fn task_key(revision: Revision) -> String {
    format!("modpack-v2-{}-{}", revision.version_id, revision.rev_id)
}

pub(crate) fn start(api: Client, deps: Deps, manifest: InstallManifest) -> Result<String> {
    modpack_v2::validate_manifest(&manifest)?;
    let title = format!(
        "安装{} · {} · Rev{}",
        manifest.name, manifest.version_name, manifest.revision.rev_id
    );
    let tasks = deps.tasks.clone();
    let runtime = deps.runtime.clone();
    Ok(
        tasks.submit(&runtime, title, task_key(manifest.revision), move |ctx| {
            ctx.progress("校验整合包并下载缺失文件", None);
            let path = deps.runtime.block_on(modpack_v2::install_online(
                &api,
                &deps,
                &manifest,
                None,
                &ctx.cancel,
            ))?;
            ctx.finish(format!("已安装至{}", path.display()));
            Ok(())
        }),
    )
}

pub(super) fn pack_id(id: &str) -> Option<Uuid> {
    Uuid::parse_str(id)
        .ok()
        .filter(|id| id.get_version_num() == 7)
}

pub(super) fn label(version: &catalog::Version) -> String {
    format!("{} · Rev{}", version.name, version.rev_id)
}

#[derive(Default)]
pub(super) struct Browser {
    pub next: Option<Uuid>,
    pub cards: HashMap<Uuid, catalog::Summary>,
    pub versions: Vec<catalog::Version>,
    pub selected: Option<InstallManifest>,
}

impl Browser {
    fn choice(&self, name: &str) -> Option<&catalog::Version> {
        self.versions.iter().find(|v| label(v) == name)
    }
}

pub(super) async fn detail(api: &Client, id: Uuid) -> Result<(String, Vec<catalog::Version>)> {
    let versions = catalog::versions(api, id).await?;
    let first = versions.first().context("整合包暂无可安装的修订")?;
    let revision = Revision {
        modpack_id: id,
        version_id: first.version_id,
        rev_id: first.rev_id,
    };
    let name = modpack_v2::manifest(api, revision, None).await?.name;
    Ok((name, versions))
}

impl Plaza {
    pub(super) fn show_v2_page(&mut self, ui: &AppWindow, page: catalog::Page) {
        self.v2.next = page.next.filter(|cursor| Some(*cursor) != self.v2.next);
        self.next = self.v2.next.map(|_| 0);
        ui.set_plaza_more(self.v2.next.is_some());
        let mut icons = Vec::new();
        for card in page.items {
            let id = card.modpack_id.to_string();
            if pack_id(&id).is_none() || !self.ids.insert(id.clone()) {
                continue;
            }
            if let Some(icon) = card.icon_url.as_ref().filter(|url| !url.is_empty()) {
                icons.push((self.cards.row_count(), icon.clone()));
            }
            let mut tags = vec![SharedString::from("NeoForge")];
            for key in &card.categories {
                if let Some((_, label)) = rdi_modpack::CATEGORIES.iter().find(|(k,_)| *k==key) {
                    tags.push(SharedString::from(*label));
                }
            }
            self.cards.push(PlazaCard {
                id: id.into(),
                name: card.name.as_str().into(),
                intro: card.summary.as_str().into(),
                initial: name_placeholder(&card.name),
                tags: VecModel::from_slice(&tags),
                updated: card
                    .published_at
                    .map(crate::human_time::relative_now)
                    .unwrap_or_default()
                    .into(),
                ..Default::default()
            });
            self.v2.cards.insert(card.modpack_id, card);
        }
        self.load_icons(icons);
    }

    pub(super) fn show_v2_detail(
        &mut self,
        ui: &AppWindow,
        name: String,
        versions: Vec<catalog::Version>,
    ) {
        let summary = pack_id(&self.detail_id)
            .and_then(|id| self.v2.cards.get(&id))
            .map(|s| s.summary.clone())
            .unwrap_or_default();
        self.show_tools(ui, false);
        ui.set_plaza_pack(PlazaPack {
            id: self.detail_id.as_str().into(),
            name: name.into(),
            intro: summary.into(),
            minecraft: "1.21.1".into(),
            code: "mc21n".into(),
            modern: true,
            ..Default::default()
        });
        let rows: Vec<_> = versions
            .iter()
            .map(|version| PlazaVersion {
                name: label(version).into(),
                available: true,
                state: 0,
                status: "可用".into(),
                metadata: format!(
                    "{} · {}",
                    crate::human_time::relative_now(version.published_at),
                    human_file_size(version.size.max(0) as u64)
                )
                .into(),
            })
            .collect();
        ui.set_plaza_versions(VecModel::from_slice(&rows));
        self.v2.versions = versions;
    }

    pub(super) fn request_v2_revision(&mut self, ui: &AppWindow, name: &str) {
        let Some(api) = self.api.clone() else { return };
        let Some(pack) = pack_id(&self.detail_id) else {
            return;
        };
        let Some(version) = self.v2.choice(name) else {
            return;
        };
        let revision = Revision {
            modpack_id: pack,
            version_id: version.version_id,
            rev_id: version.rev_id,
        };
        let tx = self.tx.clone();
        self.version_epoch += 1;
        let epoch = self.version_epoch;
        ui.set_plaza_version(PlazaVersion {
            name: name.into(),
            ..Default::default()
        });
        self.shown_version = None;
        self.v2.selected = None;
        ui.set_plaza_detail_error("".into());
        ui.set_plaza_detail_loading(true);
        ui.invoke_navigate("plaza-version".into());
        abort(&mut self.detail_job);
        self.detail_job = Some(self.runtime.spawn(async move {
            let result = modpack_v2::manifest(&api, revision, None).await;
            let _ = tx.send(Reply::V2Revision(epoch, result));
        }));
    }

    pub(super) fn show_v2_revision(
        &mut self,
        ui: &AppWindow,
        manifest: InstallManifest,
    ) -> Result<()> {
        let revision = manifest.revision;
        let version = self
            .v2
            .versions
            .iter()
            .find(|v| v.version_id == revision.version_id && v.rev_id == revision.rev_id)
            .context("修订已变更，请刷新整合包列表")?;
        ensure!(manifest.version_name == version.name, "修订名称不符");
        let name = label(version);
        self.shown_version = Some((name.clone(), true));
        self.manage = Manage::default();
        self.update_manage(ui);
        ui.set_plaza_version(PlazaVersion {
            name: name.into(),
            available: true,
            state: 0,
            status: "可用".into(),
            ..Default::default()
        });
        ui.set_plaza_uploaded(
            format!(
                "{}上传 · {}",
                crate::human_time::relative_now(version.published_at),
                human_file_size(version.size.max(0) as u64)
            )
            .into(),
        );
        ui.set_plaza_uploader_name(
            format!(
                "{} · 修订者{}",
                version.uploader_name, version.rev_uploader_name
            )
            .into(),
        );
        ui.set_plaza_base_world_manage(false);
        ui.set_plaza_base_world(
            if manifest
                .content
                .files
                .iter()
                .any(|file| file.path.starts_with("saves/"))
            {
                "包含预制地图".into()
            } else {
                "".into()
            },
        );
        ui.set_plaza_extras(version.note.as_str().into());
        ui.set_plaza_mod_query("".into());
        ui.set_plaza_mods_hydrating(false);
        self.version_mods = manifest
            .content
            .items
            .iter()
            .filter(|item| item.kind == rdi_modpack::Kind::Mod)
            .map(|item| Mod {
                platform: match item.platform {
                    rdi_modpack::Platform::CurseForge => "cf",
                    rdi_modpack::Platform::Modrinth => "mr",
                    rdi_modpack::Platform::GitHub => "github",
                }
                .into(),
                project_id: item.project_id.clone(),
                file_id: item.file_id.clone(),
                slug: item.slug.clone(),
                hash: item.hash.clone(),
                side: Default::default(),
                download_urls: vec![],
                client_only_override: false,
                client_override_replaced: false,
            })
            .collect();
        self.render_mods(ui);
        self.v2.selected = Some(manifest);
        self.update_install(ui);
        Ok(())
    }

    pub(super) fn v2_install_state(&self, manifest: &InstallManifest) -> i32 {
        if self.tasks.active(&task_key(manifest.revision)).is_some() {
            return 2;
        }
        let dir = modpack_v2::install::main_dir(
            &local_packs::versions_dir(),
            manifest.revision.version_id,
        );
        match modpack_v2::install::installed(&dir) {
            Ok(Some(installed)) if installed.revision == manifest.revision => 3,
            _ => 1,
        }
    }

    pub(super) fn install_v2(&self, ui: &AppWindow) -> Result<()> {
        let manifest = self.v2.selected.as_ref().context("未选择修订")?.clone();
        let key = task_key(manifest.revision);
        if let Some(run) = self.tasks.active(&key) {
            ui.invoke_pack_action("install.open".into(), run.into());
            return Ok(());
        }
        let api = self.api.clone().context("请先登录")?;
        let pack_ui = self.pack_ui.upgrade().context("整合包页面已关闭")?;
        let builder = pack_ui.borrow().install_deps().context("请先登录")?;
        let weak = ui.as_weak();
        self.runtime.spawn_blocking(move || {
            let result = start(api, builder(), manifest);
            let _ = weak.upgrade_in_event_loop(move |ui| match result {
                Ok(run) => ui.invoke_pack_action("install.open".into(), run.into()),
                Err(error) => ui.set_action_error(error.to_string().into()),
            });
        });
        Ok(())
    }
}

#[test]
fn native_ids_and_revisions_stay_distinct() {
    let id = Uuid::now_v7();
    assert_eq!(pack_id(&id.to_string()), Some(id));
    assert!(pack_id("66a000000000000000000001").is_none());
    let revision = Revision {
        modpack_id: id,
        version_id: Uuid::now_v7(),
        rev_id: 1,
    };
    assert_ne!(
        task_key(revision),
        task_key(Revision {
            rev_id: 2,
            ..revision
        })
    );
    assert_ne!(
        task_key(revision),
        task_key(Revision {
            version_id: Uuid::now_v7(),
            ..revision
        })
    );
}

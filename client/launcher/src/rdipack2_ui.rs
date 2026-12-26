//! File picker and task routing for installed-pack archives.
use crate::{
    AppWindow, ShareRow,
    api::Client,
    rdipack2::{self, Checks, Identity},
    rdipack3::share::{self, Request, Summary},
    tasks::Manager,
};
use anyhow::{Context, Result, ensure};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::mpsc};
use tokio::runtime::Handle;

enum Reply {
    Import(Result<Option<(PathBuf, Identity)>>),
    Export(Result<Option<PathBuf>>, String),
    Share(Result<Option<(Request, Summary)>>),
}

pub struct Rdipack2Ui {
    ui: slint::Weak<AppWindow>,
    runtime: Handle,
    tasks: Manager,
    play: crate::play::Sessions,
    api: Option<Client>,
    tx: mpsc::Sender<(u64, Reply)>,
    rx: mpsc::Receiver<(u64, Reply)>,
    busy: bool,
    /// Import tasks whose end refreshes the installed pack list.
    watching: Vec<String>,
    pack_ui: std::rc::Weak<RefCell<crate::packs::PackUi>>,
    pending: Option<Request>,
    generation: u64,
}

/// `exportRdiModpack2`'s default file name: the pack name with unsafe characters replaced.
fn default_name(pack_name: &str, version: &str) -> String {
    let name = if pack_name.trim().is_empty() {
        "modpack"
    } else {
        pack_name
    };
    let safe: String = name
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c })
        .collect();
    format!("{safe}_{version}.rdipack2")
}

/// The server must know this pack and version (`modpack/{id}/brief`, `.../version/{name}`).
fn server_matches(runtime: &Handle, api: &Client, identity: &Identity) -> Result<()> {
    runtime.block_on(async {
        let id = &identity.modpack_id;
        let brief: serde_json::Value = api
            .get(&format!("/modpack/{id}/brief"))
            .await
            .map_err(|e| anyhow::anyhow!("未找到整合包信息：{e:#}"))?;
        let path = format!(
            "/modpack/{id}/version/{}",
            crate::pack_install::encode_segment(&identity.version_name)
        );
        let version: serde_json::Value = api
            .get(&path)
            .await
            .map_err(|e| anyhow::anyhow!("未找到整合包版本信息：{e:#}"))?;
        let same = |v: &serde_json::Value| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(id));
        ensure!(
            same(&brief["id"]) && same(&version["modpackId"]),
            "整合包版本身份不匹配"
        );
        Ok(())
    })
}

impl Rdipack2Ui {
    pub fn wire(
        ui: &AppWindow,
        runtime: Handle,
        packs: &Rc<RefCell<crate::packs::PackUi>>,
    ) -> Rc<RefCell<Self>> {
        let tasks = packs.borrow().tasks();
        let play = packs.borrow().play.clone();
        let (tx, rx) = mpsc::channel();
        let state = Rc::new(RefCell::new(Self {
            ui: ui.as_weak(),
            runtime,
            tasks,
            play,
            api: None,
            tx,
            rx,
            busy: false,
            watching: Vec::new(),
            pack_ui: Rc::downgrade(packs),
            pending: None,
            generation: 0,
        }));
        let weak = Rc::downgrade(&state);
        ui.on_rdipack2(move |action, value| {
            if let Some(state) = weak.upgrade()
                && let Ok(mut state) = state.try_borrow_mut()
            {
                state.action(action.as_str(), value.as_str());
            }
        });
        state
    }

    pub fn connect(&mut self, api: Option<Client>) {
        self.api = api;
        self.generation += 1;
        self.busy = false;
        self.pending = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_share_open(false);
        }
    }

    fn action(&mut self, action: &str, value: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        if self.api.is_none() || self.busy {
            return;
        }
        if action.starts_with("share.") {
            if let Err(error) = self.share_action(&ui, action, value) {
                ui.set_share_open(false);
                self.pending = None;
                ui.set_action_error(format!("{error:#}").into());
            }
            return;
        }
        let Some(packs) = self.pack_ui.upgrade() else {
            return;
        };
        let Some(deps) = packs.borrow().install_deps() else {
            return;
        };
        let Some(api) = self.api.clone() else { return };
        self.busy = true;
        let tx = self.tx.clone();
        let generation = self.generation;
        match action {
            "import" => {
                self.runtime.spawn(async move {
                    let result = async {
                        let Some(file) = rfd::AsyncFileDialog::new()
                            .set_title("选择RDI整合包")
                            .add_filter("RDI整合包", &["rdipack2", "rdipack3"])
                            .pick_file()
                            .await
                        else {
                            return Ok(Reply::Import(Ok(None)));
                        };
                        let path = file.path().to_path_buf();
                        tokio::task::spawn_blocking(move || {
                            if path
                                .extension()
                                .is_some_and(|s| s.eq_ignore_ascii_case("rdipack3"))
                            {
                                let request = Request::Import {
                                    path,
                                    local_paths: Vec::new(),
                                };
                                let summary =
                                    share::preview(&api, &deps(), &request, &Default::default())?;
                                Ok(Reply::Share(Ok(Some((request, summary)))))
                            } else {
                                let identity = rdipack2::read_identity(&path)?;
                                Ok(Reply::Import(Ok(Some((path, identity)))))
                            }
                        })
                        .await?
                    }
                    .await;
                    let _ = tx.send((generation, result.unwrap_or_else(|e| Reply::Import(Err(e)))));
                });
            }
            "export" => {
                let version_id = value.to_owned();
                let version = version_id
                    .split_once('_')
                    .map(|(_, v)| v.to_owned())
                    .unwrap_or_default();
                let name = default_name(&ui.get_pack_name(), &version);
                self.runtime.spawn(async move {
                    let result = async {
                        let id = version_id.clone();
                        let is_v2 = tokio::task::spawn_blocking(move || {
                            rdi_modpack::validate_path(&id)?;
                            ensure!(!id.contains('/'), "无效的整合包实例标识");
                            let path = crate::local_packs::versions_dir().join(&id);
                            let manifest = crate::modpack_v2::install::installed(&path)?;
                            ensure!(
                                !id.starts_with("v2-") || manifest.is_some(),
                                "缺少V2安装记录"
                            );
                            Ok::<_, anyhow::Error>(manifest)
                        })
                        .await??
                        .is_some();
                        let extension = if is_v2 { "rdipack3" } else { "rdipack2" };
                        let picked = rfd::AsyncFileDialog::new()
                            .set_title("选择整合包保存位置")
                            .set_file_name(
                                PathBuf::from(name)
                                    .with_extension(extension)
                                    .to_string_lossy(),
                            )
                            .add_filter("RDI整合包", &[extension])
                            .save_file()
                            .await
                            .map(|file| file.path().with_extension(extension));
                        if is_v2 && let Some(path) = picked {
                            let request = Request::Export {
                                instance_id: version_id.clone(),
                                path: Some(path),
                                local_paths: Vec::new(),
                            };
                            let summary = tokio::task::spawn_blocking(move || {
                                let summary =
                                    share::preview(&api, &deps(), &request, &Default::default())?;
                                Ok::<_, anyhow::Error>((request, summary))
                            })
                            .await??;
                            return Ok(Reply::Share(Ok(Some(summary))));
                        }
                        Ok(Reply::Export(Ok(picked), version_id.clone()))
                    }
                    .await;
                    let _ = tx.send((
                        generation,
                        result.unwrap_or_else(|e| Reply::Export(Err(e), version_id)),
                    ));
                });
            }
            _ => {
                self.busy = false;
                tracing::warn!(action, "未知的整合包归档操作");
            }
        }
    }

    fn show_share(&mut self, ui: &AppWindow, request: Request, summary: Summary) {
        let importing = matches!(request, Request::Import { .. });
        let preview = summary.preview;
        let mut detail = format!(
            "Rev{} · 原件{}个 · 本地修改{}个 · {}",
            preview.revision.rev_id,
            preview.base.len(),
            preview.local.len(),
            crate::packs::human_file_size(preview.total_bytes)
        );
        if importing && !preview.local.is_empty() {
            detail.push_str("\n仅应用选中的本地修改，冲突配置会备份。");
        }
        if !summary.missing_originals.is_empty() {
            detail.push_str(&format!(
                "\n需要重新取得{}个原件。",
                summary.missing_originals.len()
            ));
        }
        if !preview.skipped.is_empty() {
            detail.push_str(&format!("\n已跳过{}个文件。", preview.skipped.len()));
        }
        let mut files = Vec::new();
        for (local, entries) in [(true, preview.local), (false, preview.base)] {
            files.extend(entries.into_iter().map(|file| ShareRow {
                path: file.path.into(),
                size: crate::packs::human_file_size(file.size).into(),
                local,
                selected: local && !importing,
            }));
        }
        ui.set_share_summary(detail.into());
        ui.set_share_files(ModelRc::new(VecModel::from(files)));
        ui.set_share_importing(importing);
        ui.set_share_open(true);
        self.pending = Some(request);
    }

    fn share_action(&mut self, ui: &AppWindow, action: &str, value: &str) -> Result<()> {
        let Some(pending) = self.pending.as_mut() else {
            return Ok(());
        };
        let model = ui.get_share_files();
        if action == "share.toggle" {
            let index = value.parse::<usize>()?;
            let mut row = model.row_data(index).context("文件选择无效")?;
            if row.local {
                row.selected = !row.selected;
                model.set_row_data(index, row);
            }
            return Ok(());
        }
        if action == "share.cancel" {
            self.pending = None;
            ui.set_share_open(false);
            return Ok(());
        }
        let packs = self.pack_ui.upgrade().context("整合包界面已关闭")?;
        let deps = packs.borrow().install_deps().context("请先在启动器登录")?;
        let api = self.api.clone().context("请先在启动器登录")?;
        if action == "share.pick" {
            let Request::Export {
                instance_id, path, ..
            } = pending
            else {
                return Ok(());
            };
            let (instance_id, path) = (instance_id.clone(), path.clone());
            let root = crate::local_packs::versions_dir().join(&instance_id);
            let tx = self.tx.clone();
            let generation = self.generation;
            self.busy = true;
            self.runtime.spawn(async move {
                let result = async {
                    let Some(files) = rfd::AsyncFileDialog::new()
                        .set_title("选择自装Mod和修改过的配置")
                        .set_directory(&root)
                        .pick_files()
                        .await
                    else {
                        return Ok(None);
                    };
                    let local_paths = files
                        .into_iter()
                        .map(|file| {
                            let path = file
                                .path()
                                .strip_prefix(&root)
                                .context("请选择整合包内的文件")?;
                            Ok(path.to_str().context("本地文件名无效")?.replace('\\', "/"))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let request = Request::Export {
                        instance_id,
                        path,
                        local_paths,
                    };
                    tokio::task::spawn_blocking(move || {
                        let summary = share::preview(&api, &deps(), &request, &Default::default())?;
                        Ok(Some((request, summary)))
                    })
                    .await?
                }
                .await;
                let _ = tx.send((generation, Reply::Share(result)));
            });
            return Ok(());
        }
        if action == "share.confirm" {
            let selected = model
                .iter()
                .filter(|row| row.local && row.selected)
                .map(|row| row.path.to_string())
                .collect();
            let mut request = self.pending.take().context("缺少整合包选择")?;
            let watch = matches!(request, Request::Import { .. });
            match &mut request {
                Request::Import { local_paths, .. } | Request::Export { local_paths, .. } => {
                    *local_paths = selected
                }
            }
            ui.set_share_open(false);
            let id = share::start(api, deps(), request)?;
            self.open_task(ui, id, watch);
        }
        Ok(())
    }

    fn open_task(&mut self, ui: &AppWindow, id: String, watch: bool) {
        ui.invoke_navigate("tasks".into());
        ui.invoke_pack_action("tasks.watch".into(), id.clone().into());
        if watch {
            self.watching.push(id);
        }
    }

    pub fn tick(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        while let Ok((generation, reply)) = self.rx.try_recv() {
            if generation != self.generation {
                continue;
            }
            self.busy = false;
            let Some(api) = self.api.clone() else {
                continue;
            };
            match reply {
                Reply::Import(Ok(Some((file, identity)))) => {
                    let (runtime, play) = (self.runtime.clone(), self.play.clone());
                    let title = format!("导入整合包 {}", identity.version_name);
                    let dedupe = format!(
                        "rdipack2-import:{}:{}",
                        identity.modpack_id, identity.version_name
                    );
                    let id = self.tasks.submit(&self.runtime, title, dedupe, move |ctx| {
                        let _lease = play.reserve_pack_mutation(
                            &[&identity.version_id()],
                            crate::play::MutationKind::Archive,
                        )?;
                        let matches = |i: &Identity| server_matches(&runtime, &api, i);
                        let running = |v: &str| play.alive_count(v) > 0;
                        let checks = Checks {
                            server_matches: &matches,
                            running: &running,
                        };
                        let cache = crate::paths::data_dir().join("dlc");
                        let message = rdipack2::import(
                            &ctx,
                            &file,
                            &identity,
                            &crate::local_packs::versions_dir(),
                            &cache,
                            &checks,
                        )?;
                        ctx.finish(message);
                        Ok(())
                    });
                    self.open_task(&ui, id, true);
                }
                Reply::Export(Ok(Some(output)), version_id) => {
                    let play = self.play.clone();
                    let pack = crate::local_packs::versions_dir().join(&version_id);
                    let version = version_id
                        .split_once('_')
                        .map(|(_, v)| v.to_owned())
                        .unwrap_or_default();
                    let dedupe = format!("rdipack2-export:{version_id}:{}", output.display());
                    let id = self.tasks.submit(
                        &self.runtime,
                        format!("导出整合包 {version}"),
                        dedupe,
                        move |ctx| {
                            let _lease = play.reserve_pack_mutation(
                                &[&version_id],
                                crate::play::MutationKind::Archive,
                            )?;
                            rdipack2::export(&ctx, &pack, &version_id, &output)?;
                            ctx.finish(format!("已导出到{}", output.display()));
                            Ok(())
                        },
                    );
                    self.open_task(&ui, id, false);
                }
                Reply::Share(Ok(Some((request, summary)))) => {
                    self.show_share(&ui, request, summary);
                }
                Reply::Import(Ok(None)) | Reply::Export(Ok(None), _) | Reply::Share(Ok(None)) => {}
                Reply::Import(Err(error))
                | Reply::Export(Err(error), _)
                | Reply::Share(Err(error)) => {
                    tracing::error!(error = %format!("{error:#}"), "整合包归档操作失败");
                    ui.set_share_open(false);
                    self.pending = None;
                    ui.set_action_error(format!("{error:#}").into());
                }
            }
        }
        let tasks = &self.tasks;
        let before = self.watching.len();
        self.watching
            .retain(|id| tasks.snapshot(id).is_some_and(|s| s["terminal"] != true));
        if self.watching.len() != before {
            ui.invoke_pack_action("packs.refresh".into(), "".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn export_names_follow_compose() {
        assert_eq!(default_name("七七:修仙?", "0.3"), "七七_修仙__0.3.rdipack2");
        assert_eq!(default_name(" ", "1"), "modpack_1.rdipack2");
    }
}

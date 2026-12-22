//! Stage A5d: Kotlin `submitUpload` from the draft checks on, `queueUpload` and
//! `createUploadModpackTask2`: the task `上传并安装整合包 {name} {version}` with the steps 上传整合包
//! (archive, chunked upload, publish), 下载剩余客户端Mod and 本地安装整合包.
//!
//! Stage A6: without a server pack the client and server tests must have passed with the draft's
//! current mods and sides (owner decision E1), unless `RDI_IGNORE_MODPACK_TEST=1` waives them
//! (owner decision E8, Kotlin `rdi.ignoreModpackTest`).
use super::drafts::{self, Draft, Drafts};
use super::publish::{self, HttpPublishApi, NewPack, Run, Target};
use super::{archive, media, prepare};
use crate::pack_install::mods::{Side, process_mods};
use crate::pack_install::{self, Deps, LocalInstall};
use anyhow::{Context as _, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const IGNORE_TESTS: &str = "RDI_IGNORE_MODPACK_TEST";
pub const STEPS: [&str; 3] = ["上传整合包", "下载剩余客户端Mod", "本地安装整合包"];

/// `IGNORE_MODPACK_TEST`.
pub fn tests_waived() -> bool {
    std::env::var(IGNORE_TESTS).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true"))
}

/// `modpackUploadTaskKey`.
pub fn task_key(update: Option<&str>, name: &str, version: &str) -> String {
    format!("modpack-upload:{}:{}:{}", update.unwrap_or("new"), name.trim().to_lowercase(), version.trim().to_lowercase())
}

/// `requireModpackUploadRuntime`: `McVersion.supportsRuntime`.
pub fn check_runtime(mc_version: &str, loader: &str) -> Result<()> {
    let supported = match mc_version {
        "V211" => loader == "neoforge",
        "V201" => loader == "forge" || loader == "Fabric",
        _ => false,
    };
    if !supported {
        bail!("已识别为Minecraft{}／{loader}，当前版本暂不支持导入", crate::import::scanner::version_label(mc_version));
    }
    Ok(())
}

/// What `modpack_upload_draft_submit` needs beyond the draft.
pub struct Needs {
    pub api: crate::api::Client,
    pub deps: Deps,
    /// The game runtime folder (`play::runtime::default_dir`) and `<data>/tools`.
    pub runtime_dir: PathBuf,
    pub tools: PathBuf,
}

pub enum Started {
    Task(String),
    /// The same pack and version is uploading already (Kotlin's dedupe key).
    Running(String),
}

/// `submitUpload` from the draft checks on, then `queueUpload`.
pub async fn start(drafts: &Drafts, id: &str, needs: Needs) -> Result<Started> {
    let waived = tests_waived();
    let (snapshot, summary, published) = drafts.with(id, |draft| {
        let update = draft.update.is_some();
        let problems = super::draft::problems(&draft.form, update);
        if let Some(first) = problems.first() {
            bail!("{first}");
        }
        if draft.published.is_none() {
            let attempted = draft.attempted_join;
            let tests = draft.tests.clone();
            let pack = draft.pack_mut()?;
            tests.check_upload(pack.server.is_some() && !attempted, &pack.mods, pack.fabric, waived, false)?;
        }
        Ok((draft.form_state(), draft.summary.clone(), draft.published.clone()))
    })?;
    let form = &snapshot.form;
    let update = snapshot.update.as_ref();
    let key = task_key(update.map(|t| t.id.as_str()), &form.name, &form.version);
    if let Some(running) = needs.deps.tasks.active(&key) {
        return Ok(Started::Running(running));
    }
    check_runtime(&summary.mc_version, &summary.loader)?;
    if let Some(published) = published.as_deref() {
        let draft = drafts.take(id, &snapshot, Some(published), waived)?;
        return Ok(Started::Task(queue(drafts.clone(), draft, needs, None, key)));
    }
    // `ensureAudioReady` of the page: the encoders must work before anything is sent.
    let (runtime_dir, tools) = (needs.runtime_dir.clone(), needs.tools.clone());
    let encoders = tokio::task::spawn_blocking(move || load_encoders(&runtime_dir, &tools)).await.context("准备音频处理模块失败")??;
    let (problems, preflight) = super::validate(&needs.api, form, &summary, update).await;
    if let Some(first) = problems.first() {
        bail!("{first}");
    }
    if let Some(Err(message)) = preflight {
        bail!("{message}");
    }
    let draft = drafts.take(id, &snapshot, None, waived)?;
    Ok(Started::Task(queue(drafts.clone(), draft, needs, Some(encoders), key)))
}

fn load_encoders(runtime_dir: &Path, tools: &Path) -> Result<media::Encoders> {
    let broken = |error: anyhow::Error| {
        tracing::error!(error = %format!("{error:#}"), "音频处理模块不可用");
        anyhow::anyhow!(media::BROKEN)
    };
    let natives = crate::play::runtime::GameRuntime::load(runtime_dir).and_then(|rt| rt.prepare_media_natives(tools)).map_err(broken)?;
    let encoders = media::Encoders::load(&natives).map_err(broken)?;
    encoders.ready()?;
    Ok(encoders)
}

/// `createUploadModpackTask2`, submitted.
struct Checkout {
    drafts: Drafts,
    draft: Option<Draft>,
}
impl Drop for Checkout {
    fn drop(&mut self) {
        if let Some(draft) = self.draft.take() {
            self.drafts.return_draft(draft);
        }
    }
}

fn queue(drafts: Drafts, draft: Draft, needs: Needs, encoders: Option<media::Encoders>, key: String) -> String {
    let Needs { api, deps, .. } = needs;
    let title = format!("上传并安装整合包 {} {}", draft.form.name, draft.form.version);
    let (runtime, tasks) = (deps.runtime.clone(), deps.tasks.clone());
    // A task cancelled before its worker starts must also put its draft back.
    let mut checkout = Checkout { drafts, draft: Some(draft) };
    tasks.submit_steps(&runtime, title, key, &STEPS, move |ctx| {
        let draft = checkout.draft.as_mut().unwrap();
        let result = run(&deps, &api, &ctx, draft, encoders.as_ref());
        if let Err(e) = &result {
            draft.notice = Some(format!("提交失败，已保留草稿：{e:#}"));
            ctx.event(format!("Draft {} retained. Check publication state before retrying.", draft.id));
        } else {
            let done = checkout.draft.take().unwrap();
            crate::upload::reader::remove_tree(&done.work_dir);
        }
        drop(checkout);
        result
    })
}

fn run(deps: &Deps, api: &crate::api::Client, ctx: &crate::tasks::Context, draft: &mut Draft, encoders: Option<&media::Encoders>) -> Result<()> {
    let pack = draft.pack.as_ref().context("整合包尚未读取")?;
    let form = &draft.form;
    let processed = process_mods(&pack.mods, pack.fabric);

    ctx.step(0);
    let file = draft.work_dir.join("published.tar.zst");
    let marker = draft.work_dir.join("publication.json");
    let modpack_id = if let Some(encoders) = encoders {
        ctx.progress("开始上传整合包", Some(0.));
        let empty = Vec::new();
        let server_extras = pack.server.as_ref().map(|s| &s.loaded.extras).unwrap_or(&empty);
        let input = archive::Input {
            root: &pack.loaded.source_dir,
            base_name: &form.name,
            server_extras,
            excluded: &pack.loaded.embedded_extras,
            client_extras: &pack.loaded.extras,
        };
        let (archived, _) = drafts::read(deps, ctx, &draft.work_dir, |rctx| archive::build(rctx, encoders, &input));
        std::fs::rename(archived?, &file)?;
        let target = match &draft.update {
            Some(t) => Target::Version { modpack_id: t.id.clone(), version: form.version.clone() },
            None => Target::New,
        };
        let (label, starting) = match &draft.update {
            Some(_) => (format!("版本 {}", form.version), format!("上传新版本 {}...", form.version)),
            None => (form.name.clone(), format!("创建新整合包 {}...", form.name)),
        };
        ctx.progress(starting, None);
        let progress = |message: String, fraction: Option<f32>| ctx.progress(message, fraction);
        let send = Run { task: Some(ctx), runtime: &deps.runtime, cancel: &ctx.cancel, options: Default::default(), progress: &progress, label };
        let publisher = Arc::new(HttpPublishApi::new(api.server().clone()));
        let extras = &pack.loaded.extras;
        let mut sent = false;
        let result = publish::send(&send, &publisher, &file, &target, |upload_id| {
            let tmp = draft.work_dir.join(format!("{}.tmp", uuid::Uuid::now_v7()));
            std::fs::write(&tmp, serde_json::to_vec("pending")?)?;
            std::fs::rename(tmp, &marker)?;
            sent = true;
            Ok(match &draft.update {
                Some(_) => publish::version_body(upload_id, &processed, extras),
                None => {
                    let new = NewPack {
                        name: form.name.clone(),
                        version: form.version.clone(),
                        mc_version: draft.summary.mc_version.clone(),
                        loader: draft.summary.loader.clone(),
                        icon_url: form.icon_url.clone(),
                        source_url: form.source_url.clone(),
                        info: form.info.clone(),
                        categories: form.categories.clone(),
                    };
                    publish::new_pack_body(upload_id, &new, &processed, extras)
                }
            })
        });
        let summary = match result {
            Ok(summary) => summary,
            Err(e) => {
                if sent {
                    draft.published = Some("pending".into());
                    if !ctx.cancel.cancelled() && !format!("{e:#}").contains(publish::UNCONFIRMED) {
                        std::fs::remove_file(&marker)?;
                        draft.published = None;
                    }
                }
                if draft.published.is_none() {
                    let _ = std::fs::remove_file(&file);
                }
                return Err(e);
            }
        };
        draft.published = Some("pending".into());
        ctx.progress(summary, Some(1.));
        match &draft.update {
            Some(t) => t.id.clone(),
            None => publish::find_new_pack(&deps.runtime, publisher.as_ref(), &form.name, &form.version)?,
        }
    } else {
        crate::content_store::no_symlink_under(&draft.work_dir, &file)?;
        anyhow::ensure!(file.is_file(), "已保留发布记录，但安装归档缺失，请从广场安装");
        let mine = deps.runtime.block_on(super::api::uploadable(api))?;
        let mut found = mine.iter().filter(|p| {
            let same = match draft.published.as_deref() {
                Some(id) if id != "pending" => p.id == id,
                _ => match &draft.update {
                    Some(t) => p.id == t.id,
                    None => p.name == form.name,
                },
            };
            same && p.versions.contains(&form.version)
        });
        let pack = found.next().context(publish::UNCONFIRMED)?;
        anyhow::ensure!(found.next().is_none(), "存在多个同名整合包，请核对发布结果");
        pack.id.clone()
    };
    draft.published = Some(modpack_id.clone());
    ctx.event(format!("Published modpack_id={modpack_id}, version={}. Continuing local installation.", form.version));
    ctx.step(1);
    let missing: Vec<_> = processed.iter().filter(|m| m.side != Side::Server && m.side != Side::Unknown).filter(|m| prepare::cached(&deps.store.root, m).is_none()).cloned().collect();
    if missing.is_empty() {
        ctx.progress("客户端Mod已齐全", Some(1.));
    } else {
        drafts::download(deps, ctx, missing)?;
    }

    ctx.step(2);
    pack_install::install_local(
        deps,
        ctx,
        LocalInstall {
            modpack_id,
            version: form.version.clone(),
            mc_version: draft.summary.mc_version.clone(),
            fabric: pack.fabric,
            mods: processed.clone(),
            extras: pack.loaded.extras.clone(),
            archive: file,
            embedded_names: pack.loaded.embedded_names.clone(),
        },
    )?;
    ctx.finish(format!("整合包{} {}已上传并安装", form.name, form.version));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_checkout_retains_draft_and_pending_publication_blocks_changes() {
        let dir = crate::test_dir::TestDir::new("draft-checkout");
        let drafts = Drafts::new(dir.join("root"));
        let id = drafts.insert_read(super::super::drafts_tests::loaded("forge", vec![], false), &dir.join("cache"));
        let form = drafts.with(&id, |d| Ok(d.form_state())).unwrap();
        let mut draft = drafts.take(&id, &form, None, true).unwrap();
        draft.published = Some("pending".into());
        drop(Checkout { drafts: drafts.clone(), draft: Some(draft) });
        drafts
            .with(&id, |d| {
                assert_eq!(d.published.as_deref(), Some("pending"));
                assert!(d.mods_for_edit().is_err());
                Ok(())
            })
            .unwrap();
        assert!(drafts.take(&id, &form, None, true).is_err());
        assert!(drafts.take(&id, &form, Some("pending"), false).is_ok());
    }
    #[test]
    fn the_task_key_is_kotlins() {
        assert_eq!(task_key(None, " Sky Frogs ", "1.8.1-Beta"), "modpack-upload:new:sky frogs:1.8.1-beta");
        assert_eq!(task_key(Some("6610000000000000000000ab"), "包", "2"), "modpack-upload:6610000000000000000000ab:包:2");
    }

    #[test]
    fn only_runtimes_rdi_runs_are_uploaded() {
        for (mc, loader) in [("V211", "neoforge"), ("V201", "forge"), ("V201", "Fabric")] {
            assert!(check_runtime(mc, loader).is_ok(), "{mc} {loader}");
        }
        assert_eq!(check_runtime("V211", "Fabric").unwrap_err().to_string(), "已识别为Minecraft1.21.1／Fabric，当前版本暂不支持导入");
        assert!(check_runtime("V201", "neoforge").is_err());
    }
}

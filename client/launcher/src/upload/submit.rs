//! Stage A5d: Kotlin `submitUpload` from the draft checks on, `queueUpload` and
//! `createUploadModpackTask2`: the task `上传并安装整合包 {name} {version}` with the steps 上传整合包
//! (archive, chunked upload, publish), 等待广场构建 and 同步本地整合包.
//!
//! Only the signed-in Dav account can explicitly skip tests for this submission.
use super::drafts::{self, Draft, Drafts, Publication};
use super::publish::{self, HttpPublishApi, NewPack, Run, Target};
use super::{archive, media};
use crate::pack_install::mods::process_mods;
use crate::pack_install::{self, Deps};
use anyhow::{Context as _, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const IGNORE_TESTS: &str = "RDI_IGNORE_MODPACK_TEST";
pub const STEPS: [&str; 3] = ["上传整合包", "等待广场构建", "同步本地整合包"];

fn legacy_waiver() -> bool {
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

#[derive(Default)]
pub struct Options {
    pub skip_test: Option<bool>,
    pub install: bool,
}

/// `submitUpload` from the draft checks on, then `queueUpload`.
pub async fn start(drafts: &Drafts, id: &str, needs: Needs, options: Options) -> Result<Started> {
    let is_dav = needs.api.is_dav();
    let skip_test = options.skip_test == Some(true);
    anyhow::ensure!(!skip_test || is_dav, "仅davickk可使用skip_test跳过整合包测试");
    if drafts.peek(id, |draft| Ok(draft.v2.is_some()))? {
        return start_v2(drafts, id, needs, options.install, skip_test);
    }
    let waived = is_dav && options.skip_test.unwrap_or_else(legacy_waiver);
    let (snapshot, summary, published) = drafts.with(id, |draft| {
        anyhow::ensure!(draft.v2.is_none(), "上传目标已变化，请重新提交");
        let update = draft.update.is_some();
        if draft.published.is_none() {
            let problems = super::draft::problems(&draft.form, update);
            if let Some(first) = problems.first() {
                bail!("{first}");
            }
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

fn start_v2(drafts: &Drafts, id: &str, needs: Needs, install: bool, skip_test: bool) -> Result<Started> {
    let form = drafts.with(id, |draft| {
        anyhow::ensure!(draft.v2.is_some(), "上传目标已变化，请重新提交");
        Ok(draft.form_state())
    })?;
    let key = format!("modpack-v2-publish:{id}");
    if let Some(task) = needs.deps.tasks.active(&key) {
        return Ok(Started::Running(task));
    }
    let draft = drafts.take(id, &form, None, skip_test)?;
    let mut checkout = Checkout { drafts: drafts.clone(), draft: Some(draft) };
    let tasks = needs.deps.tasks.clone();
    let runtime = needs.deps.runtime.clone();
    let task = tasks.submit(&runtime, format!("发布整合包 {} {}", form.form.name, form.form.version), key, move |ctx| {
        let draft = checkout.draft.as_mut().unwrap();
        let result = publish_v2(&needs, &ctx, draft, install, skip_test);
        if let Err(error) = &result {
            draft.notice = Some(format!("已保留草稿和发布标识。{error:#}"));
            draft.dirty = true;
        } else {
            let done = checkout.draft.take().unwrap();
            super::reader::remove_tree(&done.work_dir);
        }
        drop(checkout);
        result
    });
    Ok(Started::Task(task))
}

fn publish_v2(needs: &Needs, ctx: &crate::tasks::Context, draft: &mut Draft, install: bool, skip_test: bool) -> Result<()> {
    use rdi_modpack::{PublicationTest, Publish, Status};
    use anyhow::ensure;
    if let Some(receipt) = draft.v2.as_ref().and_then(|state| state.receipt.as_ref())
        && receipt.status == Status::Ready {
        return finish_v2(needs, ctx, receipt, install);
    }
    let input = super::v2::stage::Input::from_draft(draft)?;
    ctx.progress(if skip_test { "跳过单人测试，复核原始地图和文件" } else { "复核原始地图、文件和单人测试记录" }, None);
    let mut stage = input.build(&needs.deps, ctx)?;
    let publishing = stage.draft.take().context("缺少发布清单")?;
    let metadata = input.metadata.clone();
    let mut request = Publish {
        metadata,
        publication_id: uuid::Uuid::now_v7(),
        draft: publishing,
        test: if skip_test {
            PublicationTest::Skipped
        } else {
            PublicationTest::Passed(input.state.test.context("请先完成单人世界测试")?)
        },
        changelog: String::new(),
        note: String::new(),
    };
    request.check_for_player(i64::MAX as u64, needs.api.is_dav())?;
    let fingerprint = request.fingerprint()?;
    if let Some((id, previous)) = &input.state.publication {
        ensure!(previous == &fingerprint, "草稿已变化，请先核对原发布回执");
        request.publication_id = *id;
    } else if skip_test {
        // Normally singleplayer preparation checks these before the publication ID
        // locks edits. A skipped run must still allow fixing the target or quota.
        let target = needs.deps.runtime.block_on(crate::modpack_v2::check_target(
            &needs.api, &request.draft.target, &request.draft.version_name,
        ))?;
        ensure!(target == rdi_modpack::TargetCheck::Available, "{}", super::v2::CHOOSE_REVISION);
    }
    if let Some(preflight) = super::v2::stage::oversize_request(&draft.work_dir, &request.draft, request.metadata.as_ref(), input.state.publication.as_ref().map(|p|p.0))? {
        if skip_test && input.state.publication.is_none() {
            needs.deps.runtime.block_on(crate::modpack_v2::check_allowance(&needs.api, &preflight))?;
        }
        request.publication_id = preflight.publication_id;
    }
    let state = draft.v2.as_mut().context("草稿已切换目标")?;
    state.publication = Some((request.publication_id, fingerprint));
    draft.dirty = true;
    Drafts::save(draft)?;
    ctx.progress("上传覆盖文件并提交修订", None);
    let receipt = needs.deps.runtime.block_on(crate::modpack_v2::publish(&needs.api, &request, &stage.files, &ctx.cancel))?;
    ensure!(receipt.publication_id == request.publication_id, "发布回执标识不符");
    draft.v2.as_mut().unwrap().receipt = Some(receipt.clone());
    draft.dirty = true;
    Drafts::save(draft)?;
    let status = match receipt.status {
        Status::Ready => "published",
        Status::Building => "pending",
        _ => "failed",
    };
    ctx.publication(serde_json::json!({"source":"v2", "status":status, "publication_id":receipt.publication_id,
        "revision":receipt.revision, "local_status":"not_installed", "fail_reason":receipt.fail_reason}));
    match receipt.status {
        Status::Ready => finish_v2(needs, ctx, &receipt, install),
        Status::Building => bail!("平台校验仍在进行，请重试提交查询原回执"),
        _ => bail!("发布未成功：{}", receipt.fail_reason.as_deref().unwrap_or("请核对修订状态")),
    }
}

fn finish_v2(needs: &Needs, ctx: &crate::tasks::Context, receipt: &rdi_modpack::Receipt, install: bool) -> Result<()> {
    let report = |local: &str| ctx.publication(serde_json::json!({
        "source":"v2", "status":"published", "publication_id":receipt.publication_id,
        "revision":receipt.revision, "local_status":local, "next":"retry_local"
    }));
    if !install {
        report("not_installed");
        ctx.finish(format!("修订{}已发布，本地尚未安装", receipt.revision.rev_id));
        return Ok(());
    }
    report("pending");
    ctx.progress("已发布，正在安装本地整合包", None);
    let result = needs.deps.runtime.block_on(async {
        let manifest = crate::modpack_v2::manifest(&needs.api, receipt.revision, None).await?;
        crate::modpack_v2::install_online(&needs.api, &needs.deps, &manifest, None, ctx).await
    });
    if let Err(error) = result {
        report("failed");
        return Err(error.context("发布已成功，本地安装未完成。再次提交只会重试安装"));
    }
    report("installed");
    ctx.finish(format!("修订{}已发布并安装", receipt.revision.rev_id));
    Ok(())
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
            let message = match draft.published.as_deref() {
                Some("pending") => "发布结果待确认，请勿重复上传",
                Some(_) => "已发布，本地尚未同步",
                None => "提交失败，已保留草稿",
            };
            draft.notice = Some(format!("{message}。{e:#}"));
            if let Some(record) = &draft.publication {
                ctx.publication(record.status("pending", if record.modpack_id.is_some() {"retry_local"} else {"verify_publication"}));
            }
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
    let form = &draft.form;

    ctx.step(0);
    let file = draft.work_dir.join(format!("published-{}.tar.zst", draft.id));
    let marker = draft.work_dir.join("publication.json");
    if let Some(encoders) = encoders {
        let pack = draft.pack.as_ref().context("整合包尚未读取")?;
        let processed = process_mods(&pack.mods, pack.fabric);
        if let Some(target) = &draft.update {
            match pack_install::has_baseline(deps, &target.id, &form.version) {
                Ok(true) => ctx.event("本地已有这个版本，发布后将同步官方文件并保留存档"),
                Ok(false) => {}
                Err(error) => ctx.event(format!("暂时无法检查本地安装，发布后会重新检查。{error:#}")),
            }
        }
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
        let mut sent = None;
        let result = publish::send(&send, &publisher, &file, &target, |upload_id| {
            let record = Publication {
                publication_id: upload_id.into(), version: form.version.clone(), modpack_id: None, install_revision: None,
            };
            pack_install::tx::atomic(&marker, &record)?;
            ctx.publication(record.status("pending", "verify_publication"));
            sent = Some(record);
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
        if let Some(record) = sent {
            draft.published = Some("pending".into());
            draft.publication = Some(record);
        }
        let (summary, receipt) = match result {
            Ok(value) => value,
            Err(error) => {
                if draft.publication.is_some() && error.downcast_ref::<crate::save_import::api::Rejected>().is_some() {
                    std::fs::remove_file(&marker)?;
                    draft.published = None;
                    draft.publication = None;
                    ctx.publication(serde_json::json!({"status":"rejected","local_status":"not_started","next":"edit_draft"}));
                }
                return Err(error);
            }
        };
        ctx.progress(summary, Some(1.));
        let record = draft.publication.as_mut().context("缺少发布记录")?;
        if let Some(receipt) = receipt {
            anyhow::ensure!(receipt.publication_id == record.publication_id && receipt.version == form.version
                && draft.update.as_ref().is_none_or(|t| t.id == receipt.modpack_id), "发布回执与草稿不一致，请核实广场版本");
            pack_install::check_ids(&receipt.modpack_id, &receipt.version)?;
            draft.published = Some(receipt.modpack_id.clone());
            record.modpack_id = Some(receipt.modpack_id);
            if let Err(error) = pack_install::tx::atomic(&marker, record) {
                ctx.step(1);
                return Err(error.context("已发布，无法保存本地发布回执"));
            }
        }
    }
    let record = draft.publication.as_mut().context("旧草稿缺少发布标识，已保留本地文件，请从广场手动确认安装或修复")?;
    let id = match (&record.modpack_id, &draft.update) {
        (Some(id), _) => id.clone(),
        (None, Some(target)) => target.id.clone(),
        (None, None) => publish::find_new_pack(&deps.runtime, &HttpPublishApi::new(api.server().clone()),
            &form.name, &form.version, &record.publication_id)?,
    };
    pack_install::check_ids(&id, &form.version)?;
    anyhow::ensure!(record.version == form.version && draft.update.as_ref().is_none_or(|t| t.id == id), "发布目标与草稿不一致");
    if record.modpack_id.is_some() {
        ctx.step(1);
        ctx.publication(record.status("waiting", "wait_for_build"));
    }
    let snap = wait_for_build(deps, ctx, &id, record, || {
        draft.published = Some(id.clone());
    }, &marker)?;
    anyhow::ensure!(snap.mc_ver == draft.summary.mc_version && snap.modloader.eq_ignore_ascii_case(&draft.summary.loader),
        "服务器版本或加载器与草稿不一致，已停止自动同步");
    record.install_revision = Some(snap.install_revision.clone());
    pack_install::tx::atomic(&marker, record)?;
    ctx.step(2);
    ctx.publication(record.status("syncing", "wait"));
    let repaired = pack_install::install_published(deps, ctx, snap).context("已发布，本地同步未完成")?;
    ctx.publication(record.status(if repaired {"repaired"} else {"installed"}, "done"));
    ctx.finish(if repaired {"已发布并修复本地版本。冲突文件备份在版本目录的.rdi/update-backups/"} else {"已发布并安装本地版本"});
    Ok(())
}

#[derive(serde::Deserialize)]
struct Detail {
    #[serde(rename = "_id")]
    id: String,
    versions: Vec<Build>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Build {
    name: String,
    status: String,
    publication_id: Option<String>,
}

fn wait_for_build(
    deps: &Deps, ctx: &crate::tasks::Context, id: &str, record: &mut Publication,
    mut confirmed: impl FnMut(), marker: &Path,
) -> Result<pack_install::manifest::InstallSnapshot> {
    use std::time::Duration;
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let changed = "广场版本已变化或缺少发布标识，已停止自动同步，请从广场确认安装或修复";
    loop {
        ctx.cancel.check()?;
        let detail: Detail = deps.runtime.block_on(crate::download::cancellable(&ctx.cancel,
            deps.server.get(&format!("/modpack/{id}/detail"))))?;
        anyhow::ensure!(detail.id == id, "整合包编号与发布记录不一致");
        let build = detail.versions.iter().find(|v| v.name == record.version)
            .context(if record.modpack_id.is_some() {"此版本已从广场删除"} else {publish::UNCONFIRMED})?;
        anyhow::ensure!(build.publication_id.as_ref() == Some(&record.publication_id), changed);
        if record.modpack_id.is_none() {
            record.modpack_id = Some(id.into());
            confirmed();
            ctx.step(1);
            ctx.publication(record.status("waiting", "wait_for_build"));
            pack_install::tx::atomic(marker, record)?;
        }
        match build.status.as_str() {
            "OK" => break,
            "FAIL" => bail!("已发布，广场构建失败，请先重新构建"),
            "WAIT" | "BUILDING" => {
                anyhow::ensure!(std::time::Instant::now() < deadline, "已发布，等待广场构建完成，请稍后重试本地同步");
                ctx.progress("已发布，等待广场构建完成", None);
                deps.runtime.block_on(crate::download::cancellable(&ctx.cancel, async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Ok(())
                }))?;
            }
            other => bail!("未知构建状态 {other}"),
        }
    }
    let snap = pack_install::snapshot(deps, id, &record.version)?;
    anyhow::ensure!(snap.publication_id.as_ref() == Some(&record.publication_id)
        && record.install_revision.as_ref().is_none_or(|r| r == &snap.install_revision), changed);
    Ok(snap)
}

#[cfg(test)]
pub(crate) fn restored_for_test(deps: &Deps, pack: &str, version: &str, publication: &str) -> (Drafts, String, Needs) {
    let root = deps.store.root.parent().unwrap().join("pack-proc");
    let drafts = Drafts::new(root.clone());
    let id = drafts.insert_read(super::drafts_tests::loaded("neoforge", vec![], false), &deps.store.root);
    drafts.with(&id, |draft| {
        draft.form.name = "测试包".into();
        draft.form.version = version.into();
        draft.summary.mc_version = "V211".into();
        draft.update = Some(super::api::Target {
            id: pack.into(), name: draft.form.name.clone(), categories: vec![], icon: String::new(), info: String::new(),
        });
        let src = draft.work_dir.join("pack-source");
        std::fs::create_dir(&src)?;
        draft.pack.as_mut().unwrap().loaded.source_dir = src;
        draft.dirty = true;
        Drafts::checkpoint(draft);
        pack_install::tx::atomic(&draft.work_dir.join("publication.json"), &Publication {
            publication_id: publication.into(), version: version.into(), modpack_id: None, install_revision: None,
        })
    }).unwrap();
    drop(drafts);
    let restored = Drafts::new(root);
    restored.restore(&deps.store.root);
    let needs = Needs {
        api: crate::api::Client::for_test(deps.server.clone(), "tester", "tester"),
        deps: deps.clone(), runtime_dir: PathBuf::new(), tools: PathBuf::new(),
    };
    (restored, id, needs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiver_cannot_interrupt_a_test_or_mark_it_as_passed() {
        use super::super::testrun::Target;
        let dir = crate::test_dir::TestDir::new("skip-test");
        let drafts = Drafts::new(dir.join("root"));
        for v2 in [false, true] {
            let id = drafts.insert_read(super::super::drafts_tests::loaded("neoforge", vec![], false), &dir.join("cache"));
            let (form, tests) = drafts.with(&id, |draft| {
                if v2 {
                    draft.v2 = Some(super::super::v2::State::new(rdi_modpack::Target::NewVersion {
                        modpack_id: uuid::Uuid::now_v7(),
                    }));
                }
                Ok((draft.form_state(), draft.tests.clone()))
            }).unwrap();
            let run = tests.begin(Target::Join, "test".into()).unwrap();
            assert!(drafts.take(&id, &form, None, true).is_err());
            tests.end(Target::Join, run, None, Some("failed".into()));
            assert!(drafts.take(&id, &form, None, false).is_err());
            let draft = drafts.take(&id, &form, None, true).unwrap();
            assert_eq!(draft.tests.state(Target::Join).error.as_deref(), Some("failed"));
            if v2 {
                assert!(draft.v2.unwrap().test.is_none());
            }
        }
    }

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

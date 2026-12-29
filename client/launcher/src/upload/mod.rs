//! M4 of `LAUNCHER-MCP-PLAN.md`: modpack upload in Rust, the port of Kotlin
//! `ModpackUploadViewModel`, `ModpackProcessor`, `ModpackUploadService` and `ModpackTestSession`,
//! in the stages of the plan's "M4 design". No Slint types: the launcher MCP is its only caller
//! (the Slint launcher has no upload screen by owner decision).
//!
//! Stage A1: the draft rules, the first look at a pack (`source`) and the server checks before
//! upload (`api`). A2 to A4: the pack readers, the archive builder and the encoders. A5a: the
//! drafts of the MCP tools (`drafts`), which wire the readers. A5b to A5d: publishing
//! (`publish`), the local install (`pack_install::install_published`) and the upload task (`submit`).
//! A6: the client and server test runs (`testrun` for folders and line rules, `tester` for the
//! processes), with the test server of `mc_install::server`.
pub mod analyze;
pub mod v2;
mod bytecode;
pub mod api;
pub mod draft;
pub mod drafts;
mod diagnostics;
mod exceptions;
pub mod files;
mod history;
mod sides;
pub mod archive;
pub mod jar_meta;
pub mod join;
pub mod manifest;
pub mod media;
pub mod mods;
pub mod platform;
pub mod policy;
pub mod prepare;
pub mod publish;
pub mod reader;
pub mod server_pack;
pub mod source;
pub mod submit;
pub mod tester;
pub mod testrun;
mod animation;
mod wav;
#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod drafts_tests;
#[cfg(test)]
mod join_tests;
#[cfg(test)]
mod manifest_tests;
#[cfg(test)]
mod prepare_tests;
#[cfg(test)]
mod publish_tests;
#[cfg(test)]
mod reader_tests;
#[cfg(test)]
mod server_pack_tests;
#[cfg(test)]
mod tester_tests;
#[cfg(test)]
mod testrun_tests;
#[cfg(test)]
mod tests;

use anyhow::Result;
use rdi_modpack::Source;

/// What `modpack_upload_draft_manage action=create` reports.
#[derive(Debug)]
pub struct Check {
    pub summary: source::Summary,
    pub v2_target: Option<rdi_modpack::Target>,
    /// The draft after the pack and the update target filled what the caller left out.
    pub draft: draft::Draft,
    pub update: Option<api::Target>,
    pub problems: Vec<String>,
    /// `None` when problems kept it from running.
    pub preflight: Option<Result<(), String>>,
}

/// The caller's fields; empty ones are filled as the Kotlin page fills them.
#[derive(Clone, Debug, Default)]
pub struct Request {
    pub path: std::path::PathBuf,
    pub source: Option<Source>,
    pub draft: draft::Draft,
    pub update_modpack_id: Option<String>,
    pub confirmed_new: bool,
}

/// `loadClientPack` up to the draft, then `submitUpload` up to the preflight, uploading nothing.
pub async fn check(api: &crate::api::Client, request: Request) -> Result<Check> {
    let path = request.path.clone();
    let summary = tokio::task::spawn_blocking(move || source::summary(&path))
        .await
        .map_err(|error| anyhow::anyhow!("读取整合包失败: {error}"))?
        .map_err(|error| anyhow::anyhow!("读取整合包失败：{error:#}"))?;
    let mut draft = request.draft;
    let fill = |value: &mut String, default: &str| {
        if value.trim().is_empty() {
            *value = default.to_owned();
        }
    };
    fill(&mut draft.name, &summary.name);
    draft.name = draft.name.trim().to_owned();
    fill(&mut draft.version, &summary.version);
    draft.version = draft::version_name(draft.version.trim());
    if let Some(target) = v2::target(&summary, &draft.name, request.update_modpack_id.as_deref(), request.source)? {
        let update = request.update_modpack_id.map(|id| api::Target {
            id, name: draft.name.clone(), categories: Vec::new(), icon: String::new(), info: String::new(),
        });
        let (problems, preflight) = v2_check(api, &draft, &target).await;
        return Ok(Check { summary, v2_target: Some(target), draft, update, problems, preflight });
    }
    let id = match request.update_modpack_id {
        Some(id) => Some(id),
        None => api::match_plaza(api, &draft.name, request.confirmed_new).await?,
    };
    let update = match id {
        Some(id) => Some(api::target(api, &id, &summary, &draft.version).await?),
        None => None,
    };
    if let Some(target) = &update {
        target.apply_metadata(&mut draft);
    }
    let (problems, preflight) = validate(api, &draft, &summary, update.as_ref()).await;
    Ok(Check { summary, v2_target: None, draft, update, problems, preflight })
}

/// `validateModpackUploadDraft`, then, when nothing is wrong, the icon check of a new pack and
/// `POST modpack/preflight` (`submitUpload` up to the queue).
pub async fn validate(api: &crate::api::Client, draft: &draft::Draft, summary: &source::Summary, update: Option<&api::Target>) -> (Vec<String>, Option<Result<(), String>>) {
    let problems = draft::problems(draft, update.is_some());
    if !problems.is_empty() {
        return (problems, None);
    }
    let checked = async {
        if update.is_none() {
            draft::icon_is_image(&api.public_http(), &draft.icon_url).await.map_err(|error| format!("验证图标链接失败：{error}"))?;
        }
        api::preflight(api, draft, &summary.mc_version, &summary.loader, update.map(|t| t.id.as_str()))
            .await
            .map_err(|error| format!("上传检查失败：{error:#}"))
    };
    (problems, Some(checked.await))
}

async fn v2_check(api: &crate::api::Client, form: &draft::Draft, target: &rdi_modpack::Target) -> (Vec<String>, Option<Result<(), String>>) {
    let problems = draft::problems(form, true);
    if !problems.is_empty() {
        return (problems, None);
    }
    match crate::modpack_v2::check_target(api, target, &form.version).await {
        Ok(rdi_modpack::TargetCheck::Available) => (problems, Some(Ok(()))),
        Ok(rdi_modpack::TargetCheck::RevisionRequired) => (vec![v2::CHOOSE_REVISION.into()], None),
        Err(error) => (problems, Some(Err(format!("{error:#}")))),
    }
}

/// Form fields an edit changes; `None` keeps a field.
#[derive(Clone, Debug, Default)]
pub struct FormChange {
    pub source: Option<Source>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub categories: Option<Vec<String>>,
    pub icon_url: Option<String>,
    pub source_url: Option<String>,
    pub info: Option<String>,
}

impl FormChange {
    pub fn is_empty(&self) -> bool {
        self.source.is_none() && self.version.is_none() && self.source_url.is_none() && !self.changes_new_metadata()
    }

    fn changes_new_metadata(&self) -> bool {
        self.name.is_some() || self.categories.is_some() || self.icon_url.is_some() || self.info.is_some()
    }

    /// `updateDraft` and `updateVersionName`. A new version keeps the pack's name, categories,
    /// icon and introduction, as the page shows them read only.
    pub fn apply(&self, form: &mut draft::Draft, update: bool) {
        if let Some(version) = &self.version {
            form.version = draft::version_name(version.trim());
        }
        if let Some(source) = &self.source_url {
            form.source_url = source.trim().to_owned();
        }
        if update {
            return;
        }
        if let Some(name) = &self.name {
            form.name = name.trim().to_owned();
        }
        if let Some(categories) = &self.categories {
            form.categories = categories.clone();
        }
        if let Some(icon) = &self.icon_url {
            form.icon_url = icon.trim().to_owned();
        }
        if let Some(info) = &self.info {
            form.info = info.trim().to_owned();
        }
    }
}

#[derive(Debug)]
pub enum TargetChange {
    Keep,
    /// The player has confirmed a separate new pack.
    New,
    Update(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormState {
    pub source: Source,
    pub form: draft::Draft,
    pub update: Option<api::Target>,
    /// The first-publication form saved when the player chose an update target.
    pub new_form: Option<draft::Draft>,
}

#[derive(Debug)]
pub struct PreparedForm {
    pub state: FormState,
    pub v2_target: Option<rdi_modpack::Target>,
    pub problems: Vec<String>,
    pub preflight: Option<Result<(), String>>,
}

/// Prepare the replacement from a snapshot so the caller can commit it after checking that
/// the draft still matches the snapshot.
pub async fn prepare_form(
    api: &crate::api::Client,
    summary: &source::Summary,
    current: &FormState,
    change: &FormChange,
    target: TargetChange,
) -> Result<PreparedForm> {
    let mut state = current.clone();
    if matches!(&target, TargetChange::New) && state.update.take().is_some() {
        let mut form = state.new_form.take().unwrap_or_else(|| draft::Draft {
            name: summary.name.trim().to_owned(),
            ..Default::default()
        });
        form.version = state.form.version;
        form.source_url = state.form.source_url;
        state.form = form;
    }

    let updating = state.update.is_some() || matches!(&target, TargetChange::Update(_));
    anyhow::ensure!(!updating || !change.changes_new_metadata(),
        "上传新版本时请通过modpack_release_manage action=edit_info修改整合包的args.name、args.categories、args.icon_url或args.info");
    change.apply(&mut state.form, updating);

    let switching = !matches!(&target, TargetChange::Keep);
    if switching {
        state.form.version = draft::version_name(state.form.version.trim());
        anyhow::ensure!(!state.form.version.is_empty(), "版本号不能为空");
    }
    let id = match &target {
        TargetChange::Keep => state.update.as_ref().map(|t| t.id.as_str()),
        TargetChange::New => None,
        TargetChange::Update(id) => Some(id.as_str()),
    };
    // Keep an explicit V2 choice across edits. A V1 target can never opt a draft into V2.
    state.source = change.source.unwrap_or_else(|| match &target {
        TargetChange::Update(id) if id.len() == 24 => Source::V1,
        _ => current.source,
    });
    anyhow::ensure!(switching || state.source == current.source,
        "切换上传系统时请同时指定args.update_modpack_id或args.confirmed_new=true");
    if let Some(v2) = v2::target(summary, &state.form.name, id, Some(state.source))? {
        if let TargetChange::Update(id) = target {
            if state.update.is_none() {
                state.new_form = Some(current.form.clone());
            }
            state.update = Some(api::Target {
                id, name: state.form.name.clone(), categories: Vec::new(), icon: String::new(), info: String::new(),
            });
        }
        let (problems, preflight) = v2_check(api, &state.form, &v2).await;
        if let Some(Err(error)) = &preflight {
            anyhow::bail!("{error}");
        }
        return Ok(PreparedForm { state, v2_target: Some(v2), problems, preflight });
    }
    match target {
        TargetChange::Keep => {}
        TargetChange::New => api::check_new_name(api, &state.form.name).await?,
        TargetChange::Update(id) => {
            let update = api::target(api, &id, summary, &state.form.version).await?;
            if state.update.is_none() {
                state.new_form = Some(current.form.clone());
            }
            update.apply_metadata(&mut state.form);
            state.update = Some(update);
        }
    }

    let (problems, preflight) = validate(api, &state.form, summary, state.update.as_ref()).await;
    if switching {
        if state.update.is_some() && !problems.is_empty() {
            anyhow::bail!("{}", problems.join("\n"));
        }
        if let Some(Err(error)) = &preflight {
            anyhow::bail!("{error}");
        }
    }
    Ok(PreparedForm { state, v2_target: None, problems, preflight })
}

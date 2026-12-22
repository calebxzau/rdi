//! Write-ahead log for cross-version upgrades. All paths are derived, never trusted from JSON.
use super::{
    diff::{data, safe},
    *,
};
use crate::{
    pack_options,
    play::{Sessions, recovery},
};
use serde::{Deserialize, Serialize};
use std::fs;

pub(super) const MARKER: &str = ".rdi/tx-commit.marker";
const RETIRED: &str = ".rdi/retired.json";
pub(super) const LOGS: &str = ".rdi-tx";

pub(crate) fn atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().context("缺少记录目录")?;
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!("{}.tmp", uuid::Uuid::now_v7()));
    let file = fs::File::create_new(&temp)?;
    serde_json::to_writer(&file, value)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

pub(super) fn validate_id(id: &str) -> Result<(String, String)> {
    let (pack, ver) = crate::local_packs::remote_name(id).context("恢复记录的整合包编号无效")?;
    check_ids(&pack, &ver)?;
    ensure!(version_id(&pack, &ver) == id, "恢复记录版本无效");
    Ok((pack, ver))
}

pub(super) fn validate_tx(tx: &str) -> Result<()> {
    let uuid = uuid::Uuid::parse_str(tx)?;
    ensure!(uuid.get_version_num() == 7 && uuid.to_string() == tx, "恢复编号无效");
    Ok(())
}

pub(super) fn checkpoint(_name: &str) {
    #[cfg(test)]
    if std::env::var("RDI_TX_CRASH_TEST").as_deref() == Ok(_name)
        && std::thread::current().name().is_some_and(|s| s.ends_with("crash_child"))
    {
        std::process::exit(81);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
enum Phase {
    Prepared,
    MovingUserData,
    SwappingTarget,
    RollingBack,
    PostCommit,
    Completed,
    ManualUnlock,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PostCommit {
    launch_options_cloned: bool,
    old_dir_retired: bool,
    old_dir_trashed: bool,
    old_launch_options_deleted: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Upgrade {
    schema_version: u8,
    tx_id: String,
    install_revision: String,
    old_version_id: String,
    new_version_id: String,
    launch_options_snapshot: Option<pack_options::Record>,
    moves: Vec<String>,
    replace: bool,
    #[serde(default)]
    remaining: Option<diff::Tree>,
    #[serde(default)]
    installed: Option<diff::Tree>,
    phase: Phase,
    post_commit: PostCommit,
    blocked_reason: Option<String>,
}

fn relocate(from: &Path, to: &Path, label: &str) -> Result<()> {
    fs::create_dir_all(to.parent().context("目录无效")?)?;
    require_absent(to)?;
    checkpoint(&format!("before-{label}"));
    fs::rename(from, to).with_context(|| format!("无法移动 {} 到 {}", from.display(), to.display()))?;
    checkpoint(&format!("after-{label}"));
    Ok(())
}

fn marker(root: &Path, tx: &str) -> Result<bool> {
    let file = safe(root, MARKER)?;
    Ok(file.try_exists()? && fs::read_to_string(file)? == tx)
}
fn delete_if_exists(file: &Path) -> Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

impl Upgrade {
    fn log(&self, root: &Path) -> Result<PathBuf> {
        safe(root, &format!("{LOGS}/tx-{}.json", self.tx_id))
    }
    fn stage(&self, root: &Path) -> Result<PathBuf> {
        safe(root, &format!(".installing-{}-{}", self.new_version_id, self.tx_id))
    }
    fn old(&self, root: &Path) -> Result<PathBuf> {
        safe(root, &self.old_version_id)
    }
    fn target(&self, root: &Path) -> Result<PathBuf> {
        safe(root, &self.new_version_id)
    }
    fn retired(&self, root: &Path) -> Result<PathBuf> {
        safe(root, &format!(".rdi-retired/{}-{}", self.old_version_id, self.tx_id))
    }
    fn ids(&self) -> [&str; 2] {
        [&self.old_version_id, &self.new_version_id]
    }
    fn validate(&self, root: &Path, file: &Path) -> Result<()> {
        validate_tx(&self.tx_id)?;
        let (id, old) = validate_id(&self.old_version_id)?;
        let (other, new) = validate_id(&self.new_version_id)?;
        ensure!(
            self.schema_version == 1 && id == other && old.to_lowercase() != new.to_lowercase() && self.log(root)? == file,
            "恢复记录不匹配"
        );
        crate::digests::Digest::new(Algorithm::Sha1, &self.install_revision)?;
        ensure!(
            self.launch_options_snapshot
                .as_ref()
                .is_none_or(|r| r.version_id == self.old_version_id),
            "启动参数记录不匹配"
        );
        manifest::check_paths(self.moves.iter().map(String::as_str))?;
        ensure!(
            self.moves.is_empty() || self.replace && self.moves.iter().all(|p| diff::movable(p)),
            "存档迁移记录无效"
        );
        let p = &self.post_commit;
        ensure!(
            (!p.old_dir_retired || p.launch_options_cloned && self.replace)
                && (!p.old_dir_trashed || p.old_dir_retired)
                && (!p.old_launch_options_deleted || p.old_dir_retired)
                && (self.phase != Phase::Completed || p.launch_options_cloned && (!self.replace || p.old_launch_options_deleted)),
            "恢复进度无效"
        );
        Ok(())
    }
    fn save(&self, root: &Path) -> Result<()> {
        atomic(&self.log(root)?, self)
    }
    fn phase(&mut self, root: &Path, phase: Phase) -> Result<()> {
        self.phase = phase;
        self.save(root)?;
        checkpoint(&format!("{phase:?}"));
        Ok(())
    }
    fn run(&mut self, root: &Path) -> Result<()> {
        let old = self.old(root)?;
        let stage = self.stage(root)?;
        let target = self.target(root)?;
        self.phase(root, Phase::MovingUserData)?;
        for (i, p) in self.moves.iter().enumerate() {
            relocate(&safe(&old, p)?, &safe(&stage, p)?, &format!("move-{i}"))?;
        }
        require_absent(&target)?;
        self.phase(root, Phase::SwappingTarget)?;
        relocate(&stage, &target, "swap")?;
        self.phase(root, Phase::PostCommit)?;
        self.finish(root)
    }
    fn rollback(&mut self, root: &Path) -> Result<()> {
        let old = self.old(root)?;
        let stage = self.stage(root)?;
        ensure!(old.is_dir(), "找不到旧版本，已保留恢复文件");
        if stage.try_exists()? {
            ensure!(marker(&stage, &self.tx_id)?, "暂存目录无法确认");
        }
        for (i, p) in self.moves.iter().enumerate().rev() {
            let src = safe(&old, p)?;
            let dst = safe(&stage, p)?;
            match (src.try_exists()?, dst.try_exists()?) {
                (true, false) if src.is_dir() => (),
                (false, true) if dst.is_dir() => relocate(&dst, &src, &format!("undo-{i}"))?,
                _ => anyhow::bail!("无法确认个人文件位置 {p}，请核对两个目录"),
            }
        }
        // Every move is back. Prepared cleanup is safe even if interrupted halfway.
        self.phase(root, Phase::Prepared)?;
        self.discard(root)
    }
    fn discard(&self, root: &Path) -> Result<()> {
        let stage = self.stage(root)?;
        for p in &self.moves {
            ensure!(
                safe(&self.old(root)?, p)?.is_dir() && !safe(&stage, p)?.try_exists()?,
                "个人文件尚未迁回"
            );
        }
        remove_tree(&stage)?;
        delete_if_exists(&self.log(root)?)
    }
    fn finish(&mut self, root: &Path) -> Result<()> {
        let target = self.target(root)?;
        let db = crate::data_db::path(data(root)?);
        ensure!(target.is_dir() && marker(&target, &self.tx_id)?, "无法确认新版安装结果");
        let (id, v) = validate_id(&self.new_version_id)?;
        let base = diff::exact(&target, &id, &v)?.context("新版安装记录丢失")?;
        ensure!(base.install_revision == self.install_revision, "新版安装记录已变化");
        for p in &self.moves {
            ensure!(safe(&target, p)?.is_dir(), "新版缺少个人文件 {p}");
        }
        if !self.post_commit.launch_options_cloned {
            pack_options::clone_options(&db, &self.launch_options_snapshot, &self.new_version_id)?;
            checkpoint("cloned");
            self.post_commit.launch_options_cloned = true;
            self.save(root)?;
        }
        if self.replace {
            let old = self.old(root)?;
            let retired = self.retired(root)?;
            let original = old.clone();
            let verify = |path: &Path| -> Result<()> {
                ensure!(
                    Some(&diff::inventory(&target, &Default::default())?) == self.installed.as_ref(),
                    "新版内容已变化，已暂停回收"
                );
                ensure!(
                    Some(&diff::inventory(path, &Default::default())?) == self.remaining.as_ref(),
                    "旧版内容已变化，已暂停回收"
                );
                ensure!(diff::markings(root, &original)?.is_empty(), "旧版正在导入存档");
                Ok(())
            };
            ensure!(!(old.try_exists()? && retired.try_exists()?), "旧版与退役目录同时存在");
            if !old.try_exists()? && !retired.try_exists()? {
                ensure!(
                    Some(&diff::inventory(&target, &Default::default())?) == self.installed.as_ref(),
                    "新版内容已变化，暂停回收"
                );
            }
            if old.try_exists()? {
                verify(&old)?;
            } else if retired.try_exists()? {
                verify(&retired)?;
            }
            if !self.post_commit.old_dir_retired {
                match (old.try_exists()?, retired.try_exists()?) {
                    (true, false) => {
                        let (_, v) = validate_id(&self.old_version_id)?;
                        ensure!(
                            diff::exact(&old, &id, &v)?.is_some() && diff::markings(root, &old)?.is_empty(),
                            "旧版记录有变化，已暂停清理"
                        );
                        for p in &self.moves {
                            require_absent(&safe(&old, p)?)?;
                        }
                        relocate(&old, &retired, "retire")?;
                    }
                    (false, true) if retired.is_dir() => (),
                    _ => anyhow::bail!("无法确认旧版目录位置"),
                }
                self.post_commit.old_dir_retired = true;
                self.save(root)?;
                checkpoint("retired");
            }
            if !self.post_commit.old_dir_trashed {
                let path = if retired.try_exists()? {
                    retired
                } else {
                    if old.try_exists()? {
                        ensure!(
                            serde_json::from_slice::<String>(&fs::read(safe(&old, RETIRED)?)?)? == self.tx_id,
                            "旧版停用标记无效"
                        );
                    }
                    old
                };
                if path.try_exists()? {
                    ensure!(!self.old(root)?.try_exists()?, "旧版目录重新出现，暂停回收");
                    verify(&path)?;
                    #[cfg(not(test))]
                    let result = trash::delete(&path);
                    #[cfg(test)]
                    let result: Result<()> = Err(anyhow::anyhow!("模拟回收站不可用"));
                    if let Err(error) = result {
                        tracing::warn!(%error,path=%path.display(),"旧版本未移入回收站，文件已保留");
                    }
                }
                checkpoint("trash");
                self.post_commit.old_dir_trashed = !path.try_exists()?;
                self.save(root)?;
            }
            if !self.post_commit.old_launch_options_deleted {
                pack_options::forget(&db, &self.old_version_id)?;
                checkpoint("forgot");
                self.post_commit.old_launch_options_deleted = true;
                self.save(root)?;
            }
        }
        self.phase(root, Phase::Completed)?;
        self.cleanup(root)
    }
    fn cleanup(&self, root: &Path) -> Result<()> {
        let target = self.target(root)?;
        let file = safe(&target, MARKER)?;
        if file.try_exists()? {
            ensure!(marker(&target, &self.tx_id)?, "新版安装标记不匹配");
            delete_if_exists(&file)?;
        }
        checkpoint("marker-removed");
        delete_if_exists(&self.log(root)?)
    }
    fn resume(&mut self, root: &Path) -> Result<()> {
        match self.phase {
            Phase::Prepared => self.discard(root),
            Phase::MovingUserData | Phase::RollingBack => {
                self.phase(root, Phase::RollingBack)?;
                self.rollback(root)
            }
            Phase::SwappingTarget => {
                if marker(&self.target(root)?, &self.tx_id)? {
                    self.phase(root, Phase::PostCommit)?;
                    self.finish(root)
                } else {
                    self.phase(root, Phase::RollingBack)?;
                    self.rollback(root)
                }
            }
            Phase::PostCommit => self.finish(root),
            Phase::Completed => self.cleanup(root),
            Phase::ManualUnlock => self.unlock(root),
        }
    }
    fn unlock(&mut self, root: &Path) -> Result<()> {
        ensure!(
            !matches!(self.phase, Phase::PostCommit | Phase::Completed) && !marker(&self.target(root)?, &self.tx_id)?,
            "新版已经安装，请重试恢复"
        );
        self.phase(root, Phase::ManualUnlock)?;
        let stage = self.stage(root)?;
        let rescue = safe(root, &format!(".rdi-recovery/{}", self.tx_id))?;
        if stage.try_exists()? {
            relocate(&stage, &rescue, "manual")?;
        }
        ensure!(rescue.is_dir(), "没有找到可保留的现场，无法解锁");
        let log = self.log(root)?;
        relocate(&log, &safe(root, &format!("{LOGS}/resolved/tx-{}.json", self.tx_id))?, "archive")
    }
}

pub(super) fn commit(deps: &Deps, plan: &Plan, decisions: &diff::Decisions, tx: &str, cancel: &tasks::Cancellation) -> Result<()> {
    let _lock = COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let root = &deps.versions;
    let old = version_id(&plan.modpack_id, plan.update.from_version.as_ref().context("未选择旧版本")?);
    let options = pack_options::snapshot_row(&crate::data_db::path(data(root)?), &old)?;
    let mut op = Upgrade {
        schema_version: 1,
        tx_id: tx.into(),
        install_revision: plan.snapshot.as_ref().unwrap().install_revision.clone(),
        old_version_id: old,
        new_version_id: version_id(&plan.modpack_id, &plan.version),
        moves: decisions.moves.clone(),
        replace: plan.update.remove_old_version,
        remaining: None,
        installed: None,
        launch_options_snapshot: options,
        phase: Phase::Prepared,
        post_commit: Default::default(),
        blocked_reason: None,
    };
    op.validate(root, &op.log(root)?)?;
    require_absent(&op.target(root)?)?;
    let stage = op.stage(root)?;
    if op.replace {
        ensure!(diff::markings(root, &op.old(root)?)?.is_empty(), "旧版本仍有正在导入的存档");
        fs::create_dir_all(safe(&stage, "saves")?)?;
        for p in &op.moves {
            require_absent(&safe(&stage, p)?)?;
        }
    }
    let marker = safe(&stage, MARKER)?;
    fs::write(&marker, tx)?;
    fs::File::options().write(true).open(marker)?.sync_all()?;
    cancel.check()?;
    if op.replace {
        let before = decisions.source_tree.as_ref().context("缺少旧版文件清单")?;
        ensure!(&diff::inventory(&op.old(root)?, cancel)? == before, "旧版文件已变化，请重新更新");
        let mut installed = diff::inventory(&stage, cancel)?;
        let mut remaining = diff::Tree::new();
        for (path, hash) in before {
            if op.moves.iter().any(|p| Path::new(path).starts_with(p)) {
                ensure!(installed.insert(path.clone(), hash.clone()).is_none(), "迁移路径冲突");
            } else {
                remaining.insert(path.clone(), hash.clone());
            }
        }
        op.remaining = Some(remaining);
        op.installed = Some(installed);
    }
    deps.sessions.block_versions(&op.ids(), tx, "正在完成更新")?;
    if let Err(e) = op.phase(root, Phase::Prepared) {
        if matches!(op.log(root)?.try_exists(), Ok(false)) {
            deps.sessions.clear_blocks(tx);
        }
        return Err(e);
    }
    if let Err(error) = op.run(root) {
        if matches!(op.phase, Phase::MovingUserData | Phase::SwappingTarget)
            && !marker_present(root, &op)
            && op.phase(root, Phase::RollingBack).and_then(|_| op.rollback(root)).is_ok()
        {
            deps.sessions.clear_blocks(tx);
            return Err(error);
        }
        op.blocked_reason = Some(format!("{error:#}"));
        deps.sessions.block_versions(&op.ids(), tx, &format!("{error:#}"))?;
        op.save(root)?;
        return Err(error);
    }
    deps.sessions.clear_blocks(tx);
    Ok(())
}

fn marker_present(root: &Path, op: &Upgrade) -> bool {
    op.target(root).and_then(|p| marker(&p, &op.tx_id)).unwrap_or(true)
}

enum Pending {
    Upgrade(Upgrade),
    Repair(repair::Repair),
}
impl Pending {
    fn ids(&self) -> Vec<&str> {
        match self {
            Self::Upgrade(t) => t.ids().to_vec(),
            Self::Repair(t) => vec![&t.version_id],
        }
    }
    fn tx(&self) -> &str {
        match self {
            Self::Upgrade(t) => &t.tx_id,
            Self::Repair(t) => &t.tx_id,
        }
    }
}

fn pending(root: &Path) -> Result<Vec<Pending>> {
    let mut logs = vec![];
    let dir = safe(root, LOGS)?;
    if !dir.try_exists()? {
        return Ok(logs);
    }
    let mut versions = HashSet::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().into_string().map_err(|_| anyhow::anyhow!("恢复记录文件名无效"))?;
        if name == "resolved" || name.ends_with(".tmp") {
            continue;
        }
        let path = safe(root, &format!("{LOGS}/{name}"))?;
        let file = fs::File::open(&path)?;
        let log = if name.starts_with("tx-") {
            let t: Upgrade = serde_json::from_reader(file)?;
            t.validate(root, &path)?;
            Pending::Upgrade(t)
        } else {
            let t: repair::Repair = serde_json::from_reader(file)?;
            t.validate(root, &path)?;
            Pending::Repair(t)
        };
        ensure!(log.ids().iter().all(|id| versions.insert(id.to_lowercase())), "恢复记录冲突");
        logs.push(log);
    }
    Ok(logs)
}

#[derive(Default, Debug)]
pub(crate) struct Report {
    pub refetch: Option<String>,
    pub issues: Vec<(String, String, bool)>,
    pub message: String,
    pub unlock: Option<String>,
}
fn preserve_legacy(root: &Path) -> Result<usize> {
    let mut count = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(".replaced-") {
            continue;
        }
        let path = safe(root, &name)?;
        if path.is_dir()
            && ["saves", "screenshots", "options.txt", "journeymap", "xaero"]
                .iter()
                .any(|p| path.join(p).exists())
        {
            relocate(&path, &safe(root, &format!(".rdi-recovery/legacy-{name}"))?, "legacy")?;
        }
        count += 1;
    }
    Ok(count)
}

/// Strict first pass over *all* journals before considering any destructive action.
pub(crate) fn recover(root: &Path, sessions: &Sessions, unlock: Option<&str>) -> Report {
    let _lock = COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut report = Report::default();
    let result = (|| -> Result<()> {
        let logs = pending(root)?;
        let mut repair_failed = HashSet::new();
        for log in &logs {
            sessions.block_versions(&log.ids(), log.tx(), "上次更新未完成")?;
        }
        let games = recovery::read_strict(&data(root)?.join("running_games.json"))?;
        let mut running = HashSet::new();
        for game in games {
            if recovery::running(&game)? {
                running.insert(game.version_id.to_lowercase());
            }
        }
        ensure!(!sessions.frozen(), "请核对记录并重新启动启动器");
        for mut log in logs {
            let id = log.tx().to_string();
            let ids = log.ids();
            let description = ids.join(" → ");
            if unlock.is_some_and(|requested| requested != id) {
                report.issues.push((id, format!("{description} 等待恢复，请重试"), false));
                continue;
            }
            let lease = if ids.iter().any(|i| running.contains(&i.to_lowercase())) {
                Err(anyhow::anyhow!("请先退出游戏"))
            } else {
                sessions.reserve_recovery(&ids, &id)
            };
            match lease {
                Err(e) => {
                    report.issues.push((id, format!("{} 等待恢复，{e}", ids.join(" → ")), false));
                    continue;
                }
                Ok(_lease) => {
                    let result = match &mut log {
                        Pending::Upgrade(t) if t.replace && !REPLACEMENT_ENABLED => {
                            Err(anyhow::anyhow!("旧版回收已暂停，文件和恢复记录已保留"))
                        }
                        Pending::Upgrade(t) if unlock == Some(&id) => t.unlock(root),
                        Pending::Upgrade(t) => t.resume(root),
                        Pending::Repair(t) => t.resume(root, &Default::default()),
                    };
                    if let Err(error) = result {
                        let reason = format!("{error:#}");
                        if matches!(log, Pending::Repair(_)) {
                            repair_failed.insert(id.clone());
                        }
                        sessions.block_versions(&log.ids(), &id, &reason)?;
                        let message = format!("{description} 恢复未完成，{reason}");
                        let mut can_unlock = false;
                        tracing::error!(%id,%reason,"整合包恢复失败");
                        if let Pending::Upgrade(t) = &mut log {
                            if !t.replace || REPLACEMENT_ENABLED {
                                t.blocked_reason = Some(reason);
                                t.save(root)?;
                            }
                            if (!t.replace || REPLACEMENT_ENABLED)
                                && !marker_present(root, t)
                                && !matches!(t.phase, Phase::PostCommit | Phase::Completed)
                            {
                                can_unlock = true;
                            }
                        }
                        report.issues.push((id, message, can_unlock));
                    } else {
                        sessions.clear_blocks(&id);
                    }
                }
            }
        }
        report.issues.sort_by_key(|(id, _, can_unlock)| (!*can_unlock, id.clone()));
        if let Some((id, message, can_unlock)) = report.issues.first() {
            report.message = message.clone();
            report.unlock = can_unlock.then(|| id.clone());
            report.refetch = repair_failed.contains(id).then(|| id.clone());
            if report.issues.len() > 1 {
                report.message.push_str(&format!("（另有{}项待恢复）", report.issues.len() - 1));
            }
        }
        if root.try_exists()? && running.is_empty() && unlock.is_none() && report.message.is_empty() {
            match preserve_legacy(root) {
                Ok(n) if n > 0 => report.message = format!("发现{n}份旧版文件，请检查整合包目录下的.rdi-recovery"),
                Err(error) => report.message = format!("旧版文件已保留，请检查整合包目录，{error}"),
                _ => (),
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        sessions.freeze();
        report.message = format!("运行或更新记录异常，已暂停整合包操作。请退出所有游戏，检查记录后重启启动器，{error:#}");
        report.unlock = None;
        report.refetch = None;
        tracing::error!("{}", report.message);
    }
    report
}

pub(crate) fn refetch(deps: &Deps, ctx: &Context, id: &str) -> Result<()> {
    let root = &deps.versions;
    let (mut repair, _lease) = {
        let _lock = COMMIT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut logs = pending(root)?;
        let log = logs.drain(..).find(|log| log.tx() == id).context("修复记录已变化，请重新检查")?;
        let Pending::Repair(repair) = log else { anyhow::bail!("仅支持同版本修复") };
        let ids = [&*repair.version_id];
        deps.sessions.block_versions(&ids, id, "请继续修复整合包")?;
        let lease = deps.sessions.reserve_recovery(&ids, id)?;
        for game in recovery::read_strict(&data(root)?.join("running_games.json"))? {
            if game.version_id.eq_ignore_ascii_case(&repair.version_id) {
                ensure!(!recovery::running(&game)?, "请先退出游戏");
            }
        }
        (repair, lease)
    };
    repair.refetch(deps, ctx)?;
    deps.sessions.clear_blocks(id);
    ctx.finish("已重新获取官方文件并完成修复");
    Ok(())
}

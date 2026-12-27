//! Launcher-lifetime task history. Blocking workers publish state; the UI samples it at 34ms.
mod events;
pub(crate) mod mods;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicU8>);
impl Cancellation {
    const ACTIVE: u8 = 0;
    const CANCELLED: u8 = 1;
    const COMMITTED: u8 = 2;

    fn try_cancel(&self) -> bool {
        self.0.compare_exchange(Self::ACTIVE, Self::CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            != Err(Self::COMMITTED)
    }

    pub(crate) fn begin_commit(&self) -> Result<()> {
        ensure!(self.0.compare_exchange(Self::ACTIVE, Self::COMMITTED, Ordering::AcqRel, Ordering::Acquire).is_ok(), "任务已取消或正在提交");
        Ok(())
    }

    pub fn cancel(&self) {
        self.try_cancel();
    }
    pub fn check(&self) -> Result<()> {
        ensure!(!self.cancelled(), "任务已取消");
        Ok(())
    }
    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::CANCELLED
    }
}
#[derive(Clone)]
pub struct Row {
    pub key: String,
    pub title: String,
    pub depth: usize,
    pub group: bool,
    pub expanded: bool,
    pub message: String,
    pub fraction: Option<f32>,
    pub done: bool,
}
enum Registration {
    Running(String),
    Conflict,
}
type Intent = (crate::pack_install::Update, bool);
struct Entry {
    publication: Option<Value>,
    warnings: Vec<String>,
    intent: Option<Intent>,
    events: events::Events,
    id: String,
    title: String,
    dedupe: String,
    status: u8,
    created_at: u64,
    message: String,
    fraction: Option<f32>,
    error: String,
    rows: Vec<Row>,
    mod_rows: Vec<Value>,
    mod_summary: Option<String>,
    /// Shown instead of 安装完成 once the task succeeds (`Context::finish`).
    done_message: Option<String>,
    /// The row that `Context::progress` updates; 0 for single-leaf tasks.
    current: usize,
    cancel: Cancellation,
}
impl Entry {
    fn snapshot(&self) -> Value {
        let overall = if self.status == 2 { Some(1.) } else { self.rows[0].fraction.or(self.fraction) };
        let mut snapshot = json!({"createdAt":self.created_at,"runId":self.id,"title":self.title,"message":self.message,
            "fraction":overall.unwrap_or(-1.),"error":self.error,"terminal":self.status>=2,"status":self.status,
            "rows":self.rows.iter().enumerate().map(|(i,r)| json!({"key":r.key,"title":r.title,"depth":r.depth,
                "group":r.group,"expanded":r.expanded,"detail":r.fraction.map(|f|format!("{}%",(f.clamp(0.,1.)*100.) as u32)).unwrap_or_else(||r.message.clone()),
                "fraction":if r.done {1.} else {r.fraction.unwrap_or(-1.)},
                "status":if r.done {2} else if self.status>=2 && (i==0 || i==self.current) {self.status} else if !r.message.is_empty() {1} else {0}})).collect::<Vec<_>>()});
        snapshot["canCancel"] = json!(self.status < 2 && self.cancel.0.load(Ordering::Acquire) == Cancellation::ACTIVE);
        if let Some(publication) = &self.publication {
            snapshot["publication"] = publication.clone();
        }
        if !self.warnings.is_empty() {
            snapshot["warnings"] = json!(self.warnings);
        }
        if self.status >= 3 {
            snapshot["rows"][self.current]["detail"] = json!(if self.status == 3 { &self.error } else { &self.message });
        }
        if !self.mod_rows.is_empty() {
            let rows = snapshot["rows"].as_array_mut().unwrap();
            if rows.len() == 1 {
                rows.clear();
            }
            rows.splice(0..0, self.mod_rows.iter().cloned());
        } else if let Some(summary) = &self.mod_summary {
            snapshot["rows"][0]["detail"] = json!(summary);
        }
        snapshot
    }
}
#[derive(Clone, Default)]
pub struct Manager(Arc<Mutex<Vec<Entry>>>);
#[derive(Clone)]
pub struct Context {
    manager: Manager,
    id: String,
    pub cancel: Cancellation,
}
impl Context {
    pub(crate) fn publication(&self, value: Value) {
        if let Some(e) = self.manager.0.lock().unwrap().iter_mut().find(|e| e.id == self.id) {
            e.publication = Some(value);
        }
    }

    pub(crate) fn warn(&self, message: String) {
        self.event(message.clone());
        if let Some(e) = self.manager.0.lock().unwrap().iter_mut().find(|e| e.id == self.id) {
            e.warnings.push(message);
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub fn progress(&self, message: impl Into<String>, fraction: Option<f32>) {
        self.set_progress(message.into(), fraction, false);
    }

    /// Publish a sampled progress update to the UI and wake MCP with the same snapshot.
    pub(crate) fn report_progress(&self, message: impl Into<String>, fraction: Option<f32>) {
        self.set_progress(message.into(), fraction, true);
    }

    fn set_progress(&self, message: String, fraction: Option<f32>, notify: bool) {
        let mut entries = self.manager.0.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == self.id && e.status < 2) {
            e.message = message;
            e.fraction = fraction;
            let current = e.current;
            e.rows[current].message = e.message.clone();
            e.rows[current].fraction = fraction;
            if current > 0 {
                // The group row shows the step message with the overall fraction.
                let steps = (e.rows.len() - 1) as f32;
                e.rows[0].message = e.message.clone();
                // A download can be followed by a check with no known total.
                // Keep the group's progress until the next measured update or step.
                if fraction.is_some() || !notify {
                    e.rows[0].fraction = Some(((current - 1) as f32 + fraction.unwrap_or(0.).clamp(0., 1.)) / steps);
                }
            }
            if notify {
                e.events.notify(None);
            }
        }
    }
    /// The message the task keeps once it succeeds, such as where a download was saved.
    pub fn finish(&self, message: impl Into<String>) {
        let mut entries = self.manager.0.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == self.id) {
            e.done_message = Some(message.into());
        }
    }
    /// Starts visible step `index` of a task created by `submit_steps`; earlier steps are done.
    pub fn step(&self, index: usize) {
        let mut entries = self.manager.0.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == self.id)
            && index + 1 < e.rows.len()
        {
            for row in &mut e.rows[1..=index] {
                row.done = true;
            }
            e.events.step(index);
            e.current = index + 1;
            // The step is running before its first progress report.
            e.message = "进行中".into();
            e.fraction = None;
            e.rows[index + 1].message = e.message.clone();
            e.rows[0].message = e.rows[index + 1].title.clone();
            e.rows[0].fraction = Some(index as f32 / (e.rows.len() - 1) as f32);
        }
    }
    fn set_running(&self) {
        let mut entries = self.manager.0.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.id == self.id) {
            e.status = 1;
        }
    }
    /// Ends the task with the work's result.
    pub fn complete(&self, result: Result<()>) {
        let mut entries = self.manager.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(e) = entries.iter_mut().find(|e| e.id == self.id) else {
            return;
        };
        e.mod_rows.clear();
        e.events.record("The task ended.".into());
        match result {
            Ok(()) => {
                e.status = 2;
                e.fraction = Some(1.);
                e.message = e.done_message.take().unwrap_or_else(|| "安装完成".into());
                if let Some(warning) = e.warnings.first() {
                    e.message.push_str(&format!("。{warning}"));
                }
                for row in &mut e.rows {
                    row.done = true;
                }
            }
            Err(_) if e.cancel.cancelled() => {
                e.status = 4;
                e.message = if e.publication.as_ref().is_some_and(|p| p["status"] == "published") {
                    "已发布，本地同步已取消".into()
                } else {
                    "任务已取消".into()
                };
                e.error = e.message.clone();
            }
            Err(error) => {
                tracing::error!(error=%format!("{error:#}"),title=%e.title,"整合包任务失败");
                e.status = 3;
                e.error = format!("{error:#}");
                e.message = if e.publication.as_ref().is_some_and(|p| p["status"] == "published") {
                    "已发布，本地尚未同步".into()
                } else {
                    "任务失败".into()
                };
            }
        }
    }
}
impl Manager {
    pub fn submit(
        &self,
        runtime: &tokio::runtime::Handle,
        title: String,
        dedupe: String,
        work: impl FnOnce(Context) -> Result<()> + Send + 'static,
    ) -> String {
        self.submit_steps(runtime, title, dedupe, &[], work)
    }
    /// Like `submit`, with one visible row per step under a group row.
    pub fn submit_steps(
        &self,
        runtime: &tokio::runtime::Handle,
        title: String,
        dedupe: String,
        steps: &[&str],
        work: impl FnOnce(Context) -> Result<()> + Send + 'static,
    ) -> String {
        self.submit_checked(runtime, title, dedupe, steps, None, work)
            .expect("普通任务按键复用")
    }
    pub(crate) fn submit_checked(
        &self,
        runtime: &tokio::runtime::Handle,
        title: String,
        dedupe: String,
        steps: &[&str],
        intent: Option<Intent>,
        work: impl FnOnce(Context) -> Result<()> + Send + 'static,
    ) -> Result<String> {
        let context = match self.register(title, dedupe, steps, intent) {
            Ok(context) => context,
            Err(Registration::Running(id)) => return Ok(id),
            Err(Registration::Conflict) => anyhow::bail!("该版本正在执行其他安装操作"),
        };
        let id = context.id.clone();
        runtime.spawn_blocking(move || {
            context.set_running();
            // A panicking worker must still end its task, or logout and exit stay blocked.
            let worker = context.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                worker.cancel.check().and_then(|()| work(worker.clone()))
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("任务意外中断")));
            context.complete(result);
        });
        Ok(id)
    }
    /// A task whose work runs elsewhere (J6c: the launcher update on its own thread): the caller
    /// reports progress through the context and ends it with [`Context::complete`]. `None` when
    /// a task with this dedupe key still runs.
    pub fn begin(&self, title: String, dedupe: String) -> Option<Context> {
        let context = self.register(title, dedupe, &[], None).ok()?;
        context.set_running();
        Some(context)
    }
    /// Compare the complete intent and register under the same mutex.
    fn register(&self, title: String, dedupe: String, steps: &[&str], intent: Option<Intent>) -> Result<Context, Registration> {
        let mut entries = self.0.lock().unwrap();
        if let Some(e) = entries.iter().find(|e| e.dedupe == dedupe && e.status < 2) {
            if intent.is_some() && e.intent != intent {
                return Err(Registration::Conflict);
            }
            return Err(Registration::Running(e.id.clone()));
        }
        let id = uuid::Uuid::now_v7().to_string();
        let cancel = Cancellation::default();
        entries.push(Entry {
            intent,
            events: Default::default(),
            created_at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64,
            id: id.clone(),
            title: title.clone(),
            dedupe,
            status: 0,
            message: "准备中".into(),
            fraction: None,
            error: String::new(),
            rows: std::iter::once(Row {
                key: id.clone(),
                title,
                depth: 0,
                group: !steps.is_empty(),
                expanded: true,
                message: String::new(),
                fraction: None,
                done: false,
            })
            .chain(steps.iter().enumerate().map(|(i, step)| Row {
                key: format!("{id} / {i}"),
                title: (*step).into(),
                depth: 1,
                group: false,
                expanded: true,
                message: String::new(),
                fraction: None,
                done: false,
            }))
            .collect(),
            mod_rows: vec![],
            mod_summary: None,
            done_message: None,
            publication: None,
            warnings: vec![],
            current: 0,
            cancel: cancel.clone(),
        });
        drop(entries);
        Ok(Context {
            manager: self.clone(),
            id,
            cancel,
        })
    }
    pub fn cancel(&self, id: &str) {
        let _ = self.request_cancel(id);
    }
    pub fn request_cancel(&self, id: &str) -> Result<()> {
        let entries = self.0.lock().unwrap();
        let active = entries.iter().find(|e| e.id == id && e.status < 2);
        let Some(e) = active else { anyhow::bail!("任务已结束，无法取消") };
        ensure!(e.cancel.try_cancel(), "正在应用修复，无法取消，请稍候");
        Ok(())
    }
    /// The cancellation of a task, so its owner can stop it later without its id.
    pub fn cancellation(&self, id: &str) -> Option<Cancellation> {
        self.0.lock().unwrap().iter().find(|e| e.id == id).map(|e| e.cancel.clone())
    }
    /// The run id of the unfinished task with this dedupe key.
    pub(crate) fn active_install(&self, key: &str, intent: &Intent) -> Result<Option<String>> {
        let entries = self.0.lock().unwrap();
        let Some(e) = entries.iter().find(|e| e.dedupe == key && e.status < 2) else {
            return Ok(None);
        };
        ensure!(e.intent.as_ref() == Some(intent), "该版本正在执行其他安装操作");
        Ok(Some(e.id.clone()))
    }
    pub fn active(&self, dedupe: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.dedupe == dedupe && e.status < 2)
            .map(|e| e.id.clone())
    }
    pub(crate) fn install_identity(&self, run: &str) -> Option<(String, String)> {
        let entries = self.0.lock().unwrap();
        let key = &entries.iter().find(|e| e.id == run)?.dedupe;
        let (id, version) = key.strip_prefix("modpack-install:")?.split_once(':')?;
        Some((id.into(), version.into()))
    }
    /// The status of the newest task with this dedupe key: 0 queued, 1 running, 2 done,
    /// 3 failed, 4 cancelled (Compose reads the last `Task2Entry` with the key).
    pub fn latest_status(&self, dedupe: &str) -> Option<u8> {
        self.0.lock().unwrap().iter().rev().find(|e| e.dedupe == dedupe).map(|e| e.status)
    }
    pub(crate) fn failed_test(&self, id: &str) -> Option<(String, String)> {
        let entries = self.0.lock().unwrap();
        let entry = entries.iter().find(|e| e.id == id && e.status == 3)?;
        let (draft, target) = entry.dedupe.strip_prefix("modpack-test:")?.rsplit_once(':')?;
        Some((draft.to_owned(), target.to_owned()))
    }
    pub fn snapshot(&self, id: &str) -> Option<Value> {
        self.0.lock().unwrap().iter().find(|e| e.id == id).map(Entry::snapshot)
    }
    pub fn list(&self) -> Vec<Value> {
        self.0.lock().unwrap().iter().rev().map(Entry::snapshot).collect()
    }
    /// A context for a task body run directly by a test; its progress goes nowhere.
    #[cfg(test)]
    pub fn test_context(&self) -> Context {
        Context {
            manager: self.clone(),
            id: String::new(),
            cancel: Cancellation::default(),
        }
    }
    pub fn running(&self) -> bool {
        self.0.lock().unwrap().iter().any(|e| e.status < 2)
    }
    pub fn shutdown(&self, timeout: Duration) {
        for e in self.0.lock().unwrap().iter().filter(|e| e.status < 2) {
            e.cancel.cancel();
        }
        let until = Instant::now() + timeout;
        while self.running() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.running() {
            tracing::warn!("等待导入任务清理超时");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_step_preserves_overall_progress_and_skips_later_steps() {
        let tasks = Manager::default();
        let ctx = tasks.register("测试".into(), "modpack-test:d:join".into(), &["下载", "准备", "启动", "进服", "停留"], None).ok().unwrap();
        ctx.step(2);
        ctx.progress("启动中", None);
        assert!(tasks.failed_test(&ctx.id).is_none());
        ctx.complete(Err(anyhow::anyhow!("服务器崩溃")));
        let task = tasks.snapshot(&ctx.id).unwrap();
        assert_eq!(task["fraction"], json!(0.4_f32));
        assert_eq!(task["rows"][3]["detail"], "服务器崩溃");
        assert_eq!(task["rows"].as_array().unwrap().iter().map(|r| r["status"].as_i64().unwrap()).collect::<Vec<_>>(), [3, 2, 2, 3, 0, 0]);
        assert_eq!(tasks.failed_test(&ctx.id), Some(("d".into(), "join".into())));
    }
    #[test]
    fn shared_hierarchical_snapshot() {
        let fixture: Value = serde_json::from_str(include_str!("../protocol/fixtures/j4a.json")).unwrap();
        let entry = Entry {
            publication: None,
            warnings: vec![],
            events: Default::default(),
            id: "run".into(),
            title: "安装".into(),
            intent: None,
            dedupe: String::new(),
            status: 1,
            created_at: 1,
            message: "复制中".into(),
            fraction: Some(0.4),
            error: String::new(),
            cancel: Cancellation::default(),
            mod_rows: vec![],
            mod_summary: None,
            done_message: None,
            current: 0,
            rows: vec![
                Row {
                    key: "root".into(),
                    title: "安装".into(),
                    depth: 0,
                    group: true,
                    expanded: false,
                    message: "复制中".into(),
                    fraction: Some(0.4),
                    done: false,
                },
                Row {
                    key: "root / file#0".into(),
                    title: "文件".into(),
                    depth: 1,
                    group: false,
                    expanded: true,
                    message: "复制中".into(),
                    fraction: Some(0.4),
                    done: false,
                },
            ],
        };
        let mut expected = fixture["taskSnapshot"].clone();
        expected["canCancel"] = json!(true);
        expected["fraction"] = json!(0.4_f32);
        for row in expected["rows"].as_array_mut().unwrap() {
            row["fraction"] = json!(0.4_f32);
        }
        assert_eq!(entry.snapshot(), expected);
    }
    #[test]
    fn cancellation_and_commit_are_exclusive_for_all_token_holders() {
        for _ in 0..50 {
            let token = Cancellation::default();
            let other = token.clone();
            let cancel = std::thread::spawn(move || other.try_cancel());
            let committed = token.begin_commit().is_ok();
            assert_ne!(committed, cancel.join().unwrap());
            token.cancel();
            assert_ne!(committed, token.cancelled());
        }
        let manager = Manager::default();
        let ctx = manager.begin("修复".into(), "repair".into()).unwrap();
        ctx.cancel.begin_commit().unwrap();
        assert!(manager.request_cancel(ctx.id()).is_err());
        manager.shutdown(Duration::ZERO);
        assert!(!ctx.cancel.cancelled());
        assert_eq!(manager.snapshot(ctx.id()).unwrap()["canCancel"], false);
    }

    #[test]
    fn dedupe_cancel_and_history() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let tasks = Manager::default();
        let id = tasks.submit(runtime.handle(), "复制".into(), "same".into(), |c| {
            while !c.cancel.cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            c.cancel.check()
        });
        assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 7);
        assert_eq!(
            id,
            tasks.submit(runtime.handle(), "duplicate".into(), "same".into(), |_| panic!("dedupe"))
        );
        tasks.shutdown(Duration::from_secs(2));
        let state = tasks.snapshot(&id).unwrap();
        assert_eq!(state["status"], 4);
        assert_eq!(state["message"], "任务已取消");
        assert_eq!(tasks.list().len(), 1);
        let next = tasks.submit(runtime.handle(), "新任务".into(), "same".into(), |c| {
            c.progress("正在保存", Some(0.5));
            Ok(())
        });
        let until = Instant::now() + Duration::from_secs(2);
        while tasks.running() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_ne!(next, id);
        assert_eq!(tasks.snapshot(&next).unwrap()["rows"][0]["status"], 2);
    }
    #[test]
    fn panicking_worker_fails_its_task() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let tasks = Manager::default();
        let id = tasks.submit(runtime.handle(), "崩溃".into(), "panic".into(), |_| panic!("worker panic"));
        let until = Instant::now() + Duration::from_secs(2);
        while tasks.running() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!tasks.running());
        let state = tasks.snapshot(&id).unwrap();
        assert_eq!(state["status"], 3);
        assert_eq!(state["error"], "任务意外中断");
    }
}
